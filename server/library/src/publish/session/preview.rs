//! Sealed management previews, live seal rechecks, and startup publish
//! recovery.
//!
//! Owns [`Publishing`], preview planning and single-use apply, identity and
//! tag resolution helpers, and startup journal reconciliation.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use super::{
    PINNED_OVERRIDE, PINNED_REVISION, PREVIEW_TTL_DAYS, bundle_needs_rescan, bundle_needs_sweep,
    policy_revision_u64, publish_error,
};
use crate::adapters::FsSpaceProbe;
use crate::identity::ReleaseIdentity;
use crate::publish::planner::{
    Capability, CollisionGate, DiskPreflight, FileFingerprint, PlanBundle, PlanItem, PlanKind,
    STAGED_HEADROOM_BYTES, SealRecheck, SealedPreview,
};
use crate::publish::publisher::PublishOutcome;
use crate::publish::snapshots::sha256_hex;
use crate::publish::tags_seam::{TagDocument, TagUpdates};
use crate::publish::{PublishError, Sandbox};
use crate::service::ServiceError;
use crate::tags::{AudioFormat, TrackFile};
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_kernel::jobs::queue::JobQueue;

/// One sealed preview awaiting apply.
pub struct PreviewEntry {
    sealed: SealedPreview,
    docs: BTreeMap<String, TagDocument>,
}

/// Revisions a publish is sealed with: the job's pins, which the live
/// side must repeat for the seal to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SealPins {
    pub profile: u64,
    pub naming: u64,
    pub settings: u64,
}

impl SealPins {
    /// The per-file preview flow, which has no stored settings to pin.
    fn constant() -> Self {
        Self {
            profile: PINNED_REVISION,
            naming: PINNED_REVISION,
            settings: PINNED_REVISION,
        }
    }
}

/// One file inside a sealed preview request.
pub struct PreviewItemInput {
    /// Source root id.
    pub root_id: String,
    /// Source path relative to the root.
    pub rel_path: String,
    /// Destination rel path (organize only).
    pub dest_rel: Option<String>,
    /// Managed-field updates, as the request names them.
    pub managed_updates: BTreeMap<String, Vec<String>>,
}

/// One planned file inside a sealed preview.
pub struct PreviewFile {
    /// Stable local track id.
    pub track_id: String,
    /// Source `root/rel`.
    pub source: String,
    /// Destination `root/rel`.
    pub dest: String,
    /// Write in place or move.
    pub kind: PlanKind,
}

/// Sealed preview awaiting apply.
pub struct PreviewSealed {
    /// Single-use confirmation token.
    pub token: String,
    /// Expiry day (unix day, exclusive).
    pub expires_day: i64,
    /// Bundle id the apply will publish under.
    pub bundle_id: String,
    /// Planned files.
    pub files: Vec<PreviewFile>,
}

/// One applied file.
pub struct AppliedFile {
    /// Stable local track id.
    pub track_id: String,
    /// Adopted root id.
    pub root_id: String,
    /// Adopted path relative to the root.
    pub rel_path: String,
}

/// Published bundle answer.
pub struct AppliedBundle {
    /// Published bundle id.
    pub bundle_id: String,
    /// Whether cleanup finished.
    pub outcome: PublishOutcome,
    /// Applied files.
    pub files: Vec<AppliedFile>,
}

/// Managed writes: sealed previews and their apply, undo, baseline
/// restore, removals and put-backs, and the publish session they all run
/// under, plus its upkeep (snapshot purge, recycle-bin expiry, startup
/// recovery).
#[derive(Clone)]
pub struct Publishing {
    pub(crate) db: Db,
    /// The publish cell, the roots and the recycle bins.
    pub core: crate::wiring::LibraryCore,
    pub(crate) identify_store: Arc<crate::identify::sqlite::SqliteIdentifyStore>,
    pub(crate) scan_store: Arc<crate::scan::sqlite_store::SqliteScanStore>,
    pub(crate) settings: crate::settings::LibrarySettings,
    /// Sealed previews awaiting apply, keyed by token hash.
    pub(crate) previews: Arc<std::sync::Mutex<HashMap<String, PreviewEntry>>>,
    /// What recycle-bin expiry remembers between passes.
    pub(crate) expiry: Arc<crate::publish::expiry::ExpiryMemory>,
    /// The jobs table: a removed album's clean-up is queued here in the
    /// removal's own commit, and emptying the recycle bin is a job.
    pub(crate) jobs: JobQueue,
}

