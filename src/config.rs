//! Configuration for a [`QueryHound`](crate::QueryHound) instance.

use crate::layer::QueryHoundLayer;
use crate::scope::{QueryHound, ScopeRegistry};
use std::sync::Arc;

/// A compiled regex ignore pattern, paired with the source text it was
/// compiled from.
///
/// Obtained through [`QueryHoundConfig::ignored_regex_patterns`]. Requires
/// the `regex` crate feature.
///
/// # Equality
///
/// [`regex::Regex`] itself has no [`PartialEq`] impl (comparing compiled
/// automatons is not meaningful), so equality here compares only the
/// original [`pattern`](Self::pattern) text, matching how
/// [`QueryHoundConfig::ignored_patterns`] is compared.
#[cfg(feature = "regex")]
#[cfg_attr(docsrs, doc(cfg(feature = "regex")))]
#[derive(Debug, Clone)]
pub struct IgnoredRegexPattern {
    pub(crate) pattern: String,
    pub(crate) regex: regex::Regex,
}

#[cfg(feature = "regex")]
impl IgnoredRegexPattern {
    /// The original regex source text this pattern was compiled from.
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// The compiled regex.
    pub fn regex(&self) -> &regex::Regex {
        &self.regex
    }
}

#[cfg(feature = "regex")]
impl PartialEq for IgnoredRegexPattern {
    fn eq(&self, other: &Self) -> bool {
        self.pattern == other.pattern
    }
}

#[cfg(feature = "regex")]
impl Eq for IgnoredRegexPattern {}

/// Configuration controlling how QueryHound groups queries and decides
/// whether a group is a violation.
///
/// Every field has a sensible default (see [`Default`]); most applications
/// only need to adjust [`repetition_threshold`](Self::repetition_threshold)
/// or add a handful of [`ignored_patterns`](Self::ignored_patterns).
///
/// Construct one through [`QueryHound::builder`], which validates the
/// configuration before any [`QueryHound`] or [`QueryHoundLayer`] is built,
/// and read it back through [`QueryHound::config`].
///
/// The struct is `#[non_exhaustive]`, so it cannot be built with a struct
/// literal outside this crate. Besides leaving room for new options, this
/// keeps the `regex` feature additive: the
/// [`ignored_regex_patterns`](Self::ignored_regex_patterns) field only
/// exists when that feature is enabled, and since no downstream code can
/// spell out the full list of fields, another crate in the dependency graph
/// turning the feature on can never break yours.
///
/// # Examples
///
/// ```
/// use queryhound::QueryHoundConfig;
///
/// let config = QueryHoundConfig::default();
/// assert_eq!(config.repetition_threshold, 3);
/// assert!(config.select_only);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryHoundConfig {
    /// A statement group is a violation once it has been executed more
    /// than this many times. Must be at least `1`.
    ///
    /// For example, with a threshold of `3`: one or three executions are
    /// clean, four executions are a violation.
    pub repetition_threshold: usize,
    /// When `true` (the default), only statements classified as `SELECT`
    /// (see [`crate::fingerprint`]) are tracked in
    /// [`QueryReport::groups`](crate::QueryReport::groups) and eligible
    /// for violations. When `false`, every statement type is tracked in
    /// `groups` for visibility, but only `SELECT`-classified statements
    /// can ever produce a [`RepeatedSelect`](crate::ViolationKind::RepeatedSelect)
    /// violation: repeated-statement detection is a
    /// SELECT-only heuristic regardless of this flag.
    pub select_only: bool,
    /// When `true`, string and numeric literals are replaced by `?` before
    /// statements are grouped, so statements that interpolate different
    /// values into the SQL text (`WHERE id = 1`, `WHERE id = 2`, ...) count
    /// as one repeated statement. `false` by default: with bound parameters
    /// (`$1`, `?`), which SQLx applications should use anyway, the
    /// statement text never contains the values and this is not needed.
    ///
    /// Only grouping changes: reports still show each group's canonical
    /// statement with its literals, and ignore patterns are still matched
    /// against the canonical form. Lists of different lengths
    /// (`IN (1, 2)` and `IN (1, 2, 3)`) are still different groups.
    pub normalize_literals: bool,
    /// Statements whose canonical form contains any of these substrings
    /// are excluded entirely from grouping, tracking, and violations
    /// (though they still count toward
    /// [`QueryReport::total_queries`](crate::QueryReport::total_queries)).
    pub ignored_patterns: Vec<String>,
    /// Statements whose canonical form matches any of these compiled
    /// regexes are excluded entirely from grouping, tracking, and
    /// violations, exactly like [`ignored_patterns`](Self::ignored_patterns)
    /// but with regex matching instead of a plain substring search.
    ///
    /// Requires the `regex` crate feature. Populated via
    /// [`QueryHoundBuilder::ignore_statement_regex`], which compiles and
    /// validates each pattern once, in `.build()`.
    #[cfg(feature = "regex")]
    #[cfg_attr(docsrs, doc(cfg(feature = "regex")))]
    pub ignored_regex_patterns: Vec<IgnoredRegexPattern>,
    /// The maximum number of queries analyzed per scope. Must be at least
    /// `1`. Once reached, further queries in that scope are only counted
    /// in [`QueryReport::total_queries`](crate::QueryReport::total_queries);
    /// see [`crate::ViolationKind::QueryLimitExceeded`].
    pub maximum_queries_per_scope: usize,
    /// The most queries a scope may run before it is reported, or `None`
    /// (the default) for no budget. When a scope runs *more* than this
    /// many queries, its report gets a
    /// [`QueryBudgetExceeded`](crate::ViolationKind::QueryBudgetExceeded)
    /// violation.
    ///
    /// Every query counts, the same ones
    /// [`QueryReport::total_queries`](crate::QueryReport::total_queries)
    /// counts: statements of any type, ignored ones, and ones past
    /// [`maximum_queries_per_scope`](Self::maximum_queries_per_scope). A
    /// budget of `0` means the scope must not run any query.
    ///
    /// Unlike the repetition heuristic, a budget catches *any* growth in
    /// the number of queries, which makes it a useful regression test for
    /// an endpoint: "listing users takes at most 3 queries". It is usually
    /// set per scope, with [`ScopeBuilder::query_budget`](crate::ScopeBuilder::query_budget).
    pub query_budget: Option<usize>,
}

