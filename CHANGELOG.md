# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - Unreleased

Initial MVP release. Never published; the API below reflects the current,
final pre-release state, not a diff against a prior published version.

### Added

- `QueryHoundLayer`, a `tracing_subscriber::Layer` that observes SQLx
  `sqlx::query` completion events. QueryHound never installs a tracing
  subscriber itself (no `set_global_default`, `set_default`, `init`, or
  `try_init` call anywhere in the library); composing and installing the
  subscriber is the application's responsibility.
- `QueryHound` and the scoped `.scope(name).run(future)` API for associating
  queries with an explicit operation. `.run(future)` returns a
  `ScopedOutput<T>`, preserving the future's own output (including an
  unmodified `Result`) alongside the `QueryReport`, and guarantees scope
  cleanup via an RAII guard on normal completion, cancellation, panics, and
  `tokio` task abortion.
- Nested-scope semantics: a query belongs only to the nearest active scope
  in the `tracing` span ancestry; it is never duplicated into an outer
  scope.
- `SqlxEventAdapter`, an internal adapter isolating all knowledge of SQLx's
  tracing field names (`sqlx::query` target; `db.statement`/`summary`
  fallback; `rows_affected`/`rows_returned`; `elapsed_secs` preferred over
  parsing the human-readable `elapsed` debug field) from the rest of the
  crate. Tolerates missing and unknown fields without panicking, and
  accepts both normal (`DEBUG`) and slow-query (`WARN`) events.
- Deterministic SQL canonicalization and grouping (`fingerprint` module).
- Repeated-`SELECT` detection with a configurable `repetition_threshold`.
- Per-scope query count limits (`maximum_queries_per_scope`) with truncation
  reporting.
- Substring-based statement ignore rules.
- Structured `QueryReport` with deterministic ordering, `Display`
  formatting, and `assert_clean()` / `into_result()` helpers.
  `QueryGroup` tracks `total_rows_returned` and `total_rows_affected` as
  independent, saturating-arithmetic metrics that are never combined or
  used for classification.
- Unit tests, tracing integration tests, concurrent-scope tests (including
  real multi-threaded Tokio execution and `tokio::task::JoinHandle::abort`
  cleanup), and a SQLite-backed SQLx integration test.
