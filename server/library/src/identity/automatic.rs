//! The commands automatic work runs: identification's seal and its
//! retraction, and a recheck accepting an exact edition.
//!
//! Each runs inside the caller's transaction, never touches a person's
//! choice, and moves the catalog revision once when it changed a row. The
//! seal and the retraction act only on the files their facts were read
//! from: when the album's files changed since, they write nothing and
//! offer the album to identification again.

use rusqlite::{OptionalExtension as _, Transaction, params};

use super::reads::{album_identity_row, identity_hash, identity_revision, track_identity_rows};
use super::remap::queue_placement;
use super::sql;
use super::undo::{Snapshot, carry_undo, keep_choice_undo, record_and_keep, snapshot};
use super::{DecisionSource, PROVIDER, Rows, declined, delete_album_row};
use crate::catalog_actions::ActionKind;
use crate::catalog_actions::CatalogAction;
use crate::catalog_actions::record_action;
use crate::catalog_revision::bump_catalog;
use crate::corrections::continuation::{Scope, TrackRetargeter, continue_tracks};
use crate::corrections::copy_join::join_copies_for_release;
use crate::corrections::release_join::join_replaced;
use crate::identify::models::{AutomaticSeal, MatchFlag, PriorAlbumIdentity, PriorTrackIdentity};
use crate::identify::queue::{album_input_revision, offer_album};

/// Whether automatic work must stop on an album a person declined
/// (`DETACHED_BY_PERSON` or `AUTOMATIC_EDITION_UNDONE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclinePolicy {
    /// Never overwrite or clear a person's decline.
    Respect,
    /// A person explicitly asked to identify the album again.
    ManualRetry,
}

/// What automatic work read the album at.
#[derive(Debug, Clone, Copy)]
pub struct Inputs<'a> {
    /// The album's input revision, read with the facts the work decided on.
    pub input_revision: &'a str,
    /// Whether to honor a person's decline on the album.
    pub decline: DeclinePolicy,
    /// Now, in seconds.
    pub now: f64,
}

/// How an automatic command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutomaticOutcome {
    /// The album holds what the command decided, or joined into
    /// `survivor_album_id`.
    Done { survivor_album_id: String },
    /// A person's choice holds the album: nothing was written.
    PersonsChoice,
    /// The album's files changed since its facts were read: nothing was
    /// written and the album was offered to identification again.
    InputMoved,
}

