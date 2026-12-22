//! Structured reports produced by a QueryHound [scope](crate::QueryHound::scope).

use std::fmt;
use std::time::Duration;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// The kind of a [`QueryViolation`], without its data: what
/// [`QueryViolation::kind`] returns, for filtering and comparing.
///
/// Marked `#[non_exhaustive]`: future releases may add new kinds of
/// violation, so `match`es on it outside this crate need a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum ViolationKind {
    /// See [`QueryViolation::RepeatedSelect`].
    RepeatedSelect,
    /// See [`QueryViolation::QueryBudgetExceeded`].
    QueryBudgetExceeded,
    /// See [`QueryViolation::AnalysisLimitReached`].
    AnalysisLimitReached,
    /// See [`QueryViolation::NotObserved`].
    NotObserved,
}

/// A single detected problem within a scope. Each kind carries its own
/// data; [`kind`](Self::kind) gives just the kind.
///
/// Only QueryHound constructs these. The enum and every variant are
/// `#[non_exhaustive]`: new kinds and new fields can be added without a
/// breaking change, so match with a wildcard arm and with `..` in each
/// variant pattern.
///
/// # Examples
///
/// ```
/// use queryhound::{QueryReport, QueryViolation};
///
/// fn print_repeated_statements(report: &QueryReport) {
///     for violation in &report.violations {
///         if let QueryViolation::RepeatedSelect { statement, executions, .. } = violation {
///             println!("{executions}x {statement}");
///         }
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "kind", rename_all = "snake_case"))]
#[non_exhaustive]
pub enum QueryViolation {
    /// A statement classified as a `SELECT` (or a read-only `WITH ...
    /// SELECT`) was executed more times than its threshold allows: a
    /// probable N+1 query.
    #[non_exhaustive]
    RepeatedSelect {
        /// The group's first raw statement, as SQLx logged it, for display.
        /// The same value as [`QueryGroup::representative_statement`].
        statement: String,
        /// The same value as [`QueryGroup::canonical_statement`].
        canonical_statement: String,
        /// The same value as [`QueryGroup::grouping_key`]: what a
        /// [`Baseline`](crate::Baseline) matches on.
        grouping_key: String,
        /// How many times statements of this group were executed.
        executions: usize,
        /// The threshold that was exceeded:
        /// [`repetition_threshold`](crate::QueryHoundConfig::repetition_threshold),
        /// or the [repetition allowance](crate::QueryHoundConfig::repetition_allowances)
        /// matching this statement.
        threshold: usize,
        /// Where the statement was executed from. The same value as
        /// [`QueryGroup::origins`].
        origins: Vec<String>,
    },
    /// The scope ran more queries than its
    /// [`query_budget`](crate::QueryHoundConfig::query_budget) allows.
    #[non_exhaustive]
    QueryBudgetExceeded {
        /// How many queries the scope ran: [`QueryReport::total_queries`].
        queries: usize,
        /// The scope's query budget.
        budget: usize,
    },
    /// The scope reached its
    /// [`analysis_limit`](crate::QueryHoundConfig::analysis_limit) and
    /// stopped analyzing further queries, so the report is
    /// [`truncated`](QueryReport::truncated) and may miss violations.
    #[non_exhaustive]
    AnalysisLimitReached {
        /// How many queries were analyzed: the limit. Queries past it were
        /// only counted in [`QueryReport::total_queries`].
        analyzed: usize,
        /// The configured analysis limit.
        limit: usize,
    },
    /// No layer of the scope's [`QueryHound`](crate::QueryHound) instance
    /// saw the scope (see [`QueryReport::observed`]), and
    /// [`require_observation`](crate::QueryHoundConfig::require_observation)
    /// is on.
    #[non_exhaustive]
    NotObserved {},
}

impl QueryViolation {
    /// The kind of this violation, without its data.
    pub fn kind(&self) -> ViolationKind {
        match self {
            Self::RepeatedSelect { .. } => ViolationKind::RepeatedSelect,
            Self::QueryBudgetExceeded { .. } => ViolationKind::QueryBudgetExceeded,
            Self::AnalysisLimitReached { .. } => ViolationKind::AnalysisLimitReached,
            Self::NotObserved { .. } => ViolationKind::NotObserved,
        }
    }
}

