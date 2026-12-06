//! Strict write validation and lenient read decoding for page layout documents.

use std::collections::{BTreeMap, HashMap, HashSet};

use droppedneedle_kernel::layouts::PageKey;
use serde::Deserialize;

use super::models::{
    BoardItem, BuiltinHomeWidget, CardSettingValue, CustomWidgetConfig, DESKTOP_TRACKS,
    DOCUMENT_VERSION, LibraryShelfEntity, LibraryShelfSort, MAX_ROW, PageLayoutDocument,
    ShortcutTarget, StatMetric, WidgetWidth, default_document, merge_missing_builtins,
};
use super::service::LayoutError;

/// Maximum total items allowed on a board.
pub const MAX_ITEMS: usize = 30;
/// Maximum custom widgets allowed on a board.
pub const MAX_CUSTOM_WIDGETS: usize = 12;
/// Maximum serialized JSON byte length (matches SQLite `CHECK`).
pub const MAX_DOCUMENT_BYTES: usize = 65_536;
/// Maximum item id byte length.
const MAX_ID_LEN: usize = 64;
/// Maximum optional custom title length in Unicode scalar values.
const MAX_TITLE_CHARS: usize = 60;
/// Maximum genre length in Unicode scalar values.
const MAX_GENRE_CHARS: usize = 80;
/// Maximum format label length in ASCII bytes.
const MAX_FORMAT_BYTES: usize = 16;
/// Maximum entity reference id length in Unicode scalar values.
const MAX_REF_ID_CHARS: usize = 128;
/// Maximum playlist or smart-playlist ids per shelf widget.
const MAX_PLAYLIST_IDS: usize = 12;
/// Maximum per-spot setting overrides on a placed custom card.
const MAX_CARD_SETTINGS: usize = 6;
/// Maximum serialized byte size of a placed custom card's `settings` map.
const MAX_CARD_SETTINGS_BYTES: usize = 4_096;
/// Maximum row height for a placed custom card.
const MAX_CARD_ROWS: u8 = 3;
/// Minimum and maximum shortcut targets per shortcuts widget.
const MIN_SHORTCUTS: usize = 2;
const MAX_SHORTCUTS: usize = 6;
/// Minimum and maximum metrics per stat ticket widget.
const MIN_STAT_METRICS: usize = 1;
const MAX_STAT_METRICS: usize = 4;
/// Inclusive year filter range.
const MIN_YEAR: i32 = 1800;
const MAX_YEAR: i32 = 2100;

fn invalid(message: impl Into<String>, item_id: Option<&str>) -> LayoutError {
    LayoutError::InvalidLayout {
        message: message.into(),
        item_id: item_id.map(str::to_owned),
    }
}

/// Whether `sort` is supported for `entity` by the local library catalog.
#[must_use]
pub const fn library_shelf_sort_allowed(
    entity: LibraryShelfEntity,
    sort: LibraryShelfSort,
) -> bool {
    match entity {
        LibraryShelfEntity::Albums => matches!(
            sort,
            LibraryShelfSort::RecentlyAdded
                | LibraryShelfSort::ReleaseYearDesc
                | LibraryShelfSort::NameAsc
                | LibraryShelfSort::Random
                | LibraryShelfSort::Rediscover
        ),
        LibraryShelfEntity::Artists => matches!(
            sort,
            LibraryShelfSort::NameAsc
                | LibraryShelfSort::MostPlayed
                | LibraryShelfSort::RecentlyAdded
        ),
        LibraryShelfEntity::Tracks => matches!(
            sort,
            LibraryShelfSort::RecentlyAdded | LibraryShelfSort::NameAsc | LibraryShelfSort::Random
        ),
    }
}

