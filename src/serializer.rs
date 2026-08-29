//! View-scoped serializer objects, structured after Django REST Framework's
//! serializer.
//!
//! Slots: per-row `validate()`, the persistence owners `create()`/`update()`
//! with a callable default, list-level [`Serializer::validate_list`] over the
//! complete write set, and post-commit [`Serializer::on_commit`]. The hooked
//! builders and restricted mutations drive their writes through the
//! [`Serializer`] bound for that mutation view and model. A model without a
//! binding in the current view keeps the plain write path. Bindings never
//! change the SDL.
//!
//! # The callable default and the forgotten-default-call guardrail
//!
//! DRF's classic failure is an overridden `create()` that forgets
//! `super().create()`: the request succeeds and nothing is saved. Here the
//! `super()` call is an explicit consuming handle ([`DefaultCreate`] /
//! [`DefaultUpdate`], Rust cannot spell `super()`) that records whether it
//! ran. Code that must run before the save goes before `call()`; code that
//! must run after the save (but before commit) goes after it. If a slot
//! returns success without invoking the default and without one of the
//! named escape hatches ([`DefaultCreate::declare_persisted`] /
//! [`DefaultCreate::skip_persistence`] and their update twins), the builder
//! fails the mutation, rolls back the transaction, and the error names the
//! entity and slot. Silently writing nothing is never an outcome.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use sea_orm::{
    entity::prelude::async_trait, ActiveModelBehavior, ActiveModelTrait, DatabaseTransaction,
    EntityTrait, IntoActiveModel,
};
use seaography::{async_graphql, OperationType};

use crate::signals::SignalBuffer;

type ModelOf<A> = <<A as ActiveModelTrait>::Entity as EntityTrait>::Model;

/// One member of the write set handed to [`Serializer::validate_list`]: the
/// row about to be persisted (or deleted), typed for the serializer's
/// entity. Update and delete pair the mutable row with the fetched old row.
pub enum WriteSetEntry<'a, A>
where
    A: ActiveModelTrait,
{
    Create {
        row: &'a mut A,
    },
    Update {
        old_row: &'a ModelOf<A>,
        row: &'a mut A,
    },
    Delete {
        old_row: &'a ModelOf<A>,
        row: &'a mut A,
    },
}

impl<A> WriteSetEntry<'_, A>
where
    A: ActiveModelTrait,
{
    /// The mutable row the mutation will persist (for delete: the fetched
    /// row the builder is about to delete).
    pub fn row_mut(&mut self) -> &mut A {
        match self {
            Self::Create { row } | Self::Update { row, .. } | Self::Delete { row, .. } => row,
        }
    }

    /// The fetched row for update and delete members; `None` on create.
    pub fn old_row(&self) -> Option<&ModelOf<A>> {
        match self {
            Self::Create { .. } => None,
            Self::Update { old_row, .. } | Self::Delete { old_row, .. } => Some(old_row),
        }
    }
}

