//! End-to-end test of the `tower` feature's per-request scopes, with
//! synthetic SQLx events (see `tests/tracing_integration.rs`).

#![cfg(feature = "tower")]

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use queryhound::tower::ScopeLayer;
use queryhound::{QueryHound, QueryReport, ViolationKind};
use tower::{Layer, ServiceExt, service_fn};
use tracing_subscriber::prelude::*;

fn emit_query(statement: &str) {
    tracing::event!(
        target: "sqlx::query",
        tracing::Level::DEBUG,
        summary = "synthetic",
        db.statement = statement,
        rows_affected = 0u64,
        rows_returned = 1u64,
        elapsed_secs = 0.0001_f64,
    );
}

#[tokio::test]
async fn every_request_gets_its_own_scope_and_report() {
    let (queryhound, layer) = QueryHound::builder()
        .repetition_threshold(2)
        .build()
        .unwrap();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));

    let reports = Arc::new(Mutex::new(Vec::<QueryReport>::new()));
    let collected = Arc::clone(&reports);
    let per_request = ScopeLayer::new(queryhound, |request: &http::Request<u32>| {
        format!("{} {}", request.method(), request.uri().path())
    })
    .on_report(move |report| collected.lock().unwrap().push(report));

    let service = per_request.layer(service_fn(|request: http::Request<u32>| async move {
        for _ in 0..*request.body() {
            emit_query("SELECT * FROM orders WHERE user_id = $1");
        }
        Ok::<_, Infallible>(*request.body() * 10)
    }));

    let request =
        |path: &str, queries: u32| http::Request::builder().uri(path).body(queries).unwrap();
    let response = service.clone().oneshot(request("/users", 5)).await.unwrap();
    assert_eq!(response, 50, "the response is passed through unchanged");
    service.oneshot(request("/health", 1)).await.unwrap();

    let reports = reports.lock().unwrap();
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].scope_name, "GET /users");
    assert_eq!(reports[0].total_queries, 5);
    assert_eq!(
        reports[0].violations[0].kind(),
        ViolationKind::RepeatedSelect
    );
    assert_eq!(reports[1].scope_name, "GET /health");
    assert!(reports[1].is_clean() && reports[1].observed);
}

#[tokio::test]
async fn the_default_callback_does_not_panic_on_unclean_reports() {
    let (queryhound, layer) = QueryHound::builder()
        .repetition_threshold(1)
        .build()
        .unwrap();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(layer));

    let service =
        ScopeLayer::new(queryhound, |_: &()| "request".to_owned()).layer(service_fn(|()| async {
            emit_query("SELECT 1");
            emit_query("SELECT 1");
            Ok::<_, Infallible>("ok")
        }));
    assert_eq!(service.oneshot(()).await.unwrap(), "ok");
}
