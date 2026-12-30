//! Per-track management state, folder artwork tracking, and persistent
//! tag-editor overrides stored alongside library management jobs.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use crate::clock::at_secs;
use crate::management::models::TagScope;
use crate::management::sql::{self, AlbumFolderArtwork, OverrideSubject, TrackStateRow};
use crate::publish::snapshots::sha256_hex;

/// What a profile run left on one file, so automatic management can tell
/// a file it already manages from one it has not seen.
pub struct ManagedMark<'a> {
    pub track_id: &'a str,
    pub root_id: &'a str,
    pub profile_id: &'a str,
    pub profile_revision: &'a str,
    pub naming_revision: &'a str,
    pub override_revision: u64,
    pub job_id: &'a str,
    /// The album's and the file's match revisions the run wrote from.
    pub album_identity_revision: Option<u64>,
    pub track_identity_revision: Option<u64>,
    /// The release and release track the run wrote from.
    pub release_mbid: Option<&'a str>,
    pub release_track_mbid: Option<&'a str>,
    /// The file's place and stat signature after the run.
    pub path_revision: Option<String>,
    /// The file's SHA-256 as the plan read it, for a file the run left as
    /// it found it. `None` for a file the run published: the commit
    /// recorded the bytes it placed, and the plan's hash is of the bytes
    /// before the write.
    pub found_sha256: Option<&'a str>,
    /// The plan could not read an outside source for the file (genres,
    /// lyrics, a cover, AcoustID): it is recorded `managed`, not
    /// `succeeded`, so it does not count as organized.
    pub sources_deferred: bool,
    /// The folder cover's content hash (or the written external cover's
    /// `blob_sha256`) that this track was organized against.
    pub applied_folder_artwork_hash: Option<&'a str>,
}

/// Record that a profile run wrote (or left as it wanted) one file.
pub fn mark_managed(
    tx: &Transaction<'_>,
    mark: &ManagedMark<'_>,
    now: f64,
) -> rusqlite::Result<()> {
    let revision = |value: Option<u64>| value.and_then(|value| i64::try_from(value).ok());
    tx.execute(
        crate::management::sql::WRITE_MANAGED_STATE.text(),
        params![
            mark.track_id,
            mark.profile_id,
            mark.profile_revision,
            mark.naming_revision,
            mark.override_revision.to_string(),
            mark.job_id,
            mark.root_id,
            crate::clock::ms(now),
            mark.path_revision,
            mark.found_sha256,
            if mark.sources_deferred {
                "managed"
            } else {
                "succeeded"
            },
            mark.applied_folder_artwork_hash,
        ],
    )?;
    tx.execute(
        crate::management::sql::WRITE_MANAGED_IDENTITY.text(),
        params![
            mark.track_id,
            revision(mark.album_identity_revision),
            revision(mark.track_identity_revision),
            mark.release_mbid,
            mark.release_track_mbid,
        ],
    )?;
    Ok(())
}

/// Record that a baseline restore put one file back to its original:
/// automatic management leaves it alone until it is activated again.
pub fn mark_restored(
    tx: &Transaction<'_>,
    track_id: &str,
    job_id: &str,
    now: f64,
) -> rusqlite::Result<()> {
    tx.execute(
        crate::management::sql::WRITE_RESTORED_STATE.text(),
        params![track_id, job_id, crate::clock::ms(now)],
    )?;
    tx.execute(
        crate::management::sql::DROP_MANAGED_IDENTITY.text(),
        params![track_id],
    )?;
    Ok(())
}

