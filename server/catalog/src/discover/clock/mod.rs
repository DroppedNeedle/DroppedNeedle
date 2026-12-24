//! Strictly private Listening Clock and Time-of-Day mixes (`S2-5`).
//!
//! Each user's clock reads ONLY their own 365-day `library_play_history`
//! (covering scan on `idx_play_history_user_played_track`) and their own
//! `SkipProfile` (`idx_media_playback_events_user_skip`). Background builds
//! run inside `discover.mixes` and persist `catalog_time_mixes` +
//! `catalog_time_mix_tracks` in the single `ForgetCounts`-checked transaction;
//! [`read_clock_for_user`] is strictly read-only for `GET /api/v3/sound/clock`.

pub mod build;
pub(crate) mod sql;
pub mod store;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_library::sound::{
    AlbumAllow, SoundError, SoundIndex, SoundSearch, SoundViewScope,
};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::discover::feedback::Feedback;
use crate::discover::mixes::{self, EnergyArc};
use crate::discover::models::{TimeMixTrackKind, TimeSlot};
use crate::discover::skips::SkipProfile;
use crate::local::models::LibraryViewKind;
use crate::local::view::LibraryView;
use crate::year::ServerZone;

/// Lookback window for Listening Clock plays, in milliseconds (365 days).
pub const CLOCK_PLAYS_WINDOW_MS: i64 = 365 * 86_400_000;
/// Circular von Mises concentration parameter (`kappa`).
pub const KAPPA: f64 = 2.0;
/// Recency decay half-life in days.
pub const RECENCY_HALF_LIFE_DAYS: f64 = 90.0;
/// Minimum analysed plays in a discrete slot for that slot to be active.
pub const MIN_SLOT_PLAYS: u32 = 10;
/// Minimum distinct analysed tracks in a discrete slot for it to be active.
pub const MIN_SLOT_DISTINCT_TRACKS: usize = 5;
/// Target total analysed plays shown while collecting.
pub const NEEDED_PLAYS: u32 = 20;
/// Minimum active distinct slots needed before Time-of-Day mixes are published.
pub const NEEDED_SLOTS: u8 = 2;
/// Minimum maximum pairwise cosine distance between active slots to leave `Steady`.
pub const MIN_MAX_PAIRWISE_DIST: f32 = 0.025;
/// Per-slot minimum cosine distance to overall centroid (alternative to Jaccard).
pub const MIN_SLOT_CENTROID_DIST: f32 = 0.015;
/// Per-slot maximum top-30 Jaccard overlap with overall centroid (alternative to distance).
pub const MAX_SLOT_JACCARD: f32 = 0.55;
/// Minimum `MapLabelTag` mean score delta (`0..=255`) required to cite a shift tag.
pub const SHIFT_TAG_MIN_DELTA: f64 = 8.0;
/// Target track count for each Time-of-Day mix.
pub const TIME_MIX_TRACKS: usize = 30;

/// Slot-tailored energy arcs (`[Morning, Afternoon, Evening, LateNight]`):
/// rising morning, steady-high afternoon, settling evening, calm late night.
pub const ENERGY_ARCS: [EnergyArc; 4] = [
    EnergyArc {
        start: 0.25,
        peak: 0.75,
        peak_at: 0.75,
        end: 0.65,
    },
    EnergyArc {
        start: 0.60,
        peak: 1.0,
        peak_at: 0.55,
        end: 0.70,
    },
    EnergyArc {
        start: 0.75,
        peak: 0.85,
        peak_at: 0.25,
        end: 0.30,
    },
    EnergyArc {
        start: 0.35,
        peak: 0.45,
        peak_at: 0.30,
        end: 0.10,
    },
];

/// Honest 3-state Listening Clock readiness status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ClockStatus {
    /// Fewer than 2 circadian slots have enough analysed plays yet.
    Collecting {
        analysed_plays: u32,
        needed_plays: u32,
        active_slots: u8,
        needed_slots: u8,
    },
    /// Enough listening exists across slots, but acoustic taste does not shift
    /// meaningfully by time of day.
    Steady {
        analysed_plays: u32,
        active_slots: u8,
    },
    /// At least 2 distinct circadian slots exist with Time-of-Day mixes.
    Ready { shift_summary: Option<String> },
}

