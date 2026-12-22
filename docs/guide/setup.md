Installing QueryHound and wiring its layer into your `tracing` subscriber.

# Installation

```toml
[dependencies]
queryhound = "1.0.0-rc.1"
tracing = "0.1"
tracing-subscriber = "0.3"
```

QueryHound does not depend on SQLx at all: it only depends on `tracing` and
`tracing-subscriber`, and observes SQLx through the tracing events SQLx
already emits. Your application still needs its own `sqlx` dependency.

Optional crate features:

| Feature | What it adds |
|---|---|
| `regex` | [`QueryHoundBuilder::ignore_statement_regex`](crate::QueryHoundBuilder::ignore_statement_regex) and its per-scope counterpart; see [Regex-based ignore patterns](crate::guide::detection#regex-based-ignore-patterns). |
| `serde` | `Serialize` and `Deserialize` for reports, to export them as JSON or any other format; see [Exporting reports](crate::guide::detection#exporting-reports). |
| `json` | [`QueryReport::to_json`](crate::QueryReport::to_json) and [`to_json_pretty`](crate::QueryReport::to_json_pretty), the report as a JSON string without any code of your own. Turns on `serde`. |
| `tower` | [`queryhound::tower`](crate::tower): Tower/axum middleware that runs every request in its own scope; see [Per-request scopes](crate::guide::scopes#per-request-scopes-tower-and-axum). |

All features are off by default, so you only compile the dependencies you
use.

# Tracing subscriber setup

Build a [`QueryHound`](crate::QueryHound) and its matching
[`QueryHoundLayer`](crate::QueryHoundLayer) together, then install the layer
in your `tracing_subscriber::Registry`:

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

## Install it as the *global* default subscriber

Use `try_init()` / `.init()` / `tracing::subscriber::set_global_default`,
not only a thread-local override (`tracing::subscriber::set_default`). Some
SQLx drivers execute queries on a dedicated background thread -- verified
for `sqlx-sqlite`, whose connection worker runs on its own `std::thread`
because SQLite's C API is blocking -- so a thread-local subscriber installed
on the calling task's thread never sees those queries. A global default is
visible from every thread. This is why every example and integration test
in this repository installs QueryHound globally, even in tests (see
[Test usage](crate::guide::scopes#test-usage)).

## QueryHound never installs a subscriber itself

The library never calls `set_global_default`, `set_default`, `init` or
`try_init` internally: `QueryHound::builder().build()` only *constructs* a
`(QueryHound, QueryHoundLayer)` pair. Composing and installing the
subscriber is your application's responsibility. Don't ignore the `Result`
those installation calls return, either: a failed initialization means
QueryHound is silently observing nothing.

QueryHound keeps no global collector of its own: `QueryHound` and
`QueryHoundLayer` share an `Arc`-based registry created by `.build()`. The
only process-wide state is two atomic counters that give every scope and
every registry a unique id.

## Keep SQLx statement logging on

QueryHound only sees the queries SQLx logs. SQLx skips its query event
entirely when statement logging is turned off for a connection, so with
either of these QueryHound observes **no queries at all**, and every report
is clean:

```rust,ignore
// Both disable the event QueryHound reads.
let options = options.disable_statement_logging();
let options = options.log_statements(log::LevelFilter::Off);
```

To keep SQLx's queries out of your terminal, filter your `fmt` layer
instead (see [Composing with other layers and filters](#composing-with-other-layers-and-filters)).
Changing the level SQLx logs at (`log_statements(LevelFilter::Trace)`) is
fine, as long as no global filter drops that level.

# Composing with other layers and filters

`QueryHoundLayer` declares no callsite filtering of its own (no
`register_callsite`, `enabled` or `max_level_hint` override), so it never
raises or lowers the effective level for events other layers care about.

The corollary is that *your* filtering choices matter. A *global* filter
(an `EnvFilter` or `Targets` added with `.with(filter)` instead of
`.with_filter(...)` on one layer) applies to QueryHound too, and must let
through both:

- SQLx's `sqlx::query` events, at `DEBUG` (or whatever level you configured
  with `log_statements`);
- QueryHound's own `queryhound::scope` span, at `INFO`.

A global filter that only enables `sqlx::query` disables the scope span, so
no query can be attributed to any scope. For example, the `EnvFilter`
directive `sqlx::query=debug` alone is not enough;
`info,sqlx::query=debug` is. The same goes for `tracing`'s compile-time
`max_level_*` / `release_max_level_*` features, which disable levels for
the whole binary: don't set them below `DEBUG` in builds that run
QueryHound.

To silence SQLx's query logging in your terminal without blinding
QueryHound, filter your `fmt` layer specifically:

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

# Checking that QueryHound is observing

When QueryHound's layer never sees a scope -- the layer isn't installed in
the active subscriber, or a filter disabled the scope span -- nothing in it
could be recorded, and [`QueryReport::observed`](crate::QueryReport::observed)
is `false`. The report's `Display` then starts with a warning.

Such a report would otherwise be empty and clean, so by default
([`require_observation`](crate::QueryHoundConfig::require_observation))
it gets a [`QueryViolation::NotObserved`](crate::QueryViolation::NotObserved):
`assert_clean()` fails, and tests can't pass vacuously.

Where the layer may be absent on purpose -- for example, an application
that installs it only in some environments, while its scopes run
everywhere -- turn the check off, so those reports stay clean:

```rust
use queryhound::QueryHound;

let (queryhound, layer) = QueryHound::builder()
    .require_observation(false)
    .build()
    .expect("valid configuration");
```

Then check the field yourself where it matters:
`assert!(scoped.report.observed, "{}", scoped.report)`.

`observed` cannot tell that SQLx emitted no events at all (see
[Keep SQLx statement logging on](#keep-sqlx-statement-logging-on)): a
scope that is observed but reports `total_queries == 0` for code you know
runs queries points there.

# Multiple QueryHound instances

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

Each instance only records queries into *its own* scopes, and instances
never interfere with each other: if a scope from one instance is nested
inside a scope from another, both see the queries that run inside it, each
according to its own configuration. The
[nested-scope rule](crate::guide::scopes#nested-scopes) applies among the
scopes of one instance. See `tests/multiple_instances.rs`.