/// Strictly validate and normalize `doc`, then serialize to compact JSON
/// within the 64 KiB cap.
pub fn validate_and_serialize(
    mut doc: PageLayoutDocument,
) -> Result<(PageLayoutDocument, String), LayoutError> {
    if doc.version != DOCUMENT_VERSION {
        return Err(invalid(
            format!("Layout document version must be {DOCUMENT_VERSION}."),
            None,
        ));
    }
    if doc.items.len() > MAX_ITEMS {
        return Err(invalid(
            format!("A board may hold at most {MAX_ITEMS} widgets."),
            None,
        ));
    }

    let mut seen_ids: HashSet<String> = HashSet::with_capacity(doc.items.len());
    let mut seen_builtins: HashSet<BuiltinHomeWidget> = HashSet::new();
    let mut custom_count = 0usize;

    for item in &mut doc.items {
        let id = item.id().to_owned();
        validate_item_id(&id)?;
        if !seen_ids.insert(id.clone()) {
            return Err(invalid(format!("Duplicate widget id '{id}'."), Some(&id)));
        }

        let width = item.width();
        let rows = item.rows();

        match item {
            BoardItem::Builtin { widget, .. } => {
                if !seen_builtins.insert(*widget) {
                    return Err(invalid(
                        format!(
                            "Built-in widget '{}' may appear only once.",
                            widget.as_str()
                        ),
                        Some(&id),
                    ));
                }
                if !widget.allowed_widths().contains(&width) {
                    return Err(invalid(
                        format!(
                            "Width is not allowed for built-in widget '{}'.",
                            widget.as_str()
                        ),
                        Some(&id),
                    ));
                }
                validate_rows(rows, widget.max_rows(), &id)?;
            }
            BoardItem::Custom { config, .. } => {
                custom_count += 1;
                if custom_count > MAX_CUSTOM_WIDGETS {
                    return Err(invalid(
                        format!("A board may hold at most {MAX_CUSTOM_WIDGETS} custom widgets."),
                        Some(&id),
                    ));
                }
                if !config.allowed_widths().contains(&width) {
                    return Err(invalid(
                        "Width is not allowed for this custom widget.",
                        Some(&id),
                    ));
                }
                validate_rows(rows, config.max_rows(), &id)?;
                validate_custom_config(config, &id)?;
            }
            BoardItem::Card {
                card_id, settings, ..
            } => {
                custom_count += 1;
                if custom_count > MAX_CUSTOM_WIDGETS {
                    return Err(invalid(
                        format!("A board may hold at most {MAX_CUSTOM_WIDGETS} custom widgets."),
                        Some(&id),
                    ));
                }
                validate_ref_id(card_id, "card_id", &id)?;
                validate_rows(rows, MAX_CARD_ROWS, &id)?;
                validate_card_settings(settings, &id)?;
            }
        }
    }

    validate_placement(&doc.items)?;

    let mut seen_hidden: HashSet<BuiltinHomeWidget> = HashSet::with_capacity(doc.hidden.len());
    for &widget in &doc.hidden {
        if !seen_hidden.insert(widget) {
            return Err(invalid(
                format!(
                    "Built-in widget '{}' is listed twice in hidden.",
                    widget.as_str()
                ),
                None,
            ));
        }
        if seen_builtins.contains(&widget) {
            return Err(invalid(
                format!(
                    "Built-in widget '{}' cannot be both visible and hidden.",
                    widget.as_str()
                ),
                None,
            ));
        }
    }

    let json = serde_json::to_string(&doc).map_err(|error| {
        invalid(
            format!("Layout document could not be encoded: {error}"),
            None,
        )
    })?;
    if json.len() > MAX_DOCUMENT_BYTES {
        return Err(invalid(
            format!("Layout document exceeds the {MAX_DOCUMENT_BYTES}-byte limit."),
            None,
        ));
    }

    Ok((doc, json))
}

/// Why a widget's desktop place cannot be kept.
enum PlaceFault {
    HalfSet,
    OffGrid,
    TooDeep,
}

/// A widget's desktop cell: none when unplaced, the fault when its `col`
/// and `row` cannot stand.
fn desktop_cell(item: &BoardItem) -> Result<Option<(usize, u16)>, PlaceFault> {
    match item.place() {
        (None, None) => Ok(None),
        (Some(col), Some(row)) => {
            if usize::from(col) + item.width().desktop_tracks() > DESKTOP_TRACKS {
                Err(PlaceFault::OffGrid)
            } else if row > MAX_ROW {
                Err(PlaceFault::TooDeep)
            } else {
                Ok(Some((usize::from(col), row)))
            }
        }
        _ => Err(PlaceFault::HalfSet),
    }
}

/// Marks a placed widget's tracks on its row, or says it covers another.
fn claim(
    taken: &mut HashMap<u16, [bool; DESKTOP_TRACKS]>,
    col: usize,
    row: u16,
    span: usize,
) -> bool {
    let tracks = taken.entry(row).or_insert([false; DESKTOP_TRACKS]);
    if tracks[col..col + span].iter().any(|used| *used) {
        return false;
    }
    for used in &mut tracks[col..col + span] {
        *used = true;
    }
    true
}

/// Each placed widget sets both `col` and `row`, fits the four desktop
/// tracks, sits no deeper than [`MAX_ROW`] and covers no other widget.
fn validate_placement(items: &[BoardItem]) -> Result<(), LayoutError> {
    let mut taken = HashMap::new();
    for item in items {
        let id = item.id();
        let cell = desktop_cell(item).map_err(|fault| match fault {
            PlaceFault::HalfSet => invalid("Set both col and row, or neither.", Some(id)),
            PlaceFault::OffGrid => {
                invalid("The widget runs past the board's last column.", Some(id))
            }
            PlaceFault::TooDeep => invalid(format!("Row must be at most {MAX_ROW}."), Some(id)),
        })?;
        if let Some((col, row)) = cell
            && !claim(&mut taken, col, row, item.width().desktop_tracks())
        {
            return Err(invalid("The widget covers another widget.", Some(id)));
        }
    }
    Ok(())
}