/// One track on a Time-of-Day mix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ClockMixTrack {
    pub kind: TimeMixTrackKind,
    pub local_track_id: String,
    pub album_id: String,
    pub title: String,
    pub artist_name: String,
    pub artist_mbid: Option<String>,
    pub album_title: Option<String>,
    pub release_group_mbid: Option<String>,
    pub file_format: Option<String>,
    pub duration_seconds: Option<f64>,
}

/// One populated Time-of-Day mix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ClockTimeMix {
    pub id: String,
    pub slot: TimeSlot,
    pub name: String,
    pub day: String,
    pub top_tags: Vec<String>,
    pub tracks: Vec<ClockMixTrack>,
}

/// Summary of one of the four circadian slots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ClockSlotSummary {
    pub slot: TimeSlot,
    pub play_count: u32,
    pub distinct_tracks: u32,
    pub active: bool,
    pub top_tags: Vec<String>,
    pub mix: Option<ClockTimeMix>,
}

/// Complete private Listening Clock payload for one caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ListeningClock {
    pub status: ClockStatus,
    pub timezone: String,
    pub current_slot: TimeSlot,
    pub hourly_plays: [u32; 24],
    pub slots: Vec<ClockSlotSummary>,
    pub rested_track_count: u32,
}

/// Result of a strictly read-only [`read_clock_for_user`] evaluation.
#[derive(Debug, Clone)]
pub struct ClockReadResult {
    pub clock: ListeningClock,
    /// True when stored `catalog_time_mixes` were missing, stale, or for a
    /// different timezone (and no temporary `?tz=` override was given).
    pub needs_rebuild: bool,
}

/// Whether sound analysis is available with a loaded index for a clock build
/// or read.
#[derive(Clone)]
pub enum ClockSound {
    /// Sound analysis is disabled or no index is loaded yet.
    Off,
    /// Sound analysis is active with this loaded in-memory index.
    Index(Arc<SoundIndex>),
}

impl ClockSound {
    fn as_ref(&self) -> Option<&Arc<SoundIndex>> {
        match self {
            Self::Off => None,
            Self::Index(index) => Some(index),
        }
    }
}

/// One built Time-of-Day mix ready for persistence by `discover.mixes`.
#[derive(Debug, Clone)]
pub(crate) struct BuiltTimeMix {
    pub slot: TimeSlot,
    pub name: String,
    pub top_tags: Vec<String>,
    pub tracks: Vec<ClockMixTrack>,
}

/// Why reading a user's Listening Clock failed.
#[derive(Debug, thiserror::Error)]
pub enum ClockError {
    /// Explicit `?tz=` query parameter was not a valid IANA timezone name.
    #[error("{0}")]
    InvalidTimezone(String),
    /// Database read failure.
    #[error(transparent)]
    Db(#[from] DbError),
    /// Sound index blocking CPU offload failure.
    #[error(transparent)]
    Sound(#[from] SoundError),
}

/// Parse and validate an IANA timezone name (rejecting `is_unknown()` and
/// names longer than 64 bytes).
pub fn parse_timezone(raw: &str) -> Result<(TimeZone, String), String> {
    droppedneedle_library::settings::parse_iana_zone(raw).map_err(str::to_owned)
}

/// Resolve caller's effective timezone: explicit `?tz=` -> stored
/// `user_listening_prefs.timezone` -> server default `ServerZone`.
pub fn resolve_timezone(
    explicit: Option<&str>,
    stored: Option<&str>,
    server: &ServerZone,
) -> Result<(TimeZone, String), String> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return parse_timezone(raw);
    }
    if let Some(raw) = stored.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(parsed) = parse_timezone(raw)
    {
        return Ok(parsed);
    }
    Ok((server.zone().clone(), server.name().to_owned()))
}

/// Local calendar date (`YYYY-MM-DD`) at `now_ms` in `tz`.
pub(crate) fn local_day(now_ms: i64, tz: &TimeZone) -> String {
    Timestamp::from_millisecond(now_ms)
        .map(|ts| ts.to_zoned(tz.clone()).date().to_string())
        .unwrap_or_default()
}

