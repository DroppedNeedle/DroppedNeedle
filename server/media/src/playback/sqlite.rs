//! The playback store: everything reporting reads and writes in the
//! database.
//!
//! The reporting services are synchronous, so the store uses the blocking
//! forms of [`Db`]: reads go through the request read pool and a play is
//! one background write on the writer lane. Catalog reads hit
//! `local_tracks`, plays land in `library_play_history`, preferences and
//! the scrobble credentials and links come from the [`ListeningStore`],
//! and display names resolve from `auth_users`. The
//! statements are in `sql.rs`.
//!
//! Every call runs through [`off_worker`], which moves a multi-threaded
//! runtime's other tasks off the current thread before it waits on the
//! database, so a busy database never stalls unrelated requests. Reads fail
//! closed (misses and defaults, never an error to the player) and log what
//! failed. A play the lane refuses is logged at error level with its
//! details, so no play disappears silently.
//!
//! A play and its scrobble jobs (one per service it goes to) are written
//! in one transaction: the jobs exist exactly when the play does.
//!
//! How each playback ended lands in `media_playback_events`, one
//! background write of its own that no play, job or count reads.

use std::sync::Arc;

/// Days playback events (`media_playback_events`) are kept before daily
/// background pruning. Counted play history (`library_play_history`) has no
/// age limit.
pub const PLAYBACK_EVENTS_RETENTION_DAYS: i64 = 365;

use droppedneedle_auth::times::{ms_to_secs, secs_to_ms};
use droppedneedle_auth::users::stores::{LastFmKeys, LastFmSwitch};
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::ids::IdGenerator;
use droppedneedle_kernel::jobs::queue::{JobError, JobQueue};
use droppedneedle_library::repairs::plays::{Matched, PlayKeys, match_play};
use rusqlite::OptionalExtension;

use super::equalizer::{
    EqualizerContext, EqualizerMatch, EqualizerPreset, EqualizerPresets, PresetError,
};
use super::events::PlaybackEvent;
use super::forwarding::{ScrobblePayload, Service};
use super::listening::{LastFmSession, ListeningStore, ScrobblePrefs};
use super::ports::{PlayRecord, ProviderFailure, ScrobbleTargets, TrackInfo};
use super::sql;

/// Playback's reads and writes over the database.
pub struct PlaybackStore {
    db: Db,
    ids: Arc<dyn IdGenerator>,
    listening: ListeningStore,
    jobs: JobQueue,
}

/// One stored play, as a scrobble of it is sent: every send of a play is
/// built from this row, so each is the same request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPlay {
    /// Whose play.
    pub user_id: String,
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title, when known.
    pub album_name: Option<String>,
    /// Recording MBID, when known.
    pub recording_mbid: Option<String>,
    /// Track length in milliseconds (0 when unknown).
    pub duration_ms: i64,
    /// Play time, unix seconds.
    pub played_at: i64,
}

impl PlaybackStore {
    /// Playback reads and writes on `db`: plays take their ids from `ids`,
    /// preferences and links come from `listening`, and scrobble jobs go
    /// on `jobs`.
    pub fn new(
        db: Db,
        ids: Arc<dyn IdGenerator>,
        listening: ListeningStore,
        jobs: JobQueue,
    ) -> Self {
        Self {
            db,
            ids,
            listening,
            jobs,
        }
    }

    pub(super) async fn equalizer_presets(&self, user: &str) -> Result<EqualizerPresets, DbError> {
        let user = user.to_owned();
        self.db
            .read("equalizer.read", move |conn| {
                let row = conn
                    .query_row(sql::EQ_PRESETS.text(), [user], sql::EqPresetsRow::read)
                    .optional()?;
                match row {
                    None => Ok(EqualizerPresets::default()),
                    Some(row) => Ok(EqualizerPresets {
                        revision: Some(row.revision),
                        presets: serde_json::from_str(&row.presets)?,
                    }),
                }
            })
            .await
    }

