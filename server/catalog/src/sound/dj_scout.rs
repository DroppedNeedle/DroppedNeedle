//! Scout Queue DJ: unowned Discover track pool (YouTube / lazy 30s preview) and
//! `MAY_PLAY`-gated unowned server tracks, with ZERO outbound HTTP calls.

use std::collections::HashSet;
use std::sync::Arc;

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::runtime_config::sections::LibraryMode;
use droppedneedle_library::holdings::LibraryPlace;
use droppedneedle_library::sound::{Closeness, SoundIndex, SoundSearch, SoundViewScope};

use super::dj::{
    BOUNDED_CANDIDATE_POOL, DjCtx, clip_trace, closeness_word, drift_scale, excluded_by_rating,
    guard_swapped_ratings, skit_penalty, unit_distance,
};
use super::map::hydrate_tracks;
use super::mastering::prefer_best_mastered_copies_where;
use super::models::{
    DjDiscoverTrack, DjPick, DjPickKind, DjPicksRequest, DjPicksResponse, QueueDjMode,
};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::engine::pool_store;
use crate::discover::feedback::Feedback;
use crate::discover::mixes;
use crate::discover::models::MixTrackKind;

/// Cosine-distance ceiling for Tier 3 unowned `ServerTrack` scout picks.
const SCOUT_SERVER_MAX_DIST: f32 = 0.25;

/// Deterministic exclusion key for a Discover track without a release-group MBID
/// so MBID-less tracks still honour `exclude_track_ids` and dedup cleanly.
fn discover_fallback_key(artist_key: &str, title: &str) -> String {
    format!("{artist_key}|{}", title.trim().to_ascii_lowercase())
}

