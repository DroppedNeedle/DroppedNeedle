//! The identify service: queue jobs in, identities or reviews out.
//!
//! One attempt recalls candidate releases (with tracklists) through the
//! provider seam, scores each with the matching engine, and applies the
//! verdict through the overwrite rules. Curator rows always win; ambiguous
//! and weak matches become reviews with their distances; contradicting
//! ids retract automatic identities.

mod ranking;

pub use ranking::{
    ALBUM_GONE, AUDIO_DISAGREES, CHOSEN_EDITION_KEPT, HELD_RELEASE_UNREADABLE, NAMED_GROUP_DIFFERS,
    PERSON_DECLINED, Ranking,
};
use ranking::{CLOSEST, Decision, ruled_out, sibling_groups};

use std::sync::{Arc, Mutex};
use std::time::Duration;

use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::jobs::schedule::SplitMix64;
use droppedneedle_providers::RequestPriority;
use tokio::time::Instant;

use super::artist_links::{ArtistLink, ArtistLinkError};
use super::evidence::{named_group, tags_name_another_group};
use super::models::{
    AlbumIdentity, AutomaticSeal, CandidateEvidence, DecisionSource, EvidenceClass,
    IdentificationOutcome, IdentifyJob, IdentifyKind, JobState, LocalAlbumFacts, MatchFlag,
    MatchFlagState, ReviewState, TrackIdentity,
};
use super::providers::{
    IdentifyProviders, RELEASE_UNREADABLE, RELEASES_UNREADABLE, RecallOutcome,
    TAGGED_RELEASE_UNREADABLE,
};
use super::queue::{PRIORITY_HISTORICAL_BACKLOG, PRIORITY_NEW_OR_CHANGED, PRIORITY_REVIEW_RETRY};
use super::rules::retracts_on_contradiction;
use super::sources::{EditionPage, EditionQuery, SourceError};
use super::sqlite::SqliteIdentifyStore;
use super::stores::{Approval, AttemptLanding, StoreError, keep_releases, land_job};
use crate::edition_prefs::LivePreferences;
use crate::identity::{AutomaticOutcome, CARRIED_EDITION_FOUND};

/// Every dependency the identify service needs, injected by constructor.
pub struct IdentifyDeps {
    pub store: Arc<SqliteIdentifyStore>,
    pub providers: Arc<dyn IdentifyProviders>,
    /// The saved edition preferences, read per attempt: they break ties
    /// between equally fitting editions.
    pub preferences: LivePreferences,
}

pub struct IdentifyService {
    deps: IdentifyDeps,
    /// When artist id lookups may run again after MusicBrainz could not
    /// answer. In memory only: a restart asks again at once.
    artist_hold: Mutex<LookupHold>,
    /// The same for release document lookups.
    document_hold: Mutex<LookupHold>,
}

/// The wait after a lookup MusicBrainz could not answer.
struct LookupHold {
    until: Option<Instant>,
    failures: u32,
    rng: SplitMix64,
    /// The id the last lookup that went unanswered asked about.
    stuck: Option<String>,
}

/// The first wait after a failed lookup with no `Retry-After`; it doubles
/// with each failure in a row, up to [`ARTIST_HOLD_CAP`].
const ARTIST_HOLD: Duration = Duration::from_secs(5 * 60);
const ARTIST_HOLD_CAP: Duration = Duration::from_secs(3600);

impl LookupHold {
    fn new() -> Self {
        Self {
            until: None,
            failures: 0,
            rng: SplitMix64::new(SplitMix64::seed_from_time()),
            stuck: None,
        }
    }

    fn held(&self) -> bool {
        self.until.is_some_and(|until| Instant::now() < until)
    }

    fn clear(&mut self) {
        self.until = None;
        self.failures = 0;
        self.stuck = None;
    }

    /// Hold lookups back after one went unanswered: for the `Retry-After`
    /// it gave, else 5 minutes doubling to an hour, with up to 20% more.
    fn hold(&mut self, retry_after_secs: Option<f64>) {
        let base = match retry_after_secs.filter(|secs| secs.is_finite() && *secs > 0.0) {
            Some(secs) => Duration::from_secs_f64(secs.min(ARTIST_HOLD_CAP.as_secs_f64())),
            None => ARTIST_HOLD
                .saturating_mul(1 << self.failures.min(4))
                .min(ARTIST_HOLD_CAP),
        };
        let jitter = self.rng.below_duration(base / 5);
        self.failures = self.failures.saturating_add(1);
        self.until = Some(Instant::now() + base + jitter);
    }
}

