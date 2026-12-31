//! The statements of the held list (`acquire_held_entries`,
//! `acquire_held_files`).

use droppedneedle_auth::shown_name;
use droppedneedle_kernel::db::statement::ListLen;

droppedneedle_kernel::sql! {
    /// The entry states that still wait for a person: the one meaning of
    /// an open entry.
    pub fragment OPEN = "('held', 'placing')";
    /// Every entry column, in the order `Entry::from_row` reads them. The
    /// owner's display name is read from `auth_users` for attribution only;
    /// import-folder entries belong to no user and get NULL.
    pub(super) fragment ENTRY_ROW = "SELECT e.id, e.user_id, e.origin, e.group_key, \
             e.release_group_mbid, e.recording_mbid, e.drop_item_id, e.artist_name, \
             e.album_title, e.state, e.created_at, e.expires_at, e.retry_at, \
             EXISTS (SELECT 1 FROM acquire_held_files o \
                 WHERE o.entry_id = e.id AND o.state != 'held'), \
             COALESCE((SELECT i.folder_name = 'Loose tracks' FROM drop_import_items i \
                 WHERE i.id = e.drop_item_id), 0), \
             (SELECT " + (shown_name!("u")) + " FROM auth_users u WHERE u.id = e.user_id) \
                 AS user_name \
             FROM acquire_held_entries e";
    /// Every file column, in the order `HeldFile::from_row` reads them.
    pub(super) fragment FILE_ROW = "SELECT id, entry_id, root, path, original_name, release_mbid, \
             release_track_mbid, recording_mbid, disc_number, track_number, track_title, \
             file_format, duration_seconds, expected_duration_seconds, evidence_title, \
             evidence_artist, evidence_score, source, source_task_id, reason, reason_detail, \
             created_at, file_size, file_modified_at, sample_rate, bit_depth, bit_rate, \
             forensic_dr_score, forensic_existing_dr_score, forensic_cutoff_hz, \
             forensic_confidence, forensic_md5_mismatch, spectral_profile \
             FROM acquire_held_files";
    /// The open entry of user `?1` (NULL for no user's) under key `?2`, with
    /// its current state (`held` or `placing`), expiry timestamp, and owning
    /// drop item id.
    pub(super) OPEN_ENTRY = "SELECT id, state, expires_at, drop_item_id FROM acquire_held_entries \
             WHERE user_id IS ?1 AND group_key = ?2 AND state IN " + OPEN;
    /// How many files are currently held in entry `?1`.
    pub(super) HELD_FILE_COUNT = "SELECT COUNT(*) FROM acquire_held_files \
             WHERE entry_id = ?1 AND state = 'held'";
    /// A new open entry.
    pub(super) INSERT_ENTRY = "INSERT INTO acquire_held_entries (user_id, origin, group_key, \
             release_group_mbid, recording_mbid, drop_item_id, artist_name, album_title, state, \
             created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'held', ?9, ?10)";
    /// Push entry `?1`'s expiry out to `?2`, never earlier, and fill its
    /// card text where it has none. A file joined it, so its automatic
    /// retry starts again from the first try.
    pub(super) EXTEND_ENTRY = "UPDATE acquire_held_entries \
             SET expires_at = MAX(expires_at, ?2), retry_tries = 0, retry_at = NULL, \
                 release_group_mbid = COALESCE(release_group_mbid, ?3), \
                 artist_name = COALESCE(artist_name, ?4), album_title = COALESCE(album_title, ?5) \
             WHERE id = ?1";
    /// Push entry `?1`'s expiry out to `?2`, never earlier, without resetting
    /// retry counters. Used when confirming existing rows right at expiry.
    pub(super) EXTEND_EXPIRY = "UPDATE acquire_held_entries \
             SET expires_at = MAX(expires_at, ?2) WHERE id = ?1";
    /// A held file of entry `?1` for release track `?2`, or with no track
    /// and the name `?3`.
    pub(super) SAME_FILE = "SELECT id FROM acquire_held_files \
             WHERE entry_id = ?1 AND state = 'held' \
               AND CASE WHEN ?2 IS NOT NULL THEN lower(release_track_mbid) = lower(?2) \
                   ELSE release_track_mbid IS NULL AND original_name = ?3 END \
             LIMIT 1";
    /// A held file of entry `?1` at exact relative path `?2` (used for import
    /// folder and loose buckets so duplicate basenames in subfolders and
    /// lower-quality duplicates at distinct paths never collide or re-queue).
    pub(super) SAME_FILE_BY_PATH = "SELECT id FROM acquire_held_files \
             WHERE entry_id = ?1 AND state = 'held' AND path = ?2 LIMIT 1";
    /// A new held file.
    pub(super) INSERT_FILE = "INSERT INTO acquire_held_files (entry_id, root, path, \
             original_name, release_mbid, release_track_mbid, recording_mbid, disc_number, \
             track_number, track_title, file_format, duration_seconds, \
             expected_duration_seconds, evidence_title, evidence_artist, evidence_score, \
             source, source_task_id, reason, reason_detail, state, created_at, file_size, \
             file_modified_at, sample_rate, bit_depth, bit_rate, \
             forensic_dr_score, forensic_existing_dr_score, forensic_cutoff_hz, \
             forensic_confidence, forensic_md5_mismatch, spectral_profile) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
             ?17, ?18, ?19, ?20, 'held', ?21, ?22, ?23, ?24, ?25, ?26, \
             ?27, ?28, ?29, ?30, ?31, ?32)";
    /// Open entries of owner `?1` (NULL for everyone), album `?2` and
    /// download `?3` (each NULL for any), newest first; with `?4`, an
    /// admin's view, entries of no user too.
    pub(super) LIST_ENTRIES = ENTRY_ROW + " WHERE e.state IN " + OPEN + " \
             AND (?1 IS NULL OR e.user_id = ?1 OR (e.user_id IS NULL AND ?4)) \
             AND (?2 IS NULL OR e.release_group_mbid = lower(?2)) \
             AND (?3 IS NULL OR EXISTS (SELECT 1 FROM acquire_held_files f \
                 WHERE f.entry_id = e.id AND f.state = 'held' AND f.source_task_id = ?3)) \
             ORDER BY e.created_at DESC, e.id DESC";
    /// One page of open entries matching the [`LIST_ENTRIES`] filters after
    /// keyset cursor `(?5, ?6)` (each NULL on the first page), capped at `?7`.
    pub(super) LIST_ENTRIES_PAGE = ENTRY_ROW + " WHERE e.state IN " + OPEN + " \
             AND (?1 IS NULL OR e.user_id = ?1 OR (e.user_id IS NULL AND ?4)) \
             AND (?2 IS NULL OR e.release_group_mbid = lower(?2)) \
             AND (?3 IS NULL OR EXISTS (SELECT 1 FROM acquire_held_files f \
                 WHERE f.entry_id = e.id AND f.state = 'held' AND f.source_task_id = ?3)) \
             AND (?5 IS NULL OR e.created_at < ?5 OR (e.created_at = ?5 AND e.id < ?6)) \
             ORDER BY e.created_at DESC, e.id DESC LIMIT ?7";
    /// Total open entries matching the [`LIST_ENTRIES`] filters.
    pub(super) COUNT_LIST_ENTRIES = "SELECT COUNT(*) FROM acquire_held_entries e \
             WHERE e.state IN " + OPEN + " \
             AND (?1 IS NULL OR e.user_id = ?1 OR (e.user_id IS NULL AND ?4)) \
             AND (?2 IS NULL OR e.release_group_mbid = lower(?2)) \
             AND (?3 IS NULL OR EXISTS (SELECT 1 FROM acquire_held_files f \
                 WHERE f.entry_id = e.id AND f.state = 'held' AND f.source_task_id = ?3))";
    /// One open entry by primary key `?1`, with the [`LIST_ENTRIES`]
    /// visibility and album/download filters (`?2` owner, `?3` admin, `?4`
    /// album, `?5` download), after keyset cursor `(?6, ?7)`, capped at `?8`.
    /// A PK seek, so a deep link stays O(1) with no sort.
    pub(super) LIST_ENTRY_PAGE_BY_ID = ENTRY_ROW + " WHERE e.id = ?1 AND e.state IN " + OPEN + " \
             AND (?2 IS NULL OR e.user_id = ?2 OR (e.user_id IS NULL AND ?3)) \
             AND (?4 IS NULL OR e.release_group_mbid = lower(?4)) \
             AND (?5 IS NULL OR EXISTS (SELECT 1 FROM acquire_held_files f \
                 WHERE f.entry_id = e.id AND f.state = 'held' AND f.source_task_id = ?5)) \
             AND (?6 IS NULL OR e.created_at < ?6 OR (e.created_at = ?6 AND e.id < ?7)) \
             LIMIT ?8";
    /// Whether open entry `?1` matches the [`LIST_ENTRIES`] visibility and
    /// album/download filters (`?2` owner, `?3` admin, `?4` album, `?5`
    /// download): 1 or 0, by primary key.
    pub(super) COUNT_ENTRY_BY_ID = "SELECT COUNT(*) FROM acquire_held_entries e \
             WHERE e.id = ?1 AND e.state IN " + OPEN + " \
             AND (?2 IS NULL OR e.user_id = ?2 OR (e.user_id IS NULL AND ?3)) \
             AND (?4 IS NULL OR e.release_group_mbid = lower(?4)) \
             AND (?5 IS NULL OR EXISTS (SELECT 1 FROM acquire_held_files f \
                 WHERE f.entry_id = e.id AND f.state = 'held' AND f.source_task_id = ?5))";
    /// One entry, whatever its state.
    pub(super) ENTRY_BY_ID = ENTRY_ROW + " WHERE e.id = ?1";
    /// The held files of entry `?1`, in album order.
    pub(super) HELD_FILES_OF = FILE_ROW + " WHERE entry_id = ?1 AND state = 'held' \
             ORDER BY disc_number, track_number, original_name, id";
    /// One held file.
    pub(super) FILE_BY_ID = FILE_ROW + " WHERE id = ?1 AND state = 'held'";
    /// Claim open entry `?1` for an action.
    pub(super) CLAIM = "UPDATE acquire_held_entries SET state = 'placing' \
             WHERE id = ?1 AND state = 'held'";
    /// Give a claimed entry `?1` back.
    pub(super) RELEASE = "UPDATE acquire_held_entries SET state = 'held' \
             WHERE id = ?1 AND state = 'placing'";
    /// Resolve held file `?1` as `?2` at `?3`.
    pub(super) RESOLVE_FILE = "UPDATE acquire_held_files SET state = ?2, resolved_at = ?3 \
             WHERE id = ?1 AND state = 'held'";
    /// Entry `?1` is resolved at `?2` once none of its files is held.
    pub(super) SETTLE_ENTRY = "UPDATE acquire_held_entries SET state = 'resolved', \
             resolved_at = ?2 WHERE id = ?1 AND state IN " + OPEN + " \
             AND NOT EXISTS (SELECT 1 FROM acquire_held_files \
                 WHERE entry_id = ?1 AND state = 'held')";
    /// Keep held file `?1` for reason `?2` with detail `?3`.
    pub(super) REHOLD = "UPDATE acquire_held_files SET reason = ?2, reason_detail = ?3 \
             WHERE id = ?1 AND state = 'held'";
    /// Update the AcoustID heard evidence on held file `?1`.
    pub(super) SET_EVIDENCE = "UPDATE acquire_held_files \
             SET evidence_title = ?2, evidence_artist = ?3, evidence_score = ?4 \
             WHERE id = ?1 AND state = 'held'";
    /// Update the forensic measurements on held file `?1`.
    pub(super) SET_FORENSICS = "UPDATE acquire_held_files \
             SET forensic_dr_score = ?2, forensic_existing_dr_score = ?3, \
                 forensic_cutoff_hz = ?4, forensic_confidence = ?5, \
                 forensic_md5_mismatch = ?6, spectral_profile = ?7 \
             WHERE id = ?1 AND state = 'held'";
    /// Pair held file `?1` with a release track.
    pub(super) PAIR_FILE = "UPDATE acquire_held_files SET release_mbid = ?2, \
             release_track_mbid = ?3, recording_mbid = ?4, disc_number = ?5, \
             track_number = ?6, track_title = ?7, expected_duration_seconds = ?8 \
             WHERE id = ?1 AND state = 'held'";
    /// Whether download task `?1` has a file of its own held in an open
    /// entry.
    pub(super) TASK_HOLDS = "SELECT EXISTS (SELECT 1 FROM acquire_held_files f \
             INDEXED BY idx_acquire_held_files_task \
             JOIN acquire_held_entries e ON e.id = f.entry_id \
             WHERE f.source_task_id = ?1 AND f.state = 'held' AND e.state IN " + OPEN + ")";
    /// What makes a task `o` a twin for the ask of `t`: same owner, type
    /// and recording, and `o` is not an upgrade (callers check `t` too).
    fragment ASK_TWIN_MATCH = "o.user_id = t.user_id AND o.download_type = t.download_type \
                 AND COALESCE(o.recording_mbid, '') = COALESCE(t.recording_mbid, '') \
                 AND o.origin != 'upgrade'";
    /// The highest-id open held entry holding one of task `t`'s own files.
    fragment ASK_OWN_HELD_ENTRY = "(SELECT MAX(f.entry_id) FROM acquire_held_files f \
                 INDEXED BY idx_acquire_held_files_task \
                 WHERE f.source_task_id = t.id AND f.state = 'held' \
                   AND (SELECT e.state FROM acquire_held_entries e \
                     WHERE e.id = f.entry_id) IN " + OPEN + ")";
    /// The highest-id open held entry holding a twin task's file for a track
    /// ask of `t`, once `t` settled failed or partial.
    fragment ASK_TWIN_TRACK_ENTRY = "(SELECT MAX(f.entry_id) FROM download_tasks o \
                 INDEXED BY idx_download_tasks_ask \
                 CROSS JOIN acquire_held_files f INDEXED BY idx_acquire_held_files_task \
                   ON f.source_task_id = o.id \
                 WHERE t.status IN ('failed', 'partial') AND t.origin != 'upgrade' \
                   AND t.download_type = 'track' AND " + ASK_TWIN_MATCH + " \
                   AND f.state = 'held' \
                   AND (SELECT e.state FROM acquire_held_entries e \
                     WHERE e.id = f.entry_id) IN " + OPEN + ")";
    /// The same for an album ask of `t`: the twin must name the same release
    /// group, which `idx_download_tasks_ask` reads after the recording.
    fragment ASK_TWIN_ALBUM_ENTRY = "(SELECT MAX(f.entry_id) FROM download_tasks o \
                 INDEXED BY idx_download_tasks_ask \
                 CROSS JOIN acquire_held_files f INDEXED BY idx_acquire_held_files_task \
                   ON f.source_task_id = o.id \
                 WHERE t.status IN ('failed', 'partial') AND t.origin != 'upgrade' \
                   AND t.download_type != 'track' AND " + ASK_TWIN_MATCH + " \
                   AND f.state = 'held' \
                   AND (SELECT e.state FROM acquire_held_entries e \
                     WHERE e.id = f.entry_id) IN " + OPEN + " \
                   AND o.release_group_mbid = t.release_group_mbid)";
    /// The open held entry task `t` waits on: its own file's first, else a
    /// twin task's for the same ask once `t` settled failed or partial. The
    /// one source for [`ASK_HELD`] and [`asks_holding_entries`]. A copy of a
    /// track already held is not held twice, so a later task for it owns no
    /// held file and waits on the earlier one. Upgrades take no part across
    /// tasks, either way.
    fragment ASK_HELD_ENTRY = "COALESCE(" + ASK_OWN_HELD_ENTRY + ", \
                 " + ASK_TWIN_TRACK_ENTRY + ", " + ASK_TWIN_ALBUM_ENTRY + ")";
    /// Download tasks `t` that wait on a file held in an open entry: their
    /// own, or, once `t` settled failed or partial, another task's for the
    /// same ask (owner and track, or owner and album, grouped as the retry
    /// pass groups them). Each `t` is found by its id and the tasks of its
    /// ask by `idx_download_tasks_ask`, so the cost follows neither the held
    /// list nor a user's task history; the caller adds the `t.id` condition.
    /// Index hints and primary-key scalar lookups prevent scans and Bloom
    /// filters under skewed `sqlite_stat1`.
    pub(super) fragment ASK_HELD = "SELECT t.id FROM download_tasks t \
             WHERE (" + ASK_HELD_ENTRY + ") IS NOT NULL";
    /// Whether download task `?1` waits on a file held in an open entry,
    /// its own or another task's for the same ask.
    pub(super) ASK_HOLDS = "SELECT EXISTS (" + ASK_HELD + " AND t.id = ?1)";
    /// Tasks among a list that wait on a file held in an open entry, their
    /// own or another task's for the same ask.
    family ASKS_HOLDING = asks_holding;
    /// The open held entries blocking the tasks in a list, with their
    /// owners.
    family ASKS_HOLDING_ENTRIES = asks_holding_entries;
    /// The owner (NULL for no user) and release group of every open entry
    /// that names a group: the albums whose held files wait for a person.
    pub(super) OPEN_ALBUMS = "SELECT DISTINCT user_id, \
             lower(release_group_mbid) AS release_group_mbid FROM acquire_held_entries \
             WHERE state IN " + OPEN + " AND release_group_mbid IS NOT NULL";
    /// One album `OPEN_ALBUMS` reads.
    pub(super) row OpenAlbumRow for [OPEN_ALBUMS] {
        user_id: Option<String>,
        release_group_mbid: String,
    }
    /// Open entries of owner `?1` (NULL for everyone); with `?2`, those of
    /// no user too.
    pub(super) COUNT_OPEN = "SELECT COUNT(*) FROM acquire_held_entries \
             WHERE state IN " + OPEN + " AND (?1 IS NULL OR user_id = ?1 \
             OR (user_id IS NULL AND ?2))";
    /// Download copies of album `?1` held at or before `?2`, in open
    /// entries; the caller claims each entry and leaves one in use alone.
    pub(super) REMOVED_ALBUM_FILES = "SELECT f.id, f.entry_id, f.path \
             FROM acquire_held_files f JOIN acquire_held_entries e ON e.id = f.entry_id \
             WHERE e.origin = 'download' AND e.release_group_mbid = lower(?1) \
               AND e.state IN " + OPEN + " AND f.root = 'held' AND f.state = 'held' \
               AND f.created_at <= ?2";
    /// Owner `?1`'s files held as only the album version by their other
    /// track downloads (not `?3`) of recording `?2`. Read from those
    /// downloads, never from the owner's held list. The recording is spelled
    /// as `idx_download_tasks_ask` stores it; a plain `=` walks every track
    /// the owner ever asked for.
    pub(super) ALBUM_VERSION_FILES = FILE_ROW + " f INDEXED BY idx_acquire_held_files_task \
             WHERE f.state = 'held' \
             AND f.reason = 'album_version_only' \
             AND (SELECT e.user_id = ?1 AND e.state IN " + OPEN + " \
                 FROM acquire_held_entries e WHERE e.id = f.entry_id) \
             AND f.source_task_id IN (SELECT id FROM download_tasks \
                 INDEXED BY idx_download_tasks_ask \
                 WHERE user_id = ?1 AND download_type = 'track' \
                   AND COALESCE(recording_mbid, '') = ?2 \
                   AND recording_mbid IS NOT NULL AND id != ?3)";
    /// The files user `?1` holds under group `?2` because the recipe does
    /// not list them.
    pub(super) FORMAT_SET_FILES = FILE_ROW + " f WHERE f.state = 'held' \
             AND f.reason = 'format_not_listed' \
             AND f.entry_id IN (SELECT id FROM acquire_held_entries \
                 WHERE user_id = ?1 AND group_key = ?2 AND state IN " + OPEN + ")";
    /// Entries past their expiry at `?1`, oldest first, at most `?2`.
    pub(super) DUE_ENTRIES = "SELECT id FROM acquire_held_entries \
             WHERE state = 'held' AND expires_at <= ?1 ORDER BY expires_at, id LIMIT ?2";
    /// Entry `?1` past its expiry at `?2`, with no file left held, expires.
    pub(super) EXPIRE_ENTRY = "UPDATE acquire_held_entries SET state = 'expired', \
             resolved_at = ?2 WHERE id = ?1 AND state = 'held' AND expires_at <= ?2 \
             AND NOT EXISTS (SELECT 1 FROM acquire_held_files \
                 WHERE entry_id = ?1 AND state = 'held')";
    /// The reasons our side holds a file for, which it retries by itself
    /// (`Reason::kind` is `Library`).
    pub fragment LIBRARY_REASONS = "('target_occupied', 'upgrade_blocked', 'library_changed', \
             'library_unavailable', 'naming_script_failed', 'library_folder_missing', \
             'library_off', 'local_fault', 'tags_unsupported')";
    /// Held file `f` is retried by itself: held for a library reason, or
    /// an upload or import-folder file waiting for AcoustID, and paired
    /// with a track; or an upload or import-folder file held for a library
    /// reason in an entry where nothing is paired and nothing went in yet
    /// (a local-only album put off), which goes through drop import again.
    pub(super) fragment RETRIES = "(f.state = 'held' AND (((f.reason IN " + LIBRARY_REASONS + " \
             OR (f.reason = 'acoustid_unavailable' AND f.root IN ('drop', 'import'))) \
             AND (COALESCE(f.release_track_mbid, '') != '' \
                  OR COALESCE(f.recording_mbid, '') != '')) \
             OR (f.reason IN " + LIBRARY_REASONS + " AND f.root IN ('drop', 'import') \
                 AND NOT EXISTS (SELECT 1 FROM acquire_held_files o \
                     WHERE o.entry_id = f.entry_id AND (o.state != 'held' \
                     OR COALESCE(o.release_track_mbid, '') != '' \
                     OR COALESCE(o.recording_mbid, '') != '')))))";
    /// Held file `f` may get one more look by drop import's local-only
    /// rule: an upload or import-folder file held as no album match, or
    /// with tags naming an album the files don't fit, in an entry where
    /// nothing is paired and nothing went in yet.
    /// Every no-album-match hold made before that rule has no detail,
    /// while the rule's own holds of a twin or of split tags carry one:
    /// those are never looked at again, even from before holds were marked.
    pub(super) fragment LOOKS_AGAIN = "(f.state = 'held' \
             AND f.reason IN ('no_album_match', 'tags_disagree') AND f.root IN ('drop', 'import') \
             AND (f.reason != 'no_album_match' OR COALESCE(f.reason_detail, '') = '') \
             AND NOT EXISTS (SELECT 1 FROM acquire_held_files o \
                 WHERE o.entry_id = f.entry_id AND (o.state != 'held' \
                 OR COALESCE(o.release_track_mbid, '') != '' \
                 OR COALESCE(o.recording_mbid, '') != '')))";
    /// Entry `e` waits for its one look: it was never retried or looked
    /// at, and a file may get the look. Holds made since the local-only
    /// rule mark their entry as looked when they are made.
    pub(super) fragment LOOK_DUE = "(e.retry_tries = 0 AND e.retry_at IS NULL \
             AND EXISTS (SELECT 1 FROM acquire_held_files f \
                 WHERE f.entry_id = e.id AND " + LOOKS_AGAIN + "))";
    /// Entries waiting for a person with a file retried by itself, or
    /// waiting for their one look, due at `?1`, at most `?2`: id and
    /// owner. Retries come first, longest waiting first, so entries that
    /// only wait for their look never hold them back.
    pub(super) DUE_RETRIES = "SELECT e.id, e.user_id FROM acquire_held_entries e \
             WHERE e.state = 'held' AND (e.retry_at IS NULL OR e.retry_at <= ?1) \
               AND (EXISTS (SELECT 1 FROM acquire_held_files f \
                   WHERE f.entry_id = e.id AND " + RETRIES + ") OR " + LOOK_DUE + ") \
             ORDER BY NOT EXISTS (SELECT 1 FROM acquire_held_files f \
                   WHERE f.entry_id = e.id AND " + RETRIES + "), \
               COALESCE(e.retry_at, 0), e.id LIMIT ?2";
    /// Whether entry `?1` waits for its one look.
    pub(super) ENTRY_LOOK_DUE = "SELECT " + LOOK_DUE + " FROM acquire_held_entries e \
             WHERE e.id = ?1";
    /// Whether entry `?1` holds an upload or import-folder file for a
    /// reason drop import's local-only rule holds files for.
    pub(super) ENTRY_HOLDS_LOCAL_ONLY = "SELECT EXISTS (SELECT 1 FROM acquire_held_files \
             WHERE entry_id = ?1 AND state = 'held' \
             AND reason IN ('no_album_match', 'tags_disagree') AND root IN ('drop', 'import'))";
    /// Entry `?1` had its look, or its holds were made by the local-only
    /// rule: it never waits for one.
    pub(super) MARK_LOOKED = "UPDATE acquire_held_entries \
             SET retry_tries = MAX(retry_tries, 1) WHERE id = ?1";
    /// The same for the entry of upload or import-folder file `?1`.
    pub(super) MARK_FILE_LOOKED = "UPDATE acquire_held_entries \
             SET retry_tries = MAX(retry_tries, 1) \
             WHERE id = (SELECT entry_id FROM acquire_held_files \
                 WHERE id = ?1 AND root IN ('drop', 'import'))";
    /// Whether entry `?1` still has a file retried by itself, and its
    /// tries so far.
    pub(super) RETRY_STATE = "SELECT EXISTS (SELECT 1 FROM acquire_held_files f \
             WHERE f.entry_id = ?1 AND " + RETRIES + "), retry_tries \
             FROM acquire_held_entries WHERE id = ?1";
    /// Entry `?1` was retried `?2` times in a row; the next try is at `?3`
    /// (NULL with no tries: at the next pass).
    pub(super) SET_RETRY = "UPDATE acquire_held_entries SET retry_tries = ?2, retry_at = ?3 \
             WHERE id = ?1";
    /// Update entry `?1`'s album identity after a person's Match leaves files held.
    pub(super) UPDATE_ENTRY_MATCH = "UPDATE acquire_held_entries \
             SET release_group_mbid = COALESCE(?2, release_group_mbid), \
                 artist_name = COALESCE(?3, artist_name), \
                 album_title = COALESCE(?4, album_title) \
             WHERE id = ?1";
    /// The reason of the first file still held in entry `?1`.
    pub(super) FIRST_HELD_REASON = "SELECT reason FROM acquire_held_files \
             WHERE entry_id = ?1 AND state = 'held' ORDER BY id LIMIT 1";
    /// Pending removal paths currently stored on drop item `?1`.
    pub(super) ITEM_STAGING_PATHS = "SELECT staging_paths FROM drop_import_items WHERE id = ?1";
    /// Update pending removal paths on drop item `?1` at `?3`.
    pub(super) SET_ITEM_STAGING_PATHS = "UPDATE drop_import_items \
             SET staging_paths = ?2, updated_at = ?3 WHERE id = ?1";
    /// Entries an action had claimed.
    pub(super) PLACING_ENTRIES = ENTRY_ROW + " WHERE e.state = 'placing' ORDER BY e.id";
    /// Every file of import folder `?1` (root `import`) an open entry still
    /// holds, as listed, and whether its entry waits for a person (rather
    /// than being acted on): the import folder leaves them where they are.
    /// Leftovers of another folder neither hold nor lose a path here.
    pub(crate) IMPORT_FOLDER_HELD = "SELECT f.id, f.entry_id, f.path, f.file_size, \
             f.file_modified_at, e.state = 'held' FROM acquire_held_files f \
             JOIN acquire_held_entries e ON e.id = f.entry_id \
             JOIN drop_import_items i ON i.id = e.drop_item_id \
             JOIN drop_import_jobs j ON j.id = i.job_id \
             WHERE f.root = 'import' AND f.state = 'held' AND e.state IN " + OPEN + " \
             AND j.source = 'import_folder' AND j.staging_dir = ?1";
    /// Every copy in the held folder an open entry still names.
    pub(super) HELD_FOLDER_PATHS = "SELECT f.path FROM acquire_held_files f \
             JOIN acquire_held_entries e ON e.id = f.entry_id \
             WHERE f.root = 'held' AND f.state = 'held' AND e.state IN " + OPEN;
    /// The open entry of drop item `?1`.
    pub(super) ENTRY_OF_ITEM = ENTRY_ROW + " WHERE e.drop_item_id = ?1 AND e.state IN " + OPEN;
    /// Add `?2` imported files to drop item `?1`.
    pub(super) ITEM_IMPORTED = "UPDATE drop_import_items \
             SET files_imported = files_imported + ?2 WHERE id = ?1";
    /// Whether drop item `?1` had a file the library already held.
    pub(super) fragment ITEM_OWNED = "EXISTS (SELECT 1 FROM acquire_held_files f \
             JOIN acquire_held_entries e ON e.id = f.entry_id \
             WHERE e.drop_item_id = ?1 AND f.state = 'already_owned')";
    /// Drop item `?1` whose entry is decided: imported when any of its
    /// files went in, skipped (sentence `?4`) when the library had them,
    /// else discarded (sentence `?2`). Only an item waiting for review
    /// moves.
    pub(super) SETTLE_ITEM = "UPDATE drop_import_items SET \
             status = CASE WHEN files_imported > 0 THEN 'imported' \
                 WHEN " + ITEM_OWNED + " THEN 'skipped' ELSE 'discarded' END, \
             detail = CASE WHEN files_imported > 0 THEN detail \
                 WHEN " + ITEM_OWNED + " THEN ?4 ELSE ?2 END, \
             reason_code = CASE WHEN files_imported = 0 AND " + ITEM_OWNED + " \
                 THEN 'already_owned' END, \
             updated_at = ?3 \
             WHERE id = ?1 AND status IN ('needs_review', 'processing')";
}

/// Tasks among the list that wait on a file held in an open entry, their
/// own or another task's for the same ask.
pub(super) fn asks_holding(tasks: ListLen) -> String {
    format!("{ASK_HELD} AND t.id IN ({})", tasks.marks())
}

/// The open held entry each task in `tasks` waits on, with its owner (`NULL`
/// for no user's), using [`ASK_HELD_ENTRY`] so the rule matches [`ASK_HELD`]
/// exactly. Each task id is found by its primary key, its own files and the
/// ask's twins by `idx_acquire_held_files_task` and
/// `idx_download_tasks_ask`; the entry is a primary-key lookup, so the cost
/// follows neither the held list nor a user's task history.
pub(super) fn asks_holding_entries(tasks: ListLen) -> String {
    format!(
        "SELECT t.id, e.id, e.user_id \
         FROM download_tasks t \
         JOIN acquire_held_entries e ON e.id = ({entry}) \
         WHERE t.id IN ({marks})",
        entry = ASK_HELD_ENTRY,
        marks = tasks.marks(),
    )
}
