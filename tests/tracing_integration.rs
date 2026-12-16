//! Integration tests exercising [`QueryHoundLayer`] against synthetic
//! `tracing` events shaped exactly like the ones SQLx emits (verified
//! against `sqlx-core` 0.8.6 and 0.9.1; see `docs/guide/compatibility.md`
//! and `src/event.rs` for the compatibility notes). These tests never touch a real database: they
//! call `tracing::event!` directly with the same target and field names
//! SQLx uses, which keeps them fast and lets them precisely control which
//! events are emitted.

use queryhound::QueryHound;
use tracing::Instrument;
use tracing_subscriber::prelude::*;

/// Emits a synthetic event shaped like SQLx's normal (`DEBUG`)
/// `sqlx::query` completion event.
fn emit_query(statement: &str) {
    tracing::event!(
        target: "sqlx::query",
        tracing::Level::DEBUG,
        summary = "synthetic",
        db.statement = statement,
        rows_affected = 0u64,
        rows_returned = 1u64,
        elapsed_secs = 0.0001_f64,
    );
}

/// Emits a synthetic event shaped like SQLx's slow-statement (`WARN`)
/// `sqlx::query` completion event, including the extra `slow_threshold`
/// and `message` fields that branch adds.
fn emit_slow_query(statement: &str) {
    tracing::event!(
        target: "sqlx::query",
        tracing::Level::WARN,
        summary = "synthetic slow query",
        db.statement = statement,
        rows_affected = 0u64,
        rows_returned = 1u64,
        elapsed = ?std::time::Duration::from_secs(2),
        elapsed_secs = 2.0_f64,
        slow_threshold = ?std::time::Duration::from_secs(1),
        "slow statement: execution time exceeded alert threshold",
    );
}

/// Builds a fresh `QueryHound` and installs its layer as the default
/// subscriber for the current thread, for the lifetime of the returned
/// guard. Each test gets its own instance, so tests never interfere with
/// each other even when run in parallel. Synthetic events are always
/// emitted from the same thread that installs this override (unlike a real
/// SQLx SQLite connection, which runs its own background thread -- see
/// `tests/sqlx_integration.rs` and `docs/guide/setup.md`), so a thread-local override
/// is sufficient here.
fn install() -> (QueryHound, tracing::subscriber::DefaultGuard) {
    let (queryhound, layer) = QueryHound::builder()
        .build()
        .expect("default configuration is valid");
    let subscriber = tracing_subscriber::registry().with(layer);
    let guard = tracing::subscriber::set_default(subscriber);
    (queryhound, guard)
}

#[tokio::test]
async fn sqlx_query_event_inside_a_scope_is_recorded() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("scope")
        .run(async { emit_query("SELECT 1") })
        .await;

    assert_eq!(scoped.report.total_queries, 1);
    assert_eq!(scoped.report.groups.len(), 1);
    assert_eq!(scoped.report.groups[0].canonical_statement, "SELECT 1");

    drop(guard);
}

#[tokio::test]
async fn queries_emitted_outside_any_scope_are_not_attributed_to_a_later_scope() {
    let (queryhound, guard) = install();

    // No QueryHound scope is active yet: this must be silently ignored,
    // not attributed to whichever scope happens to run next.
    emit_query("SELECT before any scope");

    let scoped = queryhound
        .scope("scope")
        .run(async { emit_query("SELECT inside scope") })
        .await;

    assert_eq!(scoped.report.total_queries, 1);
    assert_eq!(
        scoped.report.groups[0].canonical_statement,
        "SELECT inside scope"
    );

    drop(guard);
}

#[tokio::test]
async fn unrelated_tracing_events_do_not_affect_the_report() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("scope")
        .run(async {
            tracing::info!("just a log line, not a query");
            emit_query("SELECT 1");
        })
        .await;

    assert_eq!(scoped.report.total_queries, 1);

    drop(guard);
}

#[tokio::test]
async fn query_inside_an_unrelated_nested_span_is_still_attributed() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("scope")
        .run(async {
            let span = tracing::info_span!("some_unrelated_span", detail = "irrelevant");
            let _entered = span.enter();
            emit_query("SELECT 1");
        })
        .await;

    assert_eq!(scoped.report.total_queries, 1);

    drop(guard);
}

