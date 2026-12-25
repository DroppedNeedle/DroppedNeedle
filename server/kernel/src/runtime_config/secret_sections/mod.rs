//! Typed config sections holding secrets (tier 2 of 2).
//!
//! Secret fields use [`Secret`](super::secret::Secret), so a derived `Debug`
//! can never leak them. Each section lists its secret fields through
//! [`SecretSection::secret_fields`]; the store drives masking, mask
//! resolution, and encryption generically from that list:
//!
//! - masked read: decrypt every secret, replace non-empty with the mask;
//! - raw read: decrypt every secret;
//! - save: incoming mask keeps the stored ciphertext, anything else is
//!   stripped and re-encrypted (empty stays empty).
//!
//! `validate()` never inspects secret contents (on the save path they may
//! hold the mask) and `normalize()` never touches them. Sections whose
//! validity depends on decrypted secret contents implement
//! [`SecretSection::validate_resolved`], which runs after mask resolution
//! and before the write lands.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

mod accounts;
mod advanced;
mod downloads;
mod library;
mod media_servers;
mod notifications;

pub use accounts::*;
pub use advanced::*;
pub use downloads::*;
pub use library::*;
pub use media_servers::*;
pub use notifications::*;

use crate::runtime_config::effects::Effect;
use crate::runtime_config::error::ConfigError;
use crate::runtime_config::secret::Secret;
use crate::runtime_config::sections::{
    Section, check_range, is_valid_hhmm, normalize_http_url, sanitize_absolute_mount,
    sanitize_subpath, strip_api_suffix,
};

/// How a secret field is bound to a target URL for mask-means-keep resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretBinding<'a> {
    /// Sent only to hardcoded provider host(s) or checked inbound.
    FixedHost,
    /// Sent to a caller-configured URL in this section.
    Origin {
        /// Companion URL value in this section.
        url: &'a str,
        /// Dot-separated JSON path of the URL field (e.g. `"jellyfin_url"`, `"sabnzbd.url"`).
        url_field: &'static str,
    },
}

/// One mutable secret field.
pub struct SecretField<'a> {
    /// Wire JSON field name for `ConfigError::Validation` (e.g. `"api_key"`, `"password"`).
    pub field: &'static str,
    /// The secret value (ciphertext on load, plaintext after decrypt,
    /// mask or new value on save).
    pub value: &'a mut Secret,
    /// Whether v2 strips paste whitespace for this secret. True for API
    /// keys (a stray space earns a 403); false for passwords and
    /// verbatim-saved tokens, where edge whitespace may be meaningful.
    pub strip: bool,
    /// Target origin binding enforced when a mask keeps a non-empty stored secret.
    pub binding: SecretBinding<'a>,
}

/// A [`Section`] with encrypted secret fields.
pub trait SecretSection: Section + Clone {
    /// Every secret field in struct order. Order is part of the contract:
    /// the store pairs incoming and stored fields positionally, which is
    /// why variable-length lists (indexers) do not implement this trait.
    /// A test over the section list finds every `Secret` field by type and
    /// fails when one is left out here.
    fn secret_fields(&mut self) -> Vec<SecretField<'_>>;

    /// Reject invalid combinations that depend on decrypted secret contents.
    /// Runs on the decrypted section after mask resolution
    /// (`ConfigStore::save_secret_blocking` and `update_secret_blocking`),
    /// before writing.
    fn validate_resolved(&self) -> Result<(), ConfigError> {
        Ok(())
    }
}
