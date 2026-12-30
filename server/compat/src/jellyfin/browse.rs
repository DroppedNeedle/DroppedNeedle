//! Library browsing: views, items, latest, artists, genres, filters and
//! the owned-only discovery routes.

use std::collections::HashMap;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Request, StatusCode};
use axum::response::Response;
use droppedneedle_auth::compat_auth::jellyfin::server_id;
use droppedneedle_kernel::error::ApiError;

use crate::library::SoundSeed;

use super::builders::{self, Builder, LIBRARY_INTERNAL_ID};
use super::models::{BaseItemDto, BaseItemDtoQueryResult};
use super::params::{self, CiParams, SortKey};
use super::query::{capped, page, primary_type};
use super::router::*;
use super::views::{
    AlbumFilter, AlbumView, ArtistScope, ArtistView, ItemSort, MAX_ITEMS, PlaylistView, ReadFailed,
    TrackFilter, TrackView,
};
use droppedneedle_catalog::local::view::LibraryView;

// ===== Library browsing =====

/// The single "Music" view, on both the plain and the user-scoped routes.
pub(super) async fn views(
    State(state): State<JellyfinState>,
    authed: Authed,
) -> Result<Response, ApiError> {
    Ok(json(
        StatusCode::OK,
        &BaseItemDtoQueryResult {
            items: vec![library_view(&state, &authed.principal.view()).await?],
            total_record_count: 1,
            start_index: 0,
        },
    ))
}

/// The "Music" view as Views lists it and a fetch by its id answers it.
async fn library_view(
    state: &JellyfinState,
    view: &LibraryView,
) -> Result<BaseItemDto, ReadFailed> {
    let library_id = state.ids.to_jf("library", LIBRARY_INTERNAL_ID);
    let (_, album_artists) = state
        .library
        .artist_page(
            view,
            ArtistScope::Album,
            None,
            false,
            ItemSort::Catalog,
            (0, 0),
        )
        .await?;
    Ok(builders::music_view(
        &library_id,
        &server_id(),
        album_artists,
    ))
}

/// Fetch items for `Items?Ids=`, batched by item kind while preserving exact
/// input ordering, duplicates, and missing-id drop behavior. The library is
/// the "Music" view, which Finamp fetches by id after Views. Quirk (v2):
/// genres have no branch in the item lookup, so they are skipped.
async fn fetch_items(
    state: &JellyfinState,
    view: &LibraryView,
    resolved: &[(String, String)],
) -> Result<Vec<BaseItemDto>, ReadFailed> {
    let user_id = view.user_id();
    let everything = LibraryView::everything();
    let mut track_ids = Vec::new();
    let mut album_ids = Vec::new();
    let mut artist_ids = Vec::new();
    let mut playlist_ids = Vec::new();
    let mut needs_library = false;
    for (kind, internal) in resolved {
        match kind.as_str() {
            "track" => track_ids.push(internal.clone()),
            "album" => album_ids.push(internal.clone()),
            "artist" => artist_ids.push(internal.clone()),
            "playlist" => playlist_ids.push(internal.clone()),
            "library" if internal == LIBRARY_INTERNAL_ID => needs_library = true,
            _ => {}
        }
    }
    let tracks: HashMap<String, TrackView> = if track_ids.is_empty() {
        HashMap::new()
    } else {
        state
            .library
            .tracks_by_ids(user_id, &everything, &track_ids)
            .await?
            .into_iter()
            .map(|t| (t.file_id.clone(), t))
            .collect()
    };
    let albums: HashMap<String, AlbumView> = if album_ids.is_empty() {
        HashMap::new()
    } else {
        album_ids.sort();
        album_ids.dedup();
        state
            .library
            .albums_by_ids(user_id, &everything, view, &album_ids)
            .await?
            .into_iter()
            .map(|a| (a.id.clone(), a))
            .collect()
    };
    let artists: HashMap<String, ArtistView> = if artist_ids.is_empty() {
        HashMap::new()
    } else {
        state
            .library
            .artists_by_ids(user_id, &everything, &artist_ids)
            .await?
            .into_iter()
            .map(|a| (a.id.clone(), a))
            .collect()
    };
    let mut playlists: HashMap<String, PlaylistView> = HashMap::new();
    if !playlist_ids.is_empty() {
        playlist_ids.sort();
        playlist_ids.dedup();
        for id in &playlist_ids {
            if let Some(found) = state.library.playlist_item(view, id).await? {
                playlists.insert(id.clone(), found);
            }
        }
    }
    let library = if needs_library {
        Some(library_view(state, view).await?)
    } else {
        None
    };
    let mut b = builder(state);
    let mut built = Vec::with_capacity(resolved.len());
    for (kind, internal) in resolved {
        let item = match kind.as_str() {
            "track" => tracks.get(internal).map(|t| b.audio(t)),
            "album" => albums.get(internal).map(|a| b.album(a)),
            "artist" => artists.get(internal).map(|a| b.artist(a)),
            "playlist" => playlists.get(internal).map(|p| b.playlist(p)),
            "library" if internal == LIBRARY_INTERNAL_ID => library.clone(),
            _ => None,
        };
        if let Some(item) = item {
            built.push(item);
        }
    }
    Ok(built)
}

