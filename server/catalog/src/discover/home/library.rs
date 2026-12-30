//! What home and the genre page read from the local library: the newest
//! albums, the artists with the most albums, the user's recent plays and
//! most played albums, the albums with a round birthday this year, the
//! owned artists and albums of one genre, and the albums whose art can make
//! up a genre's collage.
//!
//! Only albums with at least one indexed track count, and retired albums
//! and artists never show.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use droppedneedle_auth::times::{ms_to_secs, to_iso};
use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::{Db, DbError};
use rusqlite::Connection;
use rusqlite::types::Value;

use super::sql;
use crate::artwork::local::library_folder;
use crate::discover::page::library::fold;
use crate::discover::read_all;
use crate::local::models::LibraryPlace;
use crate::local::store::rows;
use crate::local::view::kept::{kept_rows, read_mine};
use crate::local::view::{LibraryView, Seen, album_places_on_conn};

/// One library album on a shelf.
#[derive(Debug, Clone, PartialEq)]
pub struct HomeAlbum {
    /// Native album id.
    pub local_id: String,
    /// Album title.
    pub title: String,
    /// Album artist name.
    pub artist_name: Option<String>,
    /// Release-group MBID, when identified.
    pub release_group_mbid: Option<String>,
    /// Album artist MBID, when identified.
    pub artist_mbid: Option<String>,
    /// Release year, when tagged.
    pub year: Option<i64>,
    /// Version of the album's own art (a folder image or an embedded
    /// picture), when it has some.
    pub art_version: Option<i64>,
}

/// One library artist on a shelf.
#[derive(Debug, Clone, PartialEq)]
pub struct HomeArtist {
    /// Native artist id.
    pub local_id: String,
    /// Display name.
    pub name: String,
    /// MusicBrainz artist id, when identified.
    pub mbid: Option<String>,
    /// Albums credited to the artist.
    pub album_count: i64,
}

/// One album the user played, with their plays.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayedAlbum {
    /// The album.
    pub album: HomeAlbum,
    /// The user's plays of it in the window read.
    pub plays: i64,
    /// Where it stands in their library.
    pub place: LibraryPlace,
}

/// One play from the user's history.
#[derive(Debug, Clone, PartialEq)]
pub struct Play {
    /// Track title.
    pub track_name: String,
    /// Artist name.
    pub artist_name: String,
    /// Album title, when known.
    pub album_name: Option<String>,
    /// Recording MBID, when known.
    pub recording_mbid: Option<String>,
    /// Release-group MBID, when known.
    pub release_group_mbid: Option<String>,
    /// When it played (RFC 3339).
    pub played_at: String,
    /// Live local library album id, when known.
    pub local_album_id: Option<String>,
    /// Live local library artist id, when known.
    pub local_artist_id: Option<String>,
    /// Linked artist MusicBrainz id, when known.
    pub artist_mbid: Option<String>,
    /// Version of the local album's own art (folder or embedded), when present.
    pub art_version: Option<i64>,
}

/// One album whose art could stand for a genre.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtCandidate {
    /// Native album id.
    pub album_id: String,
    /// Album title.
    pub album_title: String,
    /// Album artist name, when known.
    pub album_artist_name: Option<String>,
    /// Album artist id, when known.
    pub album_artist_id: Option<String>,
    /// Indexed tracks of the album tagged with the genre.
    pub match_count: i64,
    /// Art version.
    pub cover_version: i64,
    /// Hash of the art bytes when the scan last read them.
    pub content_hash: Option<String>,
    /// `folder` or `embedded`.
    pub source: String,
    /// The folder image, or the file of the track holding the picture.
    pub path: String,
    /// The library folder the path was scanned under.
    pub root: Option<PathBuf>,
}

/// The collage candidates of one genre.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GenreCandidates {
    /// Folded genre name.
    pub folded: String,
    /// Goes up whenever art or tags of an album in the genre change.
    pub revision: i64,
    /// Albums with servable art, most matching tracks first.
    pub candidates: Vec<ArtCandidate>,
}

