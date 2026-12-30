//! Domain enums, document types, defaults and HTTP DTOs for customizable
//! page layouts.

use std::collections::{BTreeMap, HashSet};

use droppedneedle_kernel::layouts::PageKey;
use droppedneedle_kernel::runtime_config::sections::{CodeCardsPolicy, PersonalizationMode};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::cards::models::{
    CardCapabilities, CardStock, CustomCardKind, CustomCardScope, ResolvedCardMeta,
};

/// Current page layout document schema version.
pub const DOCUMENT_VERSION: u8 = 1;

/// Tracks across a desktop board, the grid `col` is counted on.
pub const DESKTOP_TRACKS: usize = 4;

/// The deepest desktop row a widget may be placed on.
pub const MAX_ROW: u16 = 200;

fn default_true() -> bool {
    true
}

/// Desktop track width of a widget on the 4-track board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WidgetWidth {
    /// 1 of 4 tracks on desktop, 1 of 2 on tablet, 2-up paired on phone.
    Quarter,
    /// 2 of 4 tracks on desktop, 1 of 2 on tablet, full width on phone.
    Half,
    /// 3 of 4 tracks on desktop, 2 of 2 on tablet, full width on phone.
    ThreeQuarter,
    /// Full 4 tracks on desktop, 2 of 2 on tablet, full width on phone.
    Full,
}

droppedneedle_kernel::spelled!(WidgetWidth {
    Quarter => "quarter",
    Half => "half",
    ThreeQuarter => "three_quarter",
    Full => "full",
});

/// Typed per-spot setting value on a placed custom card (`Eq`-preserving).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum CardSettingValue {
    Bool(bool),
    Int(i64),
    Text(String),
}

impl WidgetWidth {
    /// Desktop tracks this width spans.
    #[must_use]
    pub const fn desktop_tracks(self) -> usize {
        match self {
            Self::Quarter => 1,
            Self::Half => 2,
            Self::ThreeQuarter => 3,
            Self::Full => 4,
        }
    }
}

/// Built-in Home board widgets (5 entry cards and 13 catalog shelves).
///
/// `year_in_review_card` is a seasonal header ticket controlled by
/// [`PageLayoutDocument::show_year_in_review`] rather than a board tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinHomeWidget {
    YourMusicCard,
    ImportCard,
    NowPlayingCard,
    ListeningClock,
    PopularAlbums,
    TrendingArtists,
    DiscoverPreviewCard,
    WeeklyExploration,
    YourTopAlbums,
    RecentlyPlayed,
    RecentlyAdded,
    NewFromYourArtists,
    GenreList,
    FavoriteArtists,
    LibraryArtists,
    LibraryAlbums,
    LatestReleases,
    Anniversaries,
}

impl BuiltinHomeWidget {
    /// Every built-in Home board widget in canonical default Home order.
    pub const ALL: [Self; 18] = [
        Self::YourMusicCard,
        Self::ImportCard,
        Self::NowPlayingCard,
        Self::PopularAlbums,
        Self::TrendingArtists,
        Self::DiscoverPreviewCard,
        Self::WeeklyExploration,
        Self::YourTopAlbums,
        Self::RecentlyPlayed,
        Self::RecentlyAdded,
        Self::NewFromYourArtists,
        Self::GenreList,
        Self::FavoriteArtists,
        Self::LibraryArtists,
        Self::LibraryAlbums,
        Self::LatestReleases,
        Self::Anniversaries,
        Self::ListeningClock,
    ];

