//! [Tower](https://docs.rs/tower) middleware that runs every request in its
//! own QueryHound scope. Requires the `tower` crate feature.
//!
//! [`ScopeLayer`] works with any Tower-based server (axum, tonic, hyper's
//! Tower integration...). For each request, it names a scope, runs the
//! inner service's response future inside it, and hands the resulting
//! [`QueryReport`] to a callback: by default, [`WarnIfNotClean`], which logs
//! unclean reports with [`QueryReport::warn_if_not_clean`]. It never panics
//! and never changes the response.
//!
//! # Examples
//!
//! With axum (`axum::Router::layer` accepts any Tower layer):
//!
//! ```
//! use queryhound::QueryHound;
//! use queryhound::tower::ScopeLayer;
//!
//! # fn build() -> Result<(), queryhound::ConfigError> {
//! let (queryhound, layer) = QueryHound::builder().build()?;
//! // ...install `layer` in the global subscriber as usual...
//!
//! let per_request = ScopeLayer::new(queryhound, |request: &http::Request<()>| {
//!     format!("{} {}", request.method(), request.uri().path())
//! });
//! // let app = axum::Router::new().route(...).layer(per_request);
//! # let _ = (layer, per_request);
//! # Ok(())
//! # }
//! ```
//!
//! To do something else with each report, for example to collect them in
//! an end-to-end test, pass a closure to [`ScopeLayer::on_report`].
//!
//! # What counts toward a request
//!
//! The scope covers the inner service's *response future*: everything a
//! typical handler does. Work an inner service does synchronously inside
//! `Service::call`, before returning its future, runs outside the scope.
//! Like any scope, work moved to another task with `tokio::spawn` must be
//! instrumented to count; see
//! [Spawned tasks](crate::guide::scopes#spawned-tasks).

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use tower_layer::Layer;
use tower_service::Service;

use crate::report::QueryReport;
use crate::scope::QueryHound;

/// What [`ScopeService`] does with each request's report.
///
/// Implemented for [`WarnIfNotClean`], the default, and for every
/// `Fn(QueryReport) + Clone + Send + Sync + 'static` closure.
pub trait OnReport: Clone + Send + Sync + 'static {
    /// Called once per request, after its response future completed.
    fn on_report(&self, report: QueryReport);
}

impl<F> OnReport for F
where
    F: Fn(QueryReport) + Clone + Send + Sync + 'static,
{
    fn on_report(&self, report: QueryReport) {
        self(report);
    }
}

/// The default [`OnReport`]: logs every unclean report with
/// [`QueryReport::warn_if_not_clean`].
#[derive(Debug, Clone, Copy, Default)]
pub struct WarnIfNotClean;

impl OnReport for WarnIfNotClean {
    fn on_report(&self, report: QueryReport) {
        report.warn_if_not_clean();
    }
}

/// A Tower [`Layer`] that runs every request in its own QueryHound scope.
/// See the [module documentation](self).
///
/// `N` names each request's scope: a `Fn(&Request) -> String`.
#[derive(Clone)]
pub struct ScopeLayer<N, R = WarnIfNotClean> {
    queryhound: QueryHound,
    name: N,
    on_report: R,
}

impl<N> ScopeLayer<N> {
    /// A layer that names each request's scope with `name` and logs
    /// unclean reports with [`WarnIfNotClean`].
    pub fn new(queryhound: QueryHound, name: N) -> Self {
        Self {
            queryhound,
            name,
            on_report: WarnIfNotClean,
        }
    }
}

impl<N, R> ScopeLayer<N, R> {
    /// Replaces what is done with each request's report.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::sync::{Arc, Mutex};
    ///
    /// use queryhound::{QueryHound, QueryReport};
    /// use queryhound::tower::ScopeLayer;
    ///
    /// let (queryhound, _layer) = QueryHound::builder().build().unwrap();
    /// let reports = Arc::new(Mutex::new(Vec::<QueryReport>::new()));
    ///
    /// let collected = Arc::clone(&reports);
    /// let per_request = ScopeLayer::new(queryhound, |_: &http::Request<()>| "request".to_owned())
    ///     .on_report(move |report| collected.lock().unwrap().push(report));
    /// # let _ = per_request;
    /// ```
    pub fn on_report<R2: OnReport>(self, on_report: R2) -> ScopeLayer<N, R2> {
        ScopeLayer {
            queryhound: self.queryhound,
            name: self.name,
            on_report,
        }
    }
}

impl<N, R: fmt::Debug> fmt::Debug for ScopeLayer<N, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeLayer")
            .field("queryhound", &self.queryhound)
            .field("on_report", &self.on_report)
            .finish_non_exhaustive()
    }
}

impl<S, N: Clone, R: Clone> Layer<S> for ScopeLayer<N, R> {
    type Service = ScopeService<S, N, R>;

    fn layer(&self, inner: S) -> Self::Service {
        ScopeService {
            inner,
            queryhound: self.queryhound.clone(),
            name: self.name.clone(),
            on_report: self.on_report.clone(),
        }
    }
}

/// The Tower [`Service`] [`ScopeLayer`] wraps around an inner service.
#[derive(Clone)]
pub struct ScopeService<S, N, R = WarnIfNotClean> {
    inner: S,
    queryhound: QueryHound,
    name: N,
    on_report: R,
}

impl<S: fmt::Debug, N, R: fmt::Debug> fmt::Debug for ScopeService<S, N, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeService")
            .field("inner", &self.inner)
            .field("queryhound", &self.queryhound)
            .field("on_report", &self.on_report)
            .finish_non_exhaustive()
    }
}

impl<S, N, R, Request> Service<Request> for ScopeService<S, N, R>
where
    S: Service<Request>,
    S::Future: Send + 'static,
    N: Fn(&Request) -> String,
    R: OnReport,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let name = (self.name)(&request);
        let response = self.inner.call(request);
        let queryhound = self.queryhound.clone();
        let on_report = self.on_report.clone();
        Box::pin(async move {
            let scoped = queryhound.scope(name).run(response).await;
            on_report.on_report(scoped.report);
            scoped.output
        })
    }
}
