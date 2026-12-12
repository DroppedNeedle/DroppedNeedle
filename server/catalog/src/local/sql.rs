//! The local catalog's statements: the library pages, favorites, lookups
//! and the catalog pages' library reads. One projection per entity: an
//! album is [`ALBUM_COLUMNS`] over [`ALBUM_JOINS`], a track
//! [`TRACK_COLUMNS`] over [`TRACK_JOINS`], an artist [`ARTIST_COLUMNS`]
//! over [`ARTIST_JOINS`] with its counts from the grouped passes.
//!
//! What a library album, "owned" and a track's recording id mean, once,
//! for every catalog read.
//!
//! - **Live.** An album merged into another (`retired_into_album_id` set)
//!   is never listed, counted or returned. A lookup by its id follows the
//!   alias to the album that holds it now.
//! - **Has files.** An album has files when `has_indexed_track = 1` (kept
//!   by triggers): at least one of its tracks is indexed. Missing tracks
//!   (gone from disk or in the recycle bin) and excluded ones do not count.
//!   Player apps never see a live album without files.
//! - **Listed.** The web UI's lists show owned albums only; every album
//!   still opens by its id.
//! - **Live track.** A track every read shows is indexed and sits on a
//!   live album. Merges retire only emptied albums, so a track left on a
//!   retired one is a leftover no read lists, counts or returns.
//! - **Owned** means live and has files: one definition,
//!   [`droppedneedle_library::owned_album`]. The web UI's lists, their
//!   counts, Check albums, Copies, membership, search's `in_library`, the
//!   catalog pages' local fallback, Discover and follows all read this one
//!   meaning. A release group is owned by the one
//!   definition catalog and acquisition share,
//!   [`droppedneedle_library::owns_group`]. An artist is owned when it is
//!   live and credited on an owned album. Being identified (`linked`) is not
//!   ownership.
//! - **Recording id.** A track's recording id in an answer is its match
//!   row's, else the one in the file's tags: one definition,
//!   [`droppedneedle_library::recording_mbid`], which media and acquire
//!   read too. It is shown and sent, and Weekly Mix finds the library file
//!   for a recording it picked by it; it is never stored as identity and
//!   never used to identify or own anything. The web player sends it with a
//!   play through another server or a YouTube link, and such a play is
//!   filed by the id it carries (`library/src/repairs/plays.rs`).
//! - Every join to an `*_external_identities` table names the provider.
//!
//! Each definition is a macro that expands to a string literal over the
//! aliases it is given, so it fits in `concat!` and in `const` statements.
//! The album predicates write the columns with a unary plus, so an ordered
//! page keeps walking its title or date index instead of the retired one.

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_library::corrections::continuation::CURRENT_TRACK;
use rusqlite::types::Value;

use super::player::{
    AlbumKey, AlbumSequence, AlbumShape, HistoryKey, ItemKind, KeyedBy, PlayedFilter, TextMatch,
    TrackKey, TrackSequence, TrackShape,
};
use super::stores::{AlbumSort, ArtistScope, ArtistSort, TrackSort};
use droppedneedle_library::identity::asked_groups;
use droppedneedle_library::{
    album_can_forget, all_owners, copy_of_group, match_flag_state, named_group_guess,
    not_yet_identified, owns_group, recording_mbid,
};

/// An album that has not been merged into another, over an album alias.
macro_rules! live_album {
    ($album:literal) => {
        concat!("+", $album, ".retired_into_album_id IS NULL")
    };
}

/// An indexed track on a live album, over a track alias. The album is
/// probed by key per track, so a page keeps walking its own index.
macro_rules! live_track {
    ($track:literal) => {
        concat!(
            $track,
            ".availability = 'indexed' AND NOT EXISTS (SELECT 1 FROM local_albums ra \
             WHERE ra.id = ",
            $track,
            ".local_album_id AND +ra.retired_into_album_id IS NOT NULL)"
        )
    };
}

/// The provider every identity join names, over an identity alias.
macro_rules! musicbrainz {
    ($identity:literal) => {
        concat!($identity, ".provider = 'musicbrainz'")
    };
}

/// A track's format as a person or a browser needs it: an MP4 file is AAC or
/// ALAC, and the scan reads a bit depth only from ALAC.
macro_rules! track_codec {
    ($track:literal) => {
        concat!(
            "CASE WHEN ",
            $track,
            ".file_format = 'm4a' AND ",
            $track,
            ".bit_depth IS NOT NULL THEN 'alac' ELSE ",
            $track,
            ".file_format END"
        )
    };
}

/// An owned artist, over an artist alias: live and credited as an album
/// artist on an owned album (primary or co-credited).
macro_rules! owned_artist {
    ($artist:literal) => {
        concat!(
            "(",
            $artist,
            ".retired_into_artist_id IS NULL AND (EXISTS (SELECT 1 FROM local_albums oa \
             WHERE oa.album_artist_id = ",
            $artist,
            ".id AND ",
            $crate::local::sql::owned_album!("oa"),
            ") OR EXISTS (SELECT 1 FROM local_album_artists oc \
             JOIN local_albums ob ON ob.id = oc.local_album_id WHERE oc.local_artist_id = ",
            $artist,
            ".id AND ",
            $crate::local::sql::owned_album!("ob"),
            ")))"
        )
    };
}

pub(crate) use droppedneedle_library::owned_album;
pub(crate) use {live_album, musicbrainz, owned_artist, track_codec};

/// A track an album's track count counts, over a track alias and the
/// album's id column: an indexed track on that album, whoever is credited
/// on it. The album's card, the minimum-tracks filters and an artist's
/// led-album tracks all count this.
macro_rules! album_track {
    ($track:expr, $album_id:expr) => {
        concat!(
            $track,
            ".local_album_id = ",
            $album_id,
            " AND ",
            $track,
            ".availability = 'indexed'"
        )
    };
}

/// Album `$album`'s primary format: its most common indexed track format
/// as [`track_codec!`] names it (ALAC apart from AAC), lowercased; NULL for
/// an album without indexed tracks. Reads use the kept
/// `local_albums.primary_format`, which triggers hold to this rule; the
/// read-model test compares the two. A change to the rule needs a new
/// migration with its refresh and backfill.
#[cfg(test)]
macro_rules! album_primary_format {
    ($album:literal) => {
        concat!(
            "LOWER((SELECT ",
            $crate::local::sql::track_codec!("t2"),
            " AS codec FROM local_tracks t2 WHERE ",
            $crate::local::sql::album_track!("t2", concat!($album, ".id")),
            " GROUP BY codec ORDER BY COUNT(*) DESC, codec LIMIT 1))"
        )
    };
}

/// Album `$album`'s primary bitrate over already-joined indexed tracks
/// `$track`: the rounded average bitrate in kbps of indexed tracks whose
/// codec matches the trigger-kept `$album.primary_format` with a positive
/// bitrate, NULL when none exists.
macro_rules! album_primary_bitrate {
    ($album:literal, $track:literal) => {
        concat!(
            "CAST(ROUND(AVG(CASE WHEN ",
            $track,
            ".bit_rate > 0 AND LOWER(",
            $crate::local::sql::track_codec!($track),
            ") = ",
            $album,
            ".primary_format THEN ",
            $track,
            ".bit_rate END)) AS INTEGER)"
        )
    };
}

/// The album list's track-count filter over an album alias: at least the
/// bound number of [`album_track!`]s, or with the direction 0 fewer, or no
/// bound (NULL). It asks for the track at the bound's place, so it reads
/// that many at most. Binds the bound, the bound less one, then the
/// direction: 1 keeps the albums that reach it, 0 the ones that do not.
macro_rules! album_min_tracks {
    ($album:literal) => {
        concat!(
            "(? IS NULL OR EXISTS (SELECT 1 FROM local_tracks mat WHERE ",
            $crate::local::sql::album_track!("mat", concat!($album, ".id")),
            " LIMIT 1 OFFSET ?) = ?)"
        )
    };
}

/// Whether an album artist, over an artist id column, reaches a number of
/// tracks: the [`album_track!`]s of the distinct owned albums it leads
/// (primary or co-credited), the count its card shows. It asks for the
/// track at the number's place, so it reads that many at most. Binds the
/// number less one.
macro_rules! artist_min_led_tracks {
    ($artist_id:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM (SELECT mla.id AS album_id FROM local_albums mla \
             INDEXED BY idx_local_albums_artist_id WHERE mla.album_artist_id = ",
            $artist_id,
            " AND ",
            $crate::local::sql::owned_album!("mla"),
            " UNION ALL SELECT mlb.id AS album_id FROM local_album_artists mlaa \
             INDEXED BY idx_local_album_artists_reverse \
             JOIN local_albums mlb ON mlb.id = mlaa.local_album_id \
             WHERE mlaa.local_artist_id = ",
            $artist_id,
            " AND mlb.album_artist_id != ",
            $artist_id,
            " AND ",
            $crate::local::sql::owned_album!("mlb"),
            " AND NOT EXISTS (SELECT 1 FROM local_album_artists mlae \
             WHERE mlae.local_album_id = mlaa.local_album_id \
             AND mlae.local_artist_id = mlaa.local_artist_id \
             AND mlae.position < mlaa.position)) owned \
             JOIN local_tracks ml INDEXED BY idx_local_tracks_album_availability ON ",
            $crate::local::sql::album_track!("ml", "owned.album_id"),
            " LIMIT 1 OFFSET ?)"
        )
    };
}

/// Whether a contributor, over an artist id column, reaches a number of
/// appearances: its tracks on live albums someone else leads, as the kept
/// credit pairs count them and its card shows. Binds the number less one.
macro_rules! artist_min_appearances {
    ($artist_id:literal) => {
        concat!(
            "(SELECT COALESCE(SUM(map.indexed_tracks), 0) \
             FROM library_artist_album_credits map WHERE map.local_artist_id = ",
            $artist_id,
            " AND map.live = 1 AND map.appearance = 1) > ?"
        )
    };
}

/// Whether one user rated an item, its kind and id column given, within a
/// span of stars. Binds the user, the fewest stars, then the most.
macro_rules! rated_within {
    ($kind:literal, $item_id:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM catalog_user_ratings ur WHERE ur.user_id = ? \
             AND ur.item_kind = '",
            $kind,
            "' AND ur.item_id = ",
            $item_id,
            " AND ur.rating BETWEEN ? AND ?)"
        )
    };
}

#[cfg(test)]
pub(crate) use album_primary_format;
pub(crate) use album_track;

