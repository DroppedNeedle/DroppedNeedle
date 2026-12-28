//! Dynamic SQL query builders for local catalog album and track lists,
//! keyset cursors, letter indexes, and batch row lookups.

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::owned_album;
use rusqlite::types::Value;

use crate::local::stores::{AlbumSort, TrackSort};
use crate::local::view::sql::ViewRule;

use super::macros::shuffle_key;
use super::*;

/// One column of a list's order: its expression and whether it runs
/// descending. Every order ends in the row's id, so it is total and a
/// cursor names one place in it.
pub type OrderKey = (&'static str, bool);

/// The binds of [`SHUFFLE_SEED`] for one seed.
pub fn shuffle_values(seed: u32) -> [Value; 3] {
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
pub fn track_shuffle_values(seed: u32) -> [Value; 3] {
    let prime: i64 = 2_147_483_647;
    let seed = i64::from(seed);
    [
        Value::Integer((seed % (prime - 1) + 1) * 1_103_515_245 % prime),
        Value::Integer((seed * 7919) % prime),
        Value::Integer((seed * 104_729) % (prime - 1) + 1),
    ]
}

/// The key columns a page selects, `k0`, `k1`, ..., in order.
pub fn key_columns(keys: &[OrderKey]) -> String {
    keys.iter()
        .enumerate()
        .map(|(index, (expr, _))| format!("{expr} AS k{index}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The `ORDER BY` list of `keys`.
pub fn order_by(keys: &[OrderKey]) -> String {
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
pub fn after(keys: &[OrderKey], after_cursor: bool) -> String {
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
            ListLen::new(keys.len()).marks()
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
pub fn after_values(keys: &[OrderKey], key: &[Value]) -> Vec<Value> {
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
pub fn album_keys(sort: AlbumSort, descending: bool) -> Vec<OrderKey> {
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
pub fn album_page(sort: AlbumSort, descending: bool, after_cursor: bool) -> String {
    album_list_page(sort, descending, after_cursor, false)
}

/// [`album_page`] over one user's favourites, the user bound first.
pub fn favorite_album_page(sort: AlbumSort, descending: bool, after_cursor: bool) -> String {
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

/// A first page's walk made to answer the key of the row at a position: one
/// row (bind 1 as the limit) past that many (bind the position).
pub fn key_at(walk: String) -> String {
    format!("{walk} OFFSET ?")
}

/// How many rows of a first page's walk each letter files
/// ([`LETTER_BUCKET`]), with the walk's limit bound as -1.
pub(super) fn letters(walk: &str) -> String {
    format!("SELECT {LETTER_BUCKET} AS letter, COUNT(*) AS counted FROM ({walk}) GROUP BY letter")
}

/// The key of the album at a position in [`album_page`]'s order, over one
/// user's favourites when `favorites`: that page's binds from the top, then
/// 1 and the position.
pub fn album_key_at(sort: AlbumSort, descending: bool, favorites: bool) -> String {
    key_at(album_list_page(sort, descending, false, favorites))
}

/// How many albums each letter files in `sort` order, over one user's
/// favourites when `favorites`: the first page's binds, the limit -1.
pub fn album_letters(sort: AlbumSort, favorites: bool) -> String {
    letters(&album_list_page(sort, false, false, favorites))
}

/// The order of an artist's led albums and appearances: by title.
pub fn title_keys() -> Vec<OrderKey> {
    vec![("a.title_folded", false), ("a.id", false)]
}

/// A page of the listed albums of the view an artist leads: the artist
/// twice, the cursor, the limit.
pub fn led_album_page(rule: ViewRule, after_cursor: bool) -> String {
    let keys = title_keys();
    format!(
        "SELECT {} FROM ( \
         SELECT la.id AS id FROM local_albums la WHERE la.album_artist_id = ? \
         UNION \
         SELECT laa.local_album_id AS id FROM local_album_artists laa \
         WHERE laa.local_artist_id = ?) owned \
         JOIN local_albums a ON a.id = owned.id WHERE {}{}{} \
         ORDER BY {} LIMIT ?",
        key_columns(&keys),
        owned_album!("a"),
        rule.on("a.id"),
        after(&keys, after_cursor),
        order_by(&keys)
    )
}

/// A page of an artist's appearances in the view: the artist, the cursor,
/// the limit.
pub fn appearance_page(rule: ViewRule, after_cursor: bool) -> String {
    let keys = title_keys();
    format!(
        "SELECT {} FROM local_albums a WHERE {APPEARANCE_FILTER}{}{} ORDER BY {} LIMIT ?",
        key_columns(&keys),
        rule.on("a.id"),
        after(&keys, after_cursor),
        order_by(&keys)
    )
}

/// The album projection for `ids` albums.
pub fn album_rows(ids: ListLen) -> String {
    format!(
        "SELECT {ALBUM_COLUMNS} {ALBUM_JOINS} WHERE a.id IN ({}) GROUP BY a.id",
        ids.marks()
    )
}

/// The track list's order for one sort and direction. Within an album,
/// tracks keep disc and track order whichever way the albums run.
pub fn track_keys(sort: TrackSort, descending: bool) -> Vec<OrderKey> {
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

pub fn track_play_sort_join(sort: TrackSort) -> &'static str {
    if sort == TrackSort::ServerPlays {
        " LEFT JOIN media_server_play_counts server_plays \
            ON server_plays.item_kind = 'track' AND server_plays.item_id = t.id"
    } else {
        ""
    }
}

/// The track list's text filter on the FTS index: the FTS expression, then
/// each of `short` words three times.
pub fn track_words(short: ListLen) -> String {
    live_track_words(LIVE_TRACK, short)
}

/// [`track_words`] after the live test `live`.
pub fn live_track_words(live: &str, short: ListLen) -> String {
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
pub fn track_key_at_like(sort: TrackSort, descending: bool, favorites: bool) -> String {
    key_at(track_walk(
        &format!("{LIVE_TRACK_WALK}{TRACK_TEXT_LIKE}"),
        sort,
        descending,
        favorites,
    ))
}

/// [`track_key_at_like`] on the FTS index with `short` short words.
pub fn track_key_at_words(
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
pub fn track_letters_like(sort: TrackSort, favorites: bool) -> String {
    letters(&track_walk(
        &format!("{LIVE_TRACK_WALK}{TRACK_TEXT_LIKE}"),
        sort,
        false,
        favorites,
    ))
}

/// [`track_letters_like`] on the FTS index with `short` short words.
pub fn track_letters_words(short: ListLen, sort: TrackSort, favorites: bool) -> String {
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
pub fn track_page_like(sort: TrackSort, descending: bool, after_cursor: bool) -> String {
    track_list_like(sort, descending, after_cursor, false)
}

/// [`track_page_like`] over one user's favourites, the user bound first.
pub fn favorite_track_page_like(sort: TrackSort, descending: bool, after_cursor: bool) -> String {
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
pub fn track_page_words(
    short: ListLen,
    sort: TrackSort,
    descending: bool,
    after_cursor: bool,
) -> String {
    track_list_words(short, sort, descending, after_cursor, false)
}

/// [`track_page_words`] over one user's favourites, the user bound first.
pub fn favorite_track_page_words(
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
pub fn track_count_words(short: ListLen) -> String {
    format!(
        "SELECT COUNT(*) FROM local_tracks t WHERE {}{TRACK_SCOPE}",
        track_words(short)
    )
}

/// [`track_count_words`] over one user's favourites, the user bound first.
pub fn favorite_track_count_words(short: ListLen) -> String {
    format!(
        "SELECT COUNT(*) FROM {FAVORITE_TRACKS} WHERE {}{TRACK_SCOPE}",
        track_words(short)
    )
}

/// The indexed tracks of `ids` albums, by album, disc and track.
pub fn album_tracks_in(ids: ListLen) -> String {
    format!(
        "SELECT {TRACK_COLUMNS} {TRACK_JOINS} \
         WHERE t.local_album_id IN ({}) AND t.availability = 'indexed' \
         ORDER BY t.local_album_id, t.disc_number, t.track_number, t.id",
        ids.marks()
    )
}

/// The release groups among `groups` that a live album with a folder image
/// or an embedded picture is identified as: the art the release-group
/// cover route serves before asking the archive.
pub fn group_art_in(groups: ListLen) -> String {
    let lowered = vec!["lower(?)"; groups.get()].join(",");
    format!(
        "SELECT DISTINCT lower(ae.release_group_mbid) FROM local_album_external_identities ae \
         JOIN local_albums a ON a.id = ae.local_album_id AND a.retired_into_album_id IS NULL \
         JOIN local_album_artwork w ON w.local_album_id = ae.local_album_id \
         AND w.source IN ('folder','embedded','manual') \
         WHERE lower(ae.release_group_mbid) IN ({lowered})"
    )
}

/// The artists among `ids` whose picture the library artist artwork route
/// can draw: some live album with indexed tracks that they lead or are
/// credited on has a folder image or an embedded picture.
pub fn artist_art_in(ids: ListLen) -> String {
    format!(
        "SELECT r.id FROM local_artists r WHERE r.id IN ({}) \
         AND (EXISTS (SELECT 1 FROM local_albums a \
         JOIN local_album_artwork w ON w.local_album_id = a.id \
         AND w.source IN ('folder','embedded','manual') \
         WHERE a.album_artist_id = r.id AND a.retired_into_album_id IS NULL \
         AND a.has_indexed_track = 1) \
         OR EXISTS (SELECT 1 FROM local_album_artists laa \
         JOIN local_albums a ON a.id = laa.local_album_id \
         JOIN local_album_artwork w ON w.local_album_id = a.id \
         AND w.source IN ('folder','embedded','manual') \
         WHERE laa.local_artist_id = r.id AND a.retired_into_album_id IS NULL \
         AND a.has_indexed_track = 1))",
        ids.marks()
    )
}

/// The track projection for `ids` live tracks.
pub fn tracks_in(ids: ListLen) -> String {
    format!(
        "SELECT {TRACK_COLUMNS} {TRACK_JOINS} \
         WHERE {LIVE_TRACK} AND t.id IN ({})",
        ids.marks()
    )
}