/// Seal identification's match on the album: the album row, the rows of
/// the supported files it still holds (a person's track row stays), and
/// the match flag (cleared for a confident match, set for a best guess).
/// A file whose release track a person's row of another file holds keeps
/// its recording, off the release. When it changes the album row to an
/// exact edition, the rows it replaced are kept for undo and the revisable
/// rows of the files it did not write that name another release leave it,
/// as automatic, keeping their recording. Any change to the album row is
/// in the audit. A person's album row is never replaced, and a match that
/// already reads so is left as it is, its undo and the other files' rows
/// included.
pub fn seal_automatic(
    tx: &Transaction<'_>,
    seal: &AutomaticSeal,
    inputs: Inputs<'_>,
    retargeter: &dyn TrackRetargeter,
) -> rusqlite::Result<AutomaticOutcome> {
    let album = seal.local_album_id.as_str();
    if inputs.decline == DeclinePolicy::Respect && declined(tx, album)? {
        return Ok(AutomaticOutcome::PersonsChoice);
    }
    if input_moved(tx, album, inputs)? {
        return Ok(AutomaticOutcome::InputMoved);
    }
    if album_source(tx, album)?.is_some_and(DecisionSource::is_persons_choice) {
        return Ok(AutomaticOutcome::PersonsChoice);
    }
    let before = tx.total_changes();
    let prior = album_identity_row(tx, album)?;
    let prior_tracks = track_identity_rows(tx, album)?;
    let prior_revision = prior.as_ref().and_then(|row| row.row_revision).unwrap_or(0);
    let now = inputs.now;
    let written = tx.prepare_cached(sql::SEAL_ALBUM.text())?.execute(params![
        album,
        PROVIDER,
        seal.release_group_mbid,
        seal.release_mbid,
        crate::clock::ms(now)
    ])?;
    let album_changed = written == 1;
    if !album_changed && !album_source(tx, album)?.is_some_and(DecisionSource::is_revisable) {
        return Ok(AutomaticOutcome::PersonsChoice);
    }
    // A person's undo carried through this identification now answers to
    // the match it sealed, changed or not.
    carry_undo(tx, album, prior_revision, identity_revision(tx, album)?)?;
    // The flag lands with the seal, so a best guess is never applied
    // without it (and a confident match never keeps a stale one).
    write_match_flag(tx, album, seal.flag.as_ref(), now)?;
    let held = match seal.release_mbid.as_deref() {
        Some(release) => persons_held(tx, album, release)?,
        None => Vec::new(),
    };
    for track in &seal.tracks {
        let Some(recording) = track.recording_mbid.as_deref() else {
            continue;
        };
        let taken = track
            .release_track_mbid
            .as_deref()
            .is_some_and(|wanted| held_by_another(&held, &track.local_track_id, wanted));
        let (release, release_track) = if taken {
            (None, None)
        } else {
            (
                seal.release_mbid.as_deref(),
                track.release_track_mbid.as_deref(),
            )
        };
        tx.prepare_cached(sql::SEAL_TRACK.text())?.execute(params![
            track.local_track_id,
            PROVIDER,
            recording,
            release,
            release_track,
            crate::clock::ms(now),
            album,
        ])?;
    }
    if album_changed && seal.release_mbid.is_some() {
        // Every file the seal wrote names its release or none, so what
        // still names another one is a file it did not write. Only a seal
        // that keeps its undo moves them, so that undo puts them back.
        tx.prepare_cached(sql::SEAL_UNPLACE_ELSEWHERE.text())?
            .execute(params![
                album,
                seal.release_mbid,
                crate::clock::ms(now),
                PROVIDER
            ])?;
        keep_automatic_undo(
            tx,
            album,
            &Kept {
                prior: prior.as_ref(),
                prior_tracks: &prior_tracks,
                job_id: None,
                reason_code: "AUTOMATIC_EXACT_EDITION",
                now,
            },
        )?;
    }
    if album_changed {
        record_action(
            tx,
            CatalogAction {
                actor: "system",
                kind: ActionKind::AutomaticMatchSealed,
                album_id: album,
                job_id: None,
                before: serde_json::to_value(&prior).unwrap_or_default(),
                after: serde_json::json!({
                    "release_group_mbid": seal.release_group_mbid,
                    "release_mbid": seal.release_mbid,
                }),
                reason: "AUTOMATIC_MATCH_SEALED",
            },
            now,
        )?;
    }
    join_replaced(tx, Scope::Album(album), now)?;
    continue_tracks(tx, Scope::Album(album), now, retargeter)?;
    let survivor_album_id = match (seal.flag.as_ref(), seal.release_mbid.as_deref()) {
        (None, Some(release)) => {
            join_copies_for_release(tx, release, now)?
                .for_album(album)
                .survivor_album_id
        }
        _ => album.to_owned(),
    };
    bump_if_changed(tx, before)?;
    Ok(AutomaticOutcome::Done { survivor_album_id })
}

