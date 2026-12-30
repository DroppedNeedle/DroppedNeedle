//! Sound status, 2D Sound Map (projection, inspection, lasso tracks),
//! Similar Albums by Ear, and shared view-scoped track/album hydration helpers.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, PoisonError};

use droppedneedle_auth::Principal;
use droppedneedle_kernel::db::DbError;
use droppedneedle_library::holdings::LibraryPlace;
use droppedneedle_library::sound::path::smoothness_pct;
use droppedneedle_library::sound::scope::{
    album_places_on, is_playable_in_library, track_places_on,
};
use droppedneedle_library::sound::{
    CuratedSoundTag, MODEL_LABEL, MapLabelTag, SoundViewScope, album_track_offsets,
};
use droppedneedle_media::stream::local_files::may_play_on;
use rusqlite::types::Value;

use super::mastering::prefer_best_mastered_copies_where;
use super::models::{
    SimilarAlbumByEarItem, SimilarAlbumsByEarQuery, SimilarAlbumsByEarResponse,
    SoundMapAlbumDetail, SoundMapAlbumTrackPoint, SoundMapAlbumTracksResponse,
    SoundMapInspectRequest, SoundMapInspectResponse, SoundMapRegion, SoundMapResponse,
    SoundMapTracksRequest, SoundMapTracksResponse, SoundStatusResponse, SoundStatusState,
    SoundTrackItem,
};
use super::{SoundApiError, SoundDeps, sql};
use crate::discover::feedback::Feedback;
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
            // One snapshot so track rows, their places, and MAY_PLAY agree.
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
            let tracks: Vec<(String, String)> = rows
                .iter()
                .map(|r| (r.track_id.clone(), r.album_id.clone()))
                .collect();
            let places = track_places_on(conn, &caller_owned, &tracks)?;
            let restricted_check: Vec<String> = if caller_owned.restricted() {
                rows.iter()
                    .filter(|r| places.get(&r.track_id).copied() != Some(LibraryPlace::Yours))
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
                .get(&row.track_id)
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
                format: row.format,
                bit_rate: row.bit_rate,
                sample_rate: row.sample_rate,
                bit_depth: row.bit_depth,
                channels: row.channels,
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

/// `GET /api/v3/sound/map?view=mine|server`: 100% in-memory 2D Sound Map
/// enriched with Atlas lenses (Decade Strata, Mastering DR, and strictly
/// private caller footprint `S2-5`).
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

    // Fetch Mastering DR lens (`ALBUM_DR_SCORES`) from the commit-generation
    // cache (rebuilding on `read_long_async` only when SQLite commits move),
    // and caller's strictly private footprint (`USER_ALBUM_PLAYS`, `S2-5`).
    let user_id = caller.user_id().to_owned();
    let dr_by_album: Arc<HashMap<String, f32>> = if proj.album_ids.is_empty() {
        Arc::new(HashMap::new())
    } else {
        let gen_before = *deps.commits.borrow();
        let cached = deps
            .album_dr_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|(g, _)| *g == gen_before)
            .map(|(_, map)| Arc::clone(map));
        if let Some(map) = cached {
            map
        } else {
            let map = deps
                .db
                .read_long_async("sound.map.album_dr_scores", |conn| {
                    let rows = conn
                        .prepare_cached(sql::ALBUM_DR_SCORES.text())?
                        .query_map([], sql::AlbumDrRow::read)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    let mut map = HashMap::with_capacity(rows.len());
                    for row in rows {
                        if row.mean_dr.is_finite() && row.mean_dr >= 0.0 {
                            let rounded = ((row.mean_dr * 10.0).round() / 10.0) as f32;
                            map.insert(row.album_id, rounded);
                        }
                    }
                    Ok::<_, DbError>(map)
                })
                .await?;
            let arc = Arc::new(map);
            let mut guard = deps
                .album_dr_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.as_ref().is_none_or(|(g, _)| gen_before >= *g) {
                *guard = Some((gen_before, Arc::clone(&arc)));
            }
            arc
        }
    };

    let plays_by_album: HashMap<String, (u32, Option<i64>)> = if proj.album_ids.is_empty() {
        HashMap::new()
    } else {
        deps.db
            .read("sound.map.user_album_plays", move |conn| {
                let rows = conn
                    .prepare_cached(sql::USER_ALBUM_PLAYS.text())?
                    .query_map([&user_id], sql::UserAlbumPlayRow::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut map = HashMap::with_capacity(rows.len());
                for row in rows {
                    map.insert(
                        row.album_id,
                        (
                            u32::try_from(row.plays.max(0)).unwrap_or(u32::MAX),
                            row.last_played_at.map(|m| m.0),
                        ),
                    );
                }
                Ok::<_, DbError>(map)
            })
            .await?
    };

    let mut album_dr_scores = Vec::with_capacity(proj.album_ids.len());
    let mut user_play_counts = Vec::with_capacity(proj.album_ids.len());
    let mut user_last_played_at = Vec::with_capacity(proj.album_ids.len());
    for album_id in &proj.album_ids {
        album_dr_scores.push(dr_by_album.get(album_id).copied());
        let (plays, last_at) = plays_by_album.get(album_id).copied().unwrap_or((0, None));
        user_play_counts.push(plays);
        user_last_played_at.push(last_at);
    }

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
        release_years: proj.release_years,
        album_dr_scores,
        user_play_counts,
        user_last_played_at,
        tag_labels,
        regions,
    })
}

