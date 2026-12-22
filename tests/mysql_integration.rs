//! Integration test against a real MySQL (or MariaDB) server, through
//! SQLx's MySQL driver. Runs only when `MYSQL_DATABASE_URL` is set, for
//! example:
//!
//! ```text
//! MYSQL_DATABASE_URL=mysql://root:root@localhost/queryhound \
//!     cargo test --all-features --test mysql_integration
//! ```
//!
//! Without it, every test returns early, so `cargo test` needs no database.
//! CI runs it against a MySQL service container.
//!
//! `sqlx_integration.rs` covers the same path with SQLite; this file checks
//! that the MySQL driver emits the same `sqlx::query` events, and exercises
//! MySQL syntax: `?` placeholders, backtick-quoted identifiers and
//! `IN (?, ?, ...)` lists.
//!
//! Like `sqlx_integration.rs`, it installs a *global* subscriber, shared by
//! every test in this file.

use std::sync::OnceLock;

use queryhound::{QueryHound, QueryViolation};
use sqlx::mysql::{MySqlPool, MySqlPoolOptions};
use tracing_subscriber::prelude::*;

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

/// Connects to `MYSQL_DATABASE_URL`, or returns `None` (skipping the test)
/// when it is not set. One connection, so the temporary table created by
/// [`seed`] is visible to every query of the test.
async fn connect() -> Option<MySqlPool> {
    let Ok(url) = std::env::var("MYSQL_DATABASE_URL") else {
        eprintln!("MYSQL_DATABASE_URL is not set; skipping the MySQL test");
        return None;
    };
    let pool = MySqlPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .expect("connects to MYSQL_DATABASE_URL");
    Some(pool)
}

/// Creates a temporary `users` table (dropped with the connection) holding
/// five users, and returns their ids.
async fn seed(pool: &MySqlPool) -> Vec<i64> {
    sqlx::query(
        "CREATE TEMPORARY TABLE `users` (`id` BIGINT AUTO_INCREMENT PRIMARY KEY, `name` TEXT NOT NULL)",
    )
    .execute(pool)
    .await
    .expect("creates table");
    sqlx::query(
        "INSERT INTO `users` (`name`) VALUES ('ana'), ('bia'), ('caio'), ('davi'), ('eva')",
    )
    .execute(pool)
    .await
    .expect("inserts users");
    sqlx::query_scalar("SELECT `id` FROM `users` ORDER BY `id`")
        .fetch_all(pool)
        .await
        .expect("selects ids")
}

#[tokio::test]
async fn detects_a_repeated_child_select_against_real_mysql() {
    let Some(pool) = connect().await else { return };
    let queryhound = shared_queryhound();
    let ids = seed(&pool).await;

    let scoped = queryhound
        .scope("list users and re-fetch each one")
        .run(async {
            for id in &ids {
                sqlx::query("SELECT `id`, `name` FROM `users` WHERE `id` = ?")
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
                grouping_key,
                executions: 5,
                threshold: 3,
                ..
            },
        ] => {
            assert!(statement.contains("WHERE `id` = ?"), "{statement}");
            assert_eq!(
                grouping_key, "select `id`, `name` from `users` where `id` = ?",
                "backtick-quoted identifiers are kept verbatim"
            );
        }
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
            let placeholders = vec!["?"; ids.len()].join(", ");
            let sql = format!("SELECT `id`, `name` FROM `users` WHERE `id` IN ({placeholders})");
            // Only placeholders are interpolated, never values.
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
            for id in &ids {
                query = query.bind(id);
            }
            query.fetch_all(&pool).await.expect("selects users").len()
        })
        .await;

    assert_eq!(scoped.output, 5);
    scoped.report.assert_clean();
}

#[tokio::test]
async fn in_lists_of_different_lengths_group_with_normalize_literals() {
    let Some(pool) = connect().await else { return };
    // The shared instance (which owns the global subscriber) does not
    // normalize literals, so the groups below are compared with the
    // public `grouping_key` function instead.
    let queryhound = shared_queryhound();
    let ids = seed(&pool).await;

    let scoped = queryhound
        .scope("chunked lookups")
        .run(async {
            for chunk in 1..=4 {
                let placeholders = vec!["?"; chunk].join(", ");
                let sql = format!(
                    "SELECT `id`, 'it''s a note' AS `note` FROM `users` WHERE `id` IN ({placeholders})"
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
    let keys: std::collections::BTreeSet<String> = report
        .groups
        .iter()
        .map(|group| queryhound::fingerprint::grouping_key(&group.canonical_statement, true))
        .collect();
    assert_eq!(
        keys.into_iter().collect::<Vec<_>>(),
        ["select `id`, ? as `note` from `users` where `id` in (...)"],
        "with normalize_literals they share one key"
    );
}