/// Record that an undo put one file back to its prior management state
/// (or cleared its profile/identity columns when it was unmanaged before),
/// keeping `last_operation_job_id` non-NULL and `last_outcome = 'undone'`.
pub fn mark_undone(
    tx: &Transaction<'_>,
    track_id: &str,
    prior: Option<&crate::publish::undo::PriorManagementState>,
    job_id: &str,
    now: f64,
) -> rusqlite::Result<()> {
    let applied_profile_id = prior.and_then(|p| p.applied_profile_id.as_deref());
    let (
        applied_profile_revision,
        applied_naming_script_revision,
        applied_override_revision,
        managed_root_id,
        managed_path_revision,
    ) = if applied_profile_id.is_some() {
        (
            prior.and_then(|p| p.applied_profile_revision.as_deref()),
            prior.and_then(|p| p.applied_naming_script_revision.as_deref()),
            prior.and_then(|p| p.applied_override_revision.as_deref()),
            prior.and_then(|p| p.managed_root_id.as_deref()),
            prior.and_then(|p| p.managed_path_revision.as_deref()),
        )
    } else {
        (None, None, None, None, None)
    };
    tx.execute(
        crate::management::sql::WRITE_UNDONE_STATE.text(),
        params![
            track_id,
            applied_profile_id,
            applied_profile_revision,
            applied_naming_script_revision,
            applied_override_revision,
            managed_root_id,
            managed_path_revision,
            job_id,
            crate::clock::ms(now),
        ],
    )?;
    if let Some(prior) = prior.filter(|p| p.applied_profile_id.is_some()) {
        tx.execute(
            crate::management::sql::WRITE_MANAGED_IDENTITY.text(),
            params![
                track_id,
                prior.applied_album_identity_revision,
                prior.applied_track_identity_revision,
                prior.applied_release_mbid.as_deref(),
                prior.applied_release_track_mbid.as_deref(),
            ],
        )?;
    } else {
        tx.execute(
            crate::management::sql::DROP_MANAGED_IDENTITY.text(),
            params![track_id],
        )?;
    }
    Ok(())
}

/// One file's management state, as automatic management compares it.
#[derive(Debug, Clone, Default)]
pub struct TrackState {
    pub profile_id: Option<String>,
    pub profile_revision: Option<String>,
    pub naming_revision: Option<String>,
    pub override_revision: Option<String>,
    pub root_id: Option<String>,
    pub outcome: Option<String>,
    pub managed_at: Option<f64>,
    pub album_identity_revision: Option<i64>,
    pub track_identity_revision: Option<i64>,
    pub path_revision: Option<String>,
    /// The job that last wrote the file.
    pub last_operation_job_id: Option<String>,
    /// The release and release track the file was written from.
    pub applied_release_mbid: Option<String>,
    pub applied_release_track_mbid: Option<String>,
    /// The scanned folder cover content hash this track was last organized
    /// against.
    pub applied_folder_artwork_hash: Option<String>,
}

impl TrackState {
    /// The last run wrote this file. `last_outcome` has no closed set: the
    /// publisher keeps other text there too, so it stays text.
    pub fn last_run_succeeded(&self) -> bool {
        self.outcome.as_deref() == Some("succeeded")
    }

    /// The last run wrote this file, or it was published and left
    /// `managed` (a source its plan could not read, an undo).
    pub fn last_run_wrote(&self) -> bool {
        self.last_run_succeeded() || self.outcome.as_deref() == Some("managed")
    }

    /// A baseline restore put this file back last.
    pub fn restored(&self) -> bool {
        self.outcome.as_deref() == Some("restored")
    }
}

pub fn track_state(conn: &Connection, track_id: &str) -> rusqlite::Result<Option<TrackState>> {
    conn.query_row(
        crate::management::sql::TRACK_STATE.text(),
        params![track_id],
        TrackStateRow::read,
    )
    .optional()
    .map(|row| {
        row.map(|row| TrackState {
            profile_id: row.applied_profile_id,
            profile_revision: row.applied_profile_revision,
            naming_revision: row.applied_naming_script_revision,
            override_revision: row.applied_override_revision,
            root_id: row.managed_root_id,
            outcome: row.last_outcome,
            managed_at: row.last_managed_at.map(at_secs),
            album_identity_revision: row.applied_album_identity_revision,
            track_identity_revision: row.applied_track_identity_revision,
            path_revision: row.managed_path_revision,
            last_operation_job_id: row.last_operation_job_id,
            applied_release_mbid: row.applied_release_mbid,
            applied_release_track_mbid: row.applied_release_track_mbid,
            applied_folder_artwork_hash: row.applied_folder_artwork_hash,
        })
    })
}