    pub(super) async fn resolve_equalizer(
        &self,
        user: &str,
        tracks: Vec<String>,
        playlist: Option<String>,
    ) -> Result<Vec<EqualizerMatch>, DbError> {
        let user = user.to_owned();
        // Read the presets and their target identities from one snapshot.
        self.db
            .read("equalizer.resolve", move |conn| {
                let row = conn
                    .query_row(sql::EQ_PRESETS.text(), [user], sql::EqPresetsRow::read)
                    .optional()?;
                let list = match row {
                    Some(row) => EqualizerPresets {
                        revision: Some(row.revision),
                        presets: serde_json::from_str(&row.presets)?,
                    },
                    None => EqualizerPresets::default(),
                };
                let mut statement = conn.prepare_cached(sql::EQ_TRACKS.text())?;
                let rows = statement
                    .query_map([serde_json::to_string(&tracks)?], sql::EqTrackRow::read)?;
                let mut matches = Vec::with_capacity(tracks.len());
                for row in rows {
                    let track = row?;
                    let mut genres: Vec<String> = serde_json::from_str(&track.genres)?;
                    if genres.is_empty() {
                        genres.extend(track.genre.filter(|g| !g.trim().is_empty()));
                    }
                    matches.push(list.resolve(
                        track.requested,
                        EqualizerContext {
                            track_id: track.id,
                            track_aliases: serde_json::from_str(&track.track_aliases)?,
                            album_id: track.album_id,
                            album_aliases: serde_json::from_str(&track.album_aliases)?,
                            playlist_id: playlist.as_deref(),
                            genres,
                        },
                    ));
                }
                Ok(matches)
            })
            .await
    }

    pub(super) async fn save_equalizer_presets(
        &self,
        user: &str,
        mut list: EqualizerPresets,
    ) -> Result<EqualizerPresets, PresetError> {
        list.validate()?;
        let user = user.to_owned();
        let next = self.ids.new_id();
        self.db
            .write(Lane::Foreground, "equalizer.save", move |tx| {
                if let Some(revision) = &list.revision {
                    let old = tx
                        .query_row(sql::EQ_PRESETS.text(), [&user], sql::EqPresetsRow::read)
                        .optional()
                        .map_err(DbError::from)?;
                    let old = old
                        .filter(|r| &r.revision == revision)
                        .ok_or(PresetError::Conflict)?;
                    let previous: Vec<EqualizerPreset> =
                        serde_json::from_str(&old.presets).map_err(DbError::from)?;
                    for preset in &mut list.presets {
                        if preset.targets.is_none() {
                            preset.targets = previous
                                .iter()
                                .find(|p| p.id == preset.id)
                                .and_then(|p| p.targets.clone());
                        }
                    }
                    // The request was valid before restoring omitted assignments.
                    list.validate()
                        .map_err(|_| PresetError::RetainedAssignment)?;
                }
                let curves = serde_json::to_string(&list.presets).map_err(DbError::from)?;
                let count = match &list.revision {
                    Some(previous) => tx.execute(
                        sql::SET_EQ_PRESETS.text(),
                        [&user, &curves, &next, previous],
                    ),
                    None => tx.execute(sql::ADD_EQ_PRESETS.text(), [&user, &curves, &next]),
                }
                .map_err(DbError::from)?;
                if count == 0 {
                    return Err(PresetError::Conflict);
                }
                list.revision = Some(next);
                Ok(list)
            })
            .await
    }

    /// The listening preferences and links this store reads.
    pub fn listening(&self) -> &ListeningStore {
        &self.listening
    }

    /// Resolve one track for reporting. An unknown id, or a read that
    /// failed, is `None` (the handler 404s); the catalog never fails a
    /// report.
    pub fn get_track(&self, track_id: &str) -> Option<TrackInfo> {
        off_worker(|| or_logged("playback-track", self.read_track(track_id), || None))
    }

    /// Record one play for the user, with a scrobble job for each service
    /// in `forward`. Every accepted play lands here whatever the user
    /// linked. False when the write failed:
    /// the play and its jobs are then not kept.
    pub fn record(&self, user_id: &str, record: &PlayRecord, forward: ScrobbleTargets) -> bool {
        off_worker(|| self.write_play(user_id, record, forward))
    }

    /// Record how one playback ended, as one background write. A write
    /// that fails is logged with what the event was, and not kept.
    pub fn record_event(&self, user_id: &str, event: &PlaybackEvent) {
        off_worker(|| self.write_event(user_id, event));
    }

    /// Record a delivered scrobble for `(user_id, service)` and clear any
    /// stored delivery error. Best-effort: logs a warning on error and never
    /// fails the scrobble.
    pub async fn record_scrobble_success(&self, user_id: &str, service: Service, now_ms: i64) {
        let user_id_owned = user_id.to_owned();
        if let Err(error) = self
            .db
            .write(Lane::Background, "playback-scrobble-success", move |tx| {
                tx.execute(
                    sql::RECORD_SCROBBLE_SUCCESS.text(),
                    rusqlite::params![user_id_owned, service, now_ms],
                )?;
                Ok::<_, DbError>(())
            })
            .await
        {
            tracing::warn!(
                %error,
                user_id,
                service = service.as_str(),
                "scrobble delivery success not recorded"
            );
        }
    }

