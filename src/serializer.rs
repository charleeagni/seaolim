//! The per-entity serializer object (CDN-4): one object, in one file, that
//! owns an entity's data contract, structured verbatim after Django REST
//! Framework's serializer.
//!
//! Slots implemented here (CODING-1248): per-row `validate()` and the
//! persistence owners `create()`/`update()` with a callable default. The
//! hooked create-one and update builders drive their writes through the
//! entity's registered [`Serializer`]; entities without one keep the plain
//! write path. List-level validation and `on_commit()` land with
//! CODING-1249. Registration is schema data ([`Serializers`]), so a
//! registered serializer never changes the SDL.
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
use seaography::async_graphql;

type ModelOf<A> = <<A as ActiveModelTrait>::Entity as EntityTrait>::Model;

/// One entity's data contract, DRF serializer shaped. Implement it once per
/// entity, in the entity's own file, and register it with [`Serializers`].
/// `A` is the entity's SeaORM `ActiveModel`.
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

/// Registry mapping each entity to its one serializer. Build it once and
/// attach it to the schema with `.data(serializers)`; the hooked builders
/// look their entity up per mutation. Registering a serializer never
/// changes the SDL.
#[derive(Default)]
pub struct Serializers {
    by_active_model: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl Serializers {
    /// Register `serializer` as the one serializer for the entity whose
    /// `ActiveModel` is `A`. A later registration for the same entity
    /// replaces the earlier one: an entity has exactly one serializer,
    /// never a composition.
    pub fn register<A, S>(mut self, serializer: S) -> Self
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
}

/// Look up the entity's serializer from request data, if any is registered.
pub(crate) fn serializer_for<'a, A>(
    ctx: &'a seaography::async_graphql::dynamic::ResolverContext<'_>,
) -> Option<&'a dyn Serializer<A>>
where
    A: ActiveModelTrait + ActiveModelBehavior + Send + 'static,
    ModelOf<A>: IntoActiveModel<A> + Sync,
{
    ctx.data_opt::<Serializers>()?.get::<A>()
}
