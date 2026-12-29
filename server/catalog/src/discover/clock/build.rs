//! Pure circadian Listening Clock computation and Time-of-Day mix assembly.
//!
//! Maps a single user's 365-day play history through DST-aware `jiff` local
//! hours into 24 hourly bins and 4 circadian `TimeSlot`s using a circular von
//! Mises kernel (`kappa = 2.0`) weighted by 90-day exponential recency decay,
//! enforces the 3-state `ClockStatus` gate (`Collecting` -> `Steady` ->
//! `Ready`), computes honest `MapLabelTag` shift summaries, and assembles
//! skip-filtered, energy-arc-ordered 30-track Time-of-Day mixes.

use std::collections::{HashMap, HashSet};

use droppedneedle_library::sound::search::title_key;
use droppedneedle_library::sound::{
    AlbumAllow, EMBEDDING, MapLabelTag, SoundIndex, SoundTrack, TagStats, dot200,
};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::{
    BuiltTimeMix, ClockMixTrack, ClockSlotSummary, ClockStatus, ENERGY_ARCS, KAPPA,
    MAX_SLOT_JACCARD, MIN_MAX_PAIRWISE_DIST, MIN_SLOT_CENTROID_DIST, MIN_SLOT_DISTINCT_TRACKS,
    MIN_SLOT_PLAYS, NEEDED_PLAYS, NEEDED_SLOTS, RECENCY_HALF_LIFE_DAYS, SHIFT_TAG_MIN_DELTA,
    TIME_MIX_TRACKS,
};
use crate::discover::feedback::Feedback;
use crate::discover::mixes::build::{break_artist_runs, order_by_energy_arc};
use crate::discover::mixes::{PER_ARTIST, WINDOW, lean_of, loudness_of};
use crate::discover::models::{TimeMixTrackKind, TimeSlot};
use crate::discover::page::build::daily_shuffler;
use crate::discover::skips::SkipProfile;
use crate::discover::sql as discover_sql;

/// Milliseconds in one 24-hour day.
const MS_PER_DAY_F64: f64 = 86_400_000.0;
/// Maximum `MapLabelTag` labels persisted on each slot summary / mix card.
const SLOT_TOP_TAGS: usize = 3;
/// Number of top neighbours compared for the Jaccard overlap distinctiveness check.
const JACCARD_TOP_N: usize = 30;
/// Target share of history anchors in a 30-track Time-of-Day mix.
const HISTORY_TARGET: usize = 15;

/// Every circadian slot in canonical day order.
pub const ALL_SLOTS: [TimeSlot; 4] = [
    TimeSlot::Morning,
    TimeSlot::Afternoon,
    TimeSlot::Evening,
    TimeSlot::LateNight,
];

/// Dense index `0..4` matching [`ALL_SLOTS`].
#[must_use]
pub const fn slot_index(slot: TimeSlot) -> usize {
    match slot {
        TimeSlot::Morning => 0,
        TimeSlot::Afternoon => 1,
        TimeSlot::Evening => 2,
        TimeSlot::LateNight => 3,
    }
}

/// Discrete circadian slot for local hour `0..24`:
/// Morning `[5..11)`, Afternoon `[11..17)`, Evening `[17..22)`, LateNight `[22..5)`.
#[must_use]
pub const fn slot_of_hour(hour: u8) -> TimeSlot {
    match hour {
        5..=10 => TimeSlot::Morning,
        11..=16 => TimeSlot::Afternoon,
        17..=21 => TimeSlot::Evening,
        _ => TimeSlot::LateNight,
    }
}

/// Von Mises center hour (in `0.0..24.0`) for `slot`.
#[must_use]
pub const fn center_hour(slot: TimeSlot) -> f64 {
    match slot {
        TimeSlot::Morning => 8.0,
        TimeSlot::Afternoon => 14.0,
        TimeSlot::Evening => 19.5,
        TimeSlot::LateNight => 1.5,
    }
}

/// Display name for a Time-of-Day mix (also used by `DiscoverList::TimeMix`).
#[must_use]
pub const fn mix_name(slot: TimeSlot) -> &'static str {
    match slot {
        TimeSlot::Morning => "Morning Mix",
        TimeSlot::Afternoon => "Afternoon Mix",
        TimeSlot::Evening => "Evening Mix",
        TimeSlot::LateNight => "Late Night Mix",
    }
}

