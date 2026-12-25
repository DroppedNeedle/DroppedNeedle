//! Sound status, 2D Sound Map (projection, inspection, lasso tracks),
//! Similar Albums by Ear, and shared view-scoped track/album hydration helpers.

use std::collections::{HashMap, HashSet};

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_library::holdings::LibraryPlace;
use droppedneedle_library::sound::path::smoothness_pct;
use droppedneedle_library::sound::scope::{album_places_on, is_playable_in_library};
use droppedneedle_library::sound::{
    CuratedSoundTag, MODEL_LABEL, MapLabelTag, SoundIndex, SoundViewScope,
};
use droppedneedle_media::stream::local_files::may_play_on;
use rusqlite::types::Value;

use super::models::{
    SimilarAlbumByEarItem, SimilarAlbumsByEarQuery, SimilarAlbumsByEarResponse,
    SoundMapAlbumDetail, SoundMapInspectRequest, SoundMapInspectResponse, SoundMapRegion,
    SoundMapResponse, SoundMapTracksRequest, SoundMapTracksResponse, SoundStatusResponse,
    SoundStatusState, SoundTrackItem,
};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::queue::select::Shuffler;
use crate::discover::skips::SkipProfile;
use crate::local::view::LibraryView;
use crate::local::view::kept::mine_rows;

/// Canonical snake_case slug for one [`MapLabelTag`].
pub(super) const fn map_label_slug(tag: MapLabelTag) -> &'static str {
    match tag {
        MapLabelTag::Mellow => "mellow",
        MapLabelTag::Chill => "chill",
        MapLabelTag::Ambient => "ambient",
        MapLabelTag::Sad => "sad",
        MapLabelTag::Happy => "happy",
        MapLabelTag::Party => "party",
        MapLabelTag::Dance => "dance",
        MapLabelTag::Experimental => "experimental",
        MapLabelTag::Acoustic => "acoustic",
        MapLabelTag::Instrumental => "instrumental",
        MapLabelTag::Guitar => "guitar",
        MapLabelTag::Electronic => "electronic",
        MapLabelTag::FemaleVocals => "female_vocals",
        MapLabelTag::MaleVocals => "male_vocals",
        MapLabelTag::Rock => "rock",
        MapLabelTag::Pop => "pop",
        MapLabelTag::Indie => "indie",
        MapLabelTag::Alternative => "alternative",
        MapLabelTag::Folk => "folk",
        MapLabelTag::Jazz => "jazz",
        MapLabelTag::Metal => "metal",
        MapLabelTag::Punk => "punk",
        MapLabelTag::HipHop => "hip_hop",
        MapLabelTag::Soul => "soul",
        MapLabelTag::Blues => "blues",
        MapLabelTag::Country => "country",
    }
}

/// Decode a 14-bit curated tag bitmask into its ordered curated tags.
fn tags_from_mask(mask: u16) -> Vec<CuratedSoundTag> {
    CuratedSoundTag::ALL
        .into_iter()
        .filter(|tag| mask & tag.bit() != 0)
        .collect()
}

/// Compute which album ids lack cover art, delegating to the single
/// canonical implementation in `local::services`.
pub(super) async fn albums_without_art<'a>(
    deps: &SoundDeps,
    albums: impl IntoIterator<Item = (&'a str, bool, Option<&'a str>)>,
) -> Result<HashSet<String>, SoundApiError> {
    Ok(
        crate::local::services::albums_without_art_from(&deps.covers, &deps.catalog, albums)
            .await?,
    )
}