fn validate_item_id(id: &str) -> Result<(), LayoutError> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(invalid(
            format!("Widget id must be 1 to {MAX_ID_LEN} characters."),
            Some(id),
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(invalid(
            "Widget id may contain only ASCII letters, digits, '_' and '-'.",
            Some(id),
        ));
    }
    Ok(())
}

fn validate_rows(rows: Option<u8>, max_rows: u8, item_id: &str) -> Result<(), LayoutError> {
    if let Some(count) = rows
        && (count < 1 || count > max_rows)
    {
        return Err(invalid(
            format!("Rows must be between 1 and {max_rows} for this widget."),
            Some(item_id),
        ));
    }
    Ok(())
}

fn validate_optional_title(title: &mut Option<String>, item_id: &str) -> Result<(), LayoutError> {
    if let Some(raw) = title.as_mut() {
        if raw.chars().any(char::is_control) {
            return Err(invalid(
                "Widget title may not contain control characters.",
                Some(item_id),
            ));
        }
        let trimmed = raw.trim();
        let len = trimmed.chars().count();
        if len == 0 || len > MAX_TITLE_CHARS {
            return Err(invalid(
                format!("Widget title must be 1 to {MAX_TITLE_CHARS} characters."),
                Some(item_id),
            ));
        }
        *raw = trimmed.to_owned();
    }
    Ok(())
}

fn validate_ref_id(raw: &mut String, label: &str, item_id: &str) -> Result<(), LayoutError> {
    if raw.chars().any(char::is_control) {
        return Err(invalid(
            format!("{label} may not contain control characters."),
            Some(item_id),
        ));
    }
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > MAX_REF_ID_CHARS {
        return Err(invalid(
            format!("{label} must be 1 to {MAX_REF_ID_CHARS} characters."),
            Some(item_id),
        ));
    }
    *raw = trimmed.to_owned();
    Ok(())
}

fn validate_unique_ref_ids(
    ids: &mut [String],
    label: &str,
    max: usize,
    item_id: &str,
) -> Result<(), LayoutError> {
    if ids.is_empty() || ids.len() > max {
        return Err(invalid(
            format!("Select between 1 and {max} {label}."),
            Some(item_id),
        ));
    }
    let mut seen: HashSet<String> = HashSet::with_capacity(ids.len());
    for entry in ids.iter_mut() {
        validate_ref_id(entry, label, item_id)?;
        if !seen.insert(entry.clone()) {
            return Err(invalid(
                format!("Duplicate entry in {label}."),
                Some(item_id),
            ));
        }
    }
    Ok(())
}

fn validate_genre(raw: &mut String, item_id: &str) -> Result<(), LayoutError> {
    if raw.chars().any(char::is_control) {
        return Err(invalid(
            "Genre may not contain control characters.",
            Some(item_id),
        ));
    }
    let trimmed = raw.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > MAX_GENRE_CHARS {
        return Err(invalid(
            format!("Genre must be 1 to {MAX_GENRE_CHARS} characters."),
            Some(item_id),
        ));
    }
    *raw = trimmed.to_owned();
    Ok(())
}

fn validate_card_settings(
    settings: &BTreeMap<String, CardSettingValue>,
    item_id: &str,
) -> Result<(), LayoutError> {
    if settings.len() > MAX_CARD_SETTINGS {
        return Err(invalid(
            format!("A placed card may override at most {MAX_CARD_SETTINGS} settings."),
            Some(item_id),
        ));
    }
    for (key, value) in settings {
        let valid_key = (1..=32).contains(&key.len())
            && key.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !valid_key {
            return Err(invalid(
                format!("Card setting key '{key}' is not valid."),
                Some(item_id),
            ));
        }
        if let CardSettingValue::Text(text) = value {
            if text.chars().any(char::is_control) {
                return Err(invalid(
                    format!("Card setting '{key}' may not contain control characters."),
                    Some(item_id),
                ));
            }
            if text.chars().count() > 140 {
                return Err(invalid(
                    format!("Card setting '{key}' must be at most 140 characters."),
                    Some(item_id),
                ));
            }
        }
    }
    let encoded_len = serde_json::to_string(settings)
        .map_err(|err| {
            invalid(
                format!("Card settings could not be encoded: {err}"),
                Some(item_id),
            )
        })?
        .len();
    if encoded_len > MAX_CARD_SETTINGS_BYTES {
        return Err(invalid(
            format!("Card settings exceed the {MAX_CARD_SETTINGS_BYTES}-byte limit."),
            Some(item_id),
        ));
    }
    Ok(())
}