/// Plural slot phrase for `shift_summary`.
const fn slot_phrase(slot: TimeSlot) -> &'static str {
    match slot {
        TimeSlot::Morning => "mornings",
        TimeSlot::Afternoon => "afternoons",
        TimeSlot::Evening => "evenings",
        TimeSlot::LateNight => "late nights",
    }
}

/// Per-slot intermediate analysis kept for mix building after status evaluation.
pub(crate) struct AnalyzedClock {
    pub status: ClockStatus,
    pub current_slot: TimeSlot,
    pub hourly_plays: [u32; 24],
    pub slots: Vec<ClockSlotSummary>,
    pub distinct_slots: Vec<TimeSlot>,
    /// Per-slot von Mises + recency weighted members (for `SoundIndex::near_in`).
    pub slot_members: [Vec<(String, f64)>; 4],
    /// Per-slot tracks actually played during that discrete slot, with weight.
    pub history_candidates: [Vec<(String, f64)>; 4],
}

/// Sublinear repeat dampening (`1 + ln(w)` for `w > 1`) so one track played
/// dozens of times on repeat cannot hijack a circadian or seasonal centroid.
#[inline]
pub(super) fn dampen_weight(raw: f64) -> f64 {
    if raw <= 1.0 {
        raw.max(0.0)
    } else {
        1.0 + raw.ln()
    }
}

