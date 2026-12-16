Which SQLx and Rust versions QueryHound supports, and how it reads SQLx's
query events.

# Compatibility policy

QueryHound 0.4.x is tested against SQLx 0.8.x and 0.9.x.

| QueryHound  | Tested SQLx  | Status      |
|-------------|--------------|-------------|
| 0.4.x       | 0.8.6, 0.9.1 | Supported   |
| 0.3.x       | 0.8.6, 0.9.1 | Superseded  |
| 0.1.x–0.2.x | 0.8.6        | Superseded  |

QueryHound observes SQLx tracing events and does not depend on SQLx public
types. Changes to SQLx's tracing targets or field names may require a
QueryHound compatibility update; QueryHound does not claim support for SQLx
versions that were not tested.

Before `1.0`, a minor release (`0.x` → `0.y`) may contain breaking changes,
always listed in the changelog; names, defaults and the exact `Display`
wording of reports may still change. Report, configuration and error types
are `#[non_exhaustive]`, so new fields, violation kinds and configuration
errors can be added without breaking your code.

The minimum supported Rust version (MSRV) is **1.85**. It applies to the
library itself; the test suite uses SQLx 0.9, which needs a newer compiler.

# Supported SQLx version

QueryHound's layer was written against `sqlx-core` 0.8.6 and verified
against 0.9.1, whose `QueryLogger::finish` emits exactly the same event.
The integration tests run against 0.9.x by default, and CI also runs them
against 0.8.x. The facts below come from reading `sqlx-core/src/logger.rs`
and capturing its real output against an in-memory SQLite database, and
are re-checked whenever the `sqlx` dev-dependency is upgraded.

- **Target:** every completed query is logged at target `sqlx::query`,
  successful or not (the logger records from a `Drop` impl).
- **Level:** `DEBUG` by default, or `WARN` if the statement exceeds the
  slow-statement duration (`ConnectOptions::log_slow_statements`).
  QueryHound filters by target, not by level.
- **Fields**, and how each is actually recorded:

  | Field | Type | `Visit` method | Notes |
  |---|---|---|---|
  | `summary` | `&str` | `record_str` | First ~4 words of the statement; suffixed with `" …"` if the full statement is longer. |
  | `db.statement` | `&str` | `record_str` | Full statement text wrapped in newlines -- **but empty** when `summary` already contains the whole statement (4 words or fewer). QueryHound falls back to `summary` then. |
  | `rows_affected` | `u64` | `record_u64` | |
  | `rows_returned` | `u64` | `record_u64` | |
  | `elapsed` | `Duration` (human-readable) | `record_debug` | Ignored. |
  | `elapsed_secs` | `f64` | `record_f64` | Used instead of parsing `elapsed`. |

  The slow-statement branch also emits `slow_threshold` and `message`
  (both `record_debug`), which QueryHound ignores.
- **`sqlx-sqlite` runs each connection on a dedicated OS thread**
  (`sqlx-sqlite/src/connection/worker.rs`), which is why a *global*
  subscriber is required; see
  [Tracing subscriber setup](crate::guide::setup#tracing-subscriber-setup).

All of this field-name knowledge is confined to one internal adapter
(`src/event.rs`); the rest of the crate only sees
[`QueryEvent`](crate::QueryEvent). Missing or unknown fields are tolerated,
so QueryHound does not panic if SQLx adds, removes or renames an optional
field.

`tests/sqlx_integration.rs` exercises this real code path end to end.
SQLite is used only so the test needs no external services: `QueryLogger`
is shared `sqlx-core` code, used identically by the SQLite, PostgreSQL and
MySQL drivers. A `DATABASE_URL`-gated PostgreSQL test has not been added
for that reason; add one if your deployment needs extra confidence for
your driver version.