/// Settle an album identification found no match for. When the new
/// evidence `contradicted` the album's revisable match, that match goes
/// and is kept as the album's edition undo, in the audit as withdrawn.
/// With it go the automatic track rows that name its release, and the
/// rows the tags carried leave that release, keeping their recording: the
/// undo brings both back. An album left with no match is flagged
/// unmatched with `flag`. A person's match is never removed.
pub fn retract(
    tx: &Transaction<'_>,
    album_id: &str,
    contradicted: bool,
    flag: &MatchFlag,
    inputs: Inputs<'_>,
) -> rusqlite::Result<AutomaticOutcome> {
    if inputs.decline == DeclinePolicy::Respect && declined(tx, album_id)? {
        return Ok(AutomaticOutcome::PersonsChoice);
    }
    if input_moved(tx, album_id, inputs)? {
        return Ok(AutomaticOutcome::InputMoved);
    }
    let before = tx.total_changes();
    if contradicted {
        let replaced = snapshot(tx, album_id)?;
        if delete_album_row(tx, album_id, Rows::Revisable)? {
            if let Some(release) = replaced
                .identity
                .as_ref()
                .and_then(|row| row.release_mbid.as_deref())
            {
                clear_release_rows(tx, album_id, release, inputs.now)?;
            }
            withdrawn(tx, album_id, &replaced, flag, inputs.now)?;
        }
    }
    let matched: bool = tx
        .prepare_cached(sql::HAS_ALBUM_ROW.text())?
        .query_row(params![album_id, PROVIDER], |row| row.get(0))?;
    if !matched {
        write_match_flag(tx, album_id, Some(flag), inputs.now)?;
    }
    bump_if_changed(tx, before)?;
    Ok(AutomaticOutcome::Done {
        survivor_album_id: album_id.to_owned(),
    })
}

/// Give a match v2 carried over with release group `group` and no edition
/// the edition `release` identification confirmed in that group. The row
/// keeps its source, its group and who chose it; the change is in the
/// audit as the app's, kept as the album page's edition undo, and the
/// files are queued to be placed on the release. Only while the match
/// still qualifies (`CARRIED_EDITION_OPEN`): otherwise nothing is written
/// and the outcome is `PersonsChoice`.
pub fn fill_carried_edition(
    tx: &Transaction<'_>,
    album: &str,
    group: &str,
    release: &str,
    inputs: Inputs<'_>,
) -> rusqlite::Result<AutomaticOutcome> {
    if input_moved(tx, album, inputs)? {
        return Ok(AutomaticOutcome::InputMoved);
    }
    let open: bool = tx
        .prepare_cached(sql::CARRIED_EDITION_STILL_OPEN.text())?
        .query_row(params![album, PROVIDER, group], |row| row.get(0))?;
    if !open {
        return Ok(AutomaticOutcome::PersonsChoice);
    }
    let before = snapshot(tx, album)?;
    let written = tx
        .prepare_cached(sql::FILL_CARRIED_RELEASE.text())?
        .execute(params![album, PROVIDER, release, group])?;
    if written != 1 {
        return Ok(AutomaticOutcome::PersonsChoice);
    }
    queue_placement(tx, album, inputs.now)?;
    record_and_keep(
        tx,
        album,
        &before,
        "system",
        ActionKind::AutomaticExactEdition,
        CARRIED_EDITION_FOUND,
        false,
        inputs.now,
    )?;
    bump_catalog(tx)?;
    Ok(AutomaticOutcome::Done {
        survivor_album_id: album.to_owned(),
    })
}

/// The reason a carried match's found edition is recorded and shown with.
pub const CARRIED_EDITION_FOUND: &str = "CARRIED_EDITION_FOUND";

/// What a retraction does to the album's track rows on the release it
/// withdrew: automatic rows go, and rows the tags carried leave the
/// release but keep their recording, which is still the files' own
/// evidence.
pub(super) fn clear_release_rows(
    tx: &Transaction<'_>,
    album_id: &str,
    release: &str,
    now: f64,
) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::DELETE_AUTOMATIC_ON_RELEASE.text())?
        .execute(params![album_id, release, PROVIDER])?;
    tx.prepare_cached(sql::UNPLACE_EMBEDDED_ON_RELEASE.text())?
        .execute(params![album_id, release, crate::clock::ms(now), PROVIDER])?;
    Ok(())
}

/// Same cleanup as [`clear_release_rows`], across every file on `album_id`
/// regardless of availability, so missing tracks moved or returning later
/// cannot keep stale automatic placements on a declined album.
pub(super) fn clear_all_release_rows(
    tx: &Transaction<'_>,
    album_id: &str,
    release: &str,
    now: f64,
) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::DELETE_ALL_AUTOMATIC_ON_RELEASE.text())?
        .execute(params![album_id, release, PROVIDER])?;
    tx.prepare_cached(sql::UNPLACE_ALL_EMBEDDED_ON_RELEASE.text())?
        .execute(params![album_id, release, crate::clock::ms(now), PROVIDER])?;
    Ok(())
}

