//! The library pages' reads on [`LocalCatalog`], and the caller's
//! favorites.
//!
//! Conventions:
//!
//! - Every track read filters `local_tracks.availability = 'indexed'`.
//!   Missing or excluded files are invisible here, which is what keeps all
//!   counts streamable-only.
//! - Text filters match the pre-folded columns (`title_folded`,
//!   `album_artist_name_folded`, `folded_name`) with an escaped LIKE pattern
//!   folded by the shared [`fold_text`](droppedneedle_kernel::db::fold_text), the
//!   same fold the scan path writes.
//! - Optional filters bind NULL-means-absent so every statement keeps a
//!   static bind list; only id IN-lists build placeholders.
//! - Retired artists (`retired_into_artist_id` set) are merged away and read
//!   as absent everywhere. Live, owned albums and a track's recording id
//!   mean what [`super::sql`] says.
//! - Long lists page by keyset: each page reads the rows after the last
//!   one sent, in an order that ends in the row id, so a deep page costs
//!   what the first does. Their totals come from the maintained counts or
//!   are remembered per catalog revision.
//! - List methods page ids first, then aggregate over the page only; the
//!   read models (trigram FTS index, maintained format totals) keep
//!   text search and stats off full scans.
//! - Each list takes the caller's [`LibraryView`]. Where it narrows nothing
//!   the statements here run as they are; where it does, the rule lists
//!   answer (`rules/*/eval.rs`), whose statements take the view.
//! - Track text search runs through the trigram FTS index: every word of 3
//!   or more characters must appear in the title, artist or album (any
//!   column, any order), so "midnight radio" finds a "Radio" track by a
//!   "Midnight" artist. Queries with no such word keep the LIKE substring
//!   match.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::types::Value;
use rusqlite::{Connection, Row};

use super::rules::albums::eval::smart_album_letters_on_conn;
use super::rules::albums::list::list_smart_albums_on_conn;
use super::rules::artists::eval::{list_smart_artists_on_conn, smart_artist_letters_on_conn};
use super::rules::eval::{list_smart_tracks_on_conn, smart_track_letters_on_conn};
use super::sql;
use super::sql::ArtistWalk;
use super::store::{
    CatalogMemo, Credits, LocalCatalog, album_row, artist_row, count, first, int, rows, scalar,
    text, texts, track_row, unsigned,
};
use super::stores::{
    After, AlbumFilter, AlbumPageState, AlbumRecord, AlbumSort, ArtistBounds, ArtistGapListing,
    ArtistGapRecord, ArtistKeyedListing, ArtistListing, ArtistRecord, ArtistScope, ArtistSort,
    KeyedPage, LETTERS, ManagementHoldRecord, RatingBound, StoreError, TrackFilter, TrackRecord,
    TrackSort,
};
use super::view::sql as view_sql;
use super::view::{LibraryView, Seen, cached_counted_on_conn};

/// Escape the LIKE metacharacters in a folded filter, then wrap for
/// substring matching; a dash matches any dash.
pub(crate) fn like_pattern(raw: &str) -> String {
    let mut folded = droppedneedle_kernel::db::fold_text(raw);
    folded = folded
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{}%", any_dash(&folded))
}

/// The dashes a title is typed with: the keyboard hyphen, and the hyphen,
/// figure dash, en and em dash, horizontal bar and minus MusicBrainz and
/// tag editors write, which folding keeps apart.
pub(crate) const DASHES: [char; 7] = [
    '-', '\u{2010}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}', '\u{2212}',
];

/// An escaped LIKE pattern with each dash matching any one character, so
/// "spider-verse" finds "Spider‐Verse" and "Spider Verse".
pub(crate) fn any_dash(pattern: &str) -> String {
    pattern.replace(DASHES, "_")
}

/// One word of a track search as the trigram index looks for it: a quoted
/// phrase, which is an exact substring. A word with a dash is any of its
/// spellings with every dash one of [`DASHES`] or a space, so "t-pain"
/// finds "T‐Pain" and "T Pain" and still needs the "t".
fn fts_phrase(word: &str) -> String {
    let phrase = |word: &str| format!("\"{}\"", word.replace('"', "\"\""));
    if !word.contains(DASHES) {
        return phrase(word);
    }
    let spellings: Vec<String> = DASHES
        .iter()
        .chain(&[' '])
        .map(|dash| phrase(&word.replace(DASHES, &dash.to_string())))
        .collect();
    format!("({})", spellings.join(" OR "))
}

/// Text with every dash a space, for comparing a title with a query the
/// way the dash-forgiving patterns match them.
pub(crate) fn dashes_as_spaces(text: &str) -> String {
    text.replace(DASHES, " ")
}

/// How much of a track search is looked for, in folded characters. Longer
/// than nearly every title with its artist and album.
const SEARCHED_CHARS: usize = 256;

/// The words of a folded track search that are looked for. Each one costs a
/// read of its own, so a text a person never types could keep a search
/// running for minutes. Two things are left out:
///
/// - A word said before, or standing inside another ("lov" beside "love"):
///   whatever holds the longer one holds it too, so no answer changes.
/// - What lies past [`SEARCHED_CHARS`]. Fewer words only let more tracks
///   match, so a longer title is still found, and a search that ranks does
///   it on the whole text.
fn searched_words(folded: &str) -> Vec<&str> {
    let end = folded.char_indices().nth(SEARCHED_CHARS);
    let searched = &folded[..end.map_or(folded.len(), |(at, _)| at)];
    let mut words: Vec<&str> = Vec::new();
    for word in searched.split_whitespace() {
        if words.iter().all(|kept| !kept.contains(word)) {
            words.retain(|kept| !word.contains(kept));
            words.push(word);
        }
    }
    words
}

/// A track text search on the FTS index. Every word must appear in the
/// title, artist or album, in any order: words of 3+ characters through
/// the trigram index, which silently finds nothing for a shorter one, and
/// shorter ones ("the xx") with LIKE over those candidates. A query with no
/// word of 3+ characters ("U2", "xx", one CJK character), or with a NUL
/// byte, which would truncate the bind, is not a `TextSearch`; callers keep
/// the LIKE substring match on the whole query for it.
pub(crate) mod search_types {
    use super::{fts_phrase, like_pattern, searched_words};

    /// A text search split into its FTS phrase and any short-word LIKE patterns.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TextSearch {
        /// The FTS expression: the phrase of every long word.
        pub fts: String,
        /// Escaped LIKE patterns for the words under 3 characters.
        pub short_words: Vec<String>,
    }

    impl TextSearch {
        /// Split a query, or `None` when the LIKE path must run.
        pub fn parse(raw: &str) -> Option<Self> {
            let folded = droppedneedle_kernel::db::fold_text(raw);
            let (long, short): (Vec<_>, Vec<_>) = searched_words(&folded)
                .into_iter()
                .partition(|word| word.chars().count() >= 3);
            if long.is_empty() || folded.contains('\0') {
                return None;
            }
            let phrases: Vec<String> = long.into_iter().map(fts_phrase).collect();
            let short_words = short
                .into_iter()
                // A lone "-" or "&" between words is punctuation, not a word.
                .filter(|word| word.chars().any(char::is_alphanumeric))
                .map(like_pattern)
                .collect();
            Some(Self {
                fts: phrases.join(" AND "),
                short_words,
            })
        }

        /// The binds of the text match: the FTS expression, then each short
        /// word's pattern once per column.
        pub fn binds(&self) -> Vec<String> {
            let mut binds = vec![self.fts.clone()];
            for word in &self.short_words {
                binds.extend(std::iter::repeat_n(word.clone(), 3));
            }
            binds
        }
    }
}

