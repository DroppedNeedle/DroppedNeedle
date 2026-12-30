//! Player album, artist, play-history, metadata-id reads on [`LocalCatalog`]
//! and paged [`ShuffleSeeds`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::holdings::sql::Keep;
use rusqlite::types::Value;

use crate::local::sql;
use crate::local::sqlite::like_pattern;
use crate::local::store::{LocalCatalog, count, first, rows, unsigned};
use crate::local::stores::{ArtistRecord, StoreError};
use crate::local::view::apps::{hidden_songs_on_conn, keep_by_album};
use crate::local::view::{LibraryView, Seen};

use super::models::{
    AlbumArtistCredit, AlbumIds, AlbumOrder, AlbumQuery, ArtistTracks, DiscTotals, ItemKind,
    PlayStat, PlayedValues, PlayerAlbum, PlayerIds, TrackQuery, tagged_song_count,
};
use super::query::{
    Agreement, HistoryRead, Paging, album_filters, album_query_is_open, first_text, id_values,
    joined, maybe_text, player_album_row, text,
};

/// Player album, artist and history reads.
impl LocalCatalog {
    /// The albums among `ids` that `view` keeps, in no particular order, with
    /// song counts trimmed to what `person` sees on albums of theirs. An album
    /// opened by id passes `view = LibraryView::everything()` and `person = caller`.
    pub async fn albums_by_ids(
        &self,
        view: &LibraryView,
        person: &LibraryView,
        ids: &[String],
    ) -> Result<Vec<PlayerAlbum>, StoreError> {
        Ok(self
            .albums_in(view, person, ids)
            .await?
            .into_values()
            .collect())
    }

