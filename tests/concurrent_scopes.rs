//! Tests that concurrent QueryHound scopes running on a real multi-threaded
//! Tokio runtime -- potentially polled from different OS threads -- never
//! mix each other's queries.
//!
//! Unlike `tests/tracing_integration.rs` (which uses a thread-local default
//! subscriber and a single-threaded runtime to test span attribution
//! logic), these tests install one `QueryHoundLayer` as the *global*
//! default subscriber for the whole test binary and spawn many real Tokio
//! tasks across multiple worker threads, so a thread-local dispatcher
//! would not be sufficient.

use std::sync::OnceLock;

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

/// Returns a shared `QueryHound`, installing its layer as the process-wide
/// default subscriber exactly once. Every test in this file uses the same
/// underlying registry -- on purpose, since that is the realistic
/// deployment shape (one `QueryHound` installed once at startup and reused
/// by many concurrent operations), and it lets `cargo test`'s default
/// parallel test execution add even more real concurrency to these tests.
fn shared_queryhound() -> QueryHound {
    static INSTANCE: OnceLock<QueryHound> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            let (queryhound, layer) = QueryHound::builder()
                .build()
                .expect("default configuration is valid");
            tracing_subscriber::registry().with(layer).init();
            queryhound
        })
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_scopes_across_real_threads_do_not_mix_queries() {
    let queryhound = shared_queryhound();

    let mut handles = Vec::new();
    for task_id in 0..8u32 {
        let queryhound = queryhound.clone();
        handles.push(tokio::spawn(async move {
            let statement = format!("SELECT task_{task_id}");
            let scope_name = format!("concurrent-real-threads-{task_id}");
            let expected_executions = (task_id + 1) as usize;

            let scoped = queryhound
                .scope(scope_name)
                .run(async {
                    for _ in 0..expected_executions {
                        emit_query(&statement);
                        tokio::task::yield_now().await;
                    }
                })
                .await;

            (task_id, statement, expected_executions, scoped.report)
        }));
    }

    for handle in handles {
        let (task_id, statement, expected_executions, report) =
            handle.await.expect("task did not panic");
        assert_eq!(
            report.total_queries, expected_executions,
            "task {task_id} observed the wrong query count, indicating cross-scope contamination"
        );
        assert_eq!(
            report.groups.len(),
            1,
            "task {task_id} should see exactly one distinct statement"
        );
        assert_eq!(
            report.groups[0].canonical_statement, statement,
            "task {task_id} statement mismatch"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_one_concurrent_scope_does_not_disturb_others() {
    let queryhound = shared_queryhound();

    let long_running = {
        let queryhound = queryhound.clone();
        tokio::spawn(async move {
            tokio::time::timeout(
                std::time::Duration::from_millis(1),
                queryhound.scope("cancel-under-concurrency").run(async {
                    emit_query("SELECT should_not_be_reported");
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                }),
            )
            .await
        })
    };

    let mut survivors = Vec::new();
    for task_id in 0..4u32 {
        let queryhound = queryhound.clone();
        survivors.push(tokio::spawn(async move {
            let statement = format!("SELECT survivor_{task_id}");
            let scoped = queryhound
                .scope(format!("survivor-{task_id}"))
                .run(async {
                    emit_query(&statement);
                    tokio::task::yield_now().await;
                    emit_query(&statement);
                })
                .await;
            (statement, scoped.report)
        }));
    }

    let cancelled = long_running.await.expect("spawned task did not panic");
    assert!(
        cancelled.is_err(),
        "expected the long-running scope to be cancelled by its timeout"
    );

    for handle in survivors {
        let (statement, report) = handle.await.expect("task did not panic");
        assert_eq!(report.total_queries, 2);
        assert_eq!(report.groups[0].canonical_statement, statement);
    }
}
