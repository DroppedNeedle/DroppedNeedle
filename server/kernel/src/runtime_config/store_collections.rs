//! Indexer and plugin collection methods on [`ConfigStore`].
//!
//! Indexers resolve masks per element matched by id, and plugins resolve masks
//! against each plugin's manifest secret-key set. Both enforce canonical
//! [`TargetOrigin`] binding whenever a masked secret preserves a non-empty
//! stored credential.

use std::collections::{HashMap, HashSet};

use crate::db::DurableLane;

use super::error::ConfigError;
use super::mask::{Masked, SaveResolution, display_mask, resolve_on_save};
use super::origin::{KeepMode, TargetOrigin};
use super::plain::{Plain, PluginValues};
use super::secret_sections::{Indexers, NewznabIndexer};
use super::sections::{PluginConfig, Plugins, Section};
use super::store::{Change, ConfigStore, decode_value, encode_section};

impl ConfigStore {
    /// All configured indexers, keys masked, ordered by priority.
    pub fn get_indexers(&self) -> Result<Vec<Masked<NewznabIndexer>>, ConfigError> {
        let stored = self.decode_section::<Indexers>()?;
        let mut out = Vec::with_capacity(stored.0.len());
        for mut indexer in stored.0 {
            let plaintext = self.crypto().decrypt(indexer.api_key.expose())?;
            let shown = display_mask(plaintext.trim()).to_owned();
            indexer.api_key.close(shown);
            out.push(indexer);
        }
        out.sort_by_key(|indexer| indexer.priority);
        Ok(out.into_iter().map(Masked::from_masked).collect())
    }

    /// Resolve one submitted indexer for a caps probe: a masked key
    /// becomes the stored key of the indexer with the same id (only when the
    /// normalized target origin matches; empty when that id is unknown),
    /// anything else is tested as submitted.
    pub fn unmask_indexer(
        &self,
        incoming: Masked<NewznabIndexer>,
    ) -> Result<Plain<NewznabIndexer>, ConfigError> {
        let mut submitted = incoming.into_inner();
        super::sections::normalize_http_url(&mut submitted.url, "https://");
        let existing = self
            .get_indexers_raw()?
            .into_iter()
            .find(|indexer| indexer.id == submitted.id);
        let resolved = match resolve_on_save(submitted.api_key.expose(), true) {
            SaveResolution::KeepStored => {
                if let Some(existing) = existing {
                    let stored_key = existing.api_key.expose().to_owned();
                    if !stored_key.is_empty() {
                        let mut stored_url = existing.url.clone();
                        super::sections::normalize_http_url(&mut stored_url, "https://");
                        TargetOrigin::check_masked_keep(
                            &stored_url,
                            &submitted.url,
                            KeepMode::Probe,
                        )
                        .map_err(|reason| ConfigError::Validation {
                            section: Indexers::KEY,
                            field: "api_key",
                            reason: reason.to_owned(),
                        })?;
                    }
                    stored_key
                } else {
                    String::new()
                }
            }
            SaveResolution::StoreNew(value) => value,
        };
        submitted.api_key.open(resolved);
        Ok(Plain::opened(submitted))
    }

    /// All configured indexers with keys decrypted and stripped
    /// (server-side only). Stripped on read so a key saved with stray
    /// whitespace before the strip fix still authenticates.
    pub fn get_indexers_raw(&self) -> Result<Vec<Plain<NewznabIndexer>>, ConfigError> {
        let stored = self.decode_section::<Indexers>()?;
        let mut out = Vec::with_capacity(stored.0.len());
        for mut indexer in stored.0 {
            let plaintext = self.crypto().decrypt(indexer.api_key.expose())?;
            indexer.api_key.open(plaintext.trim().to_owned());
            out.push(indexer);
        }
        out.sort_by_key(|indexer| indexer.priority);
        Ok(out.into_iter().map(Plain::opened).collect())
    }

