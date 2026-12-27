//! What happens after an album is written: the files' management state
//! (so automatic management knows they are done), the overrides a tag
//! edit asked to keep, and the media servers told to rescan when the job
//! ends. A rescan is a job on the jobs table, one per server, which the
//! media crate's handler sends.

use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::jobs::queue::{JobKind, JobStatus, State};
use droppedneedle_kernel::runtime_config::sections::ExternalRefreshSettings;
use rusqlite::Transaction;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::models::{JobMode, ManagementError};
use super::service::Management;
use super::store::{self, ManagedMark, Snapshot};
use super::takeover;
use crate::jobs;
use crate::publish::PublishError;
use crate::service::ServiceError;

/// Why the route that undoes a single bundle did not undo it.
#[derive(Debug)]
pub enum UndoBundleError {
    /// A Library Management run wrote the bundle; it is undone from History.
    RunBundle,
    /// The undo itself was refused or failed.
    Service(ServiceError),
}

impl From<ServiceError> for UndoBundleError {
    fn from(error: ServiceError) -> Self {
        Self::Service(error)
    }
}

impl Management {
    /// Bookkeeping for one album the job just wrote. The files are
    /// already written; a failure here is logged and leaves them as they
    /// are (the next run sees them as not managed yet and plans them
    /// again, which writes nothing new).
    /// Returns what to add to the album's result: for a tag edit, each
    /// file's override revision before and after, so the edit's own
    /// override never blocks its undo.
    pub(super) fn after_album(
        &self,
        snapshot: &Snapshot,
        ordinal: i64,
    ) -> Option<serde_json::Value> {
        match self.record_album(snapshot, ordinal) {
            Ok(extra) => extra,
            Err(error) => {
                tracing::error!(
                    %error,
                    job_id = snapshot.job.id,
                    ordinal,
                    "management state not recorded after a written album"
                );
                None
            }
        }
    }

