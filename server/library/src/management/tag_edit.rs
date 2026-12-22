//! The tag editor: show one file's tags next to its saved overrides, and
//! turn an edit into a preview. An edit is written like any other
//! management run (staged, journaled, undoable). "Save" also keeps the
//! value as an override so later runs keep it; "write once" only writes
//! it; "reset" drops the override so the edition's value comes back.

use std::collections::BTreeMap;
use std::path::Path;

use droppedneedle_kernel::db::Lane;
use rusqlite::{OptionalExtension as _, params};

use super::enrich::LiveSources;
use super::models::{
    JobIntent, JobMode, ManagementError, Origin, OverrideMode, PreviewHandle, Selection,
    SelectionKind, Summary, TagCardinality, TagEditField, TagEditIntent, TagEditMode, TagScope,
};
use super::planner::{self, PlanContext};
use super::profile::{self, CompiledScripts};
use super::reasons;
use super::selection::{self, AlbumScope};
use super::service::{JobSpec, Management, stale};
use super::sql::{EditSubject, SavedOverride};
use super::store::{self, NewJob};
use crate::jobs::{self, ManagementPhase, OperationJob, OperationKind, OperationState};
use crate::publish::publisher::read_revision;
use crate::tags::fields::FieldKind;
use crate::tags::{TagEdit, TagField, save};

/// Fields the album as a whole owns: an edit changes every file of it.
const ALBUM_FIELDS: &[TagField] = &[
    TagField::Album,
    TagField::AlbumSort,
    TagField::AlbumArtist,
    TagField::AlbumArtists,
    TagField::AlbumArtistSort,
    TagField::Compilation,
    TagField::DiscTotal,
    TagField::Date,
    TagField::OriginalDate,
    TagField::ReleaseStatus,
    TagField::ReleaseCountry,
    TagField::ReleaseType,
    TagField::Label,
    TagField::CatalogNumber,
    TagField::Barcode,
    TagField::Asin,
    TagField::MusicBrainzReleaseId,
    TagField::MusicBrainzReleaseGroupId,
    TagField::MusicBrainzAlbumArtistId,
];

/// Fields that hold several values in order.
const LIST_FIELDS: &[TagField] = &[
    TagField::Artists,
    TagField::AlbumArtists,
    TagField::Genre,
    TagField::Label,
    TagField::CatalogNumber,
    TagField::Isrc,
    TagField::ReleaseType,
    TagField::MusicBrainzArtistId,
    TagField::MusicBrainzAlbumArtistId,
    TagField::MusicBrainzWorkId,
    TagField::Composer,
    TagField::Lyricist,
    TagField::Conductor,
    TagField::Performer,
    TagField::Arranger,
    TagField::Remixer,
    TagField::Producer,
    TagField::Engineer,
    TagField::Mixer,
    TagField::DjMixer,
    TagField::Writer,
    TagField::Director,
];

/// Where the field applies.
pub fn scope(field: TagField) -> TagScope {
    if ALBUM_FIELDS.contains(&field) {
        TagScope::Album
    } else {
        TagScope::Track
    }
}

/// The shape of the field's value.
pub fn cardinality(field: TagField) -> TagCardinality {
    match field.kind() {
        FieldKind::Count => TagCardinality::Integer,
        FieldKind::Flag => TagCardinality::Boolean,
        _ if LIST_FIELDS.contains(&field) => TagCardinality::OrderedStrings,
        _ => TagCardinality::String,
    }
}

/// A file's value as the editor shows it.
fn shown(field: TagField, values: &[String]) -> serde_json::Value {
    match (field.kind(), values) {
        (_, []) => serde_json::Value::Null,
        (FieldKind::Count, [one]) => one
            .split('/')
            .next()
            .and_then(|number| number.trim().parse::<i64>().ok())
            .map_or_else(
                || serde_json::Value::String(one.clone()),
                serde_json::Value::from,
            ),
        (FieldKind::Flag, [one]) => serde_json::Value::Bool(one == "1"),
        _ if LIST_FIELDS.contains(&field) => serde_json::Value::from(values.to_vec()),
        _ => profile::json_value(values),
    }
}

