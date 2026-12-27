//! Integration test against a real PostgreSQL server, through SQLx's
//! PostgreSQL driver. Runs only when `DATABASE_URL` is set, for example:
//!
//! ```text
//! DATABASE_URL=postgres://postgres:postgres@localhost/postgres \
//!     cargo test --all-features --test postgres_integration
//! ```
//!
//! Without it, every test returns early, so `cargo test` needs no database.
//! CI runs it against a PostgreSQL service container.
//!
//! `sqlx_integration.rs` covers the same path with SQLite; this file checks
//! that the PostgreSQL driver emits the same `sqlx::query` events, and
//! exercises PostgreSQL-only syntax: `$1` placeholders, dollar-quoted
//! strings and `= ANY($1)` / `IN ($1, $2, ...)` lists. It also checks that
//! grouping does not depend on the connection: lookups that fan out across
//! several pooled connections are grouped together.
//!
//! Like `sqlx_integration.rs`, it installs a *global* subscriber, shared by
//! every test in this file.

use std::sync::OnceLock;

use queryhound::{QueryHound, QueryViolation};
use sqlx::postgres::{PgPool, PgPoolOptions};
use tracing_subscriber::prelude::*;

fn shared_queryhound() -> QueryHound {
    static INSTANCE: OnceLock<QueryHound> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            let (queryhound, layer) = QueryHound::builder().build().expect("valid configuration");
            tracing_subscriber::registry().with(layer).init();
            queryhound
        })
        .clone()
}

/// Connects to `DATABASE_URL` with a single-connection pool, or returns
/// `None` (skipping the test) when it is not set.
async fn connect() -> Option<PgPool> {
    connect_with(1).await
}

/// Like [`connect`], with a pool of up to `max_connections` connections.
async fn connect_with(max_connections: u32) -> Option<PgPool> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set; skipping the PostgreSQL test");
        return None;
    };
    let pool = PgPoolOptions::new()
        .max_connections(max_connections)
        .connect(&url)
        .await
        .expect("connects to DATABASE_URL");
    Some(pool)
}

/// Creates a temporary `users` table (dropped with the connection) holding
/// five users, and returns their ids.
async fn seed(pool: &PgPool) -> Vec<i64> {
    sqlx::query("CREATE TEMPORARY TABLE users (id BIGSERIAL PRIMARY KEY, name TEXT NOT NULL)")
        .execute(pool)
        .await
        .expect("creates table");
    sqlx::query_scalar(
        "INSERT INTO users (name) SELECT 'user ' || n FROM generate_series(1, 5) AS n RETURNING id",
    )
    .fetch_all(pool)
    .await
    .expect("inserts users")
}

