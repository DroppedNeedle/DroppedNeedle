//! Library background loops and the ticks they drive.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use droppedneedle_kernel::db::{Db, Lane};
use droppedneedle_kernel::jobs::schedule::SplitMix64;
use droppedneedle_kernel::jobs::{
    AlreadyRunning, CancellationToken, Next, Schedule, Supervisor, Tick, TickCtx, TickError,
    TickResult,
};
use tokio::runtime::Handle;

use super::identify::queue::Answering;
use super::publish::PublishError;
use super::publish::expiry::{self, ExpiryPass, ExpiryReport};
use super::publish::paths::{Root, Sandbox};
use super::publish::snapshots::{self, BlobStore};
use super::scan::ScanStoreError;
use super::scan::coordinator::{ResolverSource as _, ScanRequestError};
use super::scan::models::{Disposition, EffectivePolicy};
use super::scan::supervisor::SupervisorInputs;
use super::scan::supervisor::{
    request_dirty_scopes, startup_recovery, supervise_once, supervise_once_with_shutdown,
};
use super::scan::watcher::{Asked, WatcherAction, WatcherSettings, WatcherState, ask_for_changes};
use super::scans::Scans;
use super::service::Identification;
use super::wiring::LibraryServices;
use crate::publish::session::Publishing;

/// The library's always-on loops on the supervisor.
pub const SCAN_JOB: &str = "library-scan";
/// The filesystem watcher.
pub const WATCHER_JOB: &str = "library-watcher";
/// The identification queue.
pub const IDENTIFY_JOB: &str = "library-identify";
/// Publish maintenance.
pub const PUBLISH_JOB: &str = "library-publish";
/// The check for leftover hidden files no journal row names.
pub const LEFTOVERS_JOB: &str = "library-leftovers";
/// The move of undo copies out of the database, once at start.
pub const UNDO_MOVE_JOB: &str = "library-undo-move";
/// The first wait, and the longest, before the move tries again after
/// the database answered busy.
const UNDO_MOVE_BUSY_RETRY: Duration = Duration::from_secs(5);
const UNDO_MOVE_BUSY_CAP: Duration = Duration::from_secs(300);
/// Recycle-bin expiry.
pub const RECYCLE_EXPIRY_JOB: &str = "library-recycle-expiry";
/// The daily look again at unmatched and guessed albums.
pub const RELOOK_JOB: &str = "library-identify-relook";
/// The measuring of each track's loudness.
pub const LOUDNESS_JOB: &str = "library-loudness";

/// Every always-on library loop, by name.
pub const LOOPS: &[&str] = &[
    SCAN_JOB,
    WATCHER_JOB,
    IDENTIFY_JOB,
    super::contrib::worker::UPKEEP_JOB,
    crate::jobs::worker::JOB_NAME,
    super::management::JOB_NAME,
    super::repairs::JOB_NAME,
    PUBLISH_JOB,
    RECYCLE_EXPIRY_JOB,
    LEFTOVERS_JOB,
    RELOOK_JOB,
    super::management::PREVIEW_CLEANUP_JOB,
    LOUDNESS_JOB,
    // Started by the server's builder, which hands it media's transcode
    // count.
    super::sound::SOUND_JOB,
];

/// Scan idle ceiling: how often the scan loop looks for scheduled work
/// when nothing wakes it (backstop; scan requests notify `"scan"`).
const SUPERVISOR_IDLE_CEILING: Duration = Duration::from_secs(60);

/// Longest backoff after failed scan turns, short so a failing run never
/// keeps a requested scan waiting for long.
const SCAN_BACKOFF_CAP: Duration = Duration::from_secs(30);

/// Identify queue idle ceiling (backstop; offers and retries notify
/// `"identification"` on commit).
const IDENTIFY_POLL: Duration = Duration::from_secs(60);

/// After a drain that hit a store error the loop backs off from 2 s,
/// doubling up to this, plus up to [`IDENTIFY_JITTER`].
const IDENTIFY_BACKOFF_CAP: Duration = Duration::from_secs(60);
const IDENTIFY_JITTER: Duration = Duration::from_secs(2);

/// Identify jobs claimed and run at once per drain batch. Each attempt
/// is lease-bound and lands through the single writer lane, so the
/// batch only parallelizes provider waits (MusicBrainz lookups), never
/// the stores.
const IDENTIFY_CONCURRENCY: usize = 4;

/// Row code of a drain that hit a store error.
const IDENTIFY_STORE_FAILED: &str = "IDENTIFY_STORE_FAILED";
/// Row code of a publish maintenance tick that failed.
const PUBLISH_FAILED: &str = "PUBLISH_MAINTENANCE_FAILED";
/// Row code of a watcher tick that did not run.
const WATCHER_FAILED: &str = "WATCHER_TICK_FAILED";
/// Row code of a turn the database runtime refused to wait in.
const TICK_REFUSED: &str = "LIBRARY_TICK_REFUSED";
/// Row code of a turn that panicked.
const TICK_PANICKED: &str = "LIBRARY_TICK_PANICKED";

/// A job the database was too busy to run waits this long, plus up to as
/// much again, keeping its attempts.
const STORE_BUSY_RETRY: Duration = Duration::from_secs(5);

/// What one identify drain did.
#[derive(Default)]
struct Drain {
    attempted: usize,
    /// A store call failed: the loop backs off before the next drain.
    store_failed: bool,
}

/// What one drain did about the jobs an outage left in Attention: at most
/// one probe, then, once the probe showed its service answering, one
/// requeue of the jobs waiting on that service.
#[derive(Default)]
struct AfterOutage {
    probed: bool,
    /// The probe's job id and the code it waited out, until it lands.
    probe: Option<(String, String)>,
    answering: Option<Answering>,
}