#[tokio::test]
async fn nested_scopes_attribute_query_a_and_c_to_outer_and_query_b_only_to_inner() {
    let (queryhound, guard) = install();

    // Mirrors the exact nested-scope example from the spec: query_a and
    // query_c (before/after the inner scope) belong to `outer`; query_b
    // belongs only to `inner`, never duplicated into `outer`.
    let mut inner_scoped = None;
    let outer_scoped = queryhound
        .scope("outer")
        .run(async {
            emit_query("SELECT query_a");

            inner_scoped = Some(
                queryhound
                    .scope("inner")
                    .run(async { emit_query("SELECT query_b") })
                    .await,
            );

            emit_query("SELECT query_c");
        })
        .await;

    let inner_scoped = inner_scoped.expect("inner scope ran");
    assert_eq!(inner_scoped.report.total_queries, 1);
    assert_eq!(
        inner_scoped.report.groups[0].canonical_statement,
        "SELECT query_b"
    );

    assert_eq!(
        outer_scoped.report.total_queries, 2,
        "outer must see query_a and query_c, not query_b"
    );
    let outer_statements: Vec<&str> = outer_scoped
        .report
        .groups
        .iter()
        .map(|g| g.canonical_statement.as_str())
        .collect();
    assert!(outer_statements.contains(&"SELECT query_a"));
    assert!(outer_statements.contains(&"SELECT query_c"));
    assert!(
        !outer_statements.contains(&"SELECT query_b"),
        "query_b must not be duplicated into the outer scope"
    );

    drop(guard);
}

#[tokio::test]
async fn sequential_scopes_do_not_share_state() {
    let (queryhound, guard) = install();

    let scoped_a = queryhound
        .scope("a")
        .run(async {
            emit_query("SELECT a");
            emit_query("SELECT a");
        })
        .await;
    let scoped_b = queryhound
        .scope("b")
        .run(async { emit_query("SELECT b") })
        .await;

    assert_eq!(scoped_a.report.total_queries, 2);
    assert_eq!(scoped_b.report.total_queries, 1);
    assert_eq!(scoped_b.report.groups[0].canonical_statement, "SELECT b");

    drop(guard);
}

#[tokio::test]
async fn scope_cleanup_after_completion_does_not_leak_into_the_next_scope() {
    let (queryhound, guard) = install();

    let _ = queryhound
        .scope("first")
        .run(async { emit_query("SELECT leaked?") })
        .await;
    let scoped = queryhound
        .scope("second")
        .run(async { emit_query("SELECT clean") })
        .await;

    assert_eq!(scoped.report.total_queries, 1);
    assert_eq!(scoped.report.groups[0].canonical_statement, "SELECT clean");

    drop(guard);
}

#[tokio::test]
async fn scope_cleanup_after_cancellation_leaves_the_registry_usable() {
    let (queryhound, guard) = install();

    let cancelled = tokio::time::timeout(
        std::time::Duration::from_millis(1),
        queryhound.scope("cancelled").run(async {
            emit_query("SELECT never reported");
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        }),
    )
    .await;
    assert!(
        cancelled.is_err(),
        "expected the scoped future to be cancelled by the timeout"
    );

    // A fresh scope afterward must behave normally: the cancelled scope's
    // registry entry must have been cleaned up rather than leaking or
    // leaving the registry in a broken state.
    let scoped = queryhound
        .scope("after-cancel")
        .run(async { emit_query("SELECT 2") })
        .await;
    assert_eq!(scoped.report.total_queries, 1);
    assert_eq!(scoped.report.groups[0].canonical_statement, "SELECT 2");

    drop(guard);
}

#[tokio::test]
async fn scope_cleanup_after_tokio_task_abort_leaves_the_registry_usable() {
    let (queryhound, guard) = install();

    let spawned = {
        let queryhound = queryhound.clone();
        tokio::spawn(async move {
            queryhound
                .scope("cancelled scope")
                .run(std::future::pending::<()>())
                .await
        })
    };

    tokio::task::yield_now().await;
    spawned.abort();
    let _ = spawned.await;

    // Only observable, public-API behavior is checked here: a later scope
    // must work normally, with no leaked or misattributed events. (Direct
    // registry-size verification lives in a `cfg(test)`-only unit test in
    // `src/scope.rs`, since that diagnostic is not part of the public
    // API.)
    let scoped = queryhound
        .scope("after-abort")
        .run(async { emit_query("SELECT 2") })
        .await;
    assert_eq!(scoped.report.total_queries, 1);
    assert_eq!(scoped.report.groups[0].canonical_statement, "SELECT 2");

    drop(guard);
}

