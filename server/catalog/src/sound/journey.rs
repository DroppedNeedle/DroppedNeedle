//! Sculptable A-to-B Sonic Journeys (`POST /api/v3/sound/journey`) and
//! single-hop reroll (`POST /api/v3/sound/journey/reroll-hop`).

use std::collections::HashSet;
use std::sync::Arc;

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_library::sound::path::smoothness_pct;
use droppedneedle_library::sound::{
    JourneyBias, JourneyOptions, SoundError, SoundIndex, SoundViewScope, reroll_hop_from_shortlist,
    reroll_hop_shortlist,
};

use super::map::hydrate_tracks;
use super::mastering::{
    is_restricted_unplayable, load_lufs_for_tracks, load_restricted_extra_playable,
    prefer_best_mastered_copies_where,
};
use super::models::{
    JourneyRequest, JourneyResponse, JourneyStepItem, RerollHopRequest, RerollHopResponse,
};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::feedback::Feedback;
use crate::discover::skips::SkipProfile;

/// Maximum banned track ids accepted per journey or reroll request.
const MAX_BANNED: usize = 200;

/// Build a sculpted A-to-B sonic journey pre-filtered by caller's [`AlbumAllow`],
/// `Feedback`, `SkipProfile`, and `may_play_on`, with loudness continuity,
/// Mastering-Aware copy upgrades, and post-hydration metric recomputation.
pub(super) async fn journey(
    deps: &SoundDeps,
    caller: &Principal,
    req: &JourneyRequest,
) -> Result<JourneyResponse, SoundApiError> {
    let from_id = req.from_track_id.trim();
    let to_id = req.to_track_id.trim();
    if from_id.is_empty() || to_id.is_empty() {
        return Err(SoundApiError::InvalidInput(
            "from_track_id and to_track_id must be non-empty".to_owned(),
        ));
    }
    let requested_steps = match req.steps {
        None => 7,
        Some(n) if (3..=30).contains(&n) => n,
        Some(_) => {
            return Err(SoundApiError::InvalidInput(
                "steps must be between 3 and 30".to_owned(),
            ));
        }
    };
    if req.banned_track_ids.len() > MAX_BANNED {
        return Err(SoundApiError::InvalidInput(format!(
            "banned_track_ids may contain at most {MAX_BANNED} ids"
        )));
    }
    let via_track_id = req
        .via_track_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut locked_hops: Vec<(usize, String)> = Vec::with_capacity(req.locked_hops.len());
    let mut locked_indices: HashSet<usize> = HashSet::new();
    let mut locked_track_ids: HashSet<String> = HashSet::new();
    for hop in &req.locked_hops {
        let tid = hop.track_id.trim();
        if tid.is_empty() {
            return Err(SoundApiError::InvalidInput(
                "locked_hops track_id must be non-empty".to_owned(),
            ));
        }
        if hop.index == 0 || hop.index >= requested_steps - 1 {
            return Err(SoundApiError::InvalidInput(
                "locked_hops index must be strictly between 0 and steps - 1".to_owned(),
            ));
        }
        if tid == from_id || tid == to_id {
            return Err(SoundApiError::InvalidInput(
                "locked_hops track_id must differ from from_track_id and to_track_id".to_owned(),
            ));
        }
        if !locked_indices.insert(hop.index) {
            return Err(SoundApiError::InvalidInput(format!(
                "duplicate locked_hops index: {}",
                hop.index
            )));
        }
        if !locked_track_ids.insert(tid.to_owned()) {
            return Err(SoundApiError::InvalidInput(format!(
                "duplicate locked_hops track_id: {tid}"
            )));
        }
        locked_hops.push((hop.index, tid.to_owned()));
    }
    if let Some(ref via) = via_track_id
        && (via == from_id || via == to_id || locked_track_ids.contains(via))
    {
        return Err(SoundApiError::InvalidInput(
            "via_track_id must differ from from_track_id, to_track_id, and locked_hops".to_owned(),
        ));
    }
    let banned_track_ids: HashSet<String> = req
        .banned_track_ids
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let bias = req.bias.unwrap_or(JourneyBias::Smoothest);
    let scope = req.view.unwrap_or(SoundViewScope::Mine);

    deps.require_enabled()?;
    let now_ms = deps.clock.now_ms();
    let skips = SkipProfile::load(&deps.db, caller.user_id(), now_ms).await?;
    let feedback = Feedback::load(&deps.db, caller.user_id(), now_ms).await?;
    let extra_playable = if scope == SoundViewScope::Server {
        load_restricted_extra_playable(&deps.db, caller, now_ms).await?
    } else {
        None
    };

    // When `Unplayed` bias is selected, load caller's distinct played track ids once.
    let played_tracks: HashSet<String> = if bias == JourneyBias::Unplayed {
        let user = caller.user_id().to_owned();
        deps.db
            .read("sound.journey.played_tracks", move |conn| {
                conn.prepare_cached(sql::USER_PLAYED_TRACK_IDS.text())?
                    .query_map([user], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<HashSet<String>>>()
                    .map_err(DbError::from)
            })
            .await?
    } else {
        HashSet::new()
    };

    // Fetch snapshot + allow ONCE, gather corridor sample ids for loudness
    // continuity, then run the sculpted DP on the blocking pool.
    let from_owned = from_id.to_owned();
    let to_owned = to_id.to_owned();
    let caller_owned = caller.clone();
    let search_for_own = deps.sound_search.clone();
    let own_allow_needed = scope == SoundViewScope::Server && extra_playable.is_some();
    let extra_for_prep = extra_playable.clone();

    let prep = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let check_visible = |tid: &str| -> bool {
                index
                    .track(tid)
                    .is_some_and(|t| scope != SoundViewScope::Mine || allow.allows(t.album_idx))
            };
            if !check_visible(&from_owned) || !check_visible(&to_owned) {
                return Ok::<_, SoundError>(None);
            }
            if let Some(ref via) = via_track_id
                && !check_visible(via)
            {
                return Ok(None);
            }
            for (_, tid) in &locked_hops {
                if !check_visible(tid) {
                    return Ok(None);
                }
            }
            let own_allow = if own_allow_needed {
                Some(search_for_own.allow_for_principal(
                    &caller_owned,
                    SoundViewScope::Mine,
                    index,
                )?)
            } else {
                None
            };

            // Collect unplayed tracks inside the caller's scope when `Unplayed` bias is active.
            let unplayed_tracks: HashSet<String> = if bias == JourneyBias::Unplayed {
                index
                    .tracks()
                    .iter()
                    .filter(|t| {
                        allow.allows(t.album_idx)
                            && !is_restricted_unplayable(
                                own_allow.as_ref(),
                                extra_for_prep.as_ref(),
                                t.album_idx,
                                &t.track_id,
                            )
                            && !played_tracks.contains(&*t.track_id)
                    })
                    .map(|t| t.track_id.to_string())
                    .collect()
            } else {
                HashSet::new()
            };

            // Quick loudness-candidate shortlist (nearest ~360 playable tracks around endpoints).
            let mut lufs_candidates: Vec<String> = vec![from_owned.clone(), to_owned.clone()];
            if let Some(ref via) = via_track_id {
                lufs_candidates.push(via.clone());
            }
            for (_, tid) in &locked_hops {
                lufs_candidates.push(tid.clone());
            }
            if let (Some(v_s), Some(v_e)) = (
                index.track_vector(&from_owned),
                index.track_vector(&to_owned),
            ) {
                let mut scored: Vec<(f32, usize)> = index
                    .tracks()
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| {
                        allow.allows(t.album_idx)
                            && !is_restricted_unplayable(
                                own_allow.as_ref(),
                                extra_for_prep.as_ref(),
                                t.album_idx,
                                &t.track_id,
                            )
                    })
                    .filter_map(|(pos, _)| {
                        let v = index.vector_at(pos)?;
                        let d_s = (1.0 - droppedneedle_library::sound::dot200(v_s, v)).max(0.0);
                        let d_e = (1.0 - droppedneedle_library::sound::dot200(v_e, v)).max(0.0);
                        Some((d_s + d_e, pos))
                    })
                    .collect();
                if scored.len() > 360 {
                    scored.select_nth_unstable_by(360, |a, b| a.0.total_cmp(&b.0));
                    scored.truncate(360);
                }
                for (_, pos) in scored {
                    lufs_candidates.push(index.tracks()[pos].track_id.to_string());
                }
            }

            Ok(Some((
                Arc::clone(index),
                allow.clone(),
                own_allow,
                via_track_id,
                locked_hops,
                unplayed_tracks,
                lufs_candidates,
            )))
        })
        .await?
        .ok_or(SoundApiError::SoundOff)??
        .ok_or(SoundApiError::NotFound)?;

    let (index, allow, own_allow, via_track_id, locked_hops, unplayed_tracks, lufs_candidates) =
        prep;
    let lufs_by_track = load_lufs_for_tracks(&deps.db, &lufs_candidates).await?;

    let banned_for_upgrade = banned_track_ids.clone();
    let options = JourneyOptions {
        via_track_id,
        locked_hops: locked_hops.clone(),
        banned_track_ids,
        bias,
        lufs_by_track,
        unplayed_tracks,
    };

    let idx_for_dp = Arc::clone(&index);
    let from_dp = from_id.to_owned();
    let to_dp = to_id.to_owned();
    let skips_for_dp = skips.clone();
    let feedback_for_dp = feedback.clone();
    let path = droppedneedle_library::sound::SoundSearch::run_cpu(move || {
        idx_for_dp.journey_with_options(
            &from_dp,
            &to_dp,
            &allow,
            requested_steps,
            &|track| {
                if skips_for_dp.is_rested(&track.track_id) {
                    return true;
                }
                if is_restricted_unplayable(
                    own_allow.as_ref(),
                    extra_playable.as_ref(),
                    track.album_idx,
                    &track.track_id,
                ) {
                    return true;
                }
                let album = idx_for_dp.album(track.album_idx);
                let artist_mbid = idx_for_dp
                    .track_artist_mbid(track)
                    .or_else(|| idx_for_dp.artist(album.artist_idx).mbid.as_deref());
                feedback_for_dp.hides_album(album.release_group_mbid.as_deref(), artist_mbid)
            },
            &options,
        )
    })
    .await?
    .ok_or(SoundApiError::NotFound)?;

    // Preserve exact pinned endpoints/locked/via steps while allowing Mastering-Aware
    // duplicate upgrade on free interior steps (never violating banned/skips/feedback).
    let fixed_ids: HashSet<String> = [from_id.to_owned(), to_id.to_owned()]
        .into_iter()
        .chain(req.via_track_id.iter().map(|s| s.trim().to_owned()))
        .chain(locked_hops.iter().map(|(_, tid)| tid.clone()))
        .collect();
    let raw_ids: Vec<String> = path.steps.iter().map(|s| s.track_id.clone()).collect();
    let final_ids = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        scope,
        now_ms,
        raw_ids,
        false,
        |cand| {
            !fixed_ids.contains(cand.requested_track_id)
                && !fixed_ids.contains(cand.candidate_track_id)
                && !banned_for_upgrade.contains(cand.candidate_track_id)
                && !skips.is_rested(cand.candidate_track_id)
                && !feedback.hides_album(cand.release_group_mbid, cand.artist_mbid)
        },
    )
    .await?;

    let mut hydrated = hydrate_tracks(deps, caller, scope, &final_ids).await?;
    let mut kept_items = Vec::with_capacity(final_ids.len());
    for id in final_ids {
        if let Some(item) = hydrated.remove(&id) {
            kept_items.push(item);
        }
    }

    // Recompute hop distances, smoothness, weakest_hop_index, and max_hop_distance
    // AFTER hydration so dropped or upgraded tracks never leave stale indices!
    let (steps, avg_smoothness_pct, weakest_hop_index, max_hop_distance) =
        recompute_journey_metrics(&index, kept_items);

    Ok(JourneyResponse {
        steps,
        requested_steps,
        avg_smoothness_pct,
        weakest_hop_index,
        max_hop_distance,
    })
}

