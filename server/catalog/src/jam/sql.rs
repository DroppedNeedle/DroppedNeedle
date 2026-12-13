//! The Jam's statements. A Jam is live while its `expires_at` is ahead.

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_auth::{listed_user, shown_name};
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::events::{JamPersonState, JamPlaying};
use droppedneedle_library::current_track;

use crate::local::sql::LIVE_TRACK;

droppedneedle_kernel::sql! {
    /// Columns shared by [`MINE`] and [`MINE_GUEST`]. Never carries `guest_door`.
    fragment JAM_COLS = "SELECT j.id AS id, j.name AS name, j.songs_wait AS songs_wait, \
         j.members_steer AS members_steer, j.playing_json AS playing, j.revision AS revision, \
         j.expires_at AS expires_at, p.id AS me, h.id AS host, p.user_id IS NULL AS guest, \
         p.guest_name AS guest_name \
         FROM catalog_jam_people p \
         JOIN catalog_jams j ON j.id = p.jam_id AND j.expires_at > ?2 \
         JOIN catalog_jam_people h ON h.jam_id = j.id AND h.user_id = j.host_user_id ";
    /// The live Jam user `?1` is in at `?2`, with their number in it and the
    /// host's. A person is in one at most.
    pub(super) MINE = JAM_COLS + "WHERE p.user_id = ?1 AND p.state = 'joined'";
    /// The live Jam joined guest `?1` is in at `?2`.
    pub(super) MINE_GUEST = JAM_COLS + "WHERE p.id = ?1 AND p.user_id IS NULL AND p.state = 'joined'";
    /// A live Jam as one of its people finds it.
    pub(super) row JamRow for [MINE, MINE_GUEST] {
        id: String,
        name: String,
        songs_wait: bool,
        members_steer: bool,
        playing: JamPlaying,
        revision: i64,
        expires_at: Millis,
        me: i64,
        host: i64,
        guest: bool,
        guest_name: Option<String>,
    }
    /// Everyone in Jam `?1`, asked to it, or waiting at its door, in the
    /// order they came.
    pub(super) PEOPLE = "SELECT p.id AS id, p.user_id AS user_id, \
         COALESCE(p.guest_name, " + (shown_name!("u"))
        + ") AS name, p.state AS state FROM catalog_jam_people p \
         LEFT JOIN auth_users u ON u.id = p.user_id WHERE p.jam_id = ?1 ORDER BY p.id";
    /// One person of a Jam.
    pub(super) row PersonRow for [PEOPLE] {
        id: i64,
        user_id: Option<String>,
        name: String,
        state: JamPersonState,
    }
    /// The live Jams at `?2` that invite user `?1`, newest invite first.
    pub(super) INVITES = "SELECT j.id AS jam_id, j.name AS name, " + (shown_name!("u"))
        + " AS host_name FROM catalog_jam_people p \
         JOIN catalog_jams j ON j.id = p.jam_id AND j.expires_at > ?2 \
         JOIN auth_users u ON u.id = j.host_user_id \
         WHERE p.user_id = ?1 AND p.state = 'invited' ORDER BY p.id DESC";
    /// One invite.
    pub(super) row InviteRow for [INVITES] {
        jam_id: String,
        name: String,
        host_name: String,
    }
    /// User `?2`'s number in live Jam `?1` at `?3`, which invites them, and
    /// whose Jam it is.
    pub(super) INVITED = "SELECT p.id AS person, j.host_user_id AS host_user_id \
         FROM catalog_jams j JOIN catalog_jam_people p ON p.jam_id = j.id AND p.user_id = ?2 \
         WHERE j.id = ?1 AND j.expires_at > ?3 AND p.state = 'invited'";
    /// An invite, to answer.
    pub(super) row InvitedRow for [INVITED] {
        person: i64,
        host_user_id: String,
    }
    /// How many accounts of the JSON array `?1` the user directory lists.
    pub(super) LISTED = "SELECT COUNT(*) FROM auth_users u \
         WHERE u.id IN (SELECT value FROM json_each(?1)) AND " + (listed_user!("u"));
    /// Jam `?1`'s songs: those waiting, oldest first, then those with a
    /// place in play order.
    pub(super) SONGS = "SELECT id, track_id, added_by, place IS NULL AS waits, played \
         FROM catalog_jam_songs WHERE jam_id = ?1 ORDER BY place, id";
    /// One song of a Jam.
    pub(super) row SongRow for [SONGS] {
        id: i64,
        track_id: String,
        added_by: Option<i64>,
        waits: bool,
        played: bool,
    }
    /// What is still to come in Jam `?1`, from the song that plays, `?2`, on:
    /// each with the track `t` it plays as now. A song that waits has no
    /// place, and one whose file has gone has no track, so neither is in it.
    fragment TO_COME = " FROM catalog_jam_songs s JOIN local_tracks t ON t.id = ("
        + (current_track!("s.track_id")) + ") AND " + LIVE_TRACK
        + " WHERE s.jam_id = ?1 AND s.place >= \
         (SELECT l.place FROM catalog_jam_songs l WHERE l.id = ?2)";
    /// Those songs' tracks, in play order.
    pub(super) TO_COME_TRACKS = "SELECT t.id" + TO_COME + " ORDER BY s.place";
    /// How many they are and how long they last, each rounded to whole
    /// seconds as an app is sent it, with when the Jam was made and whose it
    /// is.
    pub(super) AS_PLAYLIST = "SELECT j.created_at AS created_at, " + (shown_name!("u"))
        + " AS host_name, n.songs AS songs, n.seconds AS seconds FROM (SELECT COUNT(*) AS songs, \
         CAST(TOTAL(ROUND(t.duration_seconds)) AS INTEGER) AS seconds" + TO_COME
        + ") n JOIN catalog_jams j ON j.id = ?1 JOIN auth_users u ON u.id = j.host_user_id";
    /// A Jam as an app's list of playlists shows it.
    pub(super) row PlaylistRow for [AS_PLAYLIST] {
        created_at: Millis,
        host_name: String,
        songs: i64,
        seconds: i64,
    }
    /// Track `?2` in the Jam of the line's song `?1`, at or after one place
    /// before it: its song id and how many places from the line (`steps`).
    /// `?3` is 1 when the line's own place comes after songs ahead of it.
    /// Intentionally omits `LIVE_TRACK` so a cached copy of a missing track
    /// still matches its Jam row rather than pausing the Jam.
    pub(super) FIND = "SELECT s.id AS id, s.place - l.place AS steps \
         FROM catalog_jam_songs l \
         JOIN catalog_jam_songs s ON s.jam_id = l.jam_id AND s.place >= l.place - 1 \
         WHERE l.id = ?1 AND (" + (current_track!("s.track_id"))
        + ") = ?2 ORDER BY steps < ?3, abs(steps - ?3) LIMIT 1";
    /// A song matched to an app's playback report.
    pub(super) row FoundRow for [FIND] {
        id: i64,
        steps: i64,
    }
    /// Current duration in seconds of the line's song `?1`, when playable and known.
    pub(super) LINE_SECONDS = "SELECT t.duration_seconds FROM catalog_jam_songs l \
         JOIN local_tracks t ON t.id = (" + (current_track!("l.track_id")) + ") AND " + LIVE_TRACK
        + " WHERE l.id = ?1";

    /// The display name user `?1` chose, if they chose one.
    pub(super) CHOSEN_NAME = "SELECT u.display_name FROM auth_users u WHERE u.id = ?1 AND "
        + (listed_user!("u"));
    /// A Jam `?1` hosted by `?2` and named `?3`, which plays `?4`, made at
    /// `?5` and gone at `?6`. Its first [`SAVE`] makes it revision 1.
    pub(super) ADD_JAM = "INSERT INTO catalog_jams \
         (id, host_user_id, name, playing_json, revision, created_at, expires_at) \
         VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)";
    /// User `?2` is in Jam `?1`, or asked to it, as `?3` says.
    pub(super) ADD_PERSON = "INSERT INTO catalog_jam_people (jam_id, user_id, state) \
         VALUES (?1, ?2, ?3)";
    /// A song of Jam `?1`: track `?2`, added by person `?3`, with no place.
    pub(super) ADD_SONG = "INSERT INTO catalog_jam_songs (jam_id, track_id, added_by) \
         VALUES (?1, ?2, ?3)";
    /// Give the songs whose ids the JSON array `?1` holds places 1, 2, 3 in
    /// its order. Only the places that differ are written.
    pub(super) SET_ORDER = "UPDATE catalog_jam_songs SET place = o.key + 1 FROM json_each(?1) o \
         WHERE catalog_jam_songs.id = o.value AND catalog_jam_songs.place IS NOT o.key + 1";
    /// A word has named song `?1`.
    pub(super) MARK_PLAYED = "UPDATE catalog_jam_songs SET played = 1 WHERE id = ?1";
    /// The songs whose ids the JSON array `?1` holds go.
    pub(super) DROP_SONGS = "DELETE FROM catalog_jam_songs \
         WHERE id IN (SELECT value FROM json_each(?1))";
    /// Person `?1` joins the Jam that invited them.
    pub(super) JOIN = "UPDATE catalog_jam_people SET state = 'joined' WHERE id = ?1";
    /// Person `?1` is out. Their songs stay, with no name.
    pub(super) DROP_PERSON = "DELETE FROM catalog_jam_people WHERE id = ?1";
    /// Jam `?1` after a change: its name, whether songs wait, whether
    /// members may skip and move songs, what plays, when it goes, and the
    /// next revision, which this answers.
    pub(super) SAVE = "UPDATE catalog_jams SET name = ?2, songs_wait = ?3, \
         members_steer = ?4, playing_json = ?5, expires_at = ?6, \
         revision = revision + 1 WHERE id = ?1 RETURNING revision";
    /// Jam `?1` ends; its people and songs go with it.
    pub(super) END = "DELETE FROM catalog_jams WHERE id = ?1";
    /// Jams that were over at `?1` go. The one scan here, of a row per Jam.
    pub(super) DROP_EXPIRED = "DELETE FROM catalog_jams WHERE expires_at <= ?1";

    /// Guest door state for the live Jam user `?1` is in at `?2`, plus whether
    /// `?1` is the host.
    pub(super) HOST_DOOR = "SELECT j.id AS jam_id, j.guest_door AS door, \
         j.guest_misses AS misses, j.host_user_id = p.user_id AS is_host \
         FROM catalog_jam_people p \
         JOIN catalog_jams j ON j.id = p.jam_id AND j.expires_at > ?2 \
         WHERE p.user_id = ?1 AND p.state = 'joined'";
    /// A Jam's guest door number and wrong-code counter, for its host.
    pub(super) row HostDoorRow for [HOST_DOOR] {
        jam_id: String,
        door: Option<String>,
        misses: i64,
        is_host: bool,
    }
    /// Set or clear Jam `?1`'s guest door number (`?2`) and reset misses to 0.
    pub(super) SET_DOOR = "UPDATE catalog_jams SET guest_door = ?2, guest_misses = 0 \
         WHERE id = ?1";
    /// One-read guest gate for live Jam `?1` at `?2` with link on, plus the
    /// guest matching cookie hash `?3` if any. Three index look-ups.
    pub(super) DOOR = "SELECT j.guest_door AS door, j.guest_misses AS misses, \
         j.revision AS revision, u.role AS host_role, " + (shown_name!("u")) + " AS host_name, \
         g.id AS guest_id, g.state AS guest_state \
         FROM catalog_jams j \
         JOIN auth_users u ON u.id = j.host_user_id \
         LEFT JOIN catalog_jam_people g ON g.guest_token = ?3 AND g.jam_id = j.id \
         WHERE j.id = ?1 AND j.expires_at > ?2 AND j.guest_door IS NOT NULL";
    /// What [`DOOR`] reads for one guest request.
    pub(super) row DoorRow for [DOOR] {
        door: String,
        misses: i64,
        revision: i64,
        host_role: String,
        host_name: String,
        guest_id: Option<i64>,
        guest_state: Option<JamPersonState>,
    }
    /// Live Jam `?1` at `?2` with its guest link on, for one [`knock`] write.
    pub(super) KNOCK_JAM = "SELECT host_user_id, guest_door AS door, guest_misses AS misses \
         FROM catalog_jams \
         WHERE id = ?1 AND expires_at > ?2 AND guest_door IS NOT NULL";
    /// What [`knock`] reads of the Jam inside its write.
    pub(super) row KnockJamRow for [KNOCK_JAM] {
        host_user_id: String,
        door: String,
        misses: i64,
    }
    /// Record one wrong code on Jam `?1` while below `?2`.
    pub(super) MISS_GUEST = "UPDATE catalog_jams SET guest_misses = guest_misses + 1 \
         WHERE id = ?1 AND guest_misses < ?2";
    /// Add a guest (`user_id` NULL) to Jam `?1` in state `?2` with name `?3`
    /// and token hash `?4`.
    pub(super) ADD_GUEST = "INSERT INTO catalog_jam_people \
         (jam_id, state, guest_name, guest_token) VALUES (?1, ?2, ?3, ?4)";
}