/// `GET /api/v3/sound/map/album/{id}/tracks?view=mine|server`: expand one
/// album's analysed tracks into local 2D offsets `(dx, dy)` around the album
/// centroid in O(k) via CSR `album_track_indices`, hydrated for 10s Needle-Drop.
pub(super) async fn map_album_tracks(
    deps: &SoundDeps,
    caller: &Principal,
    album_id: &str,
    scope: SoundViewScope,
) -> Result<SoundMapAlbumTracksResponse, SoundApiError> {
    deps.require_enabled()?;
    let resolved_id = deps
        .catalog
        .current_album(album_id)
        .await?
        .ok_or(SoundApiError::NotFound)?;

    let resolved_for_cpu = resolved_id.clone();
    let offsets = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let album_idx = index.album_index(&resolved_for_cpu)?;
            if scope == SoundViewScope::Mine && !allow.allows_album(album_idx) {
                return None;
            }
            let offsets: Vec<(String, f32, f32)> = album_track_offsets(index, album_idx)
                .into_iter()
                .filter(|(id, _, _)| {
                    scope != SoundViewScope::Mine || allow.allows_track_id(index, id)
                })
                .collect();
            Some(offsets)
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?
        .ok_or(SoundApiError::NotFound)?;

    let track_ids: Vec<String> = offsets.iter().map(|(id, _, _)| id.clone()).collect();
    let mut hydrated = hydrate_tracks(deps, caller, scope, &track_ids).await?;
    let tracks = offsets
        .into_iter()
        .filter_map(|(id, dx, dy)| {
            let item = hydrated.remove(&id)?;
            Some(SoundMapAlbumTrackPoint {
                track: item,
                dx,
                dy,
            })
        })
        .collect();

    Ok(SoundMapAlbumTracksResponse {
        album_id: resolved_id,
        tracks,
    })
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
                .query_index_for(caller, scope, move |idx, allow| {
                    let mut info = HashMap::with_capacity(hydrated_ids.len());
                    for id in hydrated_ids {
                        if let Some(album_idx) = idx.album_index(&id) {
                            let sa = idx.album(album_idx);
                            let top_tags = idx.album_curated_tags(album_idx as usize);
                            let sample = idx
                                .album_sample_track_id(album_idx, allow)
                                .map(str::to_owned);
                            info.insert(id, (sa.analysed_count, top_tags, sample));
                        }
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
                let _ = hydrated.get(id)?;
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
                if caller.restricted() {
                    sample_track_id
                        .as_deref()
                        .is_some_and(|tid| sample_playable.contains(tid))
                } else {
                    is_playable_in_library(caller, place)
                }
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
    let now_ms = deps.clock.now_ms();
    let skips = SkipProfile::load(&deps.db, caller.user_id(), now_ms).await?;
    let feedback = Feedback::load(&deps.db, caller.user_id(), now_ms).await?;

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

    let asked_for_cpu = asked_ids.clone();
    let skips_for_cpu = skips.clone();
    let feedback_for_cpu = feedback.clone();
    let picked_ids: Vec<String> = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let wanted_albums: Vec<u32> = asked_for_cpu
                .iter()
                .filter_map(|id| index.album_index(id))
                .filter(|&idx| allow.allows_album(idx))
                .collect();
            if wanted_albums.is_empty() {
                return Vec::new();
            }
            let tracks = index.tracks();
            let mut by_album: HashMap<u32, Vec<usize>> =
                HashMap::with_capacity(wanted_albums.len());
            // O(k) CSR lookup over only the selected albums (zero 100k scan).
            for album_idx in wanted_albums {
                let album = index.album(album_idx);
                let album_artist_mbid = index.artist(album.artist_idx).mbid.as_deref();
                if feedback_for_cpu
                    .hides_album(album.release_group_mbid.as_deref(), album_artist_mbid)
                {
                    continue;
                }
                for &pos_u32 in index.album_track_indices(album_idx) {
                    let at = pos_u32 as usize;
                    let track = &tracks[at];
                    if !allow.allows_track_at(at, album_idx)
                        || skips_for_cpu.is_rested(&track.track_id)
                    {
                        continue;
                    }
                    let track_artist_mbid = index.track_artist_mbid(track).or(album_artist_mbid);
                    if feedback_for_cpu
                        .hides_album(album.release_group_mbid.as_deref(), track_artist_mbid)
                    {
                        continue;
                    }
                    by_album.entry(album_idx).or_default().push(at);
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
                        let da = if ta.disc_number == 0 {
                            1
                        } else {
                            ta.disc_number
                        };
                        let db = if tb.disc_number == 0 {
                            1
                        } else {
                            tb.disc_number
                        };
                        let na = if ta.track_number == 0 {
                            u16::MAX
                        } else {
                            ta.track_number
                        };
                        let nb = if tb.track_number == 0 {
                            u16::MAX
                        } else {
                            tb.track_number
                        };
                        da.cmp(&db)
                            .then_with(|| na.cmp(&nb))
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
                        out.push(index.tracks()[at].track_id.to_string());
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

    let picked_ids = prefer_best_mastered_copies_where(
        &deps.db,
        caller,
        scope,
        now_ms,
        picked_ids,
        false,
        |cand| {
            asked_ids.contains(cand.local_album_id)
                && !skips.is_rested(cand.candidate_track_id)
                && !feedback.hides_album(cand.release_group_mbid, cand.artist_mbid)
        },
    )
    .await?;
    let mut hydrated = hydrate_tracks(deps, caller, scope, &picked_ids).await?;
    let tracks = picked_ids
        .into_iter()
        .filter_map(|id| hydrated.remove(&id))
        .collect();
    Ok(SoundMapTracksResponse { tracks })
}

/// `GET /api/v3/library/albums/{id}/similar-by-ear`: acoustically close albums
/// for both MusicBrainz-matched and unmatched local-only albums, resolving
/// `CURRENT_ALBUM` first and enforcing `Keep::Mine` seed visibility, `Feedback`,
/// and `may_play_on` for restricted users.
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
    let now_ms = deps.clock.now_ms();
    let feedback = Feedback::load(&deps.db, caller.user_id(), now_ms).await?;

    let resolved_id = deps
        .catalog
        .current_album(album_id)
        .await?
        .ok_or(SoundApiError::NotFound)?;

    // Under `Keep::Mine`, verify the seed album is visible to the caller (close seed-visibility leak).
    if scope == SoundViewScope::Mine {
        let visible_seed = hydrate_albums(
            deps,
            caller,
            SoundViewScope::Mine,
            std::slice::from_ref(&resolved_id),
        )
        .await?;
        if !visible_seed.contains_key(&resolved_id) {
            return Err(SoundApiError::NotFound);
        }
    }

    let resolved_for_cpu = resolved_id.clone();
    let fetch_limit = (limit * 3).min(90);
    let hits_opt = deps
        .sound_search
        .query_index_for(caller, scope, move |index, allow| {
            let hits = index.similar_albums(&resolved_for_cpu, allow, fetch_limit)?;
            let filtered: Vec<_> = hits
                .into_iter()
                .filter(|hit| {
                    let artist_mbid = index.album_index(&hit.album_id).and_then(|a_idx| {
                        index.artist(index.album(a_idx).artist_idx).mbid.as_deref()
                    });
                    !feedback.hides_album(hit.release_group_mbid.as_deref(), artist_mbid)
                })
                .map(|hit| {
                    let sample = index
                        .album_index(&hit.album_id)
                        .and_then(|a_idx| index.album_sample_track_id(a_idx, allow))
                        .map(str::to_owned);
                    (hit, sample)
                })
                .collect();
            Some(filtered)
        })
        .await?
        .ok_or(SoundApiError::SoundOff)?;

    let Some(hits) = hits_opt else {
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

    let hit_ids: Vec<String> = hits.iter().map(|(h, _)| h.album_id.clone()).collect();
    let mut hydrated = hydrate_albums(deps, caller, scope, &hit_ids).await?;

    let sample_playable: HashSet<String> = if scope == SoundViewScope::Server && caller.restricted()
    {
        let check_ids: Vec<String> = hits
            .iter()
            .filter_map(|(hit, sample)| {
                let (_, place, _) = hydrated.get(&hit.album_id)?;
                if *place == LibraryPlace::Yours {
                    return None;
                }
                sample.clone()
            })
            .collect();
        if check_ids.is_empty() {
            HashSet::new()
        } else {
            let user_id = caller.user_id().to_owned();
            deps.db
                .read("sound.similar_albums.may_play", move |conn| {
                    Ok::<_, DbError>(may_play_on(conn, &user_id, &check_ids, now_ms)?)
                })
                .await?
        }
    } else {
        HashSet::new()
    };

    let mut albums = Vec::with_capacity(limit.min(hits.len()));
    for (hit, sample) in hits {
        if albums.len() >= limit {
            break;
        }
        let Some((row, place, art_missing)) = hydrated.remove(&hit.album_id) else {
            continue;
        };
        let playable = match scope {
            SoundViewScope::Mine => true,
            SoundViewScope::Server => {
                is_playable_in_library(caller, place)
                    || sample
                        .as_deref()
                        .is_some_and(|tid| sample_playable.contains(tid))
            }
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
