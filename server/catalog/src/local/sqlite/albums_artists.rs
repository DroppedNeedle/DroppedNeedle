//! SQLite reads for album and artist lists, letters, lookups, copies, and
//! artist count hydration on [`LocalCatalog`].

use std::collections::HashMap;

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::types::Value;

use crate::local::rules::albums::eval::smart_album_letters_on_conn;
use crate::local::rules::albums::list::list_smart_albums_on_conn;
use crate::local::rules::artists::eval::{
    list_smart_artists_on_conn, smart_artist_letters_on_conn,
};
use crate::local::sql;
use crate::local::sql::ArtistWalk;
use crate::local::store::{
    Credits, LocalCatalog, album_row, artist_row, count, first, rows, scalar, texts, track_row,
    unsigned,
};
use crate::local::stores::{
    After, AlbumFilter, AlbumPageState, AlbumRecord, AlbumSort, ArtistBounds, ArtistKeyedListing,
    ArtistListing, ArtistRecord, ArtistScope, ArtistSort, KeyedPage, ManagementHoldRecord,
    StoreError, TrackRecord,
};
use crate::local::view::sql as view_sql;
use crate::local::view::{LibraryView, Seen, cached_counted_on_conn};

use super::filters::{
    Start, album_filter_values, albums_by_id_on_conn, artist_bound_values, artist_totals_on_conn,
    favorites_value, first_total, key_of, letter_counts, name_filter, page_start_on_conn,
    split_page,
};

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
