//! SQL builders and choice enums for collections statements.

use crate::local::view::sql::MineRule;
use droppedneedle_kernel::db::statement::ListLen;

use super::{OWNERS, UNSEEN_RELEASES_TAIL};

/// `STARRED_AT`: the user, the kind, then the ids.
pub(crate) fn starred_at(ids: ListLen) -> String {
    format!(
        "SELECT item_id, created_at FROM catalog_user_favorites \
         WHERE user_id = ? AND item_kind = ? AND item_id IN ({})",
        ids.marks()
    )
}

/// `RATINGS`: the user, the kind, then the ids.
pub(crate) fn ratings(ids: ListLen) -> String {
    format!(
        "SELECT item_id, MAX(CASE WHEN user_id = ? THEN rating END), AVG(rating) \
         FROM catalog_user_ratings WHERE item_kind = ? AND item_id IN ({}) GROUP BY item_id",
        ids.marks()
    )
}

/// `UNSEEN_RELEASES`.
pub(crate) fn unseen_releases(rule: MineRule) -> String {
    rule.text(format!(
        "SELECT COUNT(*) FROM acquire_new_release_feed n \
         JOIN acquire_followed_artists f \
         ON f.artist_mbid_lower = n.artist_mbid_lower AND f.user_id = ?1 \
         LEFT JOIN catalog_new_release_seen_marks s ON s.user_id = ?1 \
         WHERE NOT EXISTS ({}{UNSEEN_RELEASES_TAIL}",
        rule.held_by(OWNERS)
    ))
}

droppedneedle_kernel::sql_choice! {
    /// Which release-date window the followed-artist release list reads.
    pub(crate) enum ReleaseWindowSql {
        /// Every release sighting for the caller's followed artists.
        All,
        /// Releases dated in `from..=to`, or undated and discovered at or after `discovered`.
        Recent,
        /// Strictly future releases (`first_release_date > after`), soonest first.
        Upcoming,
    }
}

/// The rows a release list reads. The user binds first, then with `Recent`
/// a `from..=to` date range (`YYYY-MM-DD`) and a discovery time, or with
/// `Upcoming` today's UTC date (`YYYY-MM-DD`). An album in the person's
/// library counts as held.
fn release_from(owned_too: bool, window: ReleaseWindowSql, rule: MineRule) -> String {
    let mut from = match window {
        ReleaseWindowSql::Upcoming => "FROM acquire_new_release_feed n \
             INDEXED BY idx_acquire_new_release_feed_date \
             CROSS JOIN acquire_followed_artists f \
             ON f.artist_mbid_lower = n.artist_mbid_lower AND f.user_id = ? \
             WHERE n.first_release_date > ?"
            .to_owned(),
        ReleaseWindowSql::All | ReleaseWindowSql::Recent => "FROM acquire_new_release_feed n \
             JOIN acquire_followed_artists f \
             ON f.artist_mbid_lower = n.artist_mbid_lower AND f.user_id = ? WHERE 1 = 1"
            .to_owned(),
    };
    if !owned_too {
        from.push_str(&format!(" AND NOT EXISTS ({})", rule.held_by(OWNERS)));
    }
    if window == ReleaseWindowSql::Recent {
        from.push_str(
            " AND ((n.first_release_date >= ? AND n.first_release_date <= ?) \
             OR (n.first_release_date IS NULL AND n.discovered_at >= ?))",
        );
    }
    from
}

/// `RELEASE_COUNT`.
pub(crate) fn release_count(owned_too: bool, window: ReleaseWindowSql, rule: MineRule) -> String {
    rule.text(format!(
        "SELECT COUNT(*) {}",
        release_from(owned_too, window, rule)
    ))
}

/// `RELEASE_PAGE`: the binds of [`release_from`], then limit and offset.
pub(crate) fn release_page(owned_too: bool, window: ReleaseWindowSql, rule: MineRule) -> String {
    let order = match window {
        ReleaseWindowSql::Upcoming => "n.first_release_date ASC, n.discovered_at DESC",
        ReleaseWindowSql::All | ReleaseWindowSql::Recent => {
            "n.first_release_date DESC, n.discovered_at DESC"
        }
    };
    rule.text(format!(
        "SELECT n.release_group_mbid, n.title, n.artist_name, f.artist_mbid, n.primary_type, \
         n.first_release_date, EXISTS ({OWNERS}) \
         {} ORDER BY {order} LIMIT ? OFFSET ?",
        release_from(owned_too, window, rule)
    ))
}

droppedneedle_kernel::sql_choice! {
    /// What a played or unplayed mark covers.
    pub(crate) enum MarkTracks {
        /// One track row.
        Track,
        /// Every track row of an album, apart from the missing rows that
        /// continued into another track.
        Album,
        /// The streamable tracks on the albums an artist leads.
        AlbumArtist,
    }
}

/// `MARK_PLAY`: played keeps an earlier unplayed mark; unplayed clears
/// the played one.
pub(crate) fn mark_play(tracks: MarkTracks, played: bool) -> String {
    let tracks = match tracks {
        MarkTracks::Track => "SELECT id FROM local_tracks WHERE id = ?3",
        MarkTracks::Album => {
            "SELECT id FROM local_tracks WHERE local_album_id = ?3 \
             AND id NOT IN (SELECT alias FROM local_track_aliases)"
        }
        MarkTracks::AlbumArtist => {
            "SELECT t.id FROM ( \
             SELECT la.id AS id FROM local_albums la WHERE la.album_artist_id = ?3 \
             UNION \
             SELECT laa.local_album_id AS id FROM local_album_artists laa \
             WHERE laa.local_artist_id = ?3) owned \
             JOIN local_albums a ON a.id = owned.id \
             JOIN local_tracks t ON t.local_album_id = a.id \
             WHERE +t.availability = 'indexed' AND +a.retired_into_album_id IS NULL"
        }
    };
    let (values, update) = if played {
        ("?2, NULL", "marked_played_at = excluded.marked_played_at")
    } else {
        (
            "NULL, ?2",
            "marked_unplayed_at = excluded.marked_unplayed_at, marked_played_at = NULL",
        )
    };
    format!(
        "INSERT INTO catalog_user_play_marks \
         (user_id, local_track_id, marked_played_at, marked_unplayed_at) \
         SELECT ?1, id, {values} FROM ({tracks}) WHERE true \
         ON CONFLICT (user_id, local_track_id) DO UPDATE SET {update}"
    )
}
