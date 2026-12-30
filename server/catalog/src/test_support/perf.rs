//! Internal catalog SQL, view, rule and store seams exposed strictly under
//! `test-support` for the relocated `server/tests/perf/main.rs` read-budget
//! and EXPLAIN suite.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use droppedneedle_auth::Principal;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
use droppedneedle_library::holdings::LibraryPlace;
use rusqlite::types::Value;
use rusqlite::{Connection, Row};
use tokio::sync::watch;

use crate::collections::error::CollectionsError;
use crate::collections::smart_playlists::SmartSummaryCache;
use crate::collections::smart_playlists::app::AppSmartPlaylists;
use crate::discover::page::library::LibraryReads;
use crate::local::models::{LibraryViewKind, SuggestionReason};
use crate::local::rules::sql::SmartSort;
use crate::local::store::{LocalCatalog, Totals};
use crate::local::stores::{
    After, AlbumFilter, KeyedPage, StoreError, TrackFilter, TrackRecord, WindowTrack,
};
use crate::local::view::LibraryView;
use crate::local::view::tracks::sql::CheckpointOrder;
use crate::search::models::SearchResultItem;

pub use crate::local::player::models::shapes::{
    AlbumSequence, AlbumShape, HistoryKey, ItemKind, PlayedFilter, TextMatch, TrackKey,
    TrackSequence, TrackShape,
};
pub use crate::local::sqlite::filters::search_types::TextSearch;
pub use crate::local::store::internals::{CatalogMemo, MissingAlbums, MissingState};
pub const FILTER_KEEPS: f64 = crate::local::view::FILTER_KEEPS;
pub use crate::local::view::internals::{Seen, Walked};

/// Local catalog SQL statements and query builders exercised by EXPLAIN tests.
pub mod local_sql {
    pub use crate::local::sql::{
        ALBUM_COUNT, ALBUM_FORMAT_COUNTS, APPEARANCE_COUNT, ARTIST_APPEARS, ARTIST_GAP_ALBUMS,
        ARTIST_GAP_LISTED, ARTIST_TOTALS, ArtistSongColumns, CREDITED_PREDICATE,
        DECADE_COVER_GROUP, DECADE_COVER_LOCAL, DECADES, FAVORITE_ARTIST_TOTALS, KeepAlbums,
        KeepSongs, LED_ALBUM_COUNT, LIVE_COPY_BY_GROUP, LOCAL_ALBUM, OWNED_GROUPS,
        PLAYER_ALBUM_PLAYED_IDS, PLAYER_NATURAL_PAGE, PLAYER_PLAYED_ALBUMS, PLAYER_PLAYED_TRACKS,
        RECENT_ALBUM_IDS, SERVER_PLAY_TOTALS, STATS, STATS_FORMATS, TRACK_COUNT_LIKE, TRACK_MISS,
        TRACK_TOTAL, USER_PLAY_COUNT, album_key_at, album_letters, album_page, album_rows,
        appearance_page, artist_credit_counts, artist_page, artist_scope_count, artist_tag_ids,
        current_albums, favorite_album_page, favorite_track_page_like, led_album_page,
        owned_isrcs_in, owners_by_group, player_album_page, player_album_values,
        player_albums_played, player_albums_played_count, player_albums_unplayed,
        player_albums_unplayed_count, player_history_albums, player_play_stats, player_track_page,
        player_track_values, player_tracks_in, player_tracks_played, player_tracks_played_count,
        player_tracks_unplayed, player_tracks_unplayed_count, track_key_at_like,
        track_letters_like, track_page_like, track_page_words,
    };
    pub use droppedneedle_library::holdings::sql::Keep;
}

/// View SQL builders and choice types.
pub mod view_sql {
    pub use crate::local::view::sql::{
        MineRule, ViewAlbumSort, ViewArtistCountLead, ViewArtistCountSort, ViewLead, ViewPageLead,
        ViewPageShape, ViewRule, ViewTally, ViewWalkRule, artist_songs, view_album_filtered_count,
        view_album_filtered_page, view_artist_by_name_page, view_artist_count_page,
    };
    pub use crate::local::view::tracks::sql::{CheckpointOrder, view_tracks_from};
}

/// Copies and admin-library SQL statements.
pub mod copies_sql {
    pub use crate::local::copies::sql::{ALBUM_VERIFIED_TRACKS, TRACK_COPIES, USER_SHARING};
}

pub mod admin_library_sql {
    pub use crate::local::admin_library::sql::{ALBUM_PEOPLE, EXISTING_ACCOUNTS, HELD_ALBUM_IDS};
}

