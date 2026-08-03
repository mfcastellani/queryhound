//! Extraction of [`QueryEvent`] values from SQLx tracing events.
//!
//! All knowledge of SQLx's `tracing` field names is confined to
//! [`SqlxEventAdapter`] in this module. [`crate::detector`] operates purely
//! on [`QueryEvent`] values and has no dependency on `tracing`, which keeps
//! detection logic trivially unit-testable without constructing any
//! tracing events; likewise, [`crate::layer`] and [`crate::report`] never
//! hard-code an SQLx field name themselves. If a future SQLx release
//! changes its tracing field names, this file is the only one that needs
//! to change.
//!
//! # Verified SQLx compatibility
//!
//! The field names below were verified against `sqlx-core` 0.8.6's
//! `QueryLogger::finish` (`sqlx-core/src/logger.rs`), and confirmed by
//! capturing real events emitted by `sqlx` 0.8.6 against an in-memory
//! SQLite database. See the README for the full compatibility notes.
//!
//! SQLx emits one event per completed query (successful or not, since the
//! logger records on `Drop`) at target `"sqlx::query"`, at `DEBUG` by
//! default or `WARN` for statements that exceeded the configured
//! slow-statement duration. [`SqlxEventAdapter`] does not filter by level;
//! only [`SQLX_QUERY_TARGET`] matters. Fields:
//!
//! | Field            | Type    | Notes                                                                 |
//! |------------------|---------|------------------------------------------------------------------------|
//! | `summary`        | `&str`  | First ~4 words of the statement; suffixed with `" …"` if truncated.    |
//! | `db.statement`   | `&str`  | Full statement text, wrapped in newlines; **empty** when `summary` already contains the whole statement. |
//! | `rows_affected`  | `u64`   | Recorded via `record_u64`, not `record_debug`.                        |
//! | `rows_returned`  | `u64`   | Recorded via `record_u64`, not `record_debug`.                        |
//! | `elapsed`        | `Debug` | Human-readable `Duration` (e.g. `"55.4µs"`), via `record_debug`. Not used: see `elapsed_secs`. |
//! | `elapsed_secs`   | `f64`   | The same duration as a plain number of seconds, via `record_f64`. Used as the sole source of [`QueryEvent::elapsed`]. |
//! | `slow_threshold` | `Debug` | Only present on the `WARN` (slow-statement) branch. Ignored.          |
//! | `message`        | `Debug` | Only present on the `WARN` branch (normal events have no `message` field at all). Ignored. |
//!
//! Because `db.statement` is empty for short statements (SQLx only
//! populates it when the statement is longer than its own 4-word
//! `summary`), [`SqlxEventAdapter`] falls back to `summary` in that case
//! (see [`select_statement`]). Any field not listed above -- present or
//! not, of any type -- is silently ignored rather than treated as an
//! error: SQLx adding, removing, or renaming an *optional* field must
//! never cause this crate to panic.

use std::time::Duration;

use tracing::field::{Field, Visit};

/// The `tracing` target SQLx uses for completed-query events, as emitted by
/// `sqlx-core`'s internal `QueryLogger` (verified against `sqlx-core`
/// 0.8.x). Statements are logged at `DEBUG` by default, or `WARN` when they
/// exceed the configured slow-statement duration; QueryHound does not
/// filter by level, only by target.
pub(crate) const SQLX_QUERY_TARGET: &str = "sqlx::query";

