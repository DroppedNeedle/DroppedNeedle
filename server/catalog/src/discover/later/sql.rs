//! The Later pile's statements. The pile lists the albums the person's
//! library does not hold: everyone's whole library, a narrowed one only
//! what it shows ([`MineRule`] on the owning album).

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_kernel::db::time::Millis;
use droppedneedle_library::owns_group;

use crate::local::sql::OPEN_REQUEST;
use crate::local::view::sql::MineRule;

droppedneedle_kernel::sql! {
    /// Put album ?2 (as sent; keyed lowercased) on person ?1's pile at ?6,
    /// while they exist. An album already there keeps its row.
    pub(super) LATER_MARK = "INSERT INTO catalog_later_albums (user_id, \
             release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name, \
             added_at) \
         SELECT ?1, lower(?2), ?2, ?3, ?4, ?5, ?6 \
         WHERE EXISTS (SELECT 1 FROM auth_users WHERE id = ?1) \
         ON CONFLICT(user_id, release_group_mbid_lower) DO NOTHING";
    /// Take album ?2 (lowercased) off person ?1's pile.
    pub(super) LATER_REMOVE = "DELETE FROM catalog_later_albums \
         WHERE user_id = ?1 AND release_group_mbid_lower = ?2";
    /// Person ?1's pile, up to its owned test.
    fragment LATER_DROP_OWNED_HEAD = "DELETE FROM catalog_later_albums \
         WHERE user_id = ?1 AND EXISTS (";
    /// The albums that own a pile row's group.
    fragment LATER_DROP_OWNERS = (owns_group!("= +catalog_later_albums.release_group_mbid_lower"));
    /// Take every album the person's library now holds off person ?1's pile.
    family LATER_DROP_OWNED = later_drop_owned;
    /// Person ?1's pile, up to its owned test.
    fragment LATER_LISTED_HEAD = " FROM catalog_later_albums l WHERE l.user_id = ?1 \
         AND NOT EXISTS (";
    /// The albums that own a listed row's group.
    fragment LATER_LISTED_OWNERS = (owns_group!("= +l.release_group_mbid_lower"));
    /// A pile row's columns, with whether an album request for it is open.
    fragment LATER_PAGE_SELECT = "SELECT l.release_group_mbid_lower AS release_group_mbid_lower, \
         l.release_group_mbid AS release_group_mbid, l.title AS title, \
         l.artist_mbid AS artist_mbid, l.artist_name AS artist_name, l.added_at AS added_at, \
         EXISTS (SELECT 1 FROM request_history \
             WHERE musicbrainz_id_lower = l.release_group_mbid_lower AND "
        + OPEN_REQUEST
        + ") AS requested";
    /// One page of person ?1's pile, newest first, starting after the row
    /// added at ?2 with key ?3 (none: the first page), ?4 rows, only album
    /// ?5 (lowercased) when one is named; each with whether an album request
    /// for it is open.
    family LATER_PAGE = later_page;
    pub(super) row LaterRow for family [later_page] {
        release_group_mbid_lower: String,
        release_group_mbid: String,
        title: String,
        artist_mbid: Option<String>,
        artist_name: String,
        added_at: Millis,
        requested: bool,
    }
    /// How many albums person ?1's pile lists, only album ?2 (lowercased)
    /// when one is named.
    family LATER_COUNT = later_count;
    /// Every album on person ?1's pile, lowercased.
    pub(super) LATER_GROUPS = "SELECT release_group_mbid_lower FROM catalog_later_albums \
         WHERE user_id = ?1";
    /// The artists of the albums person ?1's pile lists, one row an artist.
    family SEED_LATER = seed_later;
    pub(in crate::discover) row SeedLater for family [seed_later] {
        mbid: String,
        name: String,
    }
}

/// Person ?1's pile as listed: the albums their library does not hold.
fn listed(rule: MineRule) -> String {
    format!("{LATER_LISTED_HEAD}{})", rule.held_by(LATER_LISTED_OWNERS))
}

/// `LATER_DROP_OWNED`: binds the person.
pub(super) fn later_drop_owned(rule: MineRule) -> String {
    rule.text(format!(
        "{LATER_DROP_OWNED_HEAD}{})",
        rule.held_by(LATER_DROP_OWNERS)
    ))
}

/// `LATER_PAGE`.
pub(super) fn later_page(rule: MineRule) -> String {
    rule.text(format!(
        "{LATER_PAGE_SELECT}{} AND (?5 IS NULL OR l.release_group_mbid_lower = ?5) \
         AND (?2 IS NULL OR l.added_at < ?2 \
             OR (l.added_at = ?2 AND l.release_group_mbid_lower < ?3)) \
         ORDER BY l.added_at DESC, l.release_group_mbid_lower DESC LIMIT ?4",
        listed(rule)
    ))
}

/// `LATER_COUNT`.
pub(super) fn later_count(rule: MineRule) -> String {
    rule.text(format!(
        "SELECT COUNT(*){} AND (?2 IS NULL OR l.release_group_mbid_lower = ?2)",
        listed(rule)
    ))
}

/// `SEED_LATER`: binds the person.
pub(in crate::discover) fn seed_later(rule: MineRule) -> String {
    rule.text(format!(
        "SELECT lower(l.artist_mbid) AS mbid, MIN(l.artist_name) AS name{} \
         AND l.artist_mbid IS NOT NULL GROUP BY lower(l.artist_mbid)",
        listed(rule)
    ))
}