    /// Record a service-level scrobble delivery error for `(user_id, service)`.
    /// Best-effort: logs a warning on error and never fails the scrobble.
    pub async fn record_scrobble_error(
        &self,
        user_id: &str,
        service: Service,
        code: &'static str,
        now_ms: i64,
    ) {
        let user_id_owned = user_id.to_owned();
        if let Err(error) = self
            .db
            .write(Lane::Background, "playback-scrobble-error", move |tx| {
                tx.execute(
                    sql::RECORD_SCROBBLE_ERROR.text(),
                    rusqlite::params![user_id_owned, service, code, now_ms],
                )?;
                Ok::<_, DbError>(())
            })
            .await
        {
            tracing::warn!(
                %error,
                user_id,
                service = service.as_str(),
                code,
                "scrobble delivery error not recorded"
            );
        }
    }

    /// Delete playback events that ended more than [`PLAYBACK_EVENTS_RETENTION_DAYS`]
    /// days before `now_ms` (unix ms), in 500-row background chunks. Never
    /// touches counted play history (`library_play_history`).
    pub async fn prune_old_events(&self, now_ms: i64) -> Result<u64, DbError> {
        const CHUNK_LIMIT: usize = 500;
        let cutoff_ms = now_ms.saturating_sub(PLAYBACK_EVENTS_RETENTION_DAYS * 86_400_000);
        let mut total = 0u64;
        loop {
            let deleted = self
                .db
                .write(Lane::Background, "playback-events-prune", move |tx| {
                    Ok::<_, DbError>(
                        tx.prepare_cached(sql::PRUNE_OLD_EVENTS_CHUNK.text())?
                            .execute([cutoff_ms])?,
                    )
                })
                .await?;
            total += deleted as u64;
            if deleted < CHUNK_LIMIT {
                return Ok(total);
            }
        }
    }

    /// Remove every playback event of `user_id` in one write; the count
    /// removed.
    pub async fn forget_events(&self, user_id: &str) -> Result<usize, DbError> {
        let user_id = user_id.to_owned();
        self.db
            .write(Lane::Foreground, "playback-events-forget", move |tx| {
                Ok::<_, DbError>(tx.execute(sql::FORGET_EVENTS.text(), [user_id])?)
            })
            .await
    }

    /// One stored play by id; `None` when it is gone.
    pub async fn play(&self, play_id: &str) -> Result<Option<StoredPlay>, DbError> {
        let id = play_id.to_owned();
        self.db
            .read("playback-scrobble-play", move |conn| {
                Ok(conn
                    .query_row(sql::PLAY.text(), [id], |row| {
                        Ok(StoredPlay {
                            user_id: row.get(0)?,
                            track_name: row.get(1)?,
                            artist_name: row.get(2)?,
                            album_name: row.get(3)?,
                            recording_mbid: row.get(4)?,
                            duration_ms: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                            played_at: ms_to_secs(row.get(6)?),
                        })
                    })
                    .optional()?)
            })
            .await
    }

    /// The user's ListenBrainz token, failure included: `None` is a link
    /// that is missing or does not open.
    pub fn listenbrainz_token_checked(&self, user_id: &str) -> Result<Option<String>, DbError> {
        off_worker(|| self.listening.listenbrainz_token_checked(user_id))
    }

    /// The user's Last.fm signing material, failure included, with
    /// `instance_keys` for a user without their own pair: `None` is a link
    /// that is missing or does not open.
    pub fn lastfm_session_checked(
        &self,
        user_id: &str,
        instance_keys: Option<&LastFmKeys>,
    ) -> Result<Option<LastFmSession>, DbError> {
        off_worker(|| {
            self.listening
                .lastfm_session_checked(user_id, instance_keys)
        })
    }

    /// The user's listening preferences and the scrobble services they
    /// linked, failure included: a scrobble job must not read a failed read
    /// as "switched off".
    pub fn forwarding(&self, user_id: &str) -> Result<(ScrobblePrefs, ScrobbleTargets), DbError> {
        off_worker(|| {
            Ok((
                self.listening.prefs_blocking(user_id)?,
                self.listening.scrobble_links_blocking(user_id)?,
            ))
        })
    }

    /// The user's listening preferences; the column defaults when the
    /// user saved none or the read failed.
    pub fn scrobble_prefs(&self, user_id: &str) -> ScrobblePrefs {
        off_worker(|| {
            or_logged(
                "playback-scrobble-prefs",
                self.listening.prefs_blocking(user_id),
                ScrobblePrefs::default,
            )
        })
    }