impl Publishing {
    /// Reconcile the publish journal at startup: resume or compensate
    /// every unsettled bundle, never half-apply, and sweep what an
    /// interrupted import left once nothing waits on it. Answers each
    /// bundle's recovery. Never fails: a journal that cannot be
    /// reconciled is logged and managed writes stay closed until it
    /// clears.
    pub(crate) async fn recover(&self) -> Vec<(String, String)> {
        // Recovery waits on the database and holds the cell's mutex, so it
        // runs off the async runtime.
        let core = self.core.clone();
        let recovered = tokio::task::spawn_blocking(move || {
            let (cell, registry, recoveries) = match core.write_open_live_publish() {
                Ok(opened) => (opened.guard, opened.registry, opened.recoveries),
                Err(error) => {
                    tracing::error!(%error, "publish recovery did not run; managed writes stay closed");
                    let registry = core.live_registry();
                    let cell = core
                        .publish
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    (cell, registry, Vec::new())
                }
            };
            // Copies an interrupted download import left in the hidden
            // import folders, once no bundle still waits on them.
            let roots: Vec<PathBuf> = registry
                .roots()
                .iter()
                .map(|root| root.path.clone())
                .collect();
            let held = cell.has_held().unwrap_or_else(|error| {
                tracing::warn!(%error, "publish journal unreadable; import leftovers kept");
                true
            });
            let settled = cell.cell.is_some() && !held;
            crate::publish::import_staging::sweep_import_leftovers(&roots, settled);
            recoveries
        })
        .await;
        recovered
            .unwrap_or_else(|error| {
                tracing::error!(%error, "publish recovery panicked; managed writes stay closed");
                Vec::new()
            })
            .into_iter()
            .map(|recovery| (recovery.bundle_id, format!("{:?}", recovery.action)))
            .collect()
    }

    /// One page of the files plugin `plugin` added, newest first. Blocking.
    pub fn plugin_files(
        &self,
        plugin: &str,
        before: Option<(i64, String)>,
        limit: u32,
    ) -> Result<Vec<crate::publish::add::PluginFile>, ServiceError> {
        self.db
            .read_blocking("publish.plugin_files", |conn| {
                crate::publish::add::plugin_files(
                    conn,
                    plugin,
                    before.as_ref().map(|(at, id)| (*at, id.as_str())),
                    limit,
                )
            })
            .map_err(publish_error)
    }

    /// Drop expired preview seals.
    pub(crate) fn sweep_previews(&self) {
        let today = self.core.clock.today_day();
        let mut previews = self
            .previews
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        previews.retain(|_, entry| entry.sealed.expires_day > today);
    }

    /// Album id for one track through the scan-fed join.
    fn track_album(&self, track_id: &str) -> Result<String, ServiceError> {
        self.scan_store
            .album_for_track(track_id)
            .map_err(crate::scans::store_error)?
            .ok_or_else(|| ServiceError::Conflict {
                message: format!("Track {track_id} is not in the catalog"),
            })
    }

    /// File management waits for an album whose match is a best guess
    /// (or matches nothing) until someone confirms it, unless the edition
    /// preferences let it manage unconfirmed matches.
    fn unconfirmed_gate(&self, album_id: &str) -> Result<(), ServiceError> {
        let allowed = self.settings.editions.manage_unconfirmed();
        let reason = self
            .db
            .read_blocking("management.match_gate", |conn| {
                Ok::<_, DbError>(crate::management::planner::match_gate(
                    conn, album_id, allowed,
                )?)
            })
            .map_err(|error| {
                tracing::error!(%error, album = album_id, "match state unreadable; management refused");
                gate_error(error)
            })?;
        match reason {
            Some(reason) => Err(ServiceError::Conflict {
                message: format!("{}: {} {}", reason.code, reason.message, reason.action),
            }),
            None => Ok(()),
        }
    }

