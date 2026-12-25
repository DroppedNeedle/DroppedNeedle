//! Album and artist-wide genre apply paths for the assisted album genre editor:
//! single-album synchronous plan + atomic commit/queue (including DB-only
//! `Clear override` on unmatched or rules-disabled albums) and opt-in
//! artist-wide asynchronous `direct_apply` jobs with per-album override
//! snapshots and Undo.

use std::collections::{BTreeMap, BTreeSet};

use droppedneedle_kernel::db::Lane;
use rusqlite::{OptionalExtension as _, params};

use super::enrich::{LiveSources, Source};
use super::genre::fold;
use super::genre_editor::{
    ApplyAlbumGenresRequest, ApplyAlbumGenresResponse, GenreEditScope, SkippedGenreAlbum,
    check_album_writable_for_artist, load_tracks_for_albums,
};
use super::models::{
    AlbumTagEditSnapshot, JobIntent, JobMode, ManagementError, Origin, PinnedProfile,
    SavedOverrideSnapshot, Selection, SelectionKind, Summary, TagEditField, TagEditIntent,
    TagEditMode, TagScope,
};
use super::planner::{self, PlanContext};
use super::profile::{self, CompiledScripts};
use super::selection::{self, AlbumScope};
use super::service::{JobSpec, Management, stale};
use super::sql::{
    self, AlbumOverrideBatchRow, ArtistAlbumRow, GenreEditorAlbumRow, TrackOverrideBatchRow,
};
use super::store::{self, NewJob};
use crate::jobs::{self, ManagementPhase, OperationJob, OperationKind};
use crate::publish::publisher::read_revision;
use crate::tags::{TagEdit, TagField, save};

/// Maximum genres a single album edit accepts.
const MAX_ALBUM_GENRES: usize = 32;

fn normalize_input_genres(raw: &[String]) -> Result<Vec<String>, ManagementError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = fold(trimmed);
        if seen.insert(key) {
            out.push(trimmed.to_owned());
        }
    }
    if out.len() > MAX_ALBUM_GENRES {
        return Err(ManagementError::Invalid(format!(
            "An album can carry at most {MAX_ALBUM_GENRES} genres."
        )));
    }
    if !out.is_empty() && !save::accepts(&TagEdit::new(TagField::Genre, out.clone())) {
        return Err(ManagementError::Invalid(
            "One or more genre values are not valid for audio tags.".to_owned(),
        ));
    }
    Ok(out)
}