impl AfterOutage {
    /// Note what an attempt showed, when it was the probe. An attempt that
    /// ended before asking any service shows nothing.
    fn heard(&mut self, report: &super::identify::service::AttemptReport) {
        use super::identify::service::{ALBUM_GONE, CHOSEN_EDITION_KEPT, PERSON_DECLINED};
        if self
            .probe
            .as_ref()
            .is_none_or(|(id, _)| *id != report.job.id)
        {
            return;
        }
        let Some((_, was)) = self.probe.take() else {
            return;
        };
        if matches!(
            report.reason_code.as_str(),
            ALBUM_GONE | CHOSEN_EDITION_KEPT | PERSON_DECLINED
        ) {
            return;
        }
        let answering = Answering::after_probe(&was, report.job.failure_code.as_deref());
        if answering.musicbrainz || answering.acoustid {
            self.answering = Some(answering);
        }
    }
}

/// Artist ids asked about after each identification attempt, and when
/// the queue is empty.
const ATTEMPT_ARTIST_LOOKUPS: usize = 3;
const IDLE_ARTIST_LOOKUPS: usize = 20;
/// Release documents fetched when the queue is empty.
const IDLE_DOCUMENT_FETCHES: usize = 20;

/// Publish maintenance cadence (snapshot purge plus preview sweep).
const PUBLISH_MAINTENANCE: Duration = Duration::from_secs(3600);

/// Recycle-bin expiry cadence, its first pass after start, and the
/// spread added to each.
const RECYCLE_EXPIRY: Duration = Duration::from_secs(3600);
const RECYCLE_EXPIRY_FIRST: Duration = Duration::from_secs(600);
const RECYCLE_EXPIRY_JITTER: Duration = Duration::from_secs(300);
/// Rows an expiry pass reads at a time.
const RECYCLE_EXPIRY_PAGE: usize = 200;
/// Row code of an expiry pass that failed.
const RECYCLE_EXPIRY_FAILED: &str = "RECYCLE_EXPIRY_FAILED";

/// How often the leftover check looks for roots due a look and for listed
/// files that were cleared, and the spread added to each.
const LEFTOVERS_EVERY: Duration = Duration::from_secs(600);
const LEFTOVERS_JITTER: Duration = Duration::from_secs(60);
/// Row code of a leftover check that failed.
const LEFTOVERS_FAILED: &str = "LEFTOVER_CHECK_FAILED";

/// The look-again sweep runs once a day, its first pass an hour after
/// start, with a spread added to each.
const RELOOK_EVERY: Duration = Duration::from_secs(86_400);
const RELOOK_FIRST: Duration = Duration::from_secs(3600);
const RELOOK_JITTER: Duration = Duration::from_secs(600);
/// Row code of a look-again pass that did not run.
const RELOOK_FAILED: &str = "IDENTIFY_RELOOK_FAILED";

/// The loudness loop looks for unmeasured files this often when nothing
/// wakes it, starting a minute after boot so startup settles first. A pass
/// that fails backs it off from 5 s up to 5 minutes.
const LOUDNESS_EVERY: Duration = Duration::from_secs(600);
const LOUDNESS_FIRST: Duration = Duration::from_secs(60);
const LOUDNESS_JITTER: Duration = Duration::from_secs(30);
const LOUDNESS_BUSY_CAP: Duration = Duration::from_secs(300);
/// Row code of a loudness pass that failed on the database.
const LOUDNESS_FAILED: &str = "LOUDNESS_PASS_FAILED";

impl Scans {
    /// Supervisor inputs, rebuilt per call so settings-swap rebuilds
    /// never strand the loop on stale getters.
    pub(crate) fn supervisor_inputs(&self) -> SupervisorInputs {
        SupervisorInputs {
            root_paths: self.core.root_dirs.clone(),
            schedule: {
                let schedule = self.settings.schedule.clone();
                let zone = self.settings.schedule_zone.clone();
                Arc::new(move || super::settings::schedule(&schedule, &zone))
            },
            inclusion_rules: {
                let registry = self.core.registry.clone();
                Arc::new(move || super::settings::inclusion_rules(registry.resolver().registry()))
            },
            dirty: self.core.dirty.clone(),
            wakeups: self.core.wakeups.clone(),
            now_unix: {
                let clock = Arc::clone(&self.core.clock);
                Arc::new(move || clock.now_secs())
            },
        }
    }

    /// Watcher settings, re-read from the config store every tick.
    pub(crate) fn watcher_settings(&self) -> WatcherSettings {
        super::settings::watcher(&self.settings.watcher)
    }

    /// One-shot scan startup reconciliation (Hook A). The loop runs
    /// this in its preamble; tests drive it directly.
    pub async fn scan_startup_recovery(&self) {
        self.core.refresh_registry();
        startup_recovery(&self.coordinator, &self.supervisor_inputs()).await;
    }

    /// The saved library roots changed: swap them in and ask now for the
    /// scans that new or changed roots need, so a folder added anywhere is
    /// scanned without waiting for the scan loop's next pass. Blocking.
    pub fn roots_saved(&self) {
        self.core.refresh_registry();
        request_dirty_scopes(&self.coordinator, &self.supervisor_inputs());
    }

    /// One supervisor iteration. Returns true when a run was driven.
    pub async fn supervisor_tick(&self) -> bool {
        self.core.refresh_registry();
        supervise_once(&self.coordinator, &self.supervisor_inputs()).await
    }

    /// One shutdown-aware supervisor iteration: same Hook B, schedule,
    /// and worker semantics as [`supervisor_tick`](Self::supervisor_tick),
    /// but a cancelled `stop` ends the in-flight scan instead of waiting
    /// it out. The run keeps its state and the next start resumes it. A
    /// stop already cancelled claims no new work.
    pub async fn supervisor_tick_with_shutdown(&self, stop: &CancellationToken) -> bool {
        self.core.refresh_registry();
        supervise_once_with_shutdown(&self.coordinator, &self.supervisor_inputs(), stop).await
    }