/// All queries observed for one canonical statement within a scope.
///
/// # Row-count semantics
///
/// [`total_rows_returned`](Self::total_rows_returned) and
/// [`total_rows_affected`](Self::total_rows_affected) are tracked as two
/// **independent** metrics and are never combined into one total. Both are
/// driver-provided observational metadata whose exact semantics vary by
/// database driver and statement type -- for example, SQLite reports a
/// non-zero `rows_affected` for a plain `SELECT` that returns several rows
/// (`SELECT id FROM items` was observed reporting `rows_affected = 1`,
/// `rows_returned = 5`). Neither field is used to classify a statement or
/// as evidence of an N+1 pattern; only repeated *execution count* is.
///
/// Only QueryHound constructs these; the struct is `#[non_exhaustive]` so
/// new fields can be added without a breaking change.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub struct QueryGroup {
    /// The canonical form of the group's first statement. See
    /// [`crate::fingerprint::canonicalize`]. Statements are grouped by
    /// [`grouping_key`](Self::grouping_key), which also ignores case
    /// outside quotes (and, with
    /// [`normalize_literals`](crate::QueryHoundConfig::normalize_literals),
    /// literal values), so other statements in the group may differ from
    /// this one in those respects.
    pub canonical_statement: String,
    /// The key this group's statements share. See
    /// [`crate::fingerprint::grouping_key`]. It may change between
    /// QueryHound releases when grouping improves.
    pub grouping_key: String,
    /// The first raw (non-canonicalized) statement text observed for this
    /// group, kept for human-readable display.
    pub representative_statement: String,
    /// Where this group's statements were executed from: the names of the
    /// `tracing` spans between the scope and the query, outermost first,
    /// joined with `" > "` (for example `"list_users > load_orders"`).
    ///
    /// Each distinct path is listed once, in the order first seen, up to
    /// five paths. An empty string means a query ran directly in the
    /// scope's body, outside any other span. Only spans your code (or a
    /// library) creates appear here, for example with
    /// [`#[tracing::instrument]`](https://docs.rs/tracing/latest/tracing/attr.instrument.html):
    /// without them, every origin is empty. Spans work across threads, so
    /// this also works for drivers that run queries on their own thread,
    /// where a backtrace would only show the driver's code.
    pub origins: Vec<String>,
    /// How many times a statement with this canonical form was executed.
    pub executions: usize,
    /// The sum of the recorded execution durations, if SQLx reported
    /// durations for at least one execution in this group. With the
    /// `serde` feature, serialized as `total_elapsed_secs`, a number of
    /// seconds.
    #[cfg_attr(
        feature = "serde",
        serde(rename = "total_elapsed_secs", with = "duration_secs")
    )]
    pub total_elapsed: Option<Duration>,
    /// The longest single recorded execution duration in this group. With
    /// the `serde` feature, serialized as `maximum_elapsed_secs`, a number
    /// of seconds.
    #[cfg_attr(
        feature = "serde",
        serde(rename = "maximum_elapsed_secs", with = "duration_secs")
    )]
    pub maximum_elapsed: Option<Duration>,
    /// The sum of rows *returned* across all executions in this group, if
    /// SQLx reported row counts. Computed with saturating addition. See
    /// the [row-count semantics](#row-count-semantics) section above --
    /// this is never combined with
    /// [`total_rows_affected`](Self::total_rows_affected).
    pub total_rows_returned: Option<u64>,
    /// The sum of rows reported as *affected* across all executions in
    /// this group, if SQLx reported them. Computed with saturating
    /// addition. See the [row-count semantics](#row-count-semantics)
    /// section above -- this is driver-provided metadata, not evidence of
    /// an N+1 pattern, and is never combined with
    /// [`total_rows_returned`](Self::total_rows_returned).
    pub total_rows_affected: Option<u64>,
}