pub(crate) use search_types::TextSearch;

/// The album list's filter values, in [`sql::ALBUM_FILTER`]'s order.
pub(crate) fn album_filter_values(filter: &AlbumFilter) -> Vec<Value> {
    let pattern = filter.q.as_deref().map(like_pattern);
    let pattern = text(pattern.as_deref());
    let artist = text(filter.artist_id.as_deref());
    let decade = int(filter.decade);
    let formats = if filter.formats.is_empty() {
        Value::Null
    } else {
        Value::Text(format!(",{},", filter.formats.join(",")))
    };
    let mut values = vec![
        pattern.clone(),
        pattern.clone(),
        pattern,
        artist.clone(),
        artist.clone(),
        artist,
        decade.clone(),
        decade.clone(),
        decade,
        formats.clone(),
        formats,
        Value::Integer(i64::from(!filter.without_formats)),
    ];
    let place = filter
        .min_tracks
        .map_or(0, |min| i64::from(min.saturating_sub(1)));
    values.extend([
        int(filter.min_tracks.map(i64::from)),
        Value::Integer(place),
        Value::Integer(i64::from(!filter.tracks_below)),
    ]);
    values.extend(rating_values(filter.rating.as_ref()));
    let missing = text(filter.missing_album_ids.as_deref());
    values.extend([missing.clone(), missing]);
    let genre = filter
        .genre
        .as_deref()
        .map(|name| droppedneedle_kernel::db::fold_text(name.trim()))
        .filter(|name| !name.is_empty());
    let genre = text(genre.as_deref());
    values.extend([genre.clone(), genre]);
    let year_from = int(filter.year_from);
    let year_to = int(filter.year_to);
    values.extend([year_from.clone(), year_from, year_to.clone(), year_to]);
    values.extend(lossless_values(filter.lossless));
    values
}

/// The three binds for a NULL-guarded lossless predicate against
/// [`super::services::LOSSLESS_FORMATS`].
fn lossless_values(lossless: Option<bool>) -> [Value; 3] {
    match lossless {
        None => [Value::Null, Value::Null, Value::Integer(1)],
        Some(want) => [
            Value::Integer(1),
            Value::Text(format!(",{},", super::services::LOSSLESS_FORMATS.join(","))),
            Value::Integer(i64::from(want)),
        ],
    }
}

/// A list's rating binds, as its NULL-guarded rating test reads them: the
/// user or NULL, then `rated_within!`'s user and span.
pub(crate) fn rating_values(rating: Option<&RatingBound>) -> [Value; 4] {
    let user = text(rating.map(|bound| bound.user_id.as_str()));
    let (low, high) = rating.map_or((1, 5), |bound| (bound.low, bound.high));
    [
        user.clone(),
        user,
        Value::Integer(i64::from(low)),
        Value::Integer(i64::from(high)),
    ]
}

/// The binds of `sql::artist_tests` for `scope`: the bound less one once
/// per count the scope tests and the direction, then the rating's user and
/// span. Nothing for what does not filter.
fn artist_bound_values(bounds: &ArtistBounds, scope: ArtistScope) -> Vec<Value> {
    let mut values = Vec::new();
    if let Some(min) = bounds.min_tracks {
        let counts = match scope {
            ArtistScope::AlbumArtists | ArtistScope::Contributors => 1,
            ArtistScope::All | ArtistScope::WithMusic => 2,
        };
        let place = Value::Integer(i64::from(min.saturating_sub(1)));
        values.extend(std::iter::repeat_n(place, counts));
        values.push(Value::Integer(i64::from(!bounds.below)));
    }
    if let Some(bound) = &bounds.rating {
        values.extend([
            Value::Text(bound.user_id.clone()),
            Value::Integer(i64::from(bound.low)),
            Value::Integer(i64::from(bound.high)),
        ]);
    }
    values
}

/// The track list's text and scope values: the search's binds, or the
/// LIKE pattern four times, then the album, artist and genre binds of
/// [`sql::TRACK_SCOPE`].
pub(crate) fn track_filter_values(
    search: Option<&TextSearch>,
    pattern: Option<&str>,
    filter: &TrackFilter,
    genre: Option<&str>,
) -> Vec<Value> {
    let mut values = match search {
        Some(search) => search.binds().into_iter().map(Value::Text).collect(),
        None => vec![text(pattern); 4],
    };
    let album = text(filter.album_id.as_deref());
    let artist = text(filter.artist_id.as_deref());
    let genre = text(genre);
    let formats = if filter.formats.is_empty() {
        Value::Null
    } else {
        Value::Text(format!(",{},", filter.formats.join(",")))
    };
    values.extend([
        album.clone(),
        album,
        artist.clone(),
        artist,
        genre.clone(),
        genre,
        formats.clone(),
        formats,
        Value::Integer(i64::from(!filter.without_formats)),
    ]);
    values.extend(rating_values(filter.rating.as_ref()));
    values.extend(lossless_values(filter.lossless));
    values
}

/// The artist list's name filter, bound twice.
pub(crate) fn name_filter(q: Option<&str>) -> Vec<Value> {
    let pattern = text(q.map(like_pattern).as_deref());
    vec![pattern.clone(), pattern]
}

/// The last `width` columns of a page row: its sort key.
pub(crate) fn key_of(row: &Row<'_>, width: usize) -> rusqlite::Result<Vec<Value>> {
    let from = row.as_ref().column_count() - width;
    (from..from + width).map(|index| row.get(index)).collect()
}

/// A page read one row long, split: the rows to send, and the last sent
/// row's key when more follow.
pub(crate) fn split_page<T>(
    mut rows: Vec<(T, Vec<Value>)>,
    limit: u64,
) -> (Vec<T>, Option<Vec<Value>>) {
    let more = rows.len() as u64 > limit;
    rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let next = if more {
        rows.last().map(|(_, key)| key.clone())
    } else {
        None
    };
    (rows.into_iter().map(|(item, _)| item).collect(), next)
}

/// Where a page's rows start once its position is read.
pub(crate) enum Start {
    /// The first row of the list.
    Top,
    /// The row after this key.
    After(Vec<Value>),
    /// The position is at or past the list's end: the page is empty.
    PastEnd,
}

/// The rows each letter files, [`LETTERS`] counts in the list's ascending
/// order, from a letters statement's rows; a letter with no rows counts 0.
fn letter_counts(rows: Vec<sql::LetterCount>) -> Vec<u64> {
    let mut counts = vec![0; LETTERS];
    for row in rows {
        if let Some(slot) = usize::try_from(row.letter)
            .ok()
            .and_then(|index| counts.get_mut(index))
        {
            *slot += unsigned(row.counted);
        }
    }
    counts
}

/// The first remembered total, zero when none.
pub(crate) fn first_total(totals: &[u64]) -> u64 {
    totals.first().copied().unwrap_or(0)
}