    /// The albums among `ids` that `view` keeps, each with the songs `person`
    /// has of it.
    pub(in crate::local) async fn albums_in(
        &self,
        view: &LibraryView,
        person: &LibraryView,
        ids: &[String],
    ) -> Result<HashMap<String, PlayerAlbum>, StoreError> {
        let mut out = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            let values = id_values(chunk);
            let (view, person) = (view.clone(), person.clone());
            let albums = self
                .read("player.albums", move |conn| {
                    let seen = Seen::rule_in(conn, &view)?;
                    let mut albums = rows(
                        conn,
                        &sql::player_albums_in(ListLen::new(values.len())),
                        &values,
                        player_album_row,
                    )?;
                    keep_by_album(conn, &seen, &mut albums, |album| &album.record.id)?;
                    let ids: Vec<String> =
                        albums.iter().map(|album| album.record.id.clone()).collect();
                    let hidden = hidden_songs_on_conn(conn, &person, &ids)?;
                    for album in &mut albums {
                        let record = &mut album.record;
                        if let Some(songs) = hidden.get(&record.id) {
                            record.track_count =
                                record.track_count.saturating_sub(unsigned(songs.tracks));
                            record.total_duration_seconds =
                                (record.total_duration_seconds - songs.seconds).max(0.0);
                            record.total_size_bytes =
                                (record.total_size_bytes - songs.bytes).max(0);
                        }
                    }
                    Ok(albums)
                })
                .await?;
            out.extend(
                albums
                    .into_iter()
                    .map(|album| (album.record.id.clone(), album)),
            );
        }
        Ok(out)
    }

    /// The listener's played albums as a JSON list, and how many there
    /// are, when `query` filters by them: one read per request, for the
    /// page and its total.
    async fn played_albums(&self, query: &AlbumQuery) -> Result<Option<(String, u64)>, StoreError> {
        if query.played.is_none() {
            return Ok(None);
        }
        let listener = text(query.listener.as_deref().unwrap_or_default());
        let ids = self
            .ids(
                "player.albums.played",
                sql::PLAYER_PLAYED_ALBUMS.text().to_owned(),
                vec![listener],
            )
            .await?;
        let json = serde_json::to_string(&ids)
            .map_err(|error| StoreError::Internal(format!("played albums: {error}")))?;
        Ok(Some((json, ids.len() as u64)))
    }

    /// One page of the albums `view` keeps, `played` being what
    /// [`Self::played_albums`] read, with the view as the page read it.
    async fn album_page_in(
        &self,
        view: &LibraryView,
        query: &AlbumQuery,
        played: Option<&str>,
        order: AlbumOrder,
        limit: u64,
        offset: u64,
    ) -> Result<(Vec<PlayerAlbum>, Seen), StoreError> {
        let filters = album_filters(query, played)?;
        let (ids, seen) = match order.paging() {
            Paging::History(key, descending) => {
                let shape = filters.shape;
                let listener = text(query.listener.as_deref().unwrap_or_default());
                let read = HistoryRead {
                    played: Arc::new(move |keep| {
                        sql::player_albums_played(shape, key, descending, keep)
                    }),
                    unplayed: Arc::new(move |keep| {
                        sql::player_albums_unplayed(shape, descending, false, keep)
                    }),
                    unplayed_listed: Arc::new(move |keep| {
                        sql::player_albums_unplayed(shape, descending, true, keep)
                    }),
                    played_count: Arc::new(move |keep| {
                        sql::player_albums_played_count(shape, keep)
                    }),
                    unplayed_count: Arc::new(move |keep| {
                        sql::player_albums_unplayed_count(shape, keep)
                    }),
                    played_ids: sql::PLAYER_ALBUM_PLAYED_IDS,
                    values: vec![listener.clone()],
                    ids: vec![listener],
                    filters: filters.values,
                };
                self.history_page(view, read, descending, limit, offset)
                    .await?
            }
            Paging::Catalog(sequence, seed) => {
                let seed: Vec<Value> = seed
                    .map(|seed| sql::shuffle_values(seed).to_vec())
                    .unwrap_or_default();
                let shape = filters.shape;
                self.kept_ids(
                    "player.albums.page",
                    view,
                    move |seen| sql::player_album_page(shape, sequence, seen.keep()),
                    joined(&[&seed, &filters.values, &[count(limit), count(offset)]]),
                )
                .await?
            }
        };
        let mut by_id = self
            .albums_in(&LibraryView::everything(), view, &ids)
            .await?;
        Ok((ids.iter().filter_map(|id| by_id.remove(id)).collect(), seen))
    }

    /// The browseable album total `view` keeps. Everyone's is remembered
    /// at one catalog revision: counting it probes every album, and the
    /// open album list asks for it on every page. A narrowed view's is the
    /// library page's total, the number its list shows.
    async fn open_album_total(&self, view: &LibraryView, seen: &Seen) -> Result<u64, StoreError> {
        if !seen.is_everything() {
            return Ok(self.stats(view).await?.total_albums);
        }
        let filters = album_filters(&AlbumQuery::default(), None)?;
        self.remembered(
            "player.albums.count",
            seen,
            "player.albums.open".to_owned(),
            sql::player_album_count(filters.shape, Keep::Everything),
            filters.values,
        )
        .await
    }

    /// The count `text` answers over `values` for `seen`, remembered under
    /// `key` at one catalog revision, so a list's later pages reuse its
    /// first page's count. The store keeps at most 256 totals per revision.
    pub(super) async fn remembered(
        &self,
        name: &'static str,
        seen: &Seen,
        key: String,
        text: String,
        values: Vec<Value>,
    ) -> Result<u64, StoreError> {
        let seen = seen.clone();
        let counted = self
            .totals(key, name, move |conn| {
                Ok(vec![unsigned(seen.scalar(conn, &text, &values)?)])
            })
            .await?;
        Ok(counted.first().copied().unwrap_or(0))
    }

    /// One page of the albums `view` keeps (each holding at least one
    /// streamable track), plus the match total.
    pub async fn albums(
        &self,
        view: &LibraryView,
        query: &AlbumQuery,
        order: AlbumOrder,
        limit: u64,
        offset: u64,
    ) -> Result<(Vec<PlayerAlbum>, u64), StoreError> {
        if let Some(fav_user) = query.favorites_of.as_deref() {
            let (albums, total) = self
                .favorite_player_albums(view, fav_user, query, order, limit, offset, true)
                .await?;
            return Ok((albums, total.unwrap_or(0)));
        }
        let played = self.played_albums(query).await?;
        let json = played.as_ref().map(|(json, _)| json.as_str());
        let (albums, seen) = self
            .album_page_in(view, query, json, order, limit, offset)
            .await?;
        let unfiltered = AlbumQuery {
            played: None,
            ..query.clone()
        };
        let total = if album_query_is_open(query) {
            self.open_album_total(view, &seen).await?
        } else if let (Some(wanted), Some((_, count))) = (query.played, &played)
            && album_query_is_open(&unfiltered)
            && seen.is_everything()
        {
            // Every played album has a streamable track, so the rest of
            // the open total is unplayed.
            if wanted {
                *count
            } else {
                self.open_album_total(view, &seen)
                    .await?
                    .saturating_sub(*count)
            }
        } else if json.is_some() {
            // Plays do not move the catalog revision, so a played filter
            // is counted every time.
            let filters = album_filters(query, json)?;
            self.seen_count(
                "player.albums.count",
                &seen,
                sql::player_album_count(filters.shape, seen.keep()),
                filters.values,
            )
            .await?
        } else {
            let filters = album_filters(query, None)?;
            let text = sql::player_album_count(filters.shape, seen.keep());
            let base_key = format!("player.albums {:?} {:?}", filters.shape, filters.values);
            if let Some(key) = seen.remembered_as(seen.rule(), &base_key) {
                self.remembered("player.albums.count", &seen, key, text, filters.values)
                    .await?
            } else {
                self.seen_count("player.albums.count", &seen, text, filters.values)
                    .await?
            }
        };
        Ok((albums, total))
    }

    /// One page of the albums `view` keeps without the total.
    pub async fn album_page(
        &self,
        view: &LibraryView,
        query: &AlbumQuery,
        order: AlbumOrder,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<PlayerAlbum>, StoreError> {
        if let Some(fav_user) = query.favorites_of.as_deref() {
            let (albums, _) = self
                .favorite_player_albums(view, fav_user, query, order, limit, offset, false)
                .await?;
            return Ok(albums);
        }
        let played = self.played_albums(query).await?;
        let json = played.as_ref().map(|(json, _)| json.as_str());
        Ok(self
            .album_page_in(view, query, json, order, limit, offset)
            .await?
            .0)
    }

    /// One page of the album artists `view` keeps without the total: name
    /// order, or insertion order when `natural` (the search3 empty-query
    /// sync, stable while a scan adds artists). `q` narrows by folded name
    /// substring.
    pub async fn album_artist_page(
        &self,
        view: &LibraryView,
        q: Option<&str>,
        natural: bool,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<ArtistRecord>, StoreError> {
        let pattern = maybe_text(q.map(like_pattern));
        let (ids, seen) = self
            .kept_ids(
                "player.album_artists",
                view,
                move |seen| sql::player_album_artist_page(natural, seen.mine_rule()),
                vec![pattern.clone(), pattern, count(limit), count(offset)],
            )
            .await?;
        self.hydrate_artists(&seen, &ids).await
    }

    /// Which of `ids` exist, for one kind (`artist`, `album`, `track`).
    pub async fn existing(
        &self,
        kind: &str,
        ids: &[String],
    ) -> Result<HashSet<String>, StoreError> {
        let Some(kind) = ItemKind::named(kind) else {
            return Ok(HashSet::new());
        };
        let mut out = HashSet::new();
        for chunk in ids.chunks(500) {
            out.extend(
                self.ids(
                    "player.existing",
                    sql::player_existing(kind, ListLen::new(chunk.len())),
                    id_values(chunk),
                )
                .await?,
            );
        }
        Ok(out)
    }

    /// Album ids from the user's play history that `view` keeps: most
    /// recent first, or most played first when `frequent`. An album with no
    /// streamable track left is not listed.
    pub async fn history_albums(
        &self,
        view: &LibraryView,
        user_id: &str,
        frequent: bool,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<String>, StoreError> {
        let values = vec![text(user_id), text(user_id), count(limit), count(offset)];
        let statement = move |seen: &Seen| sql::player_history_albums(frequent, seen.keep());
        let (ids, _) = self
            .kept_ids("player.history_albums", view, statement, values)
            .await?;
        Ok(ids)
    }

    /// The listener's [`PlayedValues`] for some ids of one kind (`album`,
    /// `track`). An item with a play count of 0 is absent.
    pub async fn played_values(
        &self,
        user_id: &str,
        kind: &str,
        ids: &[String],
    ) -> Result<HashMap<String, PlayedValues>, StoreError> {
        let album = match ItemKind::named(kind) {
            Some(ItemKind::Track) => false,
            Some(ItemKind::Album) => true,
            _ => return Ok(HashMap::new()),
        };
        let mut out = HashMap::new();
        for chunk in ids.chunks(250) {
            let len = ListLen::new(chunk.len());
            let half = joined(&[&[text(user_id)], &id_values(chunk)]);
            let (statement, values) = if album {
                (sql::player_album_values(len), half)
            } else {
                (sql::player_track_values(len), joined(&[&half, &half]))
            };
            let values = self
                .read("player.played_values", move |conn| {
                    rows(conn, &statement, &values, |row| {
                        let plays: i64 = row.get("plays")?;
                        let last: Option<i64> = row.get("played_at")?;
                        let played = if album { row.get("played")? } else { plays > 0 };
                        Ok((
                            row.get::<_, String>("id")?,
                            PlayedValues {
                                plays: unsigned(plays),
                                last_played: last.map(|at| at as f64),
                                played,
                            },
                        ))
                    })
                })
                .await?;
            out.extend(values);
        }
        Ok(out)
    }

    /// The user's play counts and last plays for some ids of one kind
    /// (`artist`, `album`, `track`).
    pub async fn play_stats(
        &self,
        user_id: &str,
        kind: &str,
        ids: &[String],
    ) -> Result<HashMap<String, PlayStat>, StoreError> {
        let Some(kind) = ItemKind::named(kind) else {
            return Ok(HashMap::new());
        };
        let mut out = HashMap::new();
        for chunk in ids.chunks(500) {
            let statement = sql::player_play_stats(kind, ListLen::new(chunk.len()));
            // An album's plays are read in two parts, each with its own
            // listener and ids.
            let half = joined(&[&[text(user_id)], &id_values(chunk)]);
            let values = if kind == ItemKind::Album {
                joined(&[&half, &half])
            } else {
                half
            };
            let stats = self
                .read("player.play_stats", move |conn| {
                    rows(conn, &statement, &values, |row| {
                        let plays: i64 = row.get("plays")?;
                        Ok((
                            row.get::<_, String>("id")?,
                            (unsigned(plays), row.get::<_, Option<f64>>("last_played")?),
                        ))
                    })
                })
                .await?;
            out.extend(stats);
        }
        Ok(out)
    }

    /// The MusicBrainz ids player apps are sent for some albums and
    /// artists: the match row's, else the one their files' tags agree
    /// on. An album's tags are its indexed tracks'; an artist's are the ids
    /// its track and album credits took from their files, which the scan
    /// keeps only where a file pairs artist names and ids one for one, so a
    /// tag holding several ids for one artist row gives none. A value that
    /// is not one well-formed MBID is skipped. Tag ids are for player
    /// answers only, never identity or matching.
    pub async fn player_ids(
        &self,
        album_ids: &[String],
        artist_ids: &[String],
    ) -> Result<PlayerIds, StoreError> {
        type AlbumIdRow = (
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let mut out = PlayerIds::default();
        for chunk in album_ids.chunks(500) {
            let values = id_values(chunk);
            let found: Vec<AlbumIdRow> = self
                .read("player.player_ids", move |conn| {
                    rows(
                        conn,
                        &sql::player_album_ids(ListLen::new(values.len())),
                        &values,
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                            ))
                        },
                    )
                })
                .await?;
            let (mut releases, mut groups) = (Agreement::default(), Agreement::default());
            for (id, release, group, tag_release, tag_group) in found {
                if group.is_some() {
                    out.albums.insert(
                        id,
                        AlbumIds {
                            matched: true,
                            release_mbid: release,
                            release_group_mbid: group,
                        },
                    );
                } else {
                    releases.note(&id, tag_release.as_deref());
                    groups.note(&id, tag_group.as_deref());
                }
            }
            for id in chunk {
                let (release, group) = (releases.agreed(id), groups.agreed(id));
                if release.is_some() || group.is_some() {
                    out.albums.insert(
                        id.clone(),
                        AlbumIds {
                            matched: false,
                            release_mbid: release,
                            release_group_mbid: group,
                        },
                    );
                }
            }
        }
        for chunk in artist_ids.chunks(500) {
            let values = id_values(chunk);
            let matched: Vec<(String, String)> = self
                .read("player.player_ids", move |conn| {
                    rows(
                        conn,
                        &sql::player_artist_ids(ListLen::new(values.len())),
                        &values,
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                })
                .await?;
            out.artists.extend(matched);
            let unmatched: Vec<String> = chunk
                .iter()
                .filter(|id| !out.artists.contains_key(*id))
                .cloned()
                .collect();
            if unmatched.is_empty() {
                continue;
            }
            let values = joined(&[&id_values(&unmatched), &id_values(&unmatched)]);
            let len = ListLen::new(unmatched.len());
            let tagged: Vec<(String, String)> = self
                .read("player.player_ids", move |conn| {
                    rows(conn, &sql::artist_tag_ids(len), &values, |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                })
                .await?;
            let mut tags = Agreement::default();
            for (id, value) in &tagged {
                tags.note(id, Some(value));
            }
            for id in unmatched {
                if let Some(mbid) = tags.agreed(&id) {
                    out.artists.insert(id, mbid);
                }
            }
        }
        Ok(out)
    }

    /// The songs each of `album_ids` should have by its files' tags, as
    /// [`tagged_song_count`] counts them; an album it cannot count is
    /// absent.
    pub async fn tagged_song_counts(
        &self,
        album_ids: &[String],
    ) -> Result<HashMap<String, u32>, StoreError> {
        let mut discs: HashMap<String, Vec<DiscTotals>> = HashMap::new();
        for chunk in album_ids.chunks(500) {
            let values = id_values(chunk);
            let found: Vec<(String, DiscTotals)> = self
                .read("player.tagged_song_counts", move |conn| {
                    rows(
                        conn,
                        &sql::player_album_disc_totals(ListLen::new(values.len())),
                        &values,
                        |row| {
                            let count = |index| {
                                row.get::<_, Option<i64>>(index).map(|value| {
                                    value
                                        .and_then(|value| u32::try_from(value).ok())
                                        .filter(|value| *value > 0)
                                })
                            };
                            Ok((
                                row.get(0)?,
                                DiscTotals {
                                    disc: u32::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                                    total_tracks: count(2)?,
                                    total_discs: count(3)?,
                                },
                            ))
                        },
                    )
                })
                .await?;
            for (id, totals) in found {
                discs.entry(id).or_default().push(totals);
            }
        }
        Ok(discs
            .into_iter()
            .filter_map(|(id, discs)| Some((id, tagged_song_count(&discs)?)))
            .collect())
    }

    /// The id an album, artist or track (`kind`) has now: `id` itself while
    /// it is live, else the live one a merge or an alias of any kind points
    /// it at. `None` for an album or artist nothing live holds; a track
    /// answers its own id then, so reads test its availability as usual.
    /// One indexed read.
    pub async fn current_id(&self, kind: &str, id: &str) -> Result<Option<String>, StoreError> {
        match ItemKind::named(kind) {
            Some(ItemKind::Album) => self.current_album(id).await,
            Some(ItemKind::Artist) => self.current_artist(id).await,
            Some(ItemKind::Track) => {
                let values = vec![text(id)];
                self.read("library.lookups.direct", move |conn| {
                    first(conn, sql::CURRENT_TRACK_ID.text(), &values, first_text)
                })
                .await
            }
            None => Ok(None),
        }
    }

    /// [`Self::current_id`] for several ids of one `kind` in one read per
    /// chunk. Ids that resolve to nothing are absent from the returned map.
    pub async fn current_ids(
        &self,
        kind: &str,
        ids: &[String],
    ) -> Result<HashMap<String, String>, StoreError> {
        let Some(item_kind) = ItemKind::named(kind) else {
            return Ok(HashMap::new());
        };
        let mut unique = ids.to_vec();
        unique.sort();
        unique.dedup();
        if unique.is_empty() {
            return Ok(HashMap::new());
        }
        let mut out = HashMap::with_capacity(unique.len());
        let statement = match item_kind {
            ItemKind::Album => {
                for chunk in unique.chunks(500) {
                    let values = id_values(chunk);
                    let found: Vec<(String, Option<String>)> = self
                        .read("library.lookups.direct", move |conn| {
                            rows(
                                conn,
                                &sql::current_albums(ListLen::new(values.len())),
                                &values,
                                |row| Ok((row.get(0)?, row.get(1)?)),
                            )
                        })
                        .await?;
                    for (asked, resolved) in found {
                        if let Some(resolved) = resolved {
                            out.insert(asked, resolved);
                        }
                    }
                }
                return Ok(out);
            }
            ItemKind::Artist => sql::CURRENT_ARTIST.text(),
            ItemKind::Track => sql::CURRENT_TRACK_ID.text(),
        };
        for chunk in unique.chunks(500) {
            let chunk = chunk.to_vec();
            let found: Vec<(String, String)> = self
                .read("library.lookups.direct", move |conn| {
                    let mut stmt = conn.prepare_cached(statement)?;
                    let mut resolved = Vec::with_capacity(chunk.len());
                    for id in chunk {
                        let mut found_rows = stmt.query([id.as_str()])?;
                        if let Some(row) = found_rows.next()? {
                            resolved.push((id, row.get(0)?));
                        }
                    }
                    Ok(resolved)
                })
                .await?;
            out.extend(found);
        }
        Ok(out)
    }

    /// Every year at least one album `view` keeps has, ascending.
    pub async fn album_years(&self, view: &LibraryView) -> Result<Vec<i64>, StoreError> {
        let view = view.clone();
        self.read("player.album_years", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            seen.rows(
                conn,
                &crate::local::view::sql::player_album_years(seen.keep()),
                &[],
                |row| row.get(0),
            )
        })
        .await
    }

    /// For some artist ids, the summed length in seconds and the number of
    /// the streamable tracks crediting each one as track artist or album
    /// artist, each track once. An artist with no such track is absent.
    pub async fn artist_durations(&self, ids: &[String]) -> Result<ArtistTracks, StoreError> {
        let mut out = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            let len = ListLen::new(chunk.len());
            let chunk_values = id_values(chunk);
            let values = joined(&[&chunk_values, &chunk_values, &chunk_values]);
            let found: Vec<(String, f64, i64)> = self
                .read("player.artist_durations", move |conn| {
                    rows(conn, &sql::player_artist_durations(len), &values, |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })
                })
                .await?;
            out.extend(
                found
                    .into_iter()
                    .map(|(id, seconds, count)| (id, (seconds, unsigned(count)))),
            );
        }
        Ok(out)
    }

    /// Live album-artist credits for `album_ids`, keyed by local album id,
    /// deduplicated per `(album_id, artist_id)` while preserving first-seen
    /// position order. Albums with no `local_album_artists` rows are absent.
    pub async fn album_artist_credits(
        &self,
        album_ids: &[String],
    ) -> Result<HashMap<String, Vec<AlbumArtistCredit>>, StoreError> {
        if album_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut unique = album_ids.to_vec();
        unique.sort();
        unique.dedup();
        let mut out: HashMap<String, Vec<AlbumArtistCredit>> = HashMap::with_capacity(unique.len());
        for chunk in unique.chunks(500) {
            let len = ListLen::new(chunk.len());
            let values = id_values(chunk);
            let found = self
                .read("player.album_artist_credits", move |conn| {
                    rows(
                        conn,
                        &sql::album_artist_credits(len),
                        &values,
                        sql::AlbumArtistCreditRow::read,
                    )
                })
                .await?;
            for row in found {
                let list = out.entry(row.album_id).or_default();
                if !list
                    .iter()
                    .any(|existing| existing.artist_id == row.artist_id)
                {
                    list.push(AlbumArtistCredit {
                        artist_id: row.artist_id,
                        name: row.name,
                        artist_mbid: row.artist_mbid,
                    });
                }
            }
        }
        Ok(out)
    }
}

