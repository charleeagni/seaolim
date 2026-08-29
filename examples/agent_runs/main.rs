//! Runnable demo: `cargo run --example agent_runs`
//!
//! Walks the CDN-3 reference command end to end: a successful launch, a
//! failed launch (still a durable, successful GraphQL result), a
//! configuration edit that leaves history untouched, and the serializer
//! lifecycle each stage ran.

mod app;

use app::access::Caller;
use app::schema::{build_schema, open_database, seed_configuration};
use app::serializers::LifecycleLog;
use app::tmux::FakeTmuxLauncher;
use app::views::launch_agent_run;
use seaography::async_graphql::Request;
use seaolim::SignalBuffer;

fn authorized_request(query: impl Into<String>) -> Request {
    Request::new(query.into())
        .data(Caller {
            workspace_id: 1,
            may_launch_agents: true,
        })
        // on_commit() delivery rides a fresh per-request SignalBuffer.
        .data(SignalBuffer::default())
}

#[tokio::main]
async fn main() {
    let (database, verify) = open_database("agent_runs_demo").await;
    seed_configuration(&database, 1, 1, "anthropic", "opus", "high").await;
    let launcher = FakeTmuxLauncher::new(verify);
    let log = LifecycleLog::default();
    let schema = build_schema(
        database,
        launcher.clone(),
        launch_agent_run::bindings(log.clone()),
    );

    let run_fields =
        "{ id status tmuxId provider model effort failureReason startedAt lastUpdatedAt }";

    println!("== launch (succeeds; two committed stages) ==");
    let response = schema
        .execute(authorized_request(format!(
            r#"mutation {{ launchAgentRun(launchConfigurationId: "1", command: "claude --loop") {run_fields} }}"#
        )))
        .await;
    println!(
        "{}",
        serde_json::to_string_pretty(&response).expect("serialize response")
    );

    println!("\n== launch (tmux fails; the attempt stays durable) ==");
    let response = schema
        .execute(authorized_request(format!(
            r#"mutation {{ launchAgentRun(launchConfigurationId: "1", command: "claude --fail-launch") {run_fields} }}"#
        )))
        .await;
    println!(
        "{}",
        serde_json::to_string_pretty(&response).expect("serialize response")
    );

    println!("\n== edit the configuration; historical runs keep their snapshot ==");
    let response = schema
        .execute(authorized_request(
            r#"mutation { launchConfigurationsUpdate(data: { model: "sonnet" }, filter: { id: { eq: 1 } }) { id model } }"#,
        ))
        .await;
    println!(
        "{}",
        serde_json::to_string_pretty(&response).expect("serialize response")
    );
    let response = schema
        .execute(authorized_request(
            r#"query { agentRuns { nodes { id model status } } }"#,
        ))
        .await;
    println!(
        "{}",
        serde_json::to_string_pretty(&response).expect("serialize response")
    );

    println!("\n== what the external system saw ==");
    for call in launcher.calls() {
        println!(
            "run {} launched with {:?} (observed committed status: {})",
            call.run_id, call.command, call.observed_status
        );
    }

    println!("\n== serializer lifecycle, per stage ==");
    for entry in log.entries() {
        println!("{entry}");
    }
}
