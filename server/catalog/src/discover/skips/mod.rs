//! Unified strictly private per-user skip learning (`S2-5`).
//!
//! Reads a single user's `media_playback_events` over a 60-day lookback window
//! via the covering partial index `idx_media_playback_events_user_skip` and
//! computes decayed skip scores per library track:
//!
//! - Accidental double-taps (`listened_ms < 1_500`) are ignored.
//! - Explicit Web skips (`ended_by = 'skipped'`) add `+1.0` (`r < 0.25`),
//!   `+0.6` (`0.25..0.50`), or `+0.25` (`0.50..0.70`) based on completion ratio
//!   `r = listened_ms / duration_ms` when `duration_ms > 0`.
//! - Soft Subsonic/Jellyfin early stops (`ended_by = 'stopped'`, non-web client)
//!   add `+0.45` when `listened_ms >= 3_000`, `duration_ms >= 60_000`, and
//!   `r < 0.35`.
//! - Finishing a track (`ended_by = 'finished'`) recovers multiplicatively in
//!   chronological order: `score = (score * 0.35 - 0.85).max(0.0)`.
//! - Scores decay exponentially with a 21-day half-life between events and up
//!   to `now_ms`.
//! - Tracks with final score `>= 1.5` are `rested`; tracks in `0.35..1.5` are
//!   `demoted` with a linear distance penalty up to `+0.06`.
//!
//! Play-count firewall: `media_playback_events` never counts as plays,
//! scrobbles, or listening statistics; this module only steers recommendations.

pub(crate) mod sql;

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_media::playback::events::{PlayClient, PlayEnd};
use rusqlite::Connection;

/// Milliseconds in one 24-hour day.
const MS_PER_DAY: i64 = 86_400_000;
/// Lookback window for skip learning, in days.
pub const LOOKBACK_DAYS: i64 = 60;
/// Lookback window in milliseconds.
pub const LOOKBACK_MS: i64 = LOOKBACK_DAYS * MS_PER_DAY;
/// Exponential decay half-life in days.
pub const HALF_LIFE_DAYS: f32 = 21.0;
/// Minimum playback duration (ms) below which events are treated as accidental double-taps.
pub const MIN_LISTENED_MS: i64 = 1_500;
/// Minimum listened time (ms) for a non-web `stopped` event to count as a soft skip.
pub const SOFT_STOP_MIN_LISTENED_MS: i64 = 3_000;
/// Minimum track length (ms) for a non-web `stopped` event to count as a soft skip.
pub const SOFT_STOP_MIN_DURATION_MS: i64 = 60_000;
/// Final decayed skip score at or above which a track is rested (excluded).
pub const RESTED_THRESHOLD: f32 = 1.5;
/// Final decayed skip score at or above which a track receives a demotion penalty.
pub const DEMOTED_THRESHOLD: f32 = 0.35;
/// Maximum cosine-distance penalty applied to a demoted (non-rested) track.
pub const MAX_DEMOTION_PENALTY: f32 = 0.06;

/// One playback event reduced to the fields skip learning inspects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkipEvent {
    pub local_track_id: String,
    pub ended_at: i64,
    pub ended_by: PlayEnd,
    pub client: PlayClient,
    pub listened_ms: i64,
    pub duration_ms: Option<i64>,
}

/// Strictly private per-user skip state over library tracks.
#[derive(Debug, Clone, Default)]
pub struct SkipProfile {
    /// Tracks with decayed skip score `>= 1.5`, excluded from recommendations.
    pub rested: HashSet<String>,
    /// Tracks with decayed skip score in `0.35..1.5`, mapped to a cosine-distance
    /// penalty in `(0.0..=0.06]`.
    pub demoted: HashMap<String, f32>,
}

impl SkipProfile {
    /// Load `user_id`'s private skip profile as of `now_ms` from `db`.
    ///
    /// # Errors
    ///
    /// Returns a database error if the covering-index scan fails.
    pub async fn load(db: &Db, user_id: &str, now_ms: i64) -> Result<Self, DbError> {
        let user = user_id.to_owned();
        db.read("discover.skips.load", move |conn| {
            Self::load_on(conn, &user, now_ms).map_err(DbError::from)
        })
        .await
    }

