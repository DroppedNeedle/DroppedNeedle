//! Lineage Queue DJ: 1-hop and bounded 2-hop MusicBrainz band links inside the
//! caller's library, falling back to `catalog_artist_neighbours`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_library::sound::{SoundIndex, SoundViewScope};
use rusqlite::params;

use super::dj::{
    BOUNDED_CANDIDATE_POOL, clip_trace, local_pick_kind, rated_below, short_label, skit_penalty,
    unit_distance,
};
use super::map::hydrate_tracks;
use super::models::{DjPick, DjPicksRequest, DjPicksResponse, QueueDjMode};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::listening::band_links::{BandLinkKind, LinkDirection};
use crate::discover::skips::SkipProfile;

/// Cosine-distance ceiling for `Lineage` DJ picks so unrelated tracks never slip in.
const LINEAGE_MAX_DIST: f32 = 0.25;
/// Cosine-distance penalty for ended band links in `Lineage` DJ.
const LINEAGE_ENDED_PENALTY: f32 = 0.04;
/// Per-rank distance weighting step for `catalog_artist_neighbours` fallback.
const LINEAGE_NEIGHBOUR_RANK_STEP: f32 = 0.003;
/// Maximum 1-hop members or bands before skipping 2-hop expansion.
const LINEAGE_MAX_MEMBERS_FOR_2HOP: usize = 12;
/// Maximum 1-hop bridges per direction queried in the batched 2-hop band-link lookup.
const LINEAGE_2HOP_MEMBER_CAP: usize = 8;
/// Maximum ListenBrainz Labs neighbours inspected by `Lineage` fallback.
const LINEAGE_NEIGHBOUR_CAP: i64 = 30;

/// One linked artist candidate for `Lineage` DJ.
#[derive(Debug, Clone)]
struct LineageArtist {
    trace: String,
    ended: bool,
    hop: u8,
    rank_penalty: f32,
}

/// Fetch PK-indexed `catalog_band_links` rows for a bounded list of lowercased
/// artist MBIDs.
async fn read_band_links(
    deps: &SoundDeps,
    mbids: &[String],
) -> Result<Vec<sql::BandLinkRow>, SoundApiError> {
    if mbids.is_empty() {
        return Ok(Vec::new());
    }
    let json = serde_json::to_string(mbids).map_err(|e| SoundApiError::Internal(e.to_string()))?;
    let rows = deps
        .db
        .read("sound.dj.band_links", move |conn| {
            conn.prepare_cached(sql::BAND_LINKS_FOR_ARTISTS.text())?
                .query_map([json], sql::BandLinkRow::read)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(DbError::from)
        })
        .await?;
    Ok(rows)
}

