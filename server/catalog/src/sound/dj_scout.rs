//! Scout Queue DJ: unowned Discover pool (YouTube / lazy 30s preview) and
//! `MAY_PLAY`-gated unowned server tracks, with ZERO outbound HTTP calls.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::runtime_config::sections::LibraryMode;
use droppedneedle_library::holdings::LibraryPlace;
use droppedneedle_library::sound::{Closeness, SoundIndex, SoundViewScope};
use droppedneedle_media::stream::local_files::may_play_on;

use super::dj::{BOUNDED_CANDIDATE_POOL, clip_trace, closeness_word, rated_below, unit_distance};
use super::map::hydrate_tracks;
use super::models::{
    DjDiscoverTrack, DjPick, DjPickKind, DjPicksRequest, DjPicksResponse, QueueDjMode,
};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::engine::candidate::Candidate;
use crate::discover::engine::{pool_store, reason};
use crate::discover::feedback::Feedback;
use crate::discover::listening::{AlbumFacts, AlbumRow, gate};
use crate::discover::mixes;
use crate::discover::models::MixTrackKind;
use crate::discover::skips::SkipProfile;

/// Verify a Discover pool [`Candidate`] passes `gate::may_offer` against kept
/// release-group facts (fail-closed when facts reject it).
fn candidate_may_offer(
    candidate: &Candidate,
    facts: &HashMap<String, Vec<pool_store::GroupFacts>>,
) -> bool {
    let Some(entries) = facts.get(&candidate.release_group_mbid) else {
        let row = AlbumRow {
            release_group_mbid: candidate.release_group_mbid.clone(),
            title: candidate.title.clone(),
            artist_name: candidate.artist_name.clone(),
            artist_mbid: Some(candidate.artist_mbid.clone()),
            facts: AlbumFacts {
                primary_type: candidate.primary_type.clone(),
                credited_artist_mbids: (!candidate.credited_artist_mbids.is_empty())
                    .then(|| candidate.credited_artist_mbids.clone()),
                ..AlbumFacts::default()
            },
        };
        return gate::may_offer(&row, &candidate.artist_mbid);
    };
    entries.iter().any(|gf| {
        let row = AlbumRow {
            release_group_mbid: candidate.release_group_mbid.clone(),
            title: candidate.title.clone(),
            artist_name: candidate.artist_name.clone(),
            artist_mbid: Some(candidate.artist_mbid.clone()),
            facts: AlbumFacts {
                primary_type: gf
                    .primary_type
                    .clone()
                    .or_else(|| candidate.primary_type.clone()),
                secondary_types: gf.secondary_types.clone(),
                first_release_date: gf.first_release_date.clone(),
                listeners: gf.listeners,
                credited_artist_mbids: gf.credited_artist_mbids.clone(),
            },
        };
        gate::may_offer(&row, &candidate.artist_mbid)
    })
}

