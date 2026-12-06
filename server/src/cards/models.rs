//! Domain types, closed visual/code card schemas, capability summaries, and
//! HTTP DTOs for reusable custom Home cards and card-private KV state.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::layouts::models::{CardSettingValue, WidgetWidth};

/// Current custom card schema version.
pub const CARD_SCHEMA_VERSION: i64 = 1;
/// Maximum personal cards a single user may save.
pub const MAX_PERSONAL_CARDS: u32 = 20;
/// Maximum house cards an instance may save.
pub const MAX_HOUSE_CARDS: u32 = 20;
/// Maximum `kind = 'code'` (or custom-code visual) card spots allowed on one board.
pub const MAX_CODE_CARDS_PER_BOARD: u32 = 4;
/// Maximum raw Code HTML or serialized Visual JSON size in bytes.
pub const MAX_DEFINITION_BYTES: u32 = 65_536;
/// Maximum JSON-encoded `definition_json` bytes stored in SQLite (matches CHECK).
pub const MAX_STORED_DEFINITION_BYTES: usize = 131_200;
/// Maximum sealed `custom` code blocks allowed inside one visual card.
pub const MAX_VISUAL_CUSTOM_BLOCKS: usize = 3;
/// Maximum raw HTML bytes inside a single visual `custom` code block.
pub const MAX_CUSTOM_BLOCK_HTML_BYTES: usize = 16_384;
/// Minimum iframe height in CSS pixels for a visual `custom` code block.
pub const MIN_CUSTOM_BLOCK_HEIGHT: u16 = 40;
/// Maximum iframe height in CSS pixels for a visual `custom` code block.
pub const MAX_CUSTOM_BLOCK_HEIGHT: u16 = 480;
/// Default iframe height in CSS pixels for a visual `custom` code block.
pub const DEFAULT_CUSTOM_BLOCK_HEIGHT: u16 = 112;
/// Maximum JSON-encoded `capabilities_json` bytes stored in SQLite (matches CHECK).
pub const MAX_CAPABILITIES_BYTES: usize = 4_096;
/// Maximum KV keys per `(user_id, card_id)`.
pub const MAX_STATE_KEYS: u32 = 32;
/// Maximum single KV value JSON bytes (matches SQLite CHECK).
pub const MAX_STATE_VALUE_BYTES: usize = 16_384;
/// Maximum total KV value JSON bytes per `(user_id, card_id)`.
pub const MAX_STATE_TOTAL_BYTES: u32 = 65_536;

/// Ownership scope of a saved custom card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CustomCardScope {
    /// Owned by one user (`owner_user_id IS NOT NULL`).
    Personal,
    /// Shared instance snapshot managed by admins (`owner_user_id IS NULL`).
    House,
}

droppedneedle_kernel::spelled!(CustomCardScope {
    Personal => "personal",
    House => "house",
});

/// Rendering kind of a saved custom card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CustomCardKind {
    /// Native Svelte visual composer tree (zero script execution).
    Visual,
    /// Self-contained HTML/CSS/JS document running inside the sealed iframe runtime.
    Code,
}

droppedneedle_kernel::spelled!(CustomCardKind {
    Visual => "visual",
    Code => "code",
});

/// Visual plate stock behind a custom card on Home.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardStock {
    /// Transparent unboxed plate matching native Home widgets.
    #[default]
    Plain,
    /// Crisp bordered card plate.
    Bordered,
    /// Light paper card stock (disallowed at `full` width).
    Paper,
    /// Torn paper edge stock (visual cards only; disallowed at `full` width).
    Torn,
}

droppedneedle_kernel::spelled!(CardStock {
    Plain => "plain",
    Bordered => "bordered",
    Paper => "paper",
    Torn => "torn",
});

impl CardStock {
    /// Whether this stock may sit at `full` board width.
    #[must_use]
    pub const fn allows_full_width(self) -> bool {
        !matches!(self, Self::Paper | Self::Torn)
    }

    /// Whether this stock is allowed for `kind = 'code'` cards.
    #[must_use]
    pub const fn allowed_for_code(self) -> bool {
        !matches!(self, Self::Torn)
    }
}

