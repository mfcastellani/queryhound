# queryhound

`queryhound` is a development and testing tool that detects **probable N+1
database query patterns** in Rust applications built on
[SQLx](https://docs.rs/sqlx) and [`tracing`](https://docs.rs/tracing).

It does not parse SQL, inspect query plans, or proxy your database
connection. It observes the tracing events SQLx already emits for every
query it executes, groups the ones that ran inside an explicit scope by a
structurally canonical form, and flags any group that repeats more than a
configured number of times.

> **QueryHound reports *probable* N+1 patterns, not proven ones.** Repeating
> a structurally identical `SELECT` is a strong signal, not certainty. See
> [False-positive guidance](#false-positive-guidance).

## The problem

An N+1 query pattern happens when code executes one query to fetch a list of
rows, then executes one additional query *per row* to fetch related data,
instead of batching that related data into a single query. It's easy to
introduce (often buried inside a loop or a helper function several calls
deep) and easy to miss in review, because each individual query looks
correct in isolation -- the problem only appears at the aggregate level.

## A small N+1 example

```rust,ignore
// One query to list users...
let users = sqlx::query_as::<_, User>("SELECT id, name FROM users")
    .fetch_all(&pool)
    .await?;

// ...then one additional query per user. With 200 users, that's 201
// total queries where 2 would have sufficed.
for user in &users {
    let orders = sqlx::query_as::<_, Order>("SELECT * FROM orders WHERE user_id = $1")
        .bind(user.id)
        .fetch_all(&pool)
        .await?;
    render_user_orders(user, &orders);
}
```

Wrapping this code in a QueryHound scope with a `repetition_threshold` of,
say, 3 would report a violation: the child `SELECT` runs 200 times.

## Installation

```toml
[dependencies]
queryhound = "0.3"
tracing = "0.1"
tracing-subscriber = "0.3"
```

The main library does not depend on SQLx at all -- it only depends on
`tracing` and `tracing-subscriber`, and observes SQLx indirectly through the
tracing events SQLx already emits. Your application still needs its own
`sqlx` dependency, as usual.

## Tracing subscriber setup

Build a `QueryHound` and its matching `QueryHoundLayer` together, then
install the layer in your `tracing_subscriber::Registry`:

```rust,no_run
use queryhound::QueryHound;
use tracing_subscriber::prelude::*;

let (queryhound, layer) = QueryHound::builder()
    .repetition_threshold(3)
    .build()
    .expect("default configuration is valid");

tracing_subscriber::registry()
    .with(layer)
    .with(tracing_subscriber::fmt::layer()) // your normal logging, optional
    .try_init()
    .expect("no subscriber has been installed yet");
```

**Important: install the layer as part of the *global* default subscriber**
(`try_init()` / `.init()` / `tracing::subscriber::set_global_default`), not
only as a thread-local override (`tracing::subscriber::set_default`). Some
SQLx drivers execute queries on a dedicated background thread -- verified
for `sqlx-sqlite`, whose `Connection` worker runs on its own `std::thread`
because SQLite's C API is blocking (see `sqlx-sqlite`'s
`connection/worker.rs`) -- so a thread-local subscriber override installed
on the calling task's thread is never seen by that worker thread. A global
default is visible from every thread and does not have this problem. This
is why every example and integration test in this repository installs
QueryHound globally, even in tests.

**QueryHound never installs a tracing subscriber itself.** The library
never calls `tracing::subscriber::set_global_default`,
`tracing::subscriber::set_default`, `SubscriberInitExt::init`, or
`SubscriberInitExt::try_init` internally -- `QueryHound::builder().build()`
only ever *constructs* a `(QueryHound, QueryHoundLayer)` pair. Composing and
installing the subscriber is entirely your application's responsibility,
as shown above. Don't hide or silently ignore the `Result` those
installation calls return in your own code, either: a failed
initialization means QueryHound is not observing anything, silently.

QueryHound keeps no global collector of its own: `QueryHound` and
`QueryHoundLayer` share an `Arc`-based registry created once by
`QueryHound::builder().build()`. (The only process-wide state is an atomic
counter that gives every scope a unique id; see
[Multiple QueryHound instances](#multiple-queryhound-instances).) Installing
the *subscriber* globally is a `tracing` requirement, not a QueryHound one.

### Composing with other layers and filters

`QueryHoundLayer` declares no custom callsite filtering of its own (no
`register_callsite`, `enabled`, or `max_level_hint` override), so it is
always interested in every event and lets `tracing`'s default ("always
enabled") behavior apply. This is deliberate: it avoids QueryHound's layer
interacting badly with `tracing-core`'s per-callsite interest caching, and
it means QueryHound never accidentally raises or lowers the effective level
for events other layers care about.

The corollary is that *your* filtering choices matter. If you want to
silence SQLx's `DEBUG`-level query logging in your terminal output without
blinding QueryHound to it, apply a filter to your `fmt` layer specifically
(for example, via `tracing_subscriber::filter::Targets` or
`.with_filter(...)`), rather than a single global `EnvFilter` directive
that would suppress the event before *any* layer -- including
`QueryHoundLayer` -- ever sees it:

```rust,no_run
use queryhound::QueryHound;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::prelude::*;

let (queryhound, layer) = QueryHound::builder().build().expect("default configuration is valid");

tracing_subscriber::registry()
    .with(layer) // sees every sqlx::query event, unfiltered
    .with(tracing_subscriber::fmt::layer().with_filter(LevelFilter::INFO)) // console stays quiet
    .try_init()
    .expect("no subscriber has been installed yet");
```

### Multiple QueryHound instances

Several independent `QueryHound` instances can have their layers installed
in the same subscriber -- for example, a library and the application that
uses it both relying on QueryHound:

```rust,no_run
use queryhound::QueryHound;
use tracing_subscriber::prelude::*;

let (app_hound, app_layer) = QueryHound::builder().build().expect("valid configuration");
let (lib_hound, lib_layer) = QueryHound::builder()
    .repetition_threshold(10)
    .build()
    .expect("valid configuration");

tracing_subscriber::registry()
    .with(app_layer)
    .with(lib_layer)
    .try_init()
    .expect("no subscriber has been installed yet");
```

Each instance only ever records queries into *its own* scopes, and
instances never interfere with each other: if a scope from one instance is
nested inside a scope from another, both see the queries that run inside
it, each according to its own configuration. The
[nested-scope rule](#nested-scopes) (a query belongs only to the nearest
scope) applies among the scopes of one instance. (Before 0.3.0, installing
two layers in one subscriber panicked as soon as a scope started.)

## Test usage

Since a global default subscriber can only be installed once per process,
share one `QueryHound` across your tests, built the first time it's needed:

```rust,ignore
use queryhound::QueryHound;
use std::sync::OnceLock;
use tracing_subscriber::prelude::*;

fn test_queryhound() -> QueryHound {
    static INSTANCE: OnceLock<QueryHound> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            let (queryhound, layer) =
                QueryHound::builder().build().expect("default configuration is valid");
            tracing_subscriber::registry().with(layer).init();
            queryhound
        })
        .clone()
}

#[tokio::test]
async fn listing_users_does_not_cause_n_plus_one_queries() {
    let scoped = test_queryhound()
        .scope("list users")
        .run(async {
            list_users(&pool).await.unwrap();
        })
        .await;

    scoped.report.assert_clean();
}
```

`QueryHound` is cheap to `Clone` (it's an `Arc` handle plus a small config
struct), and each `.scope(...)` call gets its own isolated collector, so
sharing one instance across every test in a process is both necessary (for
the reason above) and safe: scopes never mix data, whether they run
sequentially or concurrently. See `tests/sqlx_integration.rs` and
`tests/concurrent_scopes.rs` for complete, runnable examples of this
pattern, including real concurrent scopes across a multi-threaded Tokio
runtime.

## Application usage

```rust,no_run
use queryhound::QueryHound;
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (queryhound, layer) = QueryHound::builder()
        .repetition_threshold(3)
        .build()?;

    tracing_subscriber::registry()
        .with(layer)
        .with(tracing_subscriber::fmt::layer())
        .try_init()?;

    let scoped = queryhound
        .scope("load users and their orders")
        .run(async {
            load_users_and_orders().await
        })
        .await;

    scoped.report.assert_clean();
    let users = scoped.output?;
    println!("loaded {} users", users.len());

    Ok(())
}

async fn load_users_and_orders() -> Result<Vec<u32>, Box<dyn std::error::Error>> {
    // ...your SQLx queries...
    Ok(Vec::new())
}
```

`.scope(name).run(future)` creates a `tracing` span carrying the scope's
internal id and polls `future` [instrumented](https://docs.rs/tracing/latest/tracing/trait.Instrument.html)
with it, so `QueryHoundLayer` can attribute any SQLx query events emitted
while `future` (or anything it `.await`s directly, including nested spans)
is running to this scope. The scope's registry entry is guaranteed to be
removed regardless of how `future` ends: normal completion (with any
output, including an `Err`), a panic while unwinding, being dropped before
completion (for example, losing a `tokio::select!` branch or a
`tokio::time::timeout` expiring), or the enclosing Tokio task being
[aborted](https://docs.rs/tokio/latest/tokio/task/struct.JoinHandle.html#method.abort).
This is guaranteed by an internal RAII guard whose `Drop` implementation
unregisters the scope -- not merely by code placed after the `.await` --
and that `Drop` implementation cannot itself panic.

See `examples/basic.rs` for a full, runnable example (including a scope
that trips the heuristic) against an in-memory SQLite database.

## `ScopedOutput<T>`

`.run(future)` returns a `ScopedOutput<T>`, pairing `future`'s own output
with the resulting report, instead of discarding it:

```rust,ignore
pub struct ScopedOutput<T> {
    pub output: T,
    pub report: queryhound::QueryReport,
}
```

QueryHound never inspects, converts, or flattens `output` -- including when
it is itself a `Result`:

```rust,ignore
let scoped: ScopedOutput<Result<Vec<User>, AppError>> =
    queryhound.scope("load users").run(load_users(&pool)).await;

inspect_report(&scoped.report);
let users = scoped.output?;
```

`ScopedOutput` also provides `.output()`, `.report()` (borrowing
accessors), and `.into_parts() -> (T, QueryReport)` for decomposing it by
value.

## Nested scopes

A query belongs only to the **nearest** active QueryHound scope in the
`tracing` span ancestry -- never duplicated into an outer scope it happens
to be nested inside. There is no configuration to change this in the MVP.

```rust,ignore
let outer = queryhound
    .scope("outer")
    .run(async {
        query_a().await;

        let inner = queryhound
            .scope("inner")
            .run(async {
                query_b().await;
            })
            .await;

        query_c().await;

        inner
    })
    .await;
```

- `query_a` belongs to `outer`.
- `query_b` belongs only to `inner` -- it is never duplicated into `outer`'s
  report.
- `query_c` (executed after the inner scope returns) belongs to `outer`.

This falls directly out of the same leaf-to-root lookup `QueryHoundLayer`
always performs: the layer walks an event's span ancestry and stops at the
first QueryHound scope span it finds, so an event occurring while an inner
scope's span is active is attributed to that inner scope, and everything
else in `outer`'s own future body is attributed to `outer`. See
`tests/tracing_integration.rs` for a runnable version of this exact
scenario.

## Configuration reference

| Option | Default | Meaning |
|---|---|---|
| `repetition_threshold` | `3` | A group is a violation once executed *more* than this many times. Must be at least `1`. |
| `select_only` | `true` | When `true`, only `SELECT`-classified statements are tracked in `QueryReport::groups` at all. When `false`, every statement type is tracked for visibility -- but violations are, in either case, only ever raised for `SELECT`-classified statements; repeated-statement detection is a SELECT-only heuristic regardless of this flag. |
| `ignored_patterns` | `[]` | Substrings matched against each statement's *canonical* form (see below). Any match excludes that statement from grouping and violations entirely (it is still counted in `total_queries`). |
| `ignored_regex_patterns` | `[]` | Regexes matched against each statement's *canonical* form, in addition to (not instead of) `ignored_patterns`. Requires the `regex` crate feature; see [Regex-based ignore patterns](#regex-based-ignore-patterns). |
| `maximum_queries_per_scope` | `10,000` | Caps how many queries one scope collects. Once reached, further queries in that scope are not analyzed, the report is marked `truncated`, and a single `QueryLimitExceeded` violation is added. `total_queries` still counts every query the scope observed, including the ones past the limit. Must be at least `1`. |

```rust
use queryhound::QueryHound;

let (queryhound, layer) = QueryHound::builder()
    .repetition_threshold(3)
    .select_only(true)
    .ignore_statement("SELECT pg_advisory_lock")
    .maximum_queries_per_scope(10_000)
    .build()
    .expect("default configuration is always valid");
```

Invalid configuration (a `repetition_threshold` or `maximum_queries_per_scope`
of `0`) is rejected by `.build()` with a `ConfigError`, never a panic.
`QueryHoundConfig` is only ever built through this builder; read it back
with `QueryHound::config()`.

### Regex-based ignore patterns

Enable the `regex` crate feature to ignore statements by regex, in addition
to the always-available substring matching:

```toml
[dependencies]
queryhound = { version = "0.3", features = ["regex"] }
```

```rust,ignore
use queryhound::QueryHound;

let (queryhound, layer) = QueryHound::builder()
    .ignore_statement_regex(r"^SELECT pg_advisory_lock\(\d+\)$")
    .build()?;
```

Like `ignore_statement`, the pattern is matched against each statement's
*canonical* form, and a match excludes the statement from grouping and
violations entirely while still counting it in `total_queries`. Patterns are
compiled once, in `.build()`; an invalid pattern is rejected with
`ConfigError::InvalidIgnoreRegex`, never a panic. This feature is off by
default so applications that don't need regex matching don't pay for the
`regex` crate's compile time or binary size.

### Per-scope threshold overrides

`repetition_threshold` is usually set once on the `QueryHound` handle and
shared by every scope. A specific scope that's expected to repeat a
`SELECT` more than the rest of the application -- a pagination loop or a
batch worker, both called out in
[False-positive guidance](#false-positive-guidance) -- can override it for
just that scope, without building a second `QueryHound` instance:

```rust,ignore
let scoped = queryhound
    .scope("paginated export")
    .repetition_threshold(500)
    .run(async {
        // ...intentionally repeated per-page SELECTs...
    })
    .await;
```

The override applies only to the scope it's attached to; every other scope
started from the same `QueryHound` handle keeps using the handle's own
configured threshold. A `0` override is clamped to `1` rather than rejected,
since `ScopeBuilder` methods can't return a `Result` the way
`QueryHoundBuilder::build()` does -- per this crate's design, normal use
never panics outside `QueryReport::assert_clean()`.

### Statement canonicalization

Statements are grouped by a canonical form (`queryhound::fingerprint::canonicalize`)
that:

- Trims leading/trailing whitespace and a trailing semicolon.
- Collapses runs of ASCII whitespace outside quotes into a single space.
- Preserves the contents of single-quoted string literals and
  double-quoted identifiers verbatim.

It deliberately does **not** lowercase the statement, strip comments, parse
SQL into an AST, or replace literal values -- see
[Known limitations](#known-limitations).

When SQLx's own `db.statement` field is empty (see
[Supported SQLx version](#supported-sqlx-version)), QueryHound falls back
to SQLx's `summary` field to recover the statement text. This is purely an
internal implementation detail of extraction, not something callers need
to configure or handle.

### Row-count semantics

`QueryGroup::total_rows_returned` and `QueryGroup::total_rows_affected` are
tracked as two **independent** metrics and are never combined into one
total, or used to classify a statement or as evidence of an N+1 pattern.
Both are driver-provided observational metadata whose exact meaning varies
by database driver and statement type: for example, SQLite was observed
reporting `rows_affected = 1` for a plain, unconditional `SELECT` that
returned several rows, while a `SELECT ... WHERE id = ?` looked up via
`fetch_optional` reported `rows_affected = 0`. Only repeated *execution
count* -- never a row count -- drives detection.

## Example report

```text
queryhound detected 1 probable N+1 query in scope "list users"

Repeated SELECT executed 12 times; configured threshold is 3:

SELECT orders.id, orders.total
FROM orders
WHERE orders.user_id = $1

Scope summary:
  total queries: 13
  distinct statements: 2
  repeated statement executions: 12
```

`QueryReport` and `QueryViolationError` both implement `Display` with this
format (no ANSI colors); `QueryReport::assert_clean()` panics with it,
`QueryReport::into_result()` returns it as an `Err`, and every field is
also available as plain data for programmatic inspection.

## SQL privacy

- QueryHound does not capture SQLx bind parameter values.
- QueryHound **does** capture the SQL statement text emitted by SQLx.
- Dynamically embedded SQL literals may therefore appear in reports.
- Applications should use bound parameters rather than interpolating
  sensitive values into SQL.
- Reports should be treated as potentially sensitive diagnostic artifacts.

```rust,ignore
// Bind value is not included in the SQL statement captured by QueryHound.
sqlx::query("SELECT * FROM users WHERE email = $1")
    .bind(email);
```

```rust,ignore
// The interpolated value may appear in QueryHound reports.
sqlx::query(&format!(
    "SELECT * FROM users WHERE email = '{}'",
    email
));
```

QueryHound cannot sanitize arbitrary dynamically generated SQL in this MVP:
if your application builds SQL by string interpolation, whatever ends up in
the statement text is exactly what SQLx logs and exactly what QueryHound
will surface in a report.

## Known limitations

- **No SQL parser.** Canonicalization is whitespace/quote-aware text
  normalization, not an AST. Two statements that are semantically
  equivalent but differ in keyword casing, comments, or literal values
  produce different canonical forms and are **not** grouped together.
- **No case normalization.** Statement text is never lowercased, because
  doing so safely would require a real SQL lexer (to avoid mangling quoted
  identifiers or string contents), which this MVP does not implement. Two
  otherwise-identical statements that differ only in keyword case (`SELECT`
  vs. `select`) are treated as different groups.
- **Bound parameter values are never read**, but interpolated literals are
  captured as part of the statement text -- see [SQL privacy](#sql-privacy).
  Statements built by interpolating different literal values directly into
  the SQL text (rather than binding them) will therefore **not** be
  grouped together either, since QueryHound has no way to distinguish "the
  same query with a different literal" from "a genuinely different query."
- **Row counts are not evidence of anything.** See
  [Row-count semantics](#row-count-semantics): `rows_affected` and
  `rows_returned` are independent, driver-dependent metadata, never
  combined or used for detection.
- **Detached spawned work needs explicit instrumentation** (see
  [Spawned-task tracing guidance](#spawned-task-tracing-guidance)).
- **A narrow window on cancellation.** If a scope's future is cancelled at
  the exact moment a query it triggered is still completing on a
  driver-managed background thread, that query's event may arrive after
  the scope's registry entry has already been torn down and will simply be
  dropped. This does not panic or corrupt state; the query is just not
  counted.

## False-positive guidance

A repeated `SELECT` is not always a bug:

- **Raise the threshold**, or add an `ignore_statement(...)` pattern, for
  statements you know are intentionally repeated (a per-item permission
  check, a rate limiter, a cache-miss lookup).
- **Pagination and batch workers** that intentionally issue the same
  `SELECT` per page or per chunk will look identical to an N+1 pattern from
  QueryHound's perspective; scope them separately from the surrounding
  request if you don't want them measured together, or ignore the specific
  statement.
- **Writable CTEs are deliberately excluded from detection.** A `WITH ...`
  statement that QueryHound cannot confidently prove is read-only (for
  example, one whose body contains `INSERT`, `UPDATE`, or `DELETE` anywhere,
  even nested inside the CTE) is never classified as a `SELECT` and never
  produces a violation, favoring false negatives over noisy false
  positives, per this project's design goals.
- **Transaction-control statements, and any non-`SELECT` statement, are
  ignored by default** (`select_only` is `true` by default). Setting
  `select_only(false)` only adds visibility into `QueryReport::groups` for
  other statement types; it does not make them eligible for violations.

## Spawned-task tracing guidance

`.scope(name).run(future)` propagates its span to `future` and anything
`future` `.await`s directly, including nested `tracing` spans it creates.
It does **not** automatically propagate to a task started with
`tokio::spawn`, because spawned tasks do not inherit the spawning task's
current span.

**Incorrect** -- the query may not be attributed to the `"operation"`
scope, silently producing a falsely-clean report:

```rust,ignore
queryhound.scope("operation").run(async {
    tokio::spawn(async {
        execute_query().await;
    })
    .await
    .unwrap();
}).await;
```

**Correct** -- capture the current span and instrument the spawned future
explicitly:

```rust,ignore
use tracing::Instrument;

queryhound.scope("operation").run(async {
    let span = tracing::Span::current();

    tokio::spawn(
        async {
            execute_query().await;
        }
        .instrument(span)
    )
    .await
    .unwrap();
}).await;
```

QueryHound does not, and will not, monkey-patch or automatically instrument
`tokio::spawn` for you. Both the incorrect and correct patterns above are
covered by runnable tests in `tests/tracing_integration.rs`
(`bare_tokio_spawn_does_not_inherit_the_scope` and
`explicitly_instrumented_tokio_spawn_inherits_the_scope`).

Independent spawned tasks that create their *own* top-level scope (via
their own `.scope(name).run(...)` call) need no special handling: the span
is created fresh inside that task, exactly like any other top-level call.

## Supported SQLx version

QueryHound's tracing layer was written against **`sqlx` / `sqlx-core`
0.8.x** (verified with `sqlx-core` 0.8.6) and has since been verified
against **0.9.x** (`sqlx-core` 0.9.1), whose `QueryLogger::finish` emits
exactly the same event: same target, same fields, recorded the same way.
The integration tests run against 0.9.x by default, and CI also runs them
against 0.8.x. Before writing the layer, `sqlx-core`'s `QueryLogger::finish`
(`sqlx-core/src/logger.rs`) was read directly, and its actual output was
captured with a custom `tracing::field::Visit` against a real in-memory
SQLite database (not inferred from blog posts or older SQLx versions).
Verified facts:

- **Target:** every completed query is logged at target `sqlx::query`
  (successful or not -- the logger records from a `Drop` impl regardless of
  outcome).
- **Level:** `DEBUG` by default, or `WARN` if the statement exceeds the
  configured slow-statement duration (`ConnectOptions::log_slow_statements`).
  QueryHound does not filter by level, only by target.
- **Fields**, and how each is actually recorded (not merely how it is typed):

  | Field | Type | `Visit` method | Notes |
  |---|---|---|---|
  | `summary` | `&str` | `record_str` | First ~4 words of the statement; suffixed with `" …"` if the full statement is longer. |
  | `db.statement` | `&str` | `record_str` | Full statement text, wrapped in leading/trailing newlines -- **but empty** when `summary` already contains the whole statement (i.e., the statement is 4 words or fewer). QueryHound falls back to `summary` in that case; see `src/event.rs`. |
  | `rows_affected` | `u64` | `record_u64` | Not `record_debug`. |
  | `rows_returned` | `u64` | `record_u64` | Not `record_debug`. |
  | `elapsed` | `Duration` (human-readable, e.g. `"55.4µs"`) | `record_debug` | QueryHound ignores this field. |
  | `elapsed_secs` | `f64` | `record_f64` | The same duration as a plain number of seconds; QueryHound uses this one instead of parsing `elapsed`. |

  The slow-statement branch additionally emits a `slow_threshold` field
  (`record_debug`) and a `message` (also via `record_debug`, since it comes
  from a literal-string macro argument); QueryHound ignores both.
- **`sqlx-sqlite` runs each connection on a dedicated background OS
  thread** (`sqlx-sqlite/src/connection/worker.rs`, in both 0.8.x and
  0.9.x), since SQLite's C API is blocking. This is why a *global* default subscriber is required (see
  [Tracing subscriber setup](#tracing-subscriber-setup)).

All of the field-name knowledge above is confined to a single internal
adapter (`SqlxEventAdapter` in `src/event.rs`); the layer, detector, and
report modules only ever see the crate's own `QueryEvent` type. The
adapter tolerates missing and unknown fields -- an unrecognized field (for
example, one added by a future SQLx release) is silently ignored, never
treated as an error, and QueryHound does not panic if SQLx adds, removes,
or renames an optional tracing field.

This crate's SQLite integration test (`tests/sqlx_integration.rs`) exercises
this exact, real code path end to end. SQLite is used only so the test
needs no external services or Docker: `QueryLogger` is backend-agnostic
shared code in `sqlx-core`, used identically by the SQLite, PostgreSQL, and
MySQL drivers, so this test is representative of QueryHound's primary
target -- PostgreSQL-style applications -- and not an SQLite-specific code
path. A separate `#[ignore]`d, `DATABASE_URL`-gated PostgreSQL test was
judged unnecessary for this MVP for exactly that reason; add one if your
deployment needs extra confidence for your specific driver version.

## Compatibility policy

QueryHound 0.3.x is tested against SQLx 0.8.x and 0.9.x.

QueryHound observes SQLx tracing events and does not depend directly on
SQLx public types. Changes to SQLx tracing targets or field names may
require a QueryHound compatibility update.

| QueryHound  | Tested SQLx  | Status      |
|-------------|--------------|-------------|
| 0.3.x       | 0.8.6, 0.9.1 | Supported   |
| 0.1.x–0.2.x | 0.8.6        | Superseded  |

QueryHound does not claim support for SQLx versions that were not tested.
Before `1.0`, a minor release (`0.x` → `0.y`) may contain breaking changes,
always listed in the [changelog](CHANGELOG.md); names, defaults, and the
exact `Display` wording of reports may still change. Report, configuration,
and error types are `#[non_exhaustive]`, so new fields, violation kinds,
and configuration errors can be added in a patch or minor release without
breaking your code.

QueryHound's minimum supported Rust version (MSRV) is **1.85**. That
applies to the library itself; its own test suite uses SQLx 0.9, which
needs a newer compiler. The verified SQLx compatibility facts above are re-checked whenever
the `sqlx` dev-dependency version is upgraded; a change to SQLx's tracing
event shape that breaks compatibility will be called out in the changelog.

## Safety and privacy notes

- **No `unsafe` code** (`#![forbid(unsafe_code)]`).
- **QueryHound never installs a tracing subscriber.** It only ever
  constructs a `(QueryHound, QueryHoundLayer)` pair; composing and
  installing the subscriber is entirely the application's responsibility.
  See [Tracing subscriber setup](#tracing-subscriber-setup).
- **Bound parameter values, connection strings, and credentials are never
  read or logged.** QueryHound only reads the fields SQLx's own
  query-logging tracing event already exposes -- the SQL text with
  placeholders (not values), row counts, and durations. See
  [Supported SQLx version](#supported-sqlx-version) for the exact field
  list and `src/event.rs` for the extraction code. Statement text itself
  *is* captured verbatim, so dynamically interpolated SQL literals can
  still appear in reports -- see [SQL privacy](#sql-privacy).
- **No global collector.** `QueryHound` and `QueryHoundLayer` share an
  `Arc`-based registry created once per `.build()` call; there is no
  process-wide `static` collector. The only process-wide state is an
  atomic counter that keeps scope ids unique across instances.
- **Concurrency-safe by construction.** Each scope owns its own
  `Mutex`-protected collector; the shared registry's own lock is only ever
  held for a short map lookup/insert/remove, never while recording or
  formatting a query.
- **Normal use does not panic.** The one intentional exception is
  `QueryReport::assert_clean()`, a test-assertion helper documented to
  panic when the report is not clean. Cleanup on cancellation or task abort
  is handled by an RAII guard whose `Drop` implementation cannot itself
  panic.

## Roadmap

Ideas explicitly deferred out of this MVP (see the project's design goals
for the full non-goal list):

- Optional case-insensitive canonicalization via a real SQL lexer, once one
  can be added without risking corruption of quoted content.
- Axum/Tower middleware built on top of the same scope API, opening a scope
  per request automatically.
- A real PostgreSQL (or other driver) integration test gated by
  `DATABASE_URL`, if a specific deployment needs confidence beyond the
  backend-agnostic `QueryLogger` reasoning in
  [Supported SQLx version](#supported-sqlx-version).
- An optional `serde` feature to (de)serialize `QueryReport`, `QueryGroup`,
  and `QueryViolation`, so applications can export reports as structured
  data (CI artifacts, custom dashboards) without QueryHound picking a
  specific exporter format itself.
- Baseline/snapshot testing: capture a scope's current violations to a file
  and compare future runs against it, so adopting QueryHound in an existing
  codebase can fail CI only on *new* N+1 patterns instead of every
  pre-existing one at once.
- A per-pattern repetition allowance (for example,
  `allow_repetition("SELECT ... FROM permissions", 50)`) that raises the
  threshold for one ignore pattern instead of excluding it from the report
  entirely, for statements that are expected to repeat but should still stay
  visible and bounded.

Explicitly **not** planned, per this project's design goals: automatic
eager-loading recommendations, query-plan/`EXPLAIN` inspection, PostgreSQL
wire-protocol interception, database proxies, procedural macros, automatic
subscriber installation, and OpenTelemetry/Prometheus/Sentry exporters.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.
