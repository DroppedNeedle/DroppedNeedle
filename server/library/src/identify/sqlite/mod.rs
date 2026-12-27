//! Durable identify state over the application database.
//!
//! One store implements every identify port. Accepted identities live in
//! the external-identity tables with their `decision_source`, so manual
//! and legacy decisions outlive rescans, moves, and restarts. The queue
//! and reviews use the 0011 tables; pins and aliases use their 0001
//! tables. Album facts come straight from the catalog the scan writes, so
//! a restart never strands an album without facts. Release documents go
//! in `library_management_metadata_snapshots` (immutable rows, one per
//! distinct payload); expired ones no identity or pending review names are
//! pruned in chunks by `retention::prune_operational_history`.
//!
//! Every call is one short synchronous read or write on the shared
//! database, run on the calling (blocking) thread. Every call answers a
//! `Result`: a read that fails is an error, never an absent row.

mod facts;
mod queue;

pub(crate) use facts::album_facts_on;
pub(crate) use queue::{retarget_marks, retarget_references, review_item};

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::models::{
    AlbumIdentity, AutomaticSeal, IdentifyJob, IdentifyKind, MatchFlag, TrackIdentity,
};
pub(crate) use super::queue::bump_identification_stream;
pub use super::queue::{album_input_revision, offer_album};
use super::queue::{idempotency_key, queue_retry};
#[cfg(test)]
use super::stores::RELEASE_FRESH_SECS;
use super::stores::{AttemptLanding, StoreError, land_job};
use crate::corrections::continuation::{
    NoopTrackRetargeter, Scope, TrackRetargeter, continue_tracks,
};
use crate::identify::sql::{LAND_JOB, MatchFlagRow};
pub(crate) use crate::identity::follow::{
    chosen_matches_differ, match_chosen, merge_moves_match, release_chosen, settle_followed_match,
    settle_merged_match,
};
pub use crate::identity::reads::{album_identity_row, track_identity_rows};
pub(crate) use crate::identity::reads::{read_album_identity, read_track_identity, stored_release};
use crate::identity::{self, AutomaticOutcome, DeclinePolicy, Inputs};
#[cfg(test)]
use crate::matching::Release;

const PROVIDER: &str = "musicbrainz";

/// SQLite identify store.
pub struct SqliteIdentifyStore {
    db: Db,
    /// Wall time for job, review and identity stamps.
    clock: Arc<dyn Clock>,
    /// Live cross-area port keeping playback events aligned on continuation.
    track_retargeter: Arc<dyn TrackRetargeter>,
    /// Where the sweep of the app's artist links goes on from.
    link_cursor: Mutex<String>,
    /// When an album sweep last found nothing to do, and this store's
    /// write count then.
    swept: Mutex<Option<Swept>>,
    /// When the sweep last worked off continued tracks, and whether some
    /// were left.
    drained: Mutex<Option<Drained>>,
    /// Writes through this store that changed a row. A match changed
    /// through this store wakes the album sweep at once.
    writes: AtomicU64,
    /// The sweep's albums and links that failed last time, so a repeat of
    /// the same failure is not warned again and an album that keeps
    /// failing waits before its next try.
    failing: Mutex<HashMap<Failing, Failure>>,
}

/// An album or an artist's link the sweep failed to work out.
#[derive(PartialEq, Eq, Hash)]
enum Failing {
    Album(String),
    Link(String),
}

/// The last failure of one album or link.
struct Failure {
    /// The error's text.
    text: String,
    /// When it failed last, unix milliseconds.
    at_ms: i64,
    /// How long after that an album is not tried again.
    wait_ms: i64,
}

/// The last drain of continued tracks.
#[derive(Clone, Copy)]
struct Drained {
    more: bool,
    at: Instant,
}

/// An album sweep that found nothing stale.
#[derive(Clone, Copy)]
struct Swept {
    /// This store's write count when the sweep read the stale albums.
    writes: u64,
    at: Instant,
}

