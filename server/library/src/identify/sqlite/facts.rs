//! Album facts, audio fingerprint cache, and artist-link sweep state in SQLite.

use std::collections::{HashMap, HashSet};
use std::sync::MutexGuard;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{CancelFlag, Lane};
use rusqlite::{OptionalExtension as _, Transaction, params};

use super::queue::hex_sha256;
use super::{Drained, Failing, Failure, SqliteIdentifyStore, Swept, changing};
use crate::corrections::artist_convergence::{
    any_waiting, converge_ids, follow_moved, follow_waiting,
};
use crate::corrections::continuation::{DRAIN_BOUND, drain_continuations};
use crate::identify::artist_links::{self, ArtistLink, ArtistLinkError};
use crate::identify::merged_ids;
use crate::identify::models::{FingerprintState, LocalAlbumFacts, LocalTrackFacts};
use crate::identify::queue::{album_input_revision, offer_album};
use crate::identify::sources::ArtistAnswer;
use crate::identify::sql::{AlbumFactTrack, AlbumFactsRow, StoredFingerprint};
use crate::identify::stores::StoreError;
use crate::identity::reads::release_input_hash;

/// The wait after an album's first failure; it doubles with each further
/// failure, up to [`FAILURE_WAIT_CAP_MS`].
const FAILURE_WAIT_MS: i64 = 2_000;
const FAILURE_WAIT_CAP_MS: i64 = 10 * 60 * 1000;
/// A failure not seen again for this long is forgotten.
const FAILURE_FORGET_MS: i64 = 60 * 60 * 1000;

/// Turns one sweep spends on continued tracks before it lets the queue
/// claim: a backlog is worked off over the following sweeps.
const DRAIN_TURNS: usize = 10;

/// After an album sweep finds nothing stale, the next one waits this long
/// unless this store changed something. Plays, sessions and scans write
/// all the time and seldom change a match; a match changed through this
/// store wakes the sweep at once.
const SWEEP_FLOOR: Duration = Duration::from_secs(60);

/// Local album facts the matcher reads, from the catalog the scan
/// writes.
impl SqliteIdentifyStore {
    /// `None` when the album does not exist, is retired, or holds zero
    /// indexed tracks.
    pub fn album_facts(&self, local_album_id: &str) -> Result<Option<LocalAlbumFacts>, StoreError> {
        self.db.read_blocking("identify.album_facts", |conn| {
            Ok(album_facts_on(conn, local_album_id)?)
        })
    }
}

/// Facts for callers that already hold a catalog read snapshot. Returns `None`
/// when the album is missing, retired, or holds zero indexed tracks.
pub(crate) fn album_facts_on(
    conn: &rusqlite::Connection,
    local_album_id: &str,
) -> rusqlite::Result<Option<LocalAlbumFacts>> {
    let album = conn
        .query_row(
            crate::identify::sql::ALBUM_FACTS.text(),
            params![local_album_id],
            AlbumFactsRow::read,
        )
        .optional()?;
    let Some(album) = album else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(crate::identify::sql::ALBUM_FACT_TRACKS.text())?;
    let mut tracks = Vec::new();
    let mut locked = Vec::new();
    let rows = stmt.query_map(params![local_album_id], |row| {
        let row = AlbumFactTrack::read(row)?;
        Ok((
            LocalTrackFacts {
                local_track_id: row.id,
                title: row.title,
                artist_name: row.artist_name,
                track_number: row.track_number.max(0) as u32,
                disc_number: row.disc_number.max(0) as u32,
                duration_secs: row.duration_seconds.map(|seconds| seconds.max(0.0) as u64),
                recording_mbid: row.embedded_recording_mbid,
                release_track_mbid: row.embedded_release_track_mbid,
                release_mbid: row.embedded_release_mbid,
                release_group_mbid: row.embedded_release_group_mbid,
                root_id: row.root_id,
                relative_path: row.relative_path,
                stat_revision: row.stat_revision,
                duration_exact: row.duration_seconds.filter(|seconds| *seconds > 0.0),
                duration_measured: row.duration_measured == Some(1),
                media: row.media,
                barcode: row.barcode,
                catalog_number: row.catalog_number,
                release_country: row.release_country,
                total_discs: row.total_discs.and_then(|total| u32::try_from(total).ok()),
                isrcs: row
                    .isrcs
                    .as_deref()
                    .unwrap_or_default()
                    .split(',')
                    .filter(|isrc| !isrc.is_empty())
                    .map(str::to_owned)
                    .collect(),
            },
            row.membership_locked,
        ))
    })?;
    for row in rows {
        let (track, membership_locked) = row?;
        if membership_locked {
            locked.push(track.local_track_id.clone());
        }
        tracks.push(track);
    }
    if tracks.is_empty() {
        return Ok(None);
    }
    // In the same read as the facts, so a seal can tell whether the
    // files moved after they were read.
    let input_revision = album_input_revision(conn, local_album_id)?;
    Ok(Some(LocalAlbumFacts {
        local_album_id: local_album_id.to_owned(),
        title: album.title,
        album_artist_name: album.album_artist_name,
        year: album.year.and_then(|year| i32::try_from(year).ok()),
        tracks,
        locked_track_ids: locked,
        is_compilation: album.is_compilation,
        input_revision,
    }))
}