    /// Wire and storage spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::YourMusicCard => "your_music_card",
            Self::ImportCard => "import_card",
            Self::NowPlayingCard => "now_playing_card",
            Self::ListeningClock => "listening_clock",
            Self::PopularAlbums => "popular_albums",
            Self::TrendingArtists => "trending_artists",
            Self::DiscoverPreviewCard => "discover_preview_card",
            Self::WeeklyExploration => "weekly_exploration",
            Self::YourTopAlbums => "your_top_albums",
            Self::RecentlyPlayed => "recently_played",
            Self::RecentlyAdded => "recently_added",
            Self::NewFromYourArtists => "new_from_your_artists",
            Self::GenreList => "genre_list",
            Self::FavoriteArtists => "favorite_artists",
            Self::LibraryArtists => "library_artists",
            Self::LibraryAlbums => "library_albums",
            Self::LatestReleases => "latest_releases",
            Self::Anniversaries => "anniversaries",
        }
    }

    /// Default stable item id (`bi_<widget>`).
    #[must_use]
    pub fn default_id(self) -> String {
        format!("bi_{}", self.as_str())
    }

    /// Default desktop width on the factory Home layout.
    #[must_use]
    pub const fn default_width(self) -> WidgetWidth {
        match self {
            Self::YourMusicCard => WidgetWidth::ThreeQuarter,
            Self::ImportCard => WidgetWidth::Quarter,
            Self::ListeningClock => WidgetWidth::Half,
            _ => WidgetWidth::Full,
        }
    }

    /// Default explicit rows on the factory Home layout (`None` means 1 row).
    #[must_use]
    pub const fn default_rows(self) -> Option<u8> {
        match self {
            Self::GenreList => Some(2),
            _ => None,
        }
    }

    /// Allowed desktop widths from the Home widget matrix.
    #[must_use]
    pub const fn allowed_widths(self) -> &'static [WidgetWidth] {
        use WidgetWidth::{Full, Half, Quarter, ThreeQuarter};
        match self {
            Self::ImportCard => &[Quarter, Half],
            Self::NowPlayingCard | Self::ListeningClock | Self::NewFromYourArtists => {
                &[Half, ThreeQuarter, Full]
            }
            _ => &[Quarter, Half, ThreeQuarter, Full],
        }
    }

    /// Maximum allowed row count (`1` for non-repeating cards, `3` for shelves).
    #[must_use]
    pub const fn max_rows(self) -> u8 {
        match self {
            Self::YourMusicCard
            | Self::ImportCard
            | Self::NowPlayingCard
            | Self::ListeningClock
            | Self::DiscoverPreviewCard => 1,
            _ => 3,
        }
    }

    /// External or local service required for this built-in widget to populate.
    #[must_use]
    pub const fn requires(self) -> Option<BuiltinRequirement> {
        match self {
            Self::WeeklyExploration => Some(BuiltinRequirement::Listenbrainz),
            Self::RecentlyAdded
            | Self::GenreList
            | Self::LibraryArtists
            | Self::LibraryAlbums
            | Self::LatestReleases
            | Self::Anniversaries => Some(BuiltinRequirement::Library),
            _ => None,
        }
    }

    /// Default board item for this built-in widget, unplaced.
    #[must_use]
    pub fn default_item(self) -> BoardItem {
        BoardItem::Builtin {
            id: self.default_id(),
            widget: self,
            width: self.default_width(),
            rows: self.default_rows(),
            col: None,
            row: None,
        }
    }
}

/// External or local service required for a built-in widget to populate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinRequirement {
    /// Requires ListenBrainz reads enabled and the viewer's account linked.
    Listenbrainz,
    /// Requires the local music library.
    Library,
}

/// Entity shown by a custom `library_shelf` widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LibraryShelfEntity {
    Albums,
    Artists,
    Tracks,
}

/// Sort order for a custom `library_shelf` widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LibraryShelfSort {
    RecentlyAdded,
    ReleaseYearDesc,
    NameAsc,
    MostPlayed,
    Random,
    Rediscover,
}

/// Closed allowlist of internal navigation destinations for the `shortcuts`
/// custom widget (derived from `navItems.ts` plus `your_year`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutTarget {
    Library,
    ListeningRoom,
    Discover,
    Sound,
    AudioHealth,
    Playlists,
    Following,
    Requests,
    Downloads,
    YourYear,
    Approvals,
    CheckAlbums,
    LibraryManagement,
    RecycleBin,
    Settings,
}