    /// One watcher tick over the persistent watcher state.
    pub async fn watcher_tick(&self) -> WatcherAction {
        self.watcher_tick_with_shutdown(&CancellationToken::new())
            .await
    }

    /// One watcher tick that stops its tree walk once `stop` is
    /// cancelled; an interrupted root keeps what is on record.
    pub async fn watcher_tick_with_shutdown(&self, stop: &CancellationToken) -> WatcherAction {
        // The state swaps out and back so no mutex guard crosses the
        // walk and store awaits.
        let mut state = {
            let mut guard = self
                .watcher_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::replace(&mut *guard, WatcherState::new())
        };
        let settings = self.watcher_settings();
        let registry = self.core.live_registry();
        let rules = super::settings::inclusion_rules(&registry);
        let action = super::scan::watcher::poll_once(
            &mut state,
            &settings,
            &registry,
            &rules,
            &(self.core.root_dirs)(),
            &self.pool,
            &self.scan_store,
            &self.core.watcher_sync,
            &self.core.root_activity,
            self.core.clock.now_secs(),
            stop,
        )
        .await;
        if matches!(action, WatcherAction::Due) {
            ask_for_changes(
                &mut state,
                &registry,
                &rules,
                &self.pool,
                &self.scan_store,
                |request| match self.coordinator.request_run(request) {
                    Ok(result) if result.disposition == Disposition::Conflict => {
                        tracing::info!(
                            "folder watcher scan waits: another kind of scan is in the way"
                        );
                        Asked::Refused
                    }
                    Ok(result) => {
                        tracing::info!(
                            disposition = ?result.disposition,
                            scopes = request.scopes.len(),
                            "folder watcher requested incremental scan"
                        );
                        self.core.wakeups.notify("scan");
                        Asked::Run(result.run_id)
                    }
                    // A busy database: the changes stay pending and the
                    // next poll asks again.
                    Err(
                        error @ ScanRequestError::Store(
                            ScanStoreError::Busy { .. } | ScanStoreError::LaneClosed,
                        ),
                    ) => {
                        tracing::warn!(%error, "watcher scan request waits: the database is busy");
                        Asked::Later
                    }
                    Err(error) => {
                        tracing::warn!(%error, "watcher scan request failed");
                        Asked::Refused
                    }
                },
            )
            .await;
        }
        {
            let mut guard = self
                .watcher_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = state;
        }
        action
    }
}

impl Identification {
    /// One identify tick: claim every due job, fill missing facts
    /// from the scan catalog plus disk tag reads, and run each
    /// attempt. Returns jobs attempted.
    pub async fn identify_tick(&self) -> usize {
        self.identify_tick_with_shutdown(&CancellationToken::new())
            .await
    }

    /// Shutdown-aware drain: same claim order and per-attempt
    /// semantics as [`identify_tick`](Self::identify_tick), but a
    /// cancelled `stop` abandons the drain instead of pacing out the
    /// whole queue at one MusicBrainz gate slot per attempt. The stop is
    /// checked before each claim, before each gated attempt, and across
    /// the attempt itself, so a shutdown mid-drain yields promptly. A claimed-but-unfinished job keeps its lease;
    /// boot recovery (or the lease running out) puts it back in the
    /// queue.
    pub async fn identify_tick_with_shutdown(&self, stop: &CancellationToken) -> usize {
        self.identify_drain(stop).await.attempted
    }

    /// [`identify_tick_with_shutdown`](Self::identify_tick_with_shutdown),
    /// also saying whether a store call failed, so the loop backs off.
    async fn identify_drain(&self, stop: &CancellationToken) -> Drain {
        let mut drain = Drain::default();
        let mut outage = AfterOutage::default();
        loop {
            if stop.is_cancelled() {
                break;
            }
            // Artist links follow every change of a match, whoever made it,
            // so they are swept before each claim.
            if let Err(error) = self.identify_store.sweep_artist_links() {
                tracing::warn!(%error, "artist link sweep stopped; the next one goes on");
                drain.store_failed = true;
            }
            if !self.settings.identification_readable() {
                break;
            }
            // Claim a batch, then run the attempts concurrently: the
            // waits are provider-bound, the landings still serialize on
            // the writer lane inside each attempt.
            let mut batch = Vec::new();
            let mut claim_failed = false;
            for _ in 0..IDENTIFY_CONCURRENCY {
                match self.identify_store.claim(
                    self.clock.now_ms_u64(),
                    super::identify::queue::LEASE_SECONDS * 1000,
                ) {
                    Ok(Some(job)) => batch.push(job),
                    Ok(None) => break,
                    Err(error) => {
                        tracing::warn!(%error, "no identify job claimed: the queue could not be read");
                        claim_failed = true;
                        break;
                    }
                }
            }
            if batch.is_empty() {
                if claim_failed {
                    drain.store_failed = true;
                    break;
                }
                if self.after_outage(&mut outage) {
                    continue;
                }
                self.resolve_merged_artist_ids(IDLE_ARTIST_LOOKUPS, stop)
                    .await;
                self.fetch_waiting_documents(stop).await;
                break;
            }
            let now = self.clock.now_ms_u64();
            let attempts = futures_util::future::join_all(
                batch
                    .iter()
                    .map(|job| self.identify.run_claimed(job.clone(), now)),
            );
            let results = tokio::select! {
                biased;
                () = stop.cancelled() => break,
                results = attempts => results,
            };
            let mut store_error = None;
            for (job, report) in batch.into_iter().zip(results) {
                match report {
                    Ok(Some(report)) => {
                        drain.attempted += 1;
                        outage.heard(&report);
                        // What the match proves about the album's artists,
                        // before automatic management plans the album.
                        if let Err(error) = self
                            .identify_store
                            .link_and_merge_album_artists(&report.survivor_album_id)
                        {
                            tracing::warn!(
                                %error,
                                album_id = report.survivor_album_id,
                                "the album's artist links could not be worked out; a later sweep tries again"
                            );
                        }
                        // An artist id the pass found disagreeing may be one
                        // MusicBrainz merged; asking now lets the answer land
                        // before a managed run writes the current id.
                        self.resolve_merged_artist_ids(ATTEMPT_ARTIST_LOOKUPS, stop)
                            .await;
                        // A settled match is what automatic management
                        // waits for after a scan finds an album.
                        if matches!(
                            report.outcome,
                            super::identify::models::IdentificationOutcome::Identified
                                | super::identify::models::IdentificationOutcome::EditionUncertain
                        ) {
                            let identification = self.clone();
                            let album = report.survivor_album_id.clone();
                            let queued = tokio::task::spawn_blocking(move || {
                                identification.queue_automatic_management(&album);
                            })
                            .await;
                            if let Err(error) = queued {
                                tracing::warn!(%error, "automatic management queueing did not run");
                            }
                        }
                        tracing::info!(
                            job_id = report.job.id,
                            outcome = ?report.outcome,
                            reason = report.reason_code,
                            "identify attempt finished"
                        );
                    }
                    Ok(None) => {
                        tracing::warn!(job_id = job.id, "identify job vanished or went back to the queue mid-claim");
                    }
                    Err(error) => {
                        if store_error.is_none() {
                            store_error = Some((job, error));
                        }
                    }
                }
            }
            if let Some((job, error)) = store_error {
                // The loop backs off before it claims again.
                drain.store_failed = true;
                self.after_store_error(job, error);
                break;
            }
            if claim_failed {
                drain.store_failed = true;
                break;
            }
        }
        drain
    }