    /// An album whose chosen edition is still being placed has files that
    /// are about to move, so no preview of them is made until that is done.
    fn remap_gate(&self, album_id: &str) -> Result<(), ServiceError> {
        let reason = self
            .db
            .read_blocking("management.remap_gate", |conn| {
                Ok::<_, DbError>(crate::management::planner::remap_gate(conn, album_id)?)
            })
            .map_err(|error| {
                tracing::error!(%error, album = album_id, "edition remap state unreadable; management refused");
                gate_error(error)
            })?;
        match reason {
            Some(reason) => Err(ServiceError::Conflict {
                message: format!("{} {}", reason.message, reason.action),
            }),
            None => Ok(()),
        }
    }

    /// Accepted exact identity for one track (management needs an
    /// accepted exact MusicBrainz release plus a full track mapping).
    fn resolve_identity(
        &self,
        album_id: &str,
        track_id: &str,
    ) -> Result<ReleaseIdentity, ServiceError> {
        let missing = |message: String| ServiceError::Conflict { message };
        let album = self
            .identify_store
            .album_identity(album_id)?
            .ok_or_else(|| {
                missing(format!(
                    "Album {album_id} has no accepted identity; identify it first"
                ))
            })?;
        if album.release_mbid.is_none()
            && let Some(release_group_mbid) = album.release_group_mbid.clone()
        {
            // A custom edition: the identity Library Management planned with.
            let custom = self
                .db
                .read_blocking("management.custom_edition", |conn| {
                    Ok::<_, DbError>(crate::management::custom::active(conn, album_id)?)
                })
                .map_err(gate_error)?
                .ok_or_else(|| {
                    missing(format!(
                        "Album {album_id} has no accepted exact release; approve an exact edition"
                    ))
                })?;
            let track = self.identify_store.track_identity(track_id)?;
            return Ok(ReleaseIdentity {
                release_mbid: custom.id,
                release_group_mbid,
                recording_mbid: track
                    .as_ref()
                    .and_then(|track| track.recording_mbid.clone())
                    .unwrap_or_default(),
                release_track_mbid: String::new(),
                album_identity_revision: album.row_revision,
                mapping_revision: track.map_or(0, |track| track.row_revision),
            });
        }
        let release_mbid = album.release_mbid.clone().ok_or_else(|| {
            missing(format!(
                "Album {album_id} has no accepted exact release; approve an exact edition"
            ))
        })?;
        let release_group_mbid = album
            .release_group_mbid
            .clone()
            .ok_or_else(|| missing(format!("Album {album_id} has no accepted release group")))?;
        let track = self
            .identify_store
            .track_identity(track_id)?
            .ok_or_else(|| missing(format!("Track {track_id} has no accepted mapping")))?;
        let recording_mbid = track
            .recording_mbid
            .clone()
            .ok_or_else(|| missing(format!("Track {track_id} has an incomplete mapping")))?;
        let release_track_mbid = track
            .release_track_mbid
            .clone()
            .ok_or_else(|| missing(format!("Track {track_id} has an incomplete mapping")))?;
        Ok(ReleaseIdentity {
            release_mbid,
            release_group_mbid,
            recording_mbid,
            release_track_mbid,
            album_identity_revision: album.row_revision,
            mapping_revision: track.row_revision,
        })
    }

    /// Scan-assigned track id for one catalog file.
    fn scan_track(&self, root_id: &str, rel_path: &str) -> Result<String, ServiceError> {
        self.scan_store
            .track_at(root_id, rel_path)
            .map_err(crate::scans::store_error)?
            .ok_or_else(|| ServiceError::Conflict {
                message: format!("{root_id}/{rel_path} is not indexed; scan the root first"),
            })
    }