/// Record a withdrawn automatic match in the audit and keep it as the
/// album's edition undo, keyed to the album having no match. A person's
/// undo carried through this identification stays instead: it goes back
/// further.
fn withdrawn(
    tx: &Transaction<'_>,
    album_id: &str,
    replaced: &Snapshot,
    flag: &MatchFlag,
    now: f64,
) -> rusqlite::Result<()> {
    let action = record_action(
        tx,
        CatalogAction {
            actor: "system",
            kind: ActionKind::AutomaticMatchWithdrawn,
            album_id,
            job_id: None,
            before: serde_json::to_value(&replaced.identity).unwrap_or_default(),
            after: serde_json::Value::Null,
            reason: &flag.reason_code,
        },
        now,
    )?;
    let carried = tx
        .prepare_cached(sql::CHOICE_UNDO.text())?
        .query_row(params![album_id], |_| Ok(()))
        .optional()?
        .is_some();
    if !carried {
        keep_choice_undo(tx, album_id, replaced, &action, false, now)?;
    }
    Ok(())
}

/// One file placed on a track of the accepted release.
#[derive(Debug, Clone)]
pub struct Placed {
    pub local_track_id: String,
    pub recording_mbid: String,
    pub release_track_mbid: String,
    pub disc: u32,
    pub position: u32,
}

/// An exact edition a recheck accepts for the album.
#[derive(Debug, Clone)]
pub struct Accepted<'a> {
    pub release_group_mbid: &'a str,
    pub release_mbid: &'a str,
    /// The album's files placed on the release.
    pub placed: &'a [Placed],
    /// The album's other files: they keep their recording, off any
    /// release track.
    pub extra: &'a [String],
    pub job_id: Option<&'a str>,
    pub reason_code: &'a str,
    /// The album as the recheck found it. When set, the edition is
    /// accepted only while the album still looks that way.
    pub expected: Option<&'a Expected>,
    pub now: f64,
}

/// The album as a check saw it: its row revision, its files' input
/// revision and the hash of its identity ([`identity_hash`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    pub album_revision: i64,
    pub input_revision: String,
    pub identity_revision: String,
}

/// Whether the album, live and holding an indexed file, still looks the
/// way `expected` says.
fn still_as_checked(
    tx: &Transaction<'_>,
    album_id: &str,
    expected: &Expected,
) -> rusqlite::Result<bool> {
    let revision: Option<i64> = tx
        .prepare_cached(sql::LIVE_ALBUM_REVISION.text())?
        .query_row(params![album_id], |row| row.get(0))
        .optional()?;
    Ok(revision == Some(expected.album_revision)
        && album_input_revision(tx, album_id)? == expected.input_revision
        && identity_hash(tx, album_id)? == expected.identity_revision)
}