/// How a custom card entered the library.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CustomCardSource {
    /// Created directly in Card Studio or the Code Card editor.
    #[default]
    Authored,
    /// Converted one-way from a visual card via "Open as code".
    Ejected,
    /// Imported from a `.dncard.html` or `.dncard.json` file or paste.
    Imported,
    /// Snapshotted into the shared house library by an admin.
    HouseCopy,
}

droppedneedle_kernel::spelled!(CustomCardSource {
    Authored => "authored",
    Ejected => "ejected",
    Imported => "imported",
    HouseCopy => "house_copy",
});

/// Wire format of an admin-configured named read-only external feed (`app_card_feeds`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardFeedFormat {
    /// JSON payload parsed and returned as structured JSON.
    Json,
    /// RSS 2.0 or Atom 1.0 XML sanitized to plain-text JSON items.
    Rss,
}

droppedneedle_kernel::spelled!(CardFeedFormat {
    Json => "json",
    Rss => "rss",
});

/// Scope filter for `GET /api/v3/custom-cards`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardListScope {
    /// Caller's personal cards and all house cards.
    #[default]
    All,
    /// Caller's personal cards only.
    Personal,
    /// Shared house cards only.
    House,
}

/// Query parameters for `GET /api/v3/custom-cards`.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListCardsQuery {
    /// Which scope of cards to list (`all`, `personal`, or `house`).
    #[serde(default)]
    pub scope: CardListScope,
}

/// HTTP method declared by a code card's plugin route capability.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "UPPERCASE")]
pub enum PluginMethod {
    Get,
    Post,
    Delete,
}

/// One opted-in plugin route declared in a code card's manifest.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CardPluginCapability {
    /// Plugin slug (`^[a-z0-9][a-z0-9-]{0,31}$`).
    pub plugin: String,
    /// HTTP method (`GET`, `POST`, or `DELETE`).
    pub method: PluginMethod,
    /// Route path within the plugin (`^[a-z0-9][a-z0-9/_-]{0,63}$`).
    pub path: String,
}

/// Click-gated action a code card may request from the host bridge.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CardAction {
    Play,
    Queue,
    Control,
    Open,
    Favorite,
    Rate,
}

/// Field type for one per-spot card setting declared in a manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CardSettingKind {
    Artist,
    Genre,
    Playlist,
    Text,
    Number,
    Switch,
    Choice,
}

/// Schema of one per-spot setting declared in a code card's manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CardSettingSpec {
    /// Setting identifier (`^[a-z][a-z0-9_]{0,31}$`).
    pub id: String,
    /// Control kind rendered by the host.
    #[serde(rename = "type")]
    pub kind: CardSettingKind,
    /// Short human label (`1..=40` chars).
    pub label: String,
    /// Default value used when a board spot has not overridden this setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<CardSettingValue>,
    /// Allowed options when `type = "choice"` (`2..=12` items).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Optional minimum integer when `type = "number"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<i64>,
    /// Optional maximum integer when `type = "number"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<i64>,
    /// Optional maximum text length when `type = "text"` (`1..=140`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_length: Option<u32>,
}

/// Lightweight capability summary persisted in `capabilities_json` and
/// attached to summaries, details, and resolved Home board items so arrange
/// mode and trust receipts never have to fetch full card definitions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CardCapabilities {
    /// Declared built-in read-only data feeds (`snake_case` canonical IDs).
    #[serde(default)]
    pub reads: Vec<String>,
    /// Declared click-gated bridge actions.
    #[serde(default)]
    pub does: Vec<CardAction>,
    /// Whether the card declares per-(user, card) KV storage access.
    #[serde(default)]
    pub storage: bool,
    /// Declared opted-in publisher plugin routes.
    #[serde(default)]
    pub plugins: Vec<CardPluginCapability>,
    /// Declared admin-configured named external feed slugs.
    #[serde(default)]
    pub feeds: Vec<String>,
    /// Declared per-spot configurable settings (max 6).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<CardSettingSpec>,
    /// Supported board widths for this card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sizes: Vec<WidgetWidth>,
    /// Supported row heights (`1..=3`) for this card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<u8>,
    /// True when any declared read or visual source depends on personal-only
    /// data (`smart_playlists.*`) that cannot be saved on a `scope = 'house'` card.
    #[serde(default)]
    pub uses_personal_sources: bool,
    /// True when a visual card contains at least one sealed `custom` code block.
    #[serde(default)]
    pub has_custom_code: bool,
}