fn lock(hold: &Mutex<LookupHold>) -> std::sync::MutexGuard<'_, LookupHold> {
    hold.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What one pass of [`IdentifyService::fetch_waiting_documents`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DocumentPass {
    /// Documents fetched and kept.
    pub fetched: usize,
    /// Releases MusicBrainz does not have.
    pub not_found: usize,
    /// Releases whose document MusicBrainz refused for good.
    pub refused: usize,
}

impl IdentifyService {
    pub fn new(deps: IdentifyDeps) -> Self {
        Self {
            deps,
            artist_hold: Mutex::new(LookupHold::new()),
            document_hold: Mutex::new(LookupHold::new()),
        }
    }

    /// Enqueue one album, on the caller's lane. Fresh and changed work
    /// runs first, curator retries next, historical backlog last.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_album(
        &self,
        job_id: &str,
        local_album_id: &str,
        kind: IdentifyKind,
        input_revision: &str,
        requested_by_user_id: Option<&str>,
        now_ms: u64,
        lane: Lane,
    ) -> Result<IdentifyJob, StoreError> {
        let priority = match kind {
            IdentifyKind::Automatic => PRIORITY_NEW_OR_CHANGED,
            IdentifyKind::Manual => PRIORITY_REVIEW_RETRY,
            IdentifyKind::Historical => PRIORITY_HISTORICAL_BACKLOG,
        };
        let job = IdentifyJob {
            id: job_id.to_owned(),
            local_album_id: local_album_id.to_owned(),
            kind,
            priority,
            state: JobState::Queued,
            attempts: 0,
            not_before_ms: now_ms,
            input_revision: input_revision.to_owned(),
            requested_by_user_id: requested_by_user_id.map(str::to_owned),
            failure_code: None,
            lease_expires_ms: None,
        };
        self.deps.store.enqueue(job, lane)
    }

    /// Run the claimed job `job_id` to a landing, under the lease the job
    /// holds now ([`run_claimed`](Self::run_claimed)). `None` when the job
    /// is gone.
    pub async fn run_claimed_job(
        &self,
        job_id: &str,
        now_ms: u64,
    ) -> Result<Option<AttemptReport>, StoreError> {
        let Some(job) = self.deps.store.job(job_id)? else {
            return Ok(None);
        };
        self.run_claimed(job, now_ms).await
    }

    /// Run one claimed job to a terminal landing. Async only because the
    /// provider seam is async; every rule inside is sync and pure. Every
    /// landing names the lease `job` was claimed with, and what the attempt
    /// writes lands in the same transaction. `None` when the job went back
    /// to the queue, or another worker took it over after its lease
    /// lapsed (nothing of this attempt is written). A store error leaves
    /// the job where it was: the caller decides what happens to it.
    pub async fn run_claimed(
        &self,
        mut job: IdentifyJob,
        now_ms: u64,
    ) -> Result<Option<AttemptReport>, StoreError> {
        let Some(facts) = self.deps.store.album_facts(&job.local_album_id)? else {
            // The album left the catalog: nothing to identify.
            land_job(&mut job, AttemptLanding::Failed, now_ms, Some(ALBUM_GONE));
            return self.land(job, IdentificationOutcome::Failed, ALBUM_GONE);
        };
        let current = self.deps.store.album_identity(&facts.local_album_id)?;
        // A person's choice is final: automatic passes never look again.
        // The one exception is a match v2 carried over with a release
        // group and no edition, which may be given an edition of that
        // group, once, unless any file's tags name another group.
        let mut carried = None;
        if current
            .as_ref()
            .is_some_and(|row| row.decision_source.is_persons_choice())
        {
            let open = self
                .deps
                .store
                .carried_edition_open(&facts.local_album_id)?
                .filter(|group| !tags_name_another_group(&facts, group));
            let Some(group) = open else {
                land_job(&mut job, AttemptLanding::Done, now_ms, None);
                return self.land(job, IdentificationOutcome::Identified, CHOSEN_EDITION_KEPT);
            };
            carried = Some(group);
        }
        // An album whose match a person took off, or whose automatic
        // edition was undone with nothing put back, waits for a person:
        // only a job they asked for looks at it again.
        if carried.is_none()
            && job.kind != IdentifyKind::Manual
            && self.deps.store.declined(&facts.local_album_id)?
        {
            land_job(&mut job, AttemptLanding::Done, now_ms, None);
            return self.land(job, IdentificationOutcome::KeptTagged, PERSON_DECLINED);
        }
        // Preferences that do not read put the job back as it was, with no
        // attempt spent; the loop claims nothing until they read again.
        let Some(preferences) = self.preferences() else {
            job.state = JobState::Queued;
            self.deps.store.land(&job)?;
            return Ok(None);
        };
        let named = match &carried {
            Some(group) => Some(group.clone()),
            None => named_group(&facts, current.as_ref()),
        };
        let RecallOutcome {
            result: mut recall,
            scored,
        } = self
            .deps
            .providers
            .recall_candidates(&facts, named.as_deref(), RequestPriority::BackgroundSync)
            .await;
        // The edition the album already has is always weighed, so a recall
        // that missed it cannot flip it. A carried match has none.
        let held = self.held(
            &facts.local_album_id,
            current.as_ref().filter(|_| carried.is_none()),
            recall.provider_deferred,
        )?;
        if let Some(held) = held.release.as_deref()
            && !recall
                .releases
                .iter()
                .any(|release| release.answers_to(held))
        {
            let extra = self
                .deps
                .providers
                .recall_release(&facts, held, RequestPriority::BackgroundSync)
                .await;
            // Without the held edition `keep` cannot hold the album, so a
            // held release MusicBrainz cannot answer for defers the attempt
            // as a busy recall does. A stale stored copy is not used: the
            // move rules compare against what the held edition states now.
            // One it answers in a form asking again will not change ends
            // the attempt at once in Attention, where the Scanning panel
            // counts it: the album keeps its edition.
            if extra.result.provider_deferred {
                recall.provider_deferred = true;
                recall.failure_code = extra.result.failure_code;
            } else if extra.result.failure_code.as_deref() == Some(RELEASE_UNREADABLE) {
                land_job(
                    &mut job,
                    AttemptLanding::Attention,
                    now_ms,
                    Some(HELD_RELEASE_UNREADABLE),
                );
                return self.land(job, IdentificationOutcome::Failed, HELD_RELEASE_UNREADABLE);
            } else {
                recall.releases.extend(extra.result.releases);
                // The merged recording ids the held release's files need
                // count against every candidate.
                for (retired, kept) in extra.result.recording_aliases {
                    recall.recording_aliases.entry(retired).or_insert(kept);
                }
            }
        }
        if recall.provider_deferred {
            land_job(
                &mut job,
                AttemptLanding::Deferred,
                now_ms,
                recall.failure_code.as_deref(),
            );
            return self.land(
                job,
                IdentificationOutcome::ProviderDeferred,
                "PROVIDER_DEFERRED",
            );
        }
        // Every candidate's document stays on file: the identity's release
        // for tagging, the others because a curator may approve them.
        keep_releases(&self.deps.store, recall.releases.clone(), Lane::Background).await?;
        let groups = sibling_groups(&recall.releases, named.as_deref());
        let siblings = self
            .deps
            .store
            .sibling_copies(&facts.local_album_id, &groups)?;
        // Load any sibling release document not already recalled strictly
        // from local SQLite (0 extra MusicBrainz network calls).
        for sibling in &siblings {
            if recall
                .releases
                .iter()
                .any(|release| release.answers_to(&sibling.release_mbid))
            {
                continue;
            }
            let Some(mut stored) = self.deps.store.release(&sibling.release_mbid, None)? else {
                continue;
            };
            if let Some(existing) = recall
                .releases
                .iter_mut()
                .find(|release| release.answers_to(&stored.id))
            {
                for id in stored
                    .old_ids
                    .into_iter()
                    .chain(std::iter::once(sibling.release_mbid.clone()))
                {
                    if !existing.answers_to(&id) {
                        existing.old_ids.push(id);
                    }
                }
            } else {
                if !stored.answers_to(&sibling.release_mbid) {
                    stored.old_ids.push(sibling.release_mbid.clone());
                }
                recall.releases.push(stored);
            }
        }
        let (ranking, decision) =
            self.ranked(&facts, &recall, scored, &held, &preferences, &siblings);
        // A release MusicBrainz refused may be the one the files are: with
        // it missing, matching nothing is not evidence, so the job waits as
        // for an outage instead of marking the album unmatched.
        let refused = matches!(
            recall.failure_code.as_deref(),
            Some(RELEASES_UNREADABLE | TAGGED_RELEASE_UNREADABLE)
        );
        if refused && matches!(decision, Decision::Terminal(..) | Decision::Contradictory) {
            land_job(
                &mut job,
                AttemptLanding::Deferred,
                now_ms,
                Some(RELEASES_UNREADABLE),
            );
            return self.land(
                job,
                IdentificationOutcome::ProviderDeferred,
                "PROVIDER_DEFERRED",
            );
        }
        if let Some(group) = carried {
            return self.fill_carried(job, &facts, &ranking, &decision, &group, now_ms);
        }
        self.apply_decision(job, &facts, &ranking, decision, now_ms)
    }

    /// Land a carried match's attempt: give it the edition only when the
    /// decision is a confident match in the carried `group` itself.
    /// Anything else (a guess, a best fit in another group, nothing that
    /// fits) leaves the match as v2 carried it, with no flag and no review.
    fn fill_carried(
        &self,
        mut job: IdentifyJob,
        facts: &LocalAlbumFacts,
        ranking: &Ranking,
        decision: &Decision,
        group: &str,
        now_ms: u64,
    ) -> Result<Option<AttemptReport>, StoreError> {
        land_job(&mut job, AttemptLanding::Done, now_ms, None);
        let found = match decision {
            Decision::Identified(index) => ranking
                .candidates
                .get(*index)
                .filter(|winner| winner.release_group_mbid.eq_ignore_ascii_case(group))
                .and_then(|winner| winner.release_mbid.as_deref()),
            _ => None,
        };
        let Some(release) = found else {
            tracing::info!(
                album = facts.local_album_id,
                reason = decision.reason_code(),
                "no edition of the carried release group surely fits the files; the match stays as v2 left it"
            );
            return self.land(job, IdentificationOutcome::Identified, CHOSEN_EDITION_KEPT);
        };
        let Some((written, job)) = self.deps.store.fill_carried_and_land(
            &facts.local_album_id,
            group,
            release,
            &facts.input_revision,
            &job,
        )?
        else {
            return Ok(None);
        };
        let (outcome, reason, survivor_album_id) = match written {
            AutomaticOutcome::InputMoved => (
                IdentificationOutcome::Failed,
                "INPUT_MOVED",
                job.local_album_id.clone(),
            ),
            AutomaticOutcome::PersonsChoice => (
                IdentificationOutcome::Identified,
                CHOSEN_EDITION_KEPT,
                job.local_album_id.clone(),
            ),
            AutomaticOutcome::Done { survivor_album_id } => (
                IdentificationOutcome::Identified,
                CARRIED_EDITION_FOUND,
                survivor_album_id,
            ),
        };
        Ok(Some(AttemptReport {
            job,
            survivor_album_id,
            outcome,
            reason_code: reason.to_owned(),
            review_id: None,
        }))
    }

    /// Land `job` with nothing else written, and report it. `None` when
    /// its lease was lost.
    fn land(
        &self,
        job: IdentifyJob,
        outcome: IdentificationOutcome,
        reason: &str,
    ) -> Result<Option<AttemptReport>, StoreError> {
        if !self.deps.store.land(&job)? {
            return Ok(None);
        }
        let survivor_album_id = job.local_album_id.clone();
        Ok(Some(AttemptReport {
            job,
            survivor_album_id,
            outcome,
            reason_code: reason.to_owned(),
            review_id: None,
        }))
    }

    /// One page of MusicBrainz releases for a curator choosing an edition,
    /// asked at the caller's `priority`.
    pub async fn search_editions(
        &self,
        query: EditionQuery,
        priority: RequestPriority,
    ) -> Result<EditionPage, SourceError> {
        self.deps.providers.search_editions(query, priority).await
    }

    /// Apply a decision and land the job with it, in one transaction.
    /// Always pick: a confident match seals; a close call, weak evidence or
    /// a lone candidate seals the best guess with an "unconfirmed" flag;
    /// only when every candidate is ruled out does the album keep its own
    /// tags, flagged unmatched with the closest candidates. Nothing waits
    /// in a blocking review. Files that changed since the facts were read
    /// get nothing written: the job lands as `INPUT_MOVED` and the album
    /// is identified again.
    fn apply_decision(
        &self,
        mut job: IdentifyJob,
        facts: &LocalAlbumFacts,
        ranking: &Ranking,
        decision: Decision,
        now_ms: u64,
    ) -> Result<Option<AttemptReport>, StoreError> {
        let scored = &ranking.candidates;
        let album = facts.local_album_id.as_str();
        let current = self.deps.store.album_identity(album)?;
        let outcome = decision.outcome();
        let reason_code = decision.reason_code();
        let closest: Vec<CandidateEvidence> = scored.iter().take(CLOSEST).cloned().collect();
        land_job(&mut job, AttemptLanding::Done, now_ms, None);
        // A person declined the album during the attempt: it lands as the
        // start gate would have. The attempt has committed, so a re-read
        // that fails is logged and the landing reported as it is.
        let declined_meanwhile = |job: &IdentifyJob| {
            job.kind != IdentifyKind::Manual
                && self.deps.store.declined(album).unwrap_or_else(|error| {
                    tracing::warn!(%error, album, "the album's decline could not be read");
                    false
                })
        };
        let report = |landed: Option<(AutomaticOutcome, IdentifyJob)>, reason: &str| {
            landed.map(|(written, job)| {
                let (outcome, reason, survivor_album_id) = match written {
                    AutomaticOutcome::InputMoved => (
                        IdentificationOutcome::Failed,
                        "INPUT_MOVED",
                        job.local_album_id.clone(),
                    ),
                    AutomaticOutcome::PersonsChoice if declined_meanwhile(&job) => (
                        IdentificationOutcome::KeptTagged,
                        PERSON_DECLINED,
                        job.local_album_id.clone(),
                    ),
                    AutomaticOutcome::PersonsChoice => {
                        tracing::info!(
                            album,
                            "a curator decided this album meanwhile; automatic seal skipped"
                        );
                        (outcome, reason, job.local_album_id.clone())
                    }
                    AutomaticOutcome::Done { survivor_album_id } => {
                        (outcome, reason, survivor_album_id)
                    }
                };
                AttemptReport {
                    job,
                    survivor_album_id,
                    outcome,
                    reason_code: reason.to_owned(),
                    review_id: None,
                }
            })
        };
        if let Decision::Identified(index) = decision {
            let landed = self.seal_automatic(&job, facts, &scored[index], None)?;
            return Ok(report(landed, "SUPPORTED"));
        }
        // A confirmed automatic edition stays unless the new evidence rules
        // it out: a weaker pass never demotes or replaces it. One outside
        // the group the files name is ruled out as a confirmed match.
        let confirmed_exact = match current.as_ref() {
            Some(row)
                if row.decision_source.is_revisable()
                    && ranking.named_group.as_deref().is_none_or(|named| {
                        row.release_group_mbid
                            .as_deref()
                            .is_some_and(|group| group.eq_ignore_ascii_case(named))
                    })
                    && self.deps.store.match_flag(album)?.is_none() =>
            {
                row.release_mbid.clone()
            }
            _ => None,
        };
        if let Some(held) = confirmed_exact.as_deref()
            && !ruled_out(ranking, held)
        {
            return self.land(job, outcome, "QUIET_RECONFIRM");
        }
        if let Some(guess) = ranking.guess.and_then(|index| scored.get(index)) {
            let landed = self.seal_automatic(
                &job,
                facts,
                guess,
                Some(MatchFlag {
                    state: MatchFlagState::Unconfirmed,
                    reason_code: reason_code.clone(),
                    release_mbid: guess.release_mbid.clone(),
                    candidates: closest,
                }),
            )?;
            return Ok(report(landed, &reason_code));
        }
        let contradicted = matches!(decision, Decision::Contradictory)
            && retracts_on_contradiction(
                current.as_ref().map(|row| row.decision_source),
                IdentificationOutcome::Contradictory,
            );
        let landed = self.deps.store.retract_and_land(
            album,
            contradicted,
            &MatchFlag {
                state: MatchFlagState::Unmatched,
                reason_code: reason_code.clone(),
                release_mbid: None,
                candidates: closest,
            },
            &facts.input_revision,
            &job,
        )?;
        Ok(report(landed, &reason_code))
    }

    /// Seal an automatic win and land `job` with it: album row and
    /// supported track rows (curator tracks keep theirs). The store writes
    /// them together, never over a curator's album row, and an exact
    /// edition keeps what it replaced so an administrator can undo it.
    fn seal_automatic(
        &self,
        job: &IdentifyJob,
        facts: &LocalAlbumFacts,
        winner: &CandidateEvidence,
        flag: Option<MatchFlag>,
    ) -> Result<Option<(AutomaticOutcome, IdentifyJob)>, StoreError> {
        let tracks = winner
            .track_evidence
            .iter()
            .filter(|track| track.classification == EvidenceClass::Supported)
            .filter_map(|track| {
                Some(TrackIdentity {
                    local_track_id: track.local_track_id.clone(),
                    provider: "musicbrainz".to_owned(),
                    recording_mbid: Some(track.recording_mbid.clone()?),
                    release_mbid: track
                        .release_track_mbid
                        .as_ref()
                        .and(winner.release_mbid.clone()),
                    release_track_mbid: track.release_track_mbid.clone(),
                    decision_source: DecisionSource::Automatic,
                    row_revision: 1,
                })
            })
            .collect();
        self.deps.store.seal_and_land(
            &AutomaticSeal {
                local_album_id: facts.local_album_id.clone(),
                release_group_mbid: winner.release_group_mbid.clone(),
                release_mbid: winner.release_mbid.clone(),
                tracks,
                flag,
            },
            &facts.input_revision,
            job,
        )
    }

    /// A curator approves a review: the chosen candidate becomes the
    /// album's match as their choice, which later automatic passes can
    /// never overwrite, and the files are placed on its release in the
    /// background. The review settles with it, together or not at all.
    /// `Ok(false)` for an unknown review or candidate, or a settled review.
    pub fn approve_candidate(
        &self,
        review_id: &str,
        by_user_id: &str,
        candidate_key: &str,
    ) -> Result<bool, StoreError> {
        self.approve_candidate_at(review_id, by_user_id, candidate_key, None)
    }

    /// [`Self::approve_candidate`], settling the review only while it is
    /// still at `expected_revision` when one is given.
    pub fn approve_candidate_at(
        &self,
        review_id: &str,
        by_user_id: &str,
        candidate_key: &str,
        expected_revision: Option<i64>,
    ) -> Result<bool, StoreError> {
        let Some(review) = self.deps.store.get(review_id)? else {
            return Ok(false);
        };
        if review.state != ReviewState::Pending {
            return Ok(false);
        }
        let Some(winner) = review
            .candidates
            .iter()
            .find(|c| c.candidate_key == candidate_key)
        else {
            return Ok(false);
        };
        self.deps.store.approve(&Approval {
            review_id: review_id.to_owned(),
            by_user_id: by_user_id.to_owned(),
            candidate_key: candidate_key.to_owned(),
            album: AlbumIdentity {
                local_album_id: review.local_album_id.clone(),
                provider: "musicbrainz".to_owned(),
                release_group_mbid: Some(winner.release_group_mbid.clone()),
                release_mbid: winner.release_mbid.clone(),
                decision_source: DecisionSource::Manual,
                row_revision: 1,
            },
            expected_revision,
        })
    }

    /// An artist record's MusicBrainz link and revision; `None` when there
    /// is no such record.
    pub fn artist_link(&self, artist: &str) -> Result<Option<ArtistLink>, StoreError> {
        self.deps.store.artist_link(artist)
    }

    /// A curator links an artist record to a MusicBrainz artist by hand.
    pub fn set_artist_link(
        &self,
        artist: &str,
        mbid: &str,
        expected_revision: i64,
        by_user_id: &str,
    ) -> Result<ArtistLink, ArtistLinkError> {
        self.deps
            .store
            .set_artist_link(artist, mbid, expected_revision, by_user_id)
    }

    /// A curator clears an artist record's hand-set link.
    pub fn clear_artist_link(
        &self,
        artist: &str,
        expected_revision: i64,
        by_user_id: &str,
    ) -> Result<ArtistLink, ArtistLinkError> {
        self.deps
            .store
            .clear_artist_link(artist, expected_revision, by_user_id)
    }
}

/// One attempt's report: where the job landed and why.
#[derive(Debug, Clone)]
pub struct AttemptReport {
    pub job: IdentifyJob,
    /// Surviving album id after any immediate copy join (equals
    /// `job.local_album_id` when no join occurred).
    pub survivor_album_id: String,
    pub outcome: IdentificationOutcome,
    pub reason_code: String,
    pub review_id: Option<String>,
}
