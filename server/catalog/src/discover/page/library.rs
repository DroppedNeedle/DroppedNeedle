//! What the discover page reads from the local library: the person's
//! owned albums and the genre index over the scanned tags.
//!
//! A genre counts the distinct artists credited (track, album or album
//! artist) on indexed tracks tagged with it.

use std::collections::HashMap;

use droppedneedle_kernel::db::Db;
use droppedneedle_kernel::db::statement::ListLen;

use super::sql as page_sql;
use crate::discover::{read_all, sql};
use crate::local::view::LibraryView;
use crate::local::view::kept::read_mine;
use rusqlite::types::Value;

/// One library album that owns a release group.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryAlbum {
    /// Lowercased release-group MBID.
    pub release_group_mbid: String,
    /// Lowercased album-artist MBID, when identified.
    pub artist_mbid: Option<String>,
}

/// Library reads over the reader pool.
#[derive(Clone, Debug)]
pub struct LibraryReads {
    db: Db,
}

/// Lowercase and trim a genre the way the scan folds tag names.
pub fn fold(genre: &str) -> String {
    genre.trim().to_lowercase()
}

fn dedup_folded(genres: &[String]) -> Vec<String> {
    let mut seen = Vec::new();
    for genre in genres {
        let folded = fold(genre);
        if !folded.is_empty() && !seen.contains(&folded) {
            seen.push(folded);
        }
    }
    seen
}

impl LibraryReads {
    /// Read over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The database.
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// Every album of `view`'s library that owns a release group, by the
    /// shared ownership rule. Radio hides their groups.
    pub async fn owned_albums(&self, view: &LibraryView) -> Result<Vec<LibraryAlbum>, String> {
        let rows = read_mine(
            &self.db,
            "discover.library.owned_albums",
            view,
            page_sql::library_albums,
            Vec::new(),
            page_sql::LibraryAlbumColumns::read,
        )
        .await
        .map_err(|error| format!("library albums read: {error}"))?;
        Ok(rows
            .into_iter()
            .map(|row| LibraryAlbum {
                release_group_mbid: row.release_group_mbid,
                artist_mbid: row.artist_mbid,
            })
            .collect())
    }

    /// Lowercased artist MBIDs per folded genre, credited on the genre's
    /// tracks in `view`'s library.
    pub async fn artists_for_genres(
        &self,
        view: &LibraryView,
        genres: &[String],
    ) -> Result<HashMap<String, Vec<String>>, String> {
        let wanted = dedup_folded(genres);
        if wanted.is_empty() {
            return Ok(HashMap::new());
        }
        let len = ListLen::new(wanted.len());
        let rows = read_mine(
            &self.db,
            "discover.library.genre_artists",
            view,
            move |rule| page_sql::artists_for_genres(len, rule),
            wanted.into_iter().map(Value::Text).collect(),
            page_sql::GenreArtist::read,
        )
        .await
        .map_err(|error| format!("genre artists read: {error}"))?;
        let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
        for row in rows {
            grouped
                .entry(row.genre_folded)
                .or_default()
                .push(row.artist_mbid);
        }
        Ok(grouped)
    }

    /// Genres per artist, keyed by lowercased artist MBID: the tags on the
    /// library's indexed tracks credited to the artist, most used first,
    /// then the genres discover builds learned from providers
    /// (`catalog_artist_genres`). A genre appears once per artist.
    pub async fn genres_for_artists(
        &self,
        artist_mbids: &[String],
    ) -> Result<HashMap<String, Vec<String>>, String> {
        let mut wanted: Vec<String> = artist_mbids
            .iter()
            .map(|mbid| mbid.trim().to_lowercase())
            .filter(|mbid| !mbid.is_empty())
            .collect();
        wanted.sort();
        wanted.dedup();
        let mut found: HashMap<String, Vec<String>> = HashMap::new();
        for chunk in wanted.chunks(400) {
            let len = ListLen::new(chunk.len());
            let reads = [
                (sql::library_artist_genres(len), "library"),
                (sql::learned_artist_genres(len), "learned"),
            ];
            for (statement, what) in reads {
                let rows = read_all(
                    &self.db,
                    "discover.library.artist_genres",
                    statement,
                    rusqlite::params_from_iter(chunk.to_vec()),
                    sql::ArtistGenre::read,
                )
                .await
                .map_err(|error| format!("{what} artist genres read: {error}"))?;
                for row in rows {
                    let name = row.name.trim();
                    let genres = found.entry(row.mbid).or_default();
                    if !name.is_empty() && !genres.iter().any(|known| fold(known) == row.folded) {
                        genres.push(name.to_owned());
                    }
                }
            }
        }
        Ok(found)
    }

    /// Display names of library artists, keyed by lowercased MBID.
    pub async fn artist_names(
        &self,
        artist_mbids: &[String],
    ) -> Result<HashMap<String, String>, String> {
        let mut names = HashMap::new();
        for chunk in artist_mbids.chunks(400) {
            let wanted: Vec<String> = chunk.iter().map(|mbid| mbid.to_lowercase()).collect();
            let rows = read_all(
                &self.db,
                "discover.library.artist_names",
                sql::library_artist_names(ListLen::new(wanted.len())),
                rusqlite::params_from_iter(wanted),
                sql::LibraryArtistName::read,
            )
            .await
            .map_err(|error| format!("artist names read: {error}"))?;
            names.extend(rows.into_iter().map(|row| (row.mbid, row.name)));
        }
        Ok(names)
    }
}