droppedneedle_kernel::sql! {
    /// Original date from the album's tags, including year or month precision.
    /// Fall back to its indexed year when the original tag is absent or malformed.
    pub(crate) fragment ALBUM_RELEASE_DATE = "a.release_sort_date";
    pub(crate) fragment ALBUM_RELEASE_YEAR = "CAST(substr(" + ALBUM_RELEASE_DATE + ", 1, 4) AS INTEGER)";
    pub(crate) fragment ALBUM_RELEASE_KEY = "COALESCE(" + ALBUM_RELEASE_DATE + ", '')";

    /// One album's aggregate columns over [`ALBUM_JOINS`], apart from its year.
    fragment ALBUM_SUMMARY_COLUMNS = "a.id AS id, a.title AS title, \
        CASE WHEN EXISTS (SELECT 1 FROM local_album_artists laa \
         WHERE laa.local_album_id = a.id AND laa.local_artist_id != a.album_artist_id) \
         THEN COALESCE(NULLIF(a.album_artist_name, ''), an.display_name, '') \
         ELSE COALESCE(an.display_name, a.album_artist_name, '') END AS artist_name, \
        a.album_artist_id AS artist_id, \
        ae.release_group_mbid AS release_group_mbid, ae.release_mbid AS release_mbid, \
        rte.provider_artist_id AS artist_mbid, \
        (ae.local_album_id IS NOT NULL) AS linked, "
        + (named_group_guess!("a.id")) + " AS guess_contradicted, \
        COUNT(t.id) AS track_count, \
        COALESCE(SUM(t.duration_seconds), 0.0) AS total_duration_seconds, \
        COALESCE(SUM(t.file_size_bytes), 0) AS total_size_bytes, "
        + "a.primary_format AS format, "
        + (album_primary_bitrate!("a", "t")) + " AS bit_rate, \
        a.is_compilation AS is_compilation, \
        COALESCE(w.source IN ('folder','embedded'), 0) AS cover_available, \
        CASE WHEN w.source IN ('folder','embedded') THEN w.version END AS art_version, \
        a.created_at / 1000.0 AS date_added, \
        (SELECT c.id FROM library_contribution_drafts c WHERE c.local_album_id = a.id \
         AND c.state NOT IN ('linked','cancelled','stale')) AS contribution_id, \
        (SELECT c.state FROM library_contribution_drafts c WHERE c.local_album_id = a.id \
         AND c.state NOT IN ('linked','cancelled','stale')) AS contribution_state";
    /// The album projection for library views.
    pub(crate) fragment ALBUM_COLUMNS = ALBUM_SUMMARY_COLUMNS + ", " + ALBUM_RELEASE_YEAR + " AS year";
    /// The album projection's joins. Track joins keep indexed tracks only;
    /// a statement over them groups by `a.id`.
    pub(crate) fragment ALBUM_JOINS = (concat!(
        "FROM local_albums a \
         LEFT JOIN local_artists an ON an.id = a.album_artist_id \
         LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND ",
        musicbrainz!("ae"),
        " LEFT JOIN local_artist_external_identities rte \
         ON rte.local_artist_id = a.album_artist_id AND ",
        musicbrainz!("rte"),
        " LEFT JOIN local_album_artwork w ON w.local_album_id = a.id \
         LEFT JOIN local_tracks t ON ",
        album_track!("t", "a.id")
    ));
    /// The album list's filters, shared by its page and its count: listed
    /// albums. Binds: the pattern three times, the artist three times, the decade
    /// three times, the formats (`,flac,mp3,`) twice and whether the album
    /// must have one of them (1) or none (0), the track bound as
    /// [`album_min_tracks!`] binds it, the user whose stars it keeps (or NULL)
    /// and [`rated_within!`]'s binds, the optional album-id JSON array twice,
    /// the optional folded genre three times, `year_from` twice, `year_to`
    /// twice, then the lossless format filter (`? IS NULL`, the comma-wrapped
    /// lossless format list, and `1` for lossless or `0` for lossy).
    pub(crate) fragment ALBUM_FILTER = (owned_album!("a"))
        + " AND (? IS NULL OR a.title_folded LIKE ? ESCAPE '\\' \
         OR a.album_artist_name_folded LIKE ? ESCAPE '\\') \
         AND (? IS NULL OR a.album_artist_id = ? \
         OR EXISTS (SELECT 1 FROM local_album_artists laa \
         WHERE laa.local_album_id = a.id AND laa.local_artist_id = ?)) \
         AND (? IS NULL OR ("
        + ALBUM_RELEASE_YEAR + " >= ? AND " + ALBUM_RELEASE_YEAR + " < ? + 10)) \
         AND (? IS NULL OR (instr(?, ',' || COALESCE(a.primary_format, '') || ',') > 0) = ?) \
         AND " + (album_min_tracks!("a"))
        + " AND (? IS NULL OR " + (rated_within!("album", "a.id"))
        + ") AND (? IS NULL OR a.id IN (SELECT value FROM json_each(?))) \
         AND (? IS NULL OR a.id IN ( \
             SELECT tg.local_album_id \
             FROM local_track_genres g \
             CROSS JOIN local_tracks tg ON tg.id = g.local_track_id AND tg.availability = 'indexed' \
             WHERE g.folded_name = ? \
             UNION ALL \
             SELECT tg2.local_album_id \
             FROM local_tracks tg2 \
             WHERE tg2.genre_folded = ? AND tg2.availability = 'indexed' \
         )) \
         AND (? IS NULL OR " + ALBUM_RELEASE_YEAR + " >= ?) \
         AND (? IS NULL OR " + ALBUM_RELEASE_YEAR + " <= ?) \
         AND (? IS NULL OR (instr(?, ',' || LOWER(COALESCE(a.primary_format, '')) || ',') > 0) = ?) \
         /* album rules */";
    /// Read the bound rule list once for the statement, before checking albums.
    fragment ALBUM_RULE_INPUTS = "WITH album_rules AS MATERIALIZED ( \
         SELECT json_extract(value, '$.field') AS field, json_extract(value, '$.op') AS op, \
            json_extract(value, '$.value') AS argument FROM json_each(?) \
       ), album_rule_account(user_id, required_matches) AS (VALUES (?, ?)) ";
    fragment ALBUM_RULES = " AND (SELECT COUNT(*) FROM album_rules WHERE CASE field \
             WHEN 'rating' THEN EXISTS (SELECT 1 FROM catalog_user_ratings r \
                WHERE r.user_id = (SELECT user_id FROM album_rule_account) AND r.item_kind = 'album' \
                  AND r.item_id = a.id AND CASE op WHEN 'is' THEN r.rating = argument \
                    WHEN 'atLeast' THEN r.rating >= argument ELSE r.rating <= argument END) \
             WHEN 'favorite' THEN argument = EXISTS (SELECT 1 FROM catalog_user_favorites f \
                WHERE f.user_id = (SELECT user_id FROM album_rule_account) AND f.item_kind = 'album' AND f.item_id = a.id) \
             WHEN 'year' THEN " + ALBUM_RELEASE_YEAR + " BETWEEN CASE WHEN op = 'atMost' THEN 1 ELSE argument END \
                AND CASE WHEN op = 'atLeast' THEN 9999 ELSE argument END \
             WHEN 'artist' THEN (a.album_artist_id = argument OR EXISTS (SELECT 1 FROM local_album_artists laa \
                WHERE laa.local_album_id = a.id AND laa.local_artist_id = argument)) \
             WHEN 'genre' THEN (op = 'is') = EXISTS (SELECT 1 FROM local_tracks gt \
                WHERE gt.local_album_id = a.id AND +gt.availability = 'indexed' \
                AND (gt.genre_folded = argument OR EXISTS (SELECT 1 FROM local_track_genres g \
                    WHERE g.local_track_id = gt.id AND g.folded_name = argument))) \
                AND (op = 'is' OR EXISTS (SELECT 1 FROM local_tracks gt \
                    WHERE gt.local_album_id = a.id AND +gt.availability = 'indexed' \
                    AND (gt.genre_folded <> '' OR EXISTS (SELECT 1 FROM local_track_genres g \
                        WHERE g.local_track_id = gt.id AND g.folded_name <> '')))) \
         END) >= (SELECT required_matches FROM album_rule_account)";
    /// Owned copies whose edition is accepted (a release, no match flag,
    /// no custom edition), so a guess never counts tracks of a release the
    /// files may not be: each copy's release and indexed file count, in
    /// release order so copies of one edition read its document once.
    pub(crate) ALBUMS_WITH_EDITIONS = (concat!(
        "SELECT a.id AS album_id, ae.release_mbid AS release_mbid, \
         (SELECT COUNT(*) FROM local_tracks t WHERE ",
        album_track!("t", "a.id"),
        ") AS indexed_count FROM local_album_external_identities ae \
         JOIN local_albums a ON a.id = ae.local_album_id WHERE ",
        musicbrainz!("ae"), " AND ", droppedneedle_library::accepted!("ae"), " AND ",
        owned_album!("a"),
        " ORDER BY ae.release_mbid"
    ));
    pub(crate) row AlbumWithEdition for [ALBUMS_WITH_EDITIONS] {
        album_id: String,
        release_mbid: String,
        indexed_count: i64,
    }
    /// What the missing-tracks list is worked out from: the catalog
    /// revision and the newest release document on file, by its row and
    /// fetch time (a document written again may take the row of the one it
    /// replaced). Rows of `library_management_metadata_snapshots` are only
    /// ever inserted or deleted.
    pub(crate) MISSING_TRACKS_INPUTS = "SELECT COALESCE((SELECT value \
        FROM library_catalog_revision WHERE singleton = 1), 0) AS catalog_revision, \
        s.rowid AS snapshot_row, s.fetched_at AS snapshot_fetched_at \
        FROM (SELECT 1) LEFT JOIN (SELECT rowid, fetched_at \
        FROM library_management_metadata_snapshots ORDER BY rowid DESC LIMIT 1) s ON 1";
    pub(crate) row MissingTracksInputs for [MISSING_TRACKS_INPUTS] {
        catalog_revision: i64,
        snapshot_row: Option<i64>,
        snapshot_fetched_at: Option<Millis>,
    }
    /// How many albums with files each primary format has, most first,
    /// from the kept `primary_format` (`album_primary_format!`'s rule).
    pub(crate) ALBUM_FORMAT_COUNTS = (concat!(
        "SELECT a.primary_format AS format, COUNT(*) FROM local_albums a WHERE ",
        owned_album!("a"),
        " AND a.primary_format IS NOT NULL GROUP BY 1 ORDER BY 2 DESC, 1"
    ));
    /// A shuffle seed's three numbers as one row `s` beside the rows a
    /// random list shuffles, from [`shuffle_values`].
    pub(crate) fragment SHUFFLE_SEED = " CROSS JOIN (SELECT ? AS sa, ? AS sb, ? AS sk) s";
    /// One page of the album list's keys, one statement per sort and
    /// direction, from the start or after a cursor.
    family ALBUM_PAGE = album_page;
    /// The key of the album at a position in the list: the first page's
    /// walk, one row past that many.
    family ALBUM_KEY_AT = album_key_at;
    /// The letter a name order files a row under, from the row's first key
    /// `k0`: 0 for no text or a first character before `a`, 1 to 26 for `a`
    /// to `z`, 27 for one after `z`. Text sorts by its bytes, so each
    /// letter's rows follow one another in the list.
    pub(crate) fragment LETTER_BUCKET = "CASE WHEN k0 IS NULL OR k0 < 'a' THEN 0 \
        WHEN k0 >= '{' THEN 27 ELSE unicode(k0) - 96 END";
    /// How many albums each letter files, over the first page's walk.
    family ALBUM_LETTERS = album_letters;
    /// The album projection for a page of ids.
    family ALBUM_ROWS = album_rows;
    /// The album list's total.
    pub(crate) ALBUM_COUNT = "SELECT COUNT(*) FROM local_albums a WHERE " + ALBUM_FILTER;
    /// One user's (bound) favourite albums `a`, read from the favourites
    /// `fav` first: a handful of hearts never walks the whole catalog.
    pub(crate) fragment FAVORITE_ALBUMS = "catalog_user_favorites fav CROSS JOIN local_albums a \
        ON a.id = fav.item_id AND fav.item_kind = 'album' AND fav.user_id = ?";
    /// One page of a user's favourite albums, as [`ALBUM_PAGE`] with the
    /// user bound first.
    family FAVORITE_ALBUM_PAGE = favorite_album_page;
    /// How many of the album list a user favorited: the user, then the
    /// filter.
    pub(crate) FAVORITE_ALBUM_COUNT = "SELECT COUNT(*) FROM " + FAVORITE_ALBUMS + " WHERE "
        + ALBUM_FILTER;
    /// One live album by id.
    pub(crate) ALBUM_BY_ID = "SELECT " + ALBUM_COLUMNS + " " + ALBUM_JOINS
        + " WHERE a.id = ? AND " + (live_album!("a")) + " GROUP BY a.id";
    /// What only an album's own page shows: its revisions, its newest
    /// pending identification review, whether its grouping is locked, and
    /// whether it can be forgotten.
    pub(crate) ALBUM_PAGE_STATE = "SELECT a.row_revision AS row_revision, \
        a.listing_revision AS listing_revision, \
        (SELECT r.id FROM library_identify_reviews r \
         WHERE r.local_album_id = a.id AND r.state = 'pending' \
         ORDER BY r.created_at DESC, r.id LIMIT 1) AS pending_review_id, \
        a.grouping_locked = 1 AS grouping_locked, \
        " + (album_can_forget!("a")) + " AS can_forget \
        FROM local_albums a WHERE a.id = ?";
    /// Revisions, pending review, grouping lock and forget eligibility for one album page.
    pub(crate) row AlbumPageStateRow for [ALBUM_PAGE_STATE] {
        row_revision: i64,
        listing_revision: i64,
        pending_review_id: Option<String>,
        grouping_locked: bool,
        can_forget: bool,
    }
    /// Why library management leaves an album's files alone: a person's
    /// exclusion first, else the app's step back.
    pub(crate) MANAGEMENT_HOLD = "SELECT 'your_choice' AS kind, \
        excluded_at AS held_at, \
        row_revision AS exclusion_revision, 0 AS handing_back \
        FROM library_management_exclusions WHERE local_album_id = ?1 \
        UNION ALL \
        SELECT cause, noticed_at, NULL, handed_back_at IS NOT NULL \
        FROM library_album_takeovers WHERE local_album_id = ?1 \
        AND NOT EXISTS (SELECT 1 FROM library_management_exclusions \
        WHERE local_album_id = ?1) LIMIT 1";
    /// The album one release group (`?1`, any case) opens.
    pub(crate) ALBUM_BY_GROUP = "SELECT " + ALBUM_COLUMNS + " " + ALBUM_JOINS
        + " WHERE a.id = (" + (copy_of_group!("= lower(?1)")) + ") GROUP BY a.id";
    /// Other listed albums of an album's release group, oldest first. The
    /// provider term on `ae` drops the left join, so the lowered group index
    /// is searched instead of every album.
    pub(crate) ALBUM_COPIES = "SELECT " + ALBUM_COLUMNS + " " + ALBUM_JOINS
        + " WHERE " + (musicbrainz!("ae")) + " AND lower(ae.release_group_mbid) = \
        (SELECT lower(i.release_group_mbid) FROM local_album_external_identities i \
         WHERE i.local_album_id = ? AND " + (musicbrainz!("i")) + ") \
        AND a.id != ? AND " + (owned_album!("a"))
        + " GROUP BY a.id ORDER BY a.created_at ASC, a.id ASC";
    /// A page of the listed albums an artist leads, by title.
    family LED_ALBUM_PAGE = led_album_page;
    /// How many listed albums an artist leads, from the trigger-kept counts.
    pub(crate) LED_ALBUM_COUNT = "SELECT COALESCE((SELECT album_count \
        FROM library_artist_counts WHERE local_artist_id = ?), 0)";
    /// Live albums an artist appears on without leading, from the kept
    /// artist-album credit pairs (`idx_artist_album_credits_appearances`).
    pub(crate) fragment APPEARANCE_FILTER = "a.id IN (SELECT p.local_album_id \
        FROM library_artist_album_credits p \
        WHERE p.local_artist_id = ? AND p.appearance = 1)";
    /// A page of an artist's appearances, by title.
    family APPEARANCE_PAGE = appearance_page;
    /// How many albums an artist appears on, from the trigger-kept counts.
    pub(crate) APPEARANCE_COUNT = "SELECT COALESCE((SELECT appearance_count \
        FROM library_artist_counts WHERE local_artist_id = ?), 0)";
    /// The newest owned albums' ids, walking the creation index.
    pub(crate) RECENT_ALBUM_IDS = "SELECT a.id FROM local_albums a WHERE "
        + (owned_album!("a")) + " ORDER BY a.created_at DESC, a.id DESC LIMIT ?";
    /// Owned albums per decade, oldest first, walking
    /// `idx_local_albums_release_sort_newest` for dated rows.
    pub(crate) DECADES = "SELECT (" + ALBUM_RELEASE_YEAR + " / 10 * 10) AS decade, \
        COUNT(*) AS album_count FROM local_albums a \
        WHERE a.retired_into_album_id IS NULL AND a.has_indexed_track = 1 \
        AND " + ALBUM_RELEASE_KEY + " > '' \
        GROUP BY decade ORDER BY decade ASC";
    /// Newest owned album in `[?1, ?2)` carrying local artwork, walking
    /// `idx_local_albums_release_sort_newest` and stopping at the first match.
    pub(crate) DECADE_COVER_LOCAL = "SELECT a.id FROM local_albums a \
        WHERE a.retired_into_album_id IS NULL AND a.has_indexed_track = 1 \
        AND " + ALBUM_RELEASE_KEY + " >= printf('%04d', ?1) \
        AND " + ALBUM_RELEASE_KEY + " < printf('%04d', ?2) \
        AND EXISTS ( \
            SELECT 1 FROM local_album_artwork w \
            WHERE w.local_album_id = a.id AND w.source IN ('folder', 'embedded') \
        ) \
        ORDER BY " + ALBUM_RELEASE_KEY + " DESC, a.created_at DESC, a.id DESC \
        LIMIT 1";
    /// Newest owned album in `[?1, ?2)` linked to a MusicBrainz release group,
    /// walking `idx_local_albums_release_sort_newest` and stopping at the first match.
    pub(crate) DECADE_COVER_GROUP = "SELECT a.id FROM local_albums a \
        WHERE a.retired_into_album_id IS NULL AND a.has_indexed_track = 1 \
        AND " + ALBUM_RELEASE_KEY + " >= printf('%04d', ?1) \
        AND " + ALBUM_RELEASE_KEY + " < printf('%04d', ?2) \
        AND EXISTS ( \
            SELECT 1 FROM local_album_external_identities ae \
            WHERE ae.local_album_id = a.id AND " + (musicbrainz!("ae")) + " \
            AND trim(ae.release_group_mbid) != '' \
        ) \
        ORDER BY " + ALBUM_RELEASE_KEY + " DESC, a.created_at DESC, a.id DESC \
        LIMIT 1";

    /// One track's columns over [`TRACK_JOINS`].
    pub(crate) fragment TRACK_COLUMNS = (concat!(
        "t.id AS id, t.title AS title, \
         t.local_album_id AS album_id, t.album_title AS album_title, \
         COALESCE(t.artist_name, '') AS artist_name, \
         ta.local_artist_id AS artist_id, \
         COALESCE(t.album_artist_name, '') AS album_artist_name, \
         tal.album_artist_id AS album_artist_id, ",
        recording_mbid!("tri", "t"),
        " AS recording_mbid, tgi.release_group_mbid AS release_group_mbid, \
         tai.provider_artist_id AS artist_mbid, tbi.provider_artist_id AS album_artist_mbid, \
         t.disc_number AS disc_number, t.track_number AS track_number, t.year AS year, \
         COALESCE((SELECT g.name FROM local_track_genres g \
         WHERE g.local_track_id = t.id ORDER BY g.position LIMIT 1), t.genre) AS genre, \
         t.duration_seconds AS duration_seconds, ",
        track_codec!("t"),
        " AS format, \
         t.bit_rate AS bit_rate, t.sample_rate AS sample_rate, \
         t.bit_depth AS bit_depth, t.channels AS channels, \
         t.file_size_bytes AS file_size_bytes, t.imported_at / 1000.0 AS date_added, \
         COALESCE(w.source IN ('folder','embedded'), 0) AS cover_available, \
         t.row_revision AS row_revision"
    ));
    /// The track projection's joins. A statement adds the availability
    /// filter. Every join after the first credit is a primary-key lookup per
    /// row, so pages keep walking their driving index. The track artist's
    /// MusicBrainz id falls back to the album artist's when the track
    /// carries no credit.
    pub(crate) fragment TRACK_JOINS = "FROM local_tracks t " + TRACK_LOOKUPS;
    /// The lookups of [`TRACK_JOINS`] after the track table `t`.
    pub(crate) fragment TRACK_LOOKUPS = "LEFT JOIN local_track_artists ta \
            ON ta.local_track_id = t.id AND ta.position = 0 \
        LEFT JOIN local_album_artwork w ON w.local_album_id = t.local_album_id \
        LEFT JOIN local_albums tal ON tal.id = t.local_album_id \
        LEFT JOIN local_track_external_identities tri \
            ON tri.local_track_id = t.id AND tri.provider = 'musicbrainz' \
        LEFT JOIN local_album_external_identities tgi \
            ON tgi.local_album_id = t.local_album_id AND tgi.provider = 'musicbrainz' \
        LEFT JOIN local_artist_external_identities tai \
            ON tai.local_artist_id = COALESCE(ta.local_artist_id, tal.album_artist_id) \
            AND tai.provider = 'musicbrainz' \
        LEFT JOIN local_artist_external_identities tbi \
            ON tbi.local_artist_id = tal.album_artist_id AND tbi.provider = 'musicbrainz'";
    // Each rule contributes at most one hit per track, even if a genre
    // matches both the tags and the legacy column. Positive rules seek
    // their catalog indexes; the two exclusion rules check for absence.
    TRACK_RULE_MATCHES = "WITH rules AS MATERIALIZED ( \
            SELECT key AS rule_id, json_extract(value, '$.field') AS field, \
                json_extract(value, '$.op') AS op, json_extract(value, '$.value') AS argument \
            FROM json_each(?) \
        ), account(user_id, now_ms) AS (SELECT ?, ?), \
        history_bounds AS (SELECT MAX(field = 'plays') AS count_plays, \
            MAX(CASE WHEN field = 'lastPlayed' THEN argument END) AS days FROM rules), \
        history AS MATERIALIZED ( \
            SELECT h.local_track_id AS track_id, COUNT(*) AS plays, MAX(h.played_at) AS last_played \
            FROM history_bounds b CROSS JOIN library_play_history h INDEXED BY idx_play_history_user_track \
            WHERE b.count_plays AND h.user_id = (SELECT user_id FROM account) \
                AND h.local_track_id IS NOT NULL GROUP BY h.local_track_id \
            UNION ALL \
            SELECT h.local_track_id, 0, MAX(h.played_at) \
            FROM history_bounds b CROSS JOIN library_play_history h INDEXED BY idx_target_history_user_played \
            WHERE NOT b.count_plays AND b.days IS NOT NULL AND h.local_track_id IS NOT NULL \
                AND h.user_id = (SELECT user_id FROM account) \
                AND h.played_at >= (SELECT now_ms FROM account) - b.days * 86400000 \
            GROUP BY h.local_track_id \
        ), hits(rule_id, track_id) AS ( \
            SELECT rule_id, r.item_id FROM rules CROSS JOIN catalog_user_ratings r \
            WHERE field = 'rating' AND r.user_id = (SELECT user_id FROM account) \
                AND r.item_kind = 'track' AND CASE op WHEN 'is' THEN r.rating = argument \
                    WHEN 'atLeast' THEN r.rating >= argument WHEN 'atMost' THEN r.rating <= argument END \
            UNION ALL \
            SELECT rule_id, f.item_id FROM rules CROSS JOIN catalog_user_favorites f \
            WHERE field = 'favorite' AND argument = 1 AND f.item_kind = 'track' \
                AND f.user_id = (SELECT user_id FROM account) \
            UNION ALL \
            SELECT rule_id, x.id FROM rules CROSS JOIN local_tracks x \
            WHERE field = 'favorite' AND argument = 0 AND x.availability = 'indexed' AND NOT EXISTS ( \
                SELECT 1 FROM catalog_user_favorites f WHERE f.user_id = (SELECT user_id FROM account) \
                    AND f.item_kind = 'track' AND f.item_id = x.id \
            ) \
            UNION ALL \
            SELECT rule_id, a.local_track_id FROM rules CROSS JOIN local_track_artists a \
            WHERE field = 'artist' AND a.local_artist_id = argument \
            UNION ALL \
            SELECT rule_id, plays_by_track.track_id FROM rules CROSS JOIN history plays_by_track \
            WHERE (field = 'plays' AND CASE op WHEN 'is' THEN plays_by_track.plays = argument \
                WHEN 'atLeast' THEN plays_by_track.plays >= argument WHEN 'atMost' THEN plays_by_track.plays <= argument END) \
                OR (field = 'lastPlayed' AND CASE op WHEN 'within' THEN plays_by_track.last_played >= \
                    (SELECT now_ms FROM account) - argument * 86400000 \
                WHEN 'olderThan' THEN plays_by_track.last_played < \
                    (SELECT now_ms FROM account) - argument * 86400000 END) \
            UNION ALL \
            SELECT rule_id, x.id FROM rules CROSS JOIN local_tracks x \
            WHERE ((field = 'plays' AND (op = 'atMost' OR argument = 0)) \
                OR (field = 'lastPlayed' AND op = 'olderThan')) AND x.availability = 'indexed' \
                AND NOT EXISTS (SELECT 1 FROM history plays_by_track WHERE plays_by_track.track_id = x.id) \
            UNION ALL \
            SELECT rule_id, x.id FROM rules CROSS JOIN local_tracks x \
            WHERE field = 'year' AND x.year BETWEEN \
                CASE WHEN op = 'atMost' THEN 1 ELSE argument END AND \
                CASE WHEN op = 'atLeast' THEN 9999 ELSE argument END \
            UNION ALL \
            SELECT rule_id, g.local_track_id FROM rules CROSS JOIN local_track_genres g \
            WHERE field = 'genre' AND op = 'is' AND g.folded_name = argument \
            UNION ALL \
            SELECT rule_id, x.id FROM rules CROSS JOIN local_tracks x \
            WHERE field = 'genre' AND op = 'is' AND x.genre_folded = argument \
            UNION ALL \
            SELECT rule_id, x.id FROM rules CROSS JOIN local_tracks x \
            WHERE field = 'genre' AND op = 'isNot' AND x.availability = 'indexed' AND x.genre_folded IS NOT argument \
                AND (x.genre_folded <> '' OR EXISTS ( \
                    SELECT 1 FROM local_track_genres g WHERE g.local_track_id = x.id AND g.folded_name <> '' \
                )) AND NOT EXISTS ( \
                    SELECT 1 FROM local_track_genres g \
                    WHERE g.local_track_id = x.id AND g.folded_name = argument \
                ) \
        ) SELECT track_id FROM hits GROUP BY track_id HAVING COUNT(DISTINCT rule_id) >= ?";
    /// The album, artist, genre, format, rating and lossless filters of the
    /// track list, after its text filter: the album twice, the artist twice,
    /// the genre three times, the formats (`,flac,alac,`, as [`track_codec!`]
    /// names them) twice and whether the track must be in one of them (1)
    /// or none (0), the user whose stars it keeps (or NULL) and
    /// [`rated_within!`]'s binds, then the lossless codec filter (`? IS NULL`,
    /// the comma-wrapped lossless codec list, and `1` for lossless or `0` for
    /// lossy).
    pub(crate) fragment TRACK_SCOPE = " AND (? IS NULL OR t.local_album_id = ?) \
        AND (? IS NULL OR EXISTS (SELECT 1 FROM local_track_artists x \
        WHERE x.local_track_id = t.id AND x.local_artist_id = ?)) \
        AND (? IS NULL OR EXISTS (SELECT 1 FROM local_track_genres g \
        WHERE g.local_track_id = t.id AND g.folded_name = ?) \
        OR t.genre_folded = ?) \
        AND (? IS NULL OR (instr(?, ',' || LOWER(" + (track_codec!("t")) + ") || ',') > 0) = ?) \
        AND (? IS NULL OR " + (rated_within!("track", "t.id")) + ") \
        AND (? IS NULL OR (instr(?, ',' || LOWER(" + (track_codec!("t")) + ") || ',') > 0) = ?) /* track rules */";
    /// A live track `t`: indexed, on a live album.
    pub(crate) fragment LIVE_TRACK = (live_track!("t"));
    /// [`LIVE_TRACK`] for a walk over many tracks' keys. An album is emptied
    /// before it is retired, so a retired album almost never holds an
    /// indexed track; while none does, the album probe is skipped and the
    /// walk reads its index alone, never a track's row. `>= ''` is every
    /// retired album (the column is text) and seeks its index, where
    /// `IS NOT NULL` would scan the albums.
    pub(crate) fragment LIVE_TRACK_WALK = (concat!(
        "t.availability = 'indexed' AND (NOT EXISTS (SELECT 1 FROM local_albums ra \
         CROSS JOIN local_tracks rt ON rt.local_album_id = ra.id \
         AND rt.availability = 'indexed' WHERE ra.retired_into_album_id >= '') OR ",
        live_track!("t"),
        ")"
    ));
    /// The track list's text filter as a substring match, after the live
    /// test: the pattern four times.
    pub(crate) fragment TRACK_TEXT_LIKE = " AND (? IS NULL OR t.title_folded LIKE ? ESCAPE '\\' \
        OR t.artist_name_folded LIKE ? ESCAPE '\\' \
        OR t.album_title_folded LIKE ? ESCAPE '\\')";
    /// The track list's text filter as a substring match on live tracks.
    pub(crate) fragment TRACK_LIKE = LIVE_TRACK + TRACK_TEXT_LIKE;
    /// Tracks whose text matches an FTS expression. The FTS rowid is the
    /// track's `search_key`.
    pub(crate) fragment TRACK_TEXT_MATCH =
        "t.search_key IN (SELECT rowid FROM local_tracks_fts WHERE local_tracks_fts MATCH ?)";
    /// One short word that must appear in the title, artist or album.
    pub(crate) fragment TRACK_WORD_LIKE = " AND (t.title_folded LIKE ? ESCAPE '\\' \
        OR t.artist_name_folded LIKE ? ESCAPE '\\' OR t.album_title_folded LIKE ? ESCAPE '\\')";
    /// True when any track text matches an FTS expression.
    pub(crate) fragment TRACK_MISS_ORACLE =
        "SELECT EXISTS(SELECT 1 FROM local_tracks_fts WHERE local_tracks_fts MATCH ?)";
    /// The miss oracle: no match means an empty page whatever else narrows.
    pub(crate) TRACK_MISS = TRACK_MISS_ORACLE;
    /// A page of the track list on the substring match.
    family TRACK_PAGE_LIKE = track_page_like;
    /// A page of the track list on the FTS index, with its short words.
    family TRACK_PAGE_WORDS = track_page_words;
    /// The key of the track at a position in the list on the substring
    /// match: the first page's binds, then 1 and the position.
    family TRACK_KEY_AT_LIKE = track_key_at_like;
    /// The key of the track at a position in the list on the FTS index.
    family TRACK_KEY_AT_WORDS = track_key_at_words;
    /// How many tracks each letter files on the substring match.
    family TRACK_LETTERS_LIKE = track_letters_like;
    /// How many tracks each letter files on the FTS index.
    family TRACK_LETTERS_WORDS = track_letters_words;
    /// The track list's total on the substring match.
    pub(crate) TRACK_COUNT_LIKE = "SELECT COUNT(*) FROM local_tracks t WHERE " + TRACK_LIKE
        + TRACK_SCOPE;
    /// The track list's total on the FTS index.
    family TRACK_COUNT_WORDS = track_count_words;
    /// One user's (bound) favourite tracks `t`, read from the favourites
    /// `fav` first: a handful of hearts never walks the whole catalog.
    pub(crate) fragment FAVORITE_TRACKS = "catalog_user_favorites fav CROSS JOIN local_tracks t \
        ON t.id = fav.item_id AND fav.item_kind = 'track' AND fav.user_id = ?";
    /// A page of a user's favourite tracks on the substring match, the user
    /// bound first.
    family FAVORITE_TRACK_PAGE_LIKE = favorite_track_page_like;
    /// A page of a user's favourite tracks on the FTS index, the user bound
    /// first.
    family FAVORITE_TRACK_PAGE_WORDS = favorite_track_page_words;
    /// How many of the track list a user favorited on the substring match.
    pub(crate) FAVORITE_TRACK_COUNT_LIKE = "SELECT COUNT(*) FROM " + FAVORITE_TRACKS + " WHERE "
        + TRACK_LIKE + TRACK_SCOPE;
    /// How many of the track list a user favorited on the FTS index.
    family FAVORITE_TRACK_COUNT_WORDS = favorite_track_count_words;
    /// Every indexed track, from the maintained per-format totals.
    pub(crate) TRACK_TOTAL = "SELECT COALESCE(SUM(indexed_tracks), 0) \
        FROM catalog_track_format_stats";
    /// One live track by the id it has now.
    pub(crate) TRACK_BY_ID = "SELECT " + TRACK_COLUMNS + " " + TRACK_JOINS
        + " WHERE t.id = (" + CURRENT_TRACK + ") AND " + LIVE_TRACK;
    /// Whether one live track's file carries lyrics.
    pub(crate) TRACK_HAS_LYRICS = "SELECT EXISTS (SELECT 1 FROM local_tracks t \
        JOIN local_track_lyrics l ON l.local_track_id = t.id \
        WHERE t.id = (" + CURRENT_TRACK + ") AND " + LIVE_TRACK + ")";
    /// The identity of every live track, for matching an imported
    /// playlist: id, root-relative path, folded title, folded artist and
    /// folded album.
    pub(crate) IMPORT_TRACKS = "SELECT t.id, t.relative_path, t.title_folded, \
         t.artist_name_folded, t.album_title_folded FROM local_tracks t \
         WHERE " + LIVE_TRACK;
    /// One live track as the playlist import matches it.
    pub(crate) row ImportTrack for [IMPORT_TRACKS] {
        id: String,
        relative_path: String,
        title_folded: String,
        artist_name_folded: Option<String>,
        album_title_folded: String,
    }
    /// A page of an album's indexed tracks, disc and track order.
    pub(crate) ALBUM_TRACKS = "SELECT " + TRACK_COLUMNS + " " + TRACK_JOINS
        + " WHERE t.local_album_id = ? AND t.availability = 'indexed' \
        ORDER BY t.disc_number ASC, t.track_number ASC, t.id ASC LIMIT ? OFFSET ?";
    /// How many indexed tracks an album holds.
    pub(crate) ALBUM_TRACK_COUNT = "SELECT COUNT(*) FROM local_tracks t \
        WHERE t.local_album_id = ? AND t.availability = 'indexed'";
    /// The indexed tracks of several albums, by album, disc and track.
    family ALBUM_TRACKS_IN = album_tracks_in;
    /// Which of some release groups a live album with art of its own is
    /// identified as.
    family GROUP_ART_IN = group_art_in;
    /// Which of some artists lead or are credited on a live album with
    /// indexed tracks and art of its own.
    family ARTIST_ART_IN = artist_art_in;
    /// Genres by track count, name tiebreak.
    pub(crate) GENRES = "WITH tagged(track_id, album_id, folded, name) AS ( \
        SELECT g.local_track_id, t.local_album_id, g.folded_name, g.name \
        FROM local_track_genres g \
        JOIN local_tracks t ON t.id = g.local_track_id AND " + LIVE_TRACK + " \
        UNION \
        SELECT t.id, t.local_album_id, t.genre_folded, t.genre FROM local_tracks t \
        WHERE " + LIVE_TRACK + " AND t.genre_folded IS NOT NULL AND t.genre_folded != '') \
        SELECT g.folded AS folded_name, MIN(g.name) AS name, \
        COUNT(DISTINCT g.track_id) AS track_count, \
        COUNT(DISTINCT g.album_id) AS album_count \
        FROM tagged g \
        GROUP BY g.folded ORDER BY track_count DESC, name ASC";
    /// The newest imports.
    pub(crate) NEWEST_TRACKS = "SELECT " + TRACK_COLUMNS + " " + TRACK_JOINS
        + " WHERE " + LIVE_TRACK + " ORDER BY t.imported_at DESC, t.id ASC LIMIT ?";
    /// The oldest imports.
    pub(crate) OLDEST_TRACKS = "SELECT " + TRACK_COLUMNS + " " + TRACK_JOINS
        + " WHERE " + LIVE_TRACK + " ORDER BY t.imported_at ASC, t.id ASC LIMIT ?";
    /// A uniform random pick of live track ids over the narrow search-key
    /// index, reading the wide rows for the picked page alone.
    pub(crate) RANDOM_TRACK_IDS = "SELECT pt.id FROM ( \
        SELECT t.search_key AS k, RANDOM() AS o FROM local_tracks t \
        WHERE " + LIVE_TRACK_WALK + " ORDER BY o, k LIMIT ?) p \
        CROSS JOIN local_tracks pt WHERE pt.search_key = p.k ORDER BY p.o, p.k";
    /// A uniform random pick of live track ids from one decade (bound twice,
    /// then the limit).
    pub(crate) RANDOM_TRACK_IDS_DECADE = "SELECT pt.id FROM ( \
        SELECT t.search_key AS k, RANDOM() AS o FROM local_tracks t \
        WHERE " + LIVE_TRACK + " AND t.year >= ? AND t.year < ? + 10 \
        ORDER BY o, k LIMIT ?) p \
        CROSS JOIN local_tracks pt WHERE pt.search_key = p.k ORDER BY p.o, p.k";
    /// The track projection for picked ids.
    family TRACKS_IN = tracks_in;

    /// One artist's identity columns over [`ARTIST_JOINS`]. Counts come
    /// from the grouped passes, so a page pays one pass, not a correlated
    /// subquery per row.
    pub(crate) fragment ARTIST_COLUMNS = "r.id AS id, r.display_name AS name, \
        e.provider_artist_id AS artist_mbid, (e.local_artist_id IS NOT NULL) AS linked, \
        r.created_at / 1000.0 AS date_added, " + ARTIST_DISAMBIGUATION;
    /// MusicBrainz's note on artist `r`'s linked artist (`e`), as
    /// identification stored it, while another live ordinary record has
    /// the same folded name: what tells two of one name apart.
    pub(crate) fragment ARTIST_DISAMBIGUATION = "(SELECT NULLIF(c.disambiguation, '') \
        FROM library_identify_artist_id_checks c WHERE c.artist_mbid = lower(e.provider_artist_id) \
        AND EXISTS (SELECT 1 FROM local_artists o WHERE o.folded_name = r.folded_name \
         AND o.id <> r.id AND o.retired_into_artist_id IS NULL \
         AND o.kind <> 'various_artists')) AS disambiguation";
    /// The artist projection's joins.
    pub(crate) fragment ARTIST_JOINS = "FROM local_artists r " + ARTIST_IDENTITY;
    /// The artist `r`'s MusicBrainz link, `e`.
    pub(crate) fragment ARTIST_IDENTITY = (concat!(
        "LEFT JOIN local_artist_external_identities e ON e.local_artist_id = r.id AND ",
        musicbrainz!("e")
    ));
    /// Artists leading at least one owned album (primary or co-credited).
    pub(crate) fragment LED_PREDICATE = (concat!(
        "(EXISTS (SELECT 1 FROM local_albums la WHERE la.album_artist_id = r.id AND ",
        owned_album!("la"),
        ") OR EXISTS (SELECT 1 FROM local_album_artists laa \
         JOIN local_albums lb ON lb.id = laa.local_album_id \
         WHERE laa.local_artist_id = r.id AND ",
        owned_album!("lb"),
        "))"
    ));
    /// Artists credited on an owned album or on an indexed track of a live
    /// one, or leading an owned album. The unary plus on `availability`
    /// keeps the track probe on the artist's credits, not a walk over
    /// every indexed track.
    pub(crate) fragment CREDITED_PREDICATE = (concat!(
        "(EXISTS (SELECT 1 FROM local_album_artists laa \
         JOIN local_albums lca ON lca.id = laa.local_album_id \
         WHERE laa.local_artist_id = r.id AND ",
        owned_album!("lca"),
        ") OR EXISTS (SELECT 1 FROM local_track_artists lta \
         JOIN local_tracks lct ON lct.id = lta.local_track_id \
         JOIN local_albums lcb ON lcb.id = lct.local_album_id \
         WHERE lta.local_artist_id = r.id AND +lct.availability = 'indexed' AND ",
        live_album!("lcb"),
        ") OR ",
        "EXISTS (SELECT 1 FROM local_albums la WHERE la.album_artist_id = r.id AND ",
        owned_album!("la"),
        "))"
    ));
    /// Artists appearing on a live album someone else leads, as the kept
    /// credit pairs count them and the contributor card shows.
    pub(crate) fragment APPEARS_PREDICATE = "EXISTS (SELECT 1 FROM library_artist_album_credits pa \
         WHERE pa.local_artist_id = r.id AND pa.appearance = 1)";
    /// Artists leading an album or credited on a live track, with the
    /// leading half written `(LED)`.
    pub(crate) fragment WITH_MUSIC_PREDICATE = (concat!(
        "((LED) OR EXISTS (SELECT 1 \
         FROM local_track_artists lta JOIN local_tracks lt ON lt.id = lta.local_track_id \
         WHERE lta.local_artist_id = r.id AND ",
        live_track!("lt"),
        "))"
    ));
    /// One page of artist keys in a scope, one statement per scope, sort
    /// and direction, from the start or after a cursor.
    family ARTIST_PAGE = artist_page_shapes;
    /// One page of artist ids at an offset, for the player apps, which
    /// page by offset.
    family ARTIST_OFFSET_PAGE = artist_offset_page;
    /// The artist projection for a page of ids.
    family ARTIST_ROWS = artist_rows;
    /// Owned albums led per artist id and their tracks.
    family ARTIST_ALBUM_COUNTS = artist_album_counts;
    /// Indexed credited tracks, appearance albums and appearance tracks per
    /// artist id.
    family ARTIST_CREDIT_COUNTS = artist_credit_counts;
    /// Credited, leading and contributing artists among the trigger-kept
    /// `library_artist_counts` rows read.
    pub(crate) fragment ARTIST_TOTAL_COLUMNS = "SELECT \
        COUNT(*) AS total, \
        COALESCE(SUM(CASE WHEN s.album_count > 0 THEN 1 ELSE 0 END), 0) AS led, \
        COALESCE(SUM(CASE WHEN s.album_count = 0 OR s.appearance_count > 0 THEN 1 ELSE 0 END), 0) AS contributors ";
    /// Live artists matching the name filter (bound twice).
    pub(crate) fragment ARTIST_NAME_FILTER = " WHERE r.retired_into_artist_id IS NULL \
        AND (? IS NULL OR r.folded_name LIKE ? ESCAPE '\\')";
    /// The artist list's totals: credited, leading and contributing artists
    /// matching the name filter (bound twice).
    pub(crate) ARTIST_TOTALS = ARTIST_TOTAL_COLUMNS
        + "FROM library_artist_counts s WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\')";
    /// One user's (bound) favourite artists `r`, read from the favourites
    /// `fav` first.
    pub(crate) fragment FAVORITE_ARTISTS = "catalog_user_favorites fav CROSS JOIN local_artists r \
        ON r.id = fav.item_id AND fav.item_kind = 'artist' AND fav.user_id = ?";
    /// The artist list's totals among a user's favourites: the user, then
    /// the name filter.
    pub(crate) FAVORITE_ARTIST_TOTALS = ARTIST_TOTAL_COLUMNS
        + "FROM catalog_user_favorites fav \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
         WHERE fav.item_kind = 'artist' AND fav.user_id = ? \
         AND (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\')";
    /// One page of a user's favourite artists in a scope, the user bound
    /// first.
    family FAVORITE_ARTIST_PAGE = favorite_artist_page_shapes;
    /// How many of a user's favourite artists one scope holds.
    family FAVORITE_ARTIST_SCOPE_COUNT = favorite_artist_scope_count;
    /// How many artists of one scope match the name filter.
    family ARTIST_SCOPE_COUNT = artist_scope_count;
    /// The key of the artist at a position in a scope: the first page's
    /// binds, then 1 and the position.
    family ARTIST_KEY_AT = artist_key_at;
    /// How many artists of a scope each letter files, by name.
    family ARTIST_LETTERS = artist_letters;
    /// One letter and the rows it files, from a letters statement.
    pub(crate) row LetterCount for family [
        album_letters,
        track_letters_like,
        track_letters_words,
        artist_letters,
    ] {
        letter: i64,
        counted: i64,
    }
    /// One live artist by id.
    pub(crate) ARTIST_BY_ID = "SELECT " + ARTIST_COLUMNS + " " + ARTIST_JOINS
        + " WHERE r.id = ? AND r.retired_into_artist_id IS NULL";

    /// Library totals: owned albums, every credited artist, and the
    /// maintained track totals.
    pub(crate) STATS = "SELECT (SELECT COUNT(*) FROM local_albums a WHERE "
        + (owned_album!("a")) + ") AS albums, \
        (SELECT COUNT(*) FROM library_artist_counts) AS artists, \
        (SELECT COALESCE(SUM(indexed_tracks), 0) \
         FROM catalog_track_format_stats) AS tracks, \
        (SELECT COALESCE(SUM(indexed_bytes), 0) \
         FROM catalog_track_format_stats) AS size_bytes";
    /// Indexed tracks, and the folders holding at least one, across every
    /// library folder. `rtrim` with the path's own non-slash characters
    /// cuts the file name off, leaving the folder.
    pub(crate) PLAYABLE_COUNTS = "SELECT COALESCE(SUM(tracks), 0), COUNT(*) FROM \
        (SELECT COUNT(*) AS tracks FROM local_tracks WHERE availability = 'indexed' \
         GROUP BY root_id, rtrim(relative_path, replace(relative_path, '/', '')))";
    /// Indexed tracks per format, the zero rows left out as GROUP BY would.
    pub(crate) STATS_FORMATS = "SELECT file_format AS format, indexed_tracks AS total \
        FROM catalog_track_format_stats WHERE indexed_tracks > 0";
    /// Review, Check albums, local-only and last-scan totals; `to_check`
    /// counts each album once, whichever of the three lists it is on. Local-only
    /// albums are owned albums with no identity row; best guesses, albums
    /// nothing fits and albums flagged as looking wrong are listed albums
    /// with that state, as the Check albums tabs list them; the last scan
    /// is the newest completed run.
    pub(crate) STATS_EXTRAS = "SELECT \
        (SELECT COUNT(*) FROM library_identify_reviews r JOIN local_albums a \
         ON a.id = r.local_album_id WHERE r.state = 'pending' AND " + (owned_album!("a")) + ") \
         AS reviews, \
        (SELECT COUNT(*) FROM local_albums a WHERE " + (owned_album!("a")) + " \
         AND " + (match_flag_state!("a.id", "unconfirmed")) + ") AS guesses, \
        (SELECT COUNT(*) FROM local_albums a WHERE " + (owned_album!("a")) + " \
         AND " + (match_flag_state!("a.id", "unmatched")) + ") AS not_found, \
        (SELECT COUNT(DISTINCT w.local_album_id) FROM library_album_looks_wrong w \
         JOIN local_albums a ON a.id = w.local_album_id \
         WHERE " + (owned_album!("a")) + ") AS looks_wrong, \
        (SELECT COUNT(*) FROM local_albums a WHERE " + (owned_album!("a")) + " AND ("
        + (match_flag_state!("a.id", "unconfirmed")) + " \
         OR EXISTS (SELECT 1 FROM library_album_looks_wrong w WHERE w.local_album_id = a.id) \
         OR EXISTS (SELECT 1 FROM library_identify_reviews r \
         WHERE r.local_album_id = a.id AND r.state = 'pending'))) AS to_check, \
        (SELECT COUNT(*) FROM local_albums a WHERE " + (owned_album!("a"))
        + " AND NOT EXISTS (SELECT 1 FROM local_album_external_identities i \
        WHERE i.local_album_id = a.id AND " + (musicbrainz!("i")) + ")) AS local_only, \
        (SELECT MAX(terminal_at) / 1000.0 FROM library_scan_runs WHERE state = 'completed') AS last_scan";

    /// Which of a page of ids a user favorited, for one kind.
    family FAVORITES_IN = favorites_in;
    /// A user's favorite counts per kind; albums count while they are
    /// listed, as the Favourites list shows them.
    pub(crate) FAVORITE_COUNTS = "SELECT f.item_kind AS kind, COUNT(*) AS total \
        FROM catalog_user_favorites f WHERE f.user_id = ? \
        AND (f.item_kind <> 'album' OR EXISTS (SELECT 1 FROM local_albums a \
        WHERE a.id = f.item_id AND " + (owned_album!("a")) + ")) GROUP BY f.item_kind";
    /// Total plays recorded by one user, via the covering user-played index.
    pub(crate) USER_PLAY_COUNT = "SELECT COUNT(*) FROM library_play_history WHERE user_id = ?1";
    /// Whether artist `?1` (lowercased MusicBrainz id) already has a kept
    /// discography in SQLite - either cached rows in `catalog_artist_albums`
    /// or a completed `albums` fetch in `catalog_fact_fetches`.
    pub(crate) ARTIST_GAP_LISTED = "SELECT EXISTS (SELECT 1 FROM catalog_artist_albums \
        WHERE artist_mbid = lower(?1)) \
        OR EXISTS (SELECT 1 FROM catalog_fact_fetches \
            WHERE artist_mbid = lower(?1) AND kind = 'albums' \
              AND source = 'musicbrainz' AND fetched_at IS NOT NULL)";
    /// Cached release groups for artist `?1` (lowercased MusicBrainz id) that
    /// the library does not own, in cached discography order, capped at `?2`.
    /// Reads strictly from cached SQLite rows and never records a want.
    pub(crate) ARTIST_GAP_ALBUMS = "SELECT c.release_group_mbid AS release_group_mbid, \
        c.title AS title, c.artist_name AS artist_name, \
        c.primary_type AS primary_type, c.secondary_types AS secondary_types, \
        c.credited_artist_mbids AS credited_artist_mbids, \
        c.first_release_date AS first_release_date, c.listeners AS listeners, \
        EXISTS (SELECT 1 FROM request_history rh \
            WHERE rh.musicbrainz_id_lower = lower(c.release_group_mbid) AND "
        + OPEN_REQUEST
        + ") AS requested \
        FROM catalog_artist_albums c \
        WHERE c.artist_mbid = lower(?1) \
          AND NOT EXISTS ("
        + (owns_group!("= lower(c.release_group_mbid)"))
        + ") \
        ORDER BY c.position ASC, c.release_group_mbid ASC LIMIT ?2";
    pub(crate) row ArtistGapRow for [ARTIST_GAP_ALBUMS] {
        release_group_mbid: String,
        title: String,
        artist_name: String,
        primary_type: Option<String>,
        secondary_types: String,
        credited_artist_mbids: Option<String>,
        first_release_date: Option<String>,
        listeners: Option<i64>,
        requested: bool,
    }

    /// The live album a local id or alias names now: the album itself while
    /// it is live, else the album its alias points at (every merge points
    /// older aliases at the survivor), else the album it was retired into.
    pub(crate) CURRENT_ALBUM = "SELECT id FROM (" + ALBUM_ITSELF + " \
        UNION ALL SELECT b.id, 1 FROM local_album_aliases x \
         JOIN local_albums b ON b.id = x.local_album_id \
         WHERE x.alias = lower(?1) AND b.retired_into_album_id IS NULL \
        UNION ALL " + ALBUM_RETIRED_INTO + ") ORDER BY rank LIMIT 1";
    /// The album `?1` names while it is live, ranked first.
    pub(crate) fragment ALBUM_ITSELF = "SELECT id, 0 AS rank FROM local_albums \
        WHERE id = ?1 AND retired_into_album_id IS NULL";
    /// The live album `?1` was retired into, ranked after its aliases.
    pub(crate) fragment ALBUM_RETIRED_INTO = "SELECT b.id, 2 FROM local_albums a \
        JOIN local_albums b ON b.id = a.retired_into_album_id \
        WHERE a.id = ?1 AND b.retired_into_album_id IS NULL";
    /// [`CURRENT_ALBUM`] for a list of identifiers at once: each asked
    /// identifier with the album it names now, or NULL.
    family CURRENT_ALBUMS = current_albums;
    /// The live artist a local id or alias names now, in the same order as
    /// [`CURRENT_ALBUM`]. An artist merge never repoints
    /// `retired_into_artist_id` of artists merged earlier, so the alias
    /// comes before it.
    pub(crate) CURRENT_ARTIST = "SELECT id FROM ( \
        SELECT id, 0 AS rank FROM local_artists WHERE id = ?1 AND retired_into_artist_id IS NULL \
        UNION ALL SELECT r.id, 1 FROM local_artist_aliases x \
         JOIN local_artists r ON r.id = x.local_artist_id \
         WHERE x.alias = lower(?1) AND r.retired_into_artist_id IS NULL \
        UNION ALL SELECT r.id, 2 FROM local_artists a \
         JOIN local_artists r ON r.id = a.retired_into_artist_id \
         WHERE a.id = ?1 AND r.retired_into_artist_id IS NULL) \
        ORDER BY rank LIMIT 1";
    /// The track a local id names now, or the id itself.
    pub(crate) CURRENT_TRACK_ID = CURRENT_TRACK;
    /// The live artist linked to one MusicBrainz artist id, by the lowercase
    /// expression index.
    pub(crate) ARTIST_FOR_MBID = "SELECT r.id FROM local_artist_external_identities e \
        JOIN local_artists r ON r.id = e.local_artist_id \
        WHERE e.provider = 'musicbrainz' AND lower(e.provider_artist_id) = lower(?1) \
        AND r.retired_into_artist_id IS NULL ORDER BY r.id LIMIT 1";
    /// The live artist linked to each MusicBrainz artist id in the JSON
    /// array `?1`, compared without case: the id lowercased and the
    /// artist, the first by id where several carry it.
    pub(crate) ARTISTS_FOR_MBIDS = "SELECT lower(e.provider_artist_id) AS mbid, MIN(r.id) AS artist_id \
        FROM local_artist_external_identities e JOIN local_artists r ON r.id = e.local_artist_id \
        WHERE e.provider = 'musicbrainz' \
        AND lower(e.provider_artist_id) IN (SELECT lower(value) FROM json_each(?1)) \
        AND r.retired_into_artist_id IS NULL GROUP BY lower(e.provider_artist_id)";
    pub(crate) row ArtistForMbid for [ARTISTS_FOR_MBIDS] {
        mbid: String,
        artist_id: String,
    }
    /// Owned albums holding one of the release groups: album id and the
    /// lowercase group.
    family OWNERS_BY_GROUP = owners_by_group;
    /// Owned albums identified as one of the releases: album id and the
    /// lowercase release.
    family OWNERS_BY_RELEASE = owners_by_release;
    /// The asked ISRCs (uppercase) an indexed library track's tags carry.
    family OWNED_ISRCS = owned_isrcs_in;
    /// The asked recordings (lowercase) an indexed library track is.
    family OWNED_RECORDINGS = owned_recordings_in;
    /// The album one release group (`?1`, lowercase) opens, owned or not.
    pub(crate) LIVE_COPY_BY_GROUP = (copy_of_group!("= ?1"));
    /// Owned albums titled `?1` by `?2` (both folded) that have no
    /// MusicBrainz match row, oldest first, three at most: the name match
    /// import's local-only twin check makes, kept to unlinked albums.
    pub(crate) UNLINKED_COPIES = "SELECT a.id AS id, a.title AS title, \
        (SELECT COUNT(*) FROM local_tracks t WHERE " + (album_track!("t", "a.id")) + ") \
        AS track_count, a.primary_format AS format \
        FROM local_albums a WHERE " + (owned_album!("a")) + " \
        AND a.title_folded = ?1 AND a.album_artist_name_folded = ?2 \
        AND NOT EXISTS (SELECT 1 FROM local_album_external_identities e \
        WHERE e.local_album_id = a.id AND " + (musicbrainz!("e")) + ") \
        ORDER BY a.created_at, a.id LIMIT 3";
    /// One unlinked copy: id, title, indexed tracks and primary format.
    pub(crate) row UnlinkedCopyRow for [UNLINKED_COPIES] {
        id: String,
        title: String,
        track_count: i64,
        format: Option<String>,
    }

    /// Every identified artist credited on an owned album: lowercase MBID
    /// and display name, by name.
    pub(crate) IDENTIFIED_ARTISTS = "SELECT lower(e.provider_artist_id), \
        MIN(a.display_name) FROM local_artist_external_identities e \
        JOIN local_artists a ON a.id = e.local_artist_id \
        JOIN local_album_artists credit ON credit.local_artist_id = e.local_artist_id \
        JOIN local_albums b ON b.id = credit.local_album_id \
        WHERE a.retired_into_artist_id IS NULL AND " + (musicbrainz!("e")) + " AND "
        + (owned_album!("b")) + " GROUP BY lower(e.provider_artist_id) ORDER BY 2";
    /// Identified artists credited on an owned album that was added or
    /// identified at or after `?1` (unix ms).
    pub(crate) IDENTIFIED_ARTISTS_SINCE = "SELECT lower(e.provider_artist_id), \
        MIN(a.display_name) FROM local_artist_external_identities e \
        JOIN local_artists a ON a.id = e.local_artist_id \
        JOIN local_album_artists credit ON credit.local_artist_id = e.local_artist_id \
        JOIN local_albums b ON b.id = credit.local_album_id \
        WHERE a.retired_into_artist_id IS NULL AND " + (musicbrainz!("e")) + " AND "
        + (owned_album!("b"))
        + " AND (b.created_at >= ?1 OR e.selected_at >= ?1 OR a.created_at >= ?1) \
        GROUP BY lower(e.provider_artist_id) ORDER BY 2";
    /// Every identified owned album: lowercase release group, title and
    /// album artist name.
    pub(crate) IDENTIFIED_ALBUMS = "SELECT lower(e.release_group_mbid), MIN(b.title), \
        MIN(COALESCE(b.album_artist_name, '')) \
        FROM local_album_external_identities e \
        JOIN local_albums b ON b.id = e.local_album_id WHERE " + (musicbrainz!("e"))
        + " AND " + (owned_album!("b")) + " GROUP BY lower(e.release_group_mbid) ORDER BY 3, 2";
    /// Identified owned albums added or identified at or after `?1` (unix ms).
    pub(crate) IDENTIFIED_ALBUMS_SINCE = "SELECT lower(e.release_group_mbid), MIN(b.title), \
        MIN(COALESCE(b.album_artist_name, '')) \
        FROM local_album_external_identities e \
        JOIN local_albums b ON b.id = e.local_album_id WHERE " + (musicbrainz!("e"))
        + " AND " + (owned_album!("b"))
        + " AND (b.created_at >= ?1 OR e.selected_at >= ?1) \
        GROUP BY lower(e.release_group_mbid) ORDER BY 3, 2";
    /// Owned artists among a list of lowercase MBIDs.
    family OWNED_ARTISTS_IN = owned_artists_in;
    /// Whether an artist (lowercase MBID) appears on a live album someone
    /// else leads, from the trigger-kept `library_artist_counts`.
    pub(crate) ARTIST_APPEARS = "SELECT 1 FROM local_artist_external_identities e \
        JOIN library_artist_counts s ON s.local_artist_id = e.local_artist_id \
        WHERE lower(e.provider_artist_id) = ? AND " + (musicbrainz!("e"))
        + " AND s.appearance_count > 0 LIMIT 1";
    /// Every owned release group, lowercase and sorted.
    pub(crate) OWNED_GROUPS = "SELECT DISTINCT group_mbid FROM (" + (all_owners!())
        + ") ORDER BY 1";
    /// Request statuses that count as requested on catalog pages: open, not
    /// finished.
    pub(crate) fragment OPEN_STATUS = "status IN ('pending','downloading','queued','awaiting_approval')";
    /// An open album request.
    pub(crate) fragment OPEN_REQUEST = "request_kind = 'album' AND " + OPEN_STATUS;
    /// The album MBIDs among a list with an open request.
    family REQUESTED_IN = requested_in;
    /// The recording MBIDs among a list with an open request. A song's
    /// ledger key is its MBID behind `track:`.
    family REQUESTED_TRACKS_IN = requested_tracks_in;
    /// The live local artist behind one lowercase MBID.
    pub(crate) LOCAL_ARTIST = "SELECT a.display_name FROM local_artist_external_identities e \
        JOIN local_artists a ON a.id = e.local_artist_id \
        WHERE e.provider = 'musicbrainz' AND a.retired_into_artist_id IS NULL \
        AND lower(e.provider_artist_id) = ? LIMIT 1";
    /// The release groups one artist MBID leads that an album owns through
    /// its match row ([`owns_group!`]), newest first: the lowercase group,
    /// and the title and year of its oldest owning copy, one row per group.
    /// The bare columns come from the row `MIN(b.created_at)` picks.
    pub(crate) LOCAL_ARTIST_ALBUMS = "SELECT release_group_mbid, title, year FROM ( \
        SELECT lower(e.release_group_mbid) AS release_group_mbid, b.title AS title, \
        CAST(substr(b.release_sort_date, 1, 4) AS INTEGER) AS year, \
        b.title_folded AS title_folded, MIN(b.created_at) \
        FROM ( \
            SELECT la.id AS album_id \
            FROM local_artist_external_identities ae \
            JOIN local_albums la ON la.album_artist_id = ae.local_artist_id \
            WHERE lower(ae.provider_artist_id) = ?1 AND " + (musicbrainz!("ae")) + " \
            UNION \
            SELECT laa.local_album_id AS album_id \
            FROM local_artist_external_identities ae \
            JOIN local_album_artists laa ON laa.local_artist_id = ae.local_artist_id \
            WHERE lower(ae.provider_artist_id) = ?1 AND " + (musicbrainz!("ae")) + " \
        ) owned \
        JOIN local_albums b ON b.id = owned.album_id \
        JOIN local_album_external_identities e ON e.local_album_id = b.id AND "
        + (musicbrainz!("e")) + " WHERE " + (owned_album!("b"))
        + " AND EXISTS (SELECT 1 FROM (" + (owns_group!("= lower(e.release_group_mbid)"))
        + ") owner WHERE owner.album_id = b.id) \
        GROUP BY lower(e.release_group_mbid)) \
        ORDER BY year IS NULL, year DESC, title_folded";
    /// The indexed tracks one artist MBID (lowercase) is credited on, on
    /// albums that own a release group by [`owns_group!`], so a lookup by
    /// that group opens the album: title, recording MBID, the lowercase group,
    /// album title, disc, track and whether the artist leads the album. An
    /// album owns its matched group, or the group its tags name. The artist's
    /// own albums come first, then the oldest. Tracks are reached from the
    /// artist's credits by key, as in [`ARTIST_APPEARS`].
    pub(crate) ARTIST_SONGS = "SELECT title, recording_mbid, release_group_mbid, album_title, \
        disc_number, track_number, own_album FROM (SELECT t.title AS title, "
        + (recording_mbid!("ti", "t")) + " AS recording_mbid, \
        CASE WHEN EXISTS (SELECT 1 FROM (" + (owns_group!("= lower(e.release_group_mbid)"))
        + ") owner WHERE owner.album_id = b.id) THEN lower(e.release_group_mbid) \
        WHEN EXISTS (SELECT 1 FROM (" + (owns_group!("= lower(t.embedded_release_group_mbid)"))
        + ") owner WHERE owner.album_id = b.id) THEN lower(t.embedded_release_group_mbid) \
        END AS release_group_mbid, b.title AS album_title, t.disc_number AS disc_number, \
        t.track_number AS track_number, \
        (b.album_artist_id = ae.local_artist_id OR EXISTS (SELECT 1 FROM local_album_artists laa \
         WHERE laa.local_album_id = b.id AND laa.local_artist_id = ae.local_artist_id)) AS own_album, \
        b.year AS year, b.id AS album_id \
        FROM local_artist_external_identities ae \
        JOIN local_track_artists credit ON credit.local_artist_id = ae.local_artist_id \
        JOIN local_tracks t INDEXED BY sqlite_autoindex_local_tracks_1 \
        ON t.id = credit.local_track_id \
        JOIN local_albums b ON b.id = t.local_album_id \
        LEFT JOIN local_album_external_identities e ON e.local_album_id = b.id AND "
        + (musicbrainz!("e")) + " LEFT JOIN local_track_external_identities ti \
        ON ti.local_track_id = t.id AND " + (musicbrainz!("ti"))
        + " WHERE lower(ae.provider_artist_id) = ? AND " + (musicbrainz!("ae"))
        + " AND " + (owned_album!("b")) + " AND t.availability = 'indexed') \
        WHERE release_group_mbid IS NOT NULL \
        ORDER BY own_album DESC, year IS NULL, year, album_id, disc_number, track_number";
    pub(crate) row ArtistSongColumns for [ARTIST_SONGS] {
        title: String,
        recording_mbid: Option<String>,
        release_group_mbid: String,
        album_title: String,
        disc_number: i64,
        track_number: i64,
        own_album: bool,
    }
    /// The live copy of one release group (lowercase), with or without
    /// files, for the catalog pages: its id, title, tagged album artist,
    /// release date, album artist MBID and whether it has files.
    pub(crate) LOCAL_ALBUM = "SELECT a.id, a.title, COALESCE(a.album_artist_name, ''), "
        + ALBUM_RELEASE_DATE + ", (SELECT ae.provider_artist_id FROM local_artist_external_identities ae \
         WHERE ae.local_artist_id = a.album_artist_id AND " + (musicbrainz!("ae"))
        + "), a.has_indexed_track FROM local_albums a WHERE a.id = ("
        + (copy_of_group!("= ?1")) + ")";
    /// The catalog pages' tracks of one album: disc, track and title order.
    pub(crate) LOCAL_ALBUM_TRACKS = "SELECT " + TRACK_COLUMNS + " " + TRACK_JOINS
        + " WHERE t.local_album_id = ? AND t.availability = 'indexed' \
        ORDER BY t.disc_number, t.track_number, t.title_folded";
    /// The catalog revision: moves with every write to the catalog, so a
    /// total counted at one revision holds until it moves.
    pub(crate) CATALOG_REVISION = "SELECT COALESCE((SELECT value \
        FROM library_catalog_revision WHERE singleton = 1), 0)";
    /// The release group the album a local id or alias names now is
    /// identified as, in [`CURRENT_ALBUM`]'s order. A v2 release-group
    /// alias is left out: it is a real MusicBrainz id, asked as one.
    pub(crate) GROUP_FOR_ALBUM = "SELECT e.release_group_mbid \
        FROM local_album_external_identities e WHERE e.local_album_id = ( \
        SELECT id FROM (" + ALBUM_ITSELF + " \
        UNION ALL SELECT b.id, 1 FROM local_album_aliases x \
         JOIN local_albums b ON b.id = x.local_album_id \
         WHERE x.alias = lower(?1) AND x.kind <> 'legacy_release_group' \
         AND b.retired_into_album_id IS NULL \
        UNION ALL " + ALBUM_RETIRED_INTO + ") ORDER BY rank LIMIT 1) AND "
        + (musicbrainz!("e")) + " LIMIT 1";

    /// A player track's columns over [`PLAYER_TRACK_JOINS`]: every tag a
    /// player shows, all genres joined by the unit separator.
    pub(crate) fragment PLAYER_TRACK_COLUMNS = (concat!(
        "t.id AS id, t.title AS title, t.local_album_id AS album_id, \
         t.album_title AS album_title, COALESCE(t.artist_name, '') AS artist_name, \
         ta.local_artist_id AS artist_id, a.album_artist_id AS album_artist_id, \
         CASE WHEN EXISTS (SELECT 1 FROM local_album_artists laa \
          WHERE laa.local_album_id = a.id AND laa.local_artist_id != a.album_artist_id) \
          THEN COALESCE(NULLIF(a.album_artist_name, ''), NULLIF(t.album_artist_name, ''), an.display_name) \
          ELSE COALESCE(an.display_name, t.album_artist_name, a.album_artist_name) END AS album_artist_name, \
         t.disc_number AS disc_number, t.track_number AS track_number, t.year AS year, \
         (SELECT group_concat(name, char(31)) FROM (SELECT g.name AS name FROM local_track_genres g \
         WHERE g.local_track_id = t.id ORDER BY g.position)) AS genres, \
         t.genre AS tag_genre, t.duration_seconds AS duration_seconds, \
         LOWER(t.file_format) AS format, t.bit_rate AS bit_rate, t.sample_rate AS sample_rate, \
         t.bit_depth AS bit_depth, t.channels AS channels, t.file_size_bytes AS file_size_bytes, \
         t.relative_path AS relative_path, \
         t.imported_at / 1000.0 AS date_added, t.title_sort AS sort_name, t.disc_subtitle AS disc_subtitle, ",
        recording_mbid!("te", "t"),
        " AS recording_mbid, \
         tae.provider_artist_id AS artist_mbid, aae.provider_artist_id AS album_artist_mbid, \
         ae.release_group_mbid AS release_group_mbid, t.release_type AS release_type, \
         t.replaygain_track_gain AS rg_track_gain, t.replaygain_album_gain AS rg_album_gain, \
         t.replaygain_track_peak AS rg_track_peak, t.replaygain_album_peak AS rg_album_peak, \
         COALESCE(w.source IN ('folder','embedded'), 0) AS cover_available, \
         CASE WHEN w.source IN ('folder','embedded') THEN w.version END AS art_version, \
         EXISTS (SELECT 1 FROM local_track_lyrics l WHERE l.local_track_id = t.id) AS has_lyrics"
    ));
    /// The player track projection's joins.
    pub(crate) fragment PLAYER_TRACK_JOINS = (concat!(
        "FROM local_tracks t \
         JOIN local_albums a ON a.id = t.local_album_id \
         LEFT JOIN local_artists an ON an.id = a.album_artist_id \
         LEFT JOIN local_track_artists ta ON ta.local_track_id = t.id AND ta.position = 0 \
         LEFT JOIN local_track_external_identities te ON te.local_track_id = t.id AND ",
        musicbrainz!("te"),
        " LEFT JOIN local_artist_external_identities tae \
         ON tae.local_artist_id = ta.local_artist_id AND ",
        musicbrainz!("tae"),
        " LEFT JOIN local_artist_external_identities aae \
         ON aae.local_artist_id = a.album_artist_id AND ",
        musicbrainz!("aae"),
        " LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND ",
        musicbrainz!("ae"),
        " LEFT JOIN local_album_artwork w ON w.local_album_id = a.id"
    ));
    /// The player projection for some streamable track ids.
    family PLAYER_TRACKS_IN = player_tracks_in;
    /// The player projection for the streamable tracks of some recordings.
    family PLAYER_TRACKS_OF_RECORDINGS = player_tracks_of_recordings;
    /// One genre on track `t`, folded: the genre twice.
    pub(crate) fragment TRACK_GENRE_MATCH = "(EXISTS (SELECT 1 FROM local_track_genres g \
        WHERE g.local_track_id = t.id AND g.folded_name = ?) OR t.genre_folded = ?)";
    /// The player track filters that never steer a plan, written only when
    /// one of them is set, each skipped when its first bind is NULL: the
    /// credited artists as a JSON list twice, the genre three times, the
    /// exact artist name three times.
    pub(crate) fragment PLAYER_TRACK_SCOPE = " AND (? IS NULL OR EXISTS (SELECT 1 \
        FROM local_track_artists x WHERE x.local_track_id = t.id \
        AND x.local_artist_id IN (SELECT value FROM json_each(?)))) \
        AND (? IS NULL OR " + TRACK_GENRE_MATCH + ") \
        AND (? IS NULL OR t.artist_name_folded = ? OR t.album_artist_name_folded = ?)";
    /// The short words of a search (a JSON list of LIKE patterns), each in
    /// the title, artist or album. A word one column leaves unknown (NULL)
    /// and the others miss is missing, as it is in [`TRACK_WORD_LIKE`].
    pub(crate) fragment PLAYER_SHORT_WORDS = " AND NOT EXISTS (SELECT 1 FROM json_each(?) w \
        WHERE (t.title_folded LIKE w.value ESCAPE '\\' \
        OR t.artist_name_folded LIKE w.value ESCAPE '\\' \
        OR t.album_title_folded LIKE w.value ESCAPE '\\') IS NOT 1)";
    /// A seeded shuffle key over the track `t`, with the seed's three
    /// numbers from [`track_shuffle_values`] bound as the statement's first
    /// three values, so the key reads no other row. It is worked out for
    /// every track on each page, so it reads the search key twice where the
    /// library list's shuffle reads it six times: a quadratic in the key,
    /// as that one is, at three quarters of the cost per page.
    pub(crate) fragment PLAYER_SHUFFLE_KEY =
        "((t.search_key * ?1 + ?2) % 2147483647 * (t.search_key + ?3)) % 2147483647";
    /// Every streamable track in insertion (`search_key`) order, one page
    /// at an offset: the full-library sync. The keys come from the index
    /// over availability and the time a track went missing, which holds
    /// them in order for each time; nearly every streamable track has
    /// none, and the few that have one are merged in. Only the page's rows
    /// are read for their ids. Binds: limit, offset.
    pub(crate) fragment PLAYER_NATURAL_PAGE = "SELECT pt.id FROM (\
        SELECT t.search_key AS k FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NULL \
        UNION ALL SELECT t.search_key FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NOT NULL \
        ORDER BY 1 LIMIT ? OFFSET ?) p CROSS JOIN local_tracks pt \
        WHERE pt.search_key = p.k ORDER BY p.k";
    /// Every streamable track's search key in [`PLAYER_NATURAL_PAGE`]'s
    /// order, from the same index: a deep page's checkpoints are taken
    /// from it.
    pub(crate) PLAYER_NATURAL_KEYS = "SELECT t.search_key FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NULL \
        UNION ALL SELECT t.search_key FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NOT NULL \
        ORDER BY 1";
    /// [`PLAYER_NATURAL_PAGE`] from a checkpoint: the page at an offset
    /// counted from the streamable track with search key at least the
    /// bound one. Binds: that key twice, limit, offset.
    pub(crate) PLAYER_NATURAL_PAGE_FROM = "SELECT pt.id FROM (\
        SELECT t.search_key AS k FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NULL AND t.search_key >= ? \
        UNION ALL SELECT t.search_key FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NOT NULL AND t.search_key >= ? \
        ORDER BY 1 LIMIT ? OFFSET ?) p CROSS JOIN local_tracks pt \
        WHERE pt.search_key = p.k ORDER BY p.k";
    /// The lowest and the highest search key, as two rows; none in an
    /// empty library. The bounds over the whole integer range make each
    /// side a seek on the key, not a walk of the table.
    pub(crate) TRACK_KEY_SPAN = "SELECT k FROM (SELECT search_key AS k FROM local_tracks \
        WHERE search_key >= -9223372036854775808 ORDER BY search_key LIMIT 1) \
        UNION ALL SELECT k FROM (SELECT search_key AS k FROM local_tracks \
        WHERE search_key <= 9223372036854775807 ORDER BY search_key DESC LIMIT 1)";
    /// The streamable tracks among drawn search keys (a JSON list), in
    /// the order drawn.
    pub(crate) PLAYER_DRAWN_TRACKS = "SELECT t.id FROM json_each(?) d \
        CROSS JOIN local_tracks t ON t.search_key = d.value \
        WHERE t.availability = 'indexed' ORDER BY d.key";
    /// One page of player track ids in a catalog order, over the whole
    /// library.
    family PLAYER_TRACK_PAGE = player_track_page;
    /// One page of one album's player track ids, with or without an exact
    /// title.
    family PLAYER_ALBUM_TRACK_PAGE = player_album_track_page;
    /// One page of the player track ids with an exact title.
    family PLAYER_TITLE_TRACK_PAGE = player_title_track_page;
    /// How many tracks pass the player filters, over the whole library.
    family PLAYER_TRACK_COUNT = player_track_count;
    /// How many tracks of one album or one exact title pass the filters.
    family PLAYER_KEYED_TRACK_COUNT = player_keyed_track_count;
    /// How many of a JSON list of track ids are streamable.
    pub(crate) PLAYER_LISTED_TRACK_COUNT = "SELECT COUNT(*) FROM json_each(?) p \
        CROSS JOIN local_tracks t WHERE t.id = p.value AND +t.availability = 'indexed'";
    /// The listener's played tracks; see [`player_track_values`]. Binds: the
    /// listener three times.
    pub(crate) PLAYER_PLAYED_TRACKS = "SELECT h.local_track_id AS id FROM " + PLAYS
        + " WHERE h.user_id = ? AND h.local_track_id IS NOT NULL \
        EXCEPT SELECT m.local_track_id FROM " + MARKS
        + " WHERE m.user_id = ? AND m.marked_unplayed_at IS NOT NULL \
        AND NOT EXISTS (SELECT 1 FROM " + PLAYS + " WHERE h.user_id = m.user_id \
        AND h.local_track_id = m.local_track_id AND " + AFTER_MARK + ") \
        UNION SELECT m.local_track_id FROM " + MARKS
        + " WHERE m.user_id = ? AND m.marked_played_at IS NOT NULL";
    /// The listener's played values for some track ids.
    family PLAYER_TRACK_VALUES = player_track_values;
    /// A play-history page of the played tracks.
    family PLAYER_TRACKS_PLAYED = player_tracks_played;
    /// A play-history page of the unplayed tracks, over the whole library.
    family PLAYER_TRACKS_UNPLAYED = player_tracks_unplayed;
    /// A play-history page of the unplayed tracks of one album or one exact
    /// title.
    family PLAYER_KEYED_TRACKS_UNPLAYED = player_keyed_tracks_unplayed;
    /// How many played tracks pass the filters.
    family PLAYER_TRACKS_PLAYED_COUNT = player_tracks_played_count;
    /// How many unplayed tracks pass the filters, over the whole library.
    family PLAYER_TRACKS_UNPLAYED_COUNT = player_tracks_unplayed_count;
    /// How many unplayed tracks of one album or one exact title pass the
    /// filters.
    family PLAYER_KEYED_TRACKS_UNPLAYED_COUNT = player_keyed_tracks_unplayed_count;

    /// The listener's marks as `m`, read through their primary key: with
    /// statistics over one listener's marks the planner would otherwise walk
    /// the table, or reach a mark from its track's index.
    pub(crate) fragment MARKS =
        "catalog_user_play_marks m INDEXED BY sqlite_autoindex_catalog_user_play_marks_1";
    /// The plays, as `h`, through the index over listener, track and time.
    pub(crate) fragment PLAYS = "library_play_history h INDEXED BY idx_play_history_user_track";
    /// The time of the play `h` in whole seconds, from its milliseconds.
    pub(crate) fragment PLAY_SECONDS = "h.played_at / 1000";
    /// Whether the play `h` is later than the unplayed mark `m`, in whole
    /// seconds.
    pub(crate) fragment AFTER_MARK = "h.played_at / 1000 > m.marked_unplayed_at / 1000";
    /// One listener's plays per album, one row each: `id`, `plays` and
    /// `played_at`, the latest. Subsonic's recently and most played album
    /// lists read them here; marks do not weigh in. Binds: the listener
    /// twice.
    ///
    /// A play counts for the album its track is on now, streamable or not,
    /// so a track that moved takes its plays with it; a play that names an
    /// album and no track counts for that album; a play that names neither
    /// counts for none. The album id stored on a play with a track is what
    /// it was filed under at the time and is not read.
    ///
    /// Two halves, each from its own index, so the cost is the plays that
    /// count for an album, never the listener's whole history. The plays
    /// with a track come from the index over listener, track and time
    /// alone, grouped per track, then each track's album. The plays with an
    /// album and no track come from the small index that holds only those.
    pub(crate) fragment ALBUM_PLAYS = "SELECT id, SUM(plays) AS plays, \
        MAX(played_at) AS played_at FROM (\
        SELECT pt.local_album_id AS id, p.plays AS plays, p.played_at AS played_at \
        FROM (SELECT local_track_id, COUNT(*) AS plays, MAX(played_at) AS played_at \
        FROM library_play_history INDEXED BY idx_play_history_user_track \
        WHERE user_id = ? AND local_track_id IS NOT NULL GROUP BY local_track_id) p \
        CROSS JOIN local_tracks pt WHERE pt.id = p.local_track_id \
        UNION ALL \
        SELECT local_album_id, COUNT(*), MAX(played_at) \
        FROM library_play_history INDEXED BY idx_play_history_user_album_no_track \
        WHERE user_id = ? AND local_track_id IS NULL AND local_album_id IS NOT NULL \
        GROUP BY local_album_id) GROUP BY id";

    /// Album extras appended to the shared album columns. The release date
    /// is kept only when every indexed track has the same one, as Navidrome
    /// does. The release type is the one most indexed tracks carry, trimmed
    /// and lowercased, the first by name on a tie, and NULL when none has one.
    pub(crate) fragment ALBUM_EXTRAS = "a.primary_genre AS primary_genre, \
        a.album_artist_sort_name AS album_sort_name, \
        a.original_release_date AS original_release_date, \
        CASE WHEN COUNT(h.release_date) = COUNT(t.id) \
         AND MIN(h.release_date) = MAX(h.release_date) \
         THEN MIN(h.release_date) END AS release_date, \
        (SELECT LOWER(TRIM(r.release_type)) FROM local_tracks r WHERE "
        + (album_track!("r", "a.id")) + " AND TRIM(r.release_type) <> '' \
         GROUP BY 1 ORDER BY COUNT(*) DESC, 1 LIMIT 1) AS release_type";
    /// The edition hints of the tracks [`ALBUM_JOINS`] joins, at most one
    /// row each, for the release date in [`ALBUM_EXTRAS`].
    pub(crate) fragment ALBUM_EXTRA_JOINS =
        "LEFT JOIN local_track_edition_tags h ON h.local_track_id = t.id";
    /// The player projection for some owned album ids.
    family PLAYER_ALBUMS_IN = player_albums_in;
    /// The player album filters that never steer a plan, written only when
    /// one of them is set, each skipped when its first bind is NULL: the
    /// title or artist pattern three times, the lowest and highest year
    /// twice each.
    pub(crate) fragment PLAYER_ALBUM_SCOPE = " AND (? IS NULL \
        OR a.title_folded LIKE ? ESCAPE '\\' OR a.album_artist_name_folded LIKE ? ESCAPE '\\') \
        AND (? IS NULL OR a.year >= ?) AND (? IS NULL OR a.year <= ?)";
    /// Albums some artists (a JSON list, bound three times) are credited on
    /// without leading.
    pub(crate) fragment PLAYER_APPEARS_ON = " AND a.album_artist_id NOT IN \
        (SELECT value FROM json_each(?)) \
        AND NOT EXISTS (SELECT 1 FROM local_album_artists laa \
        WHERE laa.local_album_id = a.id \
        AND laa.local_artist_id IN (SELECT value FROM json_each(?))) \
        AND EXISTS (SELECT 1 FROM local_tracks t \
        JOIN local_track_artists x ON x.local_track_id = t.id \
        WHERE t.local_album_id = a.id AND t.availability = 'indexed' \
        AND x.local_artist_id IN (SELECT value FROM json_each(?)))";
    /// Albums with a streamable track of one genre (bound twice).
    pub(crate) fragment PLAYER_ALBUM_GENRE = " AND EXISTS (SELECT 1 FROM local_tracks t \
        WHERE t.local_album_id = a.id AND t.availability = 'indexed' AND "
        + TRACK_GENRE_MATCH + ")";
    /// One page of player album ids in a catalog order.
    family PLAYER_ALBUM_PAGE = player_album_page;
    /// How many albums pass the player filters.
    family PLAYER_ALBUM_COUNT = player_album_count;
    /// The listener's played albums, from the album play summary
    /// (`library_user_album_plays`).
    pub(crate) PLAYER_PLAYED_ALBUMS = "SELECT local_album_id FROM library_user_album_plays \
        WHERE user_id = ? AND played = 1";
    /// The albums with a play count above 0 for the listener.
    pub(crate) PLAYER_ALBUM_PLAYED_IDS = "SELECT local_album_id FROM library_user_album_plays \
        WHERE user_id = ?";
    /// The listener's values for some album ids, from the album play
    /// summary.
    family PLAYER_ALBUM_VALUES = player_album_values;
    /// A play-history page of the played albums.
    family PLAYER_ALBUMS_PLAYED = player_albums_played;
    /// A play-history page of the unplayed albums.
    family PLAYER_ALBUMS_UNPLAYED = player_albums_unplayed;
    /// How many played albums pass the filters.
    family PLAYER_ALBUMS_PLAYED_COUNT = player_albums_played_count;
    /// How many unplayed albums pass the filters.
    family PLAYER_ALBUMS_UNPLAYED_COUNT = player_albums_unplayed_count;
    /// Subsonic's recently or most played albums.
    family PLAYER_HISTORY_ALBUMS = player_history_albums;
    /// One listener's play count and last play for some items of one kind.
    family PLAYER_PLAY_STATS = player_play_stats;
    /// Counts only, by the requested local IDs. Album counts already roll up
    /// direct album plays and plays of tracks currently on the album.
    pub(crate) SERVER_PLAY_TOTALS = "WITH requested(kind, id) AS MATERIALIZED ( \
        SELECT DISTINCT groups.key, ids.value FROM json_each(?1) groups \
        CROSS JOIN json_each(groups.value) ids \
    ) SELECT q.kind, q.id, p.plays FROM requested q CROSS JOIN media_server_play_counts p \
    ON p.item_kind = q.kind AND p.item_id = q.id";
    pub(super) row ServerPlayRow for [SERVER_PLAY_TOTALS] {
        kind: crate::collections::store::ratings::RatedKind, id: String, plays: i64,
    }
    /// Which of some ids of one kind exist for a player.
    family PLAYER_EXISTING = player_existing;
    /// The match and tag ids of some albums.
    family PLAYER_ALBUM_IDS = player_album_ids;
    /// The track and disc totals the tags of some albums' tracks carry,
    /// per disc.
    family PLAYER_ALBUM_DISC_TOTALS = player_album_disc_totals;
    /// Some albums' held tracks and the release that may tell their
    /// edition's count.
    family ALBUM_EDITION_TRACKS = album_edition_tracks;
    /// The first indexed track title of some albums, for distinguishing copies.
    family ALBUM_SAMPLE_TRACKS = album_sample_tracks;
    /// One album's first indexed track title.
    pub(crate) row AlbumSampleTrackRow for family [album_sample_tracks] {
        album_id: String,
        sample_track_title: Option<String>,
    }
    /// The newest locally stored MusicBrainz release document for each asked
    /// release MBID.
    family STORED_RELEASE_DOCUMENTS = stored_release_documents;
    /// One stored release document row.
    pub(crate) row StoredReleaseDocumentRow for family [stored_release_documents] {
        entity_id: String,
        canonical_payload_json: String,
    }
    /// The matched MusicBrainz ids of some artists.
    family PLAYER_ARTIST_IDS = player_artist_ids;
    /// The tag ids of some artists.
    family ARTIST_TAG_IDS = artist_tag_ids;
    /// One page of album artist ids by name or in insertion order.
    family PLAYER_ALBUM_ARTIST_PAGE = player_album_artist_page;
    /// Every year an owned album has, ascending.
    pub(crate) PLAYER_ALBUM_YEARS = "SELECT DISTINCT a.year FROM local_albums a \
        WHERE a.year IS NOT NULL AND " + (owned_album!("a")) + " ORDER BY a.year";
    /// The summed length and count of the streamable tracks crediting some
    /// artists.
    family PLAYER_ARTIST_DURATIONS = player_artist_durations;
    /// Live album-artist credits for some albums, in position order.
    family ALBUM_ARTIST_CREDITS = album_artist_credits;
    /// One album-artist credit row.
    pub(crate) row AlbumArtistCreditRow for family [album_artist_credits] {
        album_id: String,
        artist_id: String,
        name: String,
        artist_mbid: Option<String>,
    }
}

/// `?, ?, ...` for a list of `len` values.
fn marks(len: ListLen) -> String {
    vec!["?"; len.get()].join(", ")
}

/// One column of a list's order: its expression and whether it runs
/// descending. Every order ends in the row's id, so it is total and a
/// cursor names one place in it.
pub(crate) type OrderKey = (&'static str, bool);

/// A seeded shuffle key over a row's integer key (an album's rowid, a
/// track's `search_key`): `h = (key * a + b) mod p`, then
/// `(k * h^2 + h) mod p`, with `p` the prime 2^31 - 1, above any realistic
/// key so every product stays inside 64 bits. The square makes it
/// non-linear, so neighbouring rows land far apart. One seed is one fixed
/// order.
macro_rules! shuffle_key {
    ($key:literal) => {
        concat!(
            "((((",
            $key,
            " * s.sa + s.sb) % 2147483647) * ((",
            $key,
            " * s.sa + s.sb) % 2147483647)) % 2147483647 * s.sk + ((",
            $key,
            " * s.sa + s.sb) % 2147483647)) % 2147483647"
        )
    };
}

/// The binds of [`SHUFFLE_SEED`] for one seed.
pub(crate) fn shuffle_values(seed: u32) -> [Value; 3] {
    let prime: i64 = 2_147_483_647;
    let seed = i64::from(seed);
    [
        Value::Integer(seed % (prime - 1) + 1),
        Value::Integer((seed * 7919) % prime),
        Value::Integer((seed * 104_729) % (prime - 1) + 1),
    ]
}

/// The binds of [`PLAYER_SHUFFLE_KEY`] for one seed. The multiplier is spread
/// over the whole range: with a small one, neighbouring tracks stay together.
pub(crate) fn track_shuffle_values(seed: u32) -> [Value; 3] {
    let prime: i64 = 2_147_483_647;
    let seed = i64::from(seed);
    [
        Value::Integer((seed % (prime - 1) + 1) * 1_103_515_245 % prime),
        Value::Integer((seed * 7919) % prime),
        Value::Integer((seed * 104_729) % (prime - 1) + 1),
    ]
}

/// The key columns a page selects, `k0`, `k1`, ..., in order.
fn key_columns(keys: &[OrderKey]) -> String {
    keys.iter()
        .enumerate()
        .map(|(index, (expr, _))| format!("{expr} AS k{index}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The `ORDER BY` list of `keys`.
fn order_by(keys: &[OrderKey]) -> String {
    keys.iter()
        .map(|(expr, descending)| format!("{expr} {}", if *descending { "DESC" } else { "ASC" }))
        .collect::<Vec<_>>()
        .join(", ")
}

/// True when every key runs one way.
fn one_direction(keys: &[OrderKey]) -> bool {
    keys.iter().all(|(_, descending)| *descending == keys[0].1)
}

/// True when the order is led by a `COALESCE(...)` expression. An index on
/// an expression is sought only by a plain comparison, never by a row
/// value, so such an order also takes a leading bound on that key.
fn expression_led(keys: &[OrderKey]) -> bool {
    keys[0].0.starts_with("COALESCE(")
}

/// The rows after a position in `keys` order, as ` AND ...`, or nothing for
/// the first page. One direction throughout is one row-value comparison,
/// which an index over those columns serves; mixed directions are spelled
/// out, with a leading bound on the first key. Bind [`after_values`].
fn after(keys: &[OrderKey], after_cursor: bool) -> String {
    if !after_cursor {
        return String::new();
    }
    if one_direction(keys) {
        let columns: Vec<&str> = keys.iter().map(|(expr, _)| *expr).collect();
        let (first, descending) = keys[0];
        let op = if descending { "<" } else { ">" };
        let bound = if expression_led(keys) {
            format!(" AND {first} {op}= ?")
        } else {
            String::new()
        };
        return format!(
            "{bound} AND ({}) {op} ({})",
            columns.join(", "),
            vec!["?"; keys.len()].join(", ")
        );
    }
    let (first, descending) = keys[0];
    format!(
        " AND {first} {} ? AND {}",
        if descending { "<=" } else { ">=" },
        spelled(keys)
    )
}

/// `k1 > ? OR (k1 = ? AND (k2 > ? OR ...))`, each key in its direction.
fn spelled(keys: &[OrderKey]) -> String {
    let (expr, descending) = keys[0];
    let op = if descending { "<" } else { ">" };
    if keys.len() == 1 {
        return format!("{expr} {op} ?");
    }
    format!(
        "({expr} {op} ? OR ({expr} = ? AND {}))",
        spelled(&keys[1..])
    )
}

/// The binds of [`after`] for the last row's `key`.
pub(crate) fn after_values(keys: &[OrderKey], key: &[Value]) -> Vec<Value> {
    if one_direction(keys) {
        let mut values = Vec::with_capacity(key.len() + 1);
        if expression_led(keys) {
            values.extend(key.first().cloned());
        }
        values.extend_from_slice(key);
        return values;
    }
    let mut values = Vec::with_capacity(key.len() * 2);
    values.extend(key.first().cloned());
    for (index, value) in key.iter().enumerate() {
        values.push(value.clone());
        if index + 1 < key.len() {
            values.push(value.clone());
        }
    }
    values
}

/// The album list's order for one sort and direction. Ties fall the way
/// the order runs.
pub(crate) fn album_keys(sort: AlbumSort, descending: bool) -> Vec<OrderKey> {
    let d = descending;
    match sort {
        AlbumSort::Name => vec![("a.title_folded", d), ("a.id", d)],
        AlbumSort::DateAdded | AlbumSort::Rediscover => {
            vec![("a.created_at", d), ("a.id", d)]
        }
        AlbumSort::Year => vec![
            (
                if d {
                    ALBUM_RELEASE_KEY
                } else {
                    "COALESCE(a.release_sort_date, '~')"
                },
                d,
            ),
            ("a.created_at", d),
            ("a.id", d),
        ],
        AlbumSort::Artist => vec![
            ("COALESCE(a.album_artist_name_folded, '')", d),
            ("a.title_folded", d),
            ("a.id", d),
        ],
        AlbumSort::Random => vec![(shuffle_key!("a.rowid"), false), ("a.id", false)],
        AlbumSort::Favorited => vec![("fav.created_at", d), ("a.id", d)],
        AlbumSort::ServerPlays => vec![
            ("COALESCE(server_plays.plays, 0)", d),
            ("a.title_folded", false),
            ("a.id", false),
        ],
    }
}

/// One page of album keys: filtering and ordering touch albums only, so the
/// track aggregation runs over the page, never the catalog. A random page
/// binds the seed first, then the filter, the cursor and the limit; the
/// favourites order binds the user first.
pub(crate) fn album_page(sort: AlbumSort, descending: bool, after_cursor: bool) -> String {
    album_list_page(sort, descending, after_cursor, false)
}

/// [`album_page`] over one user's favourites, the user bound first.
pub(crate) fn favorite_album_page(sort: AlbumSort, descending: bool, after_cursor: bool) -> String {
    album_list_page(sort, descending, after_cursor, true)
}

fn album_list_page(
    sort: AlbumSort,
    descending: bool,
    after_cursor: bool,
    favorites: bool,
) -> String {
    let keys = album_keys(sort, descending);
    let albums = if favorites || sort == AlbumSort::Favorited {
        FAVORITE_ALBUMS
    } else {
        "local_albums a"
    };
    let seed = if sort == AlbumSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let plays = if sort == AlbumSort::ServerPlays {
        " LEFT JOIN media_server_play_counts server_plays \
            ON server_plays.item_kind = 'album' AND server_plays.item_id = a.id"
    } else {
        ""
    };
    format!(
        "SELECT {} FROM {albums}{seed}{plays} WHERE {ALBUM_FILTER}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, after_cursor),
        order_by(&keys)
    )
}

/// Add the smart predicates only on requests that carry them.
pub(crate) fn album_rules_sql(text: String, active: bool) -> String {
    if active && let Some((before, after)) = text.split_once("/* album rules */") {
        return format!("{ALBUM_RULE_INPUTS}{before}{ALBUM_RULES}{after}");
    }
    // Keep the rule inputs and predicate together. A missing slot then
    // fails parameter binding instead of returning unfiltered albums.
    text
}

/// A first page's walk made to answer the key of the row at a position: one
/// row (bind 1 as the limit) past that many (bind the position).
fn key_at(walk: String) -> String {
    format!("{walk} OFFSET ?")
}

/// How many rows of a first page's walk each letter files
/// ([`LETTER_BUCKET`]), with the walk's limit bound as -1.
fn letters(walk: &str) -> String {
    format!("SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter")
}

/// The key of the album at a position in [`album_page`]'s order, over one
/// user's favourites when `favorites`: that page's binds from the top, then
/// 1 and the position.
pub(crate) fn album_key_at(sort: AlbumSort, descending: bool, favorites: bool) -> String {
    key_at(album_list_page(sort, descending, false, favorites))
}

/// How many albums each letter files in `sort` order, over one user's
/// favourites when `favorites`: the first page's binds, the limit -1.
pub(crate) fn album_letters(sort: AlbumSort, favorites: bool) -> String {
    letters(&album_list_page(sort, false, false, favorites))
}

/// The order of an artist's led albums and appearances: by title.
pub(crate) fn title_keys() -> Vec<OrderKey> {
    vec![("a.title_folded", false), ("a.id", false)]
}

/// A page of the listed albums an artist leads: the artist twice, the
/// cursor, the limit.
pub(crate) fn led_album_page(after_cursor: bool) -> String {
    let keys = title_keys();
    format!(
        "SELECT {} FROM ( \
         SELECT la.id AS id FROM local_albums la WHERE la.album_artist_id = ? \
         UNION \
         SELECT laa.local_album_id AS id FROM local_album_artists laa \
         WHERE laa.local_artist_id = ?) owned \
         JOIN local_albums a ON a.id = owned.id WHERE {}{} \
         ORDER BY {} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        after(&keys, after_cursor),
        order_by(&keys)
    )
}

/// A page of an artist's appearances: the artist, the cursor, the limit.
pub(crate) fn appearance_page(after_cursor: bool) -> String {
    let keys = title_keys();
    format!(
        "SELECT {} FROM local_albums a WHERE {APPEARANCE_FILTER}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        after(&keys, after_cursor),
        order_by(&keys)
    )
}

/// The album projection for `ids` albums.
pub(crate) fn album_rows(ids: ListLen) -> String {
    format!(
        "SELECT {ALBUM_COLUMNS} {ALBUM_JOINS} WHERE a.id IN ({}) GROUP BY a.id",
        marks(ids)
    )
}

/// The track list's order for one sort and direction. Within an album,
/// tracks keep disc and track order whichever way the albums run.
pub(crate) fn track_keys(sort: TrackSort, descending: bool) -> Vec<OrderKey> {
    let d = descending;
    match sort {
        TrackSort::Title => vec![("t.title_folded", d), ("t.id", d)],
        TrackSort::DateAdded => vec![("t.imported_at", d), ("t.id", d)],
        TrackSort::Artist => vec![
            ("COALESCE(t.artist_name_folded, '')", d),
            ("t.album_title_folded", d),
            ("t.local_album_id", d),
            ("t.disc_number", false),
            ("t.track_number", false),
            ("t.id", false),
        ],
        TrackSort::Album => vec![
            ("t.album_title_folded", d),
            ("t.local_album_id", d),
            ("t.disc_number", false),
            ("t.track_number", false),
            ("t.id", false),
        ],
        TrackSort::Random => vec![(shuffle_key!("t.search_key"), false), ("t.id", false)],
        TrackSort::Favorited => vec![("fav.created_at", d), ("t.id", d)],
        TrackSort::ServerPlays => vec![
            ("COALESCE(server_plays.plays, 0)", d),
            ("t.title_folded", false),
            ("t.id", false),
        ],
    }
}

/// The track joins, narrowed to one user's favourites when asked or when
/// the order needs them, with the seed row for a random order.
fn track_from(sort: TrackSort, favorites: bool) -> String {
    let seed = if sort == TrackSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let plays = track_play_sort_join(sort);
    if favorites || sort == TrackSort::Favorited {
        format!("FROM {FAVORITE_TRACKS} {TRACK_LOOKUPS}{seed}{plays}")
    } else {
        format!("{TRACK_JOINS}{seed}{plays}")
    }
}

fn track_play_sort_join(sort: TrackSort) -> &'static str {
    if sort == TrackSort::ServerPlays {
        " LEFT JOIN media_server_play_counts server_plays \
            ON server_plays.item_kind = 'track' AND server_plays.item_id = t.id"
    } else {
        ""
    }
}

/// The track list's text filter on the FTS index: the FTS expression, then
/// each of `short` words three times.
fn track_words(short: ListLen) -> String {
    live_track_words(LIVE_TRACK, short)
}

/// [`track_words`] after the live test `live`.
fn live_track_words(live: &str, short: ListLen) -> String {
    format!(
        "{live} AND {TRACK_TEXT_MATCH}{}",
        TRACK_WORD_LIKE.repeat(short.get())
    )
}

/// The track list's keys alone from the top, the rows `text` keeps: the
/// user of the favourites order, the seed of a random order, the filter,
/// the limit. The same rows in the same order as the first page, without
/// its joins.
fn track_walk(text: &str, sort: TrackSort, descending: bool, favorites: bool) -> String {
    let keys = track_keys(sort, descending);
    let seed = if sort == TrackSort::Random {
        SHUFFLE_SEED
    } else {
        ""
    };
    let tracks = if favorites || sort == TrackSort::Favorited {
        FAVORITE_TRACKS
    } else {
        "local_tracks t"
    };
    let plays = track_play_sort_join(sort);
    format!(
        "SELECT {} FROM {tracks}{seed}{plays} WHERE {text}{TRACK_SCOPE} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        order_by(&keys)
    )
}

/// The key of the track at a position in [`track_page_like`]'s order, over
/// one user's favourites when `favorites`: that page's binds from the top,
/// then 1 and the position.
pub(crate) fn track_key_at_like(sort: TrackSort, descending: bool, favorites: bool) -> String {
    key_at(track_walk(
        &format!("{LIVE_TRACK_WALK}{TRACK_TEXT_LIKE}"),
        sort,
        descending,
        favorites,
    ))
}

/// [`track_key_at_like`] on the FTS index with `short` short words.
pub(crate) fn track_key_at_words(
    short: ListLen,
    sort: TrackSort,
    descending: bool,
    favorites: bool,
) -> String {
    key_at(track_walk(
        &live_track_words(LIVE_TRACK_WALK, short),
        sort,
        descending,
        favorites,
    ))
}

/// How many tracks each letter files in `sort` order on the substring
/// match, over one user's favourites when `favorites`: the first page's
/// binds, the limit -1.
pub(crate) fn track_letters_like(sort: TrackSort, favorites: bool) -> String {
    letters(&track_walk(
        &format!("{LIVE_TRACK_WALK}{TRACK_TEXT_LIKE}"),
        sort,
        false,
        favorites,
    ))
}

/// [`track_letters_like`] on the FTS index with `short` short words.
pub(crate) fn track_letters_words(short: ListLen, sort: TrackSort, favorites: bool) -> String {
    letters(&track_walk(
        &live_track_words(LIVE_TRACK_WALK, short),
        sort,
        false,
        favorites,
    ))
}

/// A page of the track list on the substring match: the user of the
/// favourites order, the seed of a random order, the filter, the cursor,
/// the limit.
pub(crate) fn track_page_like(sort: TrackSort, descending: bool, after_cursor: bool) -> String {
    track_list_like(sort, descending, after_cursor, false)
}

/// [`track_page_like`] over one user's favourites, the user bound first.
pub(crate) fn favorite_track_page_like(
    sort: TrackSort,
    descending: bool,
    after_cursor: bool,
) -> String {
    track_list_like(sort, descending, after_cursor, true)
}

fn track_list_like(
    sort: TrackSort,
    descending: bool,
    after_cursor: bool,
    favorites: bool,
) -> String {
    let keys = track_keys(sort, descending);
    format!(
        "SELECT {TRACK_COLUMNS}, {} {} WHERE {TRACK_LIKE}{TRACK_SCOPE}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        track_from(sort, favorites),
        after(&keys, after_cursor),
        order_by(&keys)
    )
}

/// A page of the track list on the FTS index with `short` short words.
pub(crate) fn track_page_words(
    short: ListLen,
    sort: TrackSort,
    descending: bool,
    after_cursor: bool,
) -> String {
    track_list_words(short, sort, descending, after_cursor, false)
}

/// [`track_page_words`] over one user's favourites, the user bound first.
pub(crate) fn favorite_track_page_words(
    short: ListLen,
    sort: TrackSort,
    descending: bool,
    after_cursor: bool,
) -> String {
    track_list_words(short, sort, descending, after_cursor, true)
}

fn track_list_words(
    short: ListLen,
    sort: TrackSort,
    descending: bool,
    after_cursor: bool,
    favorites: bool,
) -> String {
    let keys = track_keys(sort, descending);
    format!(
        "SELECT {TRACK_COLUMNS}, {} {} WHERE {}{TRACK_SCOPE}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        track_from(sort, favorites),
        track_words(short),
        after(&keys, after_cursor),
        order_by(&keys)
    )
}

/// The track list's total on the FTS index with `short` short words.
pub(crate) fn track_count_words(short: ListLen) -> String {
    format!(
        "SELECT COUNT(*) FROM local_tracks t WHERE {}{TRACK_SCOPE}",
        track_words(short)
    )
}

/// Fill the rule slot only for a smart-filtered track query, so the normal
/// track list keeps its existing query plans and bind order.
pub(crate) fn track_rules_sql(text: String, active: bool) -> String {
    if active {
        debug_assert!(text.contains("/* track rules */"));
        text.replace(
            "/* track rules */",
            &format!(" AND t.id IN ({})", TRACK_RULE_MATCHES.text()),
        )
    } else {
        text
    }
}

/// [`track_count_words`] over one user's favourites, the user bound first.
pub(crate) fn favorite_track_count_words(short: ListLen) -> String {
    format!(
        "SELECT COUNT(*) FROM {FAVORITE_TRACKS} WHERE {}{TRACK_SCOPE}",
        track_words(short)
    )
}

/// The indexed tracks of `ids` albums, by album, disc and track.
pub(crate) fn album_tracks_in(ids: ListLen) -> String {
    format!(
        "SELECT {TRACK_COLUMNS} {TRACK_JOINS} \
         WHERE t.local_album_id IN ({}) AND t.availability = 'indexed' \
         ORDER BY t.local_album_id, t.disc_number, t.track_number, t.id",
        marks(ids)
    )
}

/// The release groups among `groups` that a live album with a folder image
/// or an embedded picture is identified as: the art the release-group
/// cover route serves before asking the archive.
pub(crate) fn group_art_in(groups: ListLen) -> String {
    format!(
        "SELECT DISTINCT ae.release_group_mbid FROM local_album_external_identities ae \
         JOIN local_albums a ON a.id = ae.local_album_id AND a.retired_into_album_id IS NULL \
         JOIN local_album_artwork w ON w.local_album_id = ae.local_album_id \
         AND w.source IN ('folder','embedded') \
         WHERE ae.release_group_mbid IN ({})",
        marks(groups)
    )
}

/// The artists among `ids` whose picture the library artist artwork route
/// can draw: some live album with indexed tracks that they lead or are
/// credited on has a folder image or an embedded picture.
pub(crate) fn artist_art_in(ids: ListLen) -> String {
    format!(
        "SELECT r.id FROM local_artists r WHERE r.id IN ({}) \
         AND (EXISTS (SELECT 1 FROM local_albums a \
         JOIN local_album_artwork w ON w.local_album_id = a.id \
         AND w.source IN ('folder','embedded') \
         WHERE a.album_artist_id = r.id AND a.retired_into_album_id IS NULL \
         AND a.has_indexed_track = 1) \
         OR EXISTS (SELECT 1 FROM local_album_artists laa \
         JOIN local_albums a ON a.id = laa.local_album_id \
         JOIN local_album_artwork w ON w.local_album_id = a.id \
         AND w.source IN ('folder','embedded') \
         WHERE laa.local_artist_id = r.id AND a.retired_into_album_id IS NULL \
         AND a.has_indexed_track = 1))",
        marks(ids)
    )
}

/// The track projection for `ids` live tracks.
pub(crate) fn tracks_in(ids: ListLen) -> String {
    format!(
        "SELECT {TRACK_COLUMNS} {TRACK_JOINS} \
         WHERE {LIVE_TRACK} AND t.id IN ({})",
        marks(ids)
    )
}

/// The predicate of one artist scope, with `(LED)`, `(CREDITED)` and
/// `(APPEARS)` spelled out. Contributors are the artists credited without
/// leading, and those leading albums who also appear on others'.
fn artist_scope_predicate(scope: ArtistScope) -> String {
    let predicate = match scope {
        ArtistScope::All => CREDITED_PREDICATE,
        ArtistScope::AlbumArtists => LED_PREDICATE,
        ArtistScope::Contributors => "((NOT (LED) AND (CREDITED)) OR (APPEARS))",
        ArtistScope::WithMusic => WITH_MUSIC_PREDICATE,
    };
    predicate
        .replace("(LED)", LED_PREDICATE)
        .replace("(CREDITED)", CREDITED_PREDICATE)
        .replace("(APPEARS)", APPEARS_PREDICATE)
}

/// True when a page of `scope` sorted by `sort` walks the kept artist
/// counts alone: the count sorts in every scope those counts list.
fn counts_walk(scope: ArtistScope, sort: ArtistSort) -> bool {
    matches!(sort, ArtistSort::AlbumCount | ArtistSort::AppearanceCount)
        && !matches!(scope, ArtistScope::WithMusic)
}

/// True when `ArtistSort::ServerPlays` drives off `library_artist_counts s`
/// instead of scanning `local_artists` with correlated scope subqueries.
fn server_plays_counts_drive(scope: ArtistScope, sort: ArtistSort) -> bool {
    sort == ArtistSort::ServerPlays && !matches!(scope, ArtistScope::WithMusic)
}

/// The artist list's order for one scope, sort and direction. The count
/// sorts break ties by name, A to Z, in both directions. Over the kept
/// counts every key runs one way, so most first reads the negated count;
/// elsewhere the counts are joined to the artist, zero with no row.
pub(crate) fn artist_keys(scope: ArtistScope, sort: ArtistSort, descending: bool) -> Vec<OrderKey> {
    let d = descending;
    if server_plays_counts_drive(scope, sort) {
        return vec![
            ("COALESCE(server_plays.plays, 0)", d),
            ("s.folded_name", false),
            ("s.local_artist_id", false),
        ];
    }
    let walk = counts_walk(scope, sort);
    let count = match (sort, d, walk) {
        (ArtistSort::Name, ..) => return vec![("r.folded_name", d), ("r.id", d)],
        (ArtistSort::DateAdded, ..) => return vec![("r.created_at", d), ("r.id", d)],
        (ArtistSort::Favorited, ..) => return vec![("fav.created_at", d), ("r.id", d)],
        (ArtistSort::MyPlays, ..) => "COALESCE(plays.total, 0)",
        (ArtistSort::ServerPlays, ..) => "COALESCE(server_plays.plays, 0)",
        (ArtistSort::AlbumCount, true, true) => "s.album_count_neg",
        (ArtistSort::AlbumCount, false, true) => "s.album_count",
        (ArtistSort::AppearanceCount, true, true) => "s.appearance_count_neg",
        (ArtistSort::AppearanceCount, false, true) => "s.appearance_count",
        (ArtistSort::AlbumCount, _, false) => "COALESCE(s.album_count, 0)",
        (ArtistSort::AppearanceCount, _, false) => "COALESCE(s.appearance_count, 0)",
    };
    if walk {
        vec![
            (count, false),
            ("s.folded_name", false),
            ("s.local_artist_id", false),
        ]
    } else {
        vec![(count, d), ("r.folded_name", false), ("r.id", false)]
    }
}

/// The scope of a walk over the kept counts, whose rows are the credited
/// artists. Album artists are the rows leading an album: a bound on the
/// walked album count is written on that column, so the first page seeks
/// it, and after a cursor the lower bound is left out, since the cursor
/// came from a row in scope and the walk only moves up from it. Contributors
/// are the rows leading nothing and the ones with an appearance, which no
/// one column bounds, so their walk only filters.
fn counts_scope(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    after: bool,
) -> &'static str {
    match (scope, sort, descending) {
        (ArtistScope::AlbumArtists, ArtistSort::AlbumCount, false) if after => "1",
        (ArtistScope::AlbumArtists, ArtistSort::AlbumCount, false) => "s.album_count > 0",
        (ArtistScope::AlbumArtists, ArtistSort::AlbumCount, true) => "s.album_count_neg < 0",
        (ArtistScope::AlbumArtists, ..) => "+s.album_count > 0",
        (ArtistScope::Contributors, ..) => "(+s.album_count = 0 OR +s.appearance_count > 0)",
        _ => "1",
    }
}

/// One page of artist keys in a scope: the listener for the order by
/// plays, the name filter (bound twice), the cursor, with `min_tracks` the
/// minimum tracks as [`min_tracks_test`] binds it, the limit. A count sort
/// walks the kept counts.
pub(crate) fn artist_page(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    after_cursor: bool,
    min_tracks: bool,
    rated: bool,
    smart: bool,
) -> String {
    let keys = artist_keys(scope, sort, descending);
    if server_plays_counts_drive(scope, sort) {
        let scope_where = match scope {
            ArtistScope::AlbumArtists => "s.album_count > 0",
            ArtistScope::Contributors => "(s.album_count = 0 OR s.appearance_count > 0)",
            ArtistScope::All | ArtistScope::WithMusic => "1",
        };
        let page = |lead: &str, limit: &str| {
            format!(
                "SELECT {lead}{} FROM library_artist_counts s \
                 LEFT JOIN media_server_play_counts server_plays \
                     ON server_plays.item_kind = 'artist' AND server_plays.item_id = s.local_artist_id \
                 WHERE {scope_where} AND (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){} \
                 ORDER BY {} LIMIT {limit}",
                key_columns(&keys),
                after(&keys, after_cursor),
                order_by(&keys)
            )
        };
        return if min_tracks || rated || smart {
            with_min_tracks(
                &keys,
                &artist_tests(scope, ArtistIdCol::Walk, min_tracks, rated, smart),
                |lead| page(lead, "-1"),
            )
        } else {
            page("", "?")
        };
    }
    if !counts_walk(scope, sort) {
        return artist_list_page(
            scope,
            sort,
            descending,
            false,
            ArtistPageShape {
                after_cursor,
                min_tracks,
                rated,
                smart,
            },
        );
    }
    let page = |lead: &str, limit: &str| {
        format!(
            "SELECT {lead}{} FROM library_artist_counts s \
             WHERE {} AND (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){} ORDER BY {} LIMIT {limit}",
            key_columns(&keys),
            counts_scope(scope, sort, descending, after_cursor),
            after(&keys, after_cursor),
            order_by(&keys)
        )
    };
    if min_tracks || rated || smart {
        with_min_tracks(
            &keys,
            &artist_tests(scope, ArtistIdCol::Walk, min_tracks, rated, smart),
            |lead| page(lead, "-1"),
        )
    } else {
        page("", "?")
    }
}

/// A page of `keys` that keeps only artists holding the minimum tracks of
/// `scope` ([`min_tracks_test`]): the page's ordered walk, built by `page`
/// with a leading column and no limit, read in order with the minimum
/// tested on each row until the page is full. Testing it inside the walk
/// would test every artist before a sort. The walk's limit of -1 keeps
/// SQLite from folding the outer test into it, and SQLite reads the walk
/// as a co-routine, in its order; an outer `ORDER BY` would sort the page
/// a second time (the plan gate holds the shape, and the list test holds
/// the filtered order to the unfiltered one).
fn with_min_tracks(keys: &[OrderKey], tests: &str, page: impl FnOnce(&str) -> String) -> String {
    let (id, _) = keys.last().copied().unwrap_or(("r.id", false));
    let columns = (0..keys.len())
        .map(|index| format!("k{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT {columns} FROM ({}) WHERE {} LIMIT ?",
        page(&format!("{id} AS min_artist, ")),
        tests
    )
}

/// Which column carries the artist id in [`min_tracks_test`] and [`rating_test`].
#[derive(Clone, Copy)]
enum ArtistIdCol {
    /// `min_artist` projected by a page walk subquery.
    Walk,
    /// `r.id` over `local_artists r`.
    ArtistRow,
    /// `s.local_artist_id` over `library_artist_counts s`.
    CountsRow,
}

/// The minimum-tracks test of an artist list's `scope`, over `id_col`:
/// album artists by their led tracks, contributors by their appearances,
/// each the count its card shows, and the other scopes by either. Binds
/// the minimum, then the minimum less one, twice for the other scopes.
fn min_tracks_test(scope: ArtistScope, id_col: ArtistIdCol) -> &'static str {
    match (scope, id_col) {
        (ArtistScope::AlbumArtists, ArtistIdCol::Walk) => {
            concat!("((", artist_min_led_tracks!("min_artist"), ") = ?)")
        }
        (ArtistScope::AlbumArtists, ArtistIdCol::ArtistRow) => {
            concat!("((", artist_min_led_tracks!("r.id"), ") = ?)")
        }
        (ArtistScope::AlbumArtists, ArtistIdCol::CountsRow) => {
            concat!("((", artist_min_led_tracks!("s.local_artist_id"), ") = ?)")
        }
        (ArtistScope::Contributors, ArtistIdCol::Walk) => {
            concat!("((", artist_min_appearances!("min_artist"), ") = ?)")
        }
        (ArtistScope::Contributors, ArtistIdCol::ArtistRow) => {
            concat!("((", artist_min_appearances!("r.id"), ") = ?)")
        }
        (ArtistScope::Contributors, ArtistIdCol::CountsRow) => {
            concat!("((", artist_min_appearances!("s.local_artist_id"), ") = ?)")
        }
        (ArtistScope::All | ArtistScope::WithMusic, ArtistIdCol::Walk) => concat!(
            "((",
            artist_min_led_tracks!("min_artist"),
            " OR ",
            artist_min_appearances!("min_artist"),
            ") = ?)"
        ),
        (ArtistScope::All | ArtistScope::WithMusic, ArtistIdCol::ArtistRow) => concat!(
            "((",
            artist_min_led_tracks!("r.id"),
            " OR ",
            artist_min_appearances!("r.id"),
            ") = ?)"
        ),
        (ArtistScope::All | ArtistScope::WithMusic, ArtistIdCol::CountsRow) => concat!(
            "((",
            artist_min_led_tracks!("s.local_artist_id"),
            " OR ",
            artist_min_appearances!("s.local_artist_id"),
            ") = ?)"
        ),
    }
}

/// The rating test of an artist list, over `id_col`: the user rated the
/// artist within the span ([`rated_within!`]'s binds).
fn rating_test(id_col: ArtistIdCol) -> &'static str {
    match id_col {
        ArtistIdCol::Walk => rated_within!("artist", "min_artist"),
        ArtistIdCol::ArtistRow => rated_within!("artist", "r.id"),
        ArtistIdCol::CountsRow => rated_within!("artist", "s.local_artist_id"),
    }
}

/// An artist list's tests after its walk or in its count, `AND`ed: the
/// track bound ([`min_tracks_test`]) first, then the rating
/// ([`rating_test`]). Empty when neither filters.
fn artist_tests(
    scope: ArtistScope,
    id_col: ArtistIdCol,
    min_tracks: bool,
    rated: bool,
    smart: bool,
) -> String {
    let mut tests = Vec::new();
    if min_tracks {
        tests.push(min_tracks_test(scope, id_col).to_owned());
    }
    if rated {
        tests.push(rating_test(id_col).to_owned());
    }
    if smart {
        let id = match id_col {
            ArtistIdCol::Walk => "min_artist",
            ArtistIdCol::ArtistRow => "r.id",
            ArtistIdCol::CountsRow => "s.local_artist_id",
        };
        tests.push(format!(
            "((SELECT COUNT(*) FROM json_each(?) j CROSS JOIN (SELECT ? AS user_id) account \
            WHERE CASE json_extract(j.value, '$.field') \
            WHEN 'rating' THEN EXISTS (SELECT 1 FROM catalog_user_ratings v \
                WHERE v.user_id = account.user_id AND v.item_kind = 'artist' AND v.item_id = {id} \
                AND CASE json_extract(j.value, '$.op') \
                    WHEN 'is' THEN v.rating = json_extract(j.value, '$.value') \
                    WHEN 'atLeast' THEN v.rating >= json_extract(j.value, '$.value') \
                    WHEN 'atMost' THEN v.rating <= json_extract(j.value, '$.value') END) \
            WHEN 'favorite' THEN (EXISTS (SELECT 1 FROM catalog_user_favorites f \
                WHERE f.user_id = account.user_id AND f.item_kind = 'artist' AND f.item_id = {id})) \
                = json_extract(j.value, '$.value') END) >= ?)"
        ));
    }
    tests.join(" AND ")
}

droppedneedle_kernel::sql_choice! {
    /// Where an artist page starts and whether it filters by a track
    /// bound and by the caller's rating: the last choices of
    /// [`artist_page`], as one for the family list.
    pub(crate) struct ArtistPageShape {
        pub(crate) after_cursor: bool,
        pub(crate) min_tracks: bool,
        pub(crate) rated: bool,
        pub(crate) smart: bool,
    }
}

/// [`artist_page`] over one [`ArtistPageShape`]: the family's builder.
pub(crate) fn artist_page_shapes(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    shape: ArtistPageShape,
) -> String {
    artist_page(
        scope,
        sort,
        descending,
        shape.after_cursor,
        shape.min_tracks,
        shape.rated,
        shape.smart,
    )
}

/// [`favorite_artist_page`] over one [`ArtistPageShape`]: the family's
/// builder.
pub(crate) fn favorite_artist_page_shapes(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    shape: ArtistPageShape,
) -> String {
    favorite_artist_page(
        scope,
        sort,
        descending,
        shape.after_cursor,
        shape.min_tracks,
        shape.rated,
        shape.smart,
    )
}

droppedneedle_kernel::sql_choice! {
    /// What a first page of artists reads besides its scope and order: one
    /// user's favourites, a track bound, the caller's rating.
    pub(crate) struct ArtistWalk {
        pub(crate) favorites: bool,
        pub(crate) min_tracks: bool,
        pub(crate) rated: bool,
        pub(crate) smart: bool,
    }
}

/// The first page of artists [`artist_page`] or [`favorite_artist_page`]
/// reads for `walk`.
fn artist_walk(scope: ArtistScope, sort: ArtistSort, descending: bool, walk: ArtistWalk) -> String {
    let (min_tracks, rated, smart) = (walk.min_tracks, walk.rated, walk.smart);
    if walk.favorites {
        favorite_artist_page(scope, sort, descending, false, min_tracks, rated, smart)
    } else {
        artist_page(scope, sort, descending, false, min_tracks, rated, smart)
    }
}

/// The key of the artist at a position in a scope's order: the first
/// page's binds, then 1 and the position.
pub(crate) fn artist_key_at(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    walk: ArtistWalk,
) -> String {
    key_at(artist_walk(scope, sort, descending, walk))
}

/// How many artists of a scope each letter files by name: the first page's
/// binds, the limit -1.
pub(crate) fn artist_letters(scope: ArtistScope, walk: ArtistWalk) -> String {
    letters(&artist_walk(scope, ArtistSort::Name, false, walk))
}

/// The order of a user's favourite artists: [`artist_keys`] off the kept
/// counts, since the favourites drive the walk.
pub(crate) fn favorite_artist_keys(sort: ArtistSort, descending: bool) -> Vec<OrderKey> {
    artist_keys(ArtistScope::WithMusic, sort, descending)
}

/// One page of a user's favourite artists in a scope: the user, the
/// listener for the order by plays, the name filter (bound twice), the
/// cursor, with `min_tracks` the minimum tracks as [`min_tracks_test`]
/// binds it, the limit. Ordered by [`favorite_artist_keys`].
pub(crate) fn favorite_artist_page(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    after_cursor: bool,
    min_tracks: bool,
    rated: bool,
    smart: bool,
) -> String {
    artist_list_page(
        scope,
        sort,
        descending,
        true,
        ArtistPageShape {
            after_cursor,
            min_tracks,
            rated,
            smart,
        },
    )
}

fn artist_list_page(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    favorites: bool,
    shape: ArtistPageShape,
) -> String {
    let ArtistPageShape {
        after_cursor,
        min_tracks,
        rated,
        smart,
    } = shape;
    let keys = if favorites {
        favorite_artist_keys(sort, descending)
    } else {
        artist_keys(scope, sort, descending)
    };
    let page = |lead: &str, limit: &str| {
        format!(
            "SELECT {lead}{} FROM {} \
             WHERE r.retired_into_artist_id IS NULL AND ({}) \
             AND (? IS NULL OR r.folded_name LIKE ? ESCAPE '\\'){} ORDER BY {} LIMIT {limit}",
            key_columns(&keys),
            artist_from(sort, favorites),
            artist_scope_predicate(scope),
            after(&keys, after_cursor),
            order_by(&keys)
        )
    };
    if min_tracks || rated || smart {
        with_min_tracks(
            &keys,
            &artist_tests(scope, ArtistIdCol::Walk, min_tracks, rated, smart),
            |lead| page(lead, "-1"),
        )
    } else {
        page("", "?")
    }
}

/// One page of artist ids in a scope at an offset, for the player apps:
/// the name filter (bound twice), the limit, the offset. The store refuses
/// the order by plays, whose listener this page does not bind.
pub(crate) fn artist_offset_page(scope: ArtistScope, sort: ArtistSort, descending: bool) -> String {
    format!(
        "SELECT r.id FROM {} \
         WHERE r.retired_into_artist_id IS NULL AND ({}) \
         AND (? IS NULL OR r.folded_name LIKE ? ESCAPE '\\') \
         ORDER BY {} LIMIT ? OFFSET ?",
        artist_from(sort, false),
        artist_scope_predicate(scope),
        order_by(&artist_keys(ArtistScope::WithMusic, sort, descending))
    )
}

/// The artists `r` a page reads: one user's favourites when asked or when
/// the order needs them, with the kept counts for a count sort that does
/// not walk them, or one listener's (bound) plays per artist for the order
/// by plays.
fn artist_from(sort: ArtistSort, favorites: bool) -> String {
    let artists = if favorites || sort == ArtistSort::Favorited {
        FAVORITE_ARTISTS
    } else {
        "local_artists r"
    };
    let counts = match sort {
        ArtistSort::AlbumCount | ArtistSort::AppearanceCount => {
            " LEFT JOIN library_artist_counts s ON s.local_artist_id = r.id"
        }
        ArtistSort::MyPlays => {
            " LEFT JOIN (SELECT local_artist_id, COUNT(*) AS total \
            FROM library_play_history WHERE user_id = ? AND local_artist_id IS NOT NULL \
            GROUP BY local_artist_id) plays ON plays.local_artist_id = r.id"
        }
        ArtistSort::ServerPlays => {
            " LEFT JOIN media_server_play_counts server_plays \
            ON server_plays.item_kind = 'artist' AND server_plays.item_id = r.id"
        }
        ArtistSort::Name | ArtistSort::DateAdded | ArtistSort::Favorited => "",
    };
    format!("{artists}{counts}")
}

/// Scope filter over `library_artist_counts s` for scopes it covers.
fn counts_scope_filter(scope: ArtistScope) -> Option<&'static str> {
    match scope {
        ArtistScope::All => Some(""),
        ArtistScope::AlbumArtists => Some(" AND s.album_count > 0"),
        ArtistScope::Contributors => Some(" AND (s.album_count = 0 OR s.appearance_count > 0)"),
        ArtistScope::WithMusic => None,
    }
}

/// How many artists of one scope match the name filter (bound twice) and,
/// with `min_tracks`, hold the scope's minimum tracks as
/// [`min_tracks_test`] binds it.
pub(crate) fn artist_scope_count(
    scope: ArtistScope,
    min_tracks: bool,
    rated: bool,
    smart: bool,
) -> String {
    if let Some(filter) = counts_scope_filter(scope) {
        format!(
            "SELECT COUNT(*) FROM library_artist_counts s \
             WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){filter}{}",
            scope_min_tracks(scope, ArtistIdCol::CountsRow, min_tracks, rated, smart)
        )
    } else {
        format!(
            "SELECT COUNT(*) FROM local_artists r{ARTIST_NAME_FILTER} AND ({}){}",
            artist_scope_predicate(scope),
            scope_min_tracks(scope, ArtistIdCol::ArtistRow, min_tracks, rated, smart)
        )
    }
}

/// [`artist_scope_count`] among one user's favourites, the user bound
/// first.
pub(crate) fn favorite_artist_scope_count(
    scope: ArtistScope,
    min_tracks: bool,
    rated: bool,
    smart: bool,
) -> String {
    if let Some(filter) = counts_scope_filter(scope) {
        format!(
            "SELECT COUNT(*) FROM catalog_user_favorites fav \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
             WHERE fav.item_kind = 'artist' AND fav.user_id = ? \
             AND (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){filter}{}",
            scope_min_tracks(scope, ArtistIdCol::CountsRow, min_tracks, rated, smart)
        )
    } else {
        format!(
            "SELECT COUNT(*) FROM {FAVORITE_ARTISTS}{ARTIST_NAME_FILTER} AND ({}){}",
            artist_scope_predicate(scope),
            scope_min_tracks(scope, ArtistIdCol::ArtistRow, min_tracks, rated, smart)
        )
    }
}

/// [`artist_tests`] over `id_col` when a count filters by either.
fn scope_min_tracks(
    scope: ArtistScope,
    id_col: ArtistIdCol,
    min_tracks: bool,
    rated: bool,
    smart: bool,
) -> String {
    if min_tracks || rated || smart {
        format!(
            " AND {}",
            artist_tests(scope, id_col, min_tracks, rated, smart)
        )
    } else {
        String::new()
    }
}

/// The live artist projection for `ids` artists.
pub(crate) fn artist_rows(ids: ListLen) -> String {
    format!(
        "SELECT {ARTIST_COLUMNS} {ARTIST_JOINS} WHERE r.id IN ({}) AND r.retired_into_artist_id IS NULL",
        marks(ids)
    )
}

/// Owned albums led per artist id and their indexed tracks, whoever is
/// credited on them, one grouped pass over `ids` leaders (bound twice).
pub(crate) fn artist_album_counts(ids: ListLen) -> String {
    let ids = marks(ids);
    format!(
        "SELECT owned.artist_id AS id, COUNT(*) AS total, \
         SUM((SELECT COUNT(*) FROM local_tracks t WHERE {})) AS tracks \
         FROM ( \
             SELECT la.album_artist_id AS artist_id, la.id AS album_id \
             FROM local_albums la WHERE la.album_artist_id IN ({ids}) AND {} \
             UNION \
             SELECT laa.local_artist_id AS artist_id, lb.id AS album_id \
             FROM local_album_artists laa \
             JOIN local_albums lb ON lb.id = laa.local_album_id \
             WHERE laa.local_artist_id IN ({ids}) AND {} \
         ) owned GROUP BY 1",
        album_track!("t", "owned.album_id"),
        owned_album!("la"),
        owned_album!("lb")
    )
}

/// Indexed credited tracks, appearance albums and appearance tracks per
/// artist id, from the kept artist and album pairs of live albums. An
/// appearance is on an album led by someone else.
pub(crate) fn artist_credit_counts(ids: ListLen) -> String {
    format!(
        "SELECT p.local_artist_id AS id, SUM(p.indexed_tracks) AS tracks, \
         SUM(p.appearance) AS appearances, \
         SUM(p.appearance * p.indexed_tracks) AS appearance_tracks \
         FROM library_artist_album_credits p \
         WHERE p.local_artist_id IN ({}) AND p.live = 1 GROUP BY 1",
        marks(ids)
    )
}

/// Which of `ids` items of one kind a user favorited: the user, the kind,
/// then the ids.
pub(crate) fn favorites_in(ids: ListLen) -> String {
    format!(
        "SELECT item_id FROM catalog_user_favorites \
         WHERE user_id = ? AND item_kind = ? AND item_id IN ({})",
        marks(ids)
    )
}

/// Each of `ids` identifiers with the live album it names now, or NULL, in
/// [`CURRENT_ALBUM`]'s order: the live album itself, its alias, the album
/// it was retired into.
pub(crate) fn current_albums(ids: ListLen) -> String {
    let asked = vec!["(?)"; ids.get()].join(", ");
    format!(
        "WITH asked(identifier) AS (VALUES {asked}) \
         SELECT q.identifier, COALESCE( \
         (SELECT a.id FROM local_albums a WHERE a.id = q.identifier \
          AND a.retired_into_album_id IS NULL), \
         (SELECT b.id FROM local_album_aliases x \
          JOIN local_albums b ON b.id = x.local_album_id \
          WHERE x.alias = lower(q.identifier) AND b.retired_into_album_id IS NULL LIMIT 1), \
         (SELECT b.id FROM local_albums a \
          JOIN local_albums b ON b.id = a.retired_into_album_id \
          WHERE a.id = q.identifier AND b.retired_into_album_id IS NULL LIMIT 1)) \
         FROM asked q"
    )
}

/// Owned albums holding one of `ids` lowercase release groups.
pub(crate) fn owners_by_group(ids: ListLen) -> String {
    format!(
        "{}SELECT album_id, group_mbid FROM ({})",
        asked_groups(ids),
        owns_group!("IN (SELECT g FROM asked)")
    )
}

/// Owned albums identified as one of `ids` lowercase releases, never through
/// a guess flagged `NAMED_GROUP_DIFFERS`. Tags are not read: nothing indexes
/// a track's tagged release, and a tag-only album is reached by its group.
pub(crate) fn owners_by_release(ids: ListLen) -> String {
    format!(
        "SELECT e.local_album_id, lower(e.release_mbid) \
         FROM local_album_external_identities e JOIN local_albums b ON b.id = e.local_album_id \
         WHERE e.release_mbid IS NOT NULL AND lower(e.release_mbid) IN ({}) AND {} AND {} \
         AND NOT {}",
        marks(ids),
        musicbrainz!("e"),
        owned_album!("b"),
        named_group_guess!("e.local_album_id")
    )
}

/// The owned artists among `ids` lowercase MBIDs.
pub(crate) fn owned_artists_in(ids: ListLen) -> String {
    format!(
        "SELECT DISTINCT lower(e.provider_artist_id) \
         FROM local_artist_external_identities e \
         JOIN local_artists a ON a.id = e.local_artist_id \
         WHERE lower(e.provider_artist_id) IN ({}) AND {} AND {}",
        marks(ids),
        musicbrainz!("e"),
        owned_artist!("a")
    )
}

/// The album MBIDs among `ids` with an open request.
pub(crate) fn requested_in(ids: ListLen) -> String {
    format!(
        "SELECT musicbrainz_id_lower FROM request_history \
         WHERE {OPEN_REQUEST} AND musicbrainz_id_lower IN ({})",
        marks(ids)
    )
}

/// The ISRCs among `ids` (uppercase) an indexed library track's tags carry.
/// Seeks `idx_local_track_isrcs_isrc` directly and checks `local_tracks` by
/// primary key for `availability = 'indexed'`.
pub(crate) fn owned_isrcs_in(ids: ListLen) -> String {
    format!(
        "SELECT DISTINCT i.isrc \
         FROM local_track_isrcs i \
         JOIN local_tracks t ON t.id = i.local_track_id \
         WHERE i.isrc IN ({}) AND +t.availability = 'indexed'",
        marks(ids)
    )
}

/// The recordings among `ids` (lowercase) an indexed library track is: by
/// its identity's recording, else by the one its tags carry. Each side is
/// reached by its lowercase index.
pub(crate) fn owned_recordings_in(ids: ListLen) -> String {
    format!(
        "{}SELECT a.g FROM asked a WHERE EXISTS (SELECT 1 \
         FROM local_track_external_identities tri JOIN local_tracks t ON t.id = tri.local_track_id \
         WHERE lower(tri.recording_mbid) = a.g AND tri.provider = 'musicbrainz' \
         AND +t.availability = 'indexed') \
         OR EXISTS (SELECT 1 FROM local_tracks t \
         WHERE t.embedded_recording_mbid IS NOT NULL \
         AND lower(t.embedded_recording_mbid) = a.g \
         AND +t.availability = 'indexed' AND NOT EXISTS (SELECT 1 \
         FROM local_track_external_identities x WHERE x.local_track_id = t.id \
         AND x.provider = 'musicbrainz' AND x.recording_mbid IS NOT NULL))",
        asked_groups(ids)
    )
}

/// The recording MBIDs among `ids` ledger keys (`track:` and the lowercase
/// MBID) with an open request.
pub(crate) fn requested_tracks_in(ids: ListLen) -> String {
    format!(
        "SELECT substr(musicbrainz_id_lower, 7) FROM request_history \
         WHERE request_kind = 'track' AND {OPEN_STATUS} AND musicbrainz_id_lower IN ({})",
        marks(ids)
    )
}

/// The streamable-track test, with a unary plus when the page walks the
/// table or another index (insertion order, year, a play-history order):
/// driven from an availability index, which looks free because nearly
/// every track is streamable, such a page would sort the whole catalog.
fn streamable(row_check: bool) -> &'static str {
    if row_check {
        "+t.availability = 'indexed'"
    } else {
        "t.availability = 'indexed'"
    }
}

