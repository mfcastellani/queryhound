How QueryHound decides what is a probable N+1 query, how to configure
it, and how to read its reports.

# How detection works

Every query that runs inside a scope is reduced to a canonical form and
grouped with the other queries that share it. A group of `SELECT`
statements that runs *more* than `repetition_threshold` times becomes a
[`RepeatedSelect`](crate::ViolationKind::RepeatedSelect) violation. Only the
execution count drives detection: never timings, never row counts.

Independently of that heuristic, a scope can have a
[query budget](#query-budgets): the most queries it may run at all.

Repeating a structurally identical `SELECT` is a strong signal, not
certainty, which is why QueryHound reports *probable* N+1 queries. See
[False-positive guidance](#false-positive-guidance).

# Configuration reference

| Option | Default | Meaning |
|---|---|---|
| `repetition_threshold` | `3` | A group is a violation once executed *more* than this many times. Must be at least `1`. |
| `select_only` | `true` | When `true`, only `SELECT`-classified statements are tracked in `QueryReport::groups`. When `false`, every statement type is tracked for visibility, but violations are still only raised for `SELECT`-classified statements. |
| `normalize_literals` | `false` | When `true`, string and numeric literals are replaced by `?` for grouping, so statements that interpolate different values into the SQL text (`WHERE id = 1`, `WHERE id = 2`, ...) count as one repeated statement. Reports still show the statement with its literals. Not needed with bound parameters. |
| `ignored_patterns` | `[]` | Substrings matched against each statement's canonical form. A match excludes the statement from grouping and violations (it still counts in `total_queries`). |
| `ignored_regex_patterns` | `[]` | Regexes matched the same way, in addition to `ignored_patterns`. Requires the `regex` feature. |
| `query_budget` | none | The most queries a scope may run, counting every query (any statement type, ignored ones included). Running more adds a [`QueryBudgetExceeded`](crate::ViolationKind::QueryBudgetExceeded) violation. Usually set per scope; see [Query budgets](#query-budgets). |
| `maximum_queries_per_scope` | `10,000` | Caps how many queries one scope analyzes. Past it, queries are only counted, the report is marked `truncated`, and one [`QueryLimitExceeded`](crate::ViolationKind::QueryLimitExceeded) violation is added. Queries are grouped as they arrive, so memory grows with the number of *distinct* statements, not with this limit. Must be at least `1`. |

```rust
use queryhound::QueryHound;

let (queryhound, layer) = QueryHound::builder()
    .repetition_threshold(3)
    .select_only(true)
    .normalize_literals(false)
    .ignore_statement("SELECT pg_advisory_lock")
    .maximum_queries_per_scope(10_000)
    .build()
    .expect("default configuration is always valid");
```

Invalid configuration (a `repetition_threshold` or
`maximum_queries_per_scope` of `0`, an invalid regex) is rejected by
`.build()` with a [`ConfigError`](crate::ConfigError), never a panic. Read
the configuration back with [`QueryHound::config`](crate::QueryHound::config).

## Regex-based ignore patterns

Enable the `regex` feature to ignore statements by regex, in addition to
substring matching:

```toml
[dependencies]
queryhound = { version = "0.4", features = ["regex"] }
```

```rust,ignore
use queryhound::QueryHound;

let (queryhound, layer) = QueryHound::builder()
    .ignore_statement_regex(r"^SELECT pg_advisory_lock\(\d+\)$")
    .build()?;
```

Patterns are matched against each statement's canonical form and compiled
once, in `.build()`; an invalid pattern is rejected with
`ConfigError::InvalidIgnoreRegex`.

## Per-scope threshold overrides

A scope that is expected to repeat a `SELECT` more than the rest of the
application -- a pagination loop, a batch worker -- can override the
threshold for itself only, without a second `QueryHound` instance:

```rust,ignore
let scoped = queryhound
    .scope("paginated export")
    .repetition_threshold(500)
    .run(async {
        // ...intentionally repeated per-page SELECTs...
    })
    .await;
```

Every other scope keeps the handle's threshold. A `0` override is clamped
to `1` rather than rejected, since `ScopeBuilder` methods can't return a
`Result`.

## Query budgets

The repetition heuristic only catches the *same* `SELECT` repeating. A
query budget catches any growth in the number of queries a scope runs,
which makes it a good regression test for an endpoint, in the spirit of
Django's `assertNumQueries`:

```rust,ignore
let scoped = queryhound
    .scope("list users")
    .query_budget(3)
    .run(list_users(&pool))
    .await;

scoped.report.assert_clean(); // fails if listing users ever takes 4+ queries
```

- Every query counts, exactly like `QueryReport::total_queries`: statements
  of any type, statements excluded by ignore patterns or `select_only`, and
  queries past `maximum_queries_per_scope`.
- A budget of `0` means the scope must not run any query.
- Queries that run inside a [nested scope](crate::guide::scopes#nested-scopes)
  belong to that scope only, so they don't count toward the outer scope's
  budget.
- `QueryHoundBuilder::query_budget` sets a default for every scope;
  `ScopeBuilder::query_budget` replaces it for one scope.

# Statement canonicalization and grouping

Every statement is first reduced to a canonical form
([`fingerprint::canonicalize`](crate::fingerprint::canonicalize)) that:

- Trims leading/trailing whitespace and a trailing semicolon.
- Removes `--` line comments and `/* ... */` block comments outside quotes,
  so statements that differ only in comments (for example, per-request
  [sqlcommenter](https://google.github.io/sqlcommenter/) tags) share one
  group. Block comments are not nested.
- Collapses runs of ASCII whitespace outside quotes into a single space.
- Preserves single-quoted string literals and double-quoted identifiers
  verbatim.

Statements are then grouped by a key derived from the canonical form:

- ASCII letters outside quotes are lowercased, so `SELECT ... FROM users`
  and `select ... from users` share one group. Keywords are
  case-insensitive, and so are unquoted identifiers in PostgreSQL and
  SQLite; string literals and double-quoted identifiers keep their case.
- With `normalize_literals(true)`, string and numeric literals are also
  replaced by `?` (digits inside identifiers such as `t1`, and placeholders
  such as `$1`, are left alone).

The canonical form itself keeps its case and its literals:
`QueryGroup::canonical_statement` shows the canonical form of a group's
first statement, and ignore patterns are matched against each statement's
canonical form. Ignore patterns are therefore **case-sensitive**, even
though grouping is not: `ignore_statement("SELECT pg_advisory_lock")` does
not match `select pg_advisory_lock(1)` (use a `(?i)` regex for that).
Because comments are removed, an ignore pattern cannot match text that only
appears inside a comment.

When SQLx's `db.statement` field is empty (see
[Supported SQLx version](crate::guide::compatibility#supported-sqlx-version)),
QueryHound recovers the statement text from SQLx's `summary` field.

# Reports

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

[`QueryReport`](crate::QueryReport) and
[`QueryViolationError`](crate::QueryViolationError) both implement
`Display` with this format (no ANSI colors).
[`QueryReport::assert_clean`](crate::QueryReport::assert_clean) panics with
it, [`QueryReport::into_result`](crate::QueryReport::into_result) returns it
as an `Err`, and every field is also available as plain data.

## Where a query came from

`Executed from` lists the `tracing` spans between the scope and the
repeated query, outermost first -- here, the query ran inside a
`load_orders` span inside a `list_users` span. The same paths are in
[`QueryGroup::origins`](crate::QueryGroup::origins) and
[`QueryViolation::origins`](crate::QueryViolation::origins), up to five
distinct paths per group; `(the scope body)` means some executions ran
directly in the scope's future, outside any other span.

Origins come from the spans your code creates, typically with
`#[tracing::instrument]` on the functions that run queries. Without any
span, the section is left out. Spans travel with the query's event across
threads, so this works even for drivers that run queries on their own
thread, where a backtrace would only show the driver's code.

A span only appears if it was created *inside* the scope: attribution
follows each span's parent, not the order spans are entered. A span
created before `.scope(...).run(...)` and then used to instrument code
inside it is not a descendant of the scope, and the queries under it are
not attributed to the scope at all.

## Row-count semantics

`QueryGroup::total_rows_returned` and `QueryGroup::total_rows_affected` are
two **independent** metrics, never combined and never used to classify a
statement or as evidence of an N+1 pattern. Their meaning varies by driver
and statement type: SQLite was observed reporting `rows_affected = 1` for a
plain `SELECT` that returned several rows, and `rows_affected = 0` for a
`SELECT ... WHERE id = ?` fetched with `fetch_optional`.

# False-positive guidance

A repeated `SELECT` is not always a bug:

- **Raise the threshold**, or add an `ignore_statement(...)` pattern, for
  statements that are intentionally repeated (a per-item permission check,
  a rate limiter, a cache-miss lookup).
- **Pagination and batch workers** that issue the same `SELECT` per page or
  chunk look identical to an N+1 pattern. Scope them separately, give them
  a [per-scope threshold](#per-scope-threshold-overrides), or ignore the
  statement.
- **Writable CTEs are never flagged.** A `WITH ...` statement whose body
  contains `INSERT`, `UPDATE` or `DELETE` anywhere is never classified as a
  `SELECT`, favoring false negatives over noisy false positives.
- **Non-`SELECT` statements never produce violations**, including
  transaction control. `select_only(false)` only makes them visible in
  `QueryReport::groups`.

# Known limitations

- **No SQL parser.** Canonicalization and grouping are quote-aware text
  normalization, not an AST. Statements that are semantically equivalent
  but written differently (reordered clauses, extra parentheses, aliases)
  are **not** grouped together. PostgreSQL dollar-quoted strings (`$$...$$`)
  are not recognized as quoted, nested block comments (`/* /* */ */`,
  valid in PostgreSQL) are not supported, and neither are backslash-escaped
  quotes inside string literals (`'it\'s'` in MySQL, PostgreSQL's
  `E'...'` strings): only the SQL-standard doubled quote (`'it''s'`) is.
  These only matter for interpolated SQL; with bound parameters, statement
  text contains no string values.
- **Grouping is case-insensitive outside quotes.** Where unquoted table
  names are case-sensitive (MySQL on Linux, for example), `FROM Users` and
  `FROM users` share one group even though they name different tables. An
  N+1 loop emits the exact same text every time, so this only matters for
  unusual schemas.
- **Interpolated literals split groups by default.** Statements built by
  interpolating different values into the SQL text, rather than binding
  them, are separate groups unless `normalize_literals(true)` is set. Even
  then, `IN` lists of different lengths remain different groups.
- **QueryHound only sees what SQLx logs.** With SQLx statement logging
  disabled, or with filters that drop SQLx's events or QueryHound's scope
  span, nothing is recorded; see
  [Keep SQLx statement logging on](crate::guide::setup#keep-sqlx-statement-logging-on)
  and [`QueryReport::observed`](crate::QueryReport::observed).
- **Detached spawned work needs explicit instrumentation**, see
  [Spawned tasks](crate::guide::scopes#spawned-tasks).
- **A narrow window on cancellation.** If a scope's future is cancelled at
  the exact moment a query it triggered is still completing on a
  driver-managed background thread, that query's event may arrive after
  the scope has ended and is dropped. Nothing panics; the query is just
  not counted.
