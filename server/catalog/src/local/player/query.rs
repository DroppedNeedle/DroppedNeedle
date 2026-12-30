//! Player filter assembly, paging classification, row mappers, and
//! play-history statement helpers.

use std::collections::HashMap;
use std::sync::Arc;

use droppedneedle_kernel::db::fold_text;
use droppedneedle_kernel::db::statement::Statement;
use droppedneedle_library::holdings::sql::Keep;
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use rusqlite::Row;
use rusqlite::types::Value;

use crate::local::sql;
use crate::local::sqlite::{TextSearch, like_pattern};
use crate::local::store::album_row;
use crate::local::stores::{AlbumRecord, StoreError};

use super::models::{
    AlbumKey, AlbumOrder, AlbumQuery, AlbumSequence, AlbumShape, HistoryKey, ItemKind, KeyedBy,
    OrderKey, PlayedFilter, PlayerAlbum, PlayerTrack, TextMatch, TrackKey, TrackOrder, TrackQuery,
    TrackSequence, TrackShape,
};

impl TrackKey {
    /// The key of a query with or without an album and an exact title.
    pub(super) fn of(album: bool, title: bool) -> Self {
        match (album, title) {
            (false, false) => Self::Open,
            (true, false) => Self::Album,
            (false, true) => Self::Title,
            (true, true) => Self::AlbumAndTitle,
        }
    }

    /// Whether it names one album.
    pub(crate) fn album(self) -> bool {
        matches!(self, Self::Album | Self::AlbumAndTitle)
    }

    /// Whether it names an exact title.
    pub(crate) fn title(self) -> bool {
        matches!(self, Self::Title | Self::AlbumAndTitle)
    }

    /// The narrowing, or `None` for the whole library.
    pub(super) fn keyed(self) -> Option<KeyedBy> {
        match self {
            Self::Open => None,
            Self::Album => Some(KeyedBy::Album),
            Self::Title => Some(KeyedBy::Title),
            Self::AlbumAndTitle => Some(KeyedBy::AlbumAndTitle),
        }
    }
}

impl From<AlbumKey> for TrackKey {
    fn from(key: AlbumKey) -> Self {
        match key {
            AlbumKey::Album => Self::Album,
            AlbumKey::AlbumAndTitle => Self::AlbumAndTitle,
        }
    }
}

impl From<KeyedBy> for TrackKey {
    fn from(key: KeyedBy) -> Self {
        match key {
            KeyedBy::Album => Self::Album,
            KeyedBy::Title => Self::Title,
            KeyedBy::AlbumAndTitle => Self::AlbumAndTitle,
        }
    }
}

/// The statements of one track query's shape and key, each from its
/// family: the whole library's, one album's or one exact title's.
#[derive(Clone, Copy)]
pub(super) struct TrackStatements {
    pub(super) shape: TrackShape,
    pub(super) key: TrackKey,
}

impl TrackStatements {
    fn keep_albums(keep: Keep) -> Option<sql::KeepAlbums> {
        match keep {
            Keep::Everything => Some(sql::KeepAlbums::Everything),
            Keep::Mine => Some(sql::KeepAlbums::Mine),
            Keep::MineSongs => None,
        }
    }

    pub(super) fn page(&self, sequence: TrackSequence, keep: Keep) -> String {
        match (self.key, Self::keep_albums(keep)) {
            (TrackKey::Open, Some(albums)) => sql::player_track_page(self.shape, sequence, albums),
            (TrackKey::Open, None) => {
                sql::player_track_page_songs(self.shape, sequence, sql::KeepSongs::MineSongs)
            }
            (TrackKey::Title, Some(albums)) => {
                sql::player_title_track_page(self.shape, sequence, albums)
            }
            (TrackKey::Title, None) => {
                sql::player_title_track_page_songs(self.shape, sequence, sql::KeepSongs::MineSongs)
            }
            (TrackKey::Album, _) => {
                sql::player_album_track_page(self.shape, AlbumKey::Album, sequence)
            }
            (TrackKey::AlbumAndTitle, _) => {
                sql::player_album_track_page(self.shape, AlbumKey::AlbumAndTitle, sequence)
            }
        }
    }

