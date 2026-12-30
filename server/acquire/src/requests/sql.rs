//! The requests area's statements: the request ledger, its listeners and
//! hides, the wanted watches, the edition marks, the personal-mix
//! approvals, the discovery batches, and what requests read from the
//! library and the accounts.
//! The first group moves a request with its download: settling rows when
//! their task finishes or their album reaches the library, linking rows to
//! a new download, and the sweep that finds rows left behind.

use droppedneedle_kernel::db::statement::ListLen;

use super::sqlite::HistoryOrder;
use droppedneedle_library::identity::asked_groups;
use droppedneedle_library::{owned_album, owns_group, recording_mbid, restricted_account};

droppedneedle_kernel::sql_choice! {
    /// Keep owner-only history indexable without broadening member access.
    pub(crate) enum HistoryFilter {
        Member,
        Mine,
        Others,
    }
}

impl HistoryFilter {
    fn predicate(self) -> &'static str {
        match self {
            Self::Member => MEMBER_FILTER,
            Self::Mine => "rh.user_id = ?1",
            Self::Others => "rh.user_id IS NOT ?1",
        }
    }
}

droppedneedle_kernel::sql! {
    /// The albums of `?1` (a JSON list of album ids) the server holds music
    /// of.
    pub(crate) HELD_ALBUMS = "SELECT a.id FROM json_each(?1) j \
         JOIN local_albums a ON a.id = j.value WHERE " + (owned_album!("a"));
    /// The songs of a JSON list the server can play.
    pub(crate) HELD_SONGS = "SELECT t.id FROM json_each(?1) j \
         JOIN local_tracks t ON t.id = j.value WHERE +t.availability = 'indexed'";
    /// The live album each of album ids `?1` (a JSON list) names, itself
    /// or the album it was merged into, while the server holds music of
    /// it: the id asked, then the album's title, album artist and release
    /// group. An id the server holds nothing of has no row.
    pub(crate) ALBUMS_TO_ADD = "SELECT j.value AS asked, a.id AS album_id, a.title, \
         COALESCE(a.album_artist_name, '') AS artist_name, \
         (SELECT lower(e.release_group_mbid) FROM local_album_external_identities e \
          WHERE e.local_album_id = a.id AND e.provider = 'musicbrainz') AS release_group_mbid \
         FROM json_each(?1) j " + LIVE_ALBUM;
    pub(crate) row AlbumToAdd for [ALBUMS_TO_ADD] {
        asked: String,
        album_id: String,
        title: String,
        artist_name: String,
        release_group_mbid: Option<String>,
    }
    /// The live album each of album ids `?1` (a JSON list) names, as
    /// [`ALBUMS_TO_ADD`] finds it.
    pub(crate) LIVE_ALBUMS = "SELECT DISTINCT a.id FROM json_each(?1) j " + LIVE_ALBUM;
    fragment LIVE_ALBUM = "JOIN local_albums x ON x.id = j.value \
         JOIN local_albums a ON a.id = COALESCE(x.retired_into_album_id, x.id) \
         WHERE " + (owned_album!("a"));
    /// The files of `?2` (a JSON list of track ids) that are `added` in user
    /// `?1`'s library: their album, and none of them left out.
    pub(crate) FILES_ADDED_FOR = "SELECT t.id FROM json_each(?2) j \
         CROSS JOIN local_tracks t ON t.id = j.value \
         JOIN library_user_albums m ON m.user_id = ?1 AND m.local_album_id = t.local_album_id \
         WHERE m.state = 'added' AND NOT EXISTS (SELECT 1 FROM library_user_track_marks k \
           WHERE k.user_id = ?1 AND k.local_track_id = t.id)";
    /// User `?1` no longer waits for the recordings of songs `?2` (a JSON
    /// list).
    pub(crate) END_SONG_WAITS = "DELETE FROM acquire_album_waits WHERE user_id = ?1 \
         AND request_key IN (SELECT 'track:' || lower(" + (recording_mbid!("i", "t")) + ") \
         FROM json_each(?2) j JOIN local_tracks t ON t.id = j.value \
         LEFT JOIN local_track_external_identities i ON i.local_track_id = t.id \
           AND i.provider = 'musicbrainz')";
    /// User `?1` no longer waits for the release groups of albums `?2` (a
    /// JSON list).
    pub(crate) END_ALBUM_WAITS = "DELETE FROM acquire_album_waits WHERE user_id = ?1 \
         AND request_key IN (SELECT lower(e.release_group_mbid) \
         FROM json_each(?2) j JOIN local_album_external_identities e \
         ON e.local_album_id = j.value AND e.provider = 'musicbrainz' \
         WHERE e.release_group_mbid IS NOT NULL)";
    /// Album `?1`'s title.
    pub(crate) ALBUM_TITLE = "SELECT title FROM local_albums WHERE id = ?1";
    /// Every waiting ask to add an album the server holds, or songs of one, of
    /// the people whose adds wait now, by person and then oldest first: the
    /// "Add from the server" cards. An album they have none of reads the small
    /// partial asked index, one they have some of the asks beside it; `songs`
    /// counts the single songs asked for, NULL for the whole album.
    pub(crate) LIBRARY_ADDS = "SELECT m.user_id, u.display_name AS requester_name, \
         a.id AS album_id, a.title, COALESCE(a.album_artist_name, '') AS artist_name, \
         m.changed_at AS asked_at, \
         (SELECT (SELECT COUNT(*) FROM local_tracks t WHERE t.local_album_id = a.id \
            AND +t.availability = 'indexed' AND NOT EXISTS (SELECT 1 FROM \
            library_user_track_marks k WHERE k.user_id = u.id AND k.local_track_id = t.id)) \
          FROM library_user_partial_albums p WHERE p.user_id = u.id \
            AND p.local_album_id = a.id AND p.whole_asked = 0) AS songs \
         FROM library_user_albums m INDEXED BY idx_library_user_albums_asked \
         JOIN auth_users u ON u.id = m.user_id \
         JOIN local_albums a ON a.id = m.local_album_id \
         WHERE m.state = 'asked' AND " + (restricted_account!("u")) + " \
         AND " + (owned_album!("a")) + " \
         UNION ALL \
         SELECT u.id, u.display_name, a.id, a.title, COALESCE(a.album_artist_name, ''), \
         COALESCE(MIN(NULLIF(q.at, 0)), m.changed_at), \
         CASE WHEN MAX(q.whole) = 1 THEN NULL ELSE COUNT(*) END \
         FROM auth_users u CROSS JOIN (" + ASKED_BESIDE + ") q ON q.user_id = u.id \
         JOIN library_user_albums m ON m.user_id = u.id AND m.local_album_id = q.album \
           AND m.state = 'added' \
         JOIN local_albums a ON a.id = q.album \
         WHERE " + (restricted_account!("u")) + " AND " + (owned_album!("a")) + " \
         GROUP BY u.id, a.id ORDER BY 1, 6, 3";
    /// Every song asked for on its own, and every album asked for whole by
    /// someone who has a part of it.
    fragment ASKED_BESIDE = "SELECT k.user_id, t.local_album_id AS album, k.changed_at AS at, \
           0 AS whole \
         FROM library_user_track_marks k INDEXED BY idx_library_user_track_marks_asked \
         JOIN local_tracks t ON t.id = k.local_track_id \
         WHERE k.state = 'asked' AND k.by_album = 0 \
         UNION ALL SELECT p.user_id, p.local_album_id, 0, 1 \
         FROM library_user_partial_albums p INDEXED BY idx_library_user_partial_albums_whole_asked \
         WHERE p.whole_asked = 1";
    pub(crate) row LibraryAdd for [LIBRARY_ADDS] {
        user_id: String,
        requester_name: String,
        album_id: String,
        title: String,
        artist_name: String,
        asked_at: i64,
        songs: Option<i64>,
    }
    /// How many people have an "Add from the server" card, for the badge:
    /// each restricted account stops at its first ask for an album the
    /// server holds, or for songs of one.
    pub(crate) LIBRARY_ADDS_PEOPLE = "SELECT COUNT(*) FROM auth_users u WHERE "
        + (restricted_account!("u"))
        + " AND (EXISTS (SELECT 1 FROM library_user_albums m \
         INDEXED BY idx_library_user_albums_asked \
         JOIN local_albums a ON a.id = m.local_album_id \
         WHERE m.user_id = u.id AND m.state = 'asked' AND " + (owned_album!("a")) + ") \
         OR EXISTS (SELECT 1 FROM library_user_track_marks k \
         INDEXED BY idx_library_user_track_marks_asked \
         JOIN local_tracks t ON t.id = k.local_track_id \
         JOIN library_user_albums m ON m.user_id = u.id \
           AND m.local_album_id = t.local_album_id AND m.state = 'added' \
         JOIN local_albums a ON a.id = t.local_album_id \
         WHERE k.user_id = u.id AND k.state = 'asked' AND k.by_album = 0 \
           AND " + (owned_album!("a")) + ") \
         OR EXISTS (SELECT 1 FROM library_user_partial_albums p \
         INDEXED BY idx_library_user_partial_albums_whole_asked \
         JOIN library_user_albums m ON m.user_id = p.user_id \
           AND m.local_album_id = p.local_album_id AND m.state = 'added' \
         JOIN local_albums a ON a.id = p.local_album_id \
         WHERE p.user_id = u.id AND p.whole_asked = 1 AND " + (owned_album!("a")) + "))";
    /// Settle the rows linked to one task (`?1`) as `?2`, stamping
    /// `completed_at` with `?3` unless it is NULL. Live rows always match;
    /// with `?4` set, failed, incomplete and mid-cancel rows match too (a
    /// completed task imports them: a cancel that lost the race to the
    /// download reads as what happened).
    pub(crate) SETTLE_TASK_ROWS = "UPDATE request_history SET status = ?2, \
             completed_at = COALESCE(?3, completed_at), scheduled_for = NULL, \
             generation = generation + 1 \
         WHERE download_task_id = ?1 \
           AND (status IN ('pending', 'queued', 'downloading') \
                OR (?4 AND status IN ('failed', 'incomplete', 'cancelling'))) \
         RETURNING musicbrainz_id_lower, request_kind, user_id, track_release_group_mbid";
    /// An album row (`?1`, lowercased) whose album the library holds:
    /// imported at `?2` unless a person decided it or it is mid-cancel.
    pub(crate) SETTLE_ALBUM_ROW = "UPDATE request_history SET status = 'imported', \
             completed_at = ?2, scheduled_for = NULL, generation = generation + 1 \
         WHERE musicbrainz_id_lower = ?1 AND request_kind = 'album' \
           AND status IN ('pending', 'queued', 'downloading', 'awaiting_approval', \
                          'failed', 'incomplete') \
         RETURNING musicbrainz_id_lower, request_kind, user_id, track_release_group_mbid";
    /// The files of download task `?1`, each with the album it was placed on.
    pub(crate) TASK_PLACED = "SELECT local_album_id, id FROM local_tracks \
         WHERE download_task_id = ?1 ORDER BY local_album_id, id";
    /// User `?2` asks for `?1` at `?4` (ms), approved as `?3` says. Asking
    /// again keeps an approval, and the latest ask counts.
    pub(crate) ASK = ASK_VALUES + KEEP_ASK + ", asked_at = MAX(asked_at, excluded.asked_at)";
    /// Someone else acts for user `?2`, who waits for `?1` (`?3` as in
    /// [`ASK`]) as of their own ask: the wait they have, else their ask on
    /// the request for `?1`, else `?4` (ms). The owner of a cancelled
    /// request for `?1` comes back only by their own press.
    pub(crate) ASK_FOR = "INSERT INTO acquire_album_waits (request_key, user_id, approved, \
         asked_at) SELECT ?1, ?2, ?3, COALESCE((SELECT r.requested_at \
           FROM request_history_requesters r \
           WHERE r.user_id = ?2 AND r.musicbrainz_id_lower = ?1), ?4) \
         WHERE NOT EXISTS (SELECT 1 FROM request_history h \
           WHERE h.musicbrainz_id_lower = ?1 AND h.status = 'cancelled' AND h.user_id = ?2)"
        + KEEP_ASK;
    fragment ASK_VALUES = "INSERT INTO acquire_album_waits (request_key, user_id, approved, \
         asked_at) VALUES (?1, ?2, ?3, ?4)";
    /// A wait for people on request `?1`, each as of their own ask, the
    /// request's owner approved when `?2`.
    fragment LISTENERS_ASK = "INSERT INTO acquire_album_waits (request_key, user_id, approved, \
         asked_at) SELECT h.musicbrainz_id_lower, r.user_id, ?2 AND r.user_id IS h.user_id, \
         r.requested_at FROM request_history h JOIN request_history_requesters r \
           ON r.musicbrainz_id_lower = h.musicbrainz_id_lower \
         WHERE h.musicbrainz_id_lower = ?1";
    /// Someone who already waits keeps the time they asked at.
    fragment KEEP_ASK = " ON CONFLICT (request_key, user_id) DO UPDATE SET \
         approved = MAX(approved, excluded.approved)";
    /// Everyone on request `?1`, while it follows download `?3` when one is
    /// given.
    pub(crate) ASK_FOR_LISTENERS = LISTENERS_ASK
        + " AND (?3 IS NULL OR h.download_task_id = ?3)" + KEEP_ASK;
    /// Everyone on request `?1` while it reads cancelled, but its owner,
    /// whose cancel it was (`?2` is 0).
    pub(crate) ASK_FOR_CANCELLED = LISTENERS_ASK
        + " AND h.status = 'cancelled' AND r.user_id IS NOT h.user_id" + KEEP_ASK;
    /// The owner of request `?1`.
    pub(crate) APPROVE_OWNER = LISTENERS_ASK + " AND r.user_id = h.user_id" + KEEP_ASK;
    /// Everyone whose own library held album `?2` waits for its
    /// replacement under `?1`, as of their own change: an `added` one
    /// without a pending whole-album ask is approved; an `asked` one or a
    /// partial holder with `whole_asked = 1` stays unapproved.
    pub(crate) CARRY_HOLDERS = "INSERT INTO acquire_album_waits (request_key, user_id, \
         approved, asked_at) SELECT ?1, m.user_id, \
         m.state = 'added' AND COALESCE(p.whole_asked, 0) = 0, m.changed_at \
         FROM library_user_albums m JOIN auth_users u ON u.id = m.user_id \
         LEFT JOIN library_user_partial_albums p \
           ON p.user_id = m.user_id AND p.local_album_id = m.local_album_id \
         WHERE m.local_album_id = ?2 AND m.state IN ('added', 'asked') \
           AND u.library_mode = 'own'" + KEEP_ASK;
    /// Who waits for `?1`.
    pub(crate) WAITS = "SELECT w.user_id, w.approved, w.asked_at, o.pressed_at, o.carried_from \
         FROM acquire_album_waits w LEFT JOIN acquire_wait_origins o \
           ON o.request_key = w.request_key AND o.user_id = w.user_id \
         WHERE w.request_key = ?1";
    pub(crate) row WaitRow for [WAITS] {
        user_id: String,
        approved: bool,
        asked_at: i64,
        pressed_at: Option<i64>,
        carried_from: Option<String>,
    }
    /// User `?2` pressed Request for `?1` at `?3` (ms): their own ask for all
    /// of it, whatever they waited for before.
    pub(crate) PRESSED = "INSERT INTO acquire_wait_origins (request_key, user_id, pressed_at) \
         VALUES (?1, ?2, ?3) ON CONFLICT (request_key, user_id) DO UPDATE \
         SET pressed_at = excluded.pressed_at, carried_from = NULL";
    /// Who holds only a part of album `?2`, which is being replaced under
    /// `?1`, and has no ask of their own there.
    pub(crate) PART_HOLDERS = "SELECT p.user_id FROM library_user_partial_albums p \
         JOIN auth_users u ON u.id = p.user_id AND u.library_mode = 'own' \
         WHERE p.local_album_id = ?2 AND p.whole_asked = 0 \
           AND NOT EXISTS (SELECT 1 FROM acquire_album_waits w \
             WHERE w.request_key = ?1 AND w.user_id = p.user_id)";
    /// User `?2` waits for `?1` only to have their part of album `?3` back.
    pub(crate) CARRIED = "INSERT INTO acquire_wait_origins (request_key, user_id, carried_from) \
         SELECT w.request_key, w.user_id, ?3 FROM acquire_album_waits w \
         WHERE w.request_key = ?1 AND w.user_id = ?2 ON CONFLICT DO NOTHING";
    /// Nobody waits for `?1` any more.
    pub(crate) END_WAITS = "DELETE FROM acquire_album_waits WHERE request_key = ?1";
    /// User `?2` no longer waits for `?1`.
    pub(crate) END_WAIT = (ONE_WAIT);
    fragment ONE_WAIT = "DELETE FROM acquire_album_waits \
         WHERE request_key = ?1 AND user_id = ?2";
    /// The person waiting is on a request for the key that is under way or
    /// waits for an admin.
    fragment WAITER_HAS_REQUEST = "EXISTS (SELECT 1 FROM request_history h \
         JOIN request_history_requesters r ON r.musicbrainz_id_lower = h.musicbrainz_id_lower \
         WHERE h.musicbrainz_id_lower = acquire_album_waits.request_key \
           AND r.user_id = acquire_album_waits.user_id \
           AND h.status IN ('pending', 'queued', 'downloading', 'awaiting_approval'))";
    /// As [`END_WAIT`], unless a request of theirs is still under way.
    pub(crate) END_UNREQUESTED_WAIT = ONE_WAIT + " AND NOT " + WAITER_HAS_REQUEST;
    /// The same for the owners of the stopped watches of user `?2`, or of
    /// everyone's when `?1`.
    pub(crate) END_STOPPED_WATCH_WAITS = "DELETE FROM acquire_album_waits \
         WHERE request_key IN (SELECT release_group_mbid_lower \
           FROM wanted_watches WHERE state = 'stopped' AND (?1 OR user_id = ?2)) \
         AND EXISTS (SELECT 1 FROM wanted_watches w \
           WHERE w.release_group_mbid_lower = acquire_album_waits.request_key \
             AND w.user_id = acquire_album_waits.user_id \
             AND w.state = 'stopped' AND (?1 OR w.user_id = ?2)) \
         AND NOT " + WAITER_HAS_REQUEST;
    /// Nobody on request `?1` waits for it any more.
    pub(crate) END_ROW_WAITS = "DELETE FROM acquire_album_waits \
         WHERE request_key = ?1 AND EXISTS (SELECT 1 FROM request_history_requesters r \
           WHERE r.user_id = acquire_album_waits.user_id AND r.musicbrainz_id_lower = ?1)";
    /// Retry `?2` of a pick that names no album takes over the wait kept
    /// under download `?1`.
    pub(crate) WAIT_FOLLOWS_RETRY = "UPDATE acquire_album_waits \
         SET request_key = 'task:' || ?2 WHERE request_key = 'task:' || ?1";
    /// The release date the stopped wanted watch of album `?1` holds; no
    /// row when the album has no stopped watch.
    pub(crate) STOPPED_WATCH_DATE = "SELECT first_release_date FROM wanted_watches \
         WHERE release_group_mbid_lower = ?1 AND state = 'stopped'";
    /// Arm the stopped wanted watch of album `?1` (lowercased) again for
    /// owner `?4` (the old one when NULL), armed at `?2`, due at `?3`, with
    /// fresh counters.
    pub(crate) REARM_STOPPED_WATCH = "UPDATE wanted_watches SET state = 'watching', \
         user_id = COALESCE(?4, user_id), created_at = ?2, check_count = 0, quiet_streak = 0, \
         last_checked_at = NULL, next_check_at = ?3, last_outcome = NULL, \
         new_candidate_count = 0 \
         WHERE release_group_mbid_lower = ?1 AND state = 'stopped'";
    /// Make album row `?1` user `?2`'s own ask when it is their followed
    /// artist's release: they asked for it by hand.
    pub(crate) OWN_FOLLOW_ROW = "UPDATE request_history SET origin = 'user' \
         WHERE musicbrainz_id_lower = ?1 AND user_id = ?2 AND origin = 'follow'";
    /// Stop the wanted watch of album `?1` (lowercased).
    pub(crate) STOP_ROW_WATCH = "UPDATE wanted_watches SET state = 'stopped' \
         WHERE release_group_mbid_lower = ?1 AND state = 'watching'";
    /// The album's watch (`?1`) is fulfilled, with outcome `?2` at `?3`.
    pub(crate) FULFIL_WATCH = "UPDATE wanted_watches SET state = 'fulfilled', \
             last_outcome = ?2, last_checked_at = ?3, new_candidate_count = 0 \
         WHERE release_group_mbid_lower = lower(?1) AND state = 'watching' \
         RETURNING user_id, artist_name, album_title, release_group_mbid_lower";
    pub(crate) row FulfilledWatch for [FULFIL_WATCH] {
        user_id: String,
        artist_name: String,
        album_title: String,
        release_group_mbid_lower: String,
    }
    /// Prior link state of request `?1` before linking a download task.
    pub(crate) PRIOR_LINK_INFO = "SELECT origin, download_task_id, user_id, artist_name, album_title \
         FROM request_history WHERE musicbrainz_id_lower = ?1";
    pub(crate) row PriorLinkInfo for [PRIOR_LINK_INFO] {
        origin: String,
        download_task_id: Option<String>,
        user_id: Option<String>,
        artist_name: String,
        album_title: String,
    }
    /// Metadata for building a notification from request `?1`.
    pub(crate) REQUEST_NOTIFY_INFO = "SELECT request_kind, origin, artist_name, album_title, \
         track_title, track_release_group_mbid, user_id, requested_by_name \
         FROM request_history WHERE musicbrainz_id_lower = ?1";
    pub(crate) row RequestNotifyInfo for [REQUEST_NOTIFY_INFO] {
        request_kind: String,
        origin: String,
        artist_name: String,
        album_title: String,
        track_title: Option<String>,
        track_release_group_mbid: Option<String>,
        user_id: Option<String>,
        requested_by_name: Option<String>,
    }
    /// Non-dismissed requesters (primary owner and co-requesters) of request `?1`.
    pub(crate) ACTIVE_REQUESTERS = "SELECT uid FROM ( \
             SELECT user_id AS uid FROM request_history \
             WHERE musicbrainz_id_lower = ?1 AND user_id IS NOT NULL \
             UNION \
             SELECT user_id AS uid FROM request_history_requesters \
             WHERE musicbrainz_id_lower = ?1 \
         ) WHERE NOT EXISTS ( \
             SELECT 1 FROM request_history_dismissals d \
             WHERE d.musicbrainz_id_lower = ?1 AND d.user_id = uid \
         )";
    /// Link one row (`?1`) to a new download (`?2`) behind the optional
    /// generation guard `?3`. Only a row a download may serve moves; it
    /// then reads downloading.
    pub(crate) LINK_ROW = "UPDATE request_history SET download_task_id = ?2, \
             status = 'downloading', completed_at = NULL, scheduled_for = NULL, \
             generation = generation + 1 \
         WHERE musicbrainz_id_lower = ?1 AND (?3 IS NULL OR generation = ?3) \
           AND status IN ('pending', 'queued', 'downloading', 'failed', 'incomplete', \
                          'cancelled') RETURNING direct_at IS NOT NULL";
    /// Move the rows that followed task `?1` onto its retry `?2`. A
    /// cancelled row moves only with a retry of a stopped download, which
    /// only a person starts: the automatic retry takes failed and partial
    /// tasks, and never undoes a cancel.
    pub(crate) RELINK_ROWS = "UPDATE request_history SET download_task_id = ?2, \
             status = 'downloading', completed_at = NULL, generation = generation + 1 \
         WHERE download_task_id = ?1 \
           AND (status IN ('pending', 'queued', 'downloading', 'failed', 'incomplete') \
                OR (status = 'cancelled' AND EXISTS (SELECT 1 FROM download_tasks s \
                    WHERE s.id = ?1 AND s.status = 'cancelled'))) \
         RETURNING musicbrainz_id_lower";
    /// The newest retry of task `?1` when `?1` already failed or fell short:
    /// a row linked after its task was retried follows the retry.
    pub(crate) RETRY_HEAD = "SELECT n.id FROM download_tasks t JOIN download_tasks n \
           ON n.user_id = t.user_id AND n.download_type = t.download_type \
          AND (t.download_type = 'track' OR n.release_group_mbid = t.release_group_mbid) \
          AND COALESCE(n.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
          AND n.origin IN ('retry', 'wanted') AND n.retry_count > t.retry_count \
          AND (n.created_at > t.created_at \
               OR (n.created_at = t.created_at AND n.rowid > t.rowid)) \
         WHERE t.id = ?1 AND t.status IN ('failed', 'partial') \
         ORDER BY n.retry_count DESC, n.created_at DESC, n.rowid DESC LIMIT 1";
    /// Clear the pinned release on every request row now linked to retry task `?1`
    /// when retrying with `drop_edition_pin=true`.
    pub(crate) CLEAR_REQUEST_RELEASE_FOR_TASK = "UPDATE request_history SET release_mbid = NULL \
         WHERE download_task_id = ?1";
    /// The request a task (`?1`) serves (`?2`), the link's other end.
    pub(crate) MARK_TASK_REQUEST = "UPDATE download_tasks SET request_history_mbid = ?2 \
         WHERE id = ?1";
    /// Finished tasks whose linked rows did not follow them:
    /// `(task id, task status)`.
    pub(crate) UNSETTLED_TASKS = "SELECT DISTINCT dt.id, dt.status FROM request_history rh \
         JOIN download_tasks dt ON dt.id = rh.download_task_id \
         WHERE dt.status IN ('completed', 'partial', 'failed', 'cancelled') \
           AND (rh.status IN ('pending', 'queued', 'downloading') \
                OR (dt.status = 'completed' AND rh.status IN ('failed', 'incomplete')))";
    /// Album rows only the library can settle: open rows with no task left
    /// to follow, and failed rows whose task is gone.
    pub(crate) ALBUMS_WITHOUT_TASK = "SELECT rh.musicbrainz_id_lower FROM request_history rh \
         WHERE rh.request_kind = 'album' \
           AND NOT EXISTS (SELECT 1 FROM download_tasks dt WHERE dt.id = rh.download_task_id) \
           AND (rh.status IN ('pending', 'queued', 'downloading', 'awaiting_approval') \
                OR (rh.status = 'failed' AND rh.download_task_id IS NOT NULL))";

    // The request ledger.

    /// Columns every record read selects, in decode order.
    fragment RECORD_SELECT = "SELECT rh.musicbrainz_id_lower, rh.request_kind, \
         rh.status, rh.artist_name, rh.album_title, rh.artist_mbid, rh.year, rh.release_mbid, \
         rh.track_title, rh.duration_seconds, rh.track_release_group_mbid, rh.user_id, \
         rh.requested_by_name, rh.requested_at, rh.completed_at, rh.download_task_id, \
         rh.generation, rh.dispatch_authorized, rh.monitor_artist, rh.auto_download_artist, \
         rh.reviewed_by_name, rh.reviewed_at, rh.origin, rh.direct_at, rh.scheduled_for \
         FROM request_history rh";
    /// Per-user filter: with `?1` NULL every row passes; otherwise the
    /// row's owner or a listener is `?1` and that user has not hidden it.
    fragment MEMBER_FILTER = "(?1 IS NULL OR ((rh.user_id = ?1 OR EXISTS (SELECT 1 FROM \
         request_history_requesters rr WHERE rr.musicbrainz_id_lower = rh.musicbrainz_id_lower \
         AND rr.user_id = ?1)) AND NOT EXISTS (SELECT 1 FROM request_history_dismissals d \
         WHERE d.musicbrainz_id_lower = rh.musicbrainz_id_lower AND d.user_id = ?1)))";
    /// History filter: kind `?2` and status `?3`, followed by the caller's scope (`?1`).
    /// Status `reimportable` keeps the failed rows whose task passes the
    /// downloads reimport guard (`REIMPORTABLE` in the downloads SQL).
    fragment HISTORY_FILTER = " WHERE (?2 IS NULL OR rh.request_kind = ?2) \
         AND (?3 IS NULL OR rh.status = ?3 OR (?3 = 'reimportable' \
           AND rh.status = 'failed' AND EXISTS (SELECT 1 FROM download_tasks t \
             WHERE t.id = rh.download_task_id AND t.status IN ('failed', 'partial') \
             AND EXISTS (SELECT 1 FROM download_attempts a WHERE a.task_id = t.id \
               AND a.handle_json != '' \
               AND a.state IN ('preserved', 'cleanup_pending'))))) \
         AND ";
    /// One row by its key (`?1`).
    pub(crate) RECORD_BY_KEY = RECORD_SELECT + " WHERE rh.musicbrainz_id_lower = ?1";
    /// One row's listeners, the owner included.
    pub(crate) ROW_LISTENERS = "SELECT user_id, requested_by_name \
         FROM request_history_requesters \
         WHERE musicbrainz_id_lower = ?1 ORDER BY requested_at, user_id";
    /// The listeners of several rows: `(key, user id, name)`.
    family LISTENERS_IN = listeners_in;
    /// The status and download of the rows a list of keys names.
    family REQUEST_STATES = request_states;
    /// One row's status and download.
    pub(crate) row RequestState for family [request_states] {
        stored_key: String,
        status: String,
        task_id: Option<String>,
    }
    /// Asks listener `?1` made since `?2` (ms). A row still waiting for
    /// quota room has used none yet.
    pub(crate) COUNT_ASKS = "SELECT COUNT(*) FROM request_history_requesters rr \
         JOIN request_history rh ON rh.musicbrainz_id_lower = rr.musicbrainz_id_lower \
         WHERE rr.user_id = ?1 AND rr.requested_at >= ?2 \
         AND NOT (rh.status = 'queued' AND rh.download_task_id IS NULL)";
    /// Whether user `?2` owns or listens to row `?1`.
    pub(crate) IS_MEMBER = "SELECT EXISTS (SELECT 1 FROM request_history \
         WHERE musicbrainz_id_lower = ?1 AND user_id = ?2) \
         OR EXISTS (SELECT 1 FROM request_history_requesters \
         WHERE musicbrainz_id_lower = ?1 AND user_id = ?2)";
    /// Whether anyone but user `?2` owns or listens to row `?1`.
    pub(crate) OTHERS_ASKED = "SELECT EXISTS (SELECT 1 FROM request_history \
         WHERE musicbrainz_id_lower = ?1 AND user_id IS NOT NULL AND user_id <> ?2) \
         OR EXISTS (SELECT 1 FROM request_history_requesters \
         WHERE musicbrainz_id_lower = ?1 AND user_id <> ?2)";
    /// One row's `(status, generation)`.
    pub(crate) ROW_STATE = "SELECT status, generation FROM request_history \
         WHERE musicbrainz_id_lower = ?1";
    /// One row's status.
    pub(crate) ROW_STATUS = "SELECT status FROM request_history WHERE musicbrainz_id_lower = ?1";
    /// Whether row `?1` exists.
    pub(crate) ROW_EXISTS = "SELECT EXISTS (SELECT 1 FROM request_history \
         WHERE musicbrainz_id_lower = ?1)";
    /// Drop one row; its listeners and hides go with it.
    pub(crate) DELETE_ROW = "DELETE FROM request_history WHERE musicbrainz_id_lower = ?1";
    /// Mark song row `?1` asked for by a person at `?2` (ms). A later ask
    /// keeps the first mark, and so its place in the download queue.
    pub(crate) MARK_DIRECT_TRACK = "UPDATE request_history SET direct_at = ?2 \
         WHERE musicbrainz_id_lower = ?1 AND request_kind = 'track' AND direct_at IS NULL";
    /// Store one new row.
    pub(crate) INSERT_ROW = "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, \
         artist_name, album_title, artist_mbid, year, cover_url, requested_at, completed_at, \
         status, monitor_artist, auto_download_artist, user_id, requested_by_name, \
         reviewed_by_id, reviewed_by_name, reviewed_at, download_task_id, release_mbid, \
         request_kind, track_title, duration_seconds, track_release_group_mbid, \
         dispatch_authorized, generation, origin, scheduled_for) VALUES (?1, ?2, ?3, ?4, ?5, ?6, \
         NULL, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, \
         ?23, ?24, ?25)";
    /// The owner as the new row's first listener, with where they asked
    /// (`?5`).
    pub(crate) INSERT_OWNER = "INSERT INTO request_history_requesters (user_id, \
         musicbrainz_id_lower, requested_at, requested_by_name, made_from) \
         VALUES (?1, ?2, ?3, ?4, ?5)";
    /// Attach listener `?1` to row `?2`, keeping a known name and the place
    /// of their first ask (`?5` fills one only where none is known).
    pub(crate) ATTACH_LISTENER = "INSERT INTO request_history_requesters (user_id, \
         musicbrainz_id_lower, requested_at, requested_by_name, made_from) \
         VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT (user_id, musicbrainz_id_lower) DO UPDATE SET \
         requested_by_name = COALESCE(excluded.requested_by_name, \
         request_history_requesters.requested_by_name), \
         made_from = COALESCE(request_history_requesters.made_from, excluded.made_from)";
    /// Detach listener `?2` from row `?1`.
    pub(crate) DETACH_LISTENER = "DELETE FROM request_history_requesters \
         WHERE musicbrainz_id_lower = ?1 AND user_id = ?2";
    /// Keys with a live row of kind `?1`.
    pub(crate) ACTIVE_KEYS = "SELECT musicbrainz_id_lower FROM request_history \
         WHERE request_kind = ?1 \
         AND status IN ('pending','downloading','queued','awaiting_approval')";
    /// Start row `?1` that waits for quota room.
    pub(crate) START_WAITING = "UPDATE request_history SET status = 'pending', \
         generation = generation + 1 WHERE musicbrainz_id_lower = ?1 \
         AND status = 'queued' AND download_task_id IS NULL AND scheduled_for IS NULL";
    /// The asks of `?2` and of row `?1`'s owner count from `?3`.
    pub(crate) RESTAMP_ASKS = "UPDATE request_history_requesters SET requested_at = ?3 \
         WHERE musicbrainz_id_lower = ?1 AND (user_id = ?2 OR user_id = \
         (SELECT user_id FROM request_history WHERE musicbrainz_id_lower = ?1))";
    /// Put row `?1` back to waiting behind generation `?2`.
    pub(crate) REQUEUE_WAITING = "UPDATE request_history SET status = 'queued', \
         generation = generation + 1 WHERE musicbrainz_id_lower = ?1 \
         AND status = 'pending' AND download_task_id IS NULL AND generation = ?2";
    /// Rows waiting to start, oldest first: waiting for quota room, or
    /// put back by a busy database. Excludes rows held for a future release.
    pub(crate) WAITING_FOR_QUOTA = RECORD_SELECT
        + " WHERE rh.status = 'queued' AND rh.download_task_id IS NULL \
         AND rh.scheduled_for IS NULL \
         ORDER BY rh.requested_at ASC, rh.musicbrainz_id_lower";
    /// Earliest UTC release date (`YYYY-MM-DD`) among active scheduled rows.
    pub(crate) NEXT_SCHEDULED_DATE = "SELECT MIN(scheduled_for) \
         FROM request_history INDEXED BY idx_request_history_scheduled \
         WHERE scheduled_for IS NOT NULL AND status = 'queued' AND download_task_id IS NULL";
    /// Due scheduled rows (`scheduled_for <= ?1`, UTC `YYYY-MM-DD`), oldest first, at most `?2`.
    pub(crate) DUE_SCHEDULED = RECORD_SELECT
        + " INDEXED BY idx_request_history_scheduled \
         WHERE rh.scheduled_for IS NOT NULL AND rh.scheduled_for <= ?1 \
           AND rh.status = 'queued' AND rh.download_task_id IS NULL \
         ORDER BY rh.scheduled_for, rh.requested_at, rh.musicbrainz_id_lower LIMIT ?2";
    /// Clear `scheduled_for` on queued row `?1` behind generation guard `?2` so
    /// it enters normal admission without hot-looping.
    pub(crate) CLEAR_SCHEDULED_FOR = "UPDATE request_history SET scheduled_for = NULL, \
         generation = generation + 1 \
         WHERE musicbrainz_id_lower = ?1 AND scheduled_for IS NOT NULL \
           AND status = 'queued' AND download_task_id IS NULL AND generation = ?2";
    /// Atomically claim queued scheduled row `?1` at generation `?2` into
    /// `pending` while clearing `scheduled_for`, used by foreground
    /// `dispatch-now`.
    pub(crate) CLAIM_SCHEDULED_DISPATCH = "UPDATE request_history SET status = 'pending', \
         scheduled_for = NULL, generation = generation + 1 \
         WHERE musicbrainz_id_lower = ?1 AND scheduled_for IS NOT NULL \
           AND status = 'queued' AND download_task_id IS NULL AND generation = ?2";
    /// Authorized pending rows with no task, asked or approved before `?1`,
    /// oldest first.
    pub(crate) STALLED_STARTS = RECORD_SELECT
        + " WHERE rh.status = 'pending' AND rh.download_task_id IS NULL \
           AND rh.dispatch_authorized = 1 \
           AND MAX(COALESCE(rh.reviewed_at, 0), rh.requested_at) < ?1 \
         ORDER BY rh.requested_at ASC, rh.musicbrainz_id_lower";
    /// Widen row `?1`'s monitoring flags, never narrowing them.
    pub(crate) WIDEN_MONITORING = "UPDATE request_history SET monitor_artist = 1, \
         auto_download_artist = ?2 WHERE musicbrainz_id_lower = ?1 AND monitor_artist = 0";
    /// Switch row `?1` to release `?2` at generation `?3` while no download
    /// serves it: it waits for approval or for quota room. A pending row
    /// with no task is being dispatched, so it keeps the release it has.
    pub(crate) SWITCH_RELEASE = "UPDATE request_history SET release_mbid = ?2 \
         WHERE musicbrainz_id_lower = ?1 AND generation = ?3 \
           AND download_task_id IS NULL AND status IN ('queued', 'awaiting_approval')";
    /// Move row `?1` to status `?2` behind the optional generation guard `?4`.
    pub(crate) UPDATE_STATUS = "UPDATE request_history SET status = ?2, completed_at = ?3, \
         scheduled_for = CASE WHEN ?2 IN ('cancelled', 'rejected', 'failed', 'imported', \
           'incomplete') THEN NULL ELSE scheduled_for END, \
         generation = generation + 1 WHERE musicbrainz_id_lower = ?1 \
         AND (?4 IS NULL OR generation = ?4)";
    /// Approve row `?1` from status `?5` at generation `?6`, clearing any
    /// expired `scheduled_for` so it dispatches immediately.
    pub(crate) CLAIM_APPROVAL = "UPDATE request_history SET status = ?2, \
         dispatch_authorized = 1, reviewed_by_name = ?3, reviewed_at = ?4, \
         download_task_id = NULL, scheduled_for = NULL, generation = generation + 1 \
         WHERE musicbrainz_id_lower = ?1 AND status = ?5 AND generation = ?6";
    /// Approve scheduled row `?1` from status `?5` at generation `?6` into
    /// `?2` (`queued`), keeping `scheduled_for` intact until release day.
    pub(crate) CLAIM_APPROVAL_SCHEDULED = "UPDATE request_history SET status = ?2, \
         dispatch_authorized = 1, reviewed_by_name = ?3, reviewed_at = ?4, \
         download_task_id = NULL, generation = generation + 1 \
         WHERE musicbrainz_id_lower = ?1 AND status = ?5 AND generation = ?6";
    /// Reject row `?1` from status `?5` at generation `?6`.
    pub(crate) CLAIM_REJECTION = "UPDATE request_history SET status = ?2, \
         dispatch_authorized = 0, reviewed_by_name = ?3, reviewed_at = ?4, completed_at = ?4, \
         scheduled_for = NULL, generation = generation + 1 WHERE musicbrainz_id_lower = ?1 \
         AND status = ?5 AND generation = ?6";
    /// Start row `?1` again as `?2`.
    pub(crate) CLAIM_RETRY = "UPDATE request_history SET status = ?2, dispatch_authorized = ?3, \
         requested_at = ?4, completed_at = NULL, download_task_id = NULL, scheduled_for = NULL, \
         generation = generation + 1 WHERE musicbrainz_id_lower = ?1";
    /// Cancel row `?1` outright as `?2` at `?3`.
    pub(crate) CANCEL_ROW = "UPDATE request_history SET status = ?2, completed_at = ?3, \
         dispatch_authorized = 0, scheduled_for = NULL, generation = generation + 1 \
         WHERE musicbrainz_id_lower = ?1";
    /// Move row `?1` to status `?2`, nothing else.
    pub(crate) SET_STATUS = "UPDATE request_history SET status = ?2, \
         generation = generation + 1 WHERE musicbrainz_id_lower = ?1";
    /// Restore row `?1` to `?2` while it sits in `?3` at generation `?4`.
    pub(crate) RESTORE_STATUS = "UPDATE request_history SET status = ?2, completed_at = NULL, \
         generation = generation + 1 WHERE musicbrainz_id_lower = ?1 \
         AND status = ?3 AND generation = ?4";
    /// Revoke or restore row `?1`'s dispatch capability.
    pub(crate) SET_DISPATCH_AUTHORIZED = "UPDATE request_history SET dispatch_authorized = ?2, \
         generation = generation + 1 WHERE musicbrainz_id_lower = ?1";
    /// Hide row `?2` from user `?1`.
    pub(crate) DISMISS_ROW = "INSERT OR IGNORE INTO request_history_dismissals \
         (user_id, musicbrainz_id_lower, dismissed_at) VALUES (?1, ?2, ?3)";
    /// Live rows, newest first, for member `?1` and kind `?2` when set.
    pub(crate) ACTIVE_ROWS = RECORD_SELECT
        + " WHERE rh.status IN ('pending','downloading','queued','awaiting_approval') \
         AND (?2 IS NULL OR rh.request_kind = ?2) AND "
        + MEMBER_FILTER
        + " ORDER BY rh.requested_at DESC, rh.musicbrainz_id_lower";
    /// How many history rows the filter passes.
    family HISTORY_COUNT = history_count;
    /// One history page, one statement per sort.
    family HISTORY_PAGE = history_page;
    /// Rows in status `?1`, oldest first.
    pub(crate) ROWS_IN_STATUS = RECORD_SELECT
        + " WHERE rh.status = ?1 ORDER BY rh.requested_at ASC, rh.musicbrainz_id_lower";
    /// Rows in status `?1` of kind `?2`, oldest first.
    pub(crate) ROWS_IN_STATUS_OF_KIND = RECORD_SELECT
        + " WHERE rh.status = ?1 AND rh.request_kind = ?2 \
         ORDER BY rh.requested_at ASC, rh.musicbrainz_id_lower";
    /// Album rows in status `?1` a person has not removed the watch of since
    /// their last write, oldest first.
    pub(crate) ROWS_TO_WATCH = RECORD_SELECT
        + " WHERE rh.status = ?1 AND rh.request_kind = 'album' \
           AND rh.watch_removed_generation IS NOT rh.generation \
         ORDER BY rh.requested_at ASC, rh.musicbrainz_id_lower";
    /// Terminal rows settled before `?1` that no live watch points at.
    pub(crate) PRUNE_TERMINAL = "DELETE FROM request_history WHERE " + PRUNED_ROWS;
    /// The waits of the people on the rows [`PRUNE_TERMINAL`] takes.
    pub(crate) END_PRUNED_WAITS = "DELETE FROM acquire_album_waits \
         WHERE request_key IN (SELECT musicbrainz_id_lower FROM request_history \
           WHERE " + PRUNED_ROWS + ") \
         AND EXISTS (SELECT 1 FROM request_history_requesters r \
           WHERE r.user_id = acquire_album_waits.user_id \
             AND r.musicbrainz_id_lower = acquire_album_waits.request_key)";
    fragment PRUNED_ROWS = "status IN ('imported', 'incomplete', 'failed', 'cancelled', \
           'rejected') \
         AND COALESCE(completed_at, requested_at) < ?1 \
         AND musicbrainz_id_lower NOT IN (SELECT release_group_mbid_lower \
           FROM wanted_watches WHERE state = 'watching')";

    // Wanted watches.

    /// Columns every watch read selects, in decode order.
    fragment WATCH_SELECT = "SELECT w.release_group_mbid_lower, w.user_id, u.display_name, \
         w.artist_name, w.album_title, w.artist_mbid, w.year, w.cover_url, w.kind, w.state, \
         w.created_at, w.first_release_date, w.check_count, w.quiet_streak, w.next_check_at, \
         w.new_candidate_count, w.last_outcome FROM wanted_watches w LEFT JOIN auth_users u ON u.id = w.user_id";
    /// One watch by its key.
    pub(crate) WATCH_BY_KEY = WATCH_SELECT + " WHERE w.release_group_mbid_lower = ?1";
    /// Watches whose keys are in JSON array `?1`.
    pub(crate) WATCHES_BY_KEYS = WATCH_SELECT
        + " WHERE w.release_group_mbid_lower IN (SELECT value FROM json_each(?1))";
    /// Watches of user `?2`, or every watch when `?1`, newest first.
    pub(crate) WATCHES_FOR = WATCH_SELECT
        + " WHERE ?1 OR w.user_id = ?2 ORDER BY w.created_at DESC, w.release_group_mbid_lower";
    /// Watches in state `?1` due at `?2`, oldest due first, at most `?3`.
    /// A watch whose request waits for approval or is being cancelled
    /// waits too: a person decides that album first.
    pub(crate) WATCHES_DUE = WATCH_SELECT
        + " WHERE w.state = ?1 AND w.next_check_at <= ?2 \
           AND NOT EXISTS (SELECT 1 FROM request_history rh \
             WHERE rh.musicbrainz_id_lower = w.release_group_mbid_lower \
               AND rh.request_kind = 'album' \
               AND rh.status IN ('awaiting_approval', 'cancelling')) \
         ORDER BY w.next_check_at, w.release_group_mbid_lower LIMIT ?3";
    /// Stopped and fulfilled watches last touched before `?1`.
    pub(crate) PRUNE_WATCHES = "DELETE FROM wanted_watches \
         WHERE state IN ('stopped', 'fulfilled') \
         AND COALESCE(last_checked_at, created_at) < ?1";
    /// Remember on album row `?1` that its watch was removed.
    pub(crate) NOTE_WATCH_REMOVED = "UPDATE request_history \
         SET watch_removed_generation = generation \
         WHERE musicbrainz_id_lower = ?1 AND request_kind = 'album'";
    /// Delete watch `?1`; its seen candidates cascade.
    pub(crate) DELETE_WATCH = "DELETE FROM wanted_watches WHERE release_group_mbid_lower = ?1";
    /// Remember the removal on the album rows of the stopped and fulfilled
    /// watches of user `?2`, or everyone's when `?1`.
    pub(crate) NOTE_FINISHED_WATCHES_REMOVED = "UPDATE request_history \
         SET watch_removed_generation = generation \
         WHERE request_kind = 'album' AND musicbrainz_id_lower IN ( \
           SELECT release_group_mbid_lower FROM wanted_watches \
           WHERE state IN ('stopped', 'fulfilled') AND (?1 OR user_id = ?2))";
    /// Delete the stopped and fulfilled watches of user `?2`, or everyone's
    /// when `?1`; their seen candidates cascade.
    pub(crate) DELETE_FINISHED_WATCHES = "DELETE FROM wanted_watches \
         WHERE state IN ('stopped', 'fulfilled') AND (?1 OR user_id = ?2)";
    /// Enrol a new watch; an existing one is left alone.
    pub(crate) ENROL_WATCH = "INSERT INTO wanted_watches (release_group_mbid_lower, \
         release_group_mbid, user_id, artist_name, album_title, artist_mbid, year, cover_url, \
         kind, state, created_at, first_release_date, next_check_at) \
         VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
         ON CONFLICT (release_group_mbid_lower) DO NOTHING";
    /// Re-arm a watch in state `?7` with fresh counters.
    pub(crate) REARM_WATCH = "UPDATE wanted_watches SET state = ?2, user_id = ?3, kind = ?4, \
         created_at = ?5, check_count = 0, quiet_streak = 0, last_checked_at = NULL, \
         next_check_at = ?6, last_outcome = NULL, new_candidate_count = 0, \
         first_release_date = COALESCE(?8, first_release_date) \
         WHERE release_group_mbid_lower = ?1 AND state = ?7";
    /// Record one check; a count of new candidates (`?7`) replaces the
    /// badge, none keeps it.
    pub(crate) RECORD_CHECK = "UPDATE wanted_watches SET check_count = check_count + 1, \
         quiet_streak = ?2, next_check_at = ?3, last_checked_at = ?4, \
         last_outcome = ?5, first_release_date = COALESCE(?6, first_release_date), \
         new_candidate_count = COALESCE(?7, new_candidate_count) \
         WHERE release_group_mbid_lower = ?1";
    /// The candidates watch `?1` has seen: `(source, identity)`.
    pub(crate) SEEN_CANDIDATES = "SELECT source, identity FROM wanted_seen_candidates \
         WHERE release_group_mbid_lower = ?1";
    /// Move watch `?1` from state `?3` to `?2`.
    pub(crate) MOVE_WATCH = "UPDATE wanted_watches SET state = ?2 \
         WHERE release_group_mbid_lower = ?1 AND state = ?3";
    /// Make watch `?1` due at `?2` without a check, keeping release date
    /// `?3` when one was found (a stored date is kept).
    pub(crate) POSTPONE_WATCH = "UPDATE wanted_watches SET next_check_at = ?2, \
         first_release_date = COALESCE(?3, first_release_date) \
         WHERE release_group_mbid_lower = ?1";
    /// Record an unread target lookup on watch `?1`: postpone until `?2`,
    /// stamp `last_checked_at` to `?3` and `last_outcome` to `?4`, without
    /// incrementing `check_count` or `quiet_streak`.
    pub(crate) POSTPONE_WATCH_ERROR = "UPDATE wanted_watches SET next_check_at = ?2, \
         last_checked_at = ?3, last_outcome = ?4 \
         WHERE release_group_mbid_lower = ?1";
    /// Make watch `?1` due at `?2`.
    pub(crate) WATCH_DUE_AT = "UPDATE wanted_watches SET next_check_at = ?2 \
         WHERE release_group_mbid_lower = ?1";
    /// Resume watch `?1` from state `?4` as `?2`, due and armed at `?3`.
    pub(crate) RESUME_WATCH = "UPDATE wanted_watches SET state = ?2, next_check_at = ?3, \
         created_at = ?3 WHERE release_group_mbid_lower = ?1 AND state = ?4";
    /// Remember one turned-down candidate.
    pub(crate) ADD_SEEN = "INSERT INTO wanted_seen_candidates (release_group_mbid_lower, \
         source, identity, first_seen_at) VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING";
    /// Clear watch `?1`'s unseen candidates.
    pub(crate) CLEAR_UNSEEN = "UPDATE wanted_watches SET new_candidate_count = 0 \
         WHERE release_group_mbid_lower = ?1";
    /// Stop watch `?1` in state `?3`, armed at or before `?4`, as `?2`.
    pub(crate) STOP_AFTER_REMOVAL = "UPDATE wanted_watches SET state = ?2 \
         WHERE release_group_mbid_lower = ?1 AND state = ?3 AND created_at <= ?4";
    /// Re-arm watch `?1` in state `?4`, armed at or before `?5`, due `?3`.
    pub(crate) REARM_AFTER_REMOVAL = "UPDATE wanted_watches SET state = ?2, created_at = ?3, \
         check_count = 0, quiet_streak = 0, last_checked_at = NULL, next_check_at = ?3, \
         last_outcome = NULL, new_candidate_count = 0 \
         WHERE release_group_mbid_lower = ?1 AND state = ?4 AND created_at <= ?5";

    // Edition marks.

    /// One in-flight edition acquire.
    pub(crate) EDITION_MARK = "SELECT release_group_mbid_lower, task_id, started_at \
         FROM acquire_edition_acquires WHERE release_group_mbid_lower = ?1";
    /// Set one mark.
    pub(crate) SET_EDITION_MARK = "INSERT OR REPLACE INTO acquire_edition_acquires \
         (release_group_mbid_lower, task_id, started_at) VALUES (?1, ?2, ?3)";

    // Personal-mix approvals.

    /// File (or refresh) one pending approval.
    pub(crate) FILE_MIX_APPROVAL = "INSERT INTO personal_mix_approvals \
         (user_id, state, requested_at) VALUES (?1, ?2, ?3) ON CONFLICT (user_id) DO UPDATE SET \
         state = excluded.state, requested_at = excluded.requested_at, \
         reviewed_by_id = NULL, reviewed_by_name = NULL, reviewed_at = NULL";
    /// One user's approval state.
    pub(crate) MIX_APPROVAL_STATE = "SELECT state FROM personal_mix_approvals \
         WHERE user_id = ?1";
    /// Pending approvals of plain users, oldest first: an admin's or a
    /// trusted user's grant never waits for review.
    pub(crate) PENDING_MIX_APPROVALS = "SELECT m.user_id, u.display_name, m.state, \
         m.requested_at FROM personal_mix_approvals m LEFT JOIN auth_users u ON u.id = m.user_id \
         WHERE m.state = 'pending' AND COALESCE(u.role, 'user') NOT IN ('admin', 'trusted') \
         ORDER BY m.requested_at ASC, m.user_id";
    /// Granted approvals of plain users, oldest first.
    pub(crate) APPROVED_MIX_APPROVALS = "SELECT m.user_id, u.display_name, m.state, \
         m.requested_at FROM personal_mix_approvals m LEFT JOIN auth_users u ON u.id = m.user_id \
         WHERE m.state = 'approved' AND COALESCE(u.role, 'user') NOT IN ('admin', 'trusted') \
         ORDER BY m.requested_at ASC, m.user_id";
    /// Move plain user `?1`'s approval from `?6` to `?2`.
    pub(crate) MIX_APPROVAL_TRANSITION = "UPDATE personal_mix_approvals SET state = ?2, \
         reviewed_by_id = ?3, reviewed_by_name = ?4, reviewed_at = ?5 \
         WHERE user_id = ?1 AND state = ?6 AND NOT EXISTS (SELECT 1 FROM auth_users u \
           WHERE u.id = ?1 AND u.role IN ('admin', 'trusted'))";
    /// Drop the pending approvals of admins and trusted users.
    pub(crate) CLEAR_CURATOR_MIX_PENDING = "DELETE FROM personal_mix_approvals \
         WHERE state = 'pending' AND user_id IN (SELECT id FROM auth_users \
           WHERE role IN ('admin', 'trusted'))";

    /// Every stored quota override.
    pub(crate) QUOTA_OVERRIDES = "SELECT user_id, request_quota_count, request_quota_days, \
         storage_quota_gb FROM user_quotas";
    /// One user's stored quota override.
    pub(crate) QUOTA_OVERRIDE = "SELECT user_id, request_quota_count, request_quota_days, \
         storage_quota_gb FROM user_quotas WHERE user_id = ?1";
    /// One stored quota override.
    pub(crate) row QuotaOverrideRow for [QUOTA_OVERRIDES, QUOTA_OVERRIDE] {
        user_id: String,
        request_quota_count: Option<i64>,
        request_quota_days: Option<i64>,
        storage_quota_gb: Option<i64>,
    }
    /// Drop one user's quota override.
    pub(crate) DELETE_QUOTA_OVERRIDE = "DELETE FROM user_quotas WHERE user_id = ?1";
    /// Store or replace one user's quota override.
    pub(crate) UPSERT_QUOTA_OVERRIDE = "INSERT INTO user_quotas \
         (user_id, request_quota_count, request_quota_days, storage_quota_gb) \
         VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (user_id) DO UPDATE SET \
         request_quota_count = excluded.request_quota_count, \
         request_quota_days = excluded.request_quota_days, \
         storage_quota_gb = excluded.storage_quota_gb";

    // What requests read from the library and the accounts.

    /// Indexed bytes in the whole library, summed from the trigger-kept format
    /// stats table instead of walking `local_tracks`.
    pub(crate) LIBRARY_BYTES = "SELECT COALESCE(SUM(indexed_bytes), 0) \
         FROM catalog_track_format_stats";
    /// Indexed bytes landed by user `?1`'s download tasks. CROSS JOIN keeps
    /// the user's tasks as the outer loop, so each task reaches its tracks
    /// through idx_local_tracks_download_task; a plain JOIN can start from
    /// every track instead.
    pub(crate) USER_BYTES = "SELECT COALESCE(SUM(t.file_size_bytes), 0) FROM download_tasks d \
         CROSS JOIN local_tracks t \
         WHERE t.download_task_id = d.id AND d.user_id = ?1 AND t.availability = 'indexed'";
    /// Owned tracks of several release groups, by recording.
    family MIX_LIBRARY_FILES = mix_library_files;
    /// User `?1`'s playlists imported from ListenBrainz, as
    /// `(source_ref, id)`. Range predicate uses `idx_catalog_playlists_user_source_ref`.
    pub(crate) LISTENBRAINZ_IMPORTS = "SELECT source_ref, id FROM catalog_playlists \
         WHERE user_id = ?1 AND source_ref >= 'listenbrainz:' AND source_ref < 'listenbrainz;'";
    /// Users with a live ListenBrainz link.
    pub(crate) LISTENBRAINZ_USERS = "SELECT user_id FROM user_connections \
         WHERE service = 'listenbrainz' AND enabled = 1 ORDER BY user_id";
    /// The copy of group `?1` a fetch for album `?2` is for: that album,
    /// followed to the album it was merged into, with the release it names.
    /// A copy with no indexed files is no copy.
    pub(crate) PLANNED_COPY = "SELECT e.local_album_id, e.release_mbid \
         FROM local_album_external_identities e \
         JOIN local_albums b ON b.id = e.local_album_id \
         WHERE " + (owned_album!("b")) + " AND e.provider = 'musicbrainz' \
           AND lower(e.release_group_mbid) = ?1 AND trim(e.release_mbid) <> '' \
           AND e.local_album_id = (SELECT COALESCE(retired_into_album_id, id) \
             FROM local_albums WHERE id = ?2)";
    /// Whether the app leaves album `?1`'s files as they are.
    pub(crate) COPY_IS_HELD = "SELECT EXISTS(SELECT 1 FROM library_management_exclusions \
         WHERE local_album_id = ?1) \
         OR EXISTS(SELECT 1 FROM library_album_takeovers WHERE local_album_id = ?1) \
         OR EXISTS(SELECT 1 FROM library_management_automatic_queue \
           WHERE local_album_id = ?1 AND retag_followed_at IS NOT NULL)";
    /// Who owns discovery batch `?1`.
    pub(crate) BATCH_OWNER = "SELECT user_id FROM acquire_discovery_batches WHERE id = ?1";
    /// One request batch (`?1`): `(id, user, name, section, created_at,
    /// source, request_kind)`.
    pub(crate) BATCH_HEAD = "SELECT id, user_id, name, source_section, created_at, source, \
         request_kind FROM acquire_discovery_batches WHERE id = ?1";
    /// User `?1`'s request batches from source `?2`, newest first.
    pub(crate) BATCHES_OF_USER = "SELECT id, user_id, name, source_section, created_at, \
         source, request_kind FROM acquire_discovery_batches WHERE user_id = ?1 AND source = ?2 \
         ORDER BY created_at DESC, id";
    /// Batch `?1`'s items with the live state of each item's request:
    /// `(item key, group, recording, artist id, album, artist, track title,
    /// outcome, request status, songs)`.
    pub(crate) BATCH_ITEMS = "SELECT i.item_key, i.release_group_mbid, i.recording_mbid, \
             i.artist_mbid, i.album_name, i.artist_name, i.track_title, i.outcome, h.status, \
             i.song_count \
         FROM acquire_discovery_batch_items i \
         LEFT JOIN request_history h ON h.musicbrainz_id_lower = i.item_key \
         WHERE i.batch_id = ?1 ORDER BY i.added_at, i.rowid";
    /// Items of all batches in JSON array `?1`, with the live state of each
    /// item's request.
    pub(crate) BATCH_ITEMS_FOR_BATCHES = "SELECT i.batch_id, i.item_key, i.release_group_mbid, \
             i.recording_mbid, i.artist_mbid, i.album_name, i.artist_name, i.track_title, \
             i.outcome, h.status, i.song_count \
         FROM acquire_discovery_batch_items i \
         LEFT JOIN request_history h ON h.musicbrainz_id_lower = i.item_key \
         WHERE i.batch_id IN (SELECT value FROM json_each(?1)) \
         ORDER BY i.batch_id, i.added_at, i.rowid";
    /// Record one request batch.
    pub(crate) INSERT_BATCH = "INSERT INTO acquire_discovery_batches (id, user_id, name, \
         source_section, created_at, made_from, source, request_kind) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";
    /// Record one item of a request batch.
    pub(crate) INSERT_BATCH_ITEM = "INSERT INTO acquire_discovery_batch_items (batch_id, \
         item_key, release_group_mbid, recording_mbid, artist_mbid, album_name, artist_name, \
         track_title, outcome, added_at, song_count, request_generation) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)";
    /// Batch item `i` of batch `b` and the request `h` its press made: the
    /// same key and kind, the generation the filing won and the presser's
    /// own, so a later request for the item is never the card's.
    fragment CARD_REQUEST = "h.musicbrainz_id_lower = i.item_key \
         AND h.request_kind = b.request_kind AND h.generation = i.request_generation \
         AND h.user_id = b.user_id";
    /// The playlist and import batches with an item whose request waits for
    /// approval, oldest first: the approval cards. Driven from
    /// `request_history` so SQLite seeks `status = 'awaiting_approval'` then
    /// `item_key` even without `sqlite_stat1`.
    pub(crate) WAITING_CARDS = "SELECT DISTINCT b.id AS batch_id, b.source, b.request_kind, \
         b.name, b.created_at, COALESCE(u.display_name, u.username, '') AS requester_name \
         FROM request_history h \
         CROSS JOIN acquire_discovery_batch_items i ON i.item_key = h.musicbrainz_id_lower \
         JOIN acquire_discovery_batches b ON b.id = i.batch_id \
         LEFT JOIN auth_users u ON u.id = b.user_id \
         WHERE h.status = 'awaiting_approval' AND b.source IN ('playlist', 'import') \
           AND i.outcome = 'requested' AND h.request_kind = b.request_kind \
           AND h.generation = i.request_generation AND h.user_id = b.user_id \
         ORDER BY b.created_at, b.id";
    /// One approval card.
    pub(crate) row WaitingCard for [WAITING_CARDS] {
        batch_id: String,
        source: String,
        request_kind: String,
        name: String,
        created_at: i64,
        requester_name: String,
    }
    /// Playlist or import batch `?1`'s items whose requests wait for approval,
    /// in the press's order, each with its request's generation.
    pub(crate) CARD_ITEMS = "SELECT CASE WHEN b.request_kind = 'track' \
             THEN lower(COALESCE(i.recording_mbid, '')) \
             ELSE lower(i.release_group_mbid) END AS musicbrainz_id, \
         lower(i.release_group_mbid) AS release_group_mbid, \
         i.album_name, i.artist_name, i.track_title, i.song_count, h.generation \
         FROM acquire_discovery_batch_items i JOIN acquire_discovery_batches b ON b.id = i.batch_id \
         JOIN request_history h ON " + CARD_REQUEST + " \
         WHERE i.batch_id = ?1 AND b.source IN ('playlist', 'import') AND i.outcome = 'requested' \
           AND h.status = 'awaiting_approval' \
         ORDER BY i.added_at, i.rowid";
    /// One item waiting on an approval card.
    pub(crate) row CardItem for [CARD_ITEMS] {
        musicbrainz_id: String,
        release_group_mbid: String,
        album_name: String,
        artist_name: String,
        track_title: Option<String>,
        song_count: Option<u32>,
        generation: i64,
    }
    /// The stored request keys waiting for approval on any approval card.
    /// Driven from `request_history` so SQLite seeks `status = 'awaiting_approval'`
    /// then `item_key`.
    pub(crate) CARD_KEYS = "SELECT DISTINCT i.item_key \
         FROM request_history h \
         CROSS JOIN acquire_discovery_batch_items i ON i.item_key = h.musicbrainz_id_lower \
         JOIN acquire_discovery_batches b ON b.id = i.batch_id \
         WHERE h.status = 'awaiting_approval' AND b.source IN ('playlist', 'import') \
           AND i.outcome = 'requested' AND h.request_kind = b.request_kind \
           AND h.generation = i.request_generation AND h.user_id = b.user_id";
    /// Drop item `?2` (`item_key`) from batch `?1`.
    pub(crate) DELETE_BATCH_ITEM = "DELETE FROM acquire_discovery_batch_items \
         WHERE batch_id = ?1 AND item_key = ?2";
    /// Drop batch `?1` once it holds no albums.
    pub(crate) DELETE_EMPTY_BATCH = "DELETE FROM acquire_discovery_batches WHERE id = ?1 \
         AND NOT EXISTS (SELECT 1 FROM acquire_discovery_batch_items WHERE batch_id = ?1)";
    /// Whether anyone but `?2` requested, favourited, rated, played,
    /// marked played or unplayed, or has in their own library album `?1`
    /// (lowercased).
    pub(crate) HELD_BY_OTHERS = "SELECT EXISTS (SELECT 1 FROM request_history \
             WHERE request_kind = 'album' AND musicbrainz_id_lower = ?1 \
             AND user_id IS NOT NULL AND user_id != ?2) \
         OR EXISTS (SELECT 1 FROM request_history_requesters \
             WHERE musicbrainz_id_lower = ?1 AND user_id != ?2) \
         OR EXISTS (SELECT 1 FROM catalog_user_favorites f WHERE f.user_id != ?2 AND ( \
             (f.item_kind = 'album' AND f.item_id IN (SELECT e.local_album_id \
                 FROM local_album_external_identities e \
                 WHERE lower(e.release_group_mbid) = ?1)) \
             OR (f.item_kind = 'track' AND f.item_id IN (SELECT t.id FROM local_tracks t \
                 JOIN local_album_external_identities e ON e.local_album_id = t.local_album_id \
                 WHERE lower(e.release_group_mbid) = ?1)))) \
         OR EXISTS (SELECT 1 FROM catalog_user_ratings r WHERE r.user_id != ?2 AND ( \
             (r.item_kind = 'album' AND r.item_id IN (SELECT e.local_album_id \
                 FROM local_album_external_identities e \
                 WHERE lower(e.release_group_mbid) = ?1)) \
             OR (r.item_kind = 'track' AND r.item_id IN (SELECT t.id FROM local_tracks t \
                 JOIN local_album_external_identities e ON e.local_album_id = t.local_album_id \
                 WHERE lower(e.release_group_mbid) = ?1)))) \
         OR EXISTS (SELECT 1 FROM catalog_user_play_marks k WHERE k.user_id != ?2 \
             AND k.local_track_id IN (SELECT t.id FROM local_tracks t \
                 JOIN local_album_external_identities e ON e.local_album_id = t.local_album_id \
                 WHERE lower(e.release_group_mbid) = ?1)) \
         OR EXISTS (SELECT 1 FROM library_play_history p \
             WHERE p.release_group_mbid IS NOT NULL \
               AND lower(p.release_group_mbid) = ?1 AND p.user_id != ?2) \
         OR EXISTS (SELECT 1 FROM library_play_history p \
             WHERE p.local_album_id IN (SELECT e.local_album_id \
                 FROM local_album_external_identities e \
                 WHERE lower(e.release_group_mbid) = ?1) \
               AND p.user_id != ?2) \
         OR EXISTS (SELECT 1 FROM library_user_albums m \
             JOIN local_album_external_identities e ON e.local_album_id = m.local_album_id \
             WHERE lower(e.release_group_mbid) = ?1 AND m.user_id != ?2 \
               AND m.state IN ('added', 'asked'))";
}