fn validate_custom_config(
    config: &mut CustomWidgetConfig,
    item_id: &str,
) -> Result<(), LayoutError> {
    match config {
        CustomWidgetConfig::PlaylistShelf {
            playlist_ids,
            title,
        } => {
            validate_unique_ref_ids(playlist_ids, "playlists", MAX_PLAYLIST_IDS, item_id)?;
            validate_optional_title(title, item_id)?;
        }
        CustomWidgetConfig::SmartPlaylistShelf {
            smart_playlist_ids,
            title,
        } => {
            validate_unique_ref_ids(
                smart_playlist_ids,
                "smart playlists",
                MAX_PLAYLIST_IDS,
                item_id,
            )?;
            validate_optional_title(title, item_id)?;
        }
        CustomWidgetConfig::LibraryShelf {
            entity,
            sort,
            format,
            lossless,
            genre,
            year_from,
            year_to,
            title,
        } => {
            if !library_shelf_sort_allowed(*entity, *sort) {
                return Err(invalid(
                    "Selected sort order is not supported for this library shelf entity.",
                    Some(item_id),
                ));
            }
            match entity {
                LibraryShelfEntity::Albums => {}
                LibraryShelfEntity::Artists => {
                    if format.is_some()
                        || lossless.is_some()
                        || genre.is_some()
                        || year_from.is_some()
                        || year_to.is_some()
                    {
                        return Err(invalid(
                            "Artist shelves do not support format, lossless, genre, or year filters.",
                            Some(item_id),
                        ));
                    }
                }
                LibraryShelfEntity::Tracks => {
                    if year_from.is_some() || year_to.is_some() {
                        return Err(invalid(
                            "Track shelves do not support year_from or year_to filters.",
                            Some(item_id),
                        ));
                    }
                }
            }
            if let Some(raw_format) = format.as_mut() {
                let trimmed = raw_format.trim();
                if trimmed.is_empty()
                    || trimmed.len() > MAX_FORMAT_BYTES
                    || !trimmed
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                {
                    return Err(invalid(
                        "Format filter must be 1 to 16 lowercase letters or digits.",
                        Some(item_id),
                    ));
                }
                *raw_format = trimmed.to_owned();
            }
            if let Some(raw_genre) = genre.as_mut() {
                validate_genre(raw_genre, item_id)?;
            }
            if let Some(y) = *year_from
                && !(MIN_YEAR..=MAX_YEAR).contains(&y)
            {
                return Err(invalid(
                    format!("year_from must be between {MIN_YEAR} and {MAX_YEAR}."),
                    Some(item_id),
                ));
            }
            if let Some(y) = *year_to
                && !(MIN_YEAR..=MAX_YEAR).contains(&y)
            {
                return Err(invalid(
                    format!("year_to must be between {MIN_YEAR} and {MAX_YEAR}."),
                    Some(item_id),
                ));
            }
            if let (Some(from), Some(to)) = (*year_from, *year_to)
                && from > to
            {
                return Err(invalid(
                    "year_from may not be after year_to.",
                    Some(item_id),
                ));
            }
            validate_optional_title(title, item_id)?;
        }
        CustomWidgetConfig::ArtistSpotlight { artist_id, .. } => {
            validate_ref_id(artist_id, "artist_id", item_id)?;
        }
        CustomWidgetConfig::GenreSpotlight { genre } => {
            validate_genre(genre, item_id)?;
        }
        CustomWidgetConfig::Shortcuts { targets, title } => {
            if targets.len() < MIN_SHORTCUTS || targets.len() > MAX_SHORTCUTS {
                return Err(invalid(
                    format!(
                        "Shortcuts must list between {MIN_SHORTCUTS} and {MAX_SHORTCUTS} targets."
                    ),
                    Some(item_id),
                ));
            }
            let mut seen = HashSet::with_capacity(targets.len());
            for &target in targets.iter() {
                if !seen.insert(target) {
                    return Err(invalid("Duplicate shortcut target.", Some(item_id)));
                }
            }
            validate_optional_title(title, item_id)?;
        }
        CustomWidgetConfig::StatTicket { metrics, title } => {
            if metrics.len() < MIN_STAT_METRICS || metrics.len() > MAX_STAT_METRICS {
                return Err(invalid(
                    format!(
                        "Stat ticket must list between {MIN_STAT_METRICS} and {MAX_STAT_METRICS} metrics."
                    ),
                    Some(item_id),
                ));
            }
            let mut seen = HashSet::with_capacity(metrics.len());
            for &metric in metrics.iter() {
                if !seen.insert(metric) {
                    return Err(invalid("Duplicate stat metric.", Some(item_id)));
                }
            }
            validate_optional_title(title, item_id)?;
        }
        CustomWidgetConfig::MyRequests { title } | CustomWidgetConfig::AdminDownloads { title } => {
            validate_optional_title(title, item_id)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Lenient read decoding (forward/rollback safety)
// ---------------------------------------------------------------------------

fn default_version() -> u8 {
    DOCUMENT_VERSION
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct LenientDocument {
    #[serde(default = "default_version")]
    version: u8,
    #[serde(default = "default_true")]
    show_year_in_review: bool,
    #[serde(default)]
    items: Vec<serde_json::Value>,
    #[serde(default)]
    hidden: Vec<serde_json::Value>,
}

/// Mirror of [`CustomWidgetConfig`] without `deny_unknown_fields` so extra
/// fields from a future version never drop a valid stored custom widget.
#[derive(Deserialize)]
#[serde(tag = "widget", rename_all = "snake_case")]
enum LenientCustomWidgetConfig {
    PlaylistShelf {
        playlist_ids: Vec<String>,
        #[serde(default)]
        title: Option<String>,
    },
    SmartPlaylistShelf {
        smart_playlist_ids: Vec<String>,
        #[serde(default)]
        title: Option<String>,
    },
    LibraryShelf {
        entity: LibraryShelfEntity,
        sort: LibraryShelfSort,
        #[serde(default)]
        format: Option<String>,
        #[serde(default)]
        lossless: Option<bool>,
        #[serde(default)]
        genre: Option<String>,
        #[serde(default)]
        year_from: Option<i32>,
        #[serde(default)]
        year_to: Option<i32>,
        #[serde(default)]
        title: Option<String>,
    },
    ArtistSpotlight {
        artist_id: String,
        #[serde(default = "default_true")]
        show_gap: bool,
    },
    GenreSpotlight {
        genre: String,
    },
    Shortcuts {
        targets: Vec<ShortcutTarget>,
        #[serde(default)]
        title: Option<String>,
    },
    StatTicket {
        metrics: Vec<StatMetric>,
        #[serde(default)]
        title: Option<String>,
    },
    MyRequests {
        #[serde(default)]
        title: Option<String>,
    },
    AdminDownloads {
        #[serde(default)]
        title: Option<String>,
    },
}

impl From<LenientCustomWidgetConfig> for CustomWidgetConfig {
    fn from(value: LenientCustomWidgetConfig) -> Self {
        match value {
            LenientCustomWidgetConfig::PlaylistShelf {
                playlist_ids,
                title,
            } => Self::PlaylistShelf {
                playlist_ids,
                title,
            },
            LenientCustomWidgetConfig::SmartPlaylistShelf {
                smart_playlist_ids,
                title,
            } => Self::SmartPlaylistShelf {
                smart_playlist_ids,
                title,
            },
            LenientCustomWidgetConfig::LibraryShelf {
                entity,
                sort,
                format,
                lossless,
                genre,
                year_from,
                year_to,
                title,
            } => Self::LibraryShelf {
                entity,
                sort,
                format,
                lossless,
                genre,
                year_from,
                year_to,
                title,
            },
            LenientCustomWidgetConfig::ArtistSpotlight {
                artist_id,
                show_gap,
            } => Self::ArtistSpotlight {
                artist_id,
                show_gap,
            },
            LenientCustomWidgetConfig::GenreSpotlight { genre } => Self::GenreSpotlight { genre },
            LenientCustomWidgetConfig::Shortcuts { targets, title } => {
                Self::Shortcuts { targets, title }
            }
            LenientCustomWidgetConfig::StatTicket { metrics, title } => {
                Self::StatTicket { metrics, title }
            }
            LenientCustomWidgetConfig::MyRequests { title } => Self::MyRequests { title },
            LenientCustomWidgetConfig::AdminDownloads { title } => Self::AdminDownloads { title },
        }
    }
}

/// Mirror of [`BoardItem`] without `deny_unknown_fields` for lenient reads.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum LenientBoardItem {
    Builtin {
        id: String,
        widget: BuiltinHomeWidget,
        width: WidgetWidth,
        #[serde(default)]
        rows: Option<u8>,
        #[serde(default)]
        col: Option<serde_json::Value>,
        #[serde(default)]
        row: Option<serde_json::Value>,
    },
    Custom {
        id: String,
        width: WidgetWidth,
        #[serde(default)]
        rows: Option<u8>,
        #[serde(default)]
        col: Option<serde_json::Value>,
        #[serde(default)]
        row: Option<serde_json::Value>,
        config: LenientCustomWidgetConfig,
    },
    Card {
        id: String,
        card_id: String,
        width: WidgetWidth,
        #[serde(default)]
        rows: Option<u8>,
        #[serde(default)]
        col: Option<serde_json::Value>,
        #[serde(default)]
        row: Option<serde_json::Value>,
        #[serde(default)]
        settings: BTreeMap<String, serde_json::Value>,
    },
}

/// A stored coordinate that does not read as a whole number in range reads
/// as unset, so a damaged place leaves the widget unplaced, never unreadable.
fn lenient_coord<N: TryFrom<u64>>(raw: Option<serde_json::Value>) -> Option<N> {
    raw?.as_u64().and_then(|value| N::try_from(value).ok())
}

fn lenient_card_settings(
    card_id: &str,
    raw: BTreeMap<String, serde_json::Value>,
) -> BTreeMap<String, CardSettingValue> {
    let mut kept = BTreeMap::new();
    for (key, value) in raw {
        if kept.len() >= MAX_CARD_SETTINGS {
            tracing::warn!(
                card_id = %card_id,
                key = %key,
                max = MAX_CARD_SETTINGS,
                "stored card spot has more settings than allowed; dropping extra key"
            );
            break;
        }
        match serde_json::from_value::<CardSettingValue>(value) {
            Ok(typed) => {
                kept.insert(key, typed);
            }
            Err(err) => {
                tracing::warn!(
                    card_id = %card_id,
                    key = %key,
                    error = %err,
                    "stored card setting value failed to decode; dropping key"
                );
            }
        }
    }
    kept
}

impl From<LenientBoardItem> for BoardItem {
    fn from(value: LenientBoardItem) -> Self {
        match value {
            LenientBoardItem::Builtin {
                id,
                widget,
                width,
                rows,
                col,
                row,
            } => Self::Builtin {
                id,
                widget,
                width,
                rows,
                col: lenient_coord(col),
                row: lenient_coord(row),
            },
            LenientBoardItem::Custom {
                id,
                width,
                rows,
                col,
                row,
                config,
            } => Self::Custom {
                id,
                width,
                rows,
                col: lenient_coord(col),
                row: lenient_coord(row),
                config: config.into(),
            },
            LenientBoardItem::Card {
                id,
                card_id,
                width,
                rows,
                col,
                row,
                settings,
            } => {
                let settings = lenient_card_settings(&card_id, settings);
                Self::Card {
                    id,
                    card_id,
                    width,
                    rows,
                    col: lenient_coord(col),
                    row: lenient_coord(row),
                    settings,
                }
            }
        }
    }
}

/// Result of leniently decoding a stored `document_json`.
pub struct DecodedLayout {
    /// Sanitized layout document normalized to version 1 bounds.
    pub document: PageLayoutDocument,
    /// Built-in widgets that were absent from both stored `items` and stored
    /// `hidden` and were automatically merged into `document.items`.
    pub auto_merged: HashSet<BuiltinHomeWidget>,
}

/// Clamp a stored item's width, rows, and entity-specific config into valid v1
/// bounds so a rollback from a newer version never leaves a user unable to save.
fn normalize_lenient_item(page: PageKey, item: &mut BoardItem) {
    match item {
        BoardItem::Builtin {
            id,
            widget,
            width,
            rows,
            ..
        } => {
            if !widget.allowed_widths().contains(width) {
                let fallback = widget.default_width();
                tracing::warn!(
                    page = page.as_str(),
                    id = id.as_str(),
                    widget = widget.as_str(),
                    "clamping out-of-range stored width on built-in widget"
                );
                *width = fallback;
            }
            let max_rows = widget.max_rows();
            if let Some(count) = *rows {
                if count == 0 {
                    tracing::warn!(
                        page = page.as_str(),
                        id = id.as_str(),
                        "clearing zero rows on stored built-in widget"
                    );
                    *rows = None;
                } else if count > max_rows {
                    tracing::warn!(
                        page = page.as_str(),
                        id = id.as_str(),
                        max_rows,
                        "clamping out-of-range stored rows on built-in widget"
                    );
                    *rows = Some(max_rows);
                }
            }
        }
        BoardItem::Custom {
            id,
            width,
            rows,
            config,
            ..
        } => {
            if !config.allowed_widths().contains(width) {
                let fallback = config.default_width();
                tracing::warn!(
                    page = page.as_str(),
                    id = id.as_str(),
                    "clamping out-of-range stored width on custom widget"
                );
                *width = fallback;
            }
            let max_rows = config.max_rows();
            if let Some(count) = *rows {
                if count == 0 {
                    tracing::warn!(
                        page = page.as_str(),
                        id = id.as_str(),
                        "clearing zero rows on stored custom widget"
                    );
                    *rows = None;
                } else if count > max_rows {
                    tracing::warn!(
                        page = page.as_str(),
                        id = id.as_str(),
                        max_rows,
                        "clamping out-of-range stored rows on custom widget"
                    );
                    *rows = Some(max_rows);
                }
            }
            if let CustomWidgetConfig::LibraryShelf {
                entity,
                sort,
                format,
                lossless,
                genre,
                year_from,
                year_to,
                ..
            } = config
            {
                if !library_shelf_sort_allowed(*entity, *sort) {
                    tracing::warn!(
                        page = page.as_str(),
                        id = id.as_str(),
                        "resetting unsupported stored LibraryShelf sort to recently_added"
                    );
                    *sort = LibraryShelfSort::RecentlyAdded;
                }
                match entity {
                    LibraryShelfEntity::Albums => {}
                    LibraryShelfEntity::Artists => {
                        if format.is_some()
                            || lossless.is_some()
                            || genre.is_some()
                            || year_from.is_some()
                            || year_to.is_some()
                        {
                            tracing::warn!(
                                page = page.as_str(),
                                id = id.as_str(),
                                "stripping unsupported stored filters on artist LibraryShelf"
                            );
                            *format = None;
                            *lossless = None;
                            *genre = None;
                            *year_from = None;
                            *year_to = None;
                        }
                    }
                    LibraryShelfEntity::Tracks => {
                        if year_from.is_some() || year_to.is_some() {
                            tracing::warn!(
                                page = page.as_str(),
                                id = id.as_str(),
                                "stripping unsupported stored year filters on track LibraryShelf"
                            );
                            *year_from = None;
                            *year_to = None;
                        }
                    }
                }
                if let Some(y) = *year_from
                    && !(MIN_YEAR..=MAX_YEAR).contains(&y)
                {
                    *year_from = None;
                }
                if let Some(y) = *year_to
                    && !(MIN_YEAR..=MAX_YEAR).contains(&y)
                {
                    *year_to = None;
                }
                if let (Some(from), Some(to)) = (*year_from, *year_to)
                    && from > to
                {
                    *year_from = None;
                    *year_to = None;
                }
            }
        }
        BoardItem::Card { id, rows, .. } => {
            if let Some(count) = *rows {
                if count == 0 {
                    tracing::warn!(
                        page = page.as_str(),
                        id = id.as_str(),
                        "clearing zero rows on stored custom card"
                    );
                    *rows = None;
                } else if count > MAX_CARD_ROWS {
                    tracing::warn!(
                        page = page.as_str(),
                        id = id.as_str(),
                        max_rows = MAX_CARD_ROWS,
                        "clamping out-of-range stored rows on custom card"
                    );
                    *rows = Some(MAX_CARD_ROWS);
                }
            }
        }
    }
}

/// Unplaces a stored widget whose place cannot stand (half set, off the
/// grid, too deep, or on another widget's tracks), after its width was
/// clamped; the board then flows it in list order.
fn clear_broken_places(page: PageKey, items: &mut [BoardItem]) {
    let mut taken = HashMap::new();
    for item in items {
        let kept = match desktop_cell(item) {
            Ok(None) => continue,
            Ok(Some((col, row))) => claim(&mut taken, col, row, item.width().desktop_tracks()),
            Err(_) => false,
        };
        if !kept {
            tracing::warn!(
                page = page.as_str(),
                id = item.id(),
                "clearing a stored widget place that cannot stand"
            );
            item.set_place(None);
        }
    }
}

/// Decode a stored `document_json` leniently: unknown or removed widget
/// variants and unknown hidden entries are dropped with a warning, version and
/// per-widget bounds are normalized to valid v1 limits for rollback safety, and
/// any registry built-in absent from both `items` and `hidden` is merged into
/// its registry anchor.
#[must_use]
pub fn decode_lenient(page: PageKey, raw: &str) -> DecodedLayout {
    let parsed: LenientDocument = match serde_json::from_str(raw) {
        Ok(doc) => doc,
        Err(error) => {
            tracing::warn!(
                page = page.as_str(),
                %error,
                "stored page layout JSON could not be decoded; using default"
            );
            return DecodedLayout {
                document: default_document(page),
                auto_merged: HashSet::new(),
            };
        }
    };

    if parsed.version != DOCUMENT_VERSION {
        tracing::warn!(
            page = page.as_str(),
            stored_version = parsed.version,
            normalized_version = DOCUMENT_VERSION,
            "normalizing stored page layout version to current schema version"
        );
    }

    let mut items = Vec::with_capacity(parsed.items.len().min(MAX_ITEMS));
    let mut seen_ids = HashSet::new();
    let mut seen_builtins = HashSet::new();
    let mut custom_count = 0usize;

    for raw_item in parsed.items {
        if items.len() >= MAX_ITEMS {
            tracing::warn!(
                page = page.as_str(),
                max_items = MAX_ITEMS,
                "truncating stored page layout items past board limit"
            );
            break;
        }
        match serde_json::from_value::<LenientBoardItem>(raw_item) {
            Ok(lenient) => {
                let mut item = BoardItem::from(lenient);
                if validate_item_id(item.id()).is_err() {
                    tracing::warn!(
                        page = page.as_str(),
                        id = item.id(),
                        "dropping stored widget with invalid id"
                    );
                    continue;
                }
                if !seen_ids.insert(item.id().to_owned()) {
                    tracing::warn!(
                        page = page.as_str(),
                        id = item.id(),
                        "dropping duplicate widget id from stored layout"
                    );
                    continue;
                }
                match &item {
                    BoardItem::Builtin { widget, .. } => {
                        if !seen_builtins.insert(*widget) {
                            tracing::warn!(
                                page = page.as_str(),
                                widget = widget.as_str(),
                                "dropping duplicate built-in widget from stored layout"
                            );
                            continue;
                        }
                    }
                    BoardItem::Custom { .. } | BoardItem::Card { .. } => {
                        if custom_count >= MAX_CUSTOM_WIDGETS {
                            tracing::warn!(
                                page = page.as_str(),
                                id = item.id(),
                                max_custom = MAX_CUSTOM_WIDGETS,
                                "truncating stored custom widgets past board limit"
                            );
                            continue;
                        }
                        custom_count += 1;
                    }
                }
                normalize_lenient_item(page, &mut item);
                items.push(item);
            }
            Err(error) => {
                tracing::warn!(
                    page = page.as_str(),
                    %error,
                    "dropping unknown or unreadable widget from stored page layout"
                );
            }
        }
    }

    clear_broken_places(page, &mut items);

    let mut hidden = Vec::with_capacity(parsed.hidden.len());
    let mut seen_hidden = HashSet::new();
    for raw_hidden in parsed.hidden {
        match serde_json::from_value::<BuiltinHomeWidget>(raw_hidden) {
            Ok(widget) => {
                if !seen_builtins.contains(&widget) && seen_hidden.insert(widget) {
                    hidden.push(widget);
                }
            }
            Err(error) => {
                tracing::warn!(
                    page = page.as_str(),
                    %error,
                    "dropping unknown hidden built-in widget from stored page layout"
                );
            }
        }
    }

    let mut doc = PageLayoutDocument {
        version: DOCUMENT_VERSION,
        show_year_in_review: parsed.show_year_in_review,
        items,
        hidden,
    };
    let auto_merged = merge_missing_builtins(&mut doc);
    if doc.items.len() > MAX_ITEMS {
        doc.items.truncate(MAX_ITEMS);
    }
    DecodedLayout {
        document: doc,
        auto_merged,
    }
}

#[cfg(test)]
mod tests {
    use droppedneedle_kernel::layouts::PageKey;
    use serde_json::{Value, json};

    use super::decode_lenient;
    use crate::layouts::models::BoardItem;

    fn placed(widget: &str, width: &str, col: Option<u8>, row: Option<u16>) -> Value {
        let mut item = json!({
            "kind": "builtin",
            "id": format!("bi_{widget}"),
            "widget": widget,
            "width": width,
        });
        if let Some(col) = col {
            item["col"] = json!(col);
        }
        if let Some(row) = row {
            item["row"] = json!(row);
        }
        item
    }

    #[test]
    fn a_stored_place_that_cannot_stand_reads_as_unplaced() {
        let raw = json!({
            "version": 1,
            "items": [
                placed("your_music_card", "three_quarter", Some(0), Some(0)),
                placed("import_card", "quarter", Some(2), Some(0)),
                placed("popular_albums", "full", Some(2), Some(1)),
                placed("trending_artists", "full", Some(0), None),
                { "kind": "builtin", "id": "bi_recently_added", "widget": "recently_added",
                  "width": "full", "col": "left", "row": -1 },
                placed("genre_list", "half", Some(2), Some(9)),
            ],
            "hidden": [],
        });
        let doc = decode_lenient(PageKey::Home, &raw.to_string()).document;
        let place_of = |id: &str| {
            doc.items
                .iter()
                .find(|item| item.id() == id)
                .map(BoardItem::place)
        };
        assert_eq!(place_of("bi_your_music_card"), Some((Some(0), Some(0))));
        assert_eq!(place_of("bi_import_card"), Some((None, None)));
        assert_eq!(place_of("bi_popular_albums"), Some((None, None)));
        assert_eq!(place_of("bi_trending_artists"), Some((None, None)));
        assert_eq!(place_of("bi_recently_added"), Some((None, None)));
        assert_eq!(place_of("bi_genre_list"), Some((Some(2), Some(9))));
        // a built-in the stored board lacks goes on a row of its own below the last
        assert_eq!(place_of("bi_now_playing_card"), Some((Some(0), Some(10))));
        assert_eq!(place_of("bi_weekly_exploration"), Some((Some(0), Some(12))));
    }
}
