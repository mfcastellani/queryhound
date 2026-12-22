//! The QueryHound guide: how to set it up, use it and read its reports.
//!
//! This module contains no code, only documentation. Its pages are kept in
//! `docs/guide/` in the repository and are compiled into these docs, so
//! their examples are checked by `cargo test` like any other doctest.
//!
//! - [`setup`]: installation, wiring the layer into your `tracing`
//!   subscriber, composing it with filters, and running several instances.
//! - [`scopes`]: running code inside a scope, in applications and in tests;
//!   per-request scopes with Tower and axum; nested scopes and spawned
//!   tasks.
//! - [`detection`]: how detection works, the configuration reference,
//!   repetition allowances, query budgets, statement canonicalization,
//!   reports, exporting reports, baselines, false positives, known
//!   limitations and performance.
//! - [`compatibility`]: supported SQLx and Rust versions, exactly what
//!   QueryHound reads from SQLx's query events, and SeaORM.
//! - [`stability`]: what each release may change: SemVer, deprecations,
//!   the MSRV, supported SQLx versions and databases.
//! - [`privacy`]: what QueryHound captures, and its safety guarantees.

#[doc = include_str!("../docs/guide/setup.md")]
pub mod setup {}

#[doc = include_str!("../docs/guide/scopes.md")]
pub mod scopes {}

#[doc = include_str!("../docs/guide/detection.md")]
pub mod detection {}

#[doc = include_str!("../docs/guide/compatibility.md")]
pub mod compatibility {}

#[doc = include_str!("../docs/guide/stability.md")]
pub mod stability {}

#[doc = include_str!("../docs/guide/privacy.md")]
pub mod privacy {}
