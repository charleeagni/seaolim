//! The agent_runs example, scenarios 8–10 of the CDN-3 required suite plus
//! the focused contract tests: the full serializer lifecycle per stage with
//! exactly two post-commit observations, per-column conversion parity
//! between an action stage and a hooked builder, snapshot immutability under
//! configuration edits, the transition rule, and the published SDL surface.

#[allow(dead_code)]
#[path = "../examples/agent_runs/app/mod.rs"]
mod app;

use std::sync::LazyLock;

use app::access::{effort_display_options, Caller};
use app::entities::{agent_runs, launch_configurations, run_status};
use app::schema::{build_schema, open_database, seed_configuration};
use app::serializers::LifecycleLog;
use app::tmux::FakeTmuxLauncher;
use app::views::launch_agent_run;
use sea_orm::{DatabaseConnection, EntityTrait};
use seaography::{
    async_graphql::{self, dynamic::Schema, Request},
    Builder, BuilderContext, EntityColumnId,
};
use seaolim::{register_hooked_create_one, register_hooked_update, SignalBuffer};

fn authorized() -> Caller {
    Caller {
        workspace_id: 1,
        may_launch_agents: true,
    }
}

async fn setup(name: &str) -> (Schema, LifecycleLog, DatabaseConnection) {
    let (database, verify) = open_database(name).await;
    seed_configuration(&database, 1, 1, "anthropic", "opus", "high").await;
    let log = LifecycleLog::default();
    let schema = build_schema(
        database.clone(),
        FakeTmuxLauncher::new(verify),
        launch_agent_run::bindings(log.clone()),
    );
    (schema, log, database)
}

async fn execute(schema: &Schema, query: impl Into<String>) -> async_graphql::Response {
    schema
        .execute(
            Request::new(query.into())
                .data(authorized())
                .data(SignalBuffer::default()),
        )
        .await
}

async fn launch(schema: &Schema, configuration_id: &str, command: &str) -> async_graphql::Response {
    execute(
        schema,
        format!(
            r#"mutation {{ launchAgentRun(launchConfigurationId: "{configuration_id}", command: "{command}") {{ id status effort }} }}"#
        ),
    )
    .await
}

#[tokio::test]
async fn scenario_8_each_stage_runs_the_full_lifecycle_and_commits_twice() {
    let (schema, log, database) = setup("agent-runs-s8").await;

    let response = launch(&schema, "1", "claude --loop").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    assert_eq!(
        log.entries(),
        vec![
            // Stage one: the starting row, full lifecycle, then its own
            // post-commit observation.
            "validate create during launchAgentRun".to_owned(),
            "validate_list over 1 row(s)".to_owned(),
            "create slot: calling the default insert".to_owned(),
            "on_commit create run 1 status=starting".to_owned(),
            // Stage two re-runs everything — stricter than DRF, whose second
            // save() would skip validation.
            "validate update during launchAgentRun".to_owned(),
            "validate_list over 1 row(s)".to_owned(),
            "update slot: calling the default update".to_owned(),
            "on_commit update run 1 status=running".to_owned(),
        ],
        "both stages must run the fixed CDN-4 order, exactly two post-commit \
         observations (per write, no command-level event), with CurrentAction \
         visible to the serializer slots"
    );

    let run = agent_runs::Entity::find()
        .one(&database)
        .await
        .expect("read run")
        .expect("run exists");
    assert!(
        run.last_updated_at > run.started_at,
        "the update stage must refresh last_updated_at ({:?} vs {:?})",
        run.last_updated_at,
        run.started_at
    );
}

/// A hooked-builder variant schema over the same entities and serializers,
/// with the example's effort conversion but no action-only guard, so the
/// same entity can be written through `agentRunsCreateOne`.
#[allow(clippy::field_reassign_with_default)]
static VARIANT_CONTEXT: LazyLock<BuilderContext> = LazyLock::new(|| {
    let mut context = BuilderContext::default();
    context.types.column_options.insert(
        EntityColumnId::of::<agent_runs::Entity>(&agent_runs::Column::Effort),
        effort_display_options(),
    );
    context
});

async fn variant_schema(name: &str) -> (Schema, DatabaseConnection) {
    let (database, _verify) = open_database(name).await;
    let mut builder = Builder::new(&VARIANT_CONTEXT, database.clone());
    seaography::register_entity!(builder, agent_runs, mutation: false);
    register_hooked_create_one::<agent_runs::Entity, agent_runs::ActiveModel>(
        &mut builder,
        launch_agent_run::bindings(LifecycleLog::default()),
    );
    register_hooked_update::<agent_runs::Entity, agent_runs::ActiveModel>(
        &mut builder,
        launch_agent_run::bindings(LifecycleLog::default()),
    );
    let schema = builder
        .schema_builder()
        .data(database.clone())
        .finish()
        .expect("build variant agent_runs schema");
    (schema, database)
}

