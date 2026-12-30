//! Watchdog and retry timing.
//!
//! The poll loop watches real byte progress: an actively-transferring
//! batch that stops moving trips the stall timeout, a batch stuck in the
//! peer's remote queue gives way to the next copy after the preferred-
//! quality wait or trips the (more generous) queued timeout, and a
//! fresh enqueue that never materializes a transfer fails over fast
//! instead of sitting out the full queued window. The 6-hour ceiling is
//! an absolute backstop the minutes-scale watchdogs normally beat.
//!
//! This module is pure evaluation plus retry math; the sleeping poll loop
//! that drives it belongs to the runtime wiring.

use crate::dispatch::DispatchOrigin;
use crate::reason::Reason;
use droppedneedle_kernel::runtime_config::sections::DownloadPolicy;

/// Failure outcomes that stop after a single automatic retry instead of
/// running the full backoff ladder. `Reason::WeakMatch` is excluded because
/// it holds files for review rather than refusing a source.
pub const CAPPED_RETRY_OUTCOMES: [Reason; 4] = [
    Reason::NoSource,
    Reason::NothingAllowed,
    Reason::TrackNotFound,
    Reason::AlbumReleasesExhausted,
];

/// One poll's progress sample.
#[derive(Debug, Clone)]
pub struct PollSample {
    /// Seconds since the loop started.
    pub elapsed_seconds: f64,
    /// Seconds since any transfer moved bytes.
    pub idle_seconds: f64,
    /// At least one transfer is actively moving bytes.
    pub has_active_transfer: bool,
    /// Bytes downloaded so far across the batch.
    pub downloaded_bytes: u64,
    /// True once every transfer reached a client-terminal state.
    pub all_terminal: bool,
    /// True when every terminal transfer succeeded.
    pub all_succeeded: bool,
    /// Seconds since enqueue with zero client-side transfer records.
    pub materialize_wait_seconds: f64,
}

/// Watchdog verdict for one sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchdogOutcome {
    /// Keep polling.
    Continue,
    /// Every transfer terminal and succeeded.
    Completed,
    /// Every transfer terminal, at least one failed.
    Terminal,
    /// An active transfer stopped making progress.
    Stalled,
    /// Queued at the peer with nothing downloaded past the preferred-
    /// quality wait, while another copy is left to try.
    GiveWay,
    /// Stuck in the peer's remote upload queue too long.
    QueuedTimeout,
    /// No transfer record materialized after enqueue.
    MaterializeTimeout,
    /// Hit the absolute poll ceiling.
    Deadline,
}

/// Watchdog timing. Defaults are the production values.
#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    /// Idle-with-active-transfer limit (default 30 minutes).
    pub stall_timeout_seconds: f64,
    /// Idle-in-remote-queue limit (default 2 hours, more generous than the
    /// stall timeout because remote queues move slowly).
    pub queued_timeout_seconds: f64,
    /// Zero-byte wait in a peer's queue before another copy is tried
    /// (default 15 minutes).
    pub preferred_quality_wait_seconds: f64,
    /// Absolute poll-loop ceiling (default 6 hours).
    pub deadline_seconds: f64,
    /// Fresh-enqueue materialization limit (default 90 seconds).
    pub materialize_seconds: f64,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            stall_timeout_seconds: 30.0 * 60.0,
            queued_timeout_seconds: 120.0 * 60.0,
            preferred_quality_wait_seconds: 15.0 * 60.0,
            deadline_seconds: 6.0 * 3600.0,
            materialize_seconds: 90.0,
        }
    }
}

/// Byte-progress watchdog evaluator.
#[derive(Debug, Clone)]
pub struct Watchdog {
    config: WatchdogConfig,
}

impl Watchdog {
    /// Build an evaluator from explicit timing.
    pub fn new(config: WatchdogConfig) -> Self {
        Self { config }
    }

    /// Judge one poll sample, in this order:
    /// terminal states first, then the ceiling, then the materialize
    /// fast-fail, then stall versus queued off real byte progress.
    pub fn evaluate(&self, sample: &PollSample) -> WatchdogOutcome {
        self.evaluate_with(sample, None)
    }