    fn record_album(
        &self,
        snapshot: &Snapshot,
        ordinal: i64,
    ) -> Result<Option<serde_json::Value>, ManagementError> {
        let job_id = snapshot.job.id.as_str();
        let items = self
            .parts
            .db
            .read_blocking("management.record_bundle_items", |conn| {
                Ok::<_, ManagementError>(store::bundle_items(conn, job_id, ordinal)?)
            })?;
        let intent = snapshot.intent();
        let mode = snapshot.job_mode();
        let now = self.parts.clock.now_secs();
        let mut extra = None;
        let bundle_album_id = items
            .first()
            .map(|item| item.album_id.as_str())
            .filter(|id| !id.is_empty());
        if let Some(edit) = &intent.tag_edit {
            let target_album_id = bundle_album_id.unwrap_or(edit.local_album_id.as_str());
            self.parts
                .db
                .write_blocking(Lane::Background, "management.save_tag_edit", |tx| {
                    Ok::<_, ManagementError>(store::save_tag_edit(
                        tx,
                        edit,
                        target_album_id,
                        job_id,
                        snapshot.job.requested_by_user_id.as_deref(),
                        now,
                    )?)
                })?;
            let album_ids: Vec<String> = items.iter().map(|item| item.album_id.clone()).collect();
            let track_ids: Vec<String> = items
                .iter()
                .filter_map(|item| item.desired.plan.as_ref().map(|plan| plan.track_id.clone()))
                .collect();
            let overrides = self
                .parts
                .db
                .read_blocking("management.override_revisions", |conn| {
                    Ok::<_, ManagementError>(store::load_overrides_for_albums(
                        conn, &album_ids, &track_ids,
                    )?)
                })
                .ok();
            let revisions: serde_json::Map<String, serde_json::Value> = items
                .iter()
                .filter_map(|item| {
                    let plan = item.desired.plan.as_ref()?;
                    let after = overrides.as_ref().map_or(u64::MAX, |batch| {
                        batch.revision_for(&item.album_id, &plan.track_id)
                    });
                    Some((
                        plan.track_id.clone(),
                        serde_json::json!([after, plan.override_revision]),
                    ))
                })
                .collect();
            extra = Some(serde_json::json!({ "override_revisions": revisions }));
        }
        if mode == Some(JobMode::Undo)
            && let Some(source) = snapshot.linked_job_id.as_deref()
            && let Some(source) = self.parts.db.read_blocking("management.snapshot", |conn| {
                Ok::<_, ManagementError>(store::snapshot(conn, source)?)
            })?
        {
            if let Some(edit) = source.intent().tag_edit {
                let target_album_id = bundle_album_id.unwrap_or(edit.local_album_id.as_str());
                // Undoing a tag edit also puts its kept values back for this album.
                self.parts.db.write_blocking(
                    Lane::Background,
                    "management.revert_tag_edit",
                    |tx| {
                        Ok::<_, ManagementError>(store::revert_tag_edit(
                            tx,
                            &edit,
                            target_album_id,
                            job_id,
                            now,
                        )?)
                    },
                )?;
            } else if let Some(album_id) = bundle_album_id {
                self.run_undone(&source, album_id, Some(job_id), now)?;
            }
        }
        let written = items.iter().filter(|item| item.eligibility.writes());
        match mode {
            Some(JobMode::Undo) => {
                let source_bundle = match snapshot.linked_job_id.as_deref() {
                    Some(source_job) => {
                        self.parts
                            .db
                            .read_blocking("management.undo_source_bundle", |conn| {
                                Ok::<_, ManagementError>(jobs::work_bundle(
                                    conn, source_job, ordinal,
                                )?)
                            })?
                    }
                    None => None,
                };
                let prior_states = match source_bundle.as_deref() {
                    Some(bundle_id) => self
                        .parts
                        .publishing
                        .prior_management_states(bundle_id)
                        .map_err(|error| ManagementError::Store(format!("{error:?}")))?,
                    None => std::collections::HashMap::new(),
                };
                let track_ids: Vec<String> =
                    written.filter_map(|item| item.track_id.clone()).collect();
                self.parts
                    .db
                    .write_blocking(Lane::Background, "management.mark_undone", |tx| {
                        for track_id in &track_ids {
                            let prior = prior_states.get(track_id).and_then(|state| state.as_ref());
                            store::mark_undone(tx, track_id, prior, job_id, now)?;
                        }
                        Ok::<_, ManagementError>(())
                    })
            }
            Some(JobMode::BaselineRestore) => {
                self.parts
                    .db
                    .write_blocking(Lane::Background, "management.mark_restored", |tx| {
                        for item in written {
                            if let Some(track_id) = &item.track_id {
                                store::mark_restored(tx, track_id, job_id, now)?;
                            }
                        }
                        Ok::<_, ManagementError>(())
                    })
            }
            // A profile run: remember what it applied. Tag edits and
            // duplicate resolutions apply no whole profile; undo and baseline
            // restore are handled in the arms above. A file whose plan missed
            // a source (genres, lyrics, a cover, AcoustID) stays `managed`
            // too, so it is planned again.
            Some(mode @ (JobMode::Apply | JobMode::AutomaticApply))
                if intent.tag_edit.is_none() =>
            {
                let pinned = Self::pinned(snapshot).ok();
                let (fallback_profile_id, _) = snapshot.profile_label();
                let sandbox = self.parts.publishing.publish_sandbox().ok();
                let prefer_local_cover_art = self.parts.settings.prefer_local_cover_art();
                let mut applied_scripts = super::organized::AppliedScripts::default();
                struct Mark {
                    track_id: String,
                    album_id: String,
                    root: String,
                    profile_id: String,
                    profile_revision: String,
                    naming_revision: String,
                    override_revision: u64,
                    path: Option<String>,
                    found: Option<String>,
                    sources_deferred: bool,
                }
                let mark_album_ids: Vec<String> =
                    items.iter().map(|item| item.album_id.clone()).collect();
                let mark_track_ids: Vec<String> = items
                    .iter()
                    .filter_map(|item| {
                        item.desired
                            .plan
                            .as_ref()
                            .map(|plan| plan.track_id.clone())
                            .or_else(|| item.track_id.clone())
                    })
                    .collect();
                let mark_overrides = self
                    .parts
                    .db
                    .read_blocking("management.override_revisions", |conn| {
                        Ok::<_, ManagementError>(store::load_overrides_for_albums(
                            conn,
                            &mark_album_ids,
                            &mark_track_ids,
                        )?)
                    })
                    .ok();
                let mut marks: Vec<Mark> = Vec::new();
                for item in written {
                    let Some(track_id) = item.track_id.clone() else {
                        continue;
                    };
                    let root = item.dest_root.clone().unwrap_or(item.source_root.clone());
                    let rel = item.dest_rel.clone().unwrap_or(item.source_rel.clone());
                    let sources_deferred = !item.diff.deferred_sources.is_empty();
                    // Re-running an already-succeeded track during a transient
                    // outage that planned zero changes must not downgrade its
                    // `'succeeded'` state row to `'managed'` or queue a retry.
                    if item.desired.plan.is_none()
                        && sources_deferred
                        && let (Some(p), Some(sb)) = (pinned.as_ref(), sandbox.as_ref())
                    {
                        let root_pinned = p.for_root(&item.source_root);
                        let org_pins = super::service::RootOrganizedPins::from_pinned(
                            root_pinned,
                            prefer_local_cover_art,
                        );
                        let pins = org_pins.as_pins(snapshot.target_root_id.as_deref());
                        let file = super::organized::FileAt {
                            track_id: &track_id,
                            root_id: &root,
                            relative_path: &rel,
                        };
                        if self
                            .already_organized(
                                &item.album_id,
                                std::slice::from_ref(&file),
                                &pins,
                                sb,
                                &mut applied_scripts,
                            )
                            .unwrap_or(false)
                        {
                            continue;
                        }
                    }
                    let (profile_id, profile_revision, naming_revision) = match pinned.as_ref() {
                        Some(p) if p.has_root_profiles() => {
                            let root_pinned = p.for_root(&item.source_root);
                            (
                                root_pinned.profile.id.clone(),
                                root_pinned.profile.revision.clone(),
                                crate::management::settings::naming_policy_revision(
                                    &root_pinned.naming_script,
                                    root_pinned.multi_disc_naming_script.as_ref(),
                                ),
                            )
                        }
                        Some(p) => (
                            p.profile.id.clone(),
                            snapshot.profile_revision.clone(),
                            snapshot.naming_revision.clone(),
                        ),
                        None => (
                            fallback_profile_id.clone(),
                            snapshot.profile_revision.clone(),
                            snapshot.naming_revision.clone(),
                        ),
                    };
                    let (path, found) =
                        if item.desired.plan.is_none() && item.fingerprint.is_empty() {
                            // Unchanged sibling whose source hash was deferred:
                            // hash once and derive both path_revision and
                            // written_sha256 from that same Hashed snapshot.
                            match sandbox.as_ref().and_then(|sandbox| {
                                sandbox
                                    .resolve_no_symlink(&root, &rel)
                                    .ok()
                                    .and_then(|file_path| {
                                        crate::publish::paths::hash_regular_file(&file_path).ok()
                                    })
                            }) {
                                Some(hashed) => (
                                    (hashed.stat.mtime_ns >= 0).then(|| {
                                        super::automatic::path_revision_from_stat(
                                            &root,
                                            &rel,
                                            hashed.stat,
                                        )
                                    }),
                                    Some(hashed.sha256),
                                ),
                                None => (None, None),
                            }
                        } else {
                            (
                                sandbox.as_ref().and_then(|sandbox| {
                                    super::automatic::path_revision(sandbox, &root, &rel)
                                }),
                                (item.desired.plan.is_none() && !item.fingerprint.is_empty())
                                    .then(|| item.fingerprint.clone()),
                            )
                        };
                    marks.push(Mark {
                        override_revision: mark_overrides.as_ref().map_or(u64::MAX, |batch| {
                            batch.revision_for(&item.album_id, &track_id)
                        }),
                        album_id: item.album_id.clone(),
                        profile_id,
                        profile_revision,
                        naming_revision,
                        path,
                        found,
                        sources_deferred,
                        track_id,
                        root,
                    });
                }
                let written_external_cover_hash: Option<String> = items
                    .iter()
                    .filter(|item| item.eligibility.writes())
                    .find_map(|item| {
                        item.desired
                            .artwork
                            .iter()
                            .find(|art| {
                                art.output_kind == "external_art" && !art.blob_sha256.is_empty()
                            })
                            .map(|art| art.blob_sha256.clone())
                    });
                let missed_sources = marks.iter().any(|mark| mark.sources_deferred);
                let album_id = items.first().map(|item| item.album_id.as_str());
                // In a folder managed without asking, an album that missed
                // a source is run again by itself, whoever ran it: a
                // person's run as well, so the scan of its writes does not
                // start an automatic run straight away. Any run that missed
                // none ends the retries.
                let settle_retry = match album_id {
                    // Only the retry reads this: a read that fails leaves
                    // the album without one, never without its record.
                    Some(album_id) if missed_sources && mode == JobMode::Apply => self
                        .managed_automatically(album_id)
                        .unwrap_or_else(|error| {
                            tracing::warn!(
                                %error,
                                album_id,
                                "no retry queued for the sources a run missed"
                            );
                            false
                        }),
                    Some(_) => true,
                    None => false,
                };
                self.parts
                    .db
                    .write_blocking(Lane::Background, "management.mark_managed", |tx| {
                        use crate::identify::sqlite::{read_album_identity, read_track_identity};
                        let mut album_folder_hashes: std::collections::HashMap<
                            String,
                            Option<String>,
                        > = std::collections::HashMap::new();
                        for mark in &marks {
                            // The match each file was written for, read on
                            // this transaction.
                            let album = read_album_identity(tx, &mark.album_id)?;
                            let release = super::organized::applied_release(
                                tx,
                                &mark.album_id,
                                album.as_ref(),
                            )?;
                            let is_synthetic = release.as_deref().is_some_and(|release| {
                                release.starts_with(super::custom::LOCAL_PREFIX)
                                    || release.starts_with(super::custom::CUSTOM_PREFIX)
                            });
                            let track = read_track_identity(tx, &mark.track_id)?;
                            let release_track = super::organized::applied_release_track(
                                track.as_ref(),
                                release.as_deref(),
                            );
                            let album_identity = album
                                .map(|identity| identity.row_revision)
                                .or_else(|| is_synthetic.then_some(0));
                            let track_identity = track
                                .map(|identity| identity.row_revision)
                                .or_else(|| is_synthetic.then_some(0));
                            let folder_artwork_hash = if let Some(hash) =
                                written_external_cover_hash.as_ref()
                            {
                                Some(hash.clone())
                            } else if let Some(cached) = album_folder_hashes.get(&mark.album_id) {
                                cached.clone()
                            } else {
                                let hash = store::album_folder_artwork(tx, &mark.album_id)?
                                    .map(|art| art.content_hash);
                                album_folder_hashes.insert(mark.album_id.clone(), hash.clone());
                                hash
                            };
                            store::mark_managed(
                                tx,
                                &ManagedMark {
                                    track_id: &mark.track_id,
                                    root_id: &mark.root,
                                    profile_id: &mark.profile_id,
                                    profile_revision: &mark.profile_revision,
                                    naming_revision: &mark.naming_revision,
                                    override_revision: mark.override_revision,
                                    job_id,
                                    album_identity_revision: album_identity,
                                    track_identity_revision: track_identity,
                                    release_mbid: release.as_deref(),
                                    release_track_mbid: release_track.as_deref(),
                                    path_revision: mark.path.clone(),
                                    found_sha256: mark.found.as_deref(),
                                    sources_deferred: mark.sources_deferred,
                                    applied_folder_artwork_hash: folder_artwork_hash.as_deref(),
                                },
                                now,
                            )?;
                        }
                        if let Some(album_id) = album_id
                            && settle_retry
                        {
                            super::automatic::after_run(tx, album_id, missed_sources, now)?;
                        }
                        Ok(())
                    })
            }
            _ => Ok(()),
        }?;
        Ok(extra)
    }