    /// The user's presence visibility. Fallible so a failed read redacts
    /// fail-closed instead of failing the report.
    pub fn visibility(&self, user_id: &str) -> Result<String, ProviderFailure> {
        off_worker(|| {
            self.listening
                .prefs_blocking(user_id)
                .map(|prefs| prefs.now_playing_visibility.as_str().to_owned())
                .map_err(|error| {
                    tracing::warn!(read = "playback-visibility", %error, "playback read failed");
                    ProviderFailure(error.to_string())
                })
        })
    }

    /// The user's ListenBrainz token; `None` when unlinked or unreadable.
    pub fn listenbrainz_token(&self, user_id: &str) -> Option<String> {
        off_worker(|| self.listening.listenbrainz_token_blocking(user_id))
    }

    /// The user's Last.fm signing material; `None` while Last.fm is
    /// switched off or the user has no usable session.
    pub fn lastfm_session(&self, user_id: &str, lastfm: &LastFmSwitch) -> Option<LastFmSession> {
        off_worker(|| self.listening.lastfm_session_blocking(user_id, lastfm))
    }

    /// The scrobble services the user linked; a failed read reads as
    /// unlinked.
    pub fn linked(&self, user_id: &str) -> ScrobbleTargets {
        off_worker(|| {
            or_logged(
                "playback-scrobble-links",
                self.listening.scrobble_links_blocking(user_id),
                ScrobbleTargets::default,
            )
        })
    }

    /// The name presence entries show for the user: the display name, else
    /// the username, else the id.
    pub fn display_name(&self, user_id: &str) -> String {
        off_worker(|| {
            or_logged(
                "playback-display-name",
                self.read_display_name(user_id),
                || None,
            )
            .unwrap_or_else(|| user_id.to_owned())
        })
    }
}

/// Run blocking database work. On a multi-threaded runtime the worker hands
/// its other tasks to the rest of the pool first (`block_in_place`); on a
/// current-thread runtime (tests) or outside a runtime it runs inline.
pub(crate) fn off_worker<R>(work: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}

/// The answer of a read, or `fallback` after logging why the read failed.
fn or_logged<T>(read: &'static str, result: Result<T, DbError>, fallback: impl FnOnce() -> T) -> T {
    result.unwrap_or_else(|error| {
        tracing::warn!(read, %error, "playback read failed; answering the default");
        fallback()
    })
}

impl PlaybackStore {
    /// The track a local id names now: an id that continued into another
    /// track reads as that track (retired ids stay aliases).
    fn read_track(&self, track_id: &str) -> Result<Option<TrackInfo>, DbError> {
        self.db.read_blocking("playback-track", |conn| {
            let track = conn
                .query_row(sql::TRACK.text(), [track_id], |row| {
                    let duration_ms = row
                        .get::<_, Option<f64>>("duration_seconds")?
                        .map(|secs| (secs * 1000.0) as i64)
                        .unwrap_or(0);
                    Ok(TrackInfo {
                        track_id: row.get("id")?,
                        title: row.get("title")?,
                        artist_name: row
                            .get::<_, Option<String>>("artist_name")?
                            .unwrap_or_default(),
                        album_title: row.get("album_title")?,
                        duration_ms,
                        recording_mbid: row
                            .get::<_, Option<String>>("recording_mbid")?
                            .filter(|mbid| !mbid.is_empty()),
                        // The release group the album was matched to,
                        // never an id from the file's tags: an unmatched
                        // album has none, and no cover address.
                        rg_mbid: row
                            .get::<_, Option<String>>("rg_mbid")?
                            .filter(|mbid| !mbid.is_empty()),
                        album_id: row.get("local_album_id")?,
                    })
                })
                .optional()?;
            Ok(track)
        })
    }