pub(super) fn load_album_genre_snapshots(
    conn: &rusqlite::Connection,
    album_ids: &[String],
) -> rusqlite::Result<BTreeMap<String, AlbumTagEditSnapshot>> {
    let mut snapshots: BTreeMap<String, AlbumTagEditSnapshot> = album_ids
        .iter()
        .map(|id| (id.clone(), AlbumTagEditSnapshot::default()))
        .collect();
    if album_ids.is_empty() {
        return Ok(snapshots);
    }
    let json_ids = serde_json::to_string(album_ids).unwrap_or_else(|_| "[]".to_owned());
    let mut album_stmt = conn.prepare_cached(sql::ALBUM_OVERRIDES_FOR_ALBUMS.text())?;
    let album_rows = album_stmt
        .query_map(params![&json_ids, "genre"], AlbumOverrideBatchRow::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for row in album_rows {
        if let Some(snap) = snapshots.get_mut(&row.local_album_id) {
            snap.previous_album_overrides.insert(
                row.field_name.clone(),
                SavedOverrideSnapshot {
                    id: row.id,
                    subject_kind: TagScope::Album,
                    local_track_id: None,
                    field_name: row.field_name,
                    mode: row.mode.as_str().to_owned(),
                    value_json: row.value_json,
                },
            );
        }
    }
    let mut track_stmt = conn.prepare_cached(sql::ALBUM_TRACK_OVERRIDES_FOR_ALBUMS.text())?;
    let track_rows = track_stmt
        .query_map(params![&json_ids, "genre"], TrackOverrideBatchRow::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for row in track_rows {
        if let Some(snap) = snapshots.get_mut(&row.local_album_id) {
            snap.cleared_track_overrides.push(SavedOverrideSnapshot {
                id: row.id,
                subject_kind: TagScope::Track,
                local_track_id: Some(row.local_track_id),
                field_name: row.field_name,
                mode: row.mode.as_str().to_owned(),
                value_json: row.value_json,
            });
        }
    }
    Ok(snapshots)
}

impl Management {
    /// Apply genres to one album (synchronous plan + atomic commit/queue) or
    /// across all writable albums of its album artist (asynchronous background
    /// `direct_apply` job with per-album override snapshots and Undo). Blocking.
    pub fn apply_album_genres(
        &self,
        local_album_id: &str,
        request: ApplyAlbumGenresRequest,
        actor: &str,
    ) -> Result<ApplyAlbumGenresResponse, ManagementError> {
        self.refuse_while_off()?;
        let stored = self.settings()?;
        let registry = self.check_revisions(
            &stored,
            &request.expected_settings_revision,
            &request.expected_policy_revision,
        )?;
        let values = if request.mode == TagEditMode::ResetCanonical {
            Vec::new()
        } else {
            normalize_input_genres(&request.genres)?
        };
        let album = self
            .parts
            .db
            .read_blocking("management.apply_genre_album", |conn| {
                conn.prepare_cached(sql::GENRE_EDITOR_ALBUM.text())?
                    .query_row(params![local_album_id], GenreEditorAlbumRow::read)
                    .optional()?
                    .ok_or(ManagementError::NotFound(
                        "This album is not in the library.",
                    ))
            })?;

        match request.scope {
            GenreEditScope::Album => self.apply_single_album_genres(
                &album,
                &stored,
                &registry,
                request.mode,
                values,
                request.idempotency_key.as_deref(),
                actor,
            ),
            GenreEditScope::Artist => self.apply_artist_album_genres(
                &album,
                &stored,
                &registry,
                request.mode,
                values,
                request.idempotency_key.as_deref(),
                actor,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_single_album_genres(
        &self,
        album: &GenreEditorAlbumRow,
        stored: &droppedneedle_kernel::runtime_config::sections::LibraryManagement,
        registry: &crate::scan::RootRegistry,
        mode: TagEditMode,
        values: Vec<String>,
        idempotency_key: Option<&str>,
        actor: &str,
    ) -> Result<ApplyAlbumGenresResponse, ManagementError> {
        let scope = AlbumScope {
            album_id: album.id.clone(),
            album_revision: album.row_revision,
            track_ids: None,
        };
        let manage_unconfirmed = planner::manage_unconfirmed(&self.parts);
        let (tracks, snapshots, match_gate_blocked) =
            self.parts
                .db
                .read_blocking("management.single_genre_apply_state", |conn| {
                    let tracks = selection::tracks(conn, &scope)?;
                    let snapshots =
                        load_album_genre_snapshots(conn, std::slice::from_ref(&album.id))?;
                    let gate = planner::match_gate(conn, &album.id, manage_unconfirmed)?;
                    Ok::<_, ManagementError>((tracks, snapshots, gate.is_some()))
                })?;
        if tracks.is_empty() {
            return Err(ManagementError::NotFound(
                "This album has no indexed tracks.",
            ));
        }

        let effective = profile::effective_settings(stored);
        let folder_pinned = profile::pin_assignment(
            &effective,
            &profile::root_assignment(&effective, &album.root_id),
        )?;
        let identity = self.parts.identify_store.album_identity(&album.id)?;
        let is_matched = !match_gate_blocked
            && identity
                .as_ref()
                .is_some_and(|id| id.release_mbid.is_some() && id.release_group_mbid.is_some());
        let can_reset_to_rules = is_matched
            && folder_pinned.profile.genres.enabled
            && !profile::genre_kept(&folder_pinned.profile);

        let pinned = if mode == TagEditMode::ResetCanonical && can_reset_to_rules {
            profile::genre_reset_profile(&effective, &album.root_id)?
        } else {
            profile::tag_edit_profile(&effective, &album.root_id, &["genre".to_owned()])?
        };
        let selection = Selection {
            kind: SelectionKind::Albums,
            ids: vec![album.id.clone()],
            catalog_filter: None,
        };
        let selection_json = serde_json::to_string(&selection)?;
        let revisions = profile::revisions(stored, &pinned, registry.fingerprint());
        let caller_intent = TagEditIntent {
            local_track_id: String::new(),
            local_album_id: album.id.clone(),
            mode,
            fields: vec![TagEditField {
                field_name: "genre".to_owned(),
                subject_kind: TagScope::Album,
                values: values.clone(),
                override_id: None,
                expected_override_row_revision: None,
                previous: None,
            }],
            album_snapshots: BTreeMap::new(),
        };

        if let Some(key) = idempotency_key
            && let Some(existing_id) = self
                .parts
                .db
                .read_blocking("management.album_genre_key", |conn| {
                    Ok::<_, ManagementError>(store::job_for_key(conn, key)?)
                })?
        {
            return self.replay_album_genre_apply(
                &existing_id,
                GenreEditScope::Album,
                &selection_json,
                &revisions,
                &caller_intent,
                tracks.len() as i64,
                Vec::new(),
                actor,
            );
        }

        let album_snap = snapshots.get(&album.id);
        let has_existing_override = album_snap.is_some_and(|snap| {
            snap.previous_album_overrides.contains_key("genre")
                || !snap.cleared_track_overrides.is_empty()
        });
        if mode == TagEditMode::ResetCanonical && !has_existing_override {
            return Err(ManagementError::Invalid(
                "This album has no saved genre override to reset.".to_owned(),
            ));
        }
        let prev_album_ov = album_snap.and_then(|snap| snap.previous_album_overrides.get("genre"));
        let tag_edit_intent = TagEditIntent {
            local_track_id: String::new(),
            local_album_id: album.id.clone(),
            mode,
            fields: vec![TagEditField {
                field_name: "genre".to_owned(),
                subject_kind: TagScope::Album,
                values,
                override_id: prev_album_ov.map(|ov| ov.id.clone()),
                expected_override_row_revision: None,
                previous: prev_album_ov.map(|ov| (ov.value_json.clone(), ov.mode.clone())),
            }],
            album_snapshots: snapshots,
        };
        let mut full_intent = JobIntent {
            direct_apply: true,
            fetch_online: mode == TagEditMode::ResetCanonical && can_reset_to_rules,
            tag_edit: Some(tag_edit_intent.clone()),
            ..JobIntent::default()
        };
        full_intent.tagging_revision = profile::tagging_scripts_revision(&pinned.tagging_scripts);
        full_intent.touched_root_policy_revisions =
            self.touched_root_revisions(registry, &selection, None)?;

        let job_id = self.parts.ids.new_id();
        let (items, bundles) = if mode == TagEditMode::ResetCanonical && !can_reset_to_rules {
            // Unmatched album or profile genre rules disabled: clear DB
            // overrides only without modifying any files on disk.
            (Vec::new(), Vec::new())
        } else {
            let sandbox = self.parts.publishing.publish_sandbox().map_err(|error| {
                ManagementError::Conflict(format!("No library folder can be written: {error}"))
            })?;
            let scripts = CompiledScripts::new(&pinned);
            let live = if mode == TagEditMode::ResetCanonical {
                LiveSources::of([Source::Listenbrainz])
            } else {
                LiveSources::NONE
            };
            let ctx = PlanContext {
                parts: &self.parts,
                pinned: &pinned,
                scripts: &scripts,
                sandbox: &sandbox,
                registry,
                target_root: None,
                manage_unconfirmed,
                tag_edit: Some(&tag_edit_intent),
                job_id: &job_id,
                analysis_until: std::time::Instant::now() + planner::RUN_ANALYSIS_BUDGET,
                analysis_spent: std::sync::Mutex::default(),
                wide: false,
                activation_dry_run: false,
                live,
                persist_side_effects: false,
                hash_source_files: true,
                defer_unmanaged_hash: false,
                force_local_tags: false,
                persisted_blobs: std::sync::Mutex::default(),
                folders: std::sync::Mutex::default(),
            };
            let items = planner::plan_album(&ctx, &scope, &tracks, 0, 0, true, None)?;
            if let Some(blocked) = items.iter().find(|item| !item.eligibility.writes()) {
                let message = blocked
                    .reason()
                    .map(|reason| reason.message.clone())
                    .filter(|msg| !msg.is_empty())
                    .unwrap_or_else(|| "This genre edit cannot be applied right now.".to_owned());
                return Err(ManagementError::Conflict(message));
            }
            if mode == TagEditMode::ResetCanonical
                && items.iter().any(|item| {
                    item.diff
                        .deferred_sources
                        .iter()
                        .any(|source| source == "listenbrainz")
                })
            {
                return Err(ManagementError::Conflict(
                    "ListenBrainz genres could not be loaded right now, so the saved genre override was kept. Try again shortly or turn off ListenBrainz in your genre sources."
                        .to_owned(),
                ));
            }
            let has_changes = items.iter().any(|item| item.diff.changes_anything());
            if !has_changes && mode == TagEditMode::WriteOnce {
                return Err(ManagementError::Conflict(
                    "These files already have the selected genres.".to_owned(),
                ));
            }
            let mut bundles = Vec::new();
            for item in &items {
                if item.eligibility.writes()
                    && item.desired.plan.is_some()
                    && !bundles
                        .iter()
                        .any(|(ordinal, _, _)| *ordinal == item.bundle_ordinal)
                {
                    bundles.push((
                        item.bundle_ordinal,
                        item.album_id.clone(),
                        item.album_revision,
                    ));
                }
            }
            (items, bundles)
        };

        let mut summary = Summary {
            bundle_count: i64::from(!items.is_empty()),
            selected_item_count: Some(1),
            ..Summary::default()
        };
        for item in &items {
            summary.count(item);
        }
        summary.expanded_track_count = summary.item_count;

        let profile_json = serde_json::to_string(&pinned)?;
        let catalog_revision = self
            .parts
            .db
            .read_blocking("management.catalog_revision", |conn| {
                read_revision(conn).map_err(|error| ManagementError::Store(error.to_string()))
            })?;
        let now = self.parts.clock.now_secs();
        let expires_at = now + stored.preview_retention_hours.max(1) as f64 * 3600.0;
        let apply_key = idempotency_key
            .map(|key| format!("album-genre-apply:{key}"))
            .unwrap_or_else(|| format!("album-genre-apply:{job_id}"));
        let affected_tracks = if bundles.is_empty() {
            0
        } else {
            tracks.len() as i64
        };

        enum SingleCommit {
            Existing(String),
            Committed { job: OperationJob, wake: bool },
        }
        let committed = self.parts.db.write_blocking(
            Lane::Foreground,
            "management.commit_album_genre_edit",
            |tx| {
                if let Some(key) = idempotency_key
                    && let Some(existing_id) = store::job_for_key(tx, key)?
                {
                    return Ok::<_, ManagementError>(SingleCommit::Existing(existing_id));
                }
                store::insert_ready_job(
                    tx,
                    &NewJob {
                        id: &job_id,
                        requested_by: Some(actor),
                        idempotency_key,
                        mode: JobMode::Preview.as_str(),
                        selection_json: &selection_json,
                        profile_snapshot_json: &profile_json,
                        revisions: &revisions,
                        catalog_revision: i64::try_from(catalog_revision).unwrap_or(i64::MAX),
                        now,
                        expires_at,
                        target_root_id: None,
                        linked_job_id: None,
                        summary: &summary,
                        origin: Origin::Manual,
                        intent: &full_intent,
                        proposed_settings_revision: None,
                    },
                    &items,
                )?;
                let wake = if bundles.is_empty() {
                    store::save_tag_edit(
                        tx,
                        &tag_edit_intent,
                        &album.id,
                        &job_id,
                        Some(actor),
                        now,
                    )?;
                    store::set_mode(tx, &job_id, JobMode::Apply.as_str())?;
                    store::complete_without_work(tx, &job_id, "TAG_EDIT_SAVED", now)?;
                    store::record_apply_key(tx, &job_id, &apply_key)?;
                    false
                } else {
                    store::begin_apply(
                        tx,
                        &job_id,
                        JobMode::Apply.as_str(),
                        ManagementPhase::Applying,
                        &apply_key,
                        &bundles,
                        now,
                    )?;
                    true
                };
                let job = jobs::job(tx, &job_id)?.ok_or(ManagementError::NotFound(
                    "This management job does not exist.",
                ))?;
                Ok(SingleCommit::Committed { job, wake })
            },
        )?;

        match committed {
            SingleCommit::Existing(existing_id) => self.replay_album_genre_apply(
                &existing_id,
                GenreEditScope::Album,
                &selection_json,
                &revisions,
                &caller_intent,
                affected_tracks,
                Vec::new(),
                actor,
            ),
            SingleCommit::Committed { job, wake } => {
                if wake {
                    jobs::wake(&self.parts.wakeups, OperationKind::LibraryManagement);
                }
                Ok(ApplyAlbumGenresResponse {
                    job_id,
                    operation_row_revision: job.row_revision,
                    state: job.state,
                    scope: GenreEditScope::Album,
                    affected_album_count: 1,
                    affected_track_count: affected_tracks,
                    skipped_albums: Vec::new(),
                    existing: false,
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_artist_album_genres(
        &self,
        album: &GenreEditorAlbumRow,
        stored: &droppedneedle_kernel::runtime_config::sections::LibraryManagement,
        registry: &crate::scan::RootRegistry,
        mode: TagEditMode,
        values: Vec<String>,
        idempotency_key: Option<&str>,
        actor: &str,
    ) -> Result<ApplyAlbumGenresResponse, ManagementError> {
        let Some(artist_id) = album.album_artist_id.as_deref() else {
            return Err(ManagementError::Invalid(
                "This album has no album artist to apply genres across.".to_owned(),
            ));
        };
        let (artist_albums, artist_tracks) =
            self.parts
                .db
                .read_blocking("management.artist_genre_albums", |conn| {
                    let mut stmt = conn.prepare_cached(sql::GENRE_EDITOR_ARTIST_ALBUMS.text())?;
                    let albums = stmt
                        .query_map(params![artist_id], ArtistAlbumRow::read)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    let ids: Vec<String> = albums.iter().map(|a| a.id.clone()).collect();
                    let tracks = load_tracks_for_albums(conn, &ids)?;
                    Ok::<_, ManagementError>((albums, tracks))
                })?;

        let mut writable_ids: Vec<String> = Vec::new();
        let mut writable_roots: BTreeSet<String> = BTreeSet::new();
        let mut affected_track_count = 0_i64;
        let mut skipped_albums: Vec<SkippedGenreAlbum> = Vec::new();

        for artist_album in &artist_albums {
            let tracks = artist_tracks
                .get(&artist_album.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            match check_album_writable_for_artist(registry, tracks) {
                Ok(()) => {
                    writable_ids.push(artist_album.id.clone());
                    for track in tracks {
                        writable_roots.insert(track.root_id.clone());
                    }
                    affected_track_count += tracks.len() as i64;
                }
                Err((reason_code, message)) => {
                    skipped_albums.push(SkippedGenreAlbum {
                        local_album_id: artist_album.id.clone(),
                        reason_code,
                        message: message.to_owned(),
                    });
                }
            }
        }
        if writable_ids.is_empty() {
            return Err(ManagementError::Conflict(
                "No writable albums for this artist can have their genres updated.".to_owned(),
            ));
        }

        let effective = profile::effective_settings(stored);
        let mut root_profiles: BTreeMap<String, PinnedProfile> = BTreeMap::new();
        for root_id in &writable_roots {
            let root_pinned = if mode == TagEditMode::ResetCanonical {
                profile::genre_reset_profile(&effective, root_id)?
            } else {
                profile::tag_edit_profile(&effective, root_id, &["genre".to_owned()])?
            };
            root_profiles.insert(root_id.clone(), root_pinned);
        }
        let mut pinned = root_profiles
            .get(&album.root_id)
            .cloned()
            .or_else(|| root_profiles.values().next().cloned())
            .ok_or_else(|| ManagementError::Store("missing root profile".to_owned()))?;
        if root_profiles.len() > 1 {
            pinned.root_profiles = root_profiles;
        }

        let selection = Selection {
            kind: SelectionKind::Albums,
            ids: writable_ids.clone(),
            catalog_filter: None,
        };
        let selection_json = serde_json::to_string(&selection)?;
        let revisions = profile::revisions(stored, &pinned, registry.fingerprint());
        let caller_intent = TagEditIntent {
            local_track_id: String::new(),
            local_album_id: album.id.clone(),
            mode,
            fields: vec![TagEditField {
                field_name: "genre".to_owned(),
                subject_kind: TagScope::Album,
                values: values.clone(),
                override_id: None,
                expected_override_row_revision: None,
                previous: None,
            }],
            album_snapshots: BTreeMap::new(),
        };

        if let Some(key) = idempotency_key
            && let Some(existing_id) = self
                .parts
                .db
                .read_blocking("management.artist_genre_key", |conn| {
                    Ok::<_, ManagementError>(store::job_for_key(conn, key)?)
                })?
        {
            return self.replay_album_genre_apply(
                &existing_id,
                GenreEditScope::Artist,
                &selection_json,
                &revisions,
                &caller_intent,
                affected_track_count,
                skipped_albums,
                actor,
            );
        }

        let snapshots = self
            .parts
            .db
            .read_blocking("management.artist_genre_snapshots", |conn| {
                Ok::<_, ManagementError>(load_album_genre_snapshots(conn, &writable_ids)?)
            })?;
        let tag_edit_intent = TagEditIntent {
            local_track_id: String::new(),
            local_album_id: album.id.clone(),
            mode,
            fields: vec![TagEditField {
                field_name: "genre".to_owned(),
                subject_kind: TagScope::Album,
                values,
                override_id: None,
                expected_override_row_revision: None,
                previous: None,
            }],
            album_snapshots: snapshots,
        };
        let intent = JobIntent {
            direct_apply: true,
            fetch_online: mode == TagEditMode::ResetCanonical,
            tag_edit: Some(tag_edit_intent),
            touched_root_policy_revisions: self
                .touched_root_revisions(registry, &selection, None)?,
            ..JobIntent::default()
        };

        let handle = self.start_job(JobSpec {
            mode: JobMode::Preview,
            origin: Origin::Manual,
            actor: Some(actor),
            idempotency_key,
            revisions,
            selection_json,
            pinned: &pinned,
            target_root_id: None,
            linked_job_id: None,
            intent,
            proposed_settings_revision: None,
            retention_hours: stored.preview_retention_hours,
        })?;
        let job = self
            .parts
            .db
            .read_blocking("management.artist_genre_job", |conn| {
                jobs::job(conn, &handle.job_id)?.ok_or(ManagementError::NotFound(
                    "This management job does not exist.",
                ))
            })?;

        Ok(ApplyAlbumGenresResponse {
            job_id: handle.job_id,
            operation_row_revision: job.row_revision,
            state: job.state,
            scope: GenreEditScope::Artist,
            affected_album_count: writable_ids.len() as i64,
            affected_track_count,
            skipped_albums,
            existing: handle.existing,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn replay_album_genre_apply(
        &self,
        existing_id: &str,
        scope: GenreEditScope,
        selection_json: &str,
        revisions: &super::models::Revisions,
        caller_intent: &TagEditIntent,
        affected_track_count: i64,
        skipped_albums: Vec<SkippedGenreAlbum>,
        actor: &str,
    ) -> Result<ApplyAlbumGenresResponse, ManagementError> {
        let snapshot = self.snapshot(existing_id)?;
        let existing_intent = snapshot.intent();
        let same = matches!(snapshot.job_mode(), Some(JobMode::Preview | JobMode::Apply))
            && snapshot.selection_json == selection_json
            && snapshot.profile_revision == revisions.profile
            && snapshot.settings_revision == revisions.settings
            && existing_intent.direct_apply
            && existing_intent
                .tag_edit
                .as_ref()
                .is_some_and(|edit| edit.same_caller_edit(caller_intent))
            && snapshot.job.requested_by_user_id.as_deref() == Some(actor);
        if !same {
            return Err(stale(
                "This request key was already used for a different genre edit.",
            ));
        }
        let affected_album_count = serde_json::from_str::<Selection>(&snapshot.selection_json)
            .map(|sel| sel.ids.len() as i64)
            .unwrap_or(1);
        Ok(ApplyAlbumGenresResponse {
            job_id: existing_id.to_owned(),
            operation_row_revision: snapshot.job.row_revision,
            state: snapshot.job.state,
            scope,
            affected_album_count,
            affected_track_count,
            skipped_albums,
            existing: true,
        })
    }
}
