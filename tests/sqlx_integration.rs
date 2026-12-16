//! Integration test using real SQLx query execution against an in-memory
//! SQLite database.
//!
//! This exercises the full path -- real SQLx query execution, real
//! `tracing` events (not synthetic ones), through [`QueryHoundLayer`],
//! into a [`QueryReport`] -- rather than just the tracing layer in
//! isolation.
//!
//! SQLite is used here purely so this test needs no external services or
//! Docker. SQLx's query-completion tracing event is emitted by a single
//! backend-agnostic `QueryLogger` shared by the SQLite, PostgreSQL, and
//! MySQL drivers (see `docs/guide/compatibility.md` and `src/event.rs`), so this test is representative of QueryHound's
//! primary target -- PostgreSQL-style applications -- and not just an
//! SQLite-specific code path.
//!
//! # Why this test installs a *global* default subscriber
//!
//! `sqlx-sqlite` runs each connection on a dedicated background OS thread
//! (see `sqlx-sqlite`'s `connection/worker.rs`), since SQLite's C API is
//! blocking. That means the tracing event for a completed query is
//! emitted from that worker thread, not from whichever task called
//! `.fetch_all(...)` / `.execute(...)`. A thread-local override installed
//! with `tracing::subscriber::set_default` (as `tests/tracing_integration.rs`
//! uses for synthetic, same-thread events) is therefore **not** visible to
//! it. QueryHoundLayer must be installed as part of the process's *global*
//! default subscriber for it to reliably observe real SQLx query events --
//! see `docs/guide/setup.md` for the full explanation. Because a global default can
//! only be installed once per process, every test in this file shares one
//! `QueryHound` instance.

use std::sync::OnceLock;

use queryhound::{QueryHound, QueryViolation, ViolationKind};
use sqlx::Row;
use sqlx::sqlite::SqlitePoolOptions;
use tracing_subscriber::prelude::*;

fn shared_queryhound() -> QueryHound {
    static INSTANCE: OnceLock<QueryHound> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            // The default `repetition_threshold` of 3 is exactly what
            // both tests below rely on.
            let (queryhound, layer) = QueryHound::builder()
                .build()
                .expect("default configuration is valid");
            tracing_subscriber::registry().with(layer).init();
            queryhound
        })
        .clone()
}

#[tokio::test]
async fn detects_a_repeated_child_select_against_real_sqlite() {
    let queryhound = shared_queryhound();

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("connects");

    // 1. Create a simple users table.
    sqlx::query("CREATE TABLE detects_repeated_users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
        .execute(&pool)
        .await
        .expect("creates table");

    // 2. Insert several users.
    for name in ["alice", "bob", "carol", "dave", "erin"] {
        sqlx::query("INSERT INTO detects_repeated_users (name) VALUES (?)")
            .bind(name)
            .execute(&pool)
            .await
            .expect("inserts user");
    }

    let scoped = queryhound
        .scope("list users and re-fetch each one")
        .run(async {
            // 3. Execute one initial select.
            let ids: Vec<i64> = sqlx::query("SELECT id FROM detects_repeated_users")
                .fetch_all(&pool)
                .await
                .expect("selects ids")
                .iter()
                .map(|row| row.get(0))
                .collect();

            // 4. Execute the same child select repeatedly (an N+1 pattern:
            // one query per row from the initial select).
            for id in &ids {
                sqlx::query("SELECT id, name FROM detects_repeated_users WHERE id = ?")
                    .bind(*id)
                    .fetch_optional(&pool)
                    .await
                    .expect("selects one user");
            }

            ids.len()
        })
        .await;

    // The future's own output is preserved untouched alongside the report.
    assert_eq!(scoped.output, 5);

    let report = &scoped.report;

    // Setup queries ran outside the scope and must not leak into it: one
    // initial SELECT plus five repeated child SELECTs.
    assert!(report.observed, "the layer must see the scope: {report}");
    assert_eq!(report.total_queries, 6);
    assert_eq!(report.groups.len(), 2);

    // 5. Confirm that QueryHound detects the repeated query group.
    assert!(
        !report.is_clean(),
        "5 repeated child SELECTs above a threshold of 3 must be flagged"
    );

    let Some(QueryViolation::RepeatedSelect {
        statement,
        executions,
        threshold,
        ..
    }) = report
        .violations
        .iter()
        .find(|violation| violation.kind() == ViolationKind::RepeatedSelect)
    else {
        panic!("a repeated-select violation was expected: {report}");
    };
    assert_eq!(*executions, 5);
    assert_eq!(*threshold, 3);
    assert!(statement.contains("WHERE id = ?"));

    // Real, driver-reported row counts, tracked as two independent fields
    // (never summed). Note the values are *not* symmetric: this
    // `fetch_optional` on `SELECT ... WHERE id = ?` reports
    // rows_affected=0 per execution (unlike the unconditional `fetch_all`
    // SELECT the feasibility spike observed reporting rows_affected=1),
    // while rows_returned=1 per execution, since each lookup finds exactly
    // one row. This is exactly the kind of driver/statement-dependent
    // variation `QueryGroup`'s docs warn about -- see also
    // `detector::tests::rows_affected_and_rows_returned_remain_independent`.
    let repeated_group = report
        .groups
        .iter()
        .find(|g| g.canonical_statement.contains("WHERE id = ?"))
        .expect("the repeated group is present");
    assert_eq!(repeated_group.total_rows_affected, Some(0));
    assert_eq!(repeated_group.total_rows_returned, Some(5));
}

#[tokio::test]
async fn a_single_query_per_row_batched_up_front_is_clean() {
    let queryhound = shared_queryhound();

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("connects");

    sqlx::query("CREATE TABLE batched_users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
        .execute(&pool)
        .await
        .expect("creates table");
    for name in ["alice", "bob", "carol"] {
        sqlx::query("INSERT INTO batched_users (name) VALUES (?)")
            .bind(name)
            .execute(&pool)
            .await
            .expect("inserts user");
    }

    let scoped = queryhound
        .scope("list users in one batch")
        .run(async {
            sqlx::query("SELECT id, name FROM batched_users")
                .fetch_all(&pool)
                .await
                .expect("selects all users");
        })
        .await;

    assert!(scoped.report.observed, "{}", scoped.report);
    scoped.report.assert_clean();
}