/// A scanned folder cover row on an album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderArtwork {
    pub version: i64,
    pub content_hash: String,
}

/// Read an album's scanned `source = 'folder'` artwork version and content hash.
pub fn album_folder_artwork(
    conn: &Connection,
    album_id: &str,
) -> rusqlite::Result<Option<FolderArtwork>> {
    conn.query_row(
        crate::management::sql::ALBUM_FOLDER_ARTWORK.text(),
        params![album_id],
        AlbumFolderArtwork::read,
    )
    .optional()
    .map(|row| {
        row.map(|row| FolderArtwork {
            version: row.version,
            content_hash: row.content_hash,
        })
    })
}

/// Read an album's scanned `source = 'folder'` artwork file path (`source_locator`).
pub fn album_folder_artwork_file(
    conn: &Connection,
    album_id: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        crate::management::sql::ALBUM_FOLDER_ARTWORK_FILE.text(),
        params![album_id],
        |row| row.get(0),
    )
    .optional()
}

/// Advance only `applied_folder_artwork_hash` on a managed track whose row
/// revision still matches `expected_row_revision`.
pub fn advance_folder_artwork_hash(
    tx: &Transaction<'_>,
    track_id: &str,
    folder_artwork_hash: &str,
    expected_row_revision: i64,
) -> rusqlite::Result<usize> {
    tx.execute(
        crate::management::sql::ADVANCE_FOLDER_ARTWORK_HASH.text(),
        params![track_id, folder_artwork_hash, expected_row_revision],
    )
}

/// Distinct live album ids of clean, non-blocked bundles in `job_id` that
/// planned zero file changes (so their overrides can still be committed).
pub fn unchanged_clean_albums(conn: &Connection, job_id: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare_cached(sql::UNCHANGED_CLEAN_ALBUMS.text())?;
    let rows = stmt.query_map(params![job_id], |row| row.get(0))?;
    rows.collect()
}

/// Save (or drop) the overrides a tag edit asked to keep for `album_id`. Safe
/// to run twice: an override is found by its subject and field, and its id is
/// derived from the job and subject, so a retry updates the same row.
pub fn save_tag_edit(
    tx: &Transaction<'_>,
    edit: &crate::management::models::TagEditIntent,
    album_id: &str,
    job_id: &str,
    actor: Option<&str>,
    now: f64,
) -> rusqlite::Result<()> {
    let now = crate::clock::ms(now);
    use crate::management::models::TagEditMode;
    if edit.mode == TagEditMode::WriteOnce {
        return Ok(());
    }
    for field in &edit.fields {
        let album = field.subject_kind == TagScope::Album;
        let (subject_id, subject) = if album {
            (album_id, OverrideSubject::Album)
        } else {
            (edit.local_track_id.as_str(), OverrideSubject::Track)
        };
        if album && field.field_name == "genre" {
            // Track-level genre overrides apply after album-level ones; clear
            // them so an album-level genre save or reset actually takes effect.
            tx.execute(
                crate::management::sql::DROP_ALBUM_TRACK_OVERRIDES.text(),
                params![album_id, field.field_name],
            )?;
        }
        if edit.mode == TagEditMode::ResetCanonical {
            tx.execute(
                &crate::management::sql::drop_override(subject),
                params![field.subject_kind, subject_id, field.field_name],
            )?;
            continue;
        }
        let (mode, value) = match field.values.as_slice() {
            [] => ("clear", serde_json::Value::Null),
            [one] => ("replace", serde_json::Value::String(one.clone())),
            many => ("replace", serde_json::Value::from(many.to_vec())),
        };
        let updated = tx.execute(
            &crate::management::sql::change_override(subject),
            params![
                field.subject_kind,
                subject_id,
                field.field_name,
                value.to_string(),
                mode,
                actor,
                now
            ],
        )?;
        if updated > 0 {
            continue;
        }
        let id = sha256_hex(
            format!(
                "{job_id}\u{0}{}\u{0}{subject_id}\u{0}{}",
                field.subject_kind.as_str(),
                field.field_name
            )
            .as_bytes(),
        );
        tx.execute(
            &crate::management::sql::add_override(subject),
            params![
                &id[..32],
                field.subject_kind,
                subject_id,
                field.field_name,
                value.to_string(),
                mode,
                actor,
                now
            ],
        )?;
    }
    Ok(())
}

