//! The look before an automatic grab (search review). Before a queued
//! album's first attempt, the worker searches every source the way a
//! manual search does and records that search as a job. When the setting
//! allows and a candidate is recommended, the task is linked to it and
//! fetched like a hand pick on the next pass. Otherwise the task is parked
//! on the job and waits for its owner to pick one, or to turn them all
//! down. An upgrade never waits: it takes a recommended copy whatever the
//! setting says, and without one it settles on the next pass with the
//! library copy kept.
//!
//! When the edition is only a preference and no copy fits it, a Soulseek
//! folder that holds another edition of the album whole, by the ranking's
//! own check, is recommended too, and the task then prefers that edition,
//! still only as a preference. A pinned edition and an upgrade are judged
//! against their edition alone.
//!
//! When MusicBrainz did not answer for the edition's tracklist, no folder
//! can be judged. Unless every album waits for a pick anyway, a look that
//! would park then leaves the album queued and
//! looks again later, each wait as long as the time waited so far, for up
//! to a day after the album was queued; after that it parks as above. A
//! copy recommended without the tracklist is still taken.
//!
//! An album parked for a pick is looked at again by itself while copies
//! are picked when unsure (the default), with the same look: a copy
//! recommended then is taken, else it stays parked on the new look. A look
//! again that a source did not answer, or that could not read the
//! edition's tracklist, keeps the earlier list: what could not be read is
//! never evidence. Each wait is as long as the album had waited when it
//! was last looked at, at least a day and at most 30 days, and at most
//! [`RELOOKS_PER_DAY`] such looks start in any 24 hours, one at a time
//! beside new albums' first looks. Upgrades are not looked at again, and
//! "always wait for my pick" leaves albums to their owner.
//!
//! A look can take minutes (every source answers under its own time
//! limit), so it runs on its own task, never inside the worker pass: polls,
//! landings and the watchdog keep their cadence. At most
//! [`MAX_CONCURRENT_REVIEWS`] run at once; other albums wait their turn in
//! the queue.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use super::{DownloadWorker, Pass, SourceSet, in_try_order};
use crate::dispatch::DispatchOrigin;
use crate::downloads::TaskPlan;
use crate::downloads::store::TaskRow;
use crate::search_jobs::candidates::{Candidate, CandidateTier, Pin};
use crate::search_jobs::review::{ReviewMode, Verdict, verdict};
use crate::search_jobs::search_sources;
use crate::search_jobs::store::{JobPayload, JobStatus, JobStore, NewJob, ReviewOutcome};
use droppedneedle_kernel::events::{SearchJobUpdated, UserNotice, new_event_id};

/// Looks running at once.
pub(super) const MAX_CONCURRENT_REVIEWS: usize = 2;

/// Looks in flight, and tasks a look already finished for (they search
/// the usual way from then on).
#[derive(Default)]
pub(super) struct Reviews {
    running: Mutex<HashSet<String>>,
    pub(super) looked: Mutex<HashSet<String>>,
    /// When each look again at a parked album started, in the last day.
    relooks: Mutex<VecDeque<f64>>,
    /// Parked albums whose last look again recorded nothing, and when the
    /// next may start. Apart from the enqueue backoff, so a pick from the
    /// list the album is parked on still starts at once.
    pub(super) relook_after: Mutex<HashMap<String, f64>>,
}

fn lock<T>(set: &Mutex<T>) -> MutexGuard<'_, T> {
    match set.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// The first wait before looking again at an album whose edition's
/// tracklist MusicBrainz did not answer for. Each wait after it is as long
/// as the time waited so far.
const FIRST_TRACKLIST_WAIT_SECONDS: f64 = 15.0 * 60.0;

/// How long after it was queued an album keeps waiting for its edition's
/// tracklist before it waits for a pick instead.
const TRACKLIST_WAIT_WINDOW_SECONDS: f64 = 24.0 * 3_600.0;

/// The shortest and the longest wait before a parked album is looked at
/// again.
const RELOOK_MIN_WAIT_SECONDS: f64 = 24.0 * 3_600.0;
const RELOOK_MAX_WAIT_SECONDS: f64 = 30.0 * 24.0 * 3_600.0;