/// The result of running a [`QueryHound`](crate::QueryHound) scope.
///
/// A report is always produced, whether or not any violations were found.
/// Use [`QueryReport::assert_clean`] in tests, or
/// [`QueryReport::into_result`] when you want an [`Err`] instead of a
/// panic. Reports are only ever built by
/// [`ScopeBuilder::run`](crate::ScopeBuilder::run); the struct is
/// `#[non_exhaustive]` so new fields can be added without a breaking
/// change.
///
/// With the `serde` feature, reports (and the types in them) implement
/// `Serialize` and `Deserialize`; see
/// [Exporting reports](crate::guide::detection#exporting-reports).
///
/// # Examples
///
/// ```
/// use queryhound::QueryHound;
///
/// # async fn run() {
/// let (queryhound, _layer) = QueryHound::builder().build().unwrap();
/// let report = queryhound.scope("example").run(async {}).await.report;
///
/// assert!(report.is_clean());
/// report.assert_clean();
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub struct QueryReport {
    /// The human-readable name given to
    /// [`QueryHound::scope`](crate::QueryHound::scope).
    pub scope_name: String,
    /// The total number of queries observed in the scope, regardless of
    /// statement type or ignore rules. When the report is
    /// [`truncated`](Self::truncated), this still counts the queries that
    /// arrived after the limit and were therefore not analyzed.
    pub total_queries: usize,
    /// One entry per group of statements that was tracked (that
    /// is, not excluded by an ignore rule or by
    /// [`select_only`](crate::QueryHoundConfig::select_only)), ordered by
    /// [`executions`](QueryGroup::executions) descending, then by
    /// [`canonical_statement`](QueryGroup::canonical_statement) ascending.
    pub groups: Vec<QueryGroup>,
    /// Detected problems: [`NotObserved`](QueryViolation::NotObserved)
    /// first, then each [`RepeatedSelect`](QueryViolation::RepeatedSelect)
    /// by executions descending and grouping key ascending, then
    /// [`QueryBudgetExceeded`](QueryViolation::QueryBudgetExceeded), then
    /// [`AnalysisLimitReached`](QueryViolation::AnalysisLimitReached).
    pub violations: Vec<QueryViolation>,
    /// Repeated `SELECT`s a [`Baseline`](crate::Baseline) already knew
    /// about, moved out of [`violations`](Self::violations) by
    /// [`apply_baseline`](Self::apply_baseline). Empty unless a baseline
    /// was applied. They do not make the report unclean.
    pub baselined: Vec<QueryViolation>,
    /// `true` if the scope reached
    /// [`analysis_limit`](crate::QueryHoundConfig::analysis_limit) and
    /// stopped analyzing further queries. When `true`, `violations`
    /// contains a [`QueryViolation::AnalysisLimitReached`] entry and the
    /// report may not reflect every query the scope actually executed.
    pub truncated: bool,
    /// `true` if a [`QueryHoundLayer`](crate::QueryHoundLayer) of the
    /// scope's [`QueryHound`](crate::QueryHound) instance saw the scope
    /// start, so queries inside it could be attributed to it.
    ///
    /// `false` means the report is empty because nothing *could* be
    /// observed, not because the code ran no queries: the layer is not
    /// installed in the subscriber that was active (for example, it was
    /// installed with a thread-local `set_default` on another thread, or not
    /// at all), or a filter disabled QueryHound's `queryhound::scope` span.
    /// [`Display`](std::fmt::Display) then starts with a warning.
    ///
    /// With [`require_observation`](crate::QueryHoundConfig::require_observation)
    /// on, such a report also gets a [`QueryViolation::NotObserved`], so
    /// it is not [clean](Self::is_clean). Otherwise it is clean, and tests
    /// that must not pass vacuously should check this field.
    ///
    /// It cannot detect SQLx not emitting query events at all (for
    /// example, after `ConnectOptions::disable_statement_logging`); see
    /// the [setup guide](crate::guide::setup#keep-sqlx-statement-logging-on).
    pub observed: bool,
}

