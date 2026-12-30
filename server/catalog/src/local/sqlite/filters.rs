//! Text-search parsing, filter bind builders, keyset pagination helpers,
//! and connection-level batch album/artist-total lookups.

use std::collections::HashMap;

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::types::Value;
use rusqlite::{Connection, Row};

use crate::local::sql;
use crate::local::store::{
    CatalogMemo, album_row, count, int, rows, scalar, text, texts, unsigned,
};
use crate::local::stores::{
    After, AlbumFilter, AlbumRecord, ArtistBounds, ArtistScope, LETTERS, RatingBound, TrackFilter,
};
use crate::local::view::cached_counted_on_conn;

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
/// [`crate::local::services::LOSSLESS_FORMATS`].
fn lossless_values(lossless: Option<bool>) -> [Value; 3] {
    match lossless {
        None => [Value::Null, Value::Null, Value::Integer(1)],
        Some(want) => [
            Value::Integer(1),
            Value::Text(format!(
                ",{},",
                crate::local::services::LOSSLESS_FORMATS.join(",")
            )),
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
pub(super) fn artist_bound_values(bounds: &ArtistBounds, scope: ArtistScope) -> Vec<Value> {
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
pub(super) fn letter_counts(rows: Vec<sql::LetterCount>) -> Vec<u64> {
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
pub(super) fn favorites_value(favorites_of: Option<&str>, sort_needs_it: bool) -> Option<Value> {
    (favorites_of.is_some() || sort_needs_it).then(|| text(favorites_of))
}

/// Where a page starting at `after` begins inside an already-open WAL
/// snapshot: after its cursor's key, at the top, or for an offset the key of
/// the row before it.
pub(super) fn page_start_on_conn(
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
pub(super) fn artist_totals_on_conn(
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