/// Closed list of library and listening figures for the `stat_ticket` custom
/// widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StatMetric {
    Albums,
    Artists,
    Tracks,
    LibrarySize,
    LosslessTracks,
    YourPlays,
    VerifiedLossless,
    MeanDr,
    SoundAnalysed,
    AudioHealthIssues,
}

/// Additional sound and mastering figures backing the Home board `stat_ticket`
/// metrics (`GET /api/v3/me/layouts/stat-metrics`), scoped to caller's view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LayoutStatMetricsResponse {
    /// Lossless tracks verified clean (measured, not suspect transcode, not MD5-failed, not bit-depth padded).
    pub verified_lossless: u64,
    /// Mean measured Dynamic Range (DR) score across measured tracks, rounded to 0.1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mean_dr: Option<f64>,
    /// Tracks with current-version acoustic embeddings in `library_sound_analyses`.
    pub sound_analysed: u64,
    /// Tracks flagged by audio health checks (corrupt MD5, unmeasurable, suspect transcode, or padded bit depth).
    pub audio_health_issues: u64,
}

/// Configuration for one of the custom board widgets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "widget", rename_all = "snake_case", deny_unknown_fields)]
pub enum CustomWidgetConfig {
    /// Pinned playlists shelf (`1..=12` unique playlist ids).
    PlaylistShelf {
        playlist_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Personal smart playlists shelf (`1..=12` unique smart playlist ids; never shared).
    SmartPlaylistShelf {
        smart_playlist_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Filtered library shelf over local albums, artists or tracks.
    LibraryShelf {
        entity: LibraryShelfEntity,
        sort: LibraryShelfSort,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lossless: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        genre: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        year_from: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        year_to: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Spotlight on one library artist, with optional cached discography gaps.
    ArtistSpotlight {
        artist_id: String,
        #[serde(default = "default_true")]
        show_gap: bool,
    },
    /// Spotlight tile for one local library genre.
    GenreSpotlight { genre: String },
    /// Quick links to `2..=6` unique internal destinations.
    Shortcuts {
        targets: Vec<ShortcutTarget>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Receipt-style ticket showing `1..=4` unique library/play metrics.
    StatTicket {
        metrics: Vec<StatMetric>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// The caller's own active music requests.
    MyRequests {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    /// Admin-only live download queue summary.
    AdminDownloads {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
}

impl CustomWidgetConfig {
    /// Allowed desktop widths from the Home widget matrix.
    #[must_use]
    pub const fn allowed_widths(&self) -> &'static [WidgetWidth] {
        use WidgetWidth::{Full, Half, Quarter, ThreeQuarter};
        match self {
            Self::PlaylistShelf { .. }
            | Self::SmartPlaylistShelf { .. }
            | Self::LibraryShelf { .. }
            | Self::ArtistSpotlight { .. }
            | Self::Shortcuts { .. }
            | Self::MyRequests { .. } => &[Quarter, Half, ThreeQuarter, Full],
            Self::GenreSpotlight { .. } | Self::AdminDownloads { .. } => &[Quarter, Half],
            Self::StatTicket { .. } => &[Quarter, Half, ThreeQuarter],
        }
    }

    /// Default allowed desktop width used when normalizing a stored width outside
    /// [`Self::allowed_widths`].
    #[must_use]
    pub const fn default_width(&self) -> WidgetWidth {
        match self {
            Self::GenreSpotlight { .. } | Self::AdminDownloads { .. } | Self::StatTicket { .. } => {
                WidgetWidth::Half
            }
            _ => WidgetWidth::Full,
        }
    }

    /// Maximum allowed row count from the Home widget matrix.
    #[must_use]
    pub const fn max_rows(&self) -> u8 {
        match self {
            Self::PlaylistShelf { .. }
            | Self::SmartPlaylistShelf { .. }
            | Self::LibraryShelf { .. }
            | Self::MyRequests { .. } => 3,
            Self::Shortcuts { .. } | Self::AdminDownloads { .. } => 2,
            Self::ArtistSpotlight { .. }
            | Self::GenreSpotlight { .. }
            | Self::StatTicket { .. } => 1,
        }
    }
}

/// One widget placed on a customizable board (persisted and submitted on PUT).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum BoardItem {
    /// A built-in widget from the page's registry.
    Builtin {
        id: String,
        widget: BuiltinHomeWidget,
        width: WidgetWidth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u8>,
        /// Desktop column the widget starts on (`0..=3`), set with `row`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 3)]
        col: Option<u8>,
        /// Desktop grid row (`0..=200`), set with `col`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 200)]
        row: Option<u16>,
    },
    /// A user- or admin-configured custom widget.
    Custom {
        id: String,
        width: WidgetWidth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u8>,
        /// Desktop column the widget starts on (`0..=3`), set with `row`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 3)]
        col: Option<u8>,
        /// Desktop grid row (`0..=200`), set with `col`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 200)]
        row: Option<u16>,
        config: CustomWidgetConfig,
    },
    /// A reusable custom card placed from `app_custom_cards`.
    Card {
        id: String,
        card_id: String,
        width: WidgetWidth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u8>,
        /// Desktop column the widget starts on (`0..=3`), set with `row`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 3)]
        col: Option<u8>,
        /// Desktop grid row (`0..=200`), set with `col`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 200)]
        row: Option<u16>,
        /// Optional per-spot setting overrides (max 6 entries, <= 4096 B JSON).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        settings: BTreeMap<String, CardSettingValue>,
    },
}

impl BoardItem {
    /// Stable slot id on the board.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Builtin { id, .. } | Self::Custom { id, .. } | Self::Card { id, .. } => id,
        }
    }

    /// Configured desktop width.
    #[must_use]
    pub const fn width(&self) -> WidgetWidth {
        match self {
            Self::Builtin { width, .. } | Self::Custom { width, .. } | Self::Card { width, .. } => {
                *width
            }
        }
    }

    /// Optional explicit row count.
    #[must_use]
    pub const fn rows(&self) -> Option<u8> {
        match self {
            Self::Builtin { rows, .. } | Self::Custom { rows, .. } | Self::Card { rows, .. } => {
                *rows
            }
        }
    }

    /// Desktop column and row, when the widget is placed.
    #[must_use]
    pub const fn place(&self) -> (Option<u8>, Option<u16>) {
        match self {
            Self::Builtin { col, row, .. }
            | Self::Custom { col, row, .. }
            | Self::Card { col, row, .. } => (*col, *row),
        }
    }

    /// Sets or clears the desktop column and row together.
    pub const fn set_place(&mut self, place: Option<(u8, u16)>) {
        let (new_col, new_row) = match place {
            Some((col, row)) => (Some(col), Some(row)),
            None => (None, None),
        };
        match self {
            Self::Builtin { col, row, .. }
            | Self::Custom { col, row, .. }
            | Self::Card { col, row, .. } => {
                *col = new_col;
                *row = new_row;
            }
        }
    }

    /// Annotate this item with viewer availability and lightweight card
    /// metadata without removing saved slots.
    #[must_use]
    pub fn resolve(
        self,
        available: bool,
        unavailable_reason: Option<UnavailableReason>,
        card: Option<&ResolvedCardMeta>,
    ) -> ResolvedBoardItem {
        match self {
            Self::Builtin {
                id,
                widget,
                width,
                rows,
                col,
                row,
            } => ResolvedBoardItem::Builtin {
                id,
                widget,
                width,
                rows,
                col,
                row,
                available,
                unavailable_reason,
            },
            Self::Custom {
                id,
                width,
                rows,
                col,
                row,
                config,
            } => ResolvedBoardItem::Custom {
                id,
                width,
                rows,
                col,
                row,
                config,
                available,
                unavailable_reason,
            },
            Self::Card {
                id,
                card_id,
                width,
                rows,
                col,
                row,
                settings,
            } => ResolvedBoardItem::Card {
                id,
                card_id,
                width,
                rows,
                col,
                row,
                settings,
                card_kind: card.map(|c| c.kind),
                card_title: card.map(|c| c.title.clone()),
                card_hash: card.map(|c| c.content_hash.clone()),
                card_stock: card.map(|c| c.stock),
                card_scope: card.map(|c| c.scope),
                card_capabilities: card.map(|c| c.capabilities.clone()),
                available,
                unavailable_reason,
            },
        }
    }
}

/// Persisted page layout document (`document_json`, version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PageLayoutDocument {
    /// Document schema version. Must be 1.
    pub version: u8,
    /// Whether the seasonal Year in Review header ticket is shown.
    #[serde(default = "default_true")]
    pub show_year_in_review: bool,
    /// Ordered list of active widgets on the board.
    pub items: Vec<BoardItem>,
    /// Explicitly hidden built-in widgets (strictly disjoint from `items`).
    #[serde(default)]
    pub hidden: Vec<BuiltinHomeWidget>,
}

/// Why a widget cannot currently render for the viewing user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnavailableReason {
    /// Viewer lacks the role needed for this widget (`import_card`, `admin_downloads`).
    Role,
    /// A required external service or feature is not linked or enabled.
    Service,
    /// The underlying playlist, smart playlist or artist no longer exists.
    SourceGone,
    /// The plugin providing this widget is disabled or uninstalled.
    PluginOff,
    /// Code cards are turned off or restricted by the server's custom card policy.
    PolicyOff,
}

/// A board item returned on GET/PUT/DELETE responses, annotated with viewer
/// availability while keeping saved slots intact across role changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResolvedBoardItem {
    /// A built-in widget with viewer availability.
    Builtin {
        id: String,
        widget: BuiltinHomeWidget,
        width: WidgetWidth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u8>,
        /// Desktop column the widget starts on (`0..=3`), set with `row`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 3)]
        col: Option<u8>,
        /// Desktop grid row (`0..=200`), set with `col`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 200)]
        row: Option<u16>,
        available: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unavailable_reason: Option<UnavailableReason>,
    },
    /// A custom widget with viewer availability.
    Custom {
        id: String,
        width: WidgetWidth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u8>,
        /// Desktop column the widget starts on (`0..=3`), set with `row`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 3)]
        col: Option<u8>,
        /// Desktop grid row (`0..=200`), set with `col`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 200)]
        row: Option<u16>,
        config: CustomWidgetConfig,
        available: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unavailable_reason: Option<UnavailableReason>,
    },
    /// A reusable custom card with lightweight metadata and viewer availability.
    Card {
        id: String,
        card_id: String,
        width: WidgetWidth,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rows: Option<u8>,
        /// Desktop column the widget starts on (`0..=3`), set with `row`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 3)]
        col: Option<u8>,
        /// Desktop grid row (`0..=200`), set with `col`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(maximum = 200)]
        row: Option<u16>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        settings: BTreeMap<String, CardSettingValue>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_kind: Option<CustomCardKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_hash: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_stock: Option<CardStock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_scope: Option<CustomCardScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card_capabilities: Option<CardCapabilities>,
        available: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unavailable_reason: Option<UnavailableReason>,
    },
}

