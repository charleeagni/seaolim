//! The crate-internal composer for Seaography lifecycle hooks.
//!
//! Seaography's `MultiLifecycleHooks` (2.0.0-rc.9, unchanged on upstream
//! `main` as of 2026-08-23) forwards only four of the five
//! `LifecycleHooksInterface` methods. `before_active_model_save` falls
//! through to the trait default, which allows the write untouched, so
//! composing hook sets there silently disables every child's save-time
//! mutation and validation. The unit tests below reproduce this.
//!
//! This composer forwards every method and deliberately has no default
//! fallthroughs: when upstream adds a hook method, adopting it here must be
//! an explicit decision, not a silent no-op.
//!
//! Since CDN-4 this module is internal machinery: applications declare data
//! rules on the entity's [`crate::Serializer`] only, and this composer is
//! retained as the internal distribution target those declarations compile
//! down to (hence the dead-code allowance until an internal driver lands).

#![allow(dead_code)]

use std::any::Any;

use sea_orm::{entity::prelude::async_trait, Condition};
use seaography::{
    async_graphql::dynamic::ResolverContext, GuardAction, LifecycleHooksInterface, OperationType,
};

/// Hook sets run in registration order. Guards short-circuit on the first
/// `Block`; `before_active_model_save` hands each hook the model as mutated
/// by the hooks before it; filters are AND-combined.
#[derive(Default)]
pub struct ComposedHooks {
    hooks: Vec<Box<dyn LifecycleHooksInterface>>,
}

impl ComposedHooks {
    #[allow(clippy::should_implement_trait)]
    pub fn add<T: LifecycleHooksInterface + 'static>(mut self, hook: T) -> Self {
        self.hooks.push(Box::new(hook));
        self
    }
}

#[async_trait::async_trait]
impl LifecycleHooksInterface for ComposedHooks {
    fn entity_guard(
        &self,
        ctx: &ResolverContext,
        entity: &str,
        action: OperationType,
    ) -> GuardAction {
        for hook in &self.hooks {
            if let GuardAction::Block(reason) = hook.entity_guard(ctx, entity, action) {
                return GuardAction::Block(reason);
            }
        }
        GuardAction::Allow
    }

    async fn entity_watch(&self, ctx: &ResolverContext, entity: &str, action: OperationType) {
        for hook in &self.hooks {
            hook.entity_watch(ctx, entity, action).await;
        }
    }

    fn field_guard(
        &self,
        ctx: &ResolverContext,
        entity: &str,
        field: &str,
        action: OperationType,
    ) -> GuardAction {
        for hook in &self.hooks {
            if let GuardAction::Block(reason) = hook.field_guard(ctx, entity, field, action) {
                return GuardAction::Block(reason);
            }
        }
        GuardAction::Allow
    }

    fn entity_filter(
        &self,
        ctx: &ResolverContext,
        entity: &str,
        action: OperationType,
    ) -> Option<Condition> {
        let mut combined = Condition::all();
        for hook in &self.hooks {
            if let Some(condition) = hook.entity_filter(ctx, entity, action) {
                if !condition.is_empty() {
                    combined = combined.add(condition);
                }
            }
        }
        if combined.is_empty() {
            None
        } else {
            Some(combined)
        }
    }

    fn before_active_model_save(
        &self,
        ctx: &ResolverContext,
        entity: &str,
        action: OperationType,
        active_model: &mut dyn Any,
    ) -> GuardAction {
        for hook in &self.hooks {
            if let GuardAction::Block(reason) =
                hook.before_active_model_save(ctx, entity, action, active_model)
            {
                return GuardAction::Block(reason);
            }
        }
        GuardAction::Allow
    }
}

