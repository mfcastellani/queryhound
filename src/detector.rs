//! Grouping and violation detection.
//!
//! This module is intentionally free of any dependency on `tracing`: it
//! operates purely on [`QueryEvent`] values, which makes it possible to
//! test every detection rule without constructing a single tracing event.

use std::collections::HashMap;
use std::time::Duration;

use crate::config::QueryHoundConfig;
use crate::event::QueryEvent;
use crate::fingerprint::{self, StatementKind};
use crate::report::{QueryGroup, QueryReport, QueryViolation};

#[cfg(feature = "regex")]
fn is_ignored_by_regex(config: &QueryHoundConfig, canonical: &str) -> bool {
    config
        .ignored_regex_patterns
        .iter()
        .any(|pattern| pattern.regex().is_match(canonical))
}

#[cfg(not(feature = "regex"))]
fn is_ignored_by_regex(_config: &QueryHoundConfig, _canonical: &str) -> bool {
    false
}

/// How many distinct [origins](crate::QueryGroup::origins) a group keeps.
pub(crate) const MAXIMUM_ORIGINS_PER_GROUP: usize = 5;

struct Accumulator {
    /// The canonical form of the group's first statement.
    canonical_statement: String,
    /// Distinct span paths the group's statements ran from, in the order
    /// first seen, at most [`MAXIMUM_ORIGINS_PER_GROUP`].
    origins: Vec<Vec<&'static str>>,
    representative_statement: String,
    executions: usize,
    total_elapsed: Option<Duration>,
    maximum_elapsed: Option<Duration>,
    total_rows_returned: Option<u64>,
    total_rows_affected: Option<u64>,
    kind: StatementKind,
}

impl Accumulator {
    fn add(&mut self, event: &QueryEvent, origin: &[&'static str]) {
        self.executions += 1;

        if self.origins.len() < MAXIMUM_ORIGINS_PER_GROUP
            && !self.origins.iter().any(|known| known.as_slice() == origin)
        {
            self.origins.push(origin.to_vec());
        }

        if let Some(elapsed) = event.elapsed {
            // Saturating: `Duration + Duration` panics on overflow, and this
            // runs inside the layer, on the application's query path.
            self.total_elapsed = Some(
                self.total_elapsed
                    .unwrap_or_default()
                    .saturating_add(elapsed),
            );
            self.maximum_elapsed = Some(match self.maximum_elapsed {
                Some(current_max) => current_max.max(elapsed),
                None => elapsed,
            });
        }

        if let Some(rows) = event.rows_returned {
            self.total_rows_returned =
                Some(self.total_rows_returned.unwrap_or(0).saturating_add(rows));
        }
        if let Some(rows) = event.rows_affected {
            self.total_rows_affected =
                Some(self.total_rows_affected.unwrap_or(0).saturating_add(rows));
        }
    }
}

/// Groups one scope's queries incrementally, as they are recorded.
///
/// Memory grows with the number of *distinct* canonical statements, not
/// with the number of queries: a scope that runs the same `SELECT` ten
/// thousand times keeps one group with a counter, not ten thousand copies
/// of the statement text.
pub(crate) struct Aggregator {
    /// Queries accepted for analysis (ignored or filtered ones included).
    analyzed: usize,
    /// Queries observed after [`QueryHoundConfig::analysis_limit`]
    /// was reached and therefore not analyzed. Non-zero means truncated.
    dropped: usize,
    /// Keyed by [`fingerprint::grouping_key`].
    groups: HashMap<String, Accumulator>,
    /// Whether a layer of this scope's `QueryHound` instance saw the
    /// scope's span; see [`QueryReport::observed`].
    observed: bool,
}

impl Aggregator {
    pub(crate) fn new() -> Self {
        Self {
            analyzed: 0,
            dropped: 0,
            groups: HashMap::new(),
            observed: false,
        }
    }

    /// Records that a layer of this scope's instance saw the scope's span.
    pub(crate) fn mark_observed(&mut self) {
        self.observed = true;
    }

