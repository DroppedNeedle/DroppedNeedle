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

mod collisions;
mod preflight;

#[cfg(test)]
mod tests;

pub use collisions::{CollisionEvidence, CollisionGate, FreedSet};
pub use preflight::{
    CapabilityGate, DeviceSpace, DiskPreflight, STAGED_HEADROOM_BYTES, SealError, SealRecheck,
    SealedPreview, SpaceProbe, seal_rows,
};
pub(crate) use preflight::{
    any_audio_track_has_empty_stat, bundle_has_unsynced_audio, first_moved,
    recorded_bundle_has_unsynced_audio, removal_moved, removal_seals,
};

use crate::identity::ReleaseIdentity;
use crate::tags::AudioFormat;

use super::paths::FileStat;
use super::tags_seam::{TagDocument, TagUpdates};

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

/// Atomic library-holding guard checked inside `publish::remove::commit`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub enum HolderCheck {
    /// Do not check library holdings inside the removal commit.
    #[default]
    None,
    /// Manual admin removal (`for_everyone = false`): refuse if any other user
    /// holds explicit tracks/albums.
    OthersExcept(String),
    /// Background auto-recycle: refuse if any user (including untouched
    /// `whole`-mode accounts) holds or asks for any target track.
    AnyHolder,
}

impl<'de> serde::Deserialize<'de> for HolderCheck {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct HolderCheckVisitor;

        impl<'de> serde::de::Visitor<'de> for HolderCheckVisitor {
            type Value = HolderCheck;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    "null, \"None\", \"AnyHolder\", {\"OthersExcept\": \"<actor>\"}, or a legacy actor string",
                )
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(HolderCheck::None)
            }

            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(HolderCheck::None)
            }

            fn visit_some<D: serde::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                <HolderCheck as serde::Deserialize>::deserialize(deserializer)
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                match value {
                    "None" => Ok(HolderCheck::None),
                    "AnyHolder" => Ok(HolderCheck::AnyHolder),
                    actor => Ok(HolderCheck::OthersExcept(actor.to_owned())),
                }
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let Some(key) = map.next_key::<String>()? else {
                    return Err(serde::de::Error::invalid_length(0, &"1"));
                };
                if key != "OthersExcept" {
                    return Err(serde::de::Error::unknown_variant(&key, &["OthersExcept"]));
                }
                let actor: String = map.next_value()?;
                if let Some(extra) = map.next_key::<String>()? {
                    return Err(serde::de::Error::unknown_field(&extra, &[]));
                }
                Ok(HolderCheck::OthersExcept(actor))
            }
        }

        deserializer.deserialize_any(HolderCheckVisitor)
    }
}

impl HolderCheck {
    /// True when no holder check is requested (omits default field in JSON).
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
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
    /// Library-holding guard enforced atomically inside the commit (closes
    /// TOCTOU on `OTHERS_HAVE_IT` for both manual and automatic removals).
    #[serde(
        default,
        alias = "refuse_if_others_have",
        skip_serializing_if = "HolderCheck::is_none"
    )]
    pub holder_check: HolderCheck,
}

impl Removal {
    /// A recycle removal produced by an import that replaces existing files.
    pub fn file_recycled(actor: Option<String>, items: Vec<RemoveItem>) -> Self {
        Self {
            reason_code: "FILE_RECYCLED".to_owned(),
            actor,
            items,
            sidecars: Vec::new(),
            undo: None,
            album_removed: None,
            guard: None,
            holder_check: HolderCheck::None,
        }
    }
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
