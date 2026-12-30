//! Dynamic SQL query builders for player (Subsonic and Jellyfin) track,
//! album, artist, play-history, and identity reads.

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::holdings::sql::Keep;
use droppedneedle_library::{named_group_guess, not_yet_identified, owned_album, recording_mbid};

use crate::local::player::{
    AlbumKey, AlbumSequence, AlbumShape, HistoryKey, ItemKind, KeyedBy, PlayedFilter, TextMatch,
    TrackKey, TrackSequence, TrackShape,
};
use crate::local::view::sql::{MineRule, kept_on, kept_track};

use super::macros::shuffle_key;
use super::*;

droppedneedle_kernel::sql_choice! {
    /// Album-level variants of [`Keep`], used to keep large player track
    /// statement families under `MAX_COMBINATIONS` alongside [`KeepSongs`].
    pub enum KeepAlbums {
        Everything,
        Mine,
    }
}

impl From<KeepAlbums> for Keep {
    fn from(keep: KeepAlbums) -> Self {
        match keep {
            KeepAlbums::Everything => Self::Everything,
            KeepAlbums::Mine => Self::Mine,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Per-song variant of [`Keep`] (`MineSongs`).
    pub enum KeepSongs {
        MineSongs,
    }
}

impl From<KeepSongs> for Keep {
    fn from(keep: KeepSongs) -> Self {
        match keep {
            KeepSongs::MineSongs => Self::MineSongs,
        }
    }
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
fn player_track_filter(shape: TrackShape, key: TrackKey, row_check: bool, keep: Keep) -> String {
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
    text.push_str(&kept_track(keep, "t"));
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

/// `PLAYER_DRAWN_TRACKS`: the streamable tracks among drawn search keys (a
/// JSON list), in the order drawn, keeping only albums `keep` shows.
pub fn player_drawn_tracks(keep: Keep) -> String {
    format!(
        "SELECT t.id FROM json_each(?) d \
         CROSS JOIN local_tracks t ON t.search_key = d.value \
         WHERE t.availability = 'indexed'{} ORDER BY d.key",
        kept_track(keep, "t"),
    )
}

/// One page of player track ids over the whole library (album-level views).
pub fn player_track_page(shape: TrackShape, sequence: TrackSequence, keep: KeepAlbums) -> String {
    track_page(shape, TrackKey::Open, sequence, keep.into())
}

/// One page of player track ids over the whole library (per-song view).
pub fn player_track_page_songs(
    shape: TrackShape,
    sequence: TrackSequence,
    keep: KeepSongs,
) -> String {
    track_page(shape, TrackKey::Open, sequence, keep.into())
}

/// One page of one album's player track ids.
pub fn player_album_track_page(
    shape: TrackShape,
    key: AlbumKey,
    sequence: TrackSequence,
) -> String {
    track_page(shape, key.into(), sequence, Keep::Everything)
}

/// One page of the player track ids with an exact title (album-level views).
pub fn player_title_track_page(
    shape: TrackShape,
    sequence: TrackSequence,
    keep: KeepAlbums,
) -> String {
    track_page(shape, TrackKey::Title, sequence, keep.into())
}

/// One page of the player track ids with an exact title (per-song view).
pub fn player_title_track_page_songs(
    shape: TrackShape,
    sequence: TrackSequence,
    keep: KeepSongs,
) -> String {
    track_page(shape, TrackKey::Title, sequence, keep.into())
}

/// One page of player track ids: the seed of a shuffle, the filters, limit,
/// offset. The ids are paged over the narrow join; the rich rows are read
/// for the page alone.
fn track_page(shape: TrackShape, key: TrackKey, sequence: TrackSequence, keep: Keep) -> String {
    let row_check = matches!(
        sequence,
        TrackSequence::Natural | TrackSequence::YearUp | TrackSequence::YearDown
    );
    let rows = player_track_rows(shape, sequence == TrackSequence::Album);
    let filter = player_track_filter(shape, key, row_check, keep);
    let order = match sequence {
        TrackSequence::Shuffle => PLAYER_SHUFFLE_KEY,
        TrackSequence::Random => "RANDOM()",
        TrackSequence::Natural
            if shape == TrackShape::OPEN && key == TrackKey::Open && keep == Keep::Everything =>
        {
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
pub fn player_track_count(shape: TrackShape, keep: Keep) -> String {
    track_count(shape, TrackKey::Open, keep)
}

/// How many tracks of one album or one exact title pass the filters.
pub fn player_keyed_track_count(shape: TrackShape, key: KeyedBy, keep: Keep) -> String {
    track_count(shape, key.into(), keep)
}

fn track_count(shape: TrackShape, key: TrackKey, keep: Keep) -> String {
    format!(
        "SELECT COUNT(*) FROM {} WHERE {}",
        player_track_rows(shape, false),
        player_track_filter(shape, key, false, keep)
    )
}

/// The player projection for `ids` streamable tracks on live albums.
pub fn player_tracks_in(ids: ListLen) -> String {
    format!(
        "SELECT {PLAYER_TRACK_COLUMNS} {PLAYER_TRACK_JOINS} \
         WHERE {LIVE_TRACK} AND t.id IN ({})",
        ids.marks()
    )
}

/// `PLAYER_TRACKS_OF_RECORDINGS` for `ids` lowercase recording MBIDs, each
/// bound three times: the streamable tracks whose recording id as pages
/// read it (the match row's, else the tags') is one of them, on an album
/// the lists show, by album, disc and track.
pub fn player_tracks_of_recordings(ids: ListLen, keep: Keep) -> String {
    let marks = ids.marks();
    format!(
        "SELECT {PLAYER_TRACK_COLUMNS} {PLAYER_TRACK_JOINS} \
         WHERE {LIVE_TRACK} AND {}{} AND lower({}) IN ({marks}) \
         AND t.id IN (SELECT local_track_id FROM local_track_external_identities \
         WHERE lower(recording_mbid) IN ({marks}) UNION SELECT id FROM local_tracks \
         WHERE embedded_recording_mbid IS NOT NULL \
         AND lower(embedded_recording_mbid) IN ({marks})) \
         ORDER BY a.title_folded, a.id, t.disc_number, t.track_number, t.id",
        owned_album!("a"),
        kept_track(keep, "t"),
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
            let ids = ids.marks();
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
pub fn player_track_values(ids: ListLen) -> String {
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
    fn tracks(shape: TrackShape, key: TrackKey, keep: Keep) -> Self {
        Self {
            values: track_values(None),
            played_ids: PLAYER_PLAYED_TRACKS.text(),
            rows: player_track_rows(shape, false),
            alias: "t",
            filter: player_track_filter(shape, key, true, keep),
        }
    }

    /// Albums, as `a`, from the album play summary (`library_user_album_plays`): its
    /// rows are the albums with a play count above 0, and its order indexes
    /// let a played page walk the listener's rows in order and stop at the
    /// page. `played_at` is the stored milliseconds, which order as the
    /// seconds do. The values and the played ids bind the listener once.
    fn albums(shape: AlbumShape, keep: Keep) -> Self {
        Self {
            values: "SELECT local_album_id AS id, plays, last_played_at AS played_at \
                     FROM library_user_album_plays WHERE user_id = ?"
                .to_owned(),
            played_ids: PLAYER_ALBUM_PLAYED_IDS.text(),
            rows: "local_albums a",
            alias: "a",
            filter: player_album_filter(shape, keep),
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

/// A page of the played tracks in a play-history order, over the whole
/// library.
pub fn player_tracks_played(
    shape: TrackShape,
    order: HistoryKey,
    descending: bool,
    keep: Keep,
) -> String {
    History::tracks(shape, TrackKey::Open, keep).played(order, descending)
}

/// A page of the played tracks of one album or one exact title in a
/// play-history order (album-level views).
pub fn player_keyed_tracks_played(
    shape: TrackShape,
    key: KeyedBy,
    order: HistoryKey,
    descending: bool,
    keep: KeepAlbums,
) -> String {
    History::tracks(shape, key.into(), keep.into()).played(order, descending)
}

/// A page of the played tracks of one album or one exact title in a
/// play-history order (per-song view).
pub fn player_keyed_tracks_played_songs(
    shape: TrackShape,
    key: KeyedBy,
    order: HistoryKey,
    descending: bool,
    keep: KeepSongs,
) -> String {
    History::tracks(shape, key.into(), keep.into()).played(order, descending)
}

/// A page of the unplayed tracks in id order, over the whole library.
pub fn player_tracks_unplayed(
    shape: TrackShape,
    descending: bool,
    listed: bool,
    keep: Keep,
) -> String {
    History::tracks(shape, TrackKey::Open, keep).unplayed(descending, listed)
}

/// A page of the unplayed tracks of one album or one exact title (album-level
/// views).
pub fn player_keyed_tracks_unplayed(
    shape: TrackShape,
    key: KeyedBy,
    descending: bool,
    listed: bool,
    keep: KeepAlbums,
) -> String {
    History::tracks(shape, key.into(), keep.into()).unplayed(descending, listed)
}

/// A page of the unplayed tracks of one album or one exact title (per-song
/// view).
pub fn player_keyed_tracks_unplayed_songs(
    shape: TrackShape,
    key: KeyedBy,
    descending: bool,
    listed: bool,
    keep: KeepSongs,
) -> String {
    History::tracks(shape, key.into(), keep.into()).unplayed(descending, listed)
}

/// How many played tracks pass the filters.
pub fn player_tracks_played_count(shape: TrackShape, key: TrackKey, keep: Keep) -> String {
    History::tracks(shape, key, keep).played_count()
}

/// How many unplayed tracks pass the filters, over the whole library.
pub fn player_tracks_unplayed_count(shape: TrackShape, keep: Keep) -> String {
    History::tracks(shape, TrackKey::Open, keep).unplayed_count()
}

/// How many unplayed tracks of one album or one exact title pass the
/// filters.
pub fn player_keyed_tracks_unplayed_count(shape: TrackShape, key: KeyedBy, keep: Keep) -> String {
    History::tracks(shape, key.into(), keep).unplayed_count()
}

/// The player album filters over `a`. Player apps see owned albums only;
/// the definition's unary plus keeps the planner off the retired index, so
/// the ordered pages walk the title and created-at indexes and stop early,
/// and on `has_indexed_track` it keeps the planner from guessing the column
/// leaves few albums, which with statistics turns the id walk of an
/// unplayed page into a sort. Binds, in order: the album artist twice, the album
/// artists as a JSON list twice, the [`PLAYER_ALBUM_SCOPE`] binds when scoped,
/// the appears-on artists three times, the genre once, the played ids as a JSON
/// list.
fn player_album_filter(shape: AlbumShape, keep: Keep) -> String {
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
    text.push_str(&kept_on(keep, "a.id"));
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
pub fn player_album_page(shape: AlbumShape, sequence: AlbumSequence, keep: Keep) -> String {
    let seed = if sequence == AlbumSequence::Shuffle {
        SHUFFLE_SEED
    } else {
        ""
    };
    format!(
        "SELECT a.id FROM local_albums a{seed} WHERE {} ORDER BY {} LIMIT ? OFFSET ?",
        player_album_filter(shape, keep),
        player_album_order(sequence)
    )
}

/// How many albums pass the filters.
pub fn player_album_count(shape: AlbumShape, keep: Keep) -> String {
    format!(
        "SELECT COUNT(*) FROM local_albums a WHERE {}",
        player_album_filter(shape, keep)
    )
}

/// The player projection for `ids` albums. An album that is merged away or
/// has no files answers as an unknown id.
pub fn player_albums_in(ids: ListLen) -> String {
    format!(
        "SELECT {ALBUM_SUMMARY_COLUMNS}, a.year AS year, {ALBUM_EXTRAS} {ALBUM_JOINS} {ALBUM_EXTRA_JOINS} \
         WHERE a.id IN ({}) AND {} GROUP BY a.id",
        ids.marks(),
        owned_album!("a")
    )
}

/// The listener's values for `ids` albums, from the album play summary:
/// `id`, `plays`, `played_at` (whole seconds) and `played`. Binds: the
/// listener, then the ids.
pub fn player_album_values(ids: ListLen) -> String {
    format!(
        "SELECT local_album_id AS id, plays, last_played_at / 1000 AS played_at, played \
         FROM library_user_album_plays WHERE user_id = ? AND local_album_id IN ({})",
        ids.marks()
    )
}

/// A page of the played albums in a play-history order.
pub fn player_albums_played(
    shape: AlbumShape,
    key: HistoryKey,
    descending: bool,
    keep: Keep,
) -> String {
    History::albums(shape, keep).played(key, descending)
}

/// A page of the unplayed albums in id order.
pub fn player_albums_unplayed(
    shape: AlbumShape,
    descending: bool,
    listed: bool,
    keep: Keep,
) -> String {
    History::albums(shape, keep).unplayed(descending, listed)
}

/// How many played albums pass the filters.
pub fn player_albums_played_count(shape: AlbumShape, keep: Keep) -> String {
    History::albums(shape, keep).played_count()
}

/// How many unplayed albums pass the filters.
pub fn player_albums_unplayed_count(shape: AlbumShape, keep: Keep) -> String {
    History::albums(shape, keep).unplayed_count()
}

/// The albums with a streamable track the listener played most often
/// (`frequent`; latest play breaks ties) or most recently, then by id.
/// Binds: the listener twice, limit, offset.
pub fn player_history_albums(frequent: bool, keep: Keep) -> String {
    let order = if frequent {
        "h.plays DESC, h.played_at DESC"
    } else {
        "h.played_at DESC"
    };
    format!(
        "SELECT a.id FROM ({ALBUM_PLAYS}) h CROSS JOIN local_albums a WHERE a.id = h.id \
         AND {}{} ORDER BY {order}, a.id LIMIT ? OFFSET ?",
        owned_album!("a"),
        kept_on(keep, "a.id")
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
pub fn player_play_stats(kind: ItemKind, ids: ListLen) -> String {
    let ids = ids.marks();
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
pub fn player_existing(kind: ItemKind, ids: ListLen) -> String {
    let (table, extra) = match kind {
        ItemKind::Artist => ("local_artists", "retired_into_artist_id IS NULL"),
        ItemKind::Album => ("local_albums", owned_album!("local_albums")),
        ItemKind::Track => ("local_tracks", "availability = 'indexed'"),
    };
    format!(
        "SELECT id FROM {table} WHERE {extra} AND id IN ({})",
        ids.marks()
    )
}

/// For `ids` albums, the match's release and release group, or, for an
/// album identification has not reached, each indexed track's tag ids: a
/// matched album is one row with no tracks joined, and an album whose match
/// was taken off or that found none sends no ids.
pub fn player_album_ids(ids: ListLen) -> String {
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
        ids.marks()
    )
}

/// For `ids` albums: each one's id, its held tracks, and the release of
/// its match row unless that match is a guess its files' tags contradict.
pub fn album_edition_tracks(ids: ListLen) -> String {
    format!(
        "SELECT a.id, (SELECT COUNT(*) FROM local_tracks t WHERE {}), \
         CASE WHEN {} THEN NULL ELSE ae.release_mbid END \
         FROM local_albums a \
         LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id AND {} \
         WHERE a.id IN ({})",
        album_track!("t", "a.id"),
        named_group_guess!("a.id"),
        musicbrainz!("ae"),
        ids.marks()
    )
}

/// For `ids` albums: each album's id plus the title and library-relative path
/// of its first indexed track by disc, track number and title.
pub fn album_sample_tracks(ids: ListLen) -> String {
    format!(
        "SELECT a.id AS album_id, t.title AS sample_track_title, \
         t.relative_path AS sample_relative_path \
         FROM local_albums a \
         LEFT JOIN local_tracks t ON t.id = ( \
             SELECT t2.id FROM local_tracks t2 WHERE {} \
             ORDER BY COALESCE(t2.disc_number, 0), COALESCE(t2.track_number, 0), t2.title, t2.id LIMIT 1 \
         ) \
         WHERE a.id IN ({})",
        album_track!("t2", "a.id"),
        ids.marks()
    )
}

/// The newest locally stored MusicBrainz release documents for `release_mbids`
/// (lowercased).
pub fn stored_release_documents(release_mbids: ListLen) -> String {
    format!(
        "SELECT entity_id, canonical_payload_json \
         FROM library_management_metadata_snapshots \
         WHERE provider = 'musicbrainz' AND entity_kind = 'release' \
         AND entity_id IN ({}) \
         ORDER BY fetched_at DESC, id DESC",
        release_mbids.marks()
    )
}

/// For `ids` albums, one row per disc their indexed tracks are on: the
/// largest track total and disc total the tracks' tags carry, NULL when
/// none carries one; a total of 0 is a file read that names none.
pub fn player_album_disc_totals(ids: ListLen) -> String {
    format!(
        "SELECT t.local_album_id, t.disc_number, MAX(h.total_tracks), MAX(h.total_discs) \
         FROM local_tracks t \
         LEFT JOIN local_track_edition_tags h ON h.local_track_id = t.id \
         WHERE t.local_album_id IN ({}) AND t.availability = 'indexed' \
         GROUP BY t.local_album_id, t.disc_number",
        ids.marks()
    )
}

/// The matched MusicBrainz ids of `ids` artists.
pub fn player_artist_ids(ids: ListLen) -> String {
    format!(
        "SELECT e.local_artist_id, e.provider_artist_id \
         FROM local_artist_external_identities e \
         WHERE e.local_artist_id IN ({}) AND {}",
        ids.marks(),
        musicbrainz!("e")
    )
}

/// Tag ids of `ids` artists (the ids bound twice): the id each credit of
/// a live track or a live album took from its file, set by the scan
/// only where the file pairs its artist names and ids one for one. The
/// credits lead, so a chunk never walks the tracks.
pub fn artist_tag_ids(ids: ListLen) -> String {
    let live_album = live_album!("a");
    let ids = ids.marks();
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
pub fn player_album_artist_page(natural: bool, rule: MineRule) -> String {
    let order = if natural {
        "r.rowid ASC"
    } else {
        "r.folded_name ASC, r.id ASC"
    };
    format!(
        "SELECT r.id FROM local_artists r \
         WHERE r.retired_into_artist_id IS NULL AND {} \
         AND (? IS NULL OR r.folded_name LIKE ? ESCAPE '\\') \
         ORDER BY {order} LIMIT ? OFFSET ?",
        match rule {
            MineRule::Everything => LED_PREDICATE.to_owned(),
            _ => rule.walk().leads(),
        }
    )
}

/// For `ids` artists (bound three times), the summed length and the number of
/// the streamable tracks crediting each as track artist or album artist.
/// UNION keeps one row per (artist, track), so a track that credits its
/// album artist is counted once; the credits lead, so each track is
/// reached by key.
pub fn player_artist_durations(ids: ListLen) -> String {
    let ids = ids.marks();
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
pub fn album_artist_credits(ids: ListLen) -> String {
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
        ids.marks()
    )
}
