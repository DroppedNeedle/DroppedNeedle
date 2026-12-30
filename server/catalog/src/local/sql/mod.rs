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

mod albums_tracks;
mod artists_ownership;
mod macros;
mod player;

use droppedneedle_kernel::db::time::Millis;
use droppedneedle_library::corrections::continuation::CURRENT_TRACK;
use droppedneedle_library::{
    album_can_forget, all_owners, copy_of_group, match_flag_state, named_group_guess, owns_group,
    recording_mbid,
};
pub use droppedneedle_library::{owned_album, owned_album_indexed};

pub use albums_tracks::*;
pub use artists_ownership::*;
use macros::{
    album_mastering_columns, album_min_tracks, album_primary_bitrate, live_track,
    track_loudness_join, track_mastering_columns,
};
pub(crate) use macros::{
    album_track, first_co_credit, live_album, musicbrainz, owned_artist, rated_within, track_codec,
};
pub use macros::{artist_led_tracks_over, artist_min_appearances, artist_min_led_tracks};
pub use player::*;

droppedneedle_kernel::sql! {
    /// Original date from the album's tags, including year or month precision.
    /// Fall back to its indexed year when the original tag is absent or malformed.
    pub fragment ALBUM_RELEASE_DATE = "a.release_sort_date";
    pub fragment ALBUM_RELEASE_YEAR = "CAST(substr(" + ALBUM_RELEASE_DATE + ", 1, 4) AS INTEGER)";
    pub fragment ALBUM_RELEASE_KEY = "COALESCE(" + ALBUM_RELEASE_DATE + ", '')";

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
        COALESCE(w.source IN ('folder','embedded','manual'), 0) AS cover_available, \
        CASE WHEN w.source IN ('folder','embedded','manual') THEN w.version END AS art_version, \
        a.created_at / 1000.0 AS date_added, \
        (SELECT c.id FROM library_contribution_drafts c WHERE c.local_album_id = a.id \
         AND c.state NOT IN ('linked','cancelled','stale')) AS contribution_id, \
        (SELECT c.state FROM library_contribution_drafts c WHERE c.local_album_id = a.id \
         AND c.state NOT IN ('linked','cancelled','stale')) AS contribution_state, "
        + (album_mastering_columns!());
    /// The album projection for library views.
    pub fragment ALBUM_COLUMNS = ALBUM_SUMMARY_COLUMNS + ", " + ALBUM_RELEASE_YEAR + " AS year";
    /// The album projection's joins. Track joins keep indexed tracks only;
    /// a statement over them groups by `a.id`.
    pub fragment ALBUM_JOINS = (concat!(
        "FROM local_albums a \
         LEFT JOIN local_artists an ON an.id = a.album_artist_id \
         LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND ",
        musicbrainz!("ae"),
        " LEFT JOIN local_artist_external_identities rte \
         ON rte.local_artist_id = a.album_artist_id AND ",
        musicbrainz!("rte"),
        " LEFT JOIN local_album_artwork w ON w.local_album_id = a.id LEFT JOIN local_tracks t ON ",
        album_track!("t", "a.id"),
        track_loudness_join!()
    ));
    /// The album list's filters, shared by its page and its count: listed
    /// albums. Binds: the pattern three times, the artist three times, the decade
    /// three times, the formats (`,flac,mp3,`) twice and whether the album
    /// must have one of them (1) or none (0), the track bound as
    /// [`album_min_tracks!`] binds it, the user whose stars it keeps (or NULL)
    /// and [`rated_within!`]'s binds, the optional album-id JSON array twice,
    /// the optional folded genre twice, `year_from` twice, `year_to`
    /// twice, then the lossless format filter (`? IS NULL`, the comma-wrapped
    /// lossless format list, and `1` for lossless or `0` for lossy).
    pub fragment ALBUM_FILTER = (owned_album!("a"))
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
         )) \
         AND (? IS NULL OR " + ALBUM_RELEASE_YEAR + " >= ?) \
         AND (? IS NULL OR " + ALBUM_RELEASE_YEAR + " <= ?) \
         AND (? IS NULL OR (instr(?, ',' || LOWER(COALESCE(a.primary_format, '')) || ',') > 0) = ?)";
    /// Owned copies whose edition is accepted (a release, no match flag,
    /// no custom edition), so a guess never counts tracks of a release the
    /// files may not be: each copy's release and indexed file count, in
    /// release order so copies of one edition read its document once.
    pub ALBUMS_WITH_EDITIONS = (concat!(
        "SELECT a.id AS album_id, ae.release_mbid AS release_mbid, \
         (SELECT COUNT(*) FROM local_tracks t WHERE ",
        album_track!("t", "a.id"),
        ") AS indexed_count FROM local_album_external_identities ae \
         JOIN local_albums a ON a.id = ae.local_album_id WHERE ",
        musicbrainz!("ae"), " AND ", droppedneedle_library::accepted!("ae"), " AND ",
        owned_album!("a"),
        " ORDER BY ae.release_mbid"
    ));
    pub row AlbumWithEdition for [ALBUMS_WITH_EDITIONS] {
        album_id: String,
        release_mbid: String,
        indexed_count: i64,
    }
    /// What the missing-tracks list is worked out from: the catalog
    /// revision and the newest release document on file, by its row and
    /// fetch time (a document written again may take the row of the one it
    /// replaced). Rows of `library_management_metadata_snapshots` are only
    /// ever inserted or deleted.
    pub MISSING_TRACKS_INPUTS = "SELECT COALESCE((SELECT value \
        FROM library_catalog_revision WHERE singleton = 1), 0) AS catalog_revision, \
        s.rowid AS snapshot_row, s.fetched_at AS snapshot_fetched_at \
        FROM (SELECT 1) LEFT JOIN (SELECT rowid, fetched_at \
        FROM library_management_metadata_snapshots ORDER BY rowid DESC LIMIT 1) s ON 1";
    pub row MissingTracksInputs for [MISSING_TRACKS_INPUTS] {
        catalog_revision: i64,
        snapshot_row: Option<i64>,
        snapshot_fetched_at: Option<Millis>,
    }
    /// How many albums with files each primary format has, most first,
    /// from the kept `primary_format` (the rule in migration 0174).
    pub ALBUM_FORMAT_COUNTS = (concat!(
        "SELECT a.primary_format AS format, COUNT(*) FROM local_albums a WHERE ",
        owned_album!("a"),
        " AND a.primary_format IS NOT NULL GROUP BY 1 ORDER BY 2 DESC, 1"
    ));
    /// A shuffle seed's three numbers as one row `s` beside the rows a
    /// random list shuffles, from [`shuffle_values`].
    pub fragment SHUFFLE_SEED = " CROSS JOIN (SELECT ? AS sa, ? AS sb, ? AS sk) s";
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
    pub fragment LETTER_BUCKET = "CASE WHEN k0 IS NULL OR k0 < 'a' THEN 0 \
        WHEN k0 >= '{' THEN 27 ELSE unicode(k0) - 96 END";
    /// How many albums each letter files, over the first page's walk.
    family ALBUM_LETTERS = album_letters;
    /// The album projection for a page of ids.
    family ALBUM_ROWS = album_rows;
    /// The album list's total.
    pub ALBUM_COUNT = "SELECT COUNT(*) FROM local_albums a WHERE " + ALBUM_FILTER;
    /// One user's (bound) favourite albums `a`, read from the favourites
    /// `fav` first: a handful of hearts never walks the whole catalog.
    pub fragment FAVORITE_ALBUMS = "catalog_user_favorites fav CROSS JOIN local_albums a \
        ON a.id = fav.item_id AND fav.item_kind = 'album' AND fav.user_id = ?";
    /// One page of a user's favourite albums, as [`ALBUM_PAGE`] with the
    /// user bound first.
    family FAVORITE_ALBUM_PAGE = favorite_album_page;
    /// How many of the album list a user favorited: the user, then the
    /// filter.
    pub FAVORITE_ALBUM_COUNT = "SELECT COUNT(*) FROM " + FAVORITE_ALBUMS + " WHERE "
        + ALBUM_FILTER;
    /// One live album by id.
    pub ALBUM_BY_ID = "SELECT " + ALBUM_COLUMNS + " " + ALBUM_JOINS
        + " WHERE a.id = ? AND " + (live_album!("a")) + " GROUP BY a.id";
    /// What only an album's own page shows: its revisions, its newest
    /// pending identification review, whether its grouping is locked, and
    /// whether it can be forgotten.
    pub ALBUM_PAGE_STATE = "SELECT a.row_revision AS row_revision, \
        a.listing_revision AS listing_revision, \
        (SELECT r.id FROM library_identify_reviews r \
         WHERE r.local_album_id = a.id AND r.state = 'pending' \
         ORDER BY r.created_at DESC, r.id LIMIT 1) AS pending_review_id, \
        a.grouping_locked = 1 AS grouping_locked, \
        " + (album_can_forget!("a")) + " AS can_forget \
        FROM local_albums a WHERE a.id = ?";
    /// Revisions, pending review, grouping lock and forget eligibility for one album page.
    pub row AlbumPageStateRow for [ALBUM_PAGE_STATE] {
        row_revision: i64,
        listing_revision: i64,
        pending_review_id: Option<String>,
        grouping_locked: bool,
        can_forget: bool,
    }
    /// Why library management leaves an album's files alone: a person's
    /// exclusion first, else the app's step back.
    pub MANAGEMENT_HOLD = "SELECT 'your_choice' AS kind, \
        excluded_at AS held_at, \
        row_revision AS exclusion_revision, 0 AS handing_back \
        FROM library_management_exclusions WHERE local_album_id = ?1 \
        UNION ALL \
        SELECT cause, noticed_at, NULL, handed_back_at IS NOT NULL \
        FROM library_album_takeovers WHERE local_album_id = ?1 \
        AND NOT EXISTS (SELECT 1 FROM library_management_exclusions \
        WHERE local_album_id = ?1) LIMIT 1";
    /// The album one release group (`?1`, any case) opens.
    pub ALBUM_BY_GROUP = "SELECT " + ALBUM_COLUMNS + " " + ALBUM_JOINS
        + " WHERE a.id = (" + (copy_of_group!("= lower(?1)")) + ") GROUP BY a.id";
    /// Other listed albums of an album's release group, oldest first. The
    /// provider term on `ae` drops the left join, so the lowered group index
    /// is searched instead of every album.
    pub ALBUM_COPIES = "SELECT " + ALBUM_COLUMNS + " " + ALBUM_JOINS
        + " WHERE " + (musicbrainz!("ae")) + " AND lower(ae.release_group_mbid) = \
        (SELECT lower(i.release_group_mbid) FROM local_album_external_identities i \
         WHERE i.local_album_id = ? AND " + (musicbrainz!("i")) + ") \
        AND a.id != ? AND " + (owned_album!("a"))
        + " GROUP BY a.id ORDER BY a.created_at ASC, a.id ASC";
    /// A page of the listed albums an artist leads, by title.
    family LED_ALBUM_PAGE = led_album_page;
    /// How many listed albums an artist leads, from the trigger-kept counts.
    pub LED_ALBUM_COUNT = "SELECT COALESCE((SELECT album_count \
        FROM library_artist_counts WHERE local_artist_id = ?), 0)";
    /// Live albums an artist appears on without leading, from the kept
    /// artist-album credit pairs (`idx_artist_album_credits_appearances`).
    pub fragment APPEARANCE_FILTER = "a.id IN (SELECT p.local_album_id \
        FROM library_artist_album_credits p \
        WHERE p.local_artist_id = ? AND p.appearance = 1)";
    /// A page of an artist's appearances, by title.
    family APPEARANCE_PAGE = appearance_page;
    /// How many albums an artist appears on, from the trigger-kept counts.
    pub APPEARANCE_COUNT = "SELECT COALESCE((SELECT appearance_count \
        FROM library_artist_counts WHERE local_artist_id = ?), 0)";
    /// The newest owned albums' ids, walking the creation index.
    pub RECENT_ALBUM_IDS = "SELECT a.id FROM local_albums a WHERE "
        + (owned_album!("a")) + " ORDER BY a.created_at DESC, a.id DESC LIMIT ?";
    /// Owned albums per decade, oldest first, walking
    /// `idx_local_albums_release_sort_newest` for dated rows.
    pub DECADES = "SELECT (" + ALBUM_RELEASE_YEAR + " / 10 * 10) AS decade, \
        COUNT(*) AS album_count FROM local_albums a \
        WHERE a.retired_into_album_id IS NULL AND a.has_indexed_track = 1 \
        AND " + ALBUM_RELEASE_KEY + " > '' \
        GROUP BY decade ORDER BY decade ASC";
    /// Newest owned album in `[?1, ?2)` carrying local artwork, walking
    /// `idx_local_albums_release_sort_newest` and stopping at the first match.
    pub DECADE_COVER_LOCAL = "SELECT a.id FROM local_albums a \
        WHERE a.retired_into_album_id IS NULL AND a.has_indexed_track = 1 \
        AND " + ALBUM_RELEASE_KEY + " >= printf('%04d', ?1) \
        AND " + ALBUM_RELEASE_KEY + " < printf('%04d', ?2) \
        AND EXISTS ( \
            SELECT 1 FROM local_album_artwork w \
            WHERE w.local_album_id = a.id AND w.source IN ('folder', 'embedded', 'manual') \
        ) \
        ORDER BY " + ALBUM_RELEASE_KEY + " DESC, a.created_at DESC, a.id DESC \
        LIMIT 1";
    /// Newest owned album in `[?1, ?2)` linked to a MusicBrainz release group,
    /// walking `idx_local_albums_release_sort_newest` and stopping at the first match.
    pub DECADE_COVER_GROUP = "SELECT a.id FROM local_albums a \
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
    pub fragment TRACK_COLUMNS = (concat!(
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
         (SELECT g.name FROM local_track_genres g \
         WHERE g.local_track_id = t.id ORDER BY g.position LIMIT 1) AS genre, \
         t.duration_seconds AS duration_seconds, ",
        track_codec!("t"),
        " AS format, \
         t.bit_rate AS bit_rate, t.sample_rate AS sample_rate, t.bit_depth AS bit_depth, t.channels AS channels, \
         t.file_size_bytes AS file_size_bytes, t.imported_at / 1000.0 AS date_added, \
         COALESCE(w.source IN ('folder','embedded','manual'), 0) AS cover_available, \
         t.row_revision AS row_revision, t.relative_path AS relative_path, ", track_mastering_columns!()));
    /// The track projection's joins. A statement adds the availability
    /// filter. Every join after the first credit is a primary-key lookup per
    /// row, so pages keep walking their driving index. The track artist's
    /// MusicBrainz id falls back to the album artist's when the track
    /// carries no credit.
    pub fragment TRACK_JOINS = "FROM local_tracks t " + TRACK_LOOKUPS;
    /// The lookups of [`TRACK_JOINS`] after the track table `t`.
    pub fragment TRACK_LOOKUPS = "LEFT JOIN local_track_artists ta \
            ON ta.local_track_id = t.id AND ta.position = 0 \
        LEFT JOIN local_album_artwork w ON w.local_album_id = t.local_album_id \
        LEFT JOIN local_albums tal ON tal.id = t.local_album_id \
        LEFT JOIN local_track_external_identities tri \
            ON tri.local_track_id = t.id AND tri.provider = 'musicbrainz' \
        LEFT JOIN local_album_external_identities tgi \
            ON tgi.local_album_id = t.local_album_id AND tgi.provider = 'musicbrainz' \
        LEFT JOIN local_artist_external_identities tai ON tai.local_artist_id = COALESCE(ta.local_artist_id, tal.album_artist_id) AND tai.provider = 'musicbrainz' \
        LEFT JOIN local_artist_external_identities tbi ON tbi.local_artist_id = tal.album_artist_id AND tbi.provider = 'musicbrainz'"
        + (track_loudness_join!());
    /// The album, artist, genre, format, rating and lossless filters of the
    /// track list, after its text filter: the album twice, the artist twice,
    /// the genre twice, the formats (`,flac,alac,`, as [`track_codec!`]
    /// names them) twice and whether the track must be in one of them (1)
    /// or none (0), the user whose stars it keeps (or NULL) and
    /// [`rated_within!`]'s binds, then the lossless codec filter (`? IS NULL`,
    /// the comma-wrapped lossless codec list, and `1` for lossless or `0` for
    /// lossy).
    pub fragment TRACK_SCOPE = " AND (? IS NULL OR t.local_album_id = ?) \
        AND (? IS NULL OR EXISTS (SELECT 1 FROM local_track_artists x \
        WHERE x.local_track_id = t.id AND x.local_artist_id = ?)) \
        AND (? IS NULL OR EXISTS (SELECT 1 FROM local_track_genres g \
        WHERE g.local_track_id = t.id AND g.folded_name = ?)) \
        AND (? IS NULL OR (instr(?, ',' || LOWER(" + (track_codec!("t")) + ") || ',') > 0) = ?) \
        AND (? IS NULL OR " + (rated_within!("track", "t.id")) + ") \
        AND (? IS NULL OR (instr(?, ',' || LOWER(" + (track_codec!("t")) + ") || ',') > 0) = ?)";
    /// A live track `t`: indexed, on a live album.
    pub fragment LIVE_TRACK = (live_track!("t"));
    /// [`LIVE_TRACK`] for a walk over many tracks' keys. An album is emptied
    /// before it is retired, so a retired album almost never holds an
    /// indexed track; while none does, the album probe is skipped and the
    /// walk reads its index alone, never a track's row. `>= ''` is every
    /// retired album (the column is text) and seeks its index, where
    /// `IS NOT NULL` would scan the albums.
    pub fragment LIVE_TRACK_WALK = (concat!(
        "t.availability = 'indexed' AND (NOT EXISTS (SELECT 1 FROM local_albums ra \
         CROSS JOIN local_tracks rt ON rt.local_album_id = ra.id \
         AND rt.availability = 'indexed' WHERE ra.retired_into_album_id >= '') OR ",
        live_track!("t"),
        ")"
    ));
    /// The track list's text filter as a substring match, after the live
    /// test: the pattern four times.
    pub fragment TRACK_TEXT_LIKE = " AND (? IS NULL OR t.title_folded LIKE ? ESCAPE '\\' \
        OR t.artist_name_folded LIKE ? ESCAPE '\\' \
        OR t.album_title_folded LIKE ? ESCAPE '\\')";
    /// The track list's text filter as a substring match on live tracks.
    pub fragment TRACK_LIKE = LIVE_TRACK + TRACK_TEXT_LIKE;
    /// Tracks whose text matches an FTS expression. The FTS rowid is the
    /// track's `search_key`.
    pub fragment TRACK_TEXT_MATCH =
        "t.search_key IN (SELECT rowid FROM local_tracks_fts WHERE local_tracks_fts MATCH ?)";
    /// One short word that must appear in the title, artist or album.
    pub fragment TRACK_WORD_LIKE = " AND (t.title_folded LIKE ? ESCAPE '\\' \
        OR t.artist_name_folded LIKE ? ESCAPE '\\' OR t.album_title_folded LIKE ? ESCAPE '\\')";
    /// True when any track text matches an FTS expression.
    pub fragment TRACK_MISS_ORACLE =
        "SELECT EXISTS(SELECT 1 FROM local_tracks_fts WHERE local_tracks_fts MATCH ?)";
    /// The miss oracle: no match means an empty page whatever else narrows.
    pub TRACK_MISS = TRACK_MISS_ORACLE;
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
    pub TRACK_COUNT_LIKE = "SELECT COUNT(*) FROM local_tracks t WHERE " + TRACK_LIKE
        + TRACK_SCOPE;
    /// The track list's total on the FTS index.
    family TRACK_COUNT_WORDS = track_count_words;
    /// One user's (bound) favourite tracks `t`, read from the favourites
    /// `fav` first: a handful of hearts never walks the whole catalog.
    pub fragment FAVORITE_TRACKS = "catalog_user_favorites fav CROSS JOIN local_tracks t \
        ON t.id = fav.item_id AND fav.item_kind = 'track' AND fav.user_id = ?";
    /// A page of a user's favourite tracks on the substring match, the user
    /// bound first.
    family FAVORITE_TRACK_PAGE_LIKE = favorite_track_page_like;
    /// A page of a user's favourite tracks on the FTS index, the user bound
    /// first.
    family FAVORITE_TRACK_PAGE_WORDS = favorite_track_page_words;
    /// How many of the track list a user favorited on the substring match.
    pub FAVORITE_TRACK_COUNT_LIKE = "SELECT COUNT(*) FROM " + FAVORITE_TRACKS + " WHERE "
        + TRACK_LIKE + TRACK_SCOPE;
    /// How many of the track list a user favorited on the FTS index.
    family FAVORITE_TRACK_COUNT_WORDS = favorite_track_count_words;
    /// Every indexed track, from the maintained per-format totals.
    pub TRACK_TOTAL = "SELECT COALESCE(SUM(indexed_tracks), 0) \
        FROM catalog_track_format_stats";
    /// One live track by the id it has now.
    pub TRACK_BY_ID = "SELECT " + TRACK_COLUMNS + " " + TRACK_JOINS
        + " WHERE t.id = (" + CURRENT_TRACK + ") AND " + LIVE_TRACK;
    /// Whether one live track's file carries lyrics.
    pub TRACK_HAS_LYRICS = "SELECT EXISTS (SELECT 1 FROM local_tracks t \
        JOIN local_track_lyrics l ON l.local_track_id = t.id \
        WHERE t.id = (" + CURRENT_TRACK + ") AND " + LIVE_TRACK + ")";
    /// The identity of every live track, for matching an imported
    /// playlist: id, root-relative path, folded title, folded artist and
    /// folded album.
    pub IMPORT_TRACKS = "SELECT t.id, t.relative_path, t.title_folded, \
         t.artist_name_folded, t.album_title_folded FROM local_tracks t \
         WHERE " + LIVE_TRACK;
    /// One live track as the playlist import matches it.
    pub row ImportTrack for [IMPORT_TRACKS] {
        id: String,
        relative_path: String,
        title_folded: String,
        artist_name_folded: Option<String>,
        album_title_folded: String,
    }
    /// A page of an album's indexed tracks, disc and track order.
    pub ALBUM_TRACKS = "SELECT " + TRACK_COLUMNS + " " + TRACK_JOINS
        + " WHERE t.local_album_id = ? AND t.availability = 'indexed' \
        ORDER BY t.disc_number ASC, t.track_number ASC, t.id ASC LIMIT ? OFFSET ?";
    /// How many indexed tracks an album holds.
    pub ALBUM_TRACK_COUNT = "SELECT COUNT(*) FROM local_tracks t \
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
    pub GENRES = "SELECT g.folded_name AS folded_name, MIN(g.name) AS name, \
        COUNT(*) AS track_count, COUNT(DISTINCT t.local_album_id) AS album_count \
        FROM local_track_genres g \
        JOIN local_tracks t ON t.id = g.local_track_id AND " + LIVE_TRACK + " \
        GROUP BY g.folded_name ORDER BY track_count DESC, name ASC";
    /// The track projection for picked ids.
    family TRACKS_IN = tracks_in;

    /// One artist's identity columns over [`ARTIST_JOINS`]. Counts come
    /// from the grouped passes, so a page pays one pass, not a correlated
    /// subquery per row.
    pub fragment ARTIST_COLUMNS = "r.id AS id, r.display_name AS name, \
        e.provider_artist_id AS artist_mbid, (e.local_artist_id IS NOT NULL) AS linked, \
        r.created_at / 1000.0 AS date_added, " + ARTIST_DISAMBIGUATION;
    /// MusicBrainz's note on artist `r`'s linked artist (`e`), as
    /// identification stored it, while another live ordinary record has
    /// the same folded name: what tells two of one name apart.
    pub fragment ARTIST_DISAMBIGUATION = "(SELECT NULLIF(c.disambiguation, '') \
        FROM library_identify_artist_id_checks c WHERE c.artist_mbid = lower(e.provider_artist_id) \
        AND EXISTS (SELECT 1 FROM local_artists o WHERE o.folded_name = r.folded_name \
         AND o.id <> r.id AND o.retired_into_artist_id IS NULL \
         AND o.kind <> 'various_artists')) AS disambiguation";
    /// The artist projection's joins.
    pub fragment ARTIST_JOINS = "FROM local_artists r " + ARTIST_IDENTITY;
    /// The artist `r`'s MusicBrainz link, `e`.
    pub fragment ARTIST_IDENTITY = (concat!(
        "LEFT JOIN local_artist_external_identities e ON e.local_artist_id = r.id AND ",
        musicbrainz!("e")
    ));
    /// Artists leading at least one owned album (primary or co-credited).
    pub fragment LED_PREDICATE = (concat!(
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
    pub fragment CREDITED_PREDICATE = (concat!(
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
    pub fragment APPEARS_PREDICATE = "EXISTS (SELECT 1 FROM library_artist_album_credits pa \
         WHERE pa.local_artist_id = r.id AND pa.appearance = 1)";
    /// Artists leading an album or credited on a live track, with the
    /// leading half written `(LED)`.
    pub fragment WITH_MUSIC_PREDICATE = (concat!(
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
    pub fragment ARTIST_TOTAL_COLUMNS = "SELECT \
        COUNT(*) AS total, \
        COALESCE(SUM(CASE WHEN s.album_count > 0 THEN 1 ELSE 0 END), 0) AS led, \
        COALESCE(SUM(CASE WHEN s.album_count = 0 OR s.appearance_count > 0 THEN 1 ELSE 0 END), 0) AS contributors ";
    /// Live artists matching the name filter (bound twice).
    pub fragment ARTIST_NAME_FILTER = " WHERE r.retired_into_artist_id IS NULL \
        AND (? IS NULL OR r.folded_name LIKE ? ESCAPE '\\')";
    /// The artist list's totals: credited, leading and contributing artists
    /// matching the name filter (bound twice).
    pub ARTIST_TOTALS = ARTIST_TOTAL_COLUMNS
        + "FROM library_artist_counts s WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\')";
    /// One user's (bound) favourite artists `r`, read from the favourites
    /// `fav` first.
    pub fragment FAVORITE_ARTISTS = "catalog_user_favorites fav CROSS JOIN local_artists r \
        ON r.id = fav.item_id AND fav.item_kind = 'artist' AND fav.user_id = ?";
    /// The artist list's totals among a user's favourites: the user, then
    /// the name filter.
    pub FAVORITE_ARTIST_TOTALS = ARTIST_TOTAL_COLUMNS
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
    pub row LetterCount for family [
        album_letters,
        track_letters_like,
        track_letters_words,
        artist_letters,
    ] {
        letter: i64,
        counted: i64,
    }
    /// One live artist by id.
    pub ARTIST_BY_ID = "SELECT " + ARTIST_COLUMNS + " " + ARTIST_JOINS
        + " WHERE r.id = ? AND r.retired_into_artist_id IS NULL";

    /// Library totals: owned albums, every credited artist, and the
    /// maintained track totals. Uses `owned_album_indexed!` so SQLite
    /// counts the covering partial index `idx_local_albums_owned_leader`
    /// instead of scanning `local_albums`.
    pub STATS = "SELECT (SELECT COUNT(*) FROM local_albums a WHERE "
        + (owned_album_indexed!("a")) + ") AS albums, \
        (SELECT COUNT(*) FROM library_artist_counts) AS artists, \
        (SELECT COALESCE(SUM(indexed_tracks), 0) \
         FROM catalog_track_format_stats) AS tracks, \
        (SELECT COALESCE(SUM(indexed_bytes), 0) \
         FROM catalog_track_format_stats) AS size_bytes";
    /// Indexed tracks, and the folders holding at least one, across every
    /// library folder. `rtrim` with the path's own non-slash characters
    /// cuts the file name off, leaving the folder.
    pub PLAYABLE_COUNTS = "SELECT COALESCE(SUM(tracks), 0), COUNT(*) FROM \
        (SELECT COUNT(*) AS tracks FROM local_tracks WHERE availability = 'indexed' \
         GROUP BY root_id, rtrim(relative_path, replace(relative_path, '/', '')))";
    /// Indexed tracks per format, the zero rows left out as GROUP BY would.
    pub STATS_FORMATS = "SELECT file_format AS format, indexed_tracks AS total \
        FROM catalog_track_format_stats WHERE indexed_tracks > 0";
    /// Review, Check albums, local-only and last-scan totals; `to_check`
    /// counts each album once, whichever of the three lists it is on. Local-only
    /// albums are owned albums with no identity row; best guesses, albums
    /// nothing fits and albums flagged as looking wrong are listed albums
    /// with that state, as the Check albums tabs list them; the last scan
    /// is the newest completed run.
    pub STATS_EXTRAS = "SELECT \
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
    /// Total plays recorded by one user, via the covering user-played index.
    pub USER_PLAY_COUNT = "SELECT COUNT(*) FROM library_play_history WHERE user_id = ?1";
    /// Whether artist `?1` (lowercased MusicBrainz id) already has a kept
    /// discography in SQLite - either cached rows in `catalog_artist_albums`
    /// or a completed `albums` fetch in `catalog_fact_fetches`.
    pub ARTIST_GAP_LISTED = "SELECT EXISTS (SELECT 1 FROM catalog_artist_albums \
        WHERE artist_mbid = lower(?1)) \
        OR EXISTS (SELECT 1 FROM catalog_fact_fetches \
            WHERE artist_mbid = lower(?1) AND kind = 'albums' \
              AND source = 'musicbrainz' AND fetched_at IS NOT NULL)";
    /// Cached release groups for artist `?1` (lowercased MusicBrainz id) that
    /// the library does not own, in cached discography order, capped at `?2`.
    /// Reads strictly from cached SQLite rows and never records a want.
    pub ARTIST_GAP_ALBUMS = "SELECT c.release_group_mbid AS release_group_mbid, \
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
    pub row ArtistGapRow for [ARTIST_GAP_ALBUMS] {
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
    pub CURRENT_ALBUM = "SELECT id FROM (" + ALBUM_ITSELF + " \
        UNION ALL SELECT b.id, 1 FROM local_album_aliases x \
         JOIN local_albums b ON b.id = x.local_album_id \
         WHERE x.alias = lower(?1) AND b.retired_into_album_id IS NULL \
        UNION ALL " + ALBUM_RETIRED_INTO + ") ORDER BY rank LIMIT 1";
    /// The album `?1` names while it is live, ranked first.
    pub fragment ALBUM_ITSELF = "SELECT id, 0 AS rank FROM local_albums \
        WHERE id = ?1 AND retired_into_album_id IS NULL";
    /// The live album `?1` was retired into, ranked after its aliases.
    pub fragment ALBUM_RETIRED_INTO = "SELECT b.id, 2 FROM local_albums a \
        JOIN local_albums b ON b.id = a.retired_into_album_id \
        WHERE a.id = ?1 AND b.retired_into_album_id IS NULL";
    /// [`CURRENT_ALBUM`] for a list of identifiers at once: each asked
    /// identifier with the album it names now, or NULL.
    family CURRENT_ALBUMS = current_albums;
    /// The live artist a local id or alias names now, in the same order as
    /// [`CURRENT_ALBUM`]. An artist merge never repoints
    /// `retired_into_artist_id` of artists merged earlier, so the alias
    /// comes before it.
    pub CURRENT_ARTIST = "SELECT id FROM ( \
        SELECT id, 0 AS rank FROM local_artists WHERE id = ?1 AND retired_into_artist_id IS NULL \
        UNION ALL SELECT r.id, 1 FROM local_artist_aliases x \
         JOIN local_artists r ON r.id = x.local_artist_id \
         WHERE x.alias = lower(?1) AND r.retired_into_artist_id IS NULL \
        UNION ALL SELECT r.id, 2 FROM local_artists a \
         JOIN local_artists r ON r.id = a.retired_into_artist_id \
         WHERE a.id = ?1 AND r.retired_into_artist_id IS NULL) \
        ORDER BY rank LIMIT 1";
    /// The track a local id names now, or the id itself.
    pub CURRENT_TRACK_ID = CURRENT_TRACK;
    /// The live artist linked to one MusicBrainz artist id, by the lowercase
    /// expression index.
    pub ARTIST_FOR_MBID = "SELECT r.id FROM local_artist_external_identities e \
        JOIN local_artists r ON r.id = e.local_artist_id \
        WHERE e.provider = 'musicbrainz' AND lower(e.provider_artist_id) = lower(?1) \
        AND r.retired_into_artist_id IS NULL ORDER BY r.id LIMIT 1";
    /// The live artist linked to each MusicBrainz artist id in the JSON
    /// array `?1`, compared without case: the id lowercased and the
    /// artist, the first by id where several carry it.
    pub ARTISTS_FOR_MBIDS = "SELECT lower(e.provider_artist_id) AS mbid, MIN(r.id) AS artist_id \
        FROM local_artist_external_identities e JOIN local_artists r ON r.id = e.local_artist_id \
        WHERE e.provider = 'musicbrainz' \
        AND lower(e.provider_artist_id) IN (SELECT lower(value) FROM json_each(?1)) \
        AND r.retired_into_artist_id IS NULL GROUP BY lower(e.provider_artist_id)";
    pub row ArtistForMbid for [ARTISTS_FOR_MBIDS] {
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
    pub LIVE_COPY_BY_GROUP = (copy_of_group!("= ?1"));
    /// Owned albums titled `?1` by `?2` (both folded) that have no
    /// MusicBrainz match row, oldest first, three at most: the name match
    /// import's local-only twin check makes, kept to unlinked albums.
    pub UNLINKED_COPIES = "SELECT a.id AS id, a.title AS title, \
        (SELECT COUNT(*) FROM local_tracks t WHERE " + (album_track!("t", "a.id")) + ") \
        AS track_count, a.primary_format AS format \
        FROM local_albums a WHERE " + (owned_album!("a")) + " \
        AND a.title_folded = ?1 AND a.album_artist_name_folded = ?2 \
        AND NOT EXISTS (SELECT 1 FROM local_album_external_identities e \
        WHERE e.local_album_id = a.id AND " + (musicbrainz!("e")) + ") \
        ORDER BY a.created_at, a.id LIMIT 3";
    /// One unlinked copy: id, title, indexed tracks and primary format.
    pub row UnlinkedCopyRow for [UNLINKED_COPIES] {
        id: String,
        title: String,
        track_count: i64,
        format: Option<String>,
    }

    /// Every identified artist credited on an owned album: lowercase MBID
    /// and display name, by name.
    pub IDENTIFIED_ARTISTS = "SELECT lower(e.provider_artist_id), \
        MIN(a.display_name) FROM local_artist_external_identities e \
        JOIN local_artists a ON a.id = e.local_artist_id \
        JOIN local_album_artists credit ON credit.local_artist_id = e.local_artist_id \
        JOIN local_albums b ON b.id = credit.local_album_id \
        WHERE a.retired_into_artist_id IS NULL AND " + (musicbrainz!("e")) + " AND "
        + (owned_album!("b")) + " GROUP BY lower(e.provider_artist_id) ORDER BY 2";
    /// Identified artists credited on an owned album that was added or
    /// identified at or after `?1` (unix ms).
    pub IDENTIFIED_ARTISTS_SINCE = "SELECT lower(e.provider_artist_id), \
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
    pub IDENTIFIED_ALBUMS = "SELECT lower(e.release_group_mbid), MIN(b.title), \
        MIN(COALESCE(b.album_artist_name, '')) \
        FROM local_album_external_identities e \
        JOIN local_albums b ON b.id = e.local_album_id WHERE " + (musicbrainz!("e"))
        + " AND " + (owned_album!("b")) + " GROUP BY lower(e.release_group_mbid) ORDER BY 3, 2";
    /// Identified owned albums added or identified at or after `?1` (unix ms).
    pub IDENTIFIED_ALBUMS_SINCE = "SELECT lower(e.release_group_mbid), MIN(b.title), \
        MIN(COALESCE(b.album_artist_name, '')) \
        FROM local_album_external_identities e \
        JOIN local_albums b ON b.id = e.local_album_id WHERE " + (musicbrainz!("e"))
        + " AND " + (owned_album!("b"))
        + " AND (b.created_at >= ?1 OR e.selected_at >= ?1) \
        GROUP BY lower(e.release_group_mbid) ORDER BY 3, 2";
    /// Whether an artist (lowercase MBID) appears on a live album someone
    /// else leads, from the trigger-kept `library_artist_counts`.
    pub ARTIST_APPEARS = "SELECT 1 FROM local_artist_external_identities e \
        JOIN library_artist_counts s ON s.local_artist_id = e.local_artist_id \
        WHERE lower(e.provider_artist_id) = ? AND " + (musicbrainz!("e"))
        + " AND s.appearance_count > 0 LIMIT 1";
    /// Every owned release group, lowercase and sorted.
    pub OWNED_GROUPS = "SELECT DISTINCT group_mbid FROM (" + (all_owners!())
        + ") ORDER BY 1";
    /// Request statuses that count as requested on catalog pages: open, not
    /// finished.
    pub fragment OPEN_STATUS = "status IN ('pending','downloading','queued','awaiting_approval')";
    /// An open album request.
    pub fragment OPEN_REQUEST = "request_kind = 'album' AND " + OPEN_STATUS;
    /// The album MBIDs among a list with an open request.
    family REQUESTED_IN = requested_in;
    /// The recording MBIDs among a list with an open request. A song's
    /// ledger key is its MBID behind `track:`.
    family REQUESTED_TRACKS_IN = requested_tracks_in;
    /// The live local artist behind one lowercase MBID.
    pub LOCAL_ARTIST = "SELECT a.display_name FROM local_artist_external_identities e \
        JOIN local_artists a ON a.id = e.local_artist_id \
        WHERE e.provider = 'musicbrainz' AND a.retired_into_artist_id IS NULL \
        AND lower(e.provider_artist_id) = ? LIMIT 1";
    /// The release groups one artist MBID leads that an album owns through
    /// its match row ([`owns_group!`]), newest first: the lowercase group,
    /// and the title and year of its oldest owning copy, one row per group.
    /// The bare columns come from the row `MIN(b.created_at)` picks.
    pub LOCAL_ARTIST_ALBUMS = "SELECT release_group_mbid, title, year FROM ( \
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
    family ARTIST_SONGS = super::view::sql::artist_songs;
    /// [`ARTIST_SONGS`] up to the album rule.
    pub fragment ARTIST_SONGS_FROM = "SELECT title, recording_mbid, release_group_mbid, album_title, \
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
        + " AND " + (owned_album!("b")) + " AND t.availability = 'indexed'";
    /// [`ARTIST_SONGS`] after the album rule.
    pub fragment ARTIST_SONGS_ORDER = ") WHERE release_group_mbid IS NOT NULL \
        ORDER BY own_album DESC, year IS NULL, year, album_id, disc_number, track_number";
    pub row ArtistSongColumns for family [super::view::sql::artist_songs] {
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
    pub LOCAL_ALBUM = "SELECT a.id, a.title, COALESCE(a.album_artist_name, ''), "
        + ALBUM_RELEASE_DATE + ", (SELECT ae.provider_artist_id FROM local_artist_external_identities ae \
         WHERE ae.local_artist_id = a.album_artist_id AND " + (musicbrainz!("ae"))
        + "), a.has_indexed_track FROM local_albums a WHERE a.id = ("
        + (copy_of_group!("= ?1")) + ")";
    /// The catalog pages' tracks of one album: disc, track and title order.
    pub LOCAL_ALBUM_TRACKS = "SELECT " + TRACK_COLUMNS + " " + TRACK_JOINS
        + " WHERE t.local_album_id = ? AND t.availability = 'indexed' \
        ORDER BY t.disc_number, t.track_number, t.title_folded";
    /// The catalog revision: moves with every write to the catalog, so a
    /// total counted at one revision holds until it moves.
    pub CATALOG_REVISION = "SELECT COALESCE((SELECT value \
        FROM library_catalog_revision WHERE singleton = 1), 0)";
    /// The resolved local album and, when identified, the release group it
    /// maps to, in [`CURRENT_ALBUM`]'s order. A v2 release-group alias is
    /// left out: it is a real MusicBrainz id, asked as one. Returning the
    /// resolved local id alongside `LEFT JOIN` lets callers distinguish an
    /// unmatched local album UUID from an unknown MusicBrainz id without
    /// dialing MusicBrainz.
    pub GROUP_FOR_ALBUM = "SELECT r.id, e.release_group_mbid \
        FROM (SELECT id FROM (" + ALBUM_ITSELF + " \
        UNION ALL SELECT b.id, 1 FROM local_album_aliases x \
         JOIN local_albums b ON b.id = x.local_album_id \
         WHERE x.alias = lower(?1) AND x.kind <> 'legacy_release_group' \
         AND b.retired_into_album_id IS NULL \
        UNION ALL " + ALBUM_RETIRED_INTO + ") ORDER BY rank LIMIT 1) r \
        LEFT JOIN local_album_external_identities e \
         ON e.local_album_id = r.id AND "
        + (musicbrainz!("e")) + " LIMIT 1";
    /// Whether `?1` is a local artist primary key (live or retired) that is
    /// not simultaneously its own MusicBrainz artist MBID.
    pub IS_LOCAL_ARTIST_ID = "SELECT EXISTS ( \
        SELECT 1 FROM local_artists a \
        WHERE a.id = ?1 \
          AND NOT EXISTS ( \
            SELECT 1 FROM local_artist_external_identities e \
            WHERE e.local_artist_id = a.id \
              AND " + (musicbrainz!("e")) + " \
              AND lower(e.provider_artist_id) = lower(?1) \
          ) \
    )";

    /// A player track's columns over [`PLAYER_TRACK_JOINS`]: every tag a
    /// player shows, all genres joined by the unit separator.
    pub fragment PLAYER_TRACK_COLUMNS = (concat!(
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
         t.duration_seconds AS duration_seconds, \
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
         COALESCE(w.source IN ('folder','embedded','manual'), 0) AS cover_available, \
         CASE WHEN w.source IN ('folder','embedded','manual') THEN w.version END AS art_version, \
         EXISTS (SELECT 1 FROM local_track_lyrics l WHERE l.local_track_id = t.id) AS has_lyrics"
    ));
    /// The player track projection's joins.
    pub fragment PLAYER_TRACK_JOINS = (concat!(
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
    /// One genre on track `t`, folded: the genre once.
    pub fragment TRACK_GENRE_MATCH = "EXISTS (SELECT 1 FROM local_track_genres g \
        WHERE g.local_track_id = t.id AND g.folded_name = ?)";
    /// The player track filters that never steer a plan, written only when
    /// one of them is set, each skipped when its first bind is NULL: the
    /// credited artists as a JSON list twice, the genre twice, the
    /// exact artist name three times.
    pub fragment PLAYER_TRACK_SCOPE = " AND (? IS NULL OR EXISTS (SELECT 1 \
        FROM local_track_artists x WHERE x.local_track_id = t.id \
        AND x.local_artist_id IN (SELECT value FROM json_each(?)))) \
        AND (? IS NULL OR " + TRACK_GENRE_MATCH + ") \
        AND (? IS NULL OR t.artist_name_folded = ? OR t.album_artist_name_folded = ?)";
    /// The short words of a search (a JSON list of LIKE patterns), each in
    /// the title, artist or album. A word one column leaves unknown (NULL)
    /// and the others miss is missing, as it is in [`TRACK_WORD_LIKE`].
    pub fragment PLAYER_SHORT_WORDS = " AND NOT EXISTS (SELECT 1 FROM json_each(?) w \
        WHERE (t.title_folded LIKE w.value ESCAPE '\\' \
        OR t.artist_name_folded LIKE w.value ESCAPE '\\' \
        OR t.album_title_folded LIKE w.value ESCAPE '\\') IS NOT 1)";
    /// A seeded shuffle key over the track `t`, with the seed's three
    /// numbers from [`track_shuffle_values`] bound as the statement's first
    /// three values, so the key reads no other row. It is worked out for
    /// every track on each page, so it reads the search key twice where the
    /// library list's shuffle reads it six times: a quadratic in the key,
    /// as that one is, at three quarters of the cost per page.
    pub fragment PLAYER_SHUFFLE_KEY =
        "((t.search_key * ?1 + ?2) % 2147483647 * (t.search_key + ?3)) % 2147483647";
    /// Every streamable track in insertion (`search_key`) order, one page
    /// at an offset: the full-library sync. The keys come from the index
    /// over availability and the time a track went missing, which holds
    /// them in order for each time; nearly every streamable track has
    /// none, and the few that have one are merged in. Only the page's rows
    /// are read for their ids. Binds: limit, offset.
    pub fragment PLAYER_NATURAL_PAGE = "SELECT pt.id FROM (\
        SELECT t.search_key AS k FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NULL \
        UNION ALL SELECT t.search_key FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NOT NULL \
        ORDER BY 1 LIMIT ? OFFSET ?) p CROSS JOIN local_tracks pt \
        WHERE pt.search_key = p.k ORDER BY p.k";
    /// Every streamable track's search key in [`PLAYER_NATURAL_PAGE`]'s
    /// order, from the same index: a deep page's checkpoints are taken
    /// from it.
    pub PLAYER_NATURAL_KEYS = "SELECT t.search_key FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NULL \
        UNION ALL SELECT t.search_key FROM local_tracks t \
        WHERE t.availability = 'indexed' AND t.missing_at IS NOT NULL \
        ORDER BY 1";
    /// The lowest and the highest search key, as two rows; none in an
    /// empty library. The bounds over the whole integer range make each
    /// side a seek on the key, not a walk of the table.
    pub TRACK_KEY_SPAN = "SELECT k FROM (SELECT search_key AS k FROM local_tracks \
        WHERE search_key >= -9223372036854775808 ORDER BY search_key LIMIT 1) \
        UNION ALL SELECT k FROM (SELECT search_key AS k FROM local_tracks \
        WHERE search_key <= 9223372036854775807 ORDER BY search_key DESC LIMIT 1)";
    /// The streamable tracks among drawn search keys (a JSON list), in
    /// the order drawn, keeping only albums the view shows.
    family PLAYER_DRAWN_TRACKS = player_drawn_tracks;
    /// One page of player track ids in a catalog order, over the whole library.
    family PLAYER_TRACK_PAGE = player_track_page;
    /// Same as [`PLAYER_TRACK_PAGE`] for a per-song view.
    family PLAYER_TRACK_PAGE_SONGS = player_track_page_songs;
    /// One page of one album's player track ids, with or without an exact title.
    family PLAYER_ALBUM_TRACK_PAGE = player_album_track_page;
    /// One page of the player track ids with an exact title.
    family PLAYER_TITLE_TRACK_PAGE = player_title_track_page;
    /// Same as [`PLAYER_TITLE_TRACK_PAGE`] for a per-song view.
    family PLAYER_TITLE_TRACK_PAGE_SONGS = player_title_track_page_songs;
    /// How many tracks pass the player filters, over the whole library.
    family PLAYER_TRACK_COUNT = player_track_count;
    /// How many tracks of one album or one exact title pass the filters.
    family PLAYER_KEYED_TRACK_COUNT = player_keyed_track_count;
    /// How many of a JSON list of track ids are streamable.
    pub PLAYER_LISTED_TRACK_COUNT = "SELECT COUNT(*) FROM json_each(?) p \
        CROSS JOIN local_tracks t WHERE t.id = p.value AND +t.availability = 'indexed'";
    /// The listener's played tracks; see [`player_track_values`]. Binds: the
    /// listener three times.
    pub PLAYER_PLAYED_TRACKS = "SELECT h.local_track_id AS id FROM " + PLAYS
        + " WHERE h.user_id = ? AND h.local_track_id IS NOT NULL \
        EXCEPT SELECT m.local_track_id FROM " + MARKS
        + " WHERE m.user_id = ? AND m.marked_unplayed_at IS NOT NULL \
        AND NOT EXISTS (SELECT 1 FROM " + PLAYS + " WHERE h.user_id = m.user_id \
        AND h.local_track_id = m.local_track_id AND " + AFTER_MARK + ") \
        UNION SELECT m.local_track_id FROM " + MARKS
        + " WHERE m.user_id = ? AND m.marked_played_at IS NOT NULL";
    /// The listener's played values for some track ids.
    family PLAYER_TRACK_VALUES = player_track_values;
    /// A play-history page of the played tracks, over the whole library.
    family PLAYER_TRACKS_PLAYED = player_tracks_played;
    /// A play-history page of the played tracks of one album or exact title.
    family PLAYER_KEYED_TRACKS_PLAYED = player_keyed_tracks_played;
    /// Same as [`PLAYER_KEYED_TRACKS_PLAYED`] for a per-song view.
    family PLAYER_KEYED_TRACKS_PLAYED_SONGS = player_keyed_tracks_played_songs;
    /// A play-history page of the unplayed tracks, over the whole library.
    family PLAYER_TRACKS_UNPLAYED = player_tracks_unplayed;
    /// A play-history page of the unplayed tracks of one album or exact title.
    family PLAYER_KEYED_TRACKS_UNPLAYED = player_keyed_tracks_unplayed;
    /// Same as [`PLAYER_KEYED_TRACKS_UNPLAYED`] for a per-song view.
    family PLAYER_KEYED_TRACKS_UNPLAYED_SONGS = player_keyed_tracks_unplayed_songs;
    /// How many played tracks pass the filters.
    family PLAYER_TRACKS_PLAYED_COUNT = player_tracks_played_count;
    /// How many unplayed tracks pass the filters, over the whole library.
    family PLAYER_TRACKS_UNPLAYED_COUNT = player_tracks_unplayed_count;
    /// How many unplayed tracks of one album or exact title pass the filters.
    family PLAYER_KEYED_TRACKS_UNPLAYED_COUNT = player_keyed_tracks_unplayed_count;

    /// The listener's marks as `m`, read through their primary key: with
    /// statistics over one listener's marks the planner would otherwise walk
    /// the table, or reach a mark from its track's index.
    pub fragment MARKS =
        "catalog_user_play_marks m INDEXED BY sqlite_autoindex_catalog_user_play_marks_1";
    /// The plays, as `h`, through the index over listener, track and time.
    pub fragment PLAYS = "library_play_history h INDEXED BY idx_play_history_user_track";
    /// The time of the play `h` in whole seconds, from its milliseconds.
    pub fragment PLAY_SECONDS = "h.played_at / 1000";
    /// Whether the play `h` is later than the unplayed mark `m`, in whole
    /// seconds.
    pub fragment AFTER_MARK = "h.played_at / 1000 > m.marked_unplayed_at / 1000";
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
    pub fragment ALBUM_PLAYS = "SELECT id, SUM(plays) AS plays, \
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

    /// Album extras appended to the shared album columns. Genres come from the
    /// album's indexed tracks, most common first then by name, unit-separated.
    /// The release date is kept only when every indexed track has the same one,
    /// as Navidrome does. The release type is the one most indexed tracks carry,
    /// trimmed and lowercased, the first by name on a tie, and NULL when none has one.
    pub fragment ALBUM_EXTRAS = "(SELECT group_concat(name, char(31)) FROM ( \
         SELECT MIN(g.name) AS name FROM local_tracks gt INDEXED BY idx_local_tracks_album_availability \
         CROSS JOIN local_track_genres g ON g.local_track_id = gt.id \
         WHERE " + (album_track!("gt", "a.id")) + " \
         GROUP BY g.folded_name ORDER BY COUNT(*) DESC, name ASC)) AS genres, \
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
    pub fragment ALBUM_EXTRA_JOINS =
        "LEFT JOIN local_track_edition_tags h ON h.local_track_id = t.id";
    /// The player projection for some owned album ids.
    family PLAYER_ALBUMS_IN = player_albums_in;
    /// The player album filters that never steer a plan, written only when
    /// one of them is set, each skipped when its first bind is NULL: the
    /// title or artist pattern three times, the lowest and highest year
    /// twice each.
    pub fragment PLAYER_ALBUM_SCOPE = " AND (? IS NULL \
        OR a.title_folded LIKE ? ESCAPE '\\' OR a.album_artist_name_folded LIKE ? ESCAPE '\\') \
        AND (? IS NULL OR a.year >= ?) AND (? IS NULL OR a.year <= ?)";
    /// Albums some artists (a JSON list, bound three times) are credited on
    /// without leading.
    pub fragment PLAYER_APPEARS_ON = " AND a.album_artist_id NOT IN \
        (SELECT value FROM json_each(?)) \
        AND NOT EXISTS (SELECT 1 FROM local_album_artists laa \
        WHERE laa.local_album_id = a.id \
        AND laa.local_artist_id IN (SELECT value FROM json_each(?))) \
        AND EXISTS (SELECT 1 FROM local_tracks t \
        JOIN local_track_artists x ON x.local_track_id = t.id \
        WHERE t.local_album_id = a.id AND t.availability = 'indexed' \
        AND x.local_artist_id IN (SELECT value FROM json_each(?)))";
    /// Albums with a streamable track of one genre (bound once).
    pub fragment PLAYER_ALBUM_GENRE = " AND a.id IN ( \
        SELECT tg.local_album_id \
        FROM local_track_genres g \
        CROSS JOIN local_tracks tg ON tg.id = g.local_track_id AND tg.availability = 'indexed' \
        WHERE g.folded_name = ?)";
    /// One page of player album ids in a catalog order.
    family PLAYER_ALBUM_PAGE = player_album_page;
    /// How many albums pass the player filters.
    family PLAYER_ALBUM_COUNT = player_album_count;
    /// The listener's played albums, from the album play summary
    /// (`library_user_album_plays`).
    pub PLAYER_PLAYED_ALBUMS = "SELECT local_album_id FROM library_user_album_plays \
        WHERE user_id = ? AND played = 1";
    /// The albums with a play count above 0 for the listener.
    pub PLAYER_ALBUM_PLAYED_IDS = "SELECT local_album_id FROM library_user_album_plays \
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
    pub SERVER_PLAY_TOTALS = "WITH requested(kind, id) AS MATERIALIZED ( \
        SELECT DISTINCT groups.key, ids.value FROM json_each(?1) groups \
        CROSS JOIN json_each(groups.value) ids \
    ) SELECT q.kind, q.id, p.plays FROM requested q CROSS JOIN media_server_play_counts p \
    ON p.item_kind = q.kind AND p.item_id = q.id";
    pub row ServerPlayRow for [SERVER_PLAY_TOTALS] {
        kind: crate::collections::store::ratings::RatedKind, id: String, plays: i64,
    }
    /// Which of some ids of one kind exist for a player.
    family PLAYER_EXISTING = player_existing;
    /// The match and tag ids of some albums.
    family PLAYER_ALBUM_IDS = player_album_ids;
    /// The track and disc totals the tags of some albums' tracks carry, per disc.
    family PLAYER_ALBUM_DISC_TOTALS = player_album_disc_totals;
    /// Some albums' held tracks and the release that may tell their edition's count.
    family ALBUM_EDITION_TRACKS = album_edition_tracks;
    /// The first indexed track title of some albums, for distinguishing copies.
    family ALBUM_SAMPLE_TRACKS = album_sample_tracks;
    /// One album's first indexed track title and library-relative path.
    pub row AlbumSampleTrackRow for family [album_sample_tracks] {
        album_id: String,
        sample_track_title: Option<String>,
        sample_relative_path: Option<String>,
    }
    /// The newest locally stored MusicBrainz release document per release MBID.
    family STORED_RELEASE_DOCUMENTS = stored_release_documents;
    /// One stored release document row.
    pub row StoredReleaseDocumentRow for family [stored_release_documents] {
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
    family PLAYER_ALBUM_YEARS = super::view::sql::player_album_years;
    /// The summed length and count of the streamable tracks crediting some artists.
    family PLAYER_ARTIST_DURATIONS = player_artist_durations;
    /// Live album-artist credits for some albums, in position order.
    family ALBUM_ARTIST_CREDITS = album_artist_credits;
    /// One album-artist credit row.
    pub row AlbumArtistCreditRow for family [album_artist_credits] {
        album_id: String,
        artist_id: String,
        name: String,
        artist_mbid: Option<String>,
    }
}
