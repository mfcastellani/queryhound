//! [`QueryHoundLayer`], a `tracing_subscriber::Layer` that observes SQLx
//! query-completion events and attributes them to the nearest active
//! QueryHound scope.

use std::sync::Arc;

use tracing::field::{Field, Visit};
use tracing::span;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::event::{SQLX_QUERY_TARGET, SqlxEventAdapter};
use crate::scope::{SCOPE_ID_FIELD, SCOPE_SPAN_TARGET, ScopeId, ScopeRegistry};

/// Stored in a QueryHound scope span's extensions so [`QueryHoundLayer`]
/// can find the nearest active scope for any given event by walking up the
/// event's span scope, leaf to root, looking for the first span that
/// carries one of these *and* belongs to that layer's own registry.
///
/// When several `QueryHoundLayer`s share one subscriber, every one of them
/// sees the same scope span in `on_new_span` and derives the same marker
/// from it (scope ids are unique process-wide), so only the first layer to
/// get there inserts it; the rest find it already present.
struct ScopeMarker(ScopeId);

/// A [`tracing_subscriber::Layer`] that observes SQLx's `sqlx::query`
/// tracing events and records them against whichever QueryHound scope is
/// currently active.
///
/// Install this in your `tracing_subscriber::Registry` alongside any other
/// layers you use (such as `tracing_subscriber::fmt::layer()`). It ignores
/// every event that is not both inside an active QueryHound scope span
/// *and* targeted at `sqlx::query`, so it is safe to install
/// unconditionally alongside your normal logging setup.
///
/// Obtain one, together with the [`QueryHound`](crate::QueryHound) handle
/// it feeds, from [`QueryHound::builder`](crate::QueryHound::builder).
///
/// # Examples
///
/// ```
/// use queryhound::QueryHound;
/// use tracing_subscriber::prelude::*;
///
/// let (_queryhound, layer) = QueryHound::builder().build().unwrap();
/// let _subscriber = tracing_subscriber::registry().with(layer);
/// ```
pub struct QueryHoundLayer {
    registry: Arc<ScopeRegistry>,
}

impl QueryHoundLayer {
    pub(crate) fn new(registry: Arc<ScopeRegistry>) -> Self {
        Self { registry }
    }
}

impl std::fmt::Debug for QueryHoundLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryHoundLayer").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct ScopeIdVisitor {
    scope_id: Option<u64>,
}

impl Visit for ScopeIdVisitor {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == SCOPE_ID_FIELD {
            self.scope_id = Some(value);
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

impl<S> Layer<S> for QueryHoundLayer
where
    S: tracing::Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
        if attrs.metadata().target() != SCOPE_SPAN_TARGET {
            return;
        }

        let mut visitor = ScopeIdVisitor::default();
        attrs.record(&mut visitor);

        if let (Some(scope_id), Some(span)) = (visitor.scope_id, ctx.span(id)) {
            let mut extensions = span.extensions_mut();
            // `ExtensionsMut::insert` panics if a value of this type is
            // already present, which is exactly what happens when another
            // `QueryHoundLayer` in the same subscriber has already marked
            // this span. Its marker carries the same id, so keep it.
            if extensions.get_mut::<ScopeMarker>().is_none() {
                extensions.insert(ScopeMarker(ScopeId::from_u64(scope_id)));
            }
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
        // Ordered deliberately: check the cheap target string first, then
        // walk the (allocation-free) span scope to confirm a QueryHound
        // scope is actually active, and only *then* pay the cost of fully
        // visiting and allocating the event's fields via
        // `SqlxEventAdapter`. An SQLx event outside any scope, or an
        // unrelated event, is discarded before any string is allocated.
        if event.metadata().target() != SQLX_QUERY_TARGET {
            return;
        }

        let Some(scope_id) = nearest_scope(&ctx, event, &self.registry) else {
            return;
        };

        let Some(query_event) = SqlxEventAdapter::extract(event) else {
            return;
        };

        self.registry.record(scope_id, query_event);
    }
}

/// Finds the innermost active scope *of `registry`* for `event`, if any,
/// by walking its span scope from leaf to root.
///
/// Scope spans that belong to a different `QueryHound` instance sharing
/// the same subscriber are skipped rather than treated as the nearest
/// scope: each instance attributes queries independently of the others.
fn nearest_scope<S>(
    ctx: &Context<'_, S>,
    event: &tracing::Event<'_>,
    registry: &ScopeRegistry,
) -> Option<ScopeId>
where
    S: tracing::Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    let scope = ctx.event_scope(event)?;
    for span in scope {
        let marker = span
            .extensions()
            .get::<ScopeMarker>()
            .map(|marker| marker.0);
        if let Some(scope_id) = marker {
            if registry.contains(scope_id) {
                return Some(scope_id);
            }
        }
    }
    None
}
