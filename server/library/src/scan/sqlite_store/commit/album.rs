//! The album a file goes on, its row and credits, and the album names a
//! stored track row carries.

use super::*;

/// How one file names its album.
pub(super) struct AlbumNames<'a> {
    pub(super) release_mbid: Option<&'a str>,
    /// Both the album title and the album artist came from tags.
    pub(super) from_tags: bool,
    pub(super) directory: &'a str,
    pub(super) title_folded: String,
    pub(super) artist_folded: String,
}

impl AlbumNames<'_> {
    /// The album's persistent key (see [`album_grouping_key`]).
    pub(super) fn key(&self) -> String {
        album_grouping_key(
            self.release_mbid,
            self.from_tags,
            self.directory,
            &self.title_folded,
            &self.artist_folded,
        )
    }

    fn name_key(&self) -> String {
        album_name_key(
            self.from_tags,
            self.directory,
            &self.title_folded,
            &self.artist_folded,
        )
    }
}

/// Where a track's group lives: its root and grouping directory. Without
/// a run (an import adding files), nothing counts as walked this run.
pub(super) struct Place<'a> {
    run_id: Option<&'a str>,
    root_id: &'a str,
    directory: &'a str,
    /// For a file named by its tags or release id, the [`album_folder`]
    /// an album's tracks are compared against, so a disc folder with a
    /// subtitle sits in its album's folder; `None` compares grouping
    /// directories.
    folder: Option<&'a str>,
}

impl<'a> Place<'a> {
    pub(super) fn new(
        run_id: Option<&'a str>,
        root_id: &'a str,
        directory: &'a str,
        names: &AlbumNames<'_>,
        folder: &'a str,
    ) -> Self {
        let by_tags = names.from_tags || names.release_mbid.is_some();
        Self {
            run_id,
            root_id,
            directory,
            folder: by_tags.then_some(folder),
        }
    }

    /// Whether a track at `relative_path` in this root sits in this place.
    fn holds(&self, relative_path: &str) -> bool {
        match self.folder {
            Some(folder) => album_folder(relative_path) == folder,
            None => grouping_directory(relative_path) == self.directory,
        }
    }
}

/// Where an album's tracks are, seen from one folder.
#[derive(Default)]
struct Presence {
    /// Some present tracks are in this folder.
    here: bool,
    /// Some present tracks are in this grouping directory itself, not only
    /// in a disc folder the place's folder takes in.
    strict: bool,
    /// Some present tracks are anywhere else.
    elsewhere: bool,
    /// Some tracks this run found gone (not ones missing since earlier).
    gone_this_run: bool,
}

fn album_presence(
    tx: &Connection,
    place: &Place<'_>,
    album_id: &str,
) -> rusqlite::Result<Presence> {
    let mut stmt = tx.prepare_cached(crate::scan::sql::ALBUM_PRESENCE.text())?;
    let mut rows = stmt.query(params![place.run_id, album_id])?;
    let mut presence = Presence::default();
    while let Some(row) = rows.next()? {
        let row = crate::scan::sql::AlbumPresenceRow::read(row)?;
        if !row.present {
            presence.gone_this_run = true;
        } else if row.root_id == place.root_id
            && grouping_directory(&row.relative_path) == place.directory
        {
            presence.here = true;
            presence.strict = true;
        } else if row.root_id == place.root_id && place.holds(&row.relative_path) {
            presence.here = true;
        } else {
            presence.elsewhere = true;
        }
    }
    Ok(presence)
}

