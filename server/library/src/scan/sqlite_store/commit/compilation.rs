//! The compilation pre-pass over the folders a window touches.

use super::*;

#[derive(Clone)]
pub(super) struct DirectoryCompTrack {
    pub(super) album_folded: String,
    pub(super) has_album_artist: bool,
    pub(super) artist_key: String,
    pub(super) release_mbid: Option<String>,
    pub(super) release_group_mbid: Option<String>,
}

impl DirectoryCompTrack {
    /// A folder entry from one file's tag values, as a catalog row or a
    /// window item gives them.
    fn new(
        album: &str,
        album_artist: Option<&str>,
        artist: &str,
        release_mbid: Option<&str>,
        release_group_mbid: Option<&str>,
    ) -> Self {
        let id = |id: Option<&str>| {
            id.map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_ascii_lowercase)
        };
        Self {
            album_folded: fold_text(album.trim()),
            has_album_artist: album_artist.is_some_and(|name| !name.trim().is_empty()),
            artist_key: artist_name_key(strip_featuring_boundary(artist)),
            release_mbid: id(release_mbid),
            release_group_mbid: id(release_group_mbid),
        }
    }
}

fn is_sentinel_album(folded: &str) -> bool {
    folded.is_empty() || matches!(folded, "unknown album" | "unknown")
}

/// The compilation pre-pass over the folders the window's items group
/// under, read before the window's write.
///
/// The tracks that group under a folder `D` are the files directly in it
/// and the files directly in a disc folder of it (`D/CD1/x`). Indexed
/// tracks that are locked (`membership_locked`, or on a `grouping_locked`
/// album) are left out, and so are window items at their paths; fenced
/// items are left out too. The files directly in `D` are read by depth
/// first. When they and the window's items directly in `D` already rule a
/// compilation out, nothing more is read: entries added later never undo
/// that. Otherwise the paths one folder down are read from the index alone,
/// the disc folders among them are picked here ([`is_disc_directory`] has
/// no SQL form), and only those folders' files are read.
pub(super) fn infer_compilation_directories(
    conn: &Connection,
    items: &[CommitIndexedItem],
    fenced: &HashSet<(String, String)>,
) -> rusqlite::Result<HashSet<(String, String)>> {
    let mut by_dir: BTreeMap<(String, String), Vec<&CommitIndexedItem>> = BTreeMap::new();
    for item in items {
        if fenced.contains(&(item.root_id.clone(), item.relative_path.clone())) {
            continue;
        }
        let dir = grouping_directory(&item.relative_path);
        by_dir
            .entry((item.root_id.clone(), dir))
            .or_default()
            .push(item);
    }
    let mut inferred = HashSet::new();
    let unknown_key = artist_name_key(UNKNOWN_ARTIST);
    for ((root_id, dir), incoming) in by_dir {
        let mut locked: HashSet<String> = HashSet::new();
        let mut entries: BTreeMap<String, DirectoryCompTrack> = BTreeMap::new();
        // A file directly in `D` sits at `D`'s segment count in slashes.
        let (prefix, depth) = if dir == "." {
            (String::new(), 0)
        } else {
            (format!("{dir}/"), dir.matches('/').count() as i64 + 1)
        };
        if dir == "." {
            weigh_rows(
                conn,
                crate::scan::sql::ROOT_FILES.text(),
                params![root_id, depth],
                &dir,
                &mut entries,
                &mut locked,
            )?;
        } else {
            weigh_rows(
                conn,
                crate::scan::sql::FOLDER_FILES.text(),
                params![root_id, depth, prefix, format!("{dir}0")],
                &dir,
                &mut entries,
                &mut locked,
            )?;
        }
        let (direct, in_discs): (Vec<_>, Vec<_>) = incoming.into_iter().partition(|item| {
            item.relative_path
                .strip_prefix(&prefix)
                .is_some_and(|rest| !rest.contains('/'))
        });
        weigh_items(&direct, &mut entries, &locked);
        if rules_out(&entries) {
            continue;
        }
        let mut discs: BTreeSet<String> = BTreeSet::new();
        let mut statement = conn.prepare_cached(if dir == "." {
            crate::scan::sql::ROOT_PATHS.text()
        } else {
            crate::scan::sql::FOLDER_PATHS.text()
        })?;
        let mut rows = if dir == "." {
            statement.query(params![root_id, depth + 1])?
        } else {
            statement.query(params![root_id, depth + 1, prefix, format!("{dir}0")])?
        };
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            if let Some((folder, _)) = path
                .strip_prefix(&prefix)
                .and_then(|rest| rest.split_once('/'))
                && is_disc_directory(folder)
            {
                discs.insert(folder.to_owned());
            }
        }
        for disc in discs {
            weigh_rows(
                conn,
                crate::scan::sql::FOLDER_FILES.text(),
                params![
                    root_id,
                    depth + 1,
                    format!("{prefix}{disc}/"),
                    format!("{prefix}{disc}0")
                ],
                &dir,
                &mut entries,
                &mut locked,
            )?;
        }
        weigh_items(&in_discs, &mut entries, &locked);
        if directory_is_compilation(&entries, &unknown_key) {
            inferred.insert((root_id, dir));
        }
    }
    Ok(inferred)
}

