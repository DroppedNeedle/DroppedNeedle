//! The statements of every auth repository: accounts, credentials,
//! sessions, OIDC states, app passwords, recovery codes and user links.

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::time::Millis;

use crate::users::models::LibraryMode;

droppedneedle_kernel::sql! {
    /// Columns read for every user row, in [`super::users`]' mapping order.
    pub(super) fragment USER_COLUMNS = "id, display_name, email, avatar_url, role, created_at, \
        last_login_at, username, username_display, library_mode, adds_need_approval";
    /// One user by id.
    pub(super) USER_BY_ID = "SELECT " + USER_COLUMNS + " FROM auth_users WHERE id = ?1";
    /// One user by lowercased username.
    pub(super) USER_BY_USERNAME = "SELECT " + USER_COLUMNS + " FROM auth_users WHERE username = ?1";
    /// One user by lowercased email.
    pub(super) USER_BY_EMAIL = "SELECT " + USER_COLUMNS + " FROM auth_users WHERE email = ?1";
    /// Several users by id.
    family USERS_BY_IDS = users_by_ids;
    /// One page of users: creation order, id tiebreak.
    pub(super) USER_PAGE = "SELECT " + USER_COLUMNS + " FROM auth_users \
        ORDER BY created_at ASC, id ASC LIMIT ?1 OFFSET ?2";
    /// Every account whose person chose its display name, by that name:
    /// what anyone signed in may see of other accounts.
    pub(super) USER_DIRECTORY = "SELECT u.id, u.display_name FROM auth_users u WHERE "
        + (listed_user!("u")) + " ORDER BY u.display_name COLLATE NOCASE, u.id";
    pub(super) row DirectoryRow for [USER_DIRECTORY] {
        id: String,
        display_name: String,
    }
    /// Every account.
    pub(super) USER_COUNT = "SELECT COUNT(*) FROM auth_users";
    /// Whether any account exists.
    pub(super) ANY_USER = "SELECT 1 FROM auth_users LIMIT 1";
    /// Whether one account exists.
    pub(super) USER_EXISTS = "SELECT 1 FROM auth_users WHERE id = ?1";
    /// One account's role.
    pub(super) USER_ROLE = "SELECT role FROM auth_users WHERE id = ?1";
    /// One account's username.
    pub(super) USER_USERNAME = "SELECT username FROM auth_users WHERE id = ?1";
    /// Accounts holding one role.
    pub(super) ROLE_COUNT = "SELECT COUNT(*) FROM auth_users WHERE role = ?1";
    /// Insert one account with its library setting (`?10` mode, `?11`
    /// whether its adds wait).
    pub(super) INSERT_USER = "INSERT INTO auth_users (id, display_name, email, avatar_url, role, \
        created_at, last_login_at, username, username_display, library_mode, \
        adds_need_approval) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)";
    /// Set the display name and avatar address; a NULL keeps the stored one.
    /// A display name saved here is the person's choice.
    pub(super) UPDATE_PROFILE = "UPDATE auth_users SET display_name = COALESCE(?1, display_name), \
        display_name_chosen = CASE WHEN ?1 IS NULL THEN display_name_chosen ELSE 1 END, \
        avatar_url = COALESCE(?2, avatar_url) WHERE id = ?3";
    /// Mark account `?1`'s display name chosen when it signs in only with its
    /// password and the name is not its login name: whoever made the
    /// account typed it. Migration 0151 applies the same rule.
    pub(super) MARK_CHOSEN_LOCAL_NAME = "UPDATE auth_users SET display_name_chosen = 1 \
        WHERE id = ?1 AND username IS NOT NULL AND trim(display_name) <> '' \
        AND lower(trim(display_name)) IS NOT lower(username) \
        AND lower(trim(display_name)) IS NOT lower(username_display) \
        AND NOT EXISTS (SELECT 1 FROM auth_providers p \
        WHERE p.user_id = auth_users.id AND p.provider <> 'local')";
    /// Rename an account.
    pub(super) UPDATE_USERNAME = "UPDATE auth_users SET username = ?1, username_display = ?2 \
        WHERE id = ?3";
    /// Set or clear an account's email.
    pub(super) UPDATE_EMAIL = "UPDATE auth_users SET email = ?1 WHERE id = ?2";
    /// Set an account's role.
    pub(super) UPDATE_ROLE = "UPDATE auth_users SET role = ?1 WHERE id = ?2";
    /// Account `?1`'s library setting before a change.
    pub(super) USER_LIBRARY_MODE = "SELECT library_mode FROM auth_users WHERE id = ?1";
    /// Set account `?1`'s library setting.
    pub(super) UPDATE_LIBRARY = "UPDATE auth_users SET library_mode = ?2, \
        adds_need_approval = ?3 WHERE id = ?1";
    /// Delete an account; its remaining rows cascade.
    pub(super) DELETE_USER = "DELETE FROM auth_users WHERE id = ?1";
    /// Revoke every live app password of account `?1` during account deletion lockout.
    pub(super) REVOKE_ALL_USER_APP_PASSWORDS = "UPDATE auth_app_passwords SET revoked = 1 \
        WHERE user_id = ?1 AND revoked = 0";
    /// Drop every sign-in provider binding of account `?1` during account deletion lockout.
    pub(super) DELETE_USER_PROVIDERS = "DELETE FROM auth_providers WHERE user_id = ?1";
    /// Tombstone account `?1` immediately before chunked child drain: clears
    /// username/email, hides from the public directory, and demotes `role` so
    /// an interrupted delete never inflates `admin_count`.
    pub(super) LOCK_OUT_USER_FOR_DELETE = "UPDATE auth_users \
        SET username = NULL, username_display = NULL, email = NULL, \
            role = 'user', display_name_chosen = 0 \
        WHERE id = ?1";
    /// Pre-drain up to 500 imported listens of account `?1` during deletion.
    pub(super) DRAIN_USER_IMPORTED_LISTENS_CHUNK = "DELETE FROM media_imported_listens \
        WHERE rowid IN (SELECT rowid FROM media_imported_listens WHERE user_id = ?1 LIMIT 500)";
    /// Pre-drain up to 500 playback events of account `?1` during deletion.
    pub(super) DRAIN_USER_PLAYBACK_EVENTS_CHUNK = "DELETE FROM media_playback_events \
        WHERE rowid IN (SELECT rowid FROM media_playback_events WHERE user_id = ?1 LIMIT 500)";
    /// Pre-drain up to 250 play-history rows of account `?1` during deletion
    /// (smaller chunk bounds `trg_user_album_plays_refresh` trigger work).
    pub(super) DRAIN_USER_PLAY_HISTORY_CHUNK = "DELETE FROM library_play_history \
        WHERE rowid IN (SELECT rowid FROM library_play_history WHERE user_id = ?1 LIMIT 250)";
    /// Pre-drain up to 500 download tasks of account `?1` during account
    /// removal (cascading their import decisions, idempotency keys, and
    /// edition-acquire rows).
    pub(super) DRAIN_USER_DOWNLOAD_TASKS_CHUNK = "DELETE FROM download_tasks \
        WHERE rowid IN (SELECT rowid FROM download_tasks WHERE user_id = ?1 LIMIT 500)";
    /// Pre-drain up to 500 favorites of account `?1` during deletion.
    pub(super) DRAIN_USER_FAVORITES_CHUNK = "DELETE FROM catalog_user_favorites \
        WHERE rowid IN (SELECT rowid FROM catalog_user_favorites WHERE user_id = ?1 LIMIT 500)";
    /// Pre-drain up to 500 play marks of account `?1` during deletion.
    pub(super) DRAIN_USER_PLAY_MARKS_CHUNK = "DELETE FROM catalog_user_play_marks \
        WHERE rowid IN (SELECT rowid FROM catalog_user_play_marks WHERE user_id = ?1 LIMIT 500)";
    /// Pre-drain up to 500 known release groups of account `?1` during deletion.
    pub(super) DRAIN_USER_KNOWN_RELEASE_GROUPS_CHUNK = "DELETE FROM catalog_known_release_groups \
        WHERE rowid IN (SELECT rowid FROM catalog_known_release_groups WHERE user_id = ?1 LIMIT 500)";
    /// Pre-drain up to 500 Discover candidate paths of account `?1` before
    /// draining `catalog_discover_candidates`.
    pub(super) DRAIN_USER_DISCOVER_CANDIDATE_PATHS_CHUNK = "DELETE FROM catalog_discover_candidate_paths \
        WHERE rowid IN (SELECT rowid FROM catalog_discover_candidate_paths WHERE user_id = ?1 LIMIT 500)";
    /// Pre-drain up to 500 Discover candidates of account `?1` during deletion.
    pub(super) DRAIN_USER_DISCOVER_CANDIDATES_CHUNK = "DELETE FROM catalog_discover_candidates \
        WHERE rowid IN (SELECT rowid FROM catalog_discover_candidates WHERE user_id = ?1 LIMIT 500)";
    /// Pre-null `request_history.user_id` (`ON DELETE SET NULL`) in 500-row
    /// chunks without deleting request history rows.
    pub(super) NULL_REQUEST_HISTORY_USER_CHUNK = "UPDATE request_history SET user_id = NULL \
        WHERE rowid IN (SELECT rowid FROM request_history WHERE user_id = ?1 LIMIT 500)";
    /// Pre-null `request_history.reviewed_by_id` (`ON DELETE SET NULL`) in
    /// 500-row chunks without deleting request history rows.
    pub(super) NULL_REQUEST_HISTORY_REVIEWER_CHUNK = "UPDATE request_history SET reviewed_by_id = NULL \
        WHERE rowid IN (SELECT rowid FROM request_history WHERE reviewed_by_id = ?1 LIMIT 500)";
    /// Whether an artist reconciliation dismissal names the account.
    pub(super) HELD_BY_RECONCILIATION_DISMISSALS = "SELECT 1 FROM \
        library_artist_reconciliation_dismissals WHERE dismissed_by_user_id = ?1 LIMIT 1";
    /// Whether a custom edition manifest names the account.
    pub(super) HELD_BY_EDITION_MANIFESTS = "SELECT 1 FROM library_custom_edition_manifests \
        WHERE sealed_by_user_id = ?1 LIMIT 1";

    /// Insert one sign-in binding, with its sealed token document or none.
    pub(super) INSERT_PROVIDER = "INSERT INTO auth_providers (id, user_id, provider, provider_uid, \
        provider_data, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
    /// Insert one sign-in row with its password, its uid given as it is.
    pub(super) INSERT_PASSWORD_BINDING = "INSERT INTO auth_providers (id, user_id, provider, \
        provider_uid, password_hash, hash_scheme, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
    /// Insert one local credential.
    pub(super) INSERT_LOCAL_CREDENTIAL = "INSERT INTO auth_providers (id, user_id, provider, \
        provider_uid, password_hash, hash_scheme, created_at) \
        VALUES (?1, ?2, 'local', ?3, ?4, ?5, ?6)";
    /// Give a local row that holds no password its first one, in place.
    pub(super) FILL_EMPTY_LOCAL_CREDENTIAL = "UPDATE auth_providers SET provider_uid = ?1, \
        password_hash = ?2, hash_scheme = ?3 \
        WHERE user_id = ?4 AND provider = 'local' AND password_hash IS NULL";
    /// Bound provider names of one account, each once: one account may hold
    /// several subjects of the same provider.
    pub(super) USER_PROVIDERS = "SELECT DISTINCT provider FROM auth_providers WHERE user_id = ?1 \
        ORDER BY provider ASC";
    /// One account's local credential row.
    pub(super) LOCAL_CREDENTIAL = "SELECT id, hash_scheme, password_hash FROM auth_providers \
        WHERE user_id = ?1 AND provider = 'local'";
    /// One account's local credential: scheme and hash.
    pub(super) LOCAL_PASSWORD = "SELECT hash_scheme, password_hash FROM auth_providers \
        WHERE user_id = ?1 AND provider = 'local'";
    /// Replace one account's local password.
    pub(super) SET_LOCAL_PASSWORD = "UPDATE auth_providers SET hash_scheme = ?1, \
        password_hash = ?2 WHERE user_id = ?3 AND provider = 'local'";
    /// Keep the local binding's uid on the username.
    pub(super) SET_LOCAL_UID = "UPDATE auth_providers SET provider_uid = ?1 \
        WHERE user_id = ?2 AND provider = 'local'";
    /// One sign-in binding by provider and provider-side id.
    pub(super) PROVIDER_BINDING = "SELECT id, user_id, provider, provider_uid FROM auth_providers \
        WHERE provider = ?1 AND provider_uid = ?2";
    /// The sign-in lookup: the account and its local credential.
    pub(super) LOGIN_CREDENTIAL = "SELECT u.id, u.display_name, p.hash_scheme, p.password_hash \
        FROM auth_users u \
        LEFT JOIN auth_providers p ON p.user_id = u.id AND p.provider = 'local' \
        WHERE u.username = ?1";
    /// Whether a recovery code may set the account's first password: it
    /// has a username and no local password yet.
    pub(super) FIRST_PASSWORD_READY = "SELECT username IS NOT NULL AND NOT EXISTS (SELECT 1 FROM \
        auth_providers WHERE user_id = auth_users.id AND provider = 'local' \
        AND password_hash IS NOT NULL) FROM auth_users WHERE id = ?1";

    /// Revoke every session of one account but the one named.
    pub(super) REVOKE_OTHER_SESSIONS = "UPDATE auth_tokens SET revoked = 1 \
        WHERE user_id = ?1 AND id != ?2";
    /// Revoke every session of one account.
    pub(super) REVOKE_USER_SESSIONS = "UPDATE auth_tokens SET revoked = 1 WHERE user_id = ?1";

    /// Columns read for every app-password row.
    pub(super) fragment APP_PASSWORD_COLUMNS = "id, user_id, name, secret_sha256, \
        secret_encrypted, created_at, last_used_at, last_client";
    /// Live app passwords of one account.
    pub(super) ACTIVE_APP_PASSWORD_COUNT = "SELECT COUNT(*) FROM auth_app_passwords \
        WHERE user_id = ?1 AND revoked = 0";
    /// Live app passwords of one account under any other name.
    pub(super) ACTIVE_APP_PASSWORD_COUNT_OTHER_NAMES = "SELECT COUNT(*) \
        FROM auth_app_passwords WHERE user_id = ?1 AND name != ?2 AND revoked = 0";
    /// Revoke the live app passwords of one account that carry one name.
    pub(super) REVOKE_APP_PASSWORDS_NAMED = "UPDATE auth_app_passwords SET revoked = 1 \
        WHERE user_id = ?1 AND name = ?2 AND revoked = 0";
    /// Insert one app password.
    pub(super) INSERT_APP_PASSWORD = "INSERT INTO auth_app_passwords (id, user_id, name, \
        secret_sha256, secret_encrypted, created_at, last_used_at, last_client, revoked) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
    /// One app password by id, revoked or not.
    pub(super) APP_PASSWORD_BY_ID = "SELECT " + APP_PASSWORD_COLUMNS
        + " FROM auth_app_passwords WHERE id = ?1";
    /// The live app password with one secret hash.
    pub(super) ACTIVE_APP_PASSWORD_BY_SHA256 = "SELECT " + APP_PASSWORD_COLUMNS
        + " FROM auth_app_passwords WHERE secret_sha256 = ?1 AND revoked = 0";
    /// The app password with one secret hash, live or revoked, whether it is
    /// revoked, and its owning user (when present) in one read.
    pub(super) APP_PASSWORD_WITH_USER_BY_SHA256 = "SELECT p.id, p.user_id, p.name, \
        p.secret_sha256, p.secret_encrypted, p.created_at, p.last_used_at, p.last_client, \
        p.revoked, u.id, u.display_name, u.email, u.avatar_url, u.role, u.created_at, \
        u.last_login_at, u.username, u.username_display, u.library_mode, u.adds_need_approval \
        FROM auth_app_passwords p LEFT JOIN auth_users u ON u.id = p.user_id \
        WHERE p.secret_sha256 = ?1";
    /// Live app passwords of one account: oldest first, id tiebreak.
    pub(super) ACTIVE_APP_PASSWORDS_OF_USER = "SELECT " + APP_PASSWORD_COLUMNS
        + " FROM auth_app_passwords WHERE user_id = ?1 AND revoked = 0 \
        ORDER BY created_at ASC, id ASC";
    /// Every live app password: owner, then age, then id.
    pub(super) ACTIVE_APP_PASSWORDS = "SELECT " + APP_PASSWORD_COLUMNS
        + " FROM auth_app_passwords WHERE revoked = 0 \
        ORDER BY user_id ASC, created_at ASC, id ASC";
    /// Revoke one live app password.
    pub(super) REVOKE_APP_PASSWORD = "UPDATE auth_app_passwords SET revoked = 1 \
        WHERE id = ?1 AND revoked = 0";
    /// Stamp an app password's last use; a NULL client keeps the stored one.
    pub(super) TOUCH_APP_PASSWORD = "UPDATE auth_app_passwords SET last_used_at = ?1, \
        last_client = COALESCE(?2, last_client) WHERE secret_sha256 = ?3";
    /// Revoke and empty every app password sealed under the data key.
    pub(super) FORGET_APP_PASSWORD_SECRETS = "UPDATE auth_app_passwords \
        SET revoked = 1, secret_encrypted = '' WHERE secret_encrypted LIKE 'v3:%'";
    /// Drop every sign-in token set sealed under the data key.
    pub(super) FORGET_SIGN_IN_TOKENS = "UPDATE auth_providers SET provider_data = NULL \
        WHERE provider_data LIKE 'v3:%'";

    /// Drop recovery codes that expired by a time, in milliseconds.
    pub(super) DELETE_EXPIRED_RECOVERY_CODES = "DELETE FROM auth_password_recovery_codes \
        WHERE expires_at <= ?1";
    /// Store one account's code, replacing its last one.
    pub(super) STORE_RECOVERY_CODE = "INSERT OR REPLACE INTO auth_password_recovery_codes \
        (user_id, code_hash, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)";
    /// One code by its hash.
    pub(super) RECOVERY_CODE_BY_HASH = "SELECT user_id, code_hash, created_at, expires_at \
        FROM auth_password_recovery_codes WHERE code_hash = ?1";
    /// Drop one account's code.
    pub(super) DELETE_USER_RECOVERY_CODE = "DELETE FROM auth_password_recovery_codes \
        WHERE user_id = ?1";
    /// Consume one account's code while it is live at a time, in
    /// milliseconds.
    pub(super) CONSUME_RECOVERY_CODE = "DELETE FROM auth_password_recovery_codes \
        WHERE user_id = ?1 AND code_hash = ?2 AND expires_at > ?3";

    /// One account's Last.fm link document.
    pub(super) LASTFM_LINK = "SELECT connection_data FROM user_connections \
        WHERE user_id = ?1 AND service = 'lastfm'";
    /// Insert or replace one account's Last.fm link.
    pub(super) UPSERT_LASTFM_LINK = "INSERT INTO user_connections (user_id, service, \
        connection_data, enabled, created_at, updated_at) VALUES (?1, 'lastfm', ?2, 1, ?3, ?3) \
        ON CONFLICT (user_id, service) DO UPDATE SET connection_data = ?2, updated_at = ?3";
    /// Drop one account's Last.fm link.
    pub(super) DELETE_LASTFM_LINK = "DELETE FROM user_connections \
        WHERE user_id = ?1 AND service = 'lastfm'";

    /// Store or replace user `?1`'s link to service `?2`, its document `?3`.
    /// A link already there stays as enabled as it was.
    pub(super) SAVE_LINK = "INSERT INTO user_connections (user_id, service, connection_data, \
        enabled, created_at, updated_at) VALUES (?1, ?2, ?3, 1, ?4, ?4) \
        ON CONFLICT (user_id, service) DO UPDATE SET connection_data = excluded.connection_data, \
        updated_at = excluded.updated_at";
    /// Store or replace user `?1`'s link to service `?2`, its document `?3`,
    /// enabling it.
    pub(super) SAVE_LINK_ENABLED = "INSERT INTO user_connections (user_id, service, \
        connection_data, enabled, created_at, updated_at) VALUES (?1, ?2, ?3, 1, ?4, ?4) \
        ON CONFLICT (user_id, service) DO UPDATE SET connection_data = excluded.connection_data, \
        enabled = 1, updated_at = excluded.updated_at";
    /// Replace the document of user `?1`'s link to service `?2`, if it exists.
    pub(super) REPLACE_LINK_DOCUMENT = "UPDATE user_connections SET connection_data = ?3, \
        updated_at = ?4 WHERE user_id = ?1 AND service = ?2";
    /// Remove user `?1`'s link to service `?2`.
    pub(super) DELETE_LINK = "DELETE FROM user_connections \
        WHERE user_id = ?1 AND service = ?2";
    /// Remove every link holding a value sealed under the data key. A
    /// document sealed whole is walked as an empty array, because
    /// `json_tree` fails the whole statement on text that is not JSON.
    pub(super) FORGET_SEALED_LINKS = "DELETE FROM user_connections \
        WHERE connection_data LIKE 'v3:%' OR EXISTS ( \
        SELECT 1 FROM json_tree(CASE WHEN json_valid(user_connections.connection_data) \
        THEN user_connections.connection_data ELSE '[]' END) AS tree \
        WHERE tree.type = 'text' AND tree.value LIKE 'v3:%')";

    /// Stamp an account's last sign-in, in milliseconds.
    pub(super) STAMP_LAST_LOGIN = "UPDATE auth_users SET last_login_at = ?1 WHERE id = ?2";
    /// Replace one account's federated sealed token document.
    pub(super) SET_PROVIDER_DATA = "UPDATE auth_providers SET provider_data = ?1 WHERE id = ?2";

    /// Insert one session row.
    pub(super) INSERT_TOKEN = "INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, \
        expires_at, last_seen_at, revoked, user_agent, session_kind, label) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, ?9)";
    /// One session by token hash, with its owner's name, role and library
    /// setting read in the same statement.
    pub(super) SESSION_BY_HASH = "SELECT t.id, t.user_id, t.token_hash, t.session_kind, \
        t.label, t.user_agent, t.issued_at, t.expires_at, t.last_seen_at, t.revoked, \
        u.username, COALESCE(u.username_display, u.username) AS username_display, u.role, \
        u.library_mode, u.adds_need_approval \
        FROM auth_tokens t JOIN auth_users u ON u.id = t.user_id WHERE t.token_hash = ?1";
    /// Refresh one session's last use, in milliseconds.
    pub(super) TOUCH_SESSION = "UPDATE auth_tokens SET last_seen_at = ?1 WHERE id = ?2";
    /// Every account a session or an app password was last used by after
    /// ?1 (milliseconds), by id.
    pub(super) SEEN_SINCE = "SELECT user_id FROM auth_tokens WHERE last_seen_at > ?1 \
        UNION SELECT user_id FROM auth_app_passwords WHERE last_used_at > ?1 ORDER BY 1";
    /// One account's unrevoked sessions.
    pub(super) USER_SESSIONS = "SELECT id, user_id, session_kind, label, user_agent, issued_at, \
        last_seen_at, expires_at FROM auth_tokens WHERE user_id = ?1 AND revoked = 0";
    /// Revoke one live session of one account.
    pub(super) REVOKE_SESSION = "UPDATE auth_tokens SET revoked = 1 \
        WHERE id = ?1 AND user_id = ?2 AND revoked = 0";
    /// Revoke live sessions approved in-app by one session of the same account.
    pub(super) REVOKE_APPROVED_CHILDREN = "UPDATE auth_tokens SET revoked = 1 \
        WHERE user_id = ?1 AND approved_by = ?2 AND revoked = 0";
    /// Revoke every live session of one account.
    pub(super) REVOKE_LIVE_USER_SESSIONS = "UPDATE auth_tokens SET revoked = 1 \
        WHERE user_id = ?1 AND revoked = 0";
    /// Insert a companion. A manual session has a NULL App Connect identity.
    pub(super) INSERT_COMPANION_TOKEN = "INSERT INTO auth_tokens (id, user_id, token_hash, \
        issued_at, expires_at, last_seen_at, revoked, session_kind, label, app_connect_key, \
        approved_by) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?4, 0, 'companion', ?6, ?7, ?8)";
    /// The App Connect device key of a live, non-child companion session owned
    /// by the caller, by primary key and owner.
    pub(super) LIVE_ROOT_APPROVER = "SELECT app_connect_key FROM auth_tokens \
        WHERE id = ?1 AND user_id = ?2 AND session_kind = 'companion' \
        AND app_connect_key IS NOT NULL AND approved_by IS NULL \
        AND revoked = 0 AND expires_at > ?3";
    /// Revoke a user's manually issued companion sessions under one label.
    pub(super) REVOKE_MANUAL_COMPANIONS = "UPDATE auth_tokens SET revoked = 1 \
        WHERE user_id = ?1 AND label = ?2 AND session_kind = 'companion' \
        AND app_connect_key IS NULL AND revoked = 0";
    /// Revoke a user's previous session for a registered client and device.
    pub(super) REVOKE_CONNECTED_DEVICE = "UPDATE auth_tokens SET revoked = 1 \
        WHERE user_id = ?1 AND app_connect_key = ?2 AND revoked = 0";
    /// Active App Connect devices for the user and whether the requested one exists.
    pub(super) CONNECTED_DEVICE_COUNTS = "SELECT COUNT(*) AS total, \
        COUNT(CASE WHEN app_connect_key = ?2 THEN 1 END) > 0 AS existing \
        FROM auth_tokens WHERE user_id = ?1 AND app_connect_key IS NOT NULL AND revoked = 0 AND expires_at > ?3";
    /// The unrevoked session behind one token hash.
    pub(super) SESSION_OWNER = "SELECT id, user_id, session_kind, expires_at FROM auth_tokens \
        WHERE token_hash = ?1 AND revoked = 0";
    /// Delete a batch of revoked or expired sessions: expiry `?1` in
    /// milliseconds, batch size `?2`. Each branch uses its own index
    /// (`idx_auth_tokens_revoked` and `idx_auth_tokens_expires`).
    pub(super) SWEEP_DEAD_TOKENS = "DELETE FROM auth_tokens WHERE id IN ( \
        SELECT id FROM auth_tokens WHERE revoked = 1 \
        UNION ALL \
        SELECT id FROM auth_tokens WHERE revoked = 0 AND expires_at <= ?1 \
        LIMIT ?2)";

    /// Drop OIDC states that expired by a time, in milliseconds.
    pub(super) DELETE_EXPIRED_OIDC_STATES = "DELETE FROM auth_oidc_states WHERE expires_at <= ?1";
    /// Store one OIDC state, replacing one of the same name.
    pub(super) STORE_OIDC_STATE = "INSERT OR REPLACE INTO auth_oidc_states \
        (state, created_at, expires_at, code_verifier) VALUES (?1, ?2, ?3, ?4)";
    /// One OIDC state.
    pub(super) OIDC_STATE = "SELECT code_verifier, expires_at FROM auth_oidc_states \
        WHERE state = ?1";
    /// Drop one OIDC state.
    pub(super) DELETE_OIDC_STATE = "DELETE FROM auth_oidc_states WHERE state = ?1";

    /// Count active (unrevoked, unexpired) admin API keys across the install.
    pub(super) ACTIVE_API_KEY_COUNT = "SELECT COUNT(*) FROM auth_api_keys \
        WHERE revoked = 0 AND (expires_at IS NULL OR expires_at > ?1)";
    /// Insert one admin API key.
    pub(super) INSERT_API_KEY = "INSERT INTO auth_api_keys (id, user_id, name, key_prefix, \
        token_hash, scope, created_at, expires_at, revoked) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)";
    /// One API key by token hash, with its owner's name, role and library
    /// mode in the same read.
    pub(super) API_KEY_BY_HASH = "SELECT k.id, k.user_id, k.token_hash, k.scope, k.expires_at, \
        k.last_used_at, k.revoked, u.username, COALESCE(u.username_display, u.username) AS \
        username_display, u.role, u.library_mode FROM auth_api_keys k JOIN auth_users u ON u.id = k.user_id \
        WHERE k.token_hash = ?1";
    /// Refresh one API key's last use, in milliseconds.
    pub(super) TOUCH_API_KEY = "UPDATE auth_api_keys SET last_used_at = ?1 WHERE id = ?2";
    /// Every unrevoked admin API key, newest first, with its creator's display name.
    pub(super) LIST_API_KEYS = "SELECT k.id, k.user_id, k.name, k.key_prefix, k.scope, \
        k.created_at, k.expires_at, k.last_used_at, \
        COALESCE(u.username_display, u.username, u.display_name) AS created_by \
        FROM auth_api_keys k JOIN auth_users u ON u.id = k.user_id \
        WHERE k.revoked = 0 ORDER BY k.created_at DESC, k.id ASC";
    /// Revoke one live API key.
    pub(super) REVOKE_API_KEY = "UPDATE auth_api_keys SET revoked = 1 \
        WHERE id = ?1 AND revoked = 0";
    /// Revoke every live API key owned by one account (on admin demotion).
    pub(super) REVOKE_USER_API_KEYS = "UPDATE auth_api_keys SET revoked = 1 \
        WHERE user_id = ?1 AND revoked = 0";

    /// One account row, in [`USER_COLUMNS`] order.
    pub(super) row UserRow for [USER_BY_ID, USER_BY_USERNAME, USER_BY_EMAIL, USER_PAGE] {
        id: String,
        display_name: String,
        email: Option<String>,
        avatar_url: Option<String>,
        role: String,
        created_at: Millis,
        last_login_at: Option<Millis>,
        username: Option<String>,
        username_display: Option<String>,
        library_mode: LibraryMode,
        adds_need_approval: bool,
    }
    /// One sign-in binding.
    pub(super) row BindingRow for [PROVIDER_BINDING] {
        id: String,
        user_id: String,
        provider: String,
        provider_uid: String,
    }
    /// One session and its owner, for the session gate.
    pub(super) row SessionLookupRow for [SESSION_BY_HASH] {
        id: String,
        user_id: String,
        token_hash: String,
        session_kind: String,
        label: Option<String>,
        user_agent: Option<String>,
        issued_at: Millis,
        expires_at: Millis,
        last_seen_at: Millis,
        revoked: bool,
        username: Option<String>,
        username_display: Option<String>,
        role: String,
        library_mode: LibraryMode,
        adds_need_approval: bool,
    }
    /// One session in an account's session list.
    pub(super) row SessionListRow for [USER_SESSIONS] {
        id: String,
        user_id: String,
        session_kind: String,
        label: Option<String>,
        user_agent: Option<String>,
        issued_at: Millis,
        last_seen_at: Millis,
        expires_at: Millis,
    }
    /// The session behind a token hash.
    pub(super) row SessionOwnerRow for [SESSION_OWNER] {
        id: String,
        user_id: String,
        session_kind: String,
        expires_at: Millis,
    }
    /// An account's active App Connect devices, and whether one of them is
    /// the requested device.
    pub(super) row ConnectedDeviceCountsRow for [CONNECTED_DEVICE_COUNTS] {
        total: u64,
        existing: bool,
    }
    /// One stored OIDC state.
    pub(super) row OidcStateRow for [OIDC_STATE] {
        code_verifier: Option<String>,
        expires_at: Millis,
    }
    /// One API key and its owner, for the session gate.
    pub(super) row ApiKeyLookupRow for [API_KEY_BY_HASH] {
        id: String,
        user_id: String,
        token_hash: String,
        scope: String,
        expires_at: Option<Millis>,
        last_used_at: Option<Millis>,
        revoked: bool,
        username: Option<String>,
        username_display: Option<String>,
        role: String,
        library_mode: LibraryMode,
    }
    /// One unrevoked API key with its creator's display name.
    pub(super) row ApiKeyListRow for [LIST_API_KEYS] {
        id: String,
        user_id: String,
        name: String,
        key_prefix: String,
        scope: String,
        created_at: Millis,
        expires_at: Option<Millis>,
        last_used_at: Option<Millis>,
        created_by: String,
    }
}

/// [`USERS_BY_IDS`] for `len` ids.
pub(super) fn users_by_ids(len: ListLen) -> String {
    format!(
        "SELECT {USER_COLUMNS} FROM auth_users WHERE id IN ({})",
        vec!["?"; len.get()].join(", ")
    )
}
