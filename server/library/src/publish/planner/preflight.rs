//! Pre-mutation capability gates, catalog row seals, disk preflight, and preview rechecks.

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::OptionalExtension as _;

use crate::identity::ReleaseIdentity;
use crate::publish::PublishError;
use crate::scan::models::Availability;
use crate::tags::AudioFormat;

use super::{
    Capability, CommitSeal, FileFingerprint, PlanBundle, PlanItem, PlanKind, RemoveItem,
    RemoveSeal, SealedRow,
};

impl RemoveSeal {
    fn of(row: &OwnRow) -> Self {
        Self {
            root_id: row.root_id.clone(),
            relative_path: row.relative_path.clone(),
            stat_revision: row.stat_revision.clone(),
            album_id: row.album_id.clone(),
            album_revision: row.album_revision,
            album_release_group_mbid: row.album_release_group_mbid.clone(),
            album_release_mbid: row.album_release_mbid.clone(),
            mapping_revision: row.mapping_revision,
            recording_mbid: row.recording_mbid.clone(),
            release_track_mbid: row.release_track_mbid.clone(),
        }
    }
}

/// The seals of `track_ids` as their rows are now, by id. A track that is
/// not indexed has none.
pub(crate) fn removal_seals<'a>(
    conn: &rusqlite::Connection,
    track_ids: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, RemoveSeal>, PublishError> {
    Ok(own_rows(conn, track_ids)?
        .into_iter()
        .filter(|(_, row)| row.availability == Availability::Indexed)
        .map(|(id, row)| (id, RemoveSeal::of(&row)))
        .collect())
}

/// The first of `items` whose rows moved since the removal sealed them, or
/// that is no longer indexed, read on `conn`.
pub(crate) fn removal_moved<'a>(
    conn: &rusqlite::Connection,
    items: &'a [RemoveItem],
) -> Result<Option<&'a str>, PublishError> {
    let current = removal_seals(conn, items.iter().map(|item| item.track_id.as_str()))?;
    Ok(items
        .iter()
        .find(|item| current.get(&item.track_id) != Some(&item.seal))
        .map(|item| item.track_id.as_str()))
}

/// True iff any non-adopted `Audio` journal row in `rows` was left unsynced
/// (or `plan` is absent / missing that item -> fail closed).
///
/// Adopted rows (`commit_as == Some(MgmtState::Imported)`) are already freshly
/// indexed from disk and do not force a rescan.
pub(crate) fn bundle_has_unsynced_audio(
    plan: Option<&PlanBundle>,
    rows: &[crate::publish::journal::FileJournal],
) -> bool {
    let mut non_adopted_audio = rows.iter().filter(|journal| {
        journal.kind == crate::publish::journal::JournalKind::Audio
            && journal.commit_as != Some(crate::publish::journal::MgmtState::Imported)
    });
    let Some(first) = non_adopted_audio.next() else {
        return false;
    };
    let Some(plan) = plan else {
        return true;
    };
    let by_id: Option<HashMap<&str, &PlanItem>> = (plan.items.len() > 16).then(|| {
        plan.items
            .iter()
            .map(|item| (item.track_id.as_str(), item))
            .collect()
    });
    for journal in std::iter::once(first).chain(non_adopted_audio) {
        let Some(track_id) = journal.track_id.as_deref() else {
            return true;
        };
        let item = match &by_id {
            Some(map) => map.get(track_id).copied(),
            None => plan.items.iter().find(|item| item.track_id == track_id),
        };
        let Some(item) = item else {
            return true;
        };
        let tags_changed = journal.source_sha256.as_deref() != Some(journal.staged_sha256.as_str());
        if !item.syncs_stat(plan.from_match, tags_changed) {
            return true;
        }
    }
    false
}