/// Run `op` on `tx` and say whether it changed a row, so the album
/// sweep's quiet check counts only writes that did.
fn changing<T>(
    tx: &Transaction<'_>,
    op: impl FnOnce(&Transaction<'_>) -> Result<T, StoreError>,
) -> Result<(T, bool), StoreError> {
    let before = tx.total_changes();
    let value = op(tx)?;
    Ok((value, tx.total_changes() != before))
}

impl SqliteIdentifyStore {
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self::retargeting(db, clock, Arc::new(NoopTrackRetargeter))
    }

    pub fn retargeting(
        db: Db,
        clock: Arc<dyn Clock>,
        track_retargeter: Arc<dyn TrackRetargeter>,
    ) -> Self {
        Self {
            db,
            clock,
            track_retargeter,
            link_cursor: Mutex::new(String::new()),
            swept: Mutex::new(None),
            drained: Mutex::new(None),
            writes: AtomicU64::new(0),
            failing: Mutex::new(HashMap::new()),
        }
    }

    /// The cross-area track retargeter wired into this store.
    pub(crate) fn track_retargeter(&self) -> &dyn TrackRetargeter {
        self.track_retargeter.as_ref()
    }

    /// The wall clock this store stamps its rows by.
    pub(crate) fn clock(&self) -> &dyn Clock {
        &*self.clock
    }

    /// A committed write's value; one that changed a row is counted.
    fn landed<T>(&self, (value, changed): (T, bool)) -> T {
        if changed {
            self.writes.fetch_add(1, Ordering::Relaxed);
        }
        value
    }

    /// Queue an identification for one album the catalog holds, reusing a
    /// live job on the same revision. `true` when a job was queued.
    pub fn offer(&self, local_album_id: &str) -> Result<bool, StoreError> {
        self.db
            .write_blocking(Lane::Background, "identify.offer", |tx| {
                changing(tx, |tx| {
                    Ok(offer_album(tx, local_album_id, self.clock.now_ms())?)
                })
            })
            .map(|written| self.landed(written))
    }

    /// Current input revision of one album.
    pub fn input_revision(&self, local_album_id: &str) -> Result<String, StoreError> {
        self.db.read_blocking("identify.input_revision", |conn| {
            Ok(album_input_revision(conn, local_album_id)?)
        })
    }
}

/// Durable identity rows plus the facts the matcher reads.
impl SqliteIdentifyStore {
    pub fn album_identity(
        &self,
        local_album_id: &str,
    ) -> Result<Option<AlbumIdentity>, StoreError> {
        self.db.read_blocking("identify.album_identity", |conn| {
            Ok(read_album_identity(conn, local_album_id)?)
        })
    }

    /// Save an album's match, never an automatic or embedded row over a
    /// person's.
    pub fn save_album_identity(&self, identity: AlbumIdentity) -> Result<(), StoreError> {
        self.db
            .write_blocking(Lane::Background, "identify.save_album_identity", |tx| {
                changing(tx, |tx| {
                    crate::identity::save_album(tx, &identity, self.clock.now_secs())?;
                    Ok(())
                })
            })
            .map(|written| self.landed(written))
    }

    pub fn track_identity(
        &self,
        local_track_id: &str,
    ) -> Result<Option<TrackIdentity>, StoreError> {
        self.db.read_blocking("identify.track_identity", |conn| {
            Ok(read_track_identity(conn, local_track_id)?)
        })
    }

    /// Track identities for `local_track_ids` in one read snapshot.
    pub(crate) fn track_identities(
        &self,
        local_track_ids: &[String],
    ) -> Result<Vec<Option<TrackIdentity>>, StoreError> {
        self.db.read_blocking("identify.track_identities", |conn| {
            let mut out = Vec::with_capacity(local_track_ids.len());
            for track_id in local_track_ids {
                out.push(read_track_identity(conn, track_id)?);
            }
            Ok(out)
        })
    }

    /// Save a track's match, guarded like the album's, and carry what
    /// people made of the album's tracks over to the new mapping.
    pub fn save_track_identity(&self, identity: TrackIdentity) -> Result<(), StoreError> {
        self.db
            .write_blocking(Lane::Background, "identify.save_track_identity", |tx| {
                changing(tx, |tx| {
                    if crate::identity::save_track(tx, &identity, self.clock.now_secs())? == 1 {
                        let album: String = tx.query_row(
                            crate::identify::sql::SAVE_TRACK_IDENTITY.text(),
                            params![identity.local_track_id],
                            |row| row.get(0),
                        )?;
                        continue_tracks(
                            tx,
                            Scope::Album(&album),
                            self.clock.now_secs(),
                            self.track_retargeter.as_ref(),
                        )?;
                    }
                    Ok(())
                })
            })
            .map(|written| self.landed(written))
    }

    /// Seal an automatic match on the album's files as they are now, as
    /// [`identity::seal_automatic`] does. `false` when a person's match
    /// holds the album (nothing is written).
    pub fn seal_automatic(&self, seal: &AutomaticSeal) -> Result<bool, StoreError> {
        self.db
            .write_blocking(Lane::Background, "identify.seal_automatic", |tx| {
                changing(tx, |tx| {
                    let revision = album_input_revision(tx, &seal.local_album_id)?;
                    let inputs = Inputs {
                        input_revision: &revision,
                        decline: DeclinePolicy::Respect,
                        now: self.clock.now_secs(),
                    };
                    Ok(matches!(
                        identity::seal_automatic(tx, seal, inputs, self.track_retargeter.as_ref())?,
                        AutomaticOutcome::Done { .. }
                    ))
                })
            })
            .map(|sealed| self.landed(sealed))
    }

