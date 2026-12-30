//! The statements of each person's library (`library_user_albums`), and
//! the one read rule every library list applies to it.
//!
//! A person sees an album by one rule, given as named binds so a list
//! statement can carry it whatever its own numbering:
//! - `:view_user`: the person;
//! - `:view_whole`: 1 when they see the whole library, else 0;
//! - `:view_open`: 1 when their asks read as theirs (they see the whole
//!   library, or their adds do not wait), else 0. It is always 1 when
//!   `:view_whole` is.
//!
//! An `added` row shows the album and a `removed` row hides it; an `asked`
//! row shows it only while asks are open; with no row, a whole library
//! shows it. So a promotion, approval turned off, or a switch to the whole
//! library shows waiting asks at once with no write, and a later
//! restriction makes them wait again.
//!
//! A whole library hides exactly its `removed` rows ([`hidden_from_whole!`]):
//! its asks are always open, so an ask never hides an album there. The
//! head's removed count (`library_user_stats.removed_rows`, kept by the
//! 0231 triggers on the same state) and every reader of the albums a whole
//! library hides use that one definition.

use droppedneedle_auth::LibraryMode;

use super::{HoldingState, songs::MarkState};

/// The rows of `library_user_albums` alias `$m` a whole library hides: the
/// one definition of "hidden from a whole library".
#[macro_export]
macro_rules! hidden_from_whole {
    ($m:literal) => {
        concat!($m, ".state = 'removed'")
    };
}

/// The read rule on one album id column, `$table.$column`. Must stay
/// equivalent to [`view_sees_row!`] below.
#[doc(hidden)]
#[macro_export]
macro_rules! view_sees_album {
    ($table:literal, $column:literal) => {
        concat!(
            "CASE WHEN :view_whole = 0 THEN EXISTS (SELECT 1 FROM library_user_albums vm \
             WHERE vm.user_id = :view_user AND vm.local_album_id = ",
            $table,
            ".",
            $column,
            " AND (vm.state = 'added' OR (vm.state = 'asked' AND :view_open = 1))) \
             ELSE NOT EXISTS (SELECT 1 FROM library_user_albums vm \
             WHERE vm.user_id = :view_user AND vm.local_album_id = ",
            $table,
            ".",
            $column,
            " AND ",
            $crate::hidden_from_whole!("vm"),
            ") END"
        )
    };
}

/// The same read rule as [`view_sees_album!`] evaluated over an already
/// `LEFT JOIN`ed `library_user_albums` row `$m` (`ON $m.user_id = :view_user
/// AND $m.local_album_id = ...`). Both forms must stay equivalent.
#[doc(hidden)]
#[macro_export]
macro_rules! view_sees_row {
    ($m:literal) => {
        concat!(
            "COALESCE(CASE ",
            $m,
            ".state WHEN 'added' THEN 1 WHEN 'removed' THEN 0 \
             WHEN 'asked' THEN :view_open END, :view_whole) = 1"
        )
    };
}

/// The own-library (`:view_whole = 0`) half of [`view_sees_album!`] as a
/// direct `EXISTS` subquery without the dead `CASE` branch. `LIMIT 1` keeps
/// SQLite from rewriting `EXISTS` into a materialized `IN` list after ANALYZE.
#[doc(hidden)]
#[macro_export]
macro_rules! view_own_sees_album {
    ($table:literal, $column:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM library_user_albums vm \
             WHERE vm.user_id = :view_user AND vm.local_album_id = ",
            $table,
            ".",
            $column,
            " AND (vm.state = 'added' OR (vm.state = 'asked' AND :view_open = 1)) LIMIT 1)"
        )
    };
}

/// The own-library (`:view_whole = 0`) half of [`view_sees_album!`] as an
/// `IN` list subquery so SQLite builds a Bloom filter for small/medium sets.
#[doc(hidden)]
#[macro_export]
macro_rules! view_own_in_album {
    ($table:literal, $column:literal) => {
        concat!(
            $table,
            ".",
            $column,
            " IN (SELECT vm.local_album_id FROM library_user_albums vm \
             WHERE vm.user_id = :view_user \
             AND (vm.state = 'added' OR (vm.state = 'asked' AND :view_open = 1)))"
        )
    };
}

/// The whole-library (`:view_whole = 1`) hidden-album test as a direct
/// `EXISTS` subquery (`LIMIT 1` keeps SQLite on a correlated PK probe after
/// ANALYZE). Used positively for `NotMine` whole views and negated by
/// [`view_whole_sees_album!`].
#[doc(hidden)]
#[macro_export]
macro_rules! view_whole_hides_album {
    ($table:literal, $column:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM library_user_albums vm \
             WHERE vm.user_id = :view_user AND vm.local_album_id = ",
            $table,
            ".",
            $column,
            " AND ",
            $crate::hidden_from_whole!("vm"),
            " LIMIT 1)"
        )
    };
}

/// The whole-library (`:view_whole = 1`) half of [`view_sees_album!`] as a
/// direct `NOT EXISTS` subquery without the dead `CASE` branch. `LIMIT 1`
/// keeps SQLite on a correlated PK probe after ANALYZE.
#[doc(hidden)]
#[macro_export]
macro_rules! view_whole_sees_album {
    ($table:literal, $column:literal) => {
        concat!("NOT ", $crate::view_whole_hides_album!($table, $column))
    };
}

/// The whole-library (`:view_whole = 1`) half of [`view_sees_album!`] as a
/// `NOT IN` list subquery (safe because `local_album_id` is `NOT NULL` PK)
/// so SQLite builds a Bloom filter when the person has few removals, read
/// from `idx_library_user_albums_removed` without touching `added` rows.
#[doc(hidden)]
#[macro_export]
macro_rules! view_whole_not_in_album {
    ($table:literal, $column:literal) => {
        concat!(
            $table,
            ".",
            $column,
            " NOT IN (",
            $crate::whole_hidden_album_ids!(),
            ")"
        )
    };
}

/// The album ids a whole library (`:view_user`) hides, read from
/// `idx_library_user_albums_removed`.
#[doc(hidden)]
#[macro_export]
macro_rules! whole_hidden_album_ids {
    () => {
        concat!(
            "SELECT vm.local_album_id FROM library_user_albums vm \
             WHERE vm.user_id = :view_user AND ",
            $crate::hidden_from_whole!("vm")
        )
    };
}

