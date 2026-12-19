//! Which chart rows the library holds, and where each stands for the
//! person reading them.
//!
//! An album is held when an owned library album is identified as its
//! release group, an artist when an owned library artist carries its MBID;
//! the local id comes back too, so the frontend can link straight to the
//! library page. The place says whether the person's library shows it:
//! theirs, waiting for an admin, or only on the server, by the best of
//! the copies the server holds. A person whose view narrows nothing pays
//! one head seek beside today's two lookups.

pub(crate) mod sql;

use std::collections::HashMap;

use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::Connection;
use rusqlite::types::Value;

use crate::discover::ports::ProviderFailure;
use crate::local::models::LibraryPlace;
use crate::local::store::rows;
use crate::local::view::kept::kept_rows;
use crate::local::view::sql::MineRule;
use crate::local::view::{LibraryView, Seen, album_places_known_on_conn};
use crate::metadata::models::{AlbumRef, ArtistRef};

/// Most ids one lookup binds; chart pages are at most 100 rows.
const MAX_IDS: usize = 200;

/// A held row: its local id and where it stands for the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// The library album or artist to link to: the oldest copy at the
    /// person's best place.
    pub local_id: String,
    /// Where it stands in their library.
    pub place: LibraryPlace,
}

/// The held albums (by lowercased release group) and artists (by lowercased
/// MBID) among some rows, and where some library albums (by local id)
/// stand.
#[derive(Debug, Clone, Default)]
pub struct Marks {
    /// Held albums.
    pub albums: HashMap<String, Held>,
    /// Held artists.
    pub artists: HashMap<String, Held>,
    /// Library albums still on the server, by local id.
    pub local: HashMap<String, LibraryPlace>,
}

impl Marks {
    /// The mark of the album with release group `mbid`, if held.
    pub fn album(&self, mbid: Option<&str>) -> Option<&Held> {
        self.albums.get(&mbid?.to_ascii_lowercase())
    }

    /// The mark of the artist with MBID `mbid`, if held.
    pub fn artist(&self, mbid: Option<&str>) -> Option<&Held> {
        self.artists.get(&mbid?.to_ascii_lowercase())
    }

    /// Mark an album row with an MBID as the library has it now: held,
    /// with its local id and place, or not held. A row without one keeps
    /// its marks.
    pub fn mark_album(&self, row: &mut AlbumRef) {
        if row.musicbrainz_id.is_some() {
            let held = self.album(row.musicbrainz_id.as_deref());
            mark(held, &mut row.in_library, &mut row.place, &mut row.local_id);
        }
    }

    /// [`Self::mark_album`] for an artist row.
    pub fn mark_artist(&self, row: &mut ArtistRef) {
        if row.musicbrainz_id.is_some() {
            let held = self.artist(row.musicbrainz_id.as_deref());
            mark(held, &mut row.in_library, &mut row.place, &mut row.local_id);
        }
    }

    /// Mark a library album row by its local id, as [`Self::local`] has
    /// it. A row without one keeps its marks.
    pub fn mark_local(&self, row: &mut AlbumRef) {
        if let Some(local_id) = &row.local_id {
            let place = self.local.get(local_id).copied();
            row.in_library = place.is_some();
            row.place = place.unwrap_or_default();
        }
    }
}

/// Set a row's marks from `held`, or clear them when it is not held.
fn mark(
    held: Option<&Held>,
    in_library: &mut bool,
    place: &mut LibraryPlace,
    local_id: &mut Option<String>,
) {
    *in_library = held.is_some();
    *place = held.map_or(LibraryPlace::NotHeld, |held| held.place);
    match held {
        Some(held) => {
            local_id.get_or_insert_with(|| held.local_id.clone());
        }
        None => *local_id = None,
    }
}

/// Lowercased, trimmed, deduplicated ids, at most [`MAX_IDS`].
fn wanted(mbids: &[&str]) -> Vec<Value> {
    let mut wanted: Vec<String> = mbids
        .iter()
        .map(|mbid| mbid.trim().to_ascii_lowercase())
        .filter(|mbid| !mbid.is_empty())
        .collect();
    wanted.sort();
    wanted.dedup();
    wanted.truncate(MAX_IDS);
    wanted.into_iter().map(Value::Text).collect()
}

