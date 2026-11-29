//! Clearing stored secrets when a lost data encryption key is replaced.
//!
//! Shared between the server bootstrap check and the offline
//! `droppedneedle-tool reset-key` command.

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError, DurableLane};
use droppedneedle_kernel::runtime_config::key_check::{self, forget_sealed_settings};
use droppedneedle_kernel::runtime_config::{ConfigError, Crypto};

/// What [`forget_secrets`] cleared. Counts and setting paths only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Forgotten {
    /// Settings values emptied, as `section.field` paths.
    pub settings: Vec<String>,
    /// App passwords revoked.
    pub app_passwords: usize,
    /// Federated sign-in token sets dropped.
    pub sign_in_tokens: usize,
    /// Per-user service links deleted.
    pub connections: usize,
}

/// In one transaction, clear every value sealed under the old key and
/// store the check value of `new_key`, stamped with `clock`'s time. The
/// places cleared are the ones `runtime_config::key_check::assess`
/// probes; keep the two in step.
pub fn forget_secrets(
    db: &Db,
    new_key: &Crypto,
    clock: &dyn Clock,
) -> Result<Forgotten, ConfigError> {
    let now = clock.now_ms();
    db.write_durable(DurableLane::Foreground, "key.forget_secrets", |tx| {
        let settings = forget_sealed_settings(tx, now)?;
        let auth = crate::sqlite::forget_sealed(tx).map_err(DbError::from)?;
        key_check::record(tx, new_key, now)?;
        Ok(Forgotten {
            settings,
            app_passwords: auth.app_passwords,
            sign_in_tokens: auth.sign_in_tokens,
            connections: auth.links,
        })
    })
}
