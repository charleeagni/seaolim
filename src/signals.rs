//! Request-scoped row storage for [`crate::Serializer::on_commit`].
//!
//! Hooked builders capture persisted rows and drain them after commit. Each
//! operation matches both the originating mutation view and entity, so one
//! view cannot refresh, discard, or deliver another view's rows when both
//! write the same entity in one request. A failed mutation discards only its
//! own view's rows.
//!
//! Callers must attach a fresh `SignalBuffer` to each request —
//! `Request::new(query).data(SignalBuffer::default())` — so concurrent
//! requests cannot see each other's rows. Without one, `on_commit()` does
//! not fire (there is nowhere to carry the committed rows).

use std::any::Any;
use std::future::Future;
use std::sync::{Arc, Mutex};

use seaography::async_graphql::dynamic::ResolverContext;

type CapturedRow = Arc<dyn Any + Send + Sync>;
type CaptureFn = Arc<dyn Fn(&dyn Any) -> Option<CapturedRow> + Send + Sync>;

use crate::serializer::ViewId;
use crate::write_set_hooks::WriteSetRow;

/// Per-request store carrying persisted rows to post-commit delivery.
/// Attach one to each GraphQL request via `.data(SignalBuffer::default())`.
#[derive(Default)]
pub struct SignalBuffer {
    rows: Mutex<Vec<BufferedRow>>,
}

struct BufferedRow {
    view: ViewId,
    entity: String,
    row: CapturedRow,
    capture: CaptureFn,
}

impl SignalBuffer {
    fn capture(&self, view: &ViewId, entity: &str, row: CapturedRow, capture: CaptureFn) {
        self.rows
            .lock()
            .expect("signal buffer poisoned")
            .push(BufferedRow {
                view: view.clone(),
                entity: entity.to_owned(),
                row,
                capture,
            });
    }

    fn refresh(&self, view: &ViewId, entity: &str, write_set: &[WriteSetRow<'_>]) {
        let mut rows = self.rows.lock().expect("signal buffer poisoned");
        let buffered = rows
            .iter_mut()
            .filter(|row| row.view == *view && row.entity == entity);
        // Within one (view, entity), the builder loop captures rows in the
        // same order that it constructs the write set. This zip relies on
        // that shared order when copying write-set amendments into captures.
        for (buffered, amended) in buffered.zip(write_set) {
            if let Some(row) = (buffered.capture)(amended.active_model()) {
                buffered.row = row;
            }
        }
    }

    fn discard(&self, view: &ViewId, entity: &str) {
        self.rows
            .lock()
            .expect("signal buffer poisoned")
            .retain(|row| !(row.view == *view && row.entity == entity));
    }

    /// Capture one persisted model for post-commit
    /// [`crate::Serializer::on_commit`] delivery. Model rows are already
    /// post-amendment (captured after persistence), so their refresh hook
    /// keeps them as captured.
    pub(crate) fn capture_committed_model(&self, view: &ViewId, entity: &str, row: CapturedRow) {
        self.capture(view, entity, row, Arc::new(|_| None));
    }

    /// Drain the entity's rows for post-commit
    /// [`crate::Serializer::on_commit`] delivery.
    pub(crate) fn drain_committed_models(&self, view: &ViewId, entity: &str) -> Vec<CapturedRow> {
        self.drain(view, entity)
    }

    fn drain(&self, view: &ViewId, entity: &str) -> Vec<CapturedRow> {
        let mut rows = self.rows.lock().expect("signal buffer poisoned");
        let (matching, rest) = std::mem::take(&mut *rows)
            .into_iter()
            .partition(|row| row.view == *view && row.entity == entity);
        *rows = rest;
        matching.into_iter().map(|buffered| buffered.row).collect()
    }
}

pub(crate) fn refresh_write_set_rows(
    view: &ViewId,
    ctx: &ResolverContext<'_>,
    entity: &str,
    rows: &[WriteSetRow<'_>],
) {
    if let Ok(buffer) = ctx.data::<SignalBuffer>() {
        buffer.refresh(view, entity, rows);
    }
}

pub(crate) fn discard_write_set_rows(view: &ViewId, ctx: &ResolverContext<'_>, entity: &str) {
    if let Ok(buffer) = ctx.data::<SignalBuffer>() {
        buffer.discard(view, entity);
    }
}

/// Run the fallible span between signal capture and commit, discarding the
/// entity's captured rows if it errors. Without this, an aborted mutation
/// leaves stale rows behind and a later mutation in the same request could
/// otherwise deliver them through the wrong serializer.
pub(crate) async fn discard_captured_rows_on_error<T>(
    view: &ViewId,
    ctx: &ResolverContext<'_>,
    entity: &str,
    span: impl Future<Output = seaography::async_graphql::Result<T>>,
) -> seaography::async_graphql::Result<T> {
    let result = span.await;
    if result.is_err() {
        discard_write_set_rows(view, ctx, entity);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn captured_values(rows: Vec<CapturedRow>) -> Vec<String> {
        rows.into_iter()
            .map(|row| {
                row.downcast_ref::<String>()
                    .expect("captured string")
                    .clone()
            })
            .collect()
    }

    fn capture(buffer: &SignalBuffer, view: &ViewId, entity: &str, value: &str) {
        buffer.capture_committed_model(view, entity, Arc::new(value.to_owned()));
    }

    #[test]
    fn abort_discards_only_the_originating_view_for_the_same_entity() {
        let buffer = SignalBuffer::default();
        let aborting = ViewId::from("abortingView");
        let committing = ViewId::from("committingView");

        capture(&buffer, &aborting, "probes", "aborted");
        capture(&buffer, &committing, "probes", "committed");
        buffer.discard(&aborting, "probes");

        assert!(buffer
            .drain_committed_models(&aborting, "probes")
            .is_empty());
        assert_eq!(
            captured_values(buffer.drain_committed_models(&committing, "probes")),
            ["committed"]
        );
    }

    #[test]
    fn committing_views_drain_only_their_rows_in_persistence_order() {
        let buffer = SignalBuffer::default();
        let first_view = ViewId::from("firstView");
        let second_view = ViewId::from("secondView");

        capture(&buffer, &first_view, "probes", "first-1");
        capture(&buffer, &second_view, "probes", "second-1");
        capture(&buffer, &first_view, "probes", "first-2");
        capture(&buffer, &second_view, "probes", "second-2");

        assert_eq!(
            captured_values(buffer.drain_committed_models(&first_view, "probes")),
            ["first-1", "first-2"]
        );
        assert_eq!(
            captured_values(buffer.drain_committed_models(&second_view, "probes")),
            ["second-1", "second-2"]
        );
    }
}
