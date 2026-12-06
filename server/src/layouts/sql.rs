//! Statements for `app_page_layouts`, `app_shared_page_layouts`, and widget
//! reference visibility checks.

use droppedneedle_kernel::db::time::Millis;

use crate::cards::models::{CardStock, CustomCardKind, CustomCardScope};

droppedneedle_kernel::sql! {
    /// Playlist `p` is readable by user `?1` and visible in the web UI
    /// (excluding hidden `discover-list:` app playlists for everyone and
    /// another user's rotation lists, matching `catalog/src/collections/sql.rs`).
    fragment PLAYLIST_READABLE_PRED = "(COALESCE(p.user_id = ?1, 0) \
        OR p.is_public != 0 \
        OR EXISTS (SELECT 1 FROM catalog_playlist_members m \
                   WHERE m.playlist_id = p.id AND m.user_id = ?1)) \
        AND substr(COALESCE(p.source_ref, ''), 1, 14) <> 'discover-list:' \
        AND (COALESCE(p.user_id = ?1, 0) \
             OR NOT EXISTS (SELECT 1 FROM catalog_rotation_lists rl \
                            WHERE rl.playlist_id = p.id))";

    /// Playlist `p` is eligible to appear in a shared house layout (public and
    /// not an app-kept rotation or Discover app list).
    fragment PLAYLIST_SHARED_PRED = "p.is_public != 0 \
        AND NOT EXISTS (SELECT 1 FROM catalog_rotation_lists rl \
                        WHERE rl.playlist_id = p.id) \
        AND substr(COALESCE(p.source_ref, ''), 1, 14) <> 'discover-list:'";

    /// Caller `?1`'s personal layout, the shared house layout for page `?2`,
    /// and whether caller `?1` has an enabled ListenBrainz link in one snapshot.
    pub(super) GET_EFFECTIVE = "SELECT \
        p.revision AS personal_revision, \
        p.document_json AS personal_document_json, \
        p.updated_at AS personal_updated_at, \
        s.revision AS shared_revision, \
        s.document_json AS shared_document_json, \
        s.updated_at AS shared_updated_at, \
        EXISTS (SELECT 1 FROM user_connections uc \
                WHERE uc.user_id = ?1 AND uc.service = 'listenbrainz' \
                  AND uc.enabled = 1) AS listenbrainz_linked \
        FROM (SELECT 1) AS _one \
        LEFT JOIN app_page_layouts p ON p.user_id = ?1 AND p.page = ?2 \
        LEFT JOIN app_shared_page_layouts s ON s.page = ?2";

    /// Whether user `?1` has an enabled ListenBrainz link.
    pub(super) LISTENBRAINZ_LINKED = "SELECT EXISTS (SELECT 1 FROM user_connections \
        WHERE user_id = ?1 AND service = 'listenbrainz' AND enabled = 1)";

    /// Caller `?1`'s saved personal layout for page `?2`.
    pub(super) GET_USER_LAYOUT = "SELECT revision, document_json, updated_at \
        FROM app_page_layouts WHERE user_id = ?1 AND page = ?2";

    /// Insert caller `?1`'s first personal layout for page `?2` at revision 1.
    pub(super) INSERT_USER_LAYOUT = "INSERT INTO app_page_layouts \
        (user_id, page, revision, document_json, updated_at) \
        VALUES (?1, ?2, 1, ?3, ?4)";

    /// Update caller `?1`'s personal layout for page `?2` only while revision
    /// still equals `?5`.
    pub(super) UPDATE_USER_LAYOUT = "UPDATE app_page_layouts \
        SET revision = revision + 1, document_json = ?3, updated_at = ?4 \
        WHERE user_id = ?1 AND page = ?2 AND revision = ?5";

    /// Delete caller `?1`'s personal layout for page `?2`.
    pub(super) DELETE_USER_LAYOUT = "DELETE FROM app_page_layouts \
        WHERE user_id = ?1 AND page = ?2";

    /// Shared house layout for page `?1` together with the count of personal
    /// layout overrides on that page and whether admin `?2` has an enabled
    /// ListenBrainz link.
    pub(super) GET_SHARED_WITH_COUNT = "SELECT \
        s.revision AS revision, \
        s.document_json AS document_json, \
        s.updated_at AS updated_at, \
        s.updated_by_user_id AS updated_by_user_id, \
        (SELECT COUNT(*) FROM app_page_layouts WHERE page = ?1) AS personal_override_count, \
        EXISTS (SELECT 1 FROM user_connections uc \
                WHERE uc.user_id = ?2 AND uc.service = 'listenbrainz' \
                  AND uc.enabled = 1) AS listenbrainz_linked \
        FROM (SELECT 1) AS _one \
        LEFT JOIN app_shared_page_layouts s ON s.page = ?1";

    /// Stored shared layout row for page `?1`, if customized.
    pub(super) GET_SHARED_LAYOUT = "SELECT revision, document_json, updated_at \
        FROM app_shared_page_layouts WHERE page = ?1";

    /// Stored shared layout revision for page `?1`, if customized.
    pub(super) GET_SHARED_REVISION = "SELECT revision FROM app_shared_page_layouts \
        WHERE page = ?1";

    /// Stored shared layout JSON for page `?1`, if customized.
    pub(super) GET_SHARED_DOCUMENT = "SELECT document_json FROM app_shared_page_layouts \
        WHERE page = ?1";

    /// Insert the first shared house layout for page `?1` at revision 1.
    pub(super) INSERT_SHARED_LAYOUT = "INSERT INTO app_shared_page_layouts \
        (page, revision, document_json, updated_at, updated_by_user_id) \
        VALUES (?1, 1, ?2, ?3, ?4)";

    /// Update the shared house layout for page `?1` only while revision still
    /// equals `?5`.
    pub(super) UPDATE_SHARED_LAYOUT = "UPDATE app_shared_page_layouts \
        SET revision = revision + 1, document_json = ?2, updated_at = ?3, \
        updated_by_user_id = ?4 \
        WHERE page = ?1 AND revision = ?5";

    /// Delete the shared house layout for page `?1` (reset to built-in default).
    pub(super) DELETE_SHARED_LAYOUT = "DELETE FROM app_shared_page_layouts \
        WHERE page = ?1";

    /// Number of users currently holding a personal row for page `?1`.
    pub(super) COUNT_USER_LAYOUTS = "SELECT COUNT(*) FROM app_page_layouts \
        WHERE page = ?1";

    /// Clear every user's personal row for page `?1`.
    pub(super) DELETE_ALL_USER_LAYOUTS = "DELETE FROM app_page_layouts \
        WHERE page = ?1";

    /// Whether user `?1` may read playlist `?2` for a personal layout.
    pub(super) CHECK_PLAYLIST_READABLE = "SELECT 1 FROM catalog_playlists p \
        WHERE p.id = ?2 AND " + PLAYLIST_READABLE_PRED;

    /// Whether playlist `?1` exists and may appear in a shared house layout.
    pub(super) CHECK_PLAYLIST_SHARED_ELIGIBLE = "SELECT (" + PLAYLIST_SHARED_PRED
        + ") AS is_shareable FROM catalog_playlists p WHERE p.id = ?1";

    /// Whether smart playlist `?2` belongs to user `?1`.
    pub(super) CHECK_SMART_PLAYLIST_OWNER = "SELECT 1 FROM catalog_smart_playlists \
        WHERE user_id = ?1 AND id = ?2";

    /// Custom card metadata and declared capabilities checked during layout saves.
    pub(super) GET_CARD_META_BY_ID = "SELECT id, owner_user_id, scope, kind, stock, capabilities_json \
        FROM app_custom_cards WHERE id = ?1";

    /// Batched custom card resolution for placed `BoardItem::Card` slots:
    /// `?1` = viewer user id, `?2` = shared layout rules (0/1),
    /// `?3` = card ids JSON array. Omits `definition_json`.
    pub(super) RESOLVE_LIVE_CARDS = "SELECT \
        c.id, c.scope, c.kind, c.stock, c.title, c.content_hash, c.capabilities_json \
        FROM app_custom_cards c \
        JOIN json_each(?3) q ON c.id = q.value \
        WHERE (?2 = 0 AND ((c.scope = 'personal' AND c.owner_user_id = ?1) OR c.scope = 'house')) \
           OR (?2 != 0 AND c.scope = 'house')";

    /// Single-snapshot batched liveness check across all custom widget source
    /// kinds: `?1` = viewer user id, `?2` = shared playlist rules (0/1),
    /// `?3` = playlist ids JSON array, `?4` = smart playlist ids JSON array,
    /// `?5` = artist ids JSON array (resolved with `CURRENT_ARTIST`'s exact
    /// direct, alias, and retired-into rules).
    pub(super) CHECK_LIVE_SOURCES = "SELECT 'playlist' AS kind, p.id AS id \
        FROM catalog_playlists p \
        JOIN json_each(?3) q ON p.id = q.value \
        WHERE ?2 = 0 AND " + PLAYLIST_READABLE_PRED + " \
        UNION ALL \
        SELECT 'playlist' AS kind, p.id AS id \
        FROM catalog_playlists p \
        JOIN json_each(?3) q ON p.id = q.value \
        WHERE ?2 != 0 AND " + PLAYLIST_SHARED_PRED + " \
        UNION ALL \
        SELECT 'smart_playlist' AS kind, s.id AS id \
        FROM catalog_smart_playlists s \
        JOIN json_each(?4) q ON s.id = q.value \
        WHERE s.user_id = ?1 \
        UNION ALL \
        SELECT 'artist' AS kind, q.value AS id \
        FROM json_each(?5) q \
        WHERE EXISTS (SELECT 1 FROM local_artists r \
                      WHERE r.id = q.value AND r.retired_into_artist_id IS NULL) \
           OR EXISTS (SELECT 1 FROM local_artist_aliases x \
                      JOIN local_artists r ON r.id = x.local_artist_id \
                      WHERE x.alias = lower(q.value) AND r.retired_into_artist_id IS NULL) \
           OR EXISTS (SELECT 1 FROM local_artists a \
                      JOIN local_artists r ON r.id = a.retired_into_artist_id \
                      WHERE a.id = q.value AND r.retired_into_artist_id IS NULL)";

    /// One live custom-widget source returned by [`CHECK_LIVE_SOURCES`].
    pub(super) row LiveSourceRow for [CHECK_LIVE_SOURCES] {
        kind: String,
        id: String,
    }

    /// Card metadata row checked on layout saves.
    pub(super) row CardMetaRow for [GET_CARD_META_BY_ID] {
        id: String,
        owner_user_id: Option<String>,
        scope: CustomCardScope,
        kind: CustomCardKind,
        stock: CardStock,
        capabilities_json: String,
    }

    /// Live card metadata returned by [`RESOLVE_LIVE_CARDS`].
    pub(super) row LiveCardRow for [RESOLVE_LIVE_CARDS] {
        id: String,
        scope: CustomCardScope,
        kind: CustomCardKind,
        stock: CardStock,
        title: String,
        content_hash: String,
        capabilities_json: String,
    }

    /// Effective personal + shared snapshot for one user and page.
    pub(super) row EffectiveRow for [GET_EFFECTIVE] {
        personal_revision: Option<i64>,
        personal_document_json: Option<String>,
        personal_updated_at: Option<Millis>,
        shared_revision: Option<i64>,
        shared_document_json: Option<String>,
        shared_updated_at: Option<Millis>,
        listenbrainz_linked: bool,
    }

    /// One stored personal or shared layout row.
    pub(super) row StoredLayoutRow for [GET_USER_LAYOUT, GET_SHARED_LAYOUT] {
        revision: i64,
        document_json: String,
        updated_at: Millis,
    }

    /// Shared house layout row together with personal override count.
    pub(super) row SharedWithCountRow for [GET_SHARED_WITH_COUNT] {
        revision: Option<i64>,
        document_json: Option<String>,
        updated_at: Option<Millis>,
        updated_by_user_id: Option<String>,
        personal_override_count: i64,
        listenbrainz_linked: bool,
    }
}
