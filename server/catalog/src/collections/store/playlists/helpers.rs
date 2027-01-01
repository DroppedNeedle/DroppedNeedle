//! Playlist row mappers, title matching, cover/sync enrichment, and entry-order helpers.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use super::super::super::models::{
    PlaylistSyncAttention, PlaylistSyncAttentionKind, PlaylistTrack,
};
use super::super::super::rotation::RotationIdea;
use super::super::super::sql;
use super::super::listed::hold_listed_albums;
use super::models::{
    CoverImage, NewEntry, OpenSourceSong, PlaylistRow, RotationMark, SourceAlbum, SourceEntry,
    Written,
};
use crate::local::view::playable::refuses_entries;
use droppedneedle_kernel::db::{DbError, fold_text};
use droppedneedle_kernel::entry_cover::entry_cover;

/// How many track covers a summary carries.
const SUMMARY_COVER_COUNT: i64 = 4;

/// Keep that playlist `playlist_id` took `song` as `entry_id` at `now`.
pub(super) fn insert_source_song(
    tx: &Transaction,
    playlist_id: &str,
    song: &SourceEntry,
    entry_id: &str,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        sql::INSERT_SOURCE_SONG.text(),
        params![
            playlist_id,
            song.song_id,
            entry_id,
            now,
            song.album.source_id,
            song.album.title,
            song.album.artist,
            song.album.kind,
            song.album.tracks,
            song.album_pick,
        ],
    )?;
    Ok(())
}

/// The entries of a playlist imported before its songs were kept, each
/// paired with the source song it already is: the first entry in playlist
/// order with exactly that title and artist text, one to one. Names are
/// compared only to tell which entry a song already is, never to pick an
/// album. Answers the songs still to add, in order.
pub(super) fn seed_source_songs<'a>(
    tx: &Transaction,
    playlist_id: &str,
    songs: &'a [SourceEntry],
    now: i64,
) -> rusqlite::Result<(Vec<&'a SourceEntry>, usize)> {
    let mut unclaimed: Vec<sql::EntryNamed> = tx
        .prepare_cached(sql::ENTRY_NAMES.text())?
        .query_map(params![playlist_id], sql::EntryNamed::read)?
        .collect::<rusqlite::Result<_>>()?;
    let mut new = Vec::new();
    let mut seeded = 0;
    for song in songs {
        let same = unclaimed.iter().position(|named| {
            named.track_name == song.entry.track_name && named.artist_name == song.entry.artist_name
        });
        match same {
            Some(at) => {
                let named = unclaimed.remove(at);
                insert_source_song(tx, playlist_id, song, &named.entry_id, now)?;
                tx.execute(
                    sql::FILL_ENTRY_ISRC.text(),
                    params![named.entry_id, song.entry.isrc],
                )?;
                seeded += 1;
            }
            None => new.push(song),
        }
    }
    Ok((new, seeded))
}

pub(super) fn epoch(value: i64) -> u64 {
    value.max(0) as u64
}

pub(super) fn count(value: i64) -> usize {
    value.max(0) as usize
}

pub(super) fn playlist_from_row(row: &Row<'_>) -> rusqlite::Result<PlaylistRow> {
    Ok(PlaylistRow {
        id: row.get(0)?,
        name: row.get(1)?,
        owner_id: row.get(2)?,
        owner_name: row.get(3)?,
        is_public: row.get::<_, i64>(4)? != 0,
        source_ref: row.get(5)?,
        created_at: epoch(row.get(6)?),
        updated_at: epoch(row.get(7)?),
        has_cover: row.get::<_, i64>(8)? != 0,
        track_count: count(row.get(9)?),
        total_duration: row.get(10)?,
        streamable_count: count(row.get(11)?),
        streamable_duration: row.get(12)?,
        shared_with_caller: row.get::<_, Option<i64>>(13)?.is_some(),
        shared_to_edit: row.get::<_, Option<i64>>(13)? == Some(1),
        has_members: row.get::<_, i64>(14)? != 0,
        owner_listed_name: row.get(15)?,
        cover_urls: Vec::new(),
        rotation: match row.get::<_, Option<RotationIdea>>(16)? {
            Some(idea) => Some(RotationMark {
                idea,
                decade: row.get(17)?,
                pinned: row.get::<_, Option<bool>>(18)?.unwrap_or(false),
                last_live_at: row.get(19)?,
            }),
            None => None,
        },
        sync_attention: None,
    })
}

