//! Where a page's albums stand in the caller's library: the `place` every
//! album and track row carries, and the nearest place of an album the
//! server holds in several copies.

use std::collections::{HashMap, HashSet};

use super::LibraryView;
use crate::local::LibraryDeps;
use crate::local::models::{AlbumPlace, LibraryPlace, LibraryViewKind};
use crate::local::services::LibraryFailure;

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