/// The player track filters over `t` (and `a` when the shape reads the
/// album), for the tracks `key` names. Binds, in order: the FTS expression and each short word three
/// times (or, past two, all of them as a JSON list), or the LIKE pattern
/// three times; the folded title, the album,
/// the album artists as a JSON list twice, the lowest and highest year, the
/// [`PLAYER_TRACK_SCOPE`] binds when scoped, the played ids as a JSON list.
fn player_track_filter(shape: TrackShape, key: TrackKey, row_check: bool) -> String {
    // One album's, one exact title's or some album artists' tracks are
    // reached through their key, never by a walk of an availability index,
    // which with no statistics yet looks as good as the key.
    let row_check = row_check || key != TrackKey::Open || shape.album_artists;
    let mut text = streamable(row_check).to_owned();
    match shape.text {
        TextMatch::Off => {}
        TextMatch::Like => text.push_str(
            " AND (t.title_folded LIKE ? ESCAPE '\\' OR t.artist_name_folded LIKE ? ESCAPE '\\' \
             OR t.album_title_folded LIKE ? ESCAPE '\\')",
        ),
        TextMatch::Words => {
            text.push_str(" AND ");
            text.push_str(TRACK_TEXT_MATCH);
        }
        TextMatch::OneShort | TextMatch::TwoShort => {
            text.push_str(" AND ");
            text.push_str(TRACK_TEXT_MATCH);
            text.push_str(TRACK_WORD_LIKE);
            if shape.text == TextMatch::TwoShort {
                text.push_str(TRACK_WORD_LIKE);
            }
        }
        TextMatch::ManyShort => {
            text.push_str(" AND ");
            text.push_str(TRACK_TEXT_MATCH);
            text.push_str(PLAYER_SHORT_WORDS);
        }
    }
    if key.title() {
        text.push_str(" AND t.title_folded = ?");
    }
    if key.album() {
        text.push_str(" AND t.local_album_id = ?");
    }
    if shape.album_artists {
        text.push_str(
            " AND +a.retired_into_album_id IS NULL \
             AND t.local_album_id IN ( \
                 SELECT la.id FROM local_albums la \
                 WHERE la.album_artist_id IN (SELECT value FROM json_each(?)) \
                 UNION \
                 SELECT laa.local_album_id FROM local_album_artists laa \
                 WHERE laa.local_artist_id IN (SELECT value FROM json_each(?)))",
        );
    }
    if shape.years {
        text.push_str(" AND t.year >= ? AND t.year <= ?");
    }
    if shape.scoped {
        text.push_str(PLAYER_TRACK_SCOPE);
    }
    text.push_str(match shape.played {
        PlayedFilter::Any => "",
        PlayedFilter::Played => " AND t.id IN (SELECT value FROM json_each(?))",
        PlayedFilter::Unplayed => " AND t.id NOT IN (SELECT value FROM json_each(?))",
    });
    text
}