/// Scout DJ:
/// - Tier 1 (YouTube on + real Discover tracks): `DiscoverYoutube`
/// - Tier 2 (YouTube off + `include_previews != false` + real Discover tracks): `DiscoverPreview`
/// - Tier 3 (`include_previews == false` or no real Discover tracks left): nearest
///   unowned `ServerTrack` strictly gated by `may_play_on` BEFORE candidate-pool
///   truncation (for restricted users), `USER_REMOVED_ALBUMS` (for Whole-mode
///   users), `USER_REMOVED_SONGS`, `Feedback`, `SkipProfile`,
///   `(min_rating, play_unrated)`, and Mastering-Aware copy preference.
///
/// Makes ZERO outbound HTTP calls.
pub(super) async fn scout_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    ctx: &DjCtx,
) -> Result<DjPicksResponse, SoundApiError> {
    let limit = req.limit.unwrap_or(2);
    let youtube_enabled = deps
        .youtube
        .read()
        .is_some_and(|yt| yt.enabled && yt.api_enabled && !yt.api_key.expose().trim().is_empty());
    let include_previews = req.include_previews.unwrap_or(true);

    // Tiers 1 & 2: caller's strictly private kept Discover tracks (zero outbound
    // HTTP, and never fabricating fake track titles from bare album names).
    if youtube_enabled || include_previews {
        let tier_kind = if youtube_enabled {
            DjPickKind::DiscoverYoutube
        } else {
            DjPickKind::DiscoverPreview
        };
        let discover_picks = scout_discover_pool(
            deps,
            caller,
            &ctx.cur_id,
            &ctx.index,
            &ctx.feedback,
            &ctx.exclude,
            tier_kind,
            limit,
        )
        .await?;
        if !discover_picks.is_empty() {
            return Ok(DjPicksResponse {
                mode: QueueDjMode::Scout,
                picks: discover_picks,
                status_note: None,
            });
        }
    }

    // Tier 3: playable server tracks outside caller's own library.
    if ctx.index.track(&ctx.cur_id).is_none() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Scout,
            picks: Vec::new(),
            status_note: Some("Current track has not been analysed yet".to_owned()),
        });
    }

    let user = caller.user_id().to_owned();
    let whole = caller.library_mode() == LibraryMode::Whole;
    let (removed_albums, removed_songs) = deps
        .db
        .read("sound.dj.scout.removed", move |conn| {
            let ids = |statement: &'static str| -> rusqlite::Result<HashSet<String>> {
                conn.prepare_cached(statement)?
                    .query_map([&user], |row| row.get(0))?
                    .collect()
            };
            let albums = if whole {
                ids(sql::USER_REMOVED_ALBUMS.text())?
            } else {
                HashSet::new()
            };
            Ok::<_, DbError>((albums, ids(sql::USER_REMOVED_SONGS.text())?))
        })
        .await?;

    let idx = Arc::clone(&ctx.index);
    let Some(own_allow) = ctx.own_allow.clone() else {
        return Err(SoundApiError::Internal(
            "scout mode missing caller own_allow snapshot".to_owned(),
        ));
    };
    let own_allow_for_upgrade = own_allow.clone();
    let removed_for_upgrade = removed_albums.clone();
    let removed_songs_for_upgrade = removed_songs.clone();
    let extra_playable = ctx.extra_playable.clone();
    let cur_owned = ctx.cur_id.clone();
    let excl = ctx.exclude.clone();
    let skips_clone = ctx.skips.clone();
    let fb = ctx.feedback.clone();
    let max_dist = SCOUT_SERVER_MAX_DIST * drift_scale(ctx.drift);

    let candidates: Vec<(String, f32, u32, usize)> = SoundSearch::run_cpu(move || {
        let Some(cur_pos) = idx.track_index(&cur_owned) else {
            return Vec::new();
        };
        let cur_track = &idx.tracks()[cur_pos];
        let Some(cur_vec) = idx.vector_at(cur_pos) else {
            return Vec::new();
        };
        let mut scored: Vec<(f32, f32, usize)> = Vec::new();
        for (pos, track) in idx.tracks().iter().enumerate() {
            // Must be outside caller's own library and never explicitly removed.
            if own_allow.allows_track_at(pos, track.album_idx) {
                continue;
            }
            // Security invariant: for restricted users, enforce `may_play_on`
            // BEFORE truncating to `BOUNDED_CANDIDATE_POOL = 200` so unplayable
            // tracks can never starve playable playlist/Jam tracks!
            if let Some(allowed) = extra_playable.as_ref()
                && !allowed.contains(&*track.track_id)
            {
                continue;
            }
            let album = idx.album(track.album_idx);
            if removed_albums.contains(&album.id)
                || removed_songs.contains(&*track.track_id)
                || excl.contains(&*track.track_id)
                || skips_clone.is_rested(&track.track_id)
                || track.same_song(cur_track)
            {
                continue;
            }
            let artist_mbid = idx
                .track_artist_mbid(track)
                .or_else(|| idx.artist(album.artist_idx).mbid.as_deref());
            if fb.hides_album(album.release_group_mbid.as_deref(), artist_mbid) {
                continue;
            }
            let Some(cand_vec) = idx.vector_at(pos) else {
                continue;
            };
            let dist = unit_distance(cur_vec, cand_vec);
            if dist > max_dist {
                continue;
            }
            let rank = idx.csls_track_rank_distance(cur_pos, pos);
            let score =
                rank + skit_penalty(track.duration_s) + skips_clone.penalty(&track.track_id);
            scored.push((score, dist, pos));
        }
        let cmp = |a: &(f32, f32, usize), b: &(f32, f32, usize)| {
            a.0.total_cmp(&b.0)
                .then_with(|| idx.tracks()[a.2].track_id.cmp(&idx.tracks()[b.2].track_id))
        };
        if scored.len() > BOUNDED_CANDIDATE_POOL {
            scored.select_nth_unstable_by(BOUNDED_CANDIDATE_POOL, cmp);
            scored.truncate(BOUNDED_CANDIDATE_POOL);
        }
        scored.sort_by(cmp);
        scored
            .into_iter()
            .map(|(_, dist, pos)| {
                let t = &idx.tracks()[pos];
                (t.track_id.to_string(), dist, t.artist_idx, pos)
            })
            .collect()
    })
    .await?;

    if candidates.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Scout,
            picks: Vec::new(),
            status_note: Some("No unowned tracks available to scout right now".to_owned()),
        });
    }

    let cand_ids: Vec<String> = candidates.iter().map(|(id, ..)| id.clone()).collect();
    let below = excluded_by_rating(
        deps,
        caller.user_id(),
        req.min_rating,
        req.play_unrated,
        &cand_ids,
    )
    .await?;

    let mut picked: Vec<(String, f32)> = Vec::with_capacity(limit);
    let mut picked_positions: Vec<usize> = Vec::with_capacity(limit);
    let mut seen_artists: HashSet<u32> = HashSet::new();
    for (track_id, dist, artist_idx, pos) in candidates {
        if picked.len() >= limit {
            break;
        }
        if below.contains(&track_id) || seen_artists.contains(&artist_idx) {
            continue;
        }
        let cand = &ctx.index.tracks()[pos];
        if picked_positions
            .iter()
            .any(|&other| cand.same_song(&ctx.index.tracks()[other]))
        {
            continue;
        }
        seen_artists.insert(artist_idx);
        picked_positions.push(pos);
        picked.push((track_id, dist));
    }

    if picked.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Scout,
            picks: Vec::new(),
            status_note: Some("No playable server tracks available to scout right now".to_owned()),
        });
    }

    let raw_ids: Vec<String> = picked.iter().map(|(id, _)| id.clone()).collect();
    let upgraded_ids = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        SoundViewScope::Server,
        ctx.now_ms,
        raw_ids.clone(),
        true,
        |cand| {
            !ctx.exclude.contains(cand.candidate_track_id)
                && !removed_for_upgrade.contains(cand.local_album_id)
                && !removed_songs_for_upgrade.contains(cand.candidate_track_id)
                && !own_allow_for_upgrade.allows_track_id(&ctx.index, cand.candidate_track_id)
                && !ctx.skips.is_rested(cand.candidate_track_id)
                && !ctx
                    .feedback
                    .hides_album(cand.release_group_mbid, cand.artist_mbid)
        },
    )
    .await?;
    let upgraded_ids = guard_swapped_ratings(
        deps,
        caller.user_id(),
        req.min_rating,
        req.play_unrated,
        &raw_ids,
        upgraded_ids,
    )
    .await?;
    let mut hydrated = hydrate_tracks(deps, caller, SoundViewScope::Server, &upgraded_ids).await?;
    let mut picks = Vec::with_capacity(picked.len());
    for ((_, dist), chosen_id) in picked.into_iter().zip(upgraded_ids) {
        let Some(item) = hydrated.remove(&chosen_id) else {
            continue;
        };
        if item.place != LibraryPlace::OnServer || !item.playable {
            continue;
        }
        let trace = clip_trace(&format!(
            "On server · {}",
            closeness_word(Closeness::of(dist))
        ));
        picks.push(DjPick {
            kind: DjPickKind::ServerTrack,
            trace,
            track: Some(item),
            discover: None,
        });
    }

    let status_note = picks
        .is_empty()
        .then(|| "No playable server tracks available to scout right now".to_owned());
    Ok(DjPicksResponse {
        mode: QueueDjMode::Scout,
        picks,
        status_note,
    })
}

