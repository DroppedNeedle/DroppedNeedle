//! AcoustID audio fingerprinting source and local chromaprint worker pool bridge.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::super::models::LocalTrackFacts;
use super::super::sqlite::SqliteIdentifyStore;
use crate::scan::coordinator::{ResolverSource as _, SharedResolver};
use crate::scan::pool::BlockingPool;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::acoustid::{AcoustIdClient, AcoustIdEvidence, BatchQuery};

/// What AcoustID heard, per local track id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioMatches {
    pub recordings: HashMap<String, Vec<String>>,
    pub releases: HashMap<String, Vec<String>>,
}

/// AcoustID's answer could not be had. Never the same as hearing nothing:
/// the work that asked waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcoustIdUnavailable {
    /// It was down, resting or asked for a pause: it ends by itself.
    Unreachable,
    /// It answered with an error code other than a refused key or an
    /// unreadable print, which may never change.
    Refused,
    /// The library settings holding its key do not read.
    SettingsUnreadable,
}

impl AcoustIdUnavailable {
    /// Whether waiting has a limit: an answer that may never change must
    /// not hold a download's slot for ever.
    #[must_use]
    pub fn may_never_end(self) -> bool {
        self == Self::Refused
    }
}

impl std::fmt::Display for AcoustIdUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unreachable => "AcoustID could not be reached",
            Self::Refused => "AcoustID answered with an error",
            Self::SettingsUnreadable => "The library settings could not be read",
        })
    }
}

impl From<droppedneedle_providers::acoustid::Unanswered> for AcoustIdUnavailable {
    fn from(why: droppedneedle_providers::acoustid::Unanswered) -> Self {
        use droppedneedle_providers::acoustid::Unanswered;
        match why {
            Unanswered::Code(_) => Self::Refused,
            Unanswered::Paused | Unanswered::Failed => Self::Unreachable,
        }
    }
}

/// What AcoustID heard in each file, by the caller's id.
pub type HeardFiles = Result<HashMap<String, Vec<String>>, AcoustIdUnavailable>;

/// What AcoustID heard in one file: all candidate recording MBIDs plus
/// the highest-scoring match's title/artist/score for held-file triage.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeardAudio {
    pub recording_ids: Vec<String>,
    pub top_evidence: Option<AcoustIdEvidence>,
}

/// Detailed AcoustID answers per file, carrying candidate recording IDs
/// and top-match heard evidence from the same single batch lookup.
pub type HeardFilesDetailed = Result<HashMap<String, HeardAudio>, AcoustIdUnavailable>;

pub trait FingerprintSource: Send + Sync {
    /// Print and look up the given tracks. A track it could not print, or
    /// that AcoustID does not know, is simply absent. No key, or one
    /// AcoustID refuses, hears nothing.
    fn identify<'a>(
        &'a self,
        tracks: &'a [LocalTrackFacts],
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>>;

    /// Print and look up files outside the library (a download being
    /// imported), keyed by the caller's ids: the recordings heard in each.
    /// Nothing is kept. Answers as [`Self::identify`] does.
    fn identify_files<'a>(
        &'a self,
        _files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    /// Like [`Self::identify_files`], also carrying the top match's title,
    /// artist, and score from the same AcoustID response for held-file triage.
    fn identify_files_detailed<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFilesDetailed> {
        Box::pin(async move {
            Ok(self
                .identify_files(files, priority)
                .await?
                .into_iter()
                .map(|(id, recording_ids)| {
                    (
                        id,
                        HeardAudio {
                            recording_ids,
                            top_evidence: None,
                        },
                    )
                })
                .collect())
        })
    }

    /// Like [`Self::identify_files`], but the releases the heard
    /// recordings appear on, for identifying an album nobody named.
    fn identify_file_releases<'a>(
        &'a self,
        _files: &'a [(String, PathBuf)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async { Ok(HashMap::new()) })
    }

    /// True when an AcoustID API key is configured and lookups can run.
    fn is_configured(&self) -> bool {
        false
    }

    /// Look up pre-computed Chromaprint fingerprints (produced during a
    /// single-pass landing decode) without decoding the files a second time.
    fn lookup_fingerprints_detailed<'a>(
        &'a self,
        _prints: &'a [(String, crate::tags::Fingerprint)],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFilesDetailed> {
        Box::pin(async { Ok(HashMap::new()) })
    }
}

/// No fingerprinting (tests, and wiring without a pool).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFingerprints;