/// The album a track files under. Copies of one album in different
/// folders stay different albums (duplicate resolution depends on it),
/// so the persistent key only carries an album along when it moved or
/// was retagged:
///
/// 1. the album the track was in, while it still answers to the key and
///    has no present tracks outside this folder;
/// 2. an album with the key that already has present tracks in this
///    folder (for tagged names, also a same-named album where only some
///    files carry the release MBID, so a partly tagged album stays
///    whole);
/// 3. an album with the key that has no present tracks anywhere and
///    whose files this run found gone, so they moved here (the oldest
///    first);
/// 4. else a new album.
///
/// A track whose grouping came from an earlier DroppedNeedle version
/// (`legacy`: v2 grouped it, and v3 has not moved it since) first stays in
/// the album it was in while the file still names that album, wherever the
/// album's other tracks sit. Album ids must not change under the people
/// using them.
///
/// `earlier` are the names the file had under the earlier rule for a file
/// with no album artist tag (its own artist as the album artist). They
/// keep a v2 pin and, before a new album is made, find an album filed that
/// way where step 2 or 3 would. The answer says whether they did, so the
/// caller writes the file under them.
pub(super) fn resolve_album(
    tx: &Connection,
    names: &AlbumNames<'_>,
    place: &Place<'_>,
    previous: Option<&str>,
    legacy: bool,
    earlier: &[AlbumNames<'_>],
) -> rusqlite::Result<(String, Option<usize>)> {
    if legacy && let Some(previous) = previous {
        let named: bool = tx
            .prepare_cached(crate::scan::sql::PINNED_ALBUM_STILL_FITS.text())?
            .query_row(
                params![previous, names.title_folded, names.artist_folded],
                |row| row.get(0),
            )?;
        if named {
            return Ok((previous.to_owned(), None));
        }
        for (index, tried) in earlier.iter().enumerate() {
            let named: bool = tx
                .prepare_cached(crate::scan::sql::PINNED_ALBUM_STILL_FITS.text())?
                .query_row(
                    params![previous, tried.title_folded, tried.artist_folded],
                    |row| row.get(0),
                )?;
            if named {
                return Ok((previous.to_owned(), Some(index)));
            }
        }
    }
    let key = names.key();
    if let Some(previous) = previous {
        let same: bool = tx
            .prepare_cached(crate::scan::sql::ALBUM_HAS_GROUPING_KEY.text())?
            .query_row(params![previous, key], |row| row.get(0))?;
        if same && !album_presence(tx, place, previous)?.elsewhere {
            return Ok((previous.to_owned(), None));
        }
    }
    if let Some(id) = grouping_candidate(tx, names, place)? {
        return Ok((id, None));
    }
    for (index, candidate) in earlier.iter().enumerate() {
        if let Some(id) = grouping_candidate(tx, candidate, place)? {
            return Ok((id, Some(index)));
        }
    }
    for seed in [
        format!("album:{key}"),
        format!("album:{key}:{}:{}", place.root_id, place.directory),
    ] {
        let stable = stable_id(&seed);
        let taken: bool = tx
            .prepare_cached(crate::scan::sql::ALBUM_EXISTS.text())?
            .query_row(params![stable], |row| row.get(0))?;
        if !taken {
            return Ok((stable, None));
        }
    }
    Ok((uuid::Uuid::new_v4().to_string(), None))
}

/// Steps 2 and 3 of [`resolve_album`]: an album with the names' key here,
/// else one this run emptied.
fn grouping_candidate(
    tx: &Connection,
    names: &AlbumNames<'_>,
    place: &Place<'_>,
) -> rusqlite::Result<Option<String>> {
    let key = names.key();
    // Tagged names: with an MBID, a same-named album nobody tagged yet;
    // without one, a same-named album known by its MBID. Same folder only.
    let same_folder_only = names.from_tags.then(|| {
        if names.release_mbid.is_some() {
            names.name_key()
        } else {
            "mbid:".to_owned()
        }
    });
    let candidates: Vec<(String, bool)> = {
        let mut stmt = tx.prepare_cached(crate::scan::sql::ALBUMS_FOR_GROUPING.text())?;
        stmt.query_map(
            params![
                key,
                same_folder_only,
                names.title_folded,
                names.artist_folded
            ],
            |row| {
                let row = crate::scan::sql::GroupingCandidate::read(row)?;
                Ok((row.id, row.exact))
            },
        )?
        .collect::<rusqlite::Result<_>>()?
    };
    // An album with tracks in this very directory wins over one that is
    // here only through a disc folder, so a split made earlier stays split.
    let mut folded: Option<String> = None;
    let mut takeover: Option<String> = None;
    for (id, exact) in candidates {
        let presence = album_presence(tx, place, &id)?;
        if presence.strict {
            return Ok(Some(id));
        }
        if presence.here {
            folded.get_or_insert(id);
            continue;
        }
        // An album missing since an earlier run may be a different
        // release that happens to share the names; only one this run
        // emptied is taken over.
        if exact && !presence.elsewhere && presence.gone_this_run && takeover.is_none() {
            takeover = Some(id);
        }
    }
    Ok(folded.or(takeover))
}

/// The album facts one file gives, beyond its credits.
pub(super) struct AlbumRow<'a> {
    pub(super) grouping_key: &'a str,
    pub(super) album_title: &'a str,
    pub(super) album_artist: &'a str,
    pub(super) raw_album: &'a str,
    pub(super) year: Option<i32>,
    pub(super) now: f64,
}

/// Which side of a file's credits [`credit_rows`] reads.
#[derive(Clone, Copy)]
pub(super) enum CreditSide {
    Album,
    Track,
}