/// Version tag for stored prints: the Chromaprint pipeline in
/// `tags::fingerprint` (test2 preset, 120 s window).
///
/// `library_audio_fingerprint_outcomes` references `local_tracks` with
/// `ON DELETE RESTRICT`: a future purge of missing tracks must delete a
/// track's rows here before the track itself.
const FINGERPRINTER_VERSION: &str = "chromaprint-test2-120s";

/// Fingerprints already taken, keyed by track and its file's stat
/// revision, so an unchanged file is never decoded twice.
impl SqliteIdentifyStore {
    /// The stored print and its duration in seconds.
    pub fn fingerprint(
        &self,
        local_track_id: &str,
        stat_revision: &str,
    ) -> Result<Option<(String, u32)>, StoreError> {
        self.db.read_blocking("identify.fingerprint", |conn| {
            Ok(conn
                .query_row(
                    crate::identify::sql::FINGERPRINT.text(),
                    params![local_track_id, stat_revision, FINGERPRINTER_VERSION],
                    StoredFingerprint::read,
                )
                .map(|found| {
                    (
                        found.fingerprint,
                        found.duration_seconds.unwrap_or(0.0).max(0.0) as u32,
                    )
                })
                .optional()?)
        })
    }

    /// Keep a print; `matched` says whether AcoustID knew it.
    pub fn save_fingerprint(
        &self,
        local_track_id: &str,
        stat_revision: &str,
        fingerprint: &str,
        duration_seconds: u32,
        matched: bool,
    ) -> Result<(), StoreError> {
        let state = if matched {
            FingerprintState::Matched
        } else {
            FingerprintState::NoMatch
        };
        self.put_fingerprint(
            local_track_id,
            stat_revision,
            fingerprint,
            duration_seconds,
            state,
        )
    }

    /// Keep a print AcoustID has not been asked about yet, so a lookup
    /// that waits does not decode the audio again.
    pub fn keep_fingerprint(
        &self,
        local_track_id: &str,
        stat_revision: &str,
        fingerprint: &str,
        duration_seconds: u32,
    ) -> Result<(), StoreError> {
        self.put_fingerprint(
            local_track_id,
            stat_revision,
            fingerprint,
            duration_seconds,
            FingerprintState::Deferred,
        )
    }

