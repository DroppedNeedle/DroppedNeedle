//! Release document storage, reference retargeting, identify job queue, and review queue.

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::Lane;
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use sha2::{Digest as _, Sha256};

use super::{Landing, PROVIDER, SqliteIdentifyStore, changing, land_tx};
use crate::corrections::continuation::TrackRetargeter;
use crate::identify::artist_links;
use crate::identify::models::{CandidateEvidence, IdentifyJob, JobState, ReviewItem, ReviewState};
use crate::identify::queue::{
    Answering, INSERT_JOB, MAX_BACKOFF_SECONDS, MAX_DEFERRAL_ATTEMPTS, bump_identification_stream,
    idempotency_key, outage_cutoffs,
};
use crate::identify::sql::{
    DocumentCopy, JobRow, OUTAGE_PROBE, OutageProbe, REQUEUE_PROBE, REQUEUE_WAITED_OUT, ReviewRow,
    StoredDocument,
};
use crate::identify::stores::{Approval, RELEASE_FRESH_SECS, StoreError};
use crate::identity;
use crate::identity::reads::{RELEASE_KIND, release_input_hash, stored_release};
use crate::matching::Release;

fn map_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<IdentifyJob> {
    let row = JobRow::read(row)?;
    Ok(IdentifyJob {
        id: row.id,
        local_album_id: row.local_album_id,
        kind: row.kind,
        priority: row.priority as u32,
        state: row.state,
        attempts: row.attempts as u32,
        not_before_ms: row.not_before_at.0.max(0) as u64,
        input_revision: row.input_revision,
        requested_by_user_id: row.requested_by_user_id,
        failure_code: row.failure_code,
        lease_expires_ms: row.lease_expires_at.map(|at| at.0.max(0) as u64),
    })
}

/// Release documents identification fetched or sealed against. Recall
/// reuses fresh ones instead of asking MusicBrainz again, and the
/// publisher tags files from the one an album's identity names.
impl SqliteIdentifyStore {
    /// The stored document for one release, if it was saved no more than
    /// `max_age_secs` ago (`None` accepts any age).
    pub fn release(
        &self,
        release_mbid: &str,
        max_age_secs: Option<u64>,
    ) -> Result<Option<Release>, StoreError> {
        let oldest = max_age_secs.map_or(0.0, |age| self.clock.now_secs() - age as f64);
        self.db.read_blocking("identify.release", |conn| {
            Ok(stored_release(conn, release_mbid, oldest)?)
        })
    }

    /// Keep a release document, on the caller's lane.
    pub fn save_release(&self, release: &Release, lane: Lane) -> Result<(), StoreError> {
        let canonical = release.id.trim().to_ascii_lowercase();
        self.db
            .write_blocking(lane, "identify.save_release", |tx| {
                changing(tx, |tx| {
                    let stored = stored_release(tx, &canonical, 0.0)?;
                    store_release(tx, release, stored, self.clock.now_secs())
                })
            })
            .map(|written| self.landed(written))
    }
}

