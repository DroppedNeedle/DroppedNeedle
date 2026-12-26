//! Management planner: bounded plans plus the sealed preview.
//!
//! Planning pins everything Apply needs: per-file source stat and
//! content hashes, the desired metadata, capability results, exact
//! destination collision keys, the settings and policy revisions, and
//! each moved track's catalog rows (see [`seal_rows`]). Planning never
//! mutates library files; it only writes management metadata,
//! content-addressed blobs, plan rows, and operation state.
//!
//! Manual Apply consumes the exact sealed preview and rejects stale
//! file, identity, profile, or policy state. Automatic work additionally
//! requires an enabled root, an enabled trigger, an accepted exact
//! MusicBrainz release, and a full track mapping.

use crate::identity::ReleaseIdentity;
use rusqlite::OptionalExtension as _;
use std::collections::{BTreeMap, HashMap, HashSet};

use super::paths::{CollisionKey, FileStat, Sandbox, collision_key};
use super::tags_seam::{TagDocument, TagUpdates};
use super::{FolderCase, PublishError};
use crate::scan::models::Availability;
use crate::tags::AudioFormat;

/// Content fingerprint pinned on a plan item.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileFingerprint {
    /// Byte length at plan time.
    pub size: u64,
    /// SHA-256 of the file bytes at plan time, or empty when full-file
    /// hashing was deferred to apply under [`Self::stat`].
    pub sha256: String,
    /// Regular-file identity (`dev`, `ino`, `size`, `mtime_ns`, `ctime_ns`)
    /// pinned at plan time when full-file hashing is deferred to apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stat: Option<FileStat>,
}

impl FileFingerprint {
    /// Whether `live` matches this pinned fingerprint.
    ///
    /// Fails closed if `live.sha256` is empty. When `self.sha256` is present,
    /// compares `(size, sha256)` so legacy previews and stat-free fingerprints
    /// keep matching. When `self.sha256` is empty (deferred hashing), requires
    /// both `self.stat` and `live.stat` to be present and equal alongside `size`.
    pub fn matches_live(&self, live: &Self) -> bool {
        if live.sha256.is_empty() {
            return false;
        }
        if !self.sha256.is_empty() {
            live.size == self.size && live.sha256 == self.sha256
        } else {
            match (self.stat, live.stat) {
                (Some(expected), Some(actual)) => actual == expected && live.size == self.size,
                _ => false,
            }
        }
    }
}

/// One independently toggleable management capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Capability {
    /// Write managed metadata tags.
    Metadata,
    /// Write normalized genres.
    Genre,
    /// Embed or replace artwork.
    Artwork,
    /// Rename within the same directory.
    Rename,
    /// Move within the same root.
    SameRootMove,
    /// Manual cross-root move to an explicit destination root.
    CrossRootMove,
    /// Move recognized sidecars with their album.
    Sidecars,
    /// Full scrub of unmanaged tags (advanced, off by default).
    Scrub,
}

impl Capability {
    /// Stable lowercase name for gate messages.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::Genre => "genre",
            Self::Artwork => "artwork",
            Self::Rename => "rename",
            Self::SameRootMove => "same_root_move",
            Self::CrossRootMove => "cross_root_move",
            Self::Sidecars => "sidecars",
            Self::Scrub => "scrub",
        }
    }
}

/// What the plan wants for one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PlanKind {
    /// Retag in place; the original is retained under a hidden backup
    /// across the publish/catalog window.
    SamePath,
    /// Publish to a new destination while retaining the source until
    /// after catalog commit.
    Move,
}

/// One planned file inside an album bundle.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PlanItem {
    /// Stable local track id.
    pub track_id: String,
    /// Source root and relative path.
    pub source_root: String,
    pub source_rel: String,
    /// Destination root and relative path.
    pub dest_root: String,
    pub dest_rel: String,
    /// Same-path write or move.
    pub kind: PlanKind,
    /// Source bytes pinned at plan time.
    pub fingerprint: FileFingerprint,
    /// Accepted identity pinned at plan time.
    pub identity: ReleaseIdentity,
    /// Override revision pinned at plan time.
    pub override_revision: u64,
    /// Capabilities this item exercises.
    pub capabilities: Vec<Capability>,
    /// Audio container. WMA has no reader, so no plan names it.
    pub format: AudioFormat,
    /// Managed-field updates for the staged writer.
    pub managed_updates: TagUpdates,
    /// Sidecars rebased to the destination directory.
    pub sidecars: Vec<SidecarPlan>,
    /// Estimated staged bytes for disk preflight.
    pub staged_bytes_estimate: u64,
    /// The file comes from outside the library (a finished download):
    /// the catalog commit adds its track instead of moving an existing
    /// one, and nothing is snapshotted for undo or baseline.
    #[serde(default)]
    pub adopt: Option<Adoption>,
    /// The file standing at the destination that this one replaces (a
    /// duplicate resolution that keeps the new copy). It is set aside
    /// under the journal like a same-path original, and moves to the
    /// recycle bin only after the bundle commits.
    #[serde(default)]
    pub replaces: Option<Replacement>,
    /// Files this item writes that come from no source file: a cover
    /// image or a lyrics file. Their bytes wait in the blob store; each
    /// one lands on an empty path, or on the one file it names in
    /// [`GeneratedOutput::replaces`].
    #[serde(default)]
    pub outputs: Vec<GeneratedOutput>,
    /// Files an earlier run generated that undo takes away: each is set
    /// aside under the journal and deleted only after the commit, and only
    /// while it still holds the bytes that run wrote.
    #[serde(default)]
    pub removals: Vec<GeneratedOutput>,
    /// The catalog rows the item was sealed against. Every item but an
    /// adoption has one by the time it publishes; one without is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<SealedRow>,
    /// Exact stat revision (`"{size}:{mtime_ns}"`) of the live source file
    /// verified by `Publisher::publish_recorded` before staging and re-checked
    /// against the opened fd in `prepare()`. `None` for adopted items,
    /// pre-upgrade persisted bundles, or sources caught as a same-size/
    /// same-tick edit (always fails closed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_stat_revision: Option<String>,
    /// Heal structural tag/container defects before applying edits, capturing
    /// a verified header-only raw undo blob.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub normalize_tags: bool,
    /// Reconstruct exact original bytes from a captured header-only raw undo
    /// blob instead of replaying semantic tag edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_header_restore: Option<RawHeaderRestore>,
}

/// Header-only raw restore instruction attached to Undo / Baseline Restore items.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RawHeaderRestore {
    pub snapshot: crate::tags::save::RawHeaderSnapshot,
    /// Exact SHA-256 of the original file before normalization, verified after
    /// reconstruction before replacing the temp file.
    pub expected_source_sha256: String,
}

/// A file generated from no source (see [`PlanItem::outputs`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GeneratedOutput {
    pub dest_root: String,
    pub dest_rel: String,
    /// The bytes, and their key in the blob store.
    pub sha256: String,
    pub size: u64,
    pub kind: OutputKind,
    /// The file at the destination this one replaces (a cover the
    /// archive's front for the album's edition replaces, or that cover
    /// when Undo brings the old one back): set aside under the journal,
    /// recycled after the commit, put back if the publish unwinds. Its
    /// bytes are kept for undo. No track goes with it. The bin entry is
    /// chosen at apply; a plan that still names none is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<Replacement>,
    /// A file Undo or "Restore originals" brings back: the person's own,
    /// so it is not recorded as one Library Management made, and a later
    /// restore never takes it away.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub put_back: bool,
}

/// What a generated file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputKind {
    /// A cover image beside the album.
    Artwork,
    /// An `.lrc` beside the track.
    Lyrics,
}

droppedneedle_kernel::spelled!(OutputKind {
    Artwork => "artwork",
    Lyrics => "lyrics",
});

