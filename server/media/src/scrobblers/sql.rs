//! The scrobble servers store's statements.

#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_kernel::db::time::Millis;

use super::models::ScrobblerProblem;

droppedneedle_kernel::sql! {
    /// A link that can receive plays: its own switch is on, it holds a
    /// token, and its server is on. Shared by `ANY_ACTIVE`, `QUEUE_PLAY`
    /// and `ACTIVE_LINKS` so every writer and reader agrees on I1.
    pub(super) fragment ACTIVE_LINK = "l.user_id = ?1 AND l.enabled = 1 \
         AND l.token_sealed IS NOT NULL AND s.enabled = 1";
    /// The admin server list's rows, with token-bearing link count and the
    /// latest successful send.
    fragment ADMIN_SERVER_QUERY = "SELECT s.id AS id, s.name AS name, \
         s.base_url AS base_url, s.enabled AS enabled, \
         COALESCE(SUM(CASE WHEN l.token_sealed IS NOT NULL THEN 1 ELSE 0 END), 0) AS linked_users, \
         MAX(l.last_sent_at) AS last_sent_at, s.updated_at AS updated_at \
         FROM media_scrobblers s \
         LEFT JOIN media_scrobbler_links l ON l.scrobbler_id = s.id";
    /// Every admin-listed server, named order.
    pub(super) ADMIN_LIST = ADMIN_SERVER_QUERY + " GROUP BY s.id \
         ORDER BY s.name COLLATE NOCASE, s.id";
    /// One admin-listed server, after a save.
    pub(super) ADMIN_SERVER = ADMIN_SERVER_QUERY + " WHERE s.id = ?1 GROUP BY s.id";
    /// One admin server row.
    pub(super) row AdminServerRow for [ADMIN_LIST, ADMIN_SERVER] {
        id: String,
        name: String,
        base_url: String,
        enabled: bool,
        linked_users: i64,
        last_sent_at: Option<Millis>,
        updated_at: Millis,
    }
    /// How many servers an install holds (the cap is checked in the write).
    pub(super) SERVER_COUNT = "SELECT COUNT(*) FROM media_scrobblers";
    /// Whether another server already has this name, case-insensitively.
    pub(super) SERVER_NAME_TAKEN = "SELECT EXISTS (SELECT 1 FROM media_scrobblers \
         WHERE name COLLATE NOCASE = ?1)";
    /// Whether another server than `?2` has this name.
    pub(super) SERVER_NAME_TAKEN_OTHER = "SELECT EXISTS (SELECT 1 FROM media_scrobblers \
         WHERE name COLLATE NOCASE = ?1 AND id <> ?2)";
    /// Insert one server.
    pub(super) INSERT_SERVER = "INSERT INTO media_scrobblers \
         (id, name, base_url, enabled, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)";
    /// One stored server row, for an update.
    pub(super) SERVER_STORED = "SELECT base_url, enabled FROM media_scrobblers \
         WHERE id = ?1";
    /// One stored server row, for an update.
    pub(super) row StoredServerRow for [SERVER_STORED] {
        base_url: String,
        enabled: bool,
    }
    /// Replace one server's editable fields.
    pub(super) UPDATE_SERVER = "UPDATE media_scrobblers \
         SET name = ?2, base_url = ?3, enabled = ?4, updated_at = ?5 WHERE id = ?1";
    /// Clear every token-sealed link on a server whose address changed.
    pub(super) RESET_LINKS_FOR_ADDRESS = "UPDATE media_scrobbler_links \
         SET token_sealed = NULL, confirmed = 0, problem = 'address_changed', \
         problem_at = ?2, updated_at = ?2 \
         WHERE scrobbler_id = ?1 AND token_sealed IS NOT NULL";
    /// Drop every waiting send of a server, through its links' primary key.
    pub(super) DELETE_SERVER_SENDS = "DELETE FROM media_scrobbler_sends \
         WHERE scrobbler_id = ?1 AND user_id IN \
         (SELECT user_id FROM media_scrobbler_links WHERE scrobbler_id = ?1)";
    /// Delete one server; its links and their sends cascade.
    pub(super) DELETE_SERVER = "DELETE FROM media_scrobblers WHERE id = ?1";
    /// The caller's roster rows: enabled servers plus disabled ones they
    /// linked.
    fragment MY_SERVER_QUERY = "SELECT s.id AS id, s.name AS name, s.enabled AS server_on, \
         l.user_id IS NOT NULL AS has_link, l.token_sealed AS token_sealed, \
         COALESCE(l.enabled, 0) AS link_enabled, COALESCE(l.confirmed, 0) AS confirmed, \
         l.last_sent_at AS last_sent_at, l.problem AS problem \
         FROM media_scrobblers s \
         LEFT JOIN media_scrobbler_links l ON l.scrobbler_id = s.id AND l.user_id = ?1";
    /// Every server the caller can see on their Scrobbling roster.
    pub(super) MY_SERVERS = MY_SERVER_QUERY + " WHERE s.enabled = 1 OR l.user_id IS NOT NULL \
         ORDER BY s.name COLLATE NOCASE, s.id";
    /// One server as the caller sees it.
    pub(super) MY_SERVER = MY_SERVER_QUERY + " WHERE s.id = ?2";
    /// One roster row.
    pub(super) row MyServerRow for [MY_SERVERS, MY_SERVER] {
        id: String,
        name: String,
        server_on: bool,
        has_link: bool,
        token_sealed: Option<String>,
        link_enabled: bool,
        confirmed: bool,
        last_sent_at: Option<Millis>,
        problem: Option<ScrobblerProblem>,
    }
    /// Waiting sends per server for one caller, by the sends' primary-key
    /// prefix.
    pub(super) WAITING_BY_SERVER = "SELECT scrobbler_id AS scrobbler_id, COUNT(*) AS waiting \
         FROM media_scrobbler_sends WHERE user_id = ?1 GROUP BY scrobbler_id";
    /// One waiting count.
    pub(super) row WaitingByServerRow for [WAITING_BY_SERVER] {
        scrobbler_id: String,
        waiting: i64,
    }
    /// Waiting sends for one link.
    pub(super) WAITING_ONE = "SELECT COUNT(*) FROM media_scrobbler_sends \
         WHERE user_id = ?1 AND scrobbler_id = ?2";
    /// One server's address and switch, before a link check.
    pub(super) SERVER_FOR_LINK = "SELECT base_url, enabled FROM media_scrobblers WHERE id = ?1";
    /// One server's address and switch.
    pub(super) row ServerLinkRow for [SERVER_FOR_LINK] {
        base_url: String,
        enabled: bool,
    }
    /// Insert or update one link without replacing the row, which would
    /// cascade-delete its waiting sends.
    pub(super) UPSERT_LINK = "INSERT INTO media_scrobbler_links \
         (user_id, scrobbler_id, token_sealed, enabled, confirmed, created_at, updated_at) \
         VALUES (?1, ?2, ?3, 1, ?4, ?5, ?5) \
         ON CONFLICT (user_id, scrobbler_id) DO UPDATE SET \
         token_sealed = excluded.token_sealed, enabled = 1, \
         confirmed = excluded.confirmed, problem = NULL, problem_at = NULL, \
         updated_at = excluded.updated_at";
    /// Whether a link already holds waiting sends to enqueue its job for.
    pub(super) LINK_HAS_SENDS = "SELECT EXISTS (SELECT 1 FROM media_scrobbler_sends \
         WHERE user_id = ?1 AND scrobbler_id = ?2)";
    /// Switch one link on or off.
    pub(super) SET_LINK_ENABLED = "UPDATE media_scrobbler_links \
         SET enabled = ?3, updated_at = ?4 WHERE user_id = ?1 AND scrobbler_id = ?2";
    /// Drop one link's waiting sends.
    pub(super) DELETE_LINK_SENDS = "DELETE FROM media_scrobbler_sends \
         WHERE user_id = ?1 AND scrobbler_id = ?2";
    /// Delete one link; its sends cascade.
    pub(super) DELETE_LINK = "DELETE FROM media_scrobbler_links \
         WHERE user_id = ?1 AND scrobbler_id = ?2";
    /// Queue one counted play for every active link of its owner. The
    /// active set is decided inside the play's own write.
    pub(super) QUEUE_PLAY = "INSERT INTO media_scrobbler_sends \
         (user_id, scrobbler_id, played_at, play_id) \
         SELECT l.user_id, l.scrobbler_id, ?2, ?3 \
         FROM media_scrobbler_links l \
         JOIN media_scrobblers s ON s.id = l.scrobbler_id \
         WHERE " + ACTIVE_LINK + " RETURNING scrobbler_id";
    /// Whether a caller has any active server link.
    pub(super) ANY_ACTIVE = "SELECT EXISTS (SELECT 1 FROM media_scrobbler_links l \
         JOIN media_scrobblers s ON s.id = l.scrobbler_id WHERE " + ACTIVE_LINK + ")";
    /// Every active link of a caller, for Now Playing.
    pub(super) ACTIVE_LINKS = "SELECT l.scrobbler_id AS scrobbler_id, \
         s.base_url AS base_url, l.token_sealed AS token_sealed \
         FROM media_scrobbler_links l \
         JOIN media_scrobblers s ON s.id = l.scrobbler_id \
         WHERE " + ACTIVE_LINK + " ORDER BY l.scrobbler_id";
    /// One active link row.
    pub(super) row ActiveLinkRow for [ACTIVE_LINKS] {
        scrobbler_id: String,
        base_url: String,
        token_sealed: String,
    }
    /// One link's token and switch, for a job's snapshot.
    pub(super) JOB_LINK = "SELECT token_sealed, enabled FROM media_scrobbler_links \
         WHERE user_id = ?1 AND scrobbler_id = ?2";
    /// One job link row.
    pub(super) row JobLinkRow for [JOB_LINK] {
        token_sealed: Option<String>,
        enabled: bool,
    }
    /// Up to 25 waiting sends of one link, paired with their plays.
    pub(super) BATCH = "SELECT s.play_id AS play_id, s.played_at AS played_at, \
         p.id AS play_exists, p.track_name AS track_name, p.artist_name AS artist_name, \
         p.album_name AS album_name, p.duration_ms AS duration_ms, \
         p.recording_mbid AS recording_mbid \
         FROM media_scrobbler_sends s \
         LEFT JOIN library_play_history p ON p.id = s.play_id \
         WHERE s.user_id = ?1 AND s.scrobbler_id = ?2 \
         ORDER BY s.played_at, s.play_id LIMIT 25";
    /// One waiting send row.
    pub(super) row BatchRow for [BATCH] {
        play_id: String,
        played_at: Millis,
        play_exists: Option<String>,
        track_name: Option<String>,
        artist_name: Option<String>,
        album_name: Option<String>,
        duration_ms: Option<i64>,
        recording_mbid: Option<String>,
    }
    /// Prune one link's sends older than the window.
    pub(super) PRUNE_EXPIRED = "DELETE FROM media_scrobbler_sends \
         WHERE user_id = ?1 AND scrobbler_id = ?2 AND played_at < ?3";
    /// Drop one send row.
    pub(super) DELETE_SEND = "DELETE FROM media_scrobbler_sends \
         WHERE user_id = ?1 AND scrobbler_id = ?2 AND played_at = ?3 AND play_id = ?4";
    /// Record one delivered play on the link its token snapshot belonged to.
    pub(super) RECORD_DELIVERED = "UPDATE media_scrobbler_links \
         SET last_sent_at = ?3, confirmed = 1, problem = NULL, problem_at = NULL, \
         updated_at = ?3 \
         WHERE user_id = ?1 AND scrobbler_id = ?2 AND token_sealed = ?4";
    /// Record a link's delivery problem, guarded by its token snapshot.
    pub(super) RECORD_PROBLEM = "UPDATE media_scrobbler_links \
         SET problem = ?3, problem_at = ?4, updated_at = ?4 \
         WHERE user_id = ?1 AND scrobbler_id = ?2 AND token_sealed = ?5";
    /// Drop a refused or unreadable token, guarded by its snapshot.
    pub(super) DROP_TOKEN = "UPDATE media_scrobbler_links \
         SET token_sealed = NULL, confirmed = 0, problem = ?3, problem_at = ?4, \
         updated_at = ?4 \
         WHERE user_id = ?1 AND scrobbler_id = ?2 AND token_sealed = ?5";
}