/// Resolved layout document returned to callers with per-item availability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ResolvedPageLayoutDocument {
    /// Document schema version (`1`).
    pub version: u8,
    /// Whether the seasonal Year in Review header ticket is shown.
    pub show_year_in_review: bool,
    /// Ordered board items annotated with viewer availability.
    pub items: Vec<ResolvedBoardItem>,
    /// Explicitly hidden built-in widgets.
    pub hidden: Vec<BuiltinHomeWidget>,
}

/// Where the caller's effective layout came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LayoutSource {
    /// Caller's own saved row in `app_page_layouts`.
    Own,
    /// Admin's shared house row in `app_shared_page_layouts`.
    House,
    /// Built-in factory default layout.
    Default,
}

/// Availability and catalog metadata for one built-in Home widget, returned
/// for every built-in regardless of whether it is currently placed or hidden.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BuiltinWidgetInfo {
    /// Built-in widget identifier.
    pub widget: BuiltinHomeWidget,
    /// External or local service required by this widget, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<BuiltinRequirement>,
    /// Whether this widget can currently render for the viewer.
    pub available: bool,
    /// Why this widget is unavailable, when `available` is `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<UnavailableReason>,
    /// True when this built-in was absent from both `items` and `hidden` in
    /// the stored layout and was automatically merged into the active board.
    pub is_new: bool,
}