/// True iff any non-adopted `Audio` row in `rows` currently has an empty
/// `local_tracks.stat_revision` (for example after a runtime `FileStat::read`
/// or crash-recovery `read_scan_metadata` failure invalidated the row during
/// commit).
pub(crate) fn any_audio_track_has_empty_stat(
    conn: &rusqlite::Connection,
    rows: &[crate::publish::journal::FileJournal],
) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare_cached(crate::publish::sql::TRACK_STAT_REVISION.text())?;
    for journal in rows.iter().filter(|journal| {
        journal.kind == crate::publish::journal::JournalKind::Audio
            && journal.commit_as != Some(crate::publish::journal::MgmtState::Imported)
    }) {
        let Some(track_id) = journal.track_id.as_deref() else {
            return Ok(true);
        };
        let stat: Option<crate::publish::sql::TrackStatRow> = stmt
            .query_row(
                rusqlite::params![track_id],
                crate::publish::sql::TrackStatRow::read,
            )
            .optional()?;
        if stat.is_some_and(|row| row.stat_revision.is_empty()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Load a recorded bundle's persisted `PlanBundle` JSON on `conn` when
/// `journals` contains any non-adopted `Audio` row and evaluate
/// [`bundle_has_unsynced_audio`] plus [`any_audio_track_has_empty_stat`],
/// failing closed on missing or unreadable JSON or stat lookup errors.
pub(crate) fn recorded_bundle_has_unsynced_audio(
    conn: &rusqlite::Connection,
    bundle_id: &str,
    journals: &[crate::publish::journal::FileJournal],
) -> bool {
    let has_non_adopted_audio = journals.iter().any(|journal| {
        journal.kind == crate::publish::journal::JournalKind::Audio
            && journal.commit_as != Some(crate::publish::journal::MgmtState::Imported)
    });
    if !has_non_adopted_audio {
        return false;
    }
    let plan = match crate::publish::operations::operation_json(conn, bundle_id) {
        Ok(Some(json)) => match serde_json::from_str::<PlanBundle>(&json) {
            Ok(bundle) => Some(bundle),
            Err(error) => {
                tracing::warn!(
                    %error,
                    bundle_id,
                    "recorded publish bundle unreadable; treating audio as unsynced"
                );
                None
            }
        },
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(
                %error,
                bundle_id,
                "recorded publish bundle lookup failed; treating audio as unsynced"
            );
            None
        }
    };
    if bundle_has_unsynced_audio(plan.as_ref(), journals) {
        return true;
    }
    match any_audio_track_has_empty_stat(conn, journals) {
        Ok(empty) => empty,
        Err(error) => {
            tracing::warn!(
                %error,
                bundle_id,
                "recorded publish track stat lookup failed; treating audio as unsynced"
            );
            true
        }
    }
}

/// One track's catalog rows as they are now.
struct OwnRow {
    root_id: String,
    relative_path: String,
    availability: Availability,
    stat_revision: String,
    album_id: String,
    album_revision: Option<i64>,
    album_release_group_mbid: Option<String>,
    album_release_mbid: Option<String>,
    mapping_revision: Option<i64>,
    recording_mbid: Option<String>,
    release_track_mbid: Option<String>,
}

/// The current rows of `track_ids`, by id, in one read. A track with no
/// row is absent.
fn own_rows<'a>(
    conn: &rusqlite::Connection,
    track_ids: impl Iterator<Item = &'a str>,
) -> Result<BTreeMap<String, OwnRow>, PublishError> {
    let ids = serde_json::to_string(&track_ids.collect::<Vec<_>>())?;
    let mut stmt = conn.prepare_cached(crate::publish::sql::OWN_ROWS.text())?;
    let rows = stmt.query_map([ids], |row| {
        let row = crate::publish::sql::OwnRowRead::read(row)?;
        Ok((
            row.id,
            OwnRow {
                root_id: row.root_id,
                relative_path: row.relative_path,
                availability: row.availability,
                stat_revision: row.stat_revision,
                album_id: row.local_album_id,
                album_revision: row.album_revision,
                album_release_group_mbid: row.release_group_mbid,
                album_release_mbid: row.release_mbid,
                mapping_revision: row.mapping_revision,
                recording_mbid: row.recording_mbid,
                release_track_mbid: row.release_track_mbid,
            },
        ))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        let (id, row) = row?;
        out.insert(id, row);
    }
    Ok(out)
}

/// Seal every item that moves or retags a library track (every item but
/// an adoption) against its catalog rows as they are now. A track that is
/// no longer indexed at the item's source, or whose album has no
/// MusicBrainz identity, fails the seal.
pub fn seal_rows(
    db: &droppedneedle_kernel::db::Db,
    bundle: &mut PlanBundle,
) -> Result<(), PublishError> {
    let sealing = || bundle.items.iter().filter(|item| item.adopt.is_none());
    let current = db.read_blocking("publish.seal_rows", |conn| {
        own_rows(conn, sealing().map(|item| item.track_id.as_str()))
    })?;
    for item in bundle.items.iter_mut().filter(|item| item.adopt.is_none()) {
        let changed = || {
            PublishError::Validation(
                format!("Track {} changed under the preview", item.track_id).into(),
            )
        };
        let row = current.get(&item.track_id).ok_or_else(changed)?;
        if row.root_id != item.source_root
            || row.relative_path != item.source_rel
            || row.availability != Availability::Indexed
        {
            return Err(changed());
        }
        let is_local = item
            .identity
            .release_mbid
            .starts_with(crate::management::custom::LOCAL_PREFIX);
        let album_release_group_mbid = if is_local {
            row.album_release_group_mbid.clone().unwrap_or_default()
        } else {
            row.album_release_group_mbid.clone().ok_or_else(changed)?
        };
        item.sealed = Some(SealedRow {
            album_id: row.album_id.clone(),
            stat_revision: row.stat_revision.clone(),
            album_release_group_mbid,
            album_release_mbid: row.album_release_mbid.clone(),
            recording_mbid: row.recording_mbid.clone(),
            release_track_mbid: row.release_track_mbid.clone(),
        });
    }
    Ok(())
}

/// The first of `tracks` whose rows moved since its seal, read on `conn`:
/// the publish pregate's read, or the commit's own transaction. A track
/// with no seal counts as moved.
pub(crate) fn first_moved<'a>(
    conn: &rusqlite::Connection,
    tracks: &[(&'a str, Option<&CommitSeal>)],
) -> Result<Option<&'a str>, PublishError> {
    let current = own_rows(conn, tracks.iter().map(|(id, _)| *id))?;
    for (track_id, seal) in tracks {
        let unchanged = match (seal, current.get(*track_id)) {
            (Some(seal), Some(row)) => {
                let expected_album_rev = (seal.album_identity_revision != 0)
                    .then_some(seal.album_identity_revision as i64);
                let expected_rg = (!seal.row.album_release_group_mbid.is_empty())
                    .then_some(seal.row.album_release_group_mbid.as_str());
                let mapping = (seal.mapping_revision != 0).then_some(seal.mapping_revision as i64);
                row.root_id == seal.source_root
                    && row.relative_path == seal.source_rel
                    && row.availability == Availability::Indexed
                    && row.stat_revision == seal.row.stat_revision
                    && row.album_id == seal.row.album_id
                    && row.album_revision == expected_album_rev
                    && row.album_release_group_mbid.as_deref() == expected_rg
                    && row.album_release_mbid == seal.row.album_release_mbid
                    && row.mapping_revision == mapping
                    && row.recording_mbid == seal.row.recording_mbid
                    && row.release_track_mbid == seal.row.release_track_mbid
            }
            _ => false,
        };
        if !unchanged {
            return Ok(Some(track_id));
        }
    }
    Ok(None)
}

/// Capability gate: unsupported format/field combinations hard-block
/// before mutation and are never silently half-managed.
#[derive(Debug, Clone, Default)]
pub struct CapabilityGate {
    /// Formats the staged writer can handle.
    pub writable_formats: HashSet<AudioFormat>,
    /// Formats that can embed artwork.
    pub artwork_formats: HashSet<AudioFormat>,
}

impl CapabilityGate {
    /// Production gate: every admitted format with the
    /// known artwork restriction that raw AAC cannot embed art.
    pub fn production() -> Self {
        let writable: HashSet<AudioFormat> = [
            AudioFormat::Flac,
            AudioFormat::Mp3,
            AudioFormat::Ogg,
            AudioFormat::Opus,
            AudioFormat::M4a,
            AudioFormat::Aac,
            AudioFormat::Wav,
        ]
        .into_iter()
        .collect();
        let mut artwork = writable.clone();
        artwork.remove(&AudioFormat::Aac);
        Self {
            writable_formats: writable,
            artwork_formats: artwork,
        }
    }

    /// Check one item, returning the blocker when the plan exceeds
    /// what the staged writer supports.
    pub fn check(&self, item: &PlanItem) -> Result<(), PublishError> {
        // Capabilities the staged writer cannot express yet fail
        // loudly here, never as a silent half-manage downstream.
        for capability in [Capability::Genre, Capability::Rename, Capability::Scrub] {
            if item.capabilities.contains(&capability) {
                return Err(PublishError::Capability(
                    format!(
                        "capability {} is not supported by the staged writer",
                        capability.as_str()
                    )
                    .into(),
                ));
            }
        }
        let format = item.format;
        if item.capabilities.contains(&Capability::Metadata)
            && !self.writable_formats.contains(&format)
        {
            return Err(PublishError::Capability(
                format!("format {} has no staged writer", format.as_str()).into(),
            ));
        }
        if item.capabilities.contains(&Capability::Artwork)
            && !self.artwork_formats.contains(&format)
        {
            return Err(PublishError::Capability(
                format!("format {} cannot embed artwork", format.as_str()).into(),
            ));
        }
        if item.kind == PlanKind::Move
            && item.source_root != item.dest_root
            && !item.capabilities.contains(&Capability::CrossRootMove)
        {
            return Err(PublishError::Capability(
                "cross-root move without the cross-root capability".into(),
            ));
        }
        Ok(())
    }
}

/// Staged-bytes headroom over the source size for disk preflight.
pub const STAGED_HEADROOM_BYTES: u64 = 65_536;

/// Device id and available bytes for one filesystem target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceSpace {
    /// Filesystem device id (`st_dev`), when known, so targets sharing one
    /// mount aggregate their byte demand together.
    pub device: Option<u64>,
    /// Bytes available to unprivileged writes.
    pub free: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum DeviceKey {
    Device(u64),
    Root(String),
    Path(std::path::PathBuf),
}

/// Disk preflight: the summed staged-byte estimate per filesystem device
/// (across destination roots, cross-device recycle targets, and the undo
/// blob directory) plus headroom must fit the reported free space before the
/// first byte is staged. Same-device removals and recycles are zero-copy
/// `rename(2)` operations and incur no data-byte or headroom charge.
pub struct DiskPreflight;

impl DiskPreflight {
    /// Run aggregate per-device preflight for a bundle against a space probe.
    pub fn check<P: SpaceProbe>(bundle: &PlanBundle, probe: &P) -> Result<(), PublishError> {
        // Map each device to (label_for_error, total_bytes_needed, free_bytes).
        let mut per_device: BTreeMap<DeviceKey, (String, u64, u64)> = BTreeMap::new();
        let mut add = |key_fallback: DeviceKey, label: String, space: DeviceSpace, bytes: u64| {
            if bytes == 0 {
                return;
            }
            let key = match space.device {
                Some(dev) => DeviceKey::Device(dev),
                None => key_fallback,
            };
            per_device
                .entry(key)
                .and_modify(|(_, needed, free)| {
                    *needed = needed.saturating_add(bytes);
                    *free = (*free).min(space.free);
                })
                .or_insert((label, bytes, space.free));
        };

        let mut root_cache: BTreeMap<String, DeviceSpace> = BTreeMap::new();
        let mut root_space_for = |root: &str| -> Result<DeviceSpace, PublishError> {
            if let Some(space) = root_cache.get(root) {
                return Ok(*space);
            }
            let space = probe.root_space(root)?;
            root_cache.insert(root.to_owned(), space);
            Ok(space)
        };

        // 1. Destination roots for audio items, put-backs, and added files.
        let mut per_root: BTreeMap<&str, u64> = BTreeMap::new();
        for item in bundle.items.iter() {
            *per_root.entry(item.dest_root.as_str()).or_insert(0) += item.staged_bytes_estimate;
        }
        let put_backs = bundle.put_back.iter().flat_map(|put_back| &put_back.items);
        for item in put_backs.filter(|item| !item.home_already && !item.linkable) {
            *per_root.entry(item.root_id.as_str()).or_insert(0) += item.fingerprint.size;
        }
        if let Some(added) = bundle.added.as_ref().filter(|added| added.undoes.is_none()) {
            *per_root.entry(added.file.root_id.as_str()).or_insert(0) += added.file.size;
        }
        for (root, bytes) in per_root {
            let space = root_space_for(root)?;
            add(
                DeviceKey::Root(root.to_owned()),
                root.to_owned(),
                space,
                bytes,
            );
        }

        // 2. Recycle bin target directories for replacements and removals.
        // Only charge bytes and enroll the bin's device when moving across
        // devices (or when device identity is unknown): same-device recycles
        // are zero-copy renames and must succeed even on a full disk.
        let mut per_bin: BTreeMap<(String, std::path::PathBuf), u64> = BTreeMap::new();
        for item in &bundle.items {
            if let Some(replaced) = item.replaces.as_ref()
                && let Some(parent) = std::path::Path::new(&replaced.recycle_to).parent()
            {
                *per_bin
                    .entry((item.dest_root.clone(), parent.to_path_buf()))
                    .or_insert(0) += item.fingerprint.size;
            }
            for output in &item.outputs {
                if let Some(replaced) = output.replaces.as_ref()
                    && let Some(parent) = std::path::Path::new(&replaced.recycle_to).parent()
                {
                    *per_bin
                        .entry((output.dest_root.clone(), parent.to_path_buf()))
                        .or_insert(0) += output.size;
                }
            }
        }
        if let Some(removal) = bundle.removal.as_ref() {
            for item in &removal.items {
                if let Some(file) = item.file.as_ref()
                    && let Some(parent) = std::path::Path::new(&file.recycle_to).parent()
                {
                    *per_bin
                        .entry((item.seal.root_id.clone(), parent.to_path_buf()))
                        .or_insert(0) += file.fingerprint.size;
                }
            }
            for sidecar in &removal.sidecars {
                if let Some(parent) = std::path::Path::new(&sidecar.file.recycle_to).parent() {
                    *per_bin
                        .entry((sidecar.root_id.clone(), parent.to_path_buf()))
                        .or_insert(0) += sidecar.file.fingerprint.size;
                }
            }
        }
        for ((source_root, dir), bytes) in per_bin {
            if let Some(bin_space) = probe.path_space(&dir)? {
                let source_space = root_space_for(&source_root)?;
                let same_device = matches!(
                    (source_space.device, bin_space.device),
                    (Some(src_dev), Some(bin_dev)) if src_dev == bin_dev
                );
                if !same_device {
                    add(
                        DeviceKey::Path(dir),
                        "recycle bin".to_owned(),
                        bin_space,
                        bytes,
                    );
                }
            }
        }

        // 3. Undo / before-state blob directory.
        let undo_bytes: u64 = bundle
            .items
            .iter()
            .filter(|item| item.adopt.is_none())
            .map(|item| {
                let outputs: u64 = item.outputs.iter().map(|output| output.size).sum();
                STAGED_HEADROOM_BYTES.saturating_add(outputs)
            })
            .sum();
        if undo_bytes > 0
            && let Some(undo_dir) = probe.undo_dir()
            && let Some(space) = probe.path_space(&undo_dir)?
        {
            add(
                DeviceKey::Path(undo_dir),
                "undo".to_owned(),
                space,
                undo_bytes,
            );
        }

        let headroom = probe.headroom_bytes();
        for (_, (label, needed, free)) in per_device {
            let required = needed.saturating_add(headroom);
            if free < required {
                return Err(PublishError::Space {
                    root_id: label,
                    needed: required,
                    free,
                });
            }
        }
        Ok(())
    }
}

/// Destination free-space probe, injected so tests pin exact values.
pub trait SpaceProbe {
    /// Free bytes on the filesystem holding `root_id`.
    fn free_bytes(&self, root_id: &str) -> Result<u64, PublishError>;

    /// Device id and free bytes for `root_id`. Defaults to `free_bytes` with
    /// no device grouping (for fixed-value test probes).
    fn root_space(&self, root_id: &str) -> Result<DeviceSpace, PublishError> {
        Ok(DeviceSpace {
            device: None,
            free: self.free_bytes(root_id)?,
        })
    }

    /// Device id and free bytes for an auxiliary path (recycle bin target or
    /// undo blob directory). `None` when the probe does not resolve arbitrary
    /// paths.
    fn path_space(&self, _path: &std::path::Path) -> Result<Option<DeviceSpace>, PublishError> {
        Ok(None)
    }

    /// Undo / blob directory used by the publisher, when known.
    fn undo_dir(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// Free-space headroom required above the staged byte total.
    fn headroom_bytes(&self) -> u64 {
        0
    }
}

/// Sealed preview: the immutable plan plus the token and revisions
/// Apply must recheck. Sealing never replans; Apply consumes exactly
/// what was sealed.
#[derive(Debug, Clone)]
pub struct SealedPreview {
    /// The immutable bundle.
    pub bundle: PlanBundle,
    /// Opaque token hash; confirmation must present the matching token.
    pub token_hash: String,
    /// Unix day the preview expires (exclusive).
    pub expires_day: i64,
    /// Settings revision pinned at seal time.
    pub settings_revision: u64,
}

/// Why a sealed preview no longer applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealError {
    /// A source file changed, moved, or became unreadable.
    StaleFile(String),
    /// Accepted identity or a per-track mapping changed.
    StaleIdentity(String),
    /// The effective profile, naming, or scripts changed.
    StaleProfile(String),
    /// Policy (root assignment, triggers, retention) changed.
    StalePolicy(String),
    /// Wrong confirmation token.
    BadToken,
    /// Preview expired.
    Expired,
}

/// Live state Apply rechecks the seal against.
#[derive(Debug, Clone)]
pub struct SealRecheck {
    /// Current source fingerprints by track id.
    pub fingerprints: BTreeMap<String, FileFingerprint>,
    /// Current accepted identities by track id.
    pub identities: BTreeMap<String, ReleaseIdentity>,
    /// Current override revisions by track id.
    pub overrides: BTreeMap<String, u64>,
    /// Current effective profile revision.
    pub profile_revision: u64,
    /// Current naming revision.
    pub naming_revision: u64,
    /// Current global policy revision.
    pub policy_revision: u64,
    /// Current settings revision.
    pub settings_revision: u64,
    /// Today as a unix day.
    pub today_day: i64,
    /// Presented confirmation token hash.
    pub token_hash: String,
}

impl SealedPreview {
    /// Seal a bundle with its token and settings revision.
    pub fn seal(
        bundle: PlanBundle,
        token_hash: String,
        settings_revision: u64,
        expires_day: i64,
    ) -> Self {
        Self {
            bundle,
            token_hash,
            expires_day,
            settings_revision,
        }
    }

    /// Consume the exact sealed preview, rejecting any stale
    /// file, identity, profile, or policy state first.
    pub fn recheck(&self, live: &SealRecheck) -> Result<(), SealError> {
        if live.token_hash != self.token_hash {
            return Err(SealError::BadToken);
        }
        if live.today_day >= self.expires_day {
            return Err(SealError::Expired);
        }
        if live.settings_revision != self.settings_revision
            || live.profile_revision != self.bundle.profile_revision
            || live.naming_revision != self.bundle.naming_revision
        {
            return Err(SealError::StaleProfile("profile or settings moved".into()));
        }
        if live.policy_revision != self.bundle.policy_revision {
            return Err(SealError::StalePolicy("policy revision moved".into()));
        }
        for item in self.bundle.items.iter() {
            match live.fingerprints.get(&item.track_id) {
                Some(current) if item.fingerprint.matches_live(current) => {}
                _ => {
                    return Err(SealError::StaleFile(format!(
                        "track {} changed under the preview",
                        item.track_id
                    )));
                }
            }
            match live.identities.get(&item.track_id) {
                Some(current) if *current == item.identity => {}
                _ => {
                    return Err(SealError::StaleIdentity(format!(
                        "identity for track {} changed",
                        item.track_id
                    )));
                }
            }
            match live.overrides.get(&item.track_id) {
                Some(current) if *current == item.override_revision => {}
                _ => {
                    return Err(SealError::StaleProfile(format!(
                        "override for track {} changed",
                        item.track_id
                    )));
                }
            }
        }
        Ok(())
    }
}