/// Recompute exact consecutive hop metrics on the final hydrated `items`.
fn recompute_journey_metrics(
    index: &SoundIndex,
    items: Vec<super::models::SoundTrackItem>,
) -> (Vec<JourneyStepItem>, Option<u8>, Option<usize>, Option<f32>) {
    let mut steps: Vec<JourneyStepItem> = Vec::with_capacity(items.len());
    let mut smoothness_sum = 0u32;
    let mut smoothness_count = 0u32;
    let mut weakest_hop_index = None;
    let mut max_hop_distance: Option<f32> = None;

    for (pos, item) in items.into_iter().enumerate() {
        let (hop_distance, smooth) = if pos == 0 {
            (None, None)
        } else {
            let prev_id = &steps[pos - 1].track.track_id;
            let dist = index.distance(prev_id, &item.track_id);
            let smooth = dist.map(smoothness_pct);
            if let Some(d) = dist
                && max_hop_distance.is_none_or(|best| d > best)
            {
                max_hop_distance = Some(d);
                weakest_hop_index = Some(pos);
            }
            if let Some(pct) = smooth {
                smoothness_sum += u32::from(pct);
                smoothness_count += 1;
            }
            (dist, smooth)
        };
        steps.push(JourneyStepItem {
            track: item,
            hop_distance,
            smoothness_pct: smooth,
        });
    }

    let avg_smoothness_pct = (smoothness_count > 0)
        .then(|| ((f64::from(smoothness_sum) / f64::from(smoothness_count)).round()) as u8);
    (
        steps,
        avg_smoothness_pct,
        weakest_hop_index,
        max_hop_distance,
    )
}

