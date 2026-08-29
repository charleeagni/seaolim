//! Custom command actions (CDN-3): register a GraphQL mutation whose
//! orchestration is one application-authored async function — Seaolim's
//! view, in DRF's exact sense. The function receives an
//! [`ActionContext`](crate::ActionContext) and never a SeaORM connection or
//! transaction; every write it makes goes through the serializer this action
//! bound for the model as an independently committed stage (ADR 0002).
//!
//! Registration builds a dynamic mutation field with the declared arguments
//! and the entity's existing output object — entity-direct, non-null by
//! default, no payload/`userErrors` wrapper. Before the entity guard runs,
//! [`CurrentAction`] starts carrying the action's field name, so guards and
//! serializer slots can branch on which action drives the write.

use std::sync::Arc;

use sea_orm::{entity::prelude::async_trait, EntityTrait};
use seaography::{
    async_graphql::{
        self,
        dynamic::{Field, FieldFuture, FieldValue, InputValue, TypeRef},
    },
    guard_error, Builder, EntityObjectBuilder, GuardAction, OperationType,
};

use crate::action_context::ActionContext;
use crate::serializer::{ViewId, ViewSerializers};

tokio::task_local! {
    static CURRENT_ACTION: Arc<str>;
}

/// The executing action's GraphQL field name — DRF-verbatim `self.action`.
///
/// Rust-forced deviation per ADR 0003: async-graphql request data is
/// immutable once execution starts, so the value cannot literally be
/// inserted into the request's data map at resolve time. It rides a
/// task-local scoped around the whole action resolution instead, which also
/// lets serializer slots (which receive no resolver context) read it. The
/// scope opens before the action's entity guard runs, so entity guards,
/// field guards, and every serializer slot observe it.
pub struct CurrentAction;

impl CurrentAction {
    /// The name of the action currently resolving, or `None` when the
    /// executing mutation is not an action (e.g. a generated create).
    pub fn get() -> Option<String> {
        CURRENT_ACTION.try_with(|name| name.to_string()).ok()
    }

    pub(crate) async fn scope<F>(name: Arc<str>, future: F) -> F::Output
    where
        F: std::future::Future,
    {
        CURRENT_ACTION.scope(name, future).await
    }
}

/// Schema declaration for one action: GraphQL field name, arguments, entity
/// return nullability, and the [`OperationType`] guards see for
/// action-owned writes.
pub struct ActionField {
    pub name: String,
    pub action: OperationType,
    pub nullable: bool,
    pub arguments: Vec<InputValue>,
    pub hook_owns_authorization: bool,
}

impl ActionField {
    pub fn new(name: impl Into<String>, action: OperationType) -> Self {
        Self {
            name: name.into(),
            action,
            nullable: false,
            arguments: Vec::new(),
            hook_owns_authorization: false,
        }
    }

    /// Declare one GraphQL argument (see [`crate::arguments`]).
    pub fn argument(mut self, argument: InputValue) -> Self {
        self.arguments.push(argument);
        self
    }

    /// Allow the action to succeed without a result. The default return is
    /// the non-null entity object.
    pub fn nullable(mut self) -> Self {
        self.nullable = true;
        self
    }

    /// Skip the pre-invoke entity guard when the action performs its own
    /// concrete authorization — the same narrowly defined meaning as
    /// [`crate::RestrictedMutationField::hook_owns_authorization`]. Guards
    /// still run inside every `save()` stage.
    pub fn hook_owns_authorization(mut self) -> Self {
        self.hook_owns_authorization = true;
        self
    }
}

/// One custom command action bound to entity `T` — the DRF `ViewSet` custom
/// action. Rust-forced deviation per ADR 0003: CDN-3 sketches a plain async
/// closure, but a closure returning a future that borrows its
/// [`ActionContext`] argument defeats Rust's higher-ranked inference, so
/// the view is a trait implementation (the crate's `RestrictedModelMutation`
/// precedent).
#[async_trait::async_trait]
pub trait Action<T>: Send + Sync
where
    T: EntityTrait,
{
    /// Orchestrate the command: parse arguments, load scoped objects with
    /// `get_object`, obtain serializers, `save()` stages, call external
    /// systems between stages. Return the final model to serialize (`None`
    /// only for a [`ActionField::nullable`] action).
    async fn execute(
        &self,
        ctx: &mut ActionContext<'_, '_>,
    ) -> async_graphql::Result<Option<T::Model>>;
}

/// Register one action as a dynamic mutation field returning entity `T`
/// through Seaography's existing output object machinery.
///
/// Unless [`ActionField::hook_owns_authorization`] was chosen, the entity
/// guard for `field.action` runs before the action function is invoked —
/// with [`CurrentAction`] already readable.
pub fn register_action<T, H>(
    builder: &mut Builder,
    field: ActionField,
    action: H,
    serializers: ViewSerializers,
) where
    T: EntityTrait,
    T::Model: Sync,
    H: Action<T> + 'static,
{
    let context = builder.context;
    let entity_object_builder = EntityObjectBuilder { context };
    crate::generated_mutations::push_output_once(
        builder,
        entity_object_builder.to_basic_object::<T>(),
    );
    let object_name = entity_object_builder.type_name::<T>();
    let basic_type_name = entity_object_builder.basic_type_name::<T>();
    let output_type = if field.nullable {
        TypeRef::named(basic_type_name)
    } else {
        TypeRef::named_nn(basic_type_name)
    };

    let operation = field.action;
    let hook_owns_authorization = field.hook_owns_authorization;
    let action = Arc::new(action);
    let view = ViewId::from(field.name.as_str());
    let serializers = Arc::new(serializers);
    let action_name: Arc<str> = Arc::from(field.name.as_str());
    let hooks = &context.hooks;

    let mut graphql_field = Field::new(field.name.clone(), output_type, move |ctx| {
        let object_name = object_name.clone();
        let action = action.clone();
        let view = view.clone();
        let serializers = serializers.clone();
        let action_name = action_name.clone();
        FieldFuture::new(CurrentAction::scope(action_name, async move {
            if !hook_owns_authorization {
                if let GuardAction::Block(reason) =
                    hooks.entity_guard(&ctx, &object_name, operation)
                {
                    return Err(guard_error(reason, "Entity guard triggered."));
                }
            }
            let mut action_ctx = ActionContext::new(&ctx, context, view, serializers);
            let model = action.execute(&mut action_ctx).await?;
            Ok(model.map(FieldValue::owned_any))
        }))
    });
    for argument in field.arguments {
        graphql_field = graphql_field.argument(argument);
    }
    builder.mutations.push(graphql_field);
}