/// Which layout target a caller may edit from the page chrome (e.g. the Home
/// Arrange button). Admins can always edit the shared house layout from
/// Settings in every personalization mode (`allow`, `house_default`, and
/// `force`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditTarget {
    /// Edit the caller's own personal layout from the page.
    Own,
    /// Edit the shared house layout directly from the page (admins only).
    House,
}

/// Effective page layout answer for `GET / PUT / DELETE /api/v3/me/layouts/{page}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PageLayoutResponse {
    /// Board page.
    pub page: PageKey,
    /// Active instance-wide personalization policy.
    pub mode: PersonalizationMode,
    /// Active server policy for sandboxed Code Cards.
    pub code_cards_policy: CodeCardsPolicy,
    /// Whether this viewer may author, import, duplicate, or place personal Code Cards.
    pub can_author_code_cards: bool,
    /// True while the parent app enforces CSP framing rules (`content_security_policy != off`).
    pub csp_enforced: bool,
    /// Where `document` came from (`own`, `house`, or `default`).
    pub source: LayoutSource,
    /// Layout targets this viewer may edit from the page chrome. Admins can
    /// also edit the shared house layout from Settings in every mode.
    pub edit_targets: Vec<EditTarget>,
    /// True when the caller currently has a saved personal row.
    pub has_personal_layout: bool,
    /// Optimistic concurrency revision of the caller's personal row (`0` when none).
    pub revision: i64,
    /// Optimistic concurrency revision of the shared house row (`0` when none).
    pub shared_revision: i64,
    /// When the displayed layout was last saved (unix ms), or null for default.
    pub updated_at: Option<i64>,
    /// Resolved layout document with per-item availability.
    pub document: ResolvedPageLayoutDocument,
    /// Availability and catalog metadata for every built-in widget on this page.
    pub builtins: Vec<BuiltinWidgetInfo>,
}