    /// A person undid `source`'s run on the album. When that was a run of
    /// the profile in a folder managed without asking, the files are the
    /// app's own bytes again and automatic management would do the same
    /// run over, so the album is left to the person.
    fn run_undone(
        &self,
        source: &Snapshot,
        album_id: &str,
        job_id: Option<&str>,
        now: f64,
    ) -> Result<(), ManagementError> {
        let profile_run = matches!(
            source.job_mode(),
            Some(JobMode::Apply | JobMode::AutomaticApply)
        ) && source.intent().tag_edit.is_none();
        if profile_run && self.managed_automatically(album_id)? {
            self.parts
                .db
                .write_blocking(Lane::Background, "management.run_undone", |tx| {
                    Ok::<_, ManagementError>(takeover::mark(
                        tx,
                        album_id,
                        takeover::Cause::RunUndone,
                        &[],
                        job_id,
                        now,
                    )?)
                })?;
        }
        Ok(())
    }

    /// Undo one published bundle (see
    /// [`Publishing::undo_bundle`](crate::publish::session::Publishing::undo_bundle)):
    /// a plugin's added file or a change published outside a job. A bundle
    /// a Library Management run wrote is refused: the run is undone from
    /// History, whose undo job also gives back what the run replaced. A
    /// caller who may not undo the bundle is told it does not exist, as
    /// for any other bundle. Blocking.
    pub fn undo_bundle(
        &self,
        bundle_id: &str,
        only_by: Option<&str>,
    ) -> Result<crate::publish::session::AppliedBundle, UndoBundleError> {
        if self.library_off() {
            return Err(ServiceError::Conflict {
                message: super::service::LIBRARY_OFF.to_owned(),
            }
            .into());
        }
        let (run, applied_by) = self
            .parts
            .db
            .read_blocking("management.undo_bundle_source", |conn| {
                let run = jobs::work_of_bundle(conn, bundle_id)?;
                let applied_by = crate::publish::operations::applied_by(conn, bundle_id)?;
                Ok::<_, PublishError>((run, applied_by))
            })
            .map_err(crate::publish::session::publish_error)?;
        if run.is_some() {
            if only_by.is_some_and(|caller| applied_by.flatten().as_deref() != Some(caller)) {
                return Err(ServiceError::NotFound.into());
            }
            return Err(UndoBundleError::RunBundle);
        }
        Ok(self.parts.publishing.undo_bundle(bundle_id, only_by)?)
    }