/// One view's data contract for a model, shaped like a DRF serializer. Bind
/// it to a mutation view with [`ViewSerializers::serializer`]. `A` is the
/// model's SeaORM `ActiveModel`.
///
/// Slot names are DRF's verbatim (`validate`, `create`, `update`); the one
/// Rust-forced deviation is that the default persistence arrives as an
/// explicit callable handle instead of `super()`.
#[async_trait::async_trait]
pub trait Serializer<A>: Send + Sync
where
    A: ActiveModelTrait + ActiveModelBehavior + Send + 'static,
    ModelOf<A>: IntoActiveModel<A> + Sync,
{
    /// Object-level validation, once per proposed row, for create and
    /// update alike. May normalize `row` or reject it; it runs inside the
    /// mutation's open transaction but gets no database handle and must
    /// not write. `old_row` carries the fetched row on update, `None` on
    /// create. A rejection aborts the mutation and rolls back the
    /// transaction. The default accepts every row.
    fn validate(&self, row: &mut A, old_row: Option<&ModelOf<A>>) -> Result<(), String> {
        let _ = (row, old_row);
        Ok(())
    }

    /// Owns persistence of one created row. The default implementation is
    /// exactly `default_create.call(row)`; an override wraps that call the
    /// way a DRF override wraps `super().create(...)`. Everything the
    /// override does runs inside the mutation's open transaction,
    /// pre-commit.
    async fn create(
        &self,
        row: A,
        default_create: DefaultCreate<'_, A>,
    ) -> async_graphql::Result<ModelOf<A>> {
        default_create.call(row).await
    }

    /// Owns persistence of one updated row. `old_row` is the row as
    /// fetched; `row` is the validated `ActiveModel` about to be saved.
    /// Same wrapping contract as [`Serializer::create`].
    async fn update(
        &self,
        old_row: &ModelOf<A>,
        row: A,
        default_update: DefaultUpdate<'_, A>,
    ) -> async_graphql::Result<ModelOf<A>> {
        let _ = old_row;
        default_update.call(row).await
    }

    /// Cross-row validation over the complete write set, DRF
    /// `ListSerializer` semantics: author the child serializer once and
    /// seaolim provides the list wrapper. In DRF this slot is the list
    /// wrapper's `validate`; Rust forbids a second method named `validate`
    /// on one trait, so the slot is `validate_list`.
    ///
    /// Runs once per mutation, inside the open transaction, after every row
    /// has passed per-row [`Serializer::validate`] and before any row is
    /// persisted. The write set carries create rows, and update and delete
    /// rows paired with their fetched old models. The slot may amend rows or
    /// reject the whole set; it must not persist anything itself — reads go
    /// through `transaction`, which observes the same snapshot the pending
    /// writes will commit into. A rejection aborts the mutation and rolls
    /// back the transaction with no row persisted. The default accepts every
    /// write set.
    async fn validate_list(
        &self,
        transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, A>],
    ) -> Result<(), String> {
        let _ = (transaction, write_set);
        Ok(())
    }

    /// Post-commit observation, once per affected row, carrying the row as
    /// persisted (post-amendment; for delete, the row that died). Runs after
    /// the mutation's transaction has committed. Observation only: it cannot
    /// veto or roll back the write, and its unit return means an overriding
    /// slot cannot surface an error as a mutation failure (the Rust shape of
    /// "errors are not surfaced"). Delivery rides the crate's signal-buffer
    /// machinery, so callers must attach a fresh [`SignalBuffer`] to each
    /// request for this slot to fire.
    ///
    /// The name is `on_commit`, never `post_save`: Django's `post_save`
    /// fires pre-commit, and this slot has `transaction.on_commit`
    /// semantics — it never fires for an aborted mutation.
    async fn on_commit(&self, action: OperationType, row: &ModelOf<A>) {
        let _ = (action, row);
    }
}

const NOT_INVOKED: u8 = 0;
const INVOKED: u8 = 1;
const DECLARED_PERSISTED: u8 = 2;
const SKIPPED: u8 = 3;

/// Shared record of what a persistence slot did with its callable default.
/// The builder keeps a clone and checks it after the slot returns.
#[derive(Clone, Default)]
pub(crate) struct DefaultCallState(Arc<AtomicU8>);

impl DefaultCallState {
    fn record(&self, disposition: u8) {
        self.0.store(disposition, Ordering::SeqCst);
    }

    /// The guardrail: a slot that returned success while the default was
    /// never invoked and no escape hatch was declared fails the mutation.
    pub(crate) fn guard_forgotten_default(
        &self,
        entity: &str,
        slot: &str,
    ) -> async_graphql::Result<()> {
        if self.0.load(Ordering::SeqCst) == NOT_INVOKED {
            return Err(async_graphql::Error::new(format!(
                "serializer for `{entity}`: {slot}() returned success without calling \
                 default_{slot}(), declare_persisted(), or skip_persistence(); nothing \
                 was persisted, so the mutation fails instead of reporting success"
            )));
        }
        Ok(())
    }