/// Lineage DJ: follow 1-hop and bounded 2-hop MusicBrainz band links inside
/// the caller's library, falling back to `catalog_artist_neighbours`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn lineage_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    scope: SoundViewScope,
    cur_id: &str,
    index: Arc<SoundIndex>,
    skips: &SkipProfile,
    exclude: &HashSet<String>,
) -> Result<DjPicksResponse, SoundApiError> {
    let Some(cur_track) = index.track(cur_id) else {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Lineage,
            picks: Vec::new(),
            status_note: Some("Current track has not been analysed yet".to_owned()),
        });
    };
    let album_artist = index.artist(index.album(cur_track.album_idx).artist_idx);
    let track_artist = index.artist(cur_track.artist_idx);
    let Some(seed_mbid) = index
        .track_artist_mbid(cur_track)
        .or_else(|| album_artist.mbid.as_deref())
        .map(str::to_owned)
    else {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Lineage,
            picks: Vec::new(),
            status_note: Some("Current artist is not linked to MusicBrainz yet".to_owned()),
        });
    };
    let seed_name = if !track_artist.name.trim().is_empty() {
        track_artist.name.trim().to_owned()
    } else {
        album_artist.name.trim().to_owned()
    };
    let limit = req.limit.unwrap_or(2);

    // 1-hop band links (PK-indexed).
    let hop1 = read_band_links(deps, std::slice::from_ref(&seed_mbid)).await?;
    let mut linked: HashMap<String, LineageArtist> = HashMap::new();
    let mut hop1_members: Vec<(String, String, bool)> = Vec::new();
    let mut hop1_bands: Vec<(String, String, bool)> = Vec::new();
    for row in hop1 {
        let target = row.linked_mbid.trim().to_ascii_lowercase();
        if target.is_empty() || target == seed_mbid {
            continue;
        }
        let trace = match (row.kind, row.direction) {
            (BandLinkKind::IsPerson, _) => {
                clip_trace(&format!("{} alias", short_label(&seed_name, 38)))
            }
            (BandLinkKind::Subgroup, _) => {
                clip_trace(&format!("With {}", short_label(&seed_name, 42)))
            }
            (_, LinkDirection::Forward) => {
                hop1_bands.push((target.clone(), row.linked_name.clone(), row.ended));
                clip_trace(&format!("With {}", short_label(&seed_name, 42)))
            }
            (_, LinkDirection::Backward) => {
                hop1_members.push((target.clone(), row.linked_name.clone(), row.ended));
                clip_trace(&format!("Member of {}", short_label(&seed_name, 37)))
            }
        };
        linked
            .entry(target)
            .and_modify(|existing| {
                if !row.ended && existing.ended {
                    existing.ended = false;
                    existing.trace = trace.clone();
                }
            })
            .or_insert(LineageArtist {
                trace,
                ended: row.ended,
                hop: 1,
                rank_penalty: 0.0,
            });
    }

    // Symmetric bounded 2-hop expansion in one batched read:
    // - Band -> Member (Backward) -> Other Band (Forward)
    // - Solo -> Band (Forward) -> Bandmate (Backward)
    let mut bridges: HashMap<String, (String, bool, LinkDirection)> = HashMap::new();
    if !hop1_members.is_empty() && hop1_members.len() <= LINEAGE_MAX_MEMBERS_FOR_2HOP {
        hop1_members.sort_by_key(|(_, _, ended)| *ended);
        hop1_members.truncate(LINEAGE_2HOP_MEMBER_CAP);
        for (mbid, name, ended) in hop1_members {
            bridges.insert(mbid, (name, ended, LinkDirection::Forward));
        }
    }
    if !hop1_bands.is_empty() && hop1_bands.len() <= LINEAGE_MAX_MEMBERS_FOR_2HOP {
        hop1_bands.sort_by_key(|(_, _, ended)| *ended);
        hop1_bands.truncate(LINEAGE_2HOP_MEMBER_CAP);
        for (mbid, name, ended) in hop1_bands {
            bridges
                .entry(mbid)
                .or_insert((name, ended, LinkDirection::Backward));
        }
    }
    if !bridges.is_empty() {
        let mut bridge_ids: Vec<String> = bridges.keys().cloned().collect();
        bridge_ids.sort();
        let hop2 = read_band_links(deps, &bridge_ids).await?;
        let mut backward_counts: HashMap<&str, usize> = HashMap::new();
        for row in &hop2 {
            if row.direction == LinkDirection::Backward {
                *backward_counts.entry(row.artist_mbid.as_str()).or_default() += 1;
            }
        }
        for row in &hop2 {
            let Some((bridge_name, hop1_ended, wanted_dir)) = bridges.get(&row.artist_mbid) else {
                continue;
            };
            if row.direction != *wanted_dir {
                continue;
            }
            if *wanted_dir == LinkDirection::Backward
                && backward_counts
                    .get(row.artist_mbid.as_str())
                    .copied()
                    .unwrap_or(0)
                    > LINEAGE_MAX_MEMBERS_FOR_2HOP
            {
                continue;
            }
            let target = row.linked_mbid.trim().to_ascii_lowercase();
            if target.is_empty() || target == seed_mbid {
                continue;
            }
            let ended = *hop1_ended || row.ended;
            let trace = clip_trace(&format!("Via {}", short_label(bridge_name, 43)));
            linked
                .entry(target)
                .and_modify(|existing| {
                    if existing.hop == 2 && !ended && existing.ended {
                        existing.ended = false;
                        existing.trace = trace.clone();
                    }
                })
                .or_insert(LineageArtist {
                    trace,
                    ended,
                    hop: 2,
                    rank_penalty: 0.0,
                });
        }
    }

    let mut picks = intersect_lineage_artists(
        deps,
        caller,
        req.min_rating,
        scope,
        cur_id,
        skips,
        exclude,
        &linked,
        limit,
    )
    .await?;

    // Fallback to PK-indexed `catalog_artist_neighbours` when band links found nothing.
    if picks.is_empty() {
        let seed_for_sql = seed_mbid.clone();
        let neighbours = deps
            .db
            .read("sound.dj.artist_neighbours", move |conn| {
                conn.prepare_cached(sql::ARTIST_NEIGHBOURS.text())?
                    .query_map(
                        params![seed_for_sql, LINEAGE_NEIGHBOUR_CAP],
                        sql::ArtistNeighbourRow::read,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(DbError::from)
            })
            .await?;
        let mut fallback_map: HashMap<String, LineageArtist> = HashMap::new();
        let close_trace = clip_trace(&format!("Close to {}", short_label(&seed_name, 38)));
        for (rank, row) in neighbours.into_iter().enumerate() {
            let mbid = row.neighbour_mbid.trim().to_ascii_lowercase();
            if !mbid.is_empty() && mbid != seed_mbid {
                fallback_map.entry(mbid).or_insert_with(|| LineageArtist {
                    trace: close_trace.clone(),
                    ended: false,
                    hop: 1,
                    rank_penalty: rank as f32 * LINEAGE_NEIGHBOUR_RANK_STEP,
                });
            }
        }
        if !fallback_map.is_empty() {
            picks = intersect_lineage_artists(
                deps,
                caller,
                req.min_rating,
                scope,
                cur_id,
                skips,
                exclude,
                &fallback_map,
                limit,
            )
            .await?;
        }
    }

    let status_note = picks
        .is_empty()
        .then(|| "No linked or neighbouring artists found in your library".to_owned());
    Ok(DjPicksResponse {
        mode: QueueDjMode::Lineage,
        picks,
        status_note,
    })
}