    fn put_fingerprint(
        &self,
        local_track_id: &str,
        stat_revision: &str,
        fingerprint: &str,
        duration_seconds: u32,
        state: FingerprintState,
    ) -> Result<(), StoreError> {
        let now = self.clock.now_secs();
        self.db
            .write_blocking(Lane::Background, "identify.save_fingerprint", |tx| {
                changing(tx, |tx| {
                    // One print per track: older file revisions are stale.
                    tx.execute(
                        crate::identify::sql::DROP_STALE_FINGERPRINT.text(),
                        params![local_track_id, stat_revision, FINGERPRINTER_VERSION],
                    )?;
                    tx.execute(
                        crate::identify::sql::WRITE_FINGERPRINT.text(),
                        params![
                            hex_sha256(
                                format!(
                                    "{local_track_id}\0{stat_revision}\0{FINGERPRINTER_VERSION}"
                                )
                                .as_bytes()
                            ),
                            local_track_id,
                            stat_revision,
                            FINGERPRINTER_VERSION,
                            state,
                            fingerprint,
                            f64::from(duration_seconds),
                            crate::clock::ms(now),
                        ],
                    )?;
                    Ok(())
                })
            })
            .map(|written| self.landed(written))
    }
}

/// Work out what album `album`'s match proves about its artists and settle
/// their links; with `converge`, also settle every other row holding those
/// ids and merge what the links prove to be one artist. Either way, a row
/// the pass left empty follows its credits.
fn artist_pass(
    tx: &Transaction<'_>,
    clock: &dyn Clock,
    album: &str,
    converge: bool,
) -> Result<(), StoreError> {
    let now = clock.now_ms();
    let linked = artist_links::link_album(tx, album, now)?;
    let now_secs = now as f64 / 1000.0;
    if converge && !linked.ids.is_empty() {
        artist_links::settle_holders(tx, &linked.ids, now)?;
        converge_ids(tx, &linked.ids, now_secs)?;
    }
    follow_moved(tx, &linked.moved, now_secs)?;
    Ok(())
}

/// Artists linked to MusicBrainz from their album's accepted match
/// (`artist_links`).
impl SqliteIdentifyStore {
    /// Work out what the album's match proves about its artists and settle
    /// their links, with no merge of rows the links prove to be one
    /// artist; a row the pass left empty still follows its credits.
    /// Library Management runs this before it plans an album.
    pub fn link_album_artists(&self, local_album_id: &str) -> Result<(), StoreError> {
        self.db
            .write_blocking(Lane::Background, "identify.link_album_artists", |tx| {
                changing(tx, |tx| {
                    artist_pass(tx, &*self.clock, local_album_id, false)
                })
            })
            .map(|written| self.landed(written))
    }

    /// [`Self::link_album_artists`], then merge the rows proven to be one
    /// artist by the ids the album's proofs name and the ids the pass
    /// newly linked. Identification runs this after each attempt and
    /// for each album a sweep finds stale; a person's identity command
    /// runs it once its own write has committed ([`Self::link_after_command`]).
    pub fn link_and_merge_album_artists(&self, local_album_id: &str) -> Result<(), StoreError> {
        self.db
            .write_blocking(
                Lane::Background,
                "identify.link_and_merge_album_artists",
                |tx| changing(tx, |tx| artist_pass(tx, &*self.clock, local_album_id, true)),
            )
            .map(|written| self.landed(written))
    }

    /// [`Self::link_and_merge_album_artists`] right after a person's
    /// identity command committed, so the album's artist proofs and links
    /// are there when the command answers. The command has already moved
    /// the album's identity, so a pass that fails is logged and left to the
    /// sweep; the command's answer stands.
    pub fn link_after_command(&self, local_album_id: &str) {
        if let Err(error) = self.link_and_merge_album_artists(local_album_id) {
            tracing::warn!(
                %error,
                album_id = local_album_id,
                "the album's artist links were not worked out after the change; the sweep tries again"
            );
        }
    }

