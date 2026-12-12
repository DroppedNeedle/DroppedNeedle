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
//! - Track text search runs through the trigram FTS index: every word of 3
//!   or more characters must appear in the title, artist or album (any
//!   column, any order), so "midnight radio" finds a "Radio" track by a
//!   "Midnight" artist. Queries with no such word keep the LIKE substring
//!   match.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::types::Value;
use rusqlite::{OptionalExtension as _, Row};

use super::sql;
use super::sql::ArtistWalk;
use super::store::{
    Credits, LocalCatalog, album_row, artist_row, count, first, int, rows, scalar, text, texts,
    track_row, unsigned,
};
use super::stores::{
    After, AlbumFilter, AlbumPageState, AlbumRecord, AlbumSort, ArtistBounds, ArtistGapListing,
    ArtistGapRecord, ArtistKeyedListing, ArtistListing, ArtistRecord, ArtistScope, ArtistSort,
    DecadeRecord, GenreRecord, KeyedPage, LETTERS, ManagementHoldRecord, RatingBound, StatsRecord,
    StoreError, TrackFilter, TrackRecord, TrackSort,
};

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

/// FTS5 trigram match expression for the words of 3 or more characters in
/// a track search, or `None` when there is no such word or the query holds
/// a NUL byte (which would truncate the bind). Each word becomes a quoted
/// phrase and the phrases are AND-ed, so every word must appear, in any of
/// the indexed columns. A word with a dash is any of its spellings with
/// every dash one of [`DASHES`] or a space, so "t-pain" finds "T‐Pain" and
/// "T Pain" and still needs the "t". A trigram phrase is exact substring,
/// but only for 3 or more characters: shorter phrases silently match
/// nothing, which is why [`TextSearch`] checks short words with LIKE
/// instead.
pub(crate) fn fts_match_phrase(raw: &str) -> Option<String> {
    let folded = droppedneedle_kernel::db::fold_text(raw);
    if folded.contains('\0') {
        return None;
    }
    let phrase = |word: &str| format!("\"{}\"", word.replace('"', "\"\""));
    let phrases = folded
        .split_whitespace()
        .filter(|word| word.chars().count() >= 3)
        .map(|word| {
            if !word.contains(DASHES) {
                return phrase(word);
            }
            let spellings: Vec<String> = DASHES
                .iter()
                .chain(&[' '])
                .map(|dash| phrase(&word.replace(DASHES, &dash.to_string())))
                .collect();
            format!("({})", spellings.join(" OR "))
        })
        .collect::<Vec<_>>();
    (!phrases.is_empty()).then(|| phrases.join(" AND "))
}

/// Text with every dash a space, for comparing a title with a query the
/// way the dash-forgiving patterns match them.
pub(crate) fn dashes_as_spaces(text: &str) -> String {
    text.replace(DASHES, " ")
}

/// A track text search on the FTS index. Every word must appear in the
/// title, artist or album, in any order: words of 3+ characters through
/// the trigram index, shorter ones ("the xx") with LIKE over those
/// candidates. A query with no word of 3+ characters ("U2", "xx", one CJK
/// character) is not a `TextSearch`; callers keep the LIKE substring match
/// on the whole query for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextSearch {
    /// The FTS expression from [`fts_match_phrase`].
    pub fts: String,
    /// Escaped LIKE patterns for the words under 3 characters.
    pub short_words: Vec<String>,
}

impl TextSearch {
    /// Split a query, or `None` when the LIKE path must run.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let fts = fts_match_phrase(raw)?;
        let short_words = droppedneedle_kernel::db::fold_text(raw)
            .split_whitespace()
            .filter(|word| word.chars().count() < 3)
            // A lone "-" or "&" between words is punctuation, not a word.
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .map(like_pattern)
            .collect();
        Some(Self { fts, short_words })
    }

    /// The binds of the text match: the FTS expression, then each short
    /// word's pattern once per column.
    pub(crate) fn binds(&self) -> Vec<String> {
        let mut binds = vec![self.fts.clone()];
        for word in &self.short_words {
            binds.extend(std::iter::repeat_n(word.clone(), 3));
        }
        binds
    }
}

/// The album list's filter values, in [`sql::ALBUM_FILTER`]'s order.
fn album_filter_values(filter: &AlbumFilter) -> Vec<Value> {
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
    values.extend([genre.clone(), genre.clone(), genre]);
    let year_from = int(filter.year_from);
    let year_to = int(filter.year_to);
    values.extend([year_from.clone(), year_from, year_to.clone(), year_to]);
    values.extend(lossless_values(filter.lossless));
    values
}