/// Each credit of an album or a track as its artist links read it: the
/// position, the artist row, the name it is credited as and the id its
/// file holds. When they change, the album's artist links are worked out
/// again ([`mark_stale`]): its proofs name the rows the credits pointed at
/// and rest on those names and ids.
pub(super) type CreditRow = (i64, String, Option<String>, Option<String>);

pub(super) fn credit_rows(
    tx: &Connection,
    side: CreditSide,
    subject: &str,
) -> rusqlite::Result<Vec<CreditRow>> {
    let sql = match side {
        CreditSide::Album => crate::scan::sql::ALBUM_CREDIT_ROWS.text(),
        CreditSide::Track => crate::scan::sql::TRACK_CREDIT_ROWS.text(),
    };
    tx.prepare_cached(sql)?
        .query_map(params![subject], |row| {
            let row = crate::scan::sql::CreditRead::read(row)?;
            Ok((
                row.position,
                row.local_artist_id,
                row.credited_name,
                row.artist_mbid,
            ))
        })?
        .collect()
}

/// The credits of a subject that moved to another artist row, as pairs of
/// (index in `before`, index in `after`). A row credited on both sides is
/// unchanged and is never a move's source or target, so a reorder records
/// nothing. The removed and added credits left pair one to one by folded
/// credited name, where that name is credited once on each side; then by
/// position. A removed credit still unpaired moved to every added credit
/// still unpaired, and with none left it was dropped, which is no move.
pub(super) fn credit_moves(before: &[CreditRow], after: &[CreditRow]) -> Vec<(usize, usize)> {
    let credited = |rows: &[CreditRow], id: &str| rows.iter().any(|row| row.1 == id);
    let mut removed: Vec<usize> = (0..before.len())
        .filter(|&index| !credited(after, &before[index].1))
        .collect();
    let mut added: Vec<usize> = (0..after.len())
        .filter(|&index| !credited(before, &after[index].1))
        .collect();
    let mut moves = Vec::new();

    let name = |row: &CreditRow| {
        row.2
            .as_deref()
            .map(fold_text)
            .filter(|folded| !folded.is_empty())
    };
    let once = |rows: &[CreditRow], left: &[usize], folded: &str| {
        left.iter()
            .filter(|&&index| name(&rows[index]).as_deref() == Some(folded))
            .count()
            == 1
    };
    let by_name: Vec<(usize, usize)> = removed
        .iter()
        .filter_map(|&from| {
            let folded = name(&before[from])?;
            if !once(before, &removed, &folded) || !once(after, &added, &folded) {
                return None;
            }
            let to = added
                .iter()
                .copied()
                .find(|&to| name(&after[to]).as_deref() == Some(folded.as_str()))?;
            Some((from, to))
        })
        .collect();
    for (from, to) in by_name {
        removed.retain(|&index| index != from);
        added.retain(|&index| index != to);
        moves.push((from, to));
    }

    removed.retain(|&from| {
        let Some(slot) = added.iter().position(|&to| after[to].0 == before[from].0) else {
            return true;
        };
        moves.push((from, added.remove(slot)));
        false
    });

    for &from in &removed {
        moves.extend(added.iter().map(|&to| (from, to)));
    }
    moves
}

/// Record each credit of `subject` that moved to another artist row
/// ([`credit_moves`], [`record_move`]). A move involves an id when the
/// file held one before or after, or a proof sat at the old credit.
pub(super) fn record_moves(
    tx: &Connection,
    side: CreditSide,
    subject: &str,
    before: &[CreditRow],
    after: &[CreditRow],
    now: f64,
) -> rusqlite::Result<()> {
    let kind = match side {
        CreditSide::Album => "album",
        CreditSide::Track => "track",
    };
    for (from, to) in credit_moves(before, after) {
        let (position, from, _, from_mbid) = &before[from];
        let (_, to, _, to_mbid) = &after[to];
        let with_id = from_mbid.is_some()
            || to_mbid.is_some()
            || tx
                .prepare_cached(crate::scan::sql::RECORD_MOVES.text())?
                .query_row(params![kind, subject, position, from], |row| row.get(0))?;
        record_move(tx, from, to, with_id, now)?;
    }
    Ok(())
}