    /// Synthetic `local:<album_id>` identity for one track using live album
    /// and track identity revisions.
    fn resolve_local_identity(
        &self,
        album_id: &str,
        track_id: &str,
    ) -> Result<ReleaseIdentity, ServiceError> {
        let album = self.identify_store.album_identity(album_id)?;
        let track = self.identify_store.track_identity(track_id)?;
        Ok(ReleaseIdentity {
            release_mbid: format!("{}{album_id}", crate::management::custom::LOCAL_PREFIX),
            release_group_mbid: String::new(),
            recording_mbid: String::new(),
            release_track_mbid: String::new(),
            album_identity_revision: album.map_or(0, |album| album.row_revision),
            mapping_revision: track.map_or(0, |track| track.row_revision),
        })
    }

    /// Accepted identity for one track, or the synthetic `local:<album_id>`
    /// identity when the album has no accepted MusicBrainz identity or track
    /// mapping.
    fn resolve_identity_or_local(
        &self,
        album_id: &str,
        track_id: &str,
    ) -> Result<ReleaseIdentity, ServiceError> {
        match self.resolve_identity(album_id, track_id) {
            Ok(identity) => Ok(identity),
            Err(ServiceError::Conflict { .. }) => self.resolve_local_identity(album_id, track_id),
            Err(error) => Err(error),
        }
    }

    /// The accepted identity a track's album holds now, or `local:<album_id>`
    /// when the track is still indexed on an unmatched album, or `None` when
    /// the track has left the catalog. A store that could not be read is an
    /// error, never "gone".
    pub(super) fn live_identity(
        &self,
        track_id: &str,
    ) -> Result<Option<ReleaseIdentity>, ServiceError> {
        self.live_identity_for(track_id, false)
    }