    /// On an empty queue, try again the jobs an outage left in Attention:
    /// requeue those waiting on a service the drain's probe showed
    /// answering, else queue one probe. `true` when a job was queued, so
    /// the drain claims again.
    fn after_outage(&self, outage: &mut AfterOutage) -> bool {
        let now = self.clock.now_ms_u64();
        if let Some(answering) = outage.answering.take() {
            return match self.identify_store.requeue_after_outage(now, answering) {
                Ok(0) => false,
                Ok(count) => {
                    tracing::info!(
                        count,
                        musicbrainz = answering.musicbrainz,
                        acoustid = answering.acoustid,
                        "identification that waited out an outage is tried again"
                    );
                    true
                }
                Err(error) => {
                    tracing::warn!(%error, "jobs that waited out an outage not queued; a later drain tries again");
                    false
                }
            };
        }
        if outage.probed {
            return false;
        }
        outage.probed = true;
        match self.identify_store.probe_after_outage(now) {
            Ok(Some((job_id, code))) => {
                tracing::info!(
                    job_id,
                    code,
                    "identification that waited out an outage is tried once"
                );
                outage.probe = Some((job_id, code));
                true
            }
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(%error, "no identification probed after an outage; a later drain tries again");
                false
            }
        }
    }

    /// Settle a claimed job whose attempt hit a store error. Busy: the
    /// job waits a few seconds and keeps its attempts. Shutting down:
    /// nothing is written; boot recovery requeues it. Anything else: the
    /// job takes a step on its backoff ladder as `STORE_FAILED`, so one
    /// that never reads ends in Attention instead of retrying for ever. A
    /// write that fails here leaves the job to its lease.
    fn after_store_error(
        &self,
        mut job: super::identify::models::IdentifyJob,
        error: super::identify::stores::StoreError,
    ) {
        use super::identify::models::JobState;
        use super::identify::stores::{AttemptLanding, StoreError, land_job};
        tracing::warn!(
            %error,
            job_id = job.id,
            album_id = job.local_album_id,
            "identify attempt stopped on a store error"
        );
        let now = self.clock.now_ms_u64();
        match &error {
            StoreError::Closed => return,
            StoreError::Busy(_) => {
                let jitter = SplitMix64::new(SplitMix64::seed_from_time())
                    .below_duration(STORE_BUSY_RETRY)
                    .as_millis() as u64;
                job.state = JobState::Deferred;
                job.not_before_ms = now + STORE_BUSY_RETRY.as_millis() as u64 + jitter;
            }
            StoreError::Failed(_) => {
                land_job(
                    &mut job,
                    AttemptLanding::Deferred,
                    now,
                    Some("STORE_FAILED"),
                );
            }
        }
        match self.identify_store.land(&job) {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    job_id = job.id,
                    "identify job taken over by another claim; left to it"
                );
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    job_id = job.id,
                    "identify job not put back; its lease brings it back"
                );
            }
        }
    }

    /// Ask MusicBrainz about up to `limit` artist ids the passes found
    /// disagreeing. Shutdown stops the lookups; an id not answered stays
    /// pending.
    async fn resolve_merged_artist_ids(&self, limit: usize, stop: &CancellationToken) {
        if stop.is_cancelled() {
            return;
        }
        tokio::select! {
            biased;
            () = stop.cancelled() => {}
            resolved = self.identify.resolve_merged_artist_ids(limit) => {
                if let Err(error) = resolved {
                    tracing::warn!(%error, "artist id lookups stopped on a store error");
                }
            }
        }
    }

    /// Fetch release documents that albums with an accepted match wait for,
    /// so the artist link sweep can prove their artists.
    async fn fetch_waiting_documents(&self, stop: &CancellationToken) {
        if stop.is_cancelled() {
            return;
        }
        tokio::select! {
            biased;
            () = stop.cancelled() => {}
            pass = self.identify.fetch_waiting_documents(IDLE_DOCUMENT_FETCHES) => match pass {
                Ok(pass) if pass.fetched + pass.not_found + pass.refused > 0 => tracing::info!(
                    fetched = pass.fetched,
                    not_found = pass.not_found,
                    refused = pass.refused,
                    "release documents fetched for matched albums"
                ),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "release document fetches stopped on a store error");
                }
            }
        }
    }
}