#[tokio::test]
async fn detects_a_repeated_child_select_against_real_postgres() {
    let Some(pool) = connect().await else { return };
    let queryhound = shared_queryhound();
    let ids = seed(&pool).await;

    let scoped = queryhound
        .scope("list users and re-fetch each one")
        .run(async {
            for id in &ids {
                sqlx::query("SELECT id, name FROM users WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("selects one user");
            }
        })
        .await;

    let report = scoped.report;
    assert!(report.observed, "{report}");
    assert_eq!(report.total_queries, 5, "{report}");
    match report.violations.as_slice() {
        [
            QueryViolation::RepeatedSelect {
                statement,
                executions: 5,
                threshold: 3,
                ..
            },
        ] => assert!(statement.contains("WHERE id = $1")),
        other => panic!("expected one repeated SELECT, got {other:?}\n{report}"),
    }
}

#[tokio::test]
async fn a_batched_lookup_is_clean() {
    let Some(pool) = connect().await else { return };
    let queryhound = shared_queryhound();
    let ids = seed(&pool).await;

    let scoped = queryhound
        .scope("batched lookup")
        .query_budget(1)
        .run(async {
            sqlx::query("SELECT id, name FROM users WHERE id = ANY($1)")
                .bind(&ids)
                .fetch_all(&pool)
                .await
                .expect("selects users")
                .len()
        })
        .await;

    assert_eq!(scoped.output, 5);
    scoped.report.assert_clean();
}

#[tokio::test]
async fn in_lists_and_dollar_quotes_group_with_normalize_literals() {
    let Some(pool) = connect().await else { return };
    // The shared instance (which owns the global subscriber) does not
    // normalize literals, so the groups below are compared with the
    // public `grouping_key` function instead.
    let queryhound = shared_queryhound();
    let ids = seed(&pool).await;

    let scoped = queryhound
        .scope("chunked lookups")
        .run(async {
            // Four lookups with lists of different lengths and a
            // dollar-quoted comment that contains a quote.
            for chunk in 1..=4 {
                let placeholders: Vec<String> = (1..=chunk).map(|n| format!("${n}")).collect();
                let sql = format!(
                    "SELECT id, $$it's a note$$ AS note FROM users WHERE id IN ({})",
                    placeholders.join(", ")
                );
                // Only placeholders are interpolated, never values.
                let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
                for id in &ids[..chunk] {
                    query = query.bind(id);
                }
                query.fetch_all(&pool).await.expect("selects users");
            }
        })
        .await;

    let report = scoped.report;
    assert_eq!(report.total_queries, 4, "{report}");
    assert_eq!(
        report.groups.len(),
        4,
        "without normalize_literals, list lengths are separate groups: {report}"
    );
    assert!(
        report
            .groups
            .iter()
            .all(|group| group.canonical_statement.contains("$$it's a note$$")),
        "dollar-quoted text is kept verbatim: {report}"
    );
    let keys: std::collections::BTreeSet<String> = report
        .groups
        .iter()
        .map(|group| queryhound::fingerprint::grouping_key(&group.canonical_statement, true))
        .collect();
    assert_eq!(
        keys.len(),
        1,
        "with normalize_literals they share one key: {keys:?}"
    );
}

/// One "author lookup" that holds its connection for a moment, so that
/// concurrent lookups cannot all reuse the same pooled connection. Returns
/// the PostgreSQL backend PID that served it.
async fn lookup_author(pool: &PgPool, id: i64) -> i32 {
    let (pid, _id): (i32, i64) =
        sqlx::query_as("SELECT pg_backend_pid(), $1::BIGINT AS id FROM pg_sleep(0.1)")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("looks up one author");
    pid
}

#[tokio::test]
async fn repeated_lookups_across_pooled_connections_are_grouped_together() {
    let Some(pool) = connect_with(5).await else {
        return;
    };
    let queryhound = shared_queryhound();

    let scoped = queryhound
        .scope("author lookups fanned out across the pool")
        .run(async {
            // Concurrent, in the scope's own task: each lookup checks out
            // its own connection while the others still hold theirs.
            let pids = tokio::join!(
                lookup_author(&pool, 1),
                lookup_author(&pool, 2),
                lookup_author(&pool, 3),
                lookup_author(&pool, 4),
                lookup_author(&pool, 5),
            );
            <[i32; 5]>::from(pids)
        })
        .await;

    let distinct_pids: std::collections::BTreeSet<i32> = scoped.output.into_iter().collect();
    assert!(
        distinct_pids.len() > 1,
        "the lookups should run on several connections, got backends {distinct_pids:?}"
    );

    let report = scoped.report;
    assert!(report.observed, "{report}");
    assert_eq!(report.total_queries, 5, "{report}");
    match report.violations.as_slice() {
        [
            QueryViolation::RepeatedSelect {
                statement,
                executions: 5,
                threshold: 3,
                ..
            },
        ] => assert!(statement.contains("pg_backend_pid()")),
        other => panic!(
            "expected one repeated SELECT across {} connections, got {other:?}\n{report}",
            distinct_pids.len()
        ),
    }
}

#[tokio::test]
async fn a_batched_lookup_on_a_multi_connection_pool_is_clean() {
    let Some(pool) = connect_with(5).await else {
        return;
    };
    let queryhound = shared_queryhound();

    let scoped = queryhound
        .scope("batched author lookup")
        .query_budget(1)
        .run(async {
            sqlx::query_scalar::<_, i64>("SELECT id FROM unnest($1::BIGINT[]) AS t(id)")
                .bind([1_i64, 2, 3, 4, 5])
                .fetch_all(&pool)
                .await
                .expect("looks up all authors")
                .len()
        })
        .await;

    assert_eq!(scoped.output, 5);
    scoped.report.assert_clean();
}
