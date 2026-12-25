//! Per-caller library scope filtering for in-memory [`SoundIndex`] queries.
//!
//! [`AlbumAllow`] packs a caller's visible albums into a compact bitset
//! (`1.25 KB` at 10,000 albums) indexed by `SoundTrack::album_idx`, evaluated
//! BEFORE any cosine dot product so small `Keep::Mine` libraries are never
//! starved by `CUT_OFF` or top-N truncation. Someone who took out or lacks
//! single songs carries those songs beside it ([`AlbumAllow::allows_track`]).

use std::collections::{HashMap, HashSet};

use droppedneedle_auth::{LibraryMode, Principal};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::models::SoundTrack;
use super::search::SoundIndex;
use super::sql;
use crate::holdings::sql::Keep;
use crate::holdings::{self, LibraryPlace};

/// Which part of the server's library a sound query reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SoundViewScope {
    /// Only albums visible in the caller's own library.
    #[default]
    Mine,
    /// Every album the server holds.
    Server,
}

/// Compact per-caller album filter over [`SoundIndex`]'s interned album table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlbumAllow {
    /// Every album in the index is allowed.
    Everything,
    /// No album in the index is allowed.
    Empty,
    /// Bitset indexed by `SoundTrack::album_idx` (`u32`).
    Mask(Vec<u64>),
    /// `albums`, less the songs of them the caller does not see one by one.
    Songs {
        albums: Box<Self>,
        hidden: HashSet<String>,
    },
}

impl AlbumAllow {
    /// Whether interned album `album_idx` is permitted by this scope.
    #[inline]
    #[must_use]
    pub fn allows(&self, album_idx: u32) -> bool {
        match self {
            Self::Everything => true,
            Self::Empty => false,
            Self::Mask(words) => {
                let word = (album_idx as usize) >> 6;
                let bit = album_idx & 63;
                words.get(word).is_some_and(|w| (w >> bit) & 1 != 0)
            }
            Self::Songs { albums, .. } => albums.allows(album_idx),
        }
    }

    /// Whether `track` itself is permitted: its album, and not a song of it
    /// the caller does not see.
    #[inline]
    #[must_use]
    pub fn allows_track(&self, track: &SoundTrack) -> bool {
        self.allows(track.album_idx)
            && !matches!(self, Self::Songs { hidden, .. } if hidden.contains(&track.track_id))
    }

    /// Whether no album is permitted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::Songs { albums, .. } => albums.is_empty(),
            Self::Everything | Self::Mask(_) => false,
        }
    }

    /// Whether every album is permitted.
    #[must_use]
    pub fn is_everything(&self) -> bool {
        matches!(self, Self::Everything)
    }

    /// Build a bitset allowing only albums whose local album id is in `ids`.
    #[must_use]
    pub fn from_album_ids(index: &SoundIndex, ids: &HashSet<String>) -> Self {
        let total = index.album_count();
        if total == 0 || ids.is_empty() {
            return Self::Empty;
        }
        let mut words = vec![0u64; total.div_ceil(64)];
        let mut allowed = 0usize;
        for id in ids {
            if let Some(idx) = index.album_index(id) {
                let word = (idx as usize) >> 6;
                let bit = idx & 63;
                let mask = 1u64 << bit;
                if words[word] & mask == 0 {
                    words[word] |= mask;
                    allowed += 1;
                }
            }
        }
        if allowed == 0 {
            Self::Empty
        } else if allowed == total {
            Self::Everything
        } else {
            Self::Mask(words)
        }
    }

    /// Build a bitset allowing every album in `index` EXCEPT those in `hidden_ids`.
    #[must_use]
    pub fn excluding_album_ids(index: &SoundIndex, hidden_ids: &HashSet<String>) -> Self {
        let total = index.album_count();
        if total == 0 {
            return Self::Empty;
        }
        if hidden_ids.is_empty() {
            return Self::Everything;
        }
        let mut words = vec![u64::MAX; total.div_ceil(64)];
        let rem = total & 63;
        if rem != 0
            && let Some(last) = words.last_mut()
        {
            *last = (1u64 << rem) - 1;
        }
        let mut removed = 0usize;
        for id in hidden_ids {
            if let Some(idx) = index.album_index(id) {
                let word = (idx as usize) >> 6;
                let bit = idx & 63;
                let mask = 1u64 << bit;
                if words[word] & mask != 0 {
                    words[word] &= !mask;
                    removed += 1;
                }
            }
        }
        if removed == 0 {
            Self::Everything
        } else if removed == total {
            Self::Empty
        } else {
            Self::Mask(words)
        }
    }

    /// Resolve a signed-in `person`'s [`AlbumAllow`] against `index` in one
    /// snapshot, obeying `holdings` read rules (`library_user_stats` head seek,
    /// then `library_user_albums` only when narrowed).
    pub fn resolve_for_principal_on(
        conn: &Connection,
        person: &Principal,
        scope: SoundViewScope,
        index: &SoundIndex,
    ) -> rusqlite::Result<Self> {
        if scope == SoundViewScope::Server {
            return Ok(Self::Everything);
        }
        let kept = holdings::keep(conn, person)?;
        if kept == Keep::Everything {
            return Ok(Self::Everything);
        }
        let albums = Self::albums_of(conn, person, index)?;
        if kept != Keep::MineSongs || albums.is_empty() {
            return Ok(albums);
        }
        let mut stmt = conn.prepare_cached(sql::HIDDEN_SONGS.text())?;
        holdings::bind_view(&mut stmt, person)?;
        let mut rows = stmt.raw_query();
        let mut hidden = HashSet::new();
        while let Some(row) = rows.next()? {
            hidden.insert(row.get::<_, String>(0)?);
        }
        Ok(Self::Songs {
            albums: Box::new(albums),
            hidden,
        })
    }

    /// The albums a narrowed `person`'s library shows.
    fn albums_of(
        conn: &Connection,
        person: &Principal,
        index: &SoundIndex,
    ) -> rusqlite::Result<Self> {
        if person.library_mode() == LibraryMode::Whole {
            let mut stmt = conn.prepare_cached(sql::WHOLE_HIDDEN_ALBUMS.text())?;
            holdings::bind_view(&mut stmt, person)?;
            let mut rows = stmt.raw_query();
            let mut hidden = HashSet::new();
            while let Some(row) = rows.next()? {
                hidden.insert(row.get::<_, String>(0)?);
            }
            Ok(Self::excluding_album_ids(index, &hidden))
        } else {
            let mut stmt = conn.prepare_cached(sql::OWN_MEMBER_ALBUMS.text())?;
            holdings::bind_view(&mut stmt, person)?;
            let mut rows = stmt.raw_query();
            let mut members = HashSet::new();
            while let Some(row) = rows.next()? {
                members.insert(row.get::<_, String>(0)?);
            }
            Ok(Self::from_album_ids(index, &members))
        }
    }

    /// Resolve an account's [`AlbumAllow`] by `user_id` (empty `user_id` reads
    /// everything, matching `LibraryView::everything()`).
    pub fn resolve_for_user_id_on(
        conn: &Connection,
        user_id: &str,
        scope: SoundViewScope,
        index: &SoundIndex,
    ) -> rusqlite::Result<Self> {
        if scope == SoundViewScope::Server || user_id.is_empty() {
            return Ok(Self::Everything);
        }
        match holdings::account(conn, user_id)? {
            Some(person) => Self::resolve_for_principal_on(conn, &person, scope, index),
            None => Ok(Self::Empty),
        }
    }
}

