//! DRF-style post-save signals with row payloads, built from two rc.9 hooks.
//!
//! `entity_watch` alone is a signal without an instance: it delivers only
//! the entity name and action. This module pairs it with
//! `before_active_model_save`, which does see the row: the save hook
//! captures a clone into a per-request [`SignalBuffer`], and `entity_watch`
//! drains the buffer after commit and calls the registered handlers with
//! the captured rows.
//!
//! Payload coverage follows whoever serves the mutation: upstream's
//! generated bundle sends the save hook only on create, so update/delete
//! signals fire with `row: None` there. Served by this crate's hooked
//! builders, the save hook runs per row on update and delete too, and
//! signals carry the row on all three paths (`tests/signals.rs`).
//! A later [`crate::WriteSetHook`] amendment is not reflected in this
//! payload because signals capture at the earlier per-row save-hook point.
//!
//! Callers must attach a fresh `SignalBuffer` to each request —
//! `Request::new(query).data(SignalBuffer::default())` — so concurrent
//! requests cannot see each other's rows. Without one, signals still fire,
//! payload-less.

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use sea_orm::entity::prelude::async_trait;
use seaography::{
    async_graphql::dynamic::ResolverContext, GuardAction, LifecycleHooksInterface, OperationType,
};

type CapturedRow = Arc<dyn Any + Send + Sync>;
type CaptureFn = Arc<dyn Fn(&dyn Any) -> Option<CapturedRow> + Send + Sync>;
type HandlerFn = Arc<
    dyn for<'a> Fn(
            &ResolverContext<'a>,
            OperationType,
            Option<CapturedRow>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// Per-request store carrying rows from the save hook to `entity_watch`.
/// Attach one to each GraphQL request via `.data(SignalBuffer::default())`.
#[derive(Default)]
pub struct SignalBuffer {
    rows: Mutex<Vec<(String, CapturedRow)>>,
}

impl SignalBuffer {
    fn capture(&self, entity: &str, row: CapturedRow) {
        self.rows
            .lock()
            .expect("signal buffer poisoned")
            .push((entity.to_owned(), row));
    }

    fn drain(&self, entity: &str) -> Vec<CapturedRow> {
        let mut rows = self.rows.lock().expect("signal buffer poisoned");
        let (matching, rest) = std::mem::take(&mut *rows)
            .into_iter()
            .partition(|(e, _)| e == entity);
        *rows = rest;
        matching.into_iter().map(|(_, row)| row).collect()
    }
}

struct Subscription {
    entity: String,
    capture: CaptureFn,
    handler: HandlerFn,
}

/// A hook set delivering post-commit signals. Register it inside
/// [`crate::ComposedHooks`] like any other hook set.
#[derive(Default)]
pub struct Signals {
    subscriptions: Vec<Subscription>,
}

impl Signals {
    /// Subscribe to post-mutation events for one entity. `A` is the
    /// entity's `ActiveModel`; on the create path the handler receives the
    /// row as saved (after earlier hook sets mutated it), on other paths it
    /// receives `None`.
    pub fn on<A, F, Fut>(mut self, entity: &str, handler: F) -> Self
    where
        A: Clone + Send + Sync + 'static,
        F: Fn(OperationType, Option<A>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.subscriptions.push(Subscription {
            entity: entity.to_owned(),
            capture: Arc::new(|row: &dyn Any| {
                row.downcast_ref::<A>()
                    .cloned()
                    .map(|row| Arc::new(row) as CapturedRow)
            }),
            handler: Arc::new(move |_ctx, action, row| {
                let row = row.and_then(|row| row.downcast_ref::<A>().cloned());
                let handler = handler.clone();
                Box::pin(async move { handler(action, row).await })
            }),
        });
        self
    }

    /// Subscribe with access to request schema data. The callback must clone
    /// anything it needs from `ctx` before returning its owned future.
    pub fn on_with_context<A, F, Fut>(mut self, entity: &str, handler: F) -> Self
    where
        A: Clone + Send + Sync + 'static,
        F: for<'a> Fn(&ResolverContext<'a>, OperationType, Option<A>) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.subscriptions.push(Subscription {
            entity: entity.to_owned(),
            capture: Arc::new(|row: &dyn Any| {
                row.downcast_ref::<A>()
                    .cloned()
                    .map(|row| Arc::new(row) as CapturedRow)
            }),
            handler: Arc::new(move |ctx, action, row| {
                let row = row.and_then(|row| row.downcast_ref::<A>().cloned());
                Box::pin(handler(ctx, action, row))
            }),
        });
        self
    }
}

#[async_trait::async_trait]
impl LifecycleHooksInterface for Signals {
    fn before_active_model_save(
        &self,
        ctx: &ResolverContext,
        entity: &str,
        _action: OperationType,
        active_model: &mut dyn Any,
    ) -> GuardAction {
        if let Ok(buffer) = ctx.data::<SignalBuffer>() {
            for subscription in self.subscriptions.iter().filter(|s| s.entity == entity) {
                if let Some(row) = (subscription.capture)(active_model) {
                    buffer.capture(entity, row);
                    break;
                }
            }
        }
        GuardAction::Allow
    }

    async fn entity_watch(&self, ctx: &ResolverContext, entity: &str, action: OperationType) {
        let rows = ctx
            .data::<SignalBuffer>()
            .map(|buffer| buffer.drain(entity))
            .unwrap_or_default();
        for subscription in self.subscriptions.iter().filter(|s| s.entity == entity) {
            if rows.is_empty() {
                (subscription.handler)(ctx, action, None).await;
            } else {
                for row in &rows {
                    (subscription.handler)(ctx, action, Some(row.clone())).await;
                }
            }
        }
    }
}