    /// One sweep: up to [`artist_links::SWEEP_BATCH`] albums whose match
    /// or track mappings changed since their last pass, each in its own
    /// transaction, then up to as many of the app's links, in id order
    /// from where the last sweep stopped, each settled again in its own
    /// transaction. Continued tracks are worked off first. An album or a
    /// link that fails is logged and the sweep goes on; a busy or closing
    /// database stops it, and the next sweep picks up from there.
    pub fn sweep_artist_links(&self) -> Result<(), StoreError> {
        match self.drain_continuations() {
            Ok(()) => {}
            Err(error @ (StoreError::Busy(_) | StoreError::Closed)) => return Err(error),
            Err(error) => tracing::warn!(
                %error,
                "continued tracks not worked off; a later sweep tries again"
            ),
        }
        // Read before the stale albums, so a write that lands meanwhile
        // wakes the next sweep.
        let writes = self.writes.load(Ordering::Relaxed);
        let quiet = self
            .swept_guard()
            .is_some_and(|last| last.writes == writes && last.at.elapsed() < SWEEP_FLOOR);
        if !quiet {
            // Albums waiting after a failure are read past, so they never
            // fill the batch ahead of the rest.
            let waiting = self.albums_waiting();
            let stale: Vec<String> = self
                .db
                .read_blocking("identify.stale_albums", |conn| {
                    Ok::<_, StoreError>(artist_links::stale_albums(
                        conn,
                        artist_links::SWEEP_BATCH + waiting.len(),
                    )?)
                })?
                .into_iter()
                .filter(|album| !waiting.contains(album))
                .take(artist_links::SWEEP_BATCH)
                .collect();
            for album in &stale {
                let key = Failing::Album(album.clone());
                match self.link_and_merge_album_artists(album) {
                    Ok(()) => self.recovered(&key),
                    Err(error @ (StoreError::Busy(_) | StoreError::Closed)) => return Err(error),
                    Err(error) if self.newly_failing(key, &error) => tracing::warn!(
                        %error,
                        album_id = album,
                        "the album's artist links could not be worked out; a later sweep tries again"
                    ),
                    Err(error) => tracing::debug!(
                        %error,
                        album_id = album,
                        "the album's artist links still cannot be worked out"
                    ),
                }
            }
            let any_waiting = self.db.read_blocking("identify.any_waiting", |conn| {
                Ok::<_, StoreError>(any_waiting(conn)?)
            })?;
            let waiting = if any_waiting {
                self.db
                    .write_blocking(Lane::Background, "identify.follow_waiting", |tx| {
                        changing(tx, |tx| {
                            follow_waiting(tx, self.clock.now_ms() as f64 / 1000.0)?;
                            Ok(())
                        })
                    })
                    .map(|written| self.landed(written))
            } else {
                Ok(())
            };
            match waiting {
                Ok(()) => {}
                Err(error @ (StoreError::Busy(_) | StoreError::Closed)) => return Err(error),
                Err(error) => tracing::warn!(
                    %error,
                    "rows waiting to follow their artist credits not looked at; a later sweep tries again"
                ),
            }
            *self.swept_guard() = stale.is_empty().then(|| Swept {
                writes,
                at: Instant::now(),
            });
        }
        let cursor = self.cursor_guard().clone();
        let (rows, due) =
            self.db
                .read_long("identify.linked_artists", &CancelFlag::never(), |conn| {
                    let rows = artist_links::automatic_links_after(
                        conn,
                        &cursor,
                        artist_links::SWEEP_BATCH,
                    )?;
                    let due: HashSet<String> = artist_links::plan(conn, &rows)?
                        .into_iter()
                        .map(|change| match change {
                            artist_links::LinkChange::Link { artist, .. }
                            | artist_links::LinkChange::Unlink { artist, .. } => artist,
                        })
                        .collect();
                    Ok::<_, StoreError>((rows, due))
                })?;
        *self.cursor_guard() = match rows.last() {
            Some(last) if rows.len() == artist_links::SWEEP_BATCH => last.clone(),
            _ => String::new(),
        };
        let mut settled = cursor;
        for artist in rows {
            if due.contains(&artist) {
                let one = std::slice::from_ref(&artist);
                let outcome = self
                    .db
                    .write_blocking(Lane::Background, "identify.settle_artist_link", |tx| {
                        changing(tx, |tx| {
                            artist_links::settle(tx, one, self.clock.now_ms())?;
                            Ok(())
                        })
                    })
                    .map(|written| self.landed(written));
                let key = Failing::Link(artist.clone());
                match outcome {
                    Ok(()) => self.recovered(&key),
                    Err(error @ (StoreError::Busy(_) | StoreError::Closed)) => {
                        // The rest of this batch goes first next time.
                        *self.cursor_guard() = settled;
                        return Err(error);
                    }
                    Err(error) if self.newly_failing(key, &error) => tracing::warn!(
                        %error,
                        artist_id = artist,
                        "an artist link could not be settled; a later sweep tries again"
                    ),
                    Err(error) => tracing::debug!(
                        %error,
                        artist_id = artist,
                        "an artist link still cannot be settled"
                    ),
                }
            }
            settled = artist;
        }
        Ok(())
    }