/// Weigh the indexed tracks one statement reads that group under `dir`:
/// a locked one only marks its path.
fn weigh_rows(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    dir: &str,
    entries: &mut BTreeMap<String, DirectoryCompTrack>,
    locked: &mut HashSet<String>,
) -> rusqlite::Result<()> {
    let mut statement = conn.prepare_cached(sql)?;
    let mut rows = statement.query(params)?;
    while let Some(row) = rows.next()? {
        let row = crate::scan::sql::DirectoryTrackRow::read(row)?;
        if grouping_directory(&row.relative_path) != dir {
            continue;
        }
        if row.locked || row.album_grouping_locked {
            locked.insert(row.relative_path);
            continue;
        }
        let entry = DirectoryCompTrack::new(
            row.tag_album_title.as_deref().unwrap_or(""),
            row.tag_album_artist_name.as_deref(),
            &row.artist_name,
            row.embedded_release_mbid.as_deref(),
            row.embedded_release_group_mbid.as_deref(),
        );
        entries.insert(row.relative_path, entry);
    }
    Ok(())
}

/// Weigh the window's items over the catalog's rows, past locked paths.
fn weigh_items(
    items: &[&CommitIndexedItem],
    entries: &mut BTreeMap<String, DirectoryCompTrack>,
    locked: &HashSet<String>,
) {
    for item in items {
        if locked.contains(&item.relative_path) {
            continue;
        }
        let tag = &item.tags.tag;
        entries.insert(
            item.relative_path.clone(),
            DirectoryCompTrack::new(
                &tag.album,
                tag.album_artist.as_deref(),
                &tag.artist,
                tag.musicbrainz_release_id.as_deref(),
                tag.musicbrainz_release_group_id.as_deref(),
            ),
        );
    }
}

/// Whether `entries` already rule a compilation out: one has an album
/// artist or a placeholder album, or two name different albums, releases
/// or release groups. More entries never undo it.
pub(super) fn rules_out(entries: &BTreeMap<String, DirectoryCompTrack>) -> bool {
    let mut shared_album: Option<&str> = None;
    let mut release_mbid: Option<&str> = None;
    let mut release_group_mbid: Option<&str> = None;
    for entry in entries.values() {
        if entry.has_album_artist || is_sentinel_album(&entry.album_folded) {
            return true;
        }
        match shared_album {
            Some(album) if album != entry.album_folded => return true,
            None => shared_album = Some(&entry.album_folded),
            _ => {}
        }
        if let Some(mbid) = entry.release_mbid.as_deref() {
            match release_mbid {
                Some(seen) if seen != mbid => return true,
                None => release_mbid = Some(mbid),
                _ => {}
            }
        }
        if let Some(rg) = entry.release_group_mbid.as_deref() {
            match release_group_mbid {
                Some(seen) if seen != rg => return true,
                None => release_group_mbid = Some(rg),
                _ => {}
            }
        }
    }
    false
}

pub(super) fn directory_is_compilation(
    entries: &BTreeMap<String, DirectoryCompTrack>,
    unknown_key: &str,
) -> bool {
    let total = entries.len();
    if total < 3 || rules_out(entries) {
        return false;
    }
    let mut artist_counts: HashMap<&str, usize> = HashMap::new();
    for entry in entries.values() {
        if !entry.artist_key.is_empty() && entry.artist_key != unknown_key {
            *artist_counts.entry(entry.artist_key.as_str()).or_insert(0) += 1;
        }
    }
    if artist_counts.len() < 3 {
        return false;
    }
    let max_count = artist_counts.values().copied().max().unwrap_or(0);
    max_count * 5 <= total * 3
}
