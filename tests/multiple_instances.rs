//! Regression tests for several independent `QueryHound` instances whose
//! layers are installed in the *same* subscriber -- for example, a library
//! and the application using it both relying on QueryHound.
//!
//! Before 0.3.0 this panicked inside `tracing-subscriber`
//! (`assertion failed: self.replace(val).is_none()`) the moment a scope
//! span was created, because every layer tried to insert its own marker
//! into the same span's extensions. Scope ids also started at `0` in every
//! instance, so even without the panic one instance's layer would have
//! mistaken another instance's scope for its own.
//!
//! Like `tests/tracing_integration.rs`, these tests emit synthetic events
//! shaped like SQLx's from the same thread that installs a thread-local
//! subscriber, so no global subscriber is needed.

use queryhound::QueryHound;
use tracing_subscriber::prelude::*;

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

/// Builds two independent instances and installs both of their layers in
/// one subscriber, as the default for the current thread.
fn install_two() -> (QueryHound, QueryHound, tracing::subscriber::DefaultGuard) {
    let (first, first_layer) = QueryHound::builder()
        .build()
        .expect("default configuration is valid");
    let (second, second_layer) = QueryHound::builder()
        .build()
        .expect("default configuration is valid");
    let subscriber = tracing_subscriber::registry()
        .with(first_layer)
        .with(second_layer);
    let guard = tracing::subscriber::set_default(subscriber);
    (first, second, guard)
}

#[tokio::test]
async fn two_layers_in_one_subscriber_do_not_panic() {
    let (first, second, _guard) = install_two();

    let first_scoped = first
        .scope("first")
        .run(async { emit_query("SELECT * FROM a WHERE id = $1") })
        .await;
    let second_scoped = second
        .scope("second")
        .run(async { emit_query("SELECT * FROM b WHERE id = $1") })
        .await;

    assert_eq!(first_scoped.report.total_queries, 1);
    assert_eq!(second_scoped.report.total_queries, 1);
}

#[tokio::test]
async fn each_instance_only_records_its_own_scopes() {
    let (first, second, _guard) = install_two();

    // Both are the first scope of their instance, and they run
    // concurrently on the same task -- the exact shape that used to collide
    // when every instance numbered its scopes from 0.
    let (first_scoped, second_scoped) = tokio::join!(
        first.scope("first").run(async {
            for _ in 0..2 {
                emit_query("SELECT * FROM a WHERE id = $1");
                tokio::task::yield_now().await;
            }
        }),
        second.scope("second").run(async {
            for _ in 0..5 {
                emit_query("SELECT * FROM b WHERE id = $1");
                tokio::task::yield_now().await;
            }
        }),
    );

    assert_eq!(first_scoped.report.total_queries, 2);
    assert!(first_scoped.report.is_clean());
    assert_eq!(second_scoped.report.total_queries, 5);
    assert!(!second_scoped.report.is_clean());
}

#[tokio::test]
async fn an_instance_sees_through_another_instances_nested_scope() {
    let (first, second, _guard) = install_two();

    // `second`'s scope is nested inside `first`'s. Instances are
    // independent, so `first` still attributes the queries to its own
    // (outer) scope instead of stopping at `second`'s span, and `second`
    // attributes them to its (inner) one.
    let outer = first
        .scope("outer, first instance")
        .run(async {
            second
                .scope("inner, second instance")
                .run(async {
                    for _ in 0..4 {
                        emit_query("SELECT * FROM orders WHERE user_id = $1");
                    }
                })
                .await
        })
        .await;
    let inner = outer.output;

    assert_eq!(outer.report.total_queries, 4);
    assert!(!outer.report.is_clean());
    assert_eq!(inner.report.total_queries, 4);
    assert!(!inner.report.is_clean());
}

#[tokio::test]
async fn nested_scopes_of_the_same_instance_still_do_not_duplicate() {
    let (first, _second, _guard) = install_two();

    let outer = first
        .scope("outer")
        .run(async {
            emit_query("SELECT 'outer'");
            first
                .scope("inner")
                .run(async { emit_query("SELECT 'inner'") })
                .await
        })
        .await;

    assert_eq!(outer.report.total_queries, 1);
    assert_eq!(outer.output.report.total_queries, 1);
}