/// An album the person sees: one the server holds ([`crate::owned_album!`])
/// that their library shows.
#[macro_export]
macro_rules! visible_album {
    ($album:literal) => {
        concat!(
            $crate::owned_album!($album),
            " AND ",
            $crate::view_sees_album!($album, "id")
        )
    };
}

/// The rows of `library_user_track_marks` alias `$m` that hide their song:
/// one taken out, one an own library never had, one waiting while asks wait.
#[macro_export]
macro_rules! mark_hides {
    ($m:literal) => {
        concat!(
            "(",
            $m,
            ".state = 'removed' OR (",
            $m,
            ".state = 'absent' AND :view_whole = 0) OR (",
            $m,
            ".state = 'asked' AND :view_open = 0))"
        )
    };
}

/// Whether the person does not see track `$track` itself on an album their
/// library shows. One primary-key probe; no row for a person without marks.
#[macro_export]
macro_rules! view_hides_track {
    ($track:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM library_user_track_marks hm \
             WHERE hm.user_id = :view_user AND hm.local_track_id = ",
            $track,
            ".id AND ",
            $crate::mark_hides!("hm"),
            " LIMIT 1)"
        )
    };
}

/// Whether the person's library shows track `$track`: its album, and not
/// the track taken out or never theirs. Only that: it says nothing of
/// whether the track is live, which the caller's own rule decides.
#[macro_export]
macro_rules! view_sees_track {
    ($track:literal) => {
        concat!(
            $crate::view_sees_album!($track, "local_album_id"),
            " AND NOT ",
            $crate::view_hides_track!($track)
        )
    };
}

/// The rows of `library_user_albums` alias `$m` that make an album one of
/// the person's own: added, or asked while their asks are open.
#[macro_export]
macro_rules! member_rows {
    ($m:literal) => {
        concat!(
            $m,
            ".user_id = :view_user AND (",
            $m,
            ".state = 'added' OR (",
            $m,
            ".state = 'asked' AND :view_open = 1))"
        )
    };
}

/// Account `$account` (an `auth_users` alias) sees the album of its
/// `library_user_albums` row `$m` (`LEFT JOIN`ed, so it may be absent): a
/// whole library unless it removed it, else an `added` row, or an `asked`
/// one while the account is not restricted. The per-account form of the
/// read rule, for reads over many accounts at once.
#[macro_export]
macro_rules! account_sees_row {
    ($account:literal, $m:literal) => {
        concat!(
            "((",
            $account,
            ".library_mode = 'whole' AND NOT COALESCE(",
            $crate::hidden_from_whole!($m),
            ", 0)) OR ",
            $m,
            ".state = 'added' OR (",
            $m,
            ".state = 'asked' AND NOT ",
            $crate::restricted_account!($account),
            "))"
        )
    };
}

/// An album no account's library shows: every whole-library account
/// removed it, and no own-library account added it (or asked for it while
/// its asks are open). Whether asks are open mirrors
/// `Principal::adds_wait` and changes with it.
#[macro_export]
macro_rules! in_nobodys_library {
    ($album:literal) => {
        concat!(
            "NOT EXISTS (SELECT 1 FROM auth_users nu WHERE nu.library_mode = 'whole' \
             AND NOT EXISTS (SELECT 1 FROM library_user_albums nr \
             WHERE nr.user_id = nu.id AND nr.local_album_id = ",
            $album,
            ".id AND ",
            $crate::hidden_from_whole!("nr"),
            ")) \
             AND NOT EXISTS (SELECT 1 FROM library_user_albums nm \
             JOIN auth_users nu ON nu.id = nm.user_id \
             WHERE nm.local_album_id = ",
            $album,
            ".id AND nu.library_mode = 'own' AND ",
            $crate::account_sees_row!("nu", "nm"),
            ")"
        )
    };
}

/// Account `$account` (an `auth_users` alias) is restricted: it may play
/// only what its own library holds approved, being an own library whose
/// adds wait. The SQL form of `LibrarySetting::restricted` in the auth
/// crate's `users/models.rs`; the two change together.
#[macro_export]
macro_rules! restricted_account {
    ($account:literal) => {
        concat!(
            "(",
            $account,
            ".library_mode = 'own' AND ",
            $account,
            ".adds_need_approval = 1 AND ",
            $account,
            ".role = 'user')"
        )
    };
}

/// Track `$c` (identity `$ci`) is the same song of its album as track `$t`
/// (identity `$i`), opening with ` AND`: the same release track, or the same
/// recording where one of the two names no release track.
macro_rules! same_song {
    ($ci:literal, $c:literal, $i:literal, $t:literal) => {
        concat!(
            "AND CASE WHEN ",
            $ci,
            ".release_track_mbid IS NOT NULL AND ",
            $i,
            ".release_track_mbid IS NOT NULL THEN lower(",
            $ci,
            ".release_track_mbid) = lower(",
            $i,
            ".release_track_mbid) ELSE lower(",
            $crate::recording_mbid!($ci, $c),
            ") = lower(",
            $crate::recording_mbid!($i, $t),
            ") END"
        )
    };
}

droppedneedle_kernel::sql_choice! {
    /// Which albums a library read keeps: every one, as everyone's read
    /// is, or the person's by the read rule.
    pub enum Keep {
        /// Every album: the read with no rule.
        Everything,
        /// The albums the person's library shows ([`view_sees_album!`]).
        Mine,
        /// Those, less the songs of them the person does not see
        /// ([`view_sees_track!`]); a read of albums keeps what `Mine` does.
        MineSongs,
    }
}