/// A file a plan item replaces at its destination.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Replacement {
    /// The bytes the replaced file must still hold.
    pub sha256: String,
    /// Its library track, retired (marked missing) in the commit.
    pub track_id: Option<String>,
    /// Absolute path in the recycle bin it moves to after commit.
    pub recycle_to: String,
}

/// How a file brought into the library is indexed: the root policy that
/// covers its destination (as a scan would apply it), and where it came
/// from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Adoption {
    pub policy: crate::scan::models::EffectivePolicy,
    pub policy_revision: String,
    /// The download task that brought the file.
    pub download_task_id: Option<String>,
    /// Where the file was downloaded to.
    pub source_path: Option<String>,
    /// How the file came in: `download` (a finished download) or `drop`
    /// (files a person uploaded). Bundles journaled before drop imports
    /// existed read as downloads.
    #[serde(default = "Adoption::download_source")]
    pub ingest_source: String,
    /// The library album the file was fetched for. With one, the file
    /// joins that album instead of being filed by its tags, and a row at
    /// its destination that the plan did not adopt gives up its path.
    #[serde(default)]
    pub join: Option<AlbumJoin>,
    /// The release track the file is on the join's release, when the
    /// import's release is that release: what places it on the album's
    /// edition.
    #[serde(default)]
    pub track: Option<JoinedTrack>,
    /// A song's file from another edition of the album: the seal leaves
    /// the album's identity and match flag alone, as for a joined file.
    /// Written only when true, so a bundle stored before the field writes
    /// back unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub set_aside: bool,
    /// The people whose libraries the album the file lands on joins: an
    /// upload's uploader, or whoever a held import is for. A download's
    /// requesters land when its task settles instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holders: Vec<crate::holdings::Holder>,
    /// What the placement read of the joined copy's folder. The commit
    /// refuses the bundle when the copy has moved since; a resumed commit
    /// has none and finishes.
    #[serde(skip)]
    pub copy_seal: Option<CopySeal>,
}

/// The joined copy's folder as a placement read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopySeal {
    pub disc: u32,
    /// The library folder and the folder in it.
    pub folder: Option<(String, String)>,
}

/// The album files fetched for a library copy join. The commit follows
/// it to the album it was merged into, and the files join it while it
/// names `release_mbid` (placed on its edition) or another release of
/// `release_group_mbid` (not placed). Otherwise they are filed by their
/// tags.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AlbumJoin {
    pub album_id: String,
    /// The album's release as its identity row named it when the fetch
    /// was planned.
    pub release_mbid: String,
    /// The release group of the release the files were matched to.
    pub release_group_mbid: String,
    /// Chosen by import planning for the copy on the import's own release:
    /// the commit refuses it once that copy no longer names the release.
    #[serde(default)]
    pub exact: bool,
}

/// Where an imported file sits on its release.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JoinedTrack {
    pub recording_mbid: String,
    pub release_track_mbid: String,
    pub disc: u32,
    pub position: u32,
    /// The track of the album the file replaces as another version of its
    /// release track: what people made on it moves to the new file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<String>,
}

impl Adoption {
    /// What a resumed commit knows: the policy, join and track the bundle
    /// journaled for the file (`journaled`, automatic when it holds none),
    /// and the provenance the import recorded next to its staged copies,
    /// whose join and track stand in only where the journal has none.
    pub fn recovered(
        journaled: Option<&Adoption>,
        download_task_id: Option<String>,
        source_path: Option<String>,
        ingest_source: String,
        join: Option<AlbumJoin>,
        track: Option<JoinedTrack>,
        set_aside: bool,
    ) -> Self {
        Self {
            policy: journaled.map_or(crate::scan::models::EffectivePolicy::Automatic, |adopt| {
                adopt.policy
            }),
            policy_revision: journaled
                .map(|adopt| adopt.policy_revision.clone())
                .unwrap_or_default(),
            download_task_id,
            source_path,
            ingest_source,
            join: journaled.and_then(|adopt| adopt.join.clone()).or(join),
            track: journaled.and_then(|adopt| adopt.track.clone()).or(track),
            set_aside: journaled.is_some_and(|adopt| adopt.set_aside) || set_aside,
            holders: journaled
                .map(|adopt| adopt.holders.clone())
                .unwrap_or_default(),
            copy_seal: None,
        }
    }

    /// The ingest source of a finished download.
    pub fn download_source() -> String {
        "download".to_owned()
    }
}

/// One sidecar travelling with its album.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SidecarPlan {
    /// Source root and relative path.
    pub source_root: String,
    pub source_rel: String,
    /// Destination root and relative path.
    pub dest_root: String,
    pub dest_rel: String,
    /// Source bytes pinned at plan time.
    pub fingerprint: FileFingerprint,
    /// Rewritten bytes in the blob store (for `.m3u`/`.m3u8` playlists
    /// whose relative entries were updated for moved tracks, or lossless
    /// Undo/Baseline Restore putting back exact original bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewritten: Option<FileFingerprint>,
}

/// One complete album bundle: the atomic planning and publish unit.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PlanBundle {
    /// Stable bundle id.
    pub id: String,
    /// Files in the bundle.
    pub items: Vec<PlanItem>,
    /// Effective profile revision pinned at plan time.
    pub profile_revision: u64,
    /// Naming script revision pinned at plan time.
    pub naming_revision: u64,
    /// Global typed-library policy revision.
    pub policy_revision: u64,
    /// Library files this bundle takes away to the recycle bin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removal: Option<Removal>,
    /// Removed files this bundle puts back. A bundle that carries one
    /// carries nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub put_back: Option<PutBack>,
    /// One file added with no track behind it, with who added it, or its
    /// undo. A bundle that carries one carries nothing else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<super::add::Added>,
    /// A profile run wrote the bundle from the album's match, over files as
    /// the last scan read them (not a tag edit, an Undo or a restore): its
    /// commit records each placed file's stat, so the scan that reads the
    /// files back does not identify the album again. False on every other
    /// bundle and on bundles recorded before it was kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub from_match: bool,
    /// True when this bundle is an Undo apply so audio rows commit with
    /// `MgmtState::Undone` instead of `MgmtState::Managed`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub commit_as_undone: bool,
}

/// A removal's undo: files one removal took to the recycle bin, going
/// back where they were.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PutBack {
    /// The removal's bundle, whose rows say where each file was and is.
    /// Its undo record carries the same id.
    pub removal_bundle: String,
    pub album_id: String,
    /// The account the put-back action names, when a person asked.
    pub actor: Option<String>,
    pub items: Vec<PutBackItem>,
    /// Root-relative paths of removed files that are not coming back:
    /// their copy is gone, or no longer holds the removed bytes.
    pub missing: Vec<String>,
}

/// One removed file going home.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PutBackItem {
    /// `None` for a sidecar that went with the tracks: it comes home the
    /// same way, and no track is listed for it.
    pub track_id: Option<String>,
    /// Where the file was: the removal row's place.
    pub root_id: String,
    pub relative_path: String,
    /// Where the track row is now: its old path, or the hidden name it
    /// gave the path up for while another file stood there.
    pub track_rel: String,
    /// The copy the file comes back from, absolute.
    pub copy: String,
    pub copy_in: CopyIn,
    /// The removed bytes.
    pub fingerprint: FileFingerprint,
    /// The copy's identity when the plan checked it.
    pub copy_stat: super::paths::FileStat,
    /// How the file is indexed once home.
    pub policy: crate::scan::models::EffectivePolicy,
    pub policy_revision: String,
    /// The file is home already (someone put it back by hand): nothing is
    /// copied or deleted, and the commit only lists its track again.
    #[serde(default)]
    pub home_already: bool,
    /// The copy is on the disk of home's folder and holds the removed
    /// bytes, so it is linked home and needs no free space there.
    #[serde(default)]
    pub linkable: bool,
    /// The removal's journal row for this file, marked once its copy has
    /// left the bin. Empty in a plan recorded before rows were named here.
    #[serde(default)]
    pub removal_row: String,
}

