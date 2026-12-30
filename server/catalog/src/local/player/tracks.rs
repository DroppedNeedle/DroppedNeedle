//! Player track queries, recording lookups, and play-history paging on
//! [`LocalCatalog`].

use std::collections::HashMap;
use std::sync::Arc;

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::types::Value;

use crate::local::sql;
use crate::local::sqlite::TextSearch;
use crate::local::store::{LocalCatalog, count, rows, scalar, unsigned};
use crate::local::stores::StoreError;
use crate::local::view::apps::keep_tracks;
use crate::local::view::tracks::sql::CheckpointOrder;
use crate::local::view::{LibraryView, Seen};

use super::models::{PlayerTrack, TrackKey, TrackOrder, TrackQuery, TrackSequence, TrackShape};
use super::query::{
    HistoryRead, Paging, first_text, id_values, joined, text, track_filters, track_query_is_open,
    track_row,
};

/// The interval of a deep natural page's checkpoints: a page at any offset
/// walks fewer keys than this before it starts.
const NATURAL_CHECKPOINT: u64 = 1000;

/// Player reads.
impl LocalCatalog {
    /// The ids `text` answers over `values`, in one read named `name`.
    pub(super) async fn ids(
        &self,
        name: &'static str,
        text: String,
        values: Vec<Value>,
    ) -> Result<Vec<String>, StoreError> {
        self.read(name, move |conn| rows(conn, &text, &values, first_text))
            .await
    }

    /// The count `text` answers over `values`, in one read named `name`.
    async fn counted(
        &self,
        name: &'static str,
        text: String,
        values: Vec<Value>,
    ) -> Result<u64, StoreError> {
        self.read(name, move |conn| scalar::<i64>(conn, &text, &values))
            .await
            .map(unsigned)
    }

    /// The identity of every live track, for matching an imported
    /// playlist.
    pub(crate) async fn track_identities(&self) -> Result<Vec<sql::ImportTrack>, StoreError> {
        self.read_long("player.track_identities", |conn| {
            conn.prepare_cached(sql::IMPORT_TRACKS.text())?
                .query_map([], sql::ImportTrack::read)?
                .collect::<rusqlite::Result<_>>()
        })
        .await
    }