/// Hydrate playable [`SoundTrackItem`] rows for `track_ids` under `caller` and
/// `scope` in ONE bounded PK-indexed `MineRule` read + refined `art_missing`.
pub(super) async fn hydrate_tracks(
    deps: &SoundDeps,
    caller: &Principal,
    scope: SoundViewScope,
    track_ids: &[String],
) -> Result<HashMap<String, SoundTrackItem>, SoundApiError> {
    if track_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut unique: Vec<String> = Vec::with_capacity(track_ids.len());
    let mut seen = HashSet::with_capacity(track_ids.len());
    for id in track_ids {
        if seen.insert(id.as_str()) {
            unique.push(id.clone());
        }
    }
    let ids_json =
        serde_json::to_string(&unique).map_err(|e| SoundApiError::Internal(e.to_string()))?;
    let view = match scope {
        SoundViewScope::Mine => LibraryView::mine(caller),
        SoundViewScope::Server => LibraryView::everything(),
    };
    let caller_owned = caller.clone();
    let now_ms = deps.clock.now_ms();

    let (rows, places, may_play_allowed) = deps
        .db
        .read("sound.hydrate_tracks", move |conn| {
            // One snapshot so track rows, album places, and MAY_PLAY agree.
            let rows = mine_rows(
                conn,
                &view,
                sql::sound_tracks_by_ids,
                &[Value::Text(ids_json)],
                sql::SoundTrackRow::read,
            )?;
            if scope == SoundViewScope::Mine || rows.is_empty() {
                return Ok::<_, DbError>((rows, HashMap::new(), HashSet::new()));
            }
            let album_ids: Vec<String> = rows.iter().map(|r| r.album_id.clone()).collect();
            let places = album_places_on(conn, &caller_owned, &album_ids)?;
            let restricted_check: Vec<String> = if caller_owned.restricted() {
                rows.iter()
                    .filter(|r| places.get(&r.album_id).copied() != Some(LibraryPlace::Yours))
                    .map(|r| r.track_id.clone())
                    .collect()
            } else {
                Vec::new()
            };
            let allowed = if restricted_check.is_empty() {
                HashSet::new()
            } else {
                may_play_on(conn, caller_owned.user_id(), &restricted_check, now_ms)?
            };
            Ok((rows, places, allowed))
        })
        .await?;

    let missing_art = albums_without_art(
        deps,
        rows.iter().map(|r| {
            (
                r.album_id.as_str(),
                r.cover_available,
                r.release_group_mbid.as_deref(),
            )
        }),
    )
    .await?;

    let mut out = HashMap::with_capacity(rows.len());
    for row in rows {
        let place = match scope {
            SoundViewScope::Mine => LibraryPlace::Yours,
            SoundViewScope::Server => places
                .get(&row.album_id)
                .copied()
                .unwrap_or(LibraryPlace::OnServer),
        };
        let playable = match scope {
            SoundViewScope::Mine => true,
            SoundViewScope::Server => {
                is_playable_in_library(caller, place) || may_play_allowed.contains(&row.track_id)
            }
        };
        let art_missing = missing_art.contains(&row.album_id);
        out.insert(
            row.track_id.clone(),
            SoundTrackItem {
                track_id: row.track_id,
                album_id: row.album_id,
                artist_id: row.artist_id,
                title: row.title,
                artist_name: row.artist_name,
                album_title: row.album_title,
                duration_seconds: row.duration_seconds,
                track_number: (row.track_number > 0).then_some(row.track_number),
                disc_number: (row.disc_number > 0).then_some(row.disc_number),
                art_missing,
                place,
                playable,
            },
        );
    }
    Ok(out)
}

