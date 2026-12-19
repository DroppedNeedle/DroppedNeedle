//! The library and playlist reads behind radio: owned tracks by artist or
//! album and the artists on one playlist.

use std::collections::{BTreeSet, HashMap};

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::{Db, DbError, fold_text};
use droppedneedle_library::identify::artist_links::placeholder;
use droppedneedle_library::scan::naming::artist_name_key;
use rusqlite::OptionalExtension as _;
use rusqlite::types::Value;

use super::sql as radio_sql;
use crate::discover::models::RadioPlanTrack;
use crate::discover::{read_all, sql};
use crate::local::view::LibraryView;
use crate::local::view::kept::read_mine;
use crate::metadata::is_mbid;

fn track(row: radio_sql::RadioTrackColumns) -> RadioPlanTrack {
    RadioPlanTrack {
        track_name: if row.title.is_empty() {
            "Unknown".to_owned()
        } else {
            row.title
        },
        artist_name: if row.artist_name.is_empty() {
            "Unknown".to_owned()
        } else {
            row.artist_name
        },
        artist_mbid: if row.artist_mbid.is_empty() {
            row.album_artist_mbid
        } else {
            row.artist_mbid
        },
        recording_mbid: row.recording_mbid,
        album_mbid: row.release_group_mbid,
        album_name: row.album_title,
        in_library: true,
        local_file_id: Some(row.id),
        local_album_id: Some(row.local_album_id),
        file_format: row.file_format.map(|format| format.to_ascii_lowercase()),
        duration_s: row.duration_seconds,
        reason: None,
    }
}

/// A playlist a station plays from: its name and the library tracks its
/// entries name, in playlist order.
#[derive(Debug, Clone)]
pub struct PlaylistSeeds {
    pub name: String,
    pub track_ids: Vec<String>,
}

/// Lowercased ids, then the limit.
fn id_binds<'a>(ids: impl Iterator<Item = &'a String>, limit: i64) -> Vec<Value> {
    ids.map(|id| Value::Text(id.to_ascii_lowercase()))
        .chain([Value::Integer(limit.max(1))])
        .collect()
}

/// Reads over the catalog database.
#[derive(Clone)]
pub struct RadioLibrary {
    db: Db,
}

impl RadioLibrary {
    /// Reads over this database.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// Up to `limit` owned tracks, in random order, whose track artist or
    /// album artist is one of `artist_mbids`. Tracks of unidentified
    /// albums are left out.
    pub async fn tracks_by_artists(
        &self,
        view: &LibraryView,
        artist_mbids: &[String],
        limit: i64,
    ) -> Result<Vec<RadioPlanTrack>, String> {
        Ok(self
            .pool_tracks(view, artist_mbids, limit)
            .await?
            .into_iter()
            .map(|(track, _)| track)
            .collect())
    }