/// Scout DJ:
/// - Tier 1 (YouTube on + Discover pool): `DiscoverYoutube`
/// - Tier 2 (YouTube off + `include_previews != false` + Discover pool): `DiscoverPreview`
/// - Tier 3 (`include_previews == false` or Discover pool empty): nearest unowned
///   `ServerTrack` strictly gated by `may_play_on` (for restricted users),
///   `USER_REMOVED_ALBUMS` (for Whole-mode users), `Feedback`, `SkipProfile`,
///   and `min_rating`.
///
/// Makes ZERO outbound HTTP calls.
#[allow(clippy::too_many_arguments)]
pub(super) async fn scout_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    cur_id: &str,
    index: Arc<SoundIndex>,
    skips: &SkipProfile,
    exclude: &HashSet<String>,
) -> Result<DjPicksResponse, SoundApiError> {
    let now_ms = deps.clock.now_ms();
    let limit = req.limit.unwrap_or(2);
    let youtube_enabled = deps
        .youtube
        .read()
        .is_some_and(|yt| yt.enabled && yt.api_enabled && !yt.api_key.expose().trim().is_empty());
    let include_previews = req.include_previews.unwrap_or(true);
    let feedback = Feedback::load(&deps.db, caller.user_id(), now_ms).await?;

    // Tiers 1 & 2: caller's strictly private Discover pool (zero outbound HTTP!).
    if youtube_enabled || include_previews {
        let tier_kind = if youtube_enabled {
            DjPickKind::DiscoverYoutube
        } else {
            DjPickKind::DiscoverPreview
        };
        let discover_picks =
            scout_discover_pool(deps, caller, &feedback, exclude, tier_kind, now_ms, limit).await?;
        if !discover_picks.is_empty() {
            return Ok(DjPicksResponse {
                mode: QueueDjMode::Scout,
                picks: discover_picks,
                status_note: None,
            });
        }
    }

    // Tier 3: playable server tracks outside caller's own library.
    if index.track(cur_id).is_none() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Scout,
            picks: Vec::new(),
            status_note: Some("Current track has not been analysed yet".to_owned()),
        });
    }

    let removed_albums: HashSet<String> = if caller.library_mode() == LibraryMode::Whole {
        let user = caller.user_id().to_owned();
        deps.db
            .read("sound.dj.scout.removed", move |conn| {
                conn.prepare_cached(sql::USER_REMOVED_ALBUMS.text())?
                    .query_map([user], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<HashSet<String>>>()
                    .map_err(DbError::from)
            })
            .await?
    } else {
        HashSet::new()
    };

    let cur_owned = cur_id.to_owned();
    let excl = exclude.clone();
    let skips_clone = skips.clone();
    let fb = feedback.clone();

    let (index, candidates) = deps
        .sound_search
        .query_index_for(caller, SoundViewScope::Mine, move |idx, own_allow| {
            let (Some(cur_vec), Some(cur_track)) =
                (idx.track_vector(&cur_owned), idx.track(&cur_owned))
            else {
                return (Arc::clone(idx), Vec::new());
            };
            let mut scored: Vec<(f32, f32, usize)> = Vec::new();
            for (pos, track) in idx.tracks().iter().enumerate() {
                // Must be outside caller's own library and never explicitly removed.
                if own_allow.allows(track.album_idx) {
                    continue;
                }
                let album = idx.album(track.album_idx);
                if removed_albums.contains(&album.id)
                    || excl.contains(&track.track_id)
                    || skips_clone.is_rested(&track.track_id)
                    || track.same_song(cur_track)
                {
                    continue;
                }
                let artist_mbid = track
                    .artist_mbid
                    .as_deref()
                    .or_else(|| idx.artist(track.artist_idx).mbid.as_deref())
                    .or_else(|| idx.artist(album.artist_idx).mbid.as_deref());
                if fb.hides_album(album.release_group_mbid.as_deref(), artist_mbid) {
                    continue;
                }
                let Some(cand_vec) = idx.vector_at(pos) else {
                    continue;
                };
                let dist = unit_distance(cur_vec, cand_vec);
                let score = dist + skips_clone.penalty(&track.track_id);
                scored.push((score, dist, pos));
            }
            scored.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| idx.tracks()[a.2].track_id.cmp(&idx.tracks()[b.2].track_id))
            });
            scored.truncate(BOUNDED_CANDIDATE_POOL);
            let out = scored
                .into_iter()
                .map(|(_, dist, pos)| {
                    let t = &idx.tracks()[pos];
                    (t.track_id.clone(), dist, t.artist_idx, pos)
                })
                .collect();
            (Arc::clone(idx), out)
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?;

    if candidates.is_empty() {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Scout,
            picks: Vec::new(),
            status_note: Some("No unowned tracks available to scout right now".to_owned()),
        });
    }

    let cand_ids: Vec<String> = candidates.iter().map(|(id, ..)| id.clone()).collect();
    let below = rated_below(deps, caller.user_id(), req.min_rating, &cand_ids).await?;

    // Security invariant: restricted users ONLY receive server tracks
    // permitted by `MAY_PLAY`.
    let allowed_may_play: Option<HashSet<String>> = if caller.restricted() {
        let user = caller.user_id().to_owned();
        let ids_for_sql = cand_ids.clone();
        let allowed = deps
            .db
            .read("sound.dj.scout.may_play", move |conn| {
                Ok::<_, DbError>(may_play_on(conn, &user, &ids_for_sql, now_ms)?)
            })
            .await?;
        Some(allowed)
    } else {
        None
    };

    let mut picked: Vec<(String, f32)> = Vec::with_capacity(limit);
    let mut picked_positions: Vec<usize> = Vec::with_capacity(limit);
    let mut seen_artists: HashSet<u32> = HashSet::new();
    for (track_id, dist, artist_idx, pos) in candidates {
        if picked.len() >= limit {
            break;
        }
        if below.contains(&track_id) {
            continue;
        }
        if let Some(allowed) = allowed_may_play.as_ref()
            && !allowed.contains(&track_id)
        {
            continue;
        }
        if !seen_artists.insert(artist_idx) {
            continue;
        }
        let cand = &index.tracks()[pos];
        if picked_positions
            .iter()
            .any(|&other| cand.same_song(&index.tracks()[other]))
        {
            continue;
        }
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

    let ids: Vec<String> = picked.iter().map(|(id, _)| id.clone()).collect();
    let mut hydrated = hydrate_tracks(deps, caller, SoundViewScope::Server, &ids).await?;
    let mut picks = Vec::with_capacity(picked.len());
    for (track_id, dist) in picked {
        let Some(item) = hydrated.remove(&track_id) else {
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

/// Read up to `limit` unowned Discover picks strictly for `caller` from kept
/// Daily Mix `New` tracks and ranked `catalog_discover_candidates` with zero
/// outbound HTTP calls.
async fn scout_discover_pool(
    deps: &SoundDeps,
    caller: &Principal,
    feedback: &Feedback,
    exclude: &HashSet<String>,
    kind: DjPickKind,
    now_ms: i64,
    limit: usize,
) -> Result<Vec<DjPick>, SoundApiError> {
    let mut picks: Vec<DjPick> = Vec::with_capacity(limit);
    let mut seen_artists: HashSet<String> = HashSet::new();
    let mut seen_groups: HashSet<String> = HashSet::new();

    // 1. Kept Daily Mix new tracks (already have concrete track titles).
    let mixes = mixes::store::kept(&deps.db, caller.user_id()).await?;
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
            if track.kind != MixTrackKind::New {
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
            if let Some(ref group) = rg
                && (owned_mix_groups.contains(group)
                    || exclude.contains(group)
                    || !seen_groups.insert(group.clone()))
            {
                continue;
            }
            let artist_key = artist_mbid
                .clone()
                .unwrap_or_else(|| track.artist_name.to_ascii_lowercase());
            if !seen_artists.insert(artist_key) {
                continue;
            }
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

    if picks.len() >= limit {
        return Ok(picks);
    }

    // 2. Ranked Discover candidate pool (`pool_store::ranked` already applies
    //    owned/fetching/later/feedback/reason gates).
    let ranked = pool_store::ranked(&deps.db, caller.user_id(), now_ms).await?;
    if ranked.is_empty() {
        return Ok(picks);
    }
    let seeds = pool_store::seed_ids(&deps.db, caller.user_id()).await?;
    let groups: Vec<String> = ranked
        .iter()
        .take(32)
        .map(|c| c.release_group_mbid.clone())
        .collect();
    let facts = if groups.is_empty() {
        HashMap::new()
    } else {
        pool_store::group_facts(&deps.db, &groups).await?
    };

    for candidate in ranked.into_iter().take(32) {
        if picks.len() >= limit {
            break;
        }
        let rg = candidate.release_group_mbid.as_str();
        if exclude.contains(rg) || !seen_groups.insert(rg.to_owned()) {
            continue;
        }
        if !candidate_may_offer(&candidate, &facts) {
            continue;
        }
        let artist_key = candidate.artist_mbid.to_ascii_lowercase();
        if !seen_artists.insert(artist_key) {
            continue;
        }
        let Some(pick_reason) = reason::reason(&candidate, &seeds) else {
            continue;
        };
        let trace = clip_trace(&format!(
            "Discover · {}",
            pick_reason.line.trim_end_matches('.')
        ));
        let cover_url = Some(format!("/api/v3/covers/release-group/{rg}"));
        picks.push(DjPick {
            kind,
            trace,
            track: None,
            discover: Some(DjDiscoverTrack {
                title: candidate.title.clone(),
                artist_name: candidate.artist_name,
                artist_mbid: Some(candidate.artist_mbid),
                album_title: Some(candidate.title),
                release_group_mbid: Some(candidate.release_group_mbid),
                duration_seconds: None,
                cover_url,
            }),
        });
    }

    Ok(picks)
}