    /// After an undo job undid `source_job_id`'s run on the album at
    /// `ordinal`, put back the records a run of the whole profile replaced
    /// ([`takeover::restore_records`]), so a hand edit the undo brings
    /// back is the user's again. Blocking.
    pub(super) fn restore_replaced(
        &self,
        source_job_id: &str,
        ordinal: i64,
    ) -> Result<(), ManagementError> {
        self.parts
            .db
            .write_blocking(Lane::Background, "management.restore_records", |tx| {
                Ok::<_, ManagementError>(takeover::restore_records(tx, source_job_id, ordinal)?)
            })
    }

    /// The media servers a finished run asks to rescan: every server whose
    /// own switch is on, when the run's profile (or any written root's profile)
    /// and the library-wide switch both ask for it. Settings that cannot be read
    /// ask for none.
    pub(super) fn refresh_targets(&self, snapshot: &Snapshot) -> Vec<RefreshTarget> {
        let wants = match Self::pinned(snapshot) {
            Ok(pinned) if !pinned.has_root_profiles() => {
                pinned.profile.notification.refresh_external_servers
            }
            Ok(pinned) => {
                let written_roots = self
                    .parts
                    .db
                    .read_blocking("management.refresh_written_roots", |conn| {
                        let mut roots = std::collections::BTreeSet::new();
                        for (ordinal, _) in store::applied_bundles(conn, &snapshot.job.id)? {
                            for item in store::bundle_items(conn, &snapshot.job.id, ordinal)? {
                                if item.eligibility.writes() && !item.source_root.is_empty() {
                                    roots.insert(item.source_root);
                                }
                            }
                        }
                        Ok::<_, ManagementError>(roots)
                    })
                    .unwrap_or_default();
                written_roots.iter().any(|root_id| {
                    pinned
                        .for_root(root_id)
                        .profile
                        .notification
                        .refresh_external_servers
                })
            }
            Err(_) => false,
        };
        if !wants {
            return Vec::new();
        }
        let Some(settings) = self.readable_settings() else {
            tracing::warn!("media server rescans skipped: settings unreadable");
            return Vec::new();
        };
        RefreshTarget::switched_on(&settings.external_refresh)
    }

