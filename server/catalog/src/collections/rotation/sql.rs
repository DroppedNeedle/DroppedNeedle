//! The statements of the lists on rotation: one read per idea, each
//! answering the ids of its songs in the list's order with how many songs
//! match in all, then the rows the refresh and the routes keep.
//!
//! A shuffled idea's read binds the seed's three numbers first, as the
//! player's shuffle key reads them; the person follows. Each idea keeps the
//! songs of the person's library ([`MineRule`] on the song's album, in its
//! `KEPT` slot after the live test).

use droppedneedle_kernel::db::time::Millis;

use super::RotationIdea;
use crate::local::sql::{LIVE_TRACK, PLAYER_SHUFFLE_KEY, PLAYS};
use crate::local::view::sql::MineRule;

droppedneedle_kernel::sql! {
    /// Where an idea keeps the songs of the person's library: after the
    /// song's live test. Not SQL, so a text left with it never prepares.
    fragment KEPT = "{kept}";
    /// The person `?4` played track `t`, or marked it played.
    fragment PLAYED = "(EXISTS (SELECT 1 FROM " + PLAYS + " WHERE h.user_id = ?4 \
         AND h.local_track_id = t.id) OR EXISTS (SELECT 1 FROM catalog_user_play_marks m \
         WHERE m.user_id = ?4 AND m.local_track_id = t.id AND m.marked_played_at IS NOT NULL))";
    /// The person `?4` played track `t` at `?5` or later.
    fragment PLAYED_SINCE = "EXISTS (SELECT 1 FROM " + PLAYS + " WHERE h.user_id = ?4 \
         AND h.local_track_id = t.id AND h.played_at >= ?5)";
    /// A song's id and how many songs match in all.
    fragment PICKED = "SELECT t.id AS id, COUNT(*) OVER () AS matches FROM local_tracks t ";
    /// The week's shuffle, then the track's own key.
    fragment SHUFFLED = " ORDER BY " + PLAYER_SHUFFLE_KEY + ", t.search_key";
    /// Opens a [`SHUFFLED`] order that puts first the songs by the library
    /// artists of a JSON list of ids (the person's taste, `[]` when they
    /// turned it off); the idea names that list's bind, then
    /// [`TASTE_SHUFFLED_END`]. Those songs are read once, from the artists,
    /// so a long taste costs one index search per artist, not one per song.
    fragment TASTE_SHUFFLED = " ORDER BY t.id IN (SELECT ta.local_track_id \
         FROM local_track_artists ta WHERE ta.local_artist_id IN (SELECT value FROM json_each(";
    /// Ends [`TASTE_SHUFFLED`].
    fragment TASTE_SHUFFLED_END = "))) DESC, " + PLAYER_SHUFFLE_KEY + ", t.search_key";
    /// [`PICKED`] keeping one copy of each verified recording, the first in
    /// the week's shuffle (the bare columns come from the row `MIN`
    /// picks). Ends with [`ONCE_SHUFFLED`].
    fragment PICKED_ONCE = "SELECT id, COUNT(*) OVER () AS matches FROM (SELECT t.id AS id, \
         t.search_key AS search_key, MIN(" + PLAYER_SHUFFLE_KEY + ") AS shuffle \
         FROM local_tracks t LEFT JOIN library_track_recordings rec ON rec.local_track_id = t.id ";
    /// One group per verified recording, then [`SHUFFLED`]'s order.
    fragment ONCE_SHUFFLED = " GROUP BY COALESCE(rec.recording_mbid, t.id)) \
         ORDER BY shuffle, search_key";

    /// The newest songs in the library. Binds: the limit.
    fragment ADDED_RECENTLY_TEXT = PICKED + "WHERE " + LIVE_TRACK + KEPT
        + " ORDER BY t.imported_at DESC, t.id DESC LIMIT ?1";
    family ADDED_RECENTLY = added_recently;
    /// The songs person `?1` played twice or more since `?2`, most played
    /// first, then the latest played. Binds: the person, the time, the
    /// limit.
    fragment ON_REPEAT_TEXT = "SELECT t.id AS id, COUNT(*) OVER () AS matches FROM \
         (SELECT h.local_track_id AS track_id, COUNT(*) AS plays, MAX(h.played_at) AS last_at \
         FROM " + PLAYS + " WHERE h.user_id = ?1 AND h.local_track_id IS NOT NULL \
         AND h.played_at >= ?2 GROUP BY h.local_track_id HAVING COUNT(*) >= 2) p \
         CROSS JOIN local_tracks t ON t.id = p.track_id WHERE " + LIVE_TRACK + KEPT
        + " ORDER BY p.plays DESC, p.last_at DESC, t.id LIMIT ?3";
    family ON_REPEAT = on_repeat;
    /// The songs person `?1` played from `?2` up to `?3`, most played then
    /// first: A year ago, and Needle Drop from the year's start. Binds: the
    /// person, the two times, the limit.
    fragment A_YEAR_AGO_TEXT = "SELECT t.id AS id, COUNT(*) OVER () AS matches FROM \
         (SELECT h.local_track_id AS track_id, COUNT(*) AS plays, MAX(h.played_at) AS last_at \
         FROM " + PLAYS + " WHERE h.user_id = ?1 AND h.local_track_id IS NOT NULL \
         AND h.played_at >= ?2 AND h.played_at < ?3 GROUP BY h.local_track_id) p \
         CROSS JOIN local_tracks t ON t.id = p.track_id WHERE " + LIVE_TRACK + KEPT
        + " ORDER BY p.plays DESC, p.last_at DESC, t.id LIMIT ?4";
    family A_YEAR_AGO = a_year_ago;
    /// The songs person `?4` rated four or more or hearted, alone or by
    /// their album, that they have not played since `?5`, one copy of each
    /// recording. Binds: the seed, the person, the time, the limit.
    fragment FORGOTTEN_FAVOURITES_TEXT = PICKED_ONCE + "WHERE t.id IN (SELECT r.item_id \
         FROM catalog_user_ratings r WHERE r.user_id = ?4 AND r.item_kind = 'track' \
         AND r.rating >= 4 UNION SELECT f.item_id FROM catalog_user_favorites f \
         WHERE f.user_id = ?4 AND f.item_kind = 'track' UNION SELECT ft.id \
         FROM catalog_user_favorites f CROSS JOIN local_tracks ft ON ft.local_album_id = f.item_id \
         WHERE f.user_id = ?4 AND f.item_kind = 'album') AND " + LIVE_TRACK + KEPT
        + " AND NOT " + PLAYED_SINCE + ONCE_SHUFFLED + " LIMIT ?6";
    family FORGOTTEN_FAVOURITES = forgotten_favourites;
    /// The songs person `?4` never played on the 20 albums they played
    /// most, reached from those albums by key: the unary plus keeps the
    /// planner off the indexes led by `availability`, which walk every
    /// track. Binds: the seed, the person, the limit.
    fragment DEEP_CUTS_TEXT = "SELECT t.id AS id, COUNT(*) OVER () AS matches FROM \
         (SELECT a.local_album_id AS album_id FROM library_user_album_plays a \
         WHERE a.user_id = ?4 ORDER BY a.plays DESC, a.local_album_id LIMIT 20) top \
         CROSS JOIN local_tracks t ON t.local_album_id = top.album_id \
         WHERE +t.availability = 'indexed'" + KEPT + " AND NOT EXISTS (SELECT 1 FROM local_albums ra \
         WHERE ra.id = t.local_album_id AND +ra.retired_into_album_id IS NOT NULL) \
         AND NOT " + PLAYED + SHUFFLED + " LIMIT ?5";
    family DEEP_CUTS = deep_cuts;
    /// The songs person `?4` rated five, one copy of each recording.
    /// Binds: the seed, the person, the limit.
    fragment FIVE_STARS_TEXT = PICKED_ONCE + "WHERE t.id IN (SELECT r.item_id \
         FROM catalog_user_ratings r WHERE r.user_id = ?4 AND r.item_kind = 'track' \
         AND r.rating = 5) AND " + LIVE_TRACK + KEPT + ONCE_SHUFFLED + " LIMIT ?5";
    family FIVE_STARS = five_stars;
    /// The songs person `?4` never played and never marked played, their
    /// taste first. Binds: the seed, the person, the limit, the taste.
    fragment NEVER_PLAYED_TEXT = PICKED + "WHERE " + LIVE_TRACK + KEPT + " AND NOT " + PLAYED
        + TASTE_SHUFFLED + "?6" + TASTE_SHUFFLED_END + " LIMIT ?5";
    family NEVER_PLAYED = never_played;
    /// The songs by artists person `?4` follows that they have not played
    /// since `?5`. Binds: the seed, the person, the time, the limit.
    fragment FOLLOWED_ARTISTS_TEXT = PICKED + "WHERE t.id IN (SELECT ta.local_track_id \
         FROM acquire_followed_artists f CROSS JOIN local_artist_external_identities le \
         ON lower(le.provider_artist_id) = f.artist_mbid_lower AND +le.provider = 'musicbrainz' \
         CROSS JOIN local_track_artists ta ON ta.local_artist_id = le.local_artist_id \
         WHERE f.user_id = ?4) AND " + LIVE_TRACK + KEPT + " AND NOT " + PLAYED_SINCE
        + SHUFFLED + " LIMIT ?6";
    family FOLLOWED_ARTISTS = followed_artists;
    /// FLAC, WAV and ALAC songs, the person's taste first: an MP4 file is
    /// ALAC when the scan read a bit depth. Binds: the seed, the limit, the
    /// taste.
    fragment LOSSLESS_TEXT = PICKED + "WHERE " + LIVE_TRACK + KEPT
        + " AND (t.file_format IN ('flac', 'wav') OR (t.file_format = 'm4a' \
         AND t.bit_depth IS NOT NULL))" + TASTE_SHUFFLED + "?5" + TASTE_SHUFFLED_END + " LIMIT ?4";
    family LOSSLESS = lossless;
    /// The songs of seven minutes or more, the person's taste first.
    /// Binds: the seed, the limit, the taste.
    fragment LONG_ONES_TEXT = PICKED + "WHERE " + LIVE_TRACK + KEPT + " AND t.duration_seconds >= 420"
        + TASTE_SHUFFLED + "?5" + TASTE_SHUFFLED_END + " LIMIT ?4";
    family LONG_ONES = long_ones;
    /// The songs of the decade starting `?4`, the person's taste first.
    /// Binds: the seed, the decade, the limit, the taste.
    fragment DECADE_TEXT = PICKED + "WHERE " + LIVE_TRACK + KEPT + " AND t.year >= ?4 AND t.year < ?4 + 10"
        + TASTE_SHUFFLED + "?6" + TASTE_SHUFFLED_END + " LIMIT ?5";
    family DECADE = decade;
    /// A song an idea picked, and how many match in all.
    pub(crate) row Picked for family [added_recently, on_repeat, a_year_ago,
        forgotten_favourites, deep_cuts, five_stars, never_played, followed_artists, lossless,
        long_ones, decade] {
        id: String,
        matches: i64,
    }
    /// How many songs each decade of the library holds, oldest first.
    fragment DECADE_SONGS_TEXT = "SELECT (t.year / 10) * 10 AS decade, COUNT(*) AS songs \
         FROM local_tracks t WHERE " + LIVE_TRACK + KEPT + " AND t.year BETWEEN 1000 AND 2999 \
         GROUP BY 1 ORDER BY 1";
    family DECADE_SONGS = decade_songs;
    /// A decade and its songs.
    pub(crate) row DecadeSongs for family [decade_songs] {
        decade: i64,
        songs: i64,
    }

    /// Person `?1`'s rows, one an idea looked at.
    pub(crate) LISTS = "SELECT idea, decade, playlist_id, pinned, match_count, last_live_at, \
         checked_at FROM catalog_rotation_lists WHERE user_id = ?1";
    /// One idea's row.
    pub(crate) row ListRow for [LISTS] {
        idea: RotationIdea,
        decade: Option<i64>,
        playlist_id: Option<String>,
        pinned: bool,
        match_count: i64,
        last_live_at: Option<Millis>,
        checked_at: Option<Millis>,
    }
    /// Whether person `?1` still has an account.
    pub(crate) ACCOUNT = "SELECT EXISTS (SELECT 1 FROM auth_users WHERE id = ?1)";
    /// Whether person `?1` turned lists on rotation on, and whether they
    /// follow their taste; no row is both.
    pub(crate) PREFS = "SELECT enabled, follow_taste FROM catalog_rotation_prefs WHERE user_id = ?1";
    /// The library files of playlist `?1`'s entries, in order.
    pub(crate) ENTRY_FILES = "SELECT library_file_id FROM catalog_playlist_tracks \
         WHERE playlist_id = ?1 ORDER BY position";
    /// The idea of person `?1`'s playlist `?2`, when it is a list on
    /// rotation.
    pub(crate) IDEA_OF = "SELECT idea FROM catalog_rotation_lists \
         WHERE user_id = ?1 AND playlist_id = ?2";
    /// The people among the JSON list `?1` with lists on rotation on whose
    /// rows were not all looked at since `?2`: the ones a refresh is due.
    pub(crate) DUE = "SELECT s.value FROM json_each(?1) s \
         WHERE COALESCE((SELECT p.enabled FROM catalog_rotation_prefs p \
         WHERE p.user_id = s.value), 1) = 1 \
         AND COALESCE((SELECT MIN(COALESCE(l.checked_at, 0)) FROM catalog_rotation_lists l \
         WHERE l.user_id = s.value), 0) < ?2";

    /// Person `?1`'s idea `?2` looked at `?5`: `?4` songs, showing decade
    /// `?3` when given (else the one it showed last).
    pub(crate) LOOKED = "INSERT INTO catalog_rotation_lists \
         (user_id, idea, decade, match_count, checked_at) VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT (user_id, idea) DO UPDATE SET \
         decade = COALESCE(excluded.decade, decade), match_count = excluded.match_count, \
         checked_at = excluded.checked_at";
    /// The playlist person `?1`'s idea `?2` fills now.
    pub(crate) LIVE_PLAYLIST = "SELECT playlist_id FROM catalog_rotation_lists \
         WHERE user_id = ?1 AND idea = ?2";
    /// Person `?1`'s idea `?2` goes live at `?4` in playlist `?3`, unless it
    /// is live already.
    pub(crate) GO_LIVE = "UPDATE catalog_rotation_lists SET playlist_id = ?3, last_live_at = ?4, \
         pinned = 0 WHERE user_id = ?1 AND idea = ?2 AND playlist_id IS NULL";
    /// Person `?1`'s idea `?2` is still live at `?3`.
    pub(crate) STAY_LIVE = "UPDATE catalog_rotation_lists SET last_live_at = ?3 \
         WHERE user_id = ?1 AND idea = ?2 AND playlist_id IS NOT NULL";
    /// Delete person `?1`'s list on rotation `?2`.
    pub(crate) DROP_LIST = "DELETE FROM catalog_playlists WHERE id = ?2 AND user_id = ?1 \
         AND EXISTS (SELECT 1 FROM catalog_rotation_lists l \
         WHERE l.playlist_id = ?2 AND l.user_id = ?1)";
    /// Person `?1`'s idea `?2` is no longer live.
    pub(crate) GO_OUT = "UPDATE catalog_rotation_lists SET playlist_id = NULL, pinned = 0 \
         WHERE user_id = ?1 AND idea = ?2";
    /// Turn person `?1`'s lists on rotation on (`?2`) or off at `?3`.
    pub(crate) SET_ENABLED = "INSERT INTO catalog_rotation_prefs (user_id, enabled, updated_at) \
         VALUES (?1, ?2, ?3) ON CONFLICT (user_id) DO UPDATE SET \
         enabled = excluded.enabled, updated_at = excluded.updated_at";
    /// Person `?1`'s lists follow their taste (`?2`) or not, from `?3`.
    pub(crate) SET_FOLLOW_TASTE = "INSERT INTO catalog_rotation_prefs \
         (user_id, enabled, follow_taste, updated_at) VALUES (?1, 1, ?2, ?3) \
         ON CONFLICT (user_id) DO UPDATE SET \
         follow_taste = excluded.follow_taste, updated_at = excluded.updated_at";
    /// Delete every list on rotation of person `?1`.
    pub(crate) DROP_ALL = "DELETE FROM catalog_playlists WHERE user_id = ?1 \
         AND id IN (SELECT playlist_id FROM catalog_rotation_lists WHERE user_id = ?1)";
    /// Person `?1` has no list live, none kept, and nothing looked at, so a
    /// refresh picks again at once.
    pub(crate) RESET_ALL = "UPDATE catalog_rotation_lists SET playlist_id = NULL, pinned = 0, \
         checked_at = NULL WHERE user_id = ?1";
    /// Keep person `?1`'s list on rotation `?2` on past Monday (`?3`), or
    /// let it go.
    pub(crate) PIN = "UPDATE catalog_rotation_lists SET pinned = ?3 \
         WHERE user_id = ?1 AND playlist_id = ?2";
}