#[tokio::test]
async fn concurrent_scopes_do_not_mix_queries() {
    let (queryhound, guard) = install();

    let (scoped_a, scoped_b) = tokio::join!(
        queryhound.scope("a").run(async {
            for _ in 0..3 {
                emit_query("SELECT from a");
                tokio::task::yield_now().await;
            }
        }),
        queryhound.scope("b").run(async {
            for _ in 0..5 {
                emit_query("SELECT from b");
                tokio::task::yield_now().await;
            }
        }),
    );

    assert_eq!(scoped_a.report.total_queries, 3);
    assert_eq!(scoped_b.report.total_queries, 5);
    assert_eq!(
        scoped_a.report.groups[0].canonical_statement,
        "SELECT from a"
    );
    assert_eq!(
        scoped_b.report.groups[0].canonical_statement,
        "SELECT from b"
    );

    drop(guard);
}

#[tokio::test]
async fn bare_tokio_spawn_does_not_inherit_the_scope() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("operation")
        .run(async {
            tokio::spawn(async {
                emit_query("SELECT from an uninstrumented spawned task");
            })
            .await
            .unwrap();
        })
        .await;

    assert_eq!(
        scoped.report.total_queries, 0,
        "a bare tokio::spawn must not inherit the parent scope"
    );

    drop(guard);
}

#[tokio::test]
async fn explicitly_instrumented_tokio_spawn_inherits_the_scope() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("operation")
        .run(async {
            let span = tracing::Span::current();
            tokio::spawn(
                async {
                    emit_query("SELECT from an instrumented spawned task");
                }
                .instrument(span),
            )
            .await
            .unwrap();
        })
        .await;

    assert_eq!(scoped.report.total_queries, 1);
    assert_eq!(
        scoped.report.groups[0].canonical_statement,
        "SELECT from an instrumented spawned task"
    );

    drop(guard);
}

#[tokio::test]
async fn slow_warn_level_query_events_are_captured_like_normal_ones() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("scope")
        .run(async {
            emit_query("SELECT fast");
            emit_slow_query("SELECT slow");
        })
        .await;

    assert_eq!(scoped.report.total_queries, 2);
    let statements: Vec<&str> = scoped
        .report
        .groups
        .iter()
        .map(|g| g.canonical_statement.as_str())
        .collect();
    assert!(statements.contains(&"SELECT fast"));
    assert!(statements.contains(&"SELECT slow"));

    drop(guard);
}

#[tokio::test]
async fn scoped_output_is_preserved_alongside_the_report() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("scope")
        .run(async {
            emit_query("SELECT 1");
            emit_query("SELECT 1");
            vec!["a", "b", "c"]
        })
        .await;

    assert_eq!(scoped.output, vec!["a", "b", "c"]);
    assert_eq!(scoped.report.total_queries, 2);

    drop(guard);
}

#[tokio::test]
async fn a_scoped_future_returning_an_application_error_still_produces_a_report() {
    let (queryhound, guard) = install();

    #[derive(Debug, PartialEq)]
    struct AppError(&'static str);

    let scoped: queryhound::ScopedOutput<Result<u32, AppError>> = queryhound
        .scope("scope")
        .run(async {
            emit_query("SELECT 1");
            Err(AppError("something went wrong"))
        })
        .await;

    // The report is still produced, and the error is preserved exactly,
    // never inspected, converted, or flattened by QueryHound.
    assert_eq!(scoped.report.total_queries, 1);
    assert_eq!(scoped.output, Err(AppError("something went wrong")));

    drop(guard);
}

#[tracing::instrument]
async fn load_orders_for(user_id: u32) {
    emit_query("SELECT * FROM orders WHERE user_id = $1");
}

#[tokio::test]
async fn violations_list_the_spans_the_query_ran_from() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("list users")
        .run(async {
            // Created inside the scope, so the scope span is its parent.
            async {
                for user_id in 0..4 {
                    load_orders_for(user_id).await;
                }
                emit_query("SELECT * FROM orders WHERE user_id = $1");
            }
            .instrument(tracing::info_span!("list_users"))
            .await;
        })
        .await;

    let group = &scoped.report.groups[0];
    assert_eq!(group.executions, 5);
    assert_eq!(
        group.origins,
        vec![
            "list_users > load_orders_for".to_owned(),
            "list_users".to_owned()
        ]
    );
    let text = scoped.report.to_string();
    assert!(
        text.contains("Executed from:\n  list_users > load_orders_for\n  list_users\n"),
        "{text}"
    );

    drop(guard);
}