/// The tracks a player page reads: with their album when the filters or
/// the order read it.
fn player_track_rows(shape: TrackShape, album_order: bool) -> &'static str {
    if shape.album_artists || album_order {
        "local_tracks t JOIN local_albums a ON a.id = t.local_album_id"
    } else {
        "local_tracks t"
    }
}

/// The ORDER BY of a player track page; ids break ties.
fn player_track_order(sequence: TrackSequence) -> String {
    match sequence {
        TrackSequence::Album => "a.album_artist_name_folded ASC, a.title_folded ASC, a.id ASC, \
             t.disc_number ASC, t.track_number ASC, t.id ASC"
            .to_owned(),
        TrackSequence::Disc => "t.disc_number ASC, t.track_number ASC, t.id ASC".to_owned(),
        TrackSequence::Title => "t.title_folded ASC, t.id ASC".to_owned(),
        TrackSequence::Newest => "t.imported_at DESC, t.id ASC".to_owned(),
        TrackSequence::Random | TrackSequence::Shuffle => "t.search_key ASC".to_owned(),
        TrackSequence::Natural => "t.search_key ASC".to_owned(),
        TrackSequence::AddedUp => "t.imported_at ASC, t.id ASC".to_owned(),
        TrackSequence::AddedDown => "t.imported_at DESC, t.id DESC".to_owned(),
        TrackSequence::TitleDown => "t.title_folded DESC, t.id DESC".to_owned(),
        TrackSequence::YearUp => "t.year ASC, t.id ASC".to_owned(),
        TrackSequence::YearDown => "t.year DESC, t.id DESC".to_owned(),
    }
}

