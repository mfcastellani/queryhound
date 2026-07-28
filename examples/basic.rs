//! Run with:
//!
//! ```text
//! cargo run --example basic
//! ```
//!
//! Demonstrates a clean scope and a scope that trips the repeated-SELECT
//! heuristic, using an in-memory SQLite database so the example needs no
//! external services. Also demonstrates that `.run(...)` preserves the
//! scoped future's own output via [`queryhound::ScopedOutput`].

use queryhound::QueryHound;
use sqlx::Row;
use sqlx::sqlite::SqlitePoolOptions;
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (queryhound, layer) = QueryHound::builder().repetition_threshold(3).build()?;

    // QueryHound never installs a tracing subscriber itself: this
    // application owns composing and installing it. `QueryHoundLayer` is
    // installed here as part of the *global* default subscriber (`.init()`
    // sets the global default), which is required for it to reliably
    // observe real SQLx events -- see the crate docs and README for why a
    // thread-local override is not sufficient.
    tracing_subscriber::registry()
        .with(layer)
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .try_init()
        .expect("no subscriber has been installed yet");

    // A single pooled connection keeps this example's query counts
    // deterministic: sqlx's SQLite driver logs a `PRAGMA` per newly
    // established connection, and pinning `max_connections` to `1` avoids
    // an extra connection (and its `PRAGMA`) appearing partway through.
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;

    sqlx::query("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
        .execute(&pool)
        .await?;
    for name in ["alice", "bob", "carol", "dave"] {
        sqlx::query("INSERT INTO users (name) VALUES (?)")
            .bind(name)
            .execute(&pool)
            .await?;
    }

    // A clean scope: one query fetching everything it needs up front. Its
    // future returns the user count, demonstrating that `.run(...)`
    // preserves that output in `ScopedOutput::output` alongside the report.
    let scoped = queryhound
        .scope("list user names")
        .run(async {
            let rows = sqlx::query("SELECT id, name FROM users")
                .fetch_all(&pool)
                .await
                .expect("query succeeds");
            rows.len()
        })
        .await;
    println!("--- clean scope ---\n{}\n", scoped.report);
    println!("scope output (user count): {}\n", scoped.output);
    scoped.report.assert_clean();

    // A scope with an N+1 pattern: one query to list users, then one
    // additional query per user to "look up" the same user again.
    let scoped = queryhound
        .scope("list users and re-fetch each one")
        .run(async {
            let ids: Vec<i64> = sqlx::query("SELECT id FROM users")
                .fetch_all(&pool)
                .await
                .expect("query succeeds")
                .iter()
                .map(|row| row.get(0))
                .collect();

            for id in &ids {
                sqlx::query("SELECT id, name FROM users WHERE id = ?")
                    .bind(*id)
                    .fetch_optional(&pool)
                    .await
                    .expect("query succeeds");
            }

            ids.len()
        })
        .await;
    println!("--- scope with an N+1 pattern ---\n{}\n", scoped.report);
    println!("scope output (user count): {}\n", scoped.output);

    match scoped.report.into_result() {
        Ok(_) => unreachable!("this scope is expected to trip the repeated-SELECT heuristic"),
        Err(violation) => println!("into_result() returned an error, as expected:\n{violation}"),
    }

    Ok(())
}