/// Insert or refresh the album row and its artist credits from one file.
pub(super) fn write_album(
    tx: &Connection,
    album_id: &str,
    item: &CommitIndexedItem,
    album_credits: &[Credit],
    album_artist_ids: &[String],
    row: &AlbumRow<'_>,
) -> rusqlite::Result<()> {
    let tag = &item.tags.tag;
    let (grouping_key, album_title, album_artist, raw_album, year, now) = (
        row.grouping_key,
        row.album_title,
        row.album_artist,
        row.raw_album,
        row.year,
        row.now,
    );
    let primary_artist = album_artist_ids
        .first()
        .cloned()
        .unwrap_or_else(|| UNKNOWN_ARTIST_ID.to_owned());
    tx.prepare_cached(crate::scan::sql::WRITE_ALBUM_ROW.text())?
        .execute(params![
            album_id,
            item.root_id,
            grouping_key,
            album_title,
            fold_text(album_title),
            album_artist,
            fold_text(album_artist),
            raw_album,
            tag.album_artist.as_deref().unwrap_or("").trim(),
            primary_artist,
            tag.album_artist_sort,
            year,
            tag.original_release_date,
            tag.genre,
            tag.compilation,
            crate::clock::ms(now),
        ])?;
    let rows_before = credit_rows(tx, CreditSide::Album, album_id)?;
    let mut album_artist_rows = tx.prepare_cached(crate::scan::sql::WRITE_ALBUM_CREDIT.text())?;
    let mut written = 0i64;
    for (position, (credit, id)) in album_credits.iter().zip(album_artist_ids).enumerate() {
        album_artist_rows.execute(params![
            album_id,
            position as i64,
            id,
            credit.credited_name,
            credit.join_phrase,
            credit.mbid,
        ])?;
        written += 1;
    }
    tx.prepare_cached(crate::scan::sql::DROP_ALBUM_CREDITS_FROM.text())?
        .execute(params![album_id, written])?;
    let rows_after = credit_rows(tx, CreditSide::Album, album_id)?;
    if rows_after != rows_before {
        mark_stale(tx, album_id)?;
        record_moves(
            tx,
            CreditSide::Album,
            album_id,
            &rows_before,
            &rows_after,
            now,
        )?;
    }

    Ok(())
}

/// The album names a track row carries. A scan keeps them current on
/// every read, a locked row's included, so they give the key the file's
/// tags give now.
struct StoredAlbumTags {
    album_id: String,
    root_id: String,
    relative_path: String,
    release_mbid: Option<String>,
    album_title: String,
    album_artist: String,
    from_tags: bool,
    album_artist_sort: Option<String>,
    year: Option<i64>,
    genre: Option<String>,
    is_compilation: i64,
}

impl StoredAlbumTags {
    fn names<'a>(&'a self, directory: &'a str) -> AlbumNames<'a> {
        AlbumNames {
            release_mbid: self
                .release_mbid
                .as_deref()
                .map(str::trim)
                .filter(|mbid| !mbid.is_empty()),
            from_tags: self.from_tags,
            directory,
            title_folded: fold_text(&self.album_title),
            artist_folded: fold_text(&self.album_artist),
        }
    }
}

fn stored_album_tags(tx: &Connection, track_id: &str) -> rusqlite::Result<Option<StoredAlbumTags>> {
    tx.prepare_cached(crate::scan::sql::TRACK_ALBUM_TAGS.text())?
        .query_row(params![track_id, UNKNOWN_ARTIST], |row| {
            let row = crate::scan::sql::TrackAlbumTags::read(row)?;
            Ok(StoredAlbumTags {
                album_id: row.local_album_id,
                root_id: row.root_id,
                relative_path: row.relative_path,
                release_mbid: row.embedded_release_mbid,
                album_title: row.album_title,
                album_artist: row.album_artist,
                from_tags: row.from_tags,
                album_artist_sort: row.album_artist_sort,
                year: row.year,
                genre: row.genre,
                is_compilation: row.is_compilation,
            })
        })
        .optional()
}

/// The grouping key a stored track's names give ([`AlbumNames::key`]);
/// `None` for an unknown track.
pub(super) fn stored_key(tx: &Connection, track_id: &str) -> rusqlite::Result<Option<String>> {
    Ok(stored_album_tags(tx, track_id)?.map(|stored| {
        let directory = grouping_directory(&stored.relative_path);
        stored.names(&directory).key()
    }))
}