    /// As [`Self::tracks_by_artists`], each with its album artist's
    /// MusicBrainz id (empty when unknown).
    pub async fn pool_tracks(
        &self,
        view: &LibraryView,
        artist_mbids: &[String],
        limit: i64,
    ) -> Result<Vec<(RadioPlanTrack, String)>, String> {
        if artist_mbids.is_empty() {
            return Ok(Vec::new());
        }
        let len = ListLen::new(artist_mbids.len());
        let rows = read_mine(
            &self.db,
            "discover.radio.tracks_by_artists",
            view,
            move |rule| radio_sql::radio_tracks_by_artists(len, rule),
            id_binds(artist_mbids.iter().chain(artist_mbids), limit),
            radio_sql::RadioTrackColumns::read,
        )
        .await
        .map_err(|error| format!("radio library tracks: {error}"))?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let album_artist = row.album_artist_mbid.clone();
                (track(row), album_artist)
            })
            .collect())
    }

    /// Up to `limit` owned tracks of these albums, album by album in the
    /// given order, then disc and track order.
    pub async fn tracks_of_albums(
        &self,
        view: &LibraryView,
        release_group_mbids: &[String],
        limit: i64,
    ) -> Result<Vec<RadioPlanTrack>, String> {
        if release_group_mbids.is_empty() {
            return Ok(Vec::new());
        }
        let len = ListLen::new(release_group_mbids.len());
        let rows = read_mine(
            &self.db,
            "discover.radio.tracks_of_albums",
            view,
            move |rule| radio_sql::radio_tracks_of_albums(len, rule),
            id_binds(release_group_mbids.iter(), limit),
            radio_sql::RadioTrackColumns::read,
        )
        .await
        .map_err(|error| format!("radio album tracks: {error}"))?;
        let mut tracks: Vec<RadioPlanTrack> = rows.into_iter().map(track).collect();
        let order = |track: &RadioPlanTrack| {
            let album = track.album_mbid.as_deref().unwrap_or("");
            release_group_mbids
                .iter()
                .position(|mbid| mbid.eq_ignore_ascii_case(album))
                .unwrap_or(release_group_mbids.len())
        };
        // A stable sort keeps the disc and track order inside each album.
        tracks.sort_by_key(order);
        Ok(tracks)
    }

    /// The library tracks among `ids` that are in the library now, in no
    /// particular order.
    pub async fn tracks_by_ids(
        &self,
        view: &LibraryView,
        ids: &[String],
    ) -> Result<Vec<RadioPlanTrack>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let len = ListLen::new(ids.len());
        let rows = read_mine(
            &self.db,
            "discover.radio.tracks_by_ids",
            view,
            move |rule| radio_sql::radio_tracks_by_ids(len, rule),
            ids.iter().cloned().map(Value::Text).collect(),
            radio_sql::RadioTrackColumns::read,
        )
        .await
        .map_err(|error| format!("radio tracks by id: {error}"))?;
        Ok(rows.into_iter().map(track).collect())
    }

    /// The playlist's name and library tracks when the caller may read it,
    /// as [`Self::playlist_artists`] decides.
    pub async fn playlist_seeds(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<Option<PlaylistSeeds>, String> {
        let names = read_all(
            &self.db,
            "discover.radio.playlist_name",
            sql::VISIBLE_PLAYLIST_NAME.text(),
            (playlist_id.to_owned(), user_id.to_owned()),
            |row| row.get::<_, String>(0),
        )
        .await
        .map_err(|error| format!("playlist read: {error}"))?;
        let Some(name) = names.into_iter().next() else {
            return Ok(None);
        };
        let track_ids = read_all(
            &self.db,
            "discover.radio.playlist_library_tracks",
            sql::PLAYLIST_LIBRARY_TRACKS.text(),
            (playlist_id.to_owned(),),
            |row| row.get::<_, String>(0),
        )
        .await
        .map_err(|error| format!("playlist tracks read: {error}"))?;
        Ok(Some(PlaylistSeeds { name, track_ids }))
    }

    /// The library tracks `user_id` skipped within `early_ms` of their
    /// start on a station at least `times` times since `since_ms`. It reads
    /// how plays ended, which is no play count, scrobble or statistic.
    pub async fn rested(
        &self,
        user_id: &str,
        early_ms: i64,
        since_ms: i64,
        times: i64,
    ) -> Result<Vec<String>, String> {
        read_all(
            &self.db,
            "discover.radio.rested",
            sql::RADIO_RESTED.text(),
            (user_id.to_owned(), early_ms, since_ms, times),
            |row| row.get::<_, String>(0),
        )
        .await
        .map_err(|error| format!("radio skips read: {error}"))
    }

    /// `user_id`'s own Daily Mix `mix_id` as a station's seeds: its name,
    /// its library tracks in order and its library tracks' artists, in
    /// order of first appearance. `None` when it is not theirs.
    pub async fn mix_seeds(
        &self,
        user_id: &str,
        mix_id: &str,
    ) -> Result<Option<(PlaylistSeeds, Vec<String>)>, String> {
        let names = read_all(
            &self.db,
            "discover.radio.mix_name",
            sql::RADIO_MIX_NAME.text(),
            (mix_id.to_owned(), user_id.to_owned()),
            |row| row.get::<_, String>(0),
        )
        .await
        .map_err(|error| format!("mix read: {error}"))?;
        let Some(name) = names.into_iter().next() else {
            return Ok(None);
        };
        let rows = read_all(
            &self.db,
            "discover.radio.mix_tracks",
            sql::RADIO_MIX_TRACKS.text(),
            (mix_id.to_owned(),),
            sql::RadioMixTrack::read,
        )
        .await
        .map_err(|error| format!("mix tracks read: {error}"))?;
        let mut artists: Vec<String> = Vec::new();
        for artist in rows
            .iter()
            .filter_map(|row| seed_mbid(row.artist_mbid.as_deref()))
        {
            if !artists.contains(&artist) {
                artists.push(artist);
            }
        }
        let track_ids = rows.into_iter().map(|row| row.local_track_id).collect();
        Ok(Some((PlaylistSeeds { name, track_ids }, artists)))
    }

    /// `user_id`'s artists in one of their taste groups: each artist's
    /// group, by MusicBrainz id lowercased.
    pub async fn taste_groups(&self, user_id: &str) -> Result<HashMap<String, i64>, String> {
        let rows = read_all(
            &self.db,
            "discover.radio.taste_groups",
            sql::RADIO_TASTE_GROUPS.text(),
            (user_id.to_owned(),),
            sql::RadioTasteGroup::read,
        )
        .await
        .map_err(|error| format!("taste groups read: {error}"))?;
        Ok(rows
            .into_iter()
            .map(|row| (row.artist_mbid_lower, row.group_no))
            .collect())
    }

    /// The playlist's distinct artist MBIDs and its track count, when the
    /// caller may read it: their own playlists and public ones. Anything
    /// else reads as missing, admins included, so a private playlist never
    /// leaks. An entry imported from a media server stores that server's
    /// own artist id, so each entry takes the first of: its artist id when
    /// that is a MusicBrainz id, the library artist of a track with its
    /// recording id, or the one library artist its name keys to. Entries
    /// that resolve to nothing, or to a special-purpose artist, are left
    /// out of the artists but still counted.
    pub async fn playlist_artists(
        &self,
        user_id: &str,
        playlist_id: &str,
    ) -> Result<Option<(Vec<String>, i64)>, String> {
        let (playlist, user) = (playlist_id.to_owned(), user_id.to_owned());
        let visible: Option<String> = self
            .db
            .read("discover.radio.playlist", move |conn| {
                let visible = conn
                    .query_row(
                        sql::VISIBLE_PLAYLIST.text(),
                        rusqlite::params![playlist, user],
                        |row| row.get(0),
                    )
                    .optional()?;
                Ok(visible)
            })
            .await
            .map_err(|error: DbError| format!("playlist read: {error}"))?;
        if visible.is_none() {
            return Ok(None);
        }
        let entries = read_all(
            &self.db,
            "discover.radio.playlist_tracks",
            sql::PLAYLIST_ENTRIES.text(),
            (playlist_id.to_owned(),),
            sql::PlaylistEntry::read,
        )
        .await
        .map_err(|error| format!("playlist tracks read: {error}"))?;
        let count = entries.len() as i64;
        let picks: Vec<Option<String>> = entries
            .iter()
            .map(|entry| {
                seed_mbid(entry.artist_id.as_deref())
                    .or_else(|| seed_mbid(entry.recording_artist_mbid.as_deref()))
            })
            .collect();
        let unresolved = entries
            .iter()
            .zip(&picks)
            .filter(|(_, pick)| pick.is_none())
            .map(|(entry, _)| entry.artist_name.as_str());
        let by_name = self.artists_by_name(unresolved).await?;
        let mut artists: Vec<String> = Vec::new();
        for (entry, pick) in entries.iter().zip(picks) {
            let artist =
                pick.or_else(|| by_name.get(&artist_name_key(&entry.artist_name)).cloned());
            if let Some(artist) = artist
                && !artists.contains(&artist)
            {
                artists.push(artist);
            }
        }
        Ok(Some((artists, count)))
    }

    /// The MusicBrainz id of each name key that exactly one live library
    /// artist with a MusicBrainz id has.
    async fn artists_by_name<'a>(
        &self,
        names: impl Iterator<Item = &'a str>,
    ) -> Result<HashMap<String, String>, String> {
        let mut folded: Vec<String> = names
            .map(fold_text)
            .filter(|name| !name.is_empty())
            .collect();
        folded.sort();
        folded.dedup();
        let mut by_key: HashMap<String, BTreeSet<String>> = HashMap::new();
        for chunk in folded.chunks(400) {
            let rows = read_all(
                &self.db,
                "discover.radio.playlist_named_artists",
                sql::named_artists(ListLen::new(chunk.len())),
                rusqlite::params_from_iter(chunk.to_vec()),
                sql::NamedArtist::read,
            )
            .await
            .map_err(|error| format!("playlist artist names read: {error}"))?;
            for row in rows {
                if let Some(mbid) = seed_mbid(Some(&row.mbid)) {
                    by_key
                        .entry(artist_name_key(&row.name))
                        .or_default()
                        .insert(mbid);
                }
            }
        }
        Ok(by_key
            .into_iter()
            .filter_map(|(key, mbids)| {
                let mut mbids = mbids.into_iter();
                match (mbids.next(), mbids.next()) {
                    (Some(mbid), None) => Some((key, mbid)),
                    _ => None,
                }
            })
            .collect())
    }
}

/// A value usable as a suggestion seed: a MusicBrainz artist id, lowercase,
/// and not a special-purpose one.
fn seed_mbid(value: Option<&str>) -> Option<String> {
    let value = value?;
    if !is_mbid(value) {
        return None;
    }
    let mbid = value.trim().to_ascii_lowercase();
    (!placeholder(&mbid)).then_some(mbid)
}