/// Looks again at parked albums that start in any 24 hours, at most, so a
/// server with many of them never searches for them all at once.
const RELOOKS_PER_DAY: usize = 20;

/// Tracklists one look reads for other editions of an album, at most,
/// whatever they answer.
const MAX_EDITION_READS: usize = 4;

/// A folder a look recommended for another edition of the album.
struct Fitted {
    /// Its place among the candidates.
    index: usize,
    /// The edition it holds whole.
    release_mbid: String,
    /// That edition's audio tracks.
    tracks: usize,
}

/// What one look decided.
enum Reviewed {
    /// The task is linked to a candidate or parked; the next pass sees it.
    Recorded,
    /// No look applies or nothing was found: search the usual way.
    Search,
    /// Nothing could be judged without the edition's tracklist: the task
    /// stays queued and is looked at again at this time (unix seconds).
    LookAgainAt(f64),
}

/// When to look again at an album queued at `queued_at` whose edition's
/// tracklist could not be read at `now`: after as long again as it has
/// waited, at least the first wait, and never past the window's end.
/// `None` once the window is over.
fn next_look(queued_at: f64, now: f64) -> Option<f64> {
    let waited = (now - queued_at).max(0.0);
    if waited >= TRACKLIST_WAIT_WINDOW_SECONDS {
        return None;
    }
    let next = now + waited.max(FIRST_TRACKLIST_WAIT_SECONDS);
    Some(next.min(queued_at + TRACKLIST_WAIT_WINDOW_SECONDS))
}

/// Whether an album queued at `queued_at`, and parked or last looked at
/// again at `parked_at`, is due a look again at `now`: after as long again
/// as it had waited by then, within the shortest and longest wait.
fn relook_due(queued_at: f64, parked_at: f64, now: f64) -> bool {
    let wait = (parked_at - queued_at).clamp(RELOOK_MIN_WAIT_SECONDS, RELOOK_MAX_WAIT_SECONDS);
    now >= parked_at + wait
}

/// Take one of the day's looks again at `now`, given when the last ones
/// started. Kept in memory: a restart starts a fresh count. MusicBrainz
/// answers stay cached across restarts.
fn take_relook(started: &mut VecDeque<f64>, now: f64) -> bool {
    while started.front().is_some_and(|at| now - at >= 24.0 * 3_600.0) {
        started.pop_front();
    }
    if started.len() >= RELOOKS_PER_DAY {
        return false;
    }
    started.push_back(now);
    true
}

impl DownloadWorker {
    /// Whether a queued task waits on a search for its owner's pick.
    pub(super) fn parked(task: &TaskRow) -> bool {
        task.search_job_id.is_some() && task.candidate_index.is_none()
    }

    /// Start the look before the first automatic attempt at an album, off
    /// the pass. Answers true while a look runs (or must wait for a free
    /// slot), so the pass leaves the task alone; false when the task
    /// should be searched the usual way now. Single tracks are left to the
    /// usual search, which fetches only the tracks needed from their
    /// album's folder.
    pub(super) fn start_review(self: &Arc<Self>, pass: &Pass, task: &TaskRow) -> bool {
        if pass.config.review == ReviewMode::Off
            || task.download_type == "track"
            || lock(&self.reviews.looked).contains(&task.id)
        {
            return false;
        }
        {
            let mut running = lock(&self.reviews.running);
            if running.contains(&task.id) {
                return true;
            }
            if running.len() >= MAX_CONCURRENT_REVIEWS {
                return true;
            }
            running.insert(task.id.clone());
        }
        self.spawn_look(pass, task, None);
        true
    }

    /// Start a look again at a parked album when it is due (see the module
    /// notes), off the pass. The album stays parked meanwhile.
    pub(super) fn start_relook(self: &Arc<Self>, pass: &Pass, task: &TaskRow) {
        let Some(job_id) = task.search_job_id.clone() else {
            return;
        };
        if pass.config.review != ReviewMode::WhenUnsure
            || task.origin == DispatchOrigin::Upgrade
            || task.download_type == "track"
            || !relook_due(task.created_at, task.updated_at, pass.now)
            || lock(&self.reviews.relook_after)
                .get(&task.id)
                .is_some_and(|at| pass.now < *at)
        {
            return;
        }
        {
            // One slot stays free for new albums' first looks.
            let mut running = lock(&self.reviews.running);
            if running.contains(&task.id)
                || running.len() + 1 >= MAX_CONCURRENT_REVIEWS
                || !take_relook(&mut lock(&self.reviews.relooks), pass.now)
            {
                return;
            }
            running.insert(task.id.clone());
        }
        self.spawn_look(pass, task, Some(job_id));
    }