// ---------------------------------------------------------------------------
// Closed Visual Card Studio schema
// ---------------------------------------------------------------------------

/// Column ratio preset for one horizontal band in a visual card.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
pub enum VisualBandRatio {
    /// One full-width column.
    #[default]
    #[serde(rename = "1")]
    One,
    /// Two equal columns.
    #[serde(rename = "1:1")]
    Equal2,
    /// Two columns weighted 2:1.
    #[serde(rename = "2:1")]
    TwoOne,
    /// Two columns weighted 1:2.
    #[serde(rename = "1:2")]
    OneTwo,
    /// Three equal columns.
    #[serde(rename = "1:1:1")]
    Equal3,
}

impl VisualBandRatio {
    /// Number of columns required by this ratio preset.
    #[must_use]
    pub const fn column_count(self) -> usize {
        match self {
            Self::One => 1,
            Self::Equal2 | Self::TwoOne | Self::OneTwo => 2,
            Self::Equal3 => 3,
        }
    }
}

/// Breakpoint visibility chip for one visual block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VisualBreakpoint {
    Quarter,
    Half,
    ThreeQuarter,
    Full,
    Phone,
}

/// Closed list of native Controlled Chaos blocks (plus the sealed `custom`
/// code block) available in Card Studio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VisualBlockKind {
    Kicker,
    Headline,
    Note,
    Figure,
    Meter,
    Tags,
    Cover,
    Shelf,
    NowPlaying,
    Gig,
    Buttons,
    Rule,
    Custom,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Sealed HTML/CSS/JS payload and declared capabilities for a visual `custom` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomBlockCode {
    /// Self-contained HTML/CSS/JS fragment run inside the sealed card runtime.
    pub html: String,
    /// Optional height in CSS pixels (`40..=480`; defaults to `112`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u16>,
    /// Declared built-in read-only data feeds (`snake_case` canonical IDs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Declared click-gated bridge actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub does: Vec<CardAction>,
    /// Whether this custom block declares per-(user, card) KV storage access.
    #[serde(default, skip_serializing_if = "is_false")]
    pub storage: bool,
    /// Declared opted-in publisher plugin routes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<CardPluginCapability>,
    /// Declared admin-configured named external feed slugs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feeds: Vec<String>,
}

/// One card-level data binding (`A`, `B`, or `C`) shared across blocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VisualSource {
    /// Local source key referenced by blocks (`^[a-z][a-z0-9_]{0,15}$`).
    pub id: String,
    /// Canonical built-in read ID (from the verified `reads` table).
    pub read: String,
    /// Optional query parameters for the read (filters, sort, cadence, entity id).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, CardSettingValue>,
    /// Optional human-readable name hint kept across portable export/import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One native block placed inside a visual card column.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VisualBlock {
    /// Unique block identifier within the card (`1..=32` safe ASCII chars).
    pub id: String,
    /// Closed native block component kind.
    pub kind: VisualBlockKind,
    /// Optional card-level source id this block binds to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Optional field name within the bound source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// Optional static plain text (e.g. kicker, headline, or note copy).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Optional breakpoints at which this block appears (empty means all).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub show_at: Vec<VisualBreakpoint>,
    /// Optional typed display options for the block.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, CardSettingValue>,
    /// Sealed code payload required when `kind == "custom"` and forbidden otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<CustomBlockCode>,
}

/// One vertical stack of blocks inside a band.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VisualColumn {
    /// Ordered blocks stacked top to bottom.
    #[serde(default)]
    pub blocks: Vec<VisualBlock>,
}

/// One horizontal band of 1-3 columns in a visual card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VisualBand {
    /// Unique band identifier within the card (`1..=32` safe ASCII chars).
    pub id: String,
    /// Column width ratio preset.
    #[serde(default)]
    pub ratio: VisualBandRatio,
    /// Columns in left-to-right order (length must match `ratio`).
    pub columns: Vec<VisualColumn>,
}