/// `text` keeping the songs of the albums `rule` keeps, in its [`KEPT`]
/// slot.
fn kept(text: &str, rule: MineRule) -> String {
    rule.text(text.replacen(KEPT, &rule.on_track("t"), 1))
}

/// `ADDED_RECENTLY`.
pub(crate) fn added_recently(rule: MineRule) -> String {
    kept(ADDED_RECENTLY_TEXT, rule)
}

/// `ON_REPEAT`.
pub(crate) fn on_repeat(rule: MineRule) -> String {
    kept(ON_REPEAT_TEXT, rule)
}

/// `A_YEAR_AGO`.
pub(crate) fn a_year_ago(rule: MineRule) -> String {
    kept(A_YEAR_AGO_TEXT, rule)
}

/// `FORGOTTEN_FAVOURITES`.
pub fn forgotten_favourites(rule: MineRule) -> String {
    kept(FORGOTTEN_FAVOURITES_TEXT, rule)
}

/// `DEEP_CUTS`.
pub(crate) fn deep_cuts(rule: MineRule) -> String {
    kept(DEEP_CUTS_TEXT, rule)
}

/// `FIVE_STARS`.
pub fn five_stars(rule: MineRule) -> String {
    kept(FIVE_STARS_TEXT, rule)
}

/// `NEVER_PLAYED`.
pub(crate) fn never_played(rule: MineRule) -> String {
    kept(NEVER_PLAYED_TEXT, rule)
}

/// `FOLLOWED_ARTISTS`.
pub(crate) fn followed_artists(rule: MineRule) -> String {
    kept(FOLLOWED_ARTISTS_TEXT, rule)
}

/// `LOSSLESS`.
pub(crate) fn lossless(rule: MineRule) -> String {
    kept(LOSSLESS_TEXT, rule)
}

/// `LONG_ONES`.
pub(crate) fn long_ones(rule: MineRule) -> String {
    kept(LONG_ONES_TEXT, rule)
}

/// `DECADE`.
pub(crate) fn decade(rule: MineRule) -> String {
    kept(DECADE_TEXT, rule)
}

/// `DECADE_SONGS`.
pub(crate) fn decade_songs(rule: MineRule) -> String {
    kept(DECADE_SONGS_TEXT, rule)
}