    pub(super) fn count(&self, keep: Keep) -> String {
        match self.key.keyed() {
            None => sql::player_track_count(self.shape, keep),
            Some(key) => sql::player_keyed_track_count(self.shape, key, keep),
        }
    }

    pub(super) fn played(&self, order: HistoryKey, descending: bool, keep: Keep) -> String {
        match (self.key.keyed(), Self::keep_albums(keep)) {
            (None, _) => sql::player_tracks_played(self.shape, order, descending, keep),
            (Some(key), Some(albums)) => {
                sql::player_keyed_tracks_played(self.shape, key, order, descending, albums)
            }
            (Some(key), None) => sql::player_keyed_tracks_played_songs(
                self.shape,
                key,
                order,
                descending,
                sql::KeepSongs::MineSongs,
            ),
        }
    }

    pub(super) fn played_count(&self, keep: Keep) -> String {
        sql::player_tracks_played_count(self.shape, self.key, keep)
    }

    pub(super) fn unplayed(&self, descending: bool, listed: bool, keep: Keep) -> String {
        match (self.key.keyed(), Self::keep_albums(keep)) {
            (None, _) => sql::player_tracks_unplayed(self.shape, descending, listed, keep),
            (Some(key), Some(albums)) => {
                sql::player_keyed_tracks_unplayed(self.shape, key, descending, listed, albums)
            }
            (Some(key), None) => sql::player_keyed_tracks_unplayed_songs(
                self.shape,
                key,
                descending,
                listed,
                sql::KeepSongs::MineSongs,
            ),
        }
    }

    pub(super) fn unplayed_count(&self, keep: Keep) -> String {
        match self.key.keyed() {
            None => sql::player_tracks_unplayed_count(self.shape, keep),
            Some(key) => sql::player_keyed_tracks_unplayed_count(self.shape, key, keep),
        }
    }
}

impl ItemKind {
    /// The kind a protocol names; `None` for anything else.
    pub(super) fn named(kind: &str) -> Option<Self> {
        match kind {
            "artist" => Some(Self::Artist),
            "album" => Some(Self::Album),
            "track" => Some(Self::Track),
            _ => None,
        }
    }
}

/// How a page is read: one catalog order, or a play-history order.
pub(super) enum Paging<S> {
    Catalog(S, Option<u32>),
    History(HistoryKey, bool),
}

impl TrackOrder {
    pub(super) fn paging(self) -> Paging<TrackSequence> {
        let catalog = |sequence| Paging::Catalog(sequence, None);
        match self {
            Self::Album => catalog(TrackSequence::Album),
            Self::Disc => catalog(TrackSequence::Disc),
            Self::Title | Self::By(OrderKey::Title, false) => catalog(TrackSequence::Title),
            Self::Newest => catalog(TrackSequence::Newest),
            Self::Random => catalog(TrackSequence::Random),
            Self::Shuffle(seed) => Paging::Catalog(TrackSequence::Shuffle, Some(seed)),
            Self::Natural => catalog(TrackSequence::Natural),
            Self::Favorited => catalog(TrackSequence::Newest),
            Self::By(OrderKey::Added, false) => catalog(TrackSequence::AddedUp),
            Self::By(OrderKey::Added, true) => catalog(TrackSequence::AddedDown),
            Self::By(OrderKey::Title, true) => catalog(TrackSequence::TitleDown),
            Self::By(OrderKey::Year, false) => catalog(TrackSequence::YearUp),
            Self::By(OrderKey::Year, true) => catalog(TrackSequence::YearDown),
            Self::By(OrderKey::LastPlayed, descending) => {
                Paging::History(HistoryKey::LastPlayed, descending)
            }
            Self::By(OrderKey::PlayCount, descending) => {
                Paging::History(HistoryKey::PlayCount, descending)
            }
        }
    }
}