/// Accept an exact edition a recheck found, as confirmed: the album row
/// and the placed files' rows become automatic on the release, the other
/// files leave their release tracks, a waiting placement and any match
/// flag go; a file whose row is a person's keeps it, and a file placed on
/// a release track a person's row of another file holds leaves the
/// release instead, keeping its recording. The rows it replaced are kept
/// as both undos (the album page's edition undo and the automatic-edition
/// undo), and either puts the earlier match state back. A person's undo
/// still carried through the identification their change queued is kept
/// instead of the edition undo: keyed to the match this leaves and still
/// carried, it brings their edition back. A person's choice, made now or
/// carried over from v2, is never replaced, and an album that moved since
/// the check ([`Accepted::expected`]) is left as it is: `None` then. An
/// album row that already names the edition keeps its revision and the
/// live automatic-edition undo, and an album that already reads exactly as
/// the edition would leave it is not written at all: `None` too. Returns
/// the surviving album id after any immediate copy join.
pub fn accept_automatic(
    tx: &Transaction<'_>,
    album_id: &str,
    accepted: &Accepted<'_>,
    retargeter: &dyn TrackRetargeter,
) -> rusqlite::Result<Option<String>> {
    if let Some(expected) = accepted.expected
        && !still_as_checked(tx, album_id, expected)?
    {
        return Ok(None);
    }
    if album_source(tx, album_id)?.is_some_and(DecisionSource::is_persons_choice)
        || declined(tx, album_id)?
    {
        return Ok(None);
    }
    let before = tx.total_changes();
    let prior_revision = identity_revision(tx, album_id)?;
    let replaced = snapshot(tx, album_id)?;
    let prior = replaced.identity.clone();
    let prior_tracks = replaced.tracks.clone();
    let now = accepted.now;
    let held = persons_held(tx, album_id, accepted.release_mbid)?;
    let (placed, taken): (Vec<&Placed>, Vec<&Placed>) =
        accepted.placed.iter().partition(|placement| {
            !held_by_another(
                &held,
                &placement.local_track_id,
                &placement.release_track_mbid,
            )
        });
    let album_changed = tx
        .prepare_cached(sql::ACCEPT_ALBUM.text())?
        .execute(params![
            album_id,
            PROVIDER,
            accepted.release_group_mbid,
            accepted.release_mbid,
            crate::clock::ms(now)
        ])?
        == 1;
    for placement in &placed {
        tx.prepare_cached(sql::PLACE_TRACK.text())?
            .execute(params![
                placement.local_track_id,
                PROVIDER,
                placement.recording_mbid,
                accepted.release_mbid,
                placement.release_track_mbid,
                placement.disc,
                placement.position,
                crate::clock::ms(now),
                album_id,
            ])?;
    }
    for placement in &taken {
        tx.prepare_cached(sql::SEAL_TRACK.text())?.execute(params![
            placement.local_track_id,
            PROVIDER,
            placement.recording_mbid,
            None::<&str>,
            None::<&str>,
            crate::clock::ms(now),
            album_id,
        ])?;
    }
    for track_id in accepted.extra {
        tx.prepare_cached(sql::UNPLACE_TRACK.text())?
            .execute(params![track_id, crate::clock::ms(now), PROVIDER, album_id])?;
    }
    tx.prepare_cached(sql::DROP_REMAP.text())?
        .execute(params![album_id])?;
    // A confident match: applied fully, so no unconfirmed flag remains.
    write_match_flag(tx, album_id, None, now)?;
    if tx.total_changes() == before {
        return Ok(None);
    }
    if album_changed {
        keep_automatic_undo(
            tx,
            album_id,
            &Kept {
                prior: prior.as_ref(),
                prior_tracks: &prior_tracks,
                job_id: accepted.job_id,
                reason_code: accepted.reason_code,
                now,
            },
        )?;
    }
    let action = record_action(
        tx,
        CatalogAction {
            actor: "system",
            kind: ActionKind::AutomaticExactEdition,
            album_id,
            job_id: accepted.job_id,
            before: serde_json::to_value(&prior).unwrap_or_default(),
            after: serde_json::json!({
                "release_group_mbid": accepted.release_group_mbid,
                "release_mbid": accepted.release_mbid,
                "placed": placed.len(),
                "extra": accepted.extra.len() + taken.len(),
            }),
            reason: accepted.reason_code,
        },
        now,
    )?;
    let persons_kept = tx
        .prepare_cached(sql::KEEP_CARRIED_CHOICE_UNDO.text())?
        .execute(params![
            album_id,
            prior_revision,
            identity_revision(tx, album_id)?
        ])?
        == 1;
    if !persons_kept {
        keep_choice_undo(tx, album_id, &replaced, &action, false, now)?;
    }
    join_replaced(tx, Scope::Album(album_id), now)?;
    continue_tracks(tx, Scope::Album(album_id), now, retargeter)?;
    let survivor = join_copies_for_release(tx, accepted.release_mbid, now)?
        .for_album(album_id)
        .survivor_album_id;
    bump_if_changed(tx, before)?;
    Ok(Some(survivor))
}

