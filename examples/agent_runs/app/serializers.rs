//! The example's data contracts: one serializer per entity (CDN-4).
//!
//! Every write — both stages of the action and the hooked configuration
//! mutations — runs these slots. The `AgentRun` serializer stamps
//! timestamps, keeps the launch snapshot immutable, and owns the transition
//! rule in its list-level validate.

use std::sync::{Arc, Mutex};

use sea_orm::{
    entity::prelude::async_trait, prelude::DateTimeUtc, ActiveValue::Set, DatabaseTransaction,
};
use seaography::{async_graphql, OperationType};
use seaolim::{CurrentAction, DefaultCreate, DefaultUpdate, Serializer, WriteSetEntry};

use super::entities::{agent_runs, launch_configurations, run_status};

fn now() -> DateTimeUtc {
    DateTimeUtc::from(std::time::SystemTime::now())
}

/// Append-only record of every serializer slot invocation — the example's
/// audit trail, and the fixture the lifecycle-order test pins.
#[derive(Clone, Default)]
pub struct LifecycleLog(Arc<Mutex<Vec<String>>>);

impl LifecycleLog {
    fn record(&self, entry: String) {
        self.0.lock().expect("lifecycle log poisoned").push(entry);
    }

    pub fn entries(&self) -> Vec<String> {
        self.0.lock().expect("lifecycle log poisoned").clone()
    }
}

fn operation_name(action: OperationType) -> &'static str {
    match action {
        OperationType::Create => "create",
        OperationType::Update => "update",
        OperationType::Delete => "delete",
        _ => "other",
    }
}

pub struct AgentRunSerializer {
    pub log: LifecycleLog,
}

#[async_trait::async_trait]
impl Serializer<agent_runs::ActiveModel> for AgentRunSerializer {
    fn validate(
        &self,
        row: &mut agent_runs::ActiveModel,
        old_row: Option<&agent_runs::Model>,
    ) -> Result<(), String> {
        let current_action = CurrentAction::get().unwrap_or_else(|| "-".to_owned());
        match old_row {
            None => {
                self.log
                    .record(format!("validate create during {current_action}"));
                for (name, value) in [
                    ("provider", &row.provider),
                    ("model", &row.model),
                    ("effort", &row.effort),
                ] {
                    if !matches!(value, Set(value) if !value.trim().is_empty()) {
                        return Err(format!(
                            "an agent run needs a non-empty {name} snapshot from its configuration"
                        ));
                    }
                }
                if !matches!(&row.status, Set(status) if status == run_status::STARTING) {
                    return Err(format!(
                        "a new agent run must begin in status \"{}\"",
                        run_status::STARTING
                    ));
                }
                let stamp = now();
                row.started_at = Set(stamp);
                row.last_updated_at = Set(stamp);
            }
            Some(old) => {
                self.log
                    .record(format!("validate update during {current_action}"));
                // The launch snapshot is immutable: the row was created from
                // the configuration as it stood at launch, and stays that way.
                let snapshot_changed = matches!(&row.provider, Set(v) if *v != old.provider)
                    || matches!(&row.model, Set(v) if *v != old.model)
                    || matches!(&row.effort, Set(v) if *v != old.effort)
                    || matches!(&row.launch_configuration_id, Set(v) if *v != old.launch_configuration_id)
                    || matches!(&row.started_at, Set(v) if *v != old.started_at);
                if snapshot_changed {
                    return Err(
                        "an agent run's launch snapshot and started_at are immutable".to_owned()
                    );
                }
                if matches!(&row.status, Set(status) if status == run_status::RUNNING)
                    && !matches!(&row.tmux_id, Set(Some(id)) if !id.is_empty())
                {
                    return Err("a running agent run must carry its tmux id".to_owned());
                }
                row.last_updated_at = Set(now());
            }
        }
        Ok(())
    }

    async fn validate_list(
        &self,
        _transaction: &DatabaseTransaction,
        write_set: &mut [WriteSetEntry<'_, agent_runs::ActiveModel>],
    ) -> Result<(), String> {
        self.log
            .record(format!("validate_list over {} row(s)", write_set.len()));
        for entry in write_set.iter_mut() {
            let Some(old) = entry.old_row() else { continue };
            if old.status != run_status::RUNNING || old.tmux_id.is_none() {
                continue;
            }
            let (old_id, old_status) = (old.id, old.status.clone());
            if matches!(&entry.row_mut().status, Set(status) if *status != old_status) {
                return Err(format!(
                    "agent run {old_id} is running with a live tmux session; \
                     it cannot leave status \"{}\"",
                    run_status::RUNNING
                ));
            }
        }
        Ok(())
    }

    async fn create(
        &self,
        row: agent_runs::ActiveModel,
        default_create: DefaultCreate<'_, agent_runs::ActiveModel>,
    ) -> async_graphql::Result<agent_runs::Model> {
        self.log.record("create slot: calling the default insert".to_owned());
        default_create.call(row).await
    }

    async fn update(
        &self,
        _old_row: &agent_runs::Model,
        row: agent_runs::ActiveModel,
        default_update: DefaultUpdate<'_, agent_runs::ActiveModel>,
    ) -> async_graphql::Result<agent_runs::Model> {
        self.log.record("update slot: calling the default update".to_owned());
        default_update.call(row).await
    }

    async fn on_commit(&self, action: OperationType, row: &agent_runs::Model) {
        self.log.record(format!(
            "on_commit {} run {} status={}",
            operation_name(action),
            row.id,
            row.status
        ));
    }
}

/// Configurations only need value hygiene; runs snapshot them at launch, so
/// no rule here can rewrite history.
pub struct LaunchConfigurationSerializer;

#[async_trait::async_trait]
impl Serializer<launch_configurations::ActiveModel> for LaunchConfigurationSerializer {
    fn validate(
        &self,
        row: &mut launch_configurations::ActiveModel,
        _old_row: Option<&launch_configurations::Model>,
    ) -> Result<(), String> {
        for (name, value) in [
            ("provider", &row.provider),
            ("model", &row.model),
            ("effort", &row.effort),
        ] {
            if matches!(value, Set(value) if value.trim().is_empty()) {
                return Err(format!("a launch configuration's {name} must not be empty"));
            }
        }
        Ok(())
    }
}