/// Library reads over the reader pool.
#[derive(Clone, Debug)]
pub struct HomeLibrary {
    db: Db,
}

fn album(row: sql::HomeAlbumColumns) -> HomeAlbum {
    HomeAlbum {
        local_id: row.id,
        title: row.title,
        artist_name: row.artist_name.filter(|name| !name.is_empty()),
        release_group_mbid: row.rg,
        artist_mbid: row.artist_mbid,
        year: row.year,
        art_version: row.art_version,
    }
}

fn artist(row: sql::HomeArtistColumns) -> HomeArtist {
    HomeArtist {
        local_id: row.id,
        name: row.display_name,
        mbid: row.mbid,
        album_count: row.album_count,
    }
}

impl HomeLibrary {
    /// Read over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The newest albums in `view`'s library.
    pub async fn recent_albums(
        &self,
        view: &LibraryView,
        limit: i64,
    ) -> Result<Vec<HomeAlbum>, String> {
        let rows = read_mine(
            &self.db,
            "discover.home.recent_albums",
            view,
            sql::recent_albums,
            vec![Value::Integer(limit.max(1))],
            sql::HomeAlbumColumns::read,
        )
        .await
        .map_err(|error| format!("recent albums read: {error}"))?;
        Ok(rows.into_iter().map(album).collect())
    }

