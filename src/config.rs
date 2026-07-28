//! Configuration for a [`QueryHound`](crate::QueryHound) instance.

use crate::layer::QueryHoundLayer;
use crate::scope::{QueryHound, ScopeRegistry};
use std::sync::Arc;

/// Configuration controlling how QueryHound groups queries and decides
/// whether a group is a violation.
///
/// Every field has a sensible default (see [`Default`]); most applications
/// only need to adjust [`repetition_threshold`](Self::repetition_threshold)
/// or add a handful of [`ignored_patterns`](Self::ignored_patterns).
///
/// Construct one through [`QueryHound::builder`], which validates the
/// configuration before any [`QueryHound`] or [`QueryHoundLayer`] is built.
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
    /// violation: repeated-statement detection in this MVP is a
    /// SELECT-only heuristic regardless of this flag.
    pub select_only: bool,
    /// Statements whose canonical form contains any of these substrings
    /// are excluded entirely from grouping, tracking, and violations
    /// (though they still count toward
    /// [`QueryReport::total_queries`](crate::QueryReport::total_queries)).
    pub ignored_patterns: Vec<String>,
    /// The maximum number of queries collected per scope. Must be at
    /// least `1`. Once reached, further queries in that scope are not
    /// recorded; see [`crate::ViolationKind::QueryLimitExceeded`].
    pub maximum_queries_per_scope: usize,
}

impl Default for QueryHoundConfig {
    fn default() -> Self {
        Self {
            repetition_threshold: 3,
            select_only: true,
            ignored_patterns: Vec::new(),
            maximum_queries_per_scope: 10_000,
        }
    }
}

/// An invalid [`QueryHoundConfig`] was supplied to [`QueryHoundBuilder::build`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// [`QueryHoundConfig::repetition_threshold`] was `0`.
    #[error("repetition_threshold must be at least 1, got 0")]
    ZeroRepetitionThreshold,
    /// [`QueryHoundConfig::maximum_queries_per_scope`] was `0`.
    #[error("maximum_queries_per_scope must be at least 1, got 0")]
    ZeroMaximumQueriesPerScope,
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

    /// Adds a substring pattern to [`QueryHoundConfig::ignored_patterns`].
    ///
    /// The pattern is matched against the *canonical* form of each
    /// statement (see [`crate::fingerprint::canonicalize`]); any statement
    /// whose canonical form contains the pattern is ignored.
    pub fn ignore_statement(mut self, pattern: impl Into<String>) -> Self {
        self.config.ignored_patterns.push(pattern.into());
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
    /// is `0`.
    pub fn build(self) -> Result<(QueryHound, QueryHoundLayer), ConfigError> {
        if self.config.repetition_threshold == 0 {
            return Err(ConfigError::ZeroRepetitionThreshold);
        }
        if self.config.maximum_queries_per_scope == 0 {
            return Err(ConfigError::ZeroMaximumQueriesPerScope);
        }

        let registry = Arc::new(ScopeRegistry::new());
        let queryhound = QueryHound::new(Arc::clone(&registry), self.config);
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
        assert!(config.ignored_patterns.is_empty());
        assert_eq!(config.maximum_queries_per_scope, 10_000);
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
            .ignore_statement("SELECT pg_advisory_lock")
            .maximum_queries_per_scope(100)
            .build();
        assert!(result.is_ok());
    }
}
