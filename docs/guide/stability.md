What QueryHound promises not to break, and how it handles Rust and SQLx
versions.

# Semantic versioning

QueryHound follows [Semantic Versioning](https://semver.org):
nothing covered below changes incompatibly within a major version (1.x).
Breaking changes wait for 2.0.0, and are listed in the changelog with
migration notes.

Covered:

- **The Rust API**: every public item, with every combination of crate
  features. Report, configuration and error types are `#[non_exhaustive]`,
  so adding a field, a violation kind, a configuration option or an error
  variant is *not* breaking; match with wildcard arms and `..`.
- **Default configuration values.** Changing one, such as
  [`repetition_threshold`](crate::QueryHoundConfig::repetition_threshold)
  or [`require_observation`](crate::QueryHoundConfig::require_observation),
  is breaking.
- **Crate features**: existing features keep their meaning, and new ones
  are additive and off by default.
- **The serialized report** (with the `serde` or `json` feature): field
  names, the violation `kind` tags, and units (durations in seconds). New
  fields and kinds may appear, so consumers should ignore what they don't
  know.
- **The baseline file format**: a file written by any 1.x release can be
  read by any later 1.x release.
- **What QueryHound emits to `tracing`**: the scope span (target
  `queryhound::scope`, name `queryhound_scope`, level `INFO`), which
  filters must let through, and the `queryhound::report` event target used
  by [`warn_if_not_clean`](crate::QueryReport::warn_if_not_clean), with its
  `scope`, `violations` and `total_queries` fields.

Not covered, so they may change in a minor release, always listed in the
changelog:

- **Grouping keys and canonical forms.** When grouping improves, two
  statements may start or stop sharing a group, and
  [`grouping_key`](crate::fingerprint::grouping_key) may return a
  different string, so a [baseline](crate::guide::detection#baselines)
  may need regenerating. Patch releases only change them to fix a bug.
- **Which statements are flagged.** A better classifier may report a
  probable N+1 query that an earlier release missed, or stop reporting a
  false positive. Detection is a heuristic, and improving it is not a
  breaking change.

Not covered at all:

- **The `Display` text** of reports and errors, which is meant for people
  and may change in any release, patch releases included. Match on the
  report's fields, or its serialized form, instead.
- **Anything undocumented**, such as the internal way the layer recognizes
  SQLx's events.

# Public dependencies

Some of QueryHound's dependencies are part of its API, because their types
or traits appear in it:

| Dependency | Version | Where it appears |
|---|---|---|
| `tracing-subscriber` | 0.3 | [`QueryHoundLayer`](crate::QueryHoundLayer) implements its `Layer` trait. |
| `regex` | 1 | With the `regex` feature: [`ScopeBuilder::ignore_statement_regex`](crate::ScopeBuilder::ignore_statement_regex) and [`IgnoredRegexPattern::regex`](crate::IgnoredRegexPattern::regex). |
| `serde` | 1 | With the `serde` feature: the `Serialize` and `Deserialize` impls. |
| `tower-layer`, `tower-service` | 0.3 | With the `tower` feature: [`ScopeLayer`](crate::tower::ScopeLayer) and [`ScopeService`](crate::tower::ScopeService) implement their traits. |

Moving to an incompatible version of one of them (say, `tower-service`
0.4) would break your code, so it is treated like any other breaking
change and waits for QueryHound 2.0. Where possible, support for the new
version is added in a minor release, *alongside* the old one, behind a new
feature. Compatible updates (a new `regex` 1.x) are not breaking.

Private dependencies, such as `thiserror` and `serde_json`, can change in
any release.

# Deprecation

An API that is going away is first marked `#[deprecated]`, with a note
naming its replacement, in a minor release. It keeps working for the rest
of that major version and is only removed in the next one.

# Minimum supported Rust version

The MSRV is **1.85**, checked in CI for the library with every feature
combination. It applies to the library only; QueryHound's own tests and
benchmarks use dependencies that need a newer compiler.

Raising the MSRV is not treated as a breaking change, but it only happens
in a minor release, never a patch release, only to a Rust version released
at least six months earlier, and it is always listed in the changelog.

# Supported SQLx versions and databases

QueryHound does not depend on SQLx: it reads the events SQLx's
`sqlx::query` logger emits (see
[Compatibility](crate::guide::compatibility)). "Supported" means tested:
CI runs the integration tests against each supported SQLx version.

- QueryHound supports at least the **two most recent SQLx minor versions**
  (today, 0.8.x and 0.9.x).
- Support for a new SQLx version is added in a minor or patch release,
  once its events are verified. When they are unchanged, which has been
  the case so far, older QueryHound releases work with it too, untested.
- Support for an old SQLx version is only dropped in a minor release, when
  it falls out of the two most recent, and is listed in the changelog.
- The **databases** tested are SQLite, PostgreSQL and MySQL. SQLx logs
  every driver's queries through the same shared logger, so any database
  SQLx supports produces the same events.