/// Derive the most pressing attention badge for one owner's enabled sync row,
/// matching `GET /api/v3/playlists/{playlist_id}/sync` and `syncLine`.
fn sync_attention_for(
    row: &sql::OwnedSyncRow,
    spotify_off: bool,
    listenbrainz_off: bool,
) -> Option<PlaylistSyncAttention> {
    let source_off = if row.source_ref.starts_with("listenbrainz:") {
        listenbrainz_off
    } else {
        spotify_off
    };
    if source_off {
        return Some(PlaylistSyncAttention {
            kind: PlaylistSyncAttentionKind::SourceOff,
            stopped: true,
        });
    }
    if let Some(failure) = row.failure.as_deref() {
        let kind = match failure {
            "not_linked" => Some(PlaylistSyncAttentionKind::NotLinked),
            "needs_reconnect" => Some(PlaylistSyncAttentionKind::NeedsReconnect),
            "playlist_gone" => Some(PlaylistSyncAttentionKind::PlaylistGone),
            "unavailable" => Some(PlaylistSyncAttentionKind::Unavailable),
            "rate_limited" => Some(PlaylistSyncAttentionKind::RateLimited),
            "save_failed" => Some(PlaylistSyncAttentionKind::SaveFailed),
            _ => None,
        };
        if let Some(kind) = kind {
            return Some(PlaylistSyncAttention {
                kind,
                stopped: true,
            });
        }
    }
    let is_curator = matches!(row.owner_role.as_deref(), Some("admin" | "trusted"));
    if !is_curator {
        match row.grant_state.as_deref() {
            Some("rejected") => {
                return Some(PlaylistSyncAttention {
                    kind: PlaylistSyncAttentionKind::GrantRejected,
                    stopped: false,
                });
            }
            Some("revoked") => {
                return Some(PlaylistSyncAttention {
                    kind: PlaylistSyncAttentionKind::GrantRevoked,
                    stopped: false,
                });
            }
            Some("approved") => {}
            // Pending/missing grants wait for an admin (tone 'wait', not 'warn')
            // and never fall through to `hold`, matching `syncLine`.
            _ => return None,
        }
    }
    match row.hold.as_deref() {
        Some("quota") => Some(PlaylistSyncAttention {
            kind: PlaylistSyncAttentionKind::HoldQuota,
            stopped: false,
        }),
        Some("storage") => Some(PlaylistSyncAttention {
            kind: PlaylistSyncAttentionKind::HoldStorage,
            stopped: false,
        }),
        _ => None,
    }
}

/// Populate `sync_attention` on the caller's own Spotify and ListenBrainz
/// playlists in one batched read inside the list's WAL snapshot. Non-owned rows
/// are untouched.
pub(super) fn fill_sync_attention<'a>(
    conn: &Connection,
    user_id: &str,
    spotify_off: bool,
    listenbrainz_off: bool,
    rows: impl Iterator<Item = &'a mut PlaylistRow>,
) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare_cached(sql::OWNED_SYNC_ROWS.text())?;
    let mut by_id: HashMap<String, PlaylistSyncAttention> = HashMap::new();
    for sync_row in stmt.query_map(params![user_id], sql::OwnedSyncRow::read)? {
        let sync_row = sync_row?;
        if let Some(attention) = sync_attention_for(&sync_row, spotify_off, listenbrainz_off) {
            by_id.insert(sync_row.playlist_id, attention);
        }
    }
    if by_id.is_empty() {
        return Ok(());
    }
    for row in rows {
        if row.owner_id.as_deref() == Some(user_id) {
            row.sync_attention = by_id.remove(&row.id);
        }
    }
    Ok(())
}

