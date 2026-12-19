//! What the engine reads from the person's library: the pool's gates
//! (the artists they know, the groups they hold, their albums per artist),
//! gaps, their own shelves, the tracks of the lists Discover keeps for their
//! apps, and what became of their set's picks.
//!
//! Each is a family over [`MineRule`]: its `Everything` text is the read as
//! it is for everyone, split where the rule goes into fragments kept as
//! they were written.

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_kernel::db::time::Millis;
use droppedneedle_library::owns_group;

use crate::discover::models::PickState;
use crate::local::sql::{musicbrainz, owned_album};
use crate::local::view::sql::MineRule;

droppedneedle_kernel::sql! {
    // -- the pool's gates ---------------------------------------------------------

    /// Every live library artist with a MusicBrainz id, by that id, up to the
    /// rule: whether or not the library holds an album of theirs (a guest on
    /// one song counts). Placeholder rows are left out by kind.
    fragment POOL_LIBRARY_ARTISTS_HEAD = "SELECT DISTINCT \
         lower(ai.provider_artist_id) FROM local_artist_external_identities ai \
         JOIN local_artists r ON r.id = ai.local_artist_id WHERE "
        + (musicbrainz!("ai"))
        + " AND r.retired_into_artist_id IS NULL \
         AND r.kind NOT IN ('various_artists', 'unknown')";
    /// The artists the library knows; a narrowed library knows the ones
    /// credited on an album it shows.
    family POOL_LIBRARY_ARTISTS = pool_library_artists;
    /// The release groups among the JSON list `?1` the library holds, up to
    /// the rule on the owning album `o`.
    fragment POOL_OWNED_AMONG_HEAD = "WITH asked(g) AS \
         (SELECT value FROM json_each(?1)) SELECT DISTINCT o.group_mbid FROM ("
        + (owns_group!("IN (SELECT g FROM asked)"))
        + ") o";
    /// The release groups among the JSON list `?1` the library holds.
    family POOL_OWNED_AMONG = pool_owned_among;
    /// How many albums the library holds of each artist in the JSON list
    /// `?1`, up to the rule on the album `ob`.
    fragment POOL_ALBUMS_OWNED_HEAD = "SELECT lower(ai.provider_artist_id) AS mbid, \
         COUNT(DISTINCT ob.id) AS albums FROM local_artist_external_identities ai \
         JOIN local_artists r ON r.id = ai.local_artist_id \
         JOIN local_album_artists oc ON oc.local_artist_id = r.id \
         JOIN local_albums ob ON ob.id = oc.local_album_id \
         WHERE lower(ai.provider_artist_id) IN (SELECT value FROM json_each(?1)) AND "
        + (musicbrainz!("ai"))
        + " AND r.retired_into_artist_id IS NULL AND "
        + (owned_album!("ob"));
    /// How many albums the library holds of each artist in the JSON list
    /// `?1`, one row an artist that has any.
    family POOL_ALBUMS_OWNED = pool_albums_owned;
    pub(in crate::discover) row PoolAlbumsOwned for family [pool_albums_owned] {
        mbid: String,
        albums: i64,
    }

    // -- gaps and the person's own shelves ------------------------------------------

    /// Gaps' artists, up to the rule on the album `ob`.
    fragment GAP_ARTISTS_HEAD = "SELECT t.artist_mbid_lower AS mbid, \
         MIN(t.name) AS name, MIN(t.weight) AS weight, \
         MIN(t.plays + t.imported_listens) AS plays, MIN(t.group_no) AS group_no, \
         COUNT(DISTINCT ob.id) AS albums FROM catalog_taste_artists t \
         JOIN local_artist_external_identities ai \
           ON lower(ai.provider_artist_id) = t.artist_mbid_lower AND "
        + (musicbrainz!("ai"))
        + " JOIN local_artists r ON r.id = ai.local_artist_id \
         JOIN local_album_artists oc ON oc.local_artist_id = r.id \
         JOIN local_albums ob ON ob.id = oc.local_album_id \
         WHERE t.user_id = ?1 AND t.weight > 0 AND r.retired_into_artist_id IS NULL \
           AND r.kind NOT IN ('various_artists', 'unknown') AND "
        + (owned_album!("ob"));
    /// What follows the rule.
    fragment GAP_ARTISTS_TAIL = " GROUP BY t.artist_mbid_lower HAVING COUNT(DISTINCT ob.id) >= ?2 \
         ORDER BY MIN(t.weight) DESC, t.artist_mbid_lower";
    /// Of the artists person `?1` played or signalled, by MusicBrainz id
    /// and heaviest first, the ones the library holds `?2` or more albums
    /// of, with how many. Placeholder rows are left out by kind.
    family GAP_ARTISTS = gap_artists;
    pub(in crate::discover) row GapArtistRow for family [gap_artists] {
        mbid: String,
        name: String,
        weight: f64,
        plays: i64,
        group_no: Option<i64>,
        albums: i64,
    }
    /// Gaps' held albums, up to the rule on the album `ob`.
    fragment GAP_HELD_HEAD = "SELECT lower(ai.provider_artist_id) AS artist_mbid, \
         ob.id AS local_id, MIN(ob.title) AS title, MIN(ob.year) AS year, \
         (SELECT MIN(lower(ae.release_group_mbid)) FROM local_album_external_identities ae \
           WHERE ae.local_album_id = ob.id AND "
        + (musicbrainz!("ae"))
        + ") AS release_group_mbid FROM local_artist_external_identities ai \
         JOIN local_artists r ON r.id = ai.local_artist_id \
         JOIN local_album_artists oc ON oc.local_artist_id = r.id \
         JOIN local_albums ob ON ob.id = oc.local_album_id \
         WHERE lower(ai.provider_artist_id) IN (SELECT value FROM json_each(?1)) AND "
        + (musicbrainz!("ai"))
        + " AND r.retired_into_artist_id IS NULL AND "
        + (owned_album!("ob"));
    /// What follows the rule.
    fragment GAP_HELD_TAIL = " GROUP BY lower(ai.provider_artist_id), ob.id \
         ORDER BY artist_mbid, MIN(ob.year) IS NULL, MIN(ob.year), \
           MIN(ob.title) COLLATE NOCASE, ob.id";
    /// The albums the library holds of each artist in the JSON list `?1`
    /// (lowercased), the ones `POOL_ALBUMS_OWNED` counts, each artist's
    /// oldest first, with the album's release group when it has one.
    family GAP_HELD = gap_held;
    pub(in crate::discover) row GapHeldRow for family [gap_held] {
        artist_mbid: String,
        local_id: String,
        title: String,
        year: Option<i64>,
        release_group_mbid: Option<String>,
    }
    /// The person's most played albums, up to the rule on the album `ob`.
    fragment SHELF_PLAYED_HEAD = "SELECT ob.id AS local_id, ob.title AS title, \
         ob.album_artist_name AS artist_name, \
         (SELECT MIN(lower(aie.provider_artist_id)) FROM local_artist_external_identities aie \
           WHERE aie.local_artist_id = ob.album_artist_id AND "
        + (musicbrainz!("aie"))
        + ") AS artist_mbid, \
         (SELECT MIN(lower(ae.release_group_mbid)) FROM local_album_external_identities ae \
           WHERE ae.local_album_id = ob.id AND "
        + (musicbrainz!("ae"))
        + ") AS release_group_mbid, ob.year AS year, p.plays AS plays, \
         p.last_played_at AS last_played_at, \
         (SELECT MIN(h.played_at) FROM local_tracks t JOIN library_play_history h \
           ON h.user_id = p.user_id AND h.local_track_id = t.id \
           WHERE t.local_album_id = p.local_album_id) AS first_track_at, \
         (SELECT MIN(h.played_at) FROM library_play_history h WHERE h.user_id = p.user_id \
           AND h.local_track_id IS NULL AND h.local_album_id = p.local_album_id) \
           AS first_album_at \
         FROM library_user_album_plays p JOIN local_albums ob ON ob.id = p.local_album_id \
         WHERE p.user_id = ?1 AND p.plays >= ?2 AND p.last_played_at <= ?3 AND "
        + (owned_album!("ob"));
    /// The albums person `?1` played `?2` times or more, last at `?3` or
    /// before, that are live and have files: most played first, at most
    /// `?4`, each with their first play of one of its tracks and of the
    /// album alone.
    family SHELF_PLAYED = shelf_played;
    pub(in crate::discover) row ShelfPlayedRow for family [shelf_played] {
        local_id: String,
        title: String,
        artist_name: Option<String>,
        artist_mbid: Option<String>,
        release_group_mbid: Option<String>,
        year: Option<i64>,
        plays: i64,
        last_played_at: Millis,
        first_track_at: Option<Millis>,
        first_album_at: Option<Millis>,
    }
    /// The person's arrived asks, up to the rule on the owning album `o`.
    fragment SHELF_NEVER_PLAYED_HEAD = "SELECT ob.id AS local_id, \
         ob.title AS title, ob.album_artist_name AS artist_name, \
         (SELECT MIN(lower(aie.provider_artist_id)) FROM local_artist_external_identities aie \
           WHERE aie.local_artist_id = ob.album_artist_id AND "
        + (musicbrainz!("aie"))
        + ") AS artist_mbid, a.group_mbid AS release_group_mbid, ob.year AS year, \
         a.asked_at AS asked_at FROM (\
           SELECT q.musicbrainz_id_lower AS group_mbid, q.requested_at AS asked_at, \
           h.completed_at AS arrived_at, \
           (SELECT o.album_id FROM ("
        + (owns_group!("= +q.musicbrainz_id_lower"))
        + ") o";
    /// What follows the rule.
    fragment SHELF_NEVER_PLAYED_TAIL = " ORDER BY o.album_id LIMIT 1) AS local_id \
           FROM request_history_requesters q JOIN request_history h \
             ON h.musicbrainz_id_lower = q.musicbrainz_id_lower \
           WHERE q.user_id = ?1 AND h.request_kind = 'album' AND h.status = 'imported' \
             AND h.completed_at <= ?2) a \
         JOIN local_albums ob ON ob.id = a.local_id \
         WHERE NOT EXISTS (SELECT 1 FROM library_user_album_plays p WHERE p.user_id = ?1 \
           AND p.local_album_id IN (SELECT o.album_id FROM ("
        + (owns_group!("= +a.group_mbid"))
        + ") o)) \
         ORDER BY a.arrived_at, a.group_mbid LIMIT ?3";
    /// The release groups person `?1` asked for that arrived at `?2` or
    /// before and the library owns, none of whose owning albums they have
    /// played: the oldest arrival first, at most `?3`, each with the first
    /// album that owns it and when they asked.
    family SHELF_NEVER_PLAYED = shelf_never_played;
    pub(in crate::discover) row ShelfNeverPlayedRow for family [shelf_never_played] {
        local_id: String,
        title: String,
        artist_name: Option<String>,
        artist_mbid: Option<String>,
        release_group_mbid: String,
        year: Option<i64>,
        asked_at: Millis,
    }

    // -- the lists Discover keeps for a person's apps ---------------------------

    /// The set's picks with their first owning album `o`, up to the rule.
    fragment APP_LIST_SET_TRACKS_HEAD = "SELECT t.id FROM (\
         SELECT k.pick_no AS pick_no, (SELECT o.album_id FROM ("
        + (owns_group!("= +k.release_group_mbid_lower"))
        + ") o";
    /// What follows the rule.
    fragment APP_LIST_SET_TRACKS_TAIL = " ORDER BY o.album_id LIMIT 1) AS album_id \
         FROM catalog_weekly_set_picks k WHERE k.user_id = ?1 AND k.week_start_at = \
           (SELECT MAX(week_start_at) FROM catalog_weekly_sets WHERE user_id = ?1)) s \
         JOIN local_tracks t ON t.local_album_id = s.album_id \
         WHERE t.availability = 'indexed' \
         ORDER BY s.pick_no, t.disc_number, t.track_number, t.id";
    /// The library's tracks of person `?1`'s newest set: for each pick in
    /// order, the tracks of the first album that owns its group, by disc
    /// and track.
    family APP_LIST_SET_TRACKS = app_list_set_tracks;
    /// The tracks of the albums in the JSON array `?1`, up to the rule.
    fragment APP_LIST_ALBUM_TRACKS_HEAD = "SELECT t.id FROM json_each(?1) a \
         JOIN local_tracks t ON t.local_album_id = a.value \
         WHERE +t.availability = 'indexed'";
    /// The indexed tracks of the albums in the JSON array `?1`, album by
    /// album in its order, each by disc and track.
    family APP_LIST_ALBUM_TRACKS = app_list_album_tracks;

    // -- the weekly set ----------------------------------------------------------

    /// The library's album count, up to the rule on the album `ob`.
    fragment SET_SHELVES_HEAD = "SELECT \
         (SELECT COUNT(*) FROM local_albums ob WHERE "
        + (owned_album!("ob"));
    /// Between the album count's rule and the artist count's.
    fragment SET_SHELVES_MIDDLE = ") AS albums, (SELECT COUNT(DISTINCT oc.local_artist_id) \
           FROM local_album_artists oc \
           JOIN local_albums ob ON ob.id = oc.local_album_id \
           JOIN local_artists r ON r.id = oc.local_artist_id \
           WHERE r.kind NOT IN ('various_artists', 'unknown') \
             AND r.retired_into_artist_id IS NULL AND "
        + (owned_album!("ob"));
    /// The library's shelves: how many albums it holds, and how many
    /// artists are credited on them, placeholder rows left out by kind.
    family SET_SHELVES = set_shelves;
    pub(in crate::discover) row SetShelves for family [set_shelves] {
        albums: i64,
        artists: i64,
    }
    /// The albums that own a set pick `k`'s release group.
    fragment PICK_STATE_OWNERS = (owns_group!("= +k.release_group_mbid_lower"));
    /// Whether the set pick `k` arrived, up to the rule on the owning
    /// album `o`.
    fragment PICK_STATE_HEAD = "CASE WHEN EXISTS (SELECT 1 FROM (" + PICK_STATE_OWNERS + ")";
    /// What became of the pick otherwise: what the person's request for it
    /// says (statuses read as the pick states), else on their Later pile,
    /// else what they told Discover in effect at `?3` about the album
    /// (target `?4`) or its artist (target `?5`), else open.
    fragment PICK_STATE_TAIL = ") THEN 'arrived' \
         ELSE COALESCE((SELECT CASE \
             WHEN r.status IN ('pending', 'queued', 'downloading') THEN 'asked' \
             WHEN r.status = 'awaiting_approval' THEN 'awaiting_approval' \
             WHEN r.status = 'rejected' THEN 'refused' \
             WHEN r.status IN ('failed', 'cancelling', 'cancelled', 'incomplete') \
               THEN 'failed' END \
           FROM request_history_requesters q JOIN request_history r \
             ON r.musicbrainz_id_lower = q.musicbrainz_id_lower \
           WHERE q.user_id = k.user_id AND q.musicbrainz_id_lower = k.release_group_mbid_lower \
             AND r.request_kind = 'album'), \
         CASE WHEN EXISTS (SELECT 1 FROM catalog_later_albums l WHERE l.user_id = k.user_id \
             AND l.release_group_mbid_lower = k.release_group_mbid_lower) THEN 'later' END, \
         (SELECT CASE f.kind WHEN 'no' THEN 'no' WHEN 'know_it' THEN 'known' \
             WHEN 'not_now' THEN 'not_now' END \
           FROM catalog_discover_feedback f WHERE f.user_id = k.user_id AND f.target = ?4 \
             AND f.target_mbid_lower = k.release_group_mbid_lower \
             AND (f.expires_at IS NULL OR f.expires_at > ?3)), \
         CASE WHEN EXISTS (SELECT 1 FROM catalog_discover_feedback f \
             WHERE f.user_id = k.user_id AND f.target = ?5 AND k.artist_mbid <> '' \
               AND f.target_mbid_lower = lower(k.artist_mbid) \
               AND (f.expires_at IS NULL OR f.expires_at > ?3)) THEN 'not_artist' END, \
         'open') END";
    /// A set pick's columns, up to its state.
    fragment SET_PICKS_HEAD = "SELECT k.pick_no AS pick_no, \
         k.release_group_mbid AS release_group_mbid, k.title AS title, \
         k.artist_mbid AS artist_mbid, k.artist_name AS artist_name, \
         k.primary_type AS primary_type, k.first_release_date AS first_release_date, \
         k.taste_no AS taste_no, k.reason_line AS reason_line, k.evidence AS evidence, ";
    /// What follows the state.
    fragment SET_PICKS_TAIL = " AS state, \
         EXISTS (SELECT 1 FROM catalog_discover_picks d WHERE d.user_id = k.user_id \
           AND d.release_group_mbid_lower = k.release_group_mbid_lower \
           AND d.sampled_at IS NOT NULL) AS heard \
         FROM catalog_weekly_set_picks k WHERE k.user_id = ?1 AND k.week_start_at = ?2 \
         ORDER BY k.pick_no";
    /// The picks of a person's set for the week starting `?2`, in order,
    /// each with what became of it: arrived when their library holds it,
    /// else what their request for it says, else on their Later pile, else
    /// what they told Discover, else open; and whether they heard its
    /// sample.
    family SET_PICKS = set_picks;
    pub(in crate::discover) row SetPickRow for family [set_picks] {
        pick_no: i64,
        release_group_mbid: String,
        title: String,
        artist_mbid: String,
        artist_name: String,
        primary_type: Option<String>,
        first_release_date: Option<String>,
        taste_no: Option<i64>,
        reason_line: String,
        evidence: String,
        state: PickState,
        heard: bool,
    }

    // -- past weeks ------------------------------------------------------------

    /// Every pick of person `?1`'s sets whose week starts before `?2`, as
    /// `g`, up to its state.
    fragment PAST_PICKS_HEAD = "WITH g AS MATERIALIZED (SELECT k.week_start_at AS week_start_at, \
         k.pick_no AS pick_no, k.release_group_mbid_lower AS release_group_mbid_lower, \
         k.release_group_mbid AS release_group_mbid, k.title AS title, \
         k.artist_mbid AS artist_mbid, k.artist_name AS artist_name, \
         k.primary_type AS primary_type, k.first_release_date AS first_release_date, \
         k.reason_line AS reason_line, k.evidence AS evidence, ";
    /// What follows the state.
    fragment PAST_PICKS_TAIL = " AS state FROM catalog_weekly_set_picks k \
         WHERE k.user_id = ?1 AND k.week_start_at < ?2)";
    /// What follows `g` for a page of past weeks.
    fragment PAST_WEEKS_PAGE_TAIL = ", m AS (SELECT g.*, (?7 IS NULL OR g.state IN \
           (SELECT value FROM json_each(?7))) \
           AND (?8 IS NULL OR instr(lower(g.title), ?8) > 0 \
             OR instr(lower(g.artist_name), ?8) > 0) AS matches FROM g), \
         w AS (SELECT DISTINCT week_start_at FROM m WHERE matches \
           ORDER BY week_start_at DESC LIMIT ?6) \
         SELECT m.week_start_at AS week_start_at, m.pick_no AS pick_no, \
         m.release_group_mbid AS release_group_mbid, m.title AS title, \
         m.artist_mbid AS artist_mbid, m.artist_name AS artist_name, \
         m.primary_type AS primary_type, m.first_release_date AS first_release_date, \
         m.reason_line AS reason_line, m.evidence AS evidence, m.state AS state, \
         m.matches AS matches, \
         (SELECT d.arrived_at FROM catalog_discover_picks d WHERE d.user_id = ?1 \
           AND d.release_group_mbid_lower = m.release_group_mbid_lower) AS arrived_at, \
         (SELECT SUM(p.plays) FROM library_user_album_plays p WHERE p.user_id = ?1 \
           AND p.local_album_id IN (SELECT album_id FROM ("
        + (owns_group!("= +m.release_group_mbid_lower"))
        + "))) AS plays \
         FROM m JOIN w ON w.week_start_at = m.week_start_at \
         ORDER BY m.week_start_at DESC, m.pick_no";
    /// The newest `?6` of person `?1`'s sets before the week `?2` that hold a
    /// pick matching the filter, with every pick of each in order: its
    /// state, whether it matches (a state in the JSON list `?7` when there
    /// is one, and `?8`, lowercased, in its title or artist when there is
    /// one), when it arrived from the pick record, and how often the person
    /// played the albums that own its release group.
    family PAST_WEEKS_PAGE = past_weeks_page;
    pub(in crate::discover) row PastWeekPickRow for family [past_weeks_page] {
        week_start_at: Millis,
        pick_no: i64,
        release_group_mbid: String,
        title: String,
        artist_mbid: String,
        artist_name: String,
        primary_type: Option<String>,
        first_release_date: Option<String>,
        reason_line: String,
        evidence: String,
        state: PickState,
        matches: bool,
        arrived_at: Option<Millis>,
        plays: Option<i64>,
    }
    /// What follows `g` for the record of past weeks.
    fragment PAST_WEEKS_RECORD_TAIL = " SELECT g.state AS state, COUNT(*) AS picks, \
         MIN(d.arrived_at) AS arrived_at, \
         COUNT(d.sampled_at) AS sampled, \
         COALESCE(SUM(d.arrived_at <= ?6), 0) AS month_on, \
         COALESCE(SUM(d.arrived_at <= ?6 AND d.plays_90d > d.plays_30d), 0) AS still_played \
         FROM g LEFT JOIN catalog_discover_picks d ON d.user_id = ?1 \
           AND d.release_group_mbid_lower = g.release_group_mbid_lower \
         GROUP BY g.state";
    /// How many of person `?1`'s set picks before the week `?2` are in each
    /// state, from the pick record the first arrival among them, how many
    /// were sampled, how many arrived at `?6` or before, and how many of
    /// those were played after their first 30 days.
    family PAST_WEEKS_RECORD = past_weeks_record;
    pub(in crate::discover) row PastWeeksTally for family [past_weeks_record] {
        state: PickState,
        picks: i64,
        arrived_at: Option<Millis>,
        sampled: i64,
        month_on: i64,
        still_played: i64,
    }
    /// What follows `g` for the albums found.
    fragment PAST_WEEKS_FOUND_TAIL = " SELECT g.release_group_mbid_lower AS release_group_mbid, \
         MIN(g.week_start_at) AS week_start_at FROM g \
         WHERE g.state IN (SELECT value FROM json_each(?6)) \
         GROUP BY g.release_group_mbid_lower ORDER BY week_start_at DESC";
    /// Person `?1`'s set picks before the week `?2` in a state of the JSON
    /// list `?6`, one row an album (lowercased) with the first week it was
    /// picked, newest first.
    family PAST_WEEKS_FOUND = past_weeks_found;
    pub(in crate::discover) row FoundPickRow for family [past_weeks_found] {
        release_group_mbid: String,
        week_start_at: Millis,
    }
}

