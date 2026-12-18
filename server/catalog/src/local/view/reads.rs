//! The library page reads over one view that read their own statements
//! rather than a list's: stats, recently added, formats, genres, decades,
//! an artist's albums, suggestions and favourite counts. The lists take the
//! view as a slot of the statements they already run (`rules/*/eval.rs`).

use rusqlite::types::Value;

use super::sql::ViewRule;
use super::{FILTER_KEEPS, LibraryView, Seen, Walked, every_row, sql};
use crate::local::models::LibraryPlace;
use crate::local::player::{TrackOrder, TrackQuery};
use crate::local::rules::eval::build_walk_binds;
use crate::local::rules::plan::SmartPlan;
use crate::local::rules::sql::{MatchMode, smart_track_catalog_key_at_like};
use crate::local::sql as base_sql;
use crate::local::sqlite::track_filter_values;
use crate::local::store::{LocalCatalog, Tally, count, rows, unsigned};
use crate::local::stores::{
    After, AlbumRecord, DecadeRecord, GenreRecord, KeyedPage, StatsRecord, StoreError, TrackFilter,
    TrackSort,
};

impl LocalCatalog {
    /// [`Self::stats`] for a view that narrows the library.
    pub(crate) async fn seen_stats(&self, seen: &Seen) -> Result<StatsRecord, StoreError> {
        let formats = self
            .seen_tallies(
                seen,
                "library.stats.formats",
                sql::view_track_formats,
                |row| {
                    let format: String = row.get(0)?;
                    Ok(Tally {
                        key: format.clone(),
                        name: format,
                        first: unsigned(row.get(1)?),
                        second: unsigned(row.get(2)?),
                    })
                },
            )
            .await?;
        let bytes: u64 = formats.iter().map(|format| format.second).sum();
        Ok(StatsRecord {
            total_albums: self.seen_album_count(seen).await?,
            total_artists: self.seen_artist_count(seen).await?,
            total_tracks: formats.iter().map(|format| format.first).sum(),
            total_size_bytes: i64::try_from(bytes).unwrap_or(i64::MAX),
            format_breakdown: formats
                .into_iter()
                .map(|format| (format.name, format.first))
                .collect(),
        })
    }

    /// [`Self::suggestion_pools`] for a view that narrows the library.
    pub(crate) async fn seen_suggestion_pools(
        &self,
        view: &LibraryView,
        seen: Seen,
        limit: u64,
        decade: Option<i64>,
    ) -> Result<[Vec<String>; 4], StoreError> {
        if seen.is_empty() {
            return Ok(Default::default());
        }
        let window = seen.about_tracks() / 10;
        let window = window.clamp(50, 500);
        let era_pick = seen.era_pick();
        let surprise_pick = seen.sampled_pick();
        let held = seen.clone();
        let [recent, rediscover, surprise, era] = self
            .read("library.suggestions", move |conn| {
                // The list's keys in import order, its rows unread: no rule,
                // no filter, then the window from the top.
                let everything = SmartPlan::Catalog {
                    mode: MatchMode::All,
                    residual_json: "[]".to_owned(),
                    complement: None,
                };
                let mut walk = build_walk_binds(
                    &everything,
                    held.view.user_id(),
                    TrackSort::DateAdded,
                    0,
                    false,
                    &track_filter_values(None, None, &TrackFilter::default(), None),
                );
                walk.extend([count(window), count(0)]);
                let (added, _) = held.track_page(
                    Walked {
                        reach: window,
                        indexed: true,
                        kept: 1.0,
                    },
                    false,
                );
                let pool = |descending| {
                    let text = smart_track_catalog_key_at_like(
                        MatchMode::All,
                        TrackSort::DateAdded,
                        descending,
                        added,
                    );
                    held.rows(conn, &text, &walk, |row| row.get(1))
                };
                let random = |pick, span: &[Value]| {
                    let mut values = span.to_vec();
                    values.push(count(limit));
                    let text = sql::view_random_tracks(pick);
                    held.rows(conn, &text, &values, |row| row.get(0))
                };
                let era = match decade {
                    Some(from) => {
                        random(era_pick, &[Value::Integer(from), Value::Integer(from + 9)])?
                    }
                    None => Vec::new(),
                };
                let surprise = match surprise_pick {
                    Some(pick) => random(pick, &[])?,
                    None => Vec::new(),
                };
                Ok([pool(true)?, pool(false)?, surprise, era])
            })
            .await?;
        if surprise_pick.is_some() {
            return Ok([recent, rediscover, surprise, era]);
        }
        // Most of the server is in view: draw from all of it and keep what
        // is, rather than shuffle every track.
        let drawn = self
            .track_ids(
                &TrackQuery::default(),
                None,
                TrackOrder::Random,
                limit.saturating_mul(4),
                0,
            )
            .await?
            .unwrap_or_default();
        let tracks = self.tracks_for_ids(&drawn).await?;
        let places = self
            .album_places(view, tracks.values().map(|track| track.album_id.as_str()))
            .await?;
        let surprise = drawn
            .into_iter()
            .filter(|id| {
                tracks
                    .get(id)
                    .and_then(|track| places.get(&track.album_id))
                    .is_some_and(|place| *place == LibraryPlace::Yours)
            })
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .collect();
        Ok([recent, rediscover, surprise, era])
    }

