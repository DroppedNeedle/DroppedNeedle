//! Identity writes other areas' work makes: an edition moving between
//! albums when tracks are regrouped, files placed on an album's edition by
//! a scan, a repair or an import, a contribution's link, and the row of a
//! file an import replaced.
//!
//! Each runs in the caller's transaction, which moves the catalog revision
//! as its own work requires; the rules of when to call them stay with the
//! callers. A file whose row one of them replaces or clears loses its
//! match by hand. None of them writes an automatic row over a person's.

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::person::{TrackRow, forget_hand_match, upsert_track_identity};
use super::reads::identity_revision;
use super::sql;
use super::{DecisionSource, PROVIDER, Rows, declined, delete_album_row};
use crate::catalog_revision::raise_catalog;
use crate::identify::queue::bump_identification_stream;

/// Move `from`'s edition, with its match state and pending remap, onto
/// `to`. What `to` held goes first: its edition and both its undo rows
/// (they name revisions the moved row could reach), any active custom
/// edition, its match state and any queued placement. If `to` carried a
/// person's decline that a moved edition ends, pending reviews on `to` are
/// dismissed.
pub(crate) fn move_edition(
    tx: &Transaction<'_>,
    from: &str,
    to: &str,
    now: f64,
) -> rusqlite::Result<()> {
    let was_declined = declined(tx, to)?;
    delete_album_row(tx, to, Rows::Any)?;
    tx.prepare_cached(sql::DROP_CUSTOM.text())?
        .execute(params![to])?;
    raise_catalog(tx, identity_revision(tx, from)?)?;
    tx.prepare_cached(sql::MOVE_EDITION_ROW.text())?
        .execute(params![from, to, PROVIDER])?;
    tx.prepare_cached(sql::CLEAR_FLAG.text())?
        .execute(params![to])?;
    tx.prepare_cached(sql::MOVE_MATCH_STATE.text())?
        .execute(params![from, to])?;
    tx.prepare_cached(sql::DROP_REMAP.text())?
        .execute(params![to])?;
    tx.prepare_cached(sql::MOVE_REMAP.text())?
        .execute(params![from, to])?;
    if was_declined {
        let dismissed = tx
            .prepare_cached(sql::DISMISS_PENDING_REVIEWS.text())?
            .execute(params![to, crate::clock::ms(now)])?;
        if dismissed > 0 {
            bump_identification_stream(tx)?;
        }
    }
    Ok(())
}

/// Settle a manual membership change where a person's decline survives on
/// `to` (no single person's pin won):
/// - `from = Some(src)`: drop any edition row, queued placement, active custom
///   edition, pending reviews, and unstamped automatic management queue row on
///   `to`, then move `src`'s decline flag onto `to`.
/// - `from = None`: keep `to`'s existing decline flag (and any live pending
///   review such as `AUTOMATIC_EDITION_CLEARED_TO_REVIEW`) while dropping any
///   edition row, queued placement, active custom edition, and unstamped
///   management queue row on `to`.
pub(crate) fn apply_decline_to_edition(
    tx: &Transaction<'_>,
    from: Option<&str>,
    to: &str,
) -> rusqlite::Result<()> {
    delete_album_row(tx, to, Rows::Any)?;
    for statement in [sql::DROP_REMAP, sql::DROP_CUSTOM] {
        tx.prepare_cached(statement.text())?.execute(params![to])?;
    }
    if let Some(src) = from {
        let dropped_reviews = tx
            .prepare_cached(sql::DROP_PENDING_REVIEWS.text())?
            .execute(params![to])?;
        tx.prepare_cached(sql::CLEAR_FLAG.text())?
            .execute(params![to])?;
        tx.prepare_cached(sql::MOVE_MATCH_STATE.text())?
            .execute(params![src, to])?;
        if dropped_reviews > 0 {
            bump_identification_stream(tx)?;
        }
    }
    crate::management::automatic::drop_unstamped(tx, to)?;
    Ok(())
}

/// Take each of `track_ids` off any release track that is not on
/// `release`; with no release, off every release track.
pub(crate) fn settle_tracks(
    tx: &Transaction<'_>,
    release: Option<&str>,
    track_ids: &[String],
) -> rusqlite::Result<()> {
    let mut statement = tx.prepare_cached(sql::SETTLE_TRACK.text())?;
    for track_id in track_ids {
        if statement.execute(params![PROVIDER, release, track_id])? > 0 {
            forget_hand_match(tx, track_id)?;
        }
    }
    Ok(())
}

/// One file placed on a release track by its own ids.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spot<'a> {
    pub local_track_id: &'a str,
    pub recording_mbid: &'a str,
    pub release_track_mbid: &'a str,
    pub disc: Option<u32>,
    pub position: Option<u32>,
}