/// Analyze a user's 365-day plays through `tz` against `index` (filtered by
/// `allow`), producing the 24-hour wheel, 3-state `ClockStatus`, shift summary,
/// and per-slot candidate pools.
pub(crate) fn analyze(
    plays: &[(String, i64)],
    index: Option<&SoundIndex>,
    allow: &AlbumAllow,
    tz: &TimeZone,
    now_ms: i64,
) -> AnalyzedClock {
    let mut hourly_plays = [0u32; 24];
    let mut total_analysed_plays = 0u32;

    let mut slot_raw_plays = [0u32; 4];
    let mut slot_distinct: [HashSet<&str>; 4] = std::array::from_fn(|_| HashSet::new());
    let mut slot_vecs: [Vec<f64>; 4] = std::array::from_fn(|_| vec![0.0; EMBEDDING]);
    let mut slot_weight_sum = [0.0f64; 4];
    let mut slot_tag_sum = [[0.0f64; MapLabelTag::ALL.len()]; 4];
    let mut slot_raw_weights: [HashMap<&str, f64>; 4] = std::array::from_fn(|_| HashMap::new());
    let mut hard_track_weights: [HashMap<&str, f64>; 4] = std::array::from_fn(|_| HashMap::new());

    let mut overall_vec = vec![0.0f64; EMBEDDING];
    let mut overall_raw_weights: HashMap<&str, f64> = HashMap::new();
    let window_start = now_ms.saturating_sub(super::CLOCK_PLAYS_WINDOW_MS);

    for (track_id, played_at_ms) in plays {
        if *played_at_ms < window_start {
            continue;
        }
        let Ok(ts) = Timestamp::from_millisecond(*played_at_ms) else {
            continue;
        };
        let Some(index) = index else {
            continue;
        };
        let Some(track) = index.track(track_id) else {
            continue;
        };
        if !allow.allows(track.album_idx) {
            continue;
        }
        if index.track_vector(track_id).is_none() || index.track_raw_tags(track_id).is_none() {
            continue;
        }

        let zoned = ts.to_zoned(tz.clone());
        let hour = u8::try_from(zoned.hour()).unwrap_or(0).min(23);
        hourly_plays[usize::from(hour)] = hourly_plays[usize::from(hour)].saturating_add(1);

        total_analysed_plays = total_analysed_plays.saturating_add(1);
        let hard_slot = slot_of_hour(hour);
        let hard_idx = slot_index(hard_slot);
        slot_raw_plays[hard_idx] = slot_raw_plays[hard_idx].saturating_add(1);
        slot_distinct[hard_idx].insert(track_id.as_str());

        let age_days = ((now_ms.saturating_sub(*played_at_ms)).max(0) as f64) / MS_PER_DAY_F64;
        let recency = 0.5_f64.powf(age_days / RECENCY_HALF_LIFE_DAYS);

        *overall_raw_weights.entry(track_id.as_str()).or_default() += recency;
        *hard_track_weights[hard_idx]
            .entry(track_id.as_str())
            .or_default() += recency;

        let frac_hour =
            f64::from(hour) + f64::from(zoned.minute()) / 60.0 + f64::from(zoned.second()) / 3600.0;
        let theta = frac_hour * std::f64::consts::TAU / 24.0;

        for (s_idx, &slot) in ALL_SLOTS.iter().enumerate() {
            let center = center_hour(slot) * std::f64::consts::TAU / 24.0;
            let vm = (KAPPA * (theta - center).cos()).exp();
            let w = vm * recency;
            *slot_raw_weights[s_idx]
                .entry(track_id.as_str())
                .or_default() += w;
        }
    }

    // Aggregate per-track centroids and tag profiles using sublinear repeat
    // dampening (`1 + ln(w)`) so binge-repeating one track never dominates a slot.
    let mut overall_weights: HashMap<&str, f64> = HashMap::with_capacity(overall_raw_weights.len());
    let mut slot_track_weights: [HashMap<&str, f64>; 4] = std::array::from_fn(|_| HashMap::new());
    if let Some(index) = index {
        for (&track_id, &raw_w) in &overall_raw_weights {
            let w = dampen_weight(raw_w);
            overall_weights.insert(track_id, w);
            if let Some(vec) = index.track_vector(track_id) {
                for (sum, &val) in overall_vec.iter_mut().zip(vec.iter()) {
                    *sum += w * f64::from(val);
                }
            }
        }
        for s_idx in 0..4 {
            for (&track_id, &raw_w) in &slot_raw_weights[s_idx] {
                let w = dampen_weight(raw_w);
                slot_track_weights[s_idx].insert(track_id, w);
                slot_weight_sum[s_idx] += w;
                if let Some(vec) = index.track_vector(track_id) {
                    for (sum, &val) in slot_vecs[s_idx].iter_mut().zip(vec.iter()) {
                        *sum += w * f64::from(val);
                    }
                }
                if let Some(raw_tags) = index.track_raw_tags(track_id) {
                    for (t_idx, &tag) in MapLabelTag::ALL.iter().enumerate() {
                        slot_tag_sum[s_idx][t_idx] += w * f64::from(tag.raw_score(raw_tags));
                    }
                }
            }
        }
    }

    let current_slot = Timestamp::from_millisecond(now_ms)
        .map(|ts| {
            let hour = u8::try_from(ts.to_zoned(tz.clone()).hour())
                .unwrap_or(0)
                .min(23);
            slot_of_hour(hour)
        })
        .unwrap_or(TimeSlot::Morning);

    let overall_unit = normalize(&overall_vec);
    let slot_units: [Option<Vec<f32>>; 4] = std::array::from_fn(|i| normalize(&slot_vecs[i]));
    let tag_stats = index.map(SoundIndex::tag_stats);

    let mut active_slots = Vec::new();
    let mut slot_top_tags: [Vec<String>; 4] = std::array::from_fn(|_| Vec::new());
    for (i, &slot) in ALL_SLOTS.iter().enumerate() {
        let is_active = slot_raw_plays[i] >= MIN_SLOT_PLAYS
            && slot_distinct[i].len() >= MIN_SLOT_DISTINCT_TRACKS
            && slot_units[i].is_some();
        if is_active {
            active_slots.push(slot);
        }
        if slot_weight_sum[i] > 0.0 && slot_raw_plays[i] > 0 {
            slot_top_tags[i] = top_slot_tags(&slot_tag_sum[i], slot_weight_sum[i], tag_stats);
        }
    }

    let mut distinct_slots = Vec::new();
    let status = if active_slots.len() < usize::from(NEEDED_SLOTS) {
        ClockStatus::Collecting {
            analysed_plays: total_analysed_plays,
            needed_plays: NEEDED_PLAYS,
            active_slots: u8::try_from(active_slots.len()).unwrap_or(u8::MAX),
            needed_slots: NEEDED_SLOTS,
        }
    } else {
        // Compute maximum pairwise cosine distance among active slots.
        let mut max_pair_dist = 0.0f32;
        for a in 0..active_slots.len() {
            for b in (a + 1)..active_slots.len() {
                let ia = slot_index(active_slots[a]);
                let ib = slot_index(active_slots[b]);
                if let (Some(va), Some(vb)) = (slot_units[ia].as_deref(), slot_units[ib].as_deref())
                {
                    let d = cosine_dist(va, vb);
                    if d > max_pair_dist {
                        max_pair_dist = d;
                    }
                }
            }
        }

        if max_pair_dist < MIN_MAX_PAIRWISE_DIST {
            ClockStatus::Steady {
                analysed_plays: total_analysed_plays,
                active_slots: u8::try_from(active_slots.len()).unwrap_or(u8::MAX),
            }
        } else {
            // Lazy overall top-30 only computed if any active slot falls below
            // MIN_SLOT_CENTROID_DIST and needs the Jaccard overlap check.
            let mut overall_top: Option<HashSet<String>> = None;
            let overall_members: Vec<(String, f64)> = overall_weights
                .iter()
                .map(|(&id, &w)| (id.to_owned(), w))
                .collect();

            for &slot in &active_slots {
                let idx = slot_index(slot);
                let dist_to_overall = match (slot_units[idx].as_deref(), overall_unit.as_deref()) {
                    (Some(sv), Some(ov)) => cosine_dist(sv, ov),
                    _ => 0.0,
                };
                let passes = if dist_to_overall >= MIN_SLOT_CENTROID_DIST {
                    true
                } else if let Some(sound_index) = index {
                    let base = overall_top.get_or_insert_with(|| {
                        top_neighbour_ids(sound_index, &overall_members, allow)
                    });
                    let members: Vec<(String, f64)> = slot_track_weights[idx]
                        .iter()
                        .map(|(&id, &w)| (id.to_owned(), w))
                        .collect();
                    let slot_top = top_neighbour_ids(sound_index, &members, allow);
                    jaccard(&slot_top, base) < MAX_SLOT_JACCARD
                } else {
                    false
                };
                if passes {
                    distinct_slots.push(slot);
                }
            }

            if distinct_slots.len() < usize::from(NEEDED_SLOTS) {
                ClockStatus::Steady {
                    analysed_plays: total_analysed_plays,
                    active_slots: u8::try_from(active_slots.len()).unwrap_or(u8::MAX),
                }
            } else {
                let shift_summary = compute_shift_summary(
                    &distinct_slots,
                    &slot_units,
                    &slot_tag_sum,
                    &slot_weight_sum,
                    tag_stats,
                );
                ClockStatus::Ready { shift_summary }
            }
        }
    };

    let slots = ALL_SLOTS
        .iter()
        .enumerate()
        .map(|(i, &slot)| ClockSlotSummary {
            slot,
            play_count: slot_raw_plays[i],
            distinct_tracks: u32::try_from(slot_distinct[i].len()).unwrap_or(u32::MAX),
            active: distinct_slots.contains(&slot),
            top_tags: slot_top_tags[i].clone(),
            mix: None,
        })
        .collect();

    let slot_members = std::array::from_fn(|i| {
        let mut list: Vec<(String, f64)> = slot_track_weights[i]
            .iter()
            .map(|(&id, &w)| (id.to_owned(), w))
            .collect();
        list.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        list
    });

    let history_candidates = std::array::from_fn(|i| {
        let mut list: Vec<(String, f64)> = hard_track_weights[i]
            .iter()
            .map(|(&id, _)| {
                let w = slot_track_weights[i].get(id).copied().unwrap_or(0.0);
                (id.to_owned(), w)
            })
            .collect();
        list.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        list
    });

    AnalyzedClock {
        status,
        current_slot,
        hourly_plays,
        slots,
        distinct_slots,
        slot_members,
        history_candidates,
    }
}

