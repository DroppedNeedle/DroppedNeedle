//! Where each search hit stands in the searcher's library. Search lists
//! every hit the server holds, ranked as before; a hit outside their
//! library is marked "on the server" (or waiting, for an ask), never
//! hidden. A searcher whose library narrows nothing pays one head seek.

use std::collections::HashMap;

use droppedneedle_kernel::db::{Db, DbError};
use rusqlite::Connection;
use rusqlite::types::Value;

use super::models::{SearchKind, SearchResultItem};
use crate::discover::ownership::{self, Held};
use crate::local::models::LibraryPlace;
use crate::local::view::apps::hidden_tracks;
use crate::local::view::{LibraryView, Seen, album_places_known_on_conn};

/// The places `rows` read for `view`, by local album id, release group and
/// artist MBID; `None` where the view narrows nothing.
type Places = Option<(
    HashMap<String, LibraryPlace>,
    HashMap<String, LibraryPlace>,
    HashMap<String, Held>,
    HashMap<String, Held>,
)>;

/// Whether `view` narrows nothing in `conn`'s snapshot, checked inside a
/// local search read that already runs.
pub(super) fn check_everything(
    conn: &Connection,
    view: Option<&LibraryView>,
) -> rusqlite::Result<Option<bool>> {
    match view {
        Some(view) => Ok(Some(Seen::rule_in(conn, view)?.is_everything())),
        None => Ok(None),
    }
}

/// Mark each of `rows` with where it stands for `view`: a held hit by its
/// album (a song by its own album), a held hit the library matched by id
/// by its release group or artist MBID. When `all_yours` is `Some(true)`
/// (already checked inside a local search read) or no hit is held, no extra
/// pooled read runs.
pub(super) async fn mark(
    db: &Db,
    view: &LibraryView,
    all_yours: Option<bool>,
    mut rows: Vec<&mut SearchResultItem>,
) -> Result<(), DbError> {
    let album_of = |row: &SearchResultItem| -> Option<String> {
        match row.kind {
            SearchKind::Album => row.id.clone(),
            SearchKind::Track => row.track.as_ref().map(|track| track.album_id.clone()),
            SearchKind::Artist => None,
        }
    };
    let mbid = |row: &SearchResultItem| row.musicbrainz_id.as_deref().map(str::to_ascii_lowercase);
    let held: Vec<&&mut SearchResultItem> = rows.iter().filter(|row| row.in_library).collect();
    let places: Places = if held.is_empty() || all_yours == Some(true) {
        None
    } else {
        let mut albums: Vec<String> = held.iter().filter_map(|row| album_of(row)).collect();
        albums.sort_unstable();
        albums.dedup();
        let wanted = |kind: SearchKind| -> Vec<Value> {
            held.iter()
                .filter(|row| row.kind == kind && album_of(row).is_none())
                .filter_map(|row| mbid(row))
                .map(Value::Text)
                .collect()
        };
        let (groups, artists) = (wanted(SearchKind::Album), wanted(SearchKind::Artist));
        let tracks: Vec<String> = held
            .iter()
            .filter(|row| row.kind == SearchKind::Track)
            .filter_map(|row| row.id.clone())
            .collect();
        let view = view.clone();
        db.read("search.places", move |conn| {
            // The head and the places are one moment of the library.
            let seen = Seen::rule_in(conn, &view)?;
            if seen.is_everything() {
                return Ok::<_, DbError>(None);
            }
            Ok(Some((
                album_places_known_on_conn(conn, &seen, &albums)?,
                hidden_tracks(conn, &seen, tracks.iter())?,
                ownership::held_albums(conn, &seen, &groups)?,
                ownership::held_artists(conn, &seen, &artists)?,
            )))
        })
        .await?
    };
    for row in &mut rows {
        if row.in_library {
            row.local_album_id = album_of(row).or_else(|| {
                let (_, _, by_group, _) = places.as_ref()?;
                (row.kind == SearchKind::Album)
                    .then(|| mbid(row).and_then(|mbid| by_group.get(&mbid)))
                    .flatten()
                    .map(|held| held.local_id.clone())
            });
        }
        row.place = match (&places, row.in_library) {
            (_, false) => LibraryPlace::NotHeld,
            (None, true) => LibraryPlace::Yours,
            (Some((by_album, hidden, by_group, by_artist)), true) => match album_of(row) {
                Some(album) => row
                    .id
                    .as_ref()
                    .filter(|_| row.kind == SearchKind::Track)
                    .and_then(|id| hidden.get(id))
                    .or_else(|| by_album.get(&album))
                    .copied()
                    .unwrap_or_default(),
                None => {
                    let found = if row.kind == SearchKind::Artist {
                        by_artist
                    } else {
                        by_group
                    };
                    mbid(row)
                        .and_then(|mbid| found.get(&mbid))
                        .map_or(LibraryPlace::OnServer, |held| held.place)
                }
            },
        };
    }
    Ok(())
}
