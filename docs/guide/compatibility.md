Which SQLx and Rust versions QueryHound supports, and how it reads SQLx's
query events.

# Compatibility policy

QueryHound 1.0 is tested against SQLx 0.8.x and 0.9.x, with SQLite,
PostgreSQL and MySQL.

| QueryHound  | Tested SQLx  | Status      |
|-------------|--------------|-------------|
| 1.0.0-rc.1  | 0.8.6, 0.9.1 | Release candidate |
| 0.5.x       | 0.8.6, 0.9.1 | Supported until 1.0.0 |
| 0.4.x       | 0.8.6, 0.9.1 | Superseded  |
| 0.3.x       | 0.8.6, 0.9.1 | Superseded  |
| 0.1.x–0.2.x | 0.8.6        | Superseded  |

QueryHound observes SQLx tracing events and does not depend on SQLx public
types. Changes to SQLx's tracing targets or field names may require a
QueryHound compatibility update; QueryHound does not claim support for SQLx
versions that were not tested.

What each release may and may not change -- the API, defaults, the
serialized report, baseline files, grouping keys, the MSRV (**1.85**) and
the supported SQLx versions -- is set out in
[Stability](crate::guide::stability).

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
(`src/event.rs`); the rest of the crate only sees an internal,
driver-independent query record. Missing or unknown fields are tolerated,
so QueryHound does not panic if SQLx adds, removes or renames an optional
field.

`tests/sqlx_integration.rs` exercises this real code path end to end with
SQLite, which needs no external services. `QueryLogger` is shared
`sqlx-core` code, used identically by the SQLite, PostgreSQL and MySQL
drivers, and two more test files run the same checks against real
servers, each only when its URL is set:

- `tests/postgres_integration.rs`, against PostgreSQL (CI uses
  PostgreSQL 17), with `DATABASE_URL`;
- `tests/mysql_integration.rs`, against MySQL (CI uses MySQL 8.4), with
  `MYSQL_DATABASE_URL`.

```text
DATABASE_URL=postgres://postgres:postgres@localhost/postgres \
    cargo test --all-features --test postgres_integration
MYSQL_DATABASE_URL=mysql://root:root@localhost/queryhound \
    cargo test --all-features --test mysql_integration
```

# SeaORM

[SeaORM](https://www.sea-ql.org/SeaORM/)'s SQLx backends run every query
through SQLx, so QueryHound sees them like any other SQLx query. Checked
against the source of SeaORM 2.0.4 (which uses SQLx 0.9):

- SeaORM's `ConnectOptions::sqlx_logging` is `true` by default, and then
  SeaORM calls SQLx's `log_statements` with `sqlx_logging_level`, which
  defaults to **`INFO`**. QueryHound doesn't filter by level, but a global
  filter must let `sqlx::query` through at that level.
- `sqlx_logging(false)` calls SQLx's `disable_statement_logging()`, which
  leaves QueryHound with **nothing to observe** (see
  [Keep SQLx statement logging on](crate::guide::setup#keep-sqlx-statement-logging-on)).
  To keep your terminal quiet, filter your `fmt` layer instead.
- SeaORM's `rusqlite` backend does not use SQLx at all, so QueryHound can't
  see its queries.
