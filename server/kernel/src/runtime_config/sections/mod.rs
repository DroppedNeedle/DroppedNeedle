//! Typed config sections without secrets (tier 2 of 2).
//!
//! Every user-editable runtime value lives in exactly one section struct
//! here (or in `secret_sections` when it holds secrets). Sections are plain
//! serde data with two hooks:
//!
//! - `validate()` runs on the save path and rejects bad submitted values
//!   with typed errors. It never heals: a save either lands or fails.
//! - `normalize()` runs on both paths and heals stored drift the way v2
//!   `__post_init__` did (unknown tier labels fall back, out-of-range
//!   optional bounds clear to `None`). Loading an old or hand-edited file
//!   never bricks the boot.
//!
//! Unknown JSON fields inside a section decode leniently (forward
//! compatibility); unknown section keys at the top level are reported by
//! `ConfigStore::unknown_top_level_keys` for boot diagnostics.

use super::error::ConfigError;

mod access;
mod acquisition;
mod appearance;
mod backups;
mod custom_cards;
mod library;
mod listening;
mod management;
mod musicbrainz;
mod personalization;
mod plugins;

pub use access::*;
pub use acquisition::*;
pub use appearance::*;
pub use backups::*;
pub use custom_cards::*;
pub use library::*;
pub use listening::*;
pub use management::*;
pub use musicbrainz::*;
pub use personalization::*;
pub use plugins::*;

/// One user-editable runtime section, stored as one settings row.
pub trait Section: Default + serde::Serialize + serde::de::DeserializeOwned {
    /// Row key, kept byte-identical to v2's config key for import fidelity.
    const KEY: &'static str;

    /// What a committed change to this section sets off.
    const EFFECTS: &'static [super::effects::Effect] = &[];

    /// Reject bad submitted values with typed errors. Secret fields are
    /// never validated here: on the save path they may hold the mask.
    fn validate(&self) -> Result<(), ConfigError> {
        Ok(())
    }

    /// Heal stored drift and apply v2 `__post_init__` sanitization. Must be
    /// infallible. Must not touch secret fields, with one exception: the
    /// AudioDB blank-to-"123" default healing (v2 does it on every
    /// construction). The store runs `normalize` before masking on reads,
    /// so the healed default still masks.
    fn normalize(&mut self) {}
}

/// Marker for sections with no secret fields. Only these may use the plain
/// `ConfigStore::save`; secret sections must go through `save_secret` (and
/// indexers/plugins through their dedicated methods), so storing a secret
/// as plaintext is a compile error rather than a code-review catch.
/// `Plugins` is not plain, on purpose: its secret-flagged values need the
/// manifest's secret-key set at save time. The impls come from the
/// section list ([`registry`](super::registry)).
pub trait PlainSection: Section {}

/// Reject `value` outside `min..=max` with a typed validation error.
pub fn check_range<T>(
    section: &'static str,
    field: &'static str,
    value: T,
    min: T,
    max: T,
) -> Result<(), ConfigError>
where
    T: PartialOrd + std::fmt::Display + Copy,
{
    if value < min || value > max {
        return Err(ConfigError::Validation {
            section,
            field,
            reason: format!("must be between {min} and {max}, got {value}"),
        });
    }
    Ok(())
}

/// `HH:MM` server-local time (`^([01]\d|2[0-3]):[0-5]\d$`), no regex crate.
#[must_use]
pub fn is_valid_hhmm(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    let digit = |index: usize| bytes[index].is_ascii_digit();
    if !(digit(0) && digit(1) && digit(3) && digit(4)) {
        return false;
    }
    let hour = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
    let minute = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
    hour <= 23 && minute <= 59
}

/// v2 URL normalization: strip, prepend `default_scheme` when schemeless,
/// normalize ASCII case on `http://`/`https://` while preserving other
/// explicit schemes so downstream origin validation rejects them, and drop
/// trailing slashes.
pub fn normalize_http_url(url: &mut String, default_scheme: &str) {
    let trimmed = url.trim();
    let mut owned = if trimmed.is_empty() {
        String::new()
    } else if let Some(colon_slash) = trimmed.find("://")
        && is_valid_uri_scheme(&trimmed[..colon_slash])
    {
        let scheme = &trimmed[..colon_slash];
        let rest = &trimmed[colon_slash..];
        if scheme.eq_ignore_ascii_case("http") {
            format!("http{rest}")
        } else if scheme.eq_ignore_ascii_case("https") {
            format!("https{rest}")
        } else {
            trimmed.to_owned()
        }
    } else {
        format!("{default_scheme}{trimmed}")
    };
    while owned.ends_with('/') && owned.len() > 1 {
        owned.pop();
    }
    *url = owned;
}

fn is_valid_uri_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Strip one pasted `/api/v1` or `/api` suffix (Prowlarr/Lidarr precedent).
pub fn strip_api_suffix(url: &mut String) {
    for suffix in ["/api/v1", "/api"] {
        if let Some(prefix) = url.strip_suffix(suffix) {
            let mut owned = prefix.to_owned();
            while owned.ends_with('/') && owned.len() > 1 {
                owned.pop();
            }
            *url = owned;
            return;
        }
    }
}

/// Keep only safe relative components (slskd subpath precedent): drop "",
/// ".", "..", and any drive/anchor, so the result can never escape the
/// mount it joins onto.
#[must_use]
pub fn sanitize_subpath(raw: &str) -> String {
    raw.split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .collect::<Vec<_>>()
        .join("/")
}

/// Absolute-container-path hygiene (slskd incomplete-mount precedent):
/// relative input or a bare "/" has no safe meaning, so it becomes "".
#[must_use]
pub fn sanitize_absolute_mount(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return String::new();
    }
    let cleaned = sanitize_subpath(trimmed);
    if cleaned.is_empty() {
        String::new()
    } else {
        format!("/{cleaned}")
    }
}

/// One typed validation failure.
fn validation(section: &'static str, field: &'static str, reason: String) -> ConfigError {
    ConfigError::Validation {
        section,
        field,
        reason,
    }
}
