# Changelog

All notable changes to this project are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.0.0] - 2026-12-21

The first stable release. From here on QueryHound follows Semantic
Versioning: breaking changes wait for 2.0. What 1.x promises (the API,
defaults, the serialized report, baseline files, public dependencies, the
MSRV and supported SQLx versions) is set out in the new
[stability guide](https://docs.rs/queryhound/latest/queryhound/guide/stability/index.html).

### Breaking changes

- `require_observation` is now **on by default**: a scope that no layer of
  its `QueryHound` instance saw gets a `QueryViolation::NotObserved`, so a
  misconfigured subscriber fails tests instead of letting them pass with
  an empty report. Where the layer may be absent on purpose (installed
  only in some environments, say), build with
  `.require_observation(false)`.
- `QueryHoundBuilder::maximum_queries_per_scope`, deprecated in 0.5.0, is
  removed: use `analysis_limit`.
- Canonicalization removes every trailing semicolon, not just one, and
  only trims ASCII whitespace from the ends of a statement, matching the
  whitespace it collapses inside it. Canonicalizing a canonical statement
  now changes nothing, so `fingerprint::grouping_key` of a report's
  `canonical_statement` always equals the group's `grouping_key` (both
  found by fuzzing).
- Backtick-quoted identifiers (`` `order` ``, as in MySQL and SQLite) are
  now recognized as quoted: their content is kept verbatim, and is no
  longer lowercased for grouping or scanned for comments and write
  keywords. Statements containing them may group differently, so a
  baseline may need regenerating.

### Added

- `json` feature: `QueryReport::to_json()` (one compact line, for logs)
  and `QueryReport::to_json_pretty()` (indented), the report's `serde`
  serialization as a string, without any code of your own. Turns on the
  `serde` feature.
- The `NotObserved` report text now explains the likely causes and how to
  turn the check off.
- Guide: a stability page (SemVer coverage, public dependencies,
  deprecations, MSRV and SQLx support policies), and a performance section
  in the detection page.
- MySQL integration tests (`tests/mysql_integration.rs`, run when
  `MYSQL_DATABASE_URL` is set), and a CI job running them against
  MySQL 8.4.
- Fuzz targets for canonicalization and grouping, and for baseline files
  (`fuzz/`, with `cargo fuzz`), and a CI job running each for a minute.
- Benchmarks of the per-query cost (`cargo bench --bench overhead`).

### Migrating from 0.5

- Tests that already used `.require_observation(true)` need no change; the
  call can be removed. Applications whose scopes run where the layer is
  not installed should add `.require_observation(false)`.
- Replace `.maximum_queries_per_scope(n)` with `.analysis_limit(n)`.
- If you keep a baseline and your statements use backtick-quoted
  identifiers or end in several semicolons, regenerate it.

## [0.5.0] - 2026-12-16

0.5 is meant to be the last release with breaking API changes before 1.0.
See "Migrating from 0.4" at the end of this section.

### Breaking changes

- `QueryViolation` is now an enum whose variants carry their own data,
  instead of a struct whose `statement`, `executions` and `threshold`
  fields meant different things for each kind (budget and limit
  violations used to put a made-up sentence in `statement`). Its variants
  are `RepeatedSelect { statement, canonical_statement, grouping_key,
  executions, threshold, origins }`, `QueryBudgetExceeded { queries,
  budget }`, `AnalysisLimitReached { analyzed, limit }` and the new
  `NotObserved {}`; the enum and every variant are `#[non_exhaustive]`.
  `QueryViolation::kind()` returns the data-less `ViolationKind`, which
  keeps working for filtering and comparisons.
- `QueryHoundConfig::maximum_queries_per_scope` is renamed to
  `analysis_limit`, to set it apart from `query_budget`: it bounds how much
  work one scope can cost, it is not an expectation about your code.
  `QueryHoundBuilder::maximum_queries_per_scope` still works but is
  deprecated in favor of `analysis_limit`; `ConfigError::ZeroMaximumQueriesPerScope`
  is now `ConfigError::ZeroAnalysisLimit`; `ViolationKind::QueryLimitExceeded`
  is now `ViolationKind::AnalysisLimitReached`, and its report line reads
  "Analysis limit reached: ...".
- Violations are now ordered by kind: `NotObserved`, then repeated
  `SELECT`s (by executions, descending), then `QueryBudgetExceeded`, then
  `AnalysisLimitReached`. Budget and limit violations used to be sorted
  among the repeated `SELECT`s by their counts.