/// Where each album in `album_ids` (all live on the server) stands in
/// `person`'s library.
pub fn album_places_on(
    conn: &Connection,
    person: &Principal,
    album_ids: &[String],
) -> rusqlite::Result<HashMap<String, LibraryPlace>> {
    if album_ids.is_empty() {
        return Ok(HashMap::new());
    }
    if holdings::keep(conn, person)? == Keep::Everything {
        return Ok(album_ids
            .iter()
            .map(|id| (id.clone(), LibraryPlace::Yours))
            .collect());
    }
    let mut unique: Vec<&str> = album_ids.iter().map(String::as_str).collect();
    unique.sort_unstable();
    unique.dedup();
    let list = holdings::json_ids(&unique)?;
    let mut stmt = conn.prepare_cached(sql::SOUND_ALBUM_PLACES.text())?;
    if let Some(at) = stmt.parameter_index(":album_ids")? {
        stmt.raw_bind_parameter(at, &list)?;
    }
    holdings::bind_view(&mut stmt, person)?;
    let mut rows = stmt.raw_query();
    let mut out = HashMap::with_capacity(unique.len());
    while let Some(row) = rows.next()? {
        let row = sql::SoundAlbumPlaceRow::read(row)?;
        let place = match (row.seen, row.asked) {
            (true, _) => LibraryPlace::Yours,
            (false, true) => LibraryPlace::Waiting,
            (false, false) => LibraryPlace::OnServer,
        };
        out.insert(row.album_id, place);
    }
    Ok(out)
}

/// Where each track in `tracks` (id and album id, all live on the server)
/// stands in `person`'s library: where its album does, but for a song they
/// lack or wait for on an album their library shows.
pub fn track_places_on(
    conn: &Connection,
    person: &Principal,
    tracks: &[(String, String)],
) -> rusqlite::Result<HashMap<String, LibraryPlace>> {
    let album_ids: Vec<String> = tracks.iter().map(|(_, album)| album.clone()).collect();
    let albums = album_places_on(conn, person, &album_ids)?;
    let mut places: HashMap<String, LibraryPlace> = tracks
        .iter()
        .filter_map(|(track, album)| Some((track.clone(), *albums.get(album)?)))
        .collect();
    if holdings::keep(conn, person)? != Keep::MineSongs {
        return Ok(places);
    }
    let track_ids: Vec<&str> = tracks.iter().map(|(track, _)| track.as_str()).collect();
    let mut stmt = conn.prepare_cached(sql::SOUND_HIDDEN_AMONG.text())?;
    if let Some(at) = stmt.parameter_index(":track_ids")? {
        stmt.raw_bind_parameter(at, holdings::json_ids(&track_ids)?)?;
    }
    holdings::bind_view(&mut stmt, person)?;
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        let row = sql::SoundHiddenTrackRow::read(row)?;
        if let Some(place) = places.get_mut(&row.track_id)
            && *place == LibraryPlace::Yours
        {
            *place = if row.asked {
                LibraryPlace::Waiting
            } else {
                LibraryPlace::OnServer
            };
        }
    }
    Ok(places)
}

/// Whether `person` may directly play a server track which stands
/// at `place` (restricted users may play only `Yours` from library lists).
#[must_use]
pub fn is_playable_in_library(person: &Principal, place: LibraryPlace) -> bool {
    !person.restricted() || place == LibraryPlace::Yours
}