    /// Queue each target's rescan on the finishing run's own transaction,
    /// due [`REFRESH_DELAY_MS`] later, and note the job on the run. A
    /// rescan already queued for the server is joined, so a burst of runs
    /// asks each server once.
    pub(super) fn queue_refreshes(
        &self,
        tx: &Transaction<'_>,
        job_id: &str,
        targets: &[RefreshTarget],
    ) -> Result<(), ManagementError> {
        let due = self.parts.clock.now_ms().saturating_add(REFRESH_DELAY_MS);
        for &target in targets {
            let queued = self
                .parts
                .jobs
                .enqueue_at(
                    tx,
                    MEDIA_SERVER_REFRESH,
                    target.as_str(),
                    &RefreshJob { target },
                    due,
                )
                .map_err(|error| {
                    if error.is_busy() {
                        ManagementError::Busy(error.to_string())
                    } else {
                        ManagementError::Store(error.to_string())
                    }
                })?;
            store::record_refresh_job(tx, job_id, target, queued.id)?;
        }
        Ok(())
    }

    /// How each rescan a run asked for went, read from the jobs table. A
    /// job that was pruned or folded into a newer request reads as no
    /// record.
    pub async fn external_refreshes(
        &self,
        jobs: &[(RefreshTarget, i64)],
    ) -> Result<Vec<ExternalRefresh>, ManagementError> {
        let mut refreshes = Vec::with_capacity(jobs.len());
        for &(target, id) in jobs {
            let status = self.parts.jobs.get(id).await?;
            refreshes.push(ExternalRefresh::read(target, status));
        }
        Ok(refreshes)
    }
}