/// Request body for `PUT /api/v3/me/layouts/{page}` and `PUT /api/v3/admin/layouts/{page}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SavePageLayoutRequest {
    /// Must match the current stored revision (`0` when creating the first row).
    pub expected_revision: i64,
    /// Complete page layout document to store.
    pub document: PageLayoutDocument,
}

/// Shared house layout answer for `GET / PUT / DELETE /api/v3/admin/layouts/{page}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SharedPageLayoutResponse {
    /// Board page.
    pub page: PageKey,
    /// Active instance-wide personalization policy.
    pub mode: PersonalizationMode,
    /// Active server policy for sandboxed Code Cards.
    pub code_cards_policy: CodeCardsPolicy,
    /// Whether this viewer may author, import, duplicate, or place personal Code Cards.
    pub can_author_code_cards: bool,
    /// True while the parent app enforces CSP framing rules (`content_security_policy != off`).
    pub csp_enforced: bool,
    /// True when an admin has saved a house layout row; false when showing default.
    pub is_customized: bool,
    /// Optimistic concurrency revision of the shared row (`0` when none).
    pub revision: i64,
    /// When the shared layout was last saved (unix ms), or null when not customized.
    pub updated_at: Option<i64>,
    /// Admin user id who last saved the shared layout, when known.
    pub updated_by_user_id: Option<String>,
    /// Number of users currently holding personal layout overrides for this page.
    pub personal_override_count: u64,
    /// Resolved house layout document.
    pub document: ResolvedPageLayoutDocument,
    /// Availability and catalog metadata for every built-in widget on this page.
    pub builtins: Vec<BuiltinWidgetInfo>,
}

