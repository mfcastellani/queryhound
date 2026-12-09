# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.3.0] - 2026-12-09

### Breaking changes

- `QueryReport`, `QueryGroup`, `QueryViolation`, `QueryEvent`, and
  `QueryHoundConfig` are now `#[non_exhaustive]`: they can no longer be
  built with a struct literal (or destructured without `..`) outside this
  crate. Reports come from `ScopeBuilder::run`, configuration from
  `QueryHound::builder()` and `QueryHound::config()`. This also makes the
  `regex` feature truly additive: `QueryHoundConfig::ignored_regex_patterns`
  only exists with that feature, so before this change another crate in the
  dependency graph enabling it could break code that spelled out every
  field.
- `ViolationKind` and `ConfigError` are now `#[non_exhaustive]`: a `match`
  on them outside this crate needs a wildcard arm.
- `QueryReport::total_queries` now counts every query a scope observed,
  including the ones past `maximum_queries_per_scope` that were not
  analyzed. It previously stopped at the limit.
- The `Display` text of a `QueryLimitExceeded` violation now reads
  "only the first N of M queries were analyzed (configured maximum: X)".

### Fixed

- Installing the layers of two or more `QueryHound` instances in the same
  subscriber panicked inside `tracing-subscriber`
  (`assertion failed: self.replace(val).is_none()`) as soon as a scope
  span was created. Scope ids also restarted at `0` in every instance, so
  one instance's layer could attribute queries to another instance's scope.
  Scope ids are now unique process-wide, a span's scope marker is inserted
  only once, and each layer only records into scopes of its own instance.
- `IgnoredRegexPattern` (the element type of the public
  `QueryHoundConfig::ignored_regex_patterns` field) is now re-exported from
  the crate root; it was previously public but unnameable.

### Changed

- `ScopeBuilder::run` no longer requires the scoped future to be `Send`.
  The returned future is still `Send` whenever the scoped one is.
- Verified compatibility with SQLx 0.9.x (`sqlx-core` 0.9.1 emits exactly
  the same query event as 0.8.6). The integration tests now use SQLx 0.9;
  CI also runs them against 0.8.
- docs.rs now builds with every feature enabled and labels feature-gated
  items.
- The README's code examples are now compiled and run as doctests, and no
  longer show doctest-only `#` lines when rendered.

### Added

- GitHub Actions CI: rustfmt, clippy and tests (with and without features),
  SQLx 0.8 compatibility, docs, and an MSRV (1.85) check of the library.

## [0.2.1] - 2026-08-03

### Fixed

- An intermittently failing unit test in `src/event.rs`: its capturing
  subscriber no longer relies on `Arc::try_unwrap`, which could race with
  `tracing-core`'s process-wide callsite-interest registry. Test-only; no
  library code changed.

## [0.2.0] - 2026-08-02

### Added

- Optional `regex` crate feature: `QueryHoundBuilder::ignore_statement_regex`
  queues a regex ignore pattern, compiled and validated once in `.build()`
  alongside every other configuration check (invalid patterns are rejected
  with `ConfigError::InvalidIgnoreRegex`, never a panic). Matches are
  evaluated in addition to, not instead of, the existing substring-based
  `ignore_statement`. Off by default so applications that don't need it
  don't pay for the `regex` crate's compile time or binary size.
- Per-scope `repetition_threshold` overrides via
  `QueryHound::scope(name).repetition_threshold(n)`, for scopes (pagination,
  batch workers) that are expected to repeat a `SELECT` more than the rest
  of the application, without building a second `QueryHound` instance. A `0`
  override is clamped to `1` rather than rejected, since `ScopeBuilder`
  can't return a `Result` the way `QueryHoundBuilder::build()` does.
- `QueryHound::config()`, a read-only accessor for the configuration a
  handle was built with.

## [0.1.0] - 2026-07-28

Initial MVP release.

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
