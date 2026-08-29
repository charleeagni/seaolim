//! The application-facing context an action function receives (CDN-3).
//!
//! [`ActionContext`] is opaque over the database: action code parses
//! arguments, loads scoped rows with [`ActionContext::get_object`], and
//! writes exclusively through [`BoundSerializer::save`], which runs the
//! serializer this action bound for the model through its full lifecycle
//! (CDN-4's fixed order) in its own
//! short library-owned transaction — one call, one stage, committed before
//! the call resolves (ADR 0002). No transaction ever spans application code
//! between saves, and there is no public path from action code to a
//! `DatabaseConnection` or `DatabaseTransaction`.

use std::any::{Any, TypeId};
use std::sync::Arc;

use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ActiveValue, ColumnTrait, Condition, DatabaseConnection,
    DatabaseTransaction, EntityTrait, IntoActiveModel, Iterable, ModelTrait, PrimaryKeyToColumn,
    QueryFilter, QueryTrait, TransactionTrait,
};
use seaography::{
    async_graphql::{self, dynamic::ResolverContext},
    guard_error, BuilderContext, DatabaseContext, EntityObjectBuilder, GuardAction, OperationType,
    UserContext,
};

use crate::mutation_error::mutation_error;
use crate::restricted_model_mutation::{enforce_create_filter, run_save_hook};
use crate::serializer::{
    capture_on_commit_row, deliver_on_commit, DefaultCallState, DefaultCreate, DefaultUpdate,
    ViewId, ViewSerializers,
};
use crate::write_set_hooks::{run_write_set_rules, WriteSetRow};

type ModelOf<A> = <<A as ActiveModelTrait>::Entity as EntityTrait>::Model;

/// The uniform not-found error for a row that is absent *or* outside the
/// caller's scope. One code path produces both cases, so the response can
/// never reveal which one occurred.
fn not_found(object_name: &str) -> async_graphql::Error {
    mutation_error(format!("{object_name} not found"))
}

/// Request-bound context handed to an [`crate::Action`]. Opaque: no public
/// access to the SeaORM connection or transaction.
pub struct ActionContext<'r, 'ctx> {
    resolver: &'r ResolverContext<'ctx>,
    context: &'static BuilderContext,
    view: ViewId,
    serializers: Arc<ViewSerializers>,
}

impl<'r, 'ctx> ActionContext<'r, 'ctx> {
    pub(crate) fn new(
        resolver: &'r ResolverContext<'ctx>,
        context: &'static BuilderContext,
        view: ViewId,
        serializers: Arc<ViewSerializers>,
    ) -> Self {
        Self {
            resolver,
            context,
            view,
            serializers,
        }
    }

    /// Typed `ID!` argument. v1 validation is the GraphQL schema type plus
    /// Rust type conversion; an absent or mistyped argument returns the
    /// normal argument error before any write.
    pub fn required_id(&self, name: &str) -> async_graphql::Result<String> {
        let value = self.resolver.args.try_get(name)?;
        if let Ok(id) = value.string() {
            return Ok(id.to_owned());
        }
        Ok(value.u64()?.to_string())
    }

    /// Typed `String!` argument, same v1 validation contract as
    /// [`Self::required_id`].
    pub fn required_string(&self, name: &str) -> async_graphql::Result<String> {
        Ok(self.resolver.args.try_get(name)?.string()?.to_owned())
    }

    /// Schema/request data, for application adapters such as a launcher.
    /// The database is deliberately unreachable through this hole: asking
    /// for a connection or transaction type is an error, keeping every
    /// action write inside [`BoundSerializer::save`].
    pub fn data<D: Any + Send + Sync>(&self) -> async_graphql::Result<&D> {
        if TypeId::of::<D>() == TypeId::of::<DatabaseConnection>()
            || TypeId::of::<D>() == TypeId::of::<DatabaseTransaction>()
        {
            return Err(mutation_error(
                "action code has no raw database access; read with get_object and \
                 write through get_serializer/get_serializer_for + save()",
            ));
        }
        self.resolver.data::<D>()
    }