    /// Run one look on its own task. A look again (`replaces` names the
    /// job the album is parked on) that records nothing waits the shortest
    /// wait before it is tried again.
    fn spawn_look(self: &Arc<Self>, pass: &Pass, task: &TaskRow, replaces: Option<String>) {
        let worker = Arc::clone(self);
        let task = task.clone();
        let mode = pass.config.review;
        let sources = pass.sources.clone();
        let order = pass.config.source_order.clone();
        tokio::spawn(async move {
            let reviewed = worker
                .review(mode, &sources, &order, &task, replaces.as_deref())
                .await;
            match reviewed {
                Reviewed::Recorded => {}
                Reviewed::LookAgainAt(at) => worker.wait_until(&task.id, at),
                Reviewed::Search if replaces.is_some() => {
                    let at = worker.now_unix_f64() + RELOOK_MIN_WAIT_SECONDS;
                    lock(&worker.reviews.relook_after).insert(task.id.clone(), at);
                }
                Reviewed::Search => {
                    lock(&worker.reviews.looked).insert(task.id.clone());
                }
            }
            lock(&worker.reviews.running).remove(&task.id);
            worker.wake();
        });
    }

    /// Whether any look is still running (for tests and shutdown).
    pub fn reviews_running(&self) -> bool {
        !lock(&self.reviews.running).is_empty()
    }