    /// The view's totals, each the number its list shows.
    pub async fn stats(&self, view: &LibraryView) -> Result<StatsRecord, StoreError> {
        let seen = self.seen(view).await?;
        self.stats_in(&seen).await
    }

    /// [`Self::stats`] using an already-resolved [`Seen`] snapshot.
    pub(crate) async fn stats_in(&self, seen: &Seen) -> Result<StatsRecord, StoreError> {
        if !seen.is_everything() {
            return self.seen_stats(seen).await;
        }
        // Track totals come from the maintained per-format rows
        // (`catalog_track_format_stats`); the zero-count rows they keep stay out of
        // the breakdown, matching GROUP BY exactly.
        let (albums, artists, tracks, total_size_bytes): (i64, i64, i64, i64) = self
            .read("library.stats", |conn| {
                let mut statement = conn.prepare_cached(base_sql::STATS.text())?;
                statement.query_row([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
            })
            .await?;
        let formats = self
            .read("library.stats.formats", |conn| {
                rows(conn, base_sql::STATS_FORMATS.text(), &[], |row| {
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

    /// The view's newest albums first, capped: the ids from an index, then
    /// the projection for those albums only. An own library's are newest by
    /// when each joined it, a whole one's by when it was imported.
    pub async fn recently_added(
        &self,
        view: &LibraryView,
        limit: u64,
    ) -> Result<Vec<AlbumRecord>, StoreError> {
        let seen = self.seen(view).await?;
        let statement = if seen.is_everything() {
            base_sql::RECENT_ALBUM_IDS
        } else if seen.is_whole() {
            sql::VIEW_RECENT_ALBUM_IDS
        } else {
            sql::OWN_RECENT_ALBUM_IDS
        };
        let values = vec![count(limit)];
        let ids: Vec<String> = self
            .read("library.albums.recent", move |conn| {
                seen.rows(conn, statement.text(), &values, |row| row.get(0))
            })
            .await?;
        let mut albums = self.albums_by_id(&ids).await?;
        Ok(ids.iter().filter_map(|id| albums.remove(id)).collect())
    }

    /// How many of the view's albums with files each primary format has,
    /// most first, remembered: counting them walks every album.
    pub async fn album_format_counts(
        &self,
        view: &LibraryView,
    ) -> Result<Vec<(String, u64)>, StoreError> {
        let seen = self.seen(view).await?;
        let formats = self
            .seen_tallies(
                &seen,
                "library.albums.formats",
                sql::view_album_formats,
                |row| {
                    let format: String = row.get(0)?;
                    Ok(Tally {
                        key: format.clone(),
                        name: format,
                        first: unsigned(row.get(1)?),
                        second: 0,
                    })
                },
            )
            .await?;
        Ok(formats
            .into_iter()
            .map(|format| (format.name, format.first))
            .collect())
    }

    /// The view's genres by descending track count, name tiebreak,
    /// remembered.
    pub async fn genres(&self, view: &LibraryView) -> Result<Vec<GenreRecord>, StoreError> {
        let seen = self.seen(view).await?;
        let genres = self
            .seen_tallies(&seen, "library.genres", sql::view_genres, |row| {
                Ok(Tally {
                    key: row.get("folded_name")?,
                    name: row.get("name")?,
                    first: unsigned(row.get("track_count")?),
                    second: unsigned(row.get("album_count")?),
                })
            })
            .await?;
        Ok(genres
            .into_iter()
            .map(|genre| GenreRecord {
                name: genre.name,
                folded_name: genre.key,
                track_count: genre.first,
                album_count: genre.second,
            })
            .collect())
    }

    /// Decade shelves of the view's owned albums, ascending, each paired
    /// with one representative cover album (local art first, else a
    /// release-group link). Albums without a year sit outside.
    pub async fn decades(&self, view: &LibraryView) -> Result<Vec<DecadeRecord>, StoreError> {
        let scope = self.view_scope(view).await?;
        if !scope.narrows() {
            return self
                .read("library.decades", |conn| {
                    // The counts and covers on one snapshot, so the tiles
                    // agree with the counts.
                    let counts = rows(conn, base_sql::DECADES.text(), &[], |row| {
                        Ok((
                            row.get::<_, i64>("decade")?,
                            unsigned(row.get("album_count")?),
                        ))
                    })?;
                    let covers = [base_sql::DECADE_COVER_LOCAL, base_sql::DECADE_COVER_GROUP]
                        .map(|one| one.text().to_owned());
                    decade_covers(conn, &Seen::everything(), counts, &covers)
                })
                .await;
        }
        // A view's counts are remembered like its other tallies; its covers
        // are read after, so a decade emptied between the two shows none.
        let seen = self.seen_in(&scope).await?;
        let counted = self
            .seen_tallies(&seen, "library.decades", sql::view_decades, |row| {
                let decade: i64 = row.get("decade")?;
                Ok(Tally {
                    key: decade.to_string(),
                    name: String::new(),
                    first: unsigned(row.get("album_count")?),
                    second: 0,
                })
            })
            .await?;
        let mut counts: Vec<(i64, u64)> = counted
            .into_iter()
            .filter_map(|tally| Some((tally.key.parse().ok()?, tally.first)))
            .collect();
        if counts.is_empty() {
            return Ok(Vec::new());
        }
        counts.sort_unstable();
        // A cover is the first of its decade's albums.
        let (cover, _) = seen.album_page(Walked {
            reach: 1,
            indexed: true,
            kept: FILTER_KEEPS,
        });
        let covers = [false, true].map(|linked| sql::view_decade_cover(cover, linked));
        self.read("library.decades.covers", move |conn| {
            decade_covers(conn, &seen, counts, &covers)
        })
        .await
    }

    /// One page of the view's live albums led by the artist, name order,
    /// plus total.
    pub async fn led_albums(
        &self,
        view: &LibraryView,
        artist_id: &str,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let artist = Value::Text(artist_id.to_owned());
        let seen = self.seen(view).await?;
        let rule = seen.rule();
        let total = match rule {
            ViewRule::Everything => (
                base_sql::LED_ALBUM_COUNT.text().to_owned(),
                vec![artist.clone()],
            ),
            _ => (
                sql::view_led_album_count(rule),
                vec![artist.clone(), artist.clone(), every_row()],
            ),
        };
        self.artist_album_page(
            "library.artists.albums",
            seen,
            base_sql::led_album_page(rule, after.key.is_some()),
            vec![artist.clone(), artist],
            total,
            limit,
            after,
        )
        .await
    }

    /// One page of the view's albums where the artist appears without
    /// leading, name order, plus total.
    pub async fn artist_appearances(
        &self,
        view: &LibraryView,
        artist_id: &str,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let artist = Value::Text(artist_id.to_owned());
        let seen = self.seen(view).await?;
        let rule = seen.rule();
        let total = match rule {
            ViewRule::Everything => (
                base_sql::APPEARANCE_COUNT.text().to_owned(),
                vec![artist.clone()],
            ),
            _ => (
                sql::view_appearance_count(rule),
                vec![artist.clone(), every_row()],
            ),
        };
        self.artist_album_page(
            "library.artists.appearances",
            seen,
            base_sql::appearance_page(rule, after.key.is_some()),
            vec![artist],
            total,
            limit,
            after,
        )
        .await
    }

    /// One title-ordered page of an artist's albums by `text` over
    /// `values`, the cursor and the limit, with the total `count` answers.
    #[allow(clippy::too_many_arguments)]
    async fn artist_album_page(
        &self,
        name: &'static str,
        seen: Seen,
        text: String,
        mut values: Vec<Value>,
        (total_text, total_values): (String, Vec<Value>),
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let keys = base_sql::title_keys();
        if let Some(key) = &after.key {
            values.extend(base_sql::after_values(&keys, key));
        }
        values.push(count(limit.saturating_add(1)));
        let (items, next) = self
            .album_key_page(name, &seen, text, values, keys.len(), limit)
            .await?;
        let total: i64 = self
            .read(name, move |conn| {
                seen.scalar(conn, &total_text, &total_values)
            })
            .await?;
        Ok(KeyedPage {
            items,
            total: unsigned(total),
            next,
        })
    }

    /// Candidate track ids for suggestions, from the view: import-order
    /// windows of `(live tracks / 10).clamp(50, 500)` for Recent and
    /// Rediscover, plus `limit` random draws for Surprise and optional Same
    /// era.
    pub(crate) async fn suggestion_pools(
        &self,
        view: &LibraryView,
        limit: u64,
        decade: Option<i64>,
    ) -> Result<[Vec<String>; 4], StoreError> {
        use crate::local::player::OrderKey;

        let seen = self.seen(view).await?;
        if !seen.is_everything() {
            return self.seen_suggestion_pools(view, seen, limit, decade).await;
        }
        let window = (self.live_track_count().await? / 10).clamp(50, 500);
        let open = TrackQuery::default();
        let added = |desc| TrackOrder::By(OrderKey::Added, desc);
        let draw = async |q: &TrackQuery, order, n| {
            let ids = self.track_ids(q, None, order, n, 0).await?;
            Ok::<_, StoreError>(ids.unwrap_or_default())
        };
        let era = match decade {
            Some(y) => {
                let q = TrackQuery {
                    year_from: Some(y),
                    year_to: Some(y + 9),
                    ..open.clone()
                };
                draw(&q, TrackOrder::Random, limit).await?
            }
            None => Vec::new(),
        };
        Ok([
            draw(&open, added(true), window).await?,
            draw(&open, added(false), window).await?,
            draw(&open, TrackOrder::Random, limit).await?,
            era,
        ])
    }

    /// The caller's favourites in their view: albums, artists, tracks.
    pub async fn favorite_counts(&self, view: &LibraryView) -> Result<(u64, u64, u64), StoreError> {
        let seen = self.seen(view).await?;
        self.favorite_counts_in(view.user_id(), &seen).await
    }

    /// [`Self::favorite_counts`] using an already-resolved [`Seen`] snapshot.
    pub(crate) async fn favorite_counts_in(
        &self,
        user_id: &str,
        seen: &Seen,
    ) -> Result<(u64, u64, u64), StoreError> {
        let values = vec![Value::Text(user_id.to_owned()); 3];
        let text = sql::view_favorite_counts(seen.rule());
        let seen = seen.clone();
        let kinds = self
            .read("library.favorites.counts", move |conn| {
                seen.rows(conn, &text, &values, |row| {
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
}

/// Each decade of `counts` with its cover: the first album the local
/// statement of `covers` finds, else the linked one's.
fn decade_covers(
    conn: &rusqlite::Connection,
    seen: &Seen,
    counts: Vec<(i64, u64)>,
    covers: &[String; 2],
) -> rusqlite::Result<Vec<DecadeRecord>> {
    let mut decades = Vec::with_capacity(counts.len());
    for (decade, album_count) in counts {
        let span = [
            Value::Integer(decade),
            Value::Integer(decade.saturating_add(10)),
        ];
        let mut cover_album_id = None;
        for text in covers {
            if cover_album_id.is_none() {
                cover_album_id = seen
                    .rows(conn, text, &span, |row| row.get::<_, String>(0))?
                    .pop();
            }
        }
        decades.push(DecadeRecord {
            decade,
            album_count,
            cover_album_id,
        });
    }
    Ok(decades)
}