/// `POOL_LIBRARY_ARTISTS`.
pub(in crate::discover) fn pool_library_artists(rule: MineRule) -> String {
    match rule {
        MineRule::Everything => POOL_LIBRARY_ARTISTS_HEAD.to_owned(),
        _ => rule.text(format!(
            "{POOL_LIBRARY_ARTISTS_HEAD} AND EXISTS (SELECT 1 FROM library_artist_album_credits c \
             WHERE c.local_artist_id = r.id{})",
            rule.on("c", "local_album_id")
        )),
    }
}

/// `POOL_OWNED_AMONG`: binds the JSON list.
pub(in crate::discover) fn pool_owned_among(rule: MineRule) -> String {
    rule.text(format!(
        "{POOL_OWNED_AMONG_HEAD}{}",
        rule.filter("o", "album_id")
    ))
}

/// `POOL_ALBUMS_OWNED`: binds the JSON list.
pub(in crate::discover) fn pool_albums_owned(rule: MineRule) -> String {
    rule.text(format!(
        "{POOL_ALBUMS_OWNED_HEAD}{} GROUP BY lower(ai.provider_artist_id)",
        rule.on("ob", "id")
    ))
}

/// `GAP_ARTISTS`: binds the person and the least albums.
pub(in crate::discover) fn gap_artists(rule: MineRule) -> String {
    rule.text(format!(
        "{GAP_ARTISTS_HEAD}{}{GAP_ARTISTS_TAIL}",
        rule.on("ob", "id")
    ))
}