/// One query result over already-built DTOs. Without a counted `total`
/// the page's length stands in, as Jellyfin sends it when asked for no
/// total.
fn result(items: Vec<BaseItemDto>, total: Option<usize>, start: usize) -> Response {
    json(
        StatusCode::OK,
        &BaseItemDtoQueryResult {
            total_record_count: total.unwrap_or(items.len()),
            items,
            start_index: start,
        },
    )
}

/// One item in the long form Jellyfin sends for a fetch by id, the "Music"
/// view included (see [`fetch_items`]).
async fn fetch_full_item(
    state: &JellyfinState,
    user: &super::views::Principal,
    kind: &str,
    internal: &str,
) -> Result<Option<BaseItemDto>, ReadFailed> {
    let mut b = builder(state);
    let view = user.view();
    Ok(match kind {
        "track" => match state.library.track(&user.id, internal).await? {
            Some(t) => {
                let settings = state.settings.jellyfin();
                let can_download = settings.policy_facts(&user.role).content_downloading;
                let can_transcode = settings.transcoding_enabled && settings.ffmpeg_available;
                Some(b.audio_full(&t, can_download, can_transcode))
            }
            None => None,
        },
        "album" => state
            .library
            .album(&user.id, &view, internal)
            .await?
            .map(|a| b.album_full(&a)),
        "artist" => match state.library.artist(&user.id, internal).await? {
            Some(a) => {
                let library_id = state.ids.to_jf("library", LIBRARY_INTERNAL_ID);
                Some(b.artist_full(&a, &library_id))
            }
            None => None,
        },
        "playlist" => state
            .library
            .playlist_item(&view, internal)
            .await?
            .map(|found| b.playlist_full(&found)),
        "library" if internal == LIBRARY_INTERNAL_ID => Some(library_view(state, &view).await?),
        _ => None,
    })
}

/// The empty result (unknown parent, filter that resolved to nothing).
fn nothing(start: usize) -> Response {
    result(Vec::new(), Some(0), start)
}

/// The page size of a whole-library list: `Limit=0` gives 100, and no
/// page is longer than [`MAX_ITEMS`].
fn unscoped(limit: usize) -> usize {
    if limit == 0 {
        100
    } else {
        limit.min(MAX_ITEMS)
    }
}