/// Place files a scan filed onto the album on their tracks of `release`,
/// the album's edition. The rows are the person's when a person chose the
/// edition (now or in v2), else automatic. A flag left by a choice that
/// fitted no file goes.
pub(crate) fn place_scanned(
    tx: &Transaction<'_>,
    album_id: &str,
    release: &str,
    spots: &[Spot<'_>],
    now: f64,
) -> rusqlite::Result<()> {
    let source: Option<DecisionSource> = tx
        .prepare_cached(sql::ALBUM_SOURCE.text())?
        .query_row(params![album_id, PROVIDER], |row| row.get(0))
        .optional()?;
    let source = if source.is_some_and(DecisionSource::is_persons_choice) {
        DecisionSource::Manual
    } else {
        DecisionSource::Automatic
    };
    for spot in spots {
        write_track(tx, spot, release, source, now)?;
    }
    tx.prepare_cached(sql::CLEAR_FLAG_WITH_REASON.text())?
        .execute(params![album_id, super::person::CHOSEN_FITS_NO_FILE])?;
    Ok(())
}

fn write_track(
    tx: &Transaction<'_>,
    spot: &Spot<'_>,
    release: &str,
    source: DecisionSource,
    now: f64,
) -> rusqlite::Result<()> {
    upsert_track_identity(
        tx,
        &TrackRow {
            local_track_id: spot.local_track_id,
            recording_mbid: spot.recording_mbid,
            release_mbid: Some(release),
            release_track_mbid: Some(spot.release_track_mbid),
            medium_position: spot.disc,
            release_track_position: spot.position,
            decision_source: source.as_str(),
        },
        now,
    )
}

/// Clear the flag a chosen edition's placement left (`CHOSEN_EDITION_*`)
/// once an import placed files on that edition.
pub(crate) fn clear_chosen_flag(tx: &Transaction<'_>, album_id: &str) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::CLEAR_CHOSEN_FLAG.text())?
        .execute(params![album_id])?;
    Ok(())
}

/// A contribution's link of an album to a release, as a person's choice.
pub(crate) struct Link<'a> {
    pub album_id: &'a str,
    pub release_group_mbid: &'a str,
    pub release_mbid: &'a str,
    pub matcher_version: &'a str,
    pub attempt_id: &'a str,
    pub selected_by: Option<&'a str>,
}

/// One file of a linked album and its track on the release.
pub(crate) struct LinkedTrack<'a> {
    pub local_track_id: &'a str,
    pub recording_mbid: &'a str,
    pub release_track_mbid: Option<&'a str>,
    pub disc: Option<i64>,
    pub position: Option<i64>,
}

/// Write a contribution's link: the album's match as the person's, when
/// it has none (`album` true), and each paired file's track on the
/// release, a person's decision. A file that left the album is skipped;
/// any file it still holds is written, indexed or not.
pub(crate) fn link(
    tx: &Transaction<'_>,
    link: &Link<'_>,
    album: bool,
    tracks: &[LinkedTrack<'_>],
    now: f64,
) -> rusqlite::Result<()> {
    if album {
        tx.prepare_cached(sql::LINK_ALBUM.text())?.execute(params![
            link.album_id,
            PROVIDER,
            link.release_group_mbid,
            link.release_mbid,
            link.matcher_version,
            link.attempt_id,
            link.selected_by,
            crate::clock::ms(now),
        ])?;
        tx.prepare_cached(sql::CLEAR_FLAG.text())?
            .execute(params![link.album_id])?;
    }
    let mut statement = tx.prepare_cached(sql::LINK_TRACK.text())?;
    for track in tracks {
        let written = statement.execute(params![
            track.local_track_id,
            PROVIDER,
            track.recording_mbid,
            link.release_mbid,
            track.release_track_mbid,
            track.disc,
            track.position,
            link.attempt_id,
            crate::clock::ms(now),
            link.album_id,
        ])?;
        if written > 0 {
            forget_hand_match(tx, track.local_track_id)?;
        }
    }
    Ok(())
}

/// Forget the match of the file a track row held before an import put a
/// new file in its place: it described the file that was replaced.
pub(crate) fn release_track(conn: &Connection, local_track_id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(sql::DELETE_TRACK_ROW.text())?
        .execute(params![local_track_id, PROVIDER])?;
    forget_hand_match(conn, local_track_id)
}

#[cfg(test)]
mod tests {
    use droppedneedle_kernel::db::{Db, DbError, Lane};
    use droppedneedle_kernel::test_support::{ScratchDir, template};

    use super::*;

    #[test]
    fn link_clears_prior_decline_flag_on_album() {
        let dir = ScratchDir::new("link-clears-decline").unwrap();
        let path = dir.path().join("app.db");
        template::copy_to(&path).unwrap();
        let db = Db::open_for_tests(&path).unwrap();
        db.write_blocking(Lane::Background, "test.link", |tx| {
            tx.execute_batch(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_id, grouping_source, created_at, updated_at) VALUES \
                 ('alb', 'r', 'alb', 'T', 't', '00000000-0000-4000-8000-000000000002', \
                  'automatic', 1, 1); \
                 INSERT INTO library_identification_attempts (id, local_album_id, trigger, \
                 input_tag_revision, input_policy_revision, input_file_revision, matcher_version, \
                 state, terminal_reason_code, started_at, completed_at) VALUES \
                 ('att-1', 'alb', 'manual', '', '', '', 'contrib-v1', 'identified', 'LINKED', 1, 1); \
                 INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES \
                 ('alb', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1);",
            )?;
            link(
                tx,
                &Link {
                    album_id: "alb",
                    release_group_mbid: "rg-1",
                    release_mbid: "rel-1",
                    matcher_version: "contrib-v1",
                    attempt_id: "att-1",
                    selected_by: None,
                },
                true,
                &[],
                2.0,
            )?;
            let flag_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM library_album_match_state WHERE local_album_id = 'alb'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(flag_count, 0, "linking a manual MB contribution clears decline");
            Ok::<_, DbError>(())
        })
        .unwrap();
    }
}
