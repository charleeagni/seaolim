//! Authorization and scoping: who may launch, what each caller can see, and
//! the example's builder context (guards plus one per-column conversion).

use std::sync::{Arc, LazyLock};

use sea_orm::{ColumnTrait, Condition};
use seaography::{
    async_graphql::dynamic::{FieldValue, ResolverContext},
    BuilderContext, ColumnOptions, EntityColumnId, GuardAction, LifecycleHooks,
    LifecycleHooksInterface, OperationType, SeaographyError,
};
use seaolim::CurrentAction;

use super::entities::{agent_runs, launch_configurations};

/// The GraphQL field name of the example's one action.
pub const LAUNCH_AGENT_RUN: &str = "launchAgentRun";

/// The authenticated caller, attached as request data. A request without a
/// caller sees no configurations and may not launch.
pub struct Caller {
    pub workspace_id: i64,
    pub may_launch_agents: bool,
}

/// The access rules:
///
/// - `AgentRun` rows change only while `launchAgentRun` itself is executing
///   (read through [`CurrentAction`] — DRF's `self.action`), and only for a
///   caller authorized to launch. No generated `AgentRun` mutations are
///   published, so this guard is the whole write surface.
/// - Configurations are scoped to the caller's workspace; an out-of-scope
///   row is indistinguishable from a missing one.
struct AgentRunAccess;

impl LifecycleHooksInterface for AgentRunAccess {
    fn entity_guard(
        &self,
        ctx: &ResolverContext,
        entity: &str,
        action: OperationType,
    ) -> GuardAction {
        if entity != "AgentRuns" || !matches!(action, OperationType::Create | OperationType::Update)
        {
            return GuardAction::Allow;
        }
        if CurrentAction::get().as_deref() != Some(LAUNCH_AGENT_RUN) {
            return GuardAction::Block(Some(
                "agent runs change only through launchAgentRun".to_owned(),
            ));
        }
        match ctx.data_opt::<Caller>() {
            Some(caller) if caller.may_launch_agents => GuardAction::Allow,
            _ => GuardAction::Block(Some("this caller may not launch agent runs".to_owned())),
        }
    }

    fn entity_filter(
        &self,
        ctx: &ResolverContext,
        entity: &str,
        _action: OperationType,
    ) -> Option<Condition> {
        if entity != "LaunchConfigurations" {
            return None;
        }
        // No caller means no visible workspace: the filter matches nothing.
        let workspace_id = ctx
            .data_opt::<Caller>()
            .map_or(i64::MIN, |caller| caller.workspace_id);
        Some(Condition::all().add(launch_configurations::Column::WorkspaceId.eq(workspace_id)))
    }
}

/// Effort is canonicalized lowercase in the database and displayed
/// uppercase — a per-column conversion pair (`TypesMapConfig` underneath)
/// that the parity test drives through both the action stage and a hooked
/// builder.
pub fn effort_display_options() -> ColumnOptions {
    let mut options = ColumnOptions::default();
    options.input_conversion = Some(Arc::new(|value| {
        let value = value.string().map_err(SeaographyError::AsyncGraphQLError)?;
        Ok(sea_orm::Value::from(value.to_lowercase()))
    }));
    options.output_conversion = Some(Arc::new(|value| {
        let sea_orm::Value::String(Some(value)) = value else {
            return Err(seaography::async_graphql::Error::new(
                "expected a string effort",
            ));
        };
        Ok(Some(FieldValue::value(value.to_uppercase())))
    }));
    options
}

// BuilderContext is #[non_exhaustive], so assignment after default() is the
// only construction path.
#[allow(clippy::field_reassign_with_default)]
pub static CONTEXT: LazyLock<BuilderContext> = LazyLock::new(|| {
    let mut context = BuilderContext::default();
    context.hooks = LifecycleHooks::new(AgentRunAccess);
    context.types.column_options.insert(
        EntityColumnId::of::<agent_runs::Entity>(&agent_runs::Column::Effort),
        effort_display_options(),
    );
    context
});