/// Build `user_id`'s Time-of-Day mixes for the `discover.mixes` job. Returns
/// `(effective_timezone_name, local_day, built_mixes)`. When `index` is `None`
/// (sound analysis off) or habits are `Collecting`/`Steady`, returns an empty
/// mix vec so stale stored slots are cleared atomically in `mixes::store::keep`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_for_job(
    db: &Db,
    user_id: &str,
    plays: &[(String, i64)],
    sound: ClockSound,
    skips: &SkipProfile,
    feedback: &Feedback,
    server_zone: &ServerZone,
    now_ms: i64,
) -> Result<(String, String, Vec<BuiltTimeMix>), ClockError> {
    let stored_tz = store::user_timezone(db, user_id).await?;
    let (tz, tz_name) = resolve_timezone(None, stored_tz.as_deref(), server_zone)
        .unwrap_or_else(|_| (server_zone.zone().clone(), server_zone.name().to_owned()));
    let day = local_day(now_ms, &tz);

    let ClockSound::Index(index) = sound else {
        return Ok((tz_name, day, Vec::new()));
    };

    let allow = resolve_allow(db, user_id, SoundViewScope::Mine, Arc::clone(&index)).await?;
    let plays_owned = plays.to_vec();
    let tz_owned = tz.clone();
    let skips_owned = skips.clone();
    let feedback_owned = feedback.clone();
    let user_owned = user_id.to_owned();
    let day_owned = day.clone();
    let index_for_cpu = Arc::clone(&index);
    let selections = SoundSearch::run_cpu(move || {
        let analyzed = build::analyze(
            &plays_owned,
            Some(index_for_cpu.as_ref()),
            &allow,
            &tz_owned,
            now_ms,
        );
        if !matches!(analyzed.status, ClockStatus::Ready { .. }) {
            return Vec::new();
        }
        build::select_candidates(
            &analyzed,
            index_for_cpu.as_ref(),
            &allow,
            &skips_owned,
            &feedback_owned,
            &user_owned,
            &day_owned,
        )
    })
    .await?;
    if selections.is_empty() {
        return Ok((tz_name, day, Vec::new()));
    }

    let all_ids = collect_selection_ids(&selections);
    let hydrated: HashMap<String, crate::discover::sql::MixLibraryTrack> =
        mixes::store::tracks_by_id(db, user_id, &all_ids)
            .await?
            .into_iter()
            .map(|row| (row.id.clone(), row))
            .collect();

    let built = selections
        .iter()
        .filter_map(|sel| build::assemble_slot_mix(sel, &hydrated, Some(index.as_ref()), feedback))
        .collect();
    Ok((tz_name, day, built))
}