impl Publishing {
    /// One publish maintenance tick: purge expired operation
    /// snapshots plus expired preview seals. Returns snapshots purged.
    pub fn publish_tick(&self) -> Result<usize, PublishError> {
        let mut opened = self.core.write_open_live_publish()?;
        // Reconcile-on-reopen (and the retry of held bundles) can resume
        // renames. Held bundles wait while the library is switched off.
        let retry = !opened.reopened
            && !crate::publish::session::switched_off(&opened.registry)
            && opened.guard.has_held()?;
        if retry {
            opened.guard.retry_held()?;
        }
        // Each step is a short background write, never held back while
        // the WAL is full, so the cell is not held for long.
        let purged = match opened.guard.cell.as_ref() {
            Some(_) => {
                let purged = snapshots::purge_expired(&self.db, self.core.clock.today_day())?;
                // Generated files a preview planned (covers, lyrics) wait in
                // the blob store until their job is done with them.
                self.db
                    .write_blocking(Lane::Background, "publish.drop_preview_refs", |tx| {
                        tx.prepare_cached(super::publish::sql::DROP_PREVIEW_REFS.text())?
                            .execute([])?;
                        Ok::<_, PublishError>(())
                    })?;
                purged
            }
            None => 0,
        };
        drop(opened);
        // Outside the cell: the undo folder's own lock keeps the sweep off
        // a copy whose reference is still being written.
        let management_freed =
            match super::management::restore::sweep_unreferenced_management_blobs(&self.db) {
                Ok(count) => count,
                Err(error) => {
                    tracing::warn!(%error, "could not sweep unreferenced management blobs");
                    0
                }
            };
        let freed = snapshots::sweep_unreferenced_blobs(&self.db)?
            + self.core.blobs.sweep(&self.db)?
            + management_freed;
        if freed > 0 {
            tracing::info!(freed, "freed before-states no undo needs any more");
        }
        self.sweep_previews();
        Ok(purged)
    }

    /// One recycle-bin expiry pass, on the retention Library Management
    /// gives now. Skipped while those or the library settings cannot be
    /// read, while the library is switched off, or while an empty of the
    /// bin runs. The deletes wait for the publish lock, so no put-back or
    /// removal is reading a copy while it goes. `go_on` is asked between
    /// rows. Blocking.
    pub fn recycle_expiry_tick(
        &self,
        go_on: &dyn Fn() -> bool,
    ) -> Result<ExpiryReport, PublishError> {
        let Some(_one) = self.expiry.try_one_pass() else {
            return Ok(ExpiryReport::default());
        };
        let Some(management) = self.settings.management.read() else {
            return Ok(ExpiryReport::default());
        };
        let pass = ExpiryPass {
            retention_days: management.recycle_retention_days,
            now_ms: self.core.clock.now_ms(),
            page: RECYCLE_EXPIRY_PAGE,
            due_before_ms: None,
        };
        self.expiry_pass(&pass, go_on)
    }

    /// Empty the recycle bin now: the expiry pass with no retention, over
    /// the copies that reached the bin before `before_ms` (unix ms, never
    /// later than now) and the old entries stamped before it. Every rule
    /// of the expiry holds; `finished` is false when it stopped early or
    /// the bins could not be told. Waits for an hourly pass that is
    /// running to end first. Blocking.
    pub fn empty_recycle_bin(
        &self,
        before_ms: i64,
        go_on: &dyn Fn() -> bool,
    ) -> Result<ExpiryReport, PublishError> {
        let _one = self.expiry.one_pass();
        let now_ms = self.core.clock.now_ms();
        let pass = ExpiryPass {
            retention_days: 0,
            now_ms,
            page: RECYCLE_EXPIRY_PAGE,
            due_before_ms: Some(before_ms.min(now_ms)),
        };
        self.expiry_pass(&pass, go_on)
    }

    fn expiry_pass(
        &self,
        pass: &ExpiryPass,
        go_on: &dyn Fn() -> bool,
    ) -> Result<ExpiryReport, PublishError> {
        let report = expiry::expire_prepared(
            &self.db,
            pass,
            &self.expiry,
            &|| {
                if self.core.switched_off() {
                    return None;
                }
                self.expiry_sandbox()
            },
            // Prepare `expiry_sandbox()` completely outside `publish.write()`,
            // then re-check settings revisions under the lock so a library
            // switched off or edited while waiting stops or refreshes cleanly.
            || loop {
                let lib_rev = self.settings.library.revision();
                let mgmt_rev = self.core.bins.management_revision();
                if self.core.switched_off() {
                    return None;
                }
                let sandbox = self.expiry_sandbox()?;
                let guard = self
                    .core
                    .publish
                    .write()
                    .unwrap_or_else(PoisonError::into_inner);
                if self.settings.library.revision() != lib_rev
                    || self.core.bins.management_revision() != mgmt_rev
                {
                    drop(guard);
                    continue;
                }
                return Some((sandbox, guard));
            },
            go_on,
        )?;
        if report.did_anything() {
            tracing::info!(
                deleted = report.deleted,
                gone = report.gone,
                changed = report.changed,
                kept = report.kept,
                waited = report.waited,
                legacy_deleted = report.legacy_deleted,
                finished = report.finished,
                "recycle bin expiry pass"
            );
        }
        Ok(report)
    }

