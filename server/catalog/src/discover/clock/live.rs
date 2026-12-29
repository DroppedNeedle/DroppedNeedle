//! Continuous "Play for Right Now" circadian radio and quarterly private
//! Taste-Drift Era projection (`S2-5`), sharing core circadian helpers from
//! [`super::build`].

use std::collections::{HashMap, HashSet};

use droppedneedle_library::sound::search::title_key;
use droppedneedle_library::sound::{
    AlbumAllow, EMBEDDING, MapLabelTag, SoundIndex, SoundTrack, dot200,
};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::build::{dampen_weight, normalize, slot_index, slot_of_hour, top_slot_tags};
use super::{
    CLOCK_PLAYS_WINDOW_MS, ClockMixTrack, ENERGY_ARCS, KAPPA, NEEDED_PLAYS, RECENCY_HALF_LIFE_DAYS,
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

/// Candidate pool for continuous "Play for Right Now" circadian radio centered
/// on the caller's exact current local hour (works even in `Steady` state).
pub(crate) struct RightNowSelection {
    pub local_hour: u8,
    pub current_slot: TimeSlot,
    pub top_tags: Vec<String>,
    pub history_ids: Vec<String>,
    pub sound_ids: Vec<String>,
}

/// Build candidate tracks centered on the caller's exact current local hour
/// using a continuous von Mises kernel (`kappa = 2.0`) with sublinear repeat
/// dampening. Returns `None` when the user has fewer than `NEEDED_PLAYS` (20)
/// analysed plays.
#[allow(clippy::too_many_arguments)]
pub(crate) fn select_right_now(
    plays: &[(String, i64)],
    index: &SoundIndex,
    allow: &AlbumAllow,
    skips: &SkipProfile,
    feedback: &Feedback,
    tz: &TimeZone,
    user_id: &str,
    day: &str,
    now_ms: i64,
    limit: usize,
) -> Option<RightNowSelection> {
    let now_zoned = Timestamp::from_millisecond(now_ms)
        .ok()?
        .to_zoned(tz.clone());
    let local_hour = u8::try_from(now_zoned.hour()).unwrap_or(0).min(23);
    let now_frac_hour = f64::from(local_hour)
        + f64::from(now_zoned.minute()) / 60.0
        + f64::from(now_zoned.second()) / 3600.0;
    let center_theta = now_frac_hour * std::f64::consts::TAU / 24.0;
    let current_slot = slot_of_hour(local_hour);

    let window_start = now_ms.saturating_sub(CLOCK_PLAYS_WINDOW_MS);
    let mut total_analysed = 0u32;
    let mut raw_weights: HashMap<&str, f64> = HashMap::new();

    for (track_id, played_at_ms) in plays {
        if *played_at_ms < window_start {
            continue;
        }
        let Ok(ts) = Timestamp::from_millisecond(*played_at_ms) else {
            continue;
        };
        let Some(track) = index.track(track_id) else {
            continue;
        };
        if !allow.allows(track.album_idx)
            || index.track_vector(track_id).is_none()
            || index.track_raw_tags(track_id).is_none()
        {
            continue;
        }
        total_analysed = total_analysed.saturating_add(1);
        let zoned = ts.to_zoned(tz.clone());
        let frac = f64::from(u8::try_from(zoned.hour()).unwrap_or(0).min(23))
            + f64::from(zoned.minute()) / 60.0
            + f64::from(zoned.second()) / 3600.0;
        let theta = frac * std::f64::consts::TAU / 24.0;
        let vm = (KAPPA * (theta - center_theta).cos()).exp();
        let age_days = ((now_ms.saturating_sub(*played_at_ms)).max(0) as f64) / MS_PER_DAY_F64;
        let recency = 0.5_f64.powf(age_days / RECENCY_HALF_LIFE_DAYS);
        *raw_weights.entry(track_id.as_str()).or_default() += vm * recency;
    }

    if total_analysed < NEEDED_PLAYS || raw_weights.is_empty() {
        return None;
    }

    let mut tag_sums = [0.0f64; MapLabelTag::ALL.len()];
    let mut weight_sum = 0.0f64;
    let mut members: Vec<(String, f64)> = Vec::with_capacity(raw_weights.len());
    for (&track_id, &raw_w) in &raw_weights {
        let w = dampen_weight(raw_w);
        weight_sum += w;
        members.push((track_id.to_owned(), w));
        if let Some(raw_tags) = index.track_raw_tags(track_id) {
            for (t_idx, &tag) in MapLabelTag::ALL.iter().enumerate() {
                tag_sums[t_idx] += w * f64::from(tag.raw_score(raw_tags));
            }
        }
    }
    members.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let top_tags = top_slot_tags(&tag_sums, weight_sum, Some(index.tag_stats()));
    let hour_tag = format!("right-now-{local_hour}");
    let history_target = (limit / 2).max(5);

    let (mut clean_history, mut demoted_history): (Vec<_>, Vec<_>) = members
        .iter()
        .filter(|(id, _)| {
            !skips.is_rested(id)
                && !index
                    .track(id)
                    .is_some_and(|t| feedback.hides_artist(index.track_artist_mbid(t)))
        })
        .map(|(id, w)| (id.clone(), *w * skips.weight_factor(id)))
        .partition(|(id, _)| skips.penalty(id) <= 0.0);
    clean_history.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    demoted_history.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let h_window = (history_target * WINDOW).min(clean_history.len());
    daily_shuffler(day, &[user_id, &hour_tag, "history"]).shuffle(&mut clean_history[..h_window]);
    clean_history.extend(demoted_history);
    let history_ids: Vec<String> = clean_history
        .into_iter()
        .take(limit * 2)
        .map(|(id, _)| id)
        .collect();

    let skip_fn = |track: &SoundTrack| {
        skips.is_rested(&track.track_id) || feedback.hides_artist(index.track_artist_mbid(track))
    };
    let neighbours = index
        .near_in(&members, allow, limit * 4, &skip_fn)
        .unwrap_or_default();
    let (mut clean_sound, mut demoted_sound): (Vec<_>, Vec<_>) = neighbours
        .into_iter()
        .partition(|n| skips.penalty(&n.track_id) <= 0.0);
    clean_sound.sort_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then_with(|| a.track_id.cmp(&b.track_id))
    });
    demoted_sound.sort_by(|a, b| {
        let da = a.distance + skips.penalty(&a.track_id);
        let db = b.distance + skips.penalty(&b.track_id);
        da.total_cmp(&db).then_with(|| a.track_id.cmp(&b.track_id))
    });
    let s_window = (limit * WINDOW).min(clean_sound.len());
    daily_shuffler(day, &[user_id, &hour_tag, "sound"]).shuffle(&mut clean_sound[..s_window]);
    clean_sound.extend(demoted_sound);
    let sound_ids: Vec<String> = clean_sound
        .into_iter()
        .take(limit * 2)
        .map(|n| n.track_id)
        .collect();

    Some(RightNowSelection {
        local_hour,
        current_slot,
        top_tags,
        history_ids,
        sound_ids,
    })
}