    /// Up to `limit` releases whose document an album with an accepted
    /// match waits for, the longest wait first.
    pub fn releases_waiting_for_documents(&self, limit: usize) -> Result<Vec<String>, StoreError> {
        self.db.read_blocking("identify.releases_waiting", |conn| {
            Ok(artist_links::releases_waiting(
                conn,
                &release_input_hash(),
                limit,
            )?)
        })
    }

    /// Record that MusicBrainz has no release `release_mbid`: the albums
    /// waiting for its document stop asking for it and are offered for
    /// identification again, so a new match can end the wait. Returns how
    /// many albums.
    pub fn release_not_found(&self, release_mbid: &str) -> Result<usize, StoreError> {
        let release = release_mbid.trim().to_ascii_lowercase();
        self.db
            .write_blocking(Lane::Background, "identify.release_not_found", |tx| {
                changing(tx, |tx| {
                    let now = self.clock.now_ms();
                    let albums = artist_links::release_settled(
                        tx,
                        &release,
                        artist_links::RELEASE_NOT_FOUND,
                        now,
                    )?;
                    for album in &albums {
                        offer_album(tx, album, now)?;
                    }
                    Ok(albums.len())
                })
            })
            .map(|written| self.landed(written))
    }

    /// Record that MusicBrainz refused release `release_mbid`'s document in
    /// a way asking again will not change, so the albums waiting for it
    /// stop asking for it. Returns how many albums.
    pub fn release_refused(&self, release_mbid: &str) -> Result<usize, StoreError> {
        let release = release_mbid.trim().to_ascii_lowercase();
        self.db
            .write_blocking(Lane::Background, "identify.release_refused", |tx| {
                changing(tx, |tx| {
                    Ok(artist_links::release_settled(
                        tx,
                        &release,
                        artist_links::RELEASE_DOCUMENT_REFUSED,
                        self.clock.now_ms(),
                    )?
                    .len())
                })
            })
            .map(|written| self.landed(written))
    }

    /// Up to `limit` artist ids waiting for MusicBrainz's answer, newest
    /// first.
    pub fn pending_artist_ids(&self, limit: usize) -> Result<Vec<String>, StoreError> {
        self.db
            .read_blocking("identify.pending_artist_ids", |conn| {
                Ok(merged_ids::pending(conn, limit)?)
            })
    }

    /// Write MusicBrainz's answer about artist id `mbid` in one
    /// transaction, then merge the records it proves to be one artist.
    pub fn answer_artist_id(&self, mbid: &str, answer: &ArtistAnswer) -> Result<(), StoreError> {
        self.db
            .write_blocking(Lane::Background, "identify.answer_artist_id", |tx| {
                changing(tx, |tx| {
                    let now = self.clock.now_ms();
                    let ids = merged_ids::answer(tx, mbid, answer, now)?;
                    if !ids.is_empty() {
                        converge_ids(tx, &ids, now as f64 / 1000.0)?;
                    }
                    Ok(())
                })
            })
            .map(|written| self.landed(written))
    }

    /// Artist record `artist`'s MusicBrainz link and revision; `None` when
    /// there is no such record.
    pub fn artist_link(&self, artist: &str) -> Result<Option<ArtistLink>, StoreError> {
        self.db.read_blocking("identify.artist_link", |conn| {
            Ok(artist_links::artist_link(conn, artist)?)
        })
    }

    /// A person links artist record `artist` to `mbid`
    /// ([`artist_links::set_by_person`]), in one transaction.
    pub fn set_artist_link(
        &self,
        artist: &str,
        mbid: &str,
        expected_revision: i64,
        user_id: &str,
    ) -> Result<ArtistLink, ArtistLinkError> {
        self.db
            .write_blocking(Lane::Foreground, "identify.set_artist_link", |tx| {
                artist_links::set_by_person(
                    tx,
                    artist,
                    mbid,
                    expected_revision,
                    user_id,
                    self.clock.now_ms(),
                )
            })
    }

