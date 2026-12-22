//! The scope registry and the async `.scope(name).run(future)` API.
//!
//! [`ScopeRegistry`] is the only mutable state QueryHound owns, and it is
//! always reached through an `Arc` shared between a [`QueryHound`] handle
//! and its matching [`QueryHoundLayer`](crate::QueryHoundLayer) -- there is
//! no global or `static` collector anywhere in this crate. Each active
//! scope gets its own [`ScopeState`] with its own lock. The registry's map
//! is only consulted when a scope begins or ends and once when its span is
//! created; recording a query goes straight to the scope's own state
//! through a [`Weak`] reference kept in the span, so concurrent scopes never
//! contend with each other.
//!
//! The only process-wide state is two plain counters: [`NEXT_SCOPE_ID`],
//! which makes every [`ScopeId`] unique across *all* registries in the
//! process, and [`NEXT_REGISTRY_ID`], which tells registries apart. Both are
//! what let several independent `QueryHound` instances share one `tracing`
//! subscriber: only the layer whose registry knows a scope's id marks that
//! scope's span, and each layer only follows marks carrying its own
//! registry id.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use tracing::Instrument;

#[cfg(feature = "regex")]
use crate::config::IgnoredRegexPattern;
use crate::config::{QueryHoundBuilder, QueryHoundConfig, RepetitionAllowance};
use crate::detector::Aggregator;
use crate::event::QueryEvent;
use crate::report::QueryReport;

/// The `tracing` target used for the internal span QueryHound creates to
/// mark an active scope. Not part of the public API.
pub(crate) const SCOPE_SPAN_TARGET: &str = "queryhound::scope";

/// The field name QueryHound uses to attach a scope's id to its span. Not
/// part of the public API.
pub(crate) const SCOPE_ID_FIELD: &str = "queryhound.scope_id";

/// The source of every [`ScopeId`] in the process.
///
/// Deliberately global rather than per-registry: if two `QueryHound`
/// instances (and therefore two registries) handed out ids from their own
/// counters, both would start at `0`, and one instance's layer would
/// mistake the other instance's scope span for one of its own.
static NEXT_SCOPE_ID: AtomicU64 = AtomicU64::new(0);

/// The source of every [`ScopeRegistry::id`] in the process.
static NEXT_REGISTRY_ID: AtomicU64 = AtomicU64::new(0);

/// Uniquely identifies one scope within the whole process (not merely
/// within one [`ScopeRegistry`]; see [`NEXT_SCOPE_ID`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ScopeId(u64);

impl ScopeId {
    pub(crate) fn as_u64(self) -> u64 {
        self.0
    }

    pub(crate) fn from_u64(id: u64) -> Self {
        Self(id)
    }
}

/// One active scope. Owned (strongly) only by its [`ScopeRegistry`] entry,
/// so once the scope ends, every [`Weak`] reference to it -- in particular
/// the one [`QueryHoundLayer`](crate::QueryHoundLayer) keeps in the scope's
/// span -- stops resolving.
pub(crate) struct ScopeState {
    name: String,
    config: QueryHoundConfig,
    aggregator: Mutex<Aggregator>,
}

impl ScopeState {
    /// Records `event`, executed from `origin` (span names, outermost
    /// first), unless this scope has already reached its configured query
    /// limit, in which case it is only counted.
    pub(crate) fn record(&self, event: QueryEvent, origin: &[&'static str]) {
        lock(&self.aggregator).record(&self.config, event, origin);
    }

    /// Records that a layer of this scope's instance saw the scope's span,
    /// so queries inside it can be attributed; see
    /// [`QueryReport::observed`](crate::QueryReport::observed).
    pub(crate) fn mark_observed(&self) {
        lock(&self.aggregator).mark_observed();
    }
}

/// The registry of currently active scopes, shared between a [`QueryHound`]
/// handle and its [`QueryHoundLayer`](crate::QueryHoundLayer).
///
/// Every scope owns its own [`Mutex`]-protected collector; the registry's
/// own lock is only ever held for the short map lookup/insert/remove when a
/// scope begins, ends, or has its span created -- never per query -- so
/// concurrent scopes do not serialize on each other.
pub(crate) struct ScopeRegistry {
    id: u64,
    scopes: Mutex<HashMap<ScopeId, Arc<ScopeState>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while a lock is held would poison it; recovering the inner
    // value instead of propagating the poison keeps one buggy query
    // extraction from taking down every other scope in the process.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl ScopeRegistry {
    pub(crate) fn new() -> Self {
        Self {
            id: NEXT_REGISTRY_ID.fetch_add(1, Ordering::Relaxed),
            scopes: Mutex::new(HashMap::new()),
        }
    }