    /// Seal identification's match for a claimed job and land the job, in
    /// one transaction. `input_revision` is the one the job's facts were
    /// read at: when the files moved since, nothing is sealed, the album is
    /// offered again and the job lands as `INPUT_MOVED`. `None` when the
    /// job's lease was lost: nothing is written.
    pub fn seal_and_land(
        &self,
        seal: &AutomaticSeal,
        input_revision: &str,
        job: &IdentifyJob,
    ) -> Result<Option<(AutomaticOutcome, IdentifyJob)>, StoreError> {
        self.land_with("identify.seal_automatic", job, |tx| {
            identity::seal_automatic(
                tx,
                seal,
                Inputs {
                    input_revision,
                    decline: decline_policy(job.kind),
                    now: self.clock.now_secs(),
                },
                self.track_retargeter.as_ref(),
            )
        })
    }

    /// Settle an album identification matched to nothing and land the job,
    /// in one transaction ([`identity::retract`]); as
    /// [`seal_and_land`](Self::seal_and_land) for moved files and a lost
    /// lease.
    pub fn retract_and_land(
        &self,
        local_album_id: &str,
        contradicted: bool,
        flag: &MatchFlag,
        input_revision: &str,
        job: &IdentifyJob,
    ) -> Result<Option<(AutomaticOutcome, IdentifyJob)>, StoreError> {
        self.land_with("identify.retract", job, |tx| {
            identity::retract(
                tx,
                local_album_id,
                contradicted,
                flag,
                Inputs {
                    input_revision,
                    decline: decline_policy(job.kind),
                    now: self.clock.now_secs(),
                },
            )
        })
    }

    /// Give the album's carried match of `group` the edition `release` and
    /// land the job, in one transaction ([`identity::fill_carried_edition`]);
    /// as [`seal_and_land`](Self::seal_and_land) for moved files and a lost
    /// lease.
    pub fn fill_carried_and_land(
        &self,
        local_album_id: &str,
        group: &str,
        release: &str,
        input_revision: &str,
        job: &IdentifyJob,
    ) -> Result<Option<(AutomaticOutcome, IdentifyJob)>, StoreError> {
        self.land_with("identify.fill_carried_edition", job, |tx| {
            identity::fill_carried_edition(
                tx,
                local_album_id,
                group,
                release,
                Inputs {
                    input_revision,
                    decline: decline_policy(job.kind),
                    now: self.clock.now_secs(),
                },
            )
        })
    }

    /// The lowered release group of the album's match carried over from
    /// v2 with no edition, while identification may still give it one;
    /// `None` otherwise.
    pub fn carried_edition_open(&self, local_album_id: &str) -> Result<Option<String>, StoreError> {
        self.db
            .read_blocking("identify.carried_edition_open", |conn| {
                Ok(conn
                    .query_row(
                        crate::identify::sql::CARRIED_EDITION_GROUP.text(),
                        params![local_album_id, PROVIDER],
                        |row| row.get(0),
                    )
                    .optional()?)
            })
    }

    /// Run `work` and land `job` after it on one transaction. Files that
    /// moved end the job as `INPUT_MOVED`: the job the move queued takes
    /// over, and the activity feed does not count it as a failure. A lost
    /// lease rolls `work` back too.
    fn land_with(
        &self,
        label: &'static str,
        job: &IdentifyJob,
        work: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<AutomaticOutcome>,
    ) -> Result<Option<(AutomaticOutcome, IdentifyJob)>, StoreError> {
        let landed = self.db.write_blocking(Lane::Background, label, |tx| {
            let before = tx.total_changes();
            let outcome = work(tx)?;
            let mut landed = job.clone();
            if outcome == AutomaticOutcome::InputMoved {
                let now_ms = self.clock.now_ms().max(0);
                // A person's attempt hands over to a job that is theirs too.
                if job.kind == IdentifyKind::Manual {
                    queue_retry(
                        tx,
                        &job.local_album_id,
                        job.requested_by_user_id.as_deref(),
                        now_ms,
                    )?;
                }
                land_job(
                    &mut landed,
                    AttemptLanding::Failed,
                    now_ms as u64,
                    Some("INPUT_MOVED"),
                );
            }
            land_tx(tx, &*self.clock, &landed)?;
            Ok(((outcome, landed), tx.total_changes() != before))
        });
        match landed {
            Ok(written) => Ok(Some(self.landed(written))),
            Err(Landing::LeaseLost) => Ok(None),
            Err(Landing::Store(error)) => Err(error),
        }
    }