/// An edited value as tag values; empty clears the field.
fn values_of(field: TagField, value: &serde_json::Value) -> Result<Vec<String>, ManagementError> {
    let values: Vec<String> = match value {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::Bool(flag) => vec![if *flag { "1" } else { "0" }.to_owned()],
        serde_json::Value::Number(number) => vec![number.to_string()],
        serde_json::Value::String(text) => vec![text.trim().to_owned()],
        serde_json::Value::Array(items) => items
            .iter()
            .map(|item| match item {
                serde_json::Value::String(text) => text.trim().to_owned(),
                other => other.to_string(),
            })
            .collect(),
        serde_json::Value::Object(_) => {
            return Err(ManagementError::Invalid(format!(
                "The value for {} must be text, a number, or a list.",
                field.name()
            )));
        }
    };
    let values: Vec<String> = values
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect();
    if !values.is_empty() && !save::accepts(&TagEdit::new(field, values.clone())) {
        return Err(ManagementError::Invalid(format!(
            "\"{}\" is not a valid value for {}.",
            values.join("; "),
            field.name()
        )));
    }
    Ok(values)
}

/// One field in the editor.
#[derive(Debug, Clone)]
pub struct EditorField {
    pub field_name: String,
    pub scope: TagScope,
    pub cardinality: TagCardinality,
    pub current_value: serde_json::Value,
    pub override_id: Option<String>,
    pub override_mode: Option<OverrideMode>,
    pub override_row_revision: Option<i64>,
}

/// What the editor needs to show one file.
#[derive(Debug, Clone)]
pub struct EditorContext {
    pub local_track_id: String,
    pub local_album_id: String,
    pub root_id: String,
    pub profile_id: String,
    pub profile_name: String,
    pub settings_revision: String,
    pub policy_revision: String,
    pub track_revision: i64,
    pub album_revision: i64,
    pub accepted_identity: bool,
    /// True when the track has no accepted MusicBrainz identity and edits apply
    /// directly against its local file tags.
    pub local_tags: bool,
    /// Why the file has no accepted identity, as a reason code.
    pub identity_reason: Option<String>,
    pub fields: Vec<EditorField>,
}

/// An edit to preview or apply immediately.
pub struct TagEditRequest {
    pub local_track_id: String,
    pub mode: TagEditMode,
    pub expected_settings_revision: String,
    pub expected_policy_revision: String,
    /// (field name, value). A reset ignores the value.
    pub fields: Vec<(String, serde_json::Value)>,
    pub idempotency_key: Option<String>,
}

/// Result of submitting a tag edit (either queued preview or immediate apply).
#[derive(Debug, Clone)]
pub struct TagEditHandle {
    pub job_id: String,
    pub operation_row_revision: i64,
    pub state: OperationState,
    pub preview_token: String,
    pub created_at: f64,
    pub expires_at: f64,
    pub existing: bool,
}

struct Subject {
    track_id: String,
    album_id: String,
    root_id: String,
    relative_path: String,
    track_revision: i64,
    album_revision: i64,
}

/// A saved override: (subject kind, field) -> (id, mode, row revision, value_json).
type SavedOverrides = BTreeMap<(TagScope, String), (String, OverrideMode, i64, String)>;

impl Management {
    fn subject(&self, track_id: &str) -> Result<Subject, ManagementError> {
        self.parts.db.read_blocking("management.subject", |conn| {
            conn.query_row(
                crate::management::sql::TRACK_TO_EDIT.text(),
                params![track_id],
                EditSubject::read,
            )
            .optional()?
            .map(|row| Subject {
                track_id: row.track_id,
                album_id: row.album_id,
                root_id: row.root_id,
                relative_path: row.relative_path,
                track_revision: row.track_revision,
                album_revision: row.album_revision,
            })
            .ok_or(ManagementError::NotFound(
                "This track is not in the library.",
            ))
        })
    }

    fn saved_overrides(&self, subject: &Subject) -> Result<SavedOverrides, ManagementError> {
        self.parts
            .db
            .read_blocking("management.saved_overrides", |conn| {
                let mut statement = conn.prepare(crate::management::sql::SAVED_OVERRIDES.text())?;
                let rows = statement.query_map(
                    params![subject.album_id, subject.track_id],
                    SavedOverride::read,
                )?;
                Ok(rows
                    .map(|row| {
                        row.map(|row| {
                            (
                                (row.subject_kind, row.field_name),
                                (row.id, row.mode, row.row_revision, row.value_json),
                            )
                        })
                    })
                    .collect::<rusqlite::Result<_>>()?)
            })
    }