    /// The library folders and the bins expiry may delete from, as the
    /// settings give them now. `None` while the library settings, or the
    /// settings the bins come from, cannot be read.
    pub fn expiry_sandbox(&self) -> Option<Sandbox> {
        let library = self.settings.library.read()?;
        let registry = super::settings::registry_from(&library);
        let (bins, dropped) = match self
            .core
            .bins
            .for_expiry_skipping(&registry, &|path| self.core.io_pool.is_root_wedged(path))
        {
            Ok(found) => found,
            Err(cause) => {
                self.expiry.note(
                    "bins",
                    Some(format!("recycle bin expiry waits while {cause}")),
                );
                return None;
            }
        };
        self.expiry
            .note("bins", (!dropped.is_empty()).then(|| dropped.join("; ")));
        let mut roots: Vec<Root> = registry
            .roots()
            .iter()
            .map(|root| match root.policy {
                EffectivePolicy::Excluded => Root::remove_only(root.id.clone(), root.path.clone()),
                _ => Root::library(root.id.clone(), root.path.clone()),
            })
            .collect();
        roots.extend(bins);
        match Sandbox::new(roots) {
            Ok(sandbox) => {
                self.expiry.note("sandbox", None);
                Some(sandbox)
            }
            Err(error) => {
                self.expiry.note(
                    "sandbox",
                    Some(format!(
                        "recycle bin expiry waits: its folders do not fit together: {error}"
                    )),
                );
                None
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Background loops on the supervisor, over the tick methods above.
// ---------------------------------------------------------------------------

/// Start the identify loop on `supervisor`. Its first turn runs at once,
/// then each queued job wakes it. Called from inside the runtime.
pub(crate) fn start_identification(
    services: &LibraryServices,
    supervisor: &Supervisor,
) -> Result<(), AlreadyRunning> {
    let wakeups = &services.setup.wakeups;
    let mut identification = wakeups.subscribe("identification");
    identification.mark_changed();
    supervisor.on_wakeup_blocking(
        IDENTIFY_JOB,
        identification,
        Schedule::new(IDENTIFY_POLL)
            .with_jitter(IDENTIFY_JITTER)
            .with_backoff(Duration::from_secs(1), IDENTIFY_BACKOFF_CAP),
        identify_tick(
            services.identification.clone(),
            wakeups.clone(),
            Handle::current(),
        ),
    )
}

/// Start the library's loops on `supervisor`, the always-on [`LOOPS`].
/// Called from inside the runtime, after startup recovery.
pub(crate) fn start_loops(
    services: &LibraryServices,
    supervisor: &Supervisor,
) -> Result<(), AlreadyRunning> {
    let setup = &services.setup;
    let handle = Handle::current();
    let mut scans = setup.wakeups.subscribe("scan");
    // The first turn runs at once: startup recovery, then any work queued.
    scans.mark_changed();
    supervisor.on_wakeup_blocking(
        SCAN_JOB,
        scans,
        Schedule::new(SUPERVISOR_IDLE_CEILING)
            .with_backoff(Duration::from_secs(1), SCAN_BACKOFF_CAP),
        scan_tick(services.scans.clone(), handle.clone()),
    )?;
    supervisor.periodic(
        WATCHER_JOB,
        Schedule::new(Duration::ZERO).with_backoff(Duration::from_secs(1), Duration::from_secs(60)),
        WatcherTick {
            scans: services.scans.clone(),
            handle: handle.clone(),
        },
    )?;
    start_identification(services, supervisor)?;
    super::contrib::worker::start_upkeep(supervisor, setup.contrib_worker.clone())?;
    crate::jobs::worker::start(setup, services.operations.clone(), supervisor)?;
    super::management::start(services.management.clone(), supervisor)?;
    super::repairs::start(services.repair_worker(), supervisor)?;
    let (core, leftovers) = (setup.core.clone(), setup.leftover_files.clone());
    supervisor.periodic_blocking(
        LEFTOVERS_JOB,
        Schedule::new(LEFTOVERS_EVERY)
            .with_jitter(LEFTOVERS_JITTER)
            .with_backoff(Duration::from_secs(60), LEFTOVERS_EVERY),
        move |ctx| {
            let stop = ctx.token();
            let checked = caught("leftover check", || {
                leftovers.check(&core.live_registry(), &|| {
                    ctx.heartbeat();
                    stop.is_cancelled()
                })
            })?;
            match checked {
                Ok(Some(count)) if count > 0 => tracing::warn!(
                    count,
                    "hidden files no publish journal row names were found; nothing was removed"
                ),
                Ok(_) => {}
                Err(error) => return Err(TickError::new(LEFTOVERS_FAILED, error)),
            }
            Ok(Next::Continue)
        },
    )?;
    let (db, clock) = (setup.db.clone(), setup.core.clock.clone());
    supervisor.periodic_blocking(
        RELOOK_JOB,
        Schedule::new(RELOOK_EVERY)
            .with_initial_delay(RELOOK_FIRST)
            .with_jitter(RELOOK_JITTER)
            .with_backoff(Duration::from_secs(60), RELOOK_EVERY),
        move |_ctx| {
            match caught("look again", || {
                super::identify::relook::look_again(&db, clock.now_ms())
            })? {
                Ok(0) => {}
                Ok(offered) => tracing::info!(offered, "albums offered to identification again"),
                // A busy database backs the loop off; the albums stay due.
                Err(error) => return Err(TickError::new(RELOOK_FAILED, error)),
            }
            Ok(Next::Continue)
        },
    )?;
    // DN4 patch: DN_DISABLE_LOUDNESS=1 turns the loudness pass off
    // entirely (large-library hosts that would rather spend the IO and
    // CPU on identification). Measurements already stored stay stored.
    if std::env::var_os("DN_DISABLE_LOUDNESS").is_none() {
        let mut loudness_asked = setup.wakeups.subscribe(super::loudness::WAKEUP);
        loudness_asked.mark_changed();
        supervisor.on_wakeup_blocking(
            LOUDNESS_JOB,
            loudness_asked,
            Schedule::new(LOUDNESS_EVERY)
                .with_initial_delay(LOUDNESS_FIRST)
                .with_jitter(LOUDNESS_JITTER)
                .with_backoff(STORE_BUSY_RETRY, LOUDNESS_BUSY_CAP),
            loudness_tick(
                services.loudness.clone(),
                setup.wakeups.clone(),
                handle.clone(),
            ),
        )?;
    }
    let (db, blobs) = (setup.db.clone(), setup.core.blobs.clone());
    supervisor.one_shot(UNDO_MOVE_JOB, move |ctx| undo_move(db, blobs, ctx))?;
    let publish = services.publishing.clone();
    let retention_db = setup.db.clone();
    let retention_clock = setup.core.clock.clone();
    let mut last_retention_ms: Option<i64> = None;
    supervisor.periodic_blocking(
        PUBLISH_JOB,
        Schedule::new(PUBLISH_MAINTENANCE).with_initial_delay(PUBLISH_MAINTENANCE),
        move |ctx| {
            let outcome = caught("publish maintenance", || publish.publish_tick())?;
            if let Err(error) = outcome {
                return Err(TickError::new(PUBLISH_FAILED, error));
            }
            let now_ms = retention_clock.now_ms();
            let due =
                last_retention_ms.is_none_or(|last| now_ms.saturating_sub(last) >= 86_400_000);
            if due {
                let go_on = || {
                    ctx.heartbeat();
                    !ctx.token().is_cancelled()
                };
                match caught("library operational retention", || {
                    super::retention::prune_operational_history_until(&retention_db, now_ms, &go_on)
                })? {
                    Ok((report, completed)) => {
                        if completed {
                            last_retention_ms = Some(now_ms);
                        }
                        if report.total() > 0 {
                            tracing::info!(
                                publish_journal = report.publish_journal,
                                publish_operations = report.publish_operations,
                                operation_jobs = report.operation_jobs,
                                identification_attempts = report.identification_attempts,
                                expired_metadata_snapshots = report.expired_metadata_snapshots,
                                completed,
                                "pruned closed library operational history"
                            );
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "library operational retention sweep failed");
                    }
                }
            }
            Ok(Next::Continue)
        },
    )?;
    let expiry = services.publishing.clone();
    supervisor.periodic_blocking(
        RECYCLE_EXPIRY_JOB,
        Schedule::new(RECYCLE_EXPIRY)
            .with_initial_delay(RECYCLE_EXPIRY_FIRST)
            .with_jitter(RECYCLE_EXPIRY_JITTER)
            .with_backoff(Duration::from_secs(60), RECYCLE_EXPIRY),
        move |ctx| {
            let go_on = || {
                ctx.heartbeat();
                !ctx.token().is_cancelled()
            };
            match caught("recycle bin expiry", || expiry.recycle_expiry_tick(&go_on))? {
                Ok(_) => Ok(Next::Continue),
                Err(error) => Err(TickError::new(RECYCLE_EXPIRY_FAILED, error)),
            }
        },
    )
}

/// Run `work`, a panic turned into a failed turn: the loop backs off and
/// carries on, as a panicked turn always has.
fn caught<T>(what: &'static str, work: impl FnOnce() -> T) -> Result<T, TickError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .map_err(|_| TickError::new(TICK_PANICKED, format!("{what} panicked")))
}

/// Drive one async turn to completion on this blocking thread. The scan
/// and identify stores are synchronous SQLite, so their turns run on a
/// blocking thread and never stall the async workers that serve requests.
fn drive<F: std::future::Future>(
    handle: &Handle,
    what: &'static str,
    turn: F,
) -> Result<F::Output, TickError> {
    caught(what, || {
        droppedneedle_kernel::db::block_on(handle, what, turn)
    })?
    .map_err(|error| TickError::new(TICK_REFUSED, format!("{what}: {error}")))
}

/// The scan loop's turn: startup recovery once, then every run that is
/// due until none is left, then the album art and lyrics sweeps when a run
/// changed something or a publish asked for them. A cancelled stop ends
/// the run in flight; the next start resumes it.
fn scan_tick(scans: Scans, handle: Handle) -> impl FnMut(&TickCtx) -> TickResult + Send + 'static {
    let mut recovered = false;
    // Album art and the lyrics marks are refreshed once the scans go idle,
    // once at boot, and when a publish asks for it.
    let mut sweeps_due = true;
    let mut sweep_asked = scans.core.wakeups.revision(super::jobs::SWEEP_WAKEUP);
    move |ctx| {
        let stop = ctx.token();
        if !recovered {
            recovered = true;
            if let Err(error) = drive(
                &handle,
                "library_scan_recovery",
                scans.scan_startup_recovery(),
            ) {
                tracing::error!(%error, "scan startup recovery did not run");
            }
        }
        let mut revision = scans.core.wakeups.revision("scan");
        let mut ran_scan = false;
        while !stop.is_cancelled() {
            revision = scans.core.wakeups.revision("scan");
            if !drive(
                &handle,
                "library_scan_tick",
                scans.supervisor_tick_with_shutdown(stop),
            )? {
                break;
            }
            ran_scan = true;
            sweeps_due = true;
            ctx.heartbeat();
        }
        if ran_scan {
            scans.core.wakeups.notify(super::jobs::MANAGEMENT_WAKEUP);
            scans.core.wakeups.notify(super::jobs::REPAIRS_WAKEUP);
            scans.core.wakeups.notify(super::jobs::OPERATIONS_WAKEUP);
        }
        let asked = scans.core.wakeups.revision(super::jobs::SWEEP_WAKEUP);
        if asked != sweep_asked {
            sweep_asked = asked;
            sweeps_due = true;
        }
        if sweeps_due && !stop.is_cancelled() {
            // A sweep of its own: a panic there waits for the next scan and
            // never holds up the runs.
            sweeps_due = match caught("library sweep", || scans.sweep(revision, stop)) {
                Ok(complete) => !complete,
                Err(error) => {
                    tracing::error!(%error, "library sweep panicked; it waits for the next scan");
                    false
                }
            };
        }
        Ok(Next::Continue)
    }
}

impl Scans {
    /// Refresh album art and the lyrics marks, giving way to a stop and to
    /// any scan request (a wakeup past `revision`, or a queued run). True
    /// when both finished; a catalog that cannot be read is logged and
    /// leaves the sweep due.
    fn sweep(&self, revision: u64, stop: &CancellationToken) -> bool {
        let polls = std::cell::Cell::new(0u32);
        let give_way = || {
            polls.set(polls.get().wrapping_add(1));
            stop.is_cancelled()
                || self.core.wakeups.revision("scan") != revision
                || (polls.get().is_multiple_of(32) && !self.coordinator.current().is_empty())
        };
        match self.scan_store.refresh_album_sweeps(&give_way) {
            Ok((artwork, lyrics)) => artwork.complete && lyrics.complete,
            Err(error) => {
                tracing::warn!(%error, "library sweep could not read the catalog");
                false
            }
        }
    }
}

/// The loudness loop's turn: measure what is due, resting between files on
/// the loop's own stop. A busy database is no failure: the turn waits a few
/// seconds, keeps the results it holds and asks for the next turn at once.
fn loudness_tick(
    loudness: super::loudness::Loudness,
    wakeups: super::scan::watcher::WorkWakeups,
    handle: Handle,
) -> impl FnMut(&TickCtx) -> TickResult + Send + 'static {
    let mut sweep = super::loudness::Sweep::default();
    move |ctx| {
        let stop = ctx.token();
        let rest = |wait: Duration| {
            ctx.heartbeat();
            matches!(
                droppedneedle_kernel::db::block_on(
                    &handle,
                    "library_loudness_rest",
                    ctx.sleep(wait)
                ),
                Ok(true)
            )
        };
        let pass = caught("loudness pass", || {
            loudness.pass(
                &mut sweep,
                &super::loudness::PACE,
                &|| stop.is_cancelled(),
                &rest,
            )
        })?;
        match pass {
            Ok(_) => Ok(Next::Continue),
            Err(super::loudness::LoudnessError::Busy(cause)) => {
                tracing::info!(%cause, "loudness measuring waits: the database is busy");
                let jitter =
                    SplitMix64::new(SplitMix64::seed_from_time()).below_duration(STORE_BUSY_RETRY);
                if rest(STORE_BUSY_RETRY + jitter) {
                    wakeups.notify(super::loudness::WAKEUP);
                }
                Ok(Next::Continue)
            }
            Err(error) => Err(TickError::new(LOUDNESS_FAILED, error)),
        }
    }
}

/// The identify loop's turn: drain every due job. A store error backs the
/// loop off; a queued job wakes it at once.
fn identify_tick(
    identification: Identification,
    wakeups: super::scan::watcher::WorkWakeups,
    handle: Handle,
) -> impl FnMut(&TickCtx) -> TickResult + Send + 'static {
    move |ctx| {
        let drain = drive(
            &handle,
            "library_identify_tick",
            identification.identify_drain(ctx.token()),
        )?;
        if drain.attempted > 0 {
            wakeups.notify(super::jobs::MANAGEMENT_WAKEUP);
            wakeups.notify(super::jobs::REPAIRS_WAKEUP);
            wakeups.notify(super::jobs::OPERATIONS_WAKEUP);
        }
        if drain.store_failed {
            return Err(TickError::new(
                IDENTIFY_STORE_FAILED,
                "a store call failed during the drain",
            ));
        }
        Ok(Next::Continue)
    }
}

/// The folder watcher's turn: walk, batch, request on due, then wait the
/// saved poll interval, or 20 times the last quick pass when longer.
struct WatcherTick {
    scans: Scans,
    handle: Handle,
}

impl Tick for WatcherTick {
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        let (scans, handle, stop) = (self.scans.clone(), self.handle.clone(), ctx.token().clone());
        // A walk of a large tree takes a while; the stop does not wait
        // for it.
        let action = tokio::task::spawn_blocking(move || {
            drive(
                &handle,
                "library_watcher_tick",
                scans.watcher_tick_with_shutdown(&stop),
            )
        })
        .await
        .map_err(|error| TickError::new(WATCHER_FAILED, error))??;
        let sleep_secs = match action {
            WatcherAction::Idle { sleep_secs } | WatcherAction::Batching { sleep_secs } => {
                sleep_secs.max(0.0)
            }
            WatcherAction::Due => self
                .scans
                .watcher_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .gap(&self.scans.watcher_settings()),
        };
        ctx.sleep(Duration::from_secs_f64(sleep_secs)).await;
        Ok(Next::Continue)
    }
}

