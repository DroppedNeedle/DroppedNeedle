//! Statements for `app_custom_cards`, `app_custom_card_state`, layout spot
//! stripping on delete, and admin custom-card usage statistics.

use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::layouts::PageKey;

use super::models::{CardFeedFormat, CardStock, CustomCardKind, CustomCardScope, CustomCardSource};
use crate::layouts::models::WidgetWidth;

droppedneedle_kernel::sql! {
    /// Summary columns of `app_custom_cards` (omits `definition_json`).
    fragment SUMMARY_COLS = "id, owner_user_id, updated_by_user_id, scope, kind, stock, \
        title, description, schema_version, revision, default_width, default_rows, \
        capabilities_json, content_hash, source_kind, created_at, updated_at";

    /// Full columns of `app_custom_cards` including `definition_json`.
    fragment DETAIL_COLS = "id, owner_user_id, updated_by_user_id, scope, kind, stock, \
        title, description, schema_version, revision, default_width, default_rows, \
        capabilities_json, definition_json, content_hash, source_kind, created_at, updated_at";

    /// Caller `?1`'s personal cards, newest updated first.
    pub(super) LIST_PERSONAL_CARDS = "SELECT " + SUMMARY_COLS + " \
        FROM app_custom_cards \
        WHERE scope = 'personal' AND owner_user_id = ?1 \
        ORDER BY updated_at DESC, id ASC";

    /// Shared house cards, newest updated first.
    pub(super) LIST_HOUSE_CARDS = "SELECT " + SUMMARY_COLS + " \
        FROM app_custom_cards \
        WHERE scope = 'house' \
        ORDER BY updated_at DESC, id ASC";

    /// Caller `?1`'s personal cards and all shared house cards, newest updated first.
    pub(super) LIST_ALL_CARDS = "SELECT " + SUMMARY_COLS + " \
        FROM app_custom_cards \
        WHERE (scope = 'personal' AND owner_user_id = ?1) OR scope = 'house' \
        ORDER BY updated_at DESC, id ASC";

    /// Placement counts for every house card across shared house layouts and
    /// distinct member personal layouts (admin summary metadata).
    pub(super) HOUSE_PLACEMENT_COUNTS = "SELECT \
        c.id AS card_id, \
        (SELECT COUNT(*) \
         FROM app_shared_page_layouts s \
         JOIN json_each(s.document_json, '$.items') j \
         WHERE json_extract(j.value, '$.kind') = 'card' \
           AND json_extract(j.value, '$.card_id') = c.id) AS placed_house_spots, \
        (SELECT COUNT(DISTINCT l.user_id) \
         FROM app_page_layouts l \
         JOIN json_each(l.document_json, '$.items') j \
         WHERE json_extract(j.value, '$.kind') = 'card' \
           AND json_extract(j.value, '$.card_id') = c.id) AS placed_member_homes \
        FROM app_custom_cards c \
        WHERE c.scope = 'house'";

    /// Full card row `?1` if readable by caller `?2` (owner of personal card or house card).
    pub(super) GET_CARD_READABLE = "SELECT " + DETAIL_COLS + " \
        FROM app_custom_cards \
        WHERE id = ?1 AND ((scope = 'personal' AND owner_user_id = ?2) OR scope = 'house')";

    /// Full personal card row `?1` owned by caller `?2`.
    pub(super) GET_CARD_PERSONAL = "SELECT " + DETAIL_COLS + " \
        FROM app_custom_cards \
        WHERE id = ?1 AND scope = 'personal' AND owner_user_id = ?2";

    /// Full house card row `?1`.
    pub(super) GET_CARD_HOUSE = "SELECT " + DETAIL_COLS + " \
        FROM app_custom_cards \
        WHERE id = ?1 AND scope = 'house'";

    /// Number of personal cards owned by caller `?1`.
    pub(super) COUNT_PERSONAL_CARDS = "SELECT COUNT(*) FROM app_custom_cards \
        WHERE scope = 'personal' AND owner_user_id = ?1";

    /// Number of shared house cards on the instance.
    pub(super) COUNT_HOUSE_CARDS = "SELECT COUNT(*) FROM app_custom_cards \
        WHERE scope = 'house'";

    /// Insert a new personal or house custom card row.
    pub(super) INSERT_CARD = "INSERT INTO app_custom_cards (\
        id, owner_user_id, updated_by_user_id, scope, kind, stock, \
        title, description, schema_version, revision, default_width, default_rows, \
        capabilities_json, definition_json, content_hash, source_kind, created_at, updated_at\
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)";

    /// Update a personal card owned by `?2` only while revision still equals `?12`.
    pub(super) UPDATE_PERSONAL_CARD = "UPDATE app_custom_cards \
        SET stock = ?3, title = ?4, description = ?5, revision = revision + 1, \
            default_width = ?6, default_rows = ?7, capabilities_json = ?8, \
            definition_json = ?9, content_hash = ?10, updated_by_user_id = ?2, \
            updated_at = ?11 \
        WHERE id = ?1 AND scope = 'personal' AND owner_user_id = ?2 AND revision = ?12";

    /// Update a house card only while revision still equals `?12`.
    pub(super) UPDATE_HOUSE_CARD = "UPDATE app_custom_cards \
        SET stock = ?3, title = ?4, description = ?5, revision = revision + 1, \
            default_width = ?6, default_rows = ?7, capabilities_json = ?8, \
            definition_json = ?9, content_hash = ?10, updated_by_user_id = ?2, \
            updated_at = ?11 \
        WHERE id = ?1 AND scope = 'house' AND revision = ?12";

    /// Delete personal card `?1` owned by `?2` (cascades `app_custom_card_state`).
    pub(super) DELETE_PERSONAL_CARD = "DELETE FROM app_custom_cards \
        WHERE id = ?1 AND scope = 'personal' AND owner_user_id = ?2";

    /// Delete house card `?1` (cascades `app_custom_card_state`).
    pub(super) DELETE_HOUSE_CARD = "DELETE FROM app_custom_cards \
        WHERE id = ?1 AND scope = 'house'";

    /// Caller `?1`'s personal layouts that place card `?2`.
    pub(super) SELECT_USER_LAYOUTS_WITH_CARD = "SELECT DISTINCT l.user_id, l.page, l.document_json \
        FROM app_page_layouts l \
        JOIN json_each(l.document_json, '$.items') j \
        WHERE l.user_id = ?1 \
          AND json_extract(j.value, '$.kind') = 'card' \
          AND json_extract(j.value, '$.card_id') = ?2";

    /// Every personal layout across all users that places house card `?1`.
    pub(super) SELECT_ALL_USER_LAYOUTS_WITH_CARD = "SELECT DISTINCT l.user_id, l.page, l.document_json \
        FROM app_page_layouts l \
        JOIN json_each(l.document_json, '$.items') j \
        WHERE json_extract(j.value, '$.kind') = 'card' \
          AND json_extract(j.value, '$.card_id') = ?1";

    /// Every shared house layout that places house card `?1`.
    pub(super) SELECT_SHARED_LAYOUTS_WITH_CARD = "SELECT DISTINCT s.page, s.revision, s.document_json \
        FROM app_shared_page_layouts s \
        JOIN json_each(s.document_json, '$.items') j \
        WHERE json_extract(j.value, '$.kind') = 'card' \
          AND json_extract(j.value, '$.card_id') = ?1";

    /// Rewrite one personal layout after stripping deleted card spots and bump revision.
    pub(super) UPDATE_USER_LAYOUT_STRIPPED = "UPDATE app_page_layouts \
        SET revision = revision + 1, document_json = ?3, updated_at = ?4 \
        WHERE user_id = ?1 AND page = ?2";

    /// Rewrite one shared house layout after stripping deleted card spots and bump revision.
    pub(super) UPDATE_SHARED_LAYOUT_STRIPPED = "UPDATE app_shared_page_layouts \
        SET revision = revision + 1, document_json = ?2, updated_at = ?3, \
            updated_by_user_id = ?4 \
        WHERE page = ?1";

    /// Current shared layout revision for page `?1`, when a house card delete
    /// only modified personal layouts on that page.
    pub(super) GET_SHARED_LAYOUT_REVISION = "SELECT revision FROM app_shared_page_layouts \
        WHERE page = ?1";

    /// Instance-wide card library and placed Code Card spot counts for admins.
    pub(super) USAGE_STATS = "SELECT \
        (SELECT COUNT(*) FROM app_custom_cards WHERE scope = 'personal' AND kind = 'visual') AS personal_visual_cards, \
        (SELECT COUNT(*) FROM app_custom_cards WHERE scope = 'personal' AND kind = 'code') AS personal_code_cards, \
        (SELECT COUNT(*) FROM app_custom_cards WHERE scope = 'house' AND kind = 'visual') AS house_visual_cards, \
        (SELECT COUNT(*) FROM app_custom_cards WHERE scope = 'house' AND kind = 'code') AS house_code_cards, \
        (SELECT COUNT(*) \
         FROM app_page_layouts l \
         JOIN auth_users u ON u.id = l.user_id \
         JOIN json_each(l.document_json, '$.items') j \
         JOIN app_custom_cards c ON c.id = json_extract(j.value, '$.card_id') \
         WHERE json_extract(j.value, '$.kind') = 'card' \
           AND (c.kind = 'code' OR json_extract(c.capabilities_json, '$.has_custom_code') = 1) \
           AND u.role = 'admin') AS code_spots_admin_homes, \
        (SELECT COUNT(*) \
         FROM app_page_layouts l \
         JOIN auth_users u ON u.id = l.user_id \
         JOIN json_each(l.document_json, '$.items') j \
         JOIN app_custom_cards c ON c.id = json_extract(j.value, '$.card_id') \
         WHERE json_extract(j.value, '$.kind') = 'card' \
           AND (c.kind = 'code' OR json_extract(c.capabilities_json, '$.has_custom_code') = 1) \
           AND u.role != 'admin') AS code_spots_member_homes, \
        (SELECT COUNT(*) \
         FROM app_shared_page_layouts s \
         JOIN json_each(s.document_json, '$.items') j \
         JOIN app_custom_cards c ON c.id = json_extract(j.value, '$.card_id') \
         WHERE json_extract(j.value, '$.kind') = 'card' \
           AND (c.kind = 'code' OR json_extract(c.capabilities_json, '$.has_custom_code') = 1)) AS code_spots_house";

    /// Whether card `?1` exists and is readable by user `?2`.
    pub(super) CHECK_CARD_READABLE = "SELECT 1 FROM app_custom_cards \
        WHERE id = ?1 AND ((scope = 'personal' AND owner_user_id = ?2) OR scope = 'house')";

    /// All KV state entries for `(user_id = ?1, card_id = ?2)`.
    pub(super) LIST_STATE = "SELECT key, value_json FROM app_custom_card_state \
        WHERE user_id = ?1 AND card_id = ?2 ORDER BY key ASC";

    /// Key count and total value bytes for `(user_id = ?1, card_id = ?2)`.
    pub(super) STATE_TOTALS = "SELECT COUNT(*) AS key_count, \
        COALESCE(SUM(octet_length(value_json)), 0) AS total_bytes \
        FROM app_custom_card_state \
        WHERE user_id = ?1 AND card_id = ?2";

    /// Existing value byte length for `(user_id = ?1, card_id = ?2, key = ?3)`.
    pub(super) GET_STATE_KEY_BYTES = "SELECT octet_length(value_json) \
        FROM app_custom_card_state \
        WHERE user_id = ?1 AND card_id = ?2 AND key = ?3";

    /// Insert or overwrite one KV state entry for `(user_id, card_id, key)`.
    pub(super) UPSERT_STATE_KEY = "INSERT INTO app_custom_card_state \
        (user_id, card_id, key, value_json, updated_at) \
        VALUES (?1, ?2, ?3, ?4, ?5) \
        ON CONFLICT(user_id, card_id, key) DO UPDATE SET \
            value_json = excluded.value_json, \
            updated_at = excluded.updated_at";

    /// Delete one KV state key for `(user_id, card_id, key)`.
    pub(super) DELETE_STATE_KEY = "DELETE FROM app_custom_card_state \
        WHERE user_id = ?1 AND card_id = ?2 AND key = ?3";

    /// Delete every KV state key for `(user_id, card_id)`.
    pub(super) DELETE_ALL_STATE = "DELETE FROM app_custom_card_state \
        WHERE user_id = ?1 AND card_id = ?2";

    /// Columns of `app_card_feeds`.
    fragment FEED_COLS = "slug, description, url, format, header_name, header_value_ciphertext, \
        cache_ttl_seconds, allow_lan, allow_members, updated_by_user_id, created_at, updated_at";

    /// Every admin-configured named card feed, sorted by slug.
    pub(super) LIST_CARD_FEEDS = "SELECT " + FEED_COLS + " \
        FROM app_card_feeds \
        ORDER BY slug ASC";

    /// One admin-configured named card feed by slug `?1`.
    pub(super) GET_CARD_FEED = "SELECT " + FEED_COLS + " \
        FROM app_card_feeds \
        WHERE slug = ?1";

    /// Total number of admin-configured named card feeds.
    pub(super) COUNT_CARD_FEEDS = "SELECT COUNT(*) FROM app_card_feeds";

    /// Insert a new admin-configured named card feed.
    pub(super) INSERT_CARD_FEED = "INSERT INTO app_card_feeds (" + FEED_COLS + ") \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)";

    /// Update an existing admin-configured named card feed by slug `?1`.
    pub(super) UPDATE_CARD_FEED = "UPDATE app_card_feeds \
        SET description = ?2, url = ?3, format = ?4, header_name = ?5, \
            header_value_ciphertext = ?6, cache_ttl_seconds = ?7, \
            allow_lan = ?8, allow_members = ?9, updated_by_user_id = ?10, \
            updated_at = ?11 \
        WHERE slug = ?1";

    /// Delete one admin-configured named card feed by slug `?1`.
    pub(super) DELETE_CARD_FEED = "DELETE FROM app_card_feeds WHERE slug = ?1";

    /// Viewer-safe metadata for all feeds (admins).
    pub(super) LIST_VIEWER_CARD_FEEDS_ALL = "SELECT slug, description, format, cache_ttl_seconds \
        FROM app_card_feeds \
        ORDER BY slug ASC";

    /// Viewer-safe metadata for member-visible feeds (`allow_members = 1`).
    pub(super) LIST_VIEWER_CARD_FEEDS_MEMBERS = "SELECT slug, description, format, cache_ttl_seconds \
        FROM app_card_feeds \
        WHERE allow_members = 1 \
        ORDER BY slug ASC";

    /// How many saved cards declare each feed slug in `capabilities_json.feeds`.
    pub(super) FEED_USED_BY_CARD_COUNTS = "SELECT j.value AS slug, COUNT(DISTINCT c.id) AS card_count \
        FROM app_custom_cards c \
        JOIN json_each(c.capabilities_json, '$.feeds') j \
        GROUP BY j.value";

    /// How many saved cards declare feed slug `?1` in `capabilities_json.feeds`.
    pub(super) FEED_USED_BY_CARD_COUNT_ONE = "SELECT COUNT(DISTINCT c.id) \
        FROM app_custom_cards c \
        JOIN json_each(c.capabilities_json, '$.feeds') j \
        WHERE j.value = ?1";

    /// Summary card row (without `definition_json`).
    pub(super) row SummaryRow for [LIST_PERSONAL_CARDS, LIST_HOUSE_CARDS, LIST_ALL_CARDS] {
        id: String,
        owner_user_id: Option<String>,
        updated_by_user_id: Option<String>,
        scope: CustomCardScope,
        kind: CustomCardKind,
        stock: CardStock,
        title: String,
        description: String,
        schema_version: i64,
        revision: i64,
        default_width: WidgetWidth,
        default_rows: i64,
        capabilities_json: String,
        content_hash: String,
        source_kind: CustomCardSource,
        created_at: Millis,
        updated_at: Millis,
    }

    /// Full card row (including `definition_json`).
    pub(super) row DetailRow for [GET_CARD_READABLE, GET_CARD_PERSONAL, GET_CARD_HOUSE] {
        id: String,
        owner_user_id: Option<String>,
        updated_by_user_id: Option<String>,
        scope: CustomCardScope,
        kind: CustomCardKind,
        stock: CardStock,
        title: String,
        description: String,
        schema_version: i64,
        revision: i64,
        default_width: WidgetWidth,
        default_rows: i64,
        capabilities_json: String,
        definition_json: String,
        content_hash: String,
        source_kind: CustomCardSource,
        created_at: Millis,
        updated_at: Millis,
    }

    /// House card placement counts for admin delete dialogs.
    pub(super) row HousePlacementRow for [HOUSE_PLACEMENT_COUNTS] {
        card_id: String,
        placed_house_spots: i64,
        placed_member_homes: i64,
    }

    /// Personal layout row referencing a card being deleted.
    pub(super) row UserLayoutRefRow for [SELECT_USER_LAYOUTS_WITH_CARD, SELECT_ALL_USER_LAYOUTS_WITH_CARD] {
        user_id: String,
        page: PageKey,
        document_json: String,
    }

    /// Shared house layout row referencing a house card being deleted.
    pub(super) row SharedLayoutRefRow for [SELECT_SHARED_LAYOUTS_WITH_CARD] {
        page: PageKey,
        revision: i64,
        document_json: String,
    }

    /// Admin custom-card usage counts.
    pub(super) row UsageRow for [USAGE_STATS] {
        personal_visual_cards: i64,
        personal_code_cards: i64,
        house_visual_cards: i64,
        house_code_cards: i64,
        code_spots_admin_homes: i64,
        code_spots_member_homes: i64,
        code_spots_house: i64,
    }

    /// One KV state entry row.
    pub(super) row StateEntryRow for [LIST_STATE] {
        key: String,
        value_json: String,
    }

    /// Aggregate KV state usage for one `(user_id, card_id)`.
    pub(super) row StateTotalsRow for [STATE_TOTALS] {
        key_count: i64,
        total_bytes: i64,
    }

    /// Full row from `app_card_feeds`.
    pub(super) row CardFeedRow for [LIST_CARD_FEEDS, GET_CARD_FEED] {
        slug: String,
        description: String,
        url: String,
        format: CardFeedFormat,
        header_name: String,
        header_value_ciphertext: String,
        cache_ttl_seconds: i64,
        allow_lan: bool,
        allow_members: bool,
        updated_by_user_id: Option<String>,
        created_at: Millis,
        updated_at: Millis,
    }

    /// Viewer-safe metadata row from `app_card_feeds`.
    pub(super) row ViewerCardFeedRow for [LIST_VIEWER_CARD_FEEDS_ALL, LIST_VIEWER_CARD_FEEDS_MEMBERS] {
        slug: String,
        description: String,
        format: CardFeedFormat,
        cache_ttl_seconds: i64,
    }

    /// Per-slug count of saved cards declaring the feed.
    pub(super) row FeedUsageRow for [FEED_USED_BY_CARD_COUNTS] {
        slug: String,
        card_count: i64,
    }
}