/// `POST /api/v3/sound/journey/reroll-hop`: solve the best single-step
/// alternative bridge between `prev_track_id` and `next_track_id` excluding
/// `banned_track_ids`.
pub(super) async fn reroll_hop(
    deps: &SoundDeps,
    caller: &Principal,
    req: &RerollHopRequest,
) -> Result<RerollHopResponse, SoundApiError> {
    let prev_id = req.prev_track_id.trim();
    let next_id = req.next_track_id.trim();
    if prev_id.is_empty() || next_id.is_empty() {
        return Err(SoundApiError::InvalidInput(
            "prev_track_id and next_track_id must be non-empty".to_owned(),
        ));
    }
    if req.banned_track_ids.len() > MAX_BANNED {
        return Err(SoundApiError::InvalidInput(format!(
            "banned_track_ids may contain at most {MAX_BANNED} ids"
        )));
    }
    let scope = req.view.unwrap_or(SoundViewScope::Mine);
    deps.require_enabled()?;

    let now_ms = deps.clock.now_ms();
    let skips = SkipProfile::load(&deps.db, caller.user_id(), now_ms).await?;
    let feedback = Feedback::load(&deps.db, caller.user_id(), now_ms).await?;
    let extra_playable = if scope == SoundViewScope::Server {
        load_restricted_extra_playable(&deps.db, caller, now_ms).await?
    } else {
        None
    };

    let banned: HashSet<String> = req
        .banned_track_ids
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();

    let prev_owned = prev_id.to_owned();
    let next_owned = next_id.to_owned();
    let caller_owned = caller.clone();
    let search_for_own = deps.sound_search.clone();
    let own_allow_needed = scope == SoundViewScope::Server && extra_playable.is_some();
    let banned_for_cpu = banned.clone();
    let skips_for_cpu = skips.clone();
    let feedback_for_cpu = feedback.clone();

    // Pass 1: shortlist top-64 geometric candidates (enforcing `allow`,
    // restricted `may_play_on`, `SkipProfile`, `Feedback`, and `banned`).
    const REROLL_SHORTLIST_K: usize = 64;
    let (index, shortlist) = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let (Some(prev_track), Some(next_track)) =
                (index.track(&prev_owned), index.track(&next_owned))
            else {
                return Ok::<_, SoundError>(None);
            };
            if scope == SoundViewScope::Mine
                && (!allow.allows(prev_track.album_idx) || !allow.allows(next_track.album_idx))
            {
                return Ok(None);
            }
            let own_allow = if own_allow_needed {
                Some(search_for_own.allow_for_principal(
                    &caller_owned,
                    SoundViewScope::Mine,
                    index,
                )?)
            } else {
                None
            };
            let shortlist = reroll_hop_shortlist(
                index,
                &prev_owned,
                &next_owned,
                allow,
                &|track| {
                    if skips_for_cpu.is_rested(&track.track_id) {
                        return true;
                    }
                    if is_restricted_unplayable(
                        own_allow.as_ref(),
                        extra_playable.as_ref(),
                        track.album_idx,
                        &track.track_id,
                    ) {
                        return true;
                    }
                    let album = index.album(track.album_idx);
                    let artist_mbid = index
                        .track_artist_mbid(track)
                        .or_else(|| index.artist(album.artist_idx).mbid.as_deref());
                    feedback_for_cpu.hides_album(album.release_group_mbid.as_deref(), artist_mbid)
                },
                &banned_for_cpu,
                REROLL_SHORTLIST_K,
            );
            Ok(Some((Arc::clone(index), shortlist)))
        })
        .await?
        .ok_or(SoundApiError::SoundOff)??
        .ok_or(SoundApiError::NotFound)?;

    if shortlist.is_empty() {
        return Ok(RerollHopResponse {
            step: None,
            next_hop_distance: None,
            next_smoothness_pct: None,
        });
    }

    // Pass 2: batch-fetch LUFS for endpoints + top-64 geometric candidates so
    // loudness continuity actively steers the final reroll pick.
    let mut lufs_ids: Vec<String> = Vec::with_capacity(shortlist.len() + 2);
    lufs_ids.push(prev_id.to_owned());
    lufs_ids.push(next_id.to_owned());
    lufs_ids.extend(shortlist.iter().cloned());
    let lufs_by_track = load_lufs_for_tracks(&deps.db, &lufs_ids).await?;

    let Some(hit) = reroll_hop_from_shortlist(&index, prev_id, next_id, &shortlist, &lufs_by_track)
    else {
        return Ok(RerollHopResponse {
            step: None,
            next_hop_distance: None,
            next_smoothness_pct: None,
        });
    };

    let upgraded = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        scope,
        now_ms,
        vec![hit.step.track_id],
        false,
        |cand| {
            cand.candidate_track_id != prev_id
                && cand.candidate_track_id != next_id
                && !banned.contains(cand.candidate_track_id)
                && !skips.is_rested(cand.candidate_track_id)
                && !feedback.hides_album(cand.release_group_mbid, cand.artist_mbid)
        },
    )
    .await?;
    let chosen_id = upgraded.into_iter().next().unwrap_or_default();
    let mut hydrated =
        hydrate_tracks(deps, caller, scope, std::slice::from_ref(&chosen_id)).await?;
    let Some(item) = hydrated.remove(&chosen_id) else {
        return Ok(RerollHopResponse {
            step: None,
            next_hop_distance: None,
            next_smoothness_pct: None,
        });
    };

    let prev_d = index
        .distance(prev_id, &item.track_id)
        .or(hit.step.hop_distance);
    let next_d = index
        .distance(&item.track_id, next_id)
        .unwrap_or(hit.next_hop_distance);
    Ok(RerollHopResponse {
        step: Some(JourneyStepItem {
            track: item,
            hop_distance: prev_d,
            smoothness_pct: prev_d.map(smoothness_pct),
        }),
        next_hop_distance: Some(next_d),
        next_smoothness_pct: Some(smoothness_pct(next_d)),
    })
}
