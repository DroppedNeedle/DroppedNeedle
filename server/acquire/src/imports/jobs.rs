//! Spotify playlist imports as [`KIND`] jobs on the jobs table.
//!
//! Starting an import queues one job keyed by user and Spotify playlist,
//! unless that key already has one queued or running, so one import per
//! user and playlist runs at a time. The route answers at once; the job
//! fetches the playlist, resolves its albums and replaces the playlist's
//! rows in one transaction, unless the playlist's sync is on by then: its
//! songs are the sync's, so the job queues the sync's pass instead.
//!
//! A run is safe to repeat: it reads the playlist from Spotify again and
//! replaces the rows wholesale, so a run cut short by a restart is simply
//! run again by the next process, and a run that already wrote leaves the
//! same rows. A busy database puts the job back without spending an
//! attempt. Spotify app settings that do not read hold the job until they
//! are saved again (or a recheck comes round), then put it back the same
//! way, so a broken section never fails an import. Any other failure ends
//! the job failed, with a code read back as an [`ImportFailureReason`].
//!
//! The jobs module runs one handler per kind, so imports run one at a time
//! across users.

use std::sync::Arc;
use std::time::Duration;

use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::events::{
    EventHub, FollowedArtistsImported, PlaylistImported, SavedAlbumsImported, UserNotice,
    new_event_id,
};
use droppedneedle_kernel::jobs::queue::{
    JobCtx, JobError, JobHandler, JobKind, JobQueue, KindSpec, Outcome, PAYLOAD_INVALID, State,
};
use droppedneedle_kernel::jobs::{BoxFuture, CancellationToken};
use serde::{Deserialize, Serialize};

use super::saved_albums::{SavedAlbumsFiling, SavedAlbumsTaken};
use super::spotify::{ImportFailure, SpotifyImportService};
use super::spotify_client::SpotifyError;
use super::{FOLLOWED_ARTISTS_REF, LIKED_SONGS_REF, SAVED_ALBUMS_REF};
use crate::follows::{Follows, ImportArtist};
use crate::requests::error::RequestsError;

/// The import job kind.
pub const KIND: JobKind = JobKind::new("spotify.import");

/// How imports run: a long playlist with many albums to resolve may take
/// a while at background priority, and the runner keeps the lease alive.
pub const SPEC: KindSpec = KindSpec::new(KIND)
    .max_attempts(3)
    .run_timeout(Duration::from_secs(2 * 3600));

/// Not linked to Spotify, or the link no longer refreshes.
pub use droppedneedle_kernel::error::SPOTIFY_NOT_LINKED as NOT_LINKED;
/// Spotify did not answer, or answered something the import cannot read.
pub const UNAVAILABLE: &str = "SPOTIFY_UNAVAILABLE";
/// Spotify refused the playlist's songs: it gives them only to the
/// playlist's owner and the collaborators who joined it.
pub const FORBIDDEN: &str = "SPOTIFY_FORBIDDEN";
/// Spotify kept asking us to slow down.
pub const RATE_LIMITED: &str = "SPOTIFY_RATE_LIMITED";
/// The playlist could not be saved.
pub const SAVE_FAILED: &str = "SPOTIFY_SAVE_FAILED";

/// The longest an import waits for the Spotify app settings to be saved
/// before it reads them again. A save wakes it at once.
const SETTINGS_RECHECK: Duration = Duration::from_secs(300);

/// The job key for one user's import of one Spotify playlist.
pub fn import_job_key(user_id: &str, spotify_playlist_id: &str) -> String {
    format!("spotify:import:{user_id}:{spotify_playlist_id}")
}

/// What one import job carries.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ImportJob {
    user_id: String,
    spotify_playlist_id: String,
    playlist_id: String,
}

/// Where one import stands.
#[derive(Debug, Clone, PartialEq)]
pub enum ImportState {
    /// Queued or running.
    Running,
    /// Finished.
    Done,
    /// Failed.
    Error {
        /// Why.
        reason: ImportFailureReason,
    },
}

