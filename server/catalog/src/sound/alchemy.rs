//! Sound Alchemy 3-Slot Vector Mixer (`POST /api/v3/sound/alchemy`):
//! computes `v = normalize(A + w_b*B - w_c*C)` in `< 2 ms` over `SoundIndex`,
//! enforcing `Keep::Mine` seed visibility, `Feedback`, `SkipProfile`,
//! `may_play_on`, novelty steering, and Mastering-Aware copy preference.

use std::collections::HashMap;

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_library::sound::{SoundError, SoundViewScope};
use rusqlite::params;

use super::map::hydrate_tracks;
use super::mastering::{
    is_restricted_unplayable, load_restricted_extra_playable, prefer_best_mastered_copies_where,
};
use super::models::{AlchemyNovelty, AlchemyRequest, AlchemyResponse, AlchemyTrackItem};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::feedback::Feedback;
use crate::discover::skips::SkipProfile;

/// Default blend weight for slot `B`.
const DEFAULT_B_WEIGHT: f32 = 0.7;
/// Default subtraction weight for slot `C`.
const DEFAULT_C_WEIGHT: f32 = 0.6;
/// Maximum raw distance admitted into an Alchemy blend.
const ALCHEMY_MAX_DISTANCE: f32 = 0.45;

/// `POST /api/v3/sound/alchemy`: 3-slot vector arithmetic (`A + w_b*B - w_c*C`).
pub(super) async fn alchemy(
    deps: &SoundDeps,
    caller: &Principal,
    req: &AlchemyRequest,
) -> Result<AlchemyResponse, SoundApiError> {
    let seed_a = req.seed_a_track_id.trim();
    if seed_a.is_empty() {
        return Err(SoundApiError::InvalidInput(
            "seed_a_track_id must be non-empty".to_owned(),
        ));
    }
    let seed_b = req
        .seed_b_track_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let avoid_c = req
        .avoid_c_track_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let b_weight = req.seed_b_weight.unwrap_or(DEFAULT_B_WEIGHT);
    if !b_weight.is_finite() || !(0.0..=2.0).contains(&b_weight) {
        return Err(SoundApiError::InvalidInput(
            "seed_b_weight must be between 0.0 and 2.0".to_owned(),
        ));
    }
    let c_weight = req.avoid_c_weight.unwrap_or(DEFAULT_C_WEIGHT);
    if !c_weight.is_finite() || !(0.0..=1.5).contains(&c_weight) {
        return Err(SoundApiError::InvalidInput(
            "avoid_c_weight must be between 0.0 and 1.5".to_owned(),
        ));
    }
    let limit = match req.limit {
        None => 20,
        Some(n) if (1..=50).contains(&n) => n,
        Some(_) => {
            return Err(SoundApiError::InvalidInput(
                "limit must be between 1 and 50".to_owned(),
            ));
        }
    };
    let novelty = req.novelty.unwrap_or(AlchemyNovelty::Balanced);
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

    let seed_a_owned = seed_a.to_owned();
    let pool_limit = if novelty == AlchemyNovelty::Balanced && skips.demoted.is_empty() {
        limit
    } else {
        (limit * 3).min(150)
    };
    let caller_owned = caller.clone();
    let search_for_own = deps.sound_search.clone();
    let own_allow_needed = scope == SoundViewScope::Server && extra_playable.is_some();

    let skips_for_cpu = skips.clone();
    let feedback_for_cpu = feedback.clone();
    let seed_b_for_cpu = seed_b.clone();
    let avoid_c_for_cpu = avoid_c.clone();
    let result = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let check_visible = |tid: &str| -> bool {
                index
                    .track(tid)
                    .is_some_and(|t| scope != SoundViewScope::Mine || allow.allows(t.album_idx))
            };
            if !check_visible(&seed_a_owned) {
                return Ok::<_, SoundError>(None);
            }
            if let Some(ref b) = seed_b_for_cpu
                && !check_visible(b)
            {
                return Ok(None);
            }
            if let Some(ref c) = avoid_c_for_cpu
                && !check_visible(c)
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
            Ok(index.alchemy_in(
                &seed_a_owned,
                seed_b_for_cpu.as_deref().map(|id| (id, b_weight)),
                avoid_c_for_cpu.as_deref().map(|id| (id, c_weight)),
                allow,
                pool_limit,
                ALCHEMY_MAX_DISTANCE,
                &|track| {
                    if skips_for_cpu.is_rested(&track.track_id) {
                        return true;
                    }
                    let album = index.album(track.album_idx);
                    let artist_mbid = index
                        .track_artist_mbid(track)
                        .or_else(|| index.artist(album.artist_idx).mbid.as_deref());
                    if feedback_for_cpu
                        .hides_album(album.release_group_mbid.as_deref(), artist_mbid)
                    {
                        return true;
                    }
                    is_restricted_unplayable(
                        own_allow.as_ref(),
                        extra_playable.as_ref(),
                        track.album_idx,
                        &track.track_id,
                    )
                },
            ))
        })
        .await?
        .ok_or(SoundApiError::SoundOff)??
        .ok_or(SoundApiError::NotFound)?;

    let mut hits = result.hits;
    if !hits.is_empty() && (novelty != AlchemyNovelty::Balanced || !skips.demoted.is_empty()) {
        let play_counts: HashMap<String, i64> = if novelty != AlchemyNovelty::Balanced {
            let cand_ids: Vec<String> = hits.iter().map(|h| h.track_id.clone()).collect();
            let ids_json = serde_json::to_string(&cand_ids)
                .map_err(|e| SoundApiError::Internal(e.to_string()))?;
            let user_id = caller.user_id().to_owned();
            deps.db
                .read("sound.alchemy.play_stats", move |conn| {
                    let rows = conn
                        .prepare_cached(sql::TRACK_PLAY_STATS.text())?
                        .query_map(params![user_id, ids_json], sql::TrackPlayStatRow::read)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok::<_, DbError>(
                        rows.into_iter()
                            .map(|r| (r.track_id, r.play_count))
                            .collect(),
                    )
                })
                .await?
        } else {
            HashMap::new()
        };

        hits.sort_by(|a, b| {
            let pa = play_counts.get(&a.track_id).copied().unwrap_or(0);
            let pb = play_counts.get(&b.track_id).copied().unwrap_or(0);
            let sa = novelty_score(a.distance, pa, novelty) + skips.penalty(&a.track_id);
            let sb = novelty_score(b.distance, pb, novelty) + skips.penalty(&b.track_id);
            sa.total_cmp(&sb).then_with(|| a.track_id.cmp(&b.track_id))
        });
        hits.truncate(limit);
    }

    let raw_ids: Vec<String> = hits.iter().map(|h| h.track_id.clone()).collect();
    let upgraded_ids = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        scope,
        now_ms,
        raw_ids,
        false,
        |cand| {
            cand.candidate_track_id != seed_a
                && seed_b.as_deref() != Some(cand.candidate_track_id)
                && avoid_c.as_deref() != Some(cand.candidate_track_id)
                && !skips.is_rested(cand.candidate_track_id)
                && !feedback.hides_album(cand.release_group_mbid, cand.artist_mbid)
        },
    )
    .await?;
    let mut hydrated = hydrate_tracks(deps, caller, scope, &upgraded_ids).await?;

    let mut tracks = Vec::with_capacity(hits.len());
    for (hit, chosen_id) in hits.into_iter().zip(upgraded_ids) {
        let Some(item) = hydrated.remove(&chosen_id) else {
            continue;
        };
        tracks.push(AlchemyTrackItem {
            track: item,
            distance: hit.distance,
            closeness: hit.closeness,
            shared_tags: hit.shared_tags.into_iter().map(str::to_owned).collect(),
        });
    }

    Ok(AlchemyResponse {
        tracks,
        top_tags: result.top_tags,
    })
}

fn novelty_score(distance: f32, play_count: i64, novelty: AlchemyNovelty) -> f32 {
    match novelty {
        AlchemyNovelty::Balanced => distance,
        AlchemyNovelty::Familiar => {
            // Pull previously played favorites closer (up to -0.06).
            let bonus = ((play_count.max(0) as f32).ln_1p() * 0.025).min(0.06);
            (distance - bonus).max(0.0)
        }
        AlchemyNovelty::DeepCuts => {
            // Penalize heavily played tracks so unplayed deep cuts rise cleanly.
            let penalty = if play_count == 0 {
                0.0
            } else {
                0.04 + ((play_count as f32).ln_1p() * 0.02).min(0.06)
            };
            distance + penalty
        }
    }
}