/// Where the albums with release groups `albums`, the artists with MBIDs
/// `artists` and the library albums `local` stand for `view`, in one read.
///
/// # Errors
///
/// The read's failure.
pub async fn marks(
    db: &Db,
    view: &LibraryView,
    albums: &[&str],
    artists: &[&str],
    local: &[&str],
) -> Result<Marks, ProviderFailure> {
    let (albums, artists, view) = (wanted(albums), wanted(artists), view.clone());
    let mut local: Vec<String> = local.iter().map(|id| (*id).to_owned()).collect();
    local.sort_unstable();
    local.dedup();
    if albums.is_empty() && artists.is_empty() && local.is_empty() {
        return Ok(Marks::default());
    }
    db.read("discover.ownership", move |conn| {
        let seen = Seen::rule_in(conn, &view)?;
        Ok(Marks {
            albums: held_albums(conn, &seen, &albums)?,
            artists: held_artists(conn, &seen, &artists)?,
            local: album_places_known_on_conn(conn, &seen, &local)?,
        })
    })
    .await
    .map_err(|error: droppedneedle_kernel::db::DbError| {
        ProviderFailure::failed(format!("library ownership: {error}"))
    })
}

/// The held albums among release groups `groups` (lowered) for `seen`,
/// each placed by its best copy.
pub(crate) fn held_albums(
    conn: &Connection,
    seen: &Seen,
    groups: &[Value],
) -> rusqlite::Result<HashMap<String, Held>> {
    if groups.is_empty() {
        return Ok(HashMap::new());
    }
    let len = ListLen::new(groups.len());
    if seen.is_everything() {
        let oldest = rows(conn, &sql::owned_albums(len), groups, sql::OwnedRow::read)?;
        return Ok(oldest
            .into_iter()
            .map(|row| {
                let held = Held {
                    local_id: row.local_id,
                    place: LibraryPlace::Yours,
                };
                (row.mbid.to_ascii_lowercase(), held)
            })
            .collect());
    }
    let copies = rows(conn, &sql::group_copies(len), groups, sql::OwnedRow::read)?;
    let mut ids: Vec<String> = copies.iter().map(|copy| copy.local_id.clone()).collect();
    ids.sort_unstable();
    ids.dedup();
    let places = album_places_known_on_conn(conn, seen, &ids)?;
    Ok(best_copies(
        copies
            .into_iter()
            .map(|copy| (copy.mbid.to_ascii_lowercase(), copy.local_id)),
        &places,
    ))
}

/// Each key's best copy among `copies` (key and local album id, oldest
/// first) by `places`; a copy `places` lacks is only on the server.
pub(crate) fn best_copies(
    copies: impl IntoIterator<Item = (String, String)>,
    places: &HashMap<String, LibraryPlace>,
) -> HashMap<String, Held> {
    let mut best: HashMap<String, Held> = HashMap::new();
    for (key, local_id) in copies {
        let place = places
            .get(&local_id)
            .copied()
            .unwrap_or(LibraryPlace::OnServer);
        match best.get_mut(&key) {
            Some(held) if place < held.place => *held = Held { local_id, place },
            Some(_) => {}
            None => {
                best.insert(key, Held { local_id, place });
            }
        }
    }
    best
}

/// The held artists among MBIDs `artists` (lowered) for `seen`: theirs
/// only through an album of theirs, else on the server.
pub(crate) fn held_artists(
    conn: &Connection,
    seen: &Seen,
    artists: &[Value],
) -> rusqlite::Result<HashMap<String, Held>> {
    if artists.is_empty() {
        return Ok(HashMap::new());
    }
    let len = ListLen::new(artists.len());
    let found = |rows: Vec<sql::OwnedRow>, place: LibraryPlace| {
        rows.into_iter().map(move |row| {
            let held = Held {
                local_id: row.local_id,
                place,
            };
            (row.mbid.to_ascii_lowercase(), held)
        })
    };
    let everyone = rows(
        conn,
        &sql::owned_artists(len, MineRule::Everything),
        artists,
        sql::OwnedRow::read,
    )?;
    if seen.mine_rule() == MineRule::Everything {
        return Ok(found(everyone, LibraryPlace::Yours).collect());
    }
    let mine = kept_rows(
        conn,
        seen,
        |rule| sql::owned_artists(len, rule),
        artists,
        sql::OwnedRow::read,
    )?;
    Ok(found(everyone, LibraryPlace::OnServer)
        .chain(found(mine, LibraryPlace::Yours))
        .collect())
}
