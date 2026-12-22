Running code inside a scope, in applications and in tests.

# Running a scope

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

[`.scope(name).run(future)`](crate::ScopeBuilder::run) creates a `tracing`
span carrying the scope's internal id and polls `future` instrumented with
it, so [`QueryHoundLayer`](crate::QueryHoundLayer) can attribute every SQLx
query event emitted while `future` (or anything it `.await`s, including
nested spans) is running to this scope.

The scope is guaranteed to be cleaned up however `future` ends: normal
completion (with any output, including an `Err`), a panic while unwinding,
being dropped before completion (losing a `tokio::select!` branch, a
`tokio::time::timeout` expiring), or the enclosing Tokio task being
aborted. An internal RAII guard does the cleanup in its `Drop`
implementation, which cannot itself panic.

See `examples/basic.rs` for a full, runnable example (including a scope
that trips the heuristic) against an in-memory SQLite database.

A scope can also change some of the handle's configuration for itself
only: its repetition threshold, repetition allowances, ignore patterns and
query budget. See
[Per-scope overrides](crate::guide::detection#per-scope-overrides).

# `ScopedOutput<T>`

`.run(future)` returns a [`ScopedOutput<T>`](crate::ScopedOutput) pairing
`future`'s own output with the resulting [`QueryReport`](crate::QueryReport).
QueryHound never inspects, converts or flattens `output`, including when it
is itself a `Result`:

```rust,ignore
let scoped: ScopedOutput<Result<Vec<User>, AppError>> =
    queryhound.scope("load users").run(load_users(&pool)).await;

inspect_report(&scoped.report);
let users = scoped.output?;
```

`ScopedOutput` also provides `.output()`, `.report()` and
`.into_parts() -> (T, QueryReport)`.

# Test usage

Since a global default subscriber can only be installed once per process
(and it must be global, see
[Tracing subscriber setup](crate::guide::setup#install-it-as-the-global-default-subscriber)),
share one `QueryHound` across your tests, built the first time it's needed:

```rust,ignore
use queryhound::QueryHound;
use std::sync::OnceLock;
use tracing_subscriber::prelude::*;

fn test_queryhound() -> QueryHound {
    static INSTANCE: OnceLock<QueryHound> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            // A test whose scope the layer never saw fails, instead of
            // passing vacuously (see the setup guide).
            let (queryhound, layer) = QueryHound::builder()
                .build()
                .expect("valid configuration");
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

To adopt QueryHound in a test suite that already has probable N+1
queries, fail only on new ones with a
[baseline](crate::guide::detection#baselines).

`QueryHound` is cheap to `Clone` (an `Arc` handle plus a small config
struct), and every `.scope(...)` call gets its own isolated aggregator, so
sharing one instance across all tests is both necessary and safe: scopes
never mix data, whether they run sequentially or concurrently. See
`tests/sqlx_integration.rs` and `tests/concurrent_scopes.rs` for complete
examples, including concurrent scopes on a multi-threaded Tokio runtime.

# Per-request scopes (Tower and axum)

With the `tower` feature, [`ScopeLayer`](crate::tower::ScopeLayer) runs
every request of a Tower-based server (axum, tonic, ...) in its own scope,
named by a function of the request:

```rust
# #[cfg(feature = "tower")] {
use queryhound::QueryHound;
use queryhound::tower::ScopeLayer;

let (queryhound, layer) = QueryHound::builder().build().expect("valid configuration");
// ...install `layer` in the global subscriber...

let per_request = ScopeLayer::new(queryhound, |request: &http::Request<()>| {
    format!("{} {}", request.method(), request.uri().path())
});
// let app = axum::Router::new().route("/users", get(list_users)).layer(per_request);
# let _ = (layer, per_request);
# }
```

By default, unclean reports are logged as `WARN` events at target
`queryhound::report` (see
[`QueryReport::warn_if_not_clean`](crate::QueryReport::warn_if_not_clean)),
and the response is never changed. Pass your own callback with
[`ScopeLayer::on_report`](crate::tower::ScopeLayer::on_report), for
example to collect reports in an end-to-end test or to export them.

This is meant for development and staging environments, and for
end-to-end tests: every request pays for one scope and keeps its SQL text
in memory until it completes. Install the middleware only where the
QueryHound layer is installed too: otherwise every request's scope goes
unobserved, and by default each one logs a
[`NotObserved`](crate::QueryViolation::NotObserved) warning.

# Nested scopes

A query belongs only to the **nearest** active QueryHound scope in the
`tracing` span ancestry -- never duplicated into an outer scope it happens
to be nested inside. There is no configuration to change this.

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
- `query_b` belongs only to `inner`; it is never duplicated into `outer`.
- `query_c` (executed after the inner scope returns) belongs to `outer`.

The layer walks an event's span ancestry from leaf to root and stops at the
first span of one of *its own* scopes that is still active. Spans of other
QueryHound instances, and spans whose scope has already ended, are skipped.
See `tests/tracing_integration.rs` for this exact scenario.

# Spawned tasks

`.run(future)` propagates its span to `future` and everything it
`.await`s. It does **not** propagate to a task started with
`tokio::spawn`, because spawned tasks do not inherit the spawning task's
current span.

**Incorrect** -- the query is not attributed to the `"operation"` scope,
silently producing a falsely clean report:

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

QueryHound does not, and will not, automatically instrument `tokio::spawn`
for you. Both patterns are covered by tests in
`tests/tracing_integration.rs` (`bare_tokio_spawn_does_not_inherit_the_scope`
and `explicitly_instrumented_tokio_spawn_inherits_the_scope`).

Spawned tasks that open their *own* top-level scope (with their own
`.scope(name).run(...)` call) need no special handling.