impl Default for QueryHoundConfig {
    fn default() -> Self {
        Self {
            repetition_threshold: 3,
            select_only: true,
            normalize_literals: false,
            ignored_patterns: Vec::new(),
            #[cfg(feature = "regex")]
            ignored_regex_patterns: Vec::new(),
            maximum_queries_per_scope: 10_000,
            query_budget: None,
        }
    }
}

/// An invalid [`QueryHoundConfig`] was supplied to [`QueryHoundBuilder::build`].
///
/// Marked `#[non_exhaustive]`: future releases may add new validation
/// errors, so `match`es on it outside this crate need a wildcard arm.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// [`QueryHoundConfig::repetition_threshold`] was `0`.
    #[error("repetition_threshold must be at least 1, got 0")]
    ZeroRepetitionThreshold,
    /// [`QueryHoundConfig::maximum_queries_per_scope`] was `0`.
    #[error("maximum_queries_per_scope must be at least 1, got 0")]
    ZeroMaximumQueriesPerScope,
    /// A pattern passed to
    /// [`QueryHoundBuilder::ignore_statement_regex`] failed to compile.
    #[cfg(feature = "regex")]
    #[cfg_attr(docsrs, doc(cfg(feature = "regex")))]
    #[error("invalid ignore regex {pattern:?}: {message}")]
    InvalidIgnoreRegex {
        /// The regex source text that failed to compile.
        pattern: String,
        /// The compiler's error message.
        message: String,
    },
}

/// Builds a [`QueryHound`] and its matching [`QueryHoundLayer`].
///
/// Obtain one through [`QueryHound::builder`].
///
/// # Examples
///
/// ```
/// use queryhound::QueryHound;
///
/// let (queryhound, _layer) = QueryHound::builder()
///     .repetition_threshold(3)
///     .select_only(true)
///     .ignore_statement("SELECT pg_advisory_lock")
///     .maximum_queries_per_scope(10_000)
///     .build()
///     .expect("default configuration is always valid");
/// # let _ = queryhound;
/// ```
#[derive(Debug, Clone, Default)]
pub struct QueryHoundBuilder {
    config: QueryHoundConfig,
    /// Regex source patterns queued by [`QueryHoundBuilder::ignore_statement_regex`],
    /// compiled and validated only in [`QueryHoundBuilder::build`], consistent
    /// with every other validation this builder performs.
    #[cfg(feature = "regex")]
    pending_regex_patterns: Vec<String>,
}

impl QueryHoundBuilder {
    /// Sets [`QueryHoundConfig::repetition_threshold`].
    pub fn repetition_threshold(mut self, threshold: usize) -> Self {
        self.config.repetition_threshold = threshold;
        self
    }

    /// Sets [`QueryHoundConfig::select_only`].
    pub fn select_only(mut self, select_only: bool) -> Self {
        self.config.select_only = select_only;
        self
    }

    /// Sets [`QueryHoundConfig::normalize_literals`].
    pub fn normalize_literals(mut self, normalize_literals: bool) -> Self {
        self.config.normalize_literals = normalize_literals;
        self
    }

    /// Adds a substring pattern to [`QueryHoundConfig::ignored_patterns`].
    ///
    /// The pattern is matched against the *canonical* form of each
    /// statement (see [`crate::fingerprint::canonicalize`]); any statement
    /// whose canonical form contains the pattern is ignored.
    pub fn ignore_statement(mut self, pattern: impl Into<String>) -> Self {
        self.config.ignored_patterns.push(pattern.into());
        self
    }

