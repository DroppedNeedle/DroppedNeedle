//! One sync pass, run as a [`KIND`](super::KIND) job: read what changed at
//! the playlist's source, add the new songs, and record how the pass went.

use std::collections::HashSet;
use std::time::Duration;

use droppedneedle_catalog::collections::db::StoreError;
use droppedneedle_catalog::collections::store::playlists::{SourceEntry, SourcePlace, Written};
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::events::{PlaylistSyncChanged, UserNotice, new_event_id};
use droppedneedle_kernel::jobs::BoxFuture;
use droppedneedle_kernel::jobs::queue::{JobCtx, JobError, JobHandler, Outcome, PAYLOAD_INVALID};
use droppedneedle_providers::spotify::models::EntryTrack;
use droppedneedle_providers::{ProviderError, RequestPriority};

use super::models::{SyncFailure, SyncSource, sync_source};
use super::store::SyncRow;
use super::walk::WalkStop;
use super::{SpotifySync, SyncJob, jitter};
use crate::imports::spotify::ImportedTrack;
use crate::imports::spotify_client::{SpotifyError, TokenRefresher};
use crate::imports::spotify_store::source_entry;
use crate::imports::{LIKED_SONGS_REF, spotify_oauth::SpotifyConnection};
use crate::requests::mix::import::SyncReadError;

/// How long after a pass the next one is due, before its spread.
const PASS_INTERVAL: Duration = Duration::from_secs(3600);
/// The spread added to each next pass, at most.
const PASS_SPREAD: Duration = Duration::from_secs(600);
/// The songs are read in full at least this often, whatever the source's
/// version says (or every day when the source keeps none).
const FULL_READ: Duration = Duration::from_secs(24 * 3600);
/// The wait after a failure that only a person can fix: a link, a
/// permission, a playlist taken away. A reconnect queues a pass at once.
const PERSON_WAIT: Duration = Duration::from_secs(24 * 3600);
/// The longest wait after a failure that may clear by itself.
const BACKOFF_CAP: Duration = Duration::from_secs(24 * 3600);
/// Liked Songs read per page (Spotify's maximum).
const LIKED_PAGE: i64 = 50;
/// How often a pass looks again while an import of its playlist is queued
/// or running.
const IMPORT_RECHECK: Duration = Duration::from_secs(15);
/// The longest a pass waits for the Spotify app settings to be saved
/// before it reads them again. A save wakes it at once.
const SETTINGS_RECHECK: Duration = Duration::from_secs(300);

/// What a pass ended with.
enum Ended {
    /// Finished: songs added and requested this pass.
    Done { added: usize, requested: usize },
    /// The source or the store failed; the row says why.
    Failed {
        failure: SyncFailure,
        retry_after: Option<u64>,
    },
    /// Nothing to do: the sync is off, the playlist is gone, its source is
    /// turned off on this server, or an import of the playlist is waiting.
    Idle,
    /// The database was busy, or the pass was stopped: put the job back.
    Busy,
}

/// What a pass read of its source: the songs to add, the version they were
/// read at when the source keeps one, and where the new ones go.
struct Songs {
    songs: Vec<SourceEntry>,
    snapshot: Option<String>,
    place: SourcePlace,
}

/// A pass that failed for `failure`.
fn failed(failure: SyncFailure) -> Ended {
    Ended::Failed {
        failure,
        retry_after: None,
    }
}