/// Strictly read-only Listening Clock evaluation for `GET /api/v3/sound/clock?tz=`.
///
/// Performs ZERO SQLite writes. Uses persisted `catalog_time_mixes` (live-filtered
/// through `SkipProfile`, `Feedback`, and `view`'s `LibraryView`) when fresh and
/// matching the effective timezone, or computes mixes cleanly off Tokio workers
/// and reports `needs_rebuild = true` when background persistence should refresh.
pub async fn read_clock_for_user(
    db: &Db,
    view: &LibraryView,
    sound: ClockSound,
    server_zone: &ServerZone,
    explicit_tz: Option<&str>,
    now_ms: i64,
) -> Result<ClockReadResult, ClockError> {
    let user_id = view.user_id();
    let stored_tz = store::user_timezone(db, user_id).await?;
    let (tz, tz_name) = resolve_timezone(explicit_tz, stored_tz.as_deref(), server_zone)
        .map_err(ClockError::InvalidTimezone)?;
    let day = local_day(now_ms, &tz);

    let since_ms = now_ms.saturating_sub(CLOCK_PLAYS_WINDOW_MS);
    let plays = store::user_plays(db, user_id, since_ms).await?;
    let skips = SkipProfile::load(db, user_id, now_ms).await?;
    let feedback = Feedback::load(db, user_id, now_ms).await?;

    let scope = if view.kind() == LibraryViewKind::Server {
        SoundViewScope::Server
    } else {
        SoundViewScope::Mine
    };
    let allow = match sound.as_ref() {
        Some(idx) => resolve_allow(db, user_id, scope, Arc::clone(idx)).await?,
        None => AlbumAllow::Empty,
    };

    let sound_for_analyze = sound.clone();
    let allow_for_analyze = allow.clone();
    let tz_for_analyze = tz.clone();
    let mut analyzed = SoundSearch::run_cpu(move || {
        build::analyze(
            &plays,
            sound_for_analyze.as_ref().map(Arc::as_ref),
            &allow_for_analyze,
            &tz_for_analyze,
            now_ms,
        )
    })
    .await?;
    let stored = store::kept_for_view(db, view).await?;
    let has_explicit_tz = explicit_tz.is_some_and(|raw| !raw.trim().is_empty());

    let needs_rebuild = match (&analyzed.status, sound.as_ref()) {
        (ClockStatus::Ready { .. }, Some(idx)) => {
            let expected_slots: HashSet<TimeSlot> =
                analyzed.distinct_slots.iter().copied().collect();
            let stored_slots: HashSet<TimeSlot> = stored.iter().map(|s| s.mix.slot).collect();
            let stored_fresh = !stored.is_empty()
                && stored_slots == expected_slots
                && stored
                    .iter()
                    .all(|s| s.mix.day == day && s.timezone == tz_name);

            if stored_fresh {
                for kept in stored {
                    let mut mix = kept.mix;
                    mix.tracks.retain(|track| {
                        !skips.is_rested(&track.local_track_id)
                            && !feedback.hides_album(
                                track.release_group_mbid.as_deref(),
                                track.artist_mbid.as_deref(),
                            )
                    });
                    if let Some(slot_summary) = analyzed.slots.get_mut(build::slot_index(mix.slot))
                    {
                        slot_summary.mix = Some(mix);
                    }
                }
                false
            } else {
                let idx_for_cpu = Arc::clone(idx);
                let skips_for_cpu = skips.clone();
                let feedback_for_cpu = feedback.clone();
                let user_owned = user_id.to_owned();
                let day_owned = day.clone();
                let (returned_analyzed, selections) = SoundSearch::run_cpu(move || {
                    let selections = build::select_candidates(
                        &analyzed,
                        idx_for_cpu.as_ref(),
                        &allow,
                        &skips_for_cpu,
                        &feedback_for_cpu,
                        &user_owned,
                        &day_owned,
                    );
                    (analyzed, selections)
                })
                .await?;
                analyzed = returned_analyzed;
                let all_ids = collect_selection_ids(&selections);
                let hydrated: HashMap<String, crate::discover::sql::MixLibraryTrack> =
                    mixes::store::tracks_by_id_in_view(db, view, &all_ids)
                        .await?
                        .into_iter()
                        .map(|row| (row.id.clone(), row))
                        .collect();
                for sel in &selections {
                    if let Some(built) =
                        build::assemble_slot_mix(sel, &hydrated, Some(idx.as_ref()), &feedback)
                    {
                        let slot_idx = build::slot_index(built.slot);
                        if let Some(slot_summary) = analyzed.slots.get_mut(slot_idx) {
                            slot_summary.mix = Some(ClockTimeMix {
                                id: store::time_mix_id(user_id, built.slot),
                                slot: built.slot,
                                name: built.name,
                                day: day.clone(),
                                top_tags: built.top_tags,
                                tracks: built.tracks,
                            });
                        }
                    }
                }
                !has_explicit_tz
            }
        }
        _ => !stored.is_empty() && !has_explicit_tz,
    };

    Ok(ClockReadResult {
        clock: ListeningClock {
            status: analyzed.status,
            timezone: tz_name,
            current_slot: analyzed.current_slot,
            hourly_plays: analyzed.hourly_plays,
            slots: analyzed.slots,
            rested_track_count: skips.rested_count(),
        },
        needs_rebuild,
    })
}

fn collect_selection_ids(selections: &[build::SlotSelection]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for sel in selections {
        for id in sel.history_ids.iter().chain(sel.sound_ids.iter()) {
            if seen.insert(id.as_str()) {
                out.push(id.clone());
            }
        }
    }
    out
}

async fn resolve_allow(
    db: &Db,
    user_id: &str,
    scope: SoundViewScope,
    index: Arc<SoundIndex>,
) -> Result<AlbumAllow, DbError> {
    let user = user_id.to_owned();
    db.read("discover.clock.allow", move |conn| {
        AlbumAllow::resolve_for_user_id_on(conn, &user, scope, &index).map_err(DbError::from)
    })
    .await
}