    /// The streamable tracks on listed albums whose recording id is one of
    /// `recordings`, by album, disc and track: a song's copies in the
    /// library.
    pub async fn tracks_of_recordings(
        &self,
        view: &LibraryView,
        recordings: &[String],
    ) -> Result<Vec<PlayerTrack>, StoreError> {
        let mut ids: Vec<String> = recordings
            .iter()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty())
            .collect();
        ids.sort();
        ids.dedup();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let len = ListLen::new(ids.len());
        let values: Vec<Value> = std::iter::repeat_n(id_values(&ids), 3).flatten().collect();
        let view = view.clone();
        self.read("player.tracks_of_recordings", move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            let text = sql::player_tracks_of_recordings(len, seen.keep());
            seen.rows(conn, &text, &values, track_row)
        })
        .await
    }

    /// The tracks among `ids` that `view` keeps, in no particular order;
    /// unknown or unstreamable ids are absent. A track opened by id reads
    /// [`LibraryView::everything`].
    pub async fn tracks_by_ids(
        &self,
        view: &LibraryView,
        ids: &[String],
    ) -> Result<Vec<PlayerTrack>, StoreError> {
        Ok(self.tracks_in(view, ids).await?.into_values().collect())
    }

    async fn tracks_in(
        &self,
        view: &LibraryView,
        ids: &[String],
    ) -> Result<HashMap<String, PlayerTrack>, StoreError> {
        let mut out = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            let values = id_values(chunk);
            let view = view.clone();
            let tracks = self
                .read("player.tracks_in", move |conn| {
                    let seen = Seen::rule_in(conn, &view)?;
                    let mut tracks = rows(
                        conn,
                        &sql::player_tracks_in(ListLen::new(values.len())),
                        &values,
                        track_row,
                    )?;
                    keep_tracks(
                        conn,
                        &seen,
                        &mut tracks,
                        |track| &track.album_id,
                        |track| &track.id,
                    )?;
                    Ok(tracks)
                })
                .await?;
            out.extend(tracks.into_iter().map(|track| (track.id.clone(), track)));
        }
        Ok(out)
    }

    /// The rich rows for `ids` of a page already read, in `ids` order.
    pub(in crate::local) async fn hydrate_tracks(
        &self,
        ids: &[String],
    ) -> Result<Vec<PlayerTrack>, StoreError> {
        let mut by_id = self.tracks_in(&LibraryView::everything(), ids).await?;
        Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
    }

    /// One page of the tracks `view` keeps plus the match total.
    pub async fn tracks(
        &self,
        view: &LibraryView,
        query: &TrackQuery,
        order: TrackOrder,
        limit: u64,
        offset: u64,
    ) -> Result<(Vec<PlayerTrack>, u64), StoreError> {
        if let Some(fav_user) = query.favorites_of.as_deref() {
            let (tracks, total) = self
                .favorite_player_tracks(view, fav_user, query, order, limit, offset, true)
                .await?;
            return Ok((tracks, total.unwrap_or(0)));
        }
        let played = self.played_tracks(query).await?;
        let played = played.as_deref();
        let Some((ids, seen)) = self
            .track_ids(view, query, played, order, limit, offset)
            .await?
        else {
            return Ok((Vec::new(), 0));
        };
        let tracks = self.hydrate_tracks(&ids).await?;
        Ok((tracks, self.track_total(view, &seen, query, played).await?))
    }

    /// One page of the tracks `view` keeps without the total, for callers
    /// that never show it (counting a text search costs more than the
    /// page).
    pub async fn track_page(
        &self,
        view: &LibraryView,
        query: &TrackQuery,
        order: TrackOrder,
        limit: u64,
        offset: u64,
    ) -> Result<Vec<PlayerTrack>, StoreError> {
        if let Some(fav_user) = query.favorites_of.as_deref() {
            let (tracks, _) = self
                .favorite_player_tracks(view, fav_user, query, order, limit, offset, false)
                .await?;
            return Ok(tracks);
        }
        let played = self.played_tracks(query).await?;
        match self
            .track_ids(view, query, played.as_deref(), order, limit, offset)
            .await?
        {
            Some((ids, _)) => self.hydrate_tracks(&ids).await,
            None => Ok(Vec::new()),
        }
    }

    /// The listener's played tracks as a JSON list, when `query` filters by
    /// them: one read per request, for the page and its total.
    async fn played_tracks(&self, query: &TrackQuery) -> Result<Option<String>, StoreError> {
        if query.played.is_none() {
            return Ok(None);
        }
        let listener = text(query.listener.as_deref().unwrap_or_default());
        let ids = self
            .ids(
                "player.tracks.played",
                sql::PLAYER_PLAYED_TRACKS.text().to_owned(),
                vec![listener; 3],
            )
            .await?;
        serde_json::to_string(&ids)
            .map(Some)
            .map_err(|error| StoreError::Internal(format!("played tracks: {error}")))
    }

    /// One page of the ids of the tracks `view` keeps, in order, with the
    /// view as the page read it; `None` when the text search matches
    /// nothing at all (the miss oracle).
    pub(crate) async fn track_ids(
        &self,
        view: &LibraryView,
        query: &TrackQuery,
        played: Option<&str>,
        order: TrackOrder,
        limit: u64,
        offset: u64,
    ) -> Result<Option<(Vec<String>, Seen)>, StoreError> {
        // Miss oracle: a query no track text contains matches nothing,
        // whatever the other filters say.
        if let Some(search) = query.q.as_deref().and_then(TextSearch::parse) {
            let values = vec![Value::Text(search.fts)];
            let hit: bool = self
                .read("player.tracks.search", move |conn| {
                    scalar(conn, sql::TRACK_MISS.text(), &values)
                })
                .await?;
            if !hit {
                return Ok(None);
            }
        }
        let filters = track_filters(query, played)?;
        // One album's tracks open by its id: they keep every track, whoever
        // reads them, with no look at the reader's library.
        let everything = LibraryView::everything();
        let view = if filters.statements.key.album() {
            &everything
        } else {
            view
        };
        let page = [count(limit), count(offset)];
        match order.paging() {
            Paging::History(key, descending) => {
                let statements = filters.statements;
                let listener = text(query.listener.as_deref().unwrap_or_default());
                let read = HistoryRead {
                    played: Arc::new(move |keep| statements.played(key, descending, keep)),
                    unplayed: Arc::new(move |keep| statements.unplayed(descending, false, keep)),
                    unplayed_listed: Arc::new(move |keep| {
                        statements.unplayed(descending, true, keep)
                    }),
                    played_count: Arc::new(move |keep| statements.played_count(keep)),
                    unplayed_count: Arc::new(move |keep| statements.unplayed_count(keep)),
                    played_ids: sql::PLAYER_PLAYED_TRACKS,
                    values: vec![listener.clone(); 2],
                    ids: vec![listener; 3],
                    filters: filters.values,
                };
                self.history_page(view, read, descending, limit, offset)
                    .await
                    .map(Some)
            }
            Paging::Catalog(sequence, seed) => {
                let statements = filters.statements;
                let open = statements.shape == TrackShape::OPEN && statements.key == TrackKey::Open;
                if open
                    && sequence == TrackSequence::Random
                    && offset == 0
                    && let Some(found) = self.drawn_tracks(view, limit).await?
                {
                    return Ok(Some(found));
                }
                let seed: Vec<Value> = seed
                    .map(|seed| sql::track_shuffle_values(seed).to_vec())
                    .unwrap_or_default();
                let statement = move |seen: &Seen| statements.page(sequence, seen.keep());
                let values = joined(&[&seed, &filters.values, &page]);
                // A deep page in insertion or title order starts from a
                // checkpoint.
                let order = match sequence {
                    TrackSequence::Natural => Some(CheckpointOrder::Natural),
                    TrackSequence::Title => Some(CheckpointOrder::Title),
                    _ => None,
                };
                if let Some(order) = order.filter(|_| open && offset >= NATURAL_CHECKPOINT) {
                    return self
                        .view_page_from(
                            view,
                            order,
                            limit,
                            offset,
                            NATURAL_CHECKPOINT,
                            statement,
                            values,
                        )
                        .await
                        .map(Some);
                }
                self.kept_ids("player.tracks", view, statement, values)
                    .await
                    .map(Some)
            }
        }
    }

    /// How many of the tracks `seen` keeps match `query`.
    async fn track_total(
        &self,
        view: &LibraryView,
        seen: &Seen,
        query: &TrackQuery,
        played: Option<&str>,
    ) -> Result<u64, StoreError> {
        let open = track_query_is_open(query);
        if !open || (!seen.is_everything() && played.is_some()) {
            let filters = track_filters(query, played)?;
            let statements = &filters.statements;
            let text = statements.count(seen.keep());
            // Plays do not move the catalog revision, so a played filter
            // is counted every time.
            if played.is_some() {
                return self
                    .seen_count("player.tracks.count", seen, text, filters.values)
                    .await;
            }
            let base_key = format!(
                "player.tracks {:?} {:?} {:?}",
                statements.shape, statements.key, filters.values,
            );
            let Some(key) = seen.remembered_as(seen.rule(), &base_key) else {
                return self
                    .seen_count("player.tracks.count", seen, text, filters.values)
                    .await;
            };
            return self
                .remembered("player.tracks.count", seen, key, text, filters.values)
                .await;
        }
        if !seen.is_everything() {
            // The library page's total: the same number its list shows.
            return Ok(self.stats(view).await?.total_tracks);
        }
        // Maintained exact count of indexed tracks (`catalog_track_format_stats`).
        let all = self
            .counted(
                "player.tracks.count",
                sql::TRACK_TOTAL.text().to_owned(),
                Vec::new(),
            )
            .await?;
        match (query.played, played) {
            // Counted from the listener's played tracks, not across the
            // library: one probe per played track.
            (Some(wanted), Some(played)) => {
                let played = self
                    .counted(
                        "player.tracks.count",
                        sql::PLAYER_LISTED_TRACK_COUNT.text().to_owned(),
                        vec![text(played)],
                    )
                    .await?;
                Ok(if wanted {
                    played
                } else {
                    all.saturating_sub(played)
                })
            }
            _ => Ok(all),
        }
    }

    /// The played ids of a play-history order as a JSON list.
    async fn played_list(&self, read: &HistoryRead) -> Result<Value, StoreError> {
        let ids = self
            .ids(
                "player.history_page.played",
                read.played_ids.text().to_owned(),
                read.ids.clone(),
            )
            .await?;
        serde_json::to_string(&ids)
            .map(Value::Text)
            .map_err(|error| StoreError::Internal(format!("played ids: {error}")))
    }

    /// One page of ids in a play-history order, in two reads and never one
    /// sort of the whole library: what the listener played, in the order
    /// of their plays, and everything else by id, read only when the page
    /// reaches it. Descending puts the played rows first, ascending last,
    /// as one sort with the never played at zero would. The page past the
    /// first half needs that half's size: known from a short page, counted
    /// only when the page starts beyond it, from the played ids read once
    /// for the count and the half after it.
    pub(super) async fn history_page(
        &self,
        view: &LibraryView,
        read: HistoryRead,
        descending: bool,
        limit: u64,
        offset: u64,
    ) -> Result<(Vec<String>, Seen), StoreError> {
        const NAME: &str = "player.history_page";
        const COUNT: &str = "player.history_page.count";
        let HistoryRead {
            played,
            unplayed,
            unplayed_listed,
            played_count,
            unplayed_count,
            ..
        } = &read;
        let filters = &read.filters;
        let page = |limit: u64, offset: u64| [count(limit), count(offset)];
        if descending {
            let (mut ids, seen) = self
                .kept_ids(
                    NAME,
                    view,
                    {
                        let played = Arc::clone(played);
                        move |seen| played(seen.keep())
                    },
                    joined(&[&read.values, filters, &page(limit, offset)]),
                )
                .await?;
            let keep = seen.keep();
            let got = ids.len() as u64;
            if got >= limit {
                return Ok((ids, seen));
            }
            let rest = if got > 0 || offset == 0 {
                self.seen_ids(
                    NAME,
                    &seen,
                    unplayed(keep),
                    joined(&[filters, &read.ids, &page(limit - got, 0)]),
                )
                .await?
            } else {
                let list = self.played_list(&read).await?;
                let played = self
                    .seen_count(
                        COUNT,
                        &seen,
                        played_count(keep),
                        joined(&[std::slice::from_ref(&list), filters]),
                    )
                    .await?;
                self.seen_ids(
                    NAME,
                    &seen,
                    unplayed_listed(keep),
                    joined(&[
                        filters,
                        &[list],
                        &page(limit, offset.saturating_sub(played)),
                    ]),
                )
                .await?
            };
            ids.extend(rest);
            Ok((ids, seen))
        } else {
            let (mut ids, seen) = self
                .kept_ids(
                    NAME,
                    view,
                    {
                        let unplayed = Arc::clone(unplayed);
                        move |seen| unplayed(seen.keep())
                    },
                    joined(&[filters, &read.ids, &page(limit, offset)]),
                )
                .await?;
            let keep = seen.keep();
            let got = ids.len() as u64;
            if got >= limit {
                return Ok((ids, seen));
            }
            let unplayed = if got > 0 || offset == 0 {
                offset + got
            } else {
                let list = self.played_list(&read).await?;
                self.seen_count(
                    COUNT,
                    &seen,
                    unplayed_count(keep),
                    joined(&[filters, &[list]]),
                )
                .await?
            };
            let rest = self
                .seen_ids(
                    NAME,
                    &seen,
                    played(keep),
                    joined(&[
                        &read.values,
                        filters,
                        &page(limit - got, offset.saturating_sub(unplayed)),
                    ]),
                )
                .await?;
            ids.extend(rest);
            Ok((ids, seen))
        }
    }
}