pub(super) fn track_from_row(row: &Row<'_>) -> rusqlite::Result<PlaylistTrack> {
    let sources: Option<String> = row.get(10)?;
    Ok(PlaylistTrack {
        id: row.get(0)?,
        position: count(row.get(1)?),
        track_name: row.get(2)?,
        artist_name: row.get(3)?,
        album_name: row.get(4)?,
        album_id: row.get(5)?,
        artist_id: row.get(6)?,
        track_source_id: row.get(7)?,
        cover_url: row
            .get::<_, Option<String>>(8)?
            .as_deref()
            .and_then(entry_cover),
        source_type: row.get(9)?,
        available_sources: sources.as_deref().and_then(decode_sources),
        format: row.get(11)?,
        track_number: row.get(12)?,
        disc_number: row.get(13)?,
        duration: row.get(14)?,
        created_at: epoch(row.get(15)?),
        plex_rating_key: row.get(16)?,
        library_file_id: row.get(17)?,
        recording_mbid: row.get(18)?,
        local_album_id: row.get(19)?,
        place: None,
    })
}

pub(super) fn cover_from_row(row: &Row<'_>) -> rusqlite::Result<CoverImage> {
    Ok(CoverImage {
        content_type: row.get(0)?,
        bytes: row.get(1)?,
    })
}

/// Stored sources are a JSON string list (v2 shape). A malformed value
/// reads as unknown rather than failing the playlist.
fn decode_sources(raw: &str) -> Option<Vec<String>> {
    match serde_json::from_str::<Vec<String>>(raw) {
        Ok(sources) => Some(sources),
        Err(error) => {
            tracing::warn!(%error, "playlist entry has unreadable available_sources");
            None
        }
    }
}

pub(super) fn encode_sources(sources: Option<&Vec<String>>) -> Option<String> {
    sources.map(|list| serde_json::Value::from(list.clone()).to_string())
}

/// Replace spacing acute (`´`) before [`fold_text`], which reads it as a
/// space.
fn pre_fold_apostrophe(title: &str) -> Cow<'_, str> {
    if title.contains('\u{00b4}') {
        Cow::Owned(title.replace('\u{00b4}', "'"))
    } else {
        Cow::Borrowed(title)
    }
}

/// A title as linking compares it: folded, marks stores use for an
/// apostrophe read as plain ones, and dashes, brackets and punctuation as
/// spaces, so "Opener - Live" keys as "Opener (Live)" does and "Opener?"
/// as "Opener". Punctuation-only titles keep their folded form so "?" and
/// "!" stay distinct while blank titles stay empty.
fn title_key(title: &str) -> String {
    let folded = fold_text(&pre_fold_apostrophe(title));
    let spaced: String = folded
        .chars()
        .map(|character| match character {
            '\u{2018}' | '\u{2019}' | '\u{02bc}' | '\u{02bb}' | '`' => '\'',
            '-' | '\u{2010}'..='\u{2015}' | '\u{2212}' | '(' | ')' | '[' | ']' => ' ',
            '?' | '!' | '.' | ',' | ';' | ':' | '|' => ' ',
            other => other,
        })
        .collect();
    let words = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if words.is_empty() { folded } else { words }
}

/// A [`title_key`] without a closing note that names no other recording:
/// a remaster, with or without its year, or a bonus track. A note such as
/// "acoustic" or "live" stays, as that is another recording.
fn reissue_bare(key: &str) -> &str {
    let is_year = |word: &str| word.len() == 4 && matches!(word.parse::<u16>(), Ok(1900..=2099));
    let is_remaster = |word: &str| matches!(word, "remaster" | "remastered");
    let mut bare = key;
    if let Some((before_last, last)) = bare.rsplit_once(' ')
        && is_year(last)
        && before_last
            .rsplit_once(' ')
            .is_some_and(|(_, prev)| is_remaster(prev))
    {
        bare = before_last;
    }
    if let Some((before_last, last)) = bare.rsplit_once(' ') {
        if is_remaster(last) {
            bare = before_last;
            if let Some((head, prev)) = bare.rsplit_once(' ')
                && is_year(prev)
            {
                bare = head;
            }
        } else if last == "track"
            && let Some((head, "bonus")) = before_last.rsplit_once(' ')
        {
            bare = head;
        }
    }
    bare
}