/// The user a list page binds first: the one whose favourites it lists, or
/// none for a list over everything.
fn favorites_value(favorites_of: Option<&str>, sort_needs_it: bool) -> Option<Value> {
    (favorites_of.is_some() || sort_needs_it).then(|| text(favorites_of))
}

/// Where a page starting at `after` begins inside an already-open WAL
/// snapshot: after its cursor's key, at the top, or for an offset the key of
/// the row before it.
fn page_start_on_conn(
    conn: &Connection,
    after: &After,
    width: usize,
    walk: &[Value],
    key_at: impl FnOnce() -> String,
) -> rusqlite::Result<Start> {
    if let Some(key) = &after.key {
        return Ok(Start::After(key.clone()));
    }
    if after.offset == 0 {
        return Ok(Start::Top);
    }
    let text = key_at();
    let mut values = walk.to_vec();
    values.extend([count(1), count(after.offset - 1)]);
    let keys = rows(conn, &text, &values, |row| key_of(row, width))?;
    Ok(keys.into_iter().next().map_or(Start::PastEnd, Start::After))
}

/// The album projection for `ids` inside an already-open WAL snapshot,
/// preserving `ids` order.
pub(crate) fn albums_by_id_on_conn(
    conn: &Connection,
    ids: &[String],
) -> rusqlite::Result<Vec<AlbumRecord>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let values = texts(ids);
    let mut by_id: HashMap<String, AlbumRecord> = rows(
        conn,
        &sql::album_rows(ListLen::new(values.len())),
        &values,
        album_row,
    )?
    .into_iter()
    .map(|album| (album.id.clone(), album))
    .collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