fn album_rule_values(filter: &AlbumFilter) -> Vec<Value> {
    filter.smart.as_ref().map_or_else(Vec::new, |smart| {
        vec![
            Value::Text(smart.rules_json.clone()),
            Value::Text(smart.user_id.clone()),
            Value::Integer(i64::from(smart.minimum_matches)),
        ]
    })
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
fn rating_values(rating: Option<&RatingBound>) -> [Value; 4] {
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
    if let Some(smart) = &bounds.smart {
        values.extend([
            Value::Text(smart.rules_json.clone()),
            Value::Text(smart.user_id.clone()),
            Value::Integer(i64::from(smart.minimum_matches)),
        ]);
    }
    values
}

/// Text search binds, then the filters in [`sql::TRACK_SCOPE`].
fn track_filter_values(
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
        genre.clone(),
        genre,
        formats.clone(),
        formats,
        Value::Integer(i64::from(!filter.without_formats)),
    ]);
    values.extend(rating_values(filter.rating.as_ref()));
    values.extend(lossless_values(filter.lossless));
    if let Some(smart) = &filter.smart {
        values.extend([
            Value::Text(smart.rules_json.clone()),
            Value::Text(smart.user_id.clone()),
            Value::Integer(filter.history_as_of),
            Value::Integer(i64::from(smart.minimum_matches)),
        ]);
    }
    values
}

/// The artist list's name filter, bound twice.
fn name_filter(q: Option<&str>) -> Vec<Value> {
    let pattern = text(q.map(like_pattern).as_deref());
    vec![pattern.clone(), pattern]
}

/// The last `width` columns of a page row: its sort key.
fn key_of(row: &Row<'_>, width: usize) -> rusqlite::Result<Vec<Value>> {
    let from = row.as_ref().column_count() - width;
    (from..from + width).map(|index| row.get(index)).collect()
}