/// Where a removed file's copy is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CopyIn {
    /// An entry of one of the session's bins. Deleted once home.
    Bin,
    /// An entry of a bin that is no longer set. Copied home, never
    /// deleted.
    OldBin,
    /// The removal's hidden name beside home, its move into the bin still
    /// pending. Deleted once home.
    Aside,
}

/// Tracks a bundle takes out of the library, with their files.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Removal {
    /// The catalog actions' reason code.
    pub reason_code: String,
    /// The account the catalog actions name, when a person asked.
    pub actor: Option<String>,
    pub items: Vec<RemoveItem>,
    /// Files that go with the tracks: each track's own lyrics, and the
    /// art, cue sheets and logs of a folder no music is left in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sidecars: Vec<RemoveSidecar>,
    /// The undo record, written in the commit when a file moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<UndoRecord>,
    /// The removed album's clean-up outside the library, queued as an
    /// [`ALBUM_REMOVED`] job in the commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_removed: Option<AlbumRemoved>,
    /// The rows the removal was asked against, checked again in the
    /// commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<super::remove::Guard>,
}

/// The job kind a removed album's clean-up outside the library runs as:
/// its downloads stop retrying, its held files go and its wanted watch
/// stops or looks again. Queued in the removal's own commit.
pub const ALBUM_REMOVED: droppedneedle_kernel::jobs::queue::JobKind =
    droppedneedle_kernel::jobs::queue::JobKind::new("library.album_removed");

/// What a removed album's clean-up needs, recorded with the removal.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AlbumRemoved {
    pub release_group_mbid: String,
    /// The album row removed, whose holders wait for a replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_album_id: Option<String>,
    /// Stop the album's wanted watch; otherwise a fulfilled watch looks
    /// for a replacement again.
    pub stop_wanted: bool,
}

/// An [`ALBUM_REMOVED`] job's payload.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AlbumRemovedJob {
    pub release_group_mbid: String,
    /// The album row removed (none in a job queued before it was kept).
    #[serde(default)]
    pub local_album_id: Option<String>,
    pub stop_wanted: bool,
    /// When the removal committed, unix seconds. The clean-up touches only
    /// rows stamped at or before it, so a request made since is left alone.
    pub removed_at: f64,
}

impl AlbumRemovedJob {
    /// Queue the clean-up of `removed` on the removal's transaction, keyed
    /// by the removal's own id, so it commits with the removal or not at
    /// all.
    pub(crate) fn enqueue(
        tx: &rusqlite::Transaction<'_>,
        jobs: &droppedneedle_kernel::jobs::queue::JobQueue,
        removal_id: &str,
        removed: &AlbumRemoved,
        removed_at: f64,
    ) -> Result<(), droppedneedle_kernel::jobs::queue::JobError> {
        let job = Self {
            release_group_mbid: removed.release_group_mbid.clone(),
            local_album_id: removed.local_album_id.clone(),
            stop_wanted: removed.stop_wanted,
            removed_at,
        };
        jobs.enqueue(tx, ALBUM_REMOVED, removal_id, &job)
            .map(|_| ())
    }
}

/// One track a removal marks missing, and its file when it has one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoveItem {
    pub track_id: String,
    /// The track's rows as the removal found them.
    pub seal: RemoveSeal,
    /// `None` when there was no file to move (it was already gone).
    pub file: Option<RemoveFile>,
}

/// A sidecar a removal takes to the recycle bin with its tracks.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoveSidecar {
    pub root_id: String,
    pub relative_path: String,
    /// The folder (relative to the library folder) the sidecar goes with,
    /// when it goes because no music is left there: the commit refuses the
    /// removal when a track is listed under that folder again. `None` for
    /// a track's own sidecar, which goes with its track whatever else is
    /// there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emptied_folder: Option<String>,
    pub file: RemoveFile,
}

/// A file a removal moves to the recycle bin.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoveFile {
    /// Where it was, absolute, for the extras' undo record.
    pub path: String,
    /// Its bytes when the removal read them.
    pub fingerprint: FileFingerprint,
    /// Its identity when they were read.
    pub stat: super::paths::FileStat,
    /// Its recycle bin entry, absolute.
    pub recycle_to: String,
}

/// A track's own rows as a removal found them, absent identity included.
/// The commit refuses the removal when any of them moved.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoveSeal {
    pub root_id: String,
    pub relative_path: String,
    pub stat_revision: String,
    pub album_id: String,
    pub album_revision: Option<i64>,
    pub album_release_group_mbid: Option<String>,
    pub album_release_mbid: Option<String>,
    pub mapping_revision: Option<i64>,
    pub recording_mbid: Option<String>,
    pub release_track_mbid: Option<String>,
}

/// The undo record a removal a person asked for writes with its commit,
/// under the removal's own bundle id, so Put back finds it from the
/// album's page.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UndoRecord {
    /// The album the removal is listed on.
    pub album_id: String,
}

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

/// The catalog rows a moved or retagged item was sealed against, beside
/// what [`PlanItem`] already pins (its source place and identity
/// revisions). The identity values are the album identity row's and the
/// track mapping row's as the seal read them; the mapping values are
/// `None` when the track has no mapping row.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SealedRow {
    pub album_id: String,
    pub stat_revision: String,
    pub album_release_group_mbid: String,
    pub album_release_mbid: Option<String>,
    pub recording_mbid: Option<String>,
    pub release_track_mbid: Option<String>,
}

/// Everything a commit checks one sealed track's rows against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSeal {
    pub source_root: String,
    pub source_rel: String,
    pub album_identity_revision: u64,
    pub mapping_revision: u64,
    pub row: SealedRow,
}

impl PlanItem {
    /// The before-state to store for this item, from `read`, its file's tags
    /// as they are now. An undo or a restore that writes no tags, or only
    /// the stored header, goes on when they cannot be read: nothing depends
    /// on them. Any other run stops: an empty first before-state would make
    /// a later "Restore originals" clear the file's tags.
    pub(crate) fn before_state<E>(
        &self,
        read: Result<TagDocument, E>,
        restoring: bool,
    ) -> Result<TagDocument, E> {
        let unneeded = self.raw_header_restore.is_some() || self.managed_updates.is_empty();
        read.or_else(|error| {
            if restoring && unneeded {
                Ok(TagDocument::empty())
            } else {
                Err(error)
            }
        })
    }

    /// What the commit checks this item against; `None` for an adoption,
    /// or an item that was never sealed (which the check refuses).
    pub fn commit_seal(&self) -> Option<CommitSeal> {
        let row = self.sealed.clone()?;
        Some(CommitSeal {
            source_root: self.source_root.clone(),
            source_rel: self.source_rel.clone(),
            album_identity_revision: self.identity.album_identity_revision,
            mapping_revision: self.identity.mapping_revision,
            row,
        })
    }

    /// True iff this non-adopted item's live source stat at publish time
    /// matched the catalog's sealed `stat_revision` (`S2 == S1`).
    ///
    /// Fails closed on adopted items, missing seals, empty/invalidated seals,
    /// external edits (`S2 != S1`), legacy non-exact float strings, and
    /// pre-upgrade `bundle_json` rows missing `source_stat_revision`.
    pub fn source_stat_matches_scanned(&self) -> bool {
        self.adopt.is_none()
            && self.sealed.as_ref().is_some_and(|sealed| {
                !sealed.stat_revision.is_empty()
                    && self.source_stat_revision.as_deref() == Some(sealed.stat_revision.as_str())
            })
    }

