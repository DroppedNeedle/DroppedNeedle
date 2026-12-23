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

// `sql!` joins one token per part, so a part built by a macro is written
// in parentheses.
#![allow(unused_parens)]

use droppedneedle_auth::LibraryMode;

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

/// Whether the person's library shows track `$track`'s album. Only that:
/// it says nothing of whether the track is live, which the caller's own
/// rule decides.
#[macro_export]
macro_rules! view_sees_track {
    ($track:literal) => {
        $crate::view_sees_album!($track, "local_album_id")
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

droppedneedle_kernel::sql_choice! {
    /// Which albums a library read keeps: every one, as everyone's read
    /// is, or the person's by the read rule.
    pub enum Keep {
        /// Every album: the read with no rule.
        Everything,
        /// The albums the person's library shows ([`view_sees_album!`]).
        Mine,
    }
}

droppedneedle_kernel::sql! {
    /// One account as work done for it reads it: its role, the name its
    /// requests show and its library setting.
    fragment ACCOUNT_COLUMNS = "id, role, COALESCE(username_display, username) AS name, \
         library_mode, adds_need_approval";
    /// One account by id.
    pub(super) ACCOUNT = "SELECT " + ACCOUNT_COLUMNS + " FROM auth_users WHERE id = ?1";
    /// One user's holding state on one album, by primary key.
    pub(super) USER_ALBUM_STATE = "SELECT state FROM library_user_albums \
         WHERE user_id = ?1 AND local_album_id = ?2";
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
    /// The albums of tracks `?3` (a JSON list) join person `?1`'s library
    /// as `?4` at `?2`, where they have no row: never over a removal.
    pub(super) ADD_TRACK_ALBUMS = "INSERT INTO library_user_albums (user_id, local_album_id, \
         state, changed_at) SELECT DISTINCT ?1, t.local_album_id, ?4, " + NEXT_STAMP + " \
         FROM local_tracks t WHERE t.id IN (SELECT value FROM json_each(?3)) \
         ON CONFLICT DO NOTHING";
    /// Copy the `added` and `asked` rows of album `?1` onto album `?2`, where
    /// the person has no row there, only a removal older than theirs, or, for
    /// an `added`, only an ask.
    pub(super) FOLLOW_ALBUM = "INSERT INTO library_user_albums (user_id, local_album_id, state, \
         changed_at) SELECT m.user_id, ?2, m.state, m.changed_at FROM library_user_albums m \
         WHERE m.local_album_id = ?1 AND m.state IN ('added', 'asked') \
         ON CONFLICT (user_id, local_album_id) DO UPDATE SET state = excluded.state, \
         changed_at = excluded.changed_at \
         WHERE (library_user_albums.state = 'removed' \
         AND library_user_albums.changed_at < excluded.changed_at) \
         OR (library_user_albums.state = 'asked' AND excluded.state = 'added')";
    /// Drop album `?1`'s asks: they moved onto the album that took its place.
    pub(super) DROP_ALBUM_ASKS = "DELETE FROM library_user_albums \
         WHERE local_album_id = ?1 AND state = 'asked'";
    /// Everyone who added album `?1` gains album `?2`, where they have no
    /// row there.
    pub(super) FOLLOW_MOVED_ALBUM = "INSERT INTO library_user_albums (user_id, local_album_id, \
         state, changed_at) SELECT m.user_id, ?2, 'added', m.changed_at \
         FROM library_user_albums m \
         WHERE m.local_album_id = ?1 AND m.state = 'added' \
         ON CONFLICT DO NOTHING";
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
    /// The head of person `:view_user`'s library: how many albums they
    /// removed, how many are their own, and their monotonic change revision
    /// (no row before their first holding). Read from the trigger-kept
    /// `library_user_stats` table by primary key so a list read with it
    /// agrees on one snapshot in O(1). The revision advances on every
    /// non-no-op holding mutation, and a memo keyed by it also keys
    /// `catalog_revision`.
    pub HEAD = "SELECT s.removed_rows AS removed, \
         s.added_rows + CASE WHEN :view_open = 1 THEN s.asked_rows ELSE 0 END AS members, \
         s.revision AS stamp \
         FROM library_user_stats s WHERE s.user_id = :view_user";
    pub row Head for [HEAD] {
        removed: i64,
        members: i64,
        stamp: i64,
    }
}