impl AlbumOrder {
    pub(super) fn paging(self) -> Paging<AlbumSequence> {
        let catalog = |sequence| Paging::Catalog(sequence, None);
        match self {
            Self::Newest => catalog(AlbumSequence::Newest),
            Self::Title | Self::By(OrderKey::Title, false) => catalog(AlbumSequence::Title),
            Self::Artist => catalog(AlbumSequence::Artist),
            Self::YearAsc => catalog(AlbumSequence::Year),
            Self::YearDesc => catalog(AlbumSequence::YearDescending),
            Self::Shuffle(seed) => Paging::Catalog(AlbumSequence::Shuffle, Some(seed)),
            Self::Natural => catalog(AlbumSequence::Natural),
            Self::Favorited => catalog(AlbumSequence::Newest),
            Self::By(OrderKey::Added, false) => catalog(AlbumSequence::AddedUp),
            Self::By(OrderKey::Added, true) => catalog(AlbumSequence::AddedDown),
            Self::By(OrderKey::Title, true) => catalog(AlbumSequence::TitleDown),
            Self::By(OrderKey::Year, false) => catalog(AlbumSequence::YearUp),
            Self::By(OrderKey::Year, true) => catalog(AlbumSequence::YearDown),
            Self::By(OrderKey::LastPlayed, descending) => {
                Paging::History(HistoryKey::LastPlayed, descending)
            }
            Self::By(OrderKey::PlayCount, descending) => {
                Paging::History(HistoryKey::PlayCount, descending)
            }
        }
    }
}

/// Tag ids per local id, kept only while every value agrees.
#[derive(Default)]
pub(super) struct Agreement(HashMap<String, Option<String>>);

impl Agreement {
    /// Count one tag value for `id`. A value that is not one well-formed
    /// MBID is skipped.
    pub(super) fn note(&mut self, id: &str, value: Option<&str>) {
        let Some(value) = value.map(str::trim).filter(|value| is_valid_mbid(value)) else {
            return;
        };
        let value = value.to_ascii_lowercase();
        match self.0.get_mut(id) {
            Some(seen) => {
                if seen.as_deref() != Some(value.as_str()) {
                    *seen = None;
                }
            }
            None => {
                self.0.insert(id.to_owned(), Some(value));
            }
        }
    }

    /// The agreed id for `id`, if any.
    pub(super) fn agreed(&self, id: &str) -> Option<String> {
        self.0.get(id).cloned().flatten()
    }
}

/// A text value.
pub(super) fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}

/// A text value, NULL when absent.
pub(super) fn maybe_text(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::Text)
}

/// A JSON list of ids, NULL when empty.
fn id_list(ids: &[String]) -> Result<Value, StoreError> {
    if ids.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::to_string(ids)
        .map(Value::Text)
        .map_err(|error| StoreError::Internal(format!("id list: {error}")))
}

/// Text values for some ids.
pub(super) fn id_values(ids: &[String]) -> Vec<Value> {
    ids.iter().map(|id| text(id)).collect()
}

/// A track query's statements and its filters' binds in text order.
pub(super) struct TrackFilters {
    pub(super) statements: TrackStatements,
    pub(super) values: Vec<Value>,
}

/// A statement's shape and its filters' binds in text order.
pub(super) struct Filters<S> {
    pub(super) shape: S,
    pub(super) values: Vec<Value>,
}

/// The shape and binds of a track query. `played` is the listener's played
/// tracks as a JSON list, read once per request, for the played filter.
pub(super) fn track_filters(
    query: &TrackQuery,
    played: Option<&str>,
) -> Result<TrackFilters, StoreError> {
    let mut values = Vec::new();
    let text_match = match query.q.as_deref() {
        None => TextMatch::Off,
        // Words of 3+ characters search the FTS index, shorter words LIKE
        // over its candidates; a query with no long word keeps the LIKE
        // substring match.
        Some(q) => match TextSearch::parse(q) {
            Some(search) if search.short_words.len() > 2 => {
                values.push(Value::Text(search.fts));
                values.push(id_list(&search.short_words)?);
                TextMatch::ManyShort
            }
            Some(search) => {
                let matched = match search.short_words.len() {
                    0 => TextMatch::Words,
                    1 => TextMatch::OneShort,
                    _ => TextMatch::TwoShort,
                };
                values.extend(search.binds().into_iter().map(Value::Text));
                matched
            }
            None => {
                let pattern = like_pattern(q);
                values.extend(std::iter::repeat_n(text(&pattern), 3));
                TextMatch::Like
            }
        },
    };
    if let Some(title) = &query.title {
        values.push(Value::Text(fold_text(title.trim())));
    }
    if let Some(album) = &query.album_id {
        values.push(text(album));
    }
    if !query.album_artist_ids.is_empty() {
        let artists = id_list(&query.album_artist_ids)?;
        values.extend([artists.clone(), artists]);
    }
    // Either bound leaves out the tracks with no year, as one comparison
    // would; the other bound is then open.
    let years = query.year_from.is_some() || query.year_to.is_some();
    if years {
        values.extend([
            Value::Integer(query.year_from.unwrap_or(i64::MIN)),
            Value::Integer(query.year_to.unwrap_or(i64::MAX)),
        ]);
    }
    let scoped =
        !query.artist_ids.is_empty() || query.genre.is_some() || query.artist_name.is_some();
    if scoped {
        let artists = id_list(&query.artist_ids)?;
        values.extend([artists.clone(), artists]);
        let genre = maybe_text(query.genre.as_deref().map(|genre| fold_text(genre.trim())));
        values.extend([genre.clone(), genre]);
        let name = maybe_text(
            query
                .artist_name
                .as_deref()
                .map(|name| fold_text(name.trim())),
        );
        values.extend(std::iter::repeat_n(name, 3));
    }
    let played = played_filter(query.played, played, &mut values);
    Ok(TrackFilters {
        statements: TrackStatements {
            shape: TrackShape {
                text: text_match,
                album_artists: !query.album_artist_ids.is_empty(),
                years,
                scoped,
                played,
            },
            key: TrackKey::of(query.album_id.is_some(), query.title.is_some()),
        },
        values,
    })
}