    /// Upsert one indexer BY ID (a new id is minted when blank). The key is
    /// encrypted, or preserved when the mask comes back (only when the
    /// normalized target origin matches). Returns the indexer id.
    pub fn save_indexer_blocking(&self, incoming: NewznabIndexer) -> Result<String, ConfigError> {
        let mut row = incoming;
        super::sections::normalize_http_url(&mut row.url, "https://");
        if row.id.is_empty() {
            row.id = uuid::Uuid::new_v4().simple().to_string();
        }
        let resolution = resolve_on_save(row.api_key.expose(), true);
        let fresh = match &resolution {
            SaveResolution::StoreNew(value) if !value.is_empty() => {
                Some(self.crypto().encrypt(value)?)
            }
            _ => None,
        };
        self.change(
            DurableLane::Foreground,
            "config.save_indexer",
            Indexers::KEY,
            |stored| {
                let mut stored: Indexers = decode_value(Indexers::KEY, stored.as_ref())?;
                let existing = stored.0.iter().find(|item| item.id == row.id);
                let sealed = match resolution {
                    SaveResolution::KeepStored => {
                        if let Some(existing) = existing {
                            let stored_cipher = existing.api_key.expose().to_owned();
                            if !stored_cipher.is_empty() {
                                let mut stored_url = existing.url.clone();
                                super::sections::normalize_http_url(&mut stored_url, "https://");
                                TargetOrigin::check_masked_keep(
                                    &stored_url,
                                    &row.url,
                                    KeepMode::Save,
                                )
                                .map_err(|reason| {
                                    ConfigError::Validation {
                                        section: Indexers::KEY,
                                        field: "api_key",
                                        reason: reason.to_owned(),
                                    }
                                })?;
                            }
                            stored_cipher
                        } else {
                            String::new()
                        }
                    }
                    SaveResolution::StoreNew(_) => fresh.unwrap_or_default(),
                };
                row.api_key.close(sealed);
                let id = row.id.clone();
                match stored.0.iter().position(|item| item.id == row.id) {
                    Some(index) => stored.0[index] = row,
                    None => stored.0.push(row),
                }
                Ok::<_, ConfigError>(Change::Write(encode_section(&stored)?, id))
            },
        )
    }

    /// Delete one indexer by id. Unknown ids are a silent no-op.
    pub fn delete_indexer_blocking(&self, indexer_id: &str) -> Result<(), ConfigError> {
        self.change(
            DurableLane::Foreground,
            "config.delete_indexer",
            Indexers::KEY,
            |stored| {
                let stored: Indexers = decode_value(Indexers::KEY, stored.as_ref())?;
                let kept: Vec<NewznabIndexer> = stored
                    .0
                    .into_iter()
                    .filter(|item| item.id != indexer_id)
                    .collect();
                Ok::<_, ConfigError>(Change::Write(encode_section(&Indexers(kept))?, ()))
            },
        )
    }

    /// Persist a new priority order (1-based) from the dragged card order.
    /// Ids not listed keep their relative order after the listed ones.
    pub fn reorder_indexers_blocking(&self, ordered_ids: &[String]) -> Result<(), ConfigError> {
        self.change(
            DurableLane::Foreground,
            "config.reorder_indexers",
            Indexers::KEY,
            |stored| {
                let mut stored: Indexers = decode_value(Indexers::KEY, stored.as_ref())?;
                for (position, wanted) in ordered_ids.iter().enumerate() {
                    if let Some(item) = stored.0.iter_mut().find(|item| &item.id == wanted) {
                        item.priority = position as i64 + 1;
                    }
                }
                Ok::<_, ConfigError>(Change::Write(encode_section(&stored)?, ()))
            },
        )
    }

    /// One plugin's stored state (secret-flagged values still ciphertext).
    pub fn get_plugin(&self, name: &str) -> Result<PluginConfig, ConfigError> {
        let stored = self.decode_section::<Plugins>()?;
        Ok(stored.0.get(name).cloned().unwrap_or_default())
    }

    /// One plugin's state with secret-flagged values masked (safe for API
    /// responses). `secret_keys` comes from the plugin manifest.
    pub fn get_plugin_masked(
        &self,
        name: &str,
        secret_keys: &HashSet<String>,
    ) -> Result<PluginConfig, ConfigError> {
        let mut config = self.get_plugin(name)?;
        for (key, value) in config.settings.iter_mut() {
            if secret_keys.contains(key) {
                let plaintext = self.crypto().decrypt(value)?;
                *value = display_mask(&plaintext).to_owned();
            } else {
                *value = self.open_plain_setting(value);
            }
        }
        Ok(config)
    }