/// Seeds for paged random lists, one per caller, kind and filter. The first
/// page (offset 0) draws a new seed and later pages reuse it, so a client
/// paging through "random" sees one shuffle with no repeats or gaps, and a
/// random track list never reshuffles a random album list. Seeds idle for
/// an hour are dropped once the map grows.
#[derive(Debug, Default)]
pub struct ShuffleSeeds {
    pub(super) seeds: Mutex<HashMap<SeedKey, (u32, std::time::Instant)>>,
}

/// Caller, list kind (`track`/`album`) and a hash of the filter.
type SeedKey = (String, &'static str, u64);

impl ShuffleSeeds {
    /// Most lists remembered; past this the idle ones go, then the oldest.
    pub(super) const CAP: usize = 1024;
    /// Idle time after which a seed may be pruned.
    const IDLE: std::time::Duration = std::time::Duration::from_secs(3600);

    /// The seed for a random track list at `offset`.
    pub fn tracks(&self, caller: &str, query: &TrackQuery, offset: u64) -> u32 {
        self.seed(caller, "track", &format!("{query:?}"), offset)
    }

    /// The seed for a random album list at `offset`.
    pub fn albums(&self, caller: &str, query: &AlbumQuery, offset: u64) -> u32 {
        self.seed(caller, "album", &format!("{query:?}"), offset)
    }

    /// The seed for a random artist list at `offset`.
    pub fn artists(&self, caller: &str, filter: &str, offset: u64) -> u32 {
        self.seed(caller, "artist", filter, offset)
    }

    fn seed(&self, caller: &str, kind: &'static str, filter: &str, offset: u64) -> u32 {
        use std::hash::{Hash as _, Hasher as _};

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        filter.hash(&mut hasher);
        let key = (caller.to_owned(), kind, hasher.finish());
        let now = std::time::Instant::now();
        let mut seeds = self
            .seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !seeds.contains_key(&key) && seeds.len() >= Self::CAP {
            seeds.retain(|_, (_, used)| now.duration_since(*used) < Self::IDLE);
            while seeds.len() >= Self::CAP {
                let oldest = seeds
                    .iter()
                    .min_by_key(|(_, (_, used))| *used)
                    .map(|(key, _)| key.clone());
                match oldest {
                    Some(oldest) => seeds.remove(&oldest),
                    None => break,
                };
            }
        }
        let fresh = || uuid::Uuid::new_v4().as_u128() as u32;
        let entry = seeds.entry(key).or_insert_with(|| (fresh(), now));
        if offset == 0 {
            entry.0 = fresh();
        }
        entry.1 = now;
        entry.0
    }
}