/// Intersect `artists` (by lowercased MBID) against `SoundIndex` under `scope`,
/// ranking by acoustic distance + ended penalty + skip penalty, max 1 per linked artist.
#[allow(clippy::too_many_arguments)]
async fn intersect_lineage_artists(
    deps: &SoundDeps,
    caller: &Principal,
    min_rating: Option<u8>,
    scope: SoundViewScope,
    cur_id: &str,
    skips: &SkipProfile,
    exclude: &HashSet<String>,
    artists: &HashMap<String, LineageArtist>,
    limit: usize,
) -> Result<Vec<DjPick>, SoundApiError> {
    if artists.is_empty() {
        return Ok(Vec::new());
    }
    let cur_owned = cur_id.to_owned();
    let excl = exclude.clone();
    let skips_clone = skips.clone();
    let artist_map = artists.clone();

    let (index, candidates) = deps
        .sound_search
        .query_index_for(caller, scope, move |idx, allow| {
            let (Some(cur_vec), Some(cur_track)) =
                (idx.track_vector(&cur_owned), idx.track(&cur_owned))
            else {
                return (Arc::clone(idx), Vec::new());
            };
            // Pre-map linked MBIDs onto interned `artist_idx` (~3k entries)
            // before scanning tracks to avoid 300k string hash lookups.
            let mut linked_by_artist: HashMap<u32, (&str, &LineageArtist)> = HashMap::new();
            for (artist_idx, artist) in idx.artists().iter().enumerate() {
                if let Some(mbid) = artist.mbid.as_deref()
                    && let Some(link) = artist_map.get(mbid)
                {
                    linked_by_artist.insert(artist_idx as u32, (mbid, link));
                }
            }
            if linked_by_artist.is_empty() {
                return (Arc::clone(idx), Vec::new());
            }

            let mut scored: Vec<(f32, u8, String, String, usize)> = Vec::new();
            for (pos, track) in idx.tracks().iter().enumerate() {
                if !allow.allows(track.album_idx)
                    || excl.contains(&track.track_id)
                    || skips_clone.is_rested(&track.track_id)
                    || track.same_song(cur_track)
                {
                    continue;
                }
                let matched = linked_by_artist
                    .get(&track.artist_idx)
                    .or_else(|| linked_by_artist.get(&idx.album(track.album_idx).artist_idx));
                let Some(&(matched_mbid, link)) = matched else {
                    continue;
                };
                let Some(cand_vec) = idx.vector_at(pos) else {
                    continue;
                };
                let dist = unit_distance(cur_vec, cand_vec);
                if dist > LINEAGE_MAX_DIST {
                    continue;
                }
                let ended_pen = if link.ended {
                    LINEAGE_ENDED_PENALTY
                } else {
                    0.0
                };
                let score = dist
                    + ended_pen
                    + link.rank_penalty
                    + skit_penalty(track.duration_s)
                    + skips_clone.penalty(&track.track_id);
                scored.push((
                    score,
                    link.hop,
                    matched_mbid.to_owned(),
                    link.trace.clone(),
                    pos,
                ));
            }
            let cmp = |a: &(f32, u8, String, String, usize),
                       b: &(f32, u8, String, String, usize)| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| idx.tracks()[a.4].track_id.cmp(&idx.tracks()[b.4].track_id))
            };
            if scored.len() > BOUNDED_CANDIDATE_POOL {
                scored.select_nth_unstable_by(BOUNDED_CANDIDATE_POOL, cmp);
                scored.truncate(BOUNDED_CANDIDATE_POOL);
            }
            scored.sort_by(cmp);
            let out = scored
                .into_iter()
                .map(|(_, _, mbid, trace, pos)| {
                    (idx.tracks()[pos].track_id.clone(), mbid, trace, pos)
                })
                .collect();
            (Arc::clone(idx), out)
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?;

    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let cand_ids: Vec<String> = candidates.iter().map(|(id, ..)| id.clone()).collect();
    let below = rated_below(deps, caller.user_id(), min_rating, &cand_ids).await?;

    let mut picked: Vec<(String, String)> = Vec::with_capacity(limit);
    let mut picked_positions: Vec<usize> = Vec::with_capacity(limit);
    let mut seen_mbids: HashSet<String> = HashSet::new();
    for (track_id, mbid, trace, pos) in candidates {
        if picked.len() >= limit {
            break;
        }
        if below.contains(&track_id) || !seen_mbids.insert(mbid) {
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
        picked.push((track_id, trace));
    }
    if picked.is_empty() {
        return Ok(Vec::new());
    }

    let ids: Vec<String> = picked.iter().map(|(id, _)| id.clone()).collect();
    let mut hydrated = hydrate_tracks(deps, caller, scope, &ids).await?;
    let mut out = Vec::with_capacity(picked.len());
    for (track_id, trace) in picked {
        let Some(item) = hydrated.remove(&track_id) else {
            continue;
        };
        out.push(DjPick {
            kind: local_pick_kind(item.place),
            trace,
            track: Some(item),
            discover: None,
        });
    }
    Ok(out)
}