    /// One file's tags, saved overrides and match, for the tag editor.
    /// Blocking.
    pub fn tag_editor(&self, track_id: &str) -> Result<EditorContext, ManagementError> {
        let subject = self.subject(track_id)?;
        let sandbox = self.parts.publishing.publish_sandbox().map_err(|_| {
            ManagementError::Conflict(
                "The track's library folder is not available right now.".to_owned(),
            )
        })?;
        let path = sandbox
            .resolve_no_symlink(&subject.root_id, &subject.relative_path)
            .map_err(|_| {
                ManagementError::Conflict(
                    "This file is a symbolic link or sits outside its library folder, so its tags cannot be edited."
                        .to_owned(),
                )
            })?;
        if !Path::new(&path).is_file() {
            return Err(ManagementError::Conflict(
                "The audio file is no longer on disk. Rescan the library.".to_owned(),
            ));
        }
        let root = sandbox.root_dir(&subject.root_id).map_err(|_| {
            ManagementError::Conflict(
                "The track's library folder is not available right now.".to_owned(),
            )
        })?;
        let file = crate::tags::TrackFile::new(root, &path);
        let doc = crate::publish::staging::document_from_file(file).map_err(|error| {
            tracing::info!(%error, track_id, "tag editor could not read the file");
            ManagementError::Conflict("The audio file's tags could not be read.".to_owned())
        })?;
        let stored = self.settings()?;
        let pinned = profile::pin_assignment(
            &stored,
            &profile::root_assignment(&stored, &subject.root_id),
        )?;
        let saved = self.saved_overrides(&subject)?;
        let store = &self.parts.identify_store;
        let identity_reason = match store.album_identity(&subject.album_id)? {
            None => Some(reasons::identity_not_accepted().code),
            Some(album) if album.release_mbid.is_none() || album.release_group_mbid.is_none() => {
                Some(reasons::release_not_selected().code)
            }
            Some(_) => match store.track_identity(&subject.track_id)? {
                Some(track)
                    if track.recording_mbid.is_some() && track.release_track_mbid.is_some() =>
                {
                    None
                }
                _ => Some(reasons::track_not_mapped().code),
            },
        };
        let fields = TagField::ALL
            .into_iter()
            .map(|field| {
                let mut field_scope = scope(field);
                let mut saved_entry = saved.get(&(field_scope, field.name().to_owned()));
                if field == TagField::Genre
                    && saved_entry.is_none()
                    && let Some(album_saved) =
                        saved.get(&(TagScope::Album, field.name().to_owned()))
                {
                    field_scope = TagScope::Album;
                    saved_entry = Some(album_saved);
                }
                EditorField {
                    field_name: field.name().to_owned(),
                    scope: field_scope,
                    cardinality: cardinality(field),
                    current_value: shown(
                        field,
                        doc.managed.field(field).map_or(&[], Vec::as_slice),
                    ),
                    override_id: saved_entry.map(|(id, _, _, _)| id.clone()),
                    override_mode: saved_entry.map(|(_, mode, _, _)| *mode),
                    override_row_revision: saved_entry.map(|(_, _, revision, _)| *revision),
                }
            })
            .collect();
        Ok(EditorContext {
            local_track_id: subject.track_id,
            local_album_id: subject.album_id,
            root_id: subject.root_id,
            profile_id: pinned.profile.id.clone(),
            profile_name: pinned.profile.name.clone(),
            settings_revision: crate::management::settings::settings_revision(&stored),
            policy_revision: self
                .parts
                .core
                .policy_revision()
                .map_err(|error| ManagementError::Store(error.to_string()))?,
            track_revision: subject.track_revision,
            album_revision: subject.album_revision,
            accepted_identity: identity_reason.is_none(),
            local_tags: identity_reason.is_some(),
            identity_reason,
            fields,
        })
    }

    /// Turn a tag edit into a preview of the file (or, for album fields,
    /// the whole album). Blocking.
    pub fn create_tag_edit(
        &self,
        request: TagEditRequest,
        actor: &str,
    ) -> Result<PreviewHandle, ManagementError> {
        let handle = self.submit_tag_edit(request, false, actor)?;
        Ok(PreviewHandle {
            job_id: handle.job_id,
            preview_token: handle.preview_token,
            created_at: handle.created_at,
            expires_at: handle.expires_at,
            existing: handle.existing,
        })
    }