    /// Analyzes `event`, executed from `origin` (span names, outermost
    /// first), against `config`, unless the scope has already reached its
    /// query limit, in which case it is only counted.
    pub(crate) fn record(
        &mut self,
        config: &QueryHoundConfig,
        event: QueryEvent,
        origin: &[&'static str],
    ) {
        if self.analyzed >= config.analysis_limit {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        self.analyzed += 1;

        let canonical = fingerprint::canonicalize(&event.statement);

        let is_ignored = config
            .ignored_patterns
            .iter()
            .any(|pattern| canonical.contains(pattern.as_str()))
            || is_ignored_by_regex(config, &canonical);
        if is_ignored {
            return;
        }

        let key = fingerprint::grouping_key_of_canonical(&canonical, config.normalize_literals);
        if let Some(accumulator) = self.groups.get_mut(&key) {
            accumulator.add(&event, origin);
            return;
        }

        let kind = fingerprint::classify_statement(&canonical);
        if config.select_only && kind != StatementKind::Select {
            return;
        }

        let mut accumulator = Accumulator {
            canonical_statement: canonical,
            origins: Vec::new(),
            representative_statement: String::new(),
            executions: 0,
            total_elapsed: None,
            maximum_elapsed: None,
            total_rows_returned: None,
            total_rows_affected: None,
            kind,
        };
        accumulator.add(&event, origin);
        accumulator.representative_statement = event.statement;
        self.groups.insert(key, accumulator);
    }

    #[cfg(test)]
    pub(crate) fn analyzed(&self) -> usize {
        self.analyzed
    }

    #[cfg(test)]
    pub(crate) fn dropped(&self) -> usize {
        self.dropped
    }

    /// Builds the scope's [`QueryReport`] from everything recorded so far.
    ///
    /// Groups and violations are sorted (see [`QueryReport::groups`] and
    /// [`QueryReport::violations`]), so the report does not depend on the
    /// order queries were recorded in.
    pub(crate) fn into_report(self, scope_name: String, config: &QueryHoundConfig) -> QueryReport {
        let truncated = self.dropped > 0;
        let total_queries = self.analyzed.saturating_add(self.dropped);

        let mut groups: Vec<(QueryGroup, StatementKind)> = self
            .groups
            .into_iter()
            .map(|(grouping_key, accumulator)| {
                let group = QueryGroup {
                    origins: format_origins(&accumulator.origins),
                    canonical_statement: accumulator.canonical_statement,
                    grouping_key,
                    representative_statement: accumulator.representative_statement,
                    executions: accumulator.executions,
                    total_elapsed: accumulator.total_elapsed,
                    maximum_elapsed: accumulator.maximum_elapsed,
                    total_rows_returned: accumulator.total_rows_returned,
                    total_rows_affected: accumulator.total_rows_affected,
                };
                (group, accumulator.kind)
            })
            .collect();
        groups.sort_by(|(a, _), (b, _)| {
            b.executions
                .cmp(&a.executions)
                .then_with(|| a.canonical_statement.cmp(&b.canonical_statement))
                .then_with(|| a.grouping_key.cmp(&b.grouping_key))
        });

        let mut repeated: Vec<(&QueryGroup, usize)> = groups
            .iter()
            .filter(|(_, kind)| *kind == StatementKind::Select)
            .map(|(group, _)| (group, config.threshold_for(&group.canonical_statement)))
            .filter(|(group, threshold)| group.executions > *threshold)
            .collect();
        repeated.sort_by(|(a, _), (b, _)| {
            b.executions
                .cmp(&a.executions)
                .then_with(|| a.grouping_key.cmp(&b.grouping_key))
        });

        let mut violations = Vec::new();
        if config.require_observation && !self.observed {
            violations.push(QueryViolation::NotObserved {});
        }
        violations.extend(repeated.into_iter().map(|(group, threshold)| {
            QueryViolation::RepeatedSelect {
                statement: group.representative_statement.clone(),
                canonical_statement: group.canonical_statement.clone(),
                grouping_key: group.grouping_key.clone(),
                executions: group.executions,
                threshold,
                origins: group.origins.clone(),
            }
        }));
        if let Some(budget) = config.query_budget {
            if total_queries > budget {
                violations.push(QueryViolation::QueryBudgetExceeded {
                    queries: total_queries,
                    budget,
                });
            }
        }
        if truncated {
            violations.push(QueryViolation::AnalysisLimitReached {
                analyzed: self.analyzed,
                limit: config.analysis_limit,
            });
        }

        QueryReport {
            scope_name,
            total_queries,
            groups: groups.into_iter().map(|(group, _)| group).collect(),
            violations,
            baselined: Vec::new(),
            truncated,
            observed: self.observed,
        }
    }
}

/// Joins each origin's span names with `" > "`. A query executed directly
/// in the scope's body, outside any other span, becomes an empty string.
fn format_origins(origins: &[Vec<&'static str>]) -> Vec<String> {
    origins.iter().map(|origin| origin.join(" > ")).collect()
}

/// Test-only shortcut: aggregates `events` in order, then adds `dropped`
/// queries that arrived past the limit, and builds the report.
#[cfg(test)]
pub(crate) fn build_report(
    scope_name: String,
    config: &QueryHoundConfig,
    events: Vec<QueryEvent>,
    dropped: usize,
) -> QueryReport {
    let mut aggregator = Aggregator::new();
    aggregator.mark_observed();
    for event in events {
        aggregator.record(config, event, &[]);
    }
    aggregator.dropped = aggregator.dropped.saturating_add(dropped);
    aggregator.into_report(scope_name, config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::ViolationKind;

    fn event(statement: &str) -> QueryEvent {
        QueryEvent {
            statement: statement.to_owned(),
            summary: None,
            rows_affected: None,
            rows_returned: None,
            elapsed: None,
        }
    }

    /// `(executions, threshold, origins)` of a `RepeatedSelect`.
    fn repeated(violation: &QueryViolation) -> (usize, usize, &[String]) {
        match violation {
            QueryViolation::RepeatedSelect {
                executions,
                threshold,
                origins,
                ..
            } => (*executions, *threshold, origins),
            other => panic!("expected RepeatedSelect, got {other:?}"),
        }
    }

    fn events(statement: &str, count: usize) -> Vec<QueryEvent> {
        std::iter::repeat_with(|| event(statement))
            .take(count)
            .collect()
    }

    #[test]
    fn single_select_is_clean() {
        let config = QueryHoundConfig::default();
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("SELECT * FROM users", 1),
            0,
        );
        assert!(report.is_clean());
        assert_eq!(report.total_queries, 1);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].executions, 1);
    }

    #[test]
    fn exactly_at_threshold_is_clean() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("SELECT * FROM users", 3),
            0,
        );
        assert!(report.is_clean());
    }

