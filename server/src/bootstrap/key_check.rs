//! The data key at start, and the reset that forgets what a lost key sealed.

use std::path::Path;
use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::runtime_config::key_check::{KeyCheck, enforce};
use droppedneedle_kernel::runtime_config::{ConfigError, Crypto};

use super::BootError;
use super::data_dirs::key_refusal;

pub use droppedneedle_auth::key_reset::{Forgotten, forget_secrets};

/// Check the key against the database, recording its check value on the
/// first start that has none. Runs after the settings open, so after the
/// one-time `config.json` copy.
pub(super) async fn verify(
    db: &Db,
    crypto: &Arc<Crypto>,
    clock: &Arc<dyn Clock>,
    config_dir: &Path,
    db_path: &Path,
) -> Result<(), BootError> {
    let outcome = super::wait_out_busy("key check", ConfigError::is_busy, || {
        let (db, crypto, clock) = (db.clone(), crypto.clone(), clock.clone());
        async move {
            tokio::task::spawn_blocking(move || enforce(&db, &crypto, clock.as_ref()))
                .await
                .map_err(|error| ConfigError::Database(error.to_string()))?
        }
    })
    .await?;
    match outcome {
        KeyCheck::Mismatch => Err(BootError::DataDir(key_refusal(config_dir, db_path, false))),
        KeyCheck::Matches | KeyCheck::Recorded => Ok(()),
    }
}
