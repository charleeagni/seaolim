//! The write-rows entity's serializer: the one file owning its data
//! contract, per CDN-4. Validation normalizes and rejects; the persistence
//! overrides stamp a field before calling the default and observe the row
//! as saved (with database-assigned values) after it — the DRF
//! `super().create(...)` idiom.

use std::sync::{Arc, Mutex};

use sea_orm::{ActiveValue, Set};
use seaography::async_graphql;
use seaolim::{DefaultCreate, DefaultUpdate, Serializer};

use super::write_rows;

#[derive(Clone, Default)]
pub struct WriteRowsSerializer {
    /// Rows observed after the default call saved them, in save order.
    pub saved_rows: Arc<Mutex<Vec<write_rows::Model>>>,
}

#[sea_orm::prelude::async_trait::async_trait]
impl Serializer<write_rows::ActiveModel> for WriteRowsSerializer {
    fn validate(
        &self,
        row: &mut write_rows::ActiveModel,
        _old_row: Option<&write_rows::Model>,
    ) -> Result<(), String> {
        if let ActiveValue::Set(parent_id) | ActiveValue::Unchanged(parent_id) = row.parent_id {
            if parent_id < 0 {
                return Err("parent id must be non-negative".to_owned());
            }
        }
        if matches!(&row.stamp, ActiveValue::Set(Some(stamp)) if stamp == "normalize-me") {
            row.stamp = Set(Some("normalized".to_owned()));
        }
        Ok(())
    }

    async fn create(
        &self,
        mut row: write_rows::ActiveModel,
        default_create: DefaultCreate<'_, write_rows::ActiveModel>,
    ) -> async_graphql::Result<write_rows::Model> {
        row.stamp = Set(Some("created-by-serializer".to_owned()));
        let saved = default_create.call(row).await?;
        self.saved_rows
            .lock()
            .expect("saved rows poisoned")
            .push(saved.clone());
        Ok(saved)
    }

    async fn update(
        &self,
        _old_row: &write_rows::Model,
        mut row: write_rows::ActiveModel,
        default_update: DefaultUpdate<'_, write_rows::ActiveModel>,
    ) -> async_graphql::Result<write_rows::Model> {
        row.stamp = Set(Some("updated-by-serializer".to_owned()));
        let saved = default_update.call(row).await?;
        self.saved_rows
            .lock()
            .expect("saved rows poisoned")
            .push(saved.clone());
        Ok(saved)
    }
}
