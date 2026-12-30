//! Release quarantine: source-identity blocklist with 7-day TTL.
//!
//! A release that fails verification is blocklisted by source identity so
//! failover and future searches skip it; entries expire after 7 days and
//! every write prunes the expired rows so the TTL self-heal lands on disk.
//! A reason that says nothing against the source is never quarantined: the
//! backoff'd auto-retry re-grabs once the environment recovers.
//!
//! Every source journals what it fetched on the attempt's handle (soulseek
//! the peer and files, the other sources the release identity), so
//! one write path blocklists any source's failed release and one filter,
//! [`Blocklist`], keeps it out of every source's search and pick.

use std::collections::HashSet;

use super::source_tag::SourceTag;
use super::sources::SourceHandle;
use crate::reason::Reason;

/// Blocklist entry lifetime: 7 days.
pub const QUARANTINE_TTL_SECONDS: f64 = 7.0 * 24.0 * 3600.0;

/// Quarantine reasons. Mirrors the `download_quarantine.reason` CHECK.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuarantineReason {
    /// Post-download verification failed.
    VerifyFailed,
    /// File is corrupt or unreadable.
    Corrupt,
    /// Audio fingerprint does not match the candidate.
    FingerprintMismatch,
    /// Duration gate failed on a whole-release download.
    DurationMismatch,
    /// The download itself failed terminally.
    DownloadFailed,
    /// Operator blocklisted the release by hand.
    Manual,
}

droppedneedle_kernel::spelled!(QuarantineReason {
    VerifyFailed => "verify_failed",
    Corrupt => "corrupt",
    FingerprintMismatch => "fingerprint_mismatch",
    DurationMismatch => "duration_mismatch",
    DownloadFailed => "download_failed",
    Manual => "manual",
});

/// Canonicalize a soulseek identity for blocklist matching.
///
/// Backslashes and legacy 0x1F delimiters become forward slashes and the
/// `username/file` halves split on the first slash, so rows written by older
/// versions cannot evade a match.
pub fn canonical_soulseek_identity(identity: &str) -> String {
    let slashed = identity.replace(['\\', '\u{1f}'], "/");
    match slashed.split_once('/') {
        Some((user, file)) => format!(
            "{}/{}",
            user.trim().to_lowercase(),
            file.trim().to_lowercase()
        ),
        None => slashed.trim().to_lowercase(),
    }
}

/// Blocklist identities for a failed fetch, from the journaled handle.
/// Soulseek identifies by peer + filename (canonicalized, so older rows
/// cannot evade the match), one row per enqueued file; every other source
/// by the release identity the handle carries. A handle with
/// neither yields no identities and nothing is recorded.
pub fn failover_identities(handle: &SourceHandle) -> Vec<String> {
    match handle.source {
        SourceTag::Soulseek => {
            if handle.username.is_empty() {
                return Vec::new();
            }
            handle
                .filenames
                .iter()
                .filter(|file| !file.is_empty())
                .map(|file| soulseek_file_identity(&handle.username, file))
                .collect()
        }
        SourceTag::Usenet | SourceTag::Deezer | SourceTag::Plugin(_) => {
            if handle.release_identity.is_empty() {
                Vec::new()
            } else {
                vec![handle.release_identity.clone()]
            }
        }
    }
}

