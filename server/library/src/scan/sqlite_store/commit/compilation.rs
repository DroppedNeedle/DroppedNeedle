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

fn is_sentinel_album(folded: &str) -> bool {
    folded.is_empty() || matches!(folded, "unknown album" | "unknown")
}

/// DB-aware compilation pre-pass over the directories touched by `items`.
///
/// Combines already-indexed unlocked tracks in each `(root_id, grouping_directory)`
/// (skipping tracks with `membership_locked = 1` or on a `grouping_locked = 1`
/// album) with the incoming non-fenced items in the window.
pub(super) fn infer_compilation_directories(
    tx: &Connection,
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
        let mut locked_paths: HashSet<String> = HashSet::new();
        let mut entries: BTreeMap<String, DirectoryCompTrack> = BTreeMap::new();
        let mut handle_db_row = |row: crate::scan::sql::DirectoryTrackRow| {
            if grouping_directory(&row.relative_path) != dir {
                return;
            }
            if row.locked || row.album_grouping_locked {
                locked_paths.insert(row.relative_path);
                return;
            }
            let album = row.tag_album_title.as_deref().unwrap_or("").trim();
            let has_album_artist = row
                .tag_album_artist_name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty());
            let base = strip_featuring_boundary(&row.artist_name);
            let artist_key = artist_name_key(base);
            let release_mbid = row
                .embedded_release_mbid
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_ascii_lowercase);
            let release_group_mbid = row
                .embedded_release_group_mbid
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_ascii_lowercase);
            entries.insert(
                row.relative_path,
                DirectoryCompTrack {
                    album_folded: fold_text(album),
                    has_album_artist,
                    artist_key,
                    release_mbid,
                    release_group_mbid,
                },
            );
        };
        if dir == "." {
            let mut stmt = tx.prepare_cached(crate::scan::sql::DIRECTORY_TRACKS_ROOT.text())?;
            let mut rows = stmt.query(params![root_id])?;
            while let Some(row) = rows.next()? {
                handle_db_row(crate::scan::sql::DirectoryTrackRow::read(row)?);
            }
        } else {
            let start = format!("{dir}/");
            let end = format!("{dir}0");
            let mut stmt = tx.prepare_cached(crate::scan::sql::DIRECTORY_TRACKS_BELOW.text())?;
            let mut rows = stmt.query(params![root_id, start, end])?;
            while let Some(row) = rows.next()? {
                handle_db_row(crate::scan::sql::DirectoryTrackRow::read(row)?);
            }
        }
        for item in incoming {
            if locked_paths.contains(&item.relative_path) {
                continue;
            }
            let tag = &item.tags.tag;
            let album = tag.album.trim();
            let has_album_artist = tag
                .album_artist
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty());
            let base = strip_featuring_boundary(&tag.artist);
            let artist_key = artist_name_key(base);
            let release_mbid = tag
                .musicbrainz_release_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_ascii_lowercase);
            let release_group_mbid = tag
                .musicbrainz_release_group_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_ascii_lowercase);
            entries.insert(
                item.relative_path.clone(),
                DirectoryCompTrack {
                    album_folded: fold_text(album),
                    has_album_artist,
                    artist_key,
                    release_mbid,
                    release_group_mbid,
                },
            );
        }
        if directory_is_compilation(&entries, &unknown_key) {
            inferred.insert((root_id, dir));
        }
    }
    Ok(inferred)
}

pub(super) fn directory_is_compilation(
    entries: &BTreeMap<String, DirectoryCompTrack>,
    unknown_key: &str,
) -> bool {
    let total = entries.len();
    if total < 3 {
        return false;
    }
    let mut shared_album: Option<&str> = None;
    let mut release_mbid: Option<&str> = None;
    let mut release_group_mbid: Option<&str> = None;
    let mut artist_counts: HashMap<&str, usize> = HashMap::new();
    for entry in entries.values() {
        if entry.has_album_artist || is_sentinel_album(&entry.album_folded) {
            return false;
        }
        match shared_album {
            Some(album) if album != entry.album_folded => return false,
            None => shared_album = Some(&entry.album_folded),
            _ => {}
        }
        if let Some(mbid) = entry.release_mbid.as_deref() {
            match release_mbid {
                Some(seen) if seen != mbid => return false,
                None => release_mbid = Some(mbid),
                _ => {}
            }
        }
        if let Some(rg) = entry.release_group_mbid.as_deref() {
            match release_group_mbid {
                Some(seen) if seen != rg => return false,
                None => release_group_mbid = Some(rg),
                _ => {}
            }
        }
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