    /// True iff committing this non-adopted track may advance
    /// `local_tracks.stat_revision` to `S3` without requiring a follow-up scan.
    pub fn syncs_stat(&self, from_match: bool, tags_changed: bool) -> bool {
        self.source_stat_matches_scanned() && (!tags_changed || from_match)
    }
}

/// True iff any non-adopted `Audio` journal row in `rows` was left unsynced
/// (or `plan` is absent / missing that item -> fail closed).
///
/// Adopted rows (`commit_as == Some(MgmtState::Imported)`) are already freshly
/// indexed from disk and do not force a rescan.
pub(crate) fn bundle_has_unsynced_audio(
    plan: Option<&PlanBundle>,
    rows: &[super::journal::FileJournal],
) -> bool {
    let mut non_adopted_audio = rows.iter().filter(|journal| {
        journal.kind == super::journal::JournalKind::Audio
            && journal.commit_as != Some(super::journal::MgmtState::Imported)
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
    rows: &[super::journal::FileJournal],
) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare_cached(super::sql::TRACK_STAT_REVISION.text())?;
    for journal in rows.iter().filter(|journal| {
        journal.kind == super::journal::JournalKind::Audio
            && journal.commit_as != Some(super::journal::MgmtState::Imported)
    }) {
        let Some(track_id) = journal.track_id.as_deref() else {
            return Ok(true);
        };
        let stat: Option<super::sql::TrackStatRow> = stmt
            .query_row(rusqlite::params![track_id], super::sql::TrackStatRow::read)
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
    journals: &[super::journal::FileJournal],
) -> bool {
    let has_non_adopted_audio = journals.iter().any(|journal| {
        journal.kind == super::journal::JournalKind::Audio
            && journal.commit_as != Some(super::journal::MgmtState::Imported)
    });
    if !has_non_adopted_audio {
        return false;
    }
    let plan = match super::operations::operation_json(conn, bundle_id) {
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
    let mut stmt = conn.prepare_cached(super::sql::OWN_ROWS.text())?;
    let rows = stmt.query_map([ids], |row| {
        let row = super::sql::OwnRowRead::read(row)?;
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

/// Collision evidence for one blocked destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollisionEvidence {
    /// What collided: audio, sidecar, or artwork.
    pub subject: String,
    /// Root and relative path of the occupied destination.
    pub root_id: String,
    pub rel_path: String,
    /// Whether the occupier holds identical bytes. Evidence and label
    /// only: identical occupancy is still never overwritten.
    pub identical_bytes: bool,
    /// For a folded ancestor folder clash, both conflicting relative prefixes.
    pub folder: Option<FolderCase>,
}

/// Collision gate: no occupied destination is ever overwritten, even
/// when the bytes look identical. The gate reports exact, folded,
/// and in-bundle collisions as explicit evidence.
pub struct CollisionGate;

/// Live filesystem paths freed by moving/removing files in a bundle.
pub struct FreedSet {
    pub paths: HashSet<std::path::PathBuf>,
}

impl FreedSet {
    /// True when `path` is itself in `paths` or aliases the same inode on a
    /// case-insensitive filesystem, without masking a distinct file that only
    /// shares a case-folded name on a case-sensitive filesystem.
    fn contains_path(&self, path: &std::path::Path) -> bool {
        self.paths.contains(path)
            || self
                .paths
                .iter()
                .any(|freed| super::paths::same_file(freed, path))
    }
}

impl CollisionGate {
    /// Collect all live paths freed by removals, moving audio items, moving
    /// sidecars, and generated-file deletions across `items` and an optional
    /// `removal`.
    pub fn collect_freed(
        sandbox: &Sandbox,
        items: &[PlanItem],
        removal: Option<&Removal>,
    ) -> FreedSet {
        let mut paths = HashSet::new();
        if let Some(removal) = removal {
            for item in removal.items.iter().filter(|item| item.file.is_some()) {
                if let Ok(path) =
                    sandbox.resolve_removal(&item.seal.root_id, &item.seal.relative_path)
                {
                    paths.insert(path);
                }
            }
            for sidecar in &removal.sidecars {
                if let Ok(path) = sandbox.resolve_removal(&sidecar.root_id, &sidecar.relative_path)
                {
                    paths.insert(path);
                }
            }
        }
        for item in items {
            if item.kind == PlanKind::Move
                && (item.source_root != item.dest_root || item.source_rel != item.dest_rel)
                && let Ok(path) = sandbox.resolve_no_symlink(&item.source_root, &item.source_rel)
            {
                paths.insert(path);
            }
            for sidecar in &item.sidecars {
                if (sidecar.source_root != sidecar.dest_root
                    || sidecar.source_rel != sidecar.dest_rel)
                    && let Ok(path) =
                        sandbox.resolve_no_symlink(&sidecar.source_root, &sidecar.source_rel)
                {
                    paths.insert(path);
                }
            }
            for rem in &item.removals {
                if let Ok(path) = sandbox.resolve_no_symlink(&rem.dest_root, &rem.dest_rel) {
                    paths.insert(path);
                }
            }
        }
        FreedSet { paths }
    }

    /// Check one item against the live filesystem view given a bundle-wide
    /// `freed` set (for per-item attribution in management planning).
    pub fn check_item_with_freed(
        sandbox: &Sandbox,
        item: &PlanItem,
        freed: &FreedSet,
    ) -> Result<(), PublishError> {
        let mut seen: HashSet<CollisionKey> = HashSet::new();
        let mut blockers: Vec<CollisionEvidence> = Vec::new();
        Self::check_item(sandbox, freed, &mut seen, &mut blockers, item)?;
        Self::finish(blockers)
    }

    /// Check every audio and sidecar destination in a bundle against
    /// the live filesystem view plus the bundle itself.
    pub fn check_bundle(sandbox: &Sandbox, bundle: &PlanBundle) -> Result<(), PublishError> {
        let mut seen: HashSet<CollisionKey> = HashSet::new();
        let mut blockers: Vec<CollisionEvidence> = Vec::new();
        // Files the bundle takes away or moves away are set aside before
        // conflicting destinations are placed, so their old paths are free
        // by then. Duplicate destinations still fail via `seen` first.
        let freed = Self::collect_freed(sandbox, &bundle.items, bundle.removal.as_ref());
        for item in bundle.items.iter() {
            Self::check_item(sandbox, &freed, &mut seen, &mut blockers, item)?;
        }
        if let Some(added) = bundle.added.as_ref().filter(|added| added.undoes.is_none()) {
            Self::check_output(
                sandbox,
                &freed,
                &mut seen,
                &mut blockers,
                "added",
                &added.file.root_id,
                &added.file.relative_path,
                SamePathSelf::absent(),
            )?;
        }
        Self::finish(blockers)
    }

    fn check_item(
        sandbox: &Sandbox,
        freed: &FreedSet,
        seen: &mut HashSet<CollisionKey>,
        blockers: &mut Vec<CollisionEvidence>,
        item: &PlanItem,
    ) -> Result<(), PublishError> {
        Self::check_output(
            sandbox,
            freed,
            seen,
            blockers,
            "audio",
            &item.dest_root,
            &item.dest_rel,
            SamePathSelf::new(item),
        )?;
        for sidecar in item.sidecars.iter() {
            Self::check_output(
                sandbox,
                freed,
                seen,
                blockers,
                "sidecar",
                &sidecar.dest_root,
                &sidecar.dest_rel,
                SamePathSelf::for_sidecar(sidecar),
            )?;
        }
        for output in item.outputs.iter() {
            Self::check_output(
                sandbox,
                freed,
                seen,
                blockers,
                output.kind.as_str(),
                &output.dest_root,
                &output.dest_rel,
                SamePathSelf::replacing(output.replaces.as_ref()),
            )?;
        }
        Ok(())
    }

    fn finish(blockers: Vec<CollisionEvidence>) -> Result<(), PublishError> {
        if blockers.is_empty() {
            return Ok(());
        }
        if let Some((blocker, folder)) = blockers
            .iter()
            .find_map(|blocker| blocker.folder.as_ref().map(|folder| (blocker, folder)))
        {
            return Err(super::folder_case(&folder.wanted, &folder.existing)
                .file(&blocker.root_id, &blocker.rel_path));
        }
        let summary = blockers
            .iter()
            .map(|blocker| {
                format!(
                    "{}:{}:{}",
                    blocker.subject, blocker.root_id, blocker.rel_path
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut err = PublishError::Collision(
            format!("{} occupied destination(s): {summary}", blockers.len()).into(),
        );
        if let Some(first) = blockers.first() {
            err = err.file(&first.root_id, &first.rel_path);
        }
        Err(err)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_output(
        sandbox: &Sandbox,
        freed: &FreedSet,
        seen: &mut HashSet<CollisionKey>,
        blockers: &mut Vec<CollisionEvidence>,
        subject: &str,
        dest_root: &str,
        dest_rel: &str,
        same_path_self: SamePathSelf,
    ) -> Result<(), PublishError> {
        let key = collision_key(dest_root, dest_rel);
        if !seen.insert(key.clone()) {
            blockers.push(CollisionEvidence {
                subject: subject.to_string(),
                root_id: dest_root.to_string(),
                rel_path: dest_rel.to_string(),
                identical_bytes: false,
                folder: None,
            });
            return Ok(());
        }
        let dest = sandbox.resolve_no_symlink(dest_root, dest_rel)?;
        match std::fs::symlink_metadata(&dest) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(PublishError::UnsafePath(
                        format!("destination is a symlink: {dest_root}:{dest_rel}").into(),
                    )
                    .file(dest_root, dest_rel));
                }
                if (meta.file_type().is_file() && freed.contains_path(&dest))
                    || same_path_self.is_self_destination(dest_root, dest_rel)
                    || same_path_self.is_own_source(sandbox, dest_root, dest_rel, &dest)
                    || same_path_self.is_replaced(&dest)
                {
                    return Ok(());
                }
                if same_path_self.stale_if_changed {
                    return Err(PublishError::Validation(
                        format!("the file at {dest_root}:{dest_rel} changed after planning").into(),
                    )
                    .file(dest_root, dest_rel));
                }
                let identical = same_path_self.bytes_match_if_regular(&dest);
                blockers.push(CollisionEvidence {
                    subject: subject.to_string(),
                    root_id: dest_root.to_string(),
                    rel_path: dest_rel.to_string(),
                    identical_bytes: identical,
                    folder: None,
                });
                Ok(())
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Self::check_fold_siblings(
                    sandbox,
                    freed,
                    blockers,
                    subject,
                    dest_root,
                    dest_rel,
                    &same_path_self,
                )?;
                Ok(())
            }
            Err(err) => Err(PublishError::Io(err.to_string().into())),
        }
    }

    /// Reject a destination whose ancestor folder or leaf filename folds
    /// together with an existing sibling that is not being completely
    /// vacated by this bundle, so case/Unicode lookalikes can never publish
    /// side by side on any filesystem.
    fn check_fold_siblings(
        sandbox: &Sandbox,
        freed: &FreedSet,
        blockers: &mut Vec<CollisionEvidence>,
        subject: &str,
        dest_root: &str,
        dest_rel: &str,
        same_path_self: &SamePathSelf,
    ) -> Result<(), PublishError> {
        let dest = sandbox.resolve_no_symlink(dest_root, dest_rel)?;
        if Self::check_ancestor_fold_siblings(
            sandbox,
            freed,
            blockers,
            subject,
            dest_root,
            dest_rel,
            same_path_self,
        )? {
            return Ok(());
        }
        let parent = dest.parent().map(std::path::Path::to_path_buf);
        let Some(parent) = parent else {
            return Ok(());
        };
        if std::fs::symlink_metadata(&parent).is_err() {
            return Ok(());
        }
        let wanted = dest
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let wanted_folded = super::paths::fold_component(&wanted);
        let entries = std::fs::read_dir(&parent).map_err(PublishError::from)?;
        for entry in entries {
            let entry = entry.map_err(PublishError::from)?;
            let name = entry.file_name();
            let Some(text) = name.to_str() else {
                continue;
            };
            let sibling = parent.join(text);
            let sibling_is_regular =
                std::fs::symlink_metadata(&sibling).is_ok_and(|meta| meta.file_type().is_file());
            // A case-only rename folds onto its own source, and a swap/shift
            // may fold onto a sibling's moving source: neither is a collision.
            if text == wanted
                || (sibling_is_regular && freed.contains_path(&sibling))
                || same_path_self.is_own_source(sandbox, dest_root, dest_rel, &sibling)
            {
                continue;
            }
            if super::paths::fold_component(text) == wanted_folded {
                blockers.push(CollisionEvidence {
                    subject: subject.to_string(),
                    root_id: dest_root.to_string(),
                    rel_path: dest_rel.to_string(),
                    identical_bytes: false,
                    folder: None,
                });
                return Ok(());
            }
        }
        Ok(())
    }

    /// Walk every ancestor directory from `root_dir` down to `dest.parent()`.
    /// Returns `Ok(true)` when a collision blocker was recorded.
    fn check_ancestor_fold_siblings(
        sandbox: &Sandbox,
        freed: &FreedSet,
        blockers: &mut Vec<CollisionEvidence>,
        subject: &str,
        dest_root: &str,
        dest_rel: &str,
        same_path_self: &SamePathSelf,
    ) -> Result<bool, PublishError> {
        let root_dir = sandbox.root_dir(dest_root)?;
        let Some(parent_rel) = std::path::Path::new(dest_rel).parent() else {
            return Ok(false);
        };
        let _ = same_path_self;
        let mut current = root_dir.to_path_buf();
        let mut prefix = String::new();
        for component in parent_rel.components() {
            let std::path::Component::Normal(os_name) = component else {
                continue;
            };
            let Some(wanted) = os_name.to_str() else {
                break;
            };
            let rel_prefix = if prefix.is_empty() {
                wanted.to_owned()
            } else {
                format!("{prefix}/{wanted}")
            };
            let next = current.join(wanted);
            match std::fs::symlink_metadata(&next) {
                Ok(_) => {
                    prefix = rel_prefix;
                    current = next;
                    continue;
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(PublishError::from(err)),
            }
            if std::fs::symlink_metadata(&current).is_err() {
                break;
            }
            let wanted_folded = super::paths::fold_component(wanted);
            let entries = std::fs::read_dir(&current).map_err(PublishError::from)?;
            for entry in entries {
                let entry = entry.map_err(PublishError::from)?;
                let name = entry.file_name();
                let Some(other) = name.to_str() else {
                    continue;
                };
                if other == wanted || super::paths::fold_component(other) != wanted_folded {
                    continue;
                }
                let existing = current.join(other);
                let is_dir = std::fs::symlink_metadata(&existing)
                    .is_ok_and(|meta| meta.file_type().is_dir());
                // Refuse any folded ancestor sibling that is not a directory
                // completely vacated by this bundle, regardless of where the
                // incoming item originated.
                if !is_dir || !super::paths::dir_emptied_by_freed(&existing, &freed.paths) {
                    let existing_prefix = if prefix.is_empty() {
                        other.to_owned()
                    } else {
                        format!("{prefix}/{other}")
                    };
                    blockers.push(CollisionEvidence {
                        subject: subject.to_string(),
                        root_id: dest_root.to_string(),
                        rel_path: dest_rel.to_string(),
                        identical_bytes: false,
                        folder: Some(FolderCase {
                            wanted: rel_prefix,
                            existing: existing_prefix,
                        }),
                    });
                    return Ok(true);
                }
            }
            break;
        }
        Ok(false)
    }
}

/// Same-path writes legitimately target their own source path; the
/// gate exempts exactly that destination and nothing else.
struct SamePathSelf {
    root: Option<String>,
    rel: Option<String>,
    sha256: Option<String>,
    /// A move's own source: a destination that is this file (a case-only
    /// rename) is not occupied by anyone else.
    move_source: Option<(String, String)>,
    /// The bytes of a file this item replaces at its destination.
    replaces_sha256: Option<String>,
    /// A generated file's replaced file that no longer holds those bytes
    /// was changed since planning, not taken by another file.
    stale_if_changed: bool,
}

impl SamePathSelf {
    fn new(item: &PlanItem) -> Self {
        if item.kind == PlanKind::SamePath {
            Self {
                root: Some(item.source_root.clone()),
                rel: Some(item.source_rel.clone()),
                sha256: Some(item.fingerprint.sha256.clone()),
                move_source: None,
                replaces_sha256: None,
                stale_if_changed: false,
            }
        } else {
            Self {
                move_source: Some((item.source_root.clone(), item.source_rel.clone())),
                replaces_sha256: item
                    .replaces
                    .as_ref()
                    .map(|replaced| replaced.sha256.clone()),
                ..Self::absent()
            }
        }
    }

    fn absent() -> Self {
        Self {
            root: None,
            rel: None,
            sha256: None,
            move_source: None,
            replaces_sha256: None,
            stale_if_changed: false,
        }
    }

    fn for_sidecar(sidecar: &SidecarPlan) -> Self {
        if sidecar.source_root == sidecar.dest_root && sidecar.source_rel == sidecar.dest_rel {
            Self {
                root: Some(sidecar.source_root.clone()),
                rel: Some(sidecar.source_rel.clone()),
                sha256: Some(sidecar.fingerprint.sha256.clone()),
                move_source: None,
                replaces_sha256: None,
                stale_if_changed: false,
            }
        } else {
            Self {
                move_source: Some((sidecar.source_root.clone(), sidecar.source_rel.clone())),
                ..Self::absent()
            }
        }
    }

    /// A generated file's view: its destination is free, or holds the one
    /// file it replaces, still with the bytes the plan saw.
    fn replacing(replaced: Option<&Replacement>) -> Self {
        Self {
            replaces_sha256: replaced.map(|replaced| replaced.sha256.clone()),
            stale_if_changed: replaced.is_some(),
            ..Self::absent()
        }
    }

    /// True when the occupant is the file this item replaces, still
    /// holding the bytes the plan saw.
    fn is_replaced(&self, dest: &std::path::Path) -> bool {
        let Some(wanted) = self.replaces_sha256.as_deref() else {
            return false;
        };
        super::paths::holds(dest, wanted)
    }

    /// True when `path`, found at or folding onto `dest_root:dest_rel`, is
    /// the moving file itself: the names fold together (a case-only
    /// rename) and it is the same file. A hard link elsewhere is not.
    fn is_own_source(
        &self,
        sandbox: &Sandbox,
        dest_root: &str,
        dest_rel: &str,
        path: &std::path::Path,
    ) -> bool {
        let Some((root, rel)) = &self.move_source else {
            return false;
        };
        collision_key(root, rel) == collision_key(dest_root, dest_rel)
            && sandbox
                .resolve_no_symlink(root, rel)
                .is_ok_and(|source| source == path || super::paths::same_file(&source, path))
    }

    fn is_self_destination(&self, root: &str, rel: &str) -> bool {
        self.root.as_deref() == Some(root) && self.rel.as_deref() == Some(rel)
    }

    fn bytes_match_if_regular(&self, dest: &std::path::Path) -> bool {
        let Some(wanted) = self.sha256.as_deref() else {
            return false;
        };
        super::paths::holds(dest, wanted)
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

#[cfg(test)]
mod tests {
    use super::*;

    struct SharedDeviceProbe {
        free: u64,
        headroom: u64,
        undo: std::path::PathBuf,
    }

    impl SpaceProbe for SharedDeviceProbe {
        fn free_bytes(&self, _root_id: &str) -> Result<u64, PublishError> {
            Ok(self.free)
        }

        fn root_space(&self, _root_id: &str) -> Result<DeviceSpace, PublishError> {
            Ok(DeviceSpace {
                device: Some(42),
                free: self.free,
            })
        }

        fn path_space(&self, _path: &std::path::Path) -> Result<Option<DeviceSpace>, PublishError> {
            Ok(Some(DeviceSpace {
                device: Some(42),
                free: self.free,
            }))
        }

        fn undo_dir(&self) -> Option<std::path::PathBuf> {
            Some(self.undo.clone())
        }

        fn headroom_bytes(&self) -> u64 {
            self.headroom
        }
    }

    fn mk_item(id: &str, dest_root: &str, staged: u64, recycle: Option<&str>) -> PlanItem {
        PlanItem {
            track_id: id.to_owned(),
            kind: PlanKind::Move,
            format: crate::tags::AudioFormat::Flac,
            source_root: "src".to_owned(),
            source_rel: format!("{id}.flac"),
            dest_root: dest_root.to_owned(),
            dest_rel: format!("out/{id}.flac"),
            fingerprint: FileFingerprint {
                size: 10_000,
                sha256: "abc".to_owned(),
                stat: None,
            },
            identity: ReleaseIdentity {
                release_mbid: "r".to_owned(),
                release_group_mbid: "rg".to_owned(),
                recording_mbid: "rec".to_owned(),
                release_track_mbid: "rt".to_owned(),
                album_identity_revision: 1,
                mapping_revision: 1,
            },
            override_revision: 0,
            capabilities: vec![Capability::CrossRootMove],
            managed_updates: Default::default(),
            staged_bytes_estimate: staged,
            sidecars: Vec::new(),
            outputs: Vec::new(),
            removals: Vec::new(),
            sealed: None,
            source_stat_revision: None,
            normalize_tags: false,
            raw_header_restore: None,
            adopt: None,
            replaces: recycle.map(|path| Replacement {
                sha256: "old".to_owned(),
                track_id: None,
                recycle_to: path.to_owned(),
            }),
        }
    }

    #[test]
    fn only_a_restore_goes_on_without_readable_tags() {
        let moved = mk_item("t1", "root-a", 1, None);
        let mut header = moved.clone();
        header.raw_header_restore = Some(RawHeaderRestore {
            snapshot: crate::tags::save::RawHeaderSnapshot {
                format: crate::tags::AudioFormat::Mp3,
                blob_sha256: "header".to_owned(),
                header_kind: crate::tags::save::RawHeaderKind::Mp3Envelope,
                original_audio_digest: "audio".to_owned(),
            },
            expected_source_sha256: "original".to_owned(),
        });
        let mut edited = moved.clone();
        edited.managed_updates.set_pictures(Vec::new());
        for (what, item, restoring, goes_on) in [
            ("an ordinary move", &moved, false, false),
            ("a restore that only moves", &moved, true, true),
            ("a restore of the stored header", &header, true, true),
            ("a restore that writes tags", &edited, true, false),
        ] {
            let state = item.before_state(Err("unreadable"), restoring);
            assert_eq!(state.is_ok(), goes_on, "{what}");
            let held = TagDocument {
                version: 7,
                ..TagDocument::empty()
            };
            assert_eq!(
                item.before_state::<()>(Ok(held.clone()), restoring),
                Ok(held),
                "{what}"
            );
        }
    }

    #[test]
    fn disk_preflight_aggregates_same_device_and_enforces_headroom() {
        let bundle = PlanBundle {
            id: "b1".to_owned(),
            items: vec![
                mk_item("t1", "root-a", 40_000, Some("/shared/bin/entry/t1.flac")),
                mk_item("t2", "root-b", 40_000, None),
            ],
            profile_revision: 1,
            naming_revision: 1,
            policy_revision: 1,
            put_back: None,
            added: None,
            removal: None,
            from_match: false,
            commit_as_undone: false,
        };
        // Total on shared dev 42 = 40_000 (root-a) + 40_000 (root-b)
        // + 2 * STAGED_HEADROOM_BYTES (undo) + 64 MiB headroom (same-device
        // recycle on dev 42 is a zero-copy rename and adds 0 bytes).
        let headroom = droppedneedle_kernel::disk::DISK_FULL_BELOW;
        let expected_total = 40_000 + 40_000 + 2 * STAGED_HEADROOM_BYTES + headroom;

        let tight = SharedDeviceProbe {
            free: expected_total - 1,
            headroom,
            undo: std::path::PathBuf::from("/shared/undo"),
        };
        assert!(matches!(
            DiskPreflight::check(&bundle, &tight),
            Err(PublishError::Space { needed, .. }) if needed == expected_total
        ));

        let enough = SharedDeviceProbe {
            free: expected_total,
            headroom,
            undo: std::path::PathBuf::from("/shared/undo"),
        };
        assert!(DiskPreflight::check(&bundle, &enough).is_ok());
    }

    #[test]
    fn disk_preflight_same_device_removal_is_free_while_cross_device_charges_headroom() {
        struct PerPathProbe {
            root_dev: u64,
            root_free: u64,
            bin_dev: u64,
            bin_free: u64,
            undo_dev: u64,
            undo_free: u64,
            headroom: u64,
        }

        impl SpaceProbe for PerPathProbe {
            fn free_bytes(&self, _root_id: &str) -> Result<u64, PublishError> {
                Ok(self.root_free)
            }
            fn root_space(&self, _root_id: &str) -> Result<DeviceSpace, PublishError> {
                Ok(DeviceSpace {
                    device: Some(self.root_dev),
                    free: self.root_free,
                })
            }
            fn path_space(
                &self,
                path: &std::path::Path,
            ) -> Result<Option<DeviceSpace>, PublishError> {
                if path.starts_with("/undo") {
                    Ok(Some(DeviceSpace {
                        device: Some(self.undo_dev),
                        free: self.undo_free,
                    }))
                } else {
                    Ok(Some(DeviceSpace {
                        device: Some(self.bin_dev),
                        free: self.bin_free,
                    }))
                }
            }
            fn undo_dir(&self) -> Option<std::path::PathBuf> {
                Some(std::path::PathBuf::from("/undo"))
            }
            fn headroom_bytes(&self) -> u64 {
                self.headroom
            }
        }

        let removal_bundle = PlanBundle {
            id: "rem1".to_owned(),
            items: Vec::new(),
            profile_revision: 0,
            naming_revision: 0,
            policy_revision: 0,
            put_back: None,
            added: None,
            removal: Some(Removal {
                items: vec![RemoveItem {
                    track_id: "t1".to_owned(),
                    seal: RemoveSeal {
                        root_id: "music".to_owned(),
                        relative_path: "Artist/Album/01.flac".to_owned(),
                        stat_revision: "1".to_owned(),
                        album_id: "alb1".to_owned(),
                        album_revision: None,
                        album_release_group_mbid: None,
                        album_release_mbid: None,
                        mapping_revision: None,
                        recording_mbid: None,
                        release_track_mbid: None,
                    },
                    file: Some(RemoveFile {
                        path: "/music/Artist/Album/01.flac".to_owned(),
                        fingerprint: FileFingerprint {
                            size: 20_000,
                            sha256: "abc".to_owned(),
                            stat: None,
                        },
                        stat: crate::publish::paths::FileStat {
                            dev: 7,
                            ino: 1,
                            size: 20_000,
                            mtime_ns: 0,
                            ctime_ns: 0,
                        },
                        recycle_to: "/bin/entry/01.flac".to_owned(),
                    }),
                }],
                sidecars: Vec::new(),
                album_removed: None,
                reason_code: "REMOVE".to_owned(),
                actor: None,
                undo: None,
                guard: None,
            }),
            from_match: false,
            commit_as_undone: false,
        };
        let headroom = droppedneedle_kernel::disk::DISK_FULL_BELOW;

        // Same-device removal is a zero-copy rename(2): must succeed even on a full disk.
        let same_dev_full = PerPathProbe {
            root_dev: 7,
            root_free: 0,
            bin_dev: 7,
            bin_free: 0,
            undo_dev: 9,
            undo_free: u64::MAX,
            headroom,
        };
        assert!(
            DiskPreflight::check(&removal_bundle, &same_dev_full).is_ok(),
            "same-device removal must not fail on a full disk"
        );

        // Cross-device removal must charge file size + headroom and use a logical label.
        let cross_dev_short = PerPathProbe {
            root_dev: 7,
            root_free: u64::MAX,
            bin_dev: 8,
            bin_free: 20_000 + headroom - 1,
            undo_dev: 9,
            undo_free: u64::MAX,
            headroom,
        };
        match DiskPreflight::check(&removal_bundle, &cross_dev_short) {
            Err(PublishError::Space {
                root_id,
                needed,
                free,
            }) => {
                assert_eq!(root_id, "recycle bin");
                assert_eq!(needed, 20_000 + headroom);
                assert_eq!(free, 20_000 + headroom - 1);
            }
            other => panic!("expected cross-device recycle space error, got {other:?}"),
        }

        let cross_dev_ok = PerPathProbe {
            bin_free: 20_000 + headroom,
            ..cross_dev_short
        };
        assert!(DiskPreflight::check(&removal_bundle, &cross_dev_ok).is_ok());
    }

    #[test]
    fn deferred_stat_pinned_fingerprint_recheck_enforces_fail_closed() {
        let base_stat = FileStat {
            dev: 1,
            ino: 42,
            size: 1234,
            mtime_ns: 1_700_000_000_000_000_000,
            ctime_ns: 1_700_000_000_000_000_000,
        };
        let identity = ReleaseIdentity {
            release_mbid: "r".to_owned(),
            release_group_mbid: "rg".to_owned(),
            recording_mbid: "rec".to_owned(),
            release_track_mbid: "rt".to_owned(),
            album_identity_revision: 1,
            mapping_revision: 1,
        };
        let mk_sealed = |fingerprint: FileFingerprint| {
            let bundle = PlanBundle {
                id: "b-deferred".to_owned(),
                items: vec![PlanItem {
                    track_id: "t1".to_owned(),
                    kind: PlanKind::SamePath,
                    format: crate::tags::AudioFormat::Flac,
                    source_root: "music".to_owned(),
                    source_rel: "01.flac".to_owned(),
                    dest_root: "music".to_owned(),
                    dest_rel: "01.flac".to_owned(),
                    fingerprint,
                    identity: identity.clone(),
                    override_revision: 0,
                    capabilities: vec![Capability::Metadata],
                    managed_updates: Default::default(),
                    sidecars: Vec::new(),
                    staged_bytes_estimate: 1234,
                    adopt: None,
                    replaces: None,
                    outputs: Vec::new(),
                    removals: Vec::new(),
                    sealed: None,
                    source_stat_revision: None,
                    normalize_tags: false,
                    raw_header_restore: None,
                }],
                profile_revision: 1,
                naming_revision: 1,
                policy_revision: 1,
                put_back: None,
                added: None,
                removal: None,
                from_match: true,
                commit_as_undone: false,
            };
            SealedPreview::seal(bundle, "tok".to_owned(), 1, 100)
        };
        let mk_live = |fp: FileFingerprint| SealRecheck {
            fingerprints: BTreeMap::from([("t1".to_owned(), fp)]),
            identities: BTreeMap::from([("t1".to_owned(), identity.clone())]),
            overrides: BTreeMap::from([("t1".to_owned(), 0)]),
            profile_revision: 1,
            naming_revision: 1,
            policy_revision: 1,
            settings_revision: 1,
            today_day: 50,
            token_hash: "tok".to_owned(),
        };

        // 1. Deferred stat-pinned fingerprint matches exact live stat + non-empty sha256.
        let deferred = mk_sealed(FileFingerprint {
            size: base_stat.size,
            sha256: String::new(),
            stat: Some(base_stat),
        });
        let live_ok = mk_live(FileFingerprint {
            size: base_stat.size,
            sha256: "a".repeat(64),
            stat: Some(base_stat),
        });
        assert!(deferred.recheck(&live_ok).is_ok());

        // 2. Modified stat (mtime, ctime, size, ino, dev) fails closed with StaleFile.
        for mutated in [
            FileStat {
                mtime_ns: base_stat.mtime_ns + 1,
                ..base_stat
            },
            FileStat {
                ctime_ns: base_stat.ctime_ns + 1,
                ..base_stat
            },
            FileStat {
                size: base_stat.size + 1,
                ..base_stat
            },
            FileStat {
                ino: base_stat.ino + 1,
                ..base_stat
            },
            FileStat {
                dev: base_stat.dev + 1,
                ..base_stat
            },
        ] {
            let live_changed = mk_live(FileFingerprint {
                size: mutated.size,
                sha256: "a".repeat(64),
                stat: Some(mutated),
            });
            assert!(
                matches!(
                    deferred.recheck(&live_changed),
                    Err(SealError::StaleFile(_))
                ),
                "mutated stat {mutated:?} must fail closed"
            );
        }

        // 3. Deferred fingerprint with empty sha256 AND stat: None fails closed.
        let unpinned = mk_sealed(FileFingerprint {
            size: base_stat.size,
            sha256: String::new(),
            stat: None,
        });
        assert!(matches!(
            unpinned.recheck(&live_ok),
            Err(SealError::StaleFile(_))
        ));

        // 4. Live fingerprint with empty sha256 fails closed even when stat matches.
        let live_no_hash = mk_live(FileFingerprint {
            size: base_stat.size,
            sha256: String::new(),
            stat: Some(base_stat),
        });
        assert!(matches!(
            deferred.recheck(&live_no_hash),
            Err(SealError::StaleFile(_))
        ));

        // 5. Legacy full-hash fingerprint with stat: None matches live with stat: Some(_).
        let legacy = mk_sealed(FileFingerprint {
            size: base_stat.size,
            sha256: "a".repeat(64),
            stat: None,
        });
        assert!(legacy.recheck(&live_ok).is_ok());
    }

    #[test]
    fn source_stat_freshness_predicates_fail_closed() {
        use super::super::journal::{FileJournal, JournalKind, JournalState, MgmtState};

        let mut item = mk_item("t1", "music", 1024, None);
        // Unsealed -> fails closed.
        assert!(!item.source_stat_matches_scanned());
        assert!(!item.syncs_stat(true, false));

        // Sealed without source_stat_revision (pre-upgrade bundle_json) -> fails closed.
        item.sealed = Some(SealedRow {
            album_id: "alb".to_owned(),
            stat_revision: "100:200".to_owned(),
            album_release_group_mbid: "rg".to_owned(),
            album_release_mbid: Some("rel".to_owned()),
            recording_mbid: Some("rec".to_owned()),
            release_track_mbid: Some("rt".to_owned()),
        });
        assert!(!item.source_stat_matches_scanned());

        // Matching S2 == S1 -> fresh.
        item.source_stat_revision = Some("100:200".to_owned());
        assert!(item.source_stat_matches_scanned());
        assert!(item.syncs_stat(false, false));
        assert!(item.syncs_stat(true, true));
        assert!(!item.syncs_stat(false, true));

        // Mismatched S2 != S1 -> fails closed.
        item.source_stat_revision = Some("100:201".to_owned());
        assert!(!item.source_stat_matches_scanned());
        assert!(!item.syncs_stat(true, false));

        // Empty invalidated seal -> fails closed even if source_stat_revision == "".
        item.sealed.as_mut().unwrap().stat_revision.clear();
        item.source_stat_revision = Some(String::new());
        assert!(!item.source_stat_matches_scanned());

        // Bundle helper: adopted rows excluded, missing plan/item fails closed.
        item.sealed.as_mut().unwrap().stat_revision = "100:200".to_owned();
        item.source_stat_revision = Some("100:200".to_owned());
        let bundle = PlanBundle {
            id: "b1".to_owned(),
            items: vec![item],
            profile_revision: 1,
            naming_revision: 1,
            policy_revision: 1,
            put_back: None,
            added: None,
            removal: None,
            from_match: false,
            commit_as_undone: false,
        };
        let mk_row = |commit_as: MgmtState, staged_sha: &str| FileJournal {
            id: "j1".to_owned(),
            bundle_id: "b1".to_owned(),
            kind: JournalKind::Audio,
            source: Some(("music".to_owned(), "a.flac".to_owned())),
            dest_root: "music".to_owned(),
            dest_rel: "b.flac".to_owned(),
            staged: "/tmp/s".to_owned(),
            backup: None,
            source_backup: None,
            source_sha256: Some("sha-src".to_owned()),
            staged_sha256: staged_sha.to_owned(),
            track_id: Some("t1".to_owned()),
            commit_as: Some(commit_as),
            state: JournalState::Cleaned,
            seq: 0,
            replaces: None,
        };
        // Clean pure move -> synced (false).
        let move_row = mk_row(MgmtState::Managed, "sha-src");
        assert!(!bundle_has_unsynced_audio(
            Some(&bundle),
            std::slice::from_ref(&move_row)
        ));
        // Missing plan on non-adopted audio -> unsynced (true).
        assert!(bundle_has_unsynced_audio(
            None,
            std::slice::from_ref(&move_row)
        ));
        // Manual tag edit -> unsynced (true).
        let tag_row = mk_row(MgmtState::Managed, "sha-new");
        assert!(bundle_has_unsynced_audio(
            Some(&bundle),
            std::slice::from_ref(&tag_row)
        ));
        // Adopted import with tag edit -> excluded (false).
        let imported_row = mk_row(MgmtState::Imported, "sha-new");
        assert!(!bundle_has_unsynced_audio(
            Some(&bundle),
            std::slice::from_ref(&imported_row)
        ));
        assert!(!bundle_has_unsynced_audio(
            None,
            std::slice::from_ref(&imported_row)
        ));

        // Large bundle (> 16 items) exercises the HashMap lookup path.
        let mut large_items = Vec::with_capacity(20);
        let mut large_rows = Vec::with_capacity(20);
        for idx in 0..20 {
            let mut it = bundle.items[0].clone();
            it.track_id = format!("t{idx}");
            large_items.push(it);
            let mut row = mk_row(MgmtState::Managed, "sha-src");
            row.id = format!("j{idx}");
            row.track_id = Some(format!("t{idx}"));
            row.seq = idx as i64;
            large_rows.push(row);
        }
        let mut large_bundle = bundle.clone();
        large_bundle.items = large_items;
        assert!(!bundle_has_unsynced_audio(Some(&large_bundle), &large_rows));
        large_bundle.items[19].source_stat_revision = Some("100:999".to_owned());
        assert!(bundle_has_unsynced_audio(Some(&large_bundle), &large_rows));
    }
}
