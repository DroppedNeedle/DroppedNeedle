//! Which release groups and artists the library holds, by MusicBrainz id:
//! everyone's, and the part one person's library shows.

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::identity::asked_groups;
use droppedneedle_library::owns_group;

use crate::local::sql::{musicbrainz, owned_artist};
use crate::local::view::sql::{MineRule, owned_artist_kept};

droppedneedle_kernel::sql! {
    /// Each asked release group's owned albums, numbered oldest first, up
    /// to the album's own test.
    fragment OLDEST_OWNERS_START = (concat!(
        "SELECT mbid, local_id FROM (SELECT o.group_mbid AS mbid, o.album_id AS local_id, \
         ROW_NUMBER() OVER (PARTITION BY o.group_mbid ORDER BY a.created_at, a.id) AS pick \
         FROM (",
        owns_group!("IN (SELECT g FROM asked)"),
        ") o JOIN local_albums a ON a.id = o.album_id"
    ));
    /// Each asked release group's oldest owned album.
    pub(crate) fragment OLDEST_OWNERS = OLDEST_OWNERS_START + ") WHERE pick = 1";
    /// The owned local artist carrying an MBID, up to the id list.
    fragment OWNED_ARTISTS_START = "SELECT lower(ai.provider_artist_id) AS mbid, \
         MIN(ai.local_artist_id) AS local_id \
         FROM local_artist_external_identities ai \
         JOIN local_artists r ON r.id = ai.local_artist_id \
         WHERE lower(ai.provider_artist_id) IN (";
    /// Owned albums by release group, the oldest one each.
    family OWNED_ALBUMS = owned_albums;
    /// Every owned album of each release group, oldest first.
    family GROUP_COPIES = group_copies;
    /// Owned artists by MBID.
    family OWNED_ARTISTS = owned_artists;
    pub(super) row OwnedRow for family [owned_albums, group_copies, owned_artists] {
        mbid: String,
        local_id: String,
    }
}

/// `len` placeholders for an `IN (...)` list.
fn marks(len: ListLen) -> String {
    vec!["?"; len.get()].join(",")
}

/// `OWNED_ALBUMS`: binds the lowered release groups.
pub(super) fn owned_albums(ids: ListLen) -> String {
    format!("{}{OLDEST_OWNERS_START}) WHERE pick = 1", asked_groups(ids))
}

/// `GROUP_COPIES`: binds the lowered release groups.
pub(super) fn group_copies(ids: ListLen) -> String {
    format!("{}{OLDEST_OWNERS_START}) ORDER BY pick", asked_groups(ids))
}

/// `OWNED_ARTISTS`: binds the lowered artist MBIDs.
pub(super) fn owned_artists(ids: ListLen, rule: MineRule) -> String {
    let owned = match rule {
        MineRule::Everything => owned_artist!("r").to_owned(),
        _ => owned_artist_kept("r", rule),
    };
    rule.text(format!(
        "{OWNED_ARTISTS_START}{}) AND {} AND {owned} GROUP BY lower(ai.provider_artist_id)",
        marks(ids),
        musicbrainz!("ai"),
    ))
}