/// Hydrate album rows (`SOUND_ALBUMS_BY_IDS`), their places, and `art_missing`.
pub(super) async fn hydrate_albums(
    deps: &SoundDeps,
    caller: &Principal,
    scope: SoundViewScope,
    album_ids: &[String],
) -> Result<HashMap<String, (sql::SoundAlbumRow, LibraryPlace, bool)>, SoundApiError> {
    if album_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let ids_json =
        serde_json::to_string(album_ids).map_err(|e| SoundApiError::Internal(e.to_string()))?;
    let view = match scope {
        SoundViewScope::Mine => LibraryView::mine(caller),
        SoundViewScope::Server => LibraryView::everything(),
    };
    let caller_owned = caller.clone();

    let (rows, places) = deps
        .db
        .read("sound.hydrate_albums", move |conn| {
            // One snapshot so album metadata and places agree.
            let rows = mine_rows(
                conn,
                &view,
                sql::sound_albums_by_ids,
                &[Value::Text(ids_json)],
                sql::SoundAlbumRow::read,
            )?;
            let places = if scope == SoundViewScope::Mine || rows.is_empty() {
                HashMap::new()
            } else {
                let found_ids: Vec<String> = rows.iter().map(|r| r.album_id.clone()).collect();
                album_places_on(conn, &caller_owned, &found_ids)?
            };
            Ok::<_, DbError>((rows, places))
        })
        .await?;

    let missing_art = albums_without_art(
        deps,
        rows.iter().map(|r| {
            (
                r.album_id.as_str(),
                r.cover_available,
                r.release_group_mbid.as_deref(),
            )
        }),
    )
    .await?;

    let mut out = HashMap::with_capacity(rows.len());
    for row in rows {
        let place = match scope {
            SoundViewScope::Mine => LibraryPlace::Yours,
            SoundViewScope::Server => places
                .get(&row.album_id)
                .copied()
                .unwrap_or(LibraryPlace::OnServer),
        };
        let art_missing = missing_art.contains(&row.album_id);
        out.insert(row.album_id.clone(), (row, place, art_missing));
    }
    Ok(out)
}

/// `GET /api/v3/sound/status`: public sound analysis status (fail-closed on
/// unreadable settings; zero admin paths, error traces, or per-user counts).
pub(super) async fn status(deps: &SoundDeps) -> Result<SoundStatusResponse, SoundApiError> {
    let settings = deps.read_sound_settings()?;
    let stats = deps.catalog.stats(&LibraryView::everything()).await?;
    let total_tracks = stats.total_tracks;

    if !settings.sound_analysis_enabled {
        return Ok(SoundStatusResponse {
            enabled: false,
            state: SoundStatusState::Off,
            analysed_count: 0,
            total_tracks,
            remaining_count: 0,
            albums_mapped: 0,
            model_label: MODEL_LABEL.to_owned(),
            is_indexing: false,
            paused: settings.sound_analysis_paused,
        });
    }

    let counts = deps.sound_search.status_counts().await?;
    let analysed_count = counts.analysed_tracks;
    let remaining_count =
        total_tracks.saturating_sub(counts.analysed_tracks + counts.failed_tracks);
    let albums_mapped = counts.albums_mapped;
    let paused = settings.sound_analysis_paused;
    let state = if remaining_count > 0 {
        SoundStatusState::Indexing
    } else {
        SoundStatusState::Ready
    };
    let is_indexing = !paused && remaining_count > 0;

    Ok(SoundStatusResponse {
        enabled: true,
        state,
        analysed_count,
        total_tracks,
        remaining_count,
        albums_mapped,
        model_label: MODEL_LABEL.to_owned(),
        is_indexing,
        paused,
    })
}

/// `GET /api/v3/sound/map?view=mine|server`: 100% in-memory 2D Sound Map.
pub(super) async fn sound_map(
    deps: &SoundDeps,
    caller: &Principal,
    scope: SoundViewScope,
) -> Result<SoundMapResponse, SoundApiError> {
    deps.require_enabled()?;
    let proj = deps
        .sound_search
        .map_for_view(caller, scope)
        .await?
        .ok_or(SoundApiError::SoundOff)?;
    let tag_labels = MapLabelTag::ALL
        .into_iter()
        .map(|tag| tag.label().to_owned())
        .collect();
    let regions = proj
        .labels
        .into_iter()
        .map(|r| SoundMapRegion {
            label: r.label.to_owned(),
            slug: map_label_slug(r.tag).to_owned(),
            x: r.x,
            y: r.y,
            album_count: r.album_count,
        })
        .collect();
    Ok(SoundMapResponse {
        album_ids: proj.album_ids,
        xs: proj.xs,
        ys: proj.ys,
        primary_tags: proj.primary_tags,
        curated_masks: proj.curated_masks,
        artist_groups: proj.artist_groups,
        track_counts: proj.track_counts,
        tag_labels,
        regions,
    })
}