/// Move the undo copies still kept in the database out into the undo
/// folder. Runs at every start; it finds nothing to do once they are out.
/// A busy database puts the move off and it tries again, backing off,
/// until the server stops. Any other failure leaves the rest for the next
/// start. Reads take the copies from the database meanwhile.
async fn undo_move(db: Db, blobs: BlobStore, ctx: TickCtx) -> Result<(), TickError> {
    let stop = ctx.token().clone();
    let ctx = Arc::new(ctx);
    let mut wait = UNDO_MOVE_BUSY_RETRY;
    loop {
        let (db, blobs, ctx, go) = (db.clone(), blobs.clone(), ctx.clone(), stop.clone());
        let moved = tokio::task::spawn_blocking(move || {
            blobs.move_out_of_database(&db, &|| {
                ctx.heartbeat();
                !go.is_cancelled()
            })
        });
        match moved.await {
            Ok(Ok(0)) => {}
            Ok(Ok(moved)) => tracing::info!(moved, "undo copies moved out of the database"),
            Ok(Err(error)) if error.is_interrupted() && !stop.is_cancelled() => {
                tracing::info!(%error, "the database is busy; the move of undo copies tries again");
                let jitter = SplitMix64::new(SplitMix64::seed_from_time()).below_duration(wait);
                tokio::select! {
                    biased;
                    () = stop.cancelled() => return Ok(()),
                    () = tokio::time::sleep(wait + jitter) => {}
                }
                wait = (wait * 2).min(UNDO_MOVE_BUSY_CAP);
                continue;
            }
            Ok(Err(error)) => {
                tracing::warn!(%error, "undo copies left in the database until the next start")
            }
            Err(error) => tracing::warn!(%error, "the move of undo copies panicked"),
        }
        return Ok(());
    }
}
