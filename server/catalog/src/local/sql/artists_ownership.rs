//! Dynamic SQL query builders for local catalog artist lists, credit counts,
//! favorites, ownership lookups, and acquisition request checks.

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::identity::asked_groups;
use droppedneedle_library::{named_group_guess, owned_album, owned_album_indexed, owns_group};

use crate::local::stores::{ArtistScope, ArtistSort};
use crate::local::view::artists::sql::artist_kept_scope;
use crate::local::view::sql::{MineRule, ViewRule, ViewWalkRule};

use super::albums_tracks::letters;
use super::*;

/// The predicate of one artist scope, with `(LED)`, `(CREDITED)` and
/// `(APPEARS)` spelled out. Contributors are the artists credited without
/// leading, and those leading albums who also appear on others'.
pub fn artist_scope_predicate(scope: ArtistScope) -> String {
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
pub fn artist_keys(scope: ArtistScope, sort: ArtistSort, descending: bool) -> Vec<OrderKey> {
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
pub fn artist_page(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    after_cursor: bool,
    min_tracks: bool,
    rated: bool,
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
        return if min_tracks || rated {
            with_min_tracks(
                &keys,
                &artist_tests(scope, ArtistIdCol::Walk, min_tracks, rated),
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
            after_cursor,
            false,
            min_tracks,
            rated,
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
    if min_tracks || rated {
        with_min_tracks(
            &keys,
            &artist_tests(scope, ArtistIdCol::Walk, min_tracks, rated),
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
fn min_tracks_test(scope: ArtistScope, id_col: ArtistIdCol) -> String {
    let artist = match id_col {
        ArtistIdCol::Walk => "min_artist",
        ArtistIdCol::ArtistRow => "r.id",
        ArtistIdCol::CountsRow => "s.local_artist_id",
    };
    let led = || artist_min_led_tracks(artist, ViewRule::Everything);
    let appearances = || artist_min_appearances(artist, ViewRule::Everything);
    match scope {
        ArtistScope::AlbumArtists => format!("(({}) = ?)", led()),
        ArtistScope::Contributors => format!("(({}) = ?)", appearances()),
        ArtistScope::All | ArtistScope::WithMusic => {
            format!("(({} OR {}) = ?)", led(), appearances())
        }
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
fn artist_tests(scope: ArtistScope, id_col: ArtistIdCol, min_tracks: bool, rated: bool) -> String {
    let mut tests = Vec::new();
    if min_tracks {
        tests.push(min_tracks_test(scope, id_col));
    }
    if rated {
        tests.push(rating_test(id_col).to_owned());
    }
    tests.join(" AND ")
}

droppedneedle_kernel::sql_choice! {
    /// Where an artist page starts and whether it filters by a track
    /// bound and by the caller's rating: the last choices of
    /// [`artist_page`], as one for the family list.
    pub struct ArtistPageShape {
        pub after_cursor: bool,
        pub min_tracks: bool,
        pub rated: bool,
    }
}

/// [`artist_page`] over one [`ArtistPageShape`]: the family's builder.
pub fn artist_page_shapes(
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
    )
}

/// [`favorite_artist_page`] over one [`ArtistPageShape`]: the family's
/// builder.
pub fn favorite_artist_page_shapes(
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
    )
}

droppedneedle_kernel::sql_choice! {
    /// What a first page of artists reads besides its scope and order: one
    /// user's favourites, a track bound, the caller's rating.
    pub struct ArtistWalk {
        pub favorites: bool,
        pub min_tracks: bool,
        pub rated: bool,
    }
}

/// The first page of artists [`artist_page`] or [`favorite_artist_page`]
/// reads for `walk`.
fn artist_walk(scope: ArtistScope, sort: ArtistSort, descending: bool, walk: ArtistWalk) -> String {
    let (min_tracks, rated) = (walk.min_tracks, walk.rated);
    if walk.favorites {
        favorite_artist_page(scope, sort, descending, false, min_tracks, rated)
    } else {
        artist_page(scope, sort, descending, false, min_tracks, rated)
    }
}

/// The key of the artist at a position in a scope's order: the first
/// page's binds, then 1 and the position.
pub fn artist_key_at(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    walk: ArtistWalk,
) -> String {
    key_at(artist_walk(scope, sort, descending, walk))
}

/// How many artists of a scope each letter files by name: the first page's
/// binds, the limit -1.
pub fn artist_letters(scope: ArtistScope, walk: ArtistWalk) -> String {
    letters(&artist_walk(scope, ArtistSort::Name, false, walk))
}

/// The order of a user's favourite artists: [`artist_keys`] off the kept
/// counts, since the favourites drive the walk.
pub fn favorite_artist_keys(sort: ArtistSort, descending: bool) -> Vec<OrderKey> {
    artist_keys(ArtistScope::WithMusic, sort, descending)
}

/// One page of a user's favourite artists in a scope: the user, the
/// listener for the order by plays, the name filter (bound twice), the
/// cursor, with `min_tracks` the minimum tracks as [`min_tracks_test`]
/// binds it, the limit. Ordered by [`favorite_artist_keys`].
pub fn favorite_artist_page(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    after_cursor: bool,
    min_tracks: bool,
    rated: bool,
) -> String {
    artist_list_page(
        scope,
        sort,
        descending,
        after_cursor,
        true,
        min_tracks,
        rated,
    )
}

fn artist_list_page(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    after_cursor: bool,
    favorites: bool,
    min_tracks: bool,
    rated: bool,
) -> String {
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
    if min_tracks || rated {
        with_min_tracks(
            &keys,
            &artist_tests(scope, ArtistIdCol::Walk, min_tracks, rated),
            |lead| page(lead, "-1"),
        )
    } else {
        page("", "?")
    }
}

/// One page of artist ids in a scope at an offset, for the player apps:
/// the name filter (bound twice), the limit, the offset. The store refuses
/// the order by plays, whose listener this page does not bind.
pub fn artist_offset_page(
    scope: ArtistScope,
    sort: ArtistSort,
    descending: bool,
    rule: MineRule,
) -> String {
    format!(
        "SELECT r.id FROM {} \
         WHERE r.retired_into_artist_id IS NULL AND ({}) \
         AND (? IS NULL OR r.folded_name LIKE ? ESCAPE '\\') \
         ORDER BY {} LIMIT ? OFFSET ?",
        artist_from(sort, false),
        artist_kept_scope(scope, rule),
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
pub fn artist_scope_count(scope: ArtistScope, min_tracks: bool, rated: bool) -> String {
    if let Some(filter) = counts_scope_filter(scope) {
        format!(
            "SELECT COUNT(*) FROM library_artist_counts s \
             WHERE (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){filter}{}",
            scope_min_tracks(scope, ArtistIdCol::CountsRow, min_tracks, rated)
        )
    } else {
        format!(
            "SELECT COUNT(*) FROM local_artists r{ARTIST_NAME_FILTER} AND ({}){}",
            artist_scope_predicate(scope),
            scope_min_tracks(scope, ArtistIdCol::ArtistRow, min_tracks, rated)
        )
    }
}

/// [`artist_scope_count`] among one user's favourites, the user bound
/// first.
pub fn favorite_artist_scope_count(scope: ArtistScope, min_tracks: bool, rated: bool) -> String {
    if let Some(filter) = counts_scope_filter(scope) {
        format!(
            "SELECT COUNT(*) FROM catalog_user_favorites fav \
             CROSS JOIN library_artist_counts s ON s.local_artist_id = fav.item_id \
             WHERE fav.item_kind = 'artist' AND fav.user_id = ? \
             AND (? IS NULL OR s.folded_name LIKE ? ESCAPE '\\'){filter}{}",
            scope_min_tracks(scope, ArtistIdCol::CountsRow, min_tracks, rated)
        )
    } else {
        format!(
            "SELECT COUNT(*) FROM {FAVORITE_ARTISTS}{ARTIST_NAME_FILTER} AND ({}){}",
            artist_scope_predicate(scope),
            scope_min_tracks(scope, ArtistIdCol::ArtistRow, min_tracks, rated)
        )
    }
}

/// [`artist_tests`] over `id_col` when a count filters by either.
fn scope_min_tracks(
    scope: ArtistScope,
    id_col: ArtistIdCol,
    min_tracks: bool,
    rated: bool,
) -> String {
    if min_tracks || rated {
        format!(" AND {}", artist_tests(scope, id_col, min_tracks, rated))
    } else {
        String::new()
    }
}

/// The live artist projection for `ids` artists.
pub fn artist_rows(ids: ListLen) -> String {
    format!(
        "SELECT {ARTIST_COLUMNS} {ARTIST_JOINS} WHERE r.id IN ({}) AND r.retired_into_artist_id IS NULL",
        ids.marks()
    )
}

/// Owned albums of the view led per artist id and their indexed tracks,
/// whoever is credited on them, one grouped pass over `ids` leaders (bound
/// twice). Making the `local_album_artists` arm disjoint from primary leaders
/// avoids `UNION` deduplication sorts across all rows; narrowed rules also
/// read the trigger-kept `indexed_track_count` inline.
pub fn artist_album_counts(ids: ListLen, rule: ViewWalkRule) -> String {
    let ids = ids.marks();
    if rule == ViewWalkRule::Everything {
        let tracks_sum = format!(
            "SUM((SELECT COUNT(*) FROM local_tracks t WHERE {}))",
            album_track!("t", "owned.album_id")
        );
        return format!(
            "SELECT owned.artist_id AS id, COUNT(*) AS total, {tracks_sum} AS tracks \
             FROM ( \
                 SELECT la.album_artist_id AS artist_id, la.id AS album_id \
                 FROM local_albums la WHERE la.album_artist_id IN ({ids}) AND {} \
                 UNION ALL \
                 SELECT DISTINCT laa.local_artist_id AS artist_id, lb.id AS album_id \
                 FROM local_album_artists laa \
                 JOIN local_albums lb ON lb.id = laa.local_album_id \
                 WHERE laa.local_artist_id IN ({ids}) AND lb.album_artist_id != laa.local_artist_id \
                 AND {} \
             ) owned GROUP BY 1",
            owned_album!("la"),
            owned_album!("lb"),
        );
    }
    let rule_la = rule.on("la", "id");
    let rule_lb = rule.on("lb", "id");
    let (tracks_la, tracks_lb) = (rule.album_tracks("la"), rule.album_tracks("lb"));
    format!(
        "SELECT artist_id AS id, SUM(total) AS total, SUM(tracks) AS tracks \
         FROM ( \
             SELECT la.album_artist_id AS artist_id, COUNT(*) AS total, \
                    SUM({tracks_la}) AS tracks \
             FROM local_albums la \
             WHERE la.album_artist_id IN ({ids}) AND {}{rule_la} \
             GROUP BY la.album_artist_id \
             UNION ALL \
             SELECT co.artist_id, COUNT(*) AS total, SUM(co.tracks) AS tracks \
             FROM ( \
                 SELECT DISTINCT laa.local_artist_id AS artist_id, lb.id AS album_id, \
                        {tracks_lb} AS tracks \
                 FROM local_album_artists laa \
                 JOIN local_albums lb ON lb.id = laa.local_album_id \
                 WHERE laa.local_artist_id IN ({ids}) AND lb.album_artist_id != laa.local_artist_id \
                 AND {}{rule_lb} \
             ) co GROUP BY co.artist_id \
         ) GROUP BY 1",
        owned_album_indexed!("la"),
        owned_album!("lb"),
    )
}

/// Indexed credited tracks, appearance albums and appearance tracks per
/// artist id, from the kept artist and album pairs of the view's live
/// albums. An appearance is on an album led by someone else.
pub fn artist_credit_counts(ids: ListLen, rule: ViewWalkRule) -> String {
    let p_where = rule.on_credit("p", false);
    let tracks = rule.credit_tracks("p");
    format!(
        "SELECT p.local_artist_id AS id, SUM({tracks}) AS tracks, \
         SUM(p.appearance) AS appearances, \
         SUM(p.appearance * {tracks}) AS appearance_tracks \
         FROM library_artist_album_credits p \
         WHERE p.local_artist_id IN ({}) AND p.live = 1{p_where} GROUP BY 1",
        ids.marks(),
    )
}

/// Which of `ids` items of one kind a user favorited: the user, the kind,
/// then the ids.
pub fn favorites_in(ids: ListLen) -> String {
    format!(
        "SELECT item_id FROM catalog_user_favorites \
         WHERE user_id = ? AND item_kind = ? AND item_id IN ({})",
        ids.marks()
    )
}

/// Each of `ids` identifiers with the live album it names now, or NULL, in
/// [`CURRENT_ALBUM`]'s order: the live album itself, its alias, the album
/// it was retired into.
pub fn current_albums(ids: ListLen) -> String {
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
pub fn owners_by_group(ids: ListLen) -> String {
    format!(
        "{}SELECT album_id, group_mbid FROM ({})",
        asked_groups(ids),
        owns_group!("IN (SELECT g FROM asked)")
    )
}

/// Owned albums identified as one of `ids` lowercase releases, never through
/// a guess flagged `NAMED_GROUP_DIFFERS`. Tags are not read: nothing indexes
/// a track's tagged release, and a tag-only album is reached by its group.
pub fn owners_by_release(ids: ListLen) -> String {
    format!(
        "SELECT e.local_album_id, lower(e.release_mbid) \
         FROM local_album_external_identities e JOIN local_albums b ON b.id = e.local_album_id \
         WHERE e.release_mbid IS NOT NULL AND lower(e.release_mbid) IN ({}) AND {} AND {} \
         AND NOT {}",
        ids.marks(),
        musicbrainz!("e"),
        owned_album!("b"),
        named_group_guess!("e.local_album_id")
    )
}

/// The album MBIDs among `ids` with an open request.
pub fn requested_in(ids: ListLen) -> String {
    format!(
        "SELECT musicbrainz_id_lower FROM request_history \
         WHERE {OPEN_REQUEST} AND musicbrainz_id_lower IN ({})",
        ids.marks()
    )
}

/// The ISRCs among `ids` (uppercase) an indexed library track's tags carry.
/// Seeks `idx_local_track_isrcs_isrc` directly and checks `local_tracks` by
/// primary key for `availability = 'indexed'`.
pub fn owned_isrcs_in(ids: ListLen) -> String {
    format!(
        "SELECT DISTINCT i.isrc \
         FROM local_track_isrcs i \
         JOIN local_tracks t ON t.id = i.local_track_id \
         WHERE i.isrc IN ({}) AND +t.availability = 'indexed'",
        ids.marks()
    )
}

/// The recordings among `ids` (lowercase) an indexed library track is: by
/// its identity's recording, else by the one its tags carry. Each side is
/// reached by its lowercase index.
pub fn owned_recordings_in(ids: ListLen) -> String {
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
pub fn requested_tracks_in(ids: ListLen) -> String {
    format!(
        "SELECT substr(musicbrainz_id_lower, 7) FROM request_history \
         WHERE request_kind = 'track' AND {OPEN_STATUS} AND musicbrainz_id_lower IN ({})",
        ids.marks()
    )
}
