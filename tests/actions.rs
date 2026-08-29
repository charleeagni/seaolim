//! Actions (CDN-3): a registered action executes a staged two-commit
//! command through the schema, guards branch on `CurrentAction`, an
//! unsettled outcome carries `agent_run_id` in error extensions, action
//! code cannot reach the database connection, and the action field's SDL
//! is pinned.

use std::sync::{Arc, LazyLock, Mutex};

use sea_orm::{
    entity::prelude::async_trait, ActiveValue, ColumnTrait, Condition, ConnectionTrait, Database,
    DatabaseConnection, EntityTrait, Schema, Set,
};
use seaography::{
    async_graphql::{self, dynamic::ResolverContext},
    Builder, BuilderContext, GuardAction, LifecycleHooks, LifecycleHooksInterface, OperationType,
};
use seaolim::{
    error_keys, id_argument, mutation_error, register_action, register_hooked_create_one,
    string_argument, Action, ActionContext, ActionField, CurrentAction, ErrorExtension, Serializer,
    Serializers,
};

mod launch_configurations {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "launch_configurations")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub provider: String,
        pub model: String,
        pub effort: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod agent_runs {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "agent_runs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub launch_configuration_id: i64,
        pub provider: String,
        pub model: String,
        pub effort: String,
        pub tmux_id: Option<String>,
        pub status: String,
        pub failure_reason: Option<String>,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// Guards and scope for the fixture: `AgentRuns` may be created only while
/// the `launchAgentRun` action is executing (read through
/// [`CurrentAction`]), and the caller's read scope on configurations is
/// `id < 100`.
struct ActionTestHooks;

impl LifecycleHooksInterface for ActionTestHooks {
    fn entity_guard(
        &self,
        _ctx: &ResolverContext,
        entity: &str,
        action: OperationType,
    ) -> GuardAction {
        if entity == "AgentRuns"
            && action == OperationType::Create
            && CurrentAction::get().as_deref() != Some("launchAgentRun")
        {
            return GuardAction::Block(Some(
                "agent runs are created only by launchAgentRun".to_owned(),
            ));
        }
        GuardAction::Allow
    }

    fn entity_filter(
        &self,
        _ctx: &ResolverContext,
        entity: &str,
        action: OperationType,
    ) -> Option<Condition> {
        if entity == "LaunchConfigurations" && action == OperationType::Read {
            Some(Condition::all().add(launch_configurations::Column::Id.lt(100)))
        } else {
            None
        }
    }
}

// BuilderContext is #[non_exhaustive], so assignment after default() is the
// only construction path.
#[allow(clippy::field_reassign_with_default)]
static CONTEXT: LazyLock<BuilderContext> = LazyLock::new(|| {
    let mut context = BuilderContext::default();
    context.hooks = LifecycleHooks::new(ActionTestHooks);
    context
});

/// Schema-data launcher standing in for tmux. Records every call; the
/// command selects the outcome.
#[derive(Clone, Default)]
struct FakeLauncher {
    calls: Arc<Mutex<Vec<(i64, String)>>>,
}

impl FakeLauncher {
    fn start(&self, run_id: i64, command: &str) -> Result<String, String> {
        self.calls
            .lock()
            .expect("launcher calls poisoned")
            .push((run_id, command.to_owned()));
        match command {
            "fail-launch" => Err("launcher reported a failure (sanitized)".to_owned()),
            "poison-outcome" => Ok("reject-me".to_owned()),
            _ => Ok(format!("tmux-{run_id}")),
        }
    }

    fn calls(&self) -> Vec<(i64, String)> {
        self.calls.lock().expect("launcher calls poisoned").clone()
    }
}

/// The run serializer rejects the poisoned tmux id, so the outcome stage of
/// a `poison-outcome` launch cannot settle.
struct AgentRunSerializer;

#[async_trait::async_trait]
impl Serializer<agent_runs::ActiveModel> for AgentRunSerializer {
    fn validate(
        &self,
        row: &mut agent_runs::ActiveModel,
        _old_row: Option<&agent_runs::Model>,
    ) -> Result<(), String> {
        if matches!(&row.tmux_id, ActiveValue::Set(Some(id)) if id == "reject-me") {
            return Err("outcome settlement rejected".to_owned());
        }
        Ok(())
    }
}

/// The reference action from CDN-3: create a starting run (stage one,
/// committed), call the launcher with no transaction open, then settle the
/// outcome (stage two, committed).
struct LaunchAgentRun;

#[async_trait::async_trait]
impl Action<agent_runs::Entity> for LaunchAgentRun {
    async fn execute(
        &self,
        ctx: &mut ActionContext<'_, '_>,
    ) -> async_graphql::Result<Option<agent_runs::Model>> {
        let configuration_id = ctx.required_id("launchConfigurationId")?;
        let command = ctx.required_string("command")?;
        if command.trim().is_empty() {
            // v1 has no declarative value rules; the view owns this check.
            return Err(
                mutation_error("command must not be empty").extension(error_keys::FIELD, "command")
            );
        }

        let configuration = ctx
            .get_object::<launch_configurations::Entity>(configuration_id)
            .await?;

        let run = ctx
            .get_serializer(agent_runs::ActiveModel {
                launch_configuration_id: Set(configuration.id),
                provider: Set(configuration.provider.clone()),
                model: Set(configuration.model.clone()),
                effort: Set(configuration.effort.clone()),
                status: Set("starting".to_owned()),
                ..Default::default()
            })
            .save()
            .await?;

        let launcher = ctx.data::<FakeLauncher>()?.clone();
        let patch = match launcher.start(run.id, &command) {
            Ok(tmux_id) => agent_runs::ActiveModel {
                tmux_id: Set(Some(tmux_id)),
                status: Set("running".to_owned()),
                ..Default::default()
            },
            Err(reason) => agent_runs::ActiveModel {
                status: Set("failed".to_owned()),
                failure_reason: Set(Some(reason)),
                ..Default::default()
            },
        };

        let run_id = run.id;
        ctx.get_serializer_for(run, patch)
            .save()
            .await
            .map(Some)
            .map_err(|error| error.extension(error_keys::AGENT_RUN_ID, run_id))
    }
}

/// An action that tries the forbidden thing: pull the raw connection out of
/// schema data.
struct LeakDatabase;

#[async_trait::async_trait]
impl Action<agent_runs::Entity> for LeakDatabase {
    async fn execute(
        &self,
        ctx: &mut ActionContext<'_, '_>,
    ) -> async_graphql::Result<Option<agent_runs::Model>> {
        ctx.data::<DatabaseConnection>()?;
        Ok(None)
    }
}

async fn schema_with(launcher: FakeLauncher) -> async_graphql::dynamic::Schema {
    let database = Database::connect("sqlite::memory:")
        .await
        .expect("open in-memory test database");
    let schema = Schema::new(database.get_database_backend());
    for statement in [
        schema.create_table_from_entity(launch_configurations::Entity),
        schema.create_table_from_entity(agent_runs::Entity),
    ] {
        database.execute(&statement).await.expect("create table");
    }
    for (id, provider) in [(1, "in-scope"), (150, "out-of-scope")] {
        launch_configurations::Entity::insert(launch_configurations::ActiveModel {
            id: Set(id),
            provider: Set(provider.to_owned()),
            model: Set("opus".to_owned()),
            effort: Set("high".to_owned()),
        })
        .exec(&database)
        .await
        .expect("seed configuration");
    }

    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, launch_configurations, mutation: false);
    seaography::register_entity!(builder, agent_runs, mutation: false);
    register_hooked_create_one::<agent_runs::Entity, agent_runs::ActiveModel>(&mut builder);
    register_action::<agent_runs::Entity, _>(
        &mut builder,
        ActionField::new("launchAgentRun", OperationType::Create)
            .argument(id_argument("launchConfigurationId"))
            .argument(string_argument("command")),
        LaunchAgentRun,
    );
    register_action::<agent_runs::Entity, _>(
        &mut builder,
        ActionField::new("leakDatabase", OperationType::Read).nullable(),
        LeakDatabase,
    );
    builder
        .schema_builder()
        .data(database)
        .data(Serializers::default().register::<agent_runs::ActiveModel, _>(AgentRunSerializer))
        .data(launcher)
        .finish()
        .expect("build actions schema")
}