    /// Turn a tag edit into a preview, or when `apply_immediately` is true,
    /// plan synchronously (1 track / 1 album, pure local tags, `LocalCacheOnly`),
    /// and atomically write the job, plan items, and queued apply work (or
    /// complete a no-op override save/reset) inside a single transaction before
    /// waking the management worker. Never writes files directly inside the
    /// request handler. Blocking.
    pub fn submit_tag_edit(
        &self,
        request: TagEditRequest,
        apply_immediately: bool,
        actor: &str,
    ) -> Result<TagEditHandle, ManagementError> {
        let subject = self.subject(&request.local_track_id)?;
        if request.fields.is_empty() || request.fields.len() > TagField::ALL.len() {
            return Err(ManagementError::Invalid(
                "Pick at least one tag to edit.".to_owned(),
            ));
        }
        // Parse and validate caller-supplied fields first so idempotent replay
        // runs before checking live override state (which may have been
        // created/mutated/deleted by the completed edit).
        let mut names = Vec::with_capacity(request.fields.len());
        let mut parsed_fields: Vec<(String, TagScope, Vec<String>)> =
            Vec::with_capacity(request.fields.len());
        for (name, value) in &request.fields {
            let field = TagField::from_name(name).ok_or_else(|| {
                ManagementError::Invalid(format!("\"{name}\" is not a tag the editor can change."))
            })?;
            if names.contains(name) {
                return Err(ManagementError::Invalid(format!(
                    "{name} is in the edit twice; edit each tag once."
                )));
            }
            names.push(name.clone());
            let field_scope = scope(field);
            let values = if request.mode == TagEditMode::ResetCanonical {
                Vec::new()
            } else {
                values_of(field, value)?
            };
            parsed_fields.push((name.clone(), field_scope, values));
        }

        let stored = self.settings()?;
        let registry = self.check_revisions(
            &stored,
            &request.expected_settings_revision,
            &request.expected_policy_revision,
        )?;
        let pinned = profile::tag_edit_profile(&stored, &subject.root_id, &names)?;
        let selection = Selection {
            kind: SelectionKind::Tracks,
            ids: vec![subject.track_id.clone()],
            catalog_filter: None,
        };
        let selection_json = serde_json::to_string(&selection)?;
        let revisions = profile::revisions(&stored, &pinned, registry.fingerprint());
        let caller_intent = TagEditIntent {
            local_track_id: subject.track_id.clone(),
            local_album_id: subject.album_id.clone(),
            mode: request.mode,
            fields: parsed_fields
                .iter()
                .map(|(field_name, subject_kind, values)| TagEditField {
                    field_name: field_name.clone(),
                    subject_kind: *subject_kind,
                    values: values.clone(),
                    override_id: None,
                    expected_override_row_revision: None,
                    previous: None,
                })
                .collect(),
            album_snapshots: BTreeMap::new(),
        };

        // Check idempotent replay upfront for both preview and immediate paths
        // before inspecting live override rows.
        self.refuse_while_off()?;
        if let Some(key) = request.idempotency_key.as_deref()
            && let Some(existing_id) = self
                .parts
                .db
                .read_blocking("management.tag_edit_job_for_key", |conn| {
                    Ok::<_, ManagementError>(store::job_for_key(conn, key)?)
                })?
        {
            return self.replay_tag_edit(
                &existing_id,
                apply_immediately,
                &selection_json,
                &revisions,
                &caller_intent,
                actor,
            );
        }

        let saved = self.saved_overrides(&subject)?;
        let mut fields = Vec::with_capacity(parsed_fields.len());
        for (name, mut field_scope, values) in parsed_fields {
            let mut existing = saved.get(&(field_scope, name.clone()));
            if name == "genre"
                && request.mode == TagEditMode::ResetCanonical
                && existing.is_none()
                && let Some(album_saved) = saved.get(&(TagScope::Album, name.clone()))
            {
                field_scope = TagScope::Album;
                existing = Some(album_saved);
            }
            if request.mode == TagEditMode::ResetCanonical && existing.is_none() {
                return Err(ManagementError::Invalid(format!(
                    "{name} has no saved value to reset."
                )));
            }
            fields.push(TagEditField {
                field_name: name,
                subject_kind: field_scope,
                values,
                override_id: existing.map(|(id, _, _, _)| id.clone()),
                expected_override_row_revision: existing.map(|(_, _, revision, _)| *revision),
                previous: existing
                    .map(|(_, mode, _, value)| (value.clone(), mode.as_str().to_owned())),
            });
        }
        let promotes_album_genre = fields
            .iter()
            .any(|field| field.field_name == "genre" && field.subject_kind == TagScope::Album);
        let album_snapshots = if promotes_album_genre {
            self.parts
                .db
                .read_blocking("management.tag_edit_genre_snapshots", |conn| {
                    Ok::<_, ManagementError>(super::genre_editor_apply::load_album_genre_snapshots(
                        conn,
                        std::slice::from_ref(&subject.album_id),
                    )?)
                })?
        } else {
            BTreeMap::new()
        };
        let tag_edit_intent = TagEditIntent {
            local_track_id: subject.track_id.clone(),
            local_album_id: subject.album_id.clone(),
            mode: request.mode,
            fields,
            album_snapshots,
        };
        let intent = JobIntent {
            direct_apply: apply_immediately,
            tag_edit: Some(tag_edit_intent.clone()),
            ..JobIntent::default()
        };

        if !apply_immediately {
            let handle = self.start_job(JobSpec {
                mode: JobMode::Preview,
                origin: Origin::Manual,
                actor: Some(actor),
                idempotency_key: request.idempotency_key.as_deref(),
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
                .read_blocking("management.tag_edit_job", |conn| {
                    jobs::job(conn, &handle.job_id)?.ok_or(ManagementError::NotFound(
                        "This management job does not exist.",
                    ))
                })?;
            return Ok(TagEditHandle {
                job_id: handle.job_id,
                operation_row_revision: job.row_revision,
                state: job.state,
                preview_token: handle.preview_token,
                created_at: handle.created_at,
                expires_at: handle.expires_at,
                existing: handle.existing,
            });
        }

        // Plan synchronously in this blocking task (1 track / 1 album, pure
        // local tags, LocalCacheOnly, zero network, zero file writes).
        let album_wide = tag_edit_intent
            .fields
            .iter()
            .any(|field| field.subject_kind == TagScope::Album);
        let scope = AlbumScope {
            album_id: subject.album_id.clone(),
            album_revision: subject.album_revision,
            track_ids: (!album_wide).then(|| vec![subject.track_id.clone()]),
        };
        let tracks = self
            .parts
            .db
            .read_blocking("management.tag_edit_tracks", |conn| {
                selection::tracks(conn, &scope)
            })?;
        if tracks.is_empty() {
            return Err(ManagementError::NotFound(
                "This track is not in the library.",
            ));
        }
        let sandbox = self.parts.publishing.publish_sandbox().map_err(|error| {
            ManagementError::Conflict(format!("No library folder can be written: {error}"))
        })?;
        let scripts = CompiledScripts::new(&pinned);
        let job_id = self.parts.ids.new_id();
        let ctx = PlanContext {
            parts: &self.parts,
            pinned: &pinned,
            scripts: &scripts,
            sandbox: &sandbox,
            registry: &registry,
            target_root: None,
            manage_unconfirmed: planner::manage_unconfirmed(&self.parts),
            tag_edit: Some(&tag_edit_intent),
            job_id: &job_id,
            analysis_until: std::time::Instant::now() + planner::RUN_ANALYSIS_BUDGET,
            analysis_spent: std::sync::Mutex::default(),
            wide: false,
            activation_dry_run: false,
            live: LiveSources::NONE,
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
                .unwrap_or_else(|| "This tag edit cannot be applied right now.".to_owned());
            return Err(ManagementError::Conflict(message));
        }
        let has_changes = items.iter().any(|item| item.diff.changes_anything());
        if !has_changes && request.mode == TagEditMode::WriteOnce {
            return Err(ManagementError::Conflict(
                "Nothing in this tag edit would change the file.".to_owned(),
            ));
        }

        let mut summary = Summary {
            bundle_count: 1,
            selected_item_count: Some(1),
            ..Summary::default()
        };
        for item in &items {
            summary.count(item);
        }
        summary.expanded_track_count = summary.item_count;

        let mut full_intent = intent;
        full_intent.tagging_revision = profile::tagging_scripts_revision(&pinned.tagging_scripts);
        full_intent.touched_root_policy_revisions =
            self.touched_root_revisions(&registry, &selection, None)?;
        let profile_json = serde_json::to_string(&pinned)?;
        let catalog_revision = self
            .parts
            .db
            .read_blocking("management.catalog_revision", |conn| {
                read_revision(conn).map_err(|error| ManagementError::Store(error.to_string()))
            })?;
        let now = self.parts.clock.now_secs();
        let expires_at = now + stored.preview_retention_hours.max(1) as f64 * 3600.0;
        let apply_key = request
            .idempotency_key
            .as_deref()
            .map(|key| format!("tag-edit-apply:{key}"))
            .unwrap_or_else(|| format!("tag-edit-apply:{job_id}"));
        let mut bundles: Vec<(i64, String, i64)> = Vec::new();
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

        enum TagEditCommit {
            Existing(String),
            Committed { job: OperationJob, wake: bool },
        }
        let committed = self.parts.db.write_blocking(
            Lane::Foreground,
            "management.commit_immediate_tag_edit",
            |tx| {
                if let Some(key) = request.idempotency_key.as_deref()
                    && let Some(existing_id) = store::job_for_key(tx, key)?
                {
                    return Ok::<_, ManagementError>(TagEditCommit::Existing(existing_id));
                }
                store::insert_ready_job(
                    tx,
                    &NewJob {
                        id: &job_id,
                        requested_by: Some(actor),
                        idempotency_key: request.idempotency_key.as_deref(),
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
                        &subject.album_id,
                        &job_id,
                        Some(actor),
                        now,
                    )?;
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
                Ok(TagEditCommit::Committed { job, wake })
            },
        )?;
        match committed {
            TagEditCommit::Existing(existing_id) => self.replay_tag_edit(
                &existing_id,
                apply_immediately,
                &selection_json,
                &revisions,
                &caller_intent,
                actor,
            ),
            TagEditCommit::Committed { job, wake } => {
                if wake {
                    jobs::wake(&self.parts.wakeups, OperationKind::LibraryManagement);
                }
                Ok(TagEditHandle {
                    preview_token: self.issue_token(&job_id, Some(actor), expires_at),
                    job_id,
                    operation_row_revision: job.row_revision,
                    state: job.state,
                    created_at: now,
                    expires_at,
                    existing: false,
                })
            }
        }
    }

    /// Verify and return an idempotent replay for an existing tag-edit job,
    /// comparing caller-supplied parameters and mode (`apply_immediately`).
    fn replay_tag_edit(
        &self,
        existing_id: &str,
        apply_immediately: bool,
        selection_json: &str,
        revisions: &super::models::Revisions,
        caller_intent: &TagEditIntent,
        actor: &str,
    ) -> Result<TagEditHandle, ManagementError> {
        let snapshot = self.snapshot(existing_id)?;
        let existing_intent = snapshot.intent();
        let same = matches!(snapshot.job_mode(), Some(JobMode::Preview | JobMode::Apply))
            && snapshot.selection_json == selection_json
            && snapshot.profile_revision == revisions.profile
            && snapshot.settings_revision == revisions.settings
            && existing_intent.direct_apply == apply_immediately
            && existing_intent
                .tag_edit
                .as_ref()
                .is_some_and(|edit| edit.same_caller_edit(caller_intent))
            && snapshot.job.requested_by_user_id.as_deref() == Some(actor);
        if !same {
            return Err(stale(
                "This request key was already used for a different tag edit.",
            ));
        }
        let expires_at = snapshot
            .preview_expires_at
            .unwrap_or(snapshot.job.created_at);
        Ok(TagEditHandle {
            preview_token: self.issue_token(existing_id, Some(actor), expires_at),
            job_id: existing_id.to_owned(),
            operation_row_revision: snapshot.job.row_revision,
            state: snapshot.job.state,
            created_at: snapshot
                .preview_created_at
                .unwrap_or(snapshot.job.created_at),
            expires_at,
            existing: true,
        })
    }
}
