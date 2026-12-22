What QueryHound reads and keeps, and the guarantees it makes about
safety.

# SQL privacy

- QueryHound does not capture SQLx bind parameter values, connection
  strings or credentials. It only reads the fields SQLx's own query-logging
  event already exposes: the SQL text (with placeholders, not values), row
  counts and durations. See
  [Supported SQLx version](crate::guide::compatibility#supported-sqlx-version)
  for the exact field list.
- QueryHound **does** capture the SQL statement text emitted by SQLx, so
  values interpolated directly into the SQL text may appear in reports.
- Applications should use bound parameters rather than interpolating
  sensitive values into SQL.
- Reports should be treated as potentially sensitive diagnostic artifacts.
  That includes everything derived from them: JSON exported with the
  `json` or `serde` feature, [baseline](crate::guide::detection#baselines) files
  (which store each known statement's grouping key), and the log events
  [`QueryReport::warn_if_not_clean`](crate::QueryReport::warn_if_not_clean)
  and the Tower middleware emit. With
  [`normalize_literals`](crate::QueryHoundConfig::normalize_literals) on,
  grouping keys (and therefore baselines) have their literals replaced by
  `?`; report text does not.

```rust,ignore
// The bind value is not part of the statement text QueryHound captures.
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

QueryHound cannot sanitize arbitrary dynamically generated SQL: whatever
ends up in the statement text is exactly what SQLx logs and what
QueryHound surfaces in a report. `normalize_literals(true)` only changes
how statements are *grouped*; reports still show the statement text with
its literals.

# Safety notes

- **No `unsafe` code** (`#![forbid(unsafe_code)]`).
- **QueryHound never installs a tracing subscriber**; see
  [Tracing subscriber setup](crate::guide::setup#queryhound-never-installs-a-subscriber-itself).
- **No global collector.** `QueryHound` and `QueryHoundLayer` share an
  `Arc`-based registry created once per `.build()` call. The only
  process-wide state is two atomic counters that keep scope and registry
  ids unique across instances.
- **Concurrency-safe by construction.** Each scope owns its own
  `Mutex`-protected aggregator. The shared registry's lock is only held
  briefly when a scope begins, ends, or has its span created -- never per
  query: recording a query reaches its scope through a reference stored in
  the scope's span and locks only that scope.
- **Normal use does not panic.** The one intentional exception is
  [`QueryReport::assert_clean`](crate::QueryReport::assert_clean), a test
  assertion documented to panic when the report is not clean.