/// The blocklist identity of one soulseek file.
fn soulseek_file_identity(username: &str, filename: &str) -> String {
    canonical_soulseek_identity(&format!("{username}/{filename}"))
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Last folder segment of a `/`-separated Soulseek path. A bare filename with
/// no directory component yields `None`.
fn last_folder(slashed_path: &str) -> Option<String> {
    let parts: Vec<&str> = slashed_path
        .split('/')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    if slashed_path.ends_with('/') {
        parts.last().map(|segment| (*segment).to_owned())
    } else if parts.len() >= 2 {
        Some(parts[parts.len() - 2].to_owned())
    } else {
        None
    }
}

/// Display `(username, folder)` extracted from a Soulseek quarantine identity.
/// Accepts both current `user/path` rows and legacy `user\u{1f}path` rows.
pub fn soulseek_display(identity: &str) -> (Option<String>, Option<String>) {
    let slashed = identity.replace(['\\', '\u{1f}'], "/");
    match slashed.split_once('/') {
        Some((user, path)) => (non_empty(user), last_folder(path)),
        None => (None, None),
    }
}

/// Readable release name for a Usenet quarantine identity (`<title>\u{1f}<mb>`).
/// Other sources (including plugins, whose stored identities are opaque) return
/// `None`.
pub fn release_display_name(source: Option<&SourceTag>, identity: &str) -> Option<String> {
    match source {
        Some(SourceTag::Usenet) => {
            let title = identity
                .split_once('\u{1f}')
                .map_or(identity, |(title, _)| title);
            non_empty(title)
        }
        _ => None,
    }
}

/// One source's live blocklist: the filter every source runs its search
/// results and its picks through.
#[derive(Debug, Clone, Default)]
pub struct Blocklist {
    identities: HashSet<String>,
}

impl Blocklist {
    /// The rows of `live` that belong to `source`.
    pub fn for_source(source: &SourceTag, live: Vec<(String, String)>) -> Self {
        let identities = live
            .into_iter()
            .filter(|(tag, _)| *source == *tag)
            .map(|(_, identity)| match source {
                SourceTag::Soulseek => canonical_soulseek_identity(&identity),
                _ => identity,
            })
            .collect();
        Self { identities }
    }

    /// Whether the Usenet, Deezer or plugin release with this identity is
    /// blocked.
    pub fn blocks(&self, identity: &str) -> bool {
        self.identities.contains(identity)
    }

    /// Whether a soulseek peer's file is blocked.
    pub fn blocks_file(&self, username: &str, filename: &str) -> bool {
        self.blocks(&soulseek_file_identity(username, filename))
    }
}

/// Copies a landing turned down for one album, as not better than the
/// library's or as the wrong track. Unlike the blocklist they belong to
/// that album only and never expire: automatic picks for the album skip
/// them, and a manual search still lists them, marked, for a person to
/// judge.
#[derive(Debug, Clone, Default)]
pub struct RejectedCopies {
    /// `(source, identity, why)`, identities in blocklist form.
    copies: Vec<(String, String, Reason)>,
}

impl RejectedCopies {
    /// The copies behind stored attempt handles and the reason each was
    /// turned down. A handle that does not decode is logged and skipped.
    pub fn from_handles(rows: impl IntoIterator<Item = (String, Reason)>) -> Self {
        let mut copies = Vec::new();
        for (json, why) in rows {
            match serde_json::from_str::<SourceHandle>(&json) {
                Ok(handle) => {
                    let source = handle.source.to_string();
                    copies.extend(
                        failover_identities(&handle)
                            .into_iter()
                            .map(|identity| (source.clone(), identity, why)),
                    );
                }
                Err(error) => {
                    tracing::warn!(%error, "stored handle of a turned-down copy does not decode");
                }
            }
        }
        Self { copies }
    }

    /// The `(source, identity)` pairs, to add to a blocklist.
    pub fn pairs(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.copies
            .iter()
            .map(|(source, identity, _)| (source.clone(), identity.clone()))
    }

    /// Why a copy on `source` was turned down before: a Usenet or plugin
    /// release by its identity, or a Soulseek peer's folder when any of its
    /// files was.
    pub fn reason(&self, source: &str, identities: &[String]) -> Option<Reason> {
        self.copies
            .iter()
            .find(|(tag, identity, _)| tag == source && identities.contains(identity))
            .map(|(_, _, why)| *why)
    }

    /// The blocklist form of a Soulseek peer's files.
    pub fn soulseek_identities<'a>(
        username: &str,
        filenames: impl IntoIterator<Item = &'a str>,
    ) -> Vec<String> {
        filenames
            .into_iter()
            .map(|file| soulseek_file_identity(username, file))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soulseek_0x1f_identities_canonicalize_display_and_block() {
        assert_eq!(
            canonical_soulseek_identity("Alice\u{1f}Music\\Album\\01.flac"),
            "alice/music/album/01.flac"
        );
        assert_eq!(
            soulseek_display("Alice\u{1f}Music\\Album\\01.flac"),
            (Some("Alice".to_owned()), Some("Album".to_owned()))
        );
        assert_eq!(
            soulseek_display("Alice\u{1f}Music\u{1f}Album\u{1f}01.flac"),
            (Some("Alice".to_owned()), Some("Album".to_owned()))
        );
        let blocklist = Blocklist::for_source(
            &SourceTag::Soulseek,
            vec![(
                "soulseek".to_owned(),
                "alice\u{1f}Music\\Album\\01.flac".to_owned(),
            )],
        );
        assert!(blocklist.blocks_file("alice", "Music\\Album\\01.flac"));
        assert!(blocklist.blocks_file("ALICE", "Music/Album/01.flac"));
    }
}