    async fn review(
        &self,
        mode: ReviewMode,
        sources: &SourceSet,
        order: &[crate::downloads::source_tag::SourceTag],
        task: &TaskRow,
        replaces: Option<&str>,
    ) -> Reviewed {
        let target = match self.targets.target(task).await {
            Ok(target) if target.track.is_none() => target,
            Ok(_) => return Reviewed::Search,
            Err(error) => {
                tracing::warn!(task_id = %task.id, ?error, "search review: target unavailable; searching as usual");
                return Reviewed::Search;
            }
        };
        let (release_mbid, plan) = {
            let task_id = task.id.clone();
            match self
                .journal
                .read("downloads.review.details", move |store| {
                    Ok((store.task_details(&task_id)?, store.task_plan(&task_id)?))
                })
                .await
            {
                Ok((details, plan)) => (details.release_mbid, Some(plan)),
                Err(error) => {
                    tracing::warn!(task_id = %task.id, %error, "search review: task details unreadable");
                    (None, None)
                }
            }
        };
        let job_id = uuid::Uuid::new_v4().simple().to_string();
        let ordered: Vec<_> = in_try_order(sources, order).into_iter().cloned().collect();
        let (mut candidates, failed) = search_sources(&ordered, &target, &job_id).await;
        let upgrade = task.origin == DispatchOrigin::Upgrade;
        // "Always wait for my pick" covers requests and wanted albums: an
        // upgrade that waits costs nothing but a growing queue.
        let mode = if upgrade && mode == ReviewMode::Always {
            ReviewMode::WhenUnsure
        } else {
            mode
        };
        // The edition is only a preference and no copy fits it: a folder
        // that holds another edition of the album whole proves that
        // edition just as well.
        let fitted = match &plan {
            Some(plan)
                if mode == ReviewMode::WhenUnsure
                    && target.release_preferred
                    && target.wanted.is_empty() =>
            {
                self.fit_other_edition(task, plan, &mut candidates).await
            }
            _ => None,
        };
        let judged = verdict(mode, &candidates);
        // A source that did not answer may hold what the earlier list
        // showed: a look again that takes nothing keeps that list.
        if let Some(parked_on) = replaces
            && failed > 0
            && matches!(judged, Verdict::Nothing | Verdict::Park)
        {
            tracing::info!(task_id = %task.id, failed, "search review: a source did not answer a look again; the earlier list stays");
            return self.stay_parked(task, parked_on).await;
        }
        let outcome = match judged {
            // A parked album keeps waiting, now on what there is today.
            Verdict::Nothing if replaces.is_some() => ReviewOutcome::Park,
            Verdict::Nothing => return Reviewed::Search,
            // MusicBrainz did not answer for the tracklist, so no folder
            // could be judged: the album waits and is looked at again,
            // each wait longer, before it waits for a pick.
            Verdict::Park
                if target.tracklist_unread && mode == ReviewMode::WhenUnsure && !upgrade =>
            {
                // The parked look was judged with its tracklist: keep it.
                if let Some(parked_on) = replaces {
                    return self.stay_parked(task, parked_on).await;
                }
                let now = self.now_unix_f64();
                match next_look(task.created_at, now) {
                    Some(at) => {
                        tracing::info!(
                            task_id = %task.id,
                            candidates = candidates.len(),
                            wait_minutes = ((at - now) / 60.0).round(),
                            "search review: the edition's tracklist could not be read; looking again later"
                        );
                        return Reviewed::LookAgainAt(at);
                    }
                    None => ReviewOutcome::Park,
                }
            }
            Verdict::Park => ReviewOutcome::Park,
            Verdict::Take(index) => {
                let candidate = &candidates[index];
                let username = match &candidate.pin {
                    Pin::Soulseek { username, .. } => Some(username.clone()),
                    Pin::Release { .. } => None,
                };
                ReviewOutcome::Take(
                    i64::try_from(index).unwrap_or(i64::MAX),
                    candidate.view.source.clone(),
                    username,
                )
            }
        };
        let count = candidates.len();
        let job = NewJob {
            id: job_id.clone(),
            user_id: task.user_id.clone(),
            artist_name: task.artist_name.clone(),
            album_title: task.album_title.clone(),
            year: target.year,
            release_group_mbid: (!task.release_group_mbid.is_empty())
                .then(|| task.release_group_mbid.clone()),
            release_mbid: release_mbid.clone(),
        };
        // A folder taken for the edition it fits names that edition, still
        // only a preference, which the task's plan then keeps.
        let payload = match (&outcome, fitted) {
            (ReviewOutcome::Take(index, ..), Some(fit))
                if usize::try_from(*index).ok() == Some(fit.index) =>
            {
                JobPayload {
                    release_mbid: Some(fit.release_mbid),
                    release_preferred: true,
                    tracks_total: Some(fit.tracks),
                    candidates,
                }
            }
            _ => JobPayload {
                release_mbid,
                release_preferred: target.release_preferred,
                tracks_total: (!target.tracklist.is_empty()).then_some(target.tracklist.len()),
                candidates,
            },
        };
        let store = JobStore::new(self.journal.db().clone());
        match store
            .record_review(job, payload, &task.id, outcome.clone(), replaces)
            .await
        {
            // Cancelled or picked meanwhile: nothing to add.
            Ok(false) => return Reviewed::Recorded,
            Ok(true) => {
                // The earlier list closed with it: a Review open on it
                // shows that at once.
                if let Some(closed) = replaces {
                    self.announce_review(&task.user_id, closed, JobStatus::Cancelled, 0);
                }
            }
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "search review could not be stored; searching as usual");
                return Reviewed::Search;
            }
        }
        match outcome {
            ReviewOutcome::Take(..) => {
                self.announce_review(&task.user_id, &job_id, JobStatus::Matched, count);
            }
            ReviewOutcome::Park => {
                let what = if upgrade {
                    "upgrade found no better copy"
                } else {
                    "download waits for a pick"
                };
                tracing::info!(task_id = %task.id, job_id, candidates = count, "{what}");
                self.announce_review(&task.user_id, &job_id, JobStatus::Completed, count);
            }
        }
        Reviewed::Recorded
    }

    /// End a look again that leaves the album parked on `parked_on` with
    /// that job's list. The next one waits as long again from now; when
    /// that cannot be noted, the shortest wait, held in memory.
    async fn stay_parked(&self, task: &TaskRow, parked_on: &str) -> Reviewed {
        let store = JobStore::new(self.journal.db().clone());
        match store.keep_parked(&task.id, parked_on).await {
            Ok(()) => Reviewed::Recorded,
            Err(error) => {
                tracing::warn!(task_id = %task.id, %error, "search review: a look again could not be noted; looking again in a day");
                Reviewed::Search
            }
        }
    }

    /// For an album whose edition is only a preference and that no copy
    /// fits: look for a Soulseek folder that holds another edition of the
    /// album whole. Only while nothing is recommended, and only folders
    /// possible for how they fit the preferred edition are judged. The
    /// editions read are the album's others whose track count is a judged
    /// folder's audio count, in the album page's order, at most
    /// [`MAX_EDITION_READS`] of them, whatever each answers. A read that
    /// fails ends the look there: what could not be read is never
    /// evidence. The first folder that fits is recommended.
    async fn fit_other_edition(
        &self,
        task: &TaskRow,
        plan: &TaskPlan,
        candidates: &mut [Candidate],
    ) -> Option<Fitted> {
        let group = task.release_group_mbid.trim();
        if group.is_empty()
            || candidates
                .iter()
                .any(|candidate| candidate.view.tier == CandidateTier::Recommended)
        {
            return None;
        }
        let counts: BTreeSet<usize> = candidates
            .iter()
            .filter(|candidate| candidate.unfit_for_its_edition())
            .map(Candidate::listed_audio)
            .filter(|count| *count > 0)
            .collect();
        if counts.is_empty() {
            return None;
        }
        let editions = match self.targets.group_editions(group).await {
            Ok(editions) => editions,
            Err(error) => {
                tracing::info!(task_id = %task.id, %error, "search review: the album's editions could not be read; no other edition tried");
                return None;
            }
        };
        let others = editions
            .into_iter()
            .filter(|(release, count)| counts.contains(count) && !plan.is_for(release))
            .take(MAX_EDITION_READS);
        for (release, _) in others {
            let tracklist = match self.targets.catalog_tracklist(&release).await {
                Ok(Some(tracklist)) if !tracklist.is_empty() => tracklist,
                Ok(_) => continue,
                Err(error) => {
                    tracing::info!(task_id = %task.id, release_mbid = %release, %error, "search review: another edition's tracklist could not be read; no further edition tried");
                    return None;
                }
            };
            for (index, candidate) in candidates.iter_mut().enumerate() {
                if candidate.unfit_for_its_edition() && candidate.fit_edition(&tracklist) {
                    tracing::info!(
                        task_id = %task.id,
                        release_mbid = %release,
                        "search review: a folder holds another edition of the album whole"
                    );
                    return Some(Fitted {
                        index,
                        release_mbid: release,
                        tracks: tracklist.len(),
                    });
                }
            }
        }
        None
    }

    fn announce_review(
        &self,
        user_id: &str,
        job_id: &str,
        status: JobStatus,
        candidate_count: usize,
    ) {
        self.events.notify(
            user_id,
            UserNotice::SearchJobUpdated(SearchJobUpdated {
                event_id: new_event_id(),
                job_id: job_id.to_owned(),
                status: status.as_str().to_owned(),
                candidate_count,
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: f64 = 24.0 * 3_600.0;

    #[test]
    fn a_parked_album_waits_as_long_again_within_a_day_and_a_month() {
        assert!(!relook_due(0.0, 0.0, DAY - 1.0));
        assert!(relook_due(0.0, 0.0, DAY));
        assert!(!relook_due(0.0, 3.0 * DAY, 6.0 * DAY - 1.0));
        assert!(relook_due(0.0, 3.0 * DAY, 6.0 * DAY));
        assert!(relook_due(0.0, 90.0 * DAY, 120.0 * DAY));
    }

    #[test]
    fn at_most_twenty_looks_again_start_in_a_day() {
        let mut started = VecDeque::new();
        for _ in 0..RELOOKS_PER_DAY {
            assert!(take_relook(&mut started, 0.0));
        }
        assert!(!take_relook(&mut started, DAY - 1.0));
        assert!(take_relook(&mut started, DAY));
    }
}