/// Find the first analysed track id per album in `wanted_indices` by
/// `(disc_number, track_number, track_id)`.
fn sample_tracks_for_albums(
    index: &SoundIndex,
    wanted_indices: &HashSet<u32>,
) -> HashMap<u32, String> {
    let mut best: HashMap<u32, (i64, i64, &str)> = HashMap::with_capacity(wanted_indices.len());
    for track in index.tracks() {
        if !wanted_indices.contains(&track.album_idx) {
            continue;
        }
        let key = (
            track.disc_number.unwrap_or(1),
            track.track_number.unwrap_or(i64::MAX),
            track.track_id.as_str(),
        );
        best.entry(track.album_idx)
            .and_modify(|cur| {
                if key < *cur {
                    *cur = key;
                }
            })
            .or_insert(key);
    }
    best.into_iter()
        .map(|(album_idx, (_, _, id))| (album_idx, id.to_owned()))
        .collect()
}

/// `POST /api/v3/sound/map/inspect`: PK-indexed metadata for `1..=20` map albums.
pub(super) async fn map_inspect(
    deps: &SoundDeps,
    caller: &Principal,
    req: &SoundMapInspectRequest,
) -> Result<SoundMapInspectResponse, SoundApiError> {
    if req.album_ids.is_empty() || req.album_ids.len() > 20 {
        return Err(SoundApiError::InvalidInput(
            "album_ids must contain between 1 and 20 album ids".to_owned(),
        ));
    }
    let mut ordered_ids: Vec<String> = Vec::with_capacity(req.album_ids.len());
    let mut seen = HashSet::with_capacity(req.album_ids.len());
    for raw in &req.album_ids {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            ordered_ids.push(trimmed.to_owned());
        }
    }
    if ordered_ids.is_empty() {
        return Err(SoundApiError::InvalidInput(
            "album_ids must contain at least one non-empty album id".to_owned(),
        ));
    }

    deps.require_enabled()?;
    let scope = req.view.unwrap_or(SoundViewScope::Mine);
    let mut hydrated = hydrate_albums(deps, caller, scope, &ordered_ids).await?;

    let hydrated_ids: Vec<String> = ordered_ids
        .iter()
        .filter(|id| hydrated.contains_key(*id))
        .cloned()
        .collect();
    let mut sound_info: HashMap<String, (u32, Vec<CuratedSoundTag>, Option<String>)> =
        if hydrated_ids.is_empty() {
            HashMap::new()
        } else {
            deps.sound_search
                .query_index(move |idx| {
                    let mut id_to_idx: Vec<(String, u32)> = Vec::with_capacity(hydrated_ids.len());
                    let mut wanted_indices: HashSet<u32> =
                        HashSet::with_capacity(hydrated_ids.len());
                    for id in hydrated_ids {
                        if let Some(album_idx) = idx.album_index(&id) {
                            wanted_indices.insert(album_idx);
                            id_to_idx.push((id, album_idx));
                        }
                    }
                    let sample_map = if wanted_indices.is_empty() {
                        HashMap::new()
                    } else {
                        sample_tracks_for_albums(idx, &wanted_indices)
                    };
                    let mut info = HashMap::with_capacity(id_to_idx.len());
                    for (id, album_idx) in id_to_idx {
                        let sa = idx.album(album_idx);
                        let mask = idx.album_curated_mask(album_idx as usize);
                        info.insert(
                            id,
                            (
                                sa.analysed_count,
                                tags_from_mask(mask),
                                sample_map.get(&album_idx).cloned(),
                            ),
                        );
                    }
                    info
                })
                .await?
                .ok_or(SoundApiError::SoundOff)?
        };

    // If caller is restricted under `view=server`, check `MAY_PLAY` on sample
    // tracks of albums outside their library so `playable` matches playback.
    let sample_playable: HashSet<String> = if scope == SoundViewScope::Server && caller.restricted()
    {
        let check_ids: Vec<String> = ordered_ids
            .iter()
            .filter_map(|id| {
                let (_, place, _) = hydrated.get(id)?;
                if *place == LibraryPlace::Yours {
                    return None;
                }
                sound_info.get(id).and_then(|(_, _, sample)| sample.clone())
            })
            .collect();
        if check_ids.is_empty() {
            HashSet::new()
        } else {
            let user_id = caller.user_id().to_owned();
            let now_ms = deps.clock.now_ms();
            deps.db
                .read("sound.map_inspect.may_play", move |conn| {
                    Ok::<_, DbError>(may_play_on(conn, &user_id, &check_ids, now_ms)?)
                })
                .await?
        }
    } else {
        HashSet::new()
    };

    let mut albums = Vec::with_capacity(ordered_ids.len());
    for id in ordered_ids {
        let Some((row, place, art_missing)) = hydrated.remove(&id) else {
            continue;
        };
        let (analysed_count, top_tags, sample_track_id) = sound_info
            .remove(&id)
            .unwrap_or_else(|| (0, Vec::new(), None));
        let playable = match scope {
            SoundViewScope::Mine => true,
            SoundViewScope::Server => {
                is_playable_in_library(caller, place)
                    || sample_track_id
                        .as_deref()
                        .is_some_and(|tid| sample_playable.contains(tid))
            }
        };
        albums.push(SoundMapAlbumDetail {
            album_id: row.album_id,
            title: row.title,
            artist_name: row.artist_name,
            artist_id: row.artist_id,
            year: row.year,
            track_count: u32::try_from(row.track_count.max(0)).unwrap_or(u32::MAX),
            analysed_count,
            top_tags,
            art_missing,
            place,
            playable,
            sample_track_id,
        });
    }

    Ok(SoundMapInspectResponse { albums })
}

