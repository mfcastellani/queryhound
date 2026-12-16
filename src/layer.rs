//! [`QueryHoundLayer`], a `tracing_subscriber::Layer` that observes SQLx
//! query-completion events and attributes them to the nearest active
//! QueryHound scope.

use std::sync::{Arc, Weak};

use tracing::field::{Field, Visit};
use tracing::span;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::event::{SQLX_QUERY_TARGET, SqlxEventAdapter};
use crate::scope::{SCOPE_ID_FIELD, SCOPE_SPAN_TARGET, ScopeId, ScopeRegistry, ScopeState};

/// Stored in a QueryHound scope span's extensions so [`QueryHoundLayer`]
/// can find the nearest active scope for any given event by walking up the
/// event's span scope, leaf to root, looking for the first span that
/// carries one of these *and* belongs to that layer's own registry.
///
/// The scope's state is resolved once, when the span is created, so
/// recording a query never touches the registry's shared map: it only
/// upgrades `state` and locks that one scope's collector. `state` stops
/// upgrading as soon as the scope ends.
///
/// When several `QueryHoundLayer`s share one subscriber, every one of them
/// sees the same scope span in `on_new_span`, but only the layer whose
/// registry knows the scope id (they are unique process-wide) inserts a
/// marker, tagged with that registry's id.
struct ScopeMarker {
    registry_id: u64,
    state: Weak<ScopeState>,
}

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

        let Some(scope_id) = visitor.scope_id else {
            return;
        };
        // Another instance's scope: that instance's layer marks it.
        let Some(state) = self.registry.resolve(ScopeId::from_u64(scope_id)) else {
            return;
        };
        if let Some(active) = state.upgrade() {
            active.mark_observed();
        }

        if let Some(span) = ctx.span(id) {
            let mut extensions = span.extensions_mut();
            // `ExtensionsMut::insert` panics if a value of this type is
            // already present. Only one registry can know this scope id, so
            // that should never happen, but never panic on it.
            if extensions.get_mut::<ScopeMarker>().is_none() {
                extensions.insert(ScopeMarker {
                    registry_id: self.registry.id(),
                    state,
                });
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

        let Some((state, origin)) = nearest_scope(&ctx, event, self.registry.id()) else {
            return;
        };

        let Some(query_event) = SqlxEventAdapter::extract(event) else {
            return;
        };

        state.record(query_event, &origin);
    }
}

/// Finds the innermost active scope *of the registry `registry_id`* for
/// `event`, if any, by walking its span scope from leaf to root.
///
/// Also returns the query's origin: the names of the spans between the
/// scope's span and the event, outermost first (for example
/// `["list_users", "load_orders"]`). QueryHound's own scope spans are left
/// out. The names are `&'static str` from span metadata, so collecting
/// them allocates only the `Vec`.
///
/// Scope spans that belong to a different `QueryHound` instance sharing
/// the same subscriber are skipped rather than treated as the nearest
/// scope: each instance attributes queries independently of the others. So
/// are scope spans whose scope has already ended (a span can outlive its
/// scope, for example when it was captured to instrument a spawned task).
fn nearest_scope<S>(
    ctx: &Context<'_, S>,
    event: &tracing::Event<'_>,
    registry_id: u64,
) -> Option<(Arc<ScopeState>, Vec<&'static str>)>
where
    S: tracing::Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    let scope = ctx.event_scope(event)?;
    let mut origin = Vec::new();
    for span in scope {
        let state = span
            .extensions()
            .get::<ScopeMarker>()
            .filter(|marker| marker.registry_id == registry_id)
            .and_then(|marker| marker.state.upgrade());
        if let Some(state) = state {
            origin.reverse();
            return Some((state, origin));
        }
        if span.metadata().target() != SCOPE_SPAN_TARGET {
            origin.push(span.name());
        }
    }
    None
}
