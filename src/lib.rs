#![deny(missing_docs)]
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, feature(doc_cfg))]
//! QueryHound detects probable N+1 database query patterns in
//! applications that use [SQLx](https://docs.rs/sqlx) and
//! [`tracing`](https://docs.rs/tracing).
//!
//! # The problem
//!
//! An N+1 query pattern happens when code executes one query to fetch a
//! list of rows, then executes one additional query per row to fetch
//! related data, instead of fetching that related data in a single batched
//! query. It is easy to introduce accidentally (for example, inside a
//! loop over the results of an earlier query) and easy to miss in code
//! review, because each individual query looks correct in isolation.
//!
//! QueryHound does not analyze your code or your query plans. It observes
//! the tracing events SQLx already emits for every query it executes,
//! groups the ones that ran inside an explicit scope by their structurally
//! canonical form, and flags any group that repeats more than a configured
//! number of times. Repetition of a structurally identical `SELECT` is a
//! strong -- but not certain -- signal of an N+1 pattern, so QueryHound
//! reports *probable* N+1 queries, not proven ones.
//!
//! # Quick start
//!
//! `QueryHound::builder().build()` gives you a [`QueryHound`] handle and a
//! [`QueryHoundLayer`]. **QueryHound never installs a tracing subscriber
//! itself** -- your application owns that. Compose the layer into your own
//! `tracing_subscriber::Registry` (alongside `fmt::layer()` or anything
//! else you use) and install *that* as usual:
//!
//! ```
//! use queryhound::QueryHound;
//! use tracing_subscriber::prelude::*;
//!
//! # async fn load_users_and_orders() -> Result<(), Box<dyn std::error::Error>> {
//! #     Ok(())
//! # }
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let (queryhound, layer) = QueryHound::builder()
//!         .repetition_threshold(3)
//!         .build()?;
//!
//!     // Do not silently ignore initialization errors: propagate them
//!     // like any other startup failure.
//!     tracing_subscriber::registry()
//!         .with(layer)
//!         .with(tracing_subscriber::fmt::layer())
//!         .try_init()?;
//!
//!     let scoped = queryhound
//!         .scope("load users and their orders")
//!         .run(async { load_users_and_orders().await })
//!         .await;
//!
//!     scoped.report.assert_clean();
//!     scoped.output?;
//!
//!     Ok(())
//! }
//! ```
//!
//! **Install the layer as part of the process's *global* default
//! subscriber** (`try_init()` / `.init()` / `set_global_default`), not
//! merely a thread-local override (`tracing::subscriber::set_default`).
//! Some SQLx drivers execute queries on a dedicated background thread --
//! verified for `sqlx-sqlite`, whose connection worker runs on its own
//! `std::thread` because SQLite's C API is blocking -- so a thread-local
//! override installed on the calling task's thread is never seen by that
//! worker thread. A global default is visible from every thread and does
//! not have this problem. See the README's "Tracing subscriber setup"
//! section for the full explanation, including how to compose QueryHound's
//! layer with an existing `fmt` layer and how to scope filtering to just
//! one of them.
//!
//! The same requirement applies in tests, where a global default can only
//! be installed once per process: share one [`QueryHound`] handle across
//! tests (for example, behind a `std::sync::OnceLock`) rather than
//! installing a fresh subscriber per test. See the README's "Test usage"
//! section and `tests/sqlx_integration.rs` for a complete, runnable
//! pattern.
//!
//! # `ScopedOutput`
//!
//! [`ScopeBuilder::run`] returns a [`ScopedOutput<T>`], pairing the value
//! your future produced with the [`QueryReport`]. QueryHound never
//! inspects or flattens that value, even when it is itself a `Result`:
//!
//! ```
//! # use queryhound::QueryHound;
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! # let (queryhound, _layer) = QueryHound::builder().build()?;
//! # async fn load_users() -> Result<Vec<u32>, std::io::Error> { Ok(vec![1, 2, 3]) }
//! let scoped = queryhound.scope("load users").run(load_users()).await;
//! // scoped: queryhound::ScopedOutput<Result<Vec<u32>, std::io::Error>>
//! scoped.report.assert_clean();
//! let users = scoped.output?;
//! # let _ = users;
//! # Ok(())
//! # }
//! ```
//!
//! # Nested scopes
//!
//! A query belongs only to the **nearest** active QueryHound scope in the
//! `tracing` span ancestry -- never to an outer scope it happens to be
//! nested inside, and never duplicated across both. See
//! [`ScopeBuilder::run`] and `tests/tracing_integration.rs` for a worked
//! example. This is fixed MVP behavior; there is no configuration to
//! change nested-scope propagation.
//!
//! # Multiple instances
//!
//! Several independent [`QueryHound`] instances may install their layers in
//! the same subscriber. Each one records queries only into its own scopes
//! and ignores the others' scope spans entirely, so the nearest-scope rule
//! above applies among the scopes of one instance. See
//! `tests/multiple_instances.rs`.
//!
//! # Spawned tasks
//!
//! A bare `tokio::spawn` does not inherit the ambient tracing span, so
//! queries made inside it are **not** attributed to the spawning scope:
//!
//! ```rust,ignore
//! queryhound.scope("operation").run(async {
//!     tokio::spawn(async {
//!         execute_query().await; // not counted toward "operation"
//!     }).await.unwrap();
//! }).await;
//! ```
//!
//! Capture the current span and instrument the spawned future explicitly
//! to restore attribution:
//!
//! ```rust,ignore
//! use tracing::Instrument;
//!
//! queryhound.scope("operation").run(async {
//!     let span = tracing::Span::current();
//!     tokio::spawn(async {
//!         execute_query().await; // now counted toward "operation"
//!     }.instrument(span)).await.unwrap();
//! }).await;
//! ```
//!
//! QueryHound does not, and will not, automatically instrument
//! `tokio::spawn` for you.
//!
//! # What QueryHound does *not* do
//!
//! This is a focused MVP. It does not parse SQL into an AST, recommend
//! eager-loading strategies, inspect query plans, proxy your database
//! connection, or integrate with OpenTelemetry/Prometheus/Sentry. See the
//! README for the full list of non-goals and the project roadmap.
//!
//! # Privacy
//!
//! QueryHound does not capture SQLx bind parameter values, connection
//! strings, or credentials. It only reads the fields SQLx's own
//! query-logging tracing event already exposes: the SQL text (as SQLx
//! recorded it, with placeholders in place of bound values), row counts,
//! and durations.
//!
//! QueryHound **does** capture the SQL statement text exactly as SQLx
//! recorded it. If your application builds SQL by interpolating values
//! directly into the statement string rather than binding them, those
//! interpolated values -- potentially including sensitive data -- will
//! appear in `QueryReport`s. Prefer bound parameters, and treat reports as
//! potentially sensitive diagnostic artifacts. QueryHound cannot sanitize
//! arbitrary dynamically generated SQL. See the README's "SQL privacy"
//! section for examples.
//!
//! # Row-count semantics
//!
//! [`QueryGroup::total_rows_returned`] and
//! [`QueryGroup::total_rows_affected`] are independent, driver-provided
//! metrics that are never combined or used for classification: SQLite, for
//! example, reports a non-zero `rows_affected` for a plain `SELECT`. See
//! [`QueryGroup`]'s documentation.
//!
//! # SQLx compatibility
//!
//! QueryHound 0.3.x is tested against SQLx 0.8.x and 0.9.x.
//!
//! QueryHound observes SQLx tracing events and does not depend directly on
//! SQLx public types. Changes to SQLx's tracing targets or field names may
//! require a QueryHound compatibility update.
//!
//! | QueryHound  | Tested SQLx  | Status     |
//! |-------------|--------------|------------|
//! | 0.3.x       | 0.8.6, 0.9.1 | Supported  |
//! | 0.1.x–0.2.x | 0.8.6        | Superseded |
//!
//! It reads the `sqlx::query` tracing target and the `db.statement`,
//! `summary`, `rows_affected`, `rows_returned`, and `elapsed_secs` fields
//! emitted by `sqlx_core::logger::QueryLogger`. See the README for the
//! full compatibility notes, including how QueryHound reconstructs the
//! statement text when SQLx leaves `db.statement` empty.

mod config;
mod detector;
mod event;
pub mod fingerprint;
mod layer;
mod report;
mod scope;

#[cfg(feature = "regex")]
#[cfg_attr(docsrs, doc(cfg(feature = "regex")))]
pub use config::IgnoredRegexPattern;
pub use config::{ConfigError, QueryHoundBuilder, QueryHoundConfig};
pub use event::QueryEvent;
pub use layer::QueryHoundLayer;
pub use report::{QueryGroup, QueryReport, QueryViolation, QueryViolationError, ViolationKind};
pub use scope::{QueryHound, ScopeBuilder, ScopedOutput};

/// Compiles and runs the README's code examples as doctests, so they cannot
/// silently drift from the real API. Exists only under `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