/// Closed JSON definition for a visual card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VisualCardDefinition {
    /// Visual card schema version (must be `1`).
    pub version: u8,
    /// Up to 3 shared card-level data sources.
    #[serde(default)]
    pub sources: Vec<VisualSource>,
    /// 1 to 4 stacked layout bands.
    pub bands: Vec<VisualBand>,
}

/// Stored card definition discriminated by `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CardDefinition {
    /// Native visual card tree built from bands and blocks.
    Visual(VisualCardDefinition),
    /// Single-file HTML/CSS/JS document containing `<script type="application/json" id="dn-card">`.
    Code { html: String },
}

impl CardDefinition {
    /// Matching [`CustomCardKind`] for this definition variant.
    #[must_use]
    pub const fn kind(&self) -> CustomCardKind {
        match self {
            Self::Visual(_) => CustomCardKind::Visual,
            Self::Code { .. } => CustomCardKind::Code,
        }
    }
}

// ---------------------------------------------------------------------------
// API Request / Response DTOs
// ---------------------------------------------------------------------------

fn default_width_half() -> WidgetWidth {
    WidgetWidth::Half
}

fn default_rows_one() -> u8 {
    1
}

/// Server-enforced limits returned alongside custom card listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CustomCardLimits {
    pub max_personal: u32,
    pub max_house: u32,
    pub max_code_per_board: u32,
    pub max_definition_bytes: u32,
}

impl Default for CustomCardLimits {
    fn default() -> Self {
        Self {
            max_personal: MAX_PERSONAL_CARDS,
            max_house: MAX_HOUSE_CARDS,
            max_code_per_board: MAX_CODE_CARDS_PER_BOARD,
            max_definition_bytes: MAX_DEFINITION_BYTES,
        }
    }
}

/// Lightweight custom card metadata returned by `GET /api/v3/custom-cards`
/// (omits `definition`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CustomCardSummary {
    pub id: String,
    pub scope: CustomCardScope,
    pub kind: CustomCardKind,
    pub stock: CardStock,
    pub title: String,
    pub description: String,
    pub schema_version: i64,
    pub revision: i64,
    pub default_width: WidgetWidth,
    pub default_rows: u8,
    pub capabilities: CardCapabilities,
    pub content_hash: String,
    pub source_kind: CustomCardSource,
    pub created_at: i64,
    pub updated_at: i64,
    /// Admin who last updated a house card, when known (omitted for non-admins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by_user_id: Option<String>,
    /// Number of spots on shared house layouts referencing this house card
    /// (populated for admins on `scope = 'house'` cards only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placed_house_spots: Option<u64>,
    /// Number of distinct users whose personal Home layouts place this house
    /// card (populated for admins on `scope = 'house'` cards only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placed_member_homes: Option<u64>,
}

/// List answer for `GET /api/v3/custom-cards`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CustomCardListResponse {
    pub items: Vec<CustomCardSummary>,
    pub limits: CustomCardLimits,
}

/// Full custom card record including `definition` returned by `GET/POST/PUT`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CustomCardDetail {
    pub id: String,
    pub scope: CustomCardScope,
    pub kind: CustomCardKind,
    pub stock: CardStock,
    pub title: String,
    pub description: String,
    pub schema_version: i64,
    pub revision: i64,
    pub default_width: WidgetWidth,
    pub default_rows: u8,
    pub capabilities: CardCapabilities,
    pub content_hash: String,
    pub source_kind: CustomCardSource,
    pub created_at: i64,
    pub updated_at: i64,
    /// Admin who last updated a house card, when known (omitted for non-admins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by_user_id: Option<String>,
    pub definition: CardDefinition,
}

/// Client-selectable provenance when creating a card directly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreateCardSource {
    #[default]
    Authored,
    Ejected,
}

impl From<CreateCardSource> for CustomCardSource {
    fn from(source: CreateCardSource) -> Self {
        match source {
            CreateCardSource::Authored => Self::Authored,
            CreateCardSource::Ejected => Self::Ejected,
        }
    }
}

/// Request body for `POST /api/v3/custom-cards` and `POST /api/v3/admin/custom-cards`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCustomCardRequest {
    pub kind: CustomCardKind,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub stock: CardStock,
    #[serde(default = "default_width_half")]
    pub default_width: WidgetWidth,
    #[serde(default = "default_rows_one")]
    pub default_rows: u8,
    #[serde(default)]
    pub source_kind: CreateCardSource,
    pub definition: CardDefinition,
}