/// Smart-playlist rule evaluators, planners and SQL builders.
pub mod rules {
    pub use crate::local::rules::albums::eval::{AlbumSmartPlan, plan_album_rules};
    pub use crate::local::rules::albums::sql::{
        AlbumSeedProbe, SmartAlbumShape, album_seed_probe, smart_album_catalog_page,
        smart_album_seeded_count, smart_album_seeded_page,
    };
    pub use crate::local::rules::artists::sql::{
        ArtistSeedProbe, WebArtistScope, artist_seed_probe,
    };
    pub use crate::local::rules::eval::{
        by_genre, list_smart_tracks_on_conn, smart_track_letters_on_conn,
    };
    pub use crate::local::rules::plan::{SmartPlan, plan_track_rules};
    pub use crate::local::rules::sql::{
        CURRENT_ARTISTS, MatchMode, SmartSort, SmartTrackShape, SummarySort, TrackMatch,
        TrackSeedProbe, smart_playlist_catalog_count, smart_playlist_catalog_covers,
        smart_playlist_summary_seeded, smart_track_catalog_page_like,
        smart_track_seeded_count_like, smart_track_seeded_page_like, smart_track_sound_tag_count,
        track_seed_probe,
    };
}

/// Collections, Discover and Year SQL statements checked by EXPLAIN tests.
pub mod area_sql {
    pub use crate::collections::rating_sharing::sql::{
        CONFLICTS, RATED_RECORDINGS, SHARING_TARGET,
    };
    pub use crate::collections::rotation::sql::{five_stars, forgotten_favourites};
    pub use crate::collections::smart_playlists::sql::{
        artists_by_folded_name, smart_rating_summary,
    };
    pub use crate::collections::sql::{COPY_IDS, HELD_COPIES};
    pub use crate::discover::home::sql::latest_release_albums;
    pub use crate::discover::sql::SEED_RATINGS;
    pub use crate::year::sql::YEAR_LISTENS;
}

/// The `track_codec!` SQL expression for alias `t2`.
pub const fn track_codec_t2() -> &'static str {
    crate::local::sql::track_codec!("t2")
}

/// The `album_track!` SQL predicate for track alias `t2` on album `a.id`.
pub const fn album_track_t2_a() -> &'static str {
    crate::local::sql::album_track!("t2", "a.id")
}

/// Run a query on `conn` mapping every row, as `LocalCatalog` does internally.
pub fn rows<T>(
    conn: &Connection,
    text: &str,
    values: &[Value],
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    crate::local::store::rows(conn, text, values, map)
}

/// Album list filter binds in `ALBUM_FILTER` order.
pub fn album_filter_values(filter: &AlbumFilter) -> Vec<Value> {
    crate::local::sqlite::album_filter_values(filter)
}

/// Deal up to `limit` distinct picks across shuffled suggestion pools.
pub async fn deal_suggestions(
    catalog: &LocalCatalog,
    view: &LibraryView,
    limit: u64,
    decade: Option<i64>,
) -> Result<Vec<(TrackRecord, SuggestionReason)>, StoreError> {
    crate::local::services::tracks_and_stats::deal_suggestions(catalog, view, limit, decade).await
}

/// One page of song hits for a folded search query.
pub async fn song_hits(
    db: &Db,
    folded: &str,
    limit: u32,
    offset: u32,
) -> Result<Vec<SearchResultItem>, DbError> {
    crate::search::service::song_hits(db, folded, limit, offset).await
}

/// The song search statement for one page and its binds.
pub fn song_query(folded: &str, limit: u32, offset: u32) -> (String, Vec<Value>) {
    crate::search::service::ranking::song_query(folded, limit, offset)
}

/// Build a `Nobody` library view for tests.
pub fn nobody_view(caller: &Principal) -> LibraryView {
    LibraryView::asked(caller, LibraryViewKind::Nobody)
}

/// Whether a request's view narrows its lists.
#[derive(Debug, Clone)]
pub enum ViewScope {
    /// It does not: every list is the one with no view.
    Everything,
    /// It does.
    Narrowed,
}

impl ViewScope {
    /// Whether the view narrows the lists.
    pub fn narrows(&self) -> bool {
        matches!(self, Self::Narrowed)
    }
}

/// Search binds resolved from a [`TrackFilter`] for direct `*_on_conn` calls in tests.
pub type TrackFilterBinds = (
    Option<droppedneedle_kernel::db::statement::ListLen>,
    Vec<Value>,
);