/// Write `release`'s document under its own id and every merged id that
/// redirects to it. Expired documents nothing names are pruned in chunks by
/// `retention::prune_operational_history` rather than on each save. `stored`
/// is the document on file for its id, whose merged ids are kept: a
/// refetch by the canonical id carries no redirect, so it would forget
/// the merged ids an earlier lookup learned.
fn store_release(
    tx: &Transaction<'_>,
    release: &Release,
    stored: Option<Release>,
    now: f64,
) -> Result<(), StoreError> {
    let canonical = release.id.trim().to_ascii_lowercase();
    let mut release = release.clone();
    if let Some(stored) = stored {
        for old in stored.old_ids {
            if !release
                .old_ids
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&old))
            {
                release.old_ids.push(old);
            }
        }
    }
    let payload = serde_json::to_string(&release).map_err(|error| {
        StoreError::Failed(format!(
            "release document {} did not encode: {error}",
            release.id
        ))
    })?;
    let payload_sha = hex_sha256(payload.as_bytes());
    // The release's own id plus every merged id that redirects to it:
    // each gets a row with the same payload, so a lookup by any of them
    // stays a plain indexed match on entity_id.
    let mut entities = vec![canonical];
    for old in &release.old_ids {
        let old = old.trim().to_ascii_lowercase();
        if !old.is_empty() && !entities.contains(&old) {
            entities.push(old);
        }
    }
    for entity in &entities {
        // Rows are immutable, so a refetch replaces the old row.
        tx.execute(
            crate::identify::sql::DROP_RELEASE_DOCUMENT.text(),
            params![PROVIDER, RELEASE_KIND, entity],
        )?;
        tx.execute(
            crate::identify::sql::WRITE_RELEASE_DOCUMENT.text(),
            params![
                hex_sha256(format!("{entity}\0{payload_sha}").as_bytes()),
                PROVIDER,
                RELEASE_KIND,
                entity,
                release_input_hash(),
                payload,
                payload_sha,
                crate::clock::ms(now),
                crate::clock::ms(now + RELEASE_FRESH_SECS as f64),
            ],
        )?;
        // An album matched to it may have been waiting for it.
        artist_links::mark_release_stale(tx, entity)?;
    }
    Ok(())
}

impl SqliteIdentifyStore {
    /// Graft fetched parts (credits, artist names) onto the stored
    /// document for a release, in one transaction ([`rewrite_document`]).
    /// Returns the grafted document, or `None` when none is stored.
    pub fn graft_extras(
        &self,
        release_mbid: &str,
        fetched: &crate::matching::model::ReleaseExtras,
    ) -> Result<Option<Release>, StoreError> {
        self.db
            .write_blocking(Lane::Background, "identify.graft_extras", |tx| {
                changing(tx, |tx| {
                    Ok(rewrite_document(tx, release_mbid, |release| {
                        release.graft_extras(fetched)
                    })?)
                })
            })
            .map(|written| self.landed(written))
    }

    /// Add the merged ids `fetched` answers to that the stored document of
    /// its release lacks, so a lookup by a merged id finds it. The stored
    /// document is otherwise kept as it is ([`rewrite_document`]). `false`
    /// when none is stored.
    pub fn keep_old_ids(&self, fetched: &Release, lane: Lane) -> Result<bool, StoreError> {
        self.db
            .write_blocking(lane, "identify.keep_old_ids", |tx| {
                changing(tx, |tx| {
                    Ok(rewrite_document(tx, &fetched.id, |stored| {
                        for old in &fetched.old_ids {
                            let old = old.trim().to_ascii_lowercase();
                            if !old.is_empty() && !stored.answers_to(&old) {
                                stored.old_ids.push(old);
                            }
                        }
                    })?
                    .is_some())
                })
            })
            .map(|written| self.landed(written))
    }
}

