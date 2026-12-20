//! Local library reads behind the catalog pages, on the local catalog:
//! which MusicBrainz ids the library holds, which albums have open
//! requests, edition evidence, and the local copy a page falls back to when
//! MusicBrainz is down.
//!
//! Every read is an indexed lookup over the request pool, so these parts of
//! a page stay inside the local read budget whatever the providers do.
//! Ids compare lowercase: MusicBrainz always sends lowercase, tags may not.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::identity::DecisionSource;
use droppedneedle_library::identity::reads::copy_for_group;
use rusqlite::types::Value;

use crate::discover::ownership;
use crate::local::models::LibraryPlace;
use crate::local::sql;
use crate::local::store::{first, rows, texts, track_row};
use crate::local::stores::{StoreError, TrackRecord};
use crate::local::view::{LibraryView, Seen, album_places_known_on_conn};

pub use crate::local::store::LocalCatalog;

/// Most ids bound into one `IN (...)` list.
const MAX_BINDS: usize = 500;

/// A local artist row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalArtist {
    /// Display name.
    pub name: String,
}

/// A local album with its indexed tracks.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalAlbum {
    /// Album title.
    pub title: String,
    /// Album artist name.
    pub artist_name: String,
    /// Album artist MBID, when identified.
    pub artist_mbid: Option<String>,
    /// Original release date, or the indexed year when no original date is known.
    pub release_date: Option<String>,
    /// Whether the library owns this copy: it has at least one indexed
    /// track.
    pub owned: bool,
    /// Indexed tracks in disc and track order.
    pub tracks: Vec<LocalTrack>,
}

/// One indexed local track, as the catalog pages show it.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalTrack {
    /// Disc number.
    pub disc_number: u32,
    /// Track number.
    pub track_number: u32,
    /// Title.
    pub title: String,
    /// Length in milliseconds.
    pub length_ms: Option<u64>,
    /// Recording MBID, when identified.
    pub recording_mbid: Option<String>,
}

impl From<TrackRecord> for LocalTrack {
    fn from(track: TrackRecord) -> Self {
        Self {
            disc_number: u32::try_from(track.disc_number.max(1)).unwrap_or(1),
            track_number: u32::try_from(track.track_number.max(0)).unwrap_or(0),
            title: track.title,
            length_ms: track
                .duration_seconds
                .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                .map(|seconds| (seconds * 1000.0).round() as u64),
            recording_mbid: track.recording_mbid,
        }
    }
}

/// One local album of an artist, for the discography fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalArtistAlbum {
    /// Release-group MBID.
    pub release_group_mbid: String,
    /// Title.
    pub title: String,
    /// Year.
    pub year: Option<i32>,
}

/// One track the library holds by an artist, for its popular songs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalArtistSong {
    /// Title.
    pub title: String,
    /// Recording MBID, when known.
    pub recording_mbid: Option<String>,
    /// The release group the album holding it owns, lowercase.
    pub release_group_mbid: String,
    /// Title of the album holding it.
    pub album_title: String,
    /// Disc number.
    pub disc_number: u32,
    /// Track number.
    pub track_number: u32,
    /// Whether the artist leads the album, rather than appearing on it.
    pub own_album: bool,
}

/// What the library knows about which edition of an album it holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditionEvidence {
    /// Release MBID the library's copy is identified as.
    pub owned_release: Option<String>,
    /// Release MBID a person chose for the library's copy.
    pub chosen_release: Option<String>,
    /// Indexed files in the library's copy, when it has one.
    pub file_count: Option<u32>,
}

fn lowered(ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    ids.iter()
        .map(|id| id.trim().to_ascii_lowercase())
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .collect()
}

/// The `IN (...)` statements the id-set reads run, one per chunk.
#[derive(Clone, Copy)]
enum IdSet {
    /// Owned albums by release group.
    OwnedGroups,
    /// Owned albums by release.
    OwnedReleases,
    /// Albums with an open request.
    Requested,
    /// Songs with an open request.
    RequestedTracks,
}