    /// Deterministic per-user daily crate shuffle across `view`'s library,
    /// excluding albums in `exclude_ids` whenever other albums exist.
    /// Small libraries whose entire collection is already in `exclude_ids`
    /// gracefully fall back to the daily-shuffled full set so the shelf stays
    /// ordered deterministically for the day without going blank.
    pub async fn crate_albums(
        &self,
        view: &LibraryView,
        utc_day: i64,
        exclude_ids: &HashSet<String>,
        limit: usize,
    ) -> Result<Vec<HomeAlbum>, String> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let all_ids: Vec<String> = read_mine(
            &self.db,
            "discover.home.crate_album_ids",
            view,
            sql::crate_album_ids,
            Vec::new(),
            |row| row.get::<_, String>(0),
        )
        .await
        .map_err(|error| format!("crate album ids read: {error}"))?;
        if all_ids.is_empty() {
            return Ok(Vec::new());
        }
        let has_other = all_ids.iter().any(|id| !exclude_ids.contains(id.as_str()));
        let pool: Vec<String> = if has_other {
            all_ids
                .into_iter()
                .filter(|id| !exclude_ids.contains(id.as_str()))
                .collect()
        } else {
            all_ids
        };
        let seed = daily_crate_seed(view.user_id(), utc_day);
        let mut ranked: Vec<(u64, String)> = pool
            .into_iter()
            .map(|id| (crate_rank(seed, &id), id))
            .collect();
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, |a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            ranked.truncate(limit);
        }
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let chosen: Vec<String> = ranked.into_iter().map(|(_, id)| id).collect();
        let ids_json = serde_json::to_string(&chosen)
            .map_err(|error| format!("crate album ids json: {error}"))?;
        let rows = read_mine(
            &self.db,
            "discover.home.crate_albums",
            view,
            sql::home_albums_by_ids,
            vec![Value::Text(ids_json)],
            sql::HomeAlbumColumns::read,
        )
        .await
        .map_err(|error| format!("crate albums read: {error}"))?;
        let mut by_id: HashMap<String, HomeAlbum> = rows
            .into_iter()
            .map(|row| {
                let item = album(row);
                (item.local_id.clone(), item)
            })
            .collect();
        Ok(chosen
            .into_iter()
            .filter_map(|id| by_id.remove(&id))
            .collect())
    }

    /// Dated albums of `view`'s library, newest original release first.
    pub async fn latest_release_albums(
        &self,
        view: &LibraryView,
        limit: i64,
    ) -> Result<Vec<HomeAlbum>, String> {
        let rows = read_mine(
            &self.db,
            "discover.home.latest_release_albums",
            view,
            sql::latest_release_albums,
            vec![Value::Integer(limit.max(1))],
            sql::HomeAlbumColumns::read,
        )
        .await
        .map_err(|error| format!("latest release albums read: {error}"))?;
        Ok(rows.into_iter().map(album).collect())
    }

    /// Albums of `view`'s library released exactly one of `ages` years
    /// before `this_year`, oldest first.
    pub async fn anniversary_albums(
        &self,
        view: &LibraryView,
        this_year: i64,
        ages: &[i64],
        limit: i64,
    ) -> Result<Vec<HomeAlbum>, String> {
        if ages.is_empty() {
            return Ok(Vec::new());
        }
        let binds: Vec<Value> = ages
            .iter()
            .map(|age| this_year - age)
            .chain([limit.max(1)])
            .map(Value::Integer)
            .collect();
        let years = ListLen::new(ages.len());
        let rows = read_mine(
            &self.db,
            "discover.home.anniversary_albums",
            view,
            move |rule| sql::anniversary_albums(years, rule),
            binds,
            sql::ShelfAlbumColumns::read,
        )
        .await
        .map_err(|error| format!("anniversary albums read: {error}"))?;
        Ok(rows
            .into_iter()
            .map(|row| HomeAlbum {
                local_id: row.id,
                title: row.title,
                artist_name: row.album_artist_name,
                release_group_mbid: row.release_group_mbid,
                artist_mbid: row.artist_mbid,
                year: row.year,
                art_version: None,
            })
            .collect())
    }

    /// The artists with the most albums in `view`'s library.
    pub async fn top_artists(
        &self,
        view: &LibraryView,
        limit: i64,
    ) -> Result<Vec<HomeArtist>, String> {
        let rows = read_mine(
            &self.db,
            "discover.home.top_artists",
            view,
            sql::top_artists,
            vec![Value::Integer(limit.max(1))],
            sql::HomeArtistColumns::read,
        )
        .await
        .map_err(|error| format!("library artists read: {error}"))?;
        Ok(rows.into_iter().map(artist).collect())
    }

    /// The user's latest plays, newest first.
    pub async fn recent_plays(&self, user_id: &str, limit: i64) -> Result<Vec<Play>, String> {
        let rows = read_all(
            &self.db,
            "discover.home.recent_plays",
            sql::RECENT_PLAYS.text(),
            (user_id.to_owned(), limit.max(1)),
            sql::PlayColumns::read,
        )
        .await
        .map_err(|error| format!("play history read: {error}"))?;
        Ok(rows
            .into_iter()
            .map(|row| Play {
                track_name: row.track_name,
                artist_name: row.artist_name,
                album_name: row.album_name,
                recording_mbid: row.recording_mbid,
                release_group_mbid: row.release_group_mbid,
                played_at: to_iso(ms_to_secs(row.played_at.0)),
                local_album_id: row.local_album_id,
                local_artist_id: row.local_artist_id,
                artist_mbid: row.artist_mbid,
                art_version: row.art_version,
            })
            .collect())
    }

    /// The albums `view`'s person played most since `since_ms` (unix ms),
    /// most played first: only albums the library lists, each with where it
    /// stands in their library, read in the same snapshot.
    pub async fn played_albums(
        &self,
        view: &LibraryView,
        since_ms: i64,
        limit: i64,
    ) -> Result<Vec<PlayedAlbum>, String> {
        let view = view.clone();
        let (rows, places) = self
            .db
            .read("discover.home.played_albums", move |conn| {
                let rows = rows(
                    conn,
                    sql::PLAYED_ALBUMS.text(),
                    &[
                        Value::Text(view.user_id().to_owned()),
                        Value::Integer(since_ms),
                        Value::Integer(limit.max(1)),
                    ],
                    sql::PlayedAlbumColumns::read,
                )?;
                let mut ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
                ids.sort_unstable();
                ids.dedup();
                let places = album_places_on_conn(conn, &view, &ids)?;
                Ok((rows, places))
            })
            .await
            .map_err(|error: DbError| format!("played albums read: {error}"))?;
        Ok(rows
            .into_iter()
            .map(|row| PlayedAlbum {
                plays: row.plays,
                place: places.get(&row.id).copied().unwrap_or_default(),
                album: HomeAlbum {
                    local_id: row.id,
                    title: row.title,
                    artist_name: row.artist_name.filter(|name| !name.is_empty()),
                    release_group_mbid: row.rg,
                    artist_mbid: row.artist_mbid,
                    year: row.year,
                    art_version: row.art_version,
                },
            })
            .collect())
    }

    /// Artists credited on a genre's tracks in `view`'s library, by name.
    pub async fn genre_artists(
        &self,
        view: &LibraryView,
        genre: &str,
        limit: i64,
    ) -> Result<Vec<HomeArtist>, String> {
        let folded = fold(genre);
        if folded.is_empty() {
            return Ok(Vec::new());
        }
        let rows = read_mine(
            &self.db,
            "discover.home.genre_artists",
            view,
            sql::genre_artists,
            vec![Value::Text(folded), Value::Integer(limit.max(1))],
            sql::HomeArtistColumns::read,
        )
        .await
        .map_err(|error| format!("genre artists read: {error}"))?;
        Ok(rows.into_iter().map(artist).collect())
    }

    /// Albums of `view`'s library with tracks tagged with one genre,
    /// recently changed first.
    pub async fn genre_albums(
        &self,
        view: &LibraryView,
        genre: &str,
        limit: i64,
    ) -> Result<Vec<HomeAlbum>, String> {
        let folded = fold(genre);
        if folded.is_empty() {
            return Ok(Vec::new());
        }
        let rows = read_mine(
            &self.db,
            "discover.home.genre_albums",
            view,
            sql::genre_albums,
            vec![Value::Text(folded), Value::Integer(limit.max(1))],
            sql::HomeAlbumColumns::read,
        )
        .await
        .map_err(|error| format!("genre albums read: {error}"))?;
        Ok(rows.into_iter().map(album).collect())
    }

    /// The artwork revision of each folded genre (0 when it has none), the
    /// memo key for `view`, and collage candidates for every genre whose
    /// `(key, folded, revision)` is not in `known`: read in one pooled read
    /// and WAL snapshot so key, revisions and candidates always agree.
    pub async fn genre_art_snapshot(
        &self,
        view: &LibraryView,
        folded: &[String],
        known: HashSet<(String, String, i64)>,
    ) -> Result<(HashMap<String, i64>, String, Vec<GenreCandidates>), String> {
        let view = view.clone();
        let manual_covers_dir = droppedneedle_kernel::db::manual_covers::beside(self.db.path());
        let asked: Vec<String> = folded.to_vec();
        let values: Vec<Value> = folded.iter().cloned().map(Value::Text).collect();
        self.db
            .read("discover.home.genre_art", move |conn| {
                // Revisions, the library memo key and any missing candidates
                // must agree on one snapshot of the library and its genres.
                let seen = Seen::rule_in(conn, &view)?;
                let key = seen.memo_key();
                if values.is_empty() {
                    return Ok((HashMap::new(), key, Vec::new()));
                }
                let revisions: HashMap<String, i64> = rows(
                    conn,
                    &sql::genre_revisions(ListLen::new(values.len())),
                    &values,
                    sql::GenreRevision::read,
                )?
                .into_iter()
                .map(|row| (row.genre_folded, row.value))
                .collect();
                let missing: Vec<String> = asked
                    .into_iter()
                    .filter(|genre| {
                        let rev = revisions.get(genre).copied().unwrap_or(0);
                        !known.contains(&(key.clone(), genre.clone(), rev))
                    })
                    .collect();
                let candidates = if missing.is_empty() {
                    Vec::new()
                } else {
                    art_candidates_on_conn(conn, &seen, &missing, &manual_covers_dir)?
                };
                Ok((revisions, key, candidates))
            })
            .await
            .map_err(|error: DbError| format!("genre artwork read: {error}"))
    }

    /// Collage candidates for each genre (folded, deduplicated, at most
    /// 20), in the order asked: albums of `view`'s library whose own art the
    /// artwork route can serve, most matching tracks first.
    pub async fn art_candidates(
        &self,
        view: &LibraryView,
        genres: &[String],
    ) -> Result<Vec<GenreCandidates>, String> {
        let mut folded: Vec<String> = Vec::new();
        for genre in genres {
            let name = fold(genre);
            if !name.is_empty() && !folded.contains(&name) && folded.len() < 20 {
                folded.push(name);
            }
        }
        if folded.is_empty() {
            return Ok(Vec::new());
        }
        let view = view.clone();
        let manual_covers_dir = droppedneedle_kernel::db::manual_covers::beside(self.db.path());
        self.db
            .read("discover.home.art_candidates", move |conn| {
                let seen = Seen::rule_in(conn, &view)?;
                Ok::<_, DbError>(art_candidates_on_conn(
                    conn,
                    &seen,
                    &folded,
                    &manual_covers_dir,
                )?)
            })
            .await
            .map_err(|error| format!("genre artwork read: {error}"))
    }
}