/// Change the stored document for release `release_mbid` with `edit` and
/// write it back under every id that shared its payload and every id it
/// answers to (merged ids too), keeping when it was fetched and when it
/// expires. `None` when no document is stored or it does not code.
fn rewrite_document(
    tx: &rusqlite::Transaction<'_>,
    release_mbid: &str,
    edit: impl FnOnce(&mut Release),
) -> rusqlite::Result<Option<Release>> {
    let entity = release_mbid.trim().to_ascii_lowercase();
    let current = tx
        .query_row(
            crate::identify::sql::STORED_DOCUMENT.text(),
            params![PROVIDER, RELEASE_KIND, entity, release_input_hash()],
            StoredDocument::read,
        )
        .optional()?;
    let Some(current) = current else {
        return Ok(None);
    };
    let old_sha = current.payload_sha256;
    let mut release: Release = match serde_json::from_str(&current.canonical_payload_json) {
        Ok(release) => release,
        Err(error) => {
            tracing::warn!(%error, release_mbid, "stored release document did not decode");
            return Ok(None);
        }
    };
    edit(&mut release);
    let payload = match serde_json::to_string(&release) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::error!(%error, release_mbid, "release document did not encode");
            return Ok(None);
        }
    };
    let payload_sha = hex_sha256(payload.as_bytes());
    let mut rows: Vec<DocumentCopy> = {
        let mut statement =
            tx.prepare_cached(crate::identify::sql::DOCUMENTS_WITH_PAYLOAD.text())?;
        statement
            .query_map(params![PROVIDER, RELEASE_KIND, old_sha], DocumentCopy::read)?
            .collect::<rusqlite::Result<_>>()?
    };
    let answers: Vec<String> = std::iter::once(&release.id)
        .chain(&release.old_ids)
        .map(|id| id.trim().to_ascii_lowercase())
        .filter(|id| !id.is_empty())
        .collect();
    for id in answers {
        if !rows.iter().any(|known| known.entity_id == id) {
            rows.push(DocumentCopy {
                entity_id: id,
                input_hash: release_input_hash(),
                fetched_at: current.fetched_at,
                expires_at: current.expires_at,
            });
        }
    }
    // Rows are immutable, so each is replaced, along with any other
    // document an id it now answers to had.
    tx.execute(
        crate::identify::sql::DROP_DOCUMENTS_WITH_PAYLOAD.text(),
        params![PROVIDER, RELEASE_KIND, old_sha],
    )?;
    for row in rows {
        let entity = row.entity_id;
        tx.execute(
            crate::identify::sql::DROP_RELEASE_DOCUMENT.text(),
            params![PROVIDER, RELEASE_KIND, entity],
        )?;
        tx.execute(
            crate::identify::sql::WRITE_RELEASE_DOCUMENT.text(),
            params![
                hex_sha256(format!("{entity}\0{payload_sha}").as_bytes()),
                PROVIDER,
                RELEASE_KIND,
                entity,
                row.input_hash,
                payload,
                payload_sha,
                row.fetched_at,
                row.expires_at,
            ],
        )?;
        // An album matched to it may have been waiting for it, or its
        // proofs may read what changed.
        artist_links::mark_release_stale(tx, &entity)?;
    }
    Ok(Some(release))
}

/// Point what people made of a merged album, artist or track (favorites,
/// ratings, play history) at the record it merged into.
/// A person who already favorited or rated the survivor keeps one row.
/// Answers how many favorites, ratings and plays left the merged record.
pub(crate) fn retarget_references(
    tx: &Connection,
    item_kind: &str,
    retired_id: &str,
    surviving_id: &str,
) -> rusqlite::Result<u64> {
    let plays = match item_kind {
        "album" => crate::identify::sql::RETARGET_ALBUM_PLAYS,
        "artist" => crate::identify::sql::RETARGET_ARTIST_PLAYS,
        _ => crate::identify::sql::RETARGET_TRACK_PLAYS,
    };
    let (favorites, ratings) = retarget_marks(tx, item_kind, retired_id, surviving_id)?;
    let plays = tx
        .prepare_cached(plays.text())?
        .execute(params![surviving_id, retired_id])? as u64;
    Ok(favorites + ratings + plays)
}

/// Move people's favorites, with their kept names, and ratings of one item
/// onto another, and for an album the libraries holding it. Returns how
/// many favorites and ratings left the old item.
pub(crate) fn retarget_marks(
    tx: &Connection,
    item_kind: &str,
    retired_id: &str,
    surviving_id: &str,
) -> rusqlite::Result<(u64, u64)> {
    if item_kind == "album" {
        crate::holdings::follow_album(tx, retired_id, surviving_id)?;
    }
    // Copy, then delete: favorite names reference the favorite's key
    // without ON UPDATE, so the key cannot change in place. Deleting the
    // old favorite cascades to its name.
    tx.prepare_cached(crate::identify::sql::COPY_FAVORITES_TO_ITEM.text())?
        .execute(params![surviving_id, item_kind, retired_id])?;
    tx.prepare_cached(crate::identify::sql::COPY_FAVORITE_NAMES_TO_ITEM.text())?
        .execute(params![surviving_id, item_kind, retired_id])?;
    let favorites = tx
        .prepare_cached(crate::identify::sql::DROP_ITEM_FAVORITES.text())?
        .execute(params![item_kind, retired_id])?;
    // A person who rated both keeps the survivor's rating.
    tx.prepare_cached(crate::identify::sql::COPY_RATINGS_TO_ITEM.text())?
        .execute(params![surviving_id, item_kind, retired_id])?;
    let ratings = tx
        .prepare_cached(crate::identify::sql::DROP_ITEM_RATINGS.text())?
        .execute(params![item_kind, retired_id])?;
    Ok((favorites as u64, ratings as u64))
}