    /// A person clears artist record `artist`'s link and the record is
    /// settled again ([`artist_links::clear_by_person`]), in one
    /// transaction.
    pub fn clear_artist_link(
        &self,
        artist: &str,
        expected_revision: i64,
        user_id: &str,
    ) -> Result<ArtistLink, ArtistLinkError> {
        self.db
            .write_blocking(Lane::Foreground, "identify.clear_artist_link", |tx| {
                artist_links::clear_by_person(
                    tx,
                    artist,
                    expected_revision,
                    user_id,
                    self.clock.now_ms(),
                )
            })
    }

    fn swept_guard(&self) -> MutexGuard<'_, Option<Swept>> {
        self.swept
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Record that the sweep failed on `key` with `error`; true when it did
    /// not fail on it last time, or failed another way.
    fn newly_failing(&self, key: Failing, error: &StoreError) -> bool {
        let text = error.to_string();
        let now = self.clock.now_ms();
        let mut failing = self.failing_guard(now);
        match failing.get_mut(&key) {
            Some(failure) => {
                let repeat = failure.text == text;
                failure.text = text;
                failure.at_ms = now;
                failure.wait_ms = (failure.wait_ms * 2).min(FAILURE_WAIT_CAP_MS);
                !repeat
            }
            None => {
                failing.insert(
                    key,
                    Failure {
                        text,
                        at_ms: now,
                        wait_ms: FAILURE_WAIT_MS,
                    },
                );
                true
            }
        }
    }

    /// The albums that failed and wait before their next try.
    fn albums_waiting(&self) -> HashSet<String> {
        let now = self.clock.now_ms();
        self.failing_guard(now)
            .iter()
            .filter_map(|(key, failure)| match key {
                Failing::Album(album) if failure.at_ms + failure.wait_ms > now => {
                    Some(album.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// The failures, once those not seen for [`FAILURE_FORGET_MS`] are
    /// forgotten.
    fn failing_guard(&self, now_ms: i64) -> MutexGuard<'_, HashMap<Failing, Failure>> {
        let mut failing = self
            .failing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        failing.retain(|_, failure| now_ms - failure.at_ms < FAILURE_FORGET_MS);
        failing
    }

    /// Forget a failure the sweep has now got past.
    fn recovered(&self, key: &Failing) {
        self.failing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(key);
    }

    fn cursor_guard(&self) -> MutexGuard<'_, String> {
        self.link_cursor
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Work off what continued tracks still hold, in turns of
    /// [`DRAIN_BOUND`] aliases each in its own transaction: writes move
    /// only a bounded number themselves, and a v2 import can leave many.
    /// While some are left every sweep goes on; once none are, it looks
    /// again after [`SWEEP_FLOOR`].
    fn drain_continuations(&self) -> Result<(), StoreError> {
        let due = self
            .drained_guard()
            .is_none_or(|last| last.more || last.at.elapsed() >= SWEEP_FLOOR);
        if !due {
            return Ok(());
        }
        let mut more = true;
        let mut outcome = Ok(());
        for _ in 0..DRAIN_TURNS {
            let turn = self
                .db
                .write_blocking(Lane::Background, "identify.drain_continuations", |tx| {
                    changing(tx, |tx| {
                        Ok(drain_continuations(
                            tx,
                            DRAIN_BOUND,
                            self.clock.now_secs(),
                            self.track_retargeter.as_ref(),
                        )?)
                    })
                })
                .map(|written| self.landed(written));
            match turn {
                Ok(left) => more = left,
                Err(error) => {
                    outcome = Err(error);
                    break;
                }
            }
            if !more {
                break;
            }
        }
        *self.drained_guard() = Some(Drained {
            more,
            at: Instant::now(),
        });
        outcome
    }

    fn drained_guard(&self) -> MutexGuard<'_, Option<Drained>> {
        self.drained
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