    /// True when an administrator undid an automatic edition of
    /// `release_group` on the album, or on an album later folded or merged
    /// into it, and got the earlier edition back: the app does not move it
    /// to another edition of that group by itself again.
    pub fn edition_change_undone(
        &self,
        local_album_id: &str,
        release_group: &str,
    ) -> Result<bool, StoreError> {
        self.db
            .read_blocking("identify.edition_change_undone", |conn| {
                Ok(conn.query_row(
                    crate::identify::sql::EDITION_CHANGE_UNDONE.text(),
                    params![local_album_id, release_group],
                    |row| row.get(0),
                )?)
            })
    }

    /// Live accepted sibling copies in `groups` (excluding `local_album_id`)
    /// with each copy's held release tracks and recordings. Both queries
    /// share one read closure so the copy list and what each copy holds
    /// agree on a single snapshot.
    pub fn sibling_copies(
        &self,
        local_album_id: &str,
        groups: &[String],
    ) -> Result<Vec<crate::identity::SiblingCopy>, StoreError> {
        if groups.is_empty() {
            return Ok(Vec::new());
        }
        self.db.read_blocking("identify.sibling_copies", |conn| {
            Ok(crate::identity::sibling_copies_for_groups(
                conn,
                local_album_id,
                groups,
            )?)
        })
    }

    /// True when the album carries the flag a person's decline left: they
    /// took its match off, or an admin undid its automatic edition and
    /// nothing was put back. Identification leaves such an album alone
    /// until a person asks it to look again.
    pub fn declined(&self, local_album_id: &str) -> Result<bool, StoreError> {
        self.db.read_blocking("identify.declined", |conn| {
            Ok(album_declined(conn, local_album_id)?)
        })
    }

    /// The album's match flag, if identification is unsure of it.
    pub fn match_flag(&self, local_album_id: &str) -> Result<Option<MatchFlag>, StoreError> {
        self.db.read_blocking("identify.match_flag", |conn| {
            Ok(conn
                .query_row(
                    crate::identify::sql::MATCH_FLAG.text(),
                    params![local_album_id],
                    |row| {
                        let row = MatchFlagRow::read(row)?;
                        Ok(MatchFlag {
                            state: row.state,
                            reason_code: row.reason_code,
                            release_mbid: row.release_mbid,
                            candidates: serde_json::from_str(&row.candidates_json).map_err(
                                |error| {
                                    rusqlite::Error::FromSqlConversionFailure(
                                        3,
                                        rusqlite::types::Type::Text,
                                        Box::new(error),
                                    )
                                },
                            )?,
                        })
                    },
                )
                .optional()?)
        })
    }
}

fn album_declined(conn: &Connection, local_album_id: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(crate::identify::sql::ALBUM_DECLINED.text())?
        .query_row(params![local_album_id], |row| row.get(0))
}

fn decline_policy(kind: IdentifyKind) -> DeclinePolicy {
    if kind == IdentifyKind::Manual {
        DeclinePolicy::ManualRetry
    } else {
        DeclinePolicy::Respect
    }
}

/// Why a landing wrote nothing.
enum Landing {
    Store(StoreError),
    /// Another worker holds the job now.
    LeaseLost,
}

impl std::fmt::Display for Landing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Store(error) => error.fmt(f),
            Self::LeaseLost => write!(f, "identify job's lease was taken over"),
        }
    }
}

impl From<DbError> for Landing {
    fn from(error: DbError) -> Self {
        Self::Store(error.into())
    }
}

impl From<rusqlite::Error> for Landing {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

/// Land a claimed job on `tx`, under the lease it was claimed with.
fn land_tx(tx: &Transaction<'_>, clock: &dyn Clock, job: &IdentifyJob) -> Result<(), Landing> {
    let key = idempotency_key(&job.local_album_id, &job.input_revision);
    let landed = tx.prepare_cached(LAND_JOB.text())?.execute(params![
        job.state,
        job.attempts as i64,
        job.not_before_ms as i64,
        job.input_revision,
        key,
        job.failure_code,
        job.priority as i64,
        clock.now_ms(),
        job.id,
        job.lease_expires_ms.map(|at| at as i64),
    ])?;
    if landed != 1 {
        tracing::warn!(
            job_id = job.id,
            album_id = job.local_album_id,
            "identify job's lease was taken over; this attempt lands nothing"
        );
        return Err(Landing::LeaseLost);
    }
    bump_identification_stream(tx)?;
    Ok(())
}

#[cfg(test)]
mod tests;