/// One page of player track ids over the whole library.
pub(crate) fn player_track_page(shape: TrackShape, sequence: TrackSequence) -> String {
    track_page(shape, TrackKey::Open, sequence)
}

/// One page of one album's player track ids.
pub(crate) fn player_album_track_page(
    shape: TrackShape,
    key: AlbumKey,
    sequence: TrackSequence,
) -> String {
    track_page(shape, key.into(), sequence)
}

/// One page of the player track ids with an exact title.
pub(crate) fn player_title_track_page(shape: TrackShape, sequence: TrackSequence) -> String {
    track_page(shape, TrackKey::Title, sequence)
}

/// One page of player track ids: the seed of a shuffle, the filters, limit,
/// offset. The ids are paged over the narrow join; the rich rows are read
/// for the page alone.
fn track_page(shape: TrackShape, key: TrackKey, sequence: TrackSequence) -> String {
    let row_check = matches!(
        sequence,
        TrackSequence::Natural | TrackSequence::YearUp | TrackSequence::YearDown
    );
    let rows = player_track_rows(shape, sequence == TrackSequence::Album);
    let filter = player_track_filter(shape, key, row_check);
    let order = match sequence {
        TrackSequence::Shuffle => PLAYER_SHUFFLE_KEY,
        TrackSequence::Random => "RANDOM()",
        TrackSequence::Natural if shape == TrackShape::OPEN && key == TrackKey::Open => {
            return PLAYER_NATURAL_PAGE.to_owned();
        }
        _ => {
            return format!(
                "SELECT t.id FROM {rows} WHERE {filter} ORDER BY {} LIMIT ? OFFSET ?",
                player_track_order(sequence)
            );
        }
    };
    // A random order sorts every track: the keys are worked out from the
    // search keys alone, which a narrow index holds, and only the page's
    // rows are read for their ids.
    format!(
        "SELECT pt.id FROM (SELECT t.search_key AS k, {order} AS o \
         FROM {rows} WHERE {filter} ORDER BY o, k LIMIT ? OFFSET ?) p \
         CROSS JOIN local_tracks pt WHERE pt.search_key = p.k ORDER BY p.o, p.k"
    )
}

