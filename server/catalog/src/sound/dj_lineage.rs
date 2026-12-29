//! Lineage Queue DJ: 1-hop and bounded 2-hop MusicBrainz band links inside the
//! caller's library, falling back to `catalog_artist_neighbours`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_library::sound::SoundSearch;
use rusqlite::params;

use super::dj::{
    BOUNDED_CANDIDATE_POOL, DjCtx, apply_familiarity_and_rating, clip_trace, drift_scale,
    guard_swapped_ratings, local_pick_kind, short_label, skit_penalty, unit_distance,
};
use super::map::hydrate_tracks;
use super::mastering::{is_restricted_unplayable, prefer_best_mastered_copies_where};
use super::models::{DjPick, DjPicksRequest, DjPicksResponse, QueueDjMode};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::listening::band_links::{BandLinkKind, LinkDirection};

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

/// Deduplicated 1-hop bridge candidate (member or band) before applying the
/// `<= LINEAGE_MAX_MEMBERS_FOR_2HOP` hub guard and `LINEAGE_2HOP_MEMBER_CAP`.
struct Hop1Bridge {
    mbid: String,
    name: String,
    ended: bool,
    priority: u8,
}

const fn is_member_band_kind(kind: BandLinkKind) -> bool {
    matches!(
        kind,
        BandLinkKind::MemberOfBand | BandLinkKind::Founder | BandLinkKind::Collaboration
    )
}

const fn member_band_priority(kind: BandLinkKind) -> u8 {
    match kind {
        BandLinkKind::MemberOfBand => 0,
        BandLinkKind::Founder => 1,
        BandLinkKind::Collaboration => 2,
        BandLinkKind::Subgroup | BandLinkKind::IsPerson => 3,
    }
}

/// Deduplicate multi-kind `catalog_band_links` rows for the same lowercased
/// target MBID (`ended &= row.ended`, preferring active then highest-priority
/// label, matching `discover/engine/sources/band_links.rs::of_role`).
fn upsert_hop1_bridge(
    list: &mut Vec<Hop1Bridge>,
    mbid: String,
    name: String,
    ended: bool,
    kind: BandLinkKind,
) {
    let priority = member_band_priority(kind);
    if let Some(existing) = list.iter_mut().find(|item| item.mbid == mbid) {
        let has_name = !name.trim().is_empty();
        let existing_empty = existing.name.trim().is_empty();
        let better_label =
            (!ended && existing.ended) || (ended == existing.ended && priority < existing.priority);
        existing.ended &= ended;
        if better_label {
            if has_name {
                existing.name = name;
            }
            existing.priority = priority;
        } else if existing_empty && has_name {
            existing.name = name;
        }
    } else {
        list.push(Hop1Bridge {
            mbid,
            name,
            ended,
            priority,
        });
    }
}

struct BridgeExpansion {
    name: String,
    ended: bool,
    wanted_dir: LinkDirection,
}

type BridgeExpansionMap = HashMap<String, BridgeExpansion>;