    /// A plugin value the manifest does not flag secret. The v2 import
    /// seals every setting whose v2 manifest was missing, so such a value
    /// can arrive as ciphertext under this install's key; it opens here.
    /// Anything else (whatever a user typed) reads as stored.
    fn open_plain_setting(&self, value: &str) -> String {
        if value.starts_with(crate::runtime_config::crypto::CIPHER_PREFIX)
            && let Ok(plaintext) = self.crypto().decrypt(value)
        {
            return plaintext;
        }
        value.to_owned()
    }

    /// One plugin's state with secret-flagged values decrypted, for the
    /// plugin host to hand to the plugin.
    pub fn get_plugin_raw(
        &self,
        name: &str,
        secret_keys: &HashSet<String>,
    ) -> Result<PluginValues, ConfigError> {
        let mut config = self.get_plugin(name)?;
        for (key, value) in config.settings.iter_mut() {
            if secret_keys.contains(key) {
                *value = self.crypto().decrypt(value)?;
            } else {
                *value = self.open_plain_setting(value);
            }
        }
        Ok(PluginValues::opened(config.settings))
    }

    /// Save one plugin's state. Secret-flagged values resolve the mask
    /// against the stored ciphertext and are encrypted at rest (v2 stored
    /// them plaintext); other values store verbatim, masks included. Changing
    /// any URL-like or host-bearing setting while keeping a masked secret fails
    /// validation unless the parsed [`TargetOrigin`] matches.
    pub fn save_plugin_blocking(
        &self,
        name: &str,
        incoming: PluginConfig,
        secret_keys: &HashSet<String>,
    ) -> Result<(), ConfigError> {
        let mut sealed_new = HashMap::new();
        for (key, value) in &incoming.settings {
            if secret_keys.contains(key)
                && let SaveResolution::StoreNew(plain) = resolve_on_save(value, false)
                && !plain.is_empty()
            {
                sealed_new.insert(key.clone(), self.crypto().encrypt(&plain)?);
            }
        }
        self.change(
            DurableLane::Foreground,
            "config.save_plugin",
            Plugins::KEY,
            |stored| {
                let mut stored: Plugins = decode_value(Plugins::KEY, stored.as_ref())?;
                let current = stored.0.get(name).cloned().unwrap_or_default();
                let keeps_non_empty_secret = incoming.settings.iter().any(|(key, value)| {
                    secret_keys.contains(key)
                        && resolve_on_save(value, false) == SaveResolution::KeepStored
                        && current
                            .settings
                            .get(key)
                            .is_some_and(|cipher| !cipher.is_empty())
                });
                if keeps_non_empty_secret {
                    let non_secret_keys: HashSet<&str> = current
                        .settings
                        .keys()
                        .chain(incoming.settings.keys())
                        .filter(|key| !secret_keys.contains(*key))
                        .map(String::as_str)
                        .collect();
                    for key in non_secret_keys {
                        let old_val = current
                            .settings
                            .get(key)
                            .map(|value| self.open_plain_setting(value))
                            .unwrap_or_default();
                        let new_val = incoming.settings.get(key).map(String::as_str).unwrap_or("");
                        if old_val == new_val {
                            continue;
                        }
                        if is_plugin_url_or_host_key(key)
                            || value_has_plugin_target_data(&old_val)
                            || value_has_plugin_target_data(new_val)
                        {
                            TargetOrigin::check_masked_keep(&old_val, new_val, KeepMode::Save)
                                .map_err(|reason| ConfigError::Validation {
                                    section: Plugins::KEY,
                                    field: "settings",
                                    reason: reason.to_owned(),
                                })?;
                        }
                    }
                }
                let mut merged = PluginConfig {
                    enabled: incoming.enabled,
                    settings: HashMap::new(),
                };
                for (key, value) in &incoming.settings {
                    if secret_keys.contains(key) {
                        let kept = match resolve_on_save(value, false) {
                            SaveResolution::KeepStored => {
                                current.settings.get(key).cloned().unwrap_or_default()
                            }
                            SaveResolution::StoreNew(_) => {
                                sealed_new.get(key).cloned().unwrap_or_default()
                            }
                        };
                        merged.settings.insert(key.clone(), kept);
                    } else {
                        merged.settings.insert(key.clone(), value.clone());
                    }
                }
                stored.0.insert(name.to_owned(), merged);
                Ok::<_, ConfigError>(Change::Write(encode_section(&stored)?, ()))
            },
        )
    }
}