    /// DRF `get_object`: read one row by primary key through
    /// `entity_guard(Read)` and `entity_filter(Read)`. Absent and
    /// out-of-scope rows return the same not-found error, so the response
    /// never reveals existence. v1 supports single-column primary keys.
    pub async fn get_object<T>(
        &self,
        id: impl Into<sea_orm::Value> + Send,
    ) -> async_graphql::Result<T::Model>
    where
        T: EntityTrait,
        T::Model: Sync,
    {
        let object_name = EntityObjectBuilder {
            context: self.context,
        }
        .type_name::<T>();
        let hooks = &self.context.hooks;
        if let GuardAction::Block(reason) =
            hooks.entity_guard(self.resolver, &object_name, OperationType::Read)
        {
            return Err(guard_error(reason, "Entity guard triggered."));
        }

        let mut primary_keys = <T::PrimaryKey as Iterable>::iter();
        let primary_key = primary_keys
            .next()
            .ok_or_else(|| mutation_error(format!("{object_name} has no primary key")))?
            .into_column();
        if primary_keys.next().is_some() {
            return Err(mutation_error(format!(
                "get_object supports single-column primary keys only; \
                 {object_name} has a composite key"
            )));
        }

        let filter = hooks.entity_filter(self.resolver, &object_name, OperationType::Read);
        let database = self
            .resolver
            .data::<DatabaseConnection>()?
            .restricted(self.resolver.data_opt::<UserContext>())?;
        T::find()
            .filter(primary_key.eq(id.into()))
            .apply_if(filter, |query, filter| query.filter(filter))
            .one(&database)
            .await?
            .ok_or_else(|| not_found(&object_name))
    }

    /// DRF `get_serializer(data=...)`: bind the serializer this action
    /// registered for the model to a proposed new row. If this action did
    /// not bind that model, [`BoundSerializer::save`] uses the plain write
    /// path without serializer slots. The proposed row's `Set` columns are
    /// the declared write; each one passes `field_guard(Create)`.
    pub fn get_serializer<A>(&mut self, proposed: A) -> BoundSerializer<'r, 'ctx, A>
    where
        A: ActiveModelTrait,
    {
        BoundSerializer {
            resolver: self.resolver,
            context: self.context,
            view: self.view.clone(),
            serializers: self.serializers.clone(),
            write: StageWrite::Create { row: proposed },
        }
    }

    /// DRF `get_serializer(instance, data=..., partial=True)`. Rust-forced
    /// deviation per ADR 0003: Rust has no overloading, so the
    /// instance-bound form gets its own name. `patch` is the entity's
    /// `ActiveModel`; exactly its `Set` columns are written (the Rust shape
    /// of DRF's partial data dict), each passing `field_guard(Update)`.
    /// [`BoundSerializer::save`] folds the patch into a freshly fetched row
    /// scoped by `entity_filter(Update)` and performs an update stage, so a
    /// patch cannot smuggle a write past guards or scope.
    pub fn get_serializer_for<A>(
        &mut self,
        instance: ModelOf<A>,
        patch: A,
    ) -> BoundSerializer<'r, 'ctx, A>
    where
        A: ActiveModelTrait,
    {
        BoundSerializer {
            resolver: self.resolver,
            context: self.context,
            view: self.view.clone(),
            serializers: self.serializers.clone(),
            write: StageWrite::Update { instance, patch },
        }
    }
}

enum StageWrite<A: ActiveModelTrait> {
    Create { row: A },
    Update { instance: ModelOf<A>, patch: A },
}

/// The action's serializer for the model bound to one proposed write. This
/// is DRF's bound serializer instance. One [`Self::save`] call is one stage.
pub struct BoundSerializer<'r, 'ctx, A: ActiveModelTrait> {
    resolver: &'r ResolverContext<'ctx>,
    context: &'static BuilderContext,
    view: ViewId,
    serializers: Arc<ViewSerializers>,
    write: StageWrite<A>,
}