/// `POST /api/v3/sound/map/tracks`: spread playable tracks from `1..=500`
/// lassoed/selected albums, excluding rested tracks.
pub(super) async fn map_tracks(
    deps: &SoundDeps,
    caller: &Principal,
    req: &SoundMapTracksRequest,
) -> Result<SoundMapTracksResponse, SoundApiError> {
    if req.album_ids.is_empty() || req.album_ids.len() > 500 {
        return Err(SoundApiError::InvalidInput(
            "album_ids must contain between 1 and 500 album ids".to_owned(),
        ));
    }
    let limit = match req.limit {
        None => 40,
        Some(n) if (1..=100).contains(&n) => n,
        Some(_) => {
            return Err(SoundApiError::InvalidInput(
                "limit must be between 1 and 100".to_owned(),
            ));
        }
    };
    let scope = req.view.unwrap_or(SoundViewScope::Mine);
    let shuffle = req.shuffle.unwrap_or(false);

    deps.require_enabled()?;
    let skips = SkipProfile::load(&deps.db, caller.user_id(), deps.clock.now_ms()).await?;

    let asked_ids: HashSet<String> = req
        .album_ids
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if asked_ids.is_empty() {
        return Err(SoundApiError::InvalidInput(
            "album_ids must contain at least one non-empty album id".to_owned(),
        ));
    }

    let picked_ids: Vec<String> = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let mut by_album: HashMap<u32, Vec<usize>> = HashMap::new();
            for (at, track) in index.tracks().iter().enumerate() {
                if !allow.allows(track.album_idx) || skips.is_rested(&track.track_id) {
                    continue;
                }
                if asked_ids.contains(&index.album(track.album_idx).id) {
                    by_album.entry(track.album_idx).or_default().push(at);
                }
            }
            let mut ordered_albums: Vec<u32> = by_album.keys().copied().collect();
            ordered_albums.sort_by(|a, b| index.album(*a).id.cmp(&index.album(*b).id));
            if shuffle {
                let mut rng = Shuffler::random();
                rng.shuffle(&mut ordered_albums);
                for list in by_album.values_mut() {
                    rng.shuffle(list);
                }
            } else {
                for list in by_album.values_mut() {
                    list.sort_by(|&a, &b| {
                        let ta = &index.tracks()[a];
                        let tb = &index.tracks()[b];
                        ta.disc_number
                            .unwrap_or(1)
                            .cmp(&tb.disc_number.unwrap_or(1))
                            .then_with(|| {
                                ta.track_number
                                    .unwrap_or(i64::MAX)
                                    .cmp(&tb.track_number.unwrap_or(i64::MAX))
                            })
                            .then_with(|| ta.track_id.cmp(&tb.track_id))
                    });
                }
            }

            // Round-robin across selected albums so lasso playback spreads evenly.
            let mut out = Vec::with_capacity(limit);
            let mut round = 0usize;
            while out.len() < limit {
                let mut added = false;
                for &album_idx in &ordered_albums {
                    if let Some(list) = by_album.get(&album_idx)
                        && let Some(&at) = list.get(round)
                    {
                        out.push(index.tracks()[at].track_id.clone());
                        added = true;
                        if out.len() >= limit {
                            break;
                        }
                    }
                }
                if !added {
                    break;
                }
                round += 1;
            }
            out
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?;

    let mut hydrated = hydrate_tracks(deps, caller, scope, &picked_ids).await?;
    let tracks = picked_ids
        .into_iter()
        .filter_map(|id| hydrated.remove(&id))
        .collect();
    Ok(SoundMapTracksResponse { tracks })
}

