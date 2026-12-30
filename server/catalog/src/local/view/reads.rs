//! The library page reads over one view that read their own statements
//! rather than a list's: stats, recently added, formats, genres, decades,
//! an artist's albums, suggestions and favourite counts. The lists take the
//! view as a slot of the statements they already run (`rules/*/eval.rs`).

use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::types::Value;

use super::apps::hidden_tracks_on_conn;
use super::sql::{ViewEmptiedLead, ViewRule, ViewSongDelta, ViewTally, ViewTrackSort};
use super::{
    FILTER_KEEPS, LibraryView, Seen, Walked, album_places_known_on_conn, album_places_on_conn,
    read_size_on_conn, sql, subtract_tallies,
};
use crate::local::models::LibraryPlace;
use crate::local::player::{TrackOrder, TrackQuery};
use crate::local::rules::albums::eval::seen_album_count_on_conn;
use crate::local::rules::artists::eval::seen_artist_count_on_conn;
use crate::local::rules::eval::build_walk_binds;
use crate::local::rules::plan::SmartPlan;
use crate::local::rules::sql::{TrackMatch, smart_track_catalog_key_at_like};
use crate::local::sql as base_sql;
use crate::local::sqlite::{
    albums_by_id_on_conn, key_of, split_page, track_filter_values, tracks_for_ids_on_conn,
};
use crate::local::store::{CatalogMemo, LocalCatalog, Tally, count, rows, scalar, unsigned};
use crate::local::stores::{
    After, AlbumRecord, DecadeRecord, GenreRecord, KeyedPage, StatsRecord, StoreError, TrackFilter,
    TrackSort,
};