/// The override revisions a tag edit left on each file of one album:
/// track -> (after the edit, before it).
pub fn edit_override_revisions(
    conn: &Connection,
    job_id: &str,
    ordinal: i64,
) -> rusqlite::Result<std::collections::HashMap<String, (u64, u64)>> {
    let raw: Option<String> = conn
        .prepare_cached(crate::management::sql::EDIT_OVERRIDE_REVISIONS.text())?
        .query_row(params![job_id, ordinal], |row| row.get(0))
        .optional()?
        .flatten();
    Ok(raw
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default())
}

/// Per-bundle-ordinal map from track id to `(before_revision, after_revision)`
/// recorded by tag-edit work items.
pub(in crate::management) type BundleEditOverrideRevisions =
    HashMap<i64, HashMap<String, (u64, u64)>>;

/// Batched override revision maps recorded by tag-edit work items for `job_id`
/// across `ordinals`.
pub(in crate::management) fn edit_override_revisions_for_ordinals(
    conn: &Connection,
    job_id: &str,
    ordinals: &[i64],
) -> rusqlite::Result<BundleEditOverrideRevisions> {
    const CHUNK: usize = 500;
    let mut out = HashMap::new();
    if ordinals.is_empty() {
        return Ok(out);
    }
    let mut stmt =
        conn.prepare_cached(crate::management::sql::EDIT_OVERRIDE_REVISIONS_FOR_ORDINALS.text())?;
    for chunk in ordinals.chunks(CHUNK) {
        let ordinals_json = serde_json::to_string(chunk)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        for row in stmt.query_map(
            params![job_id, ordinals_json],
            sql::OrdinalOverrideRevisionsRow::read,
        )? {
            let row = row?;
            if let Some(parsed) = row
                .raw
                .and_then(|raw| serde_json::from_str::<HashMap<String, (u64, u64)>>(&raw).ok())
            {
                out.insert(row.ordinal, parsed);
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct OverrideEntry {
    id: String,
    field_name: String,
    mode: String,
    value_json: String,
    row_revision: i64,
}

/// Preloaded album- and track-level tag overrides for a batch of albums and
/// tracks. Produces byte-identical [`crate::management::planner::Overrides`] (fields and
/// seal revision) to [`crate::management::planner::overrides`] in O(1) per track.
#[derive(Debug, Clone, Default)]
pub struct OverridesBatch {
    album_rows: HashMap<String, Vec<OverrideEntry>>,
    track_rows: HashMap<String, Vec<OverrideEntry>>,
}

impl OverridesBatch {
    /// Materialize [`crate::management::planner::Overrides`] for `(album_id, track_id)`.
    pub fn for_track(
        &self,
        album_id: &str,
        track_id: &str,
    ) -> crate::management::planner::Overrides {
        let mut fields = Vec::new();
        let mut fingerprint = String::new();
        for entry in self
            .album_rows
            .get(album_id)
            .into_iter()
            .flatten()
            .chain(self.track_rows.get(track_id).into_iter().flatten())
        {
            fingerprint.push_str(&format!("{}:{};", entry.id, entry.row_revision));
            if let Some(field) = crate::management::profile::tag_field(&entry.field_name) {
                fields.push((
                    field,
                    entry.mode.clone(),
                    parse_override_values(&entry.value_json),
                ));
            }
        }
        crate::management::planner::Overrides {
            fields,
            revision: if fingerprint.is_empty() {
                0
            } else {
                crate::management::profile::seal_revision(&fingerprint)
            },
        }
    }

    /// The seal revision of `(album_id, track_id)` without allocating decoded
    /// tag fields.
    pub fn revision_for(&self, album_id: &str, track_id: &str) -> u64 {
        let mut fingerprint = String::new();
        for entry in self
            .album_rows
            .get(album_id)
            .into_iter()
            .flatten()
            .chain(self.track_rows.get(track_id).into_iter().flatten())
        {
            fingerprint.push_str(&format!("{}:{};", entry.id, entry.row_revision));
        }
        if fingerprint.is_empty() {
            0
        } else {
            crate::management::profile::seal_revision(&fingerprint)
        }
    }
}

fn parse_override_values(json: &str) -> Vec<String> {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(serde_json::Value::Array(values)) => values
            .into_iter()
            .map(|value| match value {
                serde_json::Value::String(text) => text,
                other => other.to_string(),
            })
            .collect(),
        Ok(serde_json::Value::Null) | Err(_) => Vec::new(),
        Ok(serde_json::Value::String(text)) => vec![text],
        Ok(other) => vec![other.to_string()],
    }
}

/// Batch-load album-level and track-level tag overrides for `album_ids` and
/// `track_ids` in 500-ID `json_each` chunks using `prepare_cached`.
///
/// Album rows are ordered by `(field_name, id)` and track rows by
/// `(field_name, id)`, so concatenating album rows then track rows reproduces
/// `OVERRIDES`'s `ORDER BY subject_kind ('album' < 'track'), field_name, id`.
pub fn load_overrides_for_albums(
    conn: &Connection,
    album_ids: &[String],
    track_ids: &[String],
) -> rusqlite::Result<OverridesBatch> {
    const CHUNK: usize = 500;
    let mut batch = OverridesBatch::default();

    let mut unique_albums: Vec<&str> = album_ids.iter().map(String::as_str).collect();
    unique_albums.sort_unstable();
    unique_albums.dedup();
    if !unique_albums.is_empty() {
        let mut stmt = conn.prepare_cached(sql::ALBUM_OVERRIDES_FOR_ALBUMS.text())?;
        for chunk in unique_albums.chunks(CHUNK) {
            let ids_json = serde_json::to_string(chunk)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
            for row in stmt.query_map(
                params![ids_json, Option::<&str>::None],
                sql::AlbumOverrideBatchRow::read,
            )? {
                let row = row?;
                batch
                    .album_rows
                    .entry(row.local_album_id)
                    .or_default()
                    .push(OverrideEntry {
                        id: row.id,
                        field_name: row.field_name,
                        mode: row.mode.as_str().to_owned(),
                        value_json: row.value_json,
                        row_revision: row.row_revision,
                    });
            }
        }
    }

    let mut unique_tracks: Vec<&str> = track_ids.iter().map(String::as_str).collect();
    unique_tracks.sort_unstable();
    unique_tracks.dedup();
    if !unique_tracks.is_empty() {
        let mut stmt = conn.prepare_cached(sql::TRACK_OVERRIDES_FOR_TRACKS.text())?;
        for chunk in unique_tracks.chunks(CHUNK) {
            let ids_json = serde_json::to_string(chunk)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
            for row in stmt.query_map(params![ids_json], sql::TrackOverrideByIdRow::read)? {
                let row = row?;
                batch
                    .track_rows
                    .entry(row.local_track_id)
                    .or_default()
                    .push(OverrideEntry {
                        id: row.id,
                        field_name: row.field_name,
                        mode: row.mode.as_str().to_owned(),
                        value_json: row.value_json,
                        row_revision: row.row_revision,
                    });
            }
        }
    }

    Ok(batch)
}

/// Load [`crate::management::planner::Overrides`] for every track in `track_ids` belonging
/// to `album_id` in one batched snapshot, returning entries in `track_ids` order.
pub fn load_overrides_for_album(
    conn: &Connection,
    album_id: &str,
    track_ids: &[String],
) -> rusqlite::Result<Vec<crate::management::planner::Overrides>> {
    let batch = load_overrides_for_albums(conn, &[album_id.to_owned()], track_ids)?;
    Ok(track_ids
        .iter()
        .map(|track_id| batch.for_track(album_id, track_id))
        .collect())
}

/// Put the kept values back the way they were before a tag edit for `album_id`,
/// once its undo is written: an override the edit made goes, one it changed or
/// dropped (including snapshotted track-level overrides) comes back.
pub fn revert_tag_edit(
    tx: &Transaction<'_>,
    edit: &crate::management::models::TagEditIntent,
    album_id: &str,
    job_id: &str,
    now: f64,
) -> rusqlite::Result<()> {
    let now = crate::clock::ms(now);
    use crate::management::models::TagEditMode;
    if edit.mode == TagEditMode::WriteOnce {
        return Ok(());
    }
    let album_snap = edit.album_snapshots.get(album_id);
    for field in &edit.fields {
        let album = field.subject_kind == TagScope::Album;
        let (subject_id, subject) = if album {
            (album_id, OverrideSubject::Album)
        } else {
            (edit.local_track_id.as_str(), OverrideSubject::Track)
        };
        let prev = if album
            && field.field_name == "genre"
            && let Some(snap) = album_snap
        {
            snap.previous_album_overrides
                .get(&field.field_name)
                .map(|ov| (ov.id.clone(), ov.value_json.clone(), ov.mode.clone()))
        } else {
            field.previous.as_ref().map(|(value, mode)| {
                let id = field.override_id.clone().unwrap_or_else(|| {
                    sha256_hex(
                        format!(
                            "{job_id}\u{0}undo\u{0}{subject_id}\u{0}{}",
                            field.field_name
                        )
                        .as_bytes(),
                    )[..32]
                        .to_owned()
                });
                (id, value.clone(), mode.clone())
            })
        };
        match prev {
            None => {
                tx.execute(
                    &crate::management::sql::drop_override(subject),
                    params![field.subject_kind, subject_id, field.field_name],
                )?;
            }
            Some((id, value, mode)) => {
                let updated = tx.execute(
                    &crate::management::sql::restore_override(subject),
                    params![
                        field.subject_kind,
                        subject_id,
                        field.field_name,
                        value,
                        mode,
                        now
                    ],
                )?;
                if updated == 0 {
                    tx.execute(
                        &crate::management::sql::readd_override(subject),
                        params![
                            id,
                            field.subject_kind,
                            subject_id,
                            field.field_name,
                            value,
                            mode,
                            now
                        ],
                    )?;
                }
            }
        }
    }
    if let Some(snap) = album_snap {
        for track_ov in &snap.cleared_track_overrides {
            let Some(track_id) = track_ov.local_track_id.as_deref() else {
                continue;
            };
            let updated = tx.execute(
                &crate::management::sql::restore_override(OverrideSubject::Track),
                params![
                    TagScope::Track,
                    track_id,
                    track_ov.field_name,
                    track_ov.value_json,
                    track_ov.mode,
                    now
                ],
            )?;
            if updated == 0 {
                tx.execute(
                    &crate::management::sql::readd_override(OverrideSubject::Track),
                    params![
                        track_ov.id,
                        TagScope::Track,
                        track_id,
                        track_ov.field_name,
                        track_ov.value_json,
                        track_ov.mode,
                        now
                    ],
                )?;
            }
        }
    }
    Ok(())
}

/// Bump `library_operation_jobs` row and event revisions after an inline plan change.
pub fn bump_plan_changed(tx: &Transaction<'_>, job_id: &str) -> rusqlite::Result<()> {
    tx.prepare_cached(crate::jobs::sql::PLAN_CHANGED.text())?
        .execute(params![job_id])?;
    crate::jobs::bump_operation_stream(tx)
}

/// Look up the local track id currently indexed at `(root_id, relative_path)`.
pub fn lookup_track_at_path(
    conn: &Connection,
    root_id: &str,
    relative_path: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        crate::management::sql::PLAN_DUPLICATE.text(),
        params![root_id, relative_path],
        |row| row.get(0),
    )
    .optional()
}