/// The played filter, its list pushed onto `values` when it filters.
fn played_filter(
    wanted: Option<bool>,
    played: Option<&str>,
    values: &mut Vec<Value>,
) -> PlayedFilter {
    match (wanted, played) {
        (Some(wanted), Some(played)) => {
            values.push(text(played));
            if wanted {
                PlayedFilter::Played
            } else {
                PlayedFilter::Unplayed
            }
        }
        _ => PlayedFilter::Any,
    }
}

/// The shape and binds of an album query. `played` is the listener's
/// played albums as a JSON list, read once per request, for the played
/// filter.
pub(super) fn album_filters(
    query: &AlbumQuery,
    played: Option<&str>,
) -> Result<Filters<AlbumShape>, StoreError> {
    let mut values = Vec::new();
    if let Some(artist) = &query.artist_id {
        let artist = text(artist);
        values.extend([artist.clone(), artist]);
    }
    if !query.album_artist_ids.is_empty() {
        let artists = id_list(&query.album_artist_ids)?;
        values.extend([artists.clone(), artists]);
    }
    let scoped = query.q.is_some() || query.year_from.is_some() || query.year_to.is_some();
    if scoped {
        let pattern = maybe_text(query.q.as_deref().map(like_pattern));
        values.extend(std::iter::repeat_n(pattern, 3));
        let from = query.year_from.map_or(Value::Null, Value::Integer);
        let to = query.year_to.map_or(Value::Null, Value::Integer);
        values.extend([from.clone(), from, to.clone(), to]);
    }
    if !query.appears_on.is_empty() {
        let appears = id_list(&query.appears_on)?;
        values.extend([appears.clone(), appears.clone(), appears]);
    }
    let genre = query.genre.as_deref().map(|genre| fold_text(genre.trim()));
    if let Some(genre) = &genre {
        values.push(text(genre));
    }
    let played = played_filter(query.played, played, &mut values);
    Ok(Filters {
        shape: AlbumShape {
            artist: query.artist_id.is_some(),
            album_artists: !query.album_artist_ids.is_empty(),
            appears: !query.appears_on.is_empty(),
            genre: genre.is_some(),
            scoped,
            played,
        },
        values,
    })
}

/// No filter beyond streamability and the played filter: the total comes
/// from the maintained count and the listener's history.
pub(super) fn track_query_is_open(query: &TrackQuery) -> bool {
    query.q.is_none()
        && query.title.is_none()
        && query.album_id.is_none()
        && query.artist_ids.is_empty()
        && query.album_artist_ids.is_empty()
        && query.genre.is_none()
        && query.year_from.is_none()
        && query.year_to.is_none()
        && query.artist_name.is_none()
}

/// No filter beyond "has a streamable track".
pub(super) fn album_query_is_open(query: &AlbumQuery) -> bool {
    query.played.is_none()
        && query.q.is_none()
        && query.artist_id.is_none()
        && query.album_artist_ids.is_empty()
        && query.appears_on.is_empty()
        && query.genre.is_none()
        && query.year_from.is_none()
        && query.year_to.is_none()
}