/// Why an import failed, read from the job's code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImportFailureReason {
    /// Not linked to Spotify, or the link no longer refreshes.
    NotLinked,
    /// Spotify did not answer, or answered something the import cannot read.
    Unavailable,
    /// Spotify refused the playlist's songs: it gives them only to the
    /// playlist's owner and the collaborators who joined it.
    Forbidden,
    /// Spotify kept asking us to slow down.
    RateLimited,
    /// The playlist could not be saved.
    SaveFailed,
    /// Anything else.
    Other,
}

impl ImportFailureReason {
    /// The reason a failed job's code names.
    pub fn of(code: Option<&str>) -> Self {
        match code {
            Some(NOT_LINKED) => Self::NotLinked,
            Some(UNAVAILABLE) => Self::Unavailable,
            Some(FORBIDDEN) => Self::Forbidden,
            Some(RATE_LIMITED) => Self::RateLimited,
            Some(SAVE_FAILED) => Self::SaveFailed,
            _ => Self::Other,
        }
    }
}

/// Queues imports and reads where they stand.
#[derive(Clone, Debug)]
pub struct SpotifyImports {
    db: Db,
    queue: JobQueue,
}

impl SpotifyImports {
    /// Imports on `queue`, written through `db`.
    pub fn new(db: Db, queue: JobQueue) -> Self {
        Self { db, queue }
    }

    /// Queue the import of `spotify_playlist_id` into `playlist_id` for
    /// `user_id`, unless one for that pair is already queued or running.
    pub async fn start(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
        playlist_id: &str,
    ) -> Result<(), JobError> {
        let key = import_job_key(user_id, spotify_playlist_id);
        if let Some(status) = self.queue.latest(KIND, &key).await?
            && matches!(status.state, State::Queued | State::Running)
        {
            return Ok(());
        }
        let job = ImportJob {
            user_id: user_id.to_owned(),
            spotify_playlist_id: spotify_playlist_id.to_owned(),
            playlist_id: playlist_id.to_owned(),
        };
        let queue = self.queue.clone();
        self.db
            .write(Lane::Foreground, "spotify-import-enqueue", move |tx| {
                queue.enqueue(tx, KIND, &key, &job).map(|_| ())
            })
            .await
    }

    /// Where the newest import of `spotify_playlist_id` for `user_id`
    /// stands, or `None` when there is none.
    pub async fn state(
        &self,
        user_id: &str,
        spotify_playlist_id: &str,
    ) -> Result<Option<ImportState>, DbError> {
        let key = import_job_key(user_id, spotify_playlist_id);
        Ok(self
            .queue
            .latest(KIND, &key)
            .await?
            .map(|status| match status.state {
                State::Queued | State::Running => ImportState::Running,
                State::Done => ImportState::Done,
                State::Failed => ImportState::Error {
                    reason: ImportFailureReason::of(status.last_error.as_deref()),
                },
            }))
    }
}

/// Runs [`KIND`] jobs through the import service.
pub struct SpotifyImportJobs {
    service: Arc<SpotifyImportService>,
    saved: Arc<SavedAlbumsFiling>,
    follows: Follows,
    events: EventHub,
}

impl SpotifyImportJobs {
    /// Imports run by `service`, saved albums filed by `saved` and
    /// followed artists followed through `follows`; each finished one is
    /// announced on `events`.
    pub fn new(
        service: Arc<SpotifyImportService>,
        saved: Arc<SavedAlbumsFiling>,
        follows: Follows,
        events: EventHub,
    ) -> Self {
        Self {
            service,
            saved,
            follows,
            events,
        }
    }
}

/// Maximum unlinked artist names sent over SSE in `followed_artists_imported`.
const NOT_FOUND_SAMPLE_MAX: usize = 3;

/// What a followed-artists import did.
struct ArtistsFollowed {
    followed: usize,
    already_following: usize,
    not_found: Vec<String>,
    not_found_count: usize,
}

