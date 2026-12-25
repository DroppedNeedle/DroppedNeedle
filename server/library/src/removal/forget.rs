//! Forget a live album with no indexed files: delete its catalog and missing
//! track rows atomically without touching files on disk or play history.
//!
//! Preconditions: zero indexed files, nothing put-backable in the recycle bin,
//! and no active scan, unsettled publish, live work, or surviving custom
//! edition referencing the album. Album hearts and ratings move to a live copy
//! accepted on the same release group (keeping the target's rating when both
//! exist); plays and playlist entries unlink while keeping song details. The
//! repairs loop prunes empty duplicate copies the same way (accepted same
//! group, no excluded tracks, no open retag) after 1 day missing or when its
//! library folder was removed.

use droppedneedle_kernel::db::Lane;
use rusqlite::{OptionalExtension, Transaction, params};

use super::sql::{self, LiveAlbumRevisions, SupersededRating};
use super::{ALBUM_NOT_FOUND, MutationError, Mutations, STALE_ALBUM_REMOVAL, SeenAlbum, reason};
use crate::catalog_actions::{ActionKind, CatalogAction, record_action};
use crate::catalog_revision::bump_catalog;
use crate::identify::sqlite::retarget_marks;
use crate::reasons::Reason;
use crate::repairs::hygiene::MARKS_FOLLOWED_REASON;
use crate::scan::sqlite_store::awaits_retag;

pub const FORGET_SCAN_ACTIVE: Reason = reason(
    "FORGET_SCAN_ACTIVE",
    "A library scan is running, so this album was left alone.",
    "Wait for the scan to finish, then try again.",
);
pub const ALBUM_HAS_FILES: Reason = reason(
    "ALBUM_HAS_FILES",
    "This album still has files in the library, so it can't be forgotten.",
    "Remove the album's files first, or leave it in the library.",
);
pub const FORGET_HAS_RECYCLED_FILES: Reason = reason(
    "FORGET_HAS_RECYCLED_FILES",
    "Some of this album's files are still in the recycle bin, so it can't be forgotten yet.",
    "Put them back, or empty the recycle bin, then try again.",
);
pub const FORGET_PUBLISH_IN_FLIGHT: Reason = reason(
    "FORGET_PUBLISH_IN_FLIGHT",
    "A file change for this album is still in progress or needs attention, so it was left alone.",
    "Wait for it to finish, or settle it under Library Management, then try again.",
);
pub const FORGET_HAS_LIVE_WORK: Reason = reason(
    "FORGET_HAS_LIVE_WORK",
    "Active library work still names this album, so it was left alone.",
    "Wait for that work to finish, then try again.",
);
pub const FORGET_CUSTOM_EDITION_IN_USE: Reason = reason(
    "FORGET_CUSTOM_EDITION_IN_USE",
    "Another album's custom edition still references a track from this album, so it was left alone.",
    "Clear or rebuild that album's custom edition first, then try again.",
);

/// What forgetting an empty album removed from the catalog.
#[derive(Debug, Clone, Default)]
pub struct ForgottenAlbum {
    /// The forgotten canonical local album id.
    pub id: String,
    /// Track ids deleted alongside the album and its retired predecessors.
    pub track_ids: Vec<String>,
}

fn json_list(values: &[String]) -> Result<String, MutationError> {
    serde_json::to_string(values).map_err(|error| MutationError::Store(error.to_string()))
}