/// A page read one row long, split: the rows to send, and the last sent
/// row's key when more follow.
fn split_page<T>(mut rows: Vec<(T, Vec<Value>)>, limit: u64) -> (Vec<T>, Option<Vec<Value>>) {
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
enum Start {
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
fn first_total(totals: &[u64]) -> u64 {
    totals.first().copied().unwrap_or(0)
}

/// The user a list page binds first: the one whose favourites it lists, or
/// none for a list over everything.
fn favorites_value(favorites_of: Option<&str>, sort_needs_it: bool) -> Option<Value> {
    (favorites_of.is_some() || sort_needs_it).then(|| text(favorites_of))
}

impl LocalCatalog {
    /// [`Self::totals`], except over one user's favourites: a heart does not
    /// move the catalog revision, so those totals are counted every time.
    async fn list_totals<F>(
        &self,
        key: String,
        favorites: bool,
        name: &'static str,
        count: F,
    ) -> Result<Vec<u64>, StoreError>
    where
        F: FnOnce(&rusqlite::Connection) -> rusqlite::Result<Vec<u64>> + Send + 'static,
    {
        if favorites {
            self.read(name, count).await
        } else {
            self.totals(key, name, count).await
        }
    }

    /// Where a page starting at `after` begins: after its cursor's key, at
    /// the top, or for a position the key of the row before it, read by
    /// `key_at` (the first page's walk as a key at a position) over `walk`,
    /// the first page's binds before its cursor and limit. Past the list's
    /// end when no row is there.
    async fn page_start(
        &self,
        name: &'static str,
        after: &After,
        width: usize,
        walk: Vec<Value>,
        key_at: impl FnOnce() -> String,
    ) -> Result<Start, StoreError> {
        if let Some(key) = &after.key {
            return Ok(Start::After(key.clone()));
        }
        if after.offset == 0 {
            return Ok(Start::Top);
        }
        let text = key_at();
        let mut values = walk;
        values.extend([count(1), count(after.offset - 1)]);
        let keys = self
            .read(name, move |conn| {
                rows(conn, &text, &values, |row| key_of(row, width))
            })
            .await?;
        Ok(keys.into_iter().next().map_or(Start::PastEnd, Start::After))
    }

    /// How many rows each letter files ([`LETTERS`] counts) for the letters
    /// statement `text` over `values`, remembered per catalog revision
    /// under `key` unless the list is one person's.
    async fn letters(
        &self,
        key: String,
        personal: bool,
        name: &'static str,
        text: String,
        values: Vec<Value>,
    ) -> Result<Vec<u64>, StoreError> {
        self.list_totals(key, personal, name, move |conn| {
            rows(conn, &text, &values, sql::LetterCount::read).map(letter_counts)
        })
        .await
    }

    /// How many of the album list each letter files in `sort` order, the
    /// name sorts' index; per catalog revision unless one person's
    /// favourites or stars narrow it.
    pub async fn album_letters(
        &self,
        filter: &AlbumFilter,
        sort: AlbumSort,
    ) -> Result<Vec<u64>, StoreError> {
        let favorites = filter.favorites_of.is_some();
        let mut values = album_rule_values(filter);
        values.extend(favorites_value(filter.favorites_of.as_deref(), false));
        values.extend(album_filter_values(filter));
        values.push(Value::Integer(-1));
        self.letters(
            format!("album letters {sort:?} {filter:?}"),
            favorites
                || filter.rating.is_some()
                || filter.missing_album_ids.is_some()
                || filter.smart.is_some(),
            "library.albums.letters",
            sql::album_rules_sql(sql::album_letters(sort, favorites), filter.smart.is_some()),
            values,
        )
        .await
    }

    /// One page of albums plus the match total, remembered per catalog
    /// revision.
    pub async fn list_albums(
        &self,
        filter: &AlbumFilter,
        sort: AlbumSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let keys = sql::album_keys(sort, descending);
        let favorites_of = filter.favorites_of.clone();
        let favorites = favorites_of.is_some();
        let filter_values = album_filter_values(filter);
        let smart = filter.smart.is_some();
        let rule_values = album_rule_values(filter);
        let mut walk = rule_values.clone();
        walk.extend(favorites_value(
            favorites_of.as_deref(),
            sort == AlbumSort::Favorited,
        ));
        if sort == AlbumSort::Random {
            walk.extend(sql::shuffle_values(after.seed));
        }
        walk.extend(filter_values.iter().cloned());
        let start = self
            .page_start(
                "library.albums.list",
                after,
                keys.len(),
                walk.clone(),
                || sql::album_rules_sql(sql::album_key_at(sort, descending, favorites), smart),
            )
            .await?;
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
                // Page the keys first: filtering and ordering touch albums
                // only, so the track aggregation below runs over the page,
                // never the catalog.
                self.album_key_page(
                    "library.albums.list",
                    sql::album_rules_sql(text, smart),
                    values,
                    keys.len(),
                    limit,
                )
                .await?
            }
        };
        let total = self
            .list_totals(
                format!("albums {filter:?}"),
                favorites_of.is_some()
                    || filter.rating.is_some()
                    || filter.missing_album_ids.is_some()
                    || smart,
                "library.albums.count",
                move |conn| {
                    let mut values = rule_values;
                    let statement = if let Some(user) = favorites_of {
                        values.push(Value::Text(user));
                        sql::FAVORITE_ALBUM_COUNT
                    } else {
                        sql::ALBUM_COUNT
                    };
                    values.extend(filter_values);
                    let text = sql::album_rules_sql(statement.text().to_owned(), smart);
                    let total: i64 = scalar(conn, &text, &values)?;
                    Ok(vec![unsigned(total)])
                },
            )
            .await?;
        Ok(KeyedPage {
            items,
            total: first_total(&total),
            next,
        })
    }

    /// One page of albums by a statement that selects their sort keys, the
    /// id last, one row past `limit`.
    async fn album_key_page(
        &self,
        name: &'static str,
        text: String,
        values: Vec<Value>,
        width: usize,
        limit: u64,
    ) -> Result<(Vec<AlbumRecord>, Option<Vec<Value>>), StoreError> {
        let keyed = self
            .read(name, move |conn| {
                rows(conn, &text, &values, |row| {
                    let key = key_of(row, width)?;
                    let id: String = row.get(width - 1)?;
                    Ok((id, key))
                })
            })
            .await?;
        let (ids, next) = split_page(keyed, limit);
        let mut albums = self.albums_by_id(&ids).await?;
        let ordered = ids.iter().filter_map(|id| albums.remove(id)).collect();
        Ok((ordered, next))
    }

    /// The album projection for `ids`, by id.
    async fn albums_by_id(
        &self,
        ids: &[String],
    ) -> Result<HashMap<String, AlbumRecord>, StoreError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let values = texts(ids);
        let albums = self
            .read("library.albums.list", move |conn| {
                rows(
                    conn,
                    &sql::album_rows(ListLen::new(values.len())),
                    &values,
                    album_row,
                )
            })
            .await?;
        Ok(albums
            .into_iter()
            .map(|album| (album.id.clone(), album))
            .collect())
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

    /// One page of artists in scope at an offset, for the player apps,
    /// plus the match total, the album-artist total, and the contributor
    /// total (totals honor `q`, ignore paging). The apps' pages name no
    /// listener, so the order by one's plays is refused.
    pub async fn list_artists(
        &self,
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
        // Page the ids first; counts aggregate over the page below.
        let ids: Vec<String> = self
            .read("library.artists.list", move |conn| {
                rows(
                    conn,
                    &sql::artist_offset_page(scope, sort, descending),
                    &page_values,
                    |row| row.get(0),
                )
            })
            .await?;
        let artists = self.hydrate_artists(&ids).await?;
        let (total, led, contributors) = self
            .artist_totals(scope, q, None, ArtistBounds::default())
            .await?;
        Ok((artists, total, led, contributors))
    }

    /// One page of artists in scope from a cursor, plus the album-artist
    /// and contributor totals. Totals honor `q` and `min_tracks` and, over
    /// everyone's artists, are remembered per catalog revision.
    /// `favorites_of` narrows the page and its totals to that user's
    /// favourites; `min_tracks` to artists holding at least that many
    /// indexed tracks, credited or on albums they lead. `user_id` is the
    /// caller, whose plays the order by plays counts.
    #[allow(clippy::too_many_arguments)]
    pub async fn artist_list(
        &self,
        scope: ArtistScope,
        q: Option<&str>,
        favorites_of: Option<&str>,
        sort: ArtistSort,
        descending: bool,
        limit: u64,
        after: &After,
        bounds: &ArtistBounds,
        user_id: &str,
    ) -> Result<ArtistKeyedListing, StoreError> {
        let keys = if favorites_of.is_some() {
            sql::favorite_artist_keys(sort, descending)
        } else {
            sql::artist_keys(scope, sort, descending)
        };
        let width = keys.len();
        let mut names: Vec<Value> = favorites_value(favorites_of, sort == ArtistSort::Favorited)
            .into_iter()
            .collect();
        // The order by plays reads the caller's, bound after the favourites.
        if sort == ArtistSort::MyPlays {
            names.push(Value::Text(user_id.to_owned()));
        }
        names.extend(name_filter(q));
        // The page names the bounds only when they filter, after its walk.
        let bound_values = artist_bound_values(bounds, scope);
        let walk = ArtistWalk {
            favorites: favorites_of.is_some(),
            min_tracks: bounds.min_tracks.is_some(),
            rated: bounds.rating.is_some(),
            smart: bounds.smart.is_some(),
        };
        let mut walk_values = names.clone();
        walk_values.extend(bound_values.iter().cloned());
        let start = self
            .page_start("library.artists.list", after, width, walk_values, || {
                sql::artist_key_at(scope, sort, descending, walk)
            })
            .await?;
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
                    smart: walk.smart,
                };
                let text = if walk.favorites {
                    sql::favorite_artist_page_shapes(scope, sort, descending, shape)
                } else {
                    sql::artist_page_shapes(scope, sort, descending, shape)
                };
                // Page the ids first; counts aggregate over the page below.
                let keyed = self
                    .read("library.artists.list", move |conn| {
                        rows(conn, &text, &values, |row| {
                            let key = key_of(row, width)?;
                            let id: String = row.get(width - 1)?;
                            Ok((id, key))
                        })
                    })
                    .await?;
                split_page(keyed, limit)
            }
        };
        let items = self.hydrate_artists(&ids).await?;
        let (total, led, contributors) = self
            .artist_totals(scope, q, favorites_of, bounds.clone())
            .await?;
        Ok((KeyedPage { items, total, next }, led, contributors))
    }

    /// How many artists of a scope each letter files by name, the artist
    /// list's index; per catalog revision unless one person's favourites
    /// or stars narrow it.
    pub async fn artist_letters(
        &self,
        scope: ArtistScope,
        q: Option<&str>,
        favorites_of: Option<&str>,
        bounds: &ArtistBounds,
    ) -> Result<Vec<u64>, StoreError> {
        let mut values: Vec<Value> = favorites_value(favorites_of, false).into_iter().collect();
        values.extend(name_filter(q));
        values.extend(artist_bound_values(bounds, scope));
        values.push(Value::Integer(-1));
        let walk = ArtistWalk {
            favorites: favorites_of.is_some(),
            min_tracks: bounds.min_tracks.is_some(),
            rated: bounds.rating.is_some(),
            smart: bounds.smart.is_some(),
        };
        self.letters(
            format!("artist letters {scope:?} {q:?} {bounds:?}"),
            walk.favorites || walk.rated || walk.smart,
            "library.artists.letters",
            sql::artist_letters(scope, walk),
            values,
        )
        .await
    }

    /// Artists in scope, album artists and contributors matching `q`, among
    /// one user's favourites when `favorites_of` names one. Totals over
    /// everyone's artists are remembered per catalog revision.
    async fn artist_totals(
        &self,
        scope: ArtistScope,
        q: Option<&str>,
        favorites_of: Option<&str>,
        bounds: ArtistBounds,
    ) -> Result<(u64, u64, u64), StoreError> {
        let mut names: Vec<Value> = favorites_of
            .map(|user| text(Some(user)))
            .into_iter()
            .collect();
        names.extend(name_filter(q));
        let favorites = favorites_of.is_some();
        // A rating does not move the catalog revision either.
        let uncached = favorites || bounds.rating.is_some() || bounds.smart.is_some();
        let (min_tracks, rated, smart) = (
            bounds.min_tracks.is_some(),
            bounds.rating.is_some(),
            bounds.smart.is_some(),
        );
        let totals = self
            .list_totals(
                format!("artists {scope:?} {q:?} {bounds:?}"),
                uncached,
                "library.artists.count",
                move |conn| {
                    let count_of = |scope: ArtistScope| {
                        let text = if favorites {
                            sql::favorite_artist_scope_count(scope, min_tracks, rated, smart)
                        } else {
                            sql::artist_scope_count(scope, min_tracks, rated, smart)
                        };
                        let mut values = names.clone();
                        values.extend(artist_bound_values(&bounds, scope));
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
            )
            .await?;
        match totals.as_slice() {
            [total, led, contributors] => Ok((*total, *led, *contributors)),
            _ => Ok((0, 0, 0)),
        }
    }

    /// Artist rows with their counts for `ids`, in `ids` order; unknown ids
    /// drop out.
    pub(crate) async fn hydrate_artists(
        &self,
        ids: &[String],
    ) -> Result<Vec<ArtistRecord>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let values = texts(ids);
        let artists = self
            .read("library.artists.list", move |conn| {
                rows(
                    conn,
                    &sql::artist_rows(ListLen::new(values.len())),
                    &values,
                    artist_row,
                )
            })
            .await?;
        let artists = self.with_counts(artists).await?;
        let mut by_id: HashMap<String, ArtistRecord> = artists
            .into_iter()
            .map(|artist| (artist.id.clone(), artist))
            .collect();
        Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
    }

    /// `artists` with their album and credit counts filled in.
    async fn with_counts(
        &self,
        mut artists: Vec<ArtistRecord>,
    ) -> Result<Vec<ArtistRecord>, StoreError> {
        let ids: Vec<String> = artists.iter().map(|artist| artist.id.clone()).collect();
        if ids.is_empty() {
            return Ok(artists);
        }
        let (album_counts, credit_counts) = self.artist_counts(&ids).await?;
        for artist in &mut artists {
            (artist.album_count, artist.led_track_count) =
                album_counts.get(&artist.id).copied().unwrap_or_default();
            let credits: Credits = credit_counts.get(&artist.id).copied().unwrap_or_default();
            (
                artist.track_count,
                artist.appearance_album_count,
                artist.appearance_track_count,
            ) = credits;
        }
        Ok(artists)
    }

    /// Batched artist aggregates for one id set: owned albums led per id
    /// and their tracks, plus [`Credits`] per id. Ids with no rows are absent from the maps
    /// and read as zero.
    async fn artist_counts(
        &self,
        ids: &[String],
    ) -> Result<(HashMap<String, (u64, u64)>, HashMap<String, Credits>), StoreError> {
        let len = ListLen::new(ids.len());
        let mut values = texts(ids);
        values.extend(texts(ids));
        let albums = self
            .read("library.artists.list", move |conn| {
                rows(conn, &sql::artist_album_counts(len), &values, |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        (unsigned(row.get(1)?), unsigned(row.get(2)?)),
                    ))
                })
            })
            .await?;
        let values = texts(ids);
        let credits = self
            .read("library.artists.list", move |conn| {
                rows(
                    conn,
                    &sql::artist_credit_counts(ListLen::new(values.len())),
                    &values,
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            (
                                unsigned(row.get(1)?),
                                unsigned(row.get(2)?),
                                unsigned(row.get(3)?),
                            ),
                        ))
                    },
                )
            })
            .await?;
        Ok((albums.into_iter().collect(), credits.into_iter().collect()))
    }

    /// One artist by id. None is absence, never failure.
    pub async fn get_artist(&self, id: &str) -> Result<Option<ArtistRecord>, StoreError> {
        let values = vec![Value::Text(id.to_owned())];
        let found = self
            .read("library.artists.get", move |conn| {
                first(conn, sql::ARTIST_BY_ID.text(), &values, artist_row)
            })
            .await?;
        let Some(found) = found else {
            return Ok(None);
        };
        Ok(self.with_counts(vec![found]).await?.pop())
    }

    /// One page of live albums led by the artist, name order, plus total.
    pub async fn led_albums(
        &self,
        artist_id: &str,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let keys = sql::title_keys();
        let artist = Value::Text(artist_id.to_owned());
        let mut values = vec![artist.clone(), artist.clone()];
        if let Some(key) = &after.key {
            values.extend(sql::after_values(&keys, key));
        }
        values.push(count(limit.saturating_add(1)));
        let text = sql::led_album_page(after.key.is_some());
        let (items, next) = self
            .album_key_page("library.artists.albums", text, values, keys.len(), limit)
            .await?;
        let total: i64 = self
            .read("library.artists.albums.count", move |conn| {
                scalar(conn, sql::LED_ALBUM_COUNT.text(), &[artist])
            })
            .await?;
        Ok(KeyedPage {
            items,
            total: unsigned(total),
            next,
        })
    }

    /// One page of albums where the artist appears without leading, name
    /// order, plus total.
    pub async fn artist_appearances(
        &self,
        artist_id: &str,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let keys = sql::title_keys();
        let artist = Value::Text(artist_id.to_owned());
        let mut values = vec![artist.clone()];
        if let Some(key) = &after.key {
            values.extend(sql::after_values(&keys, key));
        }
        values.push(count(limit.saturating_add(1)));
        let text = sql::appearance_page(after.key.is_some());
        let (items, next) = self
            .album_key_page(
                "library.artists.appearances",
                text,
                values,
                keys.len(),
                limit,
            )
            .await?;
        let total: i64 = self
            .read("library.artists.appearances.count", move |conn| {
                scalar(conn, sql::APPEARANCE_COUNT.text(), &[artist])
            })
            .await?;
        Ok(KeyedPage {
            items,
            total: unsigned(total),
            next,
        })
    }

    /// The track list's filter binds and its short words on the FTS index
    /// (none on the substring match), or none when no track text matches,
    /// whatever the other filters say (they only narrow).
    async fn track_filter(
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
    /// favourites or stars narrow it.
    pub async fn track_letters(
        &self,
        filter: &TrackFilter,
        sort: TrackSort,
    ) -> Result<Vec<u64>, StoreError> {
        let Some((short, filter_values)) = self.track_filter(filter).await? else {
            return Ok(vec![0; LETTERS]);
        };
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
        let rules = filter.smart.is_some();
        self.letters(
            format!("track letters {sort:?} {filter:?}"),
            favorites || filter.rating.is_some() || rules,
            "library.tracks.letters",
            sql::track_rules_sql(text, rules),
            values,
        )
        .await
    }

    /// One page of streamable tracks plus the match total: the maintained
    /// count when unfiltered, else remembered per catalog revision.
    pub async fn list_tracks(
        &self,
        filter: &TrackFilter,
        sort: TrackSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<TrackRecord>, StoreError> {
        let Some((short, filter_values)) = self.track_filter(filter).await? else {
            return Ok(KeyedPage {
                items: Vec::new(),
                total: 0,
                next: None,
            });
        };
        let keys = sql::track_keys(sort, descending);
        let width = keys.len();
        let favorites_of = filter.favorites_of.clone();
        let favorites = favorites_of.is_some();
        let rules = filter.smart.is_some();
        let mut walk = Vec::new();
        walk.extend(favorites_value(
            favorites_of.as_deref(),
            sort == TrackSort::Favorited,
        ));
        if sort == TrackSort::Random {
            walk.extend(sql::shuffle_values(after.seed));
        }
        walk.extend(filter_values.iter().cloned());
        let start = self
            .page_start("library.tracks.list", after, width, walk.clone(), || {
                let text = match short {
                    Some(short) => sql::track_key_at_words(short, sort, descending, favorites),
                    None => sql::track_key_at_like(sort, descending, favorites),
                };
                sql::track_rules_sql(text, rules)
            })
            .await?;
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
                    (Some(short), true) => {
                        sql::favorite_track_page_words(short, sort, descending, after_cursor)
                    }
                    (None, false) => sql::track_page_like(sort, descending, after_cursor),
                    (None, true) => sql::favorite_track_page_like(sort, descending, after_cursor),
                };
                let text = sql::track_rules_sql(text, rules);
                let keyed = self
                    .read("library.tracks.list", move |conn| {
                        rows(conn, &text, &values, |row| {
                            Ok((track_row(row)?, key_of(row, width)?))
                        })
                    })
                    .await?;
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
            && !rules
            && favorites_of.is_none();
        // Unfiltered, the maintained exact count of indexed tracks
        // (`catalog_track_format_stats`) answers.
        let total = if unfiltered {
            let total: i64 = self
                .read("library.tracks.count", |conn| {
                    scalar(conn, sql::TRACK_TOTAL.text(), &[])
                })
                .await?;
            unsigned(total)
        } else {
            let favorites = favorites_of.is_some();
            // Account ratings and favourites do not move the catalog revision.
            let uncached = favorites || filter.rating.is_some() || rules;
            let mut count_values: Vec<Value> = favorites_of.map(Value::Text).into_iter().collect();
            count_values.extend(filter_values);
            let totals = self
                .list_totals(
                    format!("tracks {filter:?}"),
                    uncached,
                    "library.tracks.count",
                    move |conn| {
                        let text = match (short, favorites) {
                            (Some(short), false) => sql::track_count_words(short),
                            (Some(short), true) => sql::favorite_track_count_words(short),
                            (None, false) => sql::TRACK_COUNT_LIKE.text().to_owned(),
                            (None, true) => sql::FAVORITE_TRACK_COUNT_LIKE.text().to_owned(),
                        };
                        let total: i64 =
                            scalar(conn, &sql::track_rules_sql(text, rules), &count_values)?;
                        Ok(vec![unsigned(total)])
                    },
                )
                .await?;
            first_total(&totals)
        };
        Ok(KeyedPage { items, total, next })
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

    /// Library totals.
    pub async fn stats(&self) -> Result<StatsRecord, StoreError> {
        // Track totals come from the maintained per-format rows
        // (`catalog_track_format_stats`); the zero-count rows they keep stay out of
        // the breakdown, matching GROUP BY exactly.
        let (albums, artists, tracks, total_size_bytes): (i64, i64, i64, i64) = self
            .read("library.stats", |conn| {
                let mut statement = conn.prepare_cached(sql::STATS.text())?;
                statement.query_row([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
            })
            .await?;
        let formats = self
            .read("library.stats.formats", |conn| {
                rows(conn, sql::STATS_FORMATS.text(), &[], |row| {
                    Ok((row.get::<_, String>(0)?, unsigned(row.get(1)?)))
                })
            })
            .await?;
        Ok(StatsRecord {
            total_albums: unsigned(albums),
            total_artists: unsigned(artists),
            total_tracks: unsigned(tracks),
            total_size_bytes,
            format_breakdown: formats.into_iter().collect(),
        })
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

    /// Newest owned albums first, capped: the ids from the creation index,
    /// then the projection for those albums only.
    pub async fn recently_added(&self, limit: u64) -> Result<Vec<AlbumRecord>, StoreError> {
        let values = vec![count(limit)];
        let ids: Vec<String> = self
            .read("library.albums.recent", move |conn| {
                rows(conn, sql::RECENT_ALBUM_IDS.text(), &values, |row| {
                    row.get(0)
                })
            })
            .await?;
        let mut albums = self.albums_by_id(&ids).await?;
        Ok(ids.iter().filter_map(|id| albums.remove(id)).collect())
    }

    /// How many albums with files each primary format has, most first,
    /// remembered per catalog revision: counting them walks every album.
    pub async fn album_format_counts(&self) -> Result<Vec<(String, u64)>, StoreError> {
        self.format_totals(|conn| {
            rows(conn, sql::ALBUM_FORMAT_COUNTS.text(), &[], |row| {
                Ok((row.get(0)?, unsigned(row.get(1)?)))
            })
        })
        .await
    }

    /// Genres by descending track count, name tiebreak, remembered per
    /// catalog revision.
    pub async fn genres(&self) -> Result<Vec<GenreRecord>, StoreError> {
        self.genres_cached(|conn| {
            rows(conn, sql::GENRES.text(), &[], |row| {
                Ok(GenreRecord {
                    name: row.get("name")?,
                    folded_name: row.get("folded_name")?,
                    track_count: unsigned(row.get("track_count")?),
                    album_count: unsigned(row.get("album_count")?),
                })
            })
        })
        .await
    }

    /// Decade shelves of owned albums, ascending, each paired with one
    /// representative cover album (local art first, else a release-group link).
    /// Albums without a year sit outside.
    pub async fn decades(&self) -> Result<Vec<DecadeRecord>, StoreError> {
        self.read("library.decades", |conn| {
            // Read decade counts and per-decade representative covers on one
            // snapshot so the tiles agree with the counts.
            let counts = rows(conn, sql::DECADES.text(), &[], |row| {
                Ok((
                    row.get::<_, i64>("decade")?,
                    unsigned(row.get("album_count")?),
                ))
            })?;
            let mut local_cover = conn.prepare_cached(sql::DECADE_COVER_LOCAL.text())?;
            let mut group_cover = conn.prepare_cached(sql::DECADE_COVER_GROUP.text())?;
            let mut decades = Vec::with_capacity(counts.len());
            for (decade, album_count) in counts {
                let end = decade.saturating_add(10);
                let mut cover_album_id: Option<String> = local_cover
                    .query_row([decade, end], |row| row.get(0))
                    .optional()?;
                if cover_album_id.is_none() {
                    cover_album_id = group_cover
                        .query_row([decade, end], |row| row.get(0))
                        .optional()?;
                }
                decades.push(DecadeRecord {
                    decade,
                    album_count,
                    cover_album_id,
                });
            }
            Ok(decades)
        })
        .await
    }

    /// Suggestion candidates: newest imports.
    pub async fn newest_tracks(&self, limit: u64) -> Result<Vec<TrackRecord>, StoreError> {
        let values = vec![count(limit)];
        self.read("library.tracks.newest", move |conn| {
            rows(conn, sql::NEWEST_TRACKS.text(), &values, track_row)
        })
        .await
    }

    /// Suggestion candidates: oldest imports.
    pub async fn oldest_tracks(&self, limit: u64) -> Result<Vec<TrackRecord>, StoreError> {
        let values = vec![count(limit)];
        self.read("library.tracks.oldest", move |conn| {
            rows(conn, sql::OLDEST_TRACKS.text(), &values, track_row)
        })
        .await
    }

    /// Suggestion candidates: random streamable tracks, optionally from
    /// one decade.
    pub async fn random_tracks(
        &self,
        limit: u64,
        decade: Option<i64>,
    ) -> Result<Vec<TrackRecord>, StoreError> {
        // Two phases: a uniform random pick over the narrow rows, then
        // the wide columns for the picks alone.
        let (query, values) = match decade {
            Some(year) => (
                sql::RANDOM_TRACK_IDS_DECADE.text(),
                vec![Value::Integer(year), Value::Integer(year), count(limit)],
            ),
            None => (sql::RANDOM_TRACK_IDS.text(), vec![count(limit)]),
        };
        let ids: Vec<String> = self
            .read("library.tracks.random", move |conn| {
                rows(conn, query, &values, |row| row.get(0))
            })
            .await?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let values = texts(&ids);
        let tracks = self
            .read("library.tracks.random", move |conn| {
                rows(
                    conn,
                    &sql::tracks_in(ListLen::new(values.len())),
                    &values,
                    track_row,
                )
            })
            .await?;
        let mut by_id: HashMap<String, TrackRecord> = tracks
            .into_iter()
            .map(|track| (track.id.clone(), track))
            .collect();
        Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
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

    /// Favorite counts for the caller: albums, artists, tracks.
    pub async fn favorite_counts(&self, user_id: &str) -> Result<(u64, u64, u64), StoreError> {
        let values = vec![Value::Text(user_id.to_owned())];
        let kinds = self
            .read("library.favorites.counts", move |conn| {
                rows(conn, sql::FAVORITE_COUNTS.text(), &values, |row| {
                    Ok((row.get::<_, String>(0)?, unsigned(row.get(1)?)))
                })
            })
            .await?;
        let (mut albums, mut artists, mut tracks) = (0, 0, 0);
        for (kind, total) in kinds {
            match kind.as_str() {
                "album" => albums = total,
                "artist" => artists = total,
                "track" => tracks = total,
                _ => {}
            }
        }
        Ok((albums, artists, tracks))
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

    /// The first indexed track title for each of `ids` albums (by disc, track
    /// number, then title). Albums with no indexed tracks are omitted.
    pub async fn album_sample_tracks(
        &self,
        ids: &[String],
    ) -> Result<HashMap<String, String>, StoreError> {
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
                let title = row.sample_track_title?.trim().to_owned();
                (!title.is_empty()).then_some((row.album_id, title))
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
