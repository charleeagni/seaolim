//! Rules reused by more than one view.

use std::sync::{Arc, Mutex};

use sea_orm::ActiveValue::Set;
use seaolim::Serializer;

use super::entities::launch_configurations;

#[derive(Clone, Default)]
pub struct LifecycleLog(Arc<Mutex<Vec<String>>>);

impl LifecycleLog {
    pub(crate) fn record(&self, entry: String) {
        self.0.lock().expect("lifecycle log poisoned").push(entry);
    }

    pub fn entries(&self) -> Vec<String> {
        self.0.lock().expect("lifecycle log poisoned").clone()
    }
}

/// Both configuration views apply the same value-hygiene rule. Runs snapshot
/// configurations at launch, so this serializer cannot rewrite history.
pub struct LaunchConfigurationSerializer;

#[sea_orm::prelude::async_trait::async_trait]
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