/// Request body for `PUT /api/v3/custom-cards/{card_id}` and `PUT /api/v3/admin/custom-cards/{card_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateCustomCardRequest {
    /// Must match the stored card revision (`409 STALE_REVISION` otherwise).
    pub expected_revision: i64,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub stock: CardStock,
    #[serde(default = "default_width_half")]
    pub default_width: WidgetWidth,
    #[serde(default = "default_rows_one")]
    pub default_rows: u8,
    pub definition: CardDefinition,
}

/// Optional request body for `POST /api/v3/custom-cards/{card_id}/duplicate`
/// and `POST /api/v3/admin/custom-cards/{card_id}/clone-to-house`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DuplicateCustomCardRequest {
    #[serde(default)]
    pub title: Option<String>,
}

/// Answer for `GET /api/v3/custom-cards/{card_id}/export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExportCustomCardResponse {
    pub filename: String,
    pub media_type: String,
    pub content: String,
}

/// Request body for `POST /api/v3/custom-cards/import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportCustomCardRequest {
    /// Raw `.dncard.html` or `.dncard.json` document.
    pub content: String,
}

/// Portable `.dncard.json` wrapper for exporting/importing visual cards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableVisualCardFile {
    pub format: String,
    pub version: u8,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub stock: CardStock,
    #[serde(default = "default_width_half")]
    pub default_width: WidgetWidth,
    #[serde(default = "default_rows_one")]
    pub default_rows: u8,
    pub definition: VisualCardDefinition,
}

/// Admin usage summary for `GET /api/v3/admin/custom-cards/usage`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CustomCardUsageResponse {
    /// Number of placed Code Card spots on admins' personal Homes.
    pub code_spots_admin_homes: u64,
    /// Number of placed Code Card spots on non-admin members' personal Homes.
    pub code_spots_member_homes: u64,
    /// Number of placed Code Card spots on shared house layouts.
    pub code_spots_house: u64,
    /// Total personal visual cards saved across all users.
    pub personal_visual_cards: u64,
    /// Total personal code cards saved across all users.
    pub personal_code_cards: u64,
    /// Total house visual cards saved.
    pub house_visual_cards: u64,
    /// Total house code cards saved.
    pub house_code_cards: u64,
}

// ---------------------------------------------------------------------------
// Card-private KV state DTOs
// ---------------------------------------------------------------------------

/// Answer for `GET /api/v3/custom-cards/{card_id}/state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CardStateResponse {
    pub entries: BTreeMap<String, serde_json::Value>,
    pub key_count: u32,
    pub total_bytes: u32,
    pub max_keys: u32,
    pub max_total_bytes: u32,
}

/// Request body for `PUT /api/v3/custom-cards/{card_id}/state/{key}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetCardStateRequest {
    pub value: serde_json::Value,
}

/// Answer for `PUT /api/v3/custom-cards/{card_id}/state/{key}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SetCardStateResponse {
    pub key: String,
    pub value: serde_json::Value,
    pub key_count: u32,
    pub total_bytes: u32,
}

/// Whether a card executes custom script (either a full Code Card or a visual
/// card containing at least one sealed `custom` code block).
#[must_use]
pub const fn card_runs_code(kind: CustomCardKind, capabilities: &CardCapabilities) -> bool {
    matches!(kind, CustomCardKind::Code) || capabilities.has_custom_code
}

/// Compact metadata for one card row resolved by `LayoutStore` during layout
/// reads and writes without fetching `definition_json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCardMeta {
    pub id: String,
    pub scope: CustomCardScope,
    pub kind: CustomCardKind,
    pub stock: CardStock,
    pub title: String,
    pub content_hash: String,
    pub capabilities: CardCapabilities,
}

impl ResolvedCardMeta {
    /// Whether this card executes custom script and is therefore governed by
    /// `code_cards_policy` and `MAX_CODE_CARDS_PER_BOARD`.
    #[must_use]
    pub const fn runs_code(&self) -> bool {
        card_runs_code(self.kind, &self.capabilities)
    }
}