/// Whether the album's files changed since `inputs` were read. When they
/// did, the album is offered to identification again on this transaction
/// (a job already waiting takes the new files).
fn input_moved(tx: &Transaction<'_>, album_id: &str, inputs: Inputs<'_>) -> rusqlite::Result<bool> {
    if album_input_revision(tx, album_id)? == inputs.input_revision {
        return Ok(false);
    }
    offer_album(tx, album_id, (inputs.now * 1000.0) as i64)?;
    Ok(true)
}

/// The release tracks of `release` a person's row of one of the album's
/// files holds, with that file.
fn persons_held(
    tx: &Transaction<'_>,
    album_id: &str,
    release: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    tx.prepare_cached(sql::PERSONS_HELD_ON_RELEASE.text())?
        .query_map(params![album_id, PROVIDER, release], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect()
}

/// Whether a person's row of a file other than `file` holds `track`.
fn held_by_another(held: &[(String, String)], file: &str, track: &str) -> bool {
    held.iter()
        .any(|(holder, taken)| holder != file && taken.eq_ignore_ascii_case(track))
}

/// Who decided the album's match; `None` when it has none. A value no
/// source has is a decode error.
fn album_source(tx: &Transaction<'_>, album_id: &str) -> rusqlite::Result<Option<DecisionSource>> {
    tx.prepare_cached(sql::ALBUM_SOURCE.text())?
        .query_row(params![album_id, PROVIDER], |row| row.get(0))
        .optional()
}

/// Record (or with `None`, clear) the album's match flag.
pub(crate) fn write_match_flag(
    tx: &Transaction<'_>,
    album_id: &str,
    flag: Option<&MatchFlag>,
    now: f64,
) -> rusqlite::Result<usize> {
    match flag {
        None => tx
            .prepare_cached(sql::CLEAR_FLAG.text())?
            .execute(params![album_id]),
        Some(flag) => {
            let candidates = serde_json::to_string(&flag.candidates)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))?;
            tx.prepare_cached(sql::SET_FLAG.text())?.execute(params![
                album_id,
                flag.state.as_str(),
                flag.reason_code,
                flag.release_mbid,
                candidates,
                crate::clock::ms(now),
            ])
        }
    }
}

/// What an automatic edition replaced, kept for its undo.
struct Kept<'a> {
    prior: Option<&'a PriorAlbumIdentity>,
    prior_tracks: &'a [PriorTrackIdentity],
    job_id: Option<&'a str>,
    reason_code: &'a str,
    now: f64,
}

fn keep_automatic_undo(
    tx: &Transaction<'_>,
    album_id: &str,
    kept: &Kept<'_>,
) -> rusqlite::Result<()> {
    tx.prepare_cached(sql::KEEP_AUTOMATIC_UNDO.text())?
        .execute(params![
            uuid::Uuid::new_v4().to_string(),
            kept.prior.map(to_json).transpose()?,
            to_json(&kept.prior_tracks)?,
            crate::clock::ms(kept.now),
            album_id,
            PROVIDER,
            kept.job_id,
            kept.reason_code,
        ])?;
    Ok(())
}

fn to_json<T: serde::Serialize + ?Sized>(value: &T) -> rusqlite::Result<String> {
    serde_json::to_string(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))
}