/// Result of resolving an identifier against local albums before asking
/// MusicBrainz.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalAlbumLookup {
    /// Not a local album id or non-legacy alias.
    NotLocal,
    /// A local album id/alias whose surviving album has no MusicBrainz
    /// release-group identity.
    Unmatched,
    /// A local album id/alias mapped to this MusicBrainz release-group MBID.
    Matched(String),
}

impl LocalCatalog {
    /// The lowercase ids among `ids` one id-set read finds, one read per
    /// chunk.
    async fn collect_ids(&self, set: IdSet, ids: &[String]) -> Result<HashSet<String>, StoreError> {
        let mut found = HashSet::new();
        for chunk in lowered(ids).chunks(MAX_BINDS) {
            // A song's ledger key is its MBID behind `track:`.
            let keyed: Vec<String>;
            let values = match set {
                IdSet::RequestedTracks => {
                    keyed = chunk.iter().map(|id| format!("track:{id}")).collect();
                    texts(&keyed)
                }
                _ => texts(chunk),
            };
            let chunk_found: Vec<String> = self
                .read("catalog.library.ids", move |conn| {
                    let len = ListLen::new(values.len());
                    // The owners statements answer the album id first and
                    // the matched id second.
                    let (text, column) = match set {
                        IdSet::OwnedGroups => (sql::owners_by_group(len), 1),
                        IdSet::OwnedReleases => (sql::owners_by_release(len), 1),
                        IdSet::Requested => (sql::requested_in(len), 0),
                        IdSet::RequestedTracks => (sql::requested_tracks_in(len), 0),
                    };
                    rows(conn, &text, &values, |row| row.get::<_, String>(column))
                })
                .await?;
            found.extend(chunk_found.into_iter().map(|id| id.to_ascii_lowercase()));
        }
        Ok(found)
    }

