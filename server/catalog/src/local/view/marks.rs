//! Where a page's albums stand in the caller's library: the `place` every
//! album and track row carries, and the nearest place of an album the
//! server holds in several copies.

use std::collections::{HashMap, HashSet};

use super::LibraryView;
use crate::local::LibraryDeps;
use crate::local::models::{AlbumPlace, AlbumView, LibraryPlace, LibraryViewKind, TrackView};
use crate::local::services::{
    LibraryFailure, album_views, favorites_for, track_albums_missing_art,
};
use crate::local::stores::{AlbumRecord, TrackRecord};

/// Where each of a list's albums stands for the caller: theirs, when the
/// list is their own library, else read.
pub(crate) async fn list_places<'a>(
    deps: &LibraryDeps,
    view: &LibraryView,
    albums: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, LibraryPlace>, LibraryFailure> {
    if view.kind() == LibraryViewKind::Mine {
        return Ok(albums
            .map(|id| (id.to_owned(), LibraryPlace::Yours))
            .collect());
    }
    Ok(deps.catalog.album_places(view, albums).await?)
}

/// The place of album `id` among `places`, or of one the server holds no
/// streamable track of.
pub(crate) fn place_of(
    places: &HashMap<String, LibraryPlace>,
    id: &str,
    held: bool,
) -> LibraryPlace {
    match places.get(id) {
        Some(place) if held => *place,
        _ => LibraryPlace::NotHeld,
    }
}

/// The place of an album the server holds in several copies: the nearest to
/// the caller's library.
pub(crate) fn nearest(places: impl IntoIterator<Item = LibraryPlace>) -> LibraryPlace {
    places
        .into_iter()
        .min_by_key(|place| match place {
            LibraryPlace::Yours => 0,
            LibraryPlace::Waiting => 1,
            LibraryPlace::OnServer => 2,
            LibraryPlace::NotHeld => 3,
        })
        .unwrap_or(LibraryPlace::NotHeld)
}

/// Where each of `owned` (release groups, or releases) stands for the
/// caller, over the albums `owners` says own the groups and the ones that
/// hold the releases.
pub(crate) async fn owned_places(
    deps: &LibraryDeps,
    view: &LibraryView,
    owned: &[String],
    owners: &[(String, String)],
) -> Result<Vec<AlbumPlace>, LibraryFailure> {
    let grouped: HashSet<&str> = owners.iter().map(|(_, group)| group.as_str()).collect();
    let releases: Vec<String> = owned
        .iter()
        .filter(|id| !grouped.contains(id.as_str()))
        .cloned()
        .collect();
    let holders = deps.catalog.release_owners(&releases).await?;
    let pairs = || owners.iter().chain(&holders);
    let places = deps
        .catalog
        .album_places(view, pairs().map(|(album, _)| album.as_str()))
        .await?;
    let mut copies: HashMap<&str, Vec<LibraryPlace>> = HashMap::new();
    for (album, id) in pairs() {
        copies
            .entry(id)
            .or_default()
            .push(place_of(&places, album, true));
    }
    Ok(owned
        .iter()
        .map(|id| AlbumPlace {
            id: id.clone(),
            place: nearest(copies.remove(id.as_str()).unwrap_or_default()),
        })
        .collect())
}

/// [`album_views`] for albums opened by id, each place read.
pub(crate) async fn marked_albums(
    deps: &LibraryDeps,
    view: &LibraryView,
    records: Vec<AlbumRecord>,
) -> Result<Vec<AlbumView>, LibraryFailure> {
    let ids = records.iter().map(|record| record.id.as_str());
    let places = deps.catalog.album_places(view, ids).await?;
    album_views(deps, view.user_id(), records, &places).await
}

/// [`track_views`](crate::local::services::track_views) with the places
/// already known.
pub(crate) async fn placed_tracks(
    deps: &LibraryDeps,
    user_id: &str,
    records: Vec<TrackRecord>,
    places: &HashMap<String, LibraryPlace>,
) -> Result<Vec<TrackView>, LibraryFailure> {
    let ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
    let favorites = favorites_for(deps, user_id, "track", &ids).await?;
    let missing = track_albums_missing_art(deps, &records).await?;
    Ok(records
        .into_iter()
        .map(|record| {
            let favorite = favorites.contains(&record.id);
            let art_missing = missing.contains(&record.album_id);
            let place = place_of(places, &record.album_id, true);
            TrackView::from((record, favorite, art_missing, place))
        })
        .collect())
}