- `QueryEvent` is no longer public. No public API accepted or returned it.
- With `normalize_literals(true)`, `IN` lists made only of literals and
  placeholders now collapse to one group whatever their length
  (`IN ($1, $2)` and `IN ($1, $2, $3)`).
- PostgreSQL dollar-quoted strings (`$$...$$`, `$tag$...$tag$`) and escape
  strings (`E'it\'s'`) are now recognized as quoted: their content is no
  longer whitespace-collapsed, lowercased for grouping or scanned for
  comments and write keywords, and `normalize_literals` replaces them with
  `?`. Statements containing them may group differently.

### Added

- Repetition allowances: `QueryHoundBuilder::allow_repetition(pattern, n)`
  and `ScopeBuilder::allow_repetition(pattern, n)` let statements whose
  canonical form contains `pattern` repeat up to `n` times, instead of the
  repetition threshold. Unlike an ignore pattern, the statement stays
  tracked and is still reported past its allowance. New
  `QueryHoundConfig::repetition_allowances` field, `RepetitionAllowance`
  type and `ConfigError::ZeroRepetitionAllowance` error.
- Per-scope ignore patterns: `ScopeBuilder::ignore_statement(pattern)`
  and, with the `regex` feature, `ScopeBuilder::ignore_statement_regex`,
  which takes an already compiled `regex::Regex`.
- `QueryHoundBuilder::require_observation(true)` (and
  `QueryHoundConfig::require_observation`): a scope no layer of its
  instance saw gets a `QueryViolation::NotObserved`, so a misconfigured
  subscriber fails tests instead of letting them pass vacuously.
- Baselines, to fail only on new probable N+1 queries: `Baseline` (a set of
  scope name and grouping key pairs stored as plain, sorted text, with
  `load`, `save`, `parse`, `append_report`, `insert_report`, ...),
  `BaselineError`, `QueryReport::apply_baseline` and the
  `QueryReport::baselined` field.
- `QueryReport::warn_if_not_clean()`: logs an unclean report as a `WARN`
  event at target `queryhound::report`, for applications where a panic is
  not an option.
- `serde` feature: `Serialize` and `Deserialize` for `QueryReport`,
  `QueryGroup`, `QueryViolation` (tagged with a `kind` field) and
  `ViolationKind`. Durations are numbers of seconds, in
  `total_elapsed_secs` and `maximum_elapsed_secs`.
- `tower` feature: `queryhound::tower::ScopeLayer`, Tower middleware (for
  axum, tonic, ...) that runs every request in its own scope and hands its
  report to a callback, by default `warn_if_not_clean`.
- `fingerprint::grouping_key(sql, normalize_literals)` is now public, and
  each group's key is in `QueryGroup::grouping_key` (and in
  `QueryViolation::RepeatedSelect`), to see and debug how statements are
  grouped.
- `QueryReport`, `QueryGroup` and `QueryViolation` now implement
  `PartialEq` and `Eq`; `ViolationKind` implements `Hash`.
- A PostgreSQL integration test (`tests/postgres_integration.rs`, run when
  `DATABASE_URL` is set) and a CI job running it against PostgreSQL 17.
- CI jobs for `cargo-semver-checks`, `cargo-deny` (with a new `deny.toml`)
  and a docs.rs-identical documentation build (nightly, `--cfg docsrs`).

### Changed

- The documentation covers the new features (allowances, per-scope
  overrides, JSON export, baselines, per-request scopes) and SeaORM: its
  default `sqlx_logging(true)` logs statements at `INFO`, which QueryHound
  sees, while `sqlx_logging(false)` leaves it nothing to observe. It also
  states that the `Display` text of reports is not stable.
- `examples/basic.rs` now uses `require_observation(true)` and
  demonstrates a repetition allowance.

### Migrating from 0.4

- Reading violation data: replace field access with a pattern match, for
  example `if let QueryViolation::RepeatedSelect { statement, executions,
  .. } = violation`. Replace `violation.kind == ViolationKind::X` with
  `violation.kind() == ViolationKind::X`.
- `ViolationKind::QueryLimitExceeded` → `ViolationKind::AnalysisLimitReached`;
  `ConfigError::ZeroMaximumQueriesPerScope` → `ConfigError::ZeroAnalysisLimit`;
  `config.maximum_queries_per_scope` → `config.analysis_limit`;
  `.maximum_queries_per_scope(n)` → `.analysis_limit(n)` (the old builder
  method still compiles, with a deprecation warning).
- `assert!(report.observed)` in tests can become
  `.require_observation(true)` on the shared `QueryHound`.
- If you used `QueryEvent`, there is no replacement: it was never part of
  any public API's input or output.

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