fn art_candidates_on_conn(
    conn: &Connection,
    seen: &Seen,
    folded: &[String],
    manual_covers_dir: &Path,
) -> rusqlite::Result<Vec<GenreCandidates>> {
    if folded.is_empty() {
        return Ok(Vec::new());
    }
    let len = ListLen::new(folded.len());
    let binds: Vec<Value> = folded
        .iter()
        .enumerate()
        .flat_map(|(ordinal, genre)| [Value::Text(genre.clone()), Value::Integer(ordinal as i64)])
        .collect();
    let rows = kept_rows(
        conn,
        seen,
        |rule| sql::art_candidates(len, rule),
        &binds,
        sql::ArtCandidateColumns::read,
    )?;
    let mut out: Vec<GenreCandidates> = Vec::new();
    for row in rows {
        if out
            .last()
            .is_none_or(|last| last.folded != row.genre_folded)
        {
            out.push(GenreCandidates {
                folded: row.genre_folded,
                revision: row.revision,
                candidates: Vec::new(),
            });
        }
        let (
            Some(album_id),
            Some(album_title),
            Some(cover_version),
            Some(source),
            Some(path),
            Some(last),
        ) = (
            row.album_id,
            row.album_title,
            row.cover_version,
            row.source,
            row.path,
            out.last_mut(),
        )
        else {
            continue;
        };
        let (path, root) = if source == "manual" {
            if droppedneedle_kernel::db::manual_covers::parse_locator(&path).is_none() {
                continue;
            }
            let full = manual_covers_dir.join(&path);
            (
                full.to_string_lossy().into_owned(),
                Some(manual_covers_dir.to_path_buf()),
            )
        } else {
            let root =
                library_folder(Path::new(&path), row.tracks.as_deref()).map(|(root, _)| root);
            (path, root)
        };
        last.candidates.push(ArtCandidate {
            album_id,
            album_title,
            album_artist_name: row.album_artist_name,
            album_artist_id: row.album_artist_id,
            match_count: row.match_count.unwrap_or(0),
            cover_version,
            content_hash: row.content_hash,
            source,
            path,
            root,
        });
    }
    Ok(out)
}

fn fnv1a64(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn daily_crate_seed(user_id: &str, utc_day: i64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    hash = fnv1a64(hash, user_id.as_bytes());
    hash = fnv1a64(hash, b":daily_crate:");
    hash = fnv1a64(hash, &utc_day.to_le_bytes());
    splitmix64(hash)
}

fn crate_rank(seed: u64, album_id: &str) -> u64 {
    splitmix64(fnv1a64(seed, album_id.as_bytes()))
}