/// Test-only inspection and cold-cache helpers on [`LocalCatalog`].
pub trait LocalCatalogPerfExt {
    fn watch_missing(&self) -> watch::Receiver<MissingState>;
    fn forget_totals(&self);
    fn forget_missing(&self);
    fn missing_albums(
        &self,
    ) -> impl std::future::Future<Output = Result<MissingAlbums, StoreError>> + Send;
    fn catalog_memo(&self) -> CatalogMemo;
    fn track_filter<'a>(
        &'a self,
        filter: &'a TrackFilter,
    ) -> impl std::future::Future<Output = Result<Option<TrackFilterBinds>, StoreError>> + Send + 'a;
    fn read<R, F>(
        &self,
        name: &'static str,
        op: F,
    ) -> impl std::future::Future<Output = Result<R, StoreError>> + Send
    where
        F: FnOnce(&Connection) -> rusqlite::Result<R> + Send + 'static,
        R: Send + 'static;
    fn suggestion_pools<'a>(
        &'a self,
        view: &'a LibraryView,
        limit: u64,
        decade: Option<i64>,
    ) -> impl std::future::Future<Output = Result<[Vec<String>; 4], StoreError>> + Send + 'a;
    fn album_places<'a>(
        &'a self,
        view: &'a LibraryView,
        albums: impl IntoIterator<Item = &'a str> + Send + 'a,
    ) -> impl std::future::Future<Output = Result<HashMap<String, LibraryPlace>, StoreError>> + Send + 'a;
    fn list_rule_tracks<'a>(
        &'a self,
        view: &'a LibraryView,
        filter: &'a TrackFilter,
        sort: SmartSort,
        descending: bool,
        limit: u64,
        after: &'a After,
    ) -> impl std::future::Future<Output = Result<KeyedPage<TrackRecord>, StoreError>> + Send + 'a;
    fn list_rule_tracks_window<'a>(
        &'a self,
        view: &'a LibraryView,
        filter: &'a TrackFilter,
        sort: SmartSort,
        descending: bool,
        limit: u64,
        after: &'a After,
    ) -> impl std::future::Future<Output = Result<KeyedPage<WindowTrack>, StoreError>> + Send + 'a;
    fn list_rule_tracks_window_long<'a>(
        &'a self,
        view: &'a LibraryView,
        filter: &'a TrackFilter,
        sort: SmartSort,
        descending: bool,
        limit: u64,
        after: &'a After,
    ) -> impl std::future::Future<Output = Result<KeyedPage<WindowTrack>, StoreError>> + Send + 'a;
    #[allow(clippy::too_many_arguments)]
    fn view_page_from<'a>(
        &'a self,
        view: &'a LibraryView,
        order: CheckpointOrder,
        limit: u64,
        offset: u64,
        every: u64,
        page: impl FnOnce(&Seen) -> String + Send + 'static,
        values: Vec<Value>,
    ) -> impl std::future::Future<Output = Result<(Vec<String>, Seen), StoreError>> + Send + 'a;
    fn drawn_tracks<'a>(
        &'a self,
        view: &'a LibraryView,
        limit: u64,
    ) -> impl std::future::Future<Output = Result<Option<(Vec<String>, Seen)>, StoreError>> + Send + 'a;
    fn view_scope<'a>(
        &'a self,
        view: &'a LibraryView,
    ) -> impl std::future::Future<Output = Result<ViewScope, StoreError>> + Send + 'a;
    fn seen<'a>(
        &'a self,
        view: &'a LibraryView,
    ) -> impl std::future::Future<Output = Result<Seen, StoreError>> + Send + 'a;
}

impl LocalCatalogPerfExt for LocalCatalog {
    fn watch_missing(&self) -> watch::Receiver<MissingState> {
        self.missing.subscribe()
    }

    fn forget_totals(&self) {
        *self.memo() = Totals::default();
    }

    fn forget_missing(&self) {
        self.missing.send_modify(|state| state.last = None);
    }

    async fn missing_albums(&self) -> Result<MissingAlbums, StoreError> {
        LocalCatalog::missing_albums(self).await
    }

    fn catalog_memo(&self) -> CatalogMemo {
        LocalCatalog::catalog_memo(self)
    }

    async fn track_filter(
        &self,
        filter: &TrackFilter,
    ) -> Result<Option<TrackFilterBinds>, StoreError> {
        LocalCatalog::track_filter(self, filter).await
    }