/// Read the artists the user follows on Spotify and follow those
/// MusicBrainz links, as the Lidarr import does, with auto-download off.
async fn import_followed_artists(
    service: &SpotifyImportService,
    follows: &Follows,
    user_id: &str,
    cancel: &CancellationToken,
) -> Result<ArtistsFollowed, ImportFailure> {
    let artists = service.followed_artists(user_id, cancel).await?;
    if cancel.is_cancelled() {
        return Err(ImportFailure::Spotify(SpotifyError::Busy));
    }
    let mut seen = std::collections::HashSet::new();
    let mut proven = Vec::new();
    let mut not_found = Vec::new();
    let mut not_found_count = 0usize;
    for artist in artists {
        let name = artist.name.trim().to_owned();
        match artist.mbid {
            Some(mbid) => {
                if name.is_empty() {
                    continue;
                }
                if seen.insert(mbid.clone()) {
                    proven.push(ImportArtist {
                        mbid,
                        name,
                        monitors_new: false,
                    });
                }
            }
            None => {
                not_found_count += 1;
                if not_found.len() < NOT_FOUND_SAMPLE_MAX && !name.is_empty() {
                    not_found.push(name);
                }
            }
        }
    }
    let outcome = follows
        .import(user_id, proven)
        .await
        .map_err(|error| match error {
            RequestsError::Busy { .. } => ImportFailure::Spotify(SpotifyError::Busy),
            other => ImportFailure::Spotify(SpotifyError::Store(format!("{other:?}"))),
        })?;
    Ok(ArtistsFollowed {
        followed: outcome.imported,
        already_following: outcome.already_following,
        not_found,
        not_found_count,
    })
}

/// Read the user's saved albums and file them.
async fn import_saved_albums(
    service: &SpotifyImportService,
    saved: &SavedAlbumsFiling,
    user_id: &str,
    cancel: &CancellationToken,
) -> Result<SavedAlbumsTaken, ImportFailure> {
    let albums = service.saved_albums(user_id, cancel).await?;
    if cancel.is_cancelled() {
        return Err(ImportFailure::Spotify(SpotifyError::Busy));
    }
    let owner = service
        .account(user_id)
        .await?
        .ok_or(ImportFailure::Spotify(SpotifyError::NotLinked))?;
    saved
        .take(&owner, &albums)
        .await
        .map_err(|error| match error {
            RequestsError::Busy { .. } => ImportFailure::Spotify(SpotifyError::Busy),
            other => ImportFailure::Spotify(SpotifyError::Store(format!("{other:?}"))),
        })
}