/// Answer for `GET /api/v3/me/layouts/{page}/inherited`: the layout the caller
/// falls back to once their own is dropped, as they would see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct InheritedPageLayoutResponse {
    /// Board page.
    pub page: PageKey,
    /// The house layout under `house_default` or `force` once an admin saved
    /// one, otherwise the built-in default, with per-item availability.
    pub document: ResolvedPageLayoutDocument,
}

/// Answer for `POST /api/v3/admin/layouts/{page}/reset-all`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ResetAllPersonalLayoutsResponse {
    /// Board page whose personal overrides were cleared.
    pub page: PageKey,
    /// Number of users whose personal rows were removed.
    pub cleared_users: u64,
}

/// Built-in default Home layout matching the factory order and default widths:
/// Your Music beside the drop zone on the first row, then one widget a row.
#[must_use]
pub fn default_home_document() -> PageLayoutDocument {
    let mut items: Vec<BoardItem> = BuiltinHomeWidget::ALL
        .into_iter()
        .map(BuiltinHomeWidget::default_item)
        .collect();
    let mut row: u16 = 0;
    let mut used = 0usize;
    for item in &mut items {
        let span = item.width().desktop_tracks();
        if used + span > DESKTOP_TRACKS {
            row += 1;
            used = 0;
        }
        let col = u8::try_from(used).unwrap_or(0);
        item.set_place(Some((col, row)));
        used += span;
    }
    PageLayoutDocument {
        version: DOCUMENT_VERSION,
        show_year_in_review: true,
        items,
        hidden: Vec::new(),
    }
}

/// Default layout for `page`.
#[must_use]
pub fn default_document(page: PageKey) -> PageLayoutDocument {
    match page {
        PageKey::Home => default_home_document(),
    }
}

/// Auto-merge any built-in widget in [`BuiltinHomeWidget::ALL`] that appears in
/// neither `doc.items` nor `doc.hidden` into its registry anchor position.
/// On a board whose widgets are placed, each one merged goes on a new row of
/// its own below the last, so it covers nothing a person placed; on an
/// unplaced board it stays unplaced and the board flows it in list order.
/// Returns the set of built-in widgets that were inserted.
pub fn merge_missing_builtins(doc: &mut PageLayoutDocument) -> HashSet<BuiltinHomeWidget> {
    let mut next_row = doc
        .items
        .iter()
        .filter_map(|item| item.place().1)
        .max()
        .map(|last| last.saturating_add(1));
    let mut present: HashSet<BuiltinHomeWidget> = doc
        .items
        .iter()
        .filter_map(|item| match item {
            BoardItem::Builtin { widget, .. } => Some(*widget),
            BoardItem::Custom { .. } | BoardItem::Card { .. } => None,
        })
        .collect();
    let hidden: HashSet<BuiltinHomeWidget> = doc.hidden.iter().copied().collect();
    let mut used_ids: HashSet<String> = doc.items.iter().map(|item| item.id().to_owned()).collect();
    let mut added = HashSet::new();

    for (registry_idx, widget) in BuiltinHomeWidget::ALL.into_iter().enumerate() {
        if present.contains(&widget) || hidden.contains(&widget) {
            continue;
        }
        let id = unique_builtin_id(widget, &used_ids);
        used_ids.insert(id.clone());
        let mut item = BoardItem::Builtin {
            id,
            widget,
            width: widget.default_width(),
            rows: widget.default_rows(),
            col: None,
            row: None,
        };
        if let Some(row) = next_row.filter(|row| *row <= MAX_ROW) {
            item.set_place(Some((0, row)));
            next_row = Some(row + 1);
        }

        // Anchor immediately after the nearest preceding registry built-in
        // already on the board; else immediately before the nearest following
        // registry built-in; else at the end.
        let insert_at = (0..registry_idx)
            .rev()
            .find_map(|prev_idx| {
                let prev_widget = BuiltinHomeWidget::ALL[prev_idx];
                doc.items.iter().position(|existing| {
                    matches!(existing, BoardItem::Builtin { widget: w, .. } if *w == prev_widget)
                })
                .map(|pos| pos + 1)
            })
            .or_else(|| {
                ((registry_idx + 1)..BuiltinHomeWidget::ALL.len()).find_map(|next_idx| {
                    let next_widget = BuiltinHomeWidget::ALL[next_idx];
                    doc.items.iter().position(|existing| {
                        matches!(existing, BoardItem::Builtin { widget: w, .. } if *w == next_widget)
                    })
                })
            })
            .unwrap_or(doc.items.len());

        doc.items.insert(insert_at, item);
        present.insert(widget);
        added.insert(widget);
    }

    added
}