    /// Live identity for one track, forcing the synthetic `local:<album_id>`
    /// form when `local` is true so `UseLocalTags` undo matches the identity
    /// recorded at apply time even when the album has an accepted MusicBrainz
    /// match.
    pub(super) fn live_identity_for(
        &self,
        track_id: &str,
        local: bool,
    ) -> Result<Option<ReleaseIdentity>, ServiceError> {
        let gone = |error: &ServiceError| {
            matches!(
                error,
                ServiceError::NotFound
                    | ServiceError::Conflict { .. }
                    | ServiceError::InvalidInput { .. }
            )
        };
        let album_id = match self.track_album(track_id) {
            Ok(album_id) => album_id,
            Err(error) if gone(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let resolved = if local {
            self.resolve_local_identity(&album_id, track_id)
        } else {
            self.resolve_identity_or_local(&album_id, track_id)
        };
        match resolved {
            Ok(identity) => Ok(Some(identity)),
            Err(error) if gone(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Live fingerprint for one sandbox file. Unreadable files are
    /// 409s: valid input against a moved file.
    pub(super) fn live_fingerprint(
        sandbox: &Sandbox,
        root_id: &str,
        rel_path: &str,
    ) -> Result<FileFingerprint, ServiceError> {
        let path = sandbox
            .resolve_no_symlink(root_id, rel_path)
            .map_err(publish_error)?;
        let hashed =
            crate::publish::paths::hash_regular_file(&path).map_err(|error| match error {
                PublishError::Validation(detail) => ServiceError::Conflict {
                    message: detail.message,
                },
                other => publish_error(other),
            })?;
        Ok(FileFingerprint {
            size: hashed.size,
            sha256: hashed.sha256,
            stat: Some(hashed.stat),
        })
    }

    /// Current semantic tag document for one sandbox file.
    pub(super) fn live_doc(
        sandbox: &Sandbox,
        root_id: &str,
        rel_path: &str,
    ) -> Result<TagDocument, ServiceError> {
        let path = sandbox
            .resolve_no_symlink(root_id, rel_path)
            .map_err(publish_error)?;
        let root = sandbox.root_dir(root_id).map_err(publish_error)?;
        crate::publish::staging::document_from_file(TrackFile::new(root, &path))
            .map_err(publish_error)
    }

    /// The before-state document for a write: the file's fields plus an
    /// empty entry per field the write adds, so undo removes those.
    pub(super) fn live_doc_for_write_with_pool(
        sandbox: &Sandbox,
        root_id: &str,
        rel_path: &str,
        managed_updates: &TagUpdates,
        pool: &mut crate::publish::staging::PicturePool,
    ) -> Result<TagDocument, ServiceError> {
        let path = sandbox
            .resolve_no_symlink(root_id, rel_path)
            .map_err(publish_error)?;
        let root = sandbox.root_dir(root_id).map_err(publish_error)?;
        crate::publish::staging::document_for_write_with_pool(
            TrackFile::new(root, &path),
            managed_updates,
            false,
            pool,
        )
        .map_err(publish_error)
    }

    /// The tags a retag writes: the identified release's full tag set
    /// (when its document is on file and the format is writable), with
    /// the caller's explicit updates on top. A document that cannot be
    /// read fails the plan rather than writing fewer tags.
    fn with_release_tags(
        &self,
        identity: &ReleaseIdentity,
        rel_path: &str,
        explicit: &TagUpdates,
    ) -> Result<TagUpdates, ServiceError> {
        let writable = crate::tags::format_for_path(PathBuf::from(rel_path).as_path())
            .is_ok_and(crate::tags::save::writable);
        if !writable {
            return Ok(explicit.clone());
        }
        let Some(release) = self.identify_store.release(&identity.release_mbid, None)? else {
            tracing::info!(
                release = identity.release_mbid,
                "no stored release document; retag writes only the requested fields"
            );
            return Ok(explicit.clone());
        };
        let Some(track) = release
            .tracks
            .iter()
            .find(|track| track.id.eq_ignore_ascii_case(&identity.release_track_mbid))
        else {
            tracing::info!(
                release = identity.release_mbid,
                track = identity.release_track_mbid,
                "release document lacks the mapped track; retag writes only the requested fields"
            );
            return Ok(explicit.clone());
        };
        let mut tags = crate::tags::picard::release_tags(&release, track);
        // A value the writer would refuse is dropped here, at preview,
        // rather than failing the publish.
        tags.retain(|name, values| {
            crate::tags::TagField::from_name(name).is_some_and(|field| {
                crate::tags::save::accepts(&crate::tags::TagEdit::new(field, values.clone()))
            })
        });
        let mut tags = TagUpdates::from_fields(tags).map_err(publish_error)?;
        tags.extend(explicit.clone());
        Ok(tags)
    }

    /// Lowercase container format for one rel path.
    pub(super) fn live_format(rel_path: &str) -> Result<AudioFormat, ServiceError> {
        crate::tags::format_for_path(PathBuf::from(rel_path).as_path()).map_err(|_| {
            ServiceError::InvalidInput {
                message: format!("Unsupported audio format for {rel_path}"),
            }
        })
    }

    /// Build and seal a management preview: retag writes in place,
    /// organize moves within the root. The preview dry-runs every
    /// apply gate (capability, collision, disk) so apply only fails
    /// on state that moved underneath. Blocking file and database
    /// work: handlers run this off the async runtime.
    pub fn plan_preview(
        &self,
        kind: PlanKind,
        album_id: &str,
        items: Vec<PreviewItemInput>,
    ) -> Result<PreviewSealed, ServiceError> {
        if items.is_empty() {
            return Err(ServiceError::InvalidInput {
                message: "Preview needs at least one file".to_owned(),
            });
        }
        if items.len() > crate::publish::MAX_PLAN_SUBJECTS {
            return Err(ServiceError::InvalidInput {
                message: "Preview exceeds the per-bundle file limit".to_owned(),
            });
        }
        let registry = self.core.live_registry();
        let sandbox = {
            let cell = self
                .core
                .read_open_publish(&registry)
                .map_err(publish_error)?;
            cell.open_ref().map_err(publish_error)?.sandbox.clone()
        };
        // Accepted album identity first: without an exact release the
        // whole bundle blocks before any file is touched.
        let album = self
            .identify_store
            .album_identity(album_id)?
            .ok_or_else(|| ServiceError::Conflict {
                message: format!("Album {album_id} has no accepted identity; identify it first"),
            })?;
        if album.release_mbid.is_none() {
            return Err(ServiceError::Conflict {
                message: format!(
                    "Album {album_id} has no accepted exact release; approve an exact edition"
                ),
            });
        }
        self.unconfirmed_gate(album_id)?;
        self.remap_gate(album_id)?;
        let mut plan_items = Vec::with_capacity(items.len());
        let mut docs = BTreeMap::new();
        let mut picture_pool = crate::publish::staging::PicturePool::new();
        let mut files = Vec::with_capacity(items.len());
        for item in &items {
            if item.root_id.is_empty() || item.rel_path.is_empty() {
                return Err(ServiceError::InvalidInput {
                    message: "Preview items need a root and a relative path".to_owned(),
                });
            }
            let requested = crate::publish::staging::from_request(&item.managed_updates)
                .map_err(publish_error)?;
            let track_id = self.scan_track(&item.root_id, &item.rel_path)?;
            if self.track_album(&track_id)? != album_id {
                return Err(ServiceError::Conflict {
                    message: format!(
                        "{}/{} is not part of album {album_id}",
                        item.root_id, item.rel_path
                    ),
                });
            }
            let fingerprint = Self::live_fingerprint(&sandbox, &item.root_id, &item.rel_path)?;
            let format = Self::live_format(&item.rel_path)?;
            let identity = self.resolve_identity(album_id, &track_id)?;
            // A retag writes the release's full tag set; explicit
            // updates win over it. Organize moves keep their tags.
            let managed_updates = match kind {
                PlanKind::SamePath => {
                    self.with_release_tags(&identity, &item.rel_path, &requested)?
                }
                PlanKind::Move => requested,
            };
            let (dest_root, dest_rel, item_kind) = match kind {
                PlanKind::SamePath => (
                    item.root_id.clone(),
                    item.rel_path.clone(),
                    PlanKind::SamePath,
                ),
                PlanKind::Move => {
                    let Some(dest_rel) = item.dest_rel.clone() else {
                        return Err(ServiceError::InvalidInput {
                            message: "Organize items need a destination path".to_owned(),
                        });
                    };
                    if dest_rel.is_empty() {
                        return Err(ServiceError::InvalidInput {
                            message: "Organize items need a destination path".to_owned(),
                        });
                    }
                    (item.root_id.clone(), dest_rel, PlanKind::Move)
                }
            };
            let mut capabilities = Vec::new();
            if !managed_updates.is_empty() {
                capabilities.push(Capability::Metadata);
            }
            if item_kind == PlanKind::Move {
                capabilities.push(Capability::SameRootMove);
            }
            let source = sandbox
                .resolve_no_symlink(&item.root_id, &item.rel_path)
                .map_err(publish_error)?;
            let size = std::fs::metadata(&source)
                .map(|meta| meta.len())
                .unwrap_or(fingerprint.size);
            plan_items.push(PlanItem {
                track_id: track_id.clone(),
                source_root: item.root_id.clone(),
                source_rel: item.rel_path.clone(),
                dest_root: dest_root.clone(),
                dest_rel: dest_rel.clone(),
                kind: item_kind,
                fingerprint,
                identity,
                override_revision: PINNED_OVERRIDE,
                capabilities,
                format,
                managed_updates: managed_updates.clone(),
                sidecars: Vec::new(),
                staged_bytes_estimate: size + STAGED_HEADROOM_BYTES,
                adopt: None,
                replaces: None,
                outputs: Vec::new(),
                removals: Vec::new(),
                sealed: None,
                source_stat_revision: None,
                normalize_tags: false,
                raw_header_restore: None,
            });
            let doc = Self::live_doc_for_write_with_pool(
                &sandbox,
                &item.root_id,
                &item.rel_path,
                &managed_updates,
                &mut picture_pool,
            )?;
            docs.insert(track_id.clone(), doc);
            files.push(PreviewFile {
                track_id,
                source: format!("{}/{}", item.root_id, item.rel_path),
                dest: format!("{dest_root}/{dest_rel}"),
                kind: item_kind,
            });
        }
        let mut bundle = PlanBundle {
            id: self.core.ids.new_id(),
            items: plan_items,
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision: policy_revision_u64(&registry),
            put_back: None,
            added: None,
            removal: None,
            from_match: false,
            commit_as_undone: false,
        };
        // The tracks' rows as previewed: Apply is refused if they move.
        crate::publish::planner::seal_rows(&self.db, &mut bundle).map_err(publish_error)?;
        CollisionGate::check_bundle(&sandbox, &bundle).map_err(publish_error)?;
        DiskPreflight::check(
            &bundle,
            &FsSpaceProbe::for_library(
                self.core.root_dirs.clone(),
                self.core.blobs.dir().path().to_path_buf(),
            ),
        )
        .map_err(publish_error)?;
        let token = self.core.ids.new_id();
        let token_hash = sha256_hex(token.as_bytes());
        let expires_day = self.core.clock.today_day() + PREVIEW_TTL_DAYS;
        let sealed = SealedPreview::seal(
            bundle.clone(),
            token_hash.clone(),
            PINNED_REVISION,
            expires_day,
        );
        {
            let mut previews = self
                .previews
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            previews.insert(token_hash, PreviewEntry { sealed, docs });
        }
        Ok(PreviewSealed {
            token,
            expires_day,
            bundle_id: bundle.id,
            files,
        })
    }

    /// Apply a sealed preview exactly once, under the publish lock.
    /// `applied_by` is recorded so that account may undo
    /// it. Blocking: handlers run this off the async runtime.
    pub fn apply_preview(
        &self,
        token: &str,
        applied_by: Option<&str>,
    ) -> Result<AppliedBundle, ServiceError> {
        let retention = self.undo_retention_days().map_err(publish_error)?;
        let token_hash = sha256_hex(token.as_bytes());
        let entry = {
            let mut previews = self
                .previews
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            previews.remove(&token_hash).ok_or(ServiceError::NotFound)?
        };
        if self.core.clock.today_day() >= entry.sealed.expires_day {
            return Err(ServiceError::Conflict {
                message: "Preview expired; plan it again".to_owned(),
            });
        }
        let _root_guard = self
            .core
            .root_activity
            .enter_publish(crate::wiring::bundle_roots(&entry.sealed.bundle));
        let _in_flight = self
            .core
            .in_flight
            .try_claim_bundle(&entry.sealed.bundle)
            .map_err(publish_error)?;
        let registry = self.core.live_registry();
        let cell = self
            .core
            .read_open_publish(&registry)
            .map_err(publish_error)?;
        let open = cell.open_ref().map_err(publish_error)?;
        let live = self.seal_live(&open.sandbox, &entry.sealed.bundle, &token_hash)?;
        open.publisher.set_undo_retention_days(retention);
        let outcome = open
            .publisher
            .publish_as(&entry.sealed, &live, &entry.docs, applied_by)
            .map_err(publish_error)?;
        if bundle_needs_rescan(&self.db, &entry.sealed.bundle, &outcome) {
            for item in &entry.sealed.bundle.items {
                self.core.dirty.mark(&item.source_root);
                self.core.dirty.mark(&item.dest_root);
            }
            self.core.wakeups.notify("scan");
        }
        if bundle_needs_sweep(&entry.sealed.bundle, &outcome) {
            self.core.sweep_soon();
        }
        Ok(AppliedBundle {
            bundle_id: entry.sealed.bundle.id.clone(),
            outcome,
            files: entry
                .sealed
                .bundle
                .items
                .iter()
                .map(|item| AppliedFile {
                    track_id: item.track_id.clone(),
                    root_id: item.dest_root.clone(),
                    rel_path: item.dest_rel.clone(),
                })
                .collect(),
        })
    }

    /// Live seal recheck for one bundle: fresh fingerprints,
    /// identities, and revisions under the publish lock.
    pub(super) fn seal_live(
        &self,
        sandbox: &Sandbox,
        bundle: &PlanBundle,
        token_hash: &str,
    ) -> Result<SealRecheck, ServiceError> {
        self.live_seal(sandbox, bundle, token_hash, SealPins::constant(), &|_| {
            PINNED_OVERRIDE
        })
        .map_err(|error| match error {
            PublishError::Validation(detail) => ServiceError::Conflict {
                message: detail.message,
            },
            other => publish_error(other),
        })
    }

    /// The live state a seal is checked against: fresh fingerprints and
    /// identities, the caller's current revisions and per-file override
    /// revisions.
    pub(super) fn live_seal(
        &self,
        sandbox: &Sandbox,
        bundle: &PlanBundle,
        token_hash: &str,
        pins: SealPins,
        override_of: &dyn Fn(&str) -> u64,
    ) -> Result<SealRecheck, PublishError> {
        let mut fingerprints = BTreeMap::new();
        let mut identities = BTreeMap::new();
        let mut overrides = BTreeMap::new();
        for item in &bundle.items {
            let changed = || {
                PublishError::Validation(
                    format!("Track {} changed under the preview", item.track_id).into(),
                )
            };
            let fp = if item.fingerprint.sha256.is_empty() {
                let Some(expected_stat) = item.fingerprint.stat else {
                    return Err(changed());
                };
                let path = sandbox
                    .resolve_no_symlink(&item.source_root, &item.source_rel)
                    .map_err(|_| changed())?;
                let (_, live_stat) =
                    crate::publish::paths::open_regular(&path).map_err(|_| changed())?;
                if live_stat != expected_stat || live_stat.size != item.fingerprint.size {
                    return Err(changed());
                }
                let hashed =
                    crate::publish::paths::hash_regular_file(&path).map_err(|_| changed())?;
                if hashed.stat != expected_stat || hashed.size != item.fingerprint.size {
                    return Err(changed());
                }
                FileFingerprint {
                    size: hashed.size,
                    sha256: hashed.sha256,
                    stat: Some(hashed.stat),
                }
            } else {
                Self::live_fingerprint(sandbox, &item.source_root, &item.source_rel)
                    .map_err(|_| changed())?
            };
            fingerprints.insert(item.track_id.clone(), fp);
            let album_id = self.track_album(&item.track_id).map_err(|_| changed())?;
            let identity = if item
                .identity
                .release_mbid
                .starts_with(crate::management::custom::LOCAL_PREFIX)
            {
                self.resolve_local_identity(&album_id, &item.track_id)
            } else {
                self.resolve_identity_or_local(&album_id, &item.track_id)
            }
            .map_err(|_| {
                PublishError::Validation(
                    format!("Identity for track {} changed", item.track_id).into(),
                )
            })?;
            identities.insert(item.track_id.clone(), identity);
            overrides.insert(item.track_id.clone(), override_of(&item.track_id));
        }
        Ok(SealRecheck {
            fingerprints,
            identities,
            overrides,
            profile_revision: pins.profile,
            naming_revision: pins.naming,
            policy_revision: policy_revision_u64(&self.core.live_registry()),
            settings_revision: pins.settings,
            today_day: self.core.clock.today_day(),
            token_hash: token_hash.to_owned(),
        })
    }

    /// How long undo keeps before-states, read from the settings per call.
    /// A section that does not read refuses the publish: a default window
    /// could expire before-states the admin chose to keep.
    pub(super) fn undo_retention_days(&self) -> Result<i64, PublishError> {
        self.settings
            .management
            .read()
            .map(|settings| settings.undo_retention_days)
            .ok_or_else(|| {
                PublishError::Store("library management settings cannot be read".to_owned())
            })
    }
}

/// A management gate read that failed: a busy database answers busy, the
/// rest is a fault.
fn gate_error(error: DbError) -> ServiceError {
    match error {
        DbError::Busy { .. } | DbError::LaneClosed => ServiceError::Busy {
            cause: error.to_string(),
        },
        other => ServiceError::internal(&other),
    }
}