    #[test]
    fn one_above_threshold_is_a_violation() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("SELECT * FROM users", 4),
            0,
        );
        assert!(!report.is_clean());
        assert_eq!(report.violations.len(), 1);
        assert_eq!(
            repeated(&report.violations[0]),
            (4, 3, &[String::new()][..])
        );
    }

    #[test]
    fn aggregator_keeps_one_entry_per_distinct_statement() {
        let config = QueryHoundConfig::default();
        let mut aggregator = Aggregator::new();
        for i in 0..5_000 {
            aggregator.record(
                &config,
                event("SELECT * FROM orders WHERE user_id = $1"),
                &[],
            );
            aggregator.record(&config, event(&format!("SELECT {}", i % 2)), &[]);
        }
        assert_eq!(aggregator.groups.len(), 3);
        assert_eq!(aggregator.analyzed(), 10_000);

        let report = aggregator.into_report("scope".to_owned(), &config);
        assert_eq!(report.total_queries, 10_000);
        assert_eq!(report.groups[0].executions, 5_000);
    }

    #[test]
    fn statements_differing_only_in_keyword_case_share_a_group() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let mut all_events = events("SELECT * FROM orders WHERE user_id = $1", 2);
        all_events.extend(events("select * from orders where user_id = $1", 2));
        let report = build_report("scope".to_owned(), &config, all_events, 0);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].executions, 4);
        assert_eq!(
            report.groups[0].canonical_statement, "SELECT * FROM orders WHERE user_id = $1",
            "the group shows the canonical form of its first statement"
        );
        assert_eq!(report.violations.len(), 1);
    }

    #[test]
    fn statements_differing_in_quoted_case_stay_apart() {
        let config = QueryHoundConfig::default();
        let all_events = vec![
            event("SELECT * FROM users WHERE name = 'Ana'"),
            event("SELECT * FROM users WHERE name = 'ana'"),
            event(r#"SELECT "Name" FROM users"#),
            event(r#"SELECT "name" FROM users"#),
        ];
        let report = build_report("scope".to_owned(), &config, all_events, 0);
        assert_eq!(report.groups.len(), 4);
    }

    #[test]
    fn ignore_patterns_still_match_the_case_preserving_canonical_form() {
        let config = QueryHoundConfig {
            ignored_patterns: vec!["SELECT pg_advisory_lock".to_owned()],
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("SELECT pg_advisory_lock(1)", 10),
            0,
        );
        assert!(report.groups.is_empty());
    }

    #[test]
    fn interpolated_literals_are_separate_groups_by_default() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let all_events = (1..=5)
            .map(|id| event(&format!("SELECT * FROM orders WHERE user_id = {id}")))
            .collect();
        let report = build_report("scope".to_owned(), &config, all_events, 0);
        assert_eq!(report.groups.len(), 5);
        assert!(report.is_clean());
    }

    #[test]
    fn normalize_literals_groups_interpolated_values_together() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            normalize_literals: true,
            ..QueryHoundConfig::default()
        };
        let all_events = (1..=5)
            .map(|id| {
                event(&format!(
                    "SELECT * FROM orders WHERE user_id = {id} AND status = 'status-{id}'"
                ))
            })
            .collect();
        let report = build_report("scope".to_owned(), &config, all_events, 0);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(
            report.groups[0].canonical_statement,
            "SELECT * FROM orders WHERE user_id = 1 AND status = 'status-1'",
            "reports keep the literals of the group's first statement"
        );
        assert_eq!(report.violations.len(), 1);
        assert_eq!(repeated(&report.violations[0]).0, 5);
    }

    #[test]
    fn normalize_literals_keeps_placeholders_apart() {
        let config = QueryHoundConfig {
            normalize_literals: true,
            ..QueryHoundConfig::default()
        };
        let all_events = vec![
            event("SELECT * FROM t WHERE a = $1"),
            event("SELECT * FROM t WHERE a = $2"),
        ];
        let report = build_report("scope".to_owned(), &config, all_events, 0);
        assert_eq!(report.groups.len(), 2);
    }

    #[test]
    fn origins_are_distinct_in_first_seen_order_and_bounded() {
        let config = QueryHoundConfig {
            repetition_threshold: 1,
            ..QueryHoundConfig::default()
        };
        let mut aggregator = Aggregator::new();
        aggregator.mark_observed();
        let paths: [&[&'static str]; 4] = [
            &["handler", "load_orders"],
            &[],
            &["handler", "load_orders"],
            &["worker"],
        ];
        for path in paths {
            aggregator.record(&config, event("SELECT * FROM orders"), path);
        }
        let report = aggregator.into_report("scope".to_owned(), &config);
        assert_eq!(
            report.groups[0].origins,
            vec![
                "handler > load_orders".to_owned(),
                String::new(),
                "worker".to_owned()
            ]
        );
        assert_eq!(repeated(&report.violations[0]).2, report.groups[0].origins);

        let mut aggregator = Aggregator::new();
        aggregator.mark_observed();
        let names = ["a", "b", "c", "d", "e", "f", "g"];
        for name in &names {
            aggregator.record(&config, event("SELECT 1"), &[*name]);
        }
        let report = aggregator.into_report("scope".to_owned(), &config);
        assert_eq!(report.groups[0].origins.len(), MAXIMUM_ORIGINS_PER_GROUP);
        assert_eq!(report.groups[0].origins[0], "a");
        assert_eq!(report.groups[0].executions, names.len());
    }

    fn budget(query_budget: usize) -> QueryHoundConfig {
        QueryHoundConfig {
            query_budget: Some(query_budget),
            ..QueryHoundConfig::default()
        }
    }

    #[test]
    fn no_budget_by_default() {
        let report = build_report(
            "scope".to_owned(),
            &QueryHoundConfig::default(),
            events("INSERT INTO t VALUES ($1)", 1_000),
            0,
        );
        assert!(report.is_clean());
    }

    #[test]
    fn queries_within_the_budget_are_clean() {
        let report = build_report("scope".to_owned(), &budget(3), events("SELECT 1", 3), 0);
        assert!(report.is_clean());
    }

    #[test]
    fn exceeding_the_budget_is_a_violation() {
        let report = build_report("scope".to_owned(), &budget(3), events("SELECT 1", 2), 2);
        assert!(
            report
                .violations
                .contains(&QueryViolation::QueryBudgetExceeded {
                    queries: 4,
                    budget: 3
                }),
            "dropped queries count too: {:?}",
            report.violations
        );
    }

    #[test]
    fn budget_counts_ignored_and_non_select_statements() {
        let config = QueryHoundConfig {
            query_budget: Some(2),
            ignored_patterns: vec!["pg_advisory_lock".to_owned()],
            ..QueryHoundConfig::default()
        };
        let all_events = vec![
            event("SELECT pg_advisory_lock(1)"),
            event("INSERT INTO t VALUES ($1)"),
            event("SELECT 1"),
        ];
        let report = build_report("scope".to_owned(), &config, all_events, 0);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.violations.len(), 1);
        assert_eq!(
            report.violations[0].kind(),
            ViolationKind::QueryBudgetExceeded
        );
    }

    #[test]
    fn a_zero_budget_allows_no_query() {
        assert!(build_report("scope".to_owned(), &budget(0), Vec::new(), 0).is_clean());
        assert!(!build_report("scope".to_owned(), &budget(0), events("SELECT 1", 1), 0).is_clean());
    }

    #[test]
    fn huge_durations_saturate_instead_of_panicking() {
        let config = QueryHoundConfig::default();
        let mut evs = events("SELECT 1", 2);
        for event in &mut evs {
            event.elapsed = Some(Duration::MAX);
        }
        let report = build_report("scope".to_owned(), &config, evs, 0);
        assert_eq!(report.groups[0].total_elapsed, Some(Duration::MAX));
    }

    #[test]
    fn commented_selects_are_grouped_and_flagged() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let all_events = (0..4)
            .map(|i| {
                event(&format!(
                    "/* request_id={i} */\n-- orders for one user\nSELECT * FROM orders WHERE user_id = $1"
                ))
            })
            .collect();
        let report = build_report("scope".to_owned(), &config, all_events, 0);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(
            report.groups[0].canonical_statement,
            "SELECT * FROM orders WHERE user_id = $1"
        );
        assert_eq!(report.violations.len(), 1);
        assert_eq!(repeated(&report.violations[0]).0, 4);
    }

    #[test]
    fn commented_writable_cte_is_never_flagged() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            select_only: false,
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events(
                "WITH d AS ( -- remove expired\n DELETE FROM sessions RETURNING id) SELECT * FROM d",
                10,
            ),
            0,
        );
        assert!(report.is_clean());
        assert_eq!(report.groups.len(), 1);
    }

    #[test]
    fn multiple_violating_groups_are_all_reported() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let mut all_events = events("SELECT * FROM users WHERE id = $1", 5);
        all_events.extend(events("SELECT * FROM orders WHERE user_id = $1", 10));
        let report = build_report("scope".to_owned(), &config, all_events, 0);
        assert_eq!(report.violations.len(), 2);
        // Ordered by executions descending.
        assert_eq!(repeated(&report.violations[0]).0, 10);
        assert_eq!(repeated(&report.violations[1]).0, 5);
    }

    #[test]
    fn repeated_inserts_are_ignored_by_default() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("INSERT INTO logs (msg) VALUES ($1)", 10),
            0,
        );
        assert!(report.is_clean());
        assert!(report.groups.is_empty());
    }

    #[test]
    fn repeated_updates_are_ignored_by_default() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("UPDATE users SET seen = true", 10),
            0,
        );
        assert!(report.is_clean());
        assert!(report.groups.is_empty());
    }

    #[test]
    fn select_only_false_tracks_non_select_groups_but_never_flags_them() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            select_only: false,
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("INSERT INTO logs (msg) VALUES ($1)", 10),
            0,
        );
        assert!(
            report.is_clean(),
            "non-select statements must never produce a violation"
        );
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].executions, 10);
    }

    #[test]
    fn select_only_false_still_flags_repeated_selects() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            select_only: false,
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("SELECT * FROM users", 4),
            0,
        );
        assert!(!report.is_clean());
    }

    #[test]
    fn ignored_statements_are_excluded_from_groups_but_counted_in_total() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ignored_patterns: vec!["pg_advisory_lock".to_owned()],
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("SELECT pg_advisory_lock(1)", 10),
            0,
        );
        assert!(report.is_clean());
        assert!(report.groups.is_empty());
        assert_eq!(report.total_queries, 10);
    }

    #[cfg(feature = "regex")]
    #[test]
    fn statements_matching_a_regex_ignore_pattern_are_excluded_from_groups_but_counted_in_total() {
        use crate::config::IgnoredRegexPattern;

        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ignored_regex_patterns: vec![IgnoredRegexPattern {
                pattern: r"^SELECT pg_advisory_lock\(\d+\)$".to_owned(),
                regex: regex::Regex::new(r"^SELECT pg_advisory_lock\(\d+\)$").unwrap(),
            }],
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("SELECT pg_advisory_lock(1)", 10),
            0,
        );
        assert!(report.is_clean());
        assert!(report.groups.is_empty());
        assert_eq!(report.total_queries, 10);
    }

    #[cfg(feature = "regex")]
    #[test]
    fn statements_not_matching_a_regex_ignore_pattern_are_still_tracked() {
        use crate::config::IgnoredRegexPattern;

        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ignored_regex_patterns: vec![IgnoredRegexPattern {
                pattern: r"^SELECT pg_advisory_lock\(\d+\)$".to_owned(),
                regex: regex::Regex::new(r"^SELECT pg_advisory_lock\(\d+\)$").unwrap(),
            }],
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events("SELECT * FROM users", 4),
            0,
        );
        assert!(!report.is_clean());
    }

    #[test]
    fn truncated_scope_adds_a_single_analysis_limit_violation() {
        let config = QueryHoundConfig {
            analysis_limit: 3,
            ..QueryHoundConfig::default()
        };
        let report = build_report("scope".to_owned(), &config, events("SELECT 1", 3), 2);
        assert_eq!(
            report.violations,
            vec![QueryViolation::AnalysisLimitReached {
                analyzed: 3,
                limit: 3
            }]
        );
        assert!(report.truncated);
        // The two dropped queries still count toward the real total.
        assert_eq!(report.total_queries, 5);
    }

    #[test]
    fn a_repetition_allowance_raises_the_threshold_for_matching_statements() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            repetition_allowances: vec![crate::config::RepetitionAllowance::new(
                "FROM flags".to_owned(),
                10,
            )],
            ..QueryHoundConfig::default()
        };
        let mut all_events = events("SELECT * FROM flags WHERE name = $1", 10);
        all_events.extend(events("SELECT * FROM users WHERE id = $1", 4));
        let report = build_report("scope".to_owned(), &config, all_events, 0);
        assert_eq!(report.violations.len(), 1, "{:?}", report.violations);
        match &report.violations[0] {
            QueryViolation::RepeatedSelect { statement, .. } => {
                assert!(statement.contains("FROM users"));
            }
            other => panic!("unexpected {other:?}"),
        }

        let over = build_report(
            "scope".to_owned(),
            &config,
            events("SELECT * FROM flags WHERE name = $1", 11),
            0,
        );
        assert_eq!(
            repeated(&over.violations[0]).1,
            10,
            "the allowance is reported"
        );
    }

    #[test]
    fn unobserved_scopes_are_violations_only_when_observation_is_required() {
        let lenient = QueryHoundConfig {
            require_observation: false,
            ..QueryHoundConfig::default()
        };
        let report = Aggregator::new().into_report("scope".to_owned(), &lenient);
        assert!(report.is_clean() && !report.observed);

        let strict = QueryHoundConfig::default();
        let report = Aggregator::new().into_report("scope".to_owned(), &strict);
        assert_eq!(report.violations, vec![QueryViolation::NotObserved {}]);

        let mut observed = Aggregator::new();
        observed.mark_observed();
        assert!(observed.into_report("scope".to_owned(), &strict).is_clean());
    }

    #[test]
    fn violations_are_ordered_by_kind() {
        let config = QueryHoundConfig {
            repetition_threshold: 1,
            query_budget: Some(1),
            analysis_limit: 5,
            require_observation: true,
            ..QueryHoundConfig::default()
        };
        let mut aggregator = Aggregator::new();
        for statement in [
            "SELECT b", "SELECT a", "SELECT a", "SELECT b", "SELECT b", "X",
        ] {
            aggregator.record(&config, event(statement), &[]);
        }
        let kinds: Vec<_> = aggregator
            .into_report("scope".to_owned(), &config)
            .violations
            .iter()
            .map(QueryViolation::kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                ViolationKind::NotObserved,
                ViolationKind::RepeatedSelect,
                ViolationKind::RepeatedSelect,
                ViolationKind::QueryBudgetExceeded,
                ViolationKind::AnalysisLimitReached,
            ]
        );
    }

    #[test]
    fn groups_expose_their_grouping_key() {
        let report = build_report(
            "scope".to_owned(),
            &QueryHoundConfig::default(),
            events("SELECT * FROM Users WHERE id = $1", 1),
            0,
        );
        assert_eq!(
            report.groups[0].grouping_key,
            "select * from users where id = $1"
        );
    }

    #[test]
    fn untruncated_scope_has_no_analysis_limit_violation() {
        let config = QueryHoundConfig::default();
        let report = build_report("scope".to_owned(), &config, events("SELECT 1", 3), 0);
        assert!(!report.truncated);
        assert_eq!(report.total_queries, 3);
        assert!(report.is_clean());
    }

    #[test]
    fn duration_is_aggregated_across_a_group() {
        let config = QueryHoundConfig::default();
        let mut evs = events("SELECT 1", 3);
        for (i, e) in evs.iter_mut().enumerate() {
            e.elapsed = Some(Duration::from_millis((i + 1) as u64));
        }
        let report = build_report("scope".to_owned(), &config, evs, 0);
        assert_eq!(
            report.groups[0].total_elapsed,
            Some(Duration::from_millis(6))
        );
        assert_eq!(
            report.groups[0].maximum_elapsed,
            Some(Duration::from_millis(3))
        );
    }

    #[test]
    fn rows_returned_is_aggregated_across_a_group() {
        let config = QueryHoundConfig::default();
        let mut evs = events("SELECT 1", 3);
        for e in &mut evs {
            e.rows_returned = Some(2);
        }
        let report = build_report("scope".to_owned(), &config, evs, 0);
        assert_eq!(report.groups[0].total_rows_returned, Some(6));
    }

    #[test]
    fn rows_affected_and_rows_returned_remain_independent() {
        // Verified real-world shape: SQLite reports rows_affected=1 for a
        // plain SELECT that returns several rows. The two totals must
        // never be summed together into one value.
        let config = QueryHoundConfig::default();
        let mut evs = events("SELECT id FROM items", 3);
        for e in &mut evs {
            e.rows_affected = Some(1);
            e.rows_returned = Some(5);
        }
        let report = build_report("scope".to_owned(), &config, evs, 0);
        assert_eq!(report.groups[0].total_rows_affected, Some(3));
        assert_eq!(report.groups[0].total_rows_returned, Some(15));
        assert_ne!(
            report.groups[0].total_rows_affected,
            report.groups[0].total_rows_returned
        );
    }

    #[test]
    fn row_count_aggregation_saturates_instead_of_overflowing() {
        let config = QueryHoundConfig::default();
        let mut evs = events("SELECT 1", 2);
        evs[0].rows_returned = Some(u64::MAX);
        evs[1].rows_returned = Some(10);
        let report = build_report("scope".to_owned(), &config, evs, 0);
        assert_eq!(report.groups[0].total_rows_returned, Some(u64::MAX));
    }

    #[test]
    fn report_ordering_is_deterministic_regardless_of_insertion_order() {
        let config = QueryHoundConfig {
            repetition_threshold: 1,
            ..QueryHoundConfig::default()
        };

        let mut order_a = events("SELECT a", 5);
        order_a.extend(events("SELECT b", 5));

        let mut order_b = events("SELECT b", 5);
        order_b.extend(events("SELECT a", 5));

        let report_a = build_report("scope".to_owned(), &config, order_a, 0);
        let report_b = build_report("scope".to_owned(), &config, order_b, 0);

        let statements_a: Vec<_> = report_a
            .groups
            .iter()
            .map(|g| g.canonical_statement.clone())
            .collect();
        let statements_b: Vec<_> = report_b
            .groups
            .iter()
            .map(|g| g.canonical_statement.clone())
            .collect();
        assert_eq!(statements_a, statements_b);
        assert_eq!(
            statements_a,
            vec!["SELECT a".to_owned(), "SELECT b".to_owned()]
        );
    }

    #[test]
    fn with_select_can_violate() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events(
                "WITH recent AS (SELECT * FROM orders) SELECT * FROM recent",
                4,
            ),
            0,
        );
        assert!(!report.is_clean());
    }

    #[test]
    fn writable_cte_is_never_flagged() {
        let config = QueryHoundConfig {
            repetition_threshold: 3,
            ..QueryHoundConfig::default()
        };
        let report = build_report(
            "scope".to_owned(),
            &config,
            events(
                "WITH moved AS (DELETE FROM sessions WHERE expired RETURNING id) SELECT * FROM moved",
                10,
            ),
            0,
        );
        assert!(report.is_clean());
    }
}