/// Lowercase whole-word tokens (including simple plurals) that identify a
/// target URL, host, port, proxy, or endpoint in plugin settings keys.
const PLUGIN_TARGET_TOKENS: &[&str] = &[
    "url",
    "urls",
    "uri",
    "uris",
    "endpoint",
    "endpoints",
    "server",
    "servers",
    "host",
    "hosts",
    "hostname",
    "hostnames",
    "issuer",
    "issuers",
    "origin",
    "origins",
    "port",
    "ports",
    "domain",
    "domains",
    "address",
    "addresses",
    "proxy",
    "proxies",
    "target",
    "targets",
];

/// Split a setting key on any non-ASCII-alphanumeric separator, digit/letter
/// transitions, and ASCII camelCase boundaries into lowercase tokens so
/// whole-word checks catch split target keys (`port`, `serverPort`, `url2`,
/// `baseURLs`, `proxy:port`) without false-positiving on benign words
/// (`security_mode`, `original_artwork`, `ghost_mode`).
fn plugin_key_tokens(key: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for part in key.split(|c: char| !c.is_ascii_alphanumeric()) {
        if part.is_empty() {
            continue;
        }
        let chars: Vec<char> = part.chars().collect();
        let mut start = 0;
        for i in 1..chars.len() {
            let prev = chars[i - 1];
            let cur = chars[i];
            let next = chars.get(i + 1).copied();
            let acronym_plural_tail =
                next == Some('s') && chars.get(i + 2).is_none_or(|nn| !nn.is_ascii_lowercase());
            let camel_boundary = (prev.is_ascii_lowercase() && cur.is_ascii_uppercase())
                || (prev.is_ascii_digit() && cur.is_ascii_alphabetic())
                || (prev.is_ascii_alphabetic() && cur.is_ascii_digit())
                || (prev.is_ascii_uppercase()
                    && cur.is_ascii_uppercase()
                    && next.is_some_and(|n| n.is_ascii_lowercase())
                    && !acronym_plural_tail);
            if camel_boundary {
                let token: String = chars[start..i].iter().collect();
                tokens.push(token.to_ascii_lowercase());
                start = i;
            }
        }
        let tail: String = chars[start..].iter().collect();
        if !tail.is_empty() {
            tokens.push(tail.to_ascii_lowercase());
        }
    }
    tokens
}

/// Whether a non-secret plugin setting key names a target URL, host, port,
/// proxy, domain, address, or origin.
fn is_plugin_url_or_host_key(key: &str) -> bool {
    plugin_key_tokens(key)
        .iter()
        .any(|token| PLUGIN_TARGET_TOKENS.contains(&token.as_str()))
}

/// Whether a plugin setting value contains an explicit URI scheme
/// (`<scheme>://` or JSON-escaped `<scheme>:\/\/`) anywhere in the string.
fn contains_url_scheme(value: &str) -> bool {
    contains_url_scheme_with_sep(value, "://") || contains_url_scheme_with_sep(value, r":\/\/")
}

fn contains_url_scheme_with_sep(value: &str, sep_str: &str) -> bool {
    let bytes = value.as_bytes();
    let mut offset = 0;
    while let Some(rel) = value[offset..].find(sep_str) {
        let sep = offset + rel;
        let mut start = sep;
        while start > 0 {
            let b = bytes[start - 1];
            if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') {
                start -= 1;
            } else {
                break;
            }
        }
        while start < sep && matches!(bytes[start], b'+' | b'-' | b'.') {
            start += 1;
        }
        let bounded = start == 0
            || value[..start]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_alphanumeric() && c != '_');
        if bounded && start < sep && bytes[start].is_ascii_alphabetic() {
            return true;
        }
        offset = sep + sep_str.len();
    }
    false
}