    /// Insert one play as a background write. A play the lane refuses is
    /// logged with what it was, never dropped silently.
    ///
    /// A play of a library track is filed under the track its id names when
    /// the play is written (a session keeps the track it resolved at start,
    /// which may since have continued or merged into another), its album and
    /// its first credited artist (the album artist when the track credits
    /// none), all read from the catalog in the insert itself. A track that
    /// is gone leaves the three ids empty and the play is kept by name.
    ///
    /// A play made on a connected server or as a preview names no library
    /// track. It is filed the same way when it clearly matches one: see
    /// [`remote_match`], which reads on the write's own transaction.
    ///
    /// Each service in `forward` gets a scrobble job keyed by the play's id
    /// in the same transaction, so a play is forwarded only once it is kept
    /// and a kept play is never forgotten by a restart.
    fn write_play(&self, user_id: &str, record: &PlayRecord, forward: ScrobbleTargets) -> bool {
        let id = self.ids.new_id();
        let outcome = self
            .db
            .write_blocking(Lane::Background, "playback-play", |tx| {
                let named = record.track_id.clone().or_else(|| remote_match(tx, record));
                let track_id = match named {
                    Some(id) => Some(tx.query_row(sql::CURRENT_TRACK_ID.text(), [id], |row| {
                        row.get::<_, String>(0)
                    })?),
                    None => None,
                };
                tx.execute(
                    sql::RECORD_PLAY.text(),
                    rusqlite::params![
                        id,
                        user_id,
                        track_id,
                        record.track_name,
                        record.artist_name,
                        record.album_name,
                        record.recording_mbid,
                        record.release_group_mbid,
                        record.duration_ms,
                        record.source,
                        secs_to_ms(record.played_at),
                    ],
                )?;
                let payload = ScrobblePayload {
                    play_id: id.clone(),
                };
                for service in Service::ALL {
                    if forward.wants(service) {
                        self.jobs.enqueue(tx, service.kind(), &id, &payload)?;
                    }
                }
                Ok::<_, JobError>(())
            });
        match outcome {
            Ok(()) => true,
            Err(error) => {
                tracing::error!(
                    %error,
                    user_id,
                    track = %record.track_name,
                    artist = %record.artist_name,
                    played_at = record.played_at,
                    "play history write failed; the play is not recorded"
                );
                false
            }
        }
    }
}

impl PlaybackStore {
    /// Insert one playback event. An event the lane refuses is logged with
    /// what it was, never dropped silently.
    fn write_event(&self, user_id: &str, event: &PlaybackEvent) {
        let id = self.ids.new_id();
        let outcome = self
            .db
            .write_blocking(Lane::Background, "playback-event", |tx| {
                tx.execute(
                    sql::RECORD_EVENT.text(),
                    rusqlite::params![
                        id,
                        user_id,
                        event.local_track_id,
                        event.recording_mbid,
                        event.release_group_mbid,
                        event.track_name,
                        event.artist_name,
                        event.source,
                        event.client,
                        event.started_at,
                        event.ended_at,
                        event.listened_ms,
                        event.duration_ms,
                        event.ended_by,
                        event.came_from,
                        event.came_from_id,
                        event.counted,
                    ],
                )?;
                Ok::<_, DbError>(())
            });
        if let Err(error) = outcome {
            tracing::error!(
                %error,
                user_id,
                track = %event.track_name,
                artist = %event.artist_name,
                ended_by = event.ended_by.as_str(),
                "playback event write failed; the event is not recorded"
            );
        }
    }
}

/// The library track a play made on a connected server or as a preview
/// is filed under: the one playable track that holds the play's recording
/// id. Names alone never file such a play, and neither does a recording
/// several tracks share. The rule is the one the repair of older plays
/// applies to such a play, so it is filed the same way then and now. A
/// play of the library that names no track is not matched here: the
/// repair files it by its names after the next scan or start.
fn remote_match(conn: &rusqlite::Connection, record: &PlayRecord) -> Option<String> {
    let keys = PlayKeys {
        track_name: record.track_name.clone(),
        artist_name: record.artist_name.clone(),
        album_name: record.album_name.clone(),
        recording_mbid: record.recording_mbid.clone(),
        release_group_mbid: record.release_group_mbid.clone(),
        duration_ms: record.duration_ms,
        source: record.source.clone(),
    };
    if keys.is_local() {
        return None;
    }
    match match_play(conn, &keys) {
        Ok(Matched::Track { id, .. }) => Some(id),
        Ok(Matched::Left(_)) => None,
        Err(error) => {
            tracing::warn!(%error, "play could not be matched to a track; kept by name");
            None
        }
    }
}

impl PlaybackStore {
    /// The user's display name, else their username; `None` when neither
    /// is set or the user is gone.
    fn read_display_name(&self, user_id: &str) -> Result<Option<String>, DbError> {
        let names = self.db.read_blocking("playback-display-name", |conn| {
            let names = conn
                .query_row(sql::DISPLAY_NAMES.text(), [user_id], |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                    ))
                })
                .optional()?;
            Ok::<_, DbError>(names)
        })?;
        Ok(names.and_then(|(display, username)| {
            display
                .into_iter()
                .chain(username)
                .find(|name| !name.trim().is_empty())
        }))
    }
}