/// The page size when a request sends no `Limit`. Jellyfin then answers
/// every match, and Finamp's library download relies on it, so a list
/// under the library view or an album, an `Ids` list, or a recursive list
/// with no parent gets everything up to [`MAX_ITEMS`]. Any other list
/// keeps 100: an app asking for the whole library with no type, or for an
/// artist's albums, with no `Limit` gets one page.
fn missing_limit(ids: &[String], parent: Option<Option<&str>>, recursive: Option<bool>) -> i64 {
    let every = match parent {
        Some(kind) => matches!(kind, Some("library" | "album")),
        None => recursive == Some(true),
    };
    if every || !ids.is_empty() {
        MAX_ITEMS as i64
    } else {
        100
    }
}

/// One page as a request asks for it: `start` is `StartIndex`, the offset
/// in every order, `limit` is `Limit` as asked, and `counted` is
/// `EnableTotalRecordCount`.
#[derive(Clone, Copy)]
pub(super) struct Paging {
    start: usize,
    limit: usize,
    counted: bool,
}

/// The page order for a parsed `SortBy`, else `fallback`.
fn sort_or(sort_key: Option<SortKey>, desc: bool, fallback: ItemSort) -> ItemSort {
    sort_key.map_or(fallback, |key| ItemSort::By(key, desc))
}

/// Decode artist ids; undecodable ids drop out.
async fn decode_artists(
    state: &JellyfinState,
    jf_ids: &[String],
) -> Result<Vec<String>, ReadFailed> {
    let mut mbids = Vec::new();
    for (kind, internal) in state.ids.from_jf_many(jf_ids).await?.into_iter().flatten() {
        if kind == "artist" && !mbids.contains(&internal) {
            mbids.push(internal);
        }
    }
    Ok(mbids)
}

fn build_tracks(b: &mut Builder<'_>, tracks: &[TrackView]) -> Vec<BaseItemDto> {
    let mut built = Vec::with_capacity(tracks.len());
    for track in tracks {
        built.push(b.audio(track));
    }
    built
}

fn build_albums(b: &mut Builder<'_>, albums: &[AlbumView]) -> Vec<BaseItemDto> {
    let mut built = Vec::with_capacity(albums.len());
    for album in albums {
        built.push(b.album(album));
    }
    built
}

fn build_artists(b: &mut Builder<'_>, artists: &[ArtistView]) -> Vec<BaseItemDto> {
    let mut built = Vec::with_capacity(artists.len());
    for artist in artists {
        built.push(b.artist(artist));
    }
    built
}