impl QueryReport {
    /// Returns `true` if no violations were detected. Violations moved to
    /// [`baselined`](Self::baselined) do not count.
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty()
    }

    /// The total number of queries observed in the scope. Equivalent to
    /// reading the [`total_queries`](Self::total_queries) field directly.
    pub fn total_queries(&self) -> usize {
        self.total_queries
    }

    /// The detected violations, if any.
    pub fn violations(&self) -> &[QueryViolation] {
        &self.violations
    }

    /// The tracked statement groups.
    pub fn groups(&self) -> &[QueryGroup] {
        &self.groups
    }

    /// Panics with a readable diagnostic if the report is not
    /// [clean](Self::is_clean).
    ///
    /// This is a test-assertion helper and is the one place in QueryHound's
    /// API that is expected to panic under normal use.
    ///
    /// # Panics
    ///
    /// Panics if [`is_clean`](Self::is_clean) returns `false`.
    pub fn assert_clean(&self) {
        if !self.is_clean() {
            panic!("{self}");
        }
    }

    /// Converts this report into a [`Result`], returning [`Err`] with a
    /// [`QueryViolationError`] if it is not [clean](Self::is_clean).
    pub fn into_result(self) -> Result<Self, QueryViolationError> {
        if self.is_clean() {
            Ok(self)
        } else {
            Err(QueryViolationError { report: self })
        }
    }

    /// Emits the report as a `WARN` event at target `queryhound::report`
    /// if it is not [clean](Self::is_clean), and does nothing otherwise.
    /// Returns whether it warned.
    ///
    /// Meant for applications, where a panic is not an option: the event
    /// goes wherever your subscriber sends logs. Its message is the full
    /// [`Display`](std::fmt::Display) text; its fields are `scope` (the
    /// scope name), `violations` (how many) and `total_queries`.
    ///
    /// # Examples
    ///
    /// ```
    /// use queryhound::QueryHound;
    ///
    /// # async fn handle_request() {}
    /// # async fn run() {
    /// let (queryhound, _layer) = QueryHound::builder().build().unwrap();
    /// let scoped = queryhound.scope("GET /users").run(handle_request()).await;
    /// scoped.report.warn_if_not_clean();
    /// # }
    /// ```
    pub fn warn_if_not_clean(&self) -> bool {
        if self.is_clean() {
            return false;
        }
        tracing::warn!(
            target: REPORT_TARGET,
            scope = %self.scope_name,
            violations = self.violations.len(),
            total_queries = self.total_queries,
            "{self}"
        );
        true
    }
}

#[cfg(feature = "json")]
#[cfg_attr(docsrs, doc(cfg(feature = "json")))]
impl QueryReport {
    /// The report as compact, single-line JSON, for logs and CI
    /// artifacts. Requires the `json` crate feature.
    ///
    /// The format is the report's `serde` serialization (the `json`
    /// feature turns on `serde`), described in
    /// [Exporting reports](crate::guide::detection#exporting-reports). To
    /// read a report back, use `serde_json::from_str` with the `serde`
    /// feature.
    ///
    /// # Examples
    ///
    /// ```
    /// use queryhound::QueryHound;
    ///
    /// # async fn run() {
    /// let (queryhound, _layer) = QueryHound::builder().build().unwrap();
    /// let report = queryhound.scope("GET /users").run(async {}).await.report;
    ///
    /// let json = report.to_json();
    /// assert!(json.starts_with(r#"{"scope_name":"GET /users","#));
    /// # }
    /// ```
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect(JSON_INFALLIBLE)
    }

    /// The report as indented, multi-line JSON, for reading. Otherwise the
    /// same as [`to_json`](Self::to_json).
    pub fn to_json_pretty(&self) -> String {
        serde_json::to_string_pretty(self).expect(JSON_INFALLIBLE)
    }
}

/// Why `to_json` cannot fail: a report holds only strings, integers,
/// finite floats (durations), options, lists and structs, all of which
/// JSON can represent; `serde_json` only fails on non-string map keys or a
/// failing custom `Serialize`, and a report has neither.
#[cfg(feature = "json")]
const JSON_INFALLIBLE: &str = "a QueryReport always serializes to JSON";

/// The `tracing` target of the events [`QueryReport::warn_if_not_clean`]
/// emits.
pub(crate) const REPORT_TARGET: &str = "queryhound::report";

