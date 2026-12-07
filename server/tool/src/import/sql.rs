//! The importer's reads of the target, its follow/approval/concert row
//! writes, and its audit rows. Account, sign-in, app-password and recycle-bin
//! writes still go through `auth` and `library`.

use droppedneedle_kernel::db::statement::Statement;
use droppedneedle_kernel::db::time::Millis;
use rusqlite::{Connection, Row};

droppedneedle_kernel::sql! {
    /// Every account in the target.
    pub(super) USERS = "SELECT id, display_name, email, avatar_url, role, created_at, \
             last_login_at, username, username_display FROM auth_users";
    /// Every sign-in provider link in the target.
    pub(super) PROVIDERS = "SELECT user_id, provider, provider_uid, provider_data, password_hash, \
             hash_scheme, created_at FROM auth_providers";
    /// Every app password in the target.
    pub(super) APP_PASSWORDS = "SELECT user_id, name, secret_sha256, created_at, last_used_at, \
             last_client, revoked FROM auth_app_passwords";
    /// Every followed artist in the target.
    pub(super) FOLLOWS = "SELECT user_id, artist_mbid_lower, auto_download, followed_at, \
             updated_at FROM acquire_followed_artists";
    /// Every auto-download approval in the target.
    pub(super) APPROVALS = "SELECT user_id, artist_mbid_lower, state, requested_at, \
             reviewed_by_id, reviewed_by_name, reviewed_at, batch_id, source \
             FROM auto_download_approvals";
    /// Every saved concert city in the target.
    pub(super) EVENT_CITIES = "SELECT user_id, city_name, country_code, latitude, longitude, radius_km, \
             position FROM catalog_event_cities";
    /// When each user in the target last looked at their concerts.
    pub(super) EVENT_SEEN = "SELECT user_id, seen_at FROM catalog_event_seen_marks";

    /// An account in the target.
    #[derive(Debug, Clone)]
    pub(super) row UserRow for [USERS] {
        id: String,
        display_name: String,
        email: Option<String>,
        avatar_url: Option<String>,
        role: String,
        created_at: i64,
        last_login_at: Option<i64>,
        username: Option<String>,
        username_display: Option<String>,
    }
    /// A sign-in provider link in the target.
    #[derive(Debug, Clone)]
    pub(super) row ProviderRow for [PROVIDERS] {
        user_id: String,
        provider: String,
        provider_uid: String,
        provider_data: Option<String>,
        password_hash: Option<String>,
        hash_scheme: Option<String>,
        created_at: i64,
    }
    /// An app password in the target.
    #[derive(Debug, Clone)]
    pub(super) row AppPasswordRow for [APP_PASSWORDS] {
        user_id: String,
        name: String,
        secret_sha256: String,
        created_at: i64,
        last_used_at: Option<i64>,
        last_client: Option<String>,
        revoked: i64,
    }
    /// A followed artist in the target.
    #[derive(Debug, Clone)]
    pub(super) row FollowRow for [FOLLOWS] {
        user_id: String,
        artist_mbid_lower: String,
        auto_download: i64,
        followed_at: i64,
        updated_at: i64,
    }
    /// An auto-download approval in the target.
    #[derive(Debug, Clone)]
    pub(super) row ApprovalRow for [APPROVALS] {
        user_id: String,
        artist_mbid_lower: String,
        state: String,
        requested_at: i64,
        reviewed_by_id: Option<String>,
        reviewed_by_name: Option<String>,
        reviewed_at: Option<i64>,
        batch_id: Option<String>,
        source: Option<String>,
    }
    /// A saved concert city in the target.
    #[derive(Debug, Clone)]
    pub(super) row EventCityRow for [EVENT_CITIES] {
        user_id: String,
        city_name: String,
        country_code: Option<String>,
        latitude: f64,
        longitude: f64,
        radius_km: f64,
        position: i64,
    }
    /// When a user in the target last looked at their concerts.
    pub(super) row EventSeenRow for [EVENT_SEEN] {
        user_id: String,
        seen_at: Millis,
    }

    /// Add a follow as it stands, with its own times.
    pub(super) INSERT_FOLLOW_ROW = "INSERT INTO acquire_followed_artists (user_id, artist_mbid, \
             artist_mbid_lower, artist_name, auto_download, followed_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
    /// Write a follow's merged values.
    pub(super) MERGE_FOLLOW_ROW = "UPDATE acquire_followed_artists SET auto_download = ?3, \
             followed_at = ?4, updated_at = ?5 WHERE user_id = ?1 AND artist_mbid_lower = ?2";
    /// Add an approval as it stands.
    pub(super) INSERT_APPROVAL_ROW = "INSERT INTO auto_download_approvals (user_id, artist_mbid, \
             artist_mbid_lower, artist_name, state, requested_at, reviewed_by_id, reviewed_by_name, \
             reviewed_at, batch_id, source) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)";
    /// Write an approval's merged values.
    pub(super) MERGE_APPROVAL_ROW = "UPDATE auto_download_approvals SET state = ?3, requested_at = ?4, \
             reviewed_by_id = ?5, reviewed_by_name = ?6, reviewed_at = ?7, batch_id = ?8, source = ?9 \
             WHERE user_id = ?1 AND artist_mbid_lower = ?2";
    /// Add one saved concert city; a repeated coordinate keeps its first entry.
    pub(super) INSERT_EVENT_CITY = "INSERT INTO catalog_event_cities (user_id, city_name, country_code, \
             latitude, longitude, radius_km, position) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT(user_id, latitude, longitude) DO NOTHING";
    /// Stamp when a user last opened the events page.
    pub(super) SET_EVENT_SEEN = "INSERT INTO catalog_event_seen_marks (user_id, seen_at) VALUES (?1, ?2) \
             ON CONFLICT(user_id) DO UPDATE SET seen_at = excluded.seen_at";

    /// Add the audit row of an import run.
    pub(super) INSERT_IMPORT_RUN = "INSERT INTO import_runs (id, instance_id, exported_at, exit_code, \
             entity_counts, applied_at) VALUES (?, ?, ?, ?, ?, ?)";
    /// Refresh an import run's audit row.
    pub(super) UPDATE_IMPORT_RUN = "UPDATE import_runs SET exit_code = ?, entity_counts = ? WHERE id = ?";
}

/// Every row a statement with no parameters answers.
pub(super) fn all_rows<T>(
    conn: &Connection,
    statement: Statement,
    read: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut prepared = conn.prepare(statement.text())?;
    let rows = prepared.query_map([], read)?;
    rows.collect()
}
