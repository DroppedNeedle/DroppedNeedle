//! The follows' statements: follows, auto-download approvals and import
//! batches, and the follow poll's cursors and feed.

use droppedneedle_kernel::db::statement::ListLen;

droppedneedle_kernel::sql! {
    // Follows.

    /// Which of several artists one user follows.
    family FOLLOWED_AMONG = followed_among;
    /// Whether user `?1` follows artist `?2`.
    pub(crate) IS_FOLLOWED = "SELECT 1 FROM acquire_followed_artists \
         WHERE user_id = ?1 AND artist_mbid_lower = ?2";
    /// The followed artist `?2` of user `?1`: `(mbid, name)`.
    pub(crate) FOLLOWED_ARTIST = "SELECT artist_mbid, artist_name FROM acquire_followed_artists \
         WHERE user_id = ?1 AND artist_mbid_lower = ?2";
    /// Unfollow one artist.
    pub(crate) UNFOLLOW = "DELETE FROM acquire_followed_artists \
         WHERE user_id = ?1 AND artist_mbid_lower = ?2";
    /// Follow one artist; a conflict keeps the intent and start date and
    /// takes the name.
    pub(crate) UPSERT_FOLLOW = "INSERT INTO acquire_followed_artists (user_id, artist_mbid, \
         artist_mbid_lower, artist_name, auto_download, followed_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5) \
         ON CONFLICT (user_id, artist_mbid_lower) DO UPDATE SET \
         artist_name = excluded.artist_name, updated_at = ?5";
    /// Re-follow user `?2`'s existing follow of artist `?3` at `?1`,
    /// keeping its name.
    pub(crate) TOUCH_FOLLOW = "UPDATE acquire_followed_artists SET updated_at = ?1 \
         WHERE user_id = ?2 AND artist_mbid_lower = ?3";
    /// The artist name of request row `?1` when the row is for artist `?2`
    /// (lowercased).
    pub(crate) REQUEST_ARTIST_NAME = "SELECT artist_name FROM request_history \
         WHERE musicbrainz_id_lower = ?1 AND lower(artist_mbid) = ?2";
    /// End user `?1`'s follow rows for artist `?2` that have not started
    /// (waiting, or left pending with no task by a busy database), as
    /// cancelled at `?3`. A row someone else joined keeps waiting for them;
    /// one the owner asked for by hand is a person's ask and stays.
    pub(crate) END_WAITING_FOLLOWS = "UPDATE request_history SET status = 'cancelled', \
         completed_at = ?3, dispatch_authorized = 0, generation = generation + 1 \
         WHERE user_id = ?1 AND lower(artist_mbid) = ?2 AND origin = 'follow' \
           AND request_kind = 'album' AND status IN ('queued', 'pending') \
           AND download_task_id IS NULL \
           AND NOT EXISTS (SELECT 1 FROM request_history_requesters r \
             WHERE r.musicbrainz_id_lower = request_history.musicbrainz_id_lower \
               AND r.user_id <> ?1) \
         RETURNING musicbrainz_id_lower";
    /// Set the auto-download intent `?1` on one followed row.
    pub(crate) SET_INTENT = "UPDATE acquire_followed_artists SET auto_download = ?1, \
         updated_at = ?2 WHERE user_id = ?3 AND artist_mbid_lower = ?4";
    /// Follow with auto-download on, or turn it on for an existing follow.
    pub(crate) FOLLOW_ARMED = "INSERT INTO acquire_followed_artists (user_id, artist_mbid, \
         artist_mbid_lower, artist_name, auto_download, followed_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5) \
         ON CONFLICT (user_id, artist_mbid_lower) DO UPDATE SET \
         auto_download = 1, updated_at = ?5";

    // Auto-download approvals and import batches.

    /// File (or refresh) one pending ask; a row in state `?7` stays.
    pub(crate) FILE_APPROVAL = "INSERT INTO auto_download_approvals (user_id, artist_mbid, \
         artist_mbid_lower, artist_name, state, requested_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT (user_id, artist_mbid_lower) DO UPDATE SET \
         artist_name = excluded.artist_name, state = excluded.state, \
         requested_at = excluded.requested_at, reviewed_by_id = NULL, \
         reviewed_by_name = NULL, reviewed_at = NULL, batch_id = NULL \
         WHERE auto_download_approvals.state <> ?7";
    /// Withdraw user `?1`'s ask for artist `?2` while in state `?3`.
    pub(crate) WITHDRAW_APPROVAL = "DELETE FROM auto_download_approvals WHERE user_id = ?1 \
         AND artist_mbid_lower = ?2 AND state = ?3";
    /// One ask in state `?3`: `(mbid, name, user name, requested at)`.
    pub(crate) APPROVAL_IN_STATE = "SELECT a.artist_mbid, a.artist_name, u.display_name, \
         a.requested_at FROM auto_download_approvals a LEFT JOIN auth_users u ON u.id = a.user_id \
         WHERE a.user_id = ?1 AND a.artist_mbid_lower = ?2 AND a.state = ?3";
    /// Move one ask to state `?3`, stamping the reviewer.
    pub(crate) DECIDE_APPROVAL = "UPDATE auto_download_approvals SET state = ?3, \
         reviewed_by_id = ?4, reviewed_by_name = ?5, reviewed_at = ?6 \
         WHERE user_id = ?1 AND artist_mbid_lower = ?2";
    /// One batch's rows in state `?2`: `(user id, mbid, name)`.
    pub(crate) BATCH_ROWS = "SELECT user_id, artist_mbid, artist_name \
         FROM auto_download_approvals WHERE batch_id = ?1 AND state = ?2 ORDER BY artist_name";
    /// Move one batch's rows in state `?6` to `?2`, stamping the reviewer.
    pub(crate) DECIDE_BATCH = "UPDATE auto_download_approvals SET state = ?2, \
         reviewed_by_id = ?3, reviewed_by_name = ?4, reviewed_at = ?5 \
         WHERE batch_id = ?1 AND state = ?6";
    /// Pending units: single asks plus one per pending batch.
    pub(crate) PENDING_UNITS = "SELECT (SELECT COUNT(*) FROM auto_download_approvals \
         WHERE state = 'pending' AND batch_id IS NULL) + \
         (SELECT COUNT(*) FROM (SELECT batch_id, user_id FROM auto_download_approvals \
         WHERE state = 'pending' AND batch_id IS NOT NULL GROUP BY batch_id, user_id))";
    /// Pending singles (`?1` false) or batch members (`?1` true), oldest
    /// first: `(user id, user name, mbid, name, requested at, batch id)`.
    pub(crate) PENDING_APPROVALS = "SELECT a.user_id, u.display_name, a.artist_mbid, \
         a.artist_name, a.requested_at, a.batch_id FROM auto_download_approvals a \
         LEFT JOIN auth_users u ON u.id = a.user_id \
         WHERE a.state = 'pending' AND (a.batch_id IS NOT NULL) = ?1 \
         ORDER BY a.requested_at ASC, a.artist_name ASC";

    /// Granted rows of plain users, by artist name.
    pub(crate) APPROVED_APPROVALS = "SELECT a.user_id, u.display_name, a.artist_mbid, \
         a.artist_name, a.requested_at, a.batch_id FROM auto_download_approvals a \
         LEFT JOIN auth_users u ON u.id = a.user_id \
         WHERE a.state = 'approved' AND COALESCE(u.role, 'user') NOT IN ('admin', 'trusted') \
         ORDER BY a.artist_name ASC, a.user_id ASC";

    // The follow poll.

    /// Followed artists due at `?1`, never-polled first, at most `?2`.
    pub(crate) CURSORS_DUE = "SELECT f.artist_mbid_lower, MIN(f.artist_mbid), \
         MIN(f.artist_name), MAX(c.baselined), MAX(c.cursor_date), MAX(c.next_poll_at), \
         MAX(c.pending) \
         FROM acquire_followed_artists f \
         LEFT JOIN acquire_follow_cursors c ON c.artist_mbid_lower = f.artist_mbid_lower \
         GROUP BY f.artist_mbid_lower \
         HAVING MAX(c.next_poll_at) IS NULL OR MAX(c.next_poll_at) <= ?1 \
         ORDER BY COALESCE(MAX(c.next_poll_at), 0), f.artist_mbid_lower LIMIT ?2";
    /// One polled artist's cursor, in the shape of [`CURSORS_DUE`].
    pub(crate) CURSOR = "SELECT c.artist_mbid_lower, c.artist_mbid_lower, '', c.baselined, \
         c.cursor_date, c.next_poll_at, c.pending FROM acquire_follow_cursors c \
         WHERE c.artist_mbid_lower = ?1";
    /// One artist's known release groups.
    pub(crate) KNOWN_RELEASES = "SELECT rg_mbid_lower FROM artist_known_releases \
         WHERE artist_mbid_lower = ?1";
    /// Followers of artist `?1` with auto-download on:
    /// `(user id, role, verdict, name, library mode, adds wait)`. The name
    /// is the login a person's own asks show.
    pub(crate) AUTO_FOLLOWERS = "SELECT f.user_id, u.role, a.state, \
         COALESCE(u.username_display, u.username), u.library_mode, u.adds_need_approval \
         FROM acquire_followed_artists f \
         JOIN auth_users u ON u.id = f.user_id \
         LEFT JOIN auto_download_approvals a \
           ON a.user_id = f.user_id AND a.artist_mbid_lower = f.artist_mbid_lower \
         WHERE f.artist_mbid_lower = ?1 AND f.auto_download = 1 \
         ORDER BY f.user_id";
    /// Store one cursor.
    pub(crate) PUT_CURSOR = "INSERT OR REPLACE INTO acquire_follow_cursors (artist_mbid_lower, \
         baselined, cursor_date, next_poll_at, pending) \
         VALUES (?1, ?2, ?3, ?4, ?5)";
    /// Remember one known release group.
    pub(crate) ADD_KNOWN_RELEASE = "INSERT OR IGNORE INTO artist_known_releases \
         (artist_mbid_lower, rg_mbid_lower) VALUES (?1, ?2)";
    /// Name artist `?1`'s follows still carrying placeholder `?3` as `?2`.
    pub(crate) RENAME_PLACEHOLDER_FOLLOWS = "UPDATE acquire_followed_artists \
         SET artist_name = ?2 WHERE artist_mbid_lower = ?1 AND artist_name = ?3";
    /// Name artist `?1`'s feed rows still carrying placeholder `?3` as `?2`.
    pub(crate) RENAME_PLACEHOLDER_FEED = "UPDATE acquire_new_release_feed \
         SET artist_name = ?2 WHERE artist_mbid_lower = ?1 AND artist_name = ?3";
    /// Add one release to the followers' feed; a known one keeps its time.
    pub(crate) ADD_FEED_RELEASE = "INSERT OR IGNORE INTO acquire_new_release_feed \
         (release_group_mbid_lower, release_group_mbid, artist_mbid_lower, artist_name, title, \
         primary_type, secondary_types, first_release_date, discovered_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
    /// The feed's releases out in the week up to day `?1` and not yet
    /// announced, oldest first.
    pub(crate) RELEASED_UNANNOUNCED = "SELECT release_group_mbid_lower, release_group_mbid, \
         artist_mbid_lower, artist_name, title, primary_type FROM acquire_new_release_feed \
         WHERE announced_at IS NULL AND first_release_date BETWEEN date(?1, '-6 days') AND ?1 \
         AND length(first_release_date) = 10 ORDER BY first_release_date LIMIT 200";
    pub(crate) row ReleasedRelease for [RELEASED_UNANNOUNCED] {
        release_group_mbid_lower: String,
        release_group_mbid: String,
        artist_mbid_lower: String,
        artist_name: String,
        title: String,
        primary_type: Option<String>,
    }
    /// The followers of artist `?1` to tell release `?2` is out: all but
    /// one whose follow asked for its download.
    pub(crate) RELEASE_LISTENERS = "SELECT f.user_id FROM acquire_followed_artists f \
         WHERE f.artist_mbid_lower = ?1 AND NOT EXISTS (SELECT 1 FROM request_history r \
         WHERE r.musicbrainz_id_lower = ?2 AND r.origin = 'follow' AND r.user_id = f.user_id)";
    /// Mark feed release `?1` announced at `?2`.
    pub(crate) MARK_ANNOUNCED = "UPDATE acquire_new_release_feed SET announced_at = ?2 \
         WHERE release_group_mbid_lower = ?1";
}

/// Which of `artists` artists one user (the first value) follows.
pub(crate) fn followed_among(artists: ListLen) -> String {
    format!(
        "SELECT artist_mbid_lower FROM acquire_followed_artists \
         WHERE user_id = ? AND artist_mbid_lower IN ({})",
        artists.marks()
    )
}