/// `parts` joined into one bind list.
pub(super) fn joined(parts: &[&[Value]]) -> Vec<Value> {
    parts.concat()
}

/// A statement as one view keeps its rows.
pub(super) type KeptText = Arc<dyn Fn(Keep) -> String + Send + Sync>;

/// The statements of one play-history order and their binds.
pub(super) struct HistoryRead {
    /// The played rows in order. Binds: `values`, the filters, the page.
    pub(super) played: KeptText,
    /// The unplayed rows by id. Binds: the filters, `played_ids`, the page.
    pub(super) unplayed: KeptText,
    /// The same with the played ids handed in. Binds: the filters, the
    /// list, the page.
    pub(super) unplayed_listed: KeptText,
    /// How many played rows pass. Binds: the list, the filters.
    pub(super) played_count: KeptText,
    /// How many unplayed rows pass. Binds: the filters, the list.
    pub(super) unplayed_count: KeptText,
    /// The ids of the rows the listener has values for.
    pub(super) played_ids: Statement,
    /// The listener as the values bind it.
    pub(super) values: Vec<Value>,
    /// The listener as the played ids bind it.
    pub(super) ids: Vec<Value>,
    /// The filters' binds.
    pub(super) filters: Vec<Value>,
}

/// Split a unit-separator-joined genre list from SQL.
fn split_genres(value: Option<String>) -> Vec<String> {
    match value {
        Some(list) if !list.is_empty() => list.split('\u{1f}').map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

/// The player track projection's row.
pub(super) fn track_row(row: &Row<'_>) -> rusqlite::Result<PlayerTrack> {
    let genres = split_genres(row.get("genres")?);
    Ok(PlayerTrack {
        id: row.get("id")?,
        title: row.get("title")?,
        album_id: row.get("album_id")?,
        album_title: row.get("album_title")?,
        artist_name: row.get("artist_name")?,
        artist_id: row.get("artist_id")?,
        album_artist_id: row.get("album_artist_id")?,
        album_artist_name: row.get("album_artist_name")?,
        disc_number: row.get("disc_number")?,
        track_number: row.get("track_number")?,
        year: row.get("year")?,
        genres,
        duration_seconds: row.get("duration_seconds")?,
        format: row.get("format")?,
        bit_rate: row.get("bit_rate")?,
        sample_rate: row.get("sample_rate")?,
        bit_depth: row.get("bit_depth")?,
        channels: row.get("channels")?,
        file_size_bytes: row.get("file_size_bytes")?,
        relative_path: row.get("relative_path")?,
        date_added: row.get("date_added")?,
        sort_name: row.get("sort_name")?,
        disc_subtitle: row.get("disc_subtitle")?,
        recording_mbid: row.get("recording_mbid")?,
        artist_mbid: row.get("artist_mbid")?,
        album_artist_mbid: row.get("album_artist_mbid")?,
        release_group_mbid: row.get("release_group_mbid")?,
        release_type: row.get("release_type")?,
        replaygain_track_gain: row.get("rg_track_gain")?,
        replaygain_album_gain: row.get("rg_album_gain")?,
        replaygain_track_peak: row.get("rg_track_peak")?,
        replaygain_album_peak: row.get("rg_album_peak")?,
        cover_available: row.get("cover_available")?,
        art_version: row.get("art_version")?,
        has_lyrics: row.get("has_lyrics")?,
    })
}

/// The player album projection's row. Players are never shown a
/// contribution.
pub(super) fn player_album_row(row: &Row<'_>) -> rusqlite::Result<PlayerAlbum> {
    Ok(PlayerAlbum {
        record: AlbumRecord {
            contribution_id: None,
            contribution_state: None,
            ..album_row(row)?
        },
        genres: split_genres(row.get("genres")?),
        sort_name: row.get("album_sort_name")?,
        original_release_date: row.get("original_release_date")?,
        release_date: row.get("release_date")?,
        release_type: row.get("release_type")?,
    })
}

/// The first column as text.
pub(crate) fn first_text(row: &Row<'_>) -> rusqlite::Result<String> {
    row.get(0)
}