    /// Identifies this registry within the process.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    fn begin(&self, name: String, config: QueryHoundConfig) -> ScopeId {
        let id = ScopeId(NEXT_SCOPE_ID.fetch_add(1, Ordering::Relaxed));
        let state = Arc::new(ScopeState {
            name,
            config,
            aggregator: Mutex::new(Aggregator::new()),
        });
        lock(&self.scopes).insert(id, state);
        id
    }

    /// Returns a weak reference to `id`'s state if `id` is a currently
    /// active scope of *this* registry. A scope created by a different
    /// `QueryHound` instance sharing the same subscriber is never found
    /// here, since scope ids are unique process-wide.
    pub(crate) fn resolve(&self, id: ScopeId) -> Option<Weak<ScopeState>> {
        lock(&self.scopes).get(&id).map(Arc::downgrade)
    }

    /// Removes the scope and returns its name, configuration and
    /// aggregated queries, if it was still present.
    fn end(&self, id: ScopeId) -> Option<(String, QueryHoundConfig, Aggregator)> {
        let state = lock(&self.scopes).remove(&id)?;
        let aggregator = std::mem::replace(&mut *lock(&state.aggregator), Aggregator::new());
        Some((state.name.clone(), state.config.clone(), aggregator))
    }

    /// Removes the scope without returning its data. Used for cleanup when
    /// a scope's future is dropped before completion; safe to call even if
    /// the scope was already removed by [`Self::end`].
    fn discard(&self, id: ScopeId) {
        lock(&self.scopes).remove(&id);
    }
}

#[cfg(test)]
impl ScopeRegistry {
    /// Test-only shortcut: records `event` against `id` if that scope is
    /// still active, exactly as the layer does through the span's marker.
    fn record(&self, id: ScopeId, event: QueryEvent) {
        if let Some(state) = self.resolve(id).and_then(|state| state.upgrade()) {
            state.record(event, &[]);
        }
    }

    fn contains(&self, id: ScopeId) -> bool {
        self.resolve(id).is_some()
    }

    /// Test-only diagnostic: the number of currently active scopes. Not
    /// part of the public API -- see `tests` below for how cancellation
    /// and task-abort cleanup are verified without exposing this outside
    /// `cfg(test)`.
    fn active_scope_count(&self) -> usize {
        lock(&self.scopes).len()
    }

    /// Test-only diagnostic: the id of this registry's single active
    /// scope. Lets unit tests record directly against the scope a
    /// `.run(...)` call started without threading the id out of `run`.
    fn sole_active_scope(&self) -> ScopeId {
        let scopes = lock(&self.scopes);
        assert_eq!(scopes.len(), 1, "expected exactly one active scope");
        *scopes.keys().next().expect("length checked above")
    }
}

/// The entry point for defining QueryHound scopes.
///
/// A `QueryHound` is a lightweight, cloneable handle: cloning it shares the
/// same underlying scope registry (and therefore the same
/// [`QueryHoundLayer`](crate::QueryHoundLayer)), so it can be stored in
/// application state and used from multiple tasks concurrently.
///
/// Obtain one, together with the [`QueryHoundLayer`](crate::QueryHoundLayer)
/// you must install in your tracing subscriber, via [`QueryHound::builder`].
///
/// # Examples
///
/// ```
/// use queryhound::QueryHound;
///
/// # async fn run() {
/// let (queryhound, _layer) = QueryHound::builder().build().unwrap();
///
/// let scoped = queryhound
///     .scope("load dashboard")
///     .run(async {
///         // ...queries executed here are attributed to this scope...
///         42
///     })
///     .await;
///
/// scoped.report.assert_clean();
/// assert_eq!(scoped.output, 42);
/// # }
/// ```
#[derive(Clone)]
pub struct QueryHound {
    registry: Arc<ScopeRegistry>,
    config: QueryHoundConfig,
}