#[tokio::test]
async fn origins_stop_at_the_scope_and_skip_nested_scope_spans() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("outer")
        .run(async {
            async {
                // The inner scope ends before this query: its span is
                // skipped, and the path stops at the outer scope.
                let inner = queryhound.scope("inner").run(async {}).await;
                assert!(inner.report.groups.is_empty());
                emit_query("SELECT 1");
            }
            .instrument(tracing::info_span!("request"))
            .await;
        })
        .instrument(tracing::info_span!("outside_the_scope"))
        .await;

    assert_eq!(scoped.report.groups[0].origins, vec!["request".to_owned()]);

    drop(guard);
}

#[tokio::test]
async fn a_scope_over_its_query_budget_is_not_clean() {
    let (queryhound, guard) = install();

    let scoped = queryhound
        .scope("list users")
        .query_budget(2)
        .run(async {
            emit_query("SELECT id FROM users");
            emit_query("SELECT * FROM orders WHERE user_id = $1");
            emit_query("SELECT * FROM orders WHERE user_id = $1");
        })
        .await;

    assert_eq!(scoped.report.total_queries, 3);
    assert!(!scoped.report.is_clean());
    assert!(
        scoped
            .report
            .to_string()
            .contains("Query budget exceeded: the scope ran 3 queries; its budget is 2.")
    );

    drop(guard);
}

#[tokio::test]
async fn a_scope_seen_by_its_layer_is_observed() {
    let (queryhound, guard) = install();
    let scoped = queryhound.scope("scope").run(async {}).await;
    assert!(scoped.report.observed);
    assert!(!scoped.report.to_string().contains("warning:"));
    drop(guard);
}

#[tokio::test]
async fn a_scope_without_its_layer_installed_is_not_observed() {
    let (queryhound, _layer) = QueryHound::builder()
        .build()
        .expect("default configuration is valid");
    let guard = tracing::subscriber::set_default(tracing_subscriber::registry());

    let scoped = queryhound
        .scope("scope")
        .run(async { emit_query("SELECT 1") })
        .await;

    assert!(!scoped.report.observed);
    assert_eq!(scoped.report.total_queries, 0);
    assert!(scoped.report.to_string().starts_with(
        "queryhound detected no probable N+1 queries in scope \"scope\"\n\nwarning: no QueryHoundLayer"
    ));
    drop(guard);
}

#[tokio::test]
async fn require_observation_turns_an_unobserved_scope_into_a_violation() {
    let (queryhound, layer) = QueryHound::builder()
        .require_observation(true)
        .build()
        .expect("valid configuration");

    // Without the layer: not observed, so not clean.
    let guard = tracing::subscriber::set_default(tracing_subscriber::registry());
    let scoped = queryhound
        .scope("scope")
        .run(async { emit_query("SELECT 1") })
        .await;
    drop(guard);
    assert!(
        matches!(
            scoped.report.violations.as_slice(),
            [queryhound::QueryViolation::NotObserved { .. }]
        ),
        "{}",
        scoped.report
    );
    assert!(scoped.report.into_result().is_err());

    // With the layer: observed and clean.
    let guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));
    let scoped = queryhound
        .scope("scope")
        .run(async { emit_query("SELECT 1") })
        .await;
    drop(guard);
    scoped.report.assert_clean();
}

#[tokio::test]
async fn a_filter_that_disables_the_scope_span_is_detected() {
    use tracing_subscriber::filter::Targets;

    let (queryhound, layer) = QueryHound::builder()
        .build()
        .expect("default configuration is valid");
    // A global filter that only lets SQLx's events through also disables
    // QueryHound's scope span, so nothing can be attributed.
    let filter = Targets::new().with_target("sqlx::query", tracing::Level::DEBUG);
    let guard =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(layer).with(filter));

    let scoped = queryhound
        .scope("scope")
        .run(async { emit_query("SELECT 1") })
        .await;

    assert!(!scoped.report.observed);
    assert_eq!(scoped.report.total_queries, 0);
    drop(guard);
}
