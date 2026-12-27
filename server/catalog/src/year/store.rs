//! The year in review's reads, on the long read pool.

use std::collections::{BTreeSet, HashMap, HashSet};

use droppedneedle_kernel::db::fold::fold_text;
use droppedneedle_kernel::db::time::Millis;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension as _, params};

use super::review::{self, ArtistKey, Lists, NEW_TOP, PlayedArtist, Worked, order};
use super::sql::{
    self, AlbumDetailRow, ArtistGenreRow, FirstPlay, PlayArtist, TitledTrack, TrackGenreRow,
    YearGenre, YearPlay,
};

/// One album's artist name, cover availability, and MusicBrainz release group.
pub(crate) struct AlbumDetail {
    pub artist_name: String,
    pub cover_available: bool,
    pub release_group_mbid: Option<String>,
}

/// The most distinct titles one [`sql::TITLED_TRACKS`] read asks about.
const TITLES_PER_READ: usize = 500;

/// A span of time, unix milliseconds: from `start` up to `end`.
#[derive(Debug, Clone, Copy)]
pub struct Span {
    /// The first millisecond in it.
    pub start: i64,
    /// The first millisecond after it.
    pub end: i64,
}

/// The artists a year met for the first time.
#[derive(Debug, Clone)]
pub struct NewArtists {
    /// How many.
    pub count: u64,
    /// The most played of them, at most [`NEW_TOP`].
    pub top: Vec<PlayedArtist>,
    /// The first met, with its first play.
    pub first: Option<(PlayedArtist, i64)>,
}

/// What one year's read found.
pub struct YearRead {
    /// The year worked out from its plays.
    pub worked: Worked,
    /// Its new artists; none in a person's first year or under too few
    /// plays.
    pub new_artists: Option<NewArtists>,
    /// The albums its lists show, by id.
    pub albums: HashMap<String, AlbumDetail>,
    /// Every genre it played, most played first; empty under too few plays.
    pub genres: Vec<YearGenre>,
    /// True when the person has any imported ListenBrainz listens stored.
    pub has_imported_listens: bool,
    /// True when the person's account preference includes ListenBrainz listens.
    pub listens_enabled: bool,
    /// True when at least one deduplicated imported listen counted in this year.
    pub includes_listens: bool,
}

/// One year in the list: the year, its plays, distinct artists, listened
/// milliseconds, and whether at least one deduplicated imported listen counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct YearCount {
    /// Calendar year.
    pub year: i32,
    /// Counted plays in that year.
    pub plays: u64,
    /// Distinct non-placeholder artists in that year.
    pub artists: u64,
    /// Summed song lengths in milliseconds.
    pub listened_ms: u64,
    /// True when at least one deduplicated imported listen counted in that year.
    pub includes_listens: bool,
}

/// What the year list read found.
pub struct YearsRead {
    /// The years with at least one play, newest first.
    pub years: Vec<YearCount>,
    /// True when the person has any imported ListenBrainz listens stored.
    pub has_imported_listens: bool,
    /// True when the person's account preference includes ListenBrainz listens.
    pub listens_enabled: bool,
}

/// Read whether `user_id` has imported listens and whether their stored
/// preference counts them in Your year.
fn listens_status(conn: &Connection, user_id: &str) -> rusqlite::Result<(bool, bool)> {
    let has_imported: bool =
        conn.query_row(sql::HAS_IMPORTED_LISTENS.text(), params![user_id], |row| {
            row.get(0)
        })?;
    let enabled: bool = conn
        .query_row(sql::YEAR_LISTENS_PREF.text(), params![user_id], |row| {
            Ok(row.get::<_, i64>(0)? != 0)
        })
        .optional()?
        .unwrap_or(false);
    Ok((has_imported, enabled))
}