/// Read [`StatsRecord`] inside an already-open WAL snapshot.
fn stats_on_conn(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
) -> rusqlite::Result<StatsRecord> {
    if !seen.is_everything() {
        if seen.is_empty() {
            return Ok(StatsRecord {
                total_albums: 0,
                total_artists: 0,
                total_tracks: 0,
                total_size_bytes: 0,
                format_breakdown: Default::default(),
            });
        }
        let delta_sql = match seen.song_totals() {
            (ViewTally::Removed, true) => Some(sql::view_stats_delta(ViewEmptiedLead::Removed)),
            (ViewTally::RestAlbums, true) => {
                Some(sql::view_stats_delta(ViewEmptiedLead::RestAlbums))
            }
            (ViewTally::WalkSongs, false) if seen.uses_small_song_delta(conn)? => {
                Some(sql::view_stats_song_delta(ViewSongDelta::RemovedSongs))
            }
            _ => None,
        };
        if let Some(delta_sql) = delta_sql {
            let revision = match seen.revision() {
                Some(rev) => rev,
                None => scalar(conn, base_sql::CATALOG_REVISION.text(), &[])?,
            };
            let counts_key = seen.remembered_as(seen.rule(), "library.stats.counts");
            let formats_key = seen.remembered_as(seen.rule(), "library.stats.view_formats");
            let cached = counts_key
                .as_deref()
                .and_then(|k| memo.recall_counted(revision, k))
                .zip(
                    formats_key
                        .as_deref()
                        .and_then(|k| memo.recall_tallies(revision, k)),
                );
            let (total_albums, total_artists, formats) = match cached {
                Some((counts, formats)) if counts.len() == 2 => (counts[0], counts[1], formats),
                _ => {
                    let base_size = read_size_on_conn(conn, memo, revision)?;
                    let all_formats = match memo.recall_tallies(revision, "library.stats.formats") {
                        Some(cached) => cached,
                        None => {
                            let text = sql::view_track_formats(ViewTally::Everything);
                            let loaded = seen.rows(conn, &text, &[], |row| {
                                let format: String = row.get(0)?;
                                Ok(Tally {
                                    key: format.clone(),
                                    name: format,
                                    first: unsigned(row.get(1)?),
                                    second: unsigned(row.get(2)?),
                                })
                            })?;
                            memo.keep_tallies(
                                revision,
                                "library.stats.formats".to_owned(),
                                loaded.clone(),
                            );
                            loaded
                        }
                    };
                    let mut removed_albums = 0_u64;
                    let mut emptied_artists = 0_u64;
                    let mut removed_formats = Vec::new();
                    for row in seen.rows(conn, &delta_sql, &[], sql::StatsDeltaRow::read)? {
                        match row.format {
                            None => {
                                removed_albums = unsigned(row.first);
                                emptied_artists = unsigned(row.second);
                            }
                            Some(format) => removed_formats.push(Tally {
                                key: format.clone(),
                                name: format,
                                first: unsigned(row.first),
                                second: unsigned(row.second),
                            }),
                        }
                    }
                    let total_albums = (base_size.albums as u64).saturating_sub(removed_albums);
                    let total_artists = (base_size.artists as u64).saturating_sub(emptied_artists);
                    let formats = subtract_tallies(all_formats, removed_formats);
                    if let Some(k) = counts_key {
                        memo.keep_counted(revision, k, vec![total_albums, total_artists]);
                    }
                    if let Some(k) = formats_key {
                        memo.keep_tallies(revision, k, formats.clone());
                    }
                    (total_albums, total_artists, formats)
                }
            };
            let bytes: u64 = formats.iter().map(|format| format.second).sum();
            return Ok(StatsRecord {
                total_albums,
                total_artists,
                total_tracks: formats.iter().map(|format| format.first).sum(),
                total_size_bytes: i64::try_from(bytes).unwrap_or(i64::MAX),
                format_breakdown: formats
                    .into_iter()
                    .map(|format| (format.name, format.first))
                    .collect(),
            });
        }
        let formats = seen.tallies_on_conn(
            conn,
            memo,
            seen.song_totals(),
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
        )?;
        let bytes: u64 = formats.iter().map(|format| format.second).sum();
        return Ok(StatsRecord {
            total_albums: seen_album_count_on_conn(conn, seen, memo)?,
            total_artists: seen_artist_count_on_conn(conn, seen, memo)?,
            total_tracks: formats.iter().map(|format| format.first).sum(),
            total_size_bytes: i64::try_from(bytes).unwrap_or(i64::MAX),
            format_breakdown: formats
                .into_iter()
                .map(|format| (format.name, format.first))
                .collect(),
        });
    }
    // Track totals come from the maintained per-format rows
    // (`catalog_track_format_stats`); the zero-count rows they keep stay out of
    // the breakdown, matching GROUP BY exactly.
    let (albums, artists, tracks, total_size_bytes): (i64, i64, i64, i64) = conn
        .prepare_cached(base_sql::STATS.text())?
        .query_row([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
    let formats = rows(conn, base_sql::STATS_FORMATS.text(), &[], |row| {
        Ok((row.get::<_, String>(0)?, unsigned(row.get(1)?)))
    })?;
    Ok(StatsRecord {
        total_albums: unsigned(albums),
        total_artists: unsigned(artists),
        total_tracks: unsigned(tracks),
        total_size_bytes,
        format_breakdown: formats.into_iter().collect(),
    })
}

/// Read `(albums, artists, tracks)` favourite counts inside an already-open WAL snapshot.
fn favorite_counts_on_conn(
    conn: &Connection,
    user_id: &str,
    seen: &Seen,
) -> rusqlite::Result<(u64, u64, u64)> {
    if seen.is_empty() {
        return Ok((0, 0, 0));
    }
    let values = vec![Value::Text(user_id.to_owned()); 3];
    let text = if let Some(small) = seen.favorite_counts_small_lead() {
        sql::view_favorite_counts_small(small)
    } else {
        sql::view_favorite_counts(seen.walk_rule(seen.is_few_removed()))
    };
    let kinds = seen.rows(conn, &text, &values, |row| {
        Ok((row.get::<_, String>(0)?, unsigned(row.get(1)?)))
    })?;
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

/// Narrowed suggestion pools read inside an already-open WAL snapshot. Returns
/// the pools plus whether the caller still needs to draw `surprise` by sampling
/// from the whole server (high-share views).
fn seen_suggestion_pools_on_conn(
    conn: &Connection,
    held: &Seen,
    limit: u64,
    decade: Option<i64>,
) -> rusqlite::Result<([Vec<String>; 4], bool)> {
    if held.is_empty() {
        return Ok((Default::default(), false));
    }
    let window = (held.about_tracks() / 10).clamp(50, 500);
    let era_pick = held.era_pick();
    let surprise_pick = held.sampled_pick();
    // The list's keys in import order, its rows unread: use the
    // lean key-at statement where available, skipping smart CTEs.
    let (added, _) = held.track_page(
        Walked {
            reach: window,
            indexed: true,
            kept: 1.0,
        },
        false,
    );
    let pool = |descending| {
        if let Some(lean_lead) = held.page_lead(added) {
            let text = sql::view_track_key_at(ViewTrackSort::DateAdded, descending, lean_lead);
            return held.rows(conn, &text, &[count(window), count(0)], |row| row.get(1));
        }
        let everything = SmartPlan::Catalog {
            mode: TrackMatch::All,
            residual_json: "[]".to_owned(),
            complement: None,
            sound_tag: None,
        };
        let mut walk = build_walk_binds(
            &everything,
            held.view.user_id(),
            TrackSort::DateAdded.into(),
            0,
            0,
            false,
            &track_filter_values(None, None, &TrackFilter::default(), None),
        );
        walk.extend([count(window), count(0)]);
        let text = smart_track_catalog_key_at_like(
            TrackMatch::All,
            TrackSort::DateAdded.into(),
            descending,
            added,
        );
        held.rows(conn, &text, &walk, |row| row.get(1))
    };
    let random_rule = held.walk_rule(false);
    let random = |pick, span: &[Value]| {
        let mut values = span.to_vec();
        values.push(count(limit));
        let text = sql::view_random_tracks(pick);
        held.rows(conn, &text, &values, |row| row.get(0))
    };
    let era = match decade {
        Some(from) => {
            let span = [Value::Integer(from), Value::Integer(from + 9)];
            if let Some(pick) = era_pick {
                random(pick, &span)?
            } else {
                let cap = (((limit as f64) / held.share().max(0.05)) * 4.0).ceil() as u64;
                let cap = cap.clamp(limit.saturating_mul(4).max(32), 2000);
                let text = sql::view_random_year_tracks(true, random_rule);
                let picked = held.rows(
                    conn,
                    &text,
                    &[span[0].clone(), span[1].clone(), count(cap), count(limit)],
                    |row| row.get(0),
                )?;
                if (picked.len() as u64) >= limit {
                    picked
                } else {
                    let full = sql::view_random_year_tracks(false, random_rule);
                    held.rows(
                        conn,
                        &full,
                        &[span[0].clone(), span[1].clone(), count(limit)],
                        |row| row.get(0),
                    )?
                }
            }
        }
        None => Vec::new(),
    };
    let surprise = match surprise_pick {
        Some(pick) => random(pick, &[])?,
        None => Vec::new(),
    };
    Ok((
        [pool(true)?, pool(false)?, surprise, era],
        surprise_pick.is_none(),
    ))
}

impl LocalCatalog {
    /// The view's totals, each the number its list shows, in one WAL snapshot.
    pub async fn stats(&self, view: &LibraryView) -> Result<StatsRecord, StoreError> {
        let view = view.clone();
        let memo = self.catalog_memo();
        self.read("library.stats", move |conn| {
            let seen = Seen::read_totals_in(conn, &view, &memo)?;
            stats_on_conn(conn, &seen, &memo)
        })
        .await
    }

    /// [`Self::stats`] and [`Self::favorite_counts`] sharing one WAL snapshot.
    pub(crate) async fn stats_and_favorites(
        &self,
        view: &LibraryView,
    ) -> Result<(StatsRecord, (u64, u64, u64)), StoreError> {
        let view = view.clone();
        let memo = self.catalog_memo();
        self.read("library.stats", move |conn| {
            let seen = Seen::read_totals_in(conn, &view, &memo)?;
            let record = stats_on_conn(conn, &seen, &memo)?;
            let favorites = favorite_counts_on_conn(conn, view.user_id(), &seen)?;
            Ok((record, favorites))
        })
        .await
    }

    /// The view's newest albums first, capped: the ids from an index, then
    /// the projection for those albums only, in one WAL snapshot. An own
    /// library's are newest by when each joined it, a whole one's by when it
    /// was imported.
    pub async fn recently_added(
        &self,
        view: &LibraryView,
        limit: u64,
    ) -> Result<Vec<AlbumRecord>, StoreError> {
        let view = view.clone();
        self.read("library.albums.recent", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            if seen.is_empty() {
                return Ok(Vec::new());
            }
            let statement = if seen.is_everything() {
                base_sql::RECENT_ALBUM_IDS
            } else if seen.is_whole() {
                sql::VIEW_RECENT_ALBUM_IDS
            } else {
                sql::OWN_RECENT_ALBUM_IDS
            };
            let values = [count(limit)];
            let ids: Vec<String> = seen.rows(conn, statement.text(), &values, |row| row.get(0))?;
            albums_by_id_on_conn(conn, &ids)
        })
        .await
    }

    /// How many of the view's albums with files each primary format has,
    /// most first, remembered: counting them walks every album.
    pub async fn album_format_counts(
        &self,
        view: &LibraryView,
    ) -> Result<Vec<(String, u64)>, StoreError> {
        let view = view.clone();
        let memo = self.catalog_memo();
        let formats = self
            .read("library.albums.formats", move |conn| {
                let seen = Seen::read_totals_in(conn, &view, &memo)?;
                let read_format = |row: &rusqlite::Row<'_>| {
                    let format: String = row.get(0)?;
                    Ok(Tally {
                        key: format.clone(),
                        name: format,
                        first: unsigned(row.get(1)?),
                        second: 0,
                    })
                };
                if let Some(tallies) = small_song_delta_tallies(
                    conn,
                    &seen,
                    &memo,
                    "library.albums.formats",
                    sql::view_album_formats,
                    sql::view_album_formats_song_delta,
                    read_format,
                )? {
                    return Ok(tallies);
                }
                seen.tallies_on_conn(
                    conn,
                    &memo,
                    seen.totals(),
                    "library.albums.formats",
                    sql::view_album_formats,
                    read_format,
                )
            })
            .await?;
        Ok(formats
            .into_iter()
            .map(|format| (format.name, format.first))
            .collect())
    }

    /// The view's genres by descending track count, name tiebreak,
    /// remembered.
    pub async fn genres(&self, view: &LibraryView) -> Result<Vec<GenreRecord>, StoreError> {
        let view = view.clone();
        let memo = self.catalog_memo();
        let genres = self
            .read("library.genres", move |conn| {
                let seen = Seen::read_totals_in(conn, &view, &memo)?;
                let read_genre = |row: &rusqlite::Row<'_>| {
                    Ok(Tally {
                        key: row.get("folded_name")?,
                        name: row.get("name")?,
                        first: unsigned(row.get("track_count")?),
                        second: unsigned(row.get("album_count")?),
                    })
                };
                if let Some(tallies) = small_song_delta_tallies(
                    conn,
                    &seen,
                    &memo,
                    "library.genres",
                    sql::view_genres,
                    sql::view_genres_song_delta,
                    read_genre,
                )? {
                    return Ok(tallies);
                }
                seen.tallies_on_conn(
                    conn,
                    &memo,
                    seen.song_totals(),
                    "library.genres",
                    sql::view_genres,
                    read_genre,
                )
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
    /// release-group link), in one WAL snapshot. Albums without a year sit
    /// outside.
    pub async fn decades(&self, view: &LibraryView) -> Result<Vec<DecadeRecord>, StoreError> {
        let view = view.clone();
        let memo = self.catalog_memo();
        self.read("library.decades", move |conn| {
            let seen = Seen::read_totals_in(conn, &view, &memo)?;
            if seen.is_everything() {
                let counts = rows(conn, base_sql::DECADES.text(), &[], |row| {
                    Ok((
                        row.get::<_, i64>("decade")?,
                        unsigned(row.get("album_count")?),
                    ))
                })?;
                let covers = [base_sql::DECADE_COVER_LOCAL, base_sql::DECADE_COVER_GROUP]
                    .map(|one| one.text().to_owned());
                return decade_covers(conn, &Seen::everything(), counts, &covers, None);
            }
            let read_decade = |row: &rusqlite::Row<'_>| {
                let decade: i64 = row.get("decade")?;
                Ok(Tally {
                    key: decade.to_string(),
                    name: String::new(),
                    first: unsigned(row.get("album_count")?),
                    second: 0,
                })
            };
            let counted = match small_song_delta_tallies(
                conn,
                &seen,
                &memo,
                "library.decades",
                sql::view_decades,
                sql::view_decades_song_delta,
                read_decade,
            )? {
                Some(tallies) => tallies,
                None => seen.tallies_on_conn(
                    conn,
                    &memo,
                    seen.totals(),
                    "library.decades",
                    sql::view_decades,
                    read_decade,
                )?,
            };
            let mut counts: Vec<(i64, u64)> = counted
                .into_iter()
                .filter_map(|tally| Some((tally.key.parse().ok()?, tally.first)))
                .collect();
            if counts.is_empty() {
                return Ok(Vec::new());
            }
            counts.sort_unstable();
            let (cover, _) = seen.album_page(
                Walked {
                    reach: 1,
                    indexed: true,
                    kept: FILTER_KEEPS,
                },
                false,
            );
            let covers = [false, true].map(|linked| sql::view_decade_cover(cover, linked));
            let fast_base =
                (cover == sql::ViewLead::Walk && seen.rule() == ViewRule::Mine && seen.is_whole())
                    .then(|| {
                        [base_sql::DECADE_COVER_LOCAL, base_sql::DECADE_COVER_GROUP]
                            .map(|one| one.text().to_owned())
                    });
            decade_covers(conn, &seen, counts, &covers, fast_base.as_ref())
        })
        .await
    }

    /// One page of the view's live albums led by the artist, name order,
    /// plus total, in one WAL snapshot.
    pub async fn led_albums(
        &self,
        view: &LibraryView,
        artist_id: &str,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let view = view.clone();
        let artist = Value::Text(artist_id.to_owned());
        let after = after.clone();
        self.read("library.artists.albums", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            if seen.is_empty() {
                return Ok(KeyedPage {
                    items: Vec::new(),
                    total: 0,
                    next: None,
                });
            }
            let rule = seen.rule();
            let total = match rule {
                ViewRule::Everything => (
                    base_sql::LED_ALBUM_COUNT.text().to_owned(),
                    vec![artist.clone()],
                ),
                _ => (
                    sql::view_led_album_count(rule),
                    vec![artist.clone(), artist.clone()],
                ),
            };
            artist_album_page_on_conn(
                conn,
                &seen,
                base_sql::led_album_page(rule, after.key.is_some()),
                vec![artist.clone(), artist],
                total,
                limit,
                &after,
            )
        })
        .await
    }

    /// One page of the view's albums where the artist appears without
    /// leading, name order, plus total, in one WAL snapshot.
    pub async fn artist_appearances(
        &self,
        view: &LibraryView,
        artist_id: &str,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<AlbumRecord>, StoreError> {
        let view = view.clone();
        let artist = Value::Text(artist_id.to_owned());
        let after = after.clone();
        self.read("library.artists.appearances", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            if seen.is_empty() {
                return Ok(KeyedPage {
                    items: Vec::new(),
                    total: 0,
                    next: None,
                });
            }
            let rule = seen.rule();
            let total = match rule {
                ViewRule::Everything => (
                    base_sql::APPEARANCE_COUNT.text().to_owned(),
                    vec![artist.clone()],
                ),
                _ => (sql::view_appearance_count(rule), vec![artist.clone()]),
            };
            artist_album_page_on_conn(
                conn,
                &seen,
                base_sql::appearance_page(rule, after.key.is_some()),
                vec![artist],
                total,
                limit,
                &after,
            )
        })
        .await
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

        let view_owned = view.clone();
        let memo = self.catalog_memo();
        let narrowed = self
            .read("library.tracks.count", move |conn| {
                let seen = Seen::read_in(conn, &view_owned, &memo)?;
                if seen.is_everything() {
                    let live_tracks =
                        unsigned(scalar::<i64>(conn, base_sql::TRACK_TOTAL.text(), &[])?);
                    Ok(Err(live_tracks))
                } else {
                    Ok(Ok(seen_suggestion_pools_on_conn(
                        conn, &seen, limit, decade,
                    )?))
                }
            })
            .await?;
        let live_tracks = match narrowed {
            Ok(([recent, rediscover, surprise, era], false)) => {
                return Ok([recent, rediscover, surprise, era]);
            }
            Ok(([recent, rediscover, _, era], true)) => {
                // Most of the server is in view: draw from all of it and keep
                // what is, rather than shuffle every track.
                let drawn = self
                    .track_ids(
                        &LibraryView::everything(),
                        &TrackQuery::default(),
                        None,
                        TrackOrder::Random,
                        limit.saturating_mul(4),
                        0,
                    )
                    .await?
                    .map(|(ids, _)| ids)
                    .unwrap_or_default();
                let view_for_surprise = view.clone();
                let surprise = self
                    .read("library.tracks.by_ids", move |conn| {
                        let tracks = tracks_for_ids_on_conn(conn, &drawn)?;
                        let mut album_ids: Vec<String> = tracks
                            .values()
                            .map(|track| track.album_id.clone())
                            .collect();
                        album_ids.sort_unstable();
                        album_ids.dedup();
                        let places = album_places_on_conn(conn, &view_for_surprise, &album_ids)?;
                        let hidden = hidden_tracks_on_conn(conn, &view_for_surprise, &drawn)?;
                        Ok(drawn
                            .into_iter()
                            .filter(|id| {
                                !hidden.contains_key(id)
                                    && tracks
                                        .get(id)
                                        .and_then(|track| places.get(&track.album_id))
                                        .is_some_and(|place| *place == LibraryPlace::Yours)
                            })
                            .take(usize::try_from(limit).unwrap_or(usize::MAX))
                            .collect())
                    })
                    .await?;
                return Ok([recent, rediscover, surprise, era]);
            }
            Err(live_tracks) => live_tracks,
        };
        let window = (live_tracks / 10).clamp(50, 500);
        let open = TrackQuery::default();
        let added = |desc| TrackOrder::By(OrderKey::Added, desc);
        let draw = async |q: &TrackQuery, order, n| {
            let ids = self
                .track_ids(&LibraryView::everything(), q, None, order, n, 0)
                .await?;
            Ok::<_, StoreError>(ids.map(|(ids, _)| ids).unwrap_or_default())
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

    /// The caller's favourites in their view: albums, artists, tracks, in one
    /// WAL snapshot.
    pub async fn favorite_counts(&self, view: &LibraryView) -> Result<(u64, u64, u64), StoreError> {
        let view = view.clone();
        self.read("library.favorites.counts", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            favorite_counts_on_conn(conn, view.user_id(), &seen)
        })
        .await
    }
}

/// One title-ordered page of an artist's albums plus total inside an
/// already-open WAL snapshot. When starting at page 1 with no next page, the
/// total equals the page length without running a second count query.
fn artist_album_page_on_conn(
    conn: &Connection,
    seen: &Seen,
    text: String,
    mut values: Vec<Value>,
    (total_text, total_values): (String, Vec<Value>),
    limit: u64,
    after: &After,
) -> rusqlite::Result<KeyedPage<AlbumRecord>> {
    let keys = base_sql::title_keys();
    let width = keys.len();
    if let Some(key) = &after.key {
        values.extend(base_sql::after_values(&keys, key));
    }
    values.push(count(limit.saturating_add(1)));
    let keyed = seen.rows(conn, &text, &values, |row| {
        let key = key_of(row, width)?;
        let id: String = row.get(width - 1)?;
        Ok((id, key))
    })?;
    let (ids, next) = split_page(keyed, limit);
    let items = albums_by_id_on_conn(conn, &ids)?;
    let total = if after.key.is_none() && next.is_none() {
        items.len() as u64
    } else {
        unsigned(seen.scalar::<i64>(conn, &total_text, &total_values)?)
    };
    Ok(KeyedPage { items, total, next })
}

/// Each decade of `counts` with its cover: the first album the local
/// statement of `covers` finds, else the linked one's. When `fast_base` is
/// given (high-share whole `Walk` views), probes the unweighted catalog cover
/// first and checks the single winner against the view (in memory from the
/// small hidden-id set when few albums are removed, or via `ALBUM_PLACES`
/// without re-reading `HEAD`) before falling back.
fn decade_covers(
    conn: &rusqlite::Connection,
    seen: &Seen,
    counts: Vec<(i64, u64)>,
    covers: &[String; 2],
    fast_base: Option<&[String; 2]>,
) -> rusqlite::Result<Vec<DecadeRecord>> {
    let hidden: Option<HashSet<String>> = if fast_base.is_some() && seen.is_few_removed() {
        Some(
            seen.rows(conn, sql::VIEW_HIDDEN_ALBUM_IDS.text(), &[], |row| {
                row.get::<_, String>(0)
            })?
            .into_iter()
            .collect(),
        )
    } else {
        None
    };
    let mut decades = Vec::with_capacity(counts.len());
    for (decade, album_count) in counts {
        let span = [
            Value::Integer(decade),
            Value::Integer(decade.saturating_add(10)),
        ];
        let mut cover_album_id = None;
        for (slot, text) in covers.iter().enumerate() {
            if cover_album_id.is_some() {
                break;
            }
            if let Some(base) = fast_base {
                let candidate =
                    rows(conn, &base[slot], &span, |row| row.get::<_, String>(0))?.pop();
                match candidate {
                    None => continue,
                    Some(id) => {
                        let visible = match &hidden {
                            Some(set) => !set.contains(&id),
                            None => {
                                let places = album_places_known_on_conn(
                                    conn,
                                    seen,
                                    std::slice::from_ref(&id),
                                )?;
                                places.get(&id) == Some(&LibraryPlace::Yours)
                            }
                        };
                        if visible {
                            cover_album_id = Some(id);
                            continue;
                        }
                    }
                }
            }
            cover_album_id = seen
                .rows(conn, text, &span, |row| row.get::<_, String>(0))?
                .pop();
        }
        decades.push(DecadeRecord {
            decade,
            album_count,
            cover_album_id,
        });
    }
    Ok(decades)
}

/// Fast-path mark-driven subtraction from cached `Everything` tallies for
/// whole-mode users with small single-track removal counts (`<= 500` marks).
fn small_song_delta_tallies(
    conn: &Connection,
    seen: &Seen,
    memo: &CatalogMemo,
    memo_name: &'static str,
    base_sql: fn(ViewTally) -> String,
    delta_sql: fn(ViewSongDelta) -> String,
    read_row: fn(&rusqlite::Row<'_>) -> rusqlite::Result<Tally>,
) -> rusqlite::Result<Option<Vec<Tally>>> {
    if seen.song_totals() != (ViewTally::WalkSongs, false) || !seen.uses_small_song_delta(conn)? {
        return Ok(None);
    }
    let revision = match seen.revision() {
        Some(rev) => rev,
        None => scalar(conn, base_sql::CATALOG_REVISION.text(), &[])?,
    };
    let key = seen.remembered_as(seen.rule(), memo_name);
    if let Some(ref k) = key
        && let Some(cached) = memo.recall_tallies(revision, k)
    {
        return Ok(Some(cached));
    }
    let all = seen.tallies_on_conn(
        conn,
        memo,
        (ViewTally::Everything, false),
        memo_name,
        base_sql,
        read_row,
    )?;
    let delta = delta_sql(ViewSongDelta::RemovedSongs);
    let lost = seen.rows(conn, &delta, &[], read_row)?;
    let result = subtract_tallies(all, lost);
    if let Some(k) = key {
        memo.keep_tallies(revision, k, result.clone());
    }
    Ok(Some(result))
}