/// Select history + sound neighbour track IDs per distinct slot, ready for a
/// single batched SQLite metadata lookup (`mixes::store::tracks_by_id`).
pub(crate) struct SlotSelection {
    pub slot: TimeSlot,
    pub top_tags: Vec<String>,
    pub history_ids: Vec<String>,
    pub sound_ids: Vec<String>,
}

/// Pick candidate history anchors and `SoundIndex::near_in` sound neighbours
/// for each distinct slot (skip-filtered & feedback-artist-filtered).
pub(crate) fn select_candidates(
    analyzed: &AnalyzedClock,
    index: &SoundIndex,
    allow: &AlbumAllow,
    skips: &SkipProfile,
    feedback: &Feedback,
    user_id: &str,
    day: &str,
) -> Vec<SlotSelection> {
    analyzed
        .distinct_slots
        .iter()
        .map(|&slot| {
            let idx = slot_index(slot);
            let top_tags = analyzed
                .slots
                .get(idx)
                .map(|s| s.top_tags.clone())
                .unwrap_or_default();

            // History anchors: played in this discrete slot, not rested,
            // clean tracks shuffled in the top window while skip-demoted tracks
            // stay strictly after clean tracks so shuffling never wipes penalties.
            let (mut clean_history, mut demoted_history): (Vec<_>, Vec<_>) = analyzed
                .history_candidates[idx]
                .iter()
                .filter(|(id, _)| !skips.is_rested(id))
                .map(|(id, w)| (id.clone(), *w * skips.weight_factor(id)))
                .partition(|(id, _)| skips.penalty(id) <= 0.0);
            clean_history.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            demoted_history.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let h_window = (HISTORY_TARGET * WINDOW).min(clean_history.len());
            daily_shuffler(day, &[user_id, slot.as_str(), "time-history"])
                .shuffle(&mut clean_history[..h_window]);
            clean_history.extend(demoted_history);
            let history_ids: Vec<String> = clean_history
                .into_iter()
                .take(TIME_MIX_TRACKS * 2)
                .map(|(id, _)| id)
                .collect();

            // Sound neighbours via `SoundIndex::near_in`, excluding rested and
            // hidden artists; partition clean vs skip-demoted so shuffling only
            // touches non-demoted tracks and never promotes skipped tracks.
            let skip_fn = |track: &SoundTrack| {
                skips.is_rested(&track.track_id)
                    || feedback.hides_artist(index.track_artist_mbid(track))
            };
            let neighbours = index
                .near_in(
                    &analyzed.slot_members[idx],
                    allow,
                    TIME_MIX_TRACKS * 4,
                    &skip_fn,
                )
                .unwrap_or_default();
            let (mut clean_neighbours, mut demoted_neighbours): (Vec<_>, Vec<_>) = neighbours
                .into_iter()
                .partition(|n| skips.penalty(&n.track_id) <= 0.0);
            clean_neighbours.sort_by(|a, b| {
                a.distance
                    .total_cmp(&b.distance)
                    .then_with(|| a.track_id.cmp(&b.track_id))
            });
            demoted_neighbours.sort_by(|a, b| {
                let da = a.distance + skips.penalty(&a.track_id);
                let db = b.distance + skips.penalty(&b.track_id);
                da.total_cmp(&db).then_with(|| a.track_id.cmp(&b.track_id))
            });
            let s_window = (TIME_MIX_TRACKS * WINDOW).min(clean_neighbours.len());
            daily_shuffler(day, &[user_id, slot.as_str(), "time-sound"])
                .shuffle(&mut clean_neighbours[..s_window]);
            clean_neighbours.extend(demoted_neighbours);
            let sound_ids: Vec<String> = clean_neighbours
                .into_iter()
                .take(TIME_MIX_TRACKS * 2)
                .map(|n| n.track_id)
                .collect();

            SlotSelection {
                slot,
                top_tags,
                history_ids,
                sound_ids,
            }
        })
        .collect()
}