/// `user_id`'s year in `span`, worked out in `zone`; `current` says it is
/// the year in progress. Run in one closure on the long read pool.
///
/// One closure holds every statement because they must agree on one
/// snapshot: a merge or a play landing between two reads would leave an
/// artist in the year with no first play, or a top album with no name.
pub fn read_year(
    conn: &Connection,
    user_id: &str,
    span: Span,
    zone: &TimeZone,
    current: bool,
    listens: Option<bool>,
) -> rusqlite::Result<YearRead> {
    let (has_imported_listens, listens_enabled) = listens_status(conn, user_id)?;
    let use_listens = listens.unwrap_or(listens_enabled);
    let mut plays = year_plays(conn, user_id, span)?;
    let mut listen_genre_refs: Vec<(Option<String>, Option<String>)> = Vec::new();
    if use_listens && has_imported_listens {
        let raw_listens = year_listens(conn, user_id, span)?;
        let kept = review::dedupe_listens(&plays, raw_listens);
        listen_genre_refs = kept
            .iter()
            .map(|listen| (listen.track_id.clone(), listen.artist_mbid.clone()))
            .collect();
        if !kept.is_empty() {
            plays.extend(kept);
            plays.sort_by_key(|play| play.played_at.0);
        }
    }
    let includes_listens = !listen_genre_refs.is_empty();
    let worked = review::work_out(&plays, zone, current);
    let Some(lists) = &worked.lists else {
        return Ok(YearRead {
            worked,
            new_artists: None,
            albums: HashMap::new(),
            genres: Vec::new(),
            has_imported_listens,
            listens_enabled,
            includes_listens,
        });
    };
    let new_artists = new_artists(conn, user_id, span, lists)?;
    let albums = album_details(conn, lists)?;
    let mut genres: Vec<YearGenre> = conn
        .prepare_cached(sql::YEAR_GENRES.text())?
        .query_map(
            params![user_id, Millis(span.start), Millis(span.end)],
            YearGenre::read,
        )?
        .collect::<rusqlite::Result<_>>()?;
    if !listen_genre_refs.is_empty() {
        append_listen_genres(conn, &listen_genre_refs, &mut genres)?;
    }
    Ok(YearRead {
        worked,
        new_artists,
        albums,
        genres,
        has_imported_listens,
        listens_enabled,
        includes_listens,
    })
}

/// The plays a year counts: every play of `user_id`'s in `span`, oldest
/// first. The one list the review is worked out from.
fn year_plays(conn: &Connection, user_id: &str, span: Span) -> rusqlite::Result<Vec<YearPlay>> {
    conn.prepare_cached(sql::YEAR_PLAYS.text())?
        .query_map(
            params![user_id, Millis(span.start), Millis(span.end)],
            YearPlay::read,
        )?
        .collect()
}

/// The person's imported listens in `span`, oldest first, matched against
/// live library tracks and non-retired library artists: by recording, else
/// by title and artist ([`link_by_title`]).
fn year_listens(conn: &Connection, user_id: &str, span: Span) -> rusqlite::Result<Vec<YearPlay>> {
    let mut listens: Vec<YearPlay> = conn
        .prepare_cached(sql::YEAR_LISTENS.text())?
        .query_map(
            params![user_id, Millis(span.start), Millis(span.end)],
            YearPlay::read,
        )?
        .collect::<rusqlite::Result<_>>()?;
    link_by_title(conn, &mut listens)?;
    Ok(listens)
}

