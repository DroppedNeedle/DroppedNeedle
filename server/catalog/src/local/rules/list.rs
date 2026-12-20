//! Caller seam for rule-filtered track pages: saved smart playlists and the
//! apps that follow them read one page through [`LocalCatalog::list_rule_tracks`].

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::Connection;
use rusqlite::types::Value;

use super::eval::list_smart_tracks_on_conn;
use super::sql::{SmartSort, smart_sort_keys};
use crate::local::models::ListPageQuery;
use crate::local::services::{LibraryFailure, start};
use crate::local::store::{CatalogMemo, LocalCatalog};
use crate::local::stores::{After, KeyedPage, StoreError, TrackFilter, TrackRecord};
use crate::local::view::{LibraryView, Seen};

/// Build the smart playlist order tag and starting point from a request's
/// paging parameters, rejecting an offset for personal sorts.
pub(crate) fn smart_page_start(
    paging: &ListPageQuery,
    sort: SmartSort,
    descending: bool,
    rule_hash: &str,
) -> Result<(String, After), LibraryFailure> {
    let order = format!("tracks/{sort:?}/{descending}/rg:{rule_hash}");
    let after = start(
        paging,
        &order,
        smart_sort_keys(sort, descending).len(),
        sort == SmartSort::Random,
    )?;
    if sort.base().is_none() && after.offset > 0 {
        return Err(LibraryFailure::InvalidInput(
            "Offsets are not supported here.".to_owned(),
        ));
    }
    Ok((order, after))
}

impl LocalCatalog {
    /// Fetch the track filter's search binds, then run `read` over the view's
    /// `Seen` inside one WAL read snapshot.
    pub(crate) async fn read_track_page<F>(
        &self,
        view: &LibraryView,
        filter: &TrackFilter,
        read: F,
    ) -> Result<KeyedPage<TrackRecord>, StoreError>
    where
        F: FnOnce(
                &Connection,
                &Seen,
                &CatalogMemo,
                &str,
                Option<ListLen>,
                Vec<Value>,
                &TrackFilter,
            ) -> rusqlite::Result<KeyedPage<TrackRecord>>
            + Send
            + 'static,
    {
        let Some((short, filter_values)) = self.track_filter(filter).await? else {
            return Ok(KeyedPage {
                items: Vec::new(),
                total: 0,
                next: None,
            });
        };
        let view = view.clone();
        let filter = filter.clone();
        let memo = self.catalog_memo();
        self.read("library.tracks.list", move |conn| {
            let seen = if filter.genre.is_some() {
                Seen::read_in(conn, &view, &memo)?
            } else {
                Seen::read_totals_in(conn, &view, &memo)?
            };
            read(
                conn,
                &seen,
                &memo,
                view.user_id(),
                short,
                filter_values,
                &filter,
            )
        })
        .await
    }

    /// One page of streamable tracks matching `filter` in a smart order over
    /// `view`, inside one WAL read snapshot.
    pub(crate) async fn list_rule_tracks(
        &self,
        view: &LibraryView,
        filter: &TrackFilter,
        sort: SmartSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<TrackRecord>, StoreError> {
        let after = after.clone();
        self.read_track_page(
            view,
            filter,
            move |conn, seen, memo, user_id, short, filter_values, filter| {
                list_smart_tracks_on_conn(
                    conn,
                    seen,
                    memo,
                    user_id,
                    filter,
                    short,
                    filter_values,
                    sort,
                    descending,
                    limit,
                    &after,
                )
            },
        )
        .await
    }
}
