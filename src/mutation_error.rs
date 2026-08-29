//! GraphQL error construction for application hooks and actions.
//!
//! Seaolim returns entities directly from mutations; there is no
//! `payload`/`userErrors` result wrapper. Anything a caller must react to
//! programmatically therefore travels in the GraphQL error's `extensions`
//! map under a stable, documented key from [`error_keys`].

use seaography::async_graphql::{Error, Value};

/// Stable extension keys carried by seaolim mutation errors.
///
/// These strings are public API: clients match on them, so they never
/// change. Each key is set at most once per error — a repeated
/// [`ErrorExtension::extension`] call with the same key overwrites the
/// previous value rather than accumulating a list.
pub mod error_keys {
    /// The durable row ID an action committed before a later stage failed
    /// to settle its outcome (ADR 0002). Operators reconcile by this ID.
    pub const AGENT_RUN_ID: &str = "agent_run_id";

    /// The input value a validation error concerns. A single tag naming
    /// one argument or column — not a path list, and never wrapped in a
    /// `userErrors` payload.
    pub const FIELD: &str = "field";
}

/// Creates an async-graphql error for `prepare` and action code.
///
/// Chain [`ErrorExtension::extension`] to attach structured data under a
/// stable key:
///
/// ```ignore
/// mutation_error("outcome update failed")
///     .extension(error_keys::AGENT_RUN_ID, run_id)
/// ```
pub fn mutation_error(message: impl Into<String>) -> Error {
    Error::new(message)
}

/// Builder-style attachment of one extension entry to a GraphQL error.
pub trait ErrorExtension {
    /// Returns the error with `key` set to `value` in its extensions map.
    /// Setting the same key again replaces the value.
    #[must_use]
    fn extension(self, key: impl AsRef<str>, value: impl Into<Value>) -> Error;
}

impl ErrorExtension for Error {
    fn extension(mut self, key: impl AsRef<str>, value: impl Into<Value>) -> Error {
        self.extensions
            .get_or_insert_with(Default::default)
            .set(key, value);
        self
    }
}