/// A single observed query execution, extracted from a SQLx tracing event.
///
/// `QueryEvent` values are what the crate's internal detector groups and
/// analyzes. They deliberately never contain bound parameter values or any
/// other data SQLx does not already expose through its own query-logging
/// tracing event — see the crate-level documentation for QueryHound's
/// privacy stance.
///
/// # Examples
///
/// ```
/// use queryhound::QueryEvent;
/// use std::time::Duration;
///
/// let event = QueryEvent {
///     statement: "SELECT * FROM users WHERE id = $1".to_owned(),
///     summary: Some("SELECT * FROM users".to_owned()),
///     rows_affected: Some(0),
///     rows_returned: Some(1),
///     elapsed: Some(Duration::from_micros(120)),
/// };
/// assert_eq!(event.rows_returned, Some(1));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct QueryEvent {
    /// The full SQL text of the statement, as recorded by SQLx.
    pub statement: String,
    /// A short human-readable summary of the statement, if SQLx recorded
    /// one. SQLx truncates this to roughly the first four words.
    pub summary: Option<String>,
    /// The number of rows reported as *affected* by the statement, if
    /// SQLx recorded one.
    ///
    /// This is driver-provided metadata and its semantics vary by driver
    /// and statement type -- for example, SQLite reports `rows_affected =
    /// 1` for a plain `SELECT` that returns several rows. Do not use this
    /// field to classify a statement or as evidence of an N+1 pattern; see
    /// [`crate::QueryGroup::total_rows_affected`].
    pub rows_affected: Option<u64>,
    /// The number of rows returned by the statement, if SQLx recorded one.
    /// Kept independent of [`Self::rows_affected`]; see that field's docs.
    pub rows_returned: Option<u64>,
    /// How long the statement took to execute, if SQLx recorded a
    /// duration. Derived from the `elapsed_secs` field (see the module
    /// docs), never by parsing the human-readable `elapsed` debug string.
    pub elapsed: Option<Duration>,
}

#[derive(Default)]
struct QueryFieldVisitor {
    db_statement: Option<String>,
    summary: Option<String>,
    rows_affected: Option<u64>,
    rows_returned: Option<u64>,
    elapsed_secs: Option<f64>,
}

impl Visit for QueryFieldVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "db.statement" => self.db_statement = Some(value.to_owned()),
            "summary" => self.summary = Some(value.to_owned()),
            // Unknown string fields (present or future) are ignored, not
            // treated as an error.
            _ => {}
        }
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "rows_affected" => self.rows_affected = Some(value),
            "rows_returned" => self.rows_returned = Some(value),
            _ => {}
        }
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        if field.name() == "elapsed_secs" {
            self.elapsed_secs = Some(value);
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {
        // `elapsed` (human-readable), and, on the slow-statement branch,
        // `slow_threshold` and `message`, all arrive here. None are
        // needed: `elapsed_secs` already provides the duration as a plain
        // `f64`. Every `record_debug` field is intentionally ignored.
    }
}

/// Selects the usable statement text from SQLx's two candidate fields.
///
/// Verified rule (see the module docs): SQLx only populates `db.statement`
/// when the statement is longer than its own 4-word `summary`; for short
/// statements, `db.statement` is an empty string and `summary` holds the
/// whole statement instead. This function never concatenates the two --
/// it picks exactly one, preferring `db.statement` whenever it is present
/// and non-empty after trimming.
fn select_statement<'a>(
    db_statement: Option<&'a str>,
    summary: Option<&'a str>,
) -> Option<&'a str> {
    db_statement
        .filter(|value| !value.trim().is_empty())
        .or_else(|| summary.filter(|value| !value.trim().is_empty()))
}

/// Adapter isolating all knowledge of SQLx's tracing event shape.
///
/// This is the only type in the crate allowed to know SQLx's field names.
/// The layer, detector, and report modules only ever see the resulting
/// [`QueryEvent`] values.
pub(crate) struct SqlxEventAdapter;

impl SqlxEventAdapter {
    /// Attempts to build a [`QueryEvent`] from `event`.
    ///
    /// Returns `None` if the event does not carry a usable statement, for
    /// example because neither `db.statement` nor `summary` was recorded,
    /// or both were empty after trimming. This function does not check
    /// the event's target; callers are expected to filter by
    /// [`SQLX_QUERY_TARGET`] first, so that no work is spent visiting or
    /// allocating from events this crate does not care about.
    pub(crate) fn extract(event: &tracing::Event<'_>) -> Option<QueryEvent> {
        let mut visitor = QueryFieldVisitor::default();
        event.record(&mut visitor);

        let statement =
            select_statement(visitor.db_statement.as_deref(), visitor.summary.as_deref())?
                .trim()
                .to_owned();

        Some(QueryEvent {
            statement,
            summary: visitor.summary,
            rows_affected: visitor.rows_affected,
            rows_returned: visitor.rows_returned,
            elapsed: visitor
                .elapsed_secs
                .and_then(|secs| Duration::try_from_secs_f64(secs).ok()),
        })
    }
}