/// How many tracks pass the filters, over the whole library.
pub(crate) fn player_track_count(shape: TrackShape) -> String {
    track_count(shape, TrackKey::Open)
}

/// How many tracks of one album or one exact title pass the filters.
pub(crate) fn player_keyed_track_count(shape: TrackShape, key: KeyedBy) -> String {
    track_count(shape, key.into())
}

fn track_count(shape: TrackShape, key: TrackKey) -> String {
    format!(
        "SELECT COUNT(*) FROM {} WHERE {}",
        player_track_rows(shape, false),
        player_track_filter(shape, key, false)
    )
}

/// The player projection for `ids` streamable tracks on live albums.
pub(crate) fn player_tracks_in(ids: ListLen) -> String {
    format!(
        "SELECT {PLAYER_TRACK_COLUMNS} {PLAYER_TRACK_JOINS} \
         WHERE {LIVE_TRACK} AND t.id IN ({})",
        marks(ids)
    )
}

/// `PLAYER_TRACKS_OF_RECORDINGS` for `ids` lowercase recording MBIDs, each
/// bound three times: the streamable tracks whose recording id as pages
/// read it (the match row's, else the tags') is one of them, on an album
/// the lists show, by album, disc and track.
pub(crate) fn player_tracks_of_recordings(ids: ListLen) -> String {
    let marks = marks(ids);
    format!(
        "SELECT {PLAYER_TRACK_COLUMNS} {PLAYER_TRACK_JOINS} \
         WHERE {LIVE_TRACK} AND {} AND lower({}) IN ({marks}) \
         AND t.id IN (SELECT local_track_id FROM local_track_external_identities \
         WHERE lower(recording_mbid) IN ({marks}) UNION SELECT id FROM local_tracks \
         WHERE embedded_recording_mbid IS NOT NULL \
         AND lower(embedded_recording_mbid) IN ({marks})) \
         ORDER BY a.title_folded, a.id, t.disc_number, t.track_number, t.id",
        owned_album!("a"),
        recording_mbid!("te", "t"),
    )
}