struct OrderedItem {
    track: ClockMixTrack,
    loudness: Option<f64>,
    lean: i8,
    artist_key: String,
}

/// Assemble up to [`TIME_MIX_TRACKS`] (30) tracks for one slot from hydrated
/// library rows, applying feedback filtering, per-artist cap, song dedup,
/// slot-tailored [`EnergyArc`] ordering, and artist-run breaking.
pub(in crate::discover) fn assemble_slot_mix(
    selection: &SlotSelection,
    rows: &HashMap<String, discover_sql::MixLibraryTrack>,
    index: Option<&SoundIndex>,
    feedback: &Feedback,
) -> Option<BuiltTimeMix> {
    let mut picked: Vec<OrderedItem> = Vec::with_capacity(TIME_MIX_TRACKS);
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_songs: HashSet<String> = HashSet::new();
    let mut per_artist: HashMap<String, usize> = HashMap::new();

    let mut try_take = |id: &str, kind: TimeMixTrackKind| -> bool {
        if !seen_ids.insert(id.to_owned()) {
            return false;
        }
        let Some(row) = rows.get(id) else {
            return false;
        };
        let artist_mbid = [&row.artist_mbid, &row.album_artist_mbid]
            .into_iter()
            .find(|mbid| !mbid.is_empty())
            .cloned();
        if feedback.hides_album(row.release_group_mbid.as_deref(), artist_mbid.as_deref()) {
            return false;
        }
        let artist_key = match artist_mbid.as_deref() {
            Some(mbid) if !mbid.is_empty() => mbid.to_owned(),
            _ => format!("name:{}", row.artist_name.to_lowercase()),
        };
        if per_artist.get(&artist_key).copied().unwrap_or(0) >= PER_ARTIST {
            return false;
        }
        let mut keys = vec![format!("{artist_key}|{}", title_key(&row.title))];
        if let Some(rec) = row
            .recording_mbid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            keys.push(rec.to_ascii_lowercase());
        }
        if keys.iter().any(|k| seen_songs.contains(k)) {
            return false;
        }
        seen_songs.extend(keys);
        *per_artist.entry(artist_key.clone()).or_default() += 1;

        picked.push(OrderedItem {
            track: ClockMixTrack {
                kind,
                local_track_id: row.id.clone(),
                album_id: row.album_id.clone(),
                title: row.title.clone(),
                artist_name: row.artist_name.clone(),
                artist_mbid,
                album_title: row.album_title.clone(),
                release_group_mbid: row.release_group_mbid.clone(),
                file_format: row.file_format.as_ref().map(|f| f.to_ascii_lowercase()),
                duration_seconds: row.duration_seconds,
            },
            loudness: loudness_of(row),
            lean: lean_of(index, &row.id),
            artist_key,
        });
        true
    };

    // Pass 1: up to HISTORY_TARGET history anchors.
    let mut total_taken = 0usize;
    let mut history_taken = 0usize;
    for id in &selection.history_ids {
        if history_taken >= HISTORY_TARGET {
            break;
        }
        if try_take(id, TimeMixTrackKind::History) {
            history_taken += 1;
            total_taken += 1;
        }
    }
    // Pass 2: fill remaining room up to TIME_MIX_TRACKS with sound neighbours.
    for id in &selection.sound_ids {
        if total_taken >= TIME_MIX_TRACKS {
            break;
        }
        if try_take(id, TimeMixTrackKind::Sound) {
            total_taken += 1;
        }
    }
    // Pass 3: backfill from remaining history anchors if sound pool ran short.
    for id in &selection.history_ids {
        if total_taken >= TIME_MIX_TRACKS {
            break;
        }
        if try_take(id, TimeMixTrackKind::History) {
            total_taken += 1;
        }
    }

    if picked.is_empty() {
        return None;
    }

    let arc = ENERGY_ARCS[slot_index(selection.slot)];
    let ordered = order_by_energy_arc(
        picked,
        arc,
        |item| item.loudness,
        |item| item.lean,
        |item| item.track.local_track_id.as_str(),
    );
    let tracks = break_artist_runs(ordered, |item| item.artist_key.as_str())
        .into_iter()
        .map(|item| item.track)
        .collect();

    Some(BuiltTimeMix {
        slot: selection.slot,
        name: mix_name(selection.slot).to_owned(),
        top_tags: selection.top_tags.clone(),
        tracks,
    })
}