fn unique_builtin_id(widget: BuiltinHomeWidget, used_ids: &HashSet<String>) -> String {
    let base = widget.default_id();
    if !used_ids.contains(&base) {
        return base;
    }
    let mut suffix = 1usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !used_ids.contains(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use droppedneedle_catalog::discover::sections::{self, Page};

    use super::BuiltinHomeWidget;

    #[test]
    fn home_shelf_builtins_match_discover_home_sections() {
        let entry_cards: BTreeSet<&str> = [
            BuiltinHomeWidget::YourMusicCard.as_str(),
            BuiltinHomeWidget::ImportCard.as_str(),
            BuiltinHomeWidget::NowPlayingCard.as_str(),
            BuiltinHomeWidget::ListeningClock.as_str(),
            BuiltinHomeWidget::DiscoverPreviewCard.as_str(),
        ]
        .into_iter()
        .collect();

        let shelf_builtins: BTreeSet<String> = BuiltinHomeWidget::ALL
            .into_iter()
            .map(BuiltinHomeWidget::as_str)
            .filter(|key| !entry_cards.contains(key))
            .map(str::to_owned)
            .collect();
        let home_sections: BTreeSet<String> =
            sections::of(Page::Home).map(|def| def.key.name()).collect();

        assert_eq!(shelf_builtins.len(), 13);
        assert_eq!(
            shelf_builtins, home_sections,
            "BuiltinHomeWidget shelf variants must match Page::Home SectionKeys 1:1"
        );
    }

    #[test]
    fn sound_and_mastering_home_board_variants_serialize_cleanly() {
        use super::{ShortcutTarget, StatMetric};

        assert_eq!(
            serde_json::to_string(&BuiltinHomeWidget::ListeningClock).unwrap(),
            "\"listening_clock\""
        );
        assert_eq!(
            serde_json::to_string(&ShortcutTarget::Sound).unwrap(),
            "\"sound\""
        );
        assert_eq!(
            serde_json::to_string(&ShortcutTarget::AudioHealth).unwrap(),
            "\"audio_health\""
        );
        for (metric, wire) in [
            (StatMetric::VerifiedLossless, "\"verified_lossless\""),
            (StatMetric::MeanDr, "\"mean_dr\""),
            (StatMetric::SoundAnalysed, "\"sound_analysed\""),
            (StatMetric::AudioHealthIssues, "\"audio_health_issues\""),
        ] {
            assert_eq!(serde_json::to_string(&metric).unwrap(), wire);
        }
    }
}