impl FingerprintSource for NoFingerprints {
    fn identify<'a>(
        &'a self,
        _tracks: &'a [LocalTrackFacts],
        _priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(async { Ok(AudioMatches::default()) })
    }
}

/// Chromaprint on the CPU pool plus batched AcoustID lookups, at the
/// caller's priority. Prints are kept per track and file revision, so a file is decoded once.
pub struct AcoustIdFingerprints {
    client: AcoustIdClient,
    library: Live<TypedLibrary>,
    roots: SharedResolver,
    pool: BlockingPool,
    store: Arc<SqliteIdentifyStore>,
}

impl AcoustIdFingerprints {
    /// Fingerprints with the AcoustID key in `library` and the files under
    /// the live `roots`, both read when a job needs them.
    pub fn new(
        client: AcoustIdClient,
        library: Live<TypedLibrary>,
        roots: SharedResolver,
        pool: BlockingPool,
        store: Arc<SqliteIdentifyStore>,
    ) -> Self {
        Self {
            client,
            library,
            roots,
            pool,
            store,
        }
    }

    /// The AcoustID application key and the user key (blank when not set)
    /// to look up with, read per job so a change applies without a
    /// restart. `None` means fingerprinting is off. Settings that
    /// do not read, or AcoustID resting after an outage, wait before any
    /// audio is decoded.
    fn lookup_key(&self) -> Result<Option<(String, String)>, AcoustIdUnavailable> {
        let settings = self
            .library
            .read()
            .ok_or(AcoustIdUnavailable::SettingsUnreadable)?;
        let key = settings.acoustid_api_key.expose().trim().to_owned();
        if key.is_empty() {
            return Ok(None);
        }
        if self.client.resting_after_failures() {
            return Err(AcoustIdUnavailable::Unreachable);
        }
        let user = settings.acoustid_user_key.expose().trim().to_owned();
        Ok(Some((key, user)))
    }

    async fn identify_tracks(
        &self,
        tracks: &[LocalTrackFacts],
        priority: RequestPriority,
    ) -> Result<AudioMatches, AcoustIdUnavailable> {
        let Some((key, user)) = self.lookup_key()? else {
            return Ok(AudioMatches::default());
        };
        // Prints already taken for these exact files come from the store.
        let wanted: Vec<(String, String)> = tracks
            .iter()
            .map(|track| (track.local_track_id.clone(), track.stat_revision.clone()))
            .collect();
        let store = self.store.clone();
        // A print that cannot be read is logged and the file decoded
        // again: that gives the same print.
        let stored: HashMap<String, (String, u32)> = tokio::task::spawn_blocking(move || {
            wanted
                .into_iter()
                .filter_map(|(id, revision)| match store.fingerprint(&id, &revision) {
                    Ok(print) => Some((id, print?)),
                    Err(error) => {
                        tracing::warn!(%error, track_id = id, "stored fingerprint unreadable");
                        None
                    }
                })
                .collect()
        })
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "reading stored fingerprints failed");
            HashMap::new()
        });
        let registry = self.roots.resolver().registry().clone();
        let jobs: Vec<PrintJob> = tracks
            .iter()
            .filter(|track| !stored.contains_key(&track.local_track_id))
            .filter_map(|track| {
                let root = registry.resolve(&track.root_id)?;
                Some((
                    track.local_track_id.clone(),
                    root.path.clone(),
                    root.path.join(&track.relative_path),
                ))
            })
            .collect();
        let mut prints: Vec<(String, String, u32)> = stored
            .into_iter()
            .map(|(id, (print, seconds))| (id, print, seconds))
            .collect();
        let already_kept = prints.len();
        prints.extend(self.print(jobs).await);
        let queries: Vec<BatchQuery<'_>> = prints
            .iter()
            .map(|(_, print, seconds)| BatchQuery {
                fingerprint: print,
                duration_secs: u64::from(*seconds),
            })
            .collect();
        let lookup = self
            .client
            .lookup_batch(&key, &user, &queries, priority)
            .await;
        let revisions: HashMap<String, String> = tracks
            .iter()
            .map(|track| (track.local_track_id.clone(), track.stat_revision.clone()))
            .collect();
        let found = match lookup {
            Ok(found) => found,
            Err(why) => {
                tracing::info!(?why, "AcoustID did not answer; the lookup waits");
                self.keep_unasked(&prints[already_kept..], &revisions).await;
                return Err(why.into());
            }
        };
        let mut matches = AudioMatches::default();
        for (index, heard) in &found {
            let Some((id, _, _)) = prints.get(*index) else {
                continue;
            };
            if !heard.recording_ids.is_empty() {
                matches
                    .recordings
                    .insert(id.clone(), heard.recording_ids.clone());
            }
            if !heard.release_ids.is_empty() {
                matches
                    .releases
                    .insert(id.clone(), heard.release_ids.clone());
            }
        }
        // Keep every print the lookup answered for, matched or not.
        let keep: Vec<(String, String, String, u32, bool)> = found
            .keys()
            .filter_map(|index| {
                let (id, print, seconds) = prints.get(*index)?;
                let revision = revisions.get(id)?.clone();
                let matched = matches.recordings.contains_key(id);
                Some((id.clone(), revision, print.clone(), *seconds, matched))
            })
            .collect();
        let store = self.store.clone();
        let kept = tokio::task::spawn_blocking(move || {
            for (id, revision, print, seconds, matched) in keep {
                if let Err(error) = store.save_fingerprint(&id, &revision, &print, seconds, matched)
                {
                    tracing::warn!(%error, track_id = id, "fingerprint not kept");
                }
            }
        })
        .await;
        if let Err(error) = kept {
            tracing::warn!(%error, "keeping fingerprints failed");
        }
        Ok(matches)
    }

    /// Keep prints AcoustID did not answer for, so the retry does not
    /// decode the audio again.
    async fn keep_unasked(
        &self,
        prints: &[(String, String, u32)],
        revisions: &HashMap<String, String>,
    ) {
        let keep: Vec<(String, String, String, u32)> = prints
            .iter()
            .filter_map(|(id, print, seconds)| {
                let revision = revisions.get(id)?.clone();
                Some((id.clone(), revision, print.clone(), *seconds))
            })
            .collect();
        let store = self.store.clone();
        let kept = tokio::task::spawn_blocking(move || {
            for (id, revision, print, seconds) in keep {
                if let Err(error) = store.keep_fingerprint(&id, &revision, &print, seconds) {
                    tracing::warn!(%error, track_id = id, "fingerprint not kept");
                }
            }
        })
        .await;
        if let Err(error) = kept {
            tracing::warn!(%error, "keeping fingerprints failed");
        }
    }
}

