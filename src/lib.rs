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
//! Install the layer in the process's **global** default subscriber, not a
//! thread-local override: some SQLx drivers run queries on their own
//! background thread. In tests, share one [`QueryHound`] across the whole
//! process. See [`guide::setup`] and [`guide::scopes`].
//!
//! QueryHound only sees the queries SQLx logs: keep SQLx's statement logging
//! on, and don't let a global filter drop SQLx's `sqlx::query` events or
//! QueryHound's `queryhound::scope` span. A scope the layer never saw gets a
//! [`QueryViolation::NotObserved`], so a misconfigured subscriber fails
//! your tests instead of letting them pass vacuously (see
//! [`require_observation`](QueryHoundBuilder::require_observation)).
//!
//! # Crate features
//!
//! All off by default:
//!
//! - `regex`: regex ignore patterns
//!   ([`QueryHoundBuilder::ignore_statement_regex`]).
//! - `serde`: `Serialize`/`Deserialize` for [`QueryReport`] and the types
//!   in it.
//! - `json`: [`QueryReport::to_json`] and [`QueryReport::to_json_pretty`].
//!   Turns on `serde`.
//! - `tower`: [`tower::ScopeLayer`], middleware that runs every request of
//!   a Tower-based server (axum, tonic, ...) in its own scope.
//!
//! # Guide
//!
//! The [`guide`] module covers everything beyond the API reference:
//!
//! - [`guide::setup`]: installation, subscriber setup, filters, multiple
//!   instances.
//! - [`guide::scopes`]: application and test usage, [`ScopedOutput`],
//!   per-request scopes, nested scopes, spawned tasks.
//! - [`guide::detection`]: configuration, repetition allowances, query
//!   budgets, canonicalization, reports, exporting reports, baselines,
//!   false positives, known limitations, performance.
//! - [`guide::compatibility`]: supported SQLx and Rust versions, SeaORM.
//! - [`guide::stability`]: SemVer, deprecations, MSRV and SQLx support
//!   policies.
//! - [`guide::privacy`]: what QueryHound captures, safety guarantees.
//!
//! # What QueryHound does *not* do
//!
//! QueryHound is deliberately focused. It does not parse SQL into an AST,
//! recommend eager-loading strategies, inspect query plans, proxy your
//! database connection, install a tracing subscriber, or integrate with
//! OpenTelemetry/Prometheus/Sentry. It never captures bind parameter
//! values, but it does capture the SQL text, so treat reports as
//! potentially sensitive (see [`guide::privacy`]).

mod baseline;
mod config;
mod detector;
mod event;
pub mod fingerprint;
pub mod guide;
mod layer;
mod report;
mod scope;
#[cfg(feature = "tower")]
#[cfg_attr(docsrs, doc(cfg(feature = "tower")))]
pub mod tower;

pub use baseline::{Baseline, BaselineError};
#[cfg(feature = "regex")]
#[cfg_attr(docsrs, doc(cfg(feature = "regex")))]
pub use config::IgnoredRegexPattern;
pub use config::{ConfigError, QueryHoundBuilder, QueryHoundConfig, RepetitionAllowance};
pub use layer::QueryHoundLayer;
pub use report::{QueryGroup, QueryReport, QueryViolation, QueryViolationError, ViolationKind};
pub use scope::{QueryHound, ScopeBuilder, ScopedOutput};

/// Compiles and runs the README's code examples as doctests, so they cannot
/// silently drift from the real API. Exists only under `cargo test`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