    async fn read<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        LocalCatalog::read(self, name, op).await
    }

    async fn suggestion_pools(
        &self,
        view: &LibraryView,
        limit: u64,
        decade: Option<i64>,
    ) -> Result<[Vec<String>; 4], StoreError> {
        LocalCatalog::suggestion_pools(self, view, limit, decade).await
    }

    async fn album_places<'a>(
        &'a self,
        view: &'a LibraryView,
        albums: impl IntoIterator<Item = &'a str> + Send + 'a,
    ) -> Result<HashMap<String, LibraryPlace>, StoreError> {
        LocalCatalog::album_places(self, view, albums).await
    }

    async fn list_rule_tracks(
        &self,
        view: &LibraryView,
        filter: &TrackFilter,
        sort: SmartSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<TrackRecord>, StoreError> {
        LocalCatalog::list_rule_tracks(self, view, filter, sort, descending, limit, after).await
    }

    async fn list_rule_tracks_window(
        &self,
        view: &LibraryView,
        filter: &TrackFilter,
        sort: SmartSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<WindowTrack>, StoreError> {
        LocalCatalog::list_rule_tracks_window(self, view, filter, sort, descending, limit, after)
            .await
    }

    async fn list_rule_tracks_window_long(
        &self,
        view: &LibraryView,
        filter: &TrackFilter,
        sort: SmartSort,
        descending: bool,
        limit: u64,
        after: &After,
    ) -> Result<KeyedPage<WindowTrack>, StoreError> {
        LocalCatalog::list_rule_tracks_window_long(
            self, view, filter, sort, descending, limit, after,
        )
        .await
    }

    async fn view_page_from(
        &self,
        view: &LibraryView,
        order: CheckpointOrder,
        limit: u64,
        offset: u64,
        every: u64,
        page: impl FnOnce(&Seen) -> String + Send + 'static,
        values: Vec<Value>,
    ) -> Result<(Vec<String>, Seen), StoreError> {
        LocalCatalog::view_page_from(self, view, order, limit, offset, every, page, values).await
    }

    async fn drawn_tracks(
        &self,
        view: &LibraryView,
        limit: u64,
    ) -> Result<Option<(Vec<String>, Seen)>, StoreError> {
        LocalCatalog::drawn_tracks(self, view, limit).await
    }

    async fn view_scope(&self, view: &LibraryView) -> Result<ViewScope, StoreError> {
        if view.kind == LibraryViewKind::Server {
            return Ok(ViewScope::Everything);
        }
        if !view.whole || view.kind != LibraryViewKind::Mine {
            return Ok(ViewScope::Narrowed);
        }
        let seen = LocalCatalogPerfExt::seen(self, view).await?;
        Ok(if seen.is_everything() {
            ViewScope::Everything
        } else {
            ViewScope::Narrowed
        })
    }

    async fn seen(&self, view: &LibraryView) -> Result<Seen, StoreError> {
        if view.kind == LibraryViewKind::Server {
            return Ok(Seen::everything());
        }
        let view = view.clone();
        let memo = LocalCatalog::catalog_memo(self);
        LocalCatalog::read(self, "library.view.head", move |conn| {
            Seen::read_in(conn, &view, &memo)
        })
        .await
    }
}

/// Test-only inspection helpers on [`CatalogMemo`].
pub trait CatalogMemoPerfExt {
    fn sound_revision(&self) -> Option<u64>;
    fn counted_len(&self) -> usize;
}

impl CatalogMemoPerfExt for CatalogMemo {
    fn sound_revision(&self) -> Option<u64> {
        CatalogMemo::sound_revision(self)
    }

    fn counted_len(&self) -> usize {
        self.totals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .counted
            .len()
    }
}

/// Test-only constructor seam for [`LibraryReads`] sharing a [`CatalogMemo`].
pub trait LibraryReadsPerfExt {
    fn with_memo(db: Db, memo: CatalogMemo) -> Self;
}

impl LibraryReadsPerfExt for LibraryReads {
    fn with_memo(db: Db, memo: CatalogMemo) -> Self {
        LibraryReads::with_memo(db, memo)
    }
}

impl AppSmartPlaylists {
    /// Construct an [`AppSmartPlaylists`] directly from parts in tests.
    pub fn for_test(
        catalog: LocalCatalog,
        clock: Arc<dyn Clock>,
        summaries: Arc<SmartSummaryCache>,
        sound_analysis: Live<SoundAnalysisSettings>,
    ) -> Self {
        Self {
            catalog,
            clock,
            summaries,
            sound_analysis,
            kept: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

/// Test-only cold-snapshot helper on [`AppSmartPlaylists`].
pub trait AppSmartPlaylistsPerfExt {
    fn snapshot_only_for_test<'a>(
        &'a self,
        view: &'a LibraryView,
    ) -> impl std::future::Future<Output = Result<(), CollectionsError>> + Send + 'a;
}

impl AppSmartPlaylistsPerfExt for AppSmartPlaylists {
    async fn snapshot_only_for_test(&self, view: &LibraryView) -> Result<(), CollectionsError> {
        self.snapshot(view.user_id()).await.map(|_| ())
    }
}
