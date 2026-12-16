# queryhound

[![crates.io](https://img.shields.io/crates/v/queryhound.svg)](https://crates.io/crates/queryhound)
[![docs.rs](https://img.shields.io/docsrs/queryhound)](https://docs.rs/queryhound)

`queryhound` is a development and testing tool that detects **probable N+1
database query patterns** in Rust applications built on
[SQLx](https://docs.rs/sqlx) and [`tracing`](https://docs.rs/tracing).

It doesn't proxy your database or inspect query plans. It observes the
tracing events SQLx already emits, groups the queries that ran inside an
explicit scope by a canonical form of their SQL, and flags any `SELECT`
that repeats more than a configured number of times.

> **QueryHound reports *probable* N+1 patterns, not proven ones.** A
> repeated, structurally identical `SELECT` is a strong signal, not
> certainty. See [False-positive guidance][false-positives].

## The problem

```rust,ignore
// One query to list users...
let users = sqlx::query_as::<_, User>("SELECT id, name FROM users")
    .fetch_all(&pool)
    .await?;

// ...then one more query per user: 201 queries for 200 users, where 2
// would have sufficed.
for user in &users {
    let orders = sqlx::query_as::<_, Order>("SELECT * FROM orders WHERE user_id = $1")
        .bind(user.id)
        .fetch_all(&pool)
        .await?;
    render_user_orders(user, &orders);
}
```

Each query looks correct on its own, so this is easy to miss in review.
Run the code inside a QueryHound scope and the repeated child `SELECT` is
reported.

## Installation

```toml
[dependencies]
queryhound = "0.4"
tracing = "0.1"
tracing-subscriber = "0.3"
```

QueryHound doesn't depend on SQLx; your application keeps its own `sqlx`
dependency.

## Quick start

```rust,no_run
use queryhound::QueryHound;
use tracing_subscriber::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (queryhound, layer) = QueryHound::builder()
        .repetition_threshold(3)
        .build()?;

    // Install the layer in the *global* default subscriber.
    tracing_subscriber::registry()
        .with(layer)
        .with(tracing_subscriber::fmt::layer())
        .try_init()?;

    let scoped = queryhound
        .scope("list users")
        .run(async {
            // ...code that runs SQLx queries...
        })
        .await;

    scoped.report.assert_clean(); // panics with the report if not clean
    Ok(())
}
```

When the scope repeats a `SELECT` too often, the report reads:

```text
queryhound detected 1 probable N+1 query in scope "list users"

Repeated SELECT executed 12 times; configured threshold is 3:

SELECT orders.id, orders.total
FROM orders
WHERE orders.user_id = $1

Executed from:
  list_users > load_orders

Scope summary:
  total queries: 13
  distinct statements: 2
  repeated statement executions: 12
```

`Executed from` lists the `tracing` spans the query ran under, such as
functions marked `#[tracing::instrument]`. To also fail when a scope runs
too many queries in total, give it a budget:

```rust,ignore
queryhound.scope("list users").query_budget(3).run(list_users(&pool)).await
```

`examples/basic.rs` is a complete, runnable version against an in-memory
SQLite database: `cargo run --example basic`.

## Things to know

- **Install the layer globally** (`try_init()` / `init()`), not with a
  thread-local `set_default`: some SQLx drivers run queries on their own
  background thread. QueryHound never installs a subscriber itself.
  [Setup guide][setup]
- **In tests, share one `QueryHound`** across the process (for example,
  behind a `OnceLock`), since the global subscriber can only be installed
  once. [Test usage][tests]
- **`tokio::spawn` doesn't inherit the scope.** Instrument spawned futures
  with `tracing::Span::current()`. [Spawned tasks][spawn]
- **Don't disable SQLx's statement logging**
  (`disable_statement_logging()`): QueryHound reads SQLx's own query
  events, and every report is clean without them. Filter your `fmt` layer
  instead. In tests, also `assert!(report.observed)`, which catches a layer
  that isn't installed or a filter that hides QueryHound's scope span.
  [Filters and observation][observing]
- **SQL text is captured, bind values are not.** Values interpolated into
  the SQL string can appear in reports. [Privacy][privacy]

## Documentation

The [guide on docs.rs][guide] covers everything else:

- [Setup][setup]: subscriber setup, filters, multiple instances.
- [Scopes][scopes]: application and test usage, nested scopes, spawned tasks.
- [Detection][detection]: configuration reference, query budgets,
  canonicalization, reports, false positives, known limitations.
- [Compatibility][compat]: supported SQLx and Rust versions.
- [Privacy and safety][privacy].

## Compatibility

| QueryHound  | Tested SQLx  | Status      |
|-------------|--------------|-------------|
| 0.4.x       | 0.8.6, 0.9.1 | Supported   |
| 0.3.x       | 0.8.6, 0.9.1 | Superseded  |
| 0.1.x–0.2.x | 0.8.6        | Superseded  |

MSRV: Rust **1.85**. Before `1.0`, minor releases may contain breaking
changes, always listed in the [changelog](CHANGELOG.md).

## Roadmap

- Axum/Tower middleware that opens a scope per request.
- An optional `serde` feature to export reports as structured data.
- Baseline/snapshot testing, so CI fails only on *new* N+1 patterns.
- Per-pattern repetition allowances (`allow_repetition(pattern, n)`).
- A `DATABASE_URL`-gated PostgreSQL integration test.

Not planned: eager-loading recommendations, `EXPLAIN` inspection, database
proxies or wire-protocol interception, procedural macros, automatic
subscriber installation, and OpenTelemetry/Prometheus/Sentry exporters.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.

[guide]: https://docs.rs/queryhound/latest/queryhound/guide/index.html
[setup]: https://docs.rs/queryhound/latest/queryhound/guide/setup/index.html
[observing]: https://docs.rs/queryhound/latest/queryhound/guide/setup/index.html#keep-sqlx-statement-logging-on
[tests]: https://docs.rs/queryhound/latest/queryhound/guide/scopes/index.html#test-usage
[spawn]: https://docs.rs/queryhound/latest/queryhound/guide/scopes/index.html#spawned-tasks
[scopes]: https://docs.rs/queryhound/latest/queryhound/guide/scopes/index.html
[detection]: https://docs.rs/queryhound/latest/queryhound/guide/detection/index.html
[false-positives]: https://docs.rs/queryhound/latest/queryhound/guide/detection/index.html#false-positive-guidance
[compat]: https://docs.rs/queryhound/latest/queryhound/guide/compatibility/index.html
[privacy]: https://docs.rs/queryhound/latest/queryhound/guide/privacy/index.html