pub(super) fn normalize(vec: &[f64]) -> Option<Vec<f32>> {
    let norm = vec.iter().map(|v| v * v).sum::<f64>().sqrt();
    if !norm.is_normal() || norm <= 0.0 {
        return None;
    }
    Some(vec.iter().map(|v| (v / norm) as f32).collect())
}

fn cosine_dist(a: &[f32], b: &[f32]) -> f32 {
    (1.0 - dot200(a, b)).max(0.0)
}

fn top_neighbour_ids(
    index: &SoundIndex,
    members: &[(String, f64)],
    allow: &AlbumAllow,
) -> HashSet<String> {
    index
        .near_in(members, allow, JACCARD_TOP_N, &|_| false)
        .unwrap_or_default()
        .into_iter()
        .map(|n| n.track_id)
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    let union = a.union(b).count();
    if union == 0 {
        return 1.0;
    }
    let inter = a.intersection(b).count();
    (inter as f32) / (union as f32)
}

pub(super) fn top_slot_tags(
    sums: &[f64; MapLabelTag::ALL.len()],
    weight_sum: f64,
    tag_stats: Option<&TagStats>,
) -> Vec<String> {
    if weight_sum <= 0.0 {
        return Vec::new();
    }
    let mut scored: Vec<(f64, f64, MapLabelTag)> = MapLabelTag::ALL
        .iter()
        .enumerate()
        .filter(|(_, tag)| !tag.is_vocal_gender())
        .filter_map(|(i, &tag)| {
            let mean = sums[i] / weight_sum;
            if mean <= 0.0 {
                return None;
            }
            let prominence = match tag_stats {
                Some(stats) if stats.calibrated => {
                    let z = f64::from(tag.z_score(mean as f32, stats));
                    if mean < f64::from(tag.min_label_score()) * 0.35 && z <= 0.0 {
                        return None;
                    }
                    z + 0.25 * (mean / f64::from(tag.min_label_score()))
                }
                _ => mean,
            };
            Some((prominence, mean, tag))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.2.index().cmp(&b.2.index()))
    });
    scored
        .into_iter()
        .take(SLOT_TOP_TAGS)
        .map(|(_, _, tag)| tag.label().to_owned())
        .collect()
}

