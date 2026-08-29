//! The agent_runs example, scenarios 1–7 of the CDN-3 required suite: the
//! staged launch through the GraphQL schema — success, external failure,
//! input rejection, scoping, guard/validate rejection, the commit-before-
//! external-call proof, and an unsettleable outcome.

#[allow(dead_code)]
#[path = "../examples/agent_runs/app/mod.rs"]
mod app;

use app::access::Caller;
use app::entities::{agent_runs, run_status};
use app::schema::{build_schema, open_database, seed_configuration};
use app::serializers::LifecycleLog;
use app::tmux::FakeTmuxLauncher;
use app::views::launch_agent_run;
use sea_orm::{ActiveValue::Set, DatabaseConnection, EntityTrait};
use seaography::async_graphql::{self, dynamic::Schema, Request};
use seaolim::SignalBuffer;

fn authorized() -> Caller {
    Caller {
        workspace_id: 1,
        may_launch_agents: true,
    }
}

async fn setup(name: &str) -> (Schema, FakeTmuxLauncher, DatabaseConnection) {
    let (database, verify) = open_database(name).await;
    seed_configuration(&database, 1, 1, "anthropic", "opus", "high").await;
    seed_configuration(&database, 2, 99, "anthropic", "opus", "high").await; // other workspace
    let launcher = FakeTmuxLauncher::new(verify);
    let schema = build_schema(
        database.clone(),
        launcher.clone(),
        launch_agent_run::bindings(LifecycleLog::default()),
    );
    (schema, launcher, database)
}

async fn launch_as(
    schema: &Schema,
    caller: Caller,
    configuration_id: &str,
    command: &str,
) -> async_graphql::Response {
    schema
        .execute(
            Request::new(format!(
                r#"mutation {{ launchAgentRun(launchConfigurationId: "{configuration_id}", command: "{command}") {{ id status tmuxId provider model effort failureReason startedAt lastUpdatedAt }} }}"#
            ))
            .data(caller)
            .data(SignalBuffer::default()),
        )
        .await
}

async fn launch(schema: &Schema, configuration_id: &str, command: &str) -> async_graphql::Response {
    launch_as(schema, authorized(), configuration_id, command).await
}

async fn stored_runs(database: &DatabaseConnection) -> Vec<agent_runs::Model> {
    agent_runs::Entity::find()
        .all(database)
        .await
        .expect("read agent runs")
}

#[tokio::test]
async fn scenario_1_a_successful_launch_returns_the_settled_running_run() {
    let (schema, launcher, _database) = setup("agent-runs-s1").await;

    let response = launch(&schema, "1", "claude --loop").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = serde_json::to_value(response.data).expect("serialize launch");
    let run = &data["launchAgentRun"];
    assert_eq!(run["status"], "running");
    assert_eq!(run["tmuxId"], "tmux-1");
    assert_eq!(
        (
            run["provider"].clone(),
            run["model"].clone(),
            run["effort"].clone()
        ),
        ("anthropic".into(), "opus".into(), "HIGH".into()),
        "the run must carry the configuration snapshot (effort display-converted)"
    );
    assert!(
        run["startedAt"].is_string() && run["lastUpdatedAt"].is_string(),
        "both timestamps must be stamped: {run}"
    );

    let calls = launcher.calls();
    assert_eq!(calls.len(), 1, "exactly one launcher call");
    assert_eq!(calls[0].run_id, 1, "the launcher gets the durable run id");
    assert_eq!(calls[0].command, "claude --loop");
}

#[tokio::test]
async fn scenario_2_a_tmux_failure_is_a_durable_failed_run_and_a_graphql_success() {
    let (schema, launcher, database) = setup("agent-runs-s2").await;

    let response = launch(&schema, "1", "claude --fail-launch").await;
    assert!(
        response.errors.is_empty(),
        "a failed launch attempt is durable and auditable, not an error: {:?}",
        response.errors
    );
    let data = serde_json::to_value(response.data).expect("serialize launch");
    let run = &data["launchAgentRun"];
    assert_eq!(run["status"], "failed");
    assert_eq!(run["tmuxId"], serde_json::Value::Null);
    assert_eq!(
        run["failureReason"],
        "tmux refused the session (reason sanitized)"
    );

    let stored = stored_runs(&database).await;
    assert_eq!(stored.len(), 1, "exactly one run row");
    assert_eq!(stored[0].status, run_status::FAILED);
    assert_eq!(launcher.calls().len(), 1, "the launcher was called once");
}

#[tokio::test]
async fn scenario_3_an_empty_command_is_rejected_before_any_write_or_launcher_call() {
    let (schema, launcher, database) = setup("agent-runs-s3").await;

    let response = launch(&schema, "1", "   ").await;
    assert_eq!(response.errors.len(), 1);
    let error = serde_json::to_value(&response.errors[0]).expect("serialize error");
    assert_eq!(
        error["extensions"]["field"],
        serde_json::json!("command"),
        "the error must be tagged with the offending argument"
    );

    assert!(stored_runs(&database).await.is_empty(), "no run row");
    assert!(launcher.calls().is_empty(), "no launcher call");
}