/// Reproduces the Seaography 2.0.0-rc.9 composition bug and proves
/// [`ComposedHooks`] immune to it. A unit test because the composer is no
/// longer public API (CDN-4); the pin outlives the visibility change.
#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::sync::LazyLock;

    use sea_orm::{ConnectionTrait, Database, Schema, Set};
    use seaography::{
        async_graphql::dynamic::ResolverContext, Builder, BuilderContext, GuardAction,
        LifecycleHooks, LifecycleHooksInterface, MultiLifecycleHooks, OperationType,
    };

    use super::ComposedHooks;

    mod probes {
        use sea_orm::entity::prelude::*;

        #[sea_orm::model]
        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
        #[sea_orm(table_name = "probes")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i64,
            pub value: String,
            pub stamp: Option<String>,
        }

        impl ActiveModelBehavior for ActiveModel {}
    }

    /// Stamps every probe row at save time. If composition forwards the
    /// save hook, inserted rows carry `stamp = "stamped"`.
    struct StampHook;

    impl LifecycleHooksInterface for StampHook {
        fn before_active_model_save(
            &self,
            _ctx: &ResolverContext,
            _entity: &str,
            _action: OperationType,
            active_model: &mut dyn Any,
        ) -> GuardAction {
            if let Some(model) = active_model.downcast_mut::<probes::ActiveModel>() {
                model.stamp = Set(Some("stamped".to_owned()));
            }
            GuardAction::Allow
        }
    }

    /// Blocks every create at the entity guard, to show guard forwarding
    /// still short-circuits when hooks are composed.
    struct DenyCreateHook;

    impl LifecycleHooksInterface for DenyCreateHook {
        fn entity_guard(
            &self,
            _ctx: &ResolverContext,
            _entity: &str,
            action: OperationType,
        ) -> GuardAction {
            if action == OperationType::Create {
                GuardAction::Block(Some("creates denied".to_owned()))
            } else {
                GuardAction::Allow
            }
        }
    }

    // BuilderContext is #[non_exhaustive], so assignment after default() is
    // the only construction path.
    #[allow(clippy::field_reassign_with_default)]
    fn context_with(hooks: LifecycleHooks) -> BuilderContext {
        let mut context = BuilderContext::default();
        context.hooks = hooks;
        context
    }

    static UPSTREAM_MULTI: LazyLock<BuilderContext> = LazyLock::new(|| {
        context_with(LifecycleHooks::new(
            MultiLifecycleHooks::default().add(StampHook),
        ))
    });

    static COMPOSED: LazyLock<BuilderContext> = LazyLock::new(|| {
        context_with(LifecycleHooks::new(ComposedHooks::default().add(StampHook)))
    });

    static COMPOSED_WITH_DENY: LazyLock<BuilderContext> = LazyLock::new(|| {
        context_with(LifecycleHooks::new(
            ComposedHooks::default().add(StampHook).add(DenyCreateHook),
        ))
    });

    async fn probes_schema(
        context: &'static BuilderContext,
    ) -> seaography::async_graphql::dynamic::Schema {
        let database = Database::connect("sqlite::memory:")
            .await
            .expect("open in-memory test database");
        let create =
            Schema::new(database.get_database_backend()).create_table_from_entity(probes::Entity);
        database
            .execute(&create)
            .await
            .expect("create probes table");
        let mut builder = Builder::new(context, database.clone());
        seaography::register_entity!(builder, probes);
        builder
            .schema_builder()
            .data(database)
            .finish()
            .expect("build probes schema")
    }

    const CREATE_ONE: &str =
        r#"mutation { probesCreateOne(data: { value: "x" }) { value stamp } }"#;

    async fn create_one_stamp(context: &'static BuilderContext) -> serde_json::Value {
        let response = probes_schema(context).await.execute(CREATE_ONE).await;
        assert!(
            response.errors.is_empty(),
            "create failed: {:?}",
            response.errors
        );
        serde_json::to_value(response.data).expect("serialize response")["probesCreateOne"]["stamp"]
            .clone()
    }

    /// Documents the upstream bug. When a dependency bump makes this test
    /// fail, the bug is fixed: prefer upstream composition again and retire
    /// this pin.
    #[tokio::test]
    async fn upstream_multi_hooks_silently_drop_the_save_hook() {
        assert_eq!(
            create_one_stamp(&UPSTREAM_MULTI).await,
            serde_json::Value::Null
        );
    }

    #[tokio::test]
    async fn composed_hooks_forward_the_save_hook() {
        assert_eq!(create_one_stamp(&COMPOSED).await, "stamped");
    }

    #[tokio::test]
    async fn composed_hooks_still_short_circuit_guards() {
        let response = probes_schema(&COMPOSED_WITH_DENY)
            .await
            .execute(CREATE_ONE)
            .await;
        assert_eq!(response.errors.len(), 1);
        assert!(
            response.errors[0].message.contains("creates denied"),
            "unexpected error: {}",
            response.errors[0].message
        );
    }
}