/// Main browse, on both the plain and the user-scoped routes.
pub(super) async fn browse(
    State(state): State<JellyfinState>,
    authed: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    let raw_query = request.uri().query().map(str::to_owned);
    let view = authed.principal.view();
    let q = CiParams::parse(raw_query.as_deref());
    let mut b = builder(&state);
    let start = params::qint(&q, "StartIndex", 0).max(0) as usize;
    let search = q.get("SearchTerm").map(str::to_owned);
    let types = params::csv_param(&q, "IncludeItemTypes");
    let ids = params::csv_param(&q, "Ids");
    let recursive = q
        .get("Recursive")
        .map(|value| value.trim().eq_ignore_ascii_case("true"));
    let album_artist_ids = params::csv_param(&q, "AlbumArtistIds");
    let artist_ids = params::csv_param(&q, "ArtistIds");
    let contributing_ids = params::csv_param(&q, "ContributingArtistIds");
    let (sort_key, sort_desc) = params::browse_sort(&q);
    let played = params::played_filter(&q);
    let counted = params::wants_total(&q);

    if !ids.is_empty() {
        let limit = params::qint(&q, "Limit", missing_limit(&ids, None, recursive)).max(0) as usize;
        let resolved: Vec<(String, String)> = state
            .ids
            .from_jf_many(&ids)
            .await?
            .into_iter()
            .flatten()
            .collect();
        let built = fetch_items(&state, &view, &resolved).await?;
        let (items, total) = page(&built, start, limit);
        return Ok(result(items, counted.then_some(total), start));
    }

    let mut parent_kind: Option<String> = None;
    let mut parent_internal = String::new();
    if let Some(parent) = q.get("ParentId") {
        match state.ids.from_jf(parent).await? {
            Some((kind, internal)) => {
                parent_kind = Some(kind);
                parent_internal = internal;
            }
            None => return Ok(nothing(start)),
        }
    }
    let parent = q.get("ParentId").map(|_| parent_kind.as_deref());
    let limit = params::qint(&q, "Limit", missing_limit(&ids, parent, recursive)).max(0) as usize;
    let paging = Paging {
        start,
        limit,
        counted,
    };

    let favorites = params::wants_favorites(&q);

    // Only artists sit directly in the library view, as in Jellyfin.
    if parent_kind.as_deref() == Some("library")
        && recursive == Some(false)
        && primary_type(&types) != "MusicArtist"
    {
        return Ok(nothing(start));
    }

    if parent_kind.as_deref() == Some("album") {
        let mut filter = TrackFilter {
            album: Some(parent_internal),
            search: search.clone(),
            played,
            favorites,
            ..TrackFilter::default()
        };
        if !album_artist_ids.is_empty() {
            let decoded = decode_artists(&state, &album_artist_ids).await?;
            if decoded.is_empty() {
                return Ok(nothing(start));
            }
            filter.album_artists = decoded;
        }
        if !artist_ids.is_empty() {
            let decoded = decode_artists(&state, &artist_ids).await?;
            if decoded.is_empty() {
                return Ok(nothing(start));
            }
            filter.artists = decoded;
        }
        let sort = if favorites {
            sort_or(sort_key, sort_desc, ItemSort::Favorited)
        } else {
            ItemSort::Disc
        };
        let (tracks, total) = state
            .library
            .track_page(&view, &filter, sort, start, capped(limit), counted)
            .await?;
        return Ok(result(build_tracks(&mut b, &tracks), total, start));
    }

    let kind = if favorites && types.is_empty() {
        "Audio"
    } else {
        primary_type(&types)
    };

    match kind {
        "MusicArtist" => {
            let size = capped(limit);
            let default_sort = if favorites {
                ItemSort::Favorited
            } else {
                ItemSort::Catalog
            };
            let sort = sort_or(sort_key, sort_desc, default_sort);
            let (artists, total) = state
                .library
                .artist_page(
                    &view,
                    ArtistScope::All,
                    search.as_deref(),
                    favorites,
                    sort,
                    (start, size),
                )
                .await?;
            let built = build_artists(&mut b, &artists);
            Ok(result(built, counted.then_some(total), start))
        }
        "MusicGenre" => {
            if favorites {
                return Ok(nothing(start));
            }
            let genres = state.library.genres(&view).await?;
            let (genres, total) = page(&genres, start, limit);
            let mut built = Vec::with_capacity(genres.len());
            for g in &genres {
                built.push(b.genre(g));
            }
            Ok(result(built, counted.then_some(total), start))
        }
        "Playlist" => {
            if favorites {
                return Ok(nothing(start));
            }
            let views = state.library.playlists(&view).await?;
            let (views, total) = page(&views, start, limit);
            let mut built = Vec::with_capacity(views.len());
            for v in &views {
                built.push(b.playlist(v));
            }
            Ok(result(built, counted.then_some(total), start))
        }
        "Audio" => {
            audio_browse(
                &state,
                &view,
                search.as_deref(),
                &album_artist_ids,
                &artist_ids,
                played,
                favorites,
                sort_key,
                sort_desc,
                paging,
            )
            .await
        }
        _ => {
            album_browse(
                &state,
                &view,
                search.as_deref(),
                &album_artist_ids,
                &artist_ids,
                &contributing_ids,
                played,
                favorites,
                sort_key,
                sort_desc,
                paging,
            )
            .await
        }
    }
}

