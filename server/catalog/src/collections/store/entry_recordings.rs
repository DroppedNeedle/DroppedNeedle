//! Entry-level ISRC reads and resolved `recording_mbid` write-backs on
//! `catalog_playlist_tracks`. Kept outside `playlists.rs` to avoid growing
//! that module.

use std::collections::HashMap;

use rusqlite::params;

use crate::collections::db::{CollectionsDb, StoreError};
use crate::collections::sql;

/// Read every non-null ISRC stored on `playlist_id`'s entries, keyed by
/// entry id.
pub async fn entry_isrcs(
    db: &CollectionsDb,
    playlist_id: &str,
) -> Result<HashMap<String, String>, StoreError> {
    let playlist_id = playlist_id.to_owned();
    db.read("playlists.entry_isrcs", move |conn| {
        let mut stmt = conn.prepare_cached(sql::ENTRY_ISRCS.text())?;
        let mut rows = stmt.query(params![playlist_id])?;
        let mut by_entry = HashMap::new();
        while let Some(row) = rows.next()? {
            let entry_id: String = row.get(0)?;
            let isrc: String = row.get(1)?;
            let trimmed = isrc.trim();
            if !trimmed.is_empty() {
                by_entry.insert(entry_id, trimmed.to_owned());
            }
        }
        Ok(by_entry)
    })
    .await
}

/// Write resolved `recording_mbid`s back onto `playlist_id`'s entries.
/// Each tuple is `(entry_id, group_mbid_lower, recording_mbid_lower)`.
/// Every write is guarded by `recording_mbid IS NULL`, `library_file_id IS NULL`,
/// `lower(album_id) = group`, and `source_type = ''`. Stamps `catalog_playlists.updated_at`
/// when at least one row changes.
pub async fn set_entries_recordings(
    db: &CollectionsDb,
    playlist_id: &str,
    entries: Vec<(String, String, String)>,
) -> Result<usize, StoreError> {
    if entries.is_empty() {
        return Ok(0);
    }
    let playlist_id = playlist_id.to_owned();
    let now_ms = db.now_ms();
    db.write("playlists.set_entries_recordings", move |tx| {
        let mut changed = 0_usize;
        {
            let mut stmt = tx.prepare_cached(sql::SET_ENTRY_RECORDING.text())?;
            for (entry_id, group, recording) in entries {
                let group = group.trim().to_ascii_lowercase();
                let recording = recording.trim().to_ascii_lowercase();
                changed += stmt.execute(params![playlist_id, entry_id, recording, group])?;
            }
        }
        if changed > 0 {
            tx.execute(sql::STAMP.text(), params![now_ms, playlist_id])?;
        }
        Ok(changed)
    })
    .await
}
