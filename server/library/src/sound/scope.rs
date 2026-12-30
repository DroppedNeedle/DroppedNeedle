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

/// Compact per-caller album and track filter over [`SoundIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlbumAllow {
    /// Every track and album in the index is allowed.
    Everything,
    /// No track or album in the index is allowed.
    Empty,
    /// Whole-album bitset indexed by `SoundTrack::album_idx` (`u32`).
    Mask(Vec<u64>),
    /// Per-track bitset indexed by `SoundIndex::tracks()` position (`at: usize`),
    /// derived album bitset (true iff at least one track on that album is allowed),
    /// and hidden track ids for O(1) lookup by `&SoundTrack`.
    Tracks {
        albums: Vec<u64>,
        tracks: Vec<u64>,
        hidden: HashSet<String>,
    },
}

impl AlbumAllow {
    /// Whether interned album `album_idx` has at least one track permitted by
    /// this scope. For track-level checks, use [`Self::allows_track_at`] or
    /// [`Self::allows_track`].
    #[inline]
    #[must_use]
    pub fn allows_album(&self, album_idx: u32) -> bool {
        match self {
            Self::Everything => true,
            Self::Empty => false,
            Self::Mask(words) | Self::Tracks { albums: words, .. } => {
                let word = (album_idx as usize) >> 6;
                let bit = album_idx & 63;
                words.get(word).is_some_and(|w| (w >> bit) & 1 != 0)
            }
        }
    }

    /// Whether the track at slice index `at` in `SoundIndex::tracks()` (on
    /// `album_idx`) is permitted. O(1) bitset test with zero hashing.
    #[inline]
    #[must_use]
    pub fn allows_track_at(&self, at: usize, album_idx: u32) -> bool {
        match self {
            Self::Everything => true,
            Self::Empty => false,
            Self::Mask(_) => self.allows_album(album_idx),
            Self::Tracks { tracks, .. } => {
                let word = at >> 6;
                let bit = at & 63;
                tracks.get(word).is_some_and(|w| (w >> bit) & 1 != 0)
            }
        }
    }

    /// Whether `track` itself is permitted: its album, and not a song of it
    /// the caller does not see.
    #[inline]
    #[must_use]
    pub fn allows_track(&self, track: &SoundTrack) -> bool {
        self.allows_album(track.album_idx)
            && !matches!(self, Self::Tracks { hidden, .. } if hidden.contains(track.track_id.as_ref()))
    }

    /// Whether the track named `track_id` in `index` is permitted.
    #[inline]
    #[must_use]
    pub fn allows_track_id(&self, index: &SoundIndex, track_id: &str) -> bool {
        index
            .track(track_id)
            .is_some_and(|track| self.allows_track(track))
    }

    /// Whether no album or track is permitted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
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
        if hidden.is_empty() {
            return Ok(albums);
        }
        let all_tracks = index.tracks();
        let mut track_words = vec![0u64; all_tracks.len().div_ceil(64)];
        let mut album_words = vec![0u64; index.album_count().div_ceil(64)];
        let mut allowed_tracks = 0usize;
        for (at, track) in all_tracks.iter().enumerate() {
            if albums.allows_album(track.album_idx) && !hidden.contains(track.track_id.as_ref()) {
                track_words[at >> 6] |= 1u64 << (at & 63);
                let a = track.album_idx as usize;
                if let Some(word) = album_words.get_mut(a >> 6) {
                    *word |= 1u64 << (a & 63);
                }
                allowed_tracks += 1;
            }
        }
        if allowed_tracks == 0 {
            Ok(Self::Empty)
        } else {
            Ok(Self::Tracks {
                albums: album_words,
                tracks: track_words,
                hidden,
            })
        }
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

/// View-scoped sound and mastering figures backing Home board `stat_ticket`
/// metrics (`verified_lossless`, `mean_dr`, `sound_analysed`, `audio_health_issues`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SoundLayoutStats {
    pub verified_lossless: u64,
    pub mean_dr: Option<f64>,
    pub sound_analysed: u64,
    pub audio_health_issues: u64,
}

/// Raw additive server-wide sound and mastering totals cached by DB commit
/// generation so Home board loads avoid 100k-row scans and `Whole`-mode users
/// with hidden albums subtract via exact `ALL - IN(hidden)`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RawSoundLayoutStats {
    pub verified_lossless: i64,
    pub dr_sum: f64,
    pub dr_count: i64,
    pub sound_analysed: i64,
    pub audio_health_issues: i64,
}

