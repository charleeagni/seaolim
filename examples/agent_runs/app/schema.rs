//! Schema assembly: which mutations exist, and nothing more.
//!
//! Both entities register `mutation: false`. Configurations get hooked
//! create/update builders; `AgentRun` gets no generated bundle at all — its
//! only write path is the `launchAgentRun` action.

use sea_orm::{ActiveValue::Set, ConnectionTrait, Database, DatabaseConnection, EntityTrait, Schema};
use seaography::{async_graphql, Builder, OperationType};
use seaolim::{
    id_argument, register_action, register_hooked_create_one, register_hooked_update,
    string_argument, ActionField, Serializers,
};

use super::access::{CONTEXT, LAUNCH_AGENT_RUN};
use super::entities::{agent_runs, launch_configurations};
use super::launch_action::LaunchAgentRun;
use super::serializers::{AgentRunSerializer, LaunchConfigurationSerializer, LifecycleLog};
use super::tmux::FakeTmuxLauncher;

/// Open a named shared-cache in-memory SQLite database twice: the schema's
/// connection and an independent one for the launcher's commit check. Both
/// see the same data, but share no pool.
pub async fn open_database(name: &str) -> (DatabaseConnection, DatabaseConnection) {
    let url = format!("sqlite:file:{name}?mode=memory&cache=shared");
    let database = Database::connect(&url)
        .await
        .expect("open shared in-memory database");
    let schema = Schema::new(database.get_database_backend());
    for statement in [
        schema.create_table_from_entity(launch_configurations::Entity),
        schema.create_table_from_entity(agent_runs::Entity),
    ] {
        database.execute(&statement).await.expect("create table");
    }
    let verify = Database::connect(&url)
        .await
        .expect("open independent verify connection");
    (database, verify)
}

pub async fn seed_configuration(
    database: &DatabaseConnection,
    id: i64,
    workspace_id: i64,
    provider: &str,
    model: &str,
    effort: &str,
) {
    launch_configurations::Entity::insert(launch_configurations::ActiveModel {
        id: Set(id),
        workspace_id: Set(workspace_id),
        provider: Set(provider.to_owned()),
        model: Set(model.to_owned()),
        effort: Set(effort.to_owned()),
    })
    .exec(database)
    .await
    .expect("seed configuration");
}

/// The example's serializer registry, sharing one lifecycle log.
pub fn serializers(log: LifecycleLog) -> Serializers {
    Serializers::default()
        .register::<agent_runs::ActiveModel, _>(AgentRunSerializer { log })
        .register::<launch_configurations::ActiveModel, _>(LaunchConfigurationSerializer)
}

/// Build the example schema. The published mutations are exactly:
/// `launchConfigurationsCreateOne`, `launchConfigurationsUpdate`, and
/// `launchAgentRun`.
pub fn build_schema(
    database: DatabaseConnection,
    launcher: FakeTmuxLauncher,
    serializers: Serializers,
) -> async_graphql::dynamic::Schema {
    let mut builder = Builder::new(&CONTEXT, database.clone());
    seaography::register_entity!(builder, launch_configurations, mutation: false);
    seaography::register_entity!(builder, agent_runs, mutation: false);
    register_hooked_create_one::<launch_configurations::Entity, launch_configurations::ActiveModel>(
        &mut builder,
    );
    register_hooked_update::<launch_configurations::Entity, launch_configurations::ActiveModel>(
        &mut builder,
    );
    register_action::<agent_runs::Entity, _>(
        &mut builder,
        ActionField::new(LAUNCH_AGENT_RUN, OperationType::Create)
            .argument(id_argument("launchConfigurationId"))
            .argument(string_argument("command")),
        LaunchAgentRun,
    );
    builder
        .schema_builder()
        .data(database)
        .data(serializers)
        .data(launcher)
        .finish()
        .expect("build agent_runs schema")
}