/// The jobs-table kind a media server's rescan runs as, keyed by the
/// server ([`RefreshTarget::as_str`]).
pub const MEDIA_SERVER_REFRESH: JobKind = JobKind::new("media_server.refresh");

/// How long after a run its rescans wait, so the runs of a burst join one.
pub const REFRESH_DELAY_MS: i64 = 15_000;

/// A media server Library Management can ask to rescan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RefreshTarget {
    Jellyfin,
    Plex,
    Navidrome,
}

impl RefreshTarget {
    /// The job key and the stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jellyfin => "jellyfin",
            Self::Plex => "plex",
            Self::Navidrome => "navidrome",
        }
    }

    /// The servers the settings switch on, none while the library-wide
    /// switch is off.
    pub fn switched_on(settings: &ExternalRefreshSettings) -> Vec<Self> {
        if !settings.enabled {
            return Vec::new();
        }
        [
            (Self::Jellyfin, settings.jellyfin_enabled),
            (Self::Plex, settings.plex_enabled),
            (Self::Navidrome, settings.navidrome_enabled),
        ]
        .into_iter()
        .filter_map(|(target, on)| on.then_some(target))
        .collect()
    }
}

/// A rescan job's payload: a function of its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshJob {
    pub target: RefreshTarget,
}

/// Why a rescan did not go through. The handler stores these as the
/// job's code; the run's page shows them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum RefreshCode {
    /// The server, or its rescan, is not set up. Not retried.
    #[serde(rename = "EXTERNAL_REFRESH_NOT_CONFIGURED")]
    NotConfigured,
    /// The server refused the saved credential. Not retried.
    #[serde(rename = "EXTERNAL_REFRESH_AUTH_FAILED")]
    AuthFailed,
    /// The server has no rescan call at that address. Not retried.
    #[serde(rename = "EXTERNAL_REFRESH_NOT_FOUND")]
    NotFound,
    /// The server could not be reached. Retried.
    #[serde(rename = "EXTERNAL_REFRESH_UNREACHABLE")]
    Unreachable,
    /// The server answered with an error. Retried.
    #[serde(rename = "EXTERNAL_REFRESH_FAILED")]
    Failed,
    /// The server stopped or the call ran too long. Retried.
    #[serde(rename = "EXTERNAL_REFRESH_INTERRUPTED")]
    Interrupted,
}