impl JobHandler for SpotifyImportJobs {
    fn run(&self, job: JobCtx) -> BoxFuture<'static, Outcome> {
        let (service, saved, follows, events) = (
            self.service.clone(),
            self.saved.clone(),
            self.follows.clone(),
            self.events.clone(),
        );
        Box::pin(async move {
            let Ok(import) = job.payload::<ImportJob>() else {
                return Outcome::Fail {
                    code: PAYLOAD_INVALID,
                };
            };
            let mut changes = service.settings_changes();
            let result = if import.spotify_playlist_id == SAVED_ALBUMS_REF {
                import_saved_albums(&service, &saved, &import.user_id, job.token())
                    .await
                    .map(|taken| announce_saved_albums(&events, &import.user_id, taken))
            } else if import.spotify_playlist_id == FOLLOWED_ARTISTS_REF {
                import_followed_artists(&service, &follows, &import.user_id, job.token())
                    .await
                    .map(|done| announce_followed_artists(&events, &import.user_id, done))
            } else {
                service
                    .populate_playlist(
                        &import.user_id,
                        &import.spotify_playlist_id,
                        &import.playlist_id,
                        job.token(),
                    )
                    .await
                    .map(|_| announce_playlist_imported(&events, &import))
            };
            let code = match result {
                Ok(()) => return Outcome::Done,
                // The settings read logs its own failure, once per revision.
                // The job waits for a save, then goes back without spending
                // its attempt.
                Err(ImportFailure::Settings(_)) => {
                    tokio::select! {
                        _ = changes.changed() => {}
                        () = job.token().cancelled() => {}
                        () = tokio::time::sleep(SETTINGS_RECHECK) => {}
                    }
                    return Outcome::Busy;
                }
                Err(ImportFailure::Spotify(SpotifyError::Busy)) => return Outcome::Busy,
                Err(ImportFailure::Spotify(SpotifyError::NotLinked)) => NOT_LINKED,
                Err(ImportFailure::Spotify(SpotifyError::Unavailable(cause))) => {
                    tracing::warn!(%cause, "spotify import fetch failed");
                    UNAVAILABLE
                }
                // A collaborative playlist the person follows but has not
                // joined is listed, and refused here. Liked Songs and saved
                // albums are never such a playlist.
                Err(ImportFailure::Spotify(SpotifyError::Forbidden)) => {
                    tracing::warn!("spotify import refused (403)");
                    if [LIKED_SONGS_REF, SAVED_ALBUMS_REF, FOLLOWED_ARTISTS_REF]
                        .contains(&import.spotify_playlist_id.as_str())
                    {
                        UNAVAILABLE
                    } else {
                        FORBIDDEN
                    }
                }
                Err(ImportFailure::Spotify(SpotifyError::NotFound)) => {
                    tracing::warn!("spotify import found no such playlist (404)");
                    UNAVAILABLE
                }
                // The wait Spotify named decides the next try.
                Err(ImportFailure::Spotify(SpotifyError::RateLimited { retry_after })) => {
                    return Outcome::Retry {
                        code: RATE_LIMITED,
                        at: retry_after.map(|secs| {
                            service
                                .now_ms()
                                .saturating_add_unsigned(secs.saturating_mul(1000))
                        }),
                    };
                }
                // MusicBrainz is down: the albums wait for it, not for a person.
                Err(ImportFailure::MusicBrainz(error)) => {
                    tracing::warn!(%error, "musicbrainz failed; spotify saved albums wait");
                    return Outcome::Retry {
                        code: UNAVAILABLE,
                        at: None,
                    };
                }
                Err(ImportFailure::Spotify(SpotifyError::Store(cause))) => {
                    tracing::error!(%cause, "spotify import write failed");
                    SAVE_FAILED
                }
            };
            Outcome::Fail { code }
        })
    }
}

/// Tell the importing user's open tabs what a followed-artists import did.
fn announce_followed_artists(events: &EventHub, user_id: &str, done: ArtistsFollowed) {
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    events.notify(
        user_id,
        UserNotice::FollowedArtistsImported(FollowedArtistsImported {
            followed: count(done.followed),
            already_following: count(done.already_following),
            not_found: done.not_found,
            not_found_count: count(done.not_found_count),
            event_id: new_event_id(),
        }),
    );
}

/// Tell the importing user's open tabs what a saved-albums import did.
fn announce_saved_albums(events: &EventHub, user_id: &str, taken: SavedAlbumsTaken) {
    events.notify(
        user_id,
        UserNotice::SavedAlbumsImported(SavedAlbumsImported {
            requested: taken.requested,
            favorited: taken.favorited,
            in_library: taken.in_library,
            waiting_approval: taken.waiting_approval,
            skipped: taken.skipped,
            over_quota: taken.over_quota,
            storage_full: taken.storage_full,
            not_found: taken.not_found,
            not_found_count: taken.not_found_count,
            event_id: new_event_id(),
        }),
    );
}

/// Tell the importing user's open tabs the playlist has its tracks, so the
/// list and detail views refresh.
fn announce_playlist_imported(events: &EventHub, import: &ImportJob) {
    events.notify(
        &import.user_id,
        UserNotice::PlaylistImported(PlaylistImported {
            playlist_id: import.playlist_id.clone(),
            event_id: new_event_id(),
        }),
    );
}