#[tokio::test]
async fn scenario_4_missing_and_out_of_scope_configurations_are_indistinguishable() {
    let (schema, launcher, database) = setup("agent-runs-s4").await;

    let missing = launch(&schema, "999", "claude --loop").await;
    let out_of_scope = launch(&schema, "2", "claude --loop").await;
    assert_eq!(missing.errors.len(), 1);
    assert_eq!(out_of_scope.errors.len(), 1);
    assert_eq!(
        serde_json::to_value(&missing.errors[0]).expect("serialize"),
        serde_json::to_value(&out_of_scope.errors[0]).expect("serialize"),
        "the not-found errors must be byte-identical so existence never leaks"
    );

    assert!(stored_runs(&database).await.is_empty(), "no run row");
    assert!(launcher.calls().is_empty(), "no launcher call");
}

#[tokio::test]
async fn scenario_5_an_entity_guard_rejection_makes_no_write_and_no_launcher_call() {
    let (schema, launcher, database) = setup("agent-runs-s5a").await;

    let caller = Caller {
        workspace_id: 1,
        may_launch_agents: false,
    };
    let response = launch_as(&schema, caller, "1", "claude --loop").await;
    assert_eq!(response.errors.len(), 1);
    assert!(
        response.errors[0]
            .message
            .contains("this caller may not launch agent runs"),
        "unexpected error: {}",
        response.errors[0].message
    );

    assert!(stored_runs(&database).await.is_empty(), "no run row");
    assert!(launcher.calls().is_empty(), "no launcher call");
}

#[tokio::test]
async fn scenario_5_a_validate_rejection_on_the_create_stage_makes_no_write_and_no_launcher_call() {
    let (schema, launcher, database) = setup("agent-runs-s5b").await;
    // Seeded behind the API's back: an in-scope configuration whose provider
    // is empty, so the AgentRun serializer's validate() rejects the snapshot
    // on the create stage.
    app::entities::launch_configurations::Entity::insert(
        app::entities::launch_configurations::ActiveModel {
            id: Set(3),
            workspace_id: Set(1),
            provider: Set(String::new()),
            model: Set("opus".to_owned()),
            effort: Set("high".to_owned()),
        },
    )
    .exec(&database)
    .await
    .expect("seed broken configuration");

    let response = launch(&schema, "3", "claude --loop").await;
    assert_eq!(response.errors.len(), 1);
    assert!(
        response.errors[0]
            .message
            .contains("non-empty provider snapshot"),
        "unexpected error: {}",
        response.errors[0].message
    );

    assert!(
        stored_runs(&database).await.is_empty(),
        "the create stage rolled back"
    );
    assert!(launcher.calls().is_empty(), "no launcher call");
}

#[tokio::test]
async fn scenario_6_the_create_stage_commit_is_visible_to_the_launcher_before_it_returns() {
    let (schema, launcher, _database) = setup("agent-runs-s6").await;

    let response = launch(&schema, "1", "claude --loop").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    let calls = launcher.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].observed_status,
        run_status::STARTING,
        "the launcher read the committed starting row through an independent \
         connection before returning — the staged-commit contract"
    );
}

#[tokio::test]
async fn scenario_7_an_unsettleable_outcome_keeps_the_starting_row_and_names_it() {
    let (schema, launcher, database) = setup("agent-runs-s7").await;

    // --lose-session makes tmux report an empty session id, which the
    // serializer refuses to settle as "running".
    let response = launch(&schema, "1", "claude --lose-session").await;
    assert_eq!(response.errors.len(), 1);
    let error = serde_json::to_value(&response.errors[0]).expect("serialize error");
    assert_eq!(
        error["extensions"]["agent_run_id"],
        serde_json::json!(1),
        "operators reconcile the durable row by its id: {error}"
    );

    let stored = stored_runs(&database).await;
    assert_eq!(stored.len(), 1, "the starting row stays committed");
    assert_eq!(stored[0].status, run_status::STARTING);
    assert_eq!(stored[0].tmux_id, None);
    assert_eq!(launcher.calls().len(), 1, "tmux is never retried");
}

#[tokio::test]
async fn argument_parsing_rejects_absent_and_mistyped_input_before_any_write() {
    let (schema, launcher, database) = setup("agent-runs-args").await;

    let absent = schema
        .execute(
            Request::new(r#"mutation { launchAgentRun(launchConfigurationId: "1") { id } }"#)
                .data(authorized())
                .data(SignalBuffer::default()),
        )
        .await;
    assert!(
        !absent.errors.is_empty(),
        "a missing required argument must fail"
    );

    let mistyped = launch(&schema, "not-a-number", "claude --loop").await;
    assert_eq!(mistyped.errors.len(), 1);
    let error = serde_json::to_value(&mistyped.errors[0]).expect("serialize error");
    assert_eq!(
        error["extensions"]["field"],
        serde_json::json!("launchConfigurationId")
    );

    assert!(stored_runs(&database).await.is_empty(), "no run row");
    assert!(launcher.calls().is_empty(), "no launcher call");
}