struct OrderedItem {
    track: ClockMixTrack,
    loudness: Option<f64>,
    lean: i8,
    artist_key: String,
}

/// Assemble up to `limit` tracks for a "Play for Right Now" continuous mix.
pub(in crate::discover) fn assemble_right_now_mix(
    selection: &RightNowSelection,
    rows: &HashMap<String, discover_sql::MixLibraryTrack>,
    index: Option<&SoundIndex>,
    feedback: &Feedback,
    limit: usize,
) -> Vec<ClockMixTrack> {
    let history_target = (limit / 2).max(5).min(limit);
    let mut picked: Vec<OrderedItem> = Vec::with_capacity(limit);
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

    let mut total_taken = 0usize;
    let mut history_taken = 0usize;
    for id in &selection.history_ids {
        if history_taken >= history_target || total_taken >= limit {
            break;
        }
        if try_take(id, TimeMixTrackKind::History) {
            history_taken += 1;
            total_taken += 1;
        }
    }
    for id in &selection.sound_ids {
        if total_taken >= limit {
            break;
        }
        if try_take(id, TimeMixTrackKind::Sound) {
            total_taken += 1;
        }
    }
    for id in &selection.history_ids {
        if total_taken >= limit {
            break;
        }
        if try_take(id, TimeMixTrackKind::History) {
            total_taken += 1;
        }
    }
    if picked.is_empty() {
        return Vec::new();
    }

    let arc = ENERGY_ARCS[slot_index(selection.current_slot)];
    let ordered = order_by_energy_arc(
        picked,
        arc,
        |item| item.loudness,
        |item| item.lean,
        |item| item.track.local_track_id.as_str(),
    );
    break_artist_runs(ordered, |item| item.artist_key.as_str())
        .into_iter()
        .map(|item| item.track)
        .collect()
}

/// Unhydrated quarterly private taste-drift era computed from 365-day plays.
pub(crate) struct RawDriftEra {
    pub label: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub play_count: u32,
    pub x: u16,
    pub y: u16,
    pub top_tags: Vec<String>,
    pub sample_track_ids: Vec<String>,
}