impl RawSoundLayoutStats {
    /// Convert additive totals into the public [`SoundLayoutStats`] response.
    #[must_use]
    pub fn to_public(self) -> SoundLayoutStats {
        let mean_dr = if self.dr_count > 0 {
            let mean = self.dr_sum / self.dr_count as f64;
            (mean.is_finite() && mean >= 0.0).then(|| (mean * 10.0).round() / 10.0)
        } else {
            None
        };
        SoundLayoutStats {
            verified_lossless: u64::try_from(self.verified_lossless.max(0)).unwrap_or(0),
            mean_dr,
            sound_analysed: u64::try_from(self.sound_analysed.max(0)).unwrap_or(0),
            audio_health_issues: u64::try_from(self.audio_health_issues.max(0)).unwrap_or(0),
        }
    }

    fn subtract(self, hidden: Self) -> Self {
        let dr_count = (self.dr_count - hidden.dr_count).max(0);
        let dr_sum = if dr_count == 0 {
            0.0
        } else {
            (self.dr_sum - hidden.dr_sum).max(0.0)
        };
        Self {
            verified_lossless: (self.verified_lossless - hidden.verified_lossless).max(0),
            dr_sum,
            dr_count,
            sound_analysed: (self.sound_analysed - hidden.sound_analysed).max(0),
            audio_health_issues: (self.audio_health_issues - hidden.audio_health_issues).max(0),
        }
    }
}

/// Compute server-wide additive sound and mastering totals in one SQLite snapshot.
/// When `sound_enabled == false`, skips `ANALYSED_TRACKS_ALL` and reports `0`.
pub fn global_stat_metrics_on(
    conn: &Connection,
    sound_enabled: bool,
) -> rusqlite::Result<RawSoundLayoutStats> {
    let sound_analysed = if sound_enabled {
        let version = super::serving_version_on(conn)?;
        conn.prepare_cached(sql::ANALYSED_TRACKS_ALL.text())?
            .query_row([version], |row| row.get(0))?
    } else {
        0
    };
    let row = conn
        .prepare_cached(sql::MASTERING_STATS_ALL.text())?
        .query_row([], sql::MasteringStatsRow::read)?;
    Ok(RawSoundLayoutStats {
        verified_lossless: row.verified_lossless,
        dr_sum: row.dr_sum,
        dr_count: row.dr_count,
        sound_analysed,
        audio_health_issues: row.audio_health_issues,
    })
}

fn stat_metrics_in_albums_on(
    conn: &Connection,
    album_ids_json: &str,
    sound_enabled: bool,
) -> rusqlite::Result<RawSoundLayoutStats> {
    let sound_analysed = if sound_enabled {
        let version = super::serving_version_on(conn)?;
        conn.prepare_cached(sql::ANALYSED_TRACKS_IN_ALBUMS.text())?
            .query_row(rusqlite::params![version, album_ids_json], |row| row.get(0))?
    } else {
        0
    };
    let row = conn
        .prepare_cached(sql::MASTERING_STATS_IN_ALBUMS.text())?
        .query_row([album_ids_json], sql::MasteringStatsRow::read)?;
    Ok(RawSoundLayoutStats {
        verified_lossless: row.verified_lossless,
        dr_sum: row.dr_sum,
        dr_count: row.dr_count,
        sound_analysed,
        audio_health_issues: row.audio_health_issues,
    })
}

fn stat_metrics_in_tracks_on(
    conn: &Connection,
    track_ids_json: &str,
    sound_enabled: bool,
) -> rusqlite::Result<RawSoundLayoutStats> {
    let sound_analysed = if sound_enabled {
        let version = super::serving_version_on(conn)?;
        conn.prepare_cached(sql::ANALYSED_TRACKS_IN_TRACKS.text())?
            .query_row(rusqlite::params![version, track_ids_json], |row| row.get(0))?
    } else {
        0
    };
    let row = conn
        .prepare_cached(sql::MASTERING_STATS_IN_TRACKS.text())?
        .query_row([track_ids_json], sql::MasteringStatsRow::read)?;
    Ok(RawSoundLayoutStats {
        verified_lossless: row.verified_lossless,
        dr_sum: row.dr_sum,
        dr_count: row.dr_count,
        sound_analysed,
        audio_health_issues: row.audio_health_issues,
    })
}