/// `GAP_HELD`: binds the JSON list of artists.
pub(in crate::discover) fn gap_held(rule: MineRule) -> String {
    rule.text(format!(
        "{GAP_HELD_HEAD}{}{GAP_HELD_TAIL}",
        rule.on("ob", "id")
    ))
}

/// `SHELF_PLAYED`: binds the person, the least plays, the latest play and
/// the limit.
pub(in crate::discover) fn shelf_played(rule: MineRule) -> String {
    rule.text(format!(
        "{SHELF_PLAYED_HEAD}{} ORDER BY p.plays DESC, p.last_played_at DESC, ob.id LIMIT ?4",
        rule.on("ob", "id")
    ))
}

/// `SHELF_NEVER_PLAYED`: binds the person, the latest arrival and the limit.
pub(in crate::discover) fn shelf_never_played(rule: MineRule) -> String {
    rule.text(format!(
        "{SHELF_NEVER_PLAYED_HEAD}{}{SHELF_NEVER_PLAYED_TAIL}",
        rule.filter("o", "album_id")
    ))
}

/// `APP_LIST_SET_TRACKS`: binds the person.
pub(in crate::discover) fn app_list_set_tracks(rule: MineRule) -> String {
    rule.text(format!(
        "{APP_LIST_SET_TRACKS_HEAD}{}{APP_LIST_SET_TRACKS_TAIL}",
        rule.filter("o", "album_id")
    ))
}