/// Compute up to 4 chronological 90-day quarterly private taste-drift eras
/// projected onto the 2D Sound Map (`map_albums`: `(album_idx, x, y)`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_taste_drift_eras(
    plays: &[(String, i64)],
    index: &SoundIndex,
    allow: &AlbumAllow,
    skips: &SkipProfile,
    feedback: &Feedback,
    map_albums: &[(u32, u16, u16)],
    tz: &TimeZone,
    now_ms: i64,
) -> Vec<RawDriftEra> {
    const QUARTER_MS: i64 = 90 * 86_400_000;
    const MIN_ERA_PLAYS: u32 = 3;
    const MAX_ERA_SAMPLES: usize = 5;

    let mut eras = Vec::with_capacity(4);
    for q in 0..4i64 {
        let start_ms = now_ms.saturating_sub((4 - q) * QUARTER_MS);
        let end_ms = now_ms.saturating_sub((3 - q) * QUARTER_MS);
        let is_newest = q == 3;

        let mut play_count = 0u32;
        let mut raw_weights: HashMap<&str, f64> = HashMap::new();
        for (track_id, played_at_ms) in plays {
            let in_bucket = if is_newest {
                *played_at_ms >= start_ms && *played_at_ms <= end_ms
            } else {
                *played_at_ms >= start_ms && *played_at_ms < end_ms
            };
            if !in_bucket {
                continue;
            }
            let Some(track) = index.track(track_id) else {
                continue;
            };
            if !allow.allows(track.album_idx)
                || index.track_vector(track_id).is_none()
                || index.track_raw_tags(track_id).is_none()
            {
                continue;
            }
            play_count = play_count.saturating_add(1);
            *raw_weights.entry(track_id.as_str()).or_default() += 1.0;
        }

        if play_count < MIN_ERA_PLAYS || raw_weights.is_empty() {
            continue;
        }

        let mut vec_sum = vec![0.0f64; EMBEDDING];
        let mut tag_sums = [0.0f64; MapLabelTag::ALL.len()];
        let mut weight_sum = 0.0f64;
        let mut ranked_tracks: Vec<(&str, f64)> = Vec::with_capacity(raw_weights.len());
        for (&track_id, &raw_w) in &raw_weights {
            let w = dampen_weight(raw_w);
            weight_sum += w;
            ranked_tracks.push((track_id, w));
            if let Some(vec) = index.track_vector(track_id) {
                for (sum, &val) in vec_sum.iter_mut().zip(vec.iter()) {
                    *sum += w * f64::from(val);
                }
            }
            if let Some(raw_tags) = index.track_raw_tags(track_id) {
                for (t_idx, &tag) in MapLabelTag::ALL.iter().enumerate() {
                    tag_sums[t_idx] += w * f64::from(tag.raw_score(raw_tags));
                }
            }
        }
        let Some(era_unit) = normalize(&vec_sum) else {
            continue;
        };

        let (x, y) = project_centroid_to_map(&era_unit, index, map_albums);
        let top_tags = top_slot_tags(&tag_sums, weight_sum, Some(index.tag_stats()));

        ranked_tracks.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let sample_track_ids: Vec<String> = ranked_tracks
            .into_iter()
            .filter(|(id, _)| {
                if skips.is_rested(id) {
                    return false;
                }
                let Some(track) = index.track(id) else {
                    return false;
                };
                let album = index.album(track.album_idx);
                let artist_mbid = index
                    .track_artist_mbid(track)
                    .or_else(|| index.artist(album.artist_idx).mbid.as_deref());
                !feedback.hides_album(album.release_group_mbid.as_deref(), artist_mbid)
            })
            .take(MAX_ERA_SAMPLES)
            .map(|(id, _)| id.to_owned())
            .collect();

        let midpoint_ms = start_ms + (end_ms - start_ms) / 2;
        let label = quarter_label(midpoint_ms, tz);

        eras.push(RawDriftEra {
            label,
            start_ms,
            end_ms,
            play_count,
            x,
            y,
            top_tags,
            sample_track_ids,
        });
    }
    eras
}

fn project_centroid_to_map(
    era_unit: &[f32],
    index: &SoundIndex,
    map_albums: &[(u32, u16, u16)],
) -> (u16, u16) {
    if map_albums.is_empty() {
        return (32_768, 32_768);
    }
    let mut best: Vec<(f32, u16, u16)> = Vec::with_capacity(map_albums.len());
    for &(album_idx, x, y) in map_albums {
        if let Some(centroid) = index.album_centroid_at(album_idx as usize) {
            let sim = dot200(era_unit, centroid);
            best.push((sim, x, y));
        }
    }
    if best.is_empty() {
        return (32_768, 32_768);
    }
    best.sort_by(|a, b| b.0.total_cmp(&a.0));
    best.truncate(8);
    let mut wx = 0.0f64;
    let mut wy = 0.0f64;
    let mut wsum = 0.0f64;
    for &(sim, x, y) in &best {
        let w = f64::from(sim.max(0.05)).powi(4);
        wx += w * f64::from(x);
        wy += w * f64::from(y);
        wsum += w;
    }
    if wsum <= 0.0 {
        (best[0].1, best[0].2)
    } else {
        (
            (wx / wsum).clamp(0.0, 65_535.0).round() as u16,
            (wy / wsum).clamp(0.0, 65_535.0).round() as u16,
        )
    }
}

fn quarter_label(midpoint_ms: i64, tz: &TimeZone) -> String {
    Timestamp::from_millisecond(midpoint_ms)
        .map(|ts| {
            let date = ts.to_zoned(tz.clone()).date();
            let q = match date.month() {
                1..=3 => 1,
                4..=6 => 2,
                7..=9 => 3,
                _ => 4,
            };
            format!("Q{q} {}", date.year())
        })
        .unwrap_or_else(|_| "Recent".to_owned())
}