impl std::fmt::Debug for QueryHound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryHound")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl QueryHound {
    pub(crate) fn new(registry: Arc<ScopeRegistry>, config: QueryHoundConfig) -> Self {
        Self { registry, config }
    }

    /// Starts building a `QueryHound` and its matching
    /// [`QueryHoundLayer`](crate::QueryHoundLayer).
    ///
    /// See [`QueryHoundBuilder`] for the available options.
    pub fn builder() -> QueryHoundBuilder {
        QueryHoundBuilder::default()
    }

    /// Begins a new scope named `name`.
    ///
    /// `name` is purely descriptive; it is copied into the resulting
    /// [`QueryReport::scope_name`] and does not need to be unique. Call
    /// [`.run(future)`](ScopeBuilder::run) on the returned [`ScopeBuilder`]
    /// to actually execute code inside the scope.
    pub fn scope(&self, name: impl Into<String>) -> ScopeBuilder<'_> {
        ScopeBuilder {
            hound: self,
            name: name.into(),
            config: self.config.clone(),
        }
    }

    /// The configuration this handle was built with.
    ///
    /// Every scope started from this handle uses this configuration,
    /// except for whatever a scope-level override (for example,
    /// [`ScopeBuilder::repetition_threshold`]) changes for that one scope.
    pub fn config(&self) -> &QueryHoundConfig {
        &self.config
    }
}

/// The result of running a [`QueryHound`] scope: the value the scoped
/// future produced, paired with the [`QueryReport`] describing the
/// queries observed while it ran.
///
/// QueryHound never inspects, converts, or flattens [`Self::output`] --
/// including when it is itself a `Result`. If the future you pass to
/// [`ScopeBuilder::run`] returns `Result<T, E>`, `ScopedOutput::output` is
/// exactly that `Result<T, E>`, unchanged; use `scoped.output?` (or
/// `scoped.into_parts()`) to handle it exactly as you would have without
/// QueryHound.
///
/// # Examples
///
/// ```
/// use queryhound::QueryHound;
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let (queryhound, _layer) = QueryHound::builder().build()?;
///
/// let scoped = queryhound
///     .scope("load users")
///     .run(async { Ok::<_, std::io::Error>(vec![1, 2, 3]) })
///     .await;
///
/// scoped.report.assert_clean();
/// let users = scoped.output?;
/// assert_eq!(users, vec![1, 2, 3]);
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct ScopedOutput<T> {
    /// The value produced by the future passed to [`ScopeBuilder::run`],
    /// preserved exactly as returned.
    pub output: T,
    /// The report describing the queries observed while the future ran.
    pub report: QueryReport,
}

impl<T> ScopedOutput<T> {
    /// Returns a reference to the scoped future's output.
    pub fn output(&self) -> &T {
        &self.output
    }

    /// Returns a reference to the report.
    pub fn report(&self) -> &QueryReport {
        &self.report
    }

    /// Consumes `self`, returning `(output, report)`.
    pub fn into_parts(self) -> (T, QueryReport) {
        (self.output, self.report)
    }
}

/// A not-yet-started QueryHound scope, created by [`QueryHound::scope`].
#[derive(Debug)]
pub struct ScopeBuilder<'a> {
    hound: &'a QueryHound,
    name: String,
    /// The handle's configuration, with this scope's overrides applied.
    config: QueryHoundConfig,
}