/// Track browse arm.
#[allow(clippy::too_many_arguments)]
pub(super) async fn audio_browse(
    state: &JellyfinState,
    view: &LibraryView,
    search: Option<&str>,
    album_artist_ids: &[String],
    artist_ids: &[String],
    played: Option<bool>,
    favorites: bool,
    sort_key: Option<SortKey>,
    sort_desc: bool,
    paging: Paging,
) -> Result<Response, ApiError> {
    let Paging {
        start,
        limit,
        counted,
    } = paging;
    let mut b = builder(state);
    let default_sort = if favorites {
        ItemSort::Favorited
    } else {
        ItemSort::Catalog
    };
    let sort = sort_or(sort_key, sort_desc, default_sort);
    let mut filter = TrackFilter {
        search: search.map(str::to_owned),
        played,
        favorites,
        ..TrackFilter::default()
    };
    let size = if !album_artist_ids.is_empty() || !artist_ids.is_empty() {
        if !album_artist_ids.is_empty() {
            let album_artists = decode_artists(state, album_artist_ids).await?;
            if album_artists.is_empty() {
                return Ok(nothing(start));
            }
            filter.album_artists = album_artists;
        }
        if !artist_ids.is_empty() {
            let artists = decode_artists(state, artist_ids).await?;
            if artists.is_empty() {
                return Ok(nothing(start));
            }
            filter.artists = artists;
        }
        capped(limit)
    } else {
        unscoped(limit)
    };
    let (tracks, total) = state
        .library
        .track_page(view, &filter, sort, start, size, counted)
        .await?;
    Ok(result(build_tracks(&mut b, &tracks), total, start))
}

/// Album browse arm.
#[allow(clippy::too_many_arguments)]
pub(super) async fn album_browse(
    state: &JellyfinState,
    view: &LibraryView,
    search: Option<&str>,
    album_artist_ids: &[String],
    artist_ids: &[String],
    contributing_ids: &[String],
    played: Option<bool>,
    favorites: bool,
    sort_key: Option<SortKey>,
    sort_desc: bool,
    paging: Paging,
) -> Result<Response, ApiError> {
    let Paging {
        start,
        limit,
        counted,
    } = paging;
    let mut b = builder(state);
    let default_sort = if favorites {
        ItemSort::Favorited
    } else {
        ItemSort::Catalog
    };
    let (filter, sort, size) = if !contributing_ids.is_empty() {
        let appears_on = decode_artists(state, contributing_ids).await?;
        if appears_on.is_empty() {
            // A contributor filter must never fall through to the full catalog.
            return Ok(nothing(start));
        }
        let filter = AlbumFilter {
            appears_on,
            search: search.map(str::to_owned),
            ..AlbumFilter::default()
        };
        let newest = if favorites {
            ItemSort::Favorited
        } else {
            ItemSort::By(SortKey::Recent, true)
        };
        (filter, sort_or(sort_key, sort_desc, newest), capped(limit))
    } else if !album_artist_ids.is_empty() || !artist_ids.is_empty() {
        let ids = album_artist_ids
            .iter()
            .chain(artist_ids)
            .cloned()
            .collect::<Vec<_>>();
        let artists = decode_artists(state, &ids).await?;
        if artists.is_empty() {
            return Ok(nothing(start));
        }
        let filter = AlbumFilter {
            artists,
            search: search.map(str::to_owned),
            ..AlbumFilter::default()
        };
        (
            filter,
            sort_or(sort_key, sort_desc, default_sort),
            capped(limit),
        )
    } else {
        let filter = AlbumFilter {
            search: search.map(str::to_owned),
            ..AlbumFilter::default()
        };
        (
            filter,
            sort_or(sort_key, sort_desc, default_sort),
            unscoped(limit),
        )
    };
    let filter = AlbumFilter {
        played,
        favorites,
        ..filter
    };
    let (albums, total) = state
        .library
        .album_page(view, &filter, sort, start, size, counted)
        .await?;
    Ok(result(build_albums(&mut b, &albums), total, start))
}