/// A file to print: caller id, the folder it is read beneath, its path.
type PrintJob = (String, PathBuf, PathBuf);

impl AcoustIdFingerprints {
    /// Chromaprint each file on the CPU pool: (id, print, seconds).
    async fn print(&self, jobs: Vec<PrintJob>) -> Vec<(String, String, u32)> {
        let printed = futures_util::future::join_all(jobs.into_iter().map(|(id, root, path)| {
            let pool = self.pool.clone();
            async move {
                let result = pool
                    .run(move || {
                        crate::tags::generate_fingerprint(crate::tags::TrackFile::new(&root, &path))
                    })
                    .await;
                (id, result)
            }
        }))
        .await;
        let mut prints = Vec::new();
        for (id, result) in printed {
            match result {
                // AcoustID cannot read a print of no items, whatever the wait.
                Ok(Ok(print)) if print.duration_seconds > 0 && print.raw_items > 0 => {
                    prints.push((id, print.fingerprint, print.duration_seconds));
                }
                Ok(Ok(_)) => tracing::debug!(track = id, "audio too short to fingerprint"),
                Ok(Err(error)) => tracing::info!(track = id, %error, "fingerprint failed"),
                Err(error) => tracing::warn!(track = id, %error, "fingerprint job failed"),
            }
        }
        prints
    }

    async fn identify_paths(
        &self,
        files: &[(String, PathBuf)],
        priority: RequestPriority,
    ) -> HeardFiles {
        Ok(self
            .heard_in_paths(files, priority)
            .await?
            .into_iter()
            .filter_map(|(id, heard)| {
                (!heard.recording_ids.is_empty()).then_some((id, heard.recording_ids))
            })
            .collect())
    }