/// Make each listen no recording linked a play of a library track with the
/// same folded title and artist, so a song ListenBrainz mapped to another
/// recording still counts as the owned track. The artist is the listen's
/// MusicBrainz id among the track's credits, else its folded name as the
/// track's while no id says they differ. Tracks are tried in
/// [`sql::TITLED_TRACKS`] order (an indexed track on an owned album first).
/// One read per [`TITLES_PER_READ`] distinct titles.
fn link_by_title(conn: &Connection, listens: &mut [YearPlay]) -> rusqlite::Result<()> {
    let unlinked: Vec<(usize, String)> = listens
        .iter()
        .enumerate()
        .filter(|(_, listen)| listen.track_id.is_none())
        .map(|(index, listen)| (index, fold_text(&listen.track_name)))
        .filter(|(_, title)| !title.is_empty())
        .collect();
    if unlinked.is_empty() {
        return Ok(());
    }
    let titles: Vec<&str> = unlinked
        .iter()
        .map(|(_, title)| title.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    // Each title's tracks in link order, each track as its rows, one per credit.
    let mut titled: HashMap<String, Vec<Vec<TitledTrack>>> = HashMap::new();
    let mut statement = conn.prepare_cached(sql::TITLED_TRACKS.text())?;
    for chunk in titles.chunks(TITLES_PER_READ) {
        let asked = serde_json::Value::from(chunk).to_string();
        for row in statement.query_map(params![asked], TitledTrack::read)? {
            let row = row?;
            let tracks = titled.entry(row.title_folded.clone()).or_default();
            let same = tracks
                .last()
                .and_then(|rows| rows.first())
                .is_some_and(|first| first.track_id == row.track_id);
            match tracks.last_mut() {
                Some(rows) if same => rows.push(row),
                _ => tracks.push(vec![row]),
            }
        }
    }
    for (index, title) in unlinked {
        let (Some(listen), Some(tracks)) = (listens.get_mut(index), titled.get(&title)) else {
            continue;
        };
        let mbid = listen
            .artist_mbid
            .as_deref()
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty());
        let artist = fold_text(&listen.artist_name);
        let named = |rows: &[TitledTrack]| {
            !artist.is_empty()
                && rows.iter().any(|row| {
                    row.artist_folded.as_deref() == Some(artist.as_str())
                        || row.artist_folded_name.as_deref() == Some(artist.as_str())
                })
        };
        let found = mbid
            .as_deref()
            .and_then(|mbid| {
                tracks
                    .iter()
                    .find(|rows| artist_ids(rows).any(|id| id == mbid))
            })
            .or_else(|| {
                tracks.iter().find(|rows| {
                    named(rows) && (mbid.is_none() || artist_ids(rows).next().is_none())
                })
            });
        let Some(rows) = found else {
            continue;
        };
        let Some(track) = rows.first() else {
            continue;
        };
        listen.track_id = Some(track.track_id.clone());
        listen.availability = Some(track.availability);
        listen.track_title = Some(track.track_title.clone());
        listen.album_id.clone_from(&track.album_id);
        listen.album_title.clone_from(&track.album_title);
        listen.album_listed = track.album_listed;
        listen.recording.clone_from(&track.recording);
        listen.length_ms = track.length_ms;
        // As a recording link does: a listen no artist id placed counts
        // under the track's first live artist.
        if listen.artist_id.is_none()
            && let Some(credit) = rows.iter().find(|row| row.artist_id.is_some())
        {
            listen.artist_id.clone_from(&credit.artist_id);
            listen.artist_display.clone_from(&credit.artist_display);
            listen.artist_placeholder = credit.artist_placeholder;
            if credit.artist_mbid.is_some() {
                listen.artist_mbid.clone_from(&credit.artist_mbid);
            }
        }
    }
    Ok(())
}