    /// Every identified artist credited on an owned album: (lowercase MBID,
    /// display name), by name.
    pub async fn identified_artists(&self) -> Result<Vec<(String, String)>, StoreError> {
        self.read_long("catalog.library.identified_artists", |conn| {
            rows(conn, sql::IDENTIFIED_ARTISTS.text(), &[], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
        })
        .await
    }

    /// Identified artists credited on an owned album added or identified at
    /// or after `since_ms` (unix ms).
    pub async fn identified_artists_since(
        &self,
        since_ms: i64,
    ) -> Result<Vec<(String, String)>, StoreError> {
        let values = vec![Value::Integer(since_ms)];
        self.read("catalog.library.identified_artists_since", move |conn| {
            rows(conn, sql::IDENTIFIED_ARTISTS_SINCE.text(), &values, |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
        })
        .await
    }

    /// Every identified owned album: (lowercase release-group MBID, title,
    /// album artist name).
    pub async fn identified_albums(&self) -> Result<Vec<(String, String, String)>, StoreError> {
        self.read_long("catalog.library.identified_albums", |conn| {
            rows(conn, sql::IDENTIFIED_ALBUMS.text(), &[], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
        })
        .await
    }

    /// Identified owned albums added or identified at or after `since_ms`
    /// (unix ms).
    pub async fn identified_albums_since(
        &self,
        since_ms: i64,
    ) -> Result<Vec<(String, String, String)>, StoreError> {
        let values = vec![Value::Integer(since_ms)];
        self.read("catalog.library.identified_albums_since", move |conn| {
            rows(conn, sql::IDENTIFIED_ALBUMS_SINCE.text(), &values, |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
        })
        .await
    }

    /// Where each artist MBID (lowercase) the library holds among `mbids`
    /// stands for `view`: theirs when credited on an album their library
    /// shows, else on the server.
    pub async fn artist_places(
        &self,
        view: &LibraryView,
        mbids: &[String],
    ) -> Result<HashMap<String, LibraryPlace>, StoreError> {
        let ids = lowered(mbids);
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let view = view.clone();
        self.read("catalog.library.artist_places", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            let mut places = HashMap::new();
            for chunk in ids.chunks(MAX_BINDS) {
                let held = ownership::held_artists(conn, &seen, &texts(chunk))?;
                places.extend(held.into_iter().map(|(mbid, held)| (mbid, held.place)));
            }
            Ok(places)
        })
        .await
    }

    /// Whether the artist only appears on the library's tracks (a featured
    /// or guest credit on someone else's album) without an album of their
    /// own.
    pub async fn artist_appears(&self, mbid: &str) -> Result<bool, StoreError> {
        let values = vec![Value::Text(mbid.to_ascii_lowercase())];
        let found: Option<i64> = self
            .read("catalog.library.artist_appears", move |conn| {
                first(conn, sql::ARTIST_APPEARS.text(), &values, |row| row.get(0))
            })
            .await?;
        Ok(found.is_some())
    }

    /// The release-group MBIDs (lowercase) of owned albums. A release MBID
    /// passed in also matches, returning the release MBID, so callers
    /// holding either id get an answer.
    pub async fn owned_albums(&self, mbids: &[String]) -> Result<HashSet<String>, StoreError> {
        let by_group = self.collect_ids(IdSet::OwnedGroups, mbids).await?;
        let by_release = self.collect_ids(IdSet::OwnedReleases, mbids).await?;
        Ok(by_group.union(&by_release).cloned().collect())
    }

    /// Where each album MBID (lowercase) the library holds among `mbids`,
    /// a release group or a release as [`Self::owned_albums`] matches them,
    /// stands for `view`: the best place over its copies, with that copy.
    pub async fn album_places_by_mbid(
        &self,
        view: &LibraryView,
        mbids: &[String],
    ) -> Result<HashMap<String, ownership::Held>, StoreError> {
        let ids = lowered(mbids);
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let view = view.clone();
        self.read("catalog.library.album_places", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            let mut copies: Vec<(String, String)> = Vec::new();
            for chunk in ids.chunks(MAX_BINDS) {
                let values = texts(chunk);
                let len = ListLen::new(values.len());
                // Each owners statement answers the album id, then the id
                // it matched.
                for text in [sql::owners_by_group(len), sql::owners_by_release(len)] {
                    copies.extend(rows(conn, &text, &values, |row| {
                        let album: String = row.get(0)?;
                        let mbid: String = row.get(1)?;
                        Ok((mbid.to_ascii_lowercase(), album))
                    })?);
                }
            }
            let mut albums: Vec<String> = copies.iter().map(|(_, album)| album.clone()).collect();
            albums.sort_unstable();
            albums.dedup();
            let places = album_places_known_on_conn(conn, &seen, &albums)?;
            Ok(ownership::best_copies(copies, &places)
                .into_iter()
                .collect())
        })
        .await
    }

    /// The ISRCs (uppercase) among `isrcs` and the recordings (lowercase)
    /// among `recordings` an indexed library track carries or is: a song
    /// the library holds whatever album its file is on.
    pub async fn owned_songs(
        &self,
        isrcs: &[String],
        recordings: &[String],
    ) -> Result<HashSet<String>, StoreError> {
        let mut found = HashSet::new();
        let isrcs: Vec<String> = isrcs.iter().map(|isrc| isrc.to_ascii_uppercase()).collect();
        for (asked, isrc) in [(isrcs, true), (lowered(recordings), false)] {
            for chunk in asked.chunks(MAX_BINDS) {
                let values = texts(chunk);
                let chunk_found: Vec<String> = self
                    .read("catalog.library.owned_songs", move |conn| {
                        let len = ListLen::new(values.len());
                        let text = if isrc {
                            sql::owned_isrcs_in(len)
                        } else {
                            sql::owned_recordings_in(len)
                        };
                        rows(conn, &text, &values, |row| row.get::<_, String>(0))
                    })
                    .await?;
                found.extend(chunk_found);
            }
        }
        Ok(found)
    }

    /// One ISRC of each of `ids` tracks whose tags carry any, by track id.
    pub async fn track_isrcs(&self, ids: &[String]) -> Result<HashMap<String, String>, StoreError> {
        let mut found = HashMap::new();
        for chunk in ids.chunks(MAX_BINDS) {
            let values = texts(chunk);
            let rows_found = self
                .read("catalog.library.track_isrcs", move |conn| {
                    let text = super::sql::track_isrcs_in(ListLen::new(values.len()));
                    rows(conn, &text, &values, super::sql::TrackIsrcRow::read)
                })
                .await?;
            found.extend(
                rows_found
                    .into_iter()
                    .map(|row| (row.local_track_id, row.isrc)),
            );
        }
        Ok(found)
    }

    /// Every owned release-group MBID (lowercase, sorted): the unfiltered
    /// form of [`Self::owned_albums`].
    pub async fn all_owned_release_groups(&self) -> Result<Vec<String>, StoreError> {
        self.read_long("catalog.library.owned_groups", |conn| {
            rows(conn, sql::OWNED_GROUPS.text(), &[], |row| row.get(0))
        })
        .await
    }

    /// The album MBIDs (lowercase) with an open acquisition request.
    pub async fn requested_albums(&self, mbids: &[String]) -> Result<HashSet<String>, StoreError> {
        self.collect_ids(IdSet::Requested, mbids).await
    }

    /// The recording MBIDs (lowercase) with an open acquisition request.
    pub async fn requested_tracks(&self, mbids: &[String]) -> Result<HashSet<String>, StoreError> {
        self.collect_ids(IdSet::RequestedTracks, mbids).await
    }

    /// The live local artist behind one MBID.
    pub async fn artist(&self, mbid: &str) -> Result<Option<LocalArtist>, StoreError> {
        let values = vec![Value::Text(mbid.to_ascii_lowercase())];
        self.read("catalog.library.artist", move |conn| {
            first(conn, sql::LOCAL_ARTIST.text(), &values, |row| {
                Ok(LocalArtist { name: row.get(0)? })
            })
        })
        .await
    }

    /// The identified owned albums led by one artist MBID, newest first.
    pub async fn artist_albums(&self, mbid: &str) -> Result<Vec<LocalArtistAlbum>, StoreError> {
        let values = vec![Value::Text(mbid.to_ascii_lowercase())];
        self.read("catalog.library.artist_albums", move |conn| {
            rows(conn, sql::LOCAL_ARTIST_ALBUMS.text(), &values, |row| {
                Ok(LocalArtistAlbum {
                    release_group_mbid: row.get(0)?,
                    title: row.get(1)?,
                    year: row.get(2)?,
                })
            })
        })
        .await
    }

    /// The tracks one artist MBID is credited on, on albums that own a
    /// release group and `view` keeps, the artist's own albums first.
    pub async fn artist_songs(
        &self,
        view: &LibraryView,
        mbid: &str,
    ) -> Result<Vec<LocalArtistSong>, StoreError> {
        let values = vec![Value::Text(mbid.to_ascii_lowercase())];
        let view = view.clone();
        self.read("catalog.library.artist_songs", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            seen.rows(
                conn,
                &crate::local::view::sql::artist_songs(seen.keep()),
                &values,
                |row| {
                    let song = sql::ArtistSongColumns::read(row)?;
                    Ok(LocalArtistSong {
                        title: song.title,
                        recording_mbid: song.recording_mbid,
                        release_group_mbid: song.release_group_mbid,
                        album_title: song.album_title,
                        disc_number: u32::try_from(song.disc_number.max(1)).unwrap_or(1),
                        track_number: u32::try_from(song.track_number.max(0)).unwrap_or(0),
                        own_album: song.own_album,
                    })
                },
            )
        })
        .await
    }

    /// The local copy of one release group, live with or without files
    /// (one with files first, then one picked by hand, then the oldest), with its
    /// indexed tracks.
    pub async fn album(&self, release_group_mbid: &str) -> Result<Option<LocalAlbum>, StoreError> {
        let values = vec![Value::Text(release_group_mbid.to_ascii_lowercase())];
        let found = self
            .read("catalog.library.album", move |conn| {
                first(conn, sql::LOCAL_ALBUM.text(), &values, |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        LocalAlbum {
                            title: row.get(1)?,
                            artist_name: row.get(2)?,
                            release_date: row.get(3)?,
                            artist_mbid: row.get(4)?,
                            owned: row.get(5)?,
                            tracks: Vec::new(),
                        },
                    ))
                })
            })
            .await?;
        let Some((album_id, mut album)) = found else {
            return Ok(None);
        };
        let values = vec![Value::Text(album_id)];
        let tracks = self
            .read("catalog.library.album.tracks", move |conn| {
                rows(conn, sql::LOCAL_ALBUM_TRACKS.text(), &values, track_row)
            })
            .await?;
        album.tracks = tracks.into_iter().map(LocalTrack::from).collect();
        Ok(Some(album))
    }

    /// The release group the album a local id or alias names now is
    /// identified as, or [`LocalAlbumLookup::Unmatched`] when the id names a
    /// local album without a MusicBrainz release group. A v2 release-group
    /// alias names nothing here: it is a real MusicBrainz id.
    pub async fn group_for_album(&self, album_id: &str) -> Result<LocalAlbumLookup, StoreError> {
        let values = vec![Value::Text(album_id.to_owned())];
        let row: Option<(String, Option<String>)> = self
            .read("catalog.library.group_for_album", move |conn| {
                first(conn, sql::GROUP_FOR_ALBUM.text(), &values, |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })
            })
            .await?;
        Ok(match row {
            None => LocalAlbumLookup::NotLocal,
            Some((_, Some(group))) if !group.trim().is_empty() => LocalAlbumLookup::Matched(group),
            Some(_) => LocalAlbumLookup::Unmatched,
        })
    }

    /// Whether `id` is a local artist primary key (not a MusicBrainz MBID).
    pub async fn is_local_artist_id(&self, id: &str) -> Result<bool, StoreError> {
        let values = vec![Value::Text(id.to_owned())];
        let found: Option<bool> = self
            .read("catalog.library.is_local_artist_id", move |conn| {
                first(conn, sql::IS_LOCAL_ARTIST_ID.text(), &values, |row| {
                    row.get(0)
                })
            })
            .await?;
        Ok(found.unwrap_or(false))
    }

    /// The library copy's edition (who chose it) and file count for one
    /// release group. Several copies read as one with files first, then a
    /// chosen one, then the oldest. A copy without files holds no edition
    /// (its choice returns if its files are put back).
    pub async fn edition_evidence(
        &self,
        release_group_mbid: &str,
    ) -> Result<EditionEvidence, StoreError> {
        let release_group_mbid = release_group_mbid.to_owned();
        let copy = self
            .read("catalog.library.edition_evidence", move |conn| {
                copy_for_group(conn, &release_group_mbid)
            })
            .await?;
        let Some(copy) = copy else {
            return Ok(EditionEvidence::default());
        };
        Ok(EditionEvidence {
            chosen_release: copy
                .release_mbid
                .clone()
                .filter(|_| copy.source.is_some_and(DecisionSource::is_persons_choice)),
            owned_release: copy.release_mbid.filter(|_| copy.file_count > 0),
            file_count: u32::try_from(copy.file_count)
                .ok()
                .filter(|count| *count > 0),
        })
    }
}
