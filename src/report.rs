//! Structured reports produced by a QueryHound [scope](crate::QueryHound::scope).

use std::fmt;
use std::time::Duration;

/// The kind of problem a [`QueryViolation`] describes.
///
/// Marked `#[non_exhaustive]`: future releases may add new kinds of
/// violation, so `match`es on it outside this crate need a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ViolationKind {
    /// A statement classified as a `SELECT` (or a read-only `WITH ...
    /// SELECT`) was executed more times than
    /// [`repetition_threshold`](crate::QueryHoundConfig::repetition_threshold)
    /// allows.
    RepeatedSelect,
    /// The scope recorded
    /// [`maximum_queries_per_scope`](crate::QueryHoundConfig::maximum_queries_per_scope)
    /// queries and stopped collecting further ones. The report built from
    /// this scope is [`truncated`](QueryReport::truncated).
    QueryLimitExceeded,
}

/// A single detected problem within a scope.
///
/// Only QueryHound constructs these; the struct is `#[non_exhaustive]` so
/// new fields can be added without a breaking change.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct QueryViolation {
    /// The kind of problem detected.
    pub kind: ViolationKind,
    /// The statement text associated with the violation, in its original
    /// (non-canonicalized) form, suitable for display.
    pub statement: String,
    /// How many times the statement was executed (for
    /// [`ViolationKind::QueryLimitExceeded`], this is the number of
    /// queries recorded, and therefore analyzed, before the limit was
    /// reached; [`QueryReport::total_queries`] holds the real total).
    pub executions: usize,
    /// The configured limit that was exceeded.
    pub threshold: usize,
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
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct QueryGroup {
    /// The canonical form of the statement, used as the grouping key. See
    /// [`crate::fingerprint::canonicalize`].
    pub canonical_statement: String,
    /// The first raw (non-canonicalized) statement text observed for this
    /// group, kept for human-readable display.
    pub representative_statement: String,
    /// How many times a statement with this canonical form was executed.
    pub executions: usize,
    /// The sum of the recorded execution durations, if SQLx reported
    /// durations for at least one execution in this group.
    pub total_elapsed: Option<Duration>,
    /// The longest single recorded execution duration in this group.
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
#[derive(Debug, Clone)]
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
    /// One entry per distinct canonical statement that was tracked (that
    /// is, not excluded by an ignore rule or by
    /// [`select_only`](crate::QueryHoundConfig::select_only)), ordered by
    /// [`executions`](QueryGroup::executions) descending, then by
    /// [`canonical_statement`](QueryGroup::canonical_statement) ascending.
    pub groups: Vec<QueryGroup>,
    /// Detected problems, ordered by
    /// [`executions`](QueryViolation::executions) descending, then by the
    /// associated canonical statement ascending.
    pub violations: Vec<QueryViolation>,
    /// `true` if the scope reached
    /// [`maximum_queries_per_scope`](crate::QueryHoundConfig::maximum_queries_per_scope)
    /// and stopped recording further queries. When `true`, `violations`
    /// contains a [`ViolationKind::QueryLimitExceeded`] entry and the
    /// report may not reflect every query the scope actually executed.
    pub truncated: bool,
}

impl QueryReport {
    /// Returns `true` if no violations were detected.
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
}

impl fmt::Display for QueryReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.violations.is_empty() {
            writeln!(
                f,
                "queryhound detected no probable N+1 queries in scope {:?}",
                self.scope_name
            )?;
        } else {
            writeln!(
                f,
                "queryhound detected {} probable N+1 {} in scope {:?}",
                self.violations.len(),
                if self.violations.len() == 1 {
                    "query"
                } else {
                    "queries"
                },
                self.scope_name
            )?;
        }
        writeln!(f)?;

        for violation in &self.violations {
            match violation.kind {
                ViolationKind::RepeatedSelect => {
                    writeln!(
                        f,
                        "Repeated SELECT executed {} times; configured threshold is {}:",
                        violation.executions, violation.threshold
                    )?;
                    writeln!(f)?;
                    writeln!(f, "{}", violation.statement)?;
                }
                ViolationKind::QueryLimitExceeded => {
                    writeln!(
                        f,
                        "Query limit exceeded: only the first {} of {} queries were analyzed (configured maximum: {}); the report is incomplete.",
                        violation.executions, self.total_queries, violation.threshold
                    )?;
                }
            }
            writeln!(f)?;
        }

        let repeated_statement_executions: usize = self
            .violations
            .iter()
            .filter(|violation| violation.kind == ViolationKind::RepeatedSelect)
            .map(|violation| violation.executions)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn clean_report() -> QueryReport {
        QueryReport {
            scope_name: "example".to_owned(),
            total_queries: 1,
            groups: Vec::new(),
            violations: Vec::new(),
            truncated: false,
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
        report.violations.push(QueryViolation {
            kind: ViolationKind::RepeatedSelect,
            statement: "SELECT 1".to_owned(),
            executions: 4,
            threshold: 3,
        });
        report.assert_clean();
    }

    #[test]
    fn into_result_ok_when_clean() {
        assert!(clean_report().into_result().is_ok());
    }

    #[test]
    fn into_result_err_when_dirty() {
        let mut report = clean_report();
        report.violations.push(QueryViolation {
            kind: ViolationKind::RepeatedSelect,
            statement: "SELECT 1".to_owned(),
            executions: 4,
            threshold: 3,
        });
        let err = report.into_result().unwrap_err();
        assert!(err.report().violations.len() == 1);
        assert!(err.to_string().contains("Repeated SELECT executed 4 times"));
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
        report.violations.push(QueryViolation {
            kind: ViolationKind::QueryLimitExceeded,
            statement: String::new(),
            executions: 10,
            threshold: 10,
        });
        assert!(
            report
                .to_string()
                .contains("only the first 10 of 12 queries were analyzed")
        );
    }

    #[test]
    fn display_pluralizes_violation_count() {
        let mut report = clean_report();
        report.violations.push(QueryViolation {
            kind: ViolationKind::RepeatedSelect,
            statement: "SELECT 1".to_owned(),
            executions: 4,
            threshold: 3,
        });
        report.violations.push(QueryViolation {
            kind: ViolationKind::RepeatedSelect,
            statement: "SELECT 2".to_owned(),
            executions: 5,
            threshold: 3,
        });
        assert!(report.to_string().contains("2 probable N+1 queries"));
    }
}