    /// Print files outside the library and look them up, by caller id.
    /// They are not below a library folder: each is read beneath its own
    /// folder, as the landing that hands them over confines them.
    async fn heard_in_paths(
        &self,
        files: &[(String, PathBuf)],
        priority: RequestPriority,
    ) -> Result<HashMap<String, droppedneedle_providers::acoustid::BatchMatch>, AcoustIdUnavailable>
    {
        if files.is_empty() {
            return Ok(HashMap::new());
        }
        let Some((key, user)) = self.lookup_key()? else {
            return Ok(HashMap::new());
        };
        let jobs = files
            .iter()
            .filter_map(|(id, path)| Some((id.clone(), path.parent()?.to_path_buf(), path.clone())))
            .collect();
        let prints = self.print(jobs).await;
        let queries: Vec<BatchQuery<'_>> = prints
            .iter()
            .map(|(_, print, seconds)| BatchQuery {
                fingerprint: print,
                duration_secs: u64::from(*seconds),
            })
            .collect();
        let found = self
            .client
            .lookup_batch(&key, &user, &queries, priority)
            .await
            .map_err(|why| {
                tracing::info!(?why, "AcoustID did not answer; the lookup waits");
                AcoustIdUnavailable::from(why)
            })?;
        Ok(found
            .into_iter()
            .filter_map(|(index, heard)| {
                let (id, _, _) = prints.get(index)?;
                Some((id.clone(), heard))
            })
            .collect())
    }
    /// Look up already-computed Chromaprint fingerprints on AcoustID without
    /// re-decoding their audio files.
    async fn lookup_precomputed(
        &self,
        prints: &[(String, crate::tags::Fingerprint)],
        priority: RequestPriority,
    ) -> HeardFilesDetailed {
        if prints.is_empty() {
            return Ok(HashMap::new());
        }
        let Some((key, user)) = self.lookup_key()? else {
            return Ok(HashMap::new());
        };
        let valid: Vec<(&String, &str, u32)> = prints
            .iter()
            .filter_map(|(id, print)| {
                (print.duration_seconds > 0 && print.raw_items > 0).then_some((
                    id,
                    print.fingerprint.as_str(),
                    print.duration_seconds,
                ))
            })
            .collect();
        if valid.is_empty() {
            return Ok(HashMap::new());
        }
        let queries: Vec<BatchQuery<'_>> = valid
            .iter()
            .map(|(_, print, seconds)| BatchQuery {
                fingerprint: print,
                duration_secs: u64::from(*seconds),
            })
            .collect();
        let found = self
            .client
            .lookup_batch(&key, &user, &queries, priority)
            .await
            .map_err(|why| {
                tracing::info!(?why, "AcoustID did not answer; the lookup waits");
                AcoustIdUnavailable::from(why)
            })?;
        Ok(found
            .into_iter()
            .filter_map(|(index, heard)| {
                let (id, _, _) = valid.get(index)?;
                (!heard.recording_ids.is_empty()).then_some((
                    (*id).clone(),
                    HeardAudio {
                        recording_ids: heard.recording_ids,
                        top_evidence: heard.top_evidence,
                    },
                ))
            })
            .collect())
    }
}

impl FingerprintSource for AcoustIdFingerprints {
    fn identify<'a>(
        &'a self,
        tracks: &'a [LocalTrackFacts],
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<AudioMatches, AcoustIdUnavailable>> {
        Box::pin(self.identify_tracks(tracks, priority))
    }

    fn identify_files<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(self.identify_paths(files, priority))
    }

    fn identify_files_detailed<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFilesDetailed> {
        Box::pin(async move {
            Ok(self
                .heard_in_paths(files, priority)
                .await?
                .into_iter()
                .filter_map(|(id, heard)| {
                    (!heard.recording_ids.is_empty()).then_some((
                        id,
                        HeardAudio {
                            recording_ids: heard.recording_ids,
                            top_evidence: heard.top_evidence,
                        },
                    ))
                })
                .collect())
        })
    }

    fn identify_file_releases<'a>(
        &'a self,
        files: &'a [(String, PathBuf)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFiles> {
        Box::pin(async move {
            Ok(self
                .heard_in_paths(files, priority)
                .await?
                .into_iter()
                .filter_map(|(id, heard)| {
                    (!heard.release_ids.is_empty()).then_some((id, heard.release_ids))
                })
                .collect())
        })
    }

    fn is_configured(&self) -> bool {
        self.lookup_key().ok().flatten().is_some()
    }

    fn lookup_fingerprints_detailed<'a>(
        &'a self,
        prints: &'a [(String, crate::tags::Fingerprint)],
        priority: RequestPriority,
    ) -> BoxFuture<'a, HeardFilesDetailed> {
        Box::pin(self.lookup_precomputed(prints, priority))
    }
}