/// The listener's played values per track, one row each with a play count
/// above 0: `id`, `plays` and `played_at` (whole seconds). `ids` limits it
/// to some tracks (binds: the listener, the ids, the listener, the ids);
/// without, every track the listener played or marked (binds: the listener
/// twice).
///
/// A track's counted plays are the listener's plays of it later than its
/// unplayed mark, in whole seconds, or all of them when it has none. Its
/// play count is that number, or 1 when it is marked played and has none;
/// its last play is the latest counted play, else the played mark.
///
/// The plays are grouped per track from the index over listener, track and
/// time, and each track's mark is then looked up by key, so the cost is one
/// probe per played track. Only a track marked unplayed has its plays read
/// again, from the same index, for those after the mark. A track marked
/// played with no play at all comes from the marks by key.
///
/// This rule for a track also lives in the schema's refresh trigger
/// `trg_user_album_plays_refresh`, which keeps the album values in
/// `library_user_album_plays`. Changing it takes a migration that recreates
/// that refresh and runs its backfill again.
fn track_values(ids: Option<ListLen>) -> String {
    let (plays, marked) = match ids {
        None => (
            format!("FROM {PLAYS} WHERE h.user_id = ? AND h.local_track_id IS NOT NULL"),
            format!("FROM {MARKS} WHERE m.user_id = ?"),
        ),
        Some(ids) => {
            let ids = marks(ids);
            (
                format!("FROM {PLAYS} WHERE h.user_id = ? AND h.local_track_id IN ({ids})"),
                format!("FROM {MARKS} WHERE m.user_id = ? AND m.local_track_id IN ({ids})"),
            )
        }
    };
    let after_mark = |aggregate: &str| {
        format!(
            "(SELECT {aggregate} FROM {PLAYS} \
             WHERE h.user_id = p.user AND h.local_track_id = p.id AND {AFTER_MARK})"
        )
    };
    format!(
        "SELECT id, CASE WHEN plays > 0 THEN plays ELSE 1 END AS plays, \
         COALESCE(played_at, marked) AS played_at FROM (\
         SELECT p.id AS id, \
         CASE WHEN m.marked_unplayed_at IS NULL THEN p.plays ELSE {count} END AS plays, \
         CASE WHEN m.marked_unplayed_at IS NULL THEN p.played_at ELSE {latest} END \
         AS played_at, m.marked_played_at / 1000 AS marked \
         FROM (SELECT h.user_id AS user, h.local_track_id AS id, COUNT(*) AS plays, \
         MAX({PLAY_SECONDS}) AS played_at {plays} GROUP BY h.local_track_id) p \
         LEFT JOIN {MARKS} ON m.user_id = p.user AND m.local_track_id = p.id \
         UNION ALL \
         SELECT m.local_track_id, 0, NULL, m.marked_played_at / 1000 {marked} \
         AND m.marked_played_at IS NOT NULL AND NOT EXISTS (SELECT 1 FROM {PLAYS} \
         WHERE h.user_id = m.user_id AND h.local_track_id = m.local_track_id)) \
         WHERE plays > 0 OR marked IS NOT NULL",
        count = after_mark("COUNT(*)"),
        latest = after_mark(&format!("MAX({PLAY_SECONDS})")),
    )
}

