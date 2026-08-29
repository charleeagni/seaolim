//! Serializer-aware, SDL-identical replacement for Seaography's generated
//! create-batch mutation.
//!
//! Binding-free generated batches keep Seaography's upstream resolver. A
//! bound batch uses this builder so every row follows the hooked create
//! lifecycle and the complete batch reaches `validate_list` once.

use std::sync::Arc;

use sea_orm::{
    ActiveModelTrait, DatabaseConnection, EntityTrait, IntoActiveModel, TransactionTrait,
};
use seaography::{
    async_graphql::dynamic::{Field, FieldFuture, FieldValue, InputValue, TypeRef},
    guard_error, prepare_active_model, BuilderContext, DatabaseContext,
    EntityCreateBatchMutationBuilder, EntityInputBuilder, EntityObjectBuilder, GuardAction,
    OperationType, UserContext,
};

use crate::restricted_model_mutation::enforce_create_filter;
use crate::serializer::{
    capture_on_commit_row, deliver_on_commit, DefaultCallState, DefaultCreate, ViewId,
    ViewSerializers,
};
use crate::write_set_hooks::{run_write_set_rules, WriteSetRow};

pub(crate) struct HookedCreateBatchMutationBuilder {
    pub context: &'static BuilderContext,
}

impl HookedCreateBatchMutationBuilder {
    pub(crate) fn to_field<T, A>(&self, view: ViewId, serializers: Arc<ViewSerializers>) -> Field
    where
        T: EntityTrait,
        T::Model: Sync + IntoActiveModel<A>,
        A: ActiveModelTrait<Entity = T> + sea_orm::ActiveModelBehavior + Send + 'static,
    {
        let entity_input_builder = EntityInputBuilder {
            context: self.context,
        };
        let entity_object_builder = EntityObjectBuilder {
            context: self.context,
        };
        let object_name = entity_object_builder.type_name::<T>();
        let context = self.context;
        let hooks = &self.context.hooks;

        Field::new(
            EntityCreateBatchMutationBuilder { context }.type_name::<T>(),
            TypeRef::named_nn_list_nn(entity_object_builder.basic_type_name::<T>()),
            move |ctx| {
                let object_name = object_name.clone();
                let serializers = serializers.clone();
                let view = view.clone();
                FieldFuture::new(async move {
                    if let GuardAction::Block(reason) =
                        hooks.entity_guard(&ctx, &object_name, OperationType::Create)
                    {
                        return Err(guard_error(reason, "Entity guard triggered."));
                    }

                    let database = ctx
                        .data::<DatabaseConnection>()?
                        .restricted(ctx.data_opt::<UserContext>())?;
                    let transaction = database.begin().await?;
                    let entity_input_builder = EntityInputBuilder { context };
                    let entity_object_builder = EntityObjectBuilder { context };
                    let inputs = ctx
                        .args
                        .try_get(&context.entity_create_batch_mutation.data_field)?
                        .list()?;
                    let mut active_models = Vec::with_capacity(inputs.len());

                    for input in inputs.iter() {
                        let input_object = input.object()?;
                        for (column, _) in input_object.iter() {
                            if let GuardAction::Block(reason) =
                                hooks.field_guard(&ctx, &object_name, column, OperationType::Create)
                            {
                                return Err(guard_error(reason, "Field guard triggered."));
                            }
                        }
                        active_models.push(prepare_active_model::<T, A>(
                            &entity_input_builder,
                            &entity_object_builder,
                            &input_object,
                        )?);
                    }

                    let results = crate::signals::discard_captured_rows_on_error(
                        &view,
                        &ctx,
                        &object_name,
                        async {
                            let serializer = serializers.get::<A>();
                            for active_model in active_models.iter_mut() {
                                if let GuardAction::Block(reason) = hooks.before_active_model_save(
                                    &ctx,
                                    &object_name,
                                    OperationType::Create,
                                    active_model,
                                ) {
                                    return Err(guard_error(
                                        reason,
                                        "Blocked by before_active_model_save.",
                                    ));
                                }
                                if let Some(serializer) = serializer {
                                    if let Err(reason) = serializer.validate(active_model, None) {
                                        return Err(guard_error(
                                            Some(reason),
                                            "Rejected by the serializer's validate().",
                                        ));
                                    }
                                }
                            }

                            let mut write_set: Vec<_> = active_models
                                .iter_mut()
                                .map(|active_model| WriteSetRow::Create { active_model })
                                .collect();
                            if let GuardAction::Block(reason) = run_write_set_rules::<T, A>(
                                &serializers,
                                &view,
                                &ctx,
                                &object_name,
                                OperationType::Create,
                                &transaction,
                                &mut write_set,
                            )
                            .await
                            {
                                return Err(guard_error(
                                    reason,
                                    "Write-set rule blocked the create batch.",
                                ));
                            }
                            drop(write_set);

                            let mut results = Vec::with_capacity(active_models.len());
                            for active_model in active_models {
                                let (result, persisted) = match serializer {
                                    Some(serializer) => {
                                        let state = DefaultCallState::default();
                                        let result = serializer
                                            .create(
                                                active_model,
                                                DefaultCreate::new(&transaction, state.clone()),
                                            )
                                            .await?;
                                        state.guard_forgotten_default(&object_name, "create")?;
                                        (result, state.persisted())
                                    }
                                    None => (active_model.insert(&transaction).await?, true),
                                };
                                if persisted {
                                    enforce_create_filter::<T>(
                                        hooks,
                                        &ctx,
                                        &object_name,
                                        &transaction,
                                        &result,
                                    )
                                    .await?;
                                    capture_on_commit_row::<A>(
                                        &serializers,
                                        &view,
                                        &ctx,
                                        &object_name,
                                        &result,
                                    );
                                }
                                results.push(result);
                            }

                            transaction.commit().await?;
                            Ok(results)
                        },
                    )
                    .await?;

                    hooks
                        .entity_watch(&ctx, &object_name, OperationType::Create)
                        .await;
                    deliver_on_commit::<A>(
                        &serializers,
                        &view,
                        &ctx,
                        &object_name,
                        OperationType::Create,
                    )
                    .await;

                    Ok(Some(FieldValue::list(
                        results.into_iter().map(FieldValue::owned_any),
                    )))
                })
            },
        )
        .argument(InputValue::new(
            &context.entity_create_batch_mutation.data_field,
            TypeRef::named_nn_list_nn(entity_input_builder.insert_type_name::<T>()),
        ))
    }
}
