//! The external system: a fake tmux launcher injected as schema data.
//!
//! The real dependency stays out of the library and out of the test suite
//! (CDN-3 non-goal); the fake proves the staged-commit contract instead.

use std::sync::{Arc, Mutex};

use sea_orm::{DatabaseConnection, EntityTrait};

use super::entities::agent_runs;

/// One observed launch request, as the external system saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherCall {
    pub run_id: i64,
    pub command: String,
    /// The run's status as read through the launcher's own independent
    /// database connection before answering.
    pub observed_status: String,
}

/// Stand-in for a real tmux client. Before answering, it re-reads the run
/// through an independent database connection: if the create stage had not
/// committed, the run would be invisible here and the launch would fail —
/// exactly the ADR 0002 staged-commit proof the tests pin.
///
/// The command selects the outcome: containing `--fail-launch` fails the
/// launch with a sanitized reason; containing `--lose-session` "succeeds"
/// with an empty tmux id, which the serializer refuses to settle.
#[derive(Clone)]
pub struct FakeTmuxLauncher {
    verify: DatabaseConnection,
    calls: Arc<Mutex<Vec<LauncherCall>>>,
}

impl FakeTmuxLauncher {
    pub fn new(verify: DatabaseConnection) -> Self {
        Self {
            verify,
            calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub async fn start(&self, run_id: i64, command: &str) -> Result<String, String> {
        let run = agent_runs::Entity::find_by_id(run_id)
            .one(&self.verify)
            .await
            .map_err(|error| format!("independent verify connection failed: {error}"))?
            .ok_or_else(|| {
                "the starting run is invisible outside the request: the create stage \
                 did not commit before the external call"
                    .to_owned()
            })?;
        self.calls
            .lock()
            .expect("launcher calls poisoned")
            .push(LauncherCall {
                run_id,
                command: command.to_owned(),
                observed_status: run.status,
            });
        if command.contains("--fail-launch") {
            return Err("tmux refused the session (reason sanitized)".to_owned());
        }
        if command.contains("--lose-session") {
            return Ok(String::new());
        }
        Ok(format!("tmux-{run_id}"))
    }

    pub fn calls(&self) -> Vec<LauncherCall> {
        self.calls.lock().expect("launcher calls poisoned").clone()
    }
}
