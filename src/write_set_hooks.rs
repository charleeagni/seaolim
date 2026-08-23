//! Set-level write hooks for Seaography mutations.
//!
//! Seaography 2.0.0-rc.9 exposes only
//! `LifecycleHooksInterface::before_active_model_save`, which runs once per
//! row and cannot inspect sibling rows from the same mutation. This module
//! adds a seaolim-owned hook over the complete write set. Hook code runs
//! inside the builders' open transaction after every row save hook and
//! before any row is persisted.

use std::any::Any;

use sea_orm::{entity::prelude::async_trait, DatabaseTransaction};
use seaography::{async_graphql::dynamic::ResolverContext, GuardAction, OperationType};

/// One row in a mutation's write set.
///
/// Update and delete expose the fetched row beside the mutable ActiveModel.
/// Create has no old row. The ActiveModel in `Delete` describes the fetched
/// row that the builder is about to delete.
pub enum WriteSetRow<'a> {
    Create {
        active_model: &'a mut (dyn Any + Send),
    },
    Update {
        old_model: &'a (dyn Any + Send + Sync),
        active_model: &'a mut (dyn Any + Send),
    },
    Delete {
        old_model: &'a (dyn Any + Send + Sync),
        active_model: &'a mut (dyn Any + Send),
    },
}

impl WriteSetRow<'_> {
    /// Downcast the ActiveModel that the builder will persist or delete.
    pub fn active_model_mut<A: 'static>(&mut self) -> Option<&mut A> {
        match self {
            Self::Create { active_model }
            | Self::Update { active_model, .. }
            | Self::Delete { active_model, .. } => active_model.downcast_mut(),
        }
    }

    /// Downcast the fetched row for update or delete. Creates return `None`.
    pub fn old_model<M: 'static>(&self) -> Option<&M> {
        match self {
            Self::Create { .. } => None,
            Self::Update { old_model, .. } | Self::Delete { old_model, .. } => {
                old_model.downcast_ref()
            }
        }
    }
}

/// A rule that can inspect, amend, or block a complete mutation write set.
///
/// Upstream Seaography has no equivalent hook. Implementations may query
/// `transaction` to compare the proposed rows with current database state.
/// Returning `Block` aborts the mutation and rolls back the transaction.
#[async_trait::async_trait]
pub trait WriteSetHook: Send + Sync {
    async fn before_write_set(
        &self,
        ctx: &ResolverContext,
        entity: &str,
        action: OperationType,
        transaction: &DatabaseTransaction,
        rows: &mut [WriteSetRow<'_>],
    ) -> GuardAction;
}

/// Application-owned composition for [`WriteSetHook`] implementations.
///
/// Hooks run in registration order and see amendments made by earlier hooks.
/// Dispatch stops at the first `Block`. Attach one value to the schema with
/// `.data(ComposedWriteSetHooks::default().add(MyHook))`.
#[derive(Default)]
pub struct ComposedWriteSetHooks {
    hooks: Vec<Box<dyn WriteSetHook>>,
}

impl ComposedWriteSetHooks {
    #[allow(clippy::should_implement_trait)]
    pub fn add<T: WriteSetHook + 'static>(mut self, hook: T) -> Self {
        self.hooks.push(Box::new(hook));
        self
    }

    pub(crate) async fn run(
        &self,
        ctx: &ResolverContext<'_>,
        entity: &str,
        action: OperationType,
        transaction: &DatabaseTransaction,
        rows: &mut [WriteSetRow<'_>],
    ) -> GuardAction {
        for hook in &self.hooks {
            if let GuardAction::Block(reason) = hook
                .before_write_set(ctx, entity, action, transaction, rows)
                .await
            {
                return GuardAction::Block(reason);
            }
        }
        GuardAction::Allow
    }
}

pub(crate) async fn run_write_set_hooks(
    ctx: &ResolverContext<'_>,
    entity: &str,
    action: OperationType,
    transaction: &DatabaseTransaction,
    rows: &mut [WriteSetRow<'_>],
) -> GuardAction {
    let Some(hooks) = ctx.data_opt::<ComposedWriteSetHooks>() else {
        return GuardAction::Allow;
    };
    hooks.run(ctx, entity, action, transaction, rows).await
}