    /// [`Self::evaluate`] for an attempt that may give way to the task's
    /// next copy (one on a Soulseek peer that nobody picked by hand, with
    /// another attempt left), `give_way_waited` seconds into its
    /// preferred-quality wait. Still queued with nothing downloaded once
    /// the wait is over, it gives way before the queued timeout.
    pub fn evaluate_with(
        &self,
        sample: &PollSample,
        give_way_waited: Option<f64>,
    ) -> WatchdogOutcome {
        if sample.all_terminal {
            return if sample.all_succeeded {
                WatchdogOutcome::Completed
            } else {
                WatchdogOutcome::Terminal
            };
        }
        if sample.elapsed_seconds >= self.config.deadline_seconds {
            return WatchdogOutcome::Deadline;
        }
        if sample.downloaded_bytes == 0
            && !sample.has_active_transfer
            && sample.materialize_wait_seconds >= self.config.materialize_seconds
            && sample.elapsed_seconds < self.config.queued_timeout_seconds
        {
            return WatchdogOutcome::MaterializeTimeout;
        }
        if give_way_waited
            .is_some_and(|waited| waited >= self.config.preferred_quality_wait_seconds)
            && sample.downloaded_bytes == 0
            && !sample.has_active_transfer
        {
            return WatchdogOutcome::GiveWay;
        }
        if sample.has_active_transfer || sample.downloaded_bytes > 0 {
            if sample.idle_seconds >= self.config.stall_timeout_seconds {
                return WatchdogOutcome::Stalled;
            }
        } else if sample.idle_seconds >= self.config.queued_timeout_seconds {
            return WatchdogOutcome::QueuedTimeout;
        }
        WatchdogOutcome::Continue
    }
}

/// Auto-retry timing: per-task exponential backoff, base times two to the
/// retry count, capped at 24 hours. Defaults are base 15 minutes, max 6
/// attempts, giving the ladder 15, 30, 60, 120, 240, 480.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Master switch.
    pub enabled: bool,
    /// Retry ceiling per task.
    pub max_attempts: u32,
    /// Backoff base in minutes.
    pub base_interval_minutes: f64,
    /// Backoff cap in seconds.
    pub cap_seconds: f64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            max_attempts: 6,
            base_interval_minutes: 15.0,
            cap_seconds: 86_400.0,
        }
    }
}

impl RetryPolicy {
    /// The retry policy the download-policy section sets.
    pub fn from_policy(policy: &DownloadPolicy) -> Self {
        Self {
            enabled: policy.auto_retry_enabled,
            max_attempts: crate::settings::clamp_u32(policy.auto_retry_max_attempts),
            base_interval_minutes: policy.auto_retry_base_interval_minutes.max(0) as f64,
            cap_seconds: 86_400.0,
        }
    }

    /// Configured max attempts (0 when auto-retry is off).
    /// Use this as the coarse SQL pre-filter ceiling; per-task decisions must
    /// use [`Self::effective_max_attempts`].
    pub fn auto_retry_max(&self) -> u32 {
        if self.enabled { self.max_attempts } else { 0 }
    }

    /// Effective auto-retry ceiling for one task given its outcome and origin.
    /// Upgrades never auto-retry; `Wanted` dispatches and unavailable-source
    /// outcomes cap at one retry (or zero when the configured ceiling is zero).
    pub fn effective_max_attempts(&self, outcome: Option<Reason>, origin: DispatchOrigin) -> u32 {
        if !self.enabled || origin == DispatchOrigin::Upgrade {
            return 0;
        }
        if origin == DispatchOrigin::Wanted
            || outcome.is_some_and(|reason| CAPPED_RETRY_OUTCOMES.contains(&reason))
        {
            return self.max_attempts.min(1);
        }
        self.max_attempts
    }

    /// Backoff for a task that already retried `retry_count` times.
    pub fn backoff_seconds(&self, retry_count: u32) -> f64 {
        let grown = self.base_interval_minutes * 60.0 * 2_f64.powi(retry_count.min(20) as i32);
        grown.min(self.cap_seconds)
    }

    /// The full backoff ladder in minutes, so the UI's "retry scheduled"
    /// line matches when the sweep actually fires.
    pub fn ladder_minutes(&self) -> Vec<i64> {
        (0..self.auto_retry_max())
            .map(|n| (self.backoff_seconds(n) / 60.0).round() as i64)
            .collect()
    }

    /// Unix time the next auto-retry is due, or `None` when the task will
    /// not auto-retry (off, at effective ceiling, upgrade, or already
    /// terminal-complete). `anchor` is the task's terminal time
    /// (`completed_at`/`updated_at`).
    pub fn next_retry_at(
        &self,
        retry_count: u32,
        anchor: f64,
        status: &str,
        outcome: Option<Reason>,
        origin: DispatchOrigin,
    ) -> Option<f64> {
        if retry_count >= self.effective_max_attempts(outcome, origin) {
            return None;
        }
        if !matches!(status, "failed" | "partial") {
            return None;
        }
        Some(anchor + self.backoff_seconds(retry_count))
    }
}
