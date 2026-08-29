//! The `launchAgentRun` view — CDN-3's reference action.
//!
//! Stage one creates a durable `starting` run and commits. Tmux is called
//! with no transaction open. Stage two settles the outcome (`running` or
//! `failed`) and commits. A stage-two failure keeps the starting row and
//! returns its id under the stable `agent_run_id` extension key, so an
//! operator can reconcile it.

use sea_orm::{entity::prelude::async_trait, ActiveValue::Set};
use seaography::async_graphql;
use seaolim::{error_keys, mutation_error, Action, ActionContext, ErrorExtension};

use super::entities::{agent_runs, launch_configurations, run_status};
use super::tmux::FakeTmuxLauncher;

pub struct LaunchAgentRun;

#[async_trait::async_trait]
impl Action<agent_runs::Entity> for LaunchAgentRun {
    async fn execute(
        &self,
        ctx: &mut ActionContext<'_, '_>,
    ) -> async_graphql::Result<Option<agent_runs::Model>> {
        let configuration_id: i64 = ctx
            .required_id("launchConfigurationId")?
            .parse()
            .map_err(|_| {
                mutation_error("launchConfigurationId must be an integer id")
                    .extension(error_keys::FIELD, "launchConfigurationId")
            })?;
        let command = ctx.required_string("command")?;
        if command.trim().is_empty() {
            // v1 has no declarative value rules; the view owns this check.
            return Err(
                mutation_error("command must not be empty").extension(error_keys::FIELD, "command")
            );
        }

        // DRF get_object: read scope applies, and a missing configuration is
        // indistinguishable from an out-of-scope one.
        let configuration = ctx
            .get_object::<launch_configurations::Entity>(configuration_id)
            .await?;

        // Stage one: the durable launch attempt, committed before tmux runs.
        let run = ctx
            .get_serializer(agent_runs::ActiveModel {
                launch_configuration_id: Set(configuration.id),
                provider: Set(configuration.provider.clone()),
                model: Set(configuration.model.clone()),
                effort: Set(configuration.effort.clone()),
                status: Set(run_status::STARTING.to_owned()),
                ..Default::default()
            })
            .save()
            .await?;

        // No transaction is open here (ADR 0002). The command goes to tmux
        // and nowhere else: it is never stored and never returned.
        let launcher = ctx.data::<FakeTmuxLauncher>()?.clone();
        let outcome = match launcher.start(run.id, &command).await {
            Ok(tmux_id) => agent_runs::ActiveModel {
                tmux_id: Set(Some(tmux_id)),
                status: Set(run_status::RUNNING.to_owned()),
                ..Default::default()
            },
            Err(reason) => agent_runs::ActiveModel {
                status: Set(run_status::FAILED.to_owned()),
                failure_reason: Set(Some(reason)),
                ..Default::default()
            },
        };

        // Stage two: settle the outcome. A failed launch is still a
        // successful GraphQL result; only a stage that cannot commit errors,
        // carrying the durable run id for reconciliation.
        let run_id = run.id;
        ctx.get_serializer_for(run, outcome)
            .save()
            .await
            .map(Some)
            .map_err(|error| error.extension(error_keys::AGENT_RUN_ID, run_id))
    }
}