/// `GET /api/v3/library/albums/{id}/similar-by-ear`: acoustically close albums
/// for both MusicBrainz-matched and unmatched local-only albums, resolving
/// `CURRENT_ALBUM` first.
pub(super) async fn similar_albums_by_ear(
    deps: &SoundDeps,
    caller: &Principal,
    album_id: &str,
    query: &SimilarAlbumsByEarQuery,
) -> Result<SimilarAlbumsByEarResponse, SoundApiError> {
    let limit = match query.limit {
        None => 8,
        Some(n) if (1..=30).contains(&n) => n,
        Some(_) => {
            return Err(SoundApiError::InvalidInput(
                "limit must be between 1 and 30".to_owned(),
            ));
        }
    };
    let scope = query.view.unwrap_or(SoundViewScope::Mine);
    deps.require_enabled()?;

    let resolved_id = deps
        .catalog
        .current_album(album_id)
        .await?
        .ok_or(SoundApiError::NotFound)?;

    let Some(hits) = deps
        .sound_search
        .similar_albums(caller, scope, &resolved_id, limit)
        .await?
    else {
        // The album exists live, but has no sound centroid yet.
        return Ok(SimilarAlbumsByEarResponse {
            album_id: resolved_id,
            albums: Vec::new(),
        });
    };
    if hits.is_empty() {
        return Ok(SimilarAlbumsByEarResponse {
            album_id: resolved_id,
            albums: Vec::new(),
        });
    }

    let hit_ids: Vec<String> = hits.iter().map(|h| h.album_id.clone()).collect();
    let mut hydrated = hydrate_albums(deps, caller, scope, &hit_ids).await?;

    let mut albums = Vec::with_capacity(hits.len());
    for hit in hits {
        let Some((row, place, art_missing)) = hydrated.remove(&hit.album_id) else {
            continue;
        };
        let playable = match scope {
            SoundViewScope::Mine => true,
            SoundViewScope::Server => is_playable_in_library(caller, place),
        };
        albums.push(SimilarAlbumByEarItem {
            album_id: row.album_id,
            title: row.title,
            artist_name: row.artist_name,
            artist_id: row.artist_id,
            year: row.year,
            release_group_mbid: row.release_group_mbid,
            track_count: u32::try_from(row.track_count.max(0)).unwrap_or(u32::MAX),
            closeness: hit.closeness,
            match_pct: smoothness_pct(hit.distance),
            top_tags: hit.top_tags,
            art_missing,
            place,
            playable,
        });
    }

    Ok(SimilarAlbumsByEarResponse {
        album_id: resolved_id,
        albums,
    })
}