    /// Load `user_id`'s private skip profile synchronously on an existing read
    /// connection `conn` (used inside single-snapshot reads).
    pub fn load_on(conn: &Connection, user_id: &str, now_ms: i64) -> rusqlite::Result<Self> {
        let since_ms = now_ms.saturating_sub(LOOKBACK_MS);
        let mut stmt = conn.prepare_cached(sql::USER_SKIP_EVENTS.text())?;
        let rows = stmt
            .query_map(
                rusqlite::params![user_id, since_ms],
                sql::SkipEventRow::read,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let events: Vec<SkipEvent> = rows
            .into_iter()
            .map(|row| SkipEvent {
                local_track_id: row.local_track_id,
                ended_at: row.ended_at.0,
                ended_by: row.ended_by,
                client: row.client,
                listened_ms: row.listened_ms,
                duration_ms: row.duration_ms,
            })
            .collect();
        Ok(compute(&events, now_ms))
    }

    /// Number of library tracks currently rested for this user.
    #[must_use]
    pub fn rested_count(&self) -> u32 {
        u32::try_from(self.rested.len()).unwrap_or(u32::MAX)
    }

    /// Distance penalty (`0.0..=0.06`) for `track_id`, or `0.0` when unaffected.
    #[must_use]
    pub fn penalty(&self, track_id: &str) -> f32 {
        self.demoted.get(track_id).copied().unwrap_or(0.0)
    }

    /// True when `track_id` is rested (`score >= 1.5`) and should be excluded.
    #[must_use]
    pub fn is_rested(&self, track_id: &str) -> bool {
        self.rested.contains(track_id)
    }

    /// Multiplicative weight factor (`0.4..=1.0`) for down-ranking demoted
    /// tracks in weighted lists (e.g. Daily Mixes and Time-of-Day history anchors).
    #[must_use]
    pub fn weight_factor(&self, track_id: &str) -> f64 {
        let penalty = self.penalty(track_id);
        if penalty <= 0.0 {
            1.0
        } else {
            (1.0 - 0.6 * f64::from(penalty / MAX_DEMOTION_PENALTY)).clamp(0.4, 1.0)
        }
    }
}

/// Decay factor over `elapsed_ms` milliseconds using [`HALF_LIFE_DAYS`].
fn decay(elapsed_ms: i64) -> f32 {
    if elapsed_ms <= 0 {
        return 1.0;
    }
    let days = (elapsed_ms as f32) / (MS_PER_DAY as f32);
    0.5_f32.powf(days / HALF_LIFE_DAYS)
}

/// Pure skip-profile computation over `events` as of `now_ms`.
///
/// Events may arrive in any order; they are processed chronologically by
/// `ended_at` so exponential decay and multiplicative finish recovery are
/// order-accurate.
#[must_use]
pub fn compute(events: &[SkipEvent], now_ms: i64) -> SkipProfile {
    let since_ms = now_ms.saturating_sub(LOOKBACK_MS);
    let mut ordered: Vec<&SkipEvent> = events
        .iter()
        .filter(|ev| ev.ended_at >= since_ms && ev.listened_ms >= MIN_LISTENED_MS)
        .collect();
    ordered.sort_by_key(|ev| ev.ended_at);

    // Per-track running state: `(score, last_event_at_ms)`.
    let mut state: HashMap<&str, (f32, i64)> = HashMap::new();
    for ev in ordered {
        let (prev_score, last_at) = state
            .get(ev.local_track_id.as_str())
            .copied()
            .unwrap_or((0.0, ev.ended_at));
        let mut score = prev_score * decay(ev.ended_at.saturating_sub(last_at));

        match ev.ended_by {
            PlayEnd::Skipped => {
                if let Some(dur) = ev.duration_ms.filter(|&d| d > 0) {
                    let r = (ev.listened_ms as f32) / (dur as f32);
                    if r < 0.25 {
                        score += 1.0;
                    } else if r < 0.50 {
                        score += 0.6;
                    } else if r < 0.70 {
                        score += 0.25;
                    }
                } else if ev.listened_ms < 30_000 {
                    score += 0.6;
                }
            }
            PlayEnd::Stopped if ev.client != PlayClient::Web => {
                if ev.listened_ms >= SOFT_STOP_MIN_LISTENED_MS
                    && let Some(dur) = ev.duration_ms.filter(|&d| d >= SOFT_STOP_MIN_DURATION_MS)
                {
                    let r = (ev.listened_ms as f32) / (dur as f32);
                    if r < 0.35 {
                        score += 0.45;
                    }
                }
            }
            PlayEnd::Finished => {
                score = (score * 0.35 - 0.85).max(0.0);
            }
            PlayEnd::Stopped | PlayEnd::Failed | PlayEnd::Unknown => {}
        }

        state.insert(ev.local_track_id.as_str(), (score, ev.ended_at));
    }

    let mut rested = HashSet::new();
    let mut demoted = HashMap::new();
    for (track_id, (score, last_at)) in state {
        let final_score = score * decay(now_ms.saturating_sub(last_at));
        if final_score >= RESTED_THRESHOLD {
            rested.insert(track_id.to_owned());
        } else if final_score >= DEMOTED_THRESHOLD {
            let penalty = ((final_score / RESTED_THRESHOLD) * MAX_DEMOTION_PENALTY)
                .clamp(0.0, MAX_DEMOTION_PENALTY);
            demoted.insert(track_id.to_owned(), penalty);
        }
    }

    SkipProfile { rested, demoted }
}
