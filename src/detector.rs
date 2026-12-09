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
use crate::report::{QueryGroup, QueryReport, QueryViolation, ViolationKind};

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

struct Accumulator {
    representative_statement: String,
    executions: usize,
    total_elapsed: Option<Duration>,
    maximum_elapsed: Option<Duration>,
    total_rows_returned: Option<u64>,
    total_rows_affected: Option<u64>,
    kind: StatementKind,
}

/// Builds a [`QueryReport`] from the raw events collected for one scope.
///
/// `events` should contain every query the scope's collector accepted,
/// in the order they were recorded. `dropped` is how many further queries
/// the collector observed but did not keep because
/// [`QueryHoundConfig::maximum_queries_per_scope`] had been reached; a
/// non-zero value marks the report as truncated.
pub(crate) fn build_report(
    scope_name: String,
    config: &QueryHoundConfig,
    events: Vec<QueryEvent>,
    dropped: usize,
) -> QueryReport {
    let truncated = dropped > 0;
    let total_queries = events.len().saturating_add(dropped);

    let mut order: Vec<String> = Vec::new();
    let mut accumulators: HashMap<String, Accumulator> = HashMap::new();

    for event in events {
        let canonical = fingerprint::canonicalize(&event.statement);

        let is_ignored = config
            .ignored_patterns
            .iter()
            .any(|pattern| canonical.contains(pattern.as_str()))
            || is_ignored_by_regex(config, &canonical);
        if is_ignored {
            continue;
        }

        let kind = fingerprint::classify_statement(&canonical);
        if config.select_only && kind != StatementKind::Select {
            continue;
        }

        let accumulator = accumulators.entry(canonical.clone()).or_insert_with(|| {
            order.push(canonical.clone());
            Accumulator {
                representative_statement: event.statement.clone(),
                executions: 0,
                total_elapsed: None,
                maximum_elapsed: None,
                total_rows_returned: None,
                total_rows_affected: None,
                kind,
            }
        });

        accumulator.executions += 1;

        if let Some(elapsed) = event.elapsed {
            accumulator.total_elapsed =
                Some(accumulator.total_elapsed.unwrap_or_default() + elapsed);
            accumulator.maximum_elapsed = Some(match accumulator.maximum_elapsed {
                Some(current_max) => current_max.max(elapsed),
                None => elapsed,
            });
        }

        // `rows_returned` and `rows_affected` are tracked as independent,
        // saturating sums: they are driver-provided metadata (see
        // `QueryGroup`'s docs) and must never be combined into one total.
        if let Some(rows) = event.rows_returned {
            accumulator.total_rows_returned = Some(
                accumulator
                    .total_rows_returned
                    .unwrap_or(0)
                    .saturating_add(rows),
            );
        }
        if let Some(rows) = event.rows_affected {
            accumulator.total_rows_affected = Some(
                accumulator
                    .total_rows_affected
                    .unwrap_or(0)
                    .saturating_add(rows),
            );
        }
    }

    let mut violations: Vec<(String, QueryViolation)> = Vec::new();
    for canonical in &order {
        let accumulator = &accumulators[canonical];
        if accumulator.kind == StatementKind::Select
            && accumulator.executions > config.repetition_threshold
        {
            violations.push((
                canonical.clone(),
                QueryViolation {
                    kind: ViolationKind::RepeatedSelect,
                    statement: accumulator.representative_statement.clone(),
                    executions: accumulator.executions,
                    threshold: config.repetition_threshold,
                },
            ));
        }
    }

    if truncated {
        let statement = format!(
            "(scope \"{scope_name}\" reached the configured maximum of {} tracked queries)",
            config.maximum_queries_per_scope
        );
        violations.push((
            statement.clone(),
            QueryViolation {
                kind: ViolationKind::QueryLimitExceeded,
                statement,
                // The number of queries actually recorded (and analyzed)
                // before the limit kicked in; always the configured
                // maximum in practice.
                executions: total_queries - dropped,
                threshold: config.maximum_queries_per_scope,
            },
        ));
    }

    violations.sort_by(|(canonical_a, violation_a), (canonical_b, violation_b)| {
        violation_b
            .executions
            .cmp(&violation_a.executions)
            .then_with(|| canonical_a.cmp(canonical_b))
    });
    let violations = violations
        .into_iter()
        .map(|(_, violation)| violation)
        .collect();

    let mut groups: Vec<QueryGroup> = order
        .into_iter()
        .map(|canonical| {
            let accumulator = accumulators
                .remove(&canonical)
                .expect("every key in `order` was inserted into `accumulators` above");
            QueryGroup {
                canonical_statement: canonical,
                representative_statement: accumulator.representative_statement,
                executions: accumulator.executions,
                total_elapsed: accumulator.total_elapsed,
                maximum_elapsed: accumulator.maximum_elapsed,
                total_rows_returned: accumulator.total_rows_returned,
                total_rows_affected: accumulator.total_rows_affected,
            }
        })
        .collect();
    groups.sort_by(|a, b| {
        b.executions
            .cmp(&a.executions)
            .then_with(|| a.canonical_statement.cmp(&b.canonical_statement))
    });

    QueryReport {
        scope_name,
        total_queries,
        groups,
        violations,
        truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(statement: &str) -> QueryEvent {
        QueryEvent {
            statement: statement.to_owned(),
            summary: None,
            rows_affected: None,
            rows_returned: None,
            elapsed: None,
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
        assert_eq!(report.violations[0].kind, ViolationKind::RepeatedSelect);
        assert_eq!(report.violations[0].executions, 4);
        assert_eq!(report.violations[0].threshold, 3);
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
        assert_eq!(report.violations[0].executions, 10);
        assert_eq!(report.violations[1].executions, 5);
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
    fn truncated_scope_adds_a_single_query_limit_violation() {
        let config = QueryHoundConfig::default();
        let report = build_report("scope".to_owned(), &config, events("SELECT 1", 3), 2);
        let limit_violations: Vec<_> = report
            .violations
            .iter()
            .filter(|v| v.kind == ViolationKind::QueryLimitExceeded)
            .collect();
        assert_eq!(limit_violations.len(), 1);
        assert_eq!(limit_violations[0].executions, 3);
        assert!(report.truncated);
        // The two dropped queries still count toward the real total.
        assert_eq!(report.total_queries, 5);
    }

    #[test]
    fn untruncated_scope_has_no_query_limit_violation() {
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