    /// Whether the slot left a row in the database (default ran, or the
    /// override declared its own persistence).
    pub(crate) fn persisted(&self) -> bool {
        matches!(self.0.load(Ordering::SeqCst), INVOKED | DECLARED_PERSISTED)
    }
}

/// The callable default handed to [`Serializer::create`]: seaolim's
/// standard insert for the row, on the mutation's open transaction. It is
/// consumed by whichever of its methods runs, so a slot resolves it exactly
/// once.
pub struct DefaultCreate<'t, A> {
    inner: DefaultSave<'t, A>,
}

/// The callable default handed to [`Serializer::update`]: seaolim's
/// standard update for the row, on the mutation's open transaction. Same
/// consuming contract as [`DefaultCreate`].
pub struct DefaultUpdate<'t, A> {
    inner: DefaultSave<'t, A>,
}

struct DefaultSave<'t, A> {
    transaction: &'t DatabaseTransaction,
    state: DefaultCallState,
    _row: std::marker::PhantomData<fn(A)>,
}

impl<'t, A> DefaultSave<'t, A> {
    fn new(transaction: &'t DatabaseTransaction, state: DefaultCallState) -> Self {
        Self {
            transaction,
            state,
            _row: std::marker::PhantomData,
        }
    }
}

macro_rules! default_handle {
    ($handle:ident, $save:ident, $doc:literal) => {
        impl<'t, A> $handle<'t, A>
        where
            A: ActiveModelTrait + ActiveModelBehavior + Send + 'static,
            ModelOf<A>: IntoActiveModel<A>,
        {
            pub(crate) fn new(
                transaction: &'t DatabaseTransaction,
                state: DefaultCallState,
            ) -> Self {
                Self {
                    inner: DefaultSave::new(transaction, state),
                }
            }

            #[doc = $doc]
            pub async fn call(self, row: A) -> async_graphql::Result<ModelOf<A>> {
                self.inner.state.record(INVOKED);
                Ok(row.$save(self.inner.transaction).await?)
            }

            /// Escape hatch: the override persisted the row itself (through
            /// the same open transaction) and takes responsibility for it.
            pub fn declare_persisted(self) {
                self.inner.state.record(DECLARED_PERSISTED);
            }

            /// Escape hatch: the override deliberately persists nothing.
            /// The mutation still succeeds and reports the model the slot
            /// returns, but no row is written.
            pub fn skip_persistence(self) {
                self.inner.state.record(SKIPPED);
            }
        }
    };
}

default_handle!(
    DefaultCreate,
    insert,
    "Perform the standard insert and return the row as saved."
);
default_handle!(
    DefaultUpdate,
    update,
    "Perform the standard update and return the row as saved."
);

/// Identity of one registered mutation view. The value is the GraphQL field
/// name and is created only by crate registrars.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ViewId(Arc<str>);

impl From<&str> for ViewId {
    fn from(value: &str) -> Self {
        Self(Arc::from(value))
    }
}

impl From<String> for ViewId {
    fn from(value: String) -> Self {
        Self(Arc::from(value))
    }
}