pub(super) fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The aliases of one alias kind that name a surviving id.
/// Durable identification queue.
impl SqliteIdentifyStore {
    /// Store a job, on the caller's lane. When a live job already holds
    /// the same album and input revision, that job comes back instead.
    pub fn enqueue(&self, job: IdentifyJob, lane: Lane) -> Result<IdentifyJob, StoreError> {
        let key = idempotency_key(&job.local_album_id, &job.input_revision);
        self.db
            .write_blocking(lane, "identify.enqueue", |tx| {
                changing(tx, |tx| {
                    let now = self.clock.now_ms();
                    let inserted = tx.execute(
                        INSERT_JOB.text(),
                        params![
                            job.id,
                            job.local_album_id,
                            job.kind,
                            job.priority as i64,
                            job.state,
                            job.attempts as i64,
                            job.not_before_ms as i64,
                            job.input_revision,
                            key,
                            job.requested_by_user_id,
                            job.failure_code,
                            now,
                        ],
                    )?;
                    if inserted == 1 {
                        bump_identification_stream(tx)?;
                        return Ok(job.clone());
                    }
                    Ok(tx.query_row(crate::identify::sql::ENQUEUE.text(), params![key], map_job)?)
                })
            })
            .map(|written| self.landed(written))
    }

    /// The next due job, leased to the caller. `None` when nothing is due.
    pub fn claim(&self, now_ms: u64, lease_ms: u64) -> Result<Option<IdentifyJob>, StoreError> {
        self.db
            .write_blocking(Lane::Background, "identify.claim", |tx| {
                changing(tx, |tx| {
                    let now = now_ms as i64;
                    let job = tx
                        .query_row(
                            crate::identify::sql::NEXT_CLAIMABLE_JOB.text(),
                            params![now],
                            map_job,
                        )
                        .optional()?;
                    let Some(mut job) = job else {
                        return Ok(None);
                    };
                    tx.execute(
                        crate::identify::sql::CLAIM.text(),
                        params![now + lease_ms as i64, now, job.id],
                    )?;
                    bump_identification_stream(tx)?;
                    job.state = JobState::Running;
                    job.lease_expires_ms = Some((now + lease_ms as i64).max(0) as u64);
                    Ok(Some(job))
                })
            })
            .map(|written| self.landed(written))
    }

    /// Land a claimed job (its result, a deferral, or a put-back) under
    /// the lease it was claimed with. `false` when another worker took the
    /// job over after its lease lapsed: nothing is written.
    pub fn land(&self, job: &IdentifyJob) -> Result<bool, StoreError> {
        let landed = self
            .db
            .write_blocking(Lane::Background, "identify.land", |tx| {
                land_tx(tx, &*self.clock, job).map(|()| ((), true))
            });
        match landed {
            Ok(written) => {
                self.landed(written);
                Ok(true)
            }
            Err(Landing::LeaseLost) => Ok(false),
            Err(Landing::Store(error)) => Err(error),
        }
    }

    pub fn job(&self, job_id: &str) -> Result<Option<IdentifyJob>, StoreError> {
        self.db.read_blocking("identify.job", |conn| {
            Ok(conn
                .query_row(crate::identify::sql::JOB.text(), params![job_id], map_job)
                .optional()?)
        })
    }