/// The listener's played values for `ids` tracks; see [`track_values`].
pub(crate) fn player_track_values(ids: ListLen) -> String {
    track_values(Some(ids))
}

/// What a play-history order pages over: the listener's values per row as
/// `v` (`id`, `plays`, `played_at`), the ids of the rows that have any,
/// and the catalog rows the filters read, aliased.
struct History {
    values: String,
    played_ids: &'static str,
    rows: &'static str,
    alias: &'static str,
    filter: String,
}

impl History {
    /// Tracks, whose filters read `t` (and `a`). The values bind the
    /// listener twice, the played ids three times.
    fn tracks(shape: TrackShape, key: TrackKey) -> Self {
        Self {
            values: track_values(None),
            played_ids: PLAYER_PLAYED_TRACKS.text(),
            rows: player_track_rows(shape, false),
            alias: "t",
            filter: player_track_filter(shape, key, true),
        }
    }

    /// Albums, as `a`, from the album play summary (`library_user_album_plays`): its
    /// rows are the albums with a play count above 0, and its order indexes
    /// let a played page walk the listener's rows in order and stop at the
    /// page. `played_at` is the stored milliseconds, which order as the
    /// seconds do. The values and the played ids bind the listener once.
    fn albums(shape: AlbumShape) -> Self {
        Self {
            values: "SELECT local_album_id AS id, plays, last_played_at AS played_at \
                     FROM library_user_album_plays WHERE user_id = ?"
                .to_owned(),
            played_ids: PLAYER_ALBUM_PLAYED_IDS.text(),
            rows: "local_albums a",
            alias: "a",
            filter: player_album_filter(shape),
        }
    }

    /// One page of the played rows, ordered by `key`; ids break ties in the
    /// same direction. The CROSS JOIN keeps the listener's values as the
    /// outer loop, so this costs by their history and never by the size of
    /// the library. Binds: the listener, the filters, limit, offset.
    fn played(&self, key: HistoryKey, descending: bool) -> String {
        let Self {
            values,
            rows,
            alias,
            filter,
            ..
        } = self;
        let column = match key {
            HistoryKey::LastPlayed => "v.played_at",
            HistoryKey::PlayCount => "v.plays",
        };
        let direction = if descending { "DESC" } else { "ASC" };
        format!(
            "SELECT v.id FROM ({values}) v CROSS JOIN {rows} WHERE {alias}.id = v.id \
             AND {filter} ORDER BY {column} {direction}, v.id {direction} LIMIT ? OFFSET ?"
        )
    }

    /// How many rows the played half holds: the played ids that pass the
    /// filters. Binds: the list of played ids, then the filters.
    fn played_count(&self) -> String {
        let Self {
            rows,
            alias,
            filter,
            ..
        } = self;
        format!(
            "SELECT COUNT(*) FROM json_each(?) p CROSS JOIN {rows} \
             WHERE {alias}.id = p.value AND {filter}"
        )
    }

    /// The rows with a play count of 0 that pass the filters: those not in
    /// the played ids, read here as one list built once, or (`listed`)
    /// handed in as a JSON list. Binds: the filters, then the listener or
    /// the list.
    fn unplayed_from(&self, listed: bool) -> String {
        let Self {
            rows,
            alias,
            played_ids,
            filter,
            ..
        } = self;
        let played = if listed {
            "SELECT value FROM json_each(?)"
        } else {
            played_ids
        };
        format!("FROM {rows} WHERE {filter} AND {alias}.id NOT IN ({played})")
    }

    /// One page of the rows with a play count of 0, in id order: a walk of
    /// an index on the id that stops at the page. Binds: the filters, the
    /// listener or the list (`listed`), limit, offset.
    fn unplayed(&self, descending: bool, listed: bool) -> String {
        let alias = self.alias;
        let direction = if descending { "DESC" } else { "ASC" };
        format!(
            "SELECT {alias}.id {} ORDER BY {alias}.id {direction} LIMIT ? OFFSET ?",
            self.unplayed_from(listed)
        )
    }

    /// How many rows the unplayed half holds. Binds: the filters, then the
    /// list of played ids.
    fn unplayed_count(&self) -> String {
        format!("SELECT COUNT(*) {}", self.unplayed_from(true))
    }
}

/// A page of the played tracks in a play-history order.
pub(crate) fn player_tracks_played(
    shape: TrackShape,
    key: TrackKey,
    order: HistoryKey,
    descending: bool,
) -> String {
    History::tracks(shape, key).played(order, descending)
}

/// A page of the unplayed tracks in id order, over the whole library.
pub(crate) fn player_tracks_unplayed(shape: TrackShape, descending: bool, listed: bool) -> String {
    History::tracks(shape, TrackKey::Open).unplayed(descending, listed)
}

/// A page of the unplayed tracks of one album or one exact title.
pub(crate) fn player_keyed_tracks_unplayed(
    shape: TrackShape,
    key: KeyedBy,
    descending: bool,
    listed: bool,
) -> String {
    History::tracks(shape, key.into()).unplayed(descending, listed)
}

/// How many played tracks pass the filters.
pub(crate) fn player_tracks_played_count(shape: TrackShape, key: TrackKey) -> String {
    History::tracks(shape, key).played_count()
}

/// How many unplayed tracks pass the filters, over the whole library.
pub(crate) fn player_tracks_unplayed_count(shape: TrackShape) -> String {
    History::tracks(shape, TrackKey::Open).unplayed_count()
}

/// How many unplayed tracks of one album or one exact title pass the
/// filters.
pub(crate) fn player_keyed_tracks_unplayed_count(shape: TrackShape, key: KeyedBy) -> String {
    History::tracks(shape, key.into()).unplayed_count()
}

/// The player album filters over `a`. Player apps see owned albums only;
/// the definition's unary plus keeps the planner off the retired index, so
/// the ordered pages walk the title and created-at indexes and stop early,
/// and on `has_indexed_track` it keeps the planner from guessing the column
/// leaves few albums, which with statistics turns the id walk of an
/// unplayed page into a sort. Binds, in order: the album artist twice, the album
/// artists as a JSON list twice, the [`PLAYER_ALBUM_SCOPE`] binds when scoped,
/// the appears-on artists three times, the genre twice, the played ids as a JSON
/// list.
fn player_album_filter(shape: AlbumShape) -> String {
    let mut text = owned_album!("a").to_owned();
    if shape.artist {
        text.push_str(
            " AND a.id IN ( \
                 SELECT la.id FROM local_albums la WHERE la.album_artist_id = ? \
                 UNION \
                 SELECT laa.local_album_id FROM local_album_artists laa \
                 WHERE laa.local_artist_id = ?)",
        );
    }
    if shape.album_artists {
        text.push_str(
            " AND a.id IN ( \
                 SELECT la.id FROM local_albums la \
                 WHERE la.album_artist_id IN (SELECT value FROM json_each(?)) \
                 UNION \
                 SELECT laa.local_album_id FROM local_album_artists laa \
                 WHERE laa.local_artist_id IN (SELECT value FROM json_each(?)))",
        );
    }
    if shape.scoped {
        text.push_str(PLAYER_ALBUM_SCOPE);
    }
    if shape.appears {
        text.push_str(PLAYER_APPEARS_ON);
    }
    if shape.genre {
        text.push_str(PLAYER_ALBUM_GENRE);
    }
    text.push_str(match shape.played {
        PlayedFilter::Any => "",
        PlayedFilter::Played => " AND a.id IN (SELECT value FROM json_each(?))",
        PlayedFilter::Unplayed => " AND a.id NOT IN (SELECT value FROM json_each(?))",
    });
    text
}

/// The ORDER BY of a player album page; ids break ties.
fn player_album_order(sequence: AlbumSequence) -> String {
    match sequence {
        AlbumSequence::Newest => "a.created_at DESC, a.id ASC".to_owned(),
        AlbumSequence::Title => "a.title_folded ASC, a.id ASC".to_owned(),
        AlbumSequence::Artist => {
            "a.album_artist_name_folded ASC, a.title_folded ASC, a.id ASC".to_owned()
        }
        AlbumSequence::Year => {
            "(a.year IS NULL) ASC, a.year ASC, a.title_folded ASC, a.id ASC".to_owned()
        }
        AlbumSequence::YearDescending => {
            "(a.year IS NULL) ASC, a.year DESC, a.title_folded ASC, a.id ASC".to_owned()
        }
        AlbumSequence::Shuffle => format!("{}, a.rowid", shuffle_key!("a.rowid")),
        AlbumSequence::Natural => "a.rowid ASC".to_owned(),
        AlbumSequence::AddedUp => "a.created_at ASC, a.id ASC".to_owned(),
        AlbumSequence::AddedDown => "a.created_at DESC, a.id DESC".to_owned(),
        AlbumSequence::TitleDown => "a.title_folded DESC, a.id DESC".to_owned(),
        AlbumSequence::YearUp => "a.year ASC, a.id ASC".to_owned(),
        AlbumSequence::YearDown => "a.year DESC, a.id DESC".to_owned(),
    }
}

/// One page of player album ids: the seed of a shuffle, the filters, limit,
/// offset.
pub(crate) fn player_album_page(shape: AlbumShape, sequence: AlbumSequence) -> String {
    let seed = if sequence == AlbumSequence::Shuffle {
        SHUFFLE_SEED
    } else {
        ""
    };
    format!(
        "SELECT a.id FROM local_albums a{seed} WHERE {} ORDER BY {} LIMIT ? OFFSET ?",
        player_album_filter(shape),
        player_album_order(sequence)
    )
}

/// How many albums pass the filters.
pub(crate) fn player_album_count(shape: AlbumShape) -> String {
    format!(
        "SELECT COUNT(*) FROM local_albums a WHERE {}",
        player_album_filter(shape)
    )
}

/// The player projection for `ids` albums. An album that is merged away or
/// has no files answers as an unknown id.
pub(crate) fn player_albums_in(ids: ListLen) -> String {
    format!(
        "SELECT {ALBUM_SUMMARY_COLUMNS}, a.year AS year, {ALBUM_EXTRAS} {ALBUM_JOINS} {ALBUM_EXTRA_JOINS} \
         WHERE a.id IN ({}) AND {} GROUP BY a.id",
        marks(ids),
        owned_album!("a")
    )
}

/// The listener's values for `ids` albums, from the album play summary:
/// `id`, `plays`, `played_at` (whole seconds) and `played`. Binds: the
/// listener, then the ids.
pub(crate) fn player_album_values(ids: ListLen) -> String {
    format!(
        "SELECT local_album_id AS id, plays, last_played_at / 1000 AS played_at, played \
         FROM library_user_album_plays WHERE user_id = ? AND local_album_id IN ({})",
        marks(ids)
    )
}

/// A page of the played albums in a play-history order.
pub(crate) fn player_albums_played(shape: AlbumShape, key: HistoryKey, descending: bool) -> String {
    History::albums(shape).played(key, descending)
}

/// A page of the unplayed albums in id order.
pub(crate) fn player_albums_unplayed(shape: AlbumShape, descending: bool, listed: bool) -> String {
    History::albums(shape).unplayed(descending, listed)
}

/// How many played albums pass the filters.
pub(crate) fn player_albums_played_count(shape: AlbumShape) -> String {
    History::albums(shape).played_count()
}

/// How many unplayed albums pass the filters.
pub(crate) fn player_albums_unplayed_count(shape: AlbumShape) -> String {
    History::albums(shape).unplayed_count()
}

/// The albums with a streamable track the listener played most often
/// (`frequent`; latest play breaks ties) or most recently, then by id.
/// Binds: the listener twice, limit, offset.
pub(crate) fn player_history_albums(frequent: bool) -> String {
    let order = if frequent {
        "h.plays DESC, h.played_at DESC"
    } else {
        "h.played_at DESC"
    };
    format!(
        "SELECT a.id FROM ({ALBUM_PLAYS}) h CROSS JOIN local_albums a WHERE a.id = h.id \
         AND {} ORDER BY {order}, a.id LIMIT ? OFFSET ?",
        owned_album!("a")
    )
}

/// One listener's play count and last play for `ids` items of `kind`.
/// Binds: the listener, then the ids; for albums, both a second time.
///
/// An album's plays are the plays of the tracks on it now, found through
/// the index over listener and track, and the plays filed under the album
/// with no track. Those have a small index of their own (listener, album,
/// time, only rows with an album and no track), and the statement names
/// it: with statistics the planner otherwise walks every play of the
/// listener that names no track, and an upgraded history can hold very
/// many.
pub(crate) fn player_play_stats(kind: ItemKind, ids: ListLen) -> String {
    let ids = marks(ids);
    let plays = match kind {
        // The term on null lets the planner take the index of plays filed
        // under an artist, which holds only those.
        ItemKind::Artist => format!(
            "SELECT local_artist_id AS id, played_at FROM library_play_history \
             WHERE user_id = ? AND local_artist_id IS NOT NULL AND local_artist_id IN ({ids})"
        ),
        ItemKind::Track => format!(
            "SELECT local_track_id AS id, played_at FROM library_play_history \
             WHERE user_id = ? AND local_track_id IN ({ids})"
        ),
        ItemKind::Album => format!(
            "SELECT pt.local_album_id AS id, h.played_at AS played_at \
             FROM local_tracks pt CROSS JOIN library_play_history h \
             WHERE h.user_id = ? AND h.local_track_id = pt.id AND pt.local_album_id IN ({ids}) \
             UNION ALL \
             SELECT h.local_album_id, h.played_at \
             FROM library_play_history h INDEXED BY idx_play_history_user_album_no_track \
             WHERE h.user_id = ? AND h.local_track_id IS NULL AND h.local_album_id IN ({ids})"
        ),
    };
    format!(
        "SELECT id, COUNT(*) AS plays, \
         CAST(MAX(played_at) / 1000 AS REAL) AS last_played FROM ({plays}) GROUP BY id"
    )
}

/// Which of `ids` exist for a player: live artists, owned albums,
/// streamable tracks.
pub(crate) fn player_existing(kind: ItemKind, ids: ListLen) -> String {
    let (table, extra) = match kind {
        ItemKind::Artist => ("local_artists", "retired_into_artist_id IS NULL"),
        ItemKind::Album => ("local_albums", owned_album!("local_albums")),
        ItemKind::Track => ("local_tracks", "availability = 'indexed'"),
    };
    format!(
        "SELECT id FROM {table} WHERE {extra} AND id IN ({})",
        marks(ids)
    )
}

/// For `ids` albums, the match's release and release group, or, for an
/// album identification has not reached, each indexed track's tag ids: a
/// matched album is one row with no tracks joined, and an album whose match
/// was taken off or that found none sends no ids.
pub(crate) fn player_album_ids(ids: ListLen) -> String {
    format!(
        "SELECT a.id, ae.release_mbid, ae.release_group_mbid, \
         t.embedded_release_mbid, t.embedded_release_group_mbid \
         FROM local_albums a \
         LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND {} \
         LEFT JOIN local_tracks t ON ae.local_album_id IS NULL AND {} \
         AND t.local_album_id = a.id AND t.availability = 'indexed' \
         WHERE a.id IN ({})",
        musicbrainz!("ae"),
        not_yet_identified!("a"),
        marks(ids)
    )
}

/// For `ids` albums: each one's id, its held tracks, and the release of
/// its match row unless that match is a guess its files' tags contradict.
pub(crate) fn album_edition_tracks(ids: ListLen) -> String {
    format!(
        "SELECT a.id, (SELECT COUNT(*) FROM local_tracks t WHERE {}), \
         CASE WHEN {} THEN NULL ELSE ae.release_mbid END \
         FROM local_albums a \
         LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND {} \
         WHERE a.id IN ({})",
        album_track!("t", "a.id"),
        named_group_guess!("a.id"),
        musicbrainz!("ae"),
        marks(ids)
    )
}

/// For `ids` albums: each album's id and the title of its first indexed track
/// by disc, track number and title.
pub(crate) fn album_sample_tracks(ids: ListLen) -> String {
    format!(
        "SELECT a.id AS album_id, \
         (SELECT t.title FROM local_tracks t WHERE {} \
          ORDER BY COALESCE(t.disc_number, 0), COALESCE(t.track_number, 0), t.title, t.id LIMIT 1) \
         AS sample_track_title \
         FROM local_albums a WHERE a.id IN ({})",
        album_track!("t", "a.id"),
        marks(ids)
    )
}

/// The newest locally stored MusicBrainz release documents for `release_mbids`
/// (lowercased).
pub(crate) fn stored_release_documents(release_mbids: ListLen) -> String {
    format!(
        "SELECT entity_id, canonical_payload_json \
         FROM library_management_metadata_snapshots \
         WHERE provider = 'musicbrainz' AND entity_kind = 'release' \
         AND entity_id IN ({}) \
         ORDER BY fetched_at DESC, id DESC",
        marks(release_mbids)
    )
}

/// For `ids` albums, one row per disc their indexed tracks are on: the
/// largest track total and disc total the tracks' tags carry, NULL when
/// none carries one; a total of 0 is a file read that names none.
pub(crate) fn player_album_disc_totals(ids: ListLen) -> String {
    format!(
        "SELECT t.local_album_id, t.disc_number, MAX(h.total_tracks), MAX(h.total_discs) \
         FROM local_tracks t \
         LEFT JOIN local_track_edition_tags h ON h.local_track_id = t.id \
         WHERE t.local_album_id IN ({}) AND t.availability = 'indexed' \
         GROUP BY t.local_album_id, t.disc_number",
        marks(ids)
    )
}

/// The matched MusicBrainz ids of `ids` artists.
pub(crate) fn player_artist_ids(ids: ListLen) -> String {
    format!(
        "SELECT e.local_artist_id, e.provider_artist_id \
         FROM local_artist_external_identities e \
         WHERE e.local_artist_id IN ({}) AND {}",
        marks(ids),
        musicbrainz!("e")
    )
}

/// Tag ids of `ids` artists (the ids bound twice): the id each credit of
/// a live track or a live album took from its file, set by the scan
/// only where the file pairs its artist names and ids one for one. The
/// credits lead, so a chunk never walks the tracks.
pub(crate) fn artist_tag_ids(ids: ListLen) -> String {
    let live_album = live_album!("a");
    let ids = marks(ids);
    format!(
        "SELECT ta.local_artist_id, ta.artist_mbid \
         FROM local_track_artists ta CROSS JOIN local_tracks t \
         WHERE ta.local_artist_id IN ({ids}) AND ta.artist_mbid IS NOT NULL \
         AND t.id = ta.local_track_id AND {LIVE_TRACK} \
         UNION ALL \
         SELECT aa.local_artist_id, aa.artist_mbid \
         FROM local_album_artists aa CROSS JOIN local_albums a \
         WHERE aa.local_artist_id IN ({ids}) AND aa.artist_mbid IS NOT NULL \
         AND a.id = aa.local_album_id AND {live_album}"
    )
}

/// One page of album artist ids: name order, or insertion order when
/// `natural`. Binds: the folded name pattern twice, limit, offset.
pub(crate) fn player_album_artist_page(natural: bool) -> String {
    let order = if natural {
        "r.rowid ASC"
    } else {
        "r.folded_name ASC, r.id ASC"
    };
    format!(
        "SELECT r.id FROM local_artists r \
         WHERE r.retired_into_artist_id IS NULL AND {LED_PREDICATE} \
         AND (? IS NULL OR r.folded_name LIKE ? ESCAPE '\\') \
         ORDER BY {order} LIMIT ? OFFSET ?"
    )
}

/// For `ids` artists (bound three times), the summed length and the number of
/// the streamable tracks crediting each as track artist or album artist.
/// UNION keeps one row per (artist, track), so a track that credits its
/// album artist is counted once; the credits lead, so each track is
/// reached by key.
pub(crate) fn player_artist_durations(ids: ListLen) -> String {
    let ids = marks(ids);
    format!(
        "SELECT c.artist_id, COALESCE(SUM(t.duration_seconds), 0.0), COUNT(*) \
         FROM (SELECT ta.local_artist_id AS artist_id, ta.local_track_id AS track_id \
         FROM local_track_artists ta WHERE ta.local_artist_id IN ({ids}) \
         UNION \
         SELECT a.album_artist_id, lt.id FROM local_albums a \
         JOIN local_tracks lt ON lt.local_album_id = a.id \
         WHERE a.album_artist_id IN ({ids}) \
         UNION \
         SELECT laa.local_artist_id, lt.id FROM local_album_artists laa \
         JOIN local_tracks lt ON lt.local_album_id = laa.local_album_id \
         WHERE laa.local_artist_id IN ({ids})) c \
         CROSS JOIN local_tracks t CROSS JOIN local_albums a \
         WHERE t.id = c.track_id AND t.availability = 'indexed' \
         AND a.id = t.local_album_id AND {} \
         GROUP BY c.artist_id",
        live_album!("a")
    )
}

/// Live album-artist credits for `ids` albums, in album and position order.
pub(crate) fn album_artist_credits(ids: ListLen) -> String {
    format!(
        "SELECT laa.local_album_id AS album_id, \
         laa.local_artist_id AS artist_id, \
         r.display_name AS name, \
         e.provider_artist_id AS artist_mbid \
         FROM local_album_artists laa \
         JOIN local_artists r ON r.id = laa.local_artist_id \
         LEFT JOIN local_artist_external_identities e \
         ON e.local_artist_id = r.id AND {} \
         WHERE laa.local_album_id IN ({}) \
         AND r.retired_into_artist_id IS NULL \
         ORDER BY laa.local_album_id, laa.position",
        musicbrainz!("e"),
        marks(ids)
    )
}