impl fmt::Display for QueryReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let repeated_selects = self
            .violations
            .iter()
            .filter(|violation| violation.kind() == ViolationKind::RepeatedSelect)
            .count();
        if repeated_selects > 0 {
            writeln!(
                f,
                "queryhound detected {} probable N+1 {} in scope {:?}",
                repeated_selects,
                if repeated_selects == 1 {
                    "query"
                } else {
                    "queries"
                },
                self.scope_name
            )?;
        } else if self.violations.is_empty() {
            writeln!(
                f,
                "queryhound detected no probable N+1 queries in scope {:?}",
                self.scope_name
            )?;
        } else {
            // Only budget, limit or observation violations: not N+1
            // queries, but the report is still not clean.
            writeln!(
                f,
                "queryhound report for scope {:?} is not clean",
                self.scope_name
            )?;
        }
        writeln!(f)?;

        if !self.observed {
            writeln!(
                f,
                "warning: no QueryHoundLayer of this QueryHound instance saw this scope, so none of its queries could be recorded. Check that the layer is installed in the global default subscriber (not a thread-local default, and not after another global subscriber was already set), that it belongs to this QueryHound instance, and that no filter disables the `queryhound::scope` span."
            )?;
            writeln!(f)?;
        }

        for violation in &self.violations {
            match violation {
                QueryViolation::RepeatedSelect {
                    statement,
                    executions,
                    threshold,
                    origins,
                    ..
                } => {
                    writeln!(
                        f,
                        "Repeated SELECT executed {executions} times; configured threshold is {threshold}:"
                    )?;
                    writeln!(f)?;
                    writeln!(f, "{statement}")?;
                    write_origins(f, origins)?;
                }
                QueryViolation::QueryBudgetExceeded { queries, budget } => {
                    writeln!(
                        f,
                        "Query budget exceeded: the scope ran {queries} queries; its budget is {budget}."
                    )?;
                }
                QueryViolation::AnalysisLimitReached { analyzed, limit } => {
                    writeln!(
                        f,
                        "Analysis limit reached: only the first {analyzed} of {} queries were analyzed (configured limit: {limit}); the report is incomplete.",
                        self.total_queries
                    )?;
                }
                QueryViolation::NotObserved {} => {
                    writeln!(
                        f,
                        "Scope not observed: its report would be empty and clean without having checked anything. Install the QueryHoundLayer (see the warning above), or, if the layer is absent on purpose, build QueryHound with `.require_observation(false)`."
                    )?;
                }
            }
            writeln!(f)?;
        }

        if !self.baselined.is_empty() {
            writeln!(
                f,
                "{} known probable N+1 {} suppressed by the baseline.",
                self.baselined.len(),
                if self.baselined.len() == 1 {
                    "query"
                } else {
                    "queries"
                }
            )?;
            writeln!(f)?;
        }

        let repeated_statement_executions: usize = self
            .violations
            .iter()
            .map(|violation| match violation {
                QueryViolation::RepeatedSelect { executions, .. } => *executions,
                _ => 0,
            })
            .sum();

        writeln!(f, "Scope summary:")?;
        writeln!(f, "  total queries: {}", self.total_queries)?;
        writeln!(f, "  distinct statements: {}", self.groups.len())?;
        write!(
            f,
            "  repeated statement executions: {repeated_statement_executions}"
        )
    }
}

/// Writes the "Executed from" section of a violation, unless no query ran
/// inside a span (then every origin is empty and the section says
/// nothing useful).
fn write_origins(f: &mut fmt::Formatter<'_>, origins: &[String]) -> fmt::Result {
    if origins.iter().all(String::is_empty) {
        return Ok(());
    }
    writeln!(f)?;
    writeln!(f, "Executed from:")?;
    for origin in origins {
        if origin.is_empty() {
            writeln!(f, "  (the scope body)")?;
        } else {
            writeln!(f, "  {origin}")?;
        }
    }
    Ok(())
}

/// An error carrying a [`QueryReport`] that contains at least one
/// violation, produced by [`QueryReport::into_result`].
#[derive(Debug, Clone)]
pub struct QueryViolationError {
    report: QueryReport,
}

impl QueryViolationError {
    /// The report that produced this error.
    pub fn report(&self) -> &QueryReport {
        &self.report
    }

    /// Consumes the error, returning the underlying report.
    pub fn into_report(self) -> QueryReport {
        self.report
    }
}

impl fmt::Display for QueryViolationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.report)
    }
}

impl std::error::Error for QueryViolationError {}

