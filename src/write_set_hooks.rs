//! Set-level write hooks for Seaography mutations.
//!
//! Seaography 2.0.0-rc.9 exposes only
//! `LifecycleHooksInterface::before_active_model_save`, which runs once per
//! row and cannot inspect sibling rows from the same mutation. This module
//! adds a seaolim-owned hook over the complete write set. Hook code runs
//! inside the builders' open transaction after every row save hook and
//! before any row is persisted.
//!
//! Since CDN-4 this module is internal machinery: applications author
//! cross-row rules on the view's serializer for the entity
//! ([`crate::Serializer::validate_list`]), and the builders distribute that
//! slot through this write-set pass. `WriteSetHook` and
//! `ComposedWriteSetHooks` are no longer public API and cannot be attached
//! as request data from outside the crate.

use std::any::{Any, TypeId};

use sea_orm::{
    entity::prelude::async_trait, ActiveModelBehavior, ActiveModelTrait, DatabaseTransaction,
    EntityTrait, IntoActiveModel,
};
use seaography::{async_graphql::dynamic::ResolverContext, GuardAction, OperationType};

use crate::serializer::{ViewId, ViewSerializers, WriteSetEntry};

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

#[allow(dead_code)] // retained for internal write-set hook authors
impl WriteSetRow<'_> {
    /// Downcast the ActiveModel that the builder will persist or delete.
    pub fn active_model_mut<A: 'static>(&mut self) -> Option<&mut A> {
        match self {
            Self::Create { active_model }
            | Self::Update { active_model, .. }
            | Self::Delete { active_model, .. } => active_model.downcast_mut(),
        }
    }

    pub(crate) fn active_model(&self) -> &(dyn Any + Send) {
        match self {
            Self::Create { active_model }
            | Self::Update { active_model, .. }
            | Self::Delete { active_model, .. } => &**active_model,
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

    /// View this erased row as a typed [`WriteSetEntry`] for the entity's
    /// serializer. `None` when the row belongs to another entity.
    fn as_entry<A>(&mut self) -> Option<WriteSetEntry<'_, A>>
    where
        A: ActiveModelTrait + 'static,
        <<A as ActiveModelTrait>::Entity as EntityTrait>::Model: 'static,
    {
        match self {
            Self::Create { active_model } => Some(WriteSetEntry::Create {
                row: active_model.downcast_mut()?,
            }),
            Self::Update {
                old_model,
                active_model,
            } => Some(WriteSetEntry::Update {
                old_row: old_model.downcast_ref()?,
                row: active_model.downcast_mut()?,
            }),
            Self::Delete {
                old_model,
                active_model,
            } => Some(WriteSetEntry::Delete {
                old_row: old_model.downcast_ref()?,
                row: active_model.downcast_mut()?,
            }),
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
/// Register every rule for its SeaORM entity with [`Self::add_for`]. Rules run
/// in registration order for that entity and see amendments made by earlier
/// rules. Dispatch stops at the first `Block`.
#[derive(Default)]
pub struct ComposedWriteSetHooks {
    hooks: Vec<ScopedWriteSetHook>,
}

struct ScopedWriteSetHook {
    entity: TypeId,
    hook: Box<dyn WriteSetHook>,
}

impl ComposedWriteSetHooks {
    #[allow(dead_code)] // retained internal distribution target (CDN-4)
    pub fn add_for<T: EntityTrait + 'static>(mut self, hook: impl WriteSetHook + 'static) -> Self {
        self.hooks.push(ScopedWriteSetHook {
            entity: TypeId::of::<T>(),
            hook: Box::new(hook),
        });
        self
    }

    pub(crate) async fn run<T: EntityTrait + 'static>(
        &self,
        ctx: &ResolverContext<'_>,
        entity: &str,
        action: OperationType,
        transaction: &DatabaseTransaction,
        rows: &mut [WriteSetRow<'_>],
    ) -> GuardAction {
        for registration in self
            .hooks
            .iter()
            .filter(|registration| registration.entity == TypeId::of::<T>())
        {
            if let GuardAction::Block(reason) = registration
                .hook
                .before_write_set(ctx, entity, action, transaction, rows)
                .await
            {
                return GuardAction::Block(reason);
            }
        }
        GuardAction::Allow
    }
}

/// Run the set-level rules for one mutation: the internal composed
/// write-set hooks (when any are attached as request data by crate code),
/// then the view-bound serializer's list-level
/// [`crate::Serializer::validate_list`] — the public authoring surface that
/// compiles down to this machinery.
pub(crate) async fn run_write_set_rules<T, A>(
    bindings: &ViewSerializers,
    view: &ViewId,
    ctx: &ResolverContext<'_>,
    entity: &str,
    action: OperationType,
    transaction: &DatabaseTransaction,
    rows: &mut [WriteSetRow<'_>],
) -> GuardAction
where
    T: EntityTrait + 'static,
    <T as EntityTrait>::Model: Sync + IntoActiveModel<A>,
    A: ActiveModelTrait<Entity = T> + ActiveModelBehavior + Send + 'static,
{
    let result = match ctx.data_opt::<ComposedWriteSetHooks>() {
        Some(hooks) => hooks.run::<T>(ctx, entity, action, transaction, rows).await,
        None => GuardAction::Allow,
    };
    let result = match result {
        GuardAction::Allow => match bindings.get::<A>() {
            Some(serializer) => {
                let mut write_set: Vec<WriteSetEntry<'_, A>> =
                    rows.iter_mut().filter_map(WriteSetRow::as_entry).collect();
                match serializer.validate_list(transaction, &mut write_set).await {
                    Ok(()) => GuardAction::Allow,
                    Err(reason) => GuardAction::Block(Some(reason)),
                }
            }
            None => GuardAction::Allow,
        },
        blocked => blocked,
    };
    match result {
        GuardAction::Allow => {
            crate::signals::refresh_write_set_rows(view, ctx, entity, rows);
            GuardAction::Allow
        }
        GuardAction::Block(reason) => {
            crate::signals::discard_write_set_rows(view, ctx, entity);
            GuardAction::Block(reason)
        }
    }
}
