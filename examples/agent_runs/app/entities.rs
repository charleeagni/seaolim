//! The example's two SeaORM entities.
//!
//! `AgentRun` snapshots the configuration's provider/model/effort at launch,
//! so editing the configuration later never rewrites history. There is no
//! `command` column: the launched command reaches tmux and is never stored.

pub mod launch_configurations {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "launch_configurations")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub workspace_id: i64,
        pub provider: String,
        pub model: String,
        pub effort: String,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod agent_runs {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "agent_runs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub launch_configuration_id: i64,
        /// Immutable snapshot of the configuration at launch.
        pub provider: String,
        /// Immutable snapshot of the configuration at launch.
        pub model: String,
        /// Immutable snapshot of the configuration at launch.
        pub effort: String,
        /// Null until tmux reports a session.
        pub tmux_id: Option<String>,
        pub status: String,
        /// Null unless the launch failed; always a sanitized message.
        pub failure_reason: Option<String>,
        pub started_at: DateTimeUtc,
        pub last_updated_at: DateTimeUtc,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// The run lifecycle: `starting -> running` or `starting -> failed`.
/// `running` is terminal once a tmux id is set (the serializer's list-level
/// validate owns that rule).
pub mod run_status {
    pub const STARTING: &str = "starting";
    pub const RUNNING: &str = "running";
    pub const FAILED: &str = "failed";
}