/// Reduce raw 1-hop `catalog_band_links` rows into deduplicated 1-hop linked
/// artists and bounded 2-hop bridge targets.
fn collect_hop1_links(
    seed_mbid: &str,
    seed_name: &str,
    hop1: &[sql::BandLinkRow],
) -> (HashMap<String, LineageArtist>, BridgeExpansionMap) {
    let mut linked: HashMap<String, LineageArtist> = HashMap::new();
    let mut hop1_members: Vec<Hop1Bridge> = Vec::new();
    let mut hop1_bands: Vec<Hop1Bridge> = Vec::new();
    for row in hop1 {
        let target = row.linked_mbid.trim().to_ascii_lowercase();
        if target.is_empty() || target == seed_mbid {
            continue;
        }
        let trace = match (row.kind, row.direction) {
            (BandLinkKind::IsPerson, _) => {
                clip_trace(&format!("{} alias", short_label(seed_name, 38)))
            }
            (BandLinkKind::Subgroup, _) => {
                clip_trace(&format!("With {}", short_label(seed_name, 42)))
            }
            (_, LinkDirection::Forward) => {
                upsert_hop1_bridge(
                    &mut hop1_bands,
                    target.clone(),
                    row.linked_name.clone(),
                    row.ended,
                    row.kind,
                );
                clip_trace(&format!("With {}", short_label(seed_name, 42)))
            }
            (_, LinkDirection::Backward) => {
                upsert_hop1_bridge(
                    &mut hop1_members,
                    target.clone(),
                    row.linked_name.clone(),
                    row.ended,
                    row.kind,
                );
                clip_trace(&format!("Member of {}", short_label(seed_name, 37)))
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
    let mut bridges: BridgeExpansionMap = HashMap::new();
    if !hop1_members.is_empty() && hop1_members.len() <= LINEAGE_MAX_MEMBERS_FOR_2HOP {
        hop1_members.sort_by_key(|b| (b.ended, b.priority));
        hop1_members.truncate(LINEAGE_2HOP_MEMBER_CAP);
        for bridge in hop1_members {
            bridges.insert(
                bridge.mbid,
                BridgeExpansion {
                    name: bridge.name,
                    ended: bridge.ended,
                    wanted_dir: LinkDirection::Forward,
                },
            );
        }
    }
    if !hop1_bands.is_empty() && hop1_bands.len() <= LINEAGE_MAX_MEMBERS_FOR_2HOP {
        hop1_bands.sort_by_key(|b| (b.ended, b.priority));
        hop1_bands.truncate(LINEAGE_2HOP_MEMBER_CAP);
        for bridge in hop1_bands {
            bridges.entry(bridge.mbid).or_insert(BridgeExpansion {
                name: bridge.name,
                ended: bridge.ended,
                wanted_dir: LinkDirection::Backward,
            });
        }
    }
    (linked, bridges)
}

/// Apply batched 2-hop `catalog_band_links` rows to `linked`, counting distinct
/// lowercased member/band backward links per bridge so multi-kind rows never
/// falsely trigger the orchestra hub guard.
fn apply_hop2_links(
    seed_mbid: &str,
    bridges: &BridgeExpansionMap,
    hop2: &[sql::BandLinkRow],
    linked: &mut HashMap<String, LineageArtist>,
) {
    let mut backward_distinct: HashMap<String, HashSet<String>> = HashMap::new();
    for row in hop2 {
        if row.direction == LinkDirection::Backward && is_member_band_kind(row.kind) {
            let source = row.artist_mbid.trim().to_ascii_lowercase();
            let target = row.linked_mbid.trim().to_ascii_lowercase();
            if !source.is_empty() && !target.is_empty() {
                backward_distinct.entry(source).or_default().insert(target);
            }
        }
    }
    for row in hop2 {
        if !is_member_band_kind(row.kind) {
            continue;
        }
        let source = row.artist_mbid.trim().to_ascii_lowercase();
        let Some(BridgeExpansion {
            name: bridge_name,
            ended: hop1_ended,
            wanted_dir,
        }) = bridges.get(&source)
        else {
            continue;
        };
        if row.direction != *wanted_dir {
            continue;
        }
        if *wanted_dir == LinkDirection::Backward
            && backward_distinct.get(&source).map_or(0, HashSet::len) > LINEAGE_MAX_MEMBERS_FOR_2HOP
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
pub(super) async fn lineage_picks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &DjPicksRequest,
    ctx: &DjCtx,
) -> Result<DjPicksResponse, SoundApiError> {
    let Some(cur_track) = ctx.index.track(&ctx.cur_id) else {
        return Ok(DjPicksResponse {
            mode: QueueDjMode::Lineage,
            picks: Vec::new(),
            status_note: Some("Current track has not been analysed yet".to_owned()),
        });
    };
    let album_artist = ctx
        .index
        .artist(ctx.index.album(cur_track.album_idx).artist_idx);
    let track_artist = ctx.index.artist(cur_track.artist_idx);
    let Some(seed_mbid) = ctx
        .index
        .track_artist_mbid(cur_track)
        .or(album_artist.mbid.as_deref())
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

    // 1-hop band links (PK-indexed) and symmetric bounded 2-hop expansion.
    let hop1 = read_band_links(deps, std::slice::from_ref(&seed_mbid)).await?;
    let (mut linked, bridges) = collect_hop1_links(&seed_mbid, &seed_name, &hop1);
    if !bridges.is_empty() {
        let mut bridge_ids: Vec<String> = bridges.keys().cloned().collect();
        bridge_ids.sort();
        let hop2 = read_band_links(deps, &bridge_ids).await?;
        apply_hop2_links(&seed_mbid, &bridges, &hop2, &mut linked);
    }

    let mut picks = intersect_lineage_artists(
        deps,
        caller,
        req.min_rating,
        req.play_unrated,
        ctx,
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
                req.play_unrated,
                ctx,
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

/// Intersect `artists` (by lowercased MBID) against `SoundIndex` in O(k) via
/// CSR `artist_track_indices` / `artist_album_indices`, enforcing `Feedback`,
/// `may_play_on` before truncation, `play_unrated`, `drift`, `familiarity`,
/// and Mastering-Aware copy preference.
async fn intersect_lineage_artists(
    deps: &SoundDeps,
    caller: &Principal,
    min_rating: Option<u8>,
    play_unrated: Option<bool>,
    ctx: &DjCtx,
    artists: &HashMap<String, LineageArtist>,
    limit: usize,
) -> Result<Vec<DjPick>, SoundApiError> {
    if artists.is_empty() {
        return Ok(Vec::new());
    }
    let idx = Arc::clone(&ctx.index);
    let allow = ctx.allow.clone();
    let own_allow = ctx.own_allow.clone();
    let extra_playable = ctx.extra_playable.clone();
    let cur_owned = ctx.cur_id.clone();
    let excl = ctx.exclude.clone();
    let skips_clone = ctx.skips.clone();
    let fb = ctx.feedback.clone();
    let artist_map = artists.clone();
    let max_dist = LINEAGE_MAX_DIST * drift_scale(ctx.drift);

    let candidates: Vec<(String, f32, u32, usize, String, String)> =
        SoundSearch::run_cpu(move || {
            let Some(cur_pos) = idx.track_index(&cur_owned) else {
                return Vec::new();
            };
            let cur_track = &idx.tracks()[cur_pos];
            let Some(cur_vec) = idx.vector_at(cur_pos) else {
                return Vec::new();
            };

            // Pre-map linked MBIDs onto interned `artist_idx`, then visit ONLY
            // their CSR tracks & albums in O(k) (< 0.05 ms instead of 100k scan!).
            let mut linked_by_artist: HashMap<u32, (&str, &LineageArtist)> = HashMap::new();
            for (artist_idx, artist) in idx.artists().iter().enumerate() {
                if let Some(mbid) = artist.mbid.as_deref()
                    && let Some(link) = artist_map.get(mbid)
                    && !fb.hides_artist(Some(mbid))
                {
                    linked_by_artist.insert(artist_idx as u32, (mbid, link));
                }
            }
            if linked_by_artist.is_empty() {
                return Vec::new();
            }

            let tracks = idx.tracks();
            let mut visited_pos: HashSet<usize> = HashSet::new();
            let mut scored: Vec<(f32, u8, String, String, usize)> = Vec::new();

            let mut inspect_pos = |pos: usize, matched_mbid: &str, link: &LineageArtist| {
                if !visited_pos.insert(pos) {
                    return;
                }
                let track = &tracks[pos];
                if !allow.allows(track.album_idx)
                    || excl.contains(&*track.track_id)
                    || skips_clone.is_rested(&track.track_id)
                    || track.same_song(cur_track)
                {
                    return;
                }
                if is_restricted_unplayable(
                    own_allow.as_ref(),
                    extra_playable.as_ref(),
                    track.album_idx,
                    &track.track_id,
                ) {
                    return;
                }
                let album = idx.album(track.album_idx);
                let artist_mbid = idx
                    .track_artist_mbid(track)
                    .or_else(|| idx.artist(album.artist_idx).mbid.as_deref());
                if fb.hides_album(album.release_group_mbid.as_deref(), artist_mbid) {
                    return;
                }
                let Some(cand_vec) = idx.vector_at(pos) else {
                    return;
                };
                let dist = unit_distance(cur_vec, cand_vec);
                if dist > max_dist {
                    return;
                }
                let ended_pen = if link.ended {
                    LINEAGE_ENDED_PENALTY
                } else {
                    0.0
                };
                let rank_dist = idx.csls_track_rank_distance(cur_pos, pos);
                let score = rank_dist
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
            };

            // Pass 1: tracks directly credited to linked artists (CSR `artist_tracks`).
            for (&artist_idx, &(mbid, link)) in &linked_by_artist {
                for &pos_u32 in idx.artist_track_indices(artist_idx) {
                    inspect_pos(pos_u32 as usize, mbid, link);
                }
            }
            // Pass 2: tracks on albums led by linked album artists (CSR `artist_albums` -> `album_tracks`).
            for (&artist_idx, &(mbid, link)) in &linked_by_artist {
                for &album_idx in idx.artist_album_indices(artist_idx) {
                    if !allow.allows(album_idx) {
                        continue;
                    }
                    for &pos_u32 in idx.album_track_indices(album_idx) {
                        inspect_pos(pos_u32 as usize, mbid, link);
                    }
                }
            }

            let cmp = |a: &(f32, u8, String, String, usize),
                       b: &(f32, u8, String, String, usize)| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| tracks[a.4].track_id.cmp(&tracks[b.4].track_id))
            };
            if scored.len() > BOUNDED_CANDIDATE_POOL {
                scored.select_nth_unstable_by(BOUNDED_CANDIDATE_POOL, cmp);
                scored.truncate(BOUNDED_CANDIDATE_POOL);
            }
            scored.sort_by(cmp);
            scored
                .into_iter()
                .map(|(score, _, mbid, trace, pos)| {
                    let t = &tracks[pos];
                    (
                        t.track_id.to_string(),
                        score,
                        t.artist_idx,
                        pos,
                        mbid,
                        trace,
                    )
                })
                .collect()
        })
        .await?;

    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let meta_by_id: HashMap<String, (String, String)> = candidates
        .iter()
        .map(|(id, _, _, _, mbid, trace)| (id.clone(), (mbid.clone(), trace.clone())))
        .collect();
    let base_cands: Vec<(String, f32, u32, usize)> = candidates
        .into_iter()
        .map(|(id, score, artist_idx, pos, _, _)| (id, score, artist_idx, pos))
        .collect();
    let filtered = apply_familiarity_and_rating(
        deps,
        caller.user_id(),
        min_rating,
        play_unrated,
        ctx.familiarity,
        base_cands,
    )
    .await?;

    let mut picked: Vec<(String, String)> = Vec::with_capacity(limit);
    let mut picked_positions: Vec<usize> = Vec::with_capacity(limit);
    let mut seen_mbids: HashSet<String> = HashSet::new();
    for (track_id, _, _, pos) in filtered {
        if picked.len() >= limit {
            break;
        }
        let Some((mbid, trace)) = meta_by_id.get(&track_id) else {
            continue;
        };
        if seen_mbids.contains(mbid) {
            continue;
        }
        let cand = &ctx.index.tracks()[pos];
        if picked_positions
            .iter()
            .any(|&other| cand.same_song(&ctx.index.tracks()[other]))
        {
            continue;
        }
        seen_mbids.insert(mbid.clone());
        picked_positions.push(pos);
        picked.push((track_id, trace.clone()));
    }
    if picked.is_empty() {
        return Ok(Vec::new());
    }

    let ids: Vec<String> = picked.iter().map(|(id, _)| id.clone()).collect();
    let upgraded_ids = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        ctx.scope,
        ctx.now_ms,
        ids.clone(),
        false,
        |cand| {
            !ctx.exclude.contains(cand.candidate_track_id)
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
        min_rating,
        play_unrated,
        &ids,
        upgraded_ids,
    )
    .await?;
    let mut hydrated = hydrate_tracks(deps, caller, ctx.scope, &upgraded_ids).await?;
    let mut out = Vec::with_capacity(picked.len());
    for ((_, trace), chosen_id) in picked.into_iter().zip(upgraded_ids) {
        let Some(item) = hydrated.remove(&chosen_id) else {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn link_row(
        artist: &str,
        linked: &str,
        name: &str,
        kind: BandLinkKind,
        direction: LinkDirection,
        ended: bool,
    ) -> sql::BandLinkRow {
        sql::BandLinkRow {
            artist_mbid: artist.to_owned(),
            linked_mbid: linked.to_owned(),
            linked_name: name.to_owned(),
            kind,
            direction,
            ended,
        }
    }

    #[test]
    fn dedup_multi_kind_bridges_preserves_active_state_and_distinct_hub_cap() {
        // 8 distinct members, each with both `founder (ended = true)` and
        // `member_of_band (ended = false)` -> 16 raw rows (> 12), 8 distinct (<= 12).
        // Member 0 sees `founder` first; Member 1 sees `member_of_band` first.
        let mut hop1 = Vec::new();
        for i in 0..8usize {
            let member = format!("m-{i}");
            let active = link_row(
                "band-seed",
                &member,
                &format!("Member {i}"),
                BandLinkKind::MemberOfBand,
                LinkDirection::Backward,
                false,
            );
            let ended_founder = link_row(
                "band-seed",
                &member.to_uppercase(),
                &format!("Founder {i}"),
                BandLinkKind::Founder,
                LinkDirection::Backward,
                true,
            );
            if i % 2 == 0 {
                hop1.push(ended_founder);
                hop1.push(active);
            } else {
                hop1.push(active);
                hop1.push(ended_founder);
            }
        }
        let (linked, bridges) = collect_hop1_links("band-seed", "Seed Band", &hop1);
        assert_eq!(
            bridges.len(),
            8,
            "8 dual-kind members must deduplicate to 8 bridges before <= 12 check"
        );
        for i in 0..8usize {
            let key = format!("m-{i}");
            let bridge = bridges.get(&key).expect("bridge present");
            assert_eq!(bridge.name, format!("Member {i}"));
            assert!(
                !bridge.ended,
                "active member_of_band + ended founder must deduplicate to ended = false"
            );
            assert_eq!(bridge.wanted_dir, LinkDirection::Forward);
            assert!(!linked.get(&key).expect("linked").ended);
        }

        // Hop 2 orchestra guard counts DISTINCT member/band backward links only,
        // ignoring duplicate kinds, `IsPerson`, and `Subgroup`.
        let solo_hop1 = vec![
            link_row(
                "solo-seed",
                "band-ok",
                "Normal Band",
                BandLinkKind::MemberOfBand,
                LinkDirection::Forward,
                false,
            ),
            link_row(
                "solo-seed",
                "band-ok",
                "Normal Band Old",
                BandLinkKind::Founder,
                LinkDirection::Forward,
                true,
            ),
            link_row(
                "solo-seed",
                "band-orch",
                "Giant Orchestra",
                BandLinkKind::MemberOfBand,
                LinkDirection::Forward,
                false,
            ),
        ];
        let (mut solo_linked, solo_bridges) =
            collect_hop1_links("solo-seed", "Solo Seed", &solo_hop1);
        assert_eq!(solo_bridges.len(), 2);
        assert!(
            !solo_bridges["band-ok"].ended,
            "active band + ended founder must deduplicate to active bridge"
        );
        // Empty-name higher-priority row never blanks out an existing bridge name,
        // and a later non-empty row fills an initially blank name.
        let (_, empty_guard) = collect_hop1_links(
            "band-seed",
            "Seed Band",
            &[
                link_row(
                    "band-seed",
                    "m-keep",
                    "Kept Name",
                    BandLinkKind::Founder,
                    LinkDirection::Backward,
                    true,
                ),
                link_row(
                    "band-seed",
                    "m-keep",
                    "   ",
                    BandLinkKind::MemberOfBand,
                    LinkDirection::Backward,
                    false,
                ),
                link_row(
                    "band-seed",
                    "m-fill",
                    "",
                    BandLinkKind::MemberOfBand,
                    LinkDirection::Backward,
                    false,
                ),
                link_row(
                    "band-seed",
                    "m-fill",
                    "Filled Name",
                    BandLinkKind::Founder,
                    LinkDirection::Backward,
                    true,
                ),
            ],
        );
        assert_eq!(empty_guard["m-keep"].name, "Kept Name");
        assert_eq!(empty_guard["m-fill"].name, "Filled Name");

        let mut hop2 = Vec::new();
        // band-ok: 10 distinct members x 2 kinds = 20 rows, plus 5 IsPerson/Subgroup rows.
        for i in 0..10usize {
            let mate = format!("mate-ok-{i}");
            hop2.push(link_row(
                "band-ok",
                &mate,
                "Mate",
                BandLinkKind::MemberOfBand,
                LinkDirection::Backward,
                false,
            ));
            hop2.push(link_row(
                "band-ok",
                &mate.to_uppercase(),
                "Mate Founder",
                BandLinkKind::Founder,
                LinkDirection::Backward,
                true,
            ));
        }
        for i in 0..5usize {
            hop2.push(link_row(
                "band-ok",
                &format!("sub-{i}"),
                "Subgroup",
                BandLinkKind::Subgroup,
                LinkDirection::Backward,
                false,
            ));
            hop2.push(link_row(
                "band-ok",
                &format!("alias-{i}"),
                "Alias",
                BandLinkKind::IsPerson,
                LinkDirection::Backward,
                false,
            ));
        }
        // band-orch: 13 distinct members -> exceeds LINEAGE_MAX_MEMBERS_FOR_2HOP (12).
        for i in 0..13usize {
            hop2.push(link_row(
                "band-orch",
                &format!("orch-m-{i}"),
                "Player",
                BandLinkKind::MemberOfBand,
                LinkDirection::Backward,
                false,
            ));
        }

        apply_hop2_links("solo-seed", &solo_bridges, &hop2, &mut solo_linked);
        let ok_mate = solo_linked
            .get("mate-ok-0")
            .expect("10 distinct dual-kind members must pass <= 12 guard");
        assert!(!ok_mate.ended);
        assert_eq!(ok_mate.trace, "Via Normal Band");
        assert!(
            !solo_linked.contains_key("sub-0") && !solo_linked.contains_key("alias-0"),
            "IsPerson and Subgroup must stay excluded from hop2 member/band expansion"
        );
        assert!(
            !solo_linked.contains_key("orch-m-0"),
            "13 distinct backward members must trigger the orchestra guard"
        );
    }
}
