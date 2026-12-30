//! SQLite reads for track lists, letters, lyrics, favorites, play counts,
//! artist gaps, sample tracks, and stored release documents on [`LocalCatalog`].

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::Connection;
use rusqlite::types::Value;

use crate::local::rules::eval::{list_smart_tracks_on_conn, smart_track_letters_on_conn};
use crate::local::sql;
use crate::local::store::{LocalCatalog, count, first, rows, scalar, texts, track_row, unsigned};
use crate::local::stores::{
    After, ArtistGapListing, ArtistGapRecord, KeyedPage, LETTERS, StoreError, TrackFilter,
    TrackRecord, TrackSort,
};
use crate::local::view::{LibraryView, Seen, cached_counted_on_conn};

use super::filters::{
    Start, TextSearch, favorites_value, first_total, key_of, letter_counts, like_pattern,
    page_start_on_conn, split_page, track_filter_values,
};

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
        let sound_revision = memo.sound_revision();
        self.read("library.tracks.letters", move |conn| {
            let seen = Seen::read_totals_in(conn, &view, &memo)?;
            if !seen.is_everything() || filter.rules.is_some() {
                return smart_track_letters_on_conn(
                    conn,
                    &seen,
                    &memo,
                    sound_revision,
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
            move |conn, seen, memo, sound_revision, user_id, short, filter_values, filter| {
                if !seen.is_everything() || filter.rules.is_some() {
                    return list_smart_tracks_on_conn(
                        conn,
                        seen,
                        memo,
                        sound_revision,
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
                crate::local::view::apps::hidden_tracks_on_conn(conn, &view, &ids)?
            } else {
                HashMap::new()
            };
            let hidden_songs = if of_tracks {
                HashMap::new()
            } else {
                crate::local::view::apps::hidden_songs_on_conn(conn, &view, &unique_albums)?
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
                crate::local::view::album_places_on_conn(conn, &view, &unique_albums)?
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