    /// Queues a regex pattern to be compiled into
    /// [`QueryHoundConfig::ignored_regex_patterns`].
    ///
    /// Like [`ignore_statement`](Self::ignore_statement), the pattern is
    /// matched against the *canonical* form of each statement (see
    /// [`crate::fingerprint::canonicalize`]); any statement whose canonical
    /// form matches the regex anywhere (not only at the start) is ignored.
    ///
    /// The pattern is not compiled here -- an invalid regex is only
    /// reported once, as a [`ConfigError::InvalidIgnoreRegex`], from
    /// [`build`](Self::build), consistent with every other validation this
    /// builder performs.
    ///
    /// Requires the `regex` crate feature.
    #[cfg(feature = "regex")]
    #[cfg_attr(docsrs, doc(cfg(feature = "regex")))]
    pub fn ignore_statement_regex(mut self, pattern: impl Into<String>) -> Self {
        self.pending_regex_patterns.push(pattern.into());
        self
    }

    /// Sets [`QueryHoundConfig::query_budget`] for every scope started
    /// from the resulting handle. A scope can set its own with
    /// [`ScopeBuilder::query_budget`](crate::ScopeBuilder::query_budget).
    pub fn query_budget(mut self, budget: usize) -> Self {
        self.config.query_budget = Some(budget);
        self
    }

    /// Sets [`QueryHoundConfig::maximum_queries_per_scope`].
    pub fn maximum_queries_per_scope(mut self, maximum: usize) -> Self {
        self.config.maximum_queries_per_scope = maximum;
        self
    }

    /// Validates the configuration and builds a [`QueryHound`] handle
    /// together with the [`QueryHoundLayer`] that must be installed in a
    /// `tracing_subscriber::Registry` for that handle to observe any
    /// queries.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if
    /// [`repetition_threshold`](QueryHoundConfig::repetition_threshold) or
    /// [`maximum_queries_per_scope`](QueryHoundConfig::maximum_queries_per_scope)
    /// is `0`, or (with the `regex` feature) if a pattern passed to
    /// [`ignore_statement_regex`](Self::ignore_statement_regex) fails to
    /// compile.
    pub fn build(self) -> Result<(QueryHound, QueryHoundLayer), ConfigError> {
        if self.config.repetition_threshold == 0 {
            return Err(ConfigError::ZeroRepetitionThreshold);
        }
        if self.config.maximum_queries_per_scope == 0 {
            return Err(ConfigError::ZeroMaximumQueriesPerScope);
        }

        #[cfg(feature = "regex")]
        let config = {
            let mut config = self.config;
            for pattern in self.pending_regex_patterns {
                let regex = regex::Regex::new(&pattern).map_err(|source| {
                    ConfigError::InvalidIgnoreRegex {
                        pattern: pattern.clone(),
                        message: source.to_string(),
                    }
                })?;
                config
                    .ignored_regex_patterns
                    .push(IgnoredRegexPattern { pattern, regex });
            }
            config
        };
        #[cfg(not(feature = "regex"))]
        let config = self.config;

        let registry = Arc::new(ScopeRegistry::new());
        let queryhound = QueryHound::new(Arc::clone(&registry), config);
        let layer = QueryHoundLayer::new(registry);
        Ok((queryhound, layer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_documented_values() {
        let config = QueryHoundConfig::default();
        assert_eq!(config.repetition_threshold, 3);
        assert!(config.select_only);
        assert!(!config.normalize_literals);
        assert!(config.ignored_patterns.is_empty());
        assert_eq!(config.maximum_queries_per_scope, 10_000);
        assert_eq!(config.query_budget, None);
    }

    #[test]
    fn builder_rejects_zero_repetition_threshold() {
        let result = QueryHound::builder().repetition_threshold(0).build();
        assert_eq!(result.unwrap_err(), ConfigError::ZeroRepetitionThreshold);
    }

    #[test]
    fn builder_rejects_zero_maximum_queries_per_scope() {
        let result = QueryHound::builder().maximum_queries_per_scope(0).build();
        assert_eq!(result.unwrap_err(), ConfigError::ZeroMaximumQueriesPerScope);
    }

    #[test]
    fn builder_accepts_valid_configuration() {
        let result = QueryHound::builder()
            .repetition_threshold(5)
            .select_only(false)
            .normalize_literals(true)
            .ignore_statement("SELECT pg_advisory_lock")
            .maximum_queries_per_scope(100)
            .build();
        assert!(result.is_ok());
    }

    #[cfg(feature = "regex")]
    #[test]
    fn builder_compiles_valid_regex_ignore_patterns() {
        let (queryhound, _layer) = QueryHound::builder()
            .ignore_statement_regex(r"^SELECT pg_advisory_lock\(\d+\)$")
            .build()
            .expect("valid regex should compile");
        assert_eq!(queryhound.config().ignored_regex_patterns.len(), 1);
        assert_eq!(
            queryhound.config().ignored_regex_patterns[0].pattern(),
            r"^SELECT pg_advisory_lock\(\d+\)$"
        );
    }

    #[cfg(feature = "regex")]
    #[test]
    fn builder_rejects_invalid_regex_ignore_pattern() {
        let result = QueryHound::builder()
            .ignore_statement_regex("(unclosed")
            .build();
        match result.unwrap_err() {
            ConfigError::InvalidIgnoreRegex { pattern, .. } => {
                assert_eq!(pattern, "(unclosed");
            }
            other => panic!("expected InvalidIgnoreRegex, got {other:?}"),
        }
    }
}
