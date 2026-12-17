//! A track's other copies: the playable tracks the library holds as the
//! same verified recording, and which of an album's tracks have one to
//! find.
//!
//! "Verified" is the strict rule `library_track_recordings` keeps (an
//! accepted MusicBrainz album, the file placed on that release, never file
//! tags). These reads join that map by key and never recompute the rule.

pub(crate) mod sql;

use rusqlite::types::Value;

use super::LibraryDeps;
use super::models::{TrackCopies, TrackCopy};
use super::services::{LibraryFailure, track_views};
use super::store::{LocalCatalog, rows};
use super::stores::StoreError;
use super::view::LibraryView;

impl LocalCatalog {
    /// The playable copies of the recording live track `track_id` is
    /// verified as, this copy first (empty when it is not verified), and
    /// whether `user_id` shares ratings across them. One connection for
    /// both: the sharing read is one key probe, cheaper than a second
    /// trip to the pool.
    async fn track_copies(
        &self,
        user_id: &str,
        track_id: &str,
    ) -> Result<(Vec<sql::CopyRow>, bool), StoreError> {
        let values = vec![Value::Text(track_id.to_owned())];
        let user = user_id.to_owned();
        self.read("library.tracks.copies", move |conn| {
            let copies = rows(conn, sql::TRACK_COPIES.text(), &values, sql::CopyRow::read)?;
            let sharing = conn
                .prepare_cached(sql::USER_SHARING.text())?
                .query_row([&user], |row| row.get(0))?;
            Ok((copies, sharing))
        })
        .await
    }

    /// The tracks of album `album_id` whose recording is verified.
    pub(crate) async fn verified_tracks(&self, album_id: &str) -> Result<Vec<String>, StoreError> {
        let values = vec![Value::Text(album_id.to_owned())];
        self.read("library.albums.verified", move |conn| {
            rows(conn, sql::ALBUM_VERIFIED_TRACKS.text(), &values, |row| {
                row.get(0)
            })
        })
        .await
    }
}

/// The copies of the recording the track `id` names now (over an alias)
/// is verified as. Unknown and unplayable tracks are 404; an unverified one
/// answers no recording and no copies.
pub async fn track_copies(
    deps: &LibraryDeps,
    view: &LibraryView,
    id: &str,
) -> Result<TrackCopies, LibraryFailure> {
    let track = deps
        .catalog
        .get_track(id)
        .await?
        .ok_or(LibraryFailure::NotFound)?;
    let (found, sharing) = deps.catalog.track_copies(view.user_id(), &track.id).await?;
    let Some(recording_mbid) = found.first().map(|copy| copy.recording_mbid.clone()) else {
        return Ok(TrackCopies {
            recording_mbid: None,
            copies: Vec::new(),
            sharing,
        });
    };
    let ids: Vec<String> = found.iter().map(|copy| copy.track_id.clone()).collect();
    let mut records = deps.catalog.tracks_for_ids(&ids).await?;
    let (records, this_copy): (Vec<_>, Vec<_>) = found
        .iter()
        .filter_map(|copy| Some((records.remove(&copy.track_id)?, copy.this_copy)))
        .unzip();
    let views = track_views(deps, view, records).await?;
    Ok(TrackCopies {
        recording_mbid: Some(recording_mbid),
        copies: views
            .into_iter()
            .zip(this_copy)
            .map(|(track, this_copy)| TrackCopy { track, this_copy })
            .collect(),
        sharing,
    })
}