/// `APP_LIST_ALBUM_TRACKS`: binds the JSON array of albums.
pub(in crate::discover) fn app_list_album_tracks(rule: MineRule) -> String {
    rule.text(format!(
        "{APP_LIST_ALBUM_TRACKS_HEAD}{} \
         ORDER BY a.key, t.disc_number, t.track_number, t.id",
        rule.on("t", "local_album_id")
    ))
}

/// `SET_SHELVES`.
pub(in crate::discover) fn set_shelves(rule: MineRule) -> String {
    rule.text(format!(
        "{SET_SHELVES_HEAD}{}{SET_SHELVES_MIDDLE}{}) AS artists",
        rule.on("ob", "id"),
        rule.on("ob", "id")
    ))
}

/// What became of the set pick `k` for the person: arrived when their
/// library holds it. The week and every past week read it alike.
fn pick_state(rule: MineRule) -> String {
    match rule {
        MineRule::Everything => format!("{PICK_STATE_HEAD}{PICK_STATE_TAIL}"),
        _ => format!(
            "CASE WHEN EXISTS ({}{PICK_STATE_TAIL}",
            rule.held_by(PICK_STATE_OWNERS)
        ),
    }
}

/// `SET_PICKS`: binds the person, the week, now and the two feedback
/// targets.
pub(in crate::discover) fn set_picks(rule: MineRule) -> String {
    rule.text(format!(
        "{SET_PICKS_HEAD}{}{SET_PICKS_TAIL}",
        pick_state(rule)
    ))
}

/// The person's past picks as `g`, each with its state.
fn past_picks(rule: MineRule) -> String {
    format!("{PAST_PICKS_HEAD}{}{PAST_PICKS_TAIL}", pick_state(rule))
}

/// `PAST_WEEKS_PAGE`.
pub(in crate::discover) fn past_weeks_page(rule: MineRule) -> String {
    rule.text(format!("{}{PAST_WEEKS_PAGE_TAIL}", past_picks(rule)))
}

/// `PAST_WEEKS_RECORD`.
pub(in crate::discover) fn past_weeks_record(rule: MineRule) -> String {
    rule.text(format!("{}{PAST_WEEKS_RECORD_TAIL}", past_picks(rule)))
}

/// `PAST_WEEKS_FOUND`.
pub(in crate::discover) fn past_weeks_found(rule: MineRule) -> String {
    rule.text(format!("{}{PAST_WEEKS_FOUND_TAIL}", past_picks(rule)))
}