/// Where a scan would file a stored track if no manual grouping held it,
/// read from the names the catalog row already carries. Used to reset a
/// manual grouping. Returns the album id and whether that album was
/// created here; `None` for an unknown track.
///
/// The album is found the way a scan finds it ([`resolve_album`]). When no
/// live album fits, an album with the track's key that a manual change
/// retired into the track's current album comes back (so a split followed
/// by a reset restores the original album id); otherwise a new album row
/// is made from the track's names, which the next scan refreshes.
pub(crate) fn automatic_album_for(
    tx: &Connection,
    track_id: &str,
    now: f64,
) -> rusqlite::Result<Option<(String, bool)>> {
    let Some(stored) = stored_album_tags(tx, track_id)? else {
        return Ok(None);
    };
    let directory = grouping_directory(&stored.relative_path);
    let names = stored.names(&directory);
    let folder = album_folder(&stored.relative_path);
    let place = Place::new(None, &stored.root_id, &directory, &names, &folder);
    let (album_id, _) = resolve_album(tx, &names, &place, Some(&stored.album_id), false, &[])?;
    let exists: bool = tx
        .prepare_cached(crate::scan::sql::ALBUM_EXISTS.text())?
        .query_row(params![album_id], |row| row.get(0))?;
    if exists {
        return Ok(Some((album_id, false)));
    }
    let key = names.key();
    let retired: Option<String> = tx
        .query_row(
            crate::scan::sql::RETIRED_ALBUM_WITH_KEY.text(),
            params![key, stored.album_id],
            |row| row.get(0),
        )
        .optional()?;
    // No artist id: the stored one is only the file's first album artist
    // id, which for a joined credit names one artist of it. The next scan
    // writes the ids the file holds.
    let credit = Credit {
        name: stored.album_artist.clone(),
        sort_name: stored.album_artist_sort.clone(),
        credited_name: stored.album_artist.clone(),
        join_phrase: String::new(),
        mbid: None,
    };
    if let Some(revived) = retired {
        // Retirement clears local_album_artists; re-seed credit 0 on revival
        // from the album's existing album_artist_id (kept live by artist merges)
        // before REVIVE_ALBUM so trg_artist_counts_album_update refreshes it
        // and multi-artist albums never mint a phantom combined artist row.
        if credit_rows(tx, CreditSide::Album, &revived)?.is_empty() {
            let existing_artist_id = tx
                .prepare_cached(crate::scan::sql::READ_ALBUM_FOR_PUBLISH_SYNC.text())?
                .query_row(
                    params![revived],
                    crate::scan::sql::AlbumPublishSyncRow::read,
                )
                .optional()?
                .and_then(|row| row.album_artist_id);
            let artist_id = match existing_artist_id {
                Some(id) => id,
                None => album_artist_row(tx, track_id, &credit, now)?,
            };
            tx.execute(
                crate::scan::sql::ADD_AUTOMATIC_ALBUM_CREDIT.text(),
                params![revived, artist_id, stored.album_artist],
            )?;
        }
        tx.execute(
            crate::scan::sql::REVIVE_ALBUM.text(),
            params![revived, crate::clock::ms(now)],
        )?;
        tx.execute(
            crate::scan::sql::DROP_MERGED_ALBUM_ALIAS.text(),
            params![revived],
        )?;
        return Ok(Some((revived, false)));
    }
    let artist_id = album_artist_row(tx, track_id, &credit, now)?;
    tx.execute(
        crate::scan::sql::ADD_AUTOMATIC_ALBUM.text(),
        params![
            album_id,
            stored.root_id,
            key,
            stored.album_title,
            fold_text(&stored.album_title),
            stored.album_artist,
            fold_text(&stored.album_artist),
            artist_id,
            stored.album_artist_sort,
            stored.year,
            stored.genre,
            stored.is_compilation,
            crate::clock::ms(now),
        ],
    )?;
    tx.execute(
        crate::scan::sql::ADD_AUTOMATIC_ALBUM_CREDIT.text(),
        params![album_id, artist_id, stored.album_artist],
    )?;
    Ok(Some((album_id, true)))
}

/// The row a reset album's credit, which carries no id, lands on, as a
/// scan of the track's file would key it ([`artists::resolve`]): the row
/// of a credit of the track holding an id under the same name key, else
/// the name row.
fn album_artist_row(
    tx: &Connection,
    track_id: &str,
    credit: &Credit,
    now: f64,
) -> rusqlite::Result<String> {
    let key = artist_name_key(&credit.name);
    let shared = tx
        .prepare_cached(crate::scan::sql::ALBUM_ARTIST_ROW.text())?
        .query_map(params![track_id], |row| {
            let row = crate::scan::sql::AlbumArtistRow::read(row)?;
            Ok((row.local_artist_id, row.artist_mbid, row.credited_name))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .find(|(_, mbid, name)| !placeholder(mbid) && artist_name_key(name) == key);
    match shared {
        Some((row, _, _)) => Ok(row),
        None => upsert_artist(tx, credit, now),
    }
}