/// Serializer bindings for one registered mutation view. Pass a separate
/// table to each registrar. Bindings do not affect the generated SDL.
#[derive(Default)]
pub struct ViewSerializers {
    by_active_model: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl ViewSerializers {
    /// Bind `serializer` to the model whose `ActiveModel` is `A` for the
    /// view that receives this table. A later binding for the same model in
    /// this table replaces the earlier binding.
    pub fn serializer<A, S>(mut self, serializer: S) -> Self
    where
        A: ActiveModelTrait + ActiveModelBehavior + Send + 'static,
        ModelOf<A>: IntoActiveModel<A> + Sync,
        S: Serializer<A> + 'static,
    {
        self.by_active_model.insert(
            TypeId::of::<A>(),
            Box::new(Box::new(serializer) as Box<dyn Serializer<A>>),
        );
        self
    }

    pub(crate) fn get<A>(&self) -> Option<&dyn Serializer<A>>
    where
        A: ActiveModelTrait + ActiveModelBehavior + Send + 'static,
        ModelOf<A>: IntoActiveModel<A> + Sync,
    {
        self.by_active_model
            .get(&TypeId::of::<A>())?
            .downcast_ref::<Box<dyn Serializer<A>>>()
            .map(AsRef::as_ref)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.by_active_model.is_empty()
    }
}

/// Capture one persisted row for [`Serializer::on_commit`] delivery. Runs
/// pre-commit, inside the builders' fallible span, so the signal-buffer
/// discard hygiene drops the row on every abort path and an aborted
/// mutation never reaches `on_commit`. No-op without a serializer binding
/// for the model or a per-request [`SignalBuffer`].
pub(crate) fn capture_on_commit_row<A>(
    bindings: &ViewSerializers,
    view: &ViewId,
    ctx: &seaography::async_graphql::dynamic::ResolverContext<'_>,
    entity: &str,
    row: &ModelOf<A>,
) where
    A: ActiveModelTrait + ActiveModelBehavior + Send + 'static,
    ModelOf<A>: IntoActiveModel<A> + Send + Sync,
{
    if bindings.get::<A>().is_none() {
        return;
    }
    if let Ok(buffer) = ctx.data::<SignalBuffer>() {
        buffer.capture_committed_model(view, entity, Arc::new(row.clone()));
    }
}

/// Drain the entity's captured rows after commit and call the serializer's
/// [`Serializer::on_commit`] once per row, in persistence order.
pub(crate) async fn deliver_on_commit<A>(
    bindings: &ViewSerializers,
    view: &ViewId,
    ctx: &seaography::async_graphql::dynamic::ResolverContext<'_>,
    entity: &str,
    action: OperationType,
) where
    A: ActiveModelTrait + ActiveModelBehavior + Send + 'static,
    ModelOf<A>: IntoActiveModel<A> + Sync,
{
    let Some(serializer) = bindings.get::<A>() else {
        return;
    };
    let Ok(buffer) = ctx.data::<SignalBuffer>() else {
        return;
    };
    for row in buffer.drain_committed_models(view, entity) {
        if let Some(row) = row.downcast_ref::<ModelOf<A>>() {
            serializer.on_commit(action, row).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::Set;

    use super::*;

    mod widgets {
        use sea_orm::entity::prelude::*;

        #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
        #[sea_orm(table_name = "serializer_registry_widgets")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i32,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    struct SetId(i32);

    impl Serializer<widgets::ActiveModel> for SetId {
        fn validate(
            &self,
            row: &mut widgets::ActiveModel,
            _old_row: Option<&widgets::Model>,
        ) -> Result<(), String> {
            row.id = Set(self.0);
            Ok(())
        }
    }

    #[test]
    fn view_id_is_the_opaque_field_name() {
        assert_eq!(
            ViewId::from("updateWidget"),
            ViewId::from(String::from("updateWidget"))
        );
    }

    #[test]
    fn later_model_binding_replaces_the_earlier_one() {
        let bindings = ViewSerializers::default();
        assert!(bindings.is_empty());

        let bindings = bindings
            .serializer::<widgets::ActiveModel, _>(SetId(1))
            .serializer::<widgets::ActiveModel, _>(SetId(2));
        assert!(!bindings.is_empty());

        let mut row = <widgets::ActiveModel as Default>::default();
        bindings
            .get::<widgets::ActiveModel>()
            .expect("widget serializer is bound")
            .validate(&mut row, None)
            .expect("serializer accepts the row");
        assert_eq!(row.id, Set(2));
    }
}
