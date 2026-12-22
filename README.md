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
queryhound = "1.0.0-rc.1"
tracing = "0.1"
tracing-subscriber = "0.3"
```

QueryHound doesn't depend on SQLx; your application keeps its own `sqlx`
dependency. Optional features: `regex` (regex ignore patterns), `json`
(`report.to_json()`), `serde` (`Serialize`/`Deserialize` for reports) and
`tower` (a scope per request in axum and other Tower servers).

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
too many queries in total, give it a budget; to let a statement that is
*meant* to repeat run more often, give it an allowance:

```rust,ignore
queryhound
    .scope("list users")
    .query_budget(3)                           // at most 3 queries in total
    .allow_repetition("FROM feature_flags", 20) // this lookup may repeat
    .run(list_users(&pool))
    .await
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
  once. A scope the layer never saw is reported as `NotObserved`, so a
  misconfigured subscriber fails your tests instead of letting them pass
  vacuously. [Test usage][tests]
- **Adopting it in an existing codebase?** A [baseline][baselines] makes
  tests fail only on *new* probable N+1 queries.
- **`tokio::spawn` doesn't inherit the scope.** Instrument spawned futures
  with `tracing::Span::current()`. [Spawned tasks][spawn]
- **Don't disable SQLx's statement logging**
  (`disable_statement_logging()`, or SeaORM's `sqlx_logging(false)`):
  QueryHound reads SQLx's own query events, and every report is clean
  without them. Filter your `fmt` layer instead. [Filters and observation][observing]
- **SQL text is captured, bind values are not.** Values interpolated into
  the SQL string can appear in reports. [Privacy][privacy]

## Documentation

The [guide on docs.rs][guide] covers everything else:

- [Setup][setup]: subscriber setup, filters, multiple instances.
- [Scopes][scopes]: application and test usage, per-request scopes with
  axum/Tower, nested scopes, spawned tasks.
- [Detection][detection]: configuration reference, repetition allowances,
  query budgets, canonicalization, reports, JSON export, baselines, false
  positives, known limitations, performance.
- [Compatibility][compat]: supported SQLx and Rust versions, SeaORM.
- [Stability][stability]: SemVer, deprecations, MSRV and SQLx support
  policies.
- [Privacy and safety][privacy].

## Compatibility

| QueryHound  | Tested SQLx  | Status      |
|-------------|--------------|-------------|
| 1.0.0-rc.1  | 0.8.6, 0.9.1 | Release candidate |
| 0.5.x       | 0.8.6, 0.9.1 | Supported until 1.0.0 |
| 0.4.x       | 0.8.6, 0.9.1 | Superseded  |
| 0.3.x       | 0.8.6, 0.9.1 | Superseded  |
| 0.1.x–0.2.x | 0.8.6        | Superseded  |

Tested with SQLite, PostgreSQL and MySQL. MSRV: Rust **1.85**. From 1.0,
QueryHound follows SemVer; what that covers, and the MSRV and SQLx
policies, are in [Stability][stability]. Changes are listed in the
[changelog](CHANGELOG.md).

## Roadmap

1.0.0-rc.1 freezes the API: 1.0.0 will follow with no breaking changes,
only fixes from feedback on the release candidate.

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
[baselines]: https://docs.rs/queryhound/latest/queryhound/guide/detection/index.html#baselines
[spawn]: https://docs.rs/queryhound/latest/queryhound/guide/scopes/index.html#spawned-tasks
[scopes]: https://docs.rs/queryhound/latest/queryhound/guide/scopes/index.html
[detection]: https://docs.rs/queryhound/latest/queryhound/guide/detection/index.html
[false-positives]: https://docs.rs/queryhound/latest/queryhound/guide/detection/index.html#false-positive-guidance
[compat]: https://docs.rs/queryhound/latest/queryhound/guide/compatibility/index.html
[stability]: https://docs.rs/queryhound/latest/queryhound/guide/stability/index.html
[privacy]: https://docs.rs/queryhound/latest/queryhound/guide/privacy/index.html