/// Jellify Recently Added: a bare JSON array of the newest albums.
/// `ParentId`, when given, must be the music library.
pub(super) async fn latest(
    State(state): State<JellyfinState>,
    authed: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    let raw_query = request.uri().query().map(str::to_owned);
    let q = CiParams::parse(raw_query.as_deref());
    if let Some(parent) = q.get("ParentId") {
        match state.ids.from_jf(parent).await? {
            Some((kind, _)) if kind == "library" => {}
            _ => return Ok(json(StatusCode::OK, &Vec::<BaseItemDto>::new())),
        }
    }
    let mut limit = params::qint(&q, "Limit", 10);
    if limit <= 0 {
        limit = 10;
    }
    let limit = (limit as usize).min(MAX_ITEMS);
    let mut b = builder(&state);
    let (albums, _) = state
        .library
        .album_page(
            &authed.principal.view(),
            &AlbumFilter::default(),
            ItemSort::By(SortKey::Recent, true),
            0,
            limit,
            false,
        )
        .await?;
    Ok(json(StatusCode::OK, &build_albums(&mut b, &albums)))
}

pub(super) async fn artists(
    State(state): State<JellyfinState>,
    authed: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    artists_scoped(State(state), authed, request, ArtistScope::All).await
}

pub(super) async fn album_artists(
    State(state): State<JellyfinState>,
    authed: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    artists_scoped(State(state), authed, request, ArtistScope::Album).await
}

pub(super) async fn artists_scoped(
    State(state): State<JellyfinState>,
    authed: Authed,
    request: Request<Body>,
    scope: ArtistScope,
) -> Result<Response, ApiError> {
    let raw_query = request.uri().query().map(str::to_owned);
    let q = CiParams::parse(raw_query.as_deref());
    let start = params::qint(&q, "StartIndex", 0).max(0) as usize;
    let limit = params::qint(&q, "Limit", 100).max(0) as usize;
    let size = capped(limit);
    let favorites = params::wants_favorites(&q);
    let (sort_key, sort_desc) = params::browse_sort(&q);
    let default_sort = if favorites {
        ItemSort::Favorited
    } else {
        ItemSort::Catalog
    };
    let sort = sort_or(sort_key, sort_desc, default_sort);
    let (artists, total) = state
        .library
        .artist_page(
            &authed.principal.view(),
            scope,
            q.get("SearchTerm"),
            favorites,
            sort,
            (start, size),
        )
        .await?;
    let mut b = builder(&state);
    let built = build_artists(&mut b, &artists);
    Ok(result(
        built,
        params::wants_total(&q).then_some(total),
        start,
    ))
}

/// Both genre routes share one handler.
pub(super) async fn genres(
    State(state): State<JellyfinState>,
    caller: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    let raw_query = request.uri().query().map(str::to_owned);
    let q = CiParams::parse(raw_query.as_deref());
    let start = params::qint(&q, "StartIndex", 0).max(0) as usize;
    let limit = params::qint(&q, "Limit", 100).max(0) as usize;
    let genres = state.library.genres(&caller.principal.view()).await?;
    let (genres, total) = page(&genres, start, limit);
    let b = builder(&state);
    let mut built = Vec::with_capacity(genres.len());
    for g in &genres {
        built.push(b.genre(g));
    }
    Ok(result(
        built,
        params::wants_total(&q).then_some(total),
        start,
    ))
}

/// Manet's boot call: a 404 here can leave the library empty.
/// Genres and album years are the facets modelled.
/// Quirk (v2): the key name `OfficialRatings` is kept as v2 wrote it.
pub(super) async fn filters(
    State(state): State<JellyfinState>,
    caller: Authed,
) -> Result<Response, ApiError> {
    let view = caller.principal.view();
    let genres = state.library.genres(&view).await?;
    let years = state.library.years(&view).await?;
    Ok(json(
        StatusCode::OK,
        &serde_json::json!({
            "Genres": genres.iter().map(|g| &g.name).collect::<Vec<_>>(),
            "Tags": Vec::<String>::new(),
            "OfficialRatings": Vec::<String>::new(),
            "Years": years,
        }),
    ))
}