fn bump_if_changed(tx: &Transaction<'_>, before: u64) -> rusqlite::Result<()> {
    if tx.total_changes() != before {
        bump_catalog(tx)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use droppedneedle_kernel::db::{Db, DbError, Lane};
    use droppedneedle_kernel::test_support::{ScratchDir, template};

    use super::*;
    use crate::corrections::continuation::NoopTrackRetargeter;
    use crate::identify::models::MatchFlagState;
    use crate::identity::{AUTOMATIC_EDITION_UNDONE, DETACHED_BY_PERSON};

    #[test]
    fn seal_and_retract_respect_decline_unless_manual_retry() {
        let dir = ScratchDir::new("auto-decline-policy").unwrap();
        let path = dir.path().join("app.db");
        template::copy_to(&path).unwrap();
        let db = Db::open_for_tests(&path).unwrap();

        db.write_blocking(Lane::Background, "test.auto-decline", |tx| {
            for (suffix, reason) in [
                ("det", DETACHED_BY_PERSON),
                ("undo", AUTOMATIC_EDITION_UNDONE),
            ] {
                let album = format!("alb-{suffix}");
                tx.execute(
                    "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                     album_artist_id, grouping_source, created_at, updated_at) VALUES \
                     (?1, 'r', ?1, 'T', 't', '00000000-0000-4000-8000-000000000002', 'automatic', \
                      1, 1)",
                    [&album],
                )?;
                tx.execute(
                    "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                     candidates_json, updated_at) VALUES (?1, 'unmatched', ?2, '[]', 7)",
                    params![&album, reason],
                )?;
                let rev = album_input_revision(tx, &album)?;
                let respect = Inputs {
                    input_revision: &rev,
                    decline: DeclinePolicy::Respect,
                    now: 10.0,
                };
                let no_candidates = MatchFlag {
                    state: MatchFlagState::Unmatched,
                    reason_code: "NO_CANDIDATES".to_owned(),
                    release_mbid: None,
                    candidates: Vec::new(),
                };
                // retract(Respect) must NOT overwrite decline with NO_CANDIDATES.
                assert_eq!(
                    retract(tx, &album, false, &no_candidates, respect)?,
                    AutomaticOutcome::PersonsChoice,
                    "{suffix}: retract(Respect) refused"
                );
                let stored: String = tx.query_row(
                    "SELECT reason_code FROM library_album_match_state WHERE local_album_id = ?1",
                    [&album],
                    |row| row.get(0),
                )?;
                assert_eq!(stored, reason, "{suffix}: decline flag unchanged");

                // seal_automatic(Respect) must refuse.
                let seal = AutomaticSeal {
                    local_album_id: album.clone(),
                    release_group_mbid: "rg-1".to_owned(),
                    release_mbid: Some("rel-1".to_owned()),
                    tracks: Vec::new(),
                    flag: None,
                };
                assert_eq!(
                    seal_automatic(tx, &seal, respect, &NoopTrackRetargeter)?,
                    AutomaticOutcome::PersonsChoice,
                    "{suffix}: seal_automatic(Respect) refused"
                );

                // seal_automatic(ManualRetry) still succeeds and clears decline.
                let manual = Inputs {
                    input_revision: &rev,
                    decline: DeclinePolicy::ManualRetry,
                    now: 11.0,
                };
                assert_eq!(
                    seal_automatic(tx, &seal, manual, &NoopTrackRetargeter)?,
                    AutomaticOutcome::Done {
                        survivor_album_id: album.clone()
                    },
                    "{suffix}: ManualRetry allowed"
                );
                let flag_count: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM library_album_match_state WHERE local_album_id = ?1",
                    [&album],
                    |row| row.get(0),
                )?;
                assert_eq!(flag_count, 0, "{suffix}: ManualRetry clears decline");

                // retract(ManualRetry) also succeeds when a person explicitly asked.
                tx.execute(
                    "DELETE FROM local_album_external_identities WHERE local_album_id = ?1",
                    [&album],
                )?;
                tx.execute(
                    "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                     candidates_json, updated_at) VALUES (?1, 'unmatched', ?2, '[]', 7)",
                    params![&album, reason],
                )?;
                assert_eq!(
                    retract(tx, &album, false, &no_candidates, manual)?,
                    AutomaticOutcome::Done {
                        survivor_album_id: album.clone()
                    },
                    "{suffix}: retract(ManualRetry) allowed"
                );
                let after_manual_retract: String = tx.query_row(
                    "SELECT reason_code FROM library_album_match_state WHERE local_album_id = ?1",
                    [&album],
                    |row| row.get(0),
                )?;
                assert_eq!(after_manual_retract, "NO_CANDIDATES");
            }
            Ok::<_, DbError>(())
        })
        .unwrap();
    }
}
