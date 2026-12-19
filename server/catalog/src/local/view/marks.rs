//! Where a page's albums stand in the caller's library: the `place` every
//! album and track row carries, and the nearest place of an album the
//! server holds in several copies.

use std::collections::{HashMap, HashSet};

use super::LibraryView;
use crate::local::LibraryDeps;
use crate::local::models::{AlbumPlace, AlbumView, LibraryPlace};
use crate::local::services::{LibraryFailure, album_views_for};
use crate::local::stores::AlbumRecord;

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
    let mut copies: HashMap<&str, Vec<(LibraryPlace, &str)>> = HashMap::new();
    for (album, id) in pairs() {
        copies
            .entry(id)
            .or_default()
            .push((place_of(&places, album, true), album));
    }
    // Each id's nearest place and the copies there.
    let nearest_copies: Vec<(LibraryPlace, Vec<&str>)> = owned
        .iter()
        .map(|id| {
            let held = copies.remove(id.as_str()).unwrap_or_default();
            let place = nearest(held.iter().map(|(place, _)| *place));
            let at: Vec<&str> = held
                .into_iter()
                .filter(|(at, _)| *at == place)
                .map(|(_, album)| album)
                .collect();
            (place, at)
        })
        .collect();
    // A group with two copies there names the one its album page opens.
    let tied: Vec<String> = owned
        .iter()
        .zip(&nearest_copies)
        .filter(|(id, (_, at))| at.len() > 1 && grouped.contains(id.as_str()))
        .map(|(id, _)| id.clone())
        .collect();
    let shown = if tied.is_empty() {
        HashMap::new()
    } else {
        deps.catalog.copies_of_groups(tied).await?
    };
    Ok(owned
        .iter()
        .zip(nearest_copies)
        .map(|(id, (place, at))| {
            let opened = shown
                .get(id)
                .filter(|album| at.contains(&album.as_str()))
                .cloned();
            AlbumPlace {
                id: id.clone(),
                place,
                local_album_id: opened.or_else(|| at.iter().min().map(|album| (*album).to_owned())),
            }
        })
        .collect())
}

/// [`album_views_for`] for albums opened by id, each place read in the same
/// snapshot as its favorites.
pub(crate) async fn marked_albums(
    deps: &LibraryDeps,
    view: &LibraryView,
    records: Vec<AlbumRecord>,
) -> Result<Vec<AlbumView>, LibraryFailure> {
    album_views_for(deps, view, records, false).await
}
