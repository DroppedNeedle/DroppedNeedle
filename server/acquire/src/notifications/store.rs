//! Each person's notice targets and choices.
//!
//! A Discord webhook's token is its only credential, so the webhook is
//! kept encrypted; one that no longer opens (the key changed) reads as
//! none. The topic is kept as typed: ntfy only checks its shape.

use std::sync::Arc;

use rusqlite::{OptionalExtension, params};

use super::sql;
use crate::db::{AcquireDb, to_i64};
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::runtime_config::crypto::{Crypto, CryptoError};
use droppedneedle_providers::discord::Webhook;
use droppedneedle_providers::ntfy::Topic;

/// One person's targets and the notices they want.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Targets {
    /// Their topic on the admin's ntfy server.
    pub ntfy_topic: Option<Topic>,
    /// Their Discord webhook.
    pub discord: Option<Webhook>,
    /// Tell them when a request reaches the library.
    pub on_request_ready: bool,
    /// Tell them when a request fails.
    pub on_request_failed: bool,
}

impl Default for Targets {
    fn default() -> Self {
        Self {
            ntfy_topic: None,
            discord: None,
            on_request_ready: true,
            on_request_failed: true,
        }
    }
}

/// A save that did not land.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
    /// The webhook could not be encrypted.
    #[error(transparent)]
    Seal(#[from] CryptoError),
}

/// The targets store.
#[derive(Clone)]
pub struct NotificationStore {
    db: AcquireDb,
    crypto: Arc<Crypto>,
}

impl NotificationStore {
    /// Targets on `db`, webhooks sealed under `crypto`.
    pub fn new(db: AcquireDb, crypto: Arc<Crypto>) -> Self {
        Self { db, crypto }
    }

    /// `user_id`'s targets; the defaults when they set none.
    ///
    /// # Errors
    ///
    /// The database failed.
    pub async fn get(&self, user_id: &str) -> Result<Targets, DbError> {
        let user_id = user_id.to_owned();
        let stored = self
            .db
            .db()
            .read("notifications.targets", move |conn| {
                conn.prepare_cached(sql::TARGETS.text())?
                    .query_row(params![user_id], |row| {
                        Ok((
                            row.get::<_, Option<String>>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, bool>(2)?,
                            row.get::<_, bool>(3)?,
                        ))
                    })
                    .optional()
                    .map_err(DbError::from)
            })
            .await?;
        let Some((topic, sealed, on_request_ready, on_request_failed)) = stored else {
            return Ok(Targets::default());
        };
        Ok(Targets {
            ntfy_topic: topic.as_deref().and_then(Topic::parse),
            discord: sealed.and_then(|sealed| self.open(&sealed)),
            on_request_ready,
            on_request_failed,
        })
    }

    /// Save `targets` as `user_id`'s.
    ///
    /// # Errors
    ///
    /// The webhook could not be sealed, or the database failed.
    pub async fn save(&self, user_id: &str, targets: &Targets) -> Result<(), SaveError> {
        let sealed = targets
            .discord
            .as_ref()
            .map(|webhook| self.crypto.encrypt(&webhook.stored()))
            .transpose()?;
        let user_id = user_id.to_owned();
        let topic = targets
            .ntfy_topic
            .as_ref()
            .map(|topic| topic.as_str().to_owned());
        let (ready, failed) = (targets.on_request_ready, targets.on_request_failed);
        let now = to_i64(self.db.now_epoch());
        self.db
            .write("notifications.save_targets", move |tx| {
                tx.execute(
                    sql::SAVE_TARGETS.text(),
                    params![user_id, topic, sealed, ready, failed, now],
                )?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    fn open(&self, sealed: &str) -> Option<Webhook> {
        let opened = self.crypto.decrypt(sealed);
        if opened.is_err() {
            tracing::warn!("a stored Discord webhook does not open; it reads as none");
        }
        Webhook::from_stored(&opened.ok()?)
    }
}
