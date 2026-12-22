How QueryHound decides what is a probable N+1 query, how to configure
it, and how to read its reports.

# How detection works

Every query that runs inside a scope is reduced to a canonical form and
grouped with the other queries that share it. A group of `SELECT`
statements that runs *more* than `repetition_threshold` times (or than the
[repetition allowance](#repetition-allowances) matching it) becomes a
[`RepeatedSelect`](crate::QueryViolation::RepeatedSelect) violation. Only
the execution count drives detection: never timings, never row counts.

Independently of that heuristic, a scope can have a
[query budget](#query-budgets): the most queries it may run at all.

Repeating a structurally identical `SELECT` is a strong signal, not
certainty, which is why QueryHound reports *probable* N+1 queries. See
[False-positive guidance](#false-positive-guidance).

# Configuration reference

| Option | Default | Meaning |
|---|---|---|
| `repetition_threshold` | `3` | A group is a violation once executed *more* than this many times. Must be at least `1`. |
| `repetition_allowances` | `[]` | Per-statement replacements for `repetition_threshold`, added with `allow_repetition(pattern, n)`. See [Repetition allowances](#repetition-allowances). |
| `select_only` | `true` | When `true`, only `SELECT`-classified statements are tracked in `QueryReport::groups`. When `false`, every statement type is tracked for visibility, but violations are still only raised for `SELECT`-classified statements. |
| `normalize_literals` | `false` | When `true`, string and numeric literals are replaced by `?` for grouping, so statements that interpolate different values into the SQL text (`WHERE id = 1`, `WHERE id = 2`, ...) count as one repeated statement. Reports still show the statement with its literals. Not needed with bound parameters. |
| `ignored_patterns` | `[]` | Substrings matched against each statement's canonical form. A match excludes the statement from grouping and violations (it still counts in `total_queries`). |
| `ignored_regex_patterns` | `[]` | Regexes matched the same way, in addition to `ignored_patterns`. Requires the `regex` feature. |
| `query_budget` | none | The most queries a scope may run, counting every query (any statement type, ignored ones included). Running more adds a [`QueryBudgetExceeded`](crate::QueryViolation::QueryBudgetExceeded) violation. Usually set per scope; see [Query budgets](#query-budgets). |
| `require_observation` | `true` | When `true`, a scope no layer of its instance saw gets a [`NotObserved`](crate::QueryViolation::NotObserved) violation, so a misconfigured subscriber can't make tests pass vacuously. Turn it off only where the layer may be absent on purpose; see [Checking that QueryHound is observing](crate::guide::setup#checking-that-queryhound-is-observing). |
| `analysis_limit` | `10,000` | Caps how many queries one scope analyzes. Past it, queries are only counted, the report is marked `truncated`, and one [`AnalysisLimitReached`](crate::QueryViolation::AnalysisLimitReached) violation is added. Queries are grouped as they arrive, so memory grows with the number of *distinct* statements, not with this limit. Must be at least `1`. |

```rust
use queryhound::QueryHound;

let (queryhound, layer) = QueryHound::builder()
    .repetition_threshold(3)
    .select_only(true)
    .normalize_literals(false)
    .ignore_statement("SELECT pg_advisory_lock")
    .allow_repetition("FROM feature_flags", 20)
    .require_observation(true)
    .analysis_limit(10_000)
    .build()
    .expect("this configuration is valid");
```

Invalid configuration (a `repetition_threshold`, `analysis_limit` or
repetition allowance of `0`, an invalid regex) is rejected by `.build()`
with a [`ConfigError`](crate::ConfigError), never a panic. Read
the configuration back with [`QueryHound::config`](crate::QueryHound::config).

## Regex-based ignore patterns

Enable the `regex` feature to ignore statements by regex, in addition to
substring matching:

```toml
[dependencies]
queryhound = { version = "1.0.0-rc.1", features = ["regex"] }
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

## Repetition allowances

Some statements are *meant* to repeat: a per-item permission check, a
feature-flag lookup, a cache-miss query. Ignoring them hides them even
when they run a thousand times; an allowance raises their limit instead:

```rust
use queryhound::QueryHound;

let (queryhound, layer) = QueryHound::builder()
    .repetition_threshold(3)
    // Up to 20 executions of this statement per scope are expected.
    .allow_repetition("FROM feature_flags", 20)
    .build()
    .expect("valid configuration");
```

The pattern is matched as a substring of each group's canonical statement,
like `ignore_statement`. When several allowances match, the largest limit
applies. The statement stays in `QueryReport::groups`, and once it exceeds
its allowance, the violation's `threshold` is the allowance.

## Per-scope overrides

A scope can change the handle's configuration for itself only, without a
second `QueryHound` instance:

```rust,ignore
let scoped = queryhound
    .scope("paginated export")
    .repetition_threshold(500)           // replaces the handle's threshold
    .allow_repetition("FROM pages", 1_000) // adds to the handle's allowances
    .ignore_statement("pg_advisory_lock")  // adds to the handle's ignore patterns
    .query_budget(600)                   // replaces the handle's budget
    .run(async {
        // ...intentionally repeated per-page SELECTs...
    })
    .await;
```

With the `regex` feature, `ScopeBuilder::ignore_statement_regex` takes an
already compiled `regex::Regex`. Every other scope keeps the handle's
configuration. A threshold or allowance of `0` is clamped to `1` rather
than rejected, since `ScopeBuilder` methods can't return a `Result`.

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
  queries past `analysis_limit`.
- A budget of `0` means the scope must not run any query.
- Queries that run inside a [nested scope](crate::guide::scopes#nested-scopes)
  belong to that scope only, so they don't count toward the outer scope's
  budget.
- `QueryHoundBuilder::query_budget` sets a default for every scope;
  `ScopeBuilder::query_budget` replaces it for one scope.

# Statement canonicalization and grouping

Every statement is first reduced to a canonical form
([`fingerprint::canonicalize`](crate::fingerprint::canonicalize)) that:

- Trims leading/trailing ASCII whitespace and trailing semicolons.
- Removes `--` line comments and `/* ... */` block comments outside quotes,
  so statements that differ only in comments (for example, per-request
  [sqlcommenter](https://google.github.io/sqlcommenter/) tags) share one
  group. Block comments are not nested.
- Collapses runs of ASCII whitespace outside quotes into a single space.
- Preserves quoted regions verbatim: string literals (`'...'`, PostgreSQL
  `E'...'` escape strings and `$$...$$` / `$tag$...$tag$` dollar quotes),
  double-quoted identifiers and backtick-quoted identifiers (MySQL,
  SQLite).

Statements are then grouped by a key derived from the canonical form
([`fingerprint::grouping_key`](crate::fingerprint::grouping_key), also in
[`QueryGroup::grouping_key`](crate::QueryGroup::grouping_key)):

- ASCII letters outside quotes are lowercased, so `SELECT ... FROM users`
  and `select ... from users` share one group. Keywords are
  case-insensitive, and so are unquoted identifiers in PostgreSQL and
  SQLite; string literals and double-quoted identifiers keep their case.
- With `normalize_literals(true)`, string and numeric literals are also
  replaced by `?` (digits inside identifiers such as `t1`, and placeholders
  such as `$1`, are left alone), and `IN` lists made only of literals and
  placeholders collapse to `in (...)`, so `IN ($1, $2)` and
  `IN ($1, $2, $3)` share one group.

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
`Display` with this format (no ANSI colors). The exact wording may change
in any release: match on the report's fields, not on its text.
[`QueryReport::assert_clean`](crate::QueryReport::assert_clean) panics with
it, [`QueryReport::into_result`](crate::QueryReport::into_result) returns it
as an `Err`, and
[`QueryReport::warn_if_not_clean`](crate::QueryReport::warn_if_not_clean)
logs it as a `WARN` event at target `queryhound::report`, for applications
where a panic is not an option.

Every field is also available as plain data. Each
[`QueryViolation`](crate::QueryViolation) variant carries its own data,
and [`QueryViolation::kind`](crate::QueryViolation::kind) gives just its
kind:

```rust
use queryhound::{QueryReport, QueryViolation, ViolationKind};

fn summarize(report: &QueryReport) {
    for violation in &report.violations {
        match violation {
            QueryViolation::RepeatedSelect { statement, executions, origins, .. } => {
                println!("{executions}x {statement} from {origins:?}");
            }
            QueryViolation::QueryBudgetExceeded { queries, budget, .. } => {
                println!("{queries} queries, budget {budget}");
            }
            other => println!("{:?}", other.kind()),
        }
    }
    let n_plus_one = report
        .violations
        .iter()
        .filter(|violation| violation.kind() == ViolationKind::RepeatedSelect)
        .count();
    println!("{n_plus_one} probable N+1 queries");
}
```

## Exporting reports

With the `json` feature, a report turns itself into JSON, to archive in CI
or feed to other tools:

```rust,ignore
std::fs::write("target/queryhound/list-users.json", scoped.report.to_json_pretty())?;
tracing::info!(report = %scoped.report.to_json(), "queryhound report");
```

[`to_json`](crate::QueryReport::to_json) gives one compact line, for
logs; [`to_json_pretty`](crate::QueryReport::to_json_pretty) an indented
document, for people. Neither can fail.

The `json` feature builds on the `serde` feature, which on its own makes
`QueryReport` and the types in it implement `Serialize` and `Deserialize`,
for any other format or to read a report back:

```rust,ignore
let json = serde_json::to_string(&scoped.report)?;
let report: queryhound::QueryReport = serde_json::from_str(&json)?;
```

Violations are tagged with a `kind` field (`"repeated_select"`,
`"query_budget_exceeded"`, `"analysis_limit_reached"`, `"not_observed"`),
and durations are numbers of seconds, in `total_elapsed_secs` and
`maximum_elapsed_secs`.

## Where a query came from

`Executed from` lists the `tracing` spans between the scope and the
repeated query, outermost first -- here, the query ran inside a
`load_orders` span inside a `list_users` span. The same paths are in
[`QueryGroup::origins`](crate::QueryGroup::origins) and the `origins` of
[`QueryViolation::RepeatedSelect`](crate::QueryViolation::RepeatedSelect), up to five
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

# Baselines

A [`Baseline`](crate::Baseline) lists probable N+1 queries you already know
about, so a test suite fails only on *new* ones while the old ones are
fixed over time. Each entry is a scope name and a grouping key, stored one
per line in a plain text file that diffs well in code review.

```rust,ignore
use std::sync::LazyLock;
use queryhound::Baseline;

const BASELINE_FILE: &str = "tests/queryhound-baseline.txt";
static BASELINE: LazyLock<Baseline> =
    LazyLock::new(|| Baseline::load(BASELINE_FILE).expect("readable baseline"));

/// Records the report's repeated SELECTs when regenerating the baseline,
/// and otherwise fails on any that the baseline doesn't know.
fn check(report: queryhound::QueryReport) {
    if std::env::var_os("QUERYHOUND_UPDATE_BASELINE").is_some() {
        Baseline::append_report(BASELINE_FILE, &report).expect("writable baseline");
    } else {
        report.apply_baseline(&BASELINE).assert_clean();
    }
}
```

- [`QueryReport::apply_baseline`](crate::QueryReport::apply_baseline) moves
  known repeated `SELECT`s to
  [`QueryReport::baselined`](crate::QueryReport::baselined); they no longer
  make the report unclean, and `Display` mentions how many were suppressed.
  Other kinds of violation are never baselined.
- To regenerate the file, delete it and run the tests with
  `QUERYHOUND_UPDATE_BASELINE=1`. `append_report` makes one append per call,
  so tests running in parallel can share the file; duplicates are merged on
  load. Afterwards, `Baseline::load(..)?.save(..)?` sorts and deduplicates it.
- Entries match by scope name, so give scopes stable, distinct names.
- Grouping keys may change between QueryHound releases; regenerate the
  baseline after upgrading if known queries fail again.
- A baseline file contains statement text; see
  [Privacy](crate::guide::privacy).

# False-positive guidance

A repeated `SELECT` is not always a bug:

- **Give intentionally repeated statements an allowance** (a per-item
  permission check, a rate limiter, a cache-miss lookup) with
  [`allow_repetition`](#repetition-allowances), or ignore them with
  `ignore_statement(...)` if their count never matters.
- **Pagination and batch workers** that issue the same `SELECT` per page or
  chunk look identical to an N+1 pattern. Scope them separately, give them
  a [per-scope threshold](#per-scope-overrides), or ignore the statement.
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
  are **not** grouped together. Nested block comments (`/* /* */ */`,
  valid in PostgreSQL) and MySQL's `#` line comments (`#` is an operator
  in PostgreSQL) are not supported. MySQL's backslash escapes in
  plain strings (`'it\'s'`) are not either: in standard SQL, and in
  PostgreSQL, a backslash in a plain string is an ordinary character, so
  `'C:\'` is a complete string, and QueryHound cannot tell which rule
  applies. PostgreSQL's `E'...'` strings, where backslash escapes are
  explicit, are supported. These only matter for interpolated SQL; with
  bound parameters, statement text contains no string values.
- **Grouping is case-insensitive outside quotes.** Where unquoted table
  names are case-sensitive (MySQL on Linux, for example), `FROM Users` and
  `FROM users` share one group even though they name different tables. An
  N+1 loop emits the exact same text every time, so this only matters for
  unusual schemas.
- **Interpolated literals split groups by default.** Statements built by
  interpolating different values into the SQL text, rather than binding
  them, are separate groups unless `normalize_literals(true)` is set. So
  are `IN` lists of different lengths.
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

# Performance

QueryHound's work happens in the layer, synchronously, as each
`sqlx::query` event is emitted. Measured with `cargo bench --bench
overhead` (synthetic SQLx-shaped events, release build, one x86-64 core;
your numbers will differ, the proportions should not):

| Situation | Per query |
|---|---|
| `tracing` event with no QueryHound layer (for comparison) | ~7 ns |
| QueryHound layer installed, query outside any scope | ~9 ns |
| Inside a scope, the same statement repeated (an N+1 loop) | ~0.6 µs |
| Inside a scope, under two `tracing` spans | ~0.7 µs |
| Inside a scope, every statement different | ~1 µs |

Outside a scope, the layer only checks whether the event belongs to one,
so leaving it installed in production costs next to nothing. Inside a
scope, the cost is canonicalizing and grouping the statement text (it
grows with the statement's length), a small fraction of any real database
round trip. Memory per scope grows with the number of *distinct*
statements, and is bounded by
[`analysis_limit`](crate::QueryHoundConfig::analysis_limit).