/// [`title_key`] for a title at an entry's own place on its album, where
/// the place narrows which song it is: "&" reads as "and", "/" as a space,
/// apostrophes as nothing, and a bracketed credit ("(feat. B)") is
/// dropped, so "A & B (feat. C)" keys as "A and B" does. Folds first, so
/// fullwidth forms read as their plain ones. Also says whether a credit
/// was dropped.
fn place_key(title: &str) -> (String, bool) {
    let folded = fold_text(&pre_fold_apostrophe(title));
    let mut kept = String::with_capacity(folded.len());
    let mut dropped = false;
    let mut rest = folded.as_str();
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest[open..].starts_with('(') {
            ')'
        } else {
            ']'
        };
        let Some(end) = rest[open..].find(close).map(|at| open + at) else {
            break;
        };
        kept.push_str(&rest[..open]);
        if is_credit(&rest[open + 1..end]) {
            dropped = true;
        } else {
            kept.push_str(&rest[open..=end]);
        }
        kept.push(' ');
        rest = &rest[end + 1..];
    }
    kept.push_str(rest);
    let plain: String = kept
        .replace('&', " and ")
        .chars()
        .map(|character| if character == '/' { ' ' } else { character })
        .collect();
    (title_key(&plain).replace('\'', ""), dropped)
}

/// Whether a bracket's text credits artists: it holds the word "feat",
/// "ft" or "featuring".
fn is_credit(text: &str) -> bool {
    text.split(|character: char| !character.is_alphanumeric())
        .any(|word| ["feat", "ft", "featuring"].contains(&word.to_lowercase().as_str()))
}

