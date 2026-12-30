//! Whether an album is already organized: every file was last written by
//! an applied run, or left as it was by a wide preview, Review updates or
//! Direct Organize, of the same profile, naming and tagging scripts, from
//! the edition, release, track match and kept tag values it has now, and
//! is still where and as that run left it. Automatic management, wide
//! previews, Review updates and Direct Organize share this one check.
//! Preview records only no-change albums with no deferred sources; Review
//! updates and Direct Organize also record lookup-only albums (as `managed`,
//! so their retries finish later). Every mode accepts lasting
//! `Eligibility::Warning` plans; only Direct Organize records over files a
//! baseline restore put back. It reads rows and stats only, never tags or
//! bytes, so a re-preview of an organized folder is cheap.
//!
//! Folder cover freshness is tracked via
//! `library_track_management_state.applied_folder_artwork_hash` (written cover
//! `blob_sha256` or folder hash, advanced on zero-artwork wide previews only
//! when the profile matches and tracks local folder art).

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _, params};
use serde::Deserialize;

use super::models::{ManagementError, PlannedItem};
use super::service::Management;
use super::store::{self, ManagedMark, OverridesBatch, TrackState};
use super::{automatic, custom};
use crate::identify::models::{AlbumIdentity, TrackIdentity};
use crate::identify::sqlite::{read_album_identity, read_track_identity};
use crate::publish::Sandbox;
use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::runtime_config::sections::TaggingScript;

/// One file of the album, where the catalog has it.
pub struct FileAt<'a> {
    pub track_id: &'a str,
    pub root_id: &'a str,
    pub relative_path: &'a str,
}

/// One tagging script as a job was pinned with it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScriptPin {
    pub id: String,
    pub revision: String,
}

/// What this run would apply.
pub struct OrganizedPins<'a> {
    pub profile_id: &'a str,
    pub profile_revision: &'a str,
    /// The profile's revisions from before a default-only migration
    /// ([`super::profile::pre_migration_revisions`]): a file written under
    /// one is as this run would leave it.
    pub older_profile_revisions: Vec<String>,
    pub naming_revision: &'a str,
    pub tagging_scripts: Vec<ScriptPin>,
    /// The library folder the run moves files into, when not their own.
    pub expected_root: Option<&'a str>,
    /// Whether matched albums under this run embed local folder art
    /// (`embedded_enabled && !use_edition_cover && prefer_local_cover_art`).
    pub tracks_local_folder_artwork: bool,
    /// Whether unmatched (`local:`) albums under this run embed local folder
    /// art (`embedded_enabled`).
    pub tracks_unmatched_folder_artwork: bool,
}

impl OrganizedPins<'_> {
    /// Whether folder cover hash changes invalidate an album identified by
    /// `release`.
    pub(super) fn tracks_folder_artwork_for(&self, release: Option<&str>) -> bool {
        if release.is_some_and(|release| release.starts_with(custom::LOCAL_PREFIX)) {
            self.tracks_unmatched_folder_artwork
        } else {
            self.tracks_local_folder_artwork
        }
    }
}