fn compute_shift_summary(
    distinct_slots: &[TimeSlot],
    slot_units: &[Option<Vec<f32>>; 4],
    slot_tag_sum: &[[f64; MapLabelTag::ALL.len()]; 4],
    slot_weight_sum: &[f64; 4],
    tag_stats: Option<&TagStats>,
) -> Option<String> {
    let mut best_pair: Option<(TimeSlot, TimeSlot, f32)> = None;
    for a in 0..distinct_slots.len() {
        for b in (a + 1)..distinct_slots.len() {
            let sa = distinct_slots[a];
            let sb = distinct_slots[b];
            let (Some(va), Some(vb)) = (
                slot_units[slot_index(sa)].as_deref(),
                slot_units[slot_index(sb)].as_deref(),
            ) else {
                continue;
            };
            let dist = cosine_dist(va, vb);
            if best_pair.is_none_or(|(_, _, prev)| dist > prev) {
                best_pair = Some((sa, sb, dist));
            }
        }
    }
    let (slot_a, slot_b, _) = best_pair?;
    let (slot_a, slot_b) = if slot_index(slot_a) <= slot_index(slot_b) {
        (slot_a, slot_b)
    } else {
        (slot_b, slot_a)
    };
    let ia = slot_index(slot_a);
    let ib = slot_index(slot_b);
    let wa = slot_weight_sum[ia];
    let wb = slot_weight_sum[ib];
    if wa <= 0.0 || wb <= 0.0 {
        return None;
    }

    let mut pos: Vec<(f64, MapLabelTag)> = Vec::new();
    let mut neg: Vec<(f64, MapLabelTag)> = Vec::new();
    for (i, &tag) in MapLabelTag::ALL.iter().enumerate() {
        if tag.is_vocal_gender() {
            continue;
        }
        let mean_a = slot_tag_sum[ia][i] / wa;
        let mean_b = slot_tag_sum[ib][i] / wb;
        let delta = mean_a - mean_b;
        let norm_delta = match tag_stats {
            Some(stats) if stats.calibrated => delta / f64::from(stats.stds[i].max(8.0)),
            _ => delta,
        };
        if delta >= SHIFT_TAG_MIN_DELTA {
            pos.push((norm_delta, tag));
        } else if -delta >= SHIFT_TAG_MIN_DELTA {
            neg.push((-norm_delta, tag));
        }
    }
    pos.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.index().cmp(&b.1.index()))
    });
    neg.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.index().cmp(&b.1.index()))
    });
    let tags_a: Vec<String> = pos
        .into_iter()
        .take(2)
        .map(|(_, t)| t.label().to_ascii_lowercase())
        .collect();
    let tags_b: Vec<String> = neg
        .into_iter()
        .take(2)
        .map(|(_, t)| t.label().to_ascii_lowercase())
        .collect();
    if tags_a.is_empty() || tags_b.is_empty() {
        return None;
    }
    Some(format!(
        "Your {} lean {}; {} drift {}.",
        slot_phrase(slot_a),
        join_tags(&tags_a),
        slot_phrase(slot_b),
        join_tags(&tags_b),
    ))
}

fn join_tags(tags: &[String]) -> String {
    match tags {
        [one] => one.clone(),
        [one, two, ..] => format!("{one} and {two}"),
        [] => String::new(),
    }
}
