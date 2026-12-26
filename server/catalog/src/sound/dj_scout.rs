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
use rusqlite::params;

use super::dj::{
    BOUNDED_CANDIDATE_POOL, clip_trace, closeness_word, rated_below, skit_penalty, unit_distance,
};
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

/// Cosine-distance ceiling for Tier 3 unowned `ServerTrack` scout picks.
const SCOUT_SERVER_MAX_DIST: f32 = 0.25;
/// Neighbour rows inspected when acoustically boosting Tier 1-2 Discover candidates.
const SCOUT_NEIGHBOUR_CAP: i64 = 30;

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
///   `USER_REMOVED_ALBUMS` (for Whole-mode users), `USER_REMOVED_SONGS`,
///   `Feedback`, `SkipProfile`, and `min_rating`.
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
        let discover_picks = scout_discover_pool(
            deps, caller, cur_id, &index, &feedback, exclude, tier_kind, now_ms, limit,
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
    if index.track(cur_id).is_none() {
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
                if own_allow.allows_track(track) {
                    continue;
                }
                let album = idx.album(track.album_idx);
                if removed_albums.contains(&album.id)
                    || removed_songs.contains(&track.track_id)
                    || excl.contains(&track.track_id)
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
                if dist > SCOUT_SERVER_MAX_DIST {
                    continue;
                }
                let score =
                    dist + skit_penalty(track.duration_s) + skips_clone.penalty(&track.track_id);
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
        if seen_artists.contains(&artist_idx) {
            continue;
        }
        let cand = &index.tracks()[pos];
        if picked_positions
            .iter()
            .any(|&other| cand.same_song(&index.tracks()[other]))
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
/// Daily Mix `New` tracks (ordered by acoustic affinity to `cur_id`) and, only
/// when no track-level candidate exists, from acoustically boosted
/// `catalog_discover_candidates` - with zero outbound HTTP calls.
#[allow(clippy::too_many_arguments)]
async fn scout_discover_pool(
    deps: &SoundDeps,
    caller: &Principal,
    cur_id: &str,
    index: &SoundIndex,
    feedback: &Feedback,
    exclude: &HashSet<String>,
    kind: DjPickKind,
    now_ms: i64,
    limit: usize,
) -> Result<Vec<DjPick>, SoundApiError> {
    let mut picks: Vec<DjPick> = Vec::with_capacity(limit);
    let mut seen_artists: HashSet<String> = HashSet::new();
    let mut seen_groups: HashSet<String> = HashSet::new();

    // 1. Kept Daily Mix new tracks (real track titles), ranking mixes by mean
    //    cosine distance from `cur_id` to each mix's local tracks in RAM.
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
                    || seen_groups.contains(group))
            {
                continue;
            }
            let artist_key = artist_mbid
                .clone()
                .unwrap_or_else(|| track.artist_name.to_ascii_lowercase());
            if seen_artists.contains(&artist_key) {
                continue;
            }
            if let Some(ref group) = rg {
                seen_groups.insert(group.clone());
            }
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

    // Prefer real track candidates over bare release-group album titles:
    // only fall back to album-level candidates when no track candidate exists.
    if !picks.is_empty() {
        return Ok(picks);
    }

    // 2. Ranked Discover candidate pool (`pool_store::ranked` already applies
    //    owned/fetching/later/feedback/reason gates). Boost candidates matching
    //    `cur_track`'s artist or `catalog_artist_neighbours`, and filter
    //    `exclude` BEFORE taking the 32-item window.
    let ranked = pool_store::ranked(&deps.db, caller.user_id(), now_ms).await?;
    if ranked.is_empty() {
        return Ok(picks);
    }
    let cur_artist_mbid: Option<String> = index.track(cur_id).and_then(|t| {
        index
            .track_artist_mbid(t)
            .or_else(|| {
                index
                    .artist(index.album(t.album_idx).artist_idx)
                    .mbid
                    .as_deref()
            })
            .map(str::to_owned)
    });
    let neighbour_ranks: HashMap<String, usize> = if let Some(ref seed_mbid) = cur_artist_mbid {
        let seed_sql = seed_mbid.clone();
        let rows = deps
            .db
            .read("sound.dj.scout.neighbours", move |conn| {
                conn.prepare_cached(sql::ARTIST_NEIGHBOURS.text())?
                    .query_map(
                        params![seed_sql, SCOUT_NEIGHBOUR_CAP],
                        sql::ArtistNeighbourRow::read,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(DbError::from)
            })
            .await?;
        let mut map = HashMap::with_capacity(rows.len());
        for (rank, row) in rows.into_iter().enumerate() {
            let mbid = row.neighbour_mbid.trim().to_ascii_lowercase();
            if !mbid.is_empty() {
                map.entry(mbid).or_insert(rank);
            }
        }
        map
    } else {
        HashMap::new()
    };

    let mut boosted: Vec<(u8, usize, usize, Candidate)> = ranked
        .into_iter()
        .enumerate()
        .filter(|(_, c)| !exclude.contains(c.release_group_mbid.as_str()))
        .map(|(orig_rank, c)| {
            let cand_artist = c.artist_mbid.to_ascii_lowercase();
            let (tier, n_rank) = if cur_artist_mbid.as_deref() == Some(cand_artist.as_str()) {
                (0u8, 0usize)
            } else if let Some(&rank) = neighbour_ranks.get(&cand_artist) {
                (1u8, rank)
            } else {
                (2u8, usize::MAX)
            };
            (tier, n_rank, orig_rank, c)
        })
        .collect();
    boosted.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    let window: Vec<Candidate> = boosted.into_iter().take(32).map(|(_, _, _, c)| c).collect();
    if window.is_empty() {
        return Ok(picks);
    }

    let seeds = pool_store::seed_ids(&deps.db, caller.user_id()).await?;
    let groups: Vec<String> = window
        .iter()
        .map(|c| c.release_group_mbid.clone())
        .collect();
    let facts = pool_store::group_facts(&deps.db, &groups).await?;

    for candidate in window {
        if picks.len() >= limit {
            break;
        }
        let rg = candidate.release_group_mbid.as_str();
        if seen_groups.contains(rg) {
            continue;
        }
        if !candidate_may_offer(&candidate, &facts) {
            continue;
        }
        let artist_key = candidate.artist_mbid.to_ascii_lowercase();
        if seen_artists.contains(&artist_key) {
            continue;
        }
        let Some(pick_reason) = reason::reason(&candidate, &seeds) else {
            continue;
        };
        seen_groups.insert(rg.to_owned());
        seen_artists.insert(artist_key);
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