fn ms(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// The failure a Spotify error is, for a playlist or for Liked Songs.
fn failure_of(error: SpotifyError, liked: bool) -> Ended {
    let failure = match error {
        SpotifyError::Busy => return Ended::Busy,
        SpotifyError::NotLinked => SyncFailure::NotLinked,
        SpotifyError::Forbidden if liked => SyncFailure::NeedsReconnect,
        SpotifyError::Forbidden | SpotifyError::NotFound => SyncFailure::PlaylistGone,
        SpotifyError::RateLimited { retry_after } => {
            return Ended::Failed {
                failure: SyncFailure::RateLimited,
                retry_after,
            };
        }
        SpotifyError::Unavailable(cause) => {
            tracing::warn!(%cause, "spotify sync could not read spotify");
            SyncFailure::Unavailable
        }
        SpotifyError::Store(cause) => {
            tracing::error!(%cause, "spotify sync link store failed");
            SyncFailure::SaveFailed
        }
    };
    failed(failure)
}

/// Each track once, at its first place.
fn each_once(tracks: Vec<EntryTrack>) -> Vec<EntryTrack> {
    let mut seen = HashSet::new();
    tracks
        .into_iter()
        .filter(|track| track.id.as_ref().is_some_and(|id| seen.insert(id.clone())))
        .collect()
}

impl SpotifySync {
    /// Run one pass of `playlist_id`'s sync.
    pub(super) async fn pass(&self, job: &JobCtx, playlist_id: &str) -> Outcome {
        let ended = self.try_pass(job, playlist_id).await;
        let now = self.store.now_ms();
        match ended {
            Ended::Idle => Outcome::Done,
            Ended::Busy => Outcome::Busy,
            Ended::Done { added, requested } => {
                if added > 0 || requested > 0 {
                    self.announce(playlist_id, added, requested).await;
                }
                Outcome::Done
            }
            Ended::Failed {
                failure,
                retry_after,
            } => {
                let failures = match self.store.get(playlist_id).await {
                    Ok(row) => row.map_or(0, |row| row.failures),
                    Err(DbError::Busy { .. }) => return Outcome::Busy,
                    Err(error) => {
                        tracing::error!(%error, "spotify sync row read failed");
                        0
                    }
                };
                let wait = match failure {
                    SyncFailure::NotLinked
                    | SyncFailure::NeedsReconnect
                    | SyncFailure::PlaylistGone => PERSON_WAIT,
                    SyncFailure::Unavailable
                    | SyncFailure::SaveFailed
                    | SyncFailure::RateLimited => {
                        let doubled = PASS_INTERVAL
                            .saturating_mul(1 << failures.clamp(0, 5) as u32)
                            .min(BACKOFF_CAP);
                        doubled.max(Duration::from_secs(retry_after.unwrap_or(0)))
                    }
                };
                let next = now
                    .saturating_add(ms(wait))
                    .saturating_add(jitter(PASS_SPREAD));
                match self.store.fail(job, playlist_id, failure, next).await {
                    Ok(()) | Err(JobError::LeaseLost) => Outcome::Done,
                    Err(error) if error.is_busy() => Outcome::Busy,
                    Err(error) => {
                        tracing::error!(%error, "spotify sync failure not recorded");
                        Outcome::Done
                    }
                }
            }
        }
    }

    async fn try_pass(&self, job: &JobCtx, playlist_id: &str) -> Ended {
        let row = match self.store.get(playlist_id).await {
            Ok(Some(row)) if row.enabled => row,
            Ok(_) => return Ended::Idle,
            Err(DbError::Busy { .. }) => return Ended::Busy,
            Err(error) => {
                tracing::error!(%error, "spotify sync row read failed");
                return Ended::Idle;
            }
        };
        let (owner, source) = match self.playlists.source_of(playlist_id).await {
            Ok(Some(found)) => found,
            Ok(None) => return self.idle_until_next(playlist_id).await,
            Err(StoreError::Busy(_)) => return Ended::Busy,
            Err(StoreError::Internal(cause)) => {
                tracing::error!(%cause, "spotify sync playlist read failed");
                return self.idle_until_next(playlist_id).await;
            }
        };
        let Some((source, source_id)) = sync_source(source.as_deref()) else {
            return self.idle_until_next(playlist_id).await;
        };
        // An import queued before sync was turned on would replace what
        // this pass records, so the pass waits for it to end. The sync
        // stays due, so the due tick also queues it if this put-back fails.
        let import = match source {
            SyncSource::Spotify => self.store.import_waiting(&owner, source_id).await,
            // A ListenBrainz import runs in its own request.
            SyncSource::Listenbrainz => Ok(false),
        };
        match import {
            Ok(false) => {}
            Ok(true) => {
                let at = self.store.now_ms().saturating_add(ms(IMPORT_RECHECK));
                return match self.store.queue_at(playlist_id, at).await {
                    Ok(()) => Ended::Idle,
                    Err(error) if error.is_busy() => Ended::Busy,
                    Err(error) => {
                        tracing::error!(%error, "spotify sync pass not put back behind its import");
                        Ended::Idle
                    }
                };
            }
            Err(DbError::Busy { .. }) => return Ended::Busy,
            Err(error) => {
                tracing::error!(%error, "spotify sync import read failed");
                return Ended::Idle;
            }
        }
        if let Err(ended) = self.move_next_check(playlist_id).await {
            return ended;
        }
        let read = match source {
            SyncSource::Spotify => {
                self.spotify_songs(job, playlist_id, &owner, source_id, &row)
                    .await
            }
            SyncSource::Listenbrainz => self.listenbrainz_songs(&owner, source_id, &row).await,
        };
        let added = match read {
            Err(ended) => return ended,
            Ok(None) => 0,
            Ok(Some(Songs {
                songs,
                snapshot,
                place,
            })) => {
                let taken = match self
                    .playlists
                    .owned_by(&owner)
                    .append_from_source(playlist_id, songs, place)
                    .await
                {
                    Ok(Written::Done(taken)) => taken,
                    Ok(Written::Missing | Written::Refused) => return Ended::Idle,
                    Err(StoreError::Busy(_)) => return Ended::Busy,
                    Err(StoreError::Internal(cause)) => {
                        tracing::error!(%cause, "spotify sync songs not saved");
                        return Ended::Failed {
                            failure: SyncFailure::SaveFailed,
                            retry_after: None,
                        };
                    }
                };
                // The source's version is kept only once its songs are in, so
                // a write that failed is read again on the next pass.
                match self.store.set_read(playlist_id, snapshot).await {
                    Ok(()) => {}
                    Err(DbError::Busy { .. }) => return Ended::Busy,
                    Err(error) => {
                        tracing::error!(%error, "spotify sync read mark not saved");
                    }
                }
                if !taken.added.is_empty()
                    && let Err(error) = self
                        .playlists
                        .owned_by(&owner)
                        .link_library_copies(playlist_id)
                        .await
                {
                    tracing::warn!(%error, "synced songs not linked to the library");
                }
                taken.added.len()
            }
        };
        let principal = match self.store.owner(&owner).await {
            Ok(Some(found)) => found,
            Ok(None) => return Ended::Idle,
            Err(DbError::Busy { .. }) => return Ended::Busy,
            Err(error) => {
                tracing::error!(%error, "spotify sync owner read failed");
                return Ended::Idle;
            }
        };
        // Albums are looked for either way; only a grant files requests.
        let granted = self
            .holds_grant(playlist_id, principal.role(), row.grant)
            .await;
        let walked = match self
            .walk(job, playlist_id, &principal, row.whole_albums, granted)
            .await
        {
            Ok(walked) => walked,
            Err(WalkStop::Busy) => return Ended::Busy,
            Err(WalkStop::Failed(cause)) => {
                tracing::error!(%cause, "spotify sync walk failed");
                return Ended::Failed {
                    failure: SyncFailure::SaveFailed,
                    retry_after: None,
                };
            }
        };
        if job.token().is_cancelled() {
            return Ended::Busy;
        }
        let requested = walked.requested;
        match self.store.finish(job, playlist_id, walked.hold).await {
            Ok(()) | Err(JobError::LeaseLost) => Ended::Done { added, requested },
            Err(error) if error.is_busy() => Ended::Busy,
            Err(error) => {
                tracing::error!(%error, "spotify sync pass not recorded");
                Ended::Done { added, requested }
            }
        }
    }

    /// The songs of the owner's Spotify playlist, or Liked Songs, when they
    /// may have changed.
    async fn spotify_songs(
        &self,
        job: &JobCtx,
        playlist_id: &str,
        owner: &str,
        spotify_id: &str,
        row: &SyncRow,
    ) -> Result<Option<Songs>, Ended> {
        let mut changes = self.settings.subscribe();
        let raw = match self.settings.get_raw() {
            Ok(raw) => raw,
            // The settings read logs its own failure, once per revision.
            Err(_) => {
                tokio::select! {
                    _ = changes.changed() => {}
                    () = job.token().cancelled() => {}
                    () = tokio::time::sleep(SETTINGS_RECHECK) => {}
                }
                return Err(Ended::Busy);
            }
        };
        if !super::app_ready(&raw) {
            return Err(Ended::Idle);
        }
        let liked = spotify_id == LIKED_SONGS_REF;
        let link: SpotifyConnection = match self.links.get(owner).await {
            Ok(Some(link)) => link,
            Ok(None) => return Err(failure_of(SpotifyError::NotLinked, liked)),
            Err(error) => return Err(failure_of(error, liked)),
        };
        if liked && !link.reads_liked_songs() {
            return Err(failed(SyncFailure::NeedsReconnect));
        }
        let refresher = TokenRefresher::new(
            &self.client,
            &self.links,
            owner,
            (&raw.client_id, raw.client_secret.expose()),
            link,
            RequestPriority::BackgroundSync,
        );
        let read = if liked {
            self.read_liked(&refresher, playlist_id).await
        } else {
            self.read_playlist(&refresher, spotify_id, row).await
        };
        let read = read.map_err(|error| failure_of(error, liked))?;
        Ok(read.map(|(tracks, snapshot)| Songs {
            songs: tracks
                .iter()
                .map(|track| source_entry(&ImportedTrack::from_spotify(track, None, None)))
                .collect(),
            snapshot,
            place: if liked {
                SourcePlace::Top
            } else {
                SourcePlace::End
            },
        }))
    }

    /// The songs of the owner's ListenBrainz playlist, read once a day:
    /// `None` in between, when the pass only requests what is left.
    async fn listenbrainz_songs(
        &self,
        owner: &str,
        listenbrainz_id: &str,
        row: &SyncRow,
    ) -> Result<Option<Songs>, Ended> {
        if !self.listenbrainz.reads_on() {
            return Err(Ended::Idle);
        }
        if !self.full_read_due(row) {
            return Ok(None);
        }
        let songs = match self.listenbrainz.synced_songs(owner, listenbrainz_id).await {
            Ok(songs) => songs,
            Err(SyncReadError::NotLinked) => return Err(failed(SyncFailure::NotLinked)),
            Err(SyncReadError::Gone) => return Err(failed(SyncFailure::PlaylistGone)),
            Err(SyncReadError::Provider(error)) => {
                tracing::warn!(%error, "playlist sync could not read listenbrainz");
                return Err(match &error {
                    // A refused token reads as no link: linking again fixes it.
                    ProviderError::Unauthorized { .. }
                    | ProviderError::Rejected { .. }
                    | ProviderError::Forbidden { .. } => failed(SyncFailure::NotLinked),
                    ProviderError::RateLimited { .. } => Ended::Failed {
                        failure: SyncFailure::RateLimited,
                        retry_after: error.retry_after_secs(),
                    },
                    _ => failed(SyncFailure::Unavailable),
                });
            }
        };
        let mut seen = HashSet::new();
        Ok(Some(Songs {
            songs: songs
                .into_iter()
                .filter(|song| seen.insert(song.song_id.clone()))
                .collect(),
            snapshot: None,
            place: SourcePlace::End,
        }))
    }

    /// Whether the last full read is a day old, or there was none.
    fn full_read_due(&self, row: &SyncRow) -> bool {
        let now = self.store.now_ms();
        row.read_at
            .is_none_or(|read_at| now.saturating_sub(read_at) >= ms(FULL_READ))
    }

    /// Move the next pass an interval on, so the due tick does not queue
    /// it again while this one runs: a pass's first write.
    async fn move_next_check(&self, playlist_id: &str) -> Result<(), Ended> {
        let next = self
            .store
            .now_ms()
            .saturating_add(ms(PASS_INTERVAL))
            .saturating_add(jitter(PASS_SPREAD));
        match self.store.set_next_check(playlist_id, next).await {
            Ok(()) => Ok(()),
            Err(DbError::Busy { .. }) => Err(Ended::Busy),
            Err(error) => {
                tracing::error!(%error, "spotify sync schedule write failed");
                Err(Ended::Failed {
                    failure: SyncFailure::SaveFailed,
                    retry_after: None,
                })
            }
        }
    }

    /// Nothing to do this pass; the next one is due an interval on.
    async fn idle_until_next(&self, playlist_id: &str) -> Ended {
        match self.move_next_check(playlist_id).await {
            Ok(()) => Ended::Idle,
            Err(ended) => ended,
        }
    }

    /// A playlist's songs when they may have changed since the last full
    /// read: Spotify's version differs from the one kept, either is
    /// missing, or the last full read is a day old. `None` when nothing
    /// changed.
    async fn read_playlist(
        &self,
        refresher: &TokenRefresher<'_>,
        spotify_id: &str,
        row: &SyncRow,
    ) -> Result<Option<(Vec<EntryTrack>, Option<String>)>, SpotifyError> {
        let snapshot = self.client.playlist_snapshot(refresher, spotify_id).await?;
        if !self.full_read_due(row) && snapshot.is_some() && snapshot == row.snapshot_id {
            return Ok(None);
        }
        let tracks = self.client.playlist_tracks(refresher, spotify_id).await?;
        Ok(Some((each_once(tracks), snapshot)))
    }

    /// Liked Songs from the newest, page by page, up to the first page
    /// that holds a song the playlist took before. `None` when the newest
    /// song is one it took.
    async fn read_liked(
        &self,
        refresher: &TokenRefresher<'_>,
        playlist_id: &str,
    ) -> Result<Option<(Vec<EntryTrack>, Option<String>)>, SpotifyError> {
        let seen =
            self.playlists
                .source_song_ids(playlist_id)
                .await
                .map_err(|error| match error {
                    StoreError::Busy(_) => SpotifyError::Busy,
                    StoreError::Internal(cause) => SpotifyError::Store(cause),
                })?;
        let mut tracks = Vec::new();
        let mut offset = 0;
        loop {
            let page = self
                .client
                .saved_tracks_page(refresher, offset, LIKED_PAGE)
                .await?;
            let reached_seen = page
                .tracks
                .iter()
                .any(|track| track.id.as_ref().is_some_and(|id| seen.contains(id)));
            tracks.extend(page.tracks);
            if reached_seen || !page.more {
                break;
            }
            offset += LIKED_PAGE;
        }
        let tracks = each_once(tracks);
        if tracks
            .iter()
            .all(|track| track.id.as_ref().is_some_and(|id| seen.contains(id)))
        {
            return Ok(None);
        }
        Ok(Some((tracks, None)))
    }

    /// Tell the owner's open tabs the playlist changed.
    pub(super) async fn announce(&self, playlist_id: &str, added: usize, requested: usize) {
        let owner = match self.playlists.source_of(playlist_id).await {
            Ok(Some((owner, _))) => owner,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, "spotify sync notice not sent");
                return;
            }
        };
        self.events.notify(
            &owner,
            UserNotice::PlaylistSyncChanged(PlaylistSyncChanged {
                playlist_id: playlist_id.to_owned(),
                added: u32::try_from(added).unwrap_or(u32::MAX),
                requested: u32::try_from(requested).unwrap_or(u32::MAX),
                event_id: new_event_id(),
            }),
        );
    }
}

/// Runs [`KIND`](super::KIND) jobs.
pub struct SpotifySyncJobs {
    sync: std::sync::Arc<SpotifySync>,
}

impl SpotifySyncJobs {
    /// Passes run by `sync`.
    pub fn new(sync: std::sync::Arc<SpotifySync>) -> Self {
        Self { sync }
    }
}

impl JobHandler for SpotifySyncJobs {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let sync = self.sync.clone();
        Box::pin(async move {
            let Ok(payload) = job.payload::<SyncJob>() else {
                return Outcome::Fail {
                    code: PAYLOAD_INVALID,
                };
            };
            sync.pass(&job, &payload.playlist_id).await
        })
    }
}