impl RefreshCode {
    /// The stored and wire code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotConfigured => "EXTERNAL_REFRESH_NOT_CONFIGURED",
            Self::AuthFailed => "EXTERNAL_REFRESH_AUTH_FAILED",
            Self::NotFound => "EXTERNAL_REFRESH_NOT_FOUND",
            Self::Unreachable => "EXTERNAL_REFRESH_UNREACHABLE",
            Self::Failed => "EXTERNAL_REFRESH_FAILED",
            Self::Interrupted => "EXTERNAL_REFRESH_INTERRUPTED",
        }
    }

    /// The code a job row holds: one of ours, or one the jobs table wrote
    /// when a run did not finish.
    fn read(stored: &str) -> Self {
        use droppedneedle_kernel::jobs::queue::{
            BUSY, HANDLER_PANICKED, INTERRUPTED, LEASE_EXPIRED, TIMED_OUT,
        };
        let ours = [
            Self::NotConfigured,
            Self::AuthFailed,
            Self::NotFound,
            Self::Unreachable,
            Self::Failed,
            Self::Interrupted,
        ]
        .into_iter()
        .find(|code| code.as_str() == stored);
        match ours {
            Some(code) => code,
            None if [
                INTERRUPTED,
                LEASE_EXPIRED,
                TIMED_OUT,
                HANDLER_PANICKED,
                BUSY,
            ]
            .contains(&stored) =>
            {
                Self::Interrupted
            }
            None => Self::Failed,
        }
    }
}

/// Where a rescan stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RefreshState {
    /// Waiting to be sent, or to be tried again after its code.
    Queued,
    /// Being sent.
    Running,
    /// The server took it.
    Done,
    /// Given up for good.
    Failed,
    /// No longer kept (after a week), or joined into a later run's rescan.
    NoRecord,
}

/// One media server's rescan after a run, as the run's page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExternalRefresh {
    pub target: RefreshTarget,
    pub state: RefreshState,
    /// Tries so far.
    pub attempts: u32,
    /// Why the last try did not go through.
    pub code: Option<RefreshCode>,
    /// When it ended, unix ms.
    pub finished_at: Option<i64>,
}

impl ExternalRefresh {
    fn read(target: RefreshTarget, status: Option<JobStatus>) -> Self {
        let Some(status) = status else {
            return Self {
                target,
                state: RefreshState::NoRecord,
                attempts: 0,
                code: None,
                finished_at: None,
            };
        };
        Self {
            target,
            state: match status.state {
                State::Queued => RefreshState::Queued,
                State::Running => RefreshState::Running,
                State::Done => RefreshState::Done,
                State::Failed => RefreshState::Failed,
            },
            attempts: status.attempts,
            code: status.last_error.as_deref().map(RefreshCode::read),
            finished_at: status.finished_at,
        }
    }
}