/// Count genres for deduplicated imported listens: a listen counts once for
/// every genre its matched track carries, else for the learned genres of its
/// artist MBID. Appends raw `(genre, plays)` rows for `review::fold_genres`.
fn append_listen_genres(
    conn: &Connection,
    listens: &[(Option<String>, Option<String>)],
    out: &mut Vec<YearGenre>,
) -> rusqlite::Result<()> {
    const CHUNK: usize = 500;
    let unique_tracks: Vec<&str> = listens
        .iter()
        .filter_map(|(track_id, _)| track_id.as_deref())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut track_genres: HashMap<String, Vec<String>> = HashMap::new();
    if !unique_tracks.is_empty() {
        let mut track_stmt = conn.prepare_cached(sql::TRACK_GENRES_BATCH.text())?;
        for chunk in unique_tracks.chunks(CHUNK) {
            let ids_json = serde_json::Value::from(chunk).to_string();
            for row in track_stmt.query_map(params![ids_json], TrackGenreRow::read)? {
                let row = row?;
                track_genres
                    .entry(row.local_track_id)
                    .or_default()
                    .push(row.name);
            }
        }
    }

    let unmatched_artists: Vec<&str> = listens
        .iter()
        .filter(|(track_id, _)| {
            track_id
                .as_deref()
                .and_then(|tid| track_genres.get(tid))
                .is_none_or(Vec::is_empty)
        })
        .filter_map(|(_, artist_mbid)| artist_mbid.as_deref().filter(|s| !s.is_empty()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut artist_genres: HashMap<String, Vec<String>> = HashMap::new();
    if !unmatched_artists.is_empty() {
        let mut artist_stmt = conn.prepare_cached(sql::ARTIST_GENRES_BATCH.text())?;
        for chunk in unmatched_artists.chunks(CHUNK) {
            let ids_json = serde_json::Value::from(chunk).to_string();
            for row in artist_stmt.query_map(params![ids_json], ArtistGenreRow::read)? {
                let row = row?;
                artist_genres
                    .entry(row.artist_mbid)
                    .or_default()
                    .push(row.genre);
            }
        }
    }

    let mut counts: HashMap<String, i64> = HashMap::new();
    for (track_id, artist_mbid) in listens {
        let mut matched_track = false;
        if let Some(tid) = track_id.as_deref()
            && let Some(names) = track_genres.get(tid)
            && !names.is_empty()
        {
            matched_track = true;
            for name in names {
                *counts.entry(name.clone()).or_default() += 1;
            }
        }
        if !matched_track
            && let Some(mbid) = artist_mbid.as_deref().filter(|s| !s.is_empty())
            && let Some(names) = artist_genres.get(mbid)
        {
            for name in names {
                *counts.entry(name.clone()).or_default() += 1;
            }
        }
    }
    for (genre, plays) in counts {
        out.push(YearGenre { genre, plays });
    }
    Ok(())
}

/// The MusicBrainz ids (lowercase) of the artists one track's rows credit.
fn artist_ids(rows: &[TitledTrack]) -> impl Iterator<Item = &str> {
    rows.iter()
        .flat_map(|row| [row.credit_mbid.as_deref(), row.artist_mbid.as_deref()])
        .flatten()
}

/// The library artists `lists` played whose first play by `user_id` is in
/// `span` and whom no imported listen before it names: none when the
/// person has no history before the year at all, since then every artist
/// would be new.
fn new_artists(
    conn: &Connection,
    user_id: &str,
    span: Span,
    lists: &Lists,
) -> rusqlite::Result<Option<NewArtists>> {
    const CHUNK: usize = 500;
    let earliest = Millis(i64::MIN);
    let before: bool = conn
        .prepare_cached(sql::HISTORY_BEFORE.text())?
        .query_row(params![user_id, earliest, Millis(span.start)], |row| {
            row.get(0)
        })?;
    if !before {
        return Ok(None);
    }
    let firsts: Vec<FirstPlay> = conn
        .prepare_cached(sql::FIRST_PLAYS.text())?
        .query_map(
            params![user_id, earliest, Millis(span.end), Millis(span.start)],
            FirstPlay::read,
        )?
        .collect::<rusqlite::Result<_>>()?;
    let candidate_mbids: Vec<&str> = firsts
        .iter()
        .filter_map(|first| {
            lists
                .library_artists
                .get(&first.artist_id)
                .and_then(|artist| artist.mbid.as_deref())
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut heard_before: HashSet<String> = HashSet::new();
    if !candidate_mbids.is_empty() {
        let mut heard = conn.prepare_cached(sql::HEARD_BEFORE_BATCH.text())?;
        for chunk in candidate_mbids.chunks(CHUNK) {
            let ids_json = serde_json::Value::from(chunk).to_string();
            for row in heard.query_map(params![ids_json, user_id, Millis(span.start)], |row| {
                row.get::<_, String>(0)
            })? {
                heard_before.insert(row?);
            }
        }
    }
    let mut met = Vec::new();
    for first in firsts {
        // Placeholder rows are not in the year's artists.
        let Some(artist) = lists.library_artists.get(&first.artist_id) else {
            continue;
        };
        if let Some(mbid) = artist.mbid.as_deref()
            && heard_before.contains(mbid)
        {
            continue;
        }
        met.push((artist.clone(), first.first_at.0));
    }
    let first = met
        .iter()
        .min_by(|(a, a_at), (b, b_at)| {
            a_at.cmp(b_at)
                .then_with(|| a.tally.name.cmp(&b.tally.name))
                .then_with(|| a.tally.key.cmp(&b.tally.key))
        })
        .cloned();
    let count = met.len() as u64;
    let mut top: Vec<PlayedArtist> = met.into_iter().map(|(artist, _)| artist).collect();
    top.sort_by(|a, b| order(&a.tally, &b.tally));
    top.truncate(NEW_TOP);
    Ok(Some(NewArtists { count, top, first }))
}

/// The artist name, cover and release group of every album `lists` shows:
/// the top albums, the busiest month's and the top songs' albums.
fn album_details(
    conn: &Connection,
    lists: &Lists,
) -> rusqlite::Result<HashMap<String, AlbumDetail>> {
    const CHUNK: usize = 500;
    let ids: Vec<&str> = lists
        .albums
        .iter()
        .map(|album| album.key.as_str())
        .chain(lists.busiest_month.2.iter().map(|album| album.key.as_str()))
        .chain(
            lists
                .songs
                .iter()
                .filter_map(|song| song.album_id.as_deref()),
        )
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut found = HashMap::new();
    if ids.is_empty() {
        return Ok(found);
    }
    let mut detail = conn.prepare_cached(sql::ALBUM_DETAILS_BATCH.text())?;
    for chunk in ids.chunks(CHUNK) {
        let ids_json = serde_json::Value::from(chunk).to_string();
        for row in detail.query_map(params![ids_json], AlbumDetailRow::read)? {
            let row = row?;
            found.insert(
                row.album_id,
                AlbumDetail {
                    artist_name: row.artist_name,
                    cover_available: row.cover_available,
                    release_group_mbid: row.release_group_mbid,
                },
            );
        }
    }
    Ok(found)
}

/// `user_id`'s plays and distinct artists per year in `zone`, newest
/// first, for the years before `end` (the end of the current year) that
/// have a play (or a deduplicated imported listen when `listens` / the
/// stored preference is on). `year_start` gives a year's first millisecond.
/// Run on the long read pool.
pub fn read_years(
    conn: &Connection,
    user_id: &str,
    end: i64,
    current: i32,
    listens: Option<bool>,
    year_start: impl Fn(i32) -> Option<i64>,
) -> rusqlite::Result<YearsRead> {
    let (has_imported_listens, listens_enabled) = listens_status(conn, user_id)?;
    let use_listens = listens.unwrap_or(listens_enabled);
    let mut years: Vec<YearCount> = Vec::new();
    let mut year = current;
    let mut start = year_start(year);
    let mut plays = 0;
    let mut artists: BTreeSet<ArtistKey> = BTreeSet::new();
    let mut listened_ms = 0u64;
    let mut includes_listens = false;

    let positive_ms = |length_ms: Option<i64>| -> u64 {
        length_ms
            .and_then(|ms| u64::try_from(ms).ok())
            .filter(|&ms| ms > 0)
            .unwrap_or(0)
    };

    if use_listens && has_imported_listens {
        let span = Span {
            start: i64::MIN,
            end,
        };
        let local_plays = year_plays(conn, user_id, span)?;
        let raw_listens = year_listens(conn, user_id, span)?;
        let kept = review::dedupe_listens(&local_plays, raw_listens);
        let mut combined: Vec<(YearPlay, bool)> = local_plays
            .into_iter()
            .map(|row| (row, false))
            .chain(kept.into_iter().map(|row| (row, true)))
            .collect();
        // Walk newest first so year bucketing matches the plays-only loop.
        combined.sort_by_key(|(row, _)| std::cmp::Reverse(row.played_at.0));
        for (row, is_listen) in combined {
            while start.is_some_and(|start| row.played_at.0 < start) {
                if plays > 0 {
                    years.push(YearCount {
                        year,
                        plays,
                        artists: artists.len() as u64,
                        listened_ms,
                        includes_listens,
                    });
                }
                (plays, artists, listened_ms, includes_listens) = (0, BTreeSet::new(), 0, false);
                year -= 1;
                start = (year >= 1).then(|| year_start(year)).flatten();
            }
            if start.is_none() {
                break;
            }
            plays += 1;
            listened_ms += positive_ms(row.length_ms);
            includes_listens |= is_listen;
            if let Some(key) = review::artist_key(
                row.artist_id.as_deref(),
                row.artist_placeholder,
                &row.artist_name,
            ) {
                artists.insert(key);
            }
        }
    } else {
        let mut statement = conn.prepare_cached(sql::PLAY_ARTISTS.text())?;
        let rows = statement.query_map(
            params![user_id, Millis(i64::MIN), Millis(end)],
            PlayArtist::read,
        )?;
        for row in rows {
            let row = row?;
            while start.is_some_and(|start| row.played_at.0 < start) {
                if plays > 0 {
                    years.push(YearCount {
                        year,
                        plays,
                        artists: artists.len() as u64,
                        listened_ms,
                        includes_listens,
                    });
                }
                (plays, artists, listened_ms, includes_listens) = (0, BTreeSet::new(), 0, false);
                year -= 1;
                start = (year >= 1).then(|| year_start(year)).flatten();
            }
            // A play from before year 1 has no year to count in.
            if start.is_none() {
                break;
            }
            plays += 1;
            listened_ms += positive_ms(row.length_ms);
            if let Some(key) = review::artist_key(
                row.artist_id.as_deref(),
                row.artist_placeholder,
                row.artist_name.as_deref().unwrap_or_default(),
            ) {
                artists.insert(key);
            }
        }
    }
    if plays > 0 {
        years.push(YearCount {
            year,
            plays,
            artists: artists.len() as u64,
            listened_ms,
            includes_listens,
        });
    }
    Ok(YearsRead {
        years,
        has_imported_listens,
        listens_enabled,
    })
}