fn collect_strings(
    tx: &Transaction<'_>,
    statement: &str,
    params: impl rusqlite::Params,
) -> rusqlite::Result<Vec<String>> {
    let mut stmt = tx.prepare_cached(statement)?;
    stmt.query_map(params, |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()
}

/// Atomically forget a live empty album inside an open write transaction.
/// Touches no files on disk; preserves play history and playback events
/// unlinked and unlinks playlist entries while keeping their song details.
pub(crate) fn forget_album_in_tx(
    tx: &Transaction<'_>,
    album_id: &str,
    expected: Option<SeenAlbum>,
    actor: &str,
    now: f64,
    retargeter: &dyn crate::corrections::continuation::TrackRetargeter,
) -> Result<ForgottenAlbum, MutationError> {
    let scan_active: bool =
        tx.query_row(crate::sql::SCAN_ACTIVE_OR_FINISHING.text(), [], |row| {
            row.get(0)
        })?;
    if scan_active {
        return Err(MutationError::Conflict(FORGET_SCAN_ACTIVE));
    }

    let revisions = tx
        .prepare_cached(sql::LIVE_ALBUM_REVISIONS.text())?
        .query_row(params![album_id], LiveAlbumRevisions::read)
        .optional()?
        .ok_or(MutationError::NotFound(ALBUM_NOT_FOUND))?;
    if let Some(seen) = expected
        && (revisions.row_revision != seen.revision
            || revisions.listing_revision != seen.listing_revision)
    {
        return Err(MutationError::Conflict(STALE_ALBUM_REMOVAL));
    }

    let album_ids = collect_strings(tx, sql::ALBUM_CLOSURE.text(), params![album_id])?;
    let a_json = json_list(&album_ids)?;

    let has_outside: bool = tx
        .prepare_cached(sql::HAS_OUTSIDE_RETIRED.text())?
        .query_row(params![&a_json], |row| row.get(0))?;
    if has_outside {
        return Err(MutationError::Conflict(FORGET_HAS_LIVE_WORK));
    }

    let has_indexed: bool = tx
        .prepare_cached(sql::HAS_INDEXED_TRACK.text())?
        .query_row(params![&a_json], |row| row.get(0))?;
    if has_indexed {
        return Err(MutationError::Conflict(ALBUM_HAS_FILES));
    }

    let has_offered: bool = tx
        .prepare_cached(sql::HAS_OFFERED_REMOVAL.text())?
        .query_row(params![album_id], |row| row.get(0))?;
    if has_offered {
        return Err(MutationError::Conflict(FORGET_HAS_RECYCLED_FILES));
    }

    let track_ids = collect_strings(tx, sql::CLOSURE_TRACKS.text(), params![&a_json])?;
    let t_json = json_list(&track_ids)?;

    let unsettled: bool = tx
        .prepare_cached(sql::HAS_UNSETTLED_PUBLISH.text())?
        .query_row(params![&a_json, &t_json], |row| row.get(0))?;
    if unsettled {
        return Err(MutationError::Conflict(FORGET_PUBLISH_IN_FLIGHT));
    }

    let now_ms = crate::clock::ms(now);
    let live_work: bool = tx
        .prepare_cached(sql::HAS_LIVE_WORK.text())?
        .query_row(params![&a_json, &t_json, now_ms], |row| row.get(0))?;
    if live_work {
        return Err(MutationError::Conflict(FORGET_HAS_LIVE_WORK));
    }

    let custom_in_use: bool = tx
        .prepare_cached(sql::CUSTOM_EDITION_IN_USE.text())?
        .query_row(params![&a_json, &t_json], |row| row.get(0))?;
    if custom_in_use {
        return Err(MutationError::Conflict(FORGET_CUSTOM_EDITION_IN_USE));
    }

    let release_group_mbid: Option<String> = tx
        .prepare_cached(sql::RELEASE_GROUP_MBID.text())?
        .query_row(params![album_id], |row| row.get(0))
        .optional()?;

    move_marks_to_live_sibling(tx, album_id, actor, now)?;

    let attempt_ids = collect_strings(tx, sql::CLOSURE_ATTEMPTS.text(), params![&a_json, &t_json])?;
    let att_json = json_list(&attempt_ids)?;

    crate::identity::forget_albums(tx, &a_json, &t_json, &att_json)?;

    tx.prepare_cached(sql::DETACH_ARTIST_ATTEMPTS.text())?
        .execute(params![&att_json])?;
    tx.prepare_cached(sql::DELETE_ATTEMPTS.text())?
        .execute(params![&a_json, &t_json])?;

    for statement in [
        sql::DELETE_TRACK_MGMT_STATE,
        sql::DETACH_MGMT_BASELINES,
        sql::DELETE_BASELINE_BLOB_REFS,
        sql::DELETE_PUBLISH_BASELINES,
        sql::DELETE_PUBLISH_COVER_BASELINES,
        sql::DELETE_PUBLISH_SIDECAR_BASELINES,
        sql::DELETE_MGMT_BASELINES,
        sql::DELETE_FINGERPRINT_OUTCOMES,
        sql::DETACH_SCAN_INVENTORY,
    ] {
        tx.prepare_cached(statement.text())?
            .execute(params![&t_json])?;
    }

    for statement in [
        sql::DELETE_MGMT_EXCLUSIONS,
        sql::DELETE_REPAIR_FINDINGS,
        sql::DELETE_REIDENT_SNAPSHOTS,
        sql::DELETE_CONTRIBUTION_DRAFTS,
    ] {
        tx.prepare_cached(statement.text())?
            .execute(params![&a_json])?;
    }

    for statement in [
        sql::DELETE_MGMT_OVERRIDES,
        sql::DELETE_MGMT_PLAN_ITEMS,
        sql::DELETE_OPERATION_WORK,
        sql::DETACH_SHARED_CATALOG_ACTIONS,
        sql::DELETE_CATALOG_ACTIONS,
    ] {
        tx.prepare_cached(statement.text())?
            .execute(params![&a_json, &t_json])?;
    }

    tx.prepare_cached(sql::DETACH_PLAY_HISTORY_TRACKS.text())?
        .execute(params![&t_json])?;
    tx.prepare_cached(sql::DETACH_PLAY_HISTORY_ALBUMS.text())?
        .execute(params![&a_json])?;
    retargeter.detach_tracks_in_tx(tx, &t_json)?;

    tx.prepare_cached(sql::UNLINK_LOCAL_PLAYLIST_TRACKS.text())?
        .execute(params![&t_json])?;
    tx.prepare_cached(sql::UNLINK_HYBRID_PLAYLIST_TRACKS.text())?
        .execute(params![&t_json])?;
    tx.prepare_cached(sql::REWRITE_PLAYLIST_ALBUM_IDS.text())?
        .execute(params![&a_json, release_group_mbid.as_deref()])?;
    tx.prepare_cached(sql::CLEAR_PLAYLIST_ALBUM_COVERS.text())?
        .execute(params![&a_json])?;

    tx.prepare_cached(sql::DELETE_FAVORITES.text())?
        .execute(params![&a_json, &t_json])?;
    tx.prepare_cached(sql::DELETE_RATINGS.text())?
        .execute(params![&a_json, &t_json])?;

    for statement in [sql::DELETE_TRACK_ALIASES, sql::DELETE_TRACK_ARTISTS] {
        tx.prepare_cached(statement.text())?
            .execute(params![&t_json])?;
    }
    for statement in [
        sql::DELETE_TRACKS,
        sql::DELETE_ALBUM_ALIASES,
        sql::DELETE_ALBUM_ARTISTS,
        sql::DELETE_ALBUM_ARTWORK,
        sql::DETACH_RETIRED_LINKS,
        sql::DELETE_ALBUMS,
    ] {
        tx.prepare_cached(statement.text())?
            .execute(params![&a_json])?;
    }

    bump_catalog(tx)?;

    Ok(ForgottenAlbum {
        id: album_id.to_owned(),
        track_ids,
    })
}

fn move_marks_to_live_sibling(
    tx: &Transaction<'_>,
    album_id: &str,
    actor: &str,
    now: f64,
) -> rusqlite::Result<()> {
    let has_marks: bool = tx
        .prepare_cached(sql::HAS_ALBUM_MARKS.text())?
        .query_row(params![album_id], |row| row.get(0))?;
    if !has_marks {
        return Ok(());
    }
    let target: Option<String> = tx
        .prepare_cached(sql::ACCEPTED_LIVE_SIBLING.text())?
        .query_row(params![album_id], |row| row.get(0))
        .optional()?;
    let Some(target) = target else {
        return Ok(());
    };
    if awaits_retag(tx, &target)? {
        return Ok(());
    }
    let superseded = tx
        .prepare_cached(sql::SUPERSEDED_RATINGS.text())?
        .query_map(params![album_id, &target], SupersededRating::read)?
        .map(|row| {
            row.map(|row| {
                serde_json::json!({
                    "user_id": row.user_id,
                    "rating": row.rating,
                    "rated_at": row.rated_at,
                })
            })
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (favorites, ratings) = retarget_marks(tx, "album", album_id, &target)?;
    if favorites > 0 || ratings > 0 {
        let after = serde_json::json!({
            "kind": "marks_followed",
            "favorites": favorites,
            "ratings": ratings,
        });
        record_action(
            tx,
            CatalogAction {
                actor,
                kind: ActionKind::MergeAlbum,
                album_id: &target,
                job_id: None,
                before: serde_json::json!({
                    "from_album_id": album_id,
                    "superseded_ratings": superseded,
                }),
                after,
                reason: MARKS_FOLLOWED_REASON,
            },
            now,
        )?;
    }
    Ok(())
}

impl Mutations {
    /// Forget a live empty album on an admin's request, checked against the
    /// revisions the page showed. Touches no files on disk.
    pub fn forget_album_now(
        &self,
        album_id: &str,
        seen: SeenAlbum,
        admin: &droppedneedle_auth::Admin,
    ) -> Result<ForgottenAlbum, MutationError> {
        let canonical = self
            .canonical_album(album_id)?
            .ok_or(MutationError::NotFound(ALBUM_NOT_FOUND))?;
        if canonical != album_id {
            return Err(MutationError::Conflict(STALE_ALBUM_REMOVAL));
        }
        let actor = admin.user_id();
        let now = self.clock.now_secs();
        let retargeter = self.core.track_retargeter.as_ref();
        let forgotten =
            self.db
                .write_blocking(Lane::Foreground, "mutations.forget_album", |tx| {
                    forget_album_in_tx(tx, &canonical, Some(seen), actor, now, retargeter)
                })?;
        tracing::info!(
            album_id = %canonical,
            tracks = forgotten.track_ids.len(),
            actor,
            "forgot empty album"
        );
        Ok(forgotten)
    }
}
