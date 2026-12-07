//! The Jam statements, over `media_jams`, `media_jam_members` and
//! `media_jam_items`.

use super::{JamApproval, JamMemberState, JamSongState};

droppedneedle_kernel::sql! {
    /// The live Jam `?1` (not past its expiry `?2`).
    pub(super) JAM = "SELECT id, host_user_id, name, approval, playing_item_id, revision, \
         created_at, expires_at, members_control FROM media_jams WHERE id = ?1 AND expires_at >= ?2";
    /// The live Jam person `?1` hosts or has joined, at `?2`.
    pub(super) JAM_OF = "SELECT j.id, j.host_user_id, j.name, j.approval, j.playing_item_id, \
         j.revision, j.created_at, j.expires_at, j.members_control FROM media_jams j \
         WHERE j.expires_at >= ?2 AND (j.host_user_id = ?1 OR EXISTS ( \
             SELECT 1 FROM media_jam_members m \
             WHERE m.jam_id = j.id AND m.user_id = ?1 AND m.state = 'joined'))";
    pub(super) row JamRow for [JAM, JAM_OF] {
        id: String,
        host_user_id: String,
        name: String,
        approval: JamApproval,
        playing_item_id: Option<i64>,
        revision: i64,
        created_at: i64,
        expires_at: i64,
        members_control: bool,
    }
    /// Person `?1`'s role in live Jam `?2` at `?3`: `host`, `joined` or
    /// `invited`; no row when they are not in it.
    pub(super) ROLE = "SELECT CASE WHEN j.host_user_id = ?1 THEN 'host' ELSE m.state END \
         FROM media_jams j LEFT JOIN media_jam_members m \
           ON m.jam_id = j.id AND m.user_id = ?1 \
         WHERE j.id = ?2 AND j.expires_at >= ?3 \
           AND (j.host_user_id = ?1 OR m.user_id IS NOT NULL)";
    /// A Jam's members and invitees with their names, invitees last.
    pub(super) MEMBERS = "SELECT m.user_id, \
         COALESCE(NULLIF(TRIM(u.display_name), ''), NULLIF(TRIM(u.username), ''), m.user_id) \
         AS display_name, m.state FROM media_jam_members m JOIN auth_users u ON u.id = m.user_id \
         WHERE m.jam_id = ?1 ORDER BY m.state = 'invited', m.updated_at, m.user_id";
    pub(super) row MemberRow for [MEMBERS] {
        user_id: String,
        display_name: String,
        state: JamMemberState,
    }
    /// A person's name, as a Jam shows it.
    pub(super) NAME = "SELECT COALESCE(NULLIF(TRIM(display_name), ''), NULLIF(TRIM(username), ''), id) \
         FROM auth_users WHERE id = ?1";
    /// A Jam's songs still in the library, in play order, with what a
    /// player shows and needs of each. The format is the codec, as the
    /// library's own track reads give it: an MP4 file with a bit depth is
    /// ALAC. A song's cover comes from its album's own art, else its
    /// release group.
    pub(super) ITEMS = "SELECT i.item_id, i.track_id, t.title, t.artist_name, t.album_title, \
         t.duration_seconds, i.added_by, i.state, i.position, t.local_album_id AS album_id, \
         t.disc_number, t.track_number, \
         CASE WHEN t.file_format = 'm4a' AND t.bit_depth IS NOT NULL THEN 'alac' \
         ELSE t.file_format END AS format, \
         ae.release_group_mbid, COALESCE(w.source IN ('folder', 'embedded'), 0) AS own_art, \
         (SELECT ta.local_artist_id FROM local_track_artists ta \
          WHERE ta.local_track_id = t.id ORDER BY ta.position LIMIT 1) AS artist_id, \
         i.guest_id, i.guest_name \
         FROM media_jam_items i JOIN local_tracks t ON t.id = i.track_id \
         LEFT JOIN local_album_external_identities ae \
         ON ae.local_album_id = t.local_album_id AND ae.provider = 'musicbrainz' \
         LEFT JOIN local_album_artwork w ON w.local_album_id = t.local_album_id \
         WHERE i.jam_id = ?1 ORDER BY i.position, i.item_id";
    pub(super) row ItemRow for [ITEMS] {
        item_id: i64,
        track_id: String,
        title: String,
        artist_name: Option<String>,
        album_title: String,
        duration_seconds: Option<f64>,
        added_by: Option<String>,
        state: JamSongState,
        position: f64,
        album_id: String,
        disc_number: i64,
        track_number: i64,
        format: String,
        release_group_mbid: Option<String>,
        own_art: bool,
        artist_id: Option<String>,
        guest_id: Option<i64>,
        guest_name: Option<String>,
    }
    /// The live Jams person `?1` is invited to at `?2`, with their hosts'
    /// names, newest first.
    pub(super) INVITES = "SELECT j.id, j.name, \
         COALESCE(NULLIF(TRIM(u.display_name), ''), NULLIF(TRIM(u.username), ''), u.id) \
         AS host_name FROM media_jam_members m JOIN media_jams j ON j.id = m.jam_id \
         JOIN auth_users u ON u.id = j.host_user_id \
         WHERE m.user_id = ?1 AND m.state = 'invited' AND j.expires_at >= ?2 \
         ORDER BY m.updated_at DESC, j.id";
    pub(super) row InviteRow for [INVITES] {
        id: String,
        name: String,
        host_name: String,
    }
    /// Whether library track `?1` exists.
    pub(super) TRACK_EXISTS = "SELECT EXISTS (SELECT 1 FROM local_tracks WHERE id = ?1)";
    /// Whether account `?1` exists.
    pub(super) USER_EXISTS = "SELECT EXISTS (SELECT 1 FROM auth_users WHERE id = ?1)";
    /// Every person (host, members, invitees) of Jam `?1`.
    pub(super) PEOPLE = "SELECT host_user_id FROM media_jams WHERE id = ?1 \
         UNION SELECT user_id FROM media_jam_members WHERE jam_id = ?1";
    /// Drop Jams past their expiry at `?1`; their rows go with them.
    pub(super) DROP_EXPIRED = "DELETE FROM media_jams WHERE expires_at < ?1";
    /// Start Jam `?1` hosted by `?2`, named `?3`, at `?4`, expiring at `?5`.
    pub(super) INSERT_JAM = "INSERT INTO media_jams \
         (id, host_user_id, name, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)";
    /// Add song `?2` to Jam `?1` at position `?3`, added by `?4` in state
    /// `?5` at `?6`; answers its item id.
    pub(super) INSERT_ITEM = "INSERT INTO media_jam_items \
         (jam_id, track_id, position, added_by, state, added_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING item_id";
    /// Add guest `?4`'s song `?2`, under the name `?5`, to Jam `?1` at
    /// position `?3` in state `?6` at `?7`.
    pub(super) INSERT_GUEST_ITEM = "INSERT INTO media_jam_items \
         (jam_id, track_id, position, state, added_at, guest_id, guest_name) \
         VALUES (?1, ?2, ?3, ?6, ?7, ?4, ?5)";
    /// How many of guest `?2`'s songs in Jam `?1` are still to play: waiting
    /// for the host's OK, or queued after the song playing (all of them
    /// while none plays).
    pub(super) GUEST_UNPLAYED = "SELECT COUNT(*) FROM media_jam_items i \
         WHERE i.jam_id = ?1 AND i.guest_id = ?2 AND (i.state = 'suggested' OR i.position > \
         COALESCE((SELECT p.position FROM media_jams j JOIN media_jam_items p \
         ON p.item_id = j.playing_item_id WHERE j.id = ?1), -1e308))";
    /// Take guest `?2`'s songs waiting for the host's OK out of Jam `?1`.
    pub(super) DELETE_GUEST_WAITING = "DELETE FROM media_jam_items \
         WHERE jam_id = ?1 AND guest_id = ?2 AND state = 'suggested'";
    /// Take guest `?3`'s song `?2` out of Jam `?1`.
    pub(super) DELETE_GUEST_ITEM = "DELETE FROM media_jam_items \
         WHERE jam_id = ?1 AND item_id = ?2 AND guest_id = ?3";
    /// How many songs Jam `?1` holds.
    pub(super) ITEM_COUNT = "SELECT COUNT(*) FROM media_jam_items WHERE jam_id = ?1";
    /// One song of Jam `?1`: `(added_by, state, position)`.
    pub(super) ITEM = "SELECT added_by, state, position FROM media_jam_items \
         WHERE jam_id = ?1 AND item_id = ?2";
    pub(super) row OneItemRow for [ITEM] {
        added_by: Option<String>,
        state: JamSongState,
        position: f64,
    }
    /// The position of the first song after position `?2` in Jam `?1`.
    pub(super) NEXT_POSITION = "SELECT MIN(position) FROM media_jam_items \
         WHERE jam_id = ?1 AND position > ?2";
    /// The last position in Jam `?1`.
    pub(super) LAST_POSITION = "SELECT MAX(position) FROM media_jam_items WHERE jam_id = ?1";
    /// Move song `?2` of Jam `?1` to position `?3`.
    pub(super) MOVE_ITEM = "UPDATE media_jam_items SET position = ?3 \
         WHERE jam_id = ?1 AND item_id = ?2";
    /// Approve suggested song `?2` of Jam `?1`.
    pub(super) APPROVE_ITEM = "UPDATE media_jam_items SET state = 'queued' \
         WHERE jam_id = ?1 AND item_id = ?2 AND state = 'suggested'";
    /// Take song `?2` out of Jam `?1`.
    pub(super) DELETE_ITEM = "DELETE FROM media_jam_items WHERE jam_id = ?1 AND item_id = ?2";
    /// Take every song after position `?2` out of Jam `?1`.
    pub(super) CLEAR_AFTER = "DELETE FROM media_jam_items WHERE jam_id = ?1 AND position > ?2";
    /// How many songs of Jam `?1` sit at or before position `?2`.
    pub(super) RANK = "SELECT COUNT(*) FROM media_jam_items WHERE jam_id = ?1 AND position <= ?2";
    /// Renumber Jam `?1`'s songs 1, 2, 3... in their order, when two
    /// neighbours are too close to fit another between them.
    pub(super) RENUMBER = "UPDATE media_jam_items SET position = ( \
         SELECT COUNT(*) FROM media_jam_items o WHERE o.jam_id = media_jam_items.jam_id \
         AND (o.position < media_jam_items.position OR (o.position = media_jam_items.position \
         AND o.item_id <= media_jam_items.item_id))) WHERE jam_id = ?1";
    /// Invite `?2` to Jam `?1` at `?3`, leaving a joined member as they are.
    pub(super) INVITE = "INSERT INTO media_jam_members (jam_id, user_id, state, updated_at) \
         VALUES (?1, ?2, 'invited', ?3) ON CONFLICT (jam_id, user_id) DO NOTHING";
    /// `?2` joins Jam `?1` at `?3`, when invited.
    pub(super) JOIN = "UPDATE media_jam_members SET state = 'joined', updated_at = ?3 \
         WHERE jam_id = ?1 AND user_id = ?2 AND state = 'invited'";
    /// `?2` leaves Jam `?1`, or is removed, or turns its invite down.
    pub(super) LEAVE = "DELETE FROM media_jam_members WHERE jam_id = ?1 AND user_id = ?2";
    /// The song now playing in Jam `?1` is `?2` (or none).
    pub(super) SET_PLAYING = "UPDATE media_jams SET playing_item_id = ?2 WHERE id = ?1";
    /// Jam `?1`'s name, approval, and whether members skip and move songs.
    pub(super) SET_SETTINGS = "UPDATE media_jams SET name = ?2, approval = ?3, \
         members_control = ?4 WHERE id = ?1";
    /// Bump Jam `?1`'s revision and push its expiry to `?2`; answers the
    /// new revision.
    pub(super) TOUCH = "UPDATE media_jams SET revision = revision + 1, expires_at = ?2 \
         WHERE id = ?1 RETURNING revision";
    /// End Jam `?1`; its members and songs go with it.
    pub(super) DELETE_JAM = "DELETE FROM media_jams WHERE id = ?1";
    /// The live Jam person `?1` hosts at `?2`, with the track of its song
    /// playing and its expiry.
    pub(super) HOSTED = "SELECT j.id, j.playing_item_id, i.track_id, j.expires_at \
         FROM media_jams j LEFT JOIN media_jam_items i ON i.item_id = j.playing_item_id \
         WHERE j.host_user_id = ?1 AND j.expires_at >= ?2";
    pub(super) row HostedRow for [HOSTED] {
        id: String,
        playing_item_id: Option<i64>,
        track_id: Option<String>,
        expires_at: i64,
    }
    /// Every song of Jam `?1` in play order, waiting ones too.
    pub(super) ORDER = "SELECT item_id, track_id, state FROM media_jam_items \
         WHERE jam_id = ?1 ORDER BY position, item_id";
    pub(super) row OrderRow for [ORDER] {
        item_id: i64,
        track_id: String,
        state: JamSongState,
    }
    /// In the live Jam person `?1` hosts at `?2`, the first queued song of
    /// track `?3` after the song playing (from the top when none plays),
    /// unless that track is the one playing: `(jam id, item id)`.
    pub(super) NEXT_OF_TRACK = "SELECT j.id, i.item_id FROM media_jams j \
         JOIN media_jam_items i ON i.jam_id = j.id AND i.track_id = ?3 AND i.state = 'queued' \
         LEFT JOIN media_jam_items p ON p.item_id = j.playing_item_id \
         WHERE j.host_user_id = ?1 AND j.expires_at >= ?2 \
           AND (p.item_id IS NULL OR (p.track_id <> ?3 AND i.position > p.position)) \
         ORDER BY i.position LIMIT 1";
    pub(super) row NextRow for [NEXT_OF_TRACK] {
        id: String,
        item_id: i64,
    }
}