/// The shorter key is the longer or a whole-word start of it.
fn key_starts(short: &str, long: &str) -> bool {
    !short.is_empty()
        && long
            .strip_prefix(short)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// An entry's title and the name of the library track at its place the
/// same song: the shorter [`title_key`] is the longer or a whole-word start
/// of it, so "Song" agrees with "Song - 2011 Remaster" and "Go" does not
/// with "Gone".
pub(super) fn titles_agree(entry: &str, track: &str) -> bool {
    let (entry, track) = (title_key(entry), title_key(track));
    let (short, long) = if entry.len() <= track.len() {
        (entry, track)
    } else {
        (track, entry)
    };
    key_starts(&short, &long)
}

/// [`titles_agree`] by [`place_key`], for when nothing on the album agrees
/// strictly: a side whose credit was dropped is the shorter one only when
/// the keys are equal, so "Opener (feat. B)" does not agree with "Opener
/// (Acoustic)".
pub(super) fn titles_agree_at_place(entry: &str, track: &str) -> bool {
    let (entry, track) = (place_key(entry), place_key(track));
    let (short, long) = if entry.0.len() <= track.0.len() {
        (entry, track)
    } else {
        (track, entry)
    };
    !(short.1 && short.0 != long.0) && key_starts(&short.0, &long.0)
}

/// The library track each entry links to: the one at its disc and track
/// number whose title agrees, else one titled the same elsewhere on the
/// album, as another edition orders it, else the one at its place whose
/// title agrees past credits and symbols, else one elsewhere titled the
/// same past a remaster or bonus-track note. `candidates` are grouped by
/// entry, the preferred copy's tracks first.
pub(super) fn library_links(candidates: &[sql::LibraryCopyCandidate]) -> Vec<(String, String)> {
    candidates
        .chunk_by(|a, b| a.entry_id == b.entry_id)
        .filter_map(|copies| {
            let at_place = |agree: fn(&str, &str) -> bool| {
                copies.iter().find(|copy| {
                    (copy.entry_disc, copy.entry_track)
                        == (copy.track_disc, Some(copy.track_number))
                        && agree(&copy.entry_title, &copy.track_title)
                })
            };
            if let Some(copy) = at_place(titles_agree) {
                return Some((copy.entry_id.clone(), copy.track_id.clone()));
            }
            let entry_key = title_key(&copies.first()?.entry_title);
            let (mut same_title, mut same_bare_title) = (None, None);
            if !entry_key.is_empty() {
                let entry_bare = reissue_bare(&entry_key);
                for copy in copies {
                    let track_key = title_key(&copy.track_title);
                    if track_key == entry_key {
                        same_title = Some(copy);
                        break;
                    }
                    if same_bare_title.is_none() && reissue_bare(&track_key) == entry_bare {
                        same_bare_title = Some(copy);
                    }
                }
            }
            same_title
                .or_else(|| at_place(titles_agree_at_place))
                .or(same_bare_title)
                .map(|copy| (copy.entry_id.clone(), copy.track_id.clone()))
        })
        .collect()
}

/// A sync's source songs as `statement` reads them with `params`.
pub(super) fn source_songs(
    conn: &Connection,
    statement: droppedneedle_kernel::db::statement::Statement,
    params: impl rusqlite::Params,
) -> rusqlite::Result<Vec<OpenSourceSong>> {
    conn.prepare_cached(statement.text())?
        .query_map(params, |row| {
            let row = sql::OpenSourceSongColumns::read(row)?;
            Ok(OpenSourceSong {
                song_id: row.song_id,
                entry_id: row.entry_id,
                track_name: row.track_name,
                artist_name: row.artist_name,
                album_name: row.album_name,
                album_id: row.album_id,
                recording_mbid: row.recording_mbid,
                isrc: row.isrc,
                duration_ms: row.duration_ms,
                playable: row.playable,
                album: SourceAlbum {
                    source_id: row.album_source_id,
                    title: row.album_title,
                    artist: row.album_artist,
                    kind: row.album_kind,
                    tracks: row.album_tracks,
                },
                pick: row.album_pick,
                looks: row.looks,
            })
        })?
        .collect()
}

/// The caller's playlist's unlinked entries and their candidate library
/// tracks.
pub(super) fn library_copy_candidates(
    conn: &Connection,
    user_id: &str,
    playlist_id: &str,
) -> rusqlite::Result<Vec<sql::LibraryCopyCandidate>> {
    conn.prepare_cached(sql::LIBRARY_COPY_CANDIDATES.text())?
        .query_map(
            params![user_id, playlist_id],
            sql::LibraryCopyCandidate::read,
        )?
        .collect()
}

/// The caller's playlist's unlinked entries that name a recording, each
/// with the library track holding it on proof, when one does.
pub(super) fn library_copy_by_recording(
    conn: &Connection,
    user_id: &str,
    playlist_id: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare_cached(sql::LIBRARY_COPY_BY_RECORDING.text())?;
    let mut rows = stmt.query_map(
        params![user_id, playlist_id],
        sql::LibraryCopyByRecording::read,
    )?;
    let mut links = Vec::new();
    for row in &mut rows {
        let link = row?;
        if let Some(track_id) = link.track_id {
            links.push((link.entry_id, track_id));
        }
    }
    Ok(links)
}

/// One playlist row and its first entry covers, or None.
pub(super) fn one_playlist(
    conn: &Connection,
    statement: droppedneedle_kernel::db::statement::Statement,
    user_id: &str,
    playlist_id: &str,
) -> Result<Option<PlaylistRow>, DbError> {
    let Some(mut row) = conn
        .query_row(
            statement.text(),
            params![user_id, playlist_id],
            playlist_from_row,
        )
        .optional()?
    else {
        return Ok(None);
    };
    let mut cover_urls = Vec::new();
    for url in conn
        .prepare_cached(sql::PLAYLIST_COVERS.text())?
        .query_map(params![playlist_id, SUMMARY_COVER_COUNT], |row| {
            row.get::<_, String>(0)
        })?
    {
        if let Some(url) = entry_cover(&url?)
            && !cover_urls.contains(&url)
        {
            cover_urls.push(url);
        }
    }
    row.cover_urls = cover_urls;
    Ok(Some(row))
}

/// Fill each row's cover tiles from one read of the caller's readable
/// playlists' first entry covers.
pub(super) fn fill_covers<'a>(
    conn: &Connection,
    user_id: &str,
    rows: impl Iterator<Item = &'a mut PlaylistRow>,
) -> Result<(), DbError> {
    let mut by_playlist: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut stmt = conn.prepare_cached(sql::LIST_COVERS.text())?;
    let covers = stmt.query_map(params![user_id, SUMMARY_COVER_COUNT], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for cover in covers {
        let (id, url) = cover?;
        if let Some(url) = entry_cover(&url) {
            let entry = by_playlist.entry(id).or_default();
            if !entry.contains(&url) {
                entry.push(url);
            }
        }
    }
    for row in rows {
        if let Some(urls) = by_playlist.remove(&row.id) {
            row.cover_urls = urls;
        }
    }
    Ok(())
}

/// Whether `playlist_id` is `user_id`'s.
pub(super) fn owns(tx: &Transaction, playlist_id: &str, user_id: &str) -> rusqlite::Result<bool> {
    Ok(tx
        .query_row(
            sql::OWNED_GUARD.text(),
            params![playlist_id, user_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Bump `updated_at` of the user's playlist to `now`, milliseconds; false
/// when it is gone or not theirs.
pub(super) fn touch(
    tx: &Transaction,
    playlist_id: &str,
    user_id: &str,
    now: i64,
) -> rusqlite::Result<bool> {
    let changed = tx.execute(sql::TOUCH.text(), params![now, playlist_id, user_id])?;
    Ok(changed > 0)
}

/// Whether `user_id` may change the songs of playlist `playlist_id`: as
/// its owner (`Some(true)`), or also as an editor (`Some(false)`) unless
/// `owner_only`. `None` when the playlist is gone or they may not edit it.
pub(super) fn may_edit(
    tx: &Transaction,
    playlist_id: &str,
    user_id: &str,
    owner_only: bool,
) -> rusqlite::Result<Option<bool>> {
    if owner_only {
        return Ok(owns(tx, playlist_id, user_id)?.then_some(true));
    }
    tx.query_row(
        sql::EDIT_GUARD.text(),
        params![user_id, playlist_id],
        |row| Ok(row.get::<_, i64>(0)? != 0),
    )
    .optional()
}

/// Bump `updated_at` of a playlist the user may edit to `now`,
/// milliseconds; false when it is gone or they may not.
pub(super) fn touch_editable(
    tx: &Transaction,
    playlist_id: &str,
    user_id: &str,
    owner_only: bool,
    now: i64,
) -> rusqlite::Result<bool> {
    if may_edit(tx, playlist_id, user_id, owner_only)?.is_none() {
        return Ok(false);
    }
    tx.execute(sql::STAMP.text(), params![now, playlist_id])?;
    Ok(true)
}

/// Insert one empty playlist row made at `now`, milliseconds.
pub(in crate::collections) fn insert_playlist(
    tx: &Transaction,
    id: &str,
    name: &str,
    now: i64,
    source_ref: Option<&str>,
    owner_id: &str,
) -> rusqlite::Result<()> {
    tx.execute(
        sql::INSERT_PLAYLIST.text(),
        params![id, name, now, source_ref, owner_id],
    )?;
    Ok(())
}

/// Entry ids in position order.
pub(super) fn entry_order(tx: &Transaction, playlist_id: &str) -> rusqlite::Result<Vec<String>> {
    let mut stmt = tx.prepare_cached(sql::ENTRY_ORDER.text())?;
    let rows = stmt.query_map(params![playlist_id], |row| row.get::<_, String>(0))?;
    rows.collect()
}

/// Write `order` as the dense positions 0..n, in two passes so the unique
/// position index never sees a collision.
pub(super) fn write_order(tx: &Transaction, order: &[String]) -> rusqlite::Result<()> {
    let mut park = tx.prepare_cached(sql::SET_POSITION.text())?;
    for (index, id) in order.iter().enumerate() {
        park.execute(params![-(index as i64) - 1, id])?;
    }
    for (index, id) in order.iter().enumerate() {
        park.execute(params![index as i64, id])?;
    }
    Ok(())
}

/// Insert `entries` at `position` (clamped; None appends), renumber, and
/// put the albums of their library files in the owner's library. The
/// caller has checked the playlist is the user's.
pub(in crate::collections) fn insert_entries(
    tx: &Transaction,
    playlist_id: &str,
    position: Option<usize>,
    entries: &[NewEntry],
    now: i64,
) -> rusqlite::Result<Vec<String>> {
    let added = place_entries(tx, playlist_id, position, entries, now)?;
    hold_listed_albums(tx, playlist_id, &added, now)?;
    Ok(added)
}

/// [`insert_entries`] for songs the playlist takes from its source, keeping
/// which source song each entry is before their albums are held: that is
/// what a sync's approval covers.
pub(super) fn insert_source_entries(
    tx: &Transaction,
    playlist_id: &str,
    position: Option<usize>,
    songs: &[&SourceEntry],
    now: i64,
) -> rusqlite::Result<Vec<String>> {
    let entries: Vec<NewEntry> = songs.iter().map(|song| song.entry.clone()).collect();
    let added = place_entries(tx, playlist_id, position, &entries, now)?;
    for (song, entry_id) in songs.iter().zip(&added) {
        insert_source_song(tx, playlist_id, song, entry_id, now)?;
    }
    hold_listed_albums(tx, playlist_id, &added, now)?;
    Ok(added)
}

pub(super) fn replace_from_source_on(
    tx: &Transaction,
    user_id: &str,
    playlist_id: &str,
    songs: &[SourceEntry],
    now: i64,
) -> Result<Written<()>, DbError> {
    if !touch(tx, playlist_id, user_id, now)? {
        return Ok(Written::Missing);
    }
    tx.execute(sql::CLEAR_SOURCE_SONGS.text(), params![playlist_id])?;
    tx.execute(sql::CLEAR_ENTRIES.text(), params![playlist_id])?;
    let songs: Vec<&SourceEntry> = songs.iter().collect();
    insert_source_entries(tx, playlist_id, None, &songs, now)?;
    Ok(Written::Done(()))
}

/// Insert `entries` at `position` (clamped; None appends) and renumber.
/// The caller holds their albums once it has written all it knows of them.
pub(super) fn place_entries(
    tx: &Transaction,
    playlist_id: &str,
    position: Option<usize>,
    entries: &[NewEntry],
    now: i64,
) -> rusqlite::Result<Vec<String>> {
    let mut order = entry_order(tx, playlist_id)?;
    let at = position.unwrap_or(order.len()).min(order.len());
    let added = insert_parked(tx, playlist_id, order.len(), entries, now)?;
    order.splice(at..at, added.iter().cloned());
    write_order(tx, &order)?;
    Ok(added)
}

/// Insert `entries` parked past the `tail` dense positions, without
/// renumbering; the caller writes the order and holds their albums.
/// Returns the new ids.
fn insert_parked(
    tx: &Transaction,
    playlist_id: &str,
    tail: usize,
    entries: &[NewEntry],
    now: i64,
) -> rusqlite::Result<Vec<String>> {
    let tail = tail as i64;
    let mut stmt = tx.prepare_cached(sql::INSERT_ENTRY.text())?;
    let mut added = Vec::with_capacity(entries.len());
    for (offset, entry) in entries.iter().enumerate() {
        let id = uuid::Uuid::new_v4().to_string();
        // Parked past the tail; `write_order` renumbers below.
        stmt.execute(params![
            id,
            playlist_id,
            tail + offset as i64,
            entry.track_name,
            entry.artist_name,
            entry.album_name,
            entry.album_id,
            entry.artist_id,
            entry.track_source_id,
            entry.cover_url.as_deref().and_then(entry_cover),
            entry.source_type,
            encode_sources(entry.available_sources.as_ref()),
            entry.format,
            entry.track_number,
            entry.disc_number,
            entry
                .duration
                .map(|seconds| (seconds * 1000.0).round() as i64),
            now,
            entry.plex_rating_key,
            entry.library_file_id,
            entry.recording_mbid,
            entry.isrc,
        ])?;
        added.push(id);
    }
    Ok(added)
}

/// One place in a rewritten playlist: an entry kept as it is, or the new
/// entry at this index of the new list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    Kept(String),
    New(usize),
}

/// Where a rewrite puts each entry, and which entries it deletes. The
/// entries of `current` not in `served` (hidden from the app, or added
/// since it read the list) stay at their places. The served places, in
/// order, take `files`, the new list's library files: a served entry of
/// the same file is reused for its first place, one a source song names
/// first, then the earliest; any other file is a new entry. New songs past
/// the last served place follow it, or go at the end when there is none.
/// Served entries left unused are deleted.
fn merge_rewrite(
    current: &[sql::EntryFile],
    served: &HashSet<String>,
    files: &[Option<String>],
) -> (Vec<Place>, Vec<String>) {
    let served_entries: Vec<&sql::EntryFile> = current
        .iter()
        .filter(|entry| served.contains(&entry.id))
        .collect();
    let mut used = HashSet::new();
    let assigned: Vec<Place> = files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let reuse = file.as_ref().and_then(|file| {
                served_entries
                    .iter()
                    .filter(|entry| {
                        entry.library_file_id.as_ref() == Some(file) && !used.contains(&entry.id)
                    })
                    .min_by_key(|entry| !entry.has_source)
            });
            match reuse {
                Some(entry) => {
                    used.insert(entry.id.clone());
                    Place::Kept(entry.id.clone())
                }
                None => Place::New(index),
            }
        })
        .collect();
    let mut assigned = assigned.into_iter();
    let mut order = Vec::with_capacity(current.len() + files.len());
    let mut places_left = served_entries.len();
    for entry in current {
        if !served.contains(&entry.id) {
            order.push(Place::Kept(entry.id.clone()));
            continue;
        }
        places_left -= 1;
        if let Some(place) = assigned.next() {
            order.push(place);
        }
        if places_left == 0 {
            order.extend(assigned.by_ref());
        }
    }
    order.extend(assigned);
    let deleted = served_entries
        .iter()
        .filter(|entry| !used.contains(&entry.id))
        .map(|entry| entry.id.clone())
        .collect();
    (order, deleted)
}

/// Rewrite the served entries of `playlist_id` as `entries` (see
/// [`merge_rewrite`]), inside the caller's transaction. When `adder` edits
/// someone else's playlist, the new entries pass [`refuses_entries`] first;
/// false means they did not and nothing was written.
pub(super) fn rewrite_entries(
    tx: &Transaction,
    playlist_id: &str,
    served: &HashSet<String>,
    entries: &[NewEntry],
    adder: Option<&str>,
    now: i64,
) -> rusqlite::Result<bool> {
    let current = tx
        .prepare_cached(sql::ENTRY_FILES.text())?
        .query_map(params![playlist_id], sql::EntryFile::read)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let files: Vec<Option<String>> = entries
        .iter()
        .map(|entry| entry.library_file_id.clone())
        .collect();
    let (places, deleted) = merge_rewrite(&current, served, &files);
    let fresh: Vec<NewEntry> = places
        .iter()
        .filter_map(|place| match place {
            Place::New(index) => entries.get(*index).cloned(),
            Place::Kept(_) => None,
        })
        .collect();
    if let Some(adder) = adder
        && refuses_entries(tx, adder, &fresh, now)?
    {
        return Ok(false);
    }
    let added = insert_parked(tx, playlist_id, current.len(), &fresh, now)?;
    hold_listed_albums(tx, playlist_id, &added, now)?;
    let mut added = added.into_iter();
    {
        let mut stmt = tx.prepare_cached(sql::REMOVE_ENTRY.text())?;
        for id in &deleted {
            stmt.execute(params![playlist_id, id])?;
        }
    }
    let order: Vec<String> = places
        .into_iter()
        .filter_map(|place| match place {
            Place::Kept(id) => Some(id),
            Place::New(_) => added.next(),
        })
        .collect();
    write_order(tx, &order)?;
    Ok(true)
}