#[tokio::test]
async fn scenario_9_a_column_conversion_round_trips_identically_through_action_and_hooked_builder()
{
    // Through the action: the snapshot stores effort as seeded and the
    // response formats it through output_conversion.
    let (schema, _log, database) = setup("agent-runs-s9-action").await;
    let response = launch(&schema, "1", "claude --loop").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let action_returned =
        serde_json::to_value(response.data).expect("serialize")["launchAgentRun"]["effort"].clone();
    let action_stored = agent_runs::Entity::find()
        .one(&database)
        .await
        .expect("read run")
        .expect("run exists")
        .effort;

    // Through the hooked builder for the same entity: input_conversion
    // canonicalizes "HIGH" on the way in, output_conversion formats the
    // response — the same TypesMapConfig pair underneath.
    let (variant, variant_database) = variant_schema("agent-runs-s9-hooked").await;
    let response = variant
        .execute(
            Request::new(
                r#"mutation { agentRunsCreateOne(data: {
                    launchConfigurationId: 1, provider: "anthropic", model: "opus",
                    effort: "HIGH", status: "starting",
                    startedAt: "2020-01-01T00:00:00Z", lastUpdatedAt: "2020-01-01T00:00:00Z"
                }) { effort } }"#,
            )
            .data(SignalBuffer::default()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let hooked_returned = serde_json::to_value(response.data).expect("serialize")
        ["agentRunsCreateOne"]["effort"]
        .clone();
    let hooked_stored = agent_runs::Entity::find()
        .one(&variant_database)
        .await
        .expect("read run")
        .expect("run exists")
        .effort;

    assert_eq!(
        action_stored, "high",
        "the database holds the canonical value"
    );
    assert_eq!(
        action_stored, hooked_stored,
        "both write paths must store the identical converted value"
    );
    assert_eq!(action_returned, serde_json::json!("HIGH"));
    assert_eq!(
        action_returned, hooked_returned,
        "both paths must format the response through the same output_conversion"
    );
}

#[tokio::test]
async fn the_transition_rule_rejects_leaving_running_once_a_tmux_id_is_set() {
    let (schema, database) = variant_schema("agent-runs-transition").await;

    let create = schema
        .execute(
            Request::new(
                r#"mutation { agentRunsCreateOne(data: {
                    launchConfigurationId: 1, provider: "anthropic", model: "opus",
                    effort: "high", status: "starting",
                    startedAt: "2020-01-01T00:00:00Z", lastUpdatedAt: "2020-01-01T00:00:00Z"
                }) { id } }"#,
            )
            .data(SignalBuffer::default()),
        )
        .await;
    assert!(create.errors.is_empty(), "{:?}", create.errors);

    let settle = schema
        .execute(
            Request::new(
                r#"mutation { agentRunsUpdate(data: { status: "running", tmuxId: "tmux-1" }, filter: { id: { eq: 1 } }) { id } }"#,
            )
            .data(SignalBuffer::default()),
        )
        .await;
    assert!(settle.errors.is_empty(), "{:?}", settle.errors);

    let leave = schema
        .execute(
            Request::new(
                r#"mutation { agentRunsUpdate(data: { status: "failed" }, filter: { id: { eq: 1 } }) { id } }"#,
            )
            .data(SignalBuffer::default()),
        )
        .await;
    assert_eq!(leave.errors.len(), 1);
    assert!(
        leave.errors[0]
            .message
            .contains("cannot leave status \"running\""),
        "the list-level validate owns the transition rule: {}",
        leave.errors[0].message
    );
    let run = agent_runs::Entity::find()
        .one(&database)
        .await
        .expect("read run")
        .expect("run exists");
    assert_eq!(
        run.status,
        run_status::RUNNING,
        "the rejected stage rolled back"
    );
}

#[tokio::test]
async fn scenario_10_editing_the_configuration_leaves_historical_runs_unchanged() {
    let (schema, _log, database) = setup("agent-runs-s10").await;

    let response = launch(&schema, "1", "claude --loop").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    let edit = execute(
        &schema,
        r#"mutation { launchConfigurationsUpdate(data: { model: "sonnet", effort: "low" }, filter: { id: { eq: 1 } }) { id model effort } }"#,
    )
    .await;
    assert!(edit.errors.is_empty(), "{:?}", edit.errors);

    let run = agent_runs::Entity::find()
        .one(&database)
        .await
        .expect("read run")
        .expect("run exists");
    assert_eq!(
        (
            run.provider.as_str(),
            run.model.as_str(),
            run.effort.as_str()
        ),
        ("anthropic", "opus", "high"),
        "the run keeps its launch-time snapshot"
    );
    let configuration = launch_configurations::Entity::find()
        .one(&database)
        .await
        .expect("read configuration")
        .expect("configuration exists");
    assert_eq!(
        (configuration.model.as_str(), configuration.effort.as_str()),
        ("sonnet", "low"),
        "the edit itself must land"
    );
}

#[tokio::test]
async fn scenario_10_the_sdl_publishes_only_the_intended_mutations_and_never_the_command() {
    let (schema, _log, _database) = setup("agent-runs-sdl").await;
    let sdl = schema.sdl();

    let mutation_block = sdl
        .split("type Mutation {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("the SDL has a Mutation type");
    assert!(
        mutation_block.contains(
            "launchAgentRun(launchConfigurationId: ID!, command: String!): AgentRunsBasic!"
        ),
        "the action publishes its declared arguments and non-null entity return: {mutation_block}"
    );
    assert!(mutation_block.contains("launchConfigurationsCreateOne"));
    assert!(mutation_block.contains("launchConfigurationsUpdate"));
    for forbidden in [
        "agentRunsCreateOne",
        "agentRunsCreateBatch",
        "agentRunsUpdate",
        "agentRunsDelete",
        "launchConfigurationsCreateBatch",
        "launchConfigurationsDelete",
    ] {
        assert!(
            !mutation_block.contains(forbidden),
            "no generated `{forbidden}` mutation may leak: {mutation_block}"
        );
    }

    for run_type in ["type AgentRuns ", "type AgentRunsBasic "] {
        let block = sdl
            .split(run_type)
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .expect("the SDL has the run object type");
        assert!(
            !block.contains("command"),
            "the launched command is never stored or returned: {block}"
        );
    }
}