#[cfg(test)]
mod select_statement_tests {
    use super::select_statement;

    #[test]
    fn normal_long_statement_prefers_db_statement() {
        assert_eq!(
            select_statement(
                Some("SELECT id, name FROM users WHERE id = ?"),
                Some("SELECT id, name FROM …")
            ),
            Some("SELECT id, name FROM users WHERE id = ?")
        );
    }

    #[test]
    fn short_statement_with_empty_db_statement_falls_back_to_summary() {
        assert_eq!(
            select_statement(Some(""), Some("SELECT * FROM users")),
            Some("SELECT * FROM users")
        );
    }

    #[test]
    fn missing_db_statement_falls_back_to_summary() {
        assert_eq!(
            select_statement(None, Some("SELECT * FROM users")),
            Some("SELECT * FROM users")
        );
    }

    #[test]
    fn empty_statement_and_empty_summary_yields_none() {
        assert_eq!(select_statement(Some(""), Some("")), None);
        assert_eq!(select_statement(Some("   "), Some("   ")), None);
        assert_eq!(select_statement(None, None), None);
    }

    #[test]
    fn prefers_db_statement_when_both_are_populated() {
        assert_eq!(
            select_statement(
                Some("SELECT id, name FROM users"),
                Some("SELECT id, name FROM …")
            ),
            Some("SELECT id, name FROM users")
        );
    }

    #[test]
    fn real_short_sqlx_query_falls_back_to_summary() {
        // Verified against a real sqlx-sqlite event: `db.statement` is
        // empty for this exact 4-word statement, and `summary` holds it
        // in full.
        assert_eq!(
            select_statement(Some(""), Some("SELECT id FROM items")),
            Some("SELECT id FROM items")
        );
    }