    /// Queue one job that ran out of deferrals on an outage again, to see
    /// whether the outside services answer: the one waiting longest, and
    /// only while no job on an outage code is live and none landed in the
    /// ladder's last step. Its id and the code it waited out, or `None`
    /// when no probe is due.
    pub fn probe_after_outage(&self, now_ms: u64) -> Result<Option<(String, String)>, StoreError> {
        let [(c1, t1), (c2, t2), (c3, t3)] = outage_cutoffs(
            now_ms,
            Answering {
                musicbrainz: true,
                acoustid: true,
            },
        );
        let quiet_since = now_ms as i64 - (MAX_BACKOFF_SECONDS * 1000) as i64;
        let pick = |conn: &Connection| {
            conn.query_row(
                OUTAGE_PROBE.text(),
                params![c1, t1, c2, t2, c3, t3, quiet_since],
                OutageProbe::read,
            )
            .optional()
        };
        // The idle loop asks every few seconds and nearly always finds
        // nothing, so it asks a reader first.
        if self
            .db
            .read_blocking("identify.outage_probe", |conn| {
                Ok::<_, StoreError>(pick(conn)?)
            })?
            .is_none()
        {
            return Ok(None);
        }
        self.db
            .write_blocking(Lane::Background, "identify.outage_probe", |tx| {
                changing(tx, |tx| {
                    let Some(probe) = pick(tx)? else {
                        return Ok(None);
                    };
                    tx.execute(
                        REQUEUE_PROBE.text(),
                        params![probe.id, MAX_DEFERRAL_ATTEMPTS - 1, now_ms as i64],
                    )?;
                    bump_identification_stream(tx)?;
                    Ok(Some((probe.id, probe.failure_code)))
                })
            })
            .map(|written| self.landed(written))
    }

    /// Queue again, for one attempt each, the jobs that ran out of
    /// deferrals on an outage of a service `answering` covers and are due.
    /// How many were queued.
    pub fn requeue_after_outage(
        &self,
        now_ms: u64,
        answering: Answering,
    ) -> Result<usize, StoreError> {
        let [(c1, t1), (c2, t2), (c3, t3)] = outage_cutoffs(now_ms, answering);
        self.db
            .write_blocking(Lane::Background, "identify.requeue_after_outage", |tx| {
                changing(tx, |tx| {
                    let queued = tx.execute(
                        REQUEUE_WAITED_OUT.text(),
                        params![
                            c1,
                            t1,
                            c2,
                            t2,
                            c3,
                            t3,
                            MAX_DEFERRAL_ATTEMPTS - 1,
                            now_ms as i64
                        ],
                    )?;
                    if queued > 0 {
                        bump_identification_stream(tx)?;
                    }
                    Ok(queued)
                })
            })
            .map(|written| self.landed(written))
    }