/// The listeners of `rows` request rows: `(key, user id, name)`.
pub(crate) fn listeners_in(rows: ListLen) -> String {
    format!(
        "SELECT musicbrainz_id_lower, user_id, requested_by_name \
         FROM request_history_requesters WHERE musicbrainz_id_lower IN ({}) \
         ORDER BY requested_at, user_id",
        rows.marks()
    )
}

/// The status and download of the rows `keys` name.
pub(crate) fn request_states(keys: ListLen) -> String {
    format!(
        "SELECT musicbrainz_id_lower AS stored_key, status, download_task_id AS task_id \
         FROM request_history WHERE musicbrainz_id_lower IN ({})",
        keys.marks()
    )
}

pub(crate) fn history_count(filter: HistoryFilter) -> String {
    format!(
        "SELECT COUNT(*) FROM request_history rh{HISTORY_FILTER}{}",
        filter.predicate()
    )
}

/// One history page in `order`: caller `?1`, kind `?2`, status `?3`,
/// limit `?4`, offset `?5`.
pub(crate) fn history_page(order: HistoryOrder, filter: HistoryFilter) -> String {
    let predicate = filter.predicate();
    let order = match order {
        HistoryOrder::Oldest => "rh.requested_at ASC",
        HistoryOrder::Status => "rh.status ASC, rh.requested_at DESC",
        HistoryOrder::Newest => "rh.requested_at DESC",
    };
    format!(
        "{RECORD_SELECT}{HISTORY_FILTER}{predicate} ORDER BY {order}, rh.musicbrainz_id_lower \
         LIMIT ?4 OFFSET ?5"
    )
}

/// Owned tracks of `groups` lowercased release groups:
/// `(track id, group, recording, track number, disc number)`, the recording
/// its match row's, else the file's own. The `+` keeps the planner off the
/// availability index, so tracks are reached by their album from its owners.
pub(crate) fn mix_library_files(groups: ListLen) -> String {
    format!(
        "{}SELECT t.id, o.group_mbid, lower({recording}), \
         t.track_number, t.disc_number FROM ({}) o \
         JOIN local_tracks t ON t.local_album_id = o.album_id \
         LEFT JOIN local_track_external_identities te \
         ON te.local_track_id = t.id AND te.provider = 'musicbrainz' \
         WHERE +t.availability = 'indexed' AND {recording} IS NOT NULL",
        asked_groups(groups),
        owns_group!("IN (SELECT g FROM asked)"),
        recording = recording_mbid!("te", "t"),
    )
}
