//! The statements of compat's own tables and reads: saved play queues, bookmarks, shares and
//! the read of which artists have album art to draw a picture from.

droppedneedle_kernel::sql! {
    /// A user's saved queue, without its items.
    pub(super) QUEUE_HEAD = "SELECT current_index, position_ms, updated_at, changed_by_client \
        FROM compat_play_queues WHERE user_id = ?1";
    pub(super) row QueueHead for [QUEUE_HEAD] {
        current_index: Option<i64>,
        position_ms: i64,
        updated_at: i64,
        changed_by_client: String,
    }
    /// A user's queued file ids in order.
    pub(super) QUEUE_ITEMS = "SELECT file_id FROM compat_play_queue_items \
        WHERE user_id = ?1 ORDER BY item_index";
    /// Save a user's queue, replacing the one they had.
    pub(super) PUT_QUEUE = "INSERT INTO compat_play_queues (user_id, current_index, position_ms, \
        updated_at, changed_by_client) VALUES (?1, ?2, ?3, ?4, ?5) \
        ON CONFLICT (user_id) DO UPDATE SET current_index = excluded.current_index, \
        position_ms = excluded.position_ms, updated_at = excluded.updated_at, \
        changed_by_client = excluded.changed_by_client";
    /// Forget a user's queued items.
    pub(super) CLEAR_QUEUE_ITEMS = "DELETE FROM compat_play_queue_items WHERE user_id = ?1";
    /// Add one item to a user's queue.
    pub(super) ADD_QUEUE_ITEM = "INSERT INTO compat_play_queue_items (user_id, item_index, file_id) \
        VALUES (?1, ?2, ?3)";
    /// A user's bookmarks, most recently changed first.
    pub(super) BOOKMARKS = "SELECT file_id, position_ms, comment, created_at, changed_at \
        FROM compat_bookmarks WHERE user_id = ?1 ORDER BY changed_at DESC, file_id";
    pub(super) row BookmarkColumns for [BOOKMARKS] {
        file_id: String,
        position_ms: i64,
        comment: String,
        created_at: i64,
        changed_at: i64,
    }
    /// Create a bookmark, or move one the user already has on that file.
    pub(super) PUT_BOOKMARK = "INSERT INTO compat_bookmarks (user_id, file_id, position_ms, comment, \
        created_at, changed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
        ON CONFLICT (user_id, file_id) DO UPDATE SET \
        position_ms = excluded.position_ms, comment = excluded.comment, \
        changed_at = excluded.changed_at";
    /// Delete one bookmark.
    pub(super) DELETE_BOOKMARK = "DELETE FROM compat_bookmarks WHERE user_id = ?1 AND file_id = ?2";
    /// Make a share.
    pub(super) PUT_SHARE = "INSERT INTO compat_shares (user_id, description, created_at, expires_at, \
        kind) VALUES (?1, ?2, ?3, ?4, ?5)";
    /// Add one song to a share.
    pub(super) PUT_SHARE_TRACK = "INSERT INTO compat_share_tracks (share_id, position, file_id) \
        VALUES (?1, ?2, ?3)";
    /// One share, with its owner's role.
    pub(super) SHARE = "SELECT share.id, share.user_id, share.description, share.created_at, \
        share.expires_at, share.last_visited_at, share.visit_count, owner.role, share.kind, share.jam_id, \
        share.passcode, share.missed_codes \
        FROM compat_shares share JOIN auth_users owner ON owner.id = share.user_id \
        WHERE share.id = ?1";
    /// A user's shares, newest first, with their role.
    pub(super) SHARES_OF = "SELECT share.id, share.user_id, share.description, share.created_at, \
        share.expires_at, share.last_visited_at, share.visit_count, owner.role, share.kind, share.jam_id, \
        share.passcode, share.missed_codes \
        FROM compat_shares share JOIN auth_users owner ON owner.id = share.user_id \
        WHERE share.user_id = ?1 ORDER BY share.created_at DESC, share.id DESC";
    /// Jam ?1's guest link, with its owner's role.
    pub(super) GUEST_LINK = "SELECT share.id, share.user_id, share.description, \
        share.created_at, share.expires_at, share.last_visited_at, share.visit_count, owner.role, \
        share.kind, share.jam_id, share.passcode, share.missed_codes \
        FROM compat_shares share JOIN auth_users owner ON owner.id = share.user_id \
        WHERE share.jam_id = ?1";
    pub(super) row ShareColumns for [SHARE, SHARES_OF, GUEST_LINK] {
        id: i64,
        user_id: String,
        description: String,
        created_at: i64,
        expires_at: i64,
        last_visited_at: Option<i64>,
        visit_count: i64,
        role: String,
        kind: Option<crate::shares::ShareKind>,
        jam_id: Option<String>,
        passcode: Option<String>,
        missed_codes: i64,
    }
    /// Turn off Jam ?1's guest link; its guests go with it.
    pub(super) DELETE_GUEST_LINK = "DELETE FROM compat_shares WHERE jam_id = ?1";
    /// Make a guest link by ?1 to Jam ?5, described ?2, at ?3, until ?4,
    /// with code ?6.
    pub(super) PUT_GUEST_LINK = "INSERT INTO compat_shares \
        (user_id, description, created_at, expires_at, jam_id, passcode) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
    /// Count one more wrong code given to guest link ?1.
    pub(super) MISS_CODE = "UPDATE compat_shares SET missed_codes = missed_codes + 1 \
        WHERE id = ?1";
    /// Guest ?2 joins guest link ?1, known by token hash ?3, at ?4;
    /// answers their id.
    pub(super) PUT_GUEST = "INSERT INTO compat_share_guests \
        (share_id, name, token_hash, created_at) VALUES (?1, ?2, ?3, ?4) RETURNING id";
    /// How many guests link ?1 has.
    pub(super) GUEST_COUNT = "SELECT COUNT(*) FROM compat_share_guests WHERE share_id = ?1";
    /// The guest of link ?1 known by token hash ?2.
    pub(super) GUEST = "SELECT id, name FROM compat_share_guests \
        WHERE share_id = ?1 AND token_hash = ?2";
    /// Guest link ?1's guests, first joined first.
    pub(super) GUESTS = "SELECT id, name FROM compat_share_guests WHERE share_id = ?1 ORDER BY id";
    pub(super) row GuestColumns for [GUEST, GUESTS] {
        id: i64,
        name: String,
    }
    /// Take guest ?2 off guest link ?1.
    pub(super) DELETE_GUEST = "DELETE FROM compat_share_guests WHERE share_id = ?1 AND id = ?2";
    /// The songs of all of a user's shares, by share and in order.
    pub(super) SHARE_TRACKS_OF = "SELECT track.share_id, track.file_id \
        FROM compat_share_tracks track JOIN compat_shares share ON share.id = track.share_id \
        WHERE share.user_id = ?1 ORDER BY track.share_id, track.position";
    pub(super) row ShareTrackColumns for [SHARE_TRACKS_OF] {
        share_id: i64,
        file_id: String,
    }
    /// A share's songs in order.
    pub(super) SHARE_TRACKS = "SELECT file_id FROM compat_share_tracks WHERE share_id = ?1 \
        ORDER BY position";
    /// One song of a share, by its position.
    pub(super) SHARE_TRACK_AT = "SELECT file_id FROM compat_share_tracks \
        WHERE share_id = ?1 AND position = ?2";
    /// Change a share's description and expiry, when ?4 may: its owner, or
    /// any share when ?5 is 1 (an admin). A guest link keeps its 24 hours.
    pub(super) UPDATE_SHARE = "UPDATE compat_shares SET description = ?2, expires_at = ?3 \
        WHERE id = ?1 AND (user_id = ?4 OR ?5 = 1) AND jam_id IS NULL";
    /// Delete a share, when ?2 may: its owner, or any share when ?3 is 1.
    pub(super) DELETE_SHARE = "DELETE FROM compat_shares WHERE id = ?1 AND (user_id = ?2 OR ?3 = 1)";
    /// Count a visit to a share's page at ?2, unless one was counted less
    /// than ?3 milliseconds before, so two opens at once count once.
    pub(super) VISIT_SHARE = "UPDATE compat_shares SET last_visited_at = ?2, \
        visit_count = visit_count + 1 WHERE id = ?1 \
        AND (last_visited_at IS NULL OR last_visited_at <= ?2 - ?3)";
    /// Which of some artists (?1, a JSON array) lead or are credited on a
    /// live album with its own art, folder or embedded in an indexed track.
    pub(super) ARTISTS_WITH_LOCAL_ART = "SELECT DISTINCT credit.artist_id FROM ( \
        SELECT album_artist_id AS artist_id, id AS album_id FROM local_albums \
        WHERE album_artist_id IN (SELECT value FROM json_each(?1)) \
        UNION SELECT local_artist_id, local_album_id FROM local_album_artists \
        WHERE local_artist_id IN (SELECT value FROM json_each(?1))) credit \
        JOIN local_albums a ON a.id = credit.album_id \
        AND a.retired_into_album_id IS NULL AND a.has_indexed_track = 1 \
        JOIN local_album_artwork w ON w.local_album_id = a.id \
        LEFT JOIN local_tracks t ON t.id = w.source_locator AND w.source = 'embedded' \
        AND t.availability = 'indexed' \
        WHERE (w.source = 'folder' AND w.source_locator IS NOT NULL) \
        OR (w.source = 'embedded' AND t.file_path IS NOT NULL)";
}