impl<A> BoundSerializer<'_, '_, A>
where
    A: ActiveModelTrait + ActiveModelBehavior + Send + 'static,
    ModelOf<A>: Sync + IntoActiveModel<A>,
{
    /// DRF `serializer.save()`: dispatches to the serializer's `create()`
    /// or `update()` slot by whether an instance is bound. Runs the full
    /// lifecycle in CDN-4's fixed order — entity guard, field guards,
    /// entity filter, `validate()`, list-level validate, the persistence
    /// slot around its callable default (guardrail included), commit, then
    /// `on_commit()` — in a fresh short library-owned transaction that
    /// commits or rolls back before this call resolves. Stricter than DRF:
    /// every stage re-runs the whole lifecycle, so a second save is exactly
    /// as protected as the first.
    pub async fn save(self) -> async_graphql::Result<ModelOf<A>> {
        let Self {
            resolver,
            context,
            view,
            serializers,
            write,
        } = self;
        let entity_object_builder = EntityObjectBuilder { context };
        let object_name = entity_object_builder.type_name::<A::Entity>();
        let hooks = &context.hooks;
        let operation = match &write {
            StageWrite::Create { .. } => OperationType::Create,
            StageWrite::Update { .. } => OperationType::Update,
        };

        if let GuardAction::Block(reason) = hooks.entity_guard(resolver, &object_name, operation) {
            return Err(guard_error(reason, "Entity guard triggered."));
        }
        let declared = match &write {
            StageWrite::Create { row } => row,
            StageWrite::Update { patch, .. } => patch,
        };
        for column in <A::Entity as EntityTrait>::Column::iter() {
            if !matches!(declared.get(column), ActiveValue::Set(_)) {
                continue;
            }
            let field_name = entity_object_builder.column_name::<A::Entity>(&column);
            if let GuardAction::Block(reason) =
                hooks.field_guard(resolver, &object_name, &field_name, operation)
            {
                return Err(guard_error(reason, "Field guard triggered."));
            }
        }

        let database = resolver
            .data::<DatabaseConnection>()?
            .restricted(resolver.data_opt::<UserContext>())?;
        let transaction = database.begin().await?;

        // The save hook captures signal rows; every abort from here to
        // commit must discard them (`crate::signals`).
        let result =
            crate::signals::discard_captured_rows_on_error(&view, resolver, &object_name, async {
                let serializer = serializers.get::<A>();
                let (old_model, mut row) = match write {
                    StageWrite::Create { row } => (None, row),
                    StageWrite::Update { instance, patch } => {
                        // Fold the patch into a scoped, freshly fetched row; the
                        // passed instance contributes only its identity.
                        let filter =
                            hooks.entity_filter(resolver, &object_name, OperationType::Update);
                        let mut primary_key = Condition::all();
                        for key in <<A::Entity as EntityTrait>::PrimaryKey as Iterable>::iter() {
                            let column = key.into_column();
                            primary_key = primary_key.add(column.eq(instance.get(column)));
                        }
                        let old_model = <A::Entity as EntityTrait>::find()
                            .filter(primary_key)
                            .apply_if(filter, |query, filter| query.filter(filter))
                            .one(&transaction)
                            .await?
                            .ok_or_else(|| not_found(&object_name))?;
                        let mut row: A = old_model.clone().into_active_model();
                        for column in <A::Entity as EntityTrait>::Column::iter() {
                            if let ActiveValue::Set(value) = patch.get(column) {
                                row.set(column, value);
                            }
                        }
                        (Some(old_model), row)
                    }
                };

                run_save_hook(hooks, resolver, &object_name, operation, &mut row)?;
                if let Some(serializer) = serializer {
                    if let Err(reason) = serializer.validate(&mut row, old_model.as_ref()) {
                        return Err(guard_error(
                            Some(reason),
                            "Rejected by the serializer's validate().",
                        ));
                    }
                }

                let mut write_set = [match &old_model {
                    None => WriteSetRow::Create {
                        active_model: &mut row,
                    },
                    Some(old_model) => WriteSetRow::Update {
                        old_model,
                        active_model: &mut row,
                    },
                }];
                if let GuardAction::Block(reason) = run_write_set_rules::<A::Entity, A>(
                    &serializers,
                    &view,
                    resolver,
                    &object_name,
                    operation,
                    &transaction,
                    &mut write_set,
                )
                .await
                {
                    return Err(guard_error(reason, "Write-set rule blocked the stage."));
                }

                // Persistence belongs to the serializer's create()/update()
                // slot. Models this action has not bound keep the plain write.
                // The guardrail rejects an override that resolved neither the
                // default nor an escape hatch (`crate::serializer`).
                let (result, persisted) = match (&old_model, serializer) {
                    (None, Some(serializer)) => {
                        let state = DefaultCallState::default();
                        let result = serializer
                            .create(row, DefaultCreate::new(&transaction, state.clone()))
                            .await?;
                        state.guard_forgotten_default(&object_name, "create")?;
                        (result, state.persisted())
                    }
                    (None, None) => (row.insert(&transaction).await?, true),
                    (Some(old_model), Some(serializer)) => {
                        let state = DefaultCallState::default();
                        let result = serializer
                            .update(
                                old_model,
                                row,
                                DefaultUpdate::new(&transaction, state.clone()),
                            )
                            .await?;
                        state.guard_forgotten_default(&object_name, "update")?;
                        (result, state.persisted())
                    }
                    (Some(_), None) => (row.update(&transaction).await?, true),
                };

                if persisted && old_model.is_none() {
                    enforce_create_filter::<A::Entity>(
                        hooks,
                        resolver,
                        &object_name,
                        &transaction,
                        &result,
                    )
                    .await?;
                }
                if persisted {
                    capture_on_commit_row::<A>(
                        &serializers,
                        &view,
                        resolver,
                        &object_name,
                        &result,
                    );
                }
                transaction.commit().await?;
                Ok(result)
            })
            .await?;

        hooks.entity_watch(resolver, &object_name, operation).await;
        deliver_on_commit::<A>(&serializers, &view, resolver, &object_name, operation).await;
        Ok(result)
    }
}