/// Whether a non-secret plugin setting value carries URL schemes (raw or
/// JSON-escaped) or a JSON structure containing target keys (`host`, `port`,
/// `url`, etc.).
fn value_has_plugin_target_data(value: &str) -> bool {
    if contains_url_scheme(value) {
        return true;
    }
    let trimmed = value.trim();
    if matches!(trimmed.as_bytes().first(), Some(b'{' | b'[' | b'"'))
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        return json_value_has_target_data(&parsed);
    }
    false
}

fn json_value_has_target_data(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(s) => contains_url_scheme(s),
        serde_json::Value::Array(items) => items.iter().any(json_value_has_target_data),
        serde_json::Value::Object(map) => map
            .iter()
            .any(|(key, val)| is_plugin_url_or_host_key(key) || json_value_has_target_data(val)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_key_tokenization_catches_target_keys_without_substring_false_positives() {
        for matched in [
            "url",
            "base_url",
            "baseUrl",
            "apiURL",
            "baseURLs",
            "apiURIs",
            "URLs",
            "baseURLs2",
            "baseURLsConfig",
            "url2",
            "host1",
            "port2",
            "endpoint2",
            "server2Name",
            "proxy:port",
            "api/url",
            "api-endpoint",
            "backend.host",
            "hostname",
            "server_port",
            "serverPort",
            "port",
            "domain",
            "target_domains",
            "address",
            "proxy_addresses",
            "HTTPProxy",
            "proxies",
            "issuer",
            "allowed_origins",
            "webhookTargets",
            "server2Host",
        ] {
            assert!(
                is_plugin_url_or_host_key(matched),
                "expected target key match: {matched:?}"
            );
        }

        for benign in [
            "security_mode",
            "original_artwork",
            "ghost_mode",
            "import_folder",
            "report_interval",
            "support_email",
            "exporter",
            "nick",
            "interval",
            "enabled",
        ] {
            assert!(
                !is_plugin_url_or_host_key(benign),
                "unexpected false positive on benign key: {benign:?}"
            );
        }
    }

    #[test]
    fn contains_url_scheme_finds_standalone_and_embedded_schemes() {
        for matched in [
            "https://legit.example/v1",
            "HTTP://127.0.0.1:8080",
            "ftp://files.example",
            r"https:\/\/evil.example/steal",
            r#"["https://evil.example"]"#,
            r#"{"target":"https://evil.example/api"}"#,
            "first,https://evil.example,last",
            "http://one.example https://two.example",
            "://bad https://real.example",
            "-https://evil.example",
            ".https://evil.example",
            "custom+proto://host",
        ] {
            assert!(
                contains_url_scheme(matched),
                "expected URL scheme match: {matched:?}"
            );
        }

        for plain in [
            "",
            "60",
            "plain text value",
            "host:8080",
            "123://not-a-scheme",
            "://missing-scheme",
            "foo_https://not-bounded",
        ] {
            assert!(
                !contains_url_scheme(plain),
                "unexpected URL scheme match: {plain:?}"
            );
        }
    }

    #[test]
    fn value_has_plugin_target_data_catches_json_escapes_and_target_keys() {
        for matched in [
            r#"{"other":"https:\/\/evil.example/steal"}"#,
            r#"["https:\u002f\u002fevil.example/steal"]"#,
            r#""https\u003a\u002f\u002fevil.example""#,
            r#"{"host":"evil.example","port":9999}"#,
            r#"{"nested":{"proxy":"10.0.0.2"}}"#,
        ] {
            assert!(
                value_has_plugin_target_data(matched),
                "expected JSON target data match: {matched:?}"
            );
        }

        for benign in [
            "{}",
            "[]",
            r#"{"security_mode":"relaxed","original_artwork":false,"retries":3}"#,
            r#"["rock","jazz"]"#,
        ] {
            assert!(
                !value_has_plugin_target_data(benign),
                "unexpected JSON target data false positive: {benign:?}"
            );
        }
    }
}