    pub fn jobs_for_album(&self, local_album_id: &str) -> Result<Vec<IdentifyJob>, StoreError> {
        self.db.read_blocking("identify.jobs_for_album", |conn| {
            let mut stmt = conn.prepare_cached(crate::identify::sql::JOBS_FOR_ALBUM.text())?;
            let rows = stmt.query_map(params![local_album_id], map_job)?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Boot recovery: jobs a previous process left running go back to
    /// the queue. Returns how many.
    pub fn recover(&self) -> Result<usize, StoreError> {
        self.db
            .write_blocking(Lane::Background, "identify.recover", |tx| {
                changing(tx, |tx| {
                    let requeued = tx.execute(
                        crate::identify::sql::RECOVER.text(),
                        params![self.clock.now_ms()],
                    )?;
                    if requeued > 0 {
                        bump_identification_stream(tx)?;
                    }
                    Ok(requeued)
                })
            })
            .map(|written| self.landed(written))
    }
}

/// Curator review queue.
impl SqliteIdentifyStore {
    pub fn file(&self, review: ReviewItem) -> Result<(), StoreError> {
        let candidates = serde_json::to_string(&review.candidates).map_err(|error| {
            StoreError::Failed(format!(
                "review {} candidates did not encode: {error}",
                review.id
            ))
        })?;
        self.db
            .write_blocking(Lane::Background, "identify.file_review", |tx| {
                changing(tx, |tx| {
                    let now = self.clock.now_ms();
                    tx.execute(
                        crate::identify::sql::FILE_REVIEW.text(),
                        params![
                            review.id,
                            review.local_album_id,
                            review.reason_code,
                            candidates,
                            review.state,
                            review.resolved_by_user_id,
                            review.selected_candidate_key,
                            now,
                        ],
                    )?;
                    Ok(bump_identification_stream(tx)?)
                })
            })
            .map(|written| self.landed(written))
    }

    /// One review. A review whose stored candidates no longer decode is
    /// logged and read as gone ([`map_review`]).
    pub fn get(&self, review_id: &str) -> Result<Option<ReviewItem>, StoreError> {
        self.db.read_blocking("identify.review", |conn| {
            Ok(conn
                .query_row(
                    crate::identify::sql::GET.text(),
                    params![review_id],
                    map_review,
                )
                .optional()?
                .flatten())
        })
    }

    /// Settle a pending review as approved and make its candidate the
    /// album's match ([`identity::approve`]), all or nothing. `Ok(false)`
    /// when the review is no longer pending, or no longer at the expected
    /// revision; nothing is written then.
    pub fn approve(&self, approval: &Approval) -> Result<bool, StoreError> {
        let approved = self
            .db
            .write_blocking(APPROVE_LANE, "identify.approve_review", |tx| {
                changing(tx, |tx| {
                    approve_tx(tx, &*self.clock, approval, self.track_retargeter.as_ref())
                })
            })
            .map(|written| self.landed(written))?;
        if approved {
            self.link_after_command(&approval.album.local_album_id);
        }
        Ok(approved)
    }
}

/// The lane a review approval writes on: a request's.
const APPROVE_LANE: Lane = Lane::Foreground;

/// [`SqliteIdentifyStore::approve`] on its transaction.
fn approve_tx(
    tx: &Transaction<'_>,
    clock: &dyn Clock,
    approval: &Approval,
    retargeter: &dyn TrackRetargeter,
) -> Result<bool, StoreError> {
    let album = &approval.album.local_album_id;
    let Some(group) = approval.album.release_group_mbid.as_deref() else {
        return Err(StoreError::Failed(format!(
            "approve review {}: a candidate without a release group",
            approval.review_id
        )));
    };
    // Only this review settles, only while it is still pending, and only
    // at the revision the person decided on.
    let settled = tx.execute(
        crate::identify::sql::APPROVE_TX.text(),
        params![
            approval.by_user_id,
            approval.candidate_key,
            clock.now_ms(),
            approval.review_id,
            approval.expected_revision
        ],
    )?;
    if settled != 1 {
        return Ok(false);
    }
    identity::approve(
        tx,
        album,
        &identity::Approved {
            release_group_mbid: group,
            release_mbid: approval.album.release_mbid.as_deref(),
            by_user_id: &approval.by_user_id,
            now: clock.now_secs(),
        },
        retargeter,
    )?;
    // A person settled the album's edition: its "Looks wrong" marks go.
    crate::edition::looks_wrong::clear(tx, album)?;
    bump_identification_stream(tx)?;
    Ok(true)
}

/// One review row. Candidates that no longer decode drop the review with
/// a log line instead of failing the whole listing.
pub(crate) fn map_review(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<ReviewItem>> {
    let row = ReviewRow::read(row)?;
    Ok(review_item(
        row.id,
        row.local_album_id,
        row.reason_code,
        &row.candidates_json,
        row.state,
        row.resolved_by_user_id,
        row.selected_candidate_key,
    ))
}

/// A review from its columns, or `None` with a log line when its candidates
/// no longer decode.
pub(crate) fn review_item(
    id: String,
    local_album_id: String,
    reason_code: String,
    candidates_json: &str,
    state: ReviewState,
    resolved_by_user_id: Option<String>,
    selected_candidate_key: Option<String>,
) -> Option<ReviewItem> {
    let candidates: Vec<CandidateEvidence> = match serde_json::from_str(candidates_json) {
        Ok(candidates) => candidates,
        Err(error) => {
            tracing::error!(%error, review = id, "stored review candidates did not decode");
            return None;
        }
    };
    Some(ReviewItem {
        id,
        local_album_id,
        reason_code,
        candidates,
        state,
        resolved_by_user_id,
        selected_candidate_key,
    })
}