impl ScopeBuilder<'_> {
    /// Overrides [`QueryHoundConfig::repetition_threshold`] for this scope
    /// only, leaving the [`QueryHound`] handle's own configuration (and
    /// every other scope started from it) untouched.
    ///
    /// Useful for the exact false-positive cases the crate-level
    /// documentation calls out -- a pagination loop or batch worker that
    /// intentionally repeats the same `SELECT` more often than the rest of
    /// the application -- without building a second [`QueryHound`] instance
    /// just to raise the threshold for one operation.
    ///
    /// A `threshold` of `0` is clamped to `1` (the same minimum
    /// [`QueryHoundConfig::repetition_threshold`] enforces at `.build()`
    /// time). This method never fails or panics -- unlike top-level
    /// configuration, a scope-level override cannot be validated ahead of
    /// time with a `Result`, and per this crate's design, normal use never
    /// panics outside [`QueryReport::assert_clean`](crate::QueryReport::assert_clean).
    ///
    /// # Examples
    ///
    /// ```
    /// use queryhound::QueryHound;
    ///
    /// # async fn run() {
    /// let (queryhound, _layer) = QueryHound::builder()
    ///     .repetition_threshold(3)
    ///     .build()
    ///     .unwrap();
    ///
    /// // This scope pages through results on purpose, so it gets a much
    /// // higher threshold than the rest of the application.
    /// let scoped = queryhound
    ///     .scope("paginated export")
    ///     .repetition_threshold(500)
    ///     .run(async {
    ///         // ...intentionally repeated per-page SELECTs...
    ///     })
    ///     .await;
    ///
    /// scoped.report.assert_clean();
    /// # }
    /// ```
    pub fn repetition_threshold(mut self, threshold: usize) -> Self {
        self.config.repetition_threshold = threshold.max(1);
        self
    }

    /// Lets statements whose canonical form contains `pattern` repeat up
    /// to `maximum_executions` times in this scope, in addition to the
    /// handle's own allowances. See
    /// [`QueryHoundBuilder::allow_repetition`].
    ///
    /// A `maximum_executions` of `0` is clamped to `1`, like
    /// [`repetition_threshold`](Self::repetition_threshold).
    ///
    /// # Examples
    ///
    /// ```
    /// use queryhound::QueryHound;
    ///
    /// # async fn render_dashboard() {}
    /// # async fn run() {
    /// let (queryhound, _layer) = QueryHound::builder().build().unwrap();
    ///
    /// // Each widget checks the feature flag table on purpose.
    /// let scoped = queryhound
    ///     .scope("render dashboard")
    ///     .allow_repetition("FROM feature_flags", 12)
    ///     .run(render_dashboard())
    ///     .await;
    ///
    /// scoped.report.assert_clean();
    /// # }
    /// ```
    pub fn allow_repetition(
        mut self,
        pattern: impl Into<String>,
        maximum_executions: usize,
    ) -> Self {
        self.config
            .repetition_allowances
            .push(RepetitionAllowance::new(
                pattern.into(),
                maximum_executions.max(1),
            ));
        self
    }

    /// Ignores statements whose canonical form contains `pattern` in this
    /// scope, in addition to the handle's own ignore patterns. See
    /// [`QueryHoundBuilder::ignore_statement`].
    pub fn ignore_statement(mut self, pattern: impl Into<String>) -> Self {
        self.config.ignored_patterns.push(pattern.into());
        self
    }

    /// Ignores statements whose canonical form matches `regex` in this
    /// scope, in addition to the handle's own ignore patterns. See
    /// [`QueryHoundBuilder::ignore_statement_regex`].
    ///
    /// Takes an already compiled [`regex::Regex`], so this cannot fail.
    /// Requires the `regex` crate feature.
    #[cfg(feature = "regex")]
    #[cfg_attr(docsrs, doc(cfg(feature = "regex")))]
    pub fn ignore_statement_regex(mut self, regex: regex::Regex) -> Self {
        self.config
            .ignored_regex_patterns
            .push(IgnoredRegexPattern::from_regex(regex));
        self
    }

    /// Sets [`QueryHoundConfig::query_budget`] for this scope only: the
    /// most queries it may run before its report gets a
    /// [`QueryBudgetExceeded`](crate::ViolationKind::QueryBudgetExceeded)
    /// violation. Replaces any budget set on the [`QueryHound`] handle. A
    /// budget of `0` means the scope must not run any query.
    ///
    /// # Examples
    ///
    /// ```
    /// use queryhound::QueryHound;
    ///
    /// # async fn list_users() {}
    /// # async fn run() {
    /// let (queryhound, _layer) = QueryHound::builder().build().unwrap();
    ///
    /// // Listing users must keep taking at most two queries.
    /// let scoped = queryhound
    ///     .scope("list users")
    ///     .query_budget(2)
    ///     .run(list_users())
    ///     .await;
    ///
    /// scoped.report.assert_clean();
    /// # }
    /// ```
    pub fn query_budget(mut self, budget: usize) -> Self {
        self.config.query_budget = Some(budget);
        self
    }

    /// Runs `future` to completion inside a new QueryHound scope and
    /// returns a [`ScopedOutput`] pairing `future`'s own output with the
    /// resulting [`QueryReport`].
    ///
    /// Internally, this creates a `tracing` span carrying the scope's
    /// internal id and polls `future` [instrumented](tracing::Instrument)
    /// with it, so [`QueryHoundLayer`](crate::QueryHoundLayer) can attribute
    /// any SQLx query events emitted while `future` (or anything it awaits
    /// directly) is running to this scope. Nested `.await` calls made from
    /// within `future` automatically inherit the span; code moved to a
    /// separate task with `tokio::spawn` does not, and must be
    /// [`.instrument`](tracing::Instrument::instrument)-ed explicitly if
    /// its queries should count toward this scope -- see the crate-level
    /// documentation for a complete example of both cases.
    ///
    /// The scope's registry entry is guaranteed to be removed regardless
    /// of how `future` ends: normal completion (with any output, including
    /// an `Err`), a panic while unwinding, being dropped before completion
    /// (for example, losing a `tokio::select!` branch or a
    /// `tokio::time::timeout` expiring), or the enclosing `tokio` task
    /// being aborted (`tokio::task::JoinHandle::abort`). Cleanup is
    /// guaranteed by an internal RAII guard whose `Drop` implementation
    /// unregisters the scope, not merely by code placed after the
    /// `.await`; the guard's `Drop` impl cannot itself panic.
    ///
    /// `future` does not need to be `Send`: the returned future is `Send`
    /// exactly when `future` is, so this works equally inside
    /// `tokio::spawn` and with `!Send` futures (for example, on a
    /// `tokio::task::LocalSet`).
    pub async fn run<F, T>(self, future: F) -> ScopedOutput<T>
    where
        F: Future<Output = T>,
    {
        let ScopeBuilder {
            hound,
            name,
            config,
        } = self;
        let registry = Arc::clone(&hound.registry);
        let scope_id = registry.begin(name.clone(), config.clone());

        struct ScopeGuard<'r> {
            registry: &'r ScopeRegistry,
            id: ScopeId,
        }

        impl Drop for ScopeGuard<'_> {
            fn drop(&mut self) {
                self.registry.discard(self.id);
            }
        }

        let guard = ScopeGuard {
            registry: &registry,
            id: scope_id,
        };

        let span = tracing::info_span!(
            target: SCOPE_SPAN_TARGET,
            "queryhound_scope",
            { SCOPE_ID_FIELD } = scope_id.as_u64(),
        );

        let output = future.instrument(span).await;

        let (name, config, aggregator) = registry
            .end(scope_id)
            .unwrap_or_else(|| (name, config, Aggregator::new()));
        drop(guard);

        let report = aggregator.into_report(name, &config);
        ScopedOutput { output, report }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These tests drive the registry directly, with no layer installed,
    /// so no scope is ever observed.
    fn unobserved_builder() -> QueryHoundBuilder {
        QueryHoundBuilder::default().require_observation(false)
    }

    #[test]
    fn scope_ids_are_unique_and_increasing() {
        let registry = ScopeRegistry::new();
        let a = registry.begin("a".to_owned(), QueryHoundConfig::default());
        let b = registry.begin("b".to_owned(), QueryHoundConfig::default());
        assert_ne!(a, b);
        assert!(b.as_u64() > a.as_u64());
    }

    #[test]
    fn scope_ids_are_unique_across_registries() {
        let a = ScopeRegistry::new();
        let b = ScopeRegistry::new();
        let id_a = a.begin("a".to_owned(), QueryHoundConfig::default());
        let id_b = b.begin("b".to_owned(), QueryHoundConfig::default());
        assert_ne!(id_a, id_b);
        assert!(a.contains(id_a) && !a.contains(id_b));
        assert!(b.contains(id_b) && !b.contains(id_a));
    }

    #[test]
    fn record_is_a_no_op_for_unknown_scope() {
        let registry = ScopeRegistry::new();
        registry.record(
            ScopeId::from_u64(999),
            QueryEvent {
                statement: "SELECT 1".to_owned(),
                summary: None,
                rows_affected: None,
                rows_returned: None,
                elapsed: None,
            },
        );
        // No panic, and nothing to observe: this scope was never begun.
    }

    #[test]
    fn end_removes_the_scope_and_returns_its_aggregated_queries() {
        let registry = ScopeRegistry::new();
        let id = registry.begin("scope".to_owned(), QueryHoundConfig::default());
        registry.record(
            id,
            QueryEvent {
                statement: "SELECT 1".to_owned(),
                summary: None,
                rows_affected: None,
                rows_returned: None,
                elapsed: None,
            },
        );

        let (name, _config, aggregator) = registry.end(id).expect("scope was active");
        assert_eq!(name, "scope");
        assert_eq!(aggregator.analyzed(), 1);
        assert_eq!(aggregator.dropped(), 0);

        assert!(registry.end(id).is_none());
    }

    #[test]
    fn resolved_state_stops_resolving_once_the_scope_ends() {
        let registry = ScopeRegistry::new();
        let id = registry.begin("scope".to_owned(), QueryHoundConfig::default());
        let weak = registry.resolve(id).expect("scope is active");
        assert!(weak.upgrade().is_some());

        registry.end(id).expect("scope was active");
        assert!(
            weak.upgrade().is_none(),
            "the registry must hold the only strong reference to a scope"
        );
        assert!(registry.resolve(id).is_none());
    }

    #[test]
    fn registry_ids_are_unique() {
        assert_ne!(ScopeRegistry::new().id(), ScopeRegistry::new().id());
    }

    #[test]
    fn analysis_limit_truncates_and_preserves_earlier_events() {
        let registry = ScopeRegistry::new();
        let config = QueryHoundConfig {
            analysis_limit: 2,
            ..QueryHoundConfig::default()
        };
        let id = registry.begin("scope".to_owned(), config);

        for _ in 0..5 {
            registry.record(
                id,
                QueryEvent {
                    statement: "SELECT 1".to_owned(),
                    summary: None,
                    rows_affected: None,
                    rows_returned: None,
                    elapsed: None,
                },
            );
        }

        let (_, _, aggregator) = registry.end(id).expect("scope was active");
        assert_eq!(aggregator.analyzed(), 2);
        assert_eq!(aggregator.dropped(), 3);
    }

    #[tokio::test]
    async fn run_preserves_the_future_output() {
        let (queryhound, _layer) = unobserved_builder()
            .build()
            .expect("default config is valid");
        let scoped = queryhound.scope("scope").run(async { vec![1, 2, 3] }).await;
        assert_eq!(scoped.output, vec![1, 2, 3]);
        assert!(scoped.report.is_clean());
    }

    #[tokio::test]
    async fn scope_level_threshold_override_is_used_instead_of_the_handle_default() {
        let (queryhound, _layer) = unobserved_builder()
            .repetition_threshold(3)
            .build()
            .expect("default config is valid");

        let scoped = queryhound
            .scope("paginated export")
            .repetition_threshold(10)
            .run(async {
                let registry = &queryhound.registry;
                let scope_id = registry.sole_active_scope();
                for _ in 0..5 {
                    registry.record(
                        scope_id,
                        QueryEvent {
                            statement: "SELECT 1".to_owned(),
                            summary: None,
                            rows_affected: None,
                            rows_returned: None,
                            elapsed: None,
                        },
                    );
                }
            })
            .await;

        assert!(
            scoped.report.is_clean(),
            "5 executions must be clean against the scope-level threshold of 10"
        );
    }

    #[tokio::test]
    async fn scope_without_an_override_uses_the_handle_default_threshold() {
        let (queryhound, _layer) = unobserved_builder()
            .repetition_threshold(3)
            .build()
            .expect("default config is valid");

        let scoped = queryhound
            .scope("plain scope")
            .run(async {
                let registry = &queryhound.registry;
                let scope_id = registry.sole_active_scope();
                for _ in 0..5 {
                    registry.record(
                        scope_id,
                        QueryEvent {
                            statement: "SELECT 1".to_owned(),
                            summary: None,
                            rows_affected: None,
                            rows_returned: None,
                            elapsed: None,
                        },
                    );
                }
            })
            .await;

        assert!(
            !scoped.report.is_clean(),
            "5 executions must violate the handle-level threshold of 3"
        );
    }

    #[tokio::test]
    async fn scope_level_threshold_override_of_zero_is_clamped_to_one() {
        let (queryhound, _layer) = unobserved_builder()
            .build()
            .expect("default config is valid");

        let scoped = queryhound
            .scope("clamped scope")
            .repetition_threshold(0)
            .run(async {
                let registry = &queryhound.registry;
                let scope_id = registry.sole_active_scope();
                for _ in 0..2 {
                    registry.record(
                        scope_id,
                        QueryEvent {
                            statement: "SELECT 1".to_owned(),
                            summary: None,
                            rows_affected: None,
                            rows_returned: None,
                            elapsed: None,
                        },
                    );
                }
            })
            .await;

        assert!(
            !scoped.report.is_clean(),
            "a threshold override of 0 must be clamped to 1, not silently ignored"
        );
        assert!(matches!(
            scoped.report.violations[0],
            crate::QueryViolation::RepeatedSelect { threshold: 1, .. }
        ));
    }

    #[tokio::test]
    async fn scope_level_query_budget_replaces_the_handle_budget() {
        let (queryhound, _layer) = unobserved_builder()
            .query_budget(10)
            .build()
            .expect("valid config");

        let record_three = || async {
            let registry = &queryhound.registry;
            let scope_id = registry.sole_active_scope();
            for _ in 0..3 {
                registry.record(
                    scope_id,
                    QueryEvent {
                        statement: "INSERT INTO t VALUES ($1)".to_owned(),
                        summary: None,
                        rows_affected: None,
                        rows_returned: None,
                        elapsed: None,
                    },
                );
            }
        };

        let within = queryhound.scope("handle budget").run(record_three()).await;
        assert!(
            within.report.is_clean(),
            "3 queries fit the handle budget of 10"
        );

        let over = queryhound
            .scope("tight budget")
            .query_budget(2)
            .run(record_three())
            .await;
        assert_eq!(
            over.report.violations,
            vec![crate::QueryViolation::QueryBudgetExceeded {
                queries: 3,
                budget: 2
            }]
        );
    }

    #[tokio::test]
    async fn scope_level_ignores_and_allowances_add_to_the_handle_ones() {
        let (queryhound, _layer) = unobserved_builder()
            .repetition_threshold(1)
            .ignore_statement("FROM audit")
            .build()
            .expect("valid config");

        let record = |statements: &'static [&'static str]| {
            let registry = &queryhound.registry;
            async move {
                let scope_id = registry.sole_active_scope();
                for statement in statements {
                    registry.record(
                        scope_id,
                        QueryEvent {
                            statement: (*statement).to_owned(),
                            summary: None,
                            rows_affected: None,
                            rows_returned: None,
                            elapsed: None,
                        },
                    );
                }
            }
        };
        const STATEMENTS: &[&str] = &[
            "SELECT * FROM audit",
            "SELECT * FROM audit",
            "SELECT * FROM flags",
            "SELECT * FROM flags",
            "SELECT * FROM cache",
            "SELECT * FROM cache",
        ];

        let scoped = queryhound
            .scope("overrides")
            .ignore_statement("FROM cache")
            .allow_repetition("FROM flags", 2)
            .run(record(STATEMENTS))
            .await;
        scoped.report.assert_clean();
        assert_eq!(scoped.report.groups.len(), 1, "audit and cache are ignored");

        let plain = queryhound
            .scope("no overrides")
            .run(record(STATEMENTS))
            .await;
        assert_eq!(
            plain.report.violations.len(),
            2,
            "overrides apply to their own scope only"
        );
    }

    #[cfg(feature = "regex")]
    #[tokio::test]
    async fn scope_level_regex_ignores_apply() {
        let (queryhound, _layer) = unobserved_builder()
            .repetition_threshold(1)
            .build()
            .expect("valid config");
        let scoped = queryhound
            .scope("regex")
            .ignore_statement_regex(regex::Regex::new(r"(?i)^select pg_").unwrap())
            .run(async {
                let registry = &queryhound.registry;
                let scope_id = registry.sole_active_scope();
                for _ in 0..3 {
                    registry.record(
                        scope_id,
                        QueryEvent {
                            statement: "select pg_sleep(0)".to_owned(),
                            summary: None,
                            rows_affected: None,
                            rows_returned: None,
                            elapsed: None,
                        },
                    );
                }
            })
            .await;
        assert!(scoped.report.groups.is_empty());
    }

    #[tokio::test]
    async fn run_accepts_a_non_send_future() {
        let (queryhound, _layer) = unobserved_builder()
            .build()
            .expect("default config is valid");
        let shared = std::rc::Rc::new(7);
        let scoped = queryhound
            .scope("non-send")
            .run(async {
                tokio::task::yield_now().await;
                *shared
            })
            .await;
        assert_eq!(scoped.output, 7);
    }

    #[tokio::test]
    async fn run_preserves_a_result_output_without_flattening_it() {
        let (queryhound, _layer) = unobserved_builder()
            .build()
            .expect("default config is valid");
        let scoped: ScopedOutput<Result<i32, &str>> =
            queryhound.scope("scope").run(async { Err("boom") }).await;
        assert_eq!(scoped.output, Err("boom"));
        assert!(
            scoped.report.is_clean(),
            "an application error must not itself be a query violation"
        );
    }

    #[tokio::test]
    async fn cleanup_after_task_abort_removes_the_scope_and_leaves_registry_usable() {
        // Exercises the exact cancellation pattern required by the spec:
        // spawn a scope running a pending future, abort the task, and
        // confirm the registry entry is gone and a later scope still
        // works normally. `active_scope_count` is a `cfg(test)`-only
        // diagnostic (see above) precisely so this check never needs to
        // be exposed on the public `QueryHound`/`ScopeBuilder` API.
        let (queryhound, _layer) = unobserved_builder()
            .build()
            .expect("default config is valid");
        let registry_handle = Arc::clone(&queryhound.registry);

        let spawned = {
            let queryhound = queryhound.clone();
            tokio::spawn(async move {
                queryhound
                    .scope("cancelled scope")
                    .run(std::future::pending::<()>())
                    .await
            })
        };

        // Give the spawned task at least one poll so its scope is
        // actually registered before we abort it -- otherwise this test
        // would trivially pass without exercising cleanup at all.
        tokio::task::yield_now().await;
        assert_eq!(
            registry_handle.active_scope_count(),
            1,
            "the spawned scope should have registered by now"
        );

        spawned.abort();
        let _ = spawned.await;

        assert_eq!(
            registry_handle.active_scope_count(),
            0,
            "aborting the task must remove its scope"
        );

        // A later scope must behave completely normally: no leaked state,
        // no misattributed events.
        let scoped = queryhound.scope("after abort").run(async { "ok" }).await;
        assert_eq!(scoped.output, "ok");
        assert!(scoped.report.is_clean());
        assert_eq!(scoped.report.total_queries, 0);
        assert_eq!(registry_handle.active_scope_count(), 0);
    }
}