droppedneedle_kernel::sql! {
    /// One account as work done for it reads it: its role, the name its
    /// requests show and its library setting.
    fragment ACCOUNT_COLUMNS = "id, role, COALESCE(username_display, username) AS name, \
         library_mode, adds_need_approval";
    /// One account by id.
    pub(super) ACCOUNT = "SELECT " + ACCOUNT_COLUMNS + " FROM auth_users WHERE id = ?1";
    /// Whether the person sees one of songs `:tracks` (a JSON list) while none
    /// of them waits for an admin.
    pub(super) SEES_LANDED = "SELECT COALESCE(MAX(" + (view_sees_track!("t")) + "), 0) = 1 \
         AND NOT EXISTS (SELECT 1 FROM json_each(:tracks) w JOIN library_user_track_marks m \
           ON m.user_id = :view_user AND m.local_track_id = w.value \
           WHERE m.state = 'asked' AND :view_open = 0) \
         FROM json_each(:tracks) j JOIN local_tracks t ON t.id = j.value";
    pub(super) row Account for [ACCOUNT] {
        id: String,
        role: String,
        name: Option<String>,
        library_mode: LibraryMode,
        adds_need_approval: bool,
    }
    /// Person `?1`'s next change stamp from `?2` (ms): never below their
    /// latest one, so their stamp only grows.
    fragment NEXT_STAMP = "MAX(?2, COALESCE((SELECT MAX(s.changed_at) FROM library_user_albums s \
         WHERE s.user_id = ?1), 0) + 1)";
    /// Shared conflict rule for [`LAND`] and [`LAND_MANY`]: an ask becomes
    /// theirs when `?4` is `added`, an album they removed before they asked
    /// (`?5`, ms) comes back, and one they removed since stays out. An album
    /// already theirs stays as it is.
    fragment LAND_CONFLICT = "ON CONFLICT (user_id, local_album_id) DO UPDATE \
         SET state = excluded.state, changed_at = excluded.changed_at \
         WHERE library_user_albums.state <> 'added' \
         AND library_user_albums.state <> excluded.state \
         AND NOT (library_user_albums.state = 'removed' AND library_user_albums.changed_at > ?5)";
    /// Album `?3` lands in person `?1`'s library as `?4` at `?2`.
    pub(super) LAND = "INSERT INTO library_user_albums (user_id, local_album_id, state, \
         changed_at) VALUES (?1, ?3, ?4, " + NEXT_STAMP + ") " + LAND_CONFLICT;
    /// Albums `?3` (a JSON list) land in person `?1`'s library as `?4` at `?2`
    /// in one set-based statement, opening a single statement journal per
    /// holder instead of one per album.
    pub(super) LAND_MANY = "INSERT INTO library_user_albums (user_id, local_album_id, state, \
         changed_at) SELECT DISTINCT ?1, j.value, ?4, " + NEXT_STAMP + " \
         FROM json_each(?3) j WHERE j.value IS NOT NULL " + LAND_CONFLICT;
    /// Drop album `?1`'s asks: they moved onto the album that took its place.
    pub(super) DROP_ALBUM_ASKS = "DELETE FROM library_user_albums \
         WHERE local_album_id = ?1 AND state = 'asked'";
    /// Person `?1` adds the albums `?3` (a JSON list) the server holds, as
    /// `?4` at `?2`: an album they have no row for joins, and one they
    /// removed comes back (as an ask again while their adds wait). An album
    /// already theirs or asked for stays as it is.
    pub(super) ADD = "INSERT INTO library_user_albums (user_id, local_album_id, state, \
         changed_at) SELECT DISTINCT ?1, a.id, ?4, " + NEXT_STAMP + " \
         FROM json_each(?3) j JOIN local_albums a ON a.id = j.value \
         WHERE " + (crate::owned_album!("a")) + " \
         ON CONFLICT (user_id, local_album_id) DO UPDATE \
         SET state = excluded.state, changed_at = excluded.changed_at \
         WHERE library_user_albums.state = 'removed'";
    /// Person `?1` cancels their asks for albums `?2` (a JSON list).
    pub(super) CANCEL_ASKS = (CANCEL_ASK_ROWS);
    /// The same, answering the albums whose ask went: an admin's decline.
    pub(super) DECLINE_ASKS = CANCEL_ASK_ROWS + " RETURNING local_album_id";
    fragment CANCEL_ASK_ROWS = "DELETE FROM library_user_albums WHERE user_id = ?1 \
         AND state = 'asked' AND local_album_id IN (SELECT value FROM json_each(?2))";
    /// Person `?1` takes albums `?3` (a JSON list) out of their library at
    /// `?2`: an album theirs or asked for becomes removed.
    pub(super) REMOVE_HELD = "UPDATE library_user_albums SET state = 'removed', \
         changed_at = " + NEXT_STAMP + " WHERE user_id = ?1 AND state IN ('added', 'asked') \
         AND local_album_id IN (SELECT value FROM json_each(?3))";
    /// A whole library hides albums `?3` (a JSON list) the server holds
    /// and it has no row for, at `?2`.
    pub(super) REMOVE_UNHELD = "INSERT INTO library_user_albums (user_id, local_album_id, \
         state, changed_at) SELECT DISTINCT ?1, a.id, 'removed', " + NEXT_STAMP + " \
         FROM json_each(?3) j JOIN local_albums a ON a.id = j.value \
         WHERE " + (crate::owned_album!("a")) + " ON CONFLICT DO NOTHING";
    /// Person `?1`'s asks for albums `?3` (a JSON list) become theirs at
    /// `?2`; anything else named is left as it is.
    pub(super) APPROVE_ASKS = "UPDATE library_user_albums SET state = 'added', \
         changed_at = " + NEXT_STAMP + " WHERE user_id = ?1 AND state = 'asked' \
         AND local_album_id IN (SELECT value FROM json_each(?3))";
    /// Accounts `?2` (a JSON list, no repeats) gain albums `?3` (a JSON
    /// list, no repeats) the server holds as their own at `?1`, over any
    /// state: an admin's add. Each account's stamp is worked out once and
    /// its albums written together. Answers the account of each row that
    /// changed.
    pub(super) ADMIN_ADD = "WITH s AS MATERIALIZED (SELECT u.id AS user_id, \
           MAX(?1, COALESCE((SELECT MAX(c.changed_at) FROM library_user_albums c \
           WHERE c.user_id = u.id), 0) + 1) AS at \
           FROM json_each(?2) ju JOIN auth_users u ON u.id = ju.value) \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         SELECT s.user_id, a.id, 'added', s.at FROM s CROSS JOIN json_each(?3) ja \
         JOIN local_albums a ON a.id = ja.value \
         WHERE " + (crate::owned_album!("a")) + " \
         ON CONFLICT (user_id, local_album_id) DO UPDATE \
         SET state = 'added', changed_at = excluded.changed_at \
         WHERE library_user_albums.state <> 'added' RETURNING user_id";
    /// Albums `?3` (a JSON list) the server holds join person `?1`'s
    /// library as `?4` at `?2`, where they have no row: never over a
    /// removal. The start of an own library.
    pub(super) SEED = "INSERT INTO library_user_albums (user_id, local_album_id, state, \
         changed_at) SELECT DISTINCT ?1, a.id, ?4, " + NEXT_STAMP + " \
         FROM json_each(?3) j JOIN local_albums a ON a.id = j.value \
         WHERE " + (crate::owned_album!("a")) + " ON CONFLICT DO NOTHING";
    /// How album `?2` stands in person `?1`'s library.
    pub(super) ALBUM_ROW = "SELECT state, changed_at FROM library_user_albums \
         WHERE user_id = ?1 AND local_album_id = ?2";
    pub(super) row AlbumRow for [ALBUM_ROW] {
        state: HoldingState,
        changed_at: i64,
    }
    /// The part of album `?2` person `?1` has, when it is not the whole.
    pub(super) PARTIAL_ROW = "SELECT removed_at, moved_from, whole_asked \
         FROM library_user_partial_albums WHERE user_id = ?1 AND local_album_id = ?2";
    pub(super) row PartialRow for [PARTIAL_ROW] {
        removed_at: i64,
        moved_from: Option<String>,
        whole_asked: bool,
    }
    /// Album `?3` stands as `?4` in person `?1`'s library from `?2` on.
    pub(super) SET_ALBUM_ROW = "INSERT INTO library_user_albums (user_id, local_album_id, state, \
         changed_at) VALUES (?1, ?3, ?4, " + NEXT_STAMP + ") \
         ON CONFLICT (user_id, local_album_id) DO UPDATE \
         SET state = excluded.state, changed_at = excluded.changed_at \
         WHERE library_user_albums.state <> excluded.state";
    /// The same as of `?2` exactly: a row that travels with its songs.
    pub(super) CARRY_ALBUM_ROW = "INSERT INTO library_user_albums (user_id, local_album_id, \
         state, changed_at) VALUES (?1, ?3, ?4, ?2) \
         ON CONFLICT (user_id, local_album_id) DO UPDATE \
         SET state = excluded.state, changed_at = excluded.changed_at";
    /// Person `?1` has no part of album `?2` any more, nor a removal of it.
    pub(super) DROP_ALBUM_ROW = "DELETE FROM library_user_albums \
         WHERE user_id = ?1 AND local_album_id = ?2";
    /// Advance person `?1`'s library change revision when partial-album
    /// metadata changes without touching `library_user_albums` or track marks.
    pub(super) BUMP_REVISION = "INSERT INTO library_user_stats (user_id, revision) \
         VALUES (?1, 1) ON CONFLICT (user_id) DO UPDATE \
         SET revision = library_user_stats.revision + 1";
    /// Person `?1` has only part of album `?2`.
    pub(super) SET_PARTIAL = "INSERT INTO library_user_partial_albums (user_id, local_album_id, \
         removed_at, moved_from, whole_asked) VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT (user_id, local_album_id) DO UPDATE \
         SET removed_at = excluded.removed_at, moved_from = excluded.moved_from, \
         whole_asked = excluded.whole_asked";
    /// Person `?1` has albums `?2` (a JSON list) whole, or not at all.
    pub(super) DROP_PARTIALS = "DELETE FROM library_user_partial_albums \
         WHERE user_id = ?1 AND local_album_id IN (SELECT value FROM json_each(?2))";
    /// The same for accounts `?1` (a JSON list), answering whose rows went.
    pub(super) DROP_PARTIALS_OF = "DELETE FROM library_user_partial_albums \
         WHERE local_album_id IN (SELECT value FROM json_each(?2)) \
         AND user_id IN (SELECT value FROM json_each(?1)) RETURNING user_id";
    /// A person's own act on album `?2` ends its unfinished move.
    pub(super) SETTLE_PARTIAL = "UPDATE library_user_partial_albums SET moved_from = NULL \
         WHERE user_id = ?1 AND local_album_id = ?2 AND moved_from IS NOT NULL";
    /// The songs person `?1` has no mark for on album `?2`, but `?3` (a
    /// JSON list), are marked `?4` as of `?5`.
    pub(super) MARK_OTHERS = "INSERT INTO library_user_track_marks (user_id, local_track_id, \
         state, changed_at) SELECT ?1, t.id, ?4, ?5 FROM local_tracks t \
         WHERE t.local_album_id = ?2 AND t.id NOT IN (SELECT value FROM json_each(?3)) \
         ON CONFLICT DO NOTHING";
    /// Songs `?2` (a JSON list) person `?1` has no mark for are marked `?3`
    /// as of `?4`.
    pub(super) MARK_SONGS = "INSERT INTO library_user_track_marks (user_id, local_track_id, \
         state, changed_at) SELECT DISTINCT ?1, t.id, ?3, ?4 \
         FROM json_each(?2) j JOIN local_tracks t ON t.id = j.value \
         ON CONFLICT DO NOTHING";
    /// Person `?1`'s marks in state `?3` on the songs of album `?2` go.
    pub(super) UNMARK_ALBUM = "DELETE FROM library_user_track_marks WHERE user_id = ?1 \
         AND local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?2) \
         AND state = ?3";
    /// The same marks turn into `?4`.
    pub(super) REMARK_ALBUM = "UPDATE library_user_track_marks SET state = ?4 WHERE user_id = ?1 \
         AND local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?2) \
         AND state = ?3";
    /// Person `?1` has albums `?2` (a JSON list) whole again: every mark on
    /// their songs goes, but a song taken out by itself since `?3`, or with
    /// the whole album since `?4`.
    pub(super) UNMARK_WHOLE = "DELETE FROM library_user_track_marks WHERE user_id = ?1 \
         AND local_track_id IN (SELECT t.id FROM json_each(?2) j \
         JOIN local_tracks t ON t.local_album_id = j.value) \
         AND NOT (state = 'removed' \
         AND changed_at > CASE by_album WHEN 1 THEN ?4 ELSE ?3 END)";
    /// Every mark of accounts `?1` on the songs of albums `?2` (JSON lists)
    /// goes: an admin's add.
    pub(super) UNMARK_WHOLE_FOR = "DELETE FROM library_user_track_marks \
         WHERE local_track_id IN (SELECT t.id FROM json_each(?2) j \
         JOIN local_tracks t ON t.local_album_id = j.value) \
         AND user_id IN (SELECT value FROM json_each(?1))";
    /// Songs `?2` (a JSON list) are person `?1`'s: their marks go, but a
    /// song taken out since `?3`.
    pub(super) UNMARK_SONGS = "DELETE FROM library_user_track_marks WHERE user_id = ?1 \
         AND local_track_id IN (SELECT value FROM json_each(?2)) \
         AND NOT (state = 'removed' AND changed_at > ?3)";
    /// The same, for songs that wait for an admin.
    pub(super) ASK_SONGS = "UPDATE library_user_track_marks SET state = 'asked', \
         changed_at = ?4, by_album = 0, kept_copy = NULL WHERE user_id = ?1 \
         AND local_track_id IN (SELECT value FROM json_each(?2)) AND state <> 'asked' \
         AND NOT (state = 'removed' AND changed_at > ?3)";
    /// Person `?1` took out albums `?2` (a JSON list): every song they saw
    /// there is marked removed with it, as of the album's own row. One an own
    /// library (`?3` is 0) never had stays as it is.
    pub(super) REMOVE_WITH_ALBUM = "INSERT INTO library_user_track_marks (user_id, \
         local_track_id, state, changed_at, by_album) \
         SELECT m.user_id, t.id, 'removed', m.changed_at, 1 FROM json_each(?2) j \
         JOIN library_user_albums m ON m.user_id = ?1 AND m.local_album_id = j.value \
         AND m.state = 'removed' JOIN local_tracks t ON t.local_album_id = m.local_album_id \
         WHERE true ON CONFLICT (user_id, local_track_id) DO UPDATE SET state = 'removed', \
         changed_at = excluded.changed_at, by_album = 1, kept_copy = NULL, moved_to = NULL \
         WHERE library_user_track_marks.state = 'asked' \
         OR (library_user_track_marks.state = 'absent' AND ?3)";
    /// The asks of person `?1` on the songs of albums `?2` (a JSON list) go.
    pub(super) DROP_SONG_ASKS = "DELETE FROM library_user_track_marks WHERE user_id = ?1 \
         AND state = 'asked' AND local_track_id IN (SELECT t.id FROM json_each(?2) j \
         JOIN local_tracks t ON t.local_album_id = j.value)";
    /// Person `?1` takes songs `?2` (a JSON list) out at `?3`. A song with
    /// another copy they see on the same album, not taken out too, names it.
    /// One an own library (`?4` is 0) never had stays as it is.
    pub(super) REMOVE_SONGS = "INSERT INTO library_user_track_marks (user_id, local_track_id, \
         state, changed_at, by_album, kept_copy) SELECT DISTINCT ?1, t.id, 'removed', ?3, 0, \
         (SELECT c.id FROM local_tracks c \
         LEFT JOIN local_track_external_identities ci ON ci.local_track_id = c.id \
         AND ci.provider = 'musicbrainz' \
         WHERE c.local_album_id = t.local_album_id AND c.id <> t.id \
         AND c.availability = 'indexed' \
         AND c.id NOT IN (SELECT value FROM json_each(?2)) " + (same_song!("ci", "c", "i", "t")) + " \
         AND NOT EXISTS (SELECT 1 FROM library_user_track_marks cm \
         WHERE cm.user_id = ?1 AND cm.local_track_id = c.id) ORDER BY c.id LIMIT 1) \
         FROM json_each(?2) j JOIN local_tracks t ON t.id = j.value \
         LEFT JOIN local_track_external_identities i ON i.local_track_id = t.id \
         AND i.provider = 'musicbrainz' WHERE true \
         ON CONFLICT (user_id, local_track_id) DO UPDATE SET state = 'removed', \
         changed_at = excluded.changed_at, by_album = 0, kept_copy = excluded.kept_copy, \
         moved_to = NULL WHERE library_user_track_marks.state = 'asked' \
         OR (library_user_track_marks.state = 'absent' AND ?4)";
    /// Whether person `?1` has any indexed song left on album `?2` that their
    /// library still shows (`?3` = 1 for own mode where `absent` hides;
    /// `?4` = 1 for restricted accounts where `asked` also hides).
    pub(super) ANY_SONG_LEFT = "SELECT EXISTS (SELECT 1 FROM local_tracks t \
         WHERE t.local_album_id = ?2 AND +t.availability = 'indexed' \
         AND NOT EXISTS (SELECT 1 FROM library_user_track_marks m \
         WHERE m.user_id = ?1 AND m.local_track_id = t.id \
         AND (m.state = 'removed' OR (m.state = 'absent' AND ?3 = 1) \
              OR (m.state = 'asked' AND ?4 = 1))))";
    /// Songs among `?2` (a JSON list) that person `?1` explicitly removed.
    pub(super) REMOVED_SONGS_AMONG = "SELECT local_track_id FROM library_user_track_marks \
         WHERE user_id = ?1 AND state = 'removed' \
         AND local_track_id IN (SELECT value FROM json_each(?2))";
    /// Own-mode users with a pending whole-album ask (`whole_asked = 1`) on
    /// album `?1` whose last visible owned song left it: convert to a plain
    /// `asked` album row with no partial ghost.
    pub(super) EMPTIED_WHOLE_ASKED = "SELECT p.user_id, COALESCE(a.changed_at, 0) AS changed_at \
         FROM library_user_partial_albums p \
         JOIN auth_users u ON u.id = p.user_id AND u.library_mode = 'own' \
         LEFT JOIN library_user_albums a \
           ON a.user_id = p.user_id AND a.local_album_id = ?1 \
         WHERE p.local_album_id = ?1 AND p.whole_asked = 1 \
         AND NOT EXISTS (SELECT 1 FROM local_tracks t \
           INDEXED BY idx_local_tracks_album_availability \
           WHERE t.local_album_id = ?1 AND t.availability = 'indexed' \
           AND NOT EXISTS (SELECT 1 FROM library_user_track_marks m \
             WHERE m.user_id = p.user_id AND m.local_track_id = t.id \
             AND (m.state <> 'asked' OR " + (crate::restricted_account!("u")) + ")))";
    /// Whole-mode users whose single-track `removed` marks now cover every
    /// remaining indexed track on album `?1` while their album row is not yet
    /// `removed`.
    pub(super) EMPTIED_WHOLE_USERS = "SELECT m.user_id, MAX(m.changed_at) AS changed_at \
         FROM local_tracks t INDEXED BY idx_local_tracks_album_availability \
         JOIN library_user_track_marks m ON m.local_track_id = t.id \
         JOIN auth_users u ON u.id = m.user_id AND u.library_mode = 'whole' \
         LEFT JOIN library_user_albums a \
           ON a.user_id = m.user_id AND a.local_album_id = ?1 \
         WHERE t.local_album_id = ?1 AND t.availability = 'indexed' \
           AND m.state = 'removed' AND m.by_album = 0 \
           AND COALESCE(a.state, '') <> 'removed' \
           AND NOT EXISTS (SELECT 1 FROM local_tracks lt \
             INDEXED BY idx_local_tracks_album_availability \
             WHERE lt.local_album_id = ?1 AND lt.availability = 'indexed' \
             AND NOT EXISTS (SELECT 1 FROM library_user_track_marks lm \
               WHERE lm.user_id = m.user_id AND lm.local_track_id = lt.id \
               AND lm.state = 'removed')) \
         GROUP BY m.user_id";
    /// A person has nothing any more of album `?1` they had a part of: every
    /// song of that part left it. Three steps, the part's row last.
    pub(super) EMPTIED_TO_REMOVED = "UPDATE library_user_albums AS m \
         SET state = 'removed', changed_at = p.removed_at \
         FROM library_user_partial_albums p WHERE m.local_album_id = ?1 \
         AND p.user_id = m.user_id AND p.local_album_id = ?1 AND p.removed_at > 0 \
         AND m.user_id IN (" + EMPTIED_PARTS + ")";
    pub(super) DROP_EMPTIED_ALBUMS = "DELETE FROM library_user_albums \
         WHERE local_album_id = ?1 AND state <> 'removed' AND user_id IN (" + EMPTIED_PARTS + ")";
    pub(super) DROP_EMPTIED_PARTS = "DELETE FROM library_user_partial_albums \
         WHERE local_album_id = ?1 AND user_id IN (" + EMPTIED_PARTS + ") RETURNING user_id";
    fragment EMPTIED_PARTS = "SELECT p.user_id FROM library_user_partial_albums p \
         JOIN auth_users u ON u.id = p.user_id AND u.library_mode = 'own' \
         WHERE p.local_album_id = ?1 AND p.whole_asked = 0 \
         AND NOT EXISTS (SELECT 1 FROM local_tracks t WHERE t.local_album_id = ?1 \
         AND +t.availability = 'indexed' \
         AND NOT EXISTS (SELECT 1 FROM library_user_track_marks m \
         WHERE m.user_id = p.user_id AND m.local_track_id = t.id \
         AND (m.state <> 'asked' OR " + (crate::restricted_account!("u")) + ")))";
    /// The songs `?1` (a JSON list) the server knows, each with its album.
    pub(super) SONG_ALBUMS = "SELECT t.local_album_id, t.id FROM json_each(?1) j \
         JOIN local_tracks t ON t.id = j.value ORDER BY t.local_album_id, t.id";
    pub(super) ALBUM_SONGS = "SELECT id FROM local_tracks \
         WHERE local_album_id = ?1 AND +availability = 'indexed' ORDER BY id";
    /// Whether someone other than `?1` holds or has a pending ask on one of
    /// songs `?2` (a JSON list): an `added`/`asked` album row, a partial-album
    /// row, or a pending song ask, applying the same track-mark visibility
    /// rules as `view_sees_track` (`removed` hides; `absent` hides only for
    /// own-mode users without `whole_asked = 1`). Untouched whole-library rows
    /// with no explicit album/partial/ask row do not block removal.
    pub(super) OTHERS_HAVE = "SELECT EXISTS (SELECT 1 FROM json_each(?2) j \
         CROSS JOIN local_tracks t ON t.id = j.value \
         JOIN library_user_albums m ON m.local_album_id = t.local_album_id \
           AND m.state IN ('added', 'asked') \
         JOIN auth_users u ON u.id = m.user_id \
         LEFT JOIN library_user_partial_albums p \
           ON p.user_id = m.user_id AND p.local_album_id = t.local_album_id \
         LEFT JOIN library_user_track_marks k \
           ON k.user_id = m.user_id AND k.local_track_id = t.id \
         WHERE m.user_id <> ?1 \
           AND (k.state IS NULL OR k.state = 'asked' \
             OR (k.state = 'absent' \
               AND (u.library_mode = 'whole' OR COALESCE(p.whole_asked, 0) = 1)))) \
         OR EXISTS (SELECT 1 FROM json_each(?2) j \
         CROSS JOIN local_tracks t ON t.id = j.value \
         JOIN library_user_partial_albums p ON p.local_album_id = t.local_album_id \
         JOIN auth_users u ON u.id = p.user_id \
         LEFT JOIN library_user_albums m \
           ON m.user_id = p.user_id AND m.local_album_id = t.local_album_id \
         LEFT JOIN library_user_track_marks k \
           ON k.user_id = p.user_id AND k.local_track_id = t.id \
         WHERE p.user_id <> ?1 AND COALESCE(m.state, 'added') <> 'removed' \
           AND (k.state IS NULL OR k.state = 'asked' \
             OR (k.state = 'absent' \
               AND (u.library_mode = 'whole' OR p.whole_asked = 1)))) \
         OR EXISTS (SELECT 1 FROM json_each(?2) j \
         JOIN library_user_track_marks k ON k.local_track_id = j.value \
         WHERE k.user_id <> ?1 AND k.state = 'asked')";
    /// The songs of album `?2` person `?1` took out (`?3` = 1), or those they
    /// have no mark against (`?3` = 0).
    pub(super) SONGS_MARKED = "SELECT t.id FROM local_tracks t \
         LEFT JOIN library_user_track_marks m ON m.user_id = ?1 AND m.local_track_id = t.id \
         WHERE t.local_album_id = ?2 AND CASE ?3 WHEN 1 THEN COALESCE(m.state = 'removed', 0) \
         ELSE m.state IS NULL END ORDER BY t.id";
    /// Whether album `?1` still has a streamable song.
    pub(super) HAS_SONGS = "SELECT EXISTS (SELECT 1 FROM local_tracks \
         WHERE local_album_id = ?1 AND availability = 'indexed')";
    /// The songs that changed album since the libraries last followed.
    pub(super) MOVED_SONGS = "SELECT v.from_album_id, t.local_album_id AS to_album_id, t.id \
         FROM library_track_moves v CROSS JOIN local_tracks t ON t.id = v.local_track_id \
         ORDER BY v.from_album_id, t.local_album_id, t.id";
    pub(super) row MovedSong for [MOVED_SONGS] {
        from_album_id: String,
        to_album_id: String,
        id: String,
    }
    /// They have been followed.
    pub(super) FORGET_MOVES = "DELETE FROM library_track_moves";
    /// How many of albums `?2` (a JSON list) person `?1` has in part.
    pub(super) COUNT_PARTIALS = "SELECT COUNT(*) FROM library_user_partial_albums \
         WHERE user_id = ?1 AND local_album_id IN (SELECT value FROM json_each(?2))";
    /// Whether person `?1` has no mark on one of songs `?2` (a JSON list); a
    /// whole library (`?3` is 1) sees one its part lacks.
    pub(super) ANY_UNMARKED = "SELECT EXISTS (SELECT 1 FROM json_each(?2) j \
         WHERE NOT EXISTS (SELECT 1 FROM library_user_track_marks m \
         WHERE m.user_id = ?1 AND m.local_track_id = j.value \
         AND NOT (m.state = 'absent' AND ?3)))";
    /// Which of albums `?2` (a JSON list) person `?1`'s library shows: a
    /// whole library (`?3` is 1) also the ones it has no row for.
    pub(super) SHOWN = "SELECT DISTINCT j.value FROM json_each(?2) j \
         LEFT JOIN library_user_albums m ON m.user_id = ?1 AND m.local_album_id = j.value \
         WHERE COALESCE(m.state <> 'removed', ?3)";
    /// Songs on album `?1` marked by taking another album out are marked on
    /// their own account, for person `?2` or everyone (NULL), where the album
    /// shows whole: only the marks of an album taken out are its own.
    pub(super) MARKS_STAND_ALONE = "UPDATE library_user_track_marks AS m SET by_album = 0 \
         WHERE m.by_album = 1 AND (?2 IS NULL OR m.user_id = ?2) AND m.local_track_id IN \
           (SELECT t.id FROM local_tracks t WHERE t.local_album_id = ?1) \
         AND NOT EXISTS (SELECT 1 FROM library_user_albums r WHERE r.user_id = m.user_id \
           AND r.local_album_id = ?1 AND r.state = 'removed') \
         AND NOT EXISTS (SELECT 1 FROM library_user_partial_albums p \
           WHERE p.user_id = m.user_id AND p.local_album_id = ?1)";
    /// Song `?1` has been.
    pub(super) FORGET_MOVED_SONG = "DELETE FROM library_track_moves WHERE local_track_id = ?1";
    /// Songs `?2` (a JSON list) are on an album person `?1` has whole.
    pub(super) UNMARK_ABSENT = "DELETE FROM library_user_track_marks WHERE user_id = ?1 \
         AND state = 'absent' AND local_track_id IN (SELECT value FROM json_each(?2))";
    /// Everyone with a row for album `?1` or `?2`.
    pub(super) PEOPLE_ON = "SELECT user_id FROM library_user_albums WHERE local_album_id = ?1 \
         UNION SELECT user_id FROM library_user_albums WHERE local_album_id = ?2";
    /// Songs on album `?3` that are the same song as one person `?1` has
    /// unmarked on album `?2`.
    pub(super) SAME_SONGS = "SELECT DISTINCT c.id FROM local_tracks t \
         LEFT JOIN local_track_external_identities i ON i.local_track_id = t.id \
         AND i.provider = 'musicbrainz' \
         JOIN local_tracks c ON c.local_album_id = ?3 \
         LEFT JOIN local_track_external_identities ci ON ci.local_track_id = c.id \
         AND ci.provider = 'musicbrainz' \
         WHERE t.local_album_id = ?2 " + (same_song!("ci", "c", "i", "t")) + " \
         AND NOT EXISTS (SELECT 1 FROM library_user_track_marks m \
         WHERE m.user_id = ?1 AND m.local_track_id = t.id)";
    /// Rows gone from album of track `?1` that were the same song as it and
    /// that someone has a mark for, or has only part of the album of.
    pub(super) GONE_SAME_SONGS = "SELECT o.id FROM local_tracks n \
         LEFT JOIN local_track_external_identities i ON i.local_track_id = n.id \
         AND i.provider = 'musicbrainz' \
         JOIN local_tracks o ON o.local_album_id = n.local_album_id AND o.id <> n.id \
         AND o.availability <> 'indexed' \
         LEFT JOIN local_track_external_identities ci ON ci.local_track_id = o.id \
         AND ci.provider = 'musicbrainz' \
         WHERE n.id = ?1 " + (same_song!("ci", "o", "i", "n")) + " \
         AND (EXISTS (SELECT 1 FROM library_user_track_marks m WHERE m.local_track_id = o.id) \
         OR EXISTS (SELECT 1 FROM library_user_partial_albums p \
         WHERE p.local_album_id = n.local_album_id)) ORDER BY o.id";
    /// Everyone's marks on tracks `?1` and `?2`.
    pub(super) MARKS_ON = "SELECT user_id, local_track_id, state, changed_at, by_album, \
         kept_copy, moved_to FROM library_user_track_marks WHERE local_track_id IN (?1, ?2) \
         ORDER BY user_id";
    pub(super) row MarkRow for [MARKS_ON] {
        user_id: String,
        local_track_id: String,
        state: MarkState,
        changed_at: i64,
        by_album: bool,
        kept_copy: Option<String>,
        moved_to: Option<String>,
    }
    /// Person `?1`'s mark on track `?2`, whatever it was.
    pub(super) SET_MARK = "INSERT INTO library_user_track_marks (user_id, local_track_id, state, \
         changed_at, by_album, kept_copy, moved_to) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT (user_id, local_track_id) DO UPDATE SET state = excluded.state, \
         changed_at = excluded.changed_at, by_album = excluded.by_album, \
         kept_copy = excluded.kept_copy, moved_to = excluded.moved_to";
    /// Person `?1` has no mark on track `?2`.
    pub(super) DROP_MARK = "DELETE FROM library_user_track_marks \
         WHERE user_id = ?1 AND local_track_id = ?2";
    /// Track `?1` of album `?3` was continued into `?2`: whoever has only
    /// part of the album has the new row, and the old one no longer counts.
    pub(super) RETIRE_MARK = "INSERT INTO library_user_track_marks (user_id, local_track_id, \
         state, changed_at, moved_to) SELECT p.user_id, ?1, 'absent', 0, ?2 \
         FROM library_user_partial_albums p WHERE p.local_album_id = ?3 ON CONFLICT DO NOTHING";
    /// A kept copy `?1` was continued into `?2`.
    pub(super) KEPT_COPY_MOVED = "UPDATE library_user_track_marks SET kept_copy = ?2 \
         WHERE kept_copy = ?1";
    /// The album of track `?1`.
    pub(super) ALBUM_OF_SONG = "SELECT local_album_id FROM local_tracks WHERE id = ?1";
    /// Whether track `?2` is streamable and person `?1` has no mark on it.
    pub(super) STILL_SEEN = "SELECT EXISTS (SELECT 1 FROM local_tracks t WHERE t.id = ?2 \
         AND t.availability = 'indexed' AND NOT EXISTS (SELECT 1 FROM library_user_track_marks m \
         WHERE m.user_id = ?1 AND m.local_track_id = t.id))";
    /// The head of person `:view_user`'s library: whether they do not see
    /// every song of the albums it shows (`marks`), how many albums they
    /// removed, how many are their own, and their monotonic change revision
    /// (no row before their first holding). Read from the trigger-kept
    /// `library_user_stats` table by primary key so a list read with it
    /// agrees on one snapshot in O(1). The revision advances on every
    /// non-no-op holding mutation, and a memo keyed by it also keys
    /// `catalog_revision`. `marks` says whether any song has a mark of theirs.
    pub HEAD = "SELECT s.removed_rows AS removed, \
         s.added_rows + CASE WHEN :view_open = 1 THEN s.asked_rows ELSE 0 END AS members, \
         s.revision AS stamp, \
         (EXISTS (SELECT 1 FROM library_user_partial_albums p WHERE p.user_id = s.user_id) \
         OR EXISTS (SELECT 1 FROM library_user_track_marks hm WHERE hm.user_id = s.user_id \
         AND hm.by_album = 0 AND " + (mark_hides!("hm")) + ")) AS marks \
         FROM library_user_stats s WHERE s.user_id = :view_user";
    pub row Head for [HEAD] {
        removed: i64,
        members: i64,
        stamp: i64,
        marks: bool,
    }
    /// Whether any account currently holds or asks for indexed track `t`
    /// (`local_tracks` alias `t`). Covers untouched `whole`-mode accounts
    /// (every track not explicitly removed) and `own`-mode accounts (`added`,
    /// `asked`, partial `whole_asked`, or single-track `asked`).
    fragment ANYONE_HOLDS_TRACK = "EXISTS ( \
        SELECT 1 FROM auth_users u \
        LEFT JOIN library_user_albums m \
          ON m.user_id = u.id AND m.local_album_id = t.local_album_id \
        LEFT JOIN library_user_partial_albums p \
          ON p.user_id = u.id AND p.local_album_id = t.local_album_id \
        LEFT JOIN library_user_track_marks k \
          ON k.user_id = u.id AND k.local_track_id = t.id \
        WHERE CASE u.library_mode \
          WHEN 'whole' THEN \
            COALESCE(m.state, '') <> 'removed' \
            AND COALESCE(k.state, '') <> 'removed' \
          ELSE \
            k.state = 'asked' \
            OR ( \
              (m.state IN ('added', 'asked') \
                OR (p.local_album_id IS NOT NULL AND COALESCE(m.state, 'added') <> 'removed')) \
              AND (k.state IS NULL OR k.state = 'asked' \
                OR (k.state = 'absent' AND COALESCE(p.whole_asked, 0) = 1)) \
            ) \
        END \
    )";
    /// Indexed tracks explicitly removed by at least one account that nobody
    /// currently holds or asks for, with the newest removal timestamp (ms).
    /// Drives from covering partial index `idx_library_user_track_marks_removed`
    /// in `local_track_id` order with zero `TEMP B-TREE`. Run on `read_long`.
    pub(super) TAKEN_OUT_BY_ALL = "SELECT r.local_track_id, MAX(r.changed_at) AS removed_at \
        FROM library_user_track_marks r \
        INDEXED BY idx_library_user_track_marks_removed \
        CROSS JOIN local_tracks t ON t.id = r.local_track_id AND +t.availability = 'indexed' \
        WHERE r.state = 'removed' \
        GROUP BY r.local_track_id \
        HAVING NOT (" + ANYONE_HOLDS_TRACK + ") \
        ORDER BY r.local_track_id";
    /// Subset of track ids `?1` (JSON array) that are still indexed, explicitly
    /// removed by at least one account, and held or asked for by nobody, with
    /// the newest removal timestamp (ms).
    pub(super) UNHELD_AMONG = "SELECT t.id AS local_track_id, MAX(r.changed_at) AS removed_at \
        FROM json_each(?1) j \
        CROSS JOIN local_tracks t ON t.id = j.value AND +t.availability = 'indexed' \
        JOIN library_user_track_marks r \
          INDEXED BY idx_library_user_track_marks_removed \
          ON r.local_track_id = t.id AND r.state = 'removed' \
        GROUP BY t.id \
        HAVING NOT (" + ANYONE_HOLDS_TRACK + ") \
        ORDER BY t.id";
    pub(super) row UnheldTrack for [TAKEN_OUT_BY_ALL, UNHELD_AMONG] {
        local_track_id: String,
        removed_at: i64,
    }
    /// Whether any account (including untouched `whole`-mode accounts) holds
    /// or asks for any track in `?1` (JSON array). Atomic commit guard for
    /// `HolderCheck::AnyHolder`.
    pub(super) ANYONE_HOLDS_AMONG = "SELECT EXISTS ( \
        SELECT 1 FROM json_each(?1) j \
        CROSS JOIN local_tracks t ON t.id = j.value \
        WHERE " + ANYONE_HOLDS_TRACK + " \
    )";
}
