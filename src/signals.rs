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
//! signals carry the row on all three paths.
//! Hooked builders refresh captured rows after write-set amendments, so
//! handlers receive the row that is actually persisted. Builders discard
//! captured rows on every abort path after capture, so a failed mutation
//! cannot leak rows into a later mutation's drain within the same request.
//!
//! Since CDN-4 the [`Signals`] hook set is internal machinery; the public
//! post-commit observation surface is the serializer's
//! [`crate::Serializer::on_commit`], whose delivery rides this module's
//! [`SignalBuffer`] capture/drain (`tests/on_commit.rs`).
//!
//! Callers must attach a fresh `SignalBuffer` to each request —
//! `Request::new(query).data(SignalBuffer::default())` — so concurrent
//! requests cannot see each other's rows. Without one, `on_commit()` does
//! not fire (there is nowhere to carry the committed rows).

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
#[allow(dead_code)]
type HandlerFn = Arc<
    dyn for<'a> Fn(
            &ResolverContext<'a>,
            OperationType,
            Option<CapturedRow>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

use crate::write_set_hooks::WriteSetRow;

/// Per-request store carrying rows from the save hook to `entity_watch`.
/// Attach one to each GraphQL request via `.data(SignalBuffer::default())`.
#[derive(Default)]
pub struct SignalBuffer {
    rows: Mutex<Vec<BufferedRow>>,
}

struct BufferedRow {
    entity: String,
    row: CapturedRow,
    capture: CaptureFn,
}

impl SignalBuffer {
    fn capture(&self, entity: &str, row: CapturedRow, capture: CaptureFn) {
        self.rows
            .lock()
            .expect("signal buffer poisoned")
            .push(BufferedRow {
                entity: entity.to_owned(),
                row,
                capture,
            });
    }

    fn refresh(&self, entity: &str, write_set: &[WriteSetRow<'_>]) {
        let mut rows = self.rows.lock().expect("signal buffer poisoned");
        let buffered = rows.iter_mut().filter(|row| row.entity == entity);
        for (buffered, amended) in buffered.zip(write_set) {
            if let Some(row) = (buffered.capture)(amended.active_model()) {
                buffered.row = row;
            }
        }
    }

    fn discard(&self, entity: &str) {
        self.rows
            .lock()
            .expect("signal buffer poisoned")
            .retain(|row| row.entity != entity);
    }

    /// Capture one persisted model for post-commit
    /// [`crate::Serializer::on_commit`] delivery. Model rows are already
    /// post-amendment (captured after persistence), so their refresh hook
    /// keeps them as captured.
    pub(crate) fn capture_committed_model(&self, entity: &str, row: CapturedRow) {
        self.capture(entity, row, Arc::new(|_| None));
    }

    /// Drain the entity's rows for post-commit
    /// [`crate::Serializer::on_commit`] delivery.
    pub(crate) fn drain_committed_models(&self, entity: &str) -> Vec<CapturedRow> {
        self.drain(entity)
    }

    fn drain(&self, entity: &str) -> Vec<CapturedRow> {
        let mut rows = self.rows.lock().expect("signal buffer poisoned");
        let (matching, rest) = std::mem::take(&mut *rows)
            .into_iter()
            .partition(|row| row.entity == entity);
        *rows = rest;
        matching.into_iter().map(|buffered| buffered.row).collect()
    }
}

pub(crate) fn refresh_write_set_rows(
    ctx: &ResolverContext<'_>,
    entity: &str,
    rows: &[WriteSetRow<'_>],
) {
    if let Ok(buffer) = ctx.data::<SignalBuffer>() {
        buffer.refresh(entity, rows);
    }
}

pub(crate) fn discard_write_set_rows(ctx: &ResolverContext<'_>, entity: &str) {
    if let Ok(buffer) = ctx.data::<SignalBuffer>() {
        buffer.discard(entity);
    }
}

/// Run the fallible span between signal capture and commit, discarding the
/// entity's captured rows if it errors. Without this, an aborted mutation
/// leaves stale rows behind and the next mutation in the same request drains
/// them as phantom signals labeled with its own [`OperationType`].
pub(crate) async fn discard_captured_rows_on_error<T>(
    ctx: &ResolverContext<'_>,
    entity: &str,
    span: impl Future<Output = seaography::async_graphql::Result<T>>,
) -> seaography::async_graphql::Result<T> {
    let result = span.await;
    if result.is_err() {
        discard_write_set_rows(ctx, entity);
    }
    result
}

#[allow(dead_code)]
struct Subscription {
    entity: String,
    capture: CaptureFn,
    handler: HandlerFn,
}

/// A hook set delivering post-commit signals. Since CDN-4 it is internal
/// machinery: applications observe committed rows through the serializer's
/// [`crate::Serializer::on_commit`], and this hook set is retained as the
/// internal distribution target (dead-code allowed until an internal driver
/// lands).
#[allow(dead_code)]
#[derive(Default)]
pub struct Signals {
    subscriptions: Vec<Subscription>,
}

#[allow(dead_code)]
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
                    buffer.capture(entity, row, subscription.capture.clone());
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