    #[test]
    fn does_not_concatenate_the_two_fields() {
        let result = select_statement(Some("full statement"), Some("short summary"));
        assert_eq!(result, Some("full statement"));
        assert_ne!(result, Some("full statementshort summary"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing::span;

    struct CapturingSubscriber {
        captured: Arc<Mutex<Vec<QueryEvent>>>,
    }

    impl tracing::Subscriber for CapturingSubscriber {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }

        fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

        fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if let Some(query_event) = SqlxEventAdapter::extract(event) {
                self.captured
                    .lock()
                    .expect("test mutex is never poisoned")
                    .push(query_event);
            }
        }

        fn enter(&self, _span: &span::Id) {}
        fn exit(&self, _span: &span::Id) {}
    }

    fn capture(f: impl FnOnce()) -> Vec<QueryEvent> {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let subscriber = CapturingSubscriber {
            captured: captured.clone(),
        };
        tracing::subscriber::with_default(subscriber, f);
        // Deliberately drain through the `Mutex` instead of
        // `Arc::try_unwrap`-ing `captured`. `tracing-core` maintains a
        // process-wide (not thread-local) weak-dispatcher registry that it
        // walks -- via `Weak::upgrade`, on *any* thread -- whenever a brand
        // new callsite is registered anywhere in the process, to recompute
        // that callsite's interest. That upgrade briefly creates a strong
        // reference to this subscriber (and therefore to `captured`)
        // independent of whether this function's `with_default` scope has
        // already returned, so `Arc::try_unwrap` here was observed to fail
        // intermittently under concurrent test execution even though the
        // right event had already been recorded. Draining the `Vec`
        // in-place sidesteps the race instead of racing to unwrap sole
        // ownership.
        std::mem::take(&mut *captured.lock().expect("test mutex is never poisoned"))
    }

    #[test]
    fn extracts_full_statement_from_db_statement_field() {
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                summary = "SELECT id, name FROM …",
                db.statement = "\n\nSELECT id, name FROM users WHERE id = ?\n",
                rows_affected = 0u64,
                rows_returned = 1u64,
                elapsed_secs = 0.0001_f64,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].statement,
            "SELECT id, name FROM users WHERE id = ?"
        );
        assert_eq!(events[0].rows_returned, Some(1));
        assert_eq!(events[0].rows_affected, Some(0));
        assert_eq!(events[0].elapsed, Some(Duration::from_secs_f64(0.0001)));
    }

    #[test]
    fn falls_back_to_summary_when_db_statement_is_empty() {
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                summary = "SELECT * FROM users",
                db.statement = "",
                rows_affected = 0u64,
                rows_returned = 1u64,
                elapsed_secs = 0.0001_f64,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].statement, "SELECT * FROM users");
    }

    #[test]
    fn real_short_sqlx_query_is_captured_via_summary_fallback() {
        // Exactly the shape verified against a real sqlx-sqlite event for
        // `SELECT id FROM items` (four words: `db.statement` empty).
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                summary = "SELECT id FROM items",
                db.statement = "",
                rows_affected = 1u64,
                rows_returned = 5u64,
                elapsed_secs = 0.00008_f64,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].statement, "SELECT id FROM items");
        assert_eq!(events[0].rows_affected, Some(1));
        assert_eq!(events[0].rows_returned, Some(5));
    }

    #[test]
    fn returns_none_when_no_statement_fields_present() {
        let events = capture(|| {
            tracing::event!(target: "sqlx::query", tracing::Level::DEBUG, rows_affected = 0u64);
        });
        assert!(events.is_empty());
    }

    #[test]
    fn returns_none_for_unrelated_events() {
        let events = capture(|| {
            tracing::event!(target: "some::other::target", tracing::Level::INFO, "hello");
        });
        assert!(events.is_empty());
    }

    #[test]
    fn accepts_normal_debug_level_events() {
        let events = capture(|| {
            tracing::event!(target: "sqlx::query", tracing::Level::DEBUG, db.statement = "SELECT 1");
        });
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn accepts_slow_warn_level_events_with_extra_fields() {
        // The slow-statement branch adds `slow_threshold` and `message`
        // fields, both recorded via `record_debug`. Both must be silently
        // ignored, not treated as errors.
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::WARN,
                summary = "SELECT * FROM huge_table",
                db.statement = "\n\nSELECT * FROM huge_table\n",
                rows_affected = 0u64,
                rows_returned = 1_000_000u64,
                elapsed = ?std::time::Duration::from_secs(5),
                elapsed_secs = 5.0_f64,
                slow_threshold = ?std::time::Duration::from_secs(1),
                "slow statement: execution time exceeded alert threshold",
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].statement, "SELECT * FROM huge_table");
        assert_eq!(events[0].elapsed, Some(Duration::from_secs(5)));
        assert_eq!(events[0].rows_returned, Some(1_000_000));
    }

    #[test]
    fn ignores_unknown_fields_without_panicking() {
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                db.statement = "SELECT 1",
                some_future_sqlx_field = "unexpected",
                another_new_field = 42u64,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].statement, "SELECT 1");
    }

    #[test]
    fn rows_affected_and_rows_returned_are_kept_independent() {
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                db.statement = "SELECT id FROM items",
                rows_affected = 1u64,
                rows_returned = 5u64,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].rows_affected, Some(1));
        assert_eq!(events[0].rows_returned, Some(5));
        assert_ne!(events[0].rows_affected, events[0].rows_returned);
    }

    #[test]
    fn ignores_nan_elapsed_secs_without_panicking() {
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                db.statement = "SELECT 1",
                elapsed_secs = f64::NAN,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].elapsed, None);
    }

    #[test]
    fn ignores_negative_elapsed_secs_without_panicking() {
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                db.statement = "SELECT 1",
                elapsed_secs = -1.0_f64,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].elapsed, None);
    }

    #[test]
    fn ignores_positive_infinite_elapsed_secs_without_panicking() {
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                db.statement = "SELECT 1",
                elapsed_secs = f64::INFINITY,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].elapsed, None);
    }

    #[test]
    fn ignores_negative_infinite_elapsed_secs_without_panicking() {
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                db.statement = "SELECT 1",
                elapsed_secs = f64::NEG_INFINITY,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].elapsed, None);
    }

    #[test]
    fn accepts_valid_elapsed_secs() {
        let events = capture(|| {
            tracing::event!(
                target: "sqlx::query",
                tracing::Level::DEBUG,
                db.statement = "SELECT 1",
                elapsed_secs = 0.25_f64,
            );
        });

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].elapsed, Some(Duration::from_secs_f64(0.25)));
    }
}
