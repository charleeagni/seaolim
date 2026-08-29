//! Pins the mutation-error builder and its stable extension keys.
//!
//! The key strings below are public API for clients; a failure here means
//! a breaking contract change, not a refactor to absorb.

use seaography::async_graphql::{Pos, Value};
use seaolim::{error_keys, mutation_error, ErrorExtension};

#[test]
fn mutation_error_without_extensions_stays_bare() {
    let error = mutation_error("plain failure");
    assert_eq!(error.message, "plain failure");
    assert!(error.extensions.is_none());
}

#[test]
fn extension_attaches_key_and_value() {
    let error = mutation_error("outcome update failed")
        .extension(error_keys::AGENT_RUN_ID, 42);
    let extensions = error.extensions.expect("extensions must be set");
    assert_eq!(
        extensions.get("agent_run_id"),
        Some(&Value::from(42)),
        "agent_run_id must be readable under its exact public key",
    );
}

#[test]
fn stable_key_strings_are_pinned() {
    assert_eq!(error_keys::AGENT_RUN_ID, "agent_run_id");
    assert_eq!(error_keys::FIELD, "field");
}

#[test]
fn field_key_is_a_single_tag_that_overwrites() {
    let error = mutation_error("title cannot be empty")
        .extension(error_keys::FIELD, "name")
        .extension(error_keys::FIELD, "title");
    let extensions = error.extensions.expect("extensions must be set");
    assert_eq!(
        extensions.get("field"),
        Some(&Value::from("title")),
        "a repeated key replaces the value; nothing accumulates",
    );
}

#[test]
fn extensions_survive_into_the_served_graphql_error() {
    let error = mutation_error("outcome update failed")
        .extension(error_keys::AGENT_RUN_ID, 42)
        .extension(error_keys::FIELD, "command");
    let served = error.into_server_error(Pos::default());
    let json = serde_json::to_value(&served).expect("server error serializes");
    assert_eq!(
        json["extensions"]["agent_run_id"],
        serde_json::json!(42),
        "the wire response must expose agent_run_id at extensions.agent_run_id",
    );
    assert_eq!(json["extensions"]["field"], serde_json::json!("command"));
    assert_eq!(json["message"], serde_json::json!("outcome update failed"));
}