/// Read up to `limit` real unowned Discover track picks strictly for `caller`
/// from kept Daily Mix `New` tracks (ordered by acoustic affinity to `cur_id`),
/// with zero outbound HTTP calls. Never fabricates track titles from bare
/// release-group album titles; if no real tracks remain, returns empty so
/// Scout falls through cleanly to Tier 3 unowned `ServerTrack`.
#[allow(clippy::too_many_arguments)]
async fn scout_discover_pool(
    deps: &SoundDeps,
    caller: &Principal,
    cur_id: &str,
    index: &SoundIndex,
    feedback: &Feedback,
    exclude: &HashSet<String>,
    kind: DjPickKind,
    limit: usize,
) -> Result<Vec<DjPick>, SoundApiError> {
    let mut picks: Vec<DjPick> = Vec::with_capacity(limit);
    let mut seen_artists: HashSet<String> = HashSet::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    // Kept Daily Mix new tracks (real track titles), ranking mixes by mean
    // cosine distance from `cur_id` to each mix's local tracks in RAM.
    let mut mixes = mixes::store::kept(&deps.db, caller.user_id()).await?;
    if let Some(cur_vec) = index.track_vector(cur_id)
        && mixes.len() > 1
    {
        let mut ranked_mixes: Vec<(f32, usize, crate::discover::models::DailyMix)> = mixes
            .into_iter()
            .enumerate()
            .map(|(orig_idx, mix)| {
                let mut sum = 0.0f32;
                let mut count = 0u32;
                for t in &mix.tracks {
                    if let Some(tid) = t.local_track_id.as_deref()
                        && let Some(v) = index.track_vector(tid)
                    {
                        sum += unit_distance(cur_vec, v);
                        count += 1;
                    }
                }
                let mean_dist = if count > 0 {
                    sum / count as f32
                } else {
                    f32::INFINITY
                };
                (mean_dist, orig_idx, mix)
            })
            .collect();
        ranked_mixes.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        mixes = ranked_mixes.into_iter().map(|(_, _, m)| m).collect();
    }

    let mix_groups: Vec<String> = mixes
        .iter()
        .flat_map(|m| m.tracks.iter())
        .filter(|t| t.kind == MixTrackKind::New)
        .filter_map(|t| t.album.musicbrainz_id.as_deref())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let owned_mix_groups = if mix_groups.is_empty() {
        HashSet::new()
    } else {
        pool_store::owned_among(&deps.db, caller.user_id(), &mix_groups).await?
    };

    'mixes: for mix in mixes {
        for track in mix.tracks {
            if picks.len() >= limit {
                break 'mixes;
            }
            if track.kind != MixTrackKind::New || track.title.trim().is_empty() {
                continue;
            }
            let rg = track
                .album
                .musicbrainz_id
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let artist_mbid = track
                .artist_mbid
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            if feedback.hides_album(rg.as_deref(), artist_mbid.as_deref()) {
                continue;
            }
            let artist_key = artist_mbid
                .clone()
                .unwrap_or_else(|| track.artist_name.to_ascii_lowercase());
            let fallback_key = discover_fallback_key(&artist_key, &track.title);
            let dedup_key = rg.clone().unwrap_or_else(|| fallback_key.clone());

            if let Some(ref group) = rg
                && owned_mix_groups.contains(group)
            {
                continue;
            }
            if exclude.contains(&dedup_key)
                || exclude.contains(&fallback_key)
                || exclude.contains(track.title.trim())
                || seen_keys.contains(&dedup_key)
                || seen_artists.contains(&artist_key)
            {
                continue;
            }
            seen_keys.insert(dedup_key);
            seen_artists.insert(artist_key);
            let reason_line = track
                .reason
                .as_ref()
                .map(|r| r.line.trim_end_matches('.'))
                .filter(|s| !s.is_empty())
                .unwrap_or("for your taste");
            let trace = clip_trace(&format!("Discover · {reason_line}"));
            let cover_url = rg
                .as_deref()
                .map(|id| format!("/api/v3/covers/release-group/{id}"));
            picks.push(DjPick {
                kind,
                trace,
                track: None,
                discover: Some(DjDiscoverTrack {
                    title: track.title,
                    artist_name: track.artist_name,
                    artist_mbid,
                    album_title: (!track.album.title.is_empty()).then_some(track.album.title),
                    release_group_mbid: rg,
                    duration_seconds: track.duration_seconds.map(f64::from),
                    cover_url,
                }),
            });
        }
    }

    Ok(picks)
}
