# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.4.0] - 2026-12-15

### Breaking changes

- `fingerprint::canonicalize` now removes `--` line comments and
  `/* ... */` block comments outside quotes. Statements that differ only
  in comments, such as per-request sqlcommenter tags, are now grouped
  together, and `QueryGroup::canonical_statement` no longer contains
  comments. Ignore patterns (`ignore_statement`, `ignore_statement_regex`)
  are matched against this canonical form, so a pattern can no longer
  match text that only appears inside a comment.
- Statements that differ only in the case of keywords or unquoted
  identifiers (`SELECT` and `select`) are now grouped together, so their
  executions add up toward `repetition_threshold`. Only the internal
  grouping key is lowercased: `canonicalize` and `canonical_statement`
  (now the canonical form of a group's first statement) keep their
  original case, and ignore patterns are still matched against that
  case-preserving form.
- QueryHound no longer enables `tracing`'s and `tracing-subscriber`'s
  default features: it depends on `tracing` with `std` and on
  `tracing-subscriber` with `registry` and `std` only, so dependents no
  longer compile `#[instrument]`'s proc macro, `fmt`, `ansi`, etc. just
  because of QueryHound. Applications that used those features without
  enabling them in their own `tracing`/`tracing-subscriber` dependency must
  now enable them there.

### Fixed

- A query event with an extremely large duration made QueryHound panic
  while summing durations (`Duration` addition overflows), inside the
  layer and therefore on the application's query path. Durations now
  saturate.
- A `SELECT` preceded by a `--` line comment was classified as a
  non-`SELECT` statement, so a repeated, commented `SELECT` never produced
  a violation. Canonicalization collapsed the comment's newline into a
  space, and the classifier then read the rest of the statement as part
  of the comment.
- A writable CTE whose `INSERT`, `UPDATE` or `DELETE` came after a `--`
  line comment (`WITH d AS ( -- note\n DELETE ...) SELECT ...`) was
  classified as a `SELECT` and could be reported as a probable N+1, for
  the same reason.
- A quote character inside a comment (`-- it's`) opened a quoted region
  during canonicalization, so the rest of the statement kept its original
  whitespace and was grouped apart from identical statements.

### Added

- `QueryReport::observed`: `false` when no layer of the scope's
  `QueryHound` instance saw the scope -- the layer isn't installed in the
  active subscriber, or a filter disabled QueryHound's `queryhound::scope`
  span. Such a report is empty and clean only because nothing could be
  observed; its `Display` now starts with a warning. `is_clean()` is
  unchanged, so tests should also check `observed`.
- Reports now show where a repeated `SELECT` was executed from: the
  `tracing` spans between the scope and the query, outermost first
  (`Executed from: list_users > load_orders`), in the new
  `QueryGroup::origins` and `QueryViolation::origins` fields (up to five
  distinct paths per group). Spans travel with the event across threads,
  so this also works for drivers that run queries on their own thread.
- Query budgets: `ScopeBuilder::query_budget(n)`, with a handle-wide
  default in `QueryHoundBuilder::query_budget` /
  `QueryHoundConfig::query_budget` (none by default). A scope that runs
  more than `n` queries in total, of any kind, gets the new
  `ViolationKind::QueryBudgetExceeded` violation.
- `QueryHoundBuilder::normalize_literals` (and
  `QueryHoundConfig::normalize_literals`, `false` by default): replaces
  string and numeric literals with `?` for grouping, so statements that
  interpolate different values into the SQL text are detected as one
  repeated statement.

### Changed

- The first line of a report only counts repeated `SELECT`s as "probable
  N+1" queries. A report whose only violations are a query budget or the
  query limit now starts with `queryhound report for scope "..." is not
  clean`; it previously called them N+1 queries.
- The detailed documentation moved from the README to a new `guide`
  module on docs.rs (`queryhound::guide`: setup, scopes, detection,
  compatibility, privacy), whose pages live in `docs/guide/` and whose
  examples run as doctests. The README is now a short overview.
- A trailing semicolon followed by a comment (`SELECT 1; -- done`) is now
  removed by `canonicalize` as well.
- `examples/basic.rs` now also demonstrates query budgets, "Executed
  from" origins and `QueryReport::observed`.
- The documentation now explains how QueryHound can be blinded without
  any error -- SQLx statement logging disabled, a global filter that drops
  SQLx's events or QueryHound's scope span, `tracing`'s `max_level_*`
  features -- and how to check for it.
- A scope now aggregates its queries as they are recorded instead of
  keeping every query until the scope ends: memory grows with the number
  of distinct statements, not with the number of queries.
- Recording a query no longer takes the registry-wide lock shared by all
  active scopes; it only locks its own scope.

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