/// Artists in scope, album artists and contributors matching `q` inside an
/// already-open WAL snapshot, remembered per catalog revision unless personal.
#[allow(clippy::too_many_arguments)]
fn artist_totals_on_conn(
    conn: &Connection,
    memo: &CatalogMemo,
    revision: Option<i64>,
    scope: ArtistScope,
    q: Option<&str>,
    favorites_of: Option<&str>,
    bounds: &ArtistBounds,
) -> rusqlite::Result<(u64, u64, u64)> {
    let mut names: Vec<Value> = favorites_of
        .map(|user| text(Some(user)))
        .into_iter()
        .collect();
    names.extend(name_filter(q));
    let favorites = favorites_of.is_some();
    // A rating does not move the catalog revision either.
    let uncached = favorites || bounds.rating.is_some();
    let (min_tracks, rated) = (bounds.min_tracks.is_some(), bounds.rating.is_some());
    let totals = cached_counted_on_conn(
        conn,
        memo,
        revision,
        format!("artists {scope:?} {q:?} {bounds:?}"),
        uncached,
        |conn| {
            let count_of = |scope: ArtistScope| {
                let text = if favorites {
                    sql::favorite_artist_scope_count(scope, min_tracks, rated)
                } else {
                    sql::artist_scope_count(scope, min_tracks, rated)
                };
                let mut values = names.clone();
                values.extend(artist_bound_values(bounds, scope));
                scalar(conn, &text, &values).map(unsigned)
            };
            // Each tab counts its artists by the number its cards
            // show, so with a bound each is counted on its own.
            if !bounds.is_empty() {
                return Ok(vec![
                    count_of(scope)?,
                    count_of(ArtistScope::AlbumArtists)?,
                    count_of(ArtistScope::Contributors)?,
                ]);
            }
            let totals = if favorites {
                sql::FAVORITE_ARTIST_TOTALS
            } else {
                sql::ARTIST_TOTALS
            };
            let mut statement = conn.prepare_cached(totals.text())?;
            let (all, led, contributors): (i64, i64, i64) = statement
                .query_row(rusqlite::params_from_iter(&names), |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?;
            let total = if matches!(scope, ArtistScope::All) {
                unsigned(all)
            } else {
                count_of(scope)?
            };
            Ok(vec![total, unsigned(led), unsigned(contributors)])
        },
    )?;
    match totals.as_slice() {
        [total, led, contributors] => Ok((*total, *led, *contributors)),
        _ => Ok((0, 0, 0)),
    }
}

/// Where the rows of one page stand for the caller.
#[derive(Debug, Default)]
pub(crate) struct PlacedPage {
    /// The ids they favorited.
    pub(crate) favorites: HashSet<String>,
    /// Each album's place in their library.
    pub(crate) places: HashMap<String, crate::local::models::LibraryPlace>,
    /// The tracks on albums of theirs they do not have, each with its own
    /// place.
    pub(crate) hidden_tracks: HashMap<String, crate::local::models::LibraryPlace>,
    /// How many streamable songs of an album of theirs they do not have;
    /// absent for none.
    pub(crate) hidden_songs: HashMap<String, u64>,
}

impl LocalCatalog {
    /// How many of the album list each letter files in `sort` order, the
    /// name sorts' index; per catalog revision unless one person's
    /// favourites or stars narrow it, in one WAL snapshot.
    pub async fn album_letters(
        &self,
        view: &LibraryView,
        filter: &AlbumFilter,
        sort: AlbumSort,
    ) -> Result<Vec<u64>, StoreError> {
        let view = view.clone();
        let filter = filter.clone();
        let memo = self.catalog_memo();
        self.read("library.albums.letters", move |conn| {
            let seen = Seen::read_totals_in(conn, &view, &memo)?;
            if !seen.is_everything() || filter.rules.is_some() {
                return smart_album_letters_on_conn(
                    conn,
                    &seen,
                    &memo,
                    view.user_id(),
                    &filter,
                    sort,
                );
            }
            let favorites = filter.favorites_of.is_some();
            let mut values: Vec<Value> = favorites_value(filter.favorites_of.as_deref(), false)
                .into_iter()
                .collect();
            values.extend(album_filter_values(&filter));
            values.push(Value::Integer(-1));
            // The rule list's `total_key` shares this key; see there.
            cached_counted_on_conn(
                conn,
                &memo,
                seen.revision(),
                format!("album letters {sort:?} {filter:?}"),
                favorites || filter.rating.is_some() || filter.missing_album_ids.is_some(),
                |conn| {
                    rows(
                        conn,
                        &sql::album_letters(sort, favorites),
                        &values,
                        sql::LetterCount::read,
                    )
                    .map(letter_counts)
                },
            )
        })
        .await
    }

    /// One page of albums plus the match total, remembered per catalog
    /// revision, in one WAL snapshot.
    pub async fn list_albums(
        &self,
        view: &LibraryView,
        filter: &AlbumFilter,
        sort: AlbumSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let view = view.clone();
        let filter = filter.clone();
        let after = after.clone();
        let memo = self.catalog_memo();
        self.read("library.albums.list", move |conn| {
            let seen = Seen::read_in(conn, &view, &memo)?;
            if !seen.is_everything() || filter.rules.is_some() {
                return list_smart_albums_on_conn(
                    conn,
                    &seen,
                    &memo,
                    view.user_id(),
                    &filter,
                    sort,
                    descending,
                    limit,
                    &after,
                );
            }
            let keys = sql::album_keys(sort, descending);
            let width = keys.len();
            let favorites_of = filter.favorites_of.clone();
            let favorites = favorites_of.is_some();
            let filter_values = album_filter_values(&filter);
            let mut walk = Vec::new();
            walk.extend(favorites_value(
                favorites_of.as_deref(),
                sort == AlbumSort::Favorited,
            ));
            if sort == AlbumSort::Random {
                walk.extend(sql::shuffle_values(after.seed));
            }
            walk.extend(filter_values.iter().cloned());
            let start = page_start_on_conn(conn, &after, width, &walk, || {
                sql::album_key_at(sort, descending, favorites)
            })?;
            let (items, next) = match start {
                Start::PastEnd => (Vec::new(), None),
                Start::Top | Start::After(_) => {
                    let mut values = walk;
                    if let Start::After(key) = &start {
                        values.extend(sql::after_values(&keys, key));
                    }
                    values.push(count(limit.saturating_add(1)));
                    let after_cursor = matches!(start, Start::After(_));
                    let text = if favorites {
                        sql::favorite_album_page(sort, descending, after_cursor)
                    } else {
                        sql::album_page(sort, descending, after_cursor)
                    };
                    let keyed = rows(conn, &text, &values, |row| {
                        let key = key_of(row, width)?;
                        let id: String = row.get(width - 1)?;
                        Ok((id, key))
                    })?;
                    let (ids, next) = split_page(keyed, limit);
                    (albums_by_id_on_conn(conn, &ids)?, next)
                }
            };
            // The rule list's `total_key` shares this key; see there.
            let total = cached_counted_on_conn(
                conn,
                &memo,
                seen.revision(),
                format!("albums {filter:?}"),
                favorites_of.is_some()
                    || filter.rating.is_some()
                    || filter.missing_album_ids.is_some(),
                |conn| {
                    let total: i64 = match &favorites_of {
                        Some(user) => {
                            let mut values = vec![Value::Text(user.clone())];
                            values.extend(filter_values.iter().cloned());
                            scalar(conn, sql::FAVORITE_ALBUM_COUNT.text(), &values)?
                        }
                        None => scalar(conn, sql::ALBUM_COUNT.text(), &filter_values)?,
                    };
                    Ok(vec![unsigned(total)])
                },
            )?;
            Ok(KeyedPage {
                items,
                total: first_total(&total),
                next,
            })
        })
        .await
    }

    /// One album by id. None is absence, never failure.
    pub async fn get_album(&self, id: &str) -> Result<Option<AlbumRecord>, StoreError> {
        let values = vec![Value::Text(id.to_owned())];
        self.read("library.albums.get", move |conn| {
            first(conn, sql::ALBUM_BY_ID.text(), &values, album_row)
        })
        .await
    }

    /// The album's revisions, pending review and forget eligibility. None is
    /// absence, never failure.
    pub async fn album_page_state(
        &self,
        album_id: &str,
    ) -> Result<Option<AlbumPageState>, StoreError> {
        let values = vec![Value::Text(album_id.to_owned())];
        self.read("library.albums.page_state", move |conn| {
            first(conn, sql::ALBUM_PAGE_STATE.text(), &values, |row| {
                let row = sql::AlbumPageStateRow::read(row)?;
                Ok(AlbumPageState {
                    row_revision: row.row_revision,
                    listing_revision: row.listing_revision,
                    pending_review_id: row.pending_review_id,
                    grouping_locked: row.grouping_locked,
                    can_forget: row.can_forget,
                })
            })
        })
        .await
    }

    /// Why library management leaves the album's files alone. None when
    /// it does not. A person's own choice wins over the app's step back.
    pub async fn management_hold(
        &self,
        album_id: &str,
    ) -> Result<Option<ManagementHoldRecord>, StoreError> {
        let values = vec![Value::Text(album_id.to_owned())];
        self.read("library.albums.management_hold", move |conn| {
            first(conn, sql::MANAGEMENT_HOLD.text(), &values, |row| {
                Ok(ManagementHoldRecord {
                    kind: row.get("kind")?,
                    held_at: row.get("held_at")?,
                    exclusion_revision: row.get("exclusion_revision")?,
                    handing_back: row.get("handing_back")?,
                })
            })
        })
        .await
    }

    /// The live album one release-group mbid names: a copy with files,
    /// then one a person chose, then the oldest. None is absence, never
    /// failure.
    pub async fn get_album_by_release_group(
        &self,
        release_group_mbid: &str,
    ) -> Result<Option<AlbumRecord>, StoreError> {
        let values = vec![Value::Text(release_group_mbid.to_owned())];
        self.read("library.albums.match", move |conn| {
            first(conn, sql::ALBUM_BY_GROUP.text(), &values, album_row)
        })
        .await
    }

    /// One page of an album's streamable tracks, disc/track order, plus total.
    pub async fn album_tracks(
        &self,
        album_id: &str,
        limit: u64,
        offset: u64,
    ) -> Result<(Vec<TrackRecord>, u64), StoreError> {
        let album = Value::Text(album_id.to_owned());
        let page = vec![album.clone(), count(limit), count(offset)];
        let tracks = self
            .read("library.albums.tracks", move |conn| {
                rows(conn, sql::ALBUM_TRACKS.text(), &page, track_row)
            })
            .await?;
        let total: i64 = self
            .read("library.albums.tracks.count", move |conn| {
                scalar(conn, sql::ALBUM_TRACK_COUNT.text(), &[album])
            })
            .await?;
        Ok((tracks, unsigned(total)))
    }

    /// Other live albums sharing the album's release group, oldest first.
    /// Empty when the album is unidentified or has no siblings.
    pub async fn album_copies(&self, album_id: &str) -> Result<Vec<AlbumRecord>, StoreError> {
        let album = Value::Text(album_id.to_owned());
        let values = vec![album.clone(), album];
        self.read("library.albums.copies", move |conn| {
            rows(conn, sql::ALBUM_COPIES.text(), &values, album_row)
        })
        .await
    }

    /// One page of the artists in scope `view` keeps at an offset, for the
    /// player apps, plus the match total, the album-artist total, and the
    /// contributor total (totals honor `q`, ignore paging; a narrowed view
    /// counts the match total alone and answers 0 for the other two). The
    /// apps' pages name no listener, so the order by one's plays is
    /// refused.
    #[allow(clippy::too_many_arguments)]
    pub async fn list_artists(
        &self,
        view: &LibraryView,
        scope: ArtistScope,
        q: Option<&str>,
        sort: ArtistSort,
        descending: bool,
        limit: u64,
        offset: u64,
    ) -> Result<ArtistListing, StoreError> {
        if sort == ArtistSort::MyPlays {
            return Err(StoreError::Internal(
                "the artist page at an offset has no listener to order by plays".to_owned(),
            ));
        }
        let mut page_values = name_filter(q);
        page_values.extend([count(limit), count(offset)]);
        let q = q.map(str::to_owned);
        let memo = self.catalog_memo();
        let view = view.clone();
        // Page the ids, hydrate, and read totals in one WAL snapshot.
        self.read("library.artists.list", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            let rule = seen.mine_rule();
            let ids: Vec<String> = seen.rows(
                conn,
                &sql::artist_offset_page(scope, sort, descending, rule),
                &page_values,
                |row| row.get(0),
            )?;
            let artists = hydrate_artists_on_conn(conn, &seen, &ids, false)?;
            if !seen.is_everything() {
                let total: i64 = seen.scalar(
                    conn,
                    &view_sql::view_artist_offset_count(scope, rule),
                    &name_filter(q.as_deref()),
                )?;
                return Ok((artists, unsigned(total), 0, 0));
            }
            let (total, led, contributors) = artist_totals_on_conn(
                conn,
                &memo,
                None,
                scope,
                q.as_deref(),
                None,
                &ArtistBounds::default(),
            )?;
            Ok((artists, total, led, contributors))
        })
        .await
    }

    /// One page of artists in scope from a cursor, plus the album-artist
    /// and contributor totals, in one WAL snapshot.
    #[allow(clippy::too_many_arguments)]
    pub async fn artist_list(
        &self,
        view: &LibraryView,
        scope: ArtistScope,
        q: Option<&str>,
        favorites_of: Option<&str>,
        sort: ArtistSort,
        descending: bool,
        limit: u64,
        after: &After,
        bounds: &ArtistBounds,
    ) -> Result<ArtistKeyedListing, StoreError> {
        let view = view.clone();
        let q = q.map(str::to_owned);
        let favorites_of = favorites_of.map(str::to_owned);
        let after = after.clone();
        let bounds = bounds.clone();
        let memo = self.catalog_memo();
        self.read("library.artists.list", move |conn| {
            let seen = Seen::read_in(conn, &view, &memo)?;
            let user_id = view.user_id();
            if !seen.is_everything() || bounds.rules.is_some() {
                // Most first, the plain list's cursor holds the negated count.
                // A narrowed one speaks the same cursor, so a scroll goes on
                // when a person's first removal narrows their library.
                let negated = descending
                    && bounds.rules.is_none()
                    && favorites_of.is_none()
                    && matches!(sort, ArtistSort::AlbumCount | ArtistSort::AppearanceCount);
                let turned = |key: &Option<Vec<Value>>| {
                    let mut key = key.clone();
                    if negated
                        && let Some(Value::Integer(count)) =
                            key.as_mut().and_then(|key| key.first_mut())
                    {
                        *count = -*count;
                    }
                    key
                };
                let after = After {
                    key: turned(&after.key),
                    ..after
                };
                let (mut page, led, contributors) = list_smart_artists_on_conn(
                    conn,
                    &seen,
                    &memo,
                    user_id,
                    scope,
                    q.as_deref(),
                    favorites_of.as_deref(),
                    sort,
                    descending,
                    limit,
                    &after,
                    &bounds,
                )?;
                page.next = turned(&page.next);
                return Ok((page, led, contributors));
            }
            let keys = if favorites_of.is_some() {
                sql::favorite_artist_keys(sort, descending)
            } else {
                sql::artist_keys(scope, sort, descending)
            };
            let width = keys.len();
            let mut names: Vec<Value> =
                favorites_value(favorites_of.as_deref(), sort == ArtistSort::Favorited)
                    .into_iter()
                    .collect();
            // The order by plays reads the caller's, bound after the favourites.
            if sort == ArtistSort::MyPlays {
                names.push(Value::Text(user_id.to_owned()));
            }
            names.extend(name_filter(q.as_deref()));
            // The page names the bounds only when they filter, after its walk.
            let bound_values = artist_bound_values(&bounds, scope);
            let walk = ArtistWalk {
                favorites: favorites_of.is_some(),
                min_tracks: bounds.min_tracks.is_some(),
                rated: bounds.rating.is_some(),
            };
            let mut walk_values = names.clone();
            walk_values.extend(bound_values.iter().cloned());
            let start = page_start_on_conn(conn, &after, width, &walk_values, || {
                sql::artist_key_at(scope, sort, descending, walk)
            })?;
            let (ids, next) = match start {
                Start::PastEnd => (Vec::new(), None),
                Start::Top | Start::After(_) => {
                    let mut values = names;
                    if let Start::After(key) = &start {
                        values.extend(sql::after_values(&keys, key));
                    }
                    values.extend(bound_values);
                    values.push(count(limit.saturating_add(1)));
                    let shape = sql::ArtistPageShape {
                        after_cursor: matches!(start, Start::After(_)),
                        min_tracks: walk.min_tracks,
                        rated: walk.rated,
                    };
                    let text = if walk.favorites {
                        sql::favorite_artist_page_shapes(scope, sort, descending, shape)
                    } else {
                        sql::artist_page_shapes(scope, sort, descending, shape)
                    };
                    let keyed = rows(conn, &text, &values, |row| {
                        let key = key_of(row, width)?;
                        let id: String = row.get(width - 1)?;
                        Ok((id, key))
                    })?;
                    split_page(keyed, limit)
                }
            };
            let items = hydrate_artists_on_conn(conn, &Seen::everything(), &ids, false)?;
            let (total, led, contributors) = artist_totals_on_conn(
                conn,
                &memo,
                seen.revision(),
                scope,
                q.as_deref(),
                favorites_of.as_deref(),
                &bounds,
            )?;
            Ok((KeyedPage { items, total, next }, led, contributors))
        })
        .await
    }

    /// How many artists of a scope each letter files by name, the artist
    /// list's index; per catalog revision unless one person's favourites
    /// or stars narrow it, in one WAL snapshot.
    pub async fn artist_letters(
        &self,
        view: &LibraryView,
        scope: ArtistScope,
        q: Option<&str>,
        favorites_of: Option<&str>,
        bounds: &ArtistBounds,
    ) -> Result<Vec<u64>, StoreError> {
        let view = view.clone();
        let q = q.map(str::to_owned);
        let favorites_of = favorites_of.map(str::to_owned);
        let bounds = bounds.clone();
        let memo = self.catalog_memo();
        self.read("library.artists.letters", move |conn| {
            let seen = Seen::read_in(conn, &view, &memo)?;
            if !seen.is_everything() || bounds.rules.is_some() {
                return smart_artist_letters_on_conn(
                    conn,
                    &seen,
                    &memo,
                    view.user_id(),
                    scope,
                    q.as_deref(),
                    favorites_of.as_deref(),
                    &bounds,
                );
            }
            let mut values: Vec<Value> = favorites_value(favorites_of.as_deref(), false)
                .into_iter()
                .collect();
            values.extend(name_filter(q.as_deref()));
            values.extend(artist_bound_values(&bounds, scope));
            values.push(Value::Integer(-1));
            let walk = ArtistWalk {
                favorites: favorites_of.is_some(),
                min_tracks: bounds.min_tracks.is_some(),
                rated: bounds.rating.is_some(),
            };
            let text = sql::artist_letters(scope, walk);
            cached_counted_on_conn(
                conn,
                &memo,
                seen.revision(),
                format!("artist letters {scope:?} {q:?} {bounds:?}"),
                walk.favorites || walk.rated,
                |conn| rows(conn, &text, &values, sql::LetterCount::read).map(letter_counts),
            )
        })
        .await
    }

    /// Artist rows with their counts over the view for `ids`, in `ids`
    /// order; unknown ids drop out. Runs artist lookup and both count passes
    /// in one pooled read snapshot.
    pub(crate) async fn hydrate_artists(
        &self,
        seen: &Seen,
        ids: &[String],
    ) -> Result<Vec<ArtistRecord>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let wanted = ids.to_vec();
        let held = seen.clone();
        self.read("library.artists.list", move |conn| {
            hydrate_artists_on_conn(conn, &held, &wanted, false)
        })
        .await
    }

    /// One live artist row by id, without its per-view counts. None is absence,
    /// never failure.
    pub(crate) async fn artist_identity(
        &self,
        id: &str,
    ) -> Result<Option<ArtistRecord>, StoreError> {
        let values = vec![Value::Text(id.to_owned())];
        self.read("library.artists.get", move |conn| {
            first(conn, sql::ARTIST_BY_ID.text(), &values, artist_row)
        })
        .await
    }

    /// One artist by id, counted over the view, in one WAL snapshot. None is
    /// absence, never failure: an artist with no album in the view still
    /// answers, at zero.
    pub async fn get_artist(
        &self,
        view: &LibraryView,
        id: &str,
    ) -> Result<Option<ArtistRecord>, StoreError> {
        let view = view.clone();
        let values = vec![Value::Text(id.to_owned())];
        self.read("library.artists.get", move |conn| {
            let Some(found) = first(conn, sql::ARTIST_BY_ID.text(), &values, artist_row)? else {
                return Ok(None);
            };
            let seen = Seen::rule_in(conn, &view)?;
            let mut artists = vec![found];
            fill_artist_counts_on_conn(conn, &seen, &mut artists, false)?;
            Ok(artists.pop())
        })
        .await
    }

    /// The track list's filter binds and its short words on the FTS index
    /// (none on the substring match), or none when no track text matches,
    /// whatever the other filters say (they only narrow).
    pub(crate) async fn track_filter(
        &self,
        filter: &TrackFilter,
    ) -> Result<Option<(Option<ListLen>, Vec<Value>)>, StoreError> {
        // Words of 3+ characters search the FTS index; anything else
        // keeps the LIKE substring match.
        let search = filter.q.as_deref().and_then(TextSearch::parse);
        if let Some(search) = &search {
            let fts = vec![Value::Text(search.fts.clone())];
            let hit: bool = self
                .read("library.tracks.search", move |conn| {
                    scalar(conn, sql::TRACK_MISS.text(), &fts)
                })
                .await?;
            if !hit {
                return Ok(None);
            }
        }
        let pattern = match search {
            Some(_) => None,
            None => filter.q.as_deref().map(like_pattern),
        };
        let genre = filter
            .genre
            .as_deref()
            .map(|name| droppedneedle_kernel::db::fold_text(name.trim()));
        let filter_values = track_filter_values(
            search.as_ref(),
            pattern.as_deref(),
            filter,
            genre.as_deref(),
        );
        let short = search
            .as_ref()
            .map(|search| ListLen::new(search.short_words.len()));
        Ok(Some((short, filter_values)))
    }

    /// How many of the track list each letter files in `sort` order, the
    /// name sorts' index; per catalog revision unless one person's
    /// favourites or stars narrow it, in one WAL snapshot.
    pub async fn track_letters(
        &self,
        view: &LibraryView,
        filter: &TrackFilter,
        sort: TrackSort,
    ) -> Result<Vec<u64>, StoreError> {
        let Some((short, filter_values)) = self.track_filter(filter).await? else {
            return Ok(vec![0; LETTERS]);
        };
        let view = view.clone();
        let filter = filter.clone();
        let memo = self.catalog_memo();
        self.read("library.tracks.letters", move |conn| {
            let seen = Seen::read_totals_in(conn, &view, &memo)?;
            if !seen.is_everything() || filter.rules.is_some() {
                return smart_track_letters_on_conn(
                    conn,
                    &seen,
                    &memo,
                    view.user_id(),
                    &filter,
                    short,
                    filter_values,
                    sort,
                );
            }
            let favorites = filter.favorites_of.is_some();
            let mut values: Vec<Value> = favorites_value(filter.favorites_of.as_deref(), false)
                .into_iter()
                .collect();
            values.extend(filter_values);
            values.push(Value::Integer(-1));
            let text = match short {
                Some(short) => sql::track_letters_words(short, sort, favorites),
                None => sql::track_letters_like(sort, favorites),
            };
            // The rule list's `total_key` shares this key; see there.
            cached_counted_on_conn(
                conn,
                &memo,
                seen.revision(),
                format!("track letters {sort:?} {filter:?}"),
                favorites || filter.rating.is_some(),
                |conn| rows(conn, &text, &values, sql::LetterCount::read).map(letter_counts),
            )
        })
        .await
    }

    /// One page of streamable tracks plus the match total: the maintained
    /// count when unfiltered, else remembered per catalog revision, in one
    /// WAL snapshot.
    pub async fn list_tracks(
        &self,
        view: &LibraryView,
        filter: &TrackFilter,
        sort: TrackSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<TrackRecord>, StoreError> {
        let after = after.clone();
        self.read_track_page(
            view,
            filter,
            move |conn, seen, memo, user_id, short, filter_values, filter| {
                if !seen.is_everything() || filter.rules.is_some() {
                    return list_smart_tracks_on_conn(
                        conn,
                        seen,
                        memo,
                        user_id,
                        filter,
                        short,
                        filter_values,
                        sort.into(),
                        descending,
                        limit,
                        &after,
                    );
                }
                let keys = sql::track_keys(sort, descending);
                let width = keys.len();
                let favorites_of = filter.favorites_of.clone();
                let favorites = favorites_of.is_some();
                let mut walk = Vec::new();
                walk.extend(favorites_value(
                    favorites_of.as_deref(),
                    sort == TrackSort::Favorited,
                ));
                if sort == TrackSort::Random {
                    walk.extend(sql::shuffle_values(after.seed));
                }
                walk.extend(filter_values.iter().cloned());
                let start = page_start_on_conn(conn, &after, width, &walk, || match short {
                    Some(short) => sql::track_key_at_words(short, sort, descending, favorites),
                    None => sql::track_key_at_like(sort, descending, favorites),
                })?;
                let (items, next) = match start {
                    Start::PastEnd => (Vec::new(), None),
                    Start::Top | Start::After(_) => {
                        let mut values = walk;
                        if let Start::After(key) = &start {
                            values.extend(sql::after_values(&keys, key));
                        }
                        values.push(count(limit.saturating_add(1)));
                        let after_cursor = matches!(start, Start::After(_));
                        let text = match (short, favorites) {
                            (Some(short), false) => {
                                sql::track_page_words(short, sort, descending, after_cursor)
                            }
                            (Some(short), true) => sql::favorite_track_page_words(
                                short,
                                sort,
                                descending,
                                after_cursor,
                            ),
                            (None, false) => sql::track_page_like(sort, descending, after_cursor),
                            (None, true) => {
                                sql::favorite_track_page_like(sort, descending, after_cursor)
                            }
                        };
                        let keyed = rows(conn, &text, &values, |row| {
                            Ok((track_row(row)?, key_of(row, width)?))
                        })?;
                        split_page(keyed, limit)
                    }
                };
                let unfiltered = filter.q.is_none()
                    && filter.album_id.is_none()
                    && filter.artist_id.is_none()
                    && filter.genre.is_none()
                    && filter.formats.is_empty()
                    && filter.lossless.is_none()
                    && filter.rating.is_none()
                    && favorites_of.is_none();
                // Unfiltered, the maintained exact count of indexed tracks
                // (`catalog_track_format_stats`) answers.
                let total = if unfiltered {
                    unsigned(scalar::<i64>(conn, sql::TRACK_TOTAL.text(), &[])?)
                } else {
                    let uncached = favorites || filter.rating.is_some();
                    let mut count_values: Vec<Value> =
                        favorites_of.map(Value::Text).into_iter().collect();
                    count_values.extend(filter_values);
                    // The rule list's `total_key` shares this key; see there.
                    let totals = cached_counted_on_conn(
                        conn,
                        memo,
                        seen.revision(),
                        format!("tracks {filter:?}"),
                        uncached,
                        |conn| {
                            let text = match (short, favorites) {
                                (Some(short), false) => sql::track_count_words(short),
                                (Some(short), true) => sql::favorite_track_count_words(short),
                                (None, false) => sql::TRACK_COUNT_LIKE.text().to_owned(),
                                (None, true) => sql::FAVORITE_TRACK_COUNT_LIKE.text().to_owned(),
                            };
                            let total: i64 = scalar(conn, &text, &count_values)?;
                            Ok(vec![unsigned(total)])
                        },
                    )?;
                    first_total(&totals)
                };
                Ok(KeyedPage { items, total, next })
            },
        )
        .await
    }

    /// One streamable track by id. None covers unknown ids and tracks
    /// whose file is missing or excluded.
    pub async fn get_track(&self, id: &str) -> Result<Option<TrackRecord>, StoreError> {
        let values = vec![Value::Text(id.to_owned())];
        self.read("library.tracks.get", move |conn| {
            first(conn, sql::TRACK_BY_ID.text(), &values, track_row)
        })
        .await
    }

    /// Whether one streamable track's file carries lyrics, as the lyrics
    /// sweep last found. False for unknown ids.
    pub async fn track_has_lyrics(&self, id: &str) -> Result<bool, StoreError> {
        let values = vec![Value::Text(id.to_owned())];
        self.read("library.tracks.lyrics", move |conn| {
            scalar(conn, sql::TRACK_HAS_LYRICS.text(), &values)
        })
        .await
    }

    /// Playable tracks and the folders holding at least one, across every
    /// library folder. A track is playable while its file is indexed.
    /// Counting the folders groups every indexed track and player apps poll
    /// it, so the counts are kept until the catalog changes.
    pub async fn playable_counts(&self) -> Result<(i64, i64), StoreError> {
        let counted = self
            .totals(
                "library.playable_counts".to_owned(),
                "library.playable_counts",
                |conn| {
                    let mut statement = conn.prepare_cached(sql::PLAYABLE_COUNTS.text())?;
                    statement.query_row([], |row| {
                        Ok(vec![unsigned(row.get(0)?), unsigned(row.get(1)?)])
                    })
                },
            )
            .await?;
        match counted.as_slice() {
            [tracks, folders] => Ok((
                i64::try_from(*tracks).unwrap_or(i64::MAX),
                i64::try_from(*folders).unwrap_or(i64::MAX),
            )),
            _ => Ok((0, 0)),
        }
    }

    /// Live tracks by id, read once through [`sql::TRACKS_IN`].
    pub(crate) async fn tracks_for_ids(
        &self,
        ids: &[String],
    ) -> Result<HashMap<String, TrackRecord>, StoreError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let owned = ids.to_vec();
        self.read("library.tracks.by_ids", move |conn| {
            tracks_for_ids_on_conn(conn, &owned)
        })
        .await
    }

    /// Which of the ids the user favorited, for one kind
    /// (`catalog_user_favorites.item_kind`: `album`, `artist` or `track`).
    pub async fn filter_favorites(
        &self,
        user_id: &str,
        kind: &str,
        ids: &[String],
    ) -> Result<HashSet<String>, StoreError> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let mut values = vec![
            Value::Text(user_id.to_owned()),
            Value::Text(kind.to_owned()),
        ];
        values.extend(texts(ids));
        let found = self
            .read("library.favorites.filter", move |conn| {
                rows(
                    conn,
                    &sql::favorites_in(ListLen::new(values.len() - 2)),
                    &values,
                    |row| row.get::<_, String>(0),
                )
            })
            .await?;
        Ok(found.into_iter().collect())
    }

    /// Favorites for `favorite_ids`, library places for `album_ids` and what
    /// of them the caller does not see song by song, in one pooled WAL
    /// snapshot. When `mine_list` is true and `view` is the caller's
    /// own library, every album is already `LibraryPlace::Yours` so no place
    /// query runs.
    pub(crate) async fn filter_favorites_and_places(
        &self,
        view: &LibraryView,
        kind: &str,
        favorite_ids: &[String],
        album_ids: &[String],
        mine_list: bool,
    ) -> Result<PlacedPage, StoreError> {
        use crate::local::models::{LibraryPlace, LibraryViewKind};

        let mut unique_albums = album_ids.to_vec();
        unique_albums.sort_unstable();
        unique_albums.dedup();
        let all_yours = mine_list && view.kind() == LibraryViewKind::Mine;
        if favorite_ids.is_empty() && (unique_albums.is_empty() || all_yours) {
            let places = unique_albums
                .into_iter()
                .map(|id| (id, LibraryPlace::Yours))
                .collect();
            return Ok(PlacedPage {
                places,
                ..PlacedPage::default()
            });
        }
        let mut values = if favorite_ids.is_empty() {
            Vec::new()
        } else {
            let mut v = vec![
                Value::Text(view.user_id().to_owned()),
                Value::Text(kind.to_owned()),
            ];
            v.extend(texts(favorite_ids));
            v
        };
        let view = view.clone();
        let of_tracks = kind == "track";
        let ids = favorite_ids.to_vec();
        self.read("library.favorites.filter", move |conn| {
            let favorites: HashSet<String> = if values.is_empty() {
                HashSet::new()
            } else {
                let found = rows(
                    conn,
                    &sql::favorites_in(ListLen::new(values.len() - 2)),
                    &values,
                    |row| row.get::<_, String>(0),
                )?;
                values.clear();
                found.into_iter().collect()
            };
            // Every song a list of theirs shows is one they see.
            let hidden_tracks = if of_tracks && !all_yours {
                super::view::apps::hidden_tracks_on_conn(conn, &view, &ids)?
            } else {
                HashMap::new()
            };
            let hidden_songs = if of_tracks {
                HashMap::new()
            } else {
                super::view::apps::hidden_songs_on_conn(conn, &view, &unique_albums)?
                    .into_iter()
                    .map(|(album, songs)| (album, unsigned(songs.tracks)))
                    .collect()
            };
            let places = if all_yours {
                unique_albums
                    .into_iter()
                    .map(|id| (id, LibraryPlace::Yours))
                    .collect()
            } else {
                super::view::album_places_on_conn(conn, &view, &unique_albums)?
            };
            Ok(PlacedPage {
                favorites,
                places,
                hidden_tracks,
                hidden_songs,
            })
        })
        .await
    }

    /// Total plays recorded by `user_id` in listening history, answered via
    /// the covering `(user_id, played_at)` index.
    pub async fn user_play_count(&self, user_id: &str) -> Result<u64, StoreError> {
        let values = vec![Value::Text(user_id.to_owned())];
        let total: i64 = self
            .read("library.stats.user_play_count", move |conn| {
                scalar(conn, sql::USER_PLAY_COUNT.text(), &values)
            })
            .await?;
        Ok(unsigned(total))
    }

    /// Cached discography status and up to `limit` unowned release-group
    /// candidates for `artist_mbid`, read in one snapshot. Strictly local
    /// SQLite: never triggers MusicBrainz fetches or records a want.
    pub async fn artist_gap_albums(
        &self,
        artist_mbid: &str,
        limit: u64,
    ) -> Result<ArtistGapListing, StoreError> {
        let mbid = artist_mbid.to_owned();
        let values = vec![Value::Text(mbid.clone()), count(limit)];
        let (listed, found) = self
            .read("library.artists.gap", move |conn| {
                let listed: bool = conn
                    .prepare_cached(sql::ARTIST_GAP_LISTED.text())?
                    .query_row([&mbid], |row| row.get(0))?;
                if !listed {
                    return Ok((false, Vec::new()));
                }
                let found = rows(
                    conn,
                    sql::ARTIST_GAP_ALBUMS.text(),
                    &values,
                    sql::ArtistGapRow::read,
                )?;
                Ok((true, found))
            })
            .await?;
        Ok(ArtistGapListing {
            listed,
            rows: found
                .into_iter()
                .map(|row| ArtistGapRecord {
                    release_group_mbid: row.release_group_mbid,
                    title: row.title,
                    artist_name: row.artist_name,
                    primary_type: row.primary_type,
                    secondary_types: row.secondary_types,
                    credited_artist_mbids: row.credited_artist_mbids,
                    first_release_date: row.first_release_date,
                    listeners: row.listeners,
                    requested: row.requested,
                })
                .collect(),
        })
    }

    /// The first indexed track title and library-relative path for each of
    /// `ids` albums (by disc, track number, then title). Albums with no
    /// indexed tracks are omitted.
    pub async fn album_sample_tracks(
        &self,
        ids: &[String],
    ) -> Result<HashMap<String, (Option<String>, Option<String>)>, StoreError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let values = texts(ids);
        let found = self
            .read("library.albums.sample_tracks", move |conn| {
                rows(
                    conn,
                    &sql::album_sample_tracks(ListLen::new(values.len())),
                    &values,
                    sql::AlbumSampleTrackRow::read,
                )
            })
            .await?;
        Ok(found
            .into_iter()
            .filter_map(|row| {
                let title = row
                    .sample_track_title
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty());
                let path = row
                    .sample_relative_path
                    .map(|p| p.trim().to_owned())
                    .filter(|p| !p.is_empty());
                (title.is_some() || path.is_some()).then_some((row.album_id, (title, path)))
            })
            .collect())
    }

    /// The newest stored MusicBrainz release document JSON per lowercased
    /// release MBID, read strictly from local SQLite snapshots.
    pub async fn stored_release_documents(
        &self,
        release_mbids: &[String],
    ) -> Result<HashMap<String, String>, StoreError> {
        if release_mbids.is_empty() {
            return Ok(HashMap::new());
        }
        let lowered: Vec<String> = release_mbids
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty())
            .collect();
        if lowered.is_empty() {
            return Ok(HashMap::new());
        }
        let values = texts(&lowered);
        let found = self
            .read("library.albums.release_documents", move |conn| {
                rows(
                    conn,
                    &sql::stored_release_documents(ListLen::new(values.len())),
                    &values,
                    sql::StoredReleaseDocumentRow::read,
                )
            })
            .await?;
        let mut by_release = HashMap::new();
        for row in found {
            by_release
                .entry(row.entity_id)
                .or_insert(row.canonical_payload_json);
        }
        Ok(by_release)
    }
}