/// The pins of a run's tagging scripts, in the order they run.
pub fn script_pins(scripts: &[TaggingScript]) -> Vec<ScriptPin> {
    scripts
        .iter()
        .map(|script| ScriptPin {
            id: script.id.clone(),
            revision: script.revision.clone(),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ScriptCacheKey {
    job_id: String,
    root_id: String,
    profile_id: Option<String>,
}

/// The tagging scripts each applied `(job_id, root_id, profile_id)` ran with,
/// kept for a whole run so a job's snapshot is read once per key. `None` when
/// its snapshot does not say.
#[derive(Default)]
pub struct AppliedScripts(HashMap<ScriptCacheKey, Option<Vec<ScriptPin>>>);

/// The release an album's files are written from: its MusicBrainz release,
/// for a custom edition the sealed manifest (a new one at every seal), or
/// for an unmatched album the deterministic local-tags token derived from its
/// indexed tracks' tag revisions.
/// A match taken off and chosen again starts its revision again at 1, so
/// the revision alone cannot tell two releases apart.
pub(super) fn applied_release(
    conn: &Connection,
    album_id: &str,
    album: Option<&AlbumIdentity>,
) -> rusqlite::Result<Option<String>> {
    if let Some(album) = album {
        if let Some(release) = &album.release_mbid {
            return Ok(Some(release.clone()));
        }
        if let Some(release) = custom::active(conn, album_id)? {
            return Ok(Some(release.id));
        }
    }
    custom::local_tags_release_token(conn, album_id)
}

/// The release track a file is written from. A custom edition's or local-tags
/// file sits on its synthetic release token, which stands in for it.
pub(super) fn applied_release_track(
    track: Option<&TrackIdentity>,
    release: Option<&str>,
) -> Option<String> {
    track
        .and_then(|track| track.release_track_mbid.clone())
        .or_else(|| {
            release
                .filter(|release| {
                    release.starts_with(custom::CUSTOM_PREFIX)
                        || release.starts_with(custom::LOCAL_PREFIX)
                })
                .map(str::to_owned)
        })
}

/// The match and kept tag values one file is written from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileIdentity {
    track_revision: Option<u64>,
    release_track: Option<String>,
    override_revision: u64,
}

/// The match an album and its files are written from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Identities {
    album_revision: Option<u64>,
    release: Option<String>,
    files: Vec<FileIdentity>,
}

/// Read on `conn`, so a caller's statements agree.
fn read_identities(
    conn: &Connection,
    album_id: &str,
    files: &[FileAt<'_>],
) -> rusqlite::Result<Identities> {
    let track_ids: Vec<String> = files.iter().map(|f| f.track_id.to_owned()).collect();
    let overrides = store::load_overrides_for_albums(conn, &[album_id.to_owned()], &track_ids)?;
    read_identities_with_overrides(conn, album_id, files, &overrides)
}

/// Read identities on `conn` reusing a preloaded [`OverridesBatch`].
fn read_identities_with_overrides(
    conn: &Connection,
    album_id: &str,
    files: &[FileAt<'_>],
    overrides: &OverridesBatch,
) -> rusqlite::Result<Identities> {
    let album = read_album_identity(conn, album_id)?;
    let release = applied_release(conn, album_id, album.as_ref())?;
    let is_synthetic = release.as_deref().is_some_and(|release| {
        release.starts_with(custom::LOCAL_PREFIX) || release.starts_with(custom::CUSTOM_PREFIX)
    });
    let mut identities = Vec::with_capacity(files.len());
    for file in files {
        let track = read_track_identity(conn, file.track_id)?;
        identities.push(FileIdentity {
            track_revision: track
                .as_ref()
                .map(|track| track.row_revision)
                .or_else(|| is_synthetic.then_some(0)),
            release_track: applied_release_track(track.as_ref(), release.as_deref()),
            override_revision: overrides.revision_for(album_id, file.track_id),
        });
    }
    Ok(Identities {
        album_revision: album
            .map(|album| album.row_revision)
            .or_else(|| is_synthetic.then_some(0)),
        release,
        files: identities,
    })
}

/// What is known of one file.
struct FileFacts<'a> {
    state: &'a TrackState,
    applied_scripts: Option<&'a [ScriptPin]>,
    album_revision: Option<u64>,
    release: Option<&'a str>,
    identity: &'a FileIdentity,
    live_path_revision: Option<&'a str>,
    root_id: &'a str,
    folder_artwork_hash: Option<&'a str>,
}

/// Whether one file is as this run would leave it, its recorded outcome
/// one `written` accepts.
fn file_organized(
    pins: &OrganizedPins<'_>,
    facts: &FileFacts<'_>,
    written: fn(&TrackState) -> bool,
) -> bool {
    let state = facts.state;
    let identity = facts.identity;
    let revision = |value: Option<u64>| value.and_then(|value| i64::try_from(value).ok());
    written(state)
        && state.profile_id.as_deref() == Some(pins.profile_id)
        && state.profile_revision.as_deref().is_some_and(|revision| {
            revision == pins.profile_revision
                || pins.older_profile_revisions.iter().any(|older| older == revision)
        })
        && state.naming_revision.as_deref() == Some(pins.naming_revision)
        && facts.applied_scripts == Some(pins.tagging_scripts.as_slice())
        && state.root_id.as_deref() == Some(pins.expected_root.unwrap_or(facts.root_id))
        // The edition, release and file's match it was written from.
        && state.album_identity_revision.is_some()
        && state.album_identity_revision == revision(facts.album_revision)
        && state.applied_release_mbid.is_some()
        && state.applied_release_mbid.as_deref() == facts.release
        && state.track_identity_revision.is_some()
        && state.track_identity_revision == revision(identity.track_revision)
        && state.applied_release_track_mbid.is_some()
        && state.applied_release_track_mbid == identity.release_track
        // The file is still where, and as, the run left it.
        && state.path_revision.is_some()
        && state.path_revision.as_deref() == facts.live_path_revision
        && state.override_revision.as_deref()
            == Some(identity.override_revision.to_string().as_str())
        // A new or replaced folder cover asks for a re-check when this run
        // embeds local folder art.
        && (!pins.tracks_folder_artwork_for(facts.release)
            || facts.folder_artwork_hash.is_none_or(|hash| {
                state.applied_folder_artwork_hash.as_deref() == Some(hash)
            }))
}

/// How strictly [`Management::record_organized`] decides whether an unchanged
/// planned album can be recorded as organized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordMode {
    /// Wide non-stale preview: accepts lasting warnings, never records
    /// deferred sources, and never overwrites files restored to their originals.
    Preview,
    /// Review updates (`stale_rules_only`): records lasting warnings as
    /// succeeded and lookup-only deferred albums as managed, and queues the
    /// usual retries in automatically managed folders.
    Review,
    /// Direct Organize: like Review, and allows recording restored tracks once
    /// the user explicitly asked to organize them.
    DirectApply,
}

/// Whether `mode` refuses to record over a file a baseline restore put back.
/// Only explicit Direct Organize records over restored tracks.
fn refuses_restored_track(mode: RecordMode, state: &TrackState) -> bool {
    mode != RecordMode::DirectApply && state.restored()
}

/// Whether a planned file is left exactly as it is: writes (so a lasting
/// warning is allowed), no source left unread unless `allow_deferred`, no
/// reason, no blockers, no taken-over warning, nothing to change, nothing
/// to move, and the same root and path.
fn plans_no_change(item: &PlannedItem, file: &FileAt<'_>, allow_deferred: bool) -> bool {
    item.eligibility.writes()
        && (allow_deferred || item.diff.deferred_sources.is_empty())
        && item.reason().is_none()
        && item.facts.blockers.is_empty()
        && !item
            .facts
            .warnings
            .iter()
            .any(|w| w == super::reasons::TAKEN_OVER_WARNING)
        && !item.diff.changes_anything()
        && !item.desired.recycle_incoming
        && item.source_root == file.root_id
        && item.source_rel == file.relative_path
        && item
            .dest_root
            .as_deref()
            .is_none_or(|root| root == file.root_id)
        && item
            .dest_rel
            .as_deref()
            .is_none_or(|rel| rel == file.relative_path)
}

/// The tagging scripts job `job_id` was pinned with for `root_id` (falling back
/// to matching `profile_id` inside `root_profiles` for cross-root moves, then to
/// the job's top-level tagging scripts when it did not carry `root_profiles`).
fn job_tagging_scripts(
    conn: &Connection,
    job_id: &str,
    root_id: &str,
    profile_id: Option<&str>,
) -> rusqlite::Result<Option<Vec<ScriptPin>>> {
    let text: Option<String> = conn
        .prepare_cached(super::sql::JOB_TAGGING_SCRIPTS.text())?
        .query_row(params![job_id, root_id, profile_id], |row| row.get(0))
        .optional()?
        .flatten();
    Ok(text.and_then(|text| serde_json::from_str(&text).ok()))
}

/// An album's matches and file places, taken before it is planned: what a
/// record that it is organized is made from, and checked against.
pub struct BeforePlan {
    identities: Identities,
    paths: Vec<Option<String>>,
    /// The files' management state revisions, so a record written by
    /// anything else meanwhile (an upgrade, a plugin's file) is not
    /// overwritten.
    pub(super) states: HashMap<String, i64>,
    /// The album's scanned `source = 'folder'` artwork hash when planning began.
    folder_artwork_hash: Option<String>,
}

/// Preloaded DB snapshot for one album's organized-state check, loaded inside
/// a batched `read_long` snapshot so wide runs never check out the short pool
/// per album.
pub(super) struct PreloadedOrganized {
    states: Vec<TrackState>,
    identities: Identities,
    folder_artwork_hash: Option<String>,
}

/// Read an album's organized-state snapshot on an existing connection, reusing
/// a chunk-preloaded [`OverridesBatch`] and updating `known` with any newly
/// loaded job tagging scripts. Returns `None` if any file lacks a state row or
/// fails `written`.
#[allow(clippy::too_many_arguments)]
pub(super) fn read_organized_on(
    conn: &Connection,
    album_id: &str,
    files: &[FileAt<'_>],
    pins: &OrganizedPins<'_>,
    overrides: &OverridesBatch,
    known: &mut AppliedScripts,
    written: fn(&TrackState) -> bool,
) -> Result<Option<PreloadedOrganized>, ManagementError> {
    if files.is_empty() {
        return Ok(None);
    }
    let mut states = Vec::with_capacity(files.len());
    for file in files {
        let Some(state) = store::track_state(conn, file.track_id)? else {
            return Ok(None);
        };
        if !written(&state) {
            return Ok(None);
        }
        if let Some(job) = state.last_operation_job_id.as_deref() {
            let key = ScriptCacheKey {
                job_id: job.to_owned(),
                root_id: file.root_id.to_owned(),
                profile_id: state.profile_id.clone(),
            };
            if let std::collections::hash_map::Entry::Vacant(entry) = known.0.entry(key) {
                let loaded =
                    job_tagging_scripts(conn, job, file.root_id, state.profile_id.as_deref())?;
                entry.insert(loaded);
            }
        }
        states.push(state);
    }
    let identities = read_identities_with_overrides(conn, album_id, files, overrides)?;
    let folder_artwork_hash = if pins.tracks_folder_artwork_for(identities.release.as_deref()) {
        store::album_folder_artwork(conn, album_id)?.map(|art| art.content_hash)
    } else {
        None
    };
    Ok(Some(PreloadedOrganized {
        states,
        identities,
        folder_artwork_hash,
    }))
}

/// Evaluate a [`PreloadedOrganized`] snapshot against live filesystem stats.
pub(super) fn eval_organized(
    files: &[FileAt<'_>],
    snapshot: &PreloadedOrganized,
    pins: &OrganizedPins<'_>,
    sandbox: &Sandbox,
    applied: &AppliedScripts,
    written: fn(&TrackState) -> bool,
) -> Option<f64> {
    let mut last = 0.0f64;
    for ((file, state), identity) in files
        .iter()
        .zip(&snapshot.states)
        .zip(&snapshot.identities.files)
    {
        let live = automatic::path_revision(sandbox, file.root_id, file.relative_path);
        let facts = FileFacts {
            state,
            applied_scripts: state
                .last_operation_job_id
                .as_deref()
                .and_then(|job| {
                    applied.0.get(&ScriptCacheKey {
                        job_id: job.to_owned(),
                        root_id: file.root_id.to_owned(),
                        profile_id: state.profile_id.clone(),
                    })
                })
                .and_then(Option::as_deref),
            album_revision: snapshot.identities.album_revision,
            release: snapshot.identities.release.as_deref(),
            identity,
            live_path_revision: live.as_deref(),
            root_id: file.root_id,
            folder_artwork_hash: snapshot.folder_artwork_hash.as_deref(),
        };
        if !file_organized(pins, &facts, written) {
            return None;
        }
        last = last.max(state.managed_at.unwrap_or(0.0));
    }
    Some(last)
}

/// Preloaded DB snapshot for an album's [`BeforePlan`], captured inside a
/// batched `read_long` snapshot with zero filesystem I/O.
pub(super) struct PreloadedBeforePlan {
    identities: Identities,
    states: HashMap<String, i64>,
    folder_artwork_hash: Option<String>,
}

/// Capture the DB-backed fields of an album's [`BeforePlan`] on an existing
/// connection reusing a chunk-preloaded [`OverridesBatch`] and per-album state
/// revisions map. Filesystem `path_revision` stats are populated outside the
/// DB closure by [`finish_before_plan`].
pub(super) fn read_before_plan_on(
    conn: &Connection,
    album_id: &str,
    files: &[FileAt<'_>],
    overrides: &OverridesBatch,
    states: HashMap<String, i64>,
) -> Result<PreloadedBeforePlan, ManagementError> {
    let identities = read_identities_with_overrides(conn, album_id, files, overrides)?;
    let folder_artwork_hash =
        store::album_folder_artwork(conn, album_id)?.map(|art| art.content_hash);
    Ok(PreloadedBeforePlan {
        identities,
        states,
        folder_artwork_hash,
    })
}

/// Complete a [`PreloadedBeforePlan`] outside any DB read closure by statting
/// live file path revisions via `sandbox`.
pub(super) fn finish_before_plan(
    preloaded: PreloadedBeforePlan,
    files: &[FileAt<'_>],
    sandbox: &Sandbox,
) -> BeforePlan {
    let paths = files
        .iter()
        .map(|file| automatic::path_revision(sandbox, file.root_id, file.relative_path))
        .collect();
    BeforePlan {
        identities: preloaded.identities,
        paths,
        states: preloaded.states,
        folder_artwork_hash: preloaded.folder_artwork_hash,
    }
}

impl Management {
    /// Whether every file of the album is already organized under `pins`
    /// (see the module). An album with no files never is. A file whose
    /// place cannot be read (a link, gone) never is. Blocking.
    pub fn already_organized(
        &self,
        album_id: &str,
        files: &[FileAt<'_>],
        pins: &OrganizedPins<'_>,
        sandbox: &Sandbox,
        applied: &mut AppliedScripts,
    ) -> Result<bool, ManagementError> {
        Ok(self
            .organized_as(
                album_id,
                files,
                pins,
                sandbox,
                applied,
                TrackState::last_run_succeeded,
            )?
            .is_some())
    }

    /// Whether the album is as its last runs left it, under `pins`, with
    /// only the outside sources a plan could not read missing: organized
    /// in every way but that its files are recorded `managed`. When it
    /// is, the time the last of its files was recorded. Blocking.
    pub(super) fn organized_but_for_sources(
        &self,
        album_id: &str,
        files: &[FileAt<'_>],
        pins: &OrganizedPins<'_>,
        sandbox: &Sandbox,
    ) -> Result<Option<f64>, ManagementError> {
        self.organized_but_for_sources_cached(
            album_id,
            files,
            pins,
            sandbox,
            &mut AppliedScripts::default(),
        )
    }

    /// Cached variant of [`Self::organized_but_for_sources`] reusing an
    /// [`AppliedScripts`] map across albums. Blocking.
    pub(super) fn organized_but_for_sources_cached(
        &self,
        album_id: &str,
        files: &[FileAt<'_>],
        pins: &OrganizedPins<'_>,
        sandbox: &Sandbox,
        applied: &mut AppliedScripts,
    ) -> Result<Option<f64>, ManagementError> {
        self.organized_as(
            album_id,
            files,
            pins,
            sandbox,
            applied,
            TrackState::last_run_wrote,
        )
    }

    /// The check both share, with `written` saying which outcomes count:
    /// the time the last file was recorded, when every file is organized.
    fn organized_as(
        &self,
        album_id: &str,
        files: &[FileAt<'_>],
        pins: &OrganizedPins<'_>,
        sandbox: &Sandbox,
        applied: &mut AppliedScripts,
        written: fn(&TrackState) -> bool,
    ) -> Result<Option<f64>, ManagementError> {
        if files.is_empty() {
            return Ok(None);
        }
        let known = &applied.0;
        let read = self
            .parts
            .db
            .read_blocking("management.already_organized", |conn| {
                // A background read whose statements must agree: one
                // snapshot, so a run committing in between cannot pair one
                // file's old state with another's new one.
                let mut states = Vec::with_capacity(files.len());
                let mut scripts = Vec::new();
                for file in files {
                    let Some(state) = store::track_state(conn, file.track_id)? else {
                        return Ok::<_, ManagementError>(None);
                    };
                    if !written(&state) {
                        return Ok(None);
                    }
                    if let Some(job) = state.last_operation_job_id.as_deref() {
                        let key = ScriptCacheKey {
                            job_id: job.to_owned(),
                            root_id: file.root_id.to_owned(),
                            profile_id: state.profile_id.clone(),
                        };
                        if !known.contains_key(&key) && !scripts.iter().any(|(k, _)| k == &key) {
                            let loaded = job_tagging_scripts(
                                conn,
                                job,
                                file.root_id,
                                state.profile_id.as_deref(),
                            )?;
                            scripts.push((key, loaded));
                        }
                    }
                    states.push(state);
                }
                let identities = read_identities(conn, album_id, files)?;
                let folder_artwork_hash =
                    if pins.tracks_folder_artwork_for(identities.release.as_deref()) {
                        store::album_folder_artwork(conn, album_id)?.map(|art| art.content_hash)
                    } else {
                        None
                    };
                Ok(Some((states, identities, scripts, folder_artwork_hash)))
            })?;
        let Some((states, identities, scripts, folder_artwork_hash)) = read else {
            return Ok(None);
        };
        applied.0.extend(scripts);
        let mut last = 0.0f64;
        for ((file, state), identity) in files.iter().zip(&states).zip(&identities.files) {
            let live = automatic::path_revision(sandbox, file.root_id, file.relative_path);
            let facts = FileFacts {
                state,
                applied_scripts: state
                    .last_operation_job_id
                    .as_deref()
                    .and_then(|job| {
                        applied.0.get(&ScriptCacheKey {
                            job_id: job.to_owned(),
                            root_id: file.root_id.to_owned(),
                            profile_id: state.profile_id.clone(),
                        })
                    })
                    .and_then(Option::as_deref),
                album_revision: identities.album_revision,
                release: identities.release.as_deref(),
                identity,
                live_path_revision: live.as_deref(),
                root_id: file.root_id,
                folder_artwork_hash: folder_artwork_hash.as_deref(),
            };
            if !file_organized(pins, &facts, written) {
                return Ok(None);
            }
            last = last.max(state.managed_at.unwrap_or(0.0));
        }
        Ok(Some(last))
    }

    /// Record the album as organized by the preview `job_id` when its plan
    /// leaves every file exactly as it is (a lasting `Eligibility::Warning`
    /// is allowed in every mode), so the next wide preview leaves it out.
    /// Nothing is recorded when a file plans a change or has a reason, when
    /// a file's place or stat moved while it was planned (a hand edit landing
    /// then), or when its matches or kept values moved. A file restored to its
    /// original blocks recording except under explicit Direct Organize. Writes
    /// management state only, never a file. Returns whether it recorded.
    /// Blocking.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_organized(
        &self,
        album_id: &str,
        files: &[FileAt<'_>],
        items: &[PlannedItem],
        before: &BeforePlan,
        pins: &OrganizedPins<'_>,
        job_id: &str,
        sandbox: &Sandbox,
        mode: RecordMode,
    ) -> Result<bool, ManagementError> {
        if files.is_empty() || items.len() != files.len() {
            return Ok(false);
        }
        let allow_deferred = matches!(mode, RecordMode::Review | RecordMode::DirectApply);
        let mut matched_items: Vec<&PlannedItem> = Vec::with_capacity(files.len());
        for (file, path) in files.iter().zip(&before.paths) {
            let Some(item) = items
                .iter()
                .find(|item| item.track_id.as_deref() == Some(file.track_id))
            else {
                return Ok(false);
            };
            let now = automatic::path_revision(sandbox, file.root_id, file.relative_path);
            if !plans_no_change(item, file, allow_deferred) || path.is_none() || now != *path {
                return Ok(false);
            }
            matched_items.push(item);
        }
        let missed = matched_items
            .iter()
            .any(|item| !item.diff.deferred_sources.is_empty());
        // Only once every track in the album qualifies as no-change, resolve
        // any deferred source hashes so `written_sha256` is recorded cleanly.
        let mut found: Vec<String> = Vec::with_capacity(files.len());
        for ((file, path), item) in files.iter().zip(&before.paths).zip(&matched_items) {
            if !item.fingerprint.is_empty() {
                found.push(item.fingerprint.clone());
            } else {
                let Ok(file_path) = sandbox.resolve_no_symlink(file.root_id, file.relative_path)
                else {
                    return Ok(false);
                };
                let Ok(hashed) = crate::publish::paths::hash_regular_file(&file_path) else {
                    return Ok(false);
                };
                let after = automatic::path_revision_from_stat(
                    file.root_id,
                    file.relative_path,
                    hashed.stat,
                );
                if path.as_deref() != Some(after.as_str()) {
                    return Ok(false);
                }
                found.push(hashed.sha256);
            }
        }
        let now = self.parts.clock.now_secs();
        let retry = missed
            && self
                .managed_automatically(album_id)
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, album_id, "no retry queued for the sources a run missed");
                    false
                });
        self.parts
            .db
            .write_blocking(Lane::Background, "management.record_organized", |tx| {
                if read_identities(tx, album_id, files)? != before.identities
                    || super::takeover::state_revisions(tx, &[album_id.to_owned()])?
                        != before.states
                    || store::album_folder_artwork(tx, album_id)?.map(|art| art.content_hash)
                        != before.folder_artwork_hash
                {
                    return Ok::<_, ManagementError>(false);
                }
                if mode != RecordMode::DirectApply {
                    for file in files {
                        if store::track_state(tx, file.track_id)?
                            .is_some_and(|state| refuses_restored_track(mode, &state))
                        {
                            return Ok(false);
                        }
                    }
                }
                let identities = &before.identities;
                for ((((file, identity), path), sha), item) in files
                    .iter()
                    .zip(&identities.files)
                    .zip(&before.paths)
                    .zip(&found)
                    .zip(&matched_items)
                {
                    store::mark_managed(
                        tx,
                        &ManagedMark {
                            track_id: file.track_id,
                            root_id: file.root_id,
                            profile_id: pins.profile_id,
                            profile_revision: pins.profile_revision,
                            naming_revision: pins.naming_revision,
                            override_revision: identity.override_revision,
                            job_id,
                            album_identity_revision: identities.album_revision,
                            track_identity_revision: identity.track_revision,
                            release_mbid: identities.release.as_deref(),
                            release_track_mbid: identity.release_track.as_deref(),
                            path_revision: path.clone(),
                            found_sha256: Some(sha.as_str()),
                            sources_deferred: !item.diff.deferred_sources.is_empty(),
                            applied_folder_artwork_hash: before.folder_artwork_hash.as_deref(),
                        },
                        now,
                    )?;
                }
                if (mode == RecordMode::DirectApply && !missed) || retry {
                    super::automatic::after_run(tx, album_id, missed, now)?;
                }
                Ok(true)
            })
    }

    /// When a wide preview or Review updates re-planned an already-managed
    /// album whose folder cover changed and planned zero artwork changes
    /// (even if `record_organized` returned `false` because of unrelated
    /// deferred sources under `LocalCacheOnly` or a warning such as
    /// `never_replace_with_smaller`), advance ONLY `applied_folder_artwork_hash`
    /// on managed tracks whose state revision still matches `before.states`
    /// so subsequent previews do not loop. Blocking.
    pub(super) fn advance_folder_artwork_hash(
        &self,
        album_id: &str,
        files: &[FileAt<'_>],
        items: &[PlannedItem],
        before: &BeforePlan,
        pins: &OrganizedPins<'_>,
    ) -> Result<(), ManagementError> {
        let Some(folder_hash) = before.folder_artwork_hash.as_deref() else {
            return Ok(());
        };
        if !pins.tracks_folder_artwork_for(before.identities.release.as_deref()) {
            return Ok(());
        }
        if files.is_empty() || items.len() != files.len() {
            return Ok(());
        }
        let no_artwork_work = items.iter().all(|item| {
            item.eligibility.writes()
                && !item.diff.artwork_changed
                && !item
                    .desired
                    .artwork
                    .iter()
                    .any(|art| art.output_kind == "external_art")
                && !item
                    .diff
                    .deferred_sources
                    .iter()
                    .any(|source| source == "cover")
        });
        if !no_artwork_work {
            return Ok(());
        }
        self.parts.db.write_blocking(
            Lane::Background,
            "management.advance_folder_artwork_hash",
            |tx| {
                if store::album_folder_artwork(tx, album_id)?
                    .map(|art| art.content_hash)
                    .as_deref()
                    != Some(folder_hash)
                {
                    return Ok::<_, ManagementError>(());
                }
                for file in files {
                    let Some(&expected_revision) = before.states.get(file.track_id) else {
                        continue;
                    };
                    let Some(state) = store::track_state(tx, file.track_id)? else {
                        continue;
                    };
                    let same_profile = state.profile_id.as_deref() == Some(pins.profile_id)
                        && state.profile_revision.as_deref().is_some_and(|revision| {
                            revision == pins.profile_revision
                                || pins
                                    .older_profile_revisions
                                    .iter()
                                    .any(|older| older == revision)
                        });
                    if same_profile {
                        store::advance_folder_artwork_hash(
                            tx,
                            file.track_id,
                            folder_hash,
                            expected_revision,
                        )?;
                    }
                }
                Ok(())
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn organized_state() -> TrackState {
        TrackState {
            profile_id: Some("profile".to_owned()),
            profile_revision: Some("profile-rev".to_owned()),
            naming_revision: Some("naming-rev".to_owned()),
            override_revision: Some("0".to_owned()),
            root_id: Some("music".to_owned()),
            outcome: Some("succeeded".to_owned()),
            managed_at: Some(1.0),
            album_identity_revision: Some(3),
            track_identity_revision: Some(5),
            path_revision: Some("path-rev".to_owned()),
            last_operation_job_id: Some("job".to_owned()),
            applied_release_mbid: Some("release".to_owned()),
            applied_release_track_mbid: Some("release-track".to_owned()),
            applied_folder_artwork_hash: Some("folder-hash".to_owned()),
        }
    }

    fn scripts() -> Vec<ScriptPin> {
        vec![
            ScriptPin {
                id: "a".to_owned(),
                revision: "1".to_owned(),
            },
            ScriptPin {
                id: "b".to_owned(),
                revision: "1".to_owned(),
            },
        ]
    }

    fn pins(
        expected_root: Option<&str>,
        tracks_local_folder_artwork: bool,
        tracks_unmatched_folder_artwork: bool,
    ) -> OrganizedPins<'_> {
        OrganizedPins {
            profile_id: "profile",
            profile_revision: "profile-rev",
            older_profile_revisions: Vec::new(),
            naming_revision: "naming-rev",
            tagging_scripts: scripts(),
            expected_root,
            tracks_local_folder_artwork,
            tracks_unmatched_folder_artwork,
        }
    }

    /// One input changed from the organized case.
    struct Case {
        name: &'static str,
        state: TrackState,
        applied: Option<Vec<ScriptPin>>,
        album: Option<u64>,
        release: Option<&'static str>,
        track: Option<u64>,
        release_track: Option<&'static str>,
        overrides: u64,
        live: Option<&'static str>,
        expected_root: Option<&'static str>,
        tracks_local_folder_artwork: bool,
        tracks_unmatched_folder_artwork: bool,
        folder_artwork_hash: Option<&'static str>,
    }

    fn organized() -> Case {
        Case {
            name: "organized",
            state: organized_state(),
            applied: Some(scripts()),
            album: Some(3),
            release: Some("release"),
            track: Some(5),
            release_track: Some("release-track"),
            overrides: 0,
            live: Some("path-rev"),
            expected_root: None,
            tracks_local_folder_artwork: true,
            tracks_unmatched_folder_artwork: true,
            folder_artwork_hash: Some("folder-hash"),
        }
    }

    fn judge(case: &Case) -> bool {
        judge_as(case, TrackState::last_run_succeeded)
    }

    fn judge_as(case: &Case, written: fn(&TrackState) -> bool) -> bool {
        file_organized(
            &pins(
                case.expected_root,
                case.tracks_local_folder_artwork,
                case.tracks_unmatched_folder_artwork,
            ),
            &FileFacts {
                state: &case.state,
                applied_scripts: case.applied.as_deref(),
                album_revision: case.album,
                release: case.release,
                identity: &FileIdentity {
                    track_revision: case.track,
                    release_track: case.release_track.map(str::to_owned),
                    override_revision: case.overrides,
                },
                live_path_revision: case.live,
                root_id: "music",
                folder_artwork_hash: case.folder_artwork_hash,
            },
            written,
        )
    }

    /// A file counts as organized only while every input matches what its
    /// last applied run recorded: each one changed alone plans it again.
    #[test]
    fn a_file_is_organized_only_while_every_input_matches_its_run() {
        assert!(judge(&organized()), "the unchanged file is organized");
        let changed = |name, edit: &dyn Fn(&mut Case)| {
            let mut case = organized();
            case.name = name;
            edit(&mut case);
            case
        };
        let cases = [
            changed("an undo left it managed", &|case| {
                case.state.outcome = Some("managed".to_owned())
            }),
            changed("restored to its original", &|case| {
                case.state.outcome = Some("restored".to_owned())
            }),
            changed("another profile", &|case| {
                case.state.profile_id = Some("other".to_owned())
            }),
            changed("the profile was edited", &|case| {
                case.state.profile_revision = Some("old".to_owned())
            }),
            changed("the naming script was edited", &|case| {
                case.state.naming_revision = Some("old".to_owned())
            }),
            changed("a tagging script was edited", &|case| {
                case.applied.as_mut().expect("scripts")[1].revision = "0".to_owned()
            }),
            changed("the tagging scripts run in another order", &|case| {
                case.applied.as_mut().expect("scripts").reverse()
            }),
            changed("a tagging script was added", &|case| {
                case.applied.as_mut().expect("scripts").pop();
            }),
            changed("the applied job's scripts are unknown", &|case| {
                case.applied = None
            }),
            changed("the run moves it into another folder", &|case| {
                case.expected_root = Some("archive")
            }),
            changed("it was organized in another folder", &|case| {
                case.state.root_id = Some("archive".to_owned())
            }),
            changed("another edition", &|case| case.album = Some(4)),
            changed("the album has no edition", &|case| case.album = None),
            changed("the state names no edition", &|case| {
                case.state.album_identity_revision = None
            }),
            changed("the match was chosen again on another release", &|case| {
                case.release = Some("other")
            }),
            changed("the album has no release", &|case| case.release = None),
            changed("the state names no release", &|case| {
                case.state.applied_release_mbid = None;
                case.release = None;
            }),
            changed("another track match", &|case| case.track = Some(6)),
            changed("the file sits on another release track", &|case| {
                case.release_track = Some("other")
            }),
            changed("the state names no release track", &|case| {
                case.state.applied_release_track_mbid = None;
                case.release_track = None;
            }),
            changed("the file has no track match", &|case| case.track = None),
            changed("the state names no track match", &|case| {
                case.state.track_identity_revision = None
            }),
            changed("the file changed or moved", &|case| {
                case.live = Some("other")
            }),
            changed("the file cannot be read", &|case| case.live = None),
            changed("no place was recorded", &|case| {
                case.state.path_revision = None;
                case.live = None;
            }),
            changed("a kept tag value changed", &|case| case.overrides = 1),
            changed("a new folder cover appeared", &|case| {
                case.state.applied_folder_artwork_hash = None;
                case.folder_artwork_hash = Some("new-folder-hash");
            }),
            changed("the folder cover was replaced", &|case| {
                case.folder_artwork_hash = Some("replaced-folder-hash");
            }),
        ];
        for case in &cases {
            assert!(!judge(case), "{}: must be planned again", case.name);
        }
        let mut moved_there = organized();
        moved_there.state.root_id = Some("archive".to_owned());
        moved_there.expected_root = Some("archive");
        assert!(
            judge(&moved_there),
            "already in the folder the run moves files into"
        );
        // A file whose run missed a source is left `managed`: organized
        // in every way but that, so only its retry plans it again.
        let mut missed = organized();
        missed.state.outcome = Some("managed".to_owned());
        assert!(judge_as(&missed, TrackState::last_run_wrote));
        missed.live = Some("other");
        assert!(
            !judge_as(&missed, TrackState::last_run_wrote),
            "changed since its run"
        );
    }

    /// Review updates do not record over a track a baseline restore put back;
    /// only explicit Direct Organize does, while wide previews leave restored
    /// tracks alone too.
    #[test]
    fn review_updates_do_not_record_over_a_restored_track() {
        let mut restored = organized_state();
        restored.outcome = Some("restored".to_owned());
        let succeeded = organized_state();
        assert!(refuses_restored_track(RecordMode::Review, &restored));
        assert!(refuses_restored_track(RecordMode::Preview, &restored));
        assert!(!refuses_restored_track(RecordMode::DirectApply, &restored));
        assert!(!refuses_restored_track(RecordMode::Review, &succeeded));
    }

    /// A file left as it is may keep a lasting warning or wait for a source:
    /// Preview (allow_deferred false) accepts lasting warnings but not deferred
    /// sources, while Review and DirectOrganize accept both. Taken-over,
    /// blocked, and changed files fail in both.
    #[test]
    fn a_file_left_as_it_is_may_keep_a_lasting_warning_or_wait_for_a_source() {
        use super::super::models::{DesiredDocument, Eligibility, ItemDiff, ItemFacts};
        let file = FileAt {
            track_id: "track",
            root_id: "music",
            relative_path: "a/01.flac",
        };
        let item = |eligibility| PlannedItem {
            ordinal: 0,
            bundle_ordinal: 0,
            album_id: "album".to_owned(),
            artist_id: None,
            album_revision: 1,
            track_id: Some("track".to_owned()),
            source_root: "music".to_owned(),
            source_rel: "a/01.flac".to_owned(),
            dest_root: None,
            dest_rel: None,
            eligibility,
            estimated_bytes: 0,
            fingerprint: "sha".to_owned(),
            desired: DesiredDocument::default(),
            diff: ItemDiff::default(),
            facts: ItemFacts::default(),
        };
        assert!(plans_no_change(&item(Eligibility::Eligible), &file, false));
        let mut benign_warn = item(Eligibility::Warning);
        benign_warn
            .facts
            .warnings
            .push("cover.jpg is larger than the archive's cover, so it is kept.".to_owned());
        assert!(
            plans_no_change(&benign_warn, &file, false),
            "a lasting warning is left as it is"
        );
        assert!(plans_no_change(&benign_warn, &file, true));

        let mut unread = item(Eligibility::Eligible);
        unread.diff.deferred_sources = vec!["cover".to_owned()];
        assert!(
            !plans_no_change(&unread, &file, false),
            "a source left unread is looked at again by a wide preview"
        );
        assert!(
            plans_no_change(&unread, &file, true),
            "Review and DirectOrganize record lookup-only albums"
        );

        let mut taken_over = item(Eligibility::Warning);
        taken_over
            .facts
            .warnings
            .push(super::super::reasons::TAKEN_OVER_WARNING.to_owned());
        assert!(!plans_no_change(&taken_over, &file, false));
        assert!(!plans_no_change(&taken_over, &file, true));

        let blocked = item(Eligibility::Blocked);
        assert!(!plans_no_change(&blocked, &file, false));
        assert!(!plans_no_change(&blocked, &file, true));

        let mut changed = item(Eligibility::Eligible);
        changed.diff.tags_changed = true;
        assert!(!plans_no_change(&changed, &file, false));
        assert!(!plans_no_change(&changed, &file, true));
    }
}