fn hidden_visible_song_metrics_on(
    conn: &Connection,
    person: &Principal,
    sound_enabled: bool,
) -> rusqlite::Result<Option<RawSoundLayoutStats>> {
    let mut stmt = conn.prepare_cached(sql::HIDDEN_SONGS_ON_VISIBLE_ALBUMS.text())?;
    holdings::bind_view(&mut stmt, person)?;
    let mut rows = stmt.raw_query();
    let mut hidden_tracks = Vec::new();
    while let Some(row) = rows.next()? {
        hidden_tracks.push(row.get::<_, String>(0)?);
    }
    if hidden_tracks.is_empty() {
        return Ok(None);
    }
    let refs: Vec<&str> = hidden_tracks.iter().map(String::as_str).collect();
    let json = holdings::json_ids(&refs)?;
    Ok(Some(stat_metrics_in_tracks_on(conn, &json, sound_enabled)?))
}

/// Compute view-scoped sound and mastering stat-ticket figures for `person`
/// in one SQLite snapshot, obeying canonical `holdings` visibility rules.
/// Accepts an optional commit-generation-cached `cached_global` server-wide
/// total and returns `(stats, newly_computed_global)` so callers can cache the
/// server-wide total and avoid 100k-track scans on Home loads.
pub fn stat_metrics_for_principal_with_global_on(
    conn: &Connection,
    person: &Principal,
    sound_enabled: bool,
    cached_global: Option<RawSoundLayoutStats>,
) -> rusqlite::Result<(SoundLayoutStats, Option<RawSoundLayoutStats>)> {
    let kept = holdings::keep(conn, person)?;
    if kept == Keep::Everything {
        let (all, fresh) = match cached_global {
            Some(cached) => (cached, None),
            None => {
                let computed = global_stat_metrics_on(conn, sound_enabled)?;
                (computed, Some(computed))
            }
        };
        return Ok((all.to_public(), fresh));
    }
    if person.library_mode() == LibraryMode::Whole {
        let mut stmt = conn.prepare_cached(sql::WHOLE_HIDDEN_ALBUMS.text())?;
        holdings::bind_view(&mut stmt, person)?;
        let mut rows = stmt.raw_query();
        let mut hidden = Vec::new();
        while let Some(row) = rows.next()? {
            hidden.push(row.get::<_, String>(0)?);
        }
        let (all, fresh) = match cached_global {
            Some(cached) => (cached, None),
            None => {
                let computed = global_stat_metrics_on(conn, sound_enabled)?;
                (computed, Some(computed))
            }
        };
        let mut totals = if hidden.is_empty() {
            all
        } else {
            let refs: Vec<&str> = hidden.iter().map(String::as_str).collect();
            let json = holdings::json_ids(&refs)?;
            all.subtract(stat_metrics_in_albums_on(conn, &json, sound_enabled)?)
        };
        if kept == Keep::MineSongs
            && let Some(hidden_songs) = hidden_visible_song_metrics_on(conn, person, sound_enabled)?
        {
            totals = totals.subtract(hidden_songs);
        }
        return Ok((totals.to_public(), fresh));
    }

    let mut stmt = conn.prepare_cached(sql::OWN_MEMBER_ALBUMS.text())?;
    holdings::bind_view(&mut stmt, person)?;
    let mut rows = stmt.raw_query();
    let mut members = Vec::new();
    while let Some(row) = rows.next()? {
        members.push(row.get::<_, String>(0)?);
    }
    if members.is_empty() {
        return Ok((SoundLayoutStats::default(), None));
    }
    let refs: Vec<&str> = members.iter().map(String::as_str).collect();
    let json = holdings::json_ids(&refs)?;
    let mut own = stat_metrics_in_albums_on(conn, &json, sound_enabled)?;
    if kept == Keep::MineSongs
        && let Some(hidden_songs) = hidden_visible_song_metrics_on(conn, person, sound_enabled)?
    {
        own = own.subtract(hidden_songs);
    }
    Ok((own.to_public(), None))
}

/// Compute view-scoped sound and mastering stat-ticket figures for `person`
/// in one SQLite snapshot, obeying canonical `holdings` visibility rules.
pub fn stat_metrics_for_principal_on(
    conn: &Connection,
    person: &Principal,
    sound_enabled: bool,
) -> rusqlite::Result<SoundLayoutStats> {
    let (stats, _) = stat_metrics_for_principal_with_global_on(conn, person, sound_enabled, None)?;
    Ok(stats)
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