/// Serializes an `Option<Duration>` as an optional number of seconds,
/// like SQLx's own `elapsed_secs` field.
#[cfg(feature = "serde")]
mod duration_secs {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(
        value: &Option<Duration>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(duration) => serializer.serialize_some(&duration.as_secs_f64()),
            None => serializer.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Duration>, D::Error> {
        Option::<f64>::deserialize(deserializer)?
            .map(|secs| Duration::try_from_secs_f64(secs).map_err(serde::de::Error::custom))
            .transpose()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn clean_report() -> QueryReport {
        QueryReport {
            scope_name: "example".to_owned(),
            total_queries: 1,
            groups: Vec::new(),
            violations: Vec::new(),
            baselined: Vec::new(),
            truncated: false,
            observed: true,
        }
    }

    pub(crate) fn repeated(statement: &str, executions: usize) -> QueryViolation {
        repeated_from(statement, executions, Vec::new())
    }

    fn repeated_from(statement: &str, executions: usize, origins: Vec<String>) -> QueryViolation {
        QueryViolation::RepeatedSelect {
            statement: statement.to_owned(),
            canonical_statement: statement.to_owned(),
            grouping_key: statement.to_lowercase(),
            executions,
            threshold: 3,
            origins,
        }
    }

    #[test]
    fn is_clean_true_without_violations() {
        assert!(clean_report().is_clean());
    }

    #[test]
    fn assert_clean_does_not_panic_when_clean() {
        clean_report().assert_clean();
    }

    #[test]
    #[should_panic(expected = "Repeated SELECT executed 4 times")]
    fn assert_clean_panics_with_report_details_when_dirty() {
        let mut report = clean_report();
        report.violations.push(repeated("SELECT 1", 4));
        report.assert_clean();
    }

    #[test]
    fn into_result_ok_when_clean() {
        assert!(clean_report().into_result().is_ok());
    }

    #[test]
    fn into_result_err_when_dirty() {
        let mut report = clean_report();
        report.violations.push(repeated("SELECT 1", 4));
        let err = report.into_result().unwrap_err();
        assert!(err.report().violations.len() == 1);
        assert!(err.to_string().contains("Repeated SELECT executed 4 times"));
    }

    #[test]
    fn kind_matches_the_variant() {
        assert_eq!(
            repeated("SELECT 1", 4).kind(),
            ViolationKind::RepeatedSelect
        );
        assert_eq!(
            QueryViolation::QueryBudgetExceeded {
                queries: 2,
                budget: 1
            }
            .kind(),
            ViolationKind::QueryBudgetExceeded
        );
        assert_eq!(
            QueryViolation::AnalysisLimitReached {
                analyzed: 1,
                limit: 1
            }
            .kind(),
            ViolationKind::AnalysisLimitReached
        );
        assert_eq!(
            QueryViolation::NotObserved {}.kind(),
            ViolationKind::NotObserved
        );
    }

    #[test]
    fn display_includes_scope_summary() {
        let report = clean_report();
        let text = report.to_string();
        assert!(text.contains("total queries: 1"));
        assert!(text.contains("distinct statements: 0"));
        assert!(text.contains("repeated statement executions: 0"));
    }

    #[test]
    fn display_reports_how_many_queries_a_truncated_scope_skipped() {
        let mut report = clean_report();
        report.total_queries = 12;
        report.truncated = true;
        report
            .violations
            .push(QueryViolation::AnalysisLimitReached {
                analyzed: 10,
                limit: 10,
            });
        assert!(
            report
                .to_string()
                .contains("only the first 10 of 12 queries were analyzed")
        );
    }

    #[test]
    fn display_lists_where_a_repeated_select_was_executed_from() {
        let mut report = clean_report();
        report.violations.push(repeated_from(
            "SELECT 1",
            4,
            vec!["list_users > load_orders".to_owned(), String::new()],
        ));
        let text = report.to_string();
        assert!(
            text.contains("Executed from:\n  list_users > load_orders\n  (the scope body)\n"),
            "{text}"
        );
    }

    #[test]
    fn display_omits_origins_when_no_query_ran_inside_a_span() {
        let mut report = clean_report();
        report
            .violations
            .push(repeated_from("SELECT 1", 4, vec![String::new()]));
        assert!(!report.to_string().contains("Executed from"));
    }

    #[test]
    fn display_explains_an_exceeded_query_budget() {
        let mut report = clean_report();
        report.total_queries = 5;
        report.violations.push(QueryViolation::QueryBudgetExceeded {
            queries: 5,
            budget: 3,
        });
        let text = report.to_string();
        assert!(
            text.starts_with("queryhound report for scope \"example\" is not clean"),
            "a budget violation is not an N+1 query: {text}"
        );
        assert!(text.contains("Query budget exceeded: the scope ran 5 queries; its budget is 3."));
    }

    #[test]
    fn display_header_counts_only_repeated_selects() {
        let mut report = clean_report();
        report.violations.push(repeated("SELECT 1", 4));
        report.violations.push(QueryViolation::QueryBudgetExceeded {
            queries: 6,
            budget: 3,
        });
        assert!(
            report
                .to_string()
                .contains("detected 1 probable N+1 query in")
        );
    }

    #[test]
    fn display_warns_when_the_scope_was_not_observed() {
        let mut report = clean_report();
        assert!(!report.to_string().contains("warning:"));
        report.observed = false;
        assert!(
            report
                .to_string()
                .contains("warning: no QueryHoundLayer of this QueryHound instance saw this scope")
        );
    }

    #[test]
    fn display_explains_a_not_observed_violation() {
        let mut report = clean_report();
        report.observed = false;
        report.violations.push(QueryViolation::NotObserved {});
        let text = report.to_string();
        assert!(text.starts_with("queryhound report for scope \"example\" is not clean"));
        assert!(text.contains("Scope not observed:"));
        assert!(text.contains(".require_observation(false)"));
    }

    #[test]
    fn display_counts_baselined_violations() {
        let mut report = clean_report();
        report.baselined.push(repeated("SELECT 1", 4));
        let text = report.to_string();
        assert!(text.starts_with("queryhound detected no probable N+1 queries"));
        assert!(text.contains("1 known probable N+1 query suppressed by the baseline."));
    }

    #[test]
    fn display_pluralizes_violation_count() {
        let mut report = clean_report();
        report.violations.push(repeated("SELECT 1", 4));
        report.violations.push(repeated("SELECT 2", 5));
        assert!(report.to_string().contains("2 probable N+1 queries"));
    }

    #[test]
    fn warn_if_not_clean_only_warns_for_unclean_reports() {
        assert!(!clean_report().warn_if_not_clean());
        let mut report = clean_report();
        report.violations.push(repeated("SELECT 1", 4));
        assert!(report.warn_if_not_clean());
    }

    #[cfg(feature = "serde")]
    #[test]
    fn reports_round_trip_through_json() {
        let mut report = clean_report();
        report.groups.push(QueryGroup {
            canonical_statement: "SELECT 1".to_owned(),
            grouping_key: "select 1".to_owned(),
            representative_statement: "SELECT 1".to_owned(),
            origins: vec![String::new()],
            executions: 4,
            total_elapsed: Some(Duration::from_millis(1500)),
            maximum_elapsed: None,
            total_rows_returned: Some(4),
            total_rows_affected: None,
        });
        report.violations.push(repeated("SELECT 1", 4));
        report.violations.push(QueryViolation::NotObserved {});

        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["violations"][0]["kind"], "repeated_select");
        assert_eq!(json["violations"][0]["executions"], 4);
        assert_eq!(json["violations"][1]["kind"], "not_observed");
        assert_eq!(json["groups"][0]["total_elapsed_secs"], 1.5);
        assert!(json["groups"][0]["maximum_elapsed_secs"].is_null());

        let back: QueryReport = serde_json::from_value(json).unwrap();
        assert_eq!(back, report);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn negative_durations_are_rejected_when_deserializing() {
        let mut json = serde_json::to_value(clean_report()).unwrap();
        json["groups"] = serde_json::json!([{
            "canonical_statement": "SELECT 1",
            "grouping_key": "select 1",
            "representative_statement": "SELECT 1",
            "origins": [],
            "executions": 1,
            "total_elapsed_secs": -1.0,
            "maximum_elapsed_secs": null,
            "total_rows_returned": null,
            "total_rows_affected": null
        }]);
        assert!(serde_json::from_value::<QueryReport>(json).is_err());
    }

    #[cfg(feature = "json")]
    #[test]
    fn to_json_matches_the_serde_serialization() {
        let mut report = clean_report();
        report.violations.push(repeated("SELECT 1", 4));

        let compact = report.to_json();
        assert!(!compact.contains('\n'));
        let pretty = report.to_json_pretty();
        assert!(pretty.contains('\n'));

        let expected = serde_json::to_value(&report).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&compact).unwrap(),
            expected
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&pretty).unwrap(),
            expected
        );
        assert_eq!(
            serde_json::from_str::<QueryReport>(&compact).unwrap(),
            report
        );
    }
}