/// Hydrate `ids` into artist records with their per-view counts on an open
/// read connection, preserving `ids` order and dropping unknown ids.
/// `skip_album_counts` omits the led-album pass when the page query already
/// proved none of `ids` leads any owned album in the catalog.
pub(crate) fn hydrate_artists_on_conn(
    conn: &rusqlite::Connection,
    seen: &Seen,
    ids: &[String],
    skip_album_counts: bool,
) -> rusqlite::Result<Vec<ArtistRecord>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let values = texts(ids);
    let mut artists = rows(
        conn,
        &sql::artist_rows(ListLen::new(values.len())),
        &values,
        artist_row,
    )?;
    fill_artist_counts_on_conn(conn, seen, &mut artists, skip_album_counts)?;
    let mut by_id: HashMap<String, ArtistRecord> = artists
        .into_iter()
        .map(|artist| (artist.id.clone(), artist))
        .collect();
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

/// Fill album and credit counts over `seen` for every artist in `artists`,
/// sharing one connection snapshot across both batched passes.
fn fill_artist_counts_on_conn(
    conn: &rusqlite::Connection,
    seen: &Seen,
    artists: &mut [ArtistRecord],
    skip_album_counts: bool,
) -> rusqlite::Result<()> {
    if artists.is_empty() {
        return Ok(());
    }
    let len = ListLen::new(artists.len());
    let ids: Vec<Value> = artists
        .iter()
        .map(|artist| Value::Text(artist.id.clone()))
        .collect();
    let rule = seen.walk_rule(artists.len() > 1);
    let album_counts: HashMap<String, (u64, u64)> = if skip_album_counts {
        HashMap::new()
    } else {
        let mut album_values = Vec::with_capacity(ids.len() * 2);
        album_values.extend(ids.iter().cloned());
        album_values.extend(ids.iter().cloned());
        seen.rows(
            conn,
            &sql::artist_album_counts(len, rule),
            &album_values,
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (unsigned(row.get(1)?), unsigned(row.get(2)?)),
                ))
            },
        )?
        .into_iter()
        .collect()
    };
    let credit_counts: HashMap<String, Credits> = seen
        .rows(conn, &sql::artist_credit_counts(len, rule), &ids, |row| {
            Ok((
                row.get::<_, String>(0)?,
                (
                    unsigned(row.get(1)?),
                    unsigned(row.get(2)?),
                    unsigned(row.get(3)?),
                ),
            ))
        })?
        .into_iter()
        .collect();
    for artist in artists {
        (artist.album_count, artist.led_track_count) =
            album_counts.get(&artist.id).copied().unwrap_or_default();
        let credits: Credits = credit_counts.get(&artist.id).copied().unwrap_or_default();
        (
            artist.track_count,
            artist.appearance_album_count,
            artist.appearance_track_count,
        ) = credits;
    }
    Ok(())
}

/// Live tracks by id inside an already-open WAL snapshot.
pub(crate) fn tracks_for_ids_on_conn(
    conn: &Connection,
    ids: &[String],
) -> rusqlite::Result<HashMap<String, TrackRecord>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let values = texts(ids);
    let list = sql::tracks_in(ListLen::new(values.len()));
    let tracks = rows(conn, &list, &values, track_row)?;
    Ok(tracks.into_iter().map(|t| (t.id.clone(), t)).collect())
}
