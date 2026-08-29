//! The agent_runs example application (CDN-3's reference command).
//!
//! One launch is one action with two committed stages: create a durable
//! `AgentRun` in `starting`, call tmux with no transaction open, then settle
//! the outcome as `running` or `failed`. The modules are shared verbatim by
//! the runnable demo (`main.rs`) and the integration tests
//! (`tests/agent_runs_example*.rs`).

pub mod access;
pub mod entities;
pub mod launch_action;
pub mod schema;
pub mod serializers;
pub mod tmux;