pub(super) async fn single_item(
    State(state): State<JellyfinState>,
    Path(item_id): Path<String>,
    authed: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    let Some((kind, internal)) = state.ids.from_jf(&item_id).await? else {
        return Ok(not_found_item(&request));
    };
    Ok(
        match fetch_full_item(&state, &authed.principal, &kind, &internal).await? {
            Some(item) => json(StatusCode::OK, &item),
            None => not_found_item(&request),
        },
    )
}

/// The older address, with a user id in the path. The id is not read: the
/// token decides whose library answers, as on the other `/Users/{id}/...`
/// routes.
pub(super) async fn single_item_legacy(
    state: State<JellyfinState>,
    Path((_user_id, item_id)): Path<(String, String)>,
    authed: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    single_item(state, Path(item_id), authed, request).await
}

// ===== Discovery (owned-only) =====

/// Similar and both InstantMix routes share one handler. While the sound
/// engine answers apps, a track seeds itself, an album its tracks and an
/// artist some of its tracks, and the library's tracks that sound like
/// them answer in a station's walking order. Otherwise, or when nothing
/// sounds near enough, it resolves the artist from an artist/track/album
/// id and serves same-artist tracks. Unknown ids and unresolvable kinds
/// yield an empty result, not a 404.
pub(super) async fn similar(
    State(state): State<JellyfinState>,
    Path(item_id): Path<String>,
    ctx: Authed,
    request: Request<Body>,
) -> Result<Response, ApiError> {
    let raw_query = request.uri().query().map(str::to_owned);
    let q = CiParams::parse(raw_query.as_deref());
    let mut limit = params::qint(&q, "Limit", 50);
    if limit == 0 {
        limit = 50;
    }
    let limit = (limit.max(1) as usize).min(MAX_ITEMS);
    let empty = BaseItemDtoQueryResult {
        items: Vec::new(),
        total_record_count: 0,
        start_index: 0,
    };
    let Some((kind, internal)) = state.ids.from_jf(&item_id).await? else {
        return Ok(json(StatusCode::OK, &empty));
    };
    let seed = match kind.as_str() {
        "track" => Some(SoundSeed::Track(&internal)),
        "album" => Some(SoundSeed::Album(&internal)),
        "artist" => Some(SoundSeed::Artist(&internal)),
        _ => None,
    };
    if let Some(seed) = seed {
        let tracks = state
            .library
            .sound_similar(&ctx.principal.view(), seed, limit)
            .await?;
        if !tracks.is_empty() {
            let mut b = builder(&state);
            return Ok(result(build_tracks(&mut b, &tracks), None, 0));
        }
    }
    let artist_id = match kind.as_str() {
        "artist" => Some(internal),
        "track" => state
            .library
            .tracks_by_ids(&ctx.principal.id, &ctx.principal.view(), &[internal])
            .await?
            .pop()
            .and_then(|t| t.artist_id),
        "album" => state
            .library
            .album(&ctx.principal.id, &ctx.principal.view(), &internal)
            .await?
            .and_then(|a| a.artist_id),
        _ => None,
    };
    let Some(artist_id) = artist_id else {
        return Ok(json(StatusCode::OK, &empty));
    };
    let filter = TrackFilter {
        artists: vec![artist_id],
        ..TrackFilter::default()
    };
    let (tracks, _) = state
        .library
        .track_page(
            &ctx.principal.view(),
            &filter,
            ItemSort::Catalog,
            0,
            limit,
            false,
        )
        .await?;
    let mut b = builder(&state);
    Ok(result(build_tracks(&mut b, &tracks), None, 0))
}
