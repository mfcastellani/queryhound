//! What QueryHound costs per query: canonicalizing and grouping a statement,
//! and the layer's work for each `sqlx::query` event, inside a scope and
//! outside any scope.
//!
//! ```text
//! cargo bench --bench overhead
//! ```
//!
//! The layer benchmarks emit synthetic events shaped like SQLx's, so they
//! measure QueryHound and `tracing`, not a database. Each iteration runs
//! [`QUERIES`] queries; criterion reports the time per query.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use queryhound::QueryHound;
use queryhound::fingerprint::{canonicalize, grouping_key};
use tracing_subscriber::prelude::*;

/// Queries per iteration of the layer benchmarks.
const QUERIES: u64 = 1_000;

const SHORT: &str = "SELECT id, name FROM users WHERE id = $1";
const LONG: &str = "
    /* controller=orders,action=index */
    SELECT o.id, o.total, o.created_at, c.name AS customer
    FROM orders o
    JOIN customers c ON c.id = o.customer_id   -- the buyer
    WHERE o.status = 'paid' AND o.total > 100.50
      AND o.region IN ($1, $2, $3, $4, $5)
    ORDER BY o.created_at DESC
    LIMIT 50;
";

/// Emits an event shaped like SQLx's query completion event.
fn emit_query(statement: &str) {
    tracing::event!(
        target: "sqlx::query",
        tracing::Level::DEBUG,
        summary = "SELECT id, name FROM …",
        db.statement = statement,
        rows_affected = 0u64,
        rows_returned = 1u64,
        elapsed_secs = 0.0001_f64,
    );
}

fn fingerprint(c: &mut Criterion) {
    let mut group = c.benchmark_group("fingerprint");
    for (name, sql) in [("short", SHORT), ("long", LONG)] {
        group.throughput(Throughput::Bytes(sql.len() as u64));
        group.bench_with_input(BenchmarkId::new("canonicalize", name), sql, |b, sql| {
            b.iter(|| canonicalize(black_box(sql)))
        });
        group.bench_with_input(BenchmarkId::new("grouping_key", name), sql, |b, sql| {
            b.iter(|| grouping_key(black_box(sql), false))
        });
        group.bench_with_input(
            BenchmarkId::new("grouping_key_normalized", name),
            sql,
            |b, sql| b.iter(|| grouping_key(black_box(sql), true)),
        );
    }
    group.finish();
}

fn layer(c: &mut Criterion) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("builds a runtime");
    let distinct: Vec<String> = (0..QUERIES)
        .map(|n| format!("SELECT id, name FROM table_{n} WHERE id = $1"))
        .collect();

    let mut group = c.benchmark_group("layer");
    group.throughput(Throughput::Elements(QUERIES));

    // The cost of the event itself, with no QueryHound layer: the baseline
    // the other numbers add to.
    tracing::subscriber::with_default(tracing_subscriber::registry(), || {
        group.bench_function("without_queryhound", |b| {
            b.iter(|| {
                for _ in 0..QUERIES {
                    emit_query(SHORT);
                }
            })
        });
    });

    let (queryhound, queryhound_layer) = QueryHound::builder().build().expect("valid config");
    let subscriber = tracing_subscriber::registry().with(queryhound_layer);
    tracing::subscriber::with_default(subscriber, || {
        // What every query pays in production outside a scope.
        group.bench_function("outside_any_scope", |b| {
            b.iter(|| {
                for _ in 0..QUERIES {
                    emit_query(SHORT);
                }
            })
        });

        // An N+1 loop: one statement repeated, so one group.
        group.bench_function("in_scope_repeated_statement", |b| {
            b.iter(|| {
                runtime.block_on(queryhound.scope("bench").run(async {
                    for _ in 0..QUERIES {
                        emit_query(SHORT);
                    }
                }))
            })
        });

        // The worst case for grouping: every query is a new group.
        group.bench_function("in_scope_distinct_statements", |b| {
            b.iter(|| {
                runtime.block_on(queryhound.scope("bench").run(async {
                    for statement in &distinct {
                        emit_query(statement);
                    }
                }))
            })
        });

        // Queries under two levels of spans, whose names become origins.
        group.bench_function("in_scope_under_spans", |b| {
            b.iter(|| {
                runtime.block_on(queryhound.scope("bench").run(async {
                    let handler = tracing::info_span!("handler");
                    let _handler = handler.enter();
                    let load = tracing::info_span!("load_orders");
                    let _load = load.enter();
                    for _ in 0..QUERIES {
                        emit_query(SHORT);
                    }
                }))
            })
        });
    });
    group.finish();
}

criterion_group!(benches, fingerprint, layer);
criterion_main!(benches);