async fn launch(
    schema: &async_graphql::dynamic::Schema,
    configuration_id: &str,
    command: &str,
) -> async_graphql::Response {
    schema
        .execute(format!(
            r#"mutation {{ launchAgentRun(launchConfigurationId: "{configuration_id}", command: "{command}") {{ id status tmuxId provider failureReason }} }}"#
        ))
        .await
}

async fn stored_runs(schema: &async_graphql::dynamic::Schema) -> serde_json::Value {
    let response = schema
        .execute(r#"query { agentRuns { nodes { id status tmuxId } } }"#)
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    serde_json::to_value(response.data).expect("serialize runs")["agentRuns"]["nodes"].clone()
}

#[tokio::test]
async fn a_launch_executes_two_committed_stages_through_the_schema() {
    let launcher = FakeLauncher::default();
    let schema = schema_with(launcher.clone()).await;

    let response = launch(&schema, "1", "run-agent").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = serde_json::to_value(response.data).expect("serialize launch");
    assert_eq!(
        data["launchAgentRun"],
        serde_json::json!({
            "id": 1,
            "status": "running",
            "tmuxId": "tmux-1",
            "provider": "in-scope",
            "failureReason": null,
        }),
        "the returned run must carry the configuration snapshot and the settled outcome"
    );

    assert_eq!(
        launcher.calls(),
        vec![(1, "run-agent".to_owned())],
        "the launcher must see exactly one call with the durable run id"
    );
    assert_eq!(
        stored_runs(&schema).await,
        serde_json::json!([{ "id": 1, "status": "running", "tmuxId": "tmux-1" }])
    );
}

#[tokio::test]
async fn a_launcher_failure_settles_the_run_as_failed_and_still_succeeds() {
    let launcher = FakeLauncher::default();
    let schema = schema_with(launcher.clone()).await;

    let response = launch(&schema, "1", "fail-launch").await;
    assert!(
        response.errors.is_empty(),
        "a failed launch attempt is a durable, successful GraphQL result: {:?}",
        response.errors
    );
    let data = serde_json::to_value(response.data).expect("serialize launch");
    assert_eq!(
        data["launchAgentRun"],
        serde_json::json!({
            "id": 1,
            "status": "failed",
            "tmuxId": null,
            "provider": "in-scope",
            "failureReason": "launcher reported a failure (sanitized)",
        })
    );
    assert_eq!(launcher.calls().len(), 1);
}

#[tokio::test]
async fn the_entity_guard_branches_on_current_action() {
    let schema = schema_with(FakeLauncher::default()).await;

    let plain_create = schema
        .execute(
            r#"mutation { agentRunsCreateOne(data: { launchConfigurationId: 1, provider: "p", model: "m", effort: "e", status: "starting" }) { id } }"#,
        )
        .await;
    assert_eq!(plain_create.errors.len(), 1);
    assert!(
        plain_create.errors[0]
            .message
            .contains("agent runs are created only by launchAgentRun"),
        "outside an action CurrentAction is None and the guard must block: {}",
        plain_create.errors[0].message
    );

    let through_the_action = launch(&schema, "1", "run-agent").await;
    assert!(
        through_the_action.errors.is_empty(),
        "the same guard must allow the create stage inside launchAgentRun: {:?}",
        through_the_action.errors
    );
}

#[tokio::test]
async fn an_unsettled_outcome_returns_agent_run_id_and_keeps_the_starting_row() {
    let launcher = FakeLauncher::default();
    let schema = schema_with(launcher.clone()).await;

    let response = launch(&schema, "1", "poison-outcome").await;
    assert_eq!(response.errors.len(), 1);
    let error = &response.errors[0];
    assert!(
        error.message.contains("outcome settlement rejected"),
        "unexpected error: {}",
        error.message
    );
    let json = serde_json::to_value(error).expect("serialize server error");
    assert_eq!(
        json["extensions"]["agent_run_id"],
        serde_json::json!(1),
        "operators reconcile the durable row by its id in extensions"
    );

    assert_eq!(
        stored_runs(&schema).await,
        serde_json::json!([{ "id": 1, "status": "starting", "tmuxId": null }]),
        "the starting row stays committed; the failed outcome stage rolls back alone"
    );
    assert_eq!(launcher.calls().len(), 1, "no second launcher call");
}

#[tokio::test]
async fn missing_and_out_of_scope_configurations_are_indistinguishable() {
    let launcher = FakeLauncher::default();
    let schema = schema_with(launcher.clone()).await;

    let missing = launch(&schema, "999", "run-agent").await;
    let out_of_scope = launch(&schema, "150", "run-agent").await;
    assert_eq!(missing.errors.len(), 1);
    assert_eq!(out_of_scope.errors.len(), 1);
    assert_eq!(
        missing.errors[0].message, out_of_scope.errors[0].message,
        "the not-found error must not reveal whether the row exists"
    );

    assert_eq!(stored_runs(&schema).await, serde_json::json!([]));
    assert_eq!(launcher.calls().len(), 0, "no run, no launcher call");
}

#[tokio::test]
async fn an_empty_command_fails_before_any_write_or_launcher_call() {
    let launcher = FakeLauncher::default();
    let schema = schema_with(launcher.clone()).await;

    let response = launch(&schema, "1", "   ").await;
    assert_eq!(response.errors.len(), 1);
    let json = serde_json::to_value(&response.errors[0]).expect("serialize server error");
    assert_eq!(json["extensions"]["field"], serde_json::json!("command"));

    assert_eq!(stored_runs(&schema).await, serde_json::json!([]));
    assert_eq!(launcher.calls().len(), 0);
}

#[tokio::test]
async fn action_code_has_no_path_to_the_database_connection() {
    let schema = schema_with(FakeLauncher::default()).await;

    let response = schema.execute(r#"mutation { leakDatabase { id } }"#).await;
    assert_eq!(response.errors.len(), 1);
    assert!(
        response.errors[0]
            .message
            .contains("no raw database access"),
        "asking data() for a connection must be refused: {}",
        response.errors[0].message
    );
}

#[tokio::test]
async fn the_action_field_sdl_is_pinned() {
    let sdl = schema_with(FakeLauncher::default()).await.sdl();
    assert!(
        sdl.contains(
            "launchAgentRun(launchConfigurationId: ID!, command: String!): AgentRunsBasic!"
        ),
        "the action must publish declared arguments and a non-null entity return: {sdl}"
    );
    assert!(
        sdl.contains("leakDatabase: AgentRunsBasic\n"),
        "nullable() must drop the non-null marker: {sdl}"
    );
}
