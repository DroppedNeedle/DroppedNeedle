//! Reconciliation SQL over the 0001 tables.
//!
//! An album counts while it is not retired and still has an indexed file;
//! a track counts while it is indexed. Credits on anything else do not keep
//! a duplicate group open.
//!
//! A record a scan left with no credits at all, holding something a person
//! made, counts too while a recorded move of its credits is open
//! (`corrections::artist_convergence::record_move`): when every row its
//! credits went to shares its folded name, it joins their same-name group;
//! otherwise it heads a group of its own with those rows.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::{Connection, OptionalExtension as _, Transaction, params, params_from_iter};

use super::models::{
    Candidate, CreditEvidence, Dismissal, GroupInputs, GroupReferences, Member, MergeAction,
    MergeBasisLabel, OwnedReference, ReconcileError, ReferenceCounts, SharedOffer,
};
use super::reasons;
use crate::corrections::artist_convergence::{MOVED_BY_NAME, MOVED_WITH_ID, SAME_NAME_JOINED};
use crate::corrections::models::MergeCandidateState;
use crate::corrections::sql::{ReferenceCount, ReferenceKind, references_of};
use crate::reconcile::sql::{
    ArtistCreditCountRow, ArtistProofMbidRow, CandidateRow, DismissalRow, EvidenceRow,
    MergeActionRow, MergedArtist, MovedPair, OwnedRow, SharedPair,
};
use droppedneedle_kernel::db::statement::{Choice, ListLen};

/// Everything the grouping rules read.
pub fn inputs(conn: &Connection) -> Result<GroupInputs, ReconcileError> {
    let candidates = candidates(conn)?;
    let moved = moved_groups(conn)?;
    let shared = shared_groups(conn)?;
    let dismissals = conn
        .prepare_cached(crate::reconcile::sql::INPUTS.text())?
        .query_map([], |row| {
            let row = DismissalRow::read(row)?;
            Ok(Dismissal {
                left_id: row.left_artist_id,
                right_id: row.right_artist_id,
                left_revision: row.left_artist_revision,
                right_revision: row.right_artist_revision,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let ambiguous_artist_ids = conn
        .prepare_cached(crate::reconcile::sql::ARTISTS_OF_WAITING_ALBUMS.text())?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let merges = merges(conn)?;
    let merged_ids: BTreeSet<&str> = merges
        .iter()
        .flat_map(|m| std::iter::once(&m.survivor_id).chain(&m.retired_ids))
        .map(String::as_str)
        .collect();
    let (merged_artists, merged_reference_totals) = merged_artists(conn, &merged_ids)?;
    Ok(GroupInputs {
        candidates,
        moved,
        shared,
        dismissals,
        ambiguous_artist_ids,
        merges,
        merged_artists,
        merged_reference_totals,
    })
}

fn candidate_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Candidate> {
    let row = CandidateRow::read(row)?;
    Ok(Candidate {
        member: Member {
            id: row.id,
            name: row.display_name,
            sort_name: row.sort_name,
            row_revision: row.row_revision,
            provider_mbid: row.provider_artist_id,
            disambiguation: row.disambiguation,
            counts: ReferenceCounts {
                album_credits: row.album_credits,
                track_credits: row.track_credits,
                primary_albums: row.primary_albums,
                favorites: row.favorites,
                ratings: row.ratings,
                history: row.history,
                proven_credits: 0,
            },
        },
        folded_name: row.folded_name,
        created_at: row.created_at,
        proof_mbids: Vec::new(),
    })
}

/// Current artist records with indexed credits, or emptied by a scan
/// with every credit moved to a row of the same folded name (module
/// docs), whose folded name another such record shares, with their
/// reference counts and proof artists.
fn candidates(conn: &Connection) -> Result<Vec<Candidate>, ReconcileError> {
    let mut rows: Vec<Candidate> = conn
        .prepare_cached(crate::reconcile::sql::SAME_NAME_CANDIDATES.text())?
        .query_map([], candidate_row)?
        .collect::<rusqlite::Result<_>>()?;
    with_proofs(conn, &mut rows)?;
    Ok(rows)
}

/// Batch-load candidate rows for `ids` in 500-ID `json_each` chunks and enrich
/// them with proof MBIDs and proven credit counts once.
fn load_candidates_by_ids(
    conn: &Connection,
    ids: &[&str],
) -> Result<HashMap<String, Candidate>, ReconcileError> {
    const CHUNK: usize = 500;
    let mut unique: Vec<&str> = ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    let mut loaded: Vec<Candidate> = Vec::with_capacity(unique.len());
    if !unique.is_empty() {
        let mut stmt = conn.prepare_cached(crate::reconcile::sql::CANDIDATES_BY_IDS.text())?;
        for chunk in unique.chunks(CHUNK) {
            let ids_json = serde_json::to_string(chunk)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
            for row in stmt.query_map(params![ids_json], candidate_row)? {
                loaded.push(row?);
            }
        }
    }
    with_proofs(conn, &mut loaded)?;
    Ok(loaded
        .into_iter()
        .map(|candidate| (candidate.member.id.clone(), candidate))
        .collect())
}

/// Each live record a scan emptied whose credits went, at least in part,
/// to a row of another folded name (module docs), first in its group,
/// followed by the live rows its credits went to.
fn moved_groups(conn: &Connection) -> Result<Vec<Vec<Candidate>>, ReconcileError> {
    // A pair moved both by name and with an id has a record of each kind:
    // DISTINCT lists its destination once.
    let pairs: Vec<(String, String)> = conn
        .prepare_cached(crate::reconcile::sql::EMPTIED_MOVED_PAIRS.text())?
        .query_map(params![MOVED_BY_NAME, MOVED_WITH_ID], |row| {
            let row = MovedPair::read(row)?;
            Ok((row.left_artist_id, row.right_artist_id))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut ids: Vec<(String, Vec<String>)> = Vec::new();
    for (from, to) in pairs {
        match ids.last_mut() {
            Some((last, dests)) if *last == from => dests.push(to),
            _ => ids.push((from, vec![to])),
        }
    }
    let all_ids: Vec<&str> = ids
        .iter()
        .flat_map(|(from, dests)| {
            std::iter::once(from.as_str()).chain(dests.iter().map(String::as_str))
        })
        .collect();
    let by_id = load_candidates_by_ids(conn, &all_ids)?;
    let mut groups = Vec::with_capacity(ids.len());
    for (from, dests) in ids {
        let mut rows = Vec::with_capacity(dests.len() + 1);
        for id in std::iter::once(&from).chain(&dests) {
            let candidate = by_id
                .get(id)
                .cloned()
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            rows.push(candidate);
        }
        groups.push(rows);
    }
    Ok(groups)
}

/// Each open offer of two live records as one artist, recorded when a
/// person's link named a MusicBrainz artist the other holds or would join
/// namesakes, as its two records (the older first) plus its reason code.
fn shared_groups(conn: &Connection) -> Result<Vec<SharedOffer>, ReconcileError> {
    let pairs: Vec<(String, String, String)> = conn
        .prepare_cached(crate::reconcile::sql::SHARED_GROUPS.text())?
        .query_map(
            params![
                reasons::SHARED_PROVIDER_IDENTITY.code,
                reasons::NAMESAKE_LINK_CONFLICT.code,
            ],
            |row| {
                let row = SharedPair::read(row)?;
                Ok((row.left_artist_id, row.right_artist_id, row.reason_code))
            },
        )?
        .collect::<rusqlite::Result<_>>()?;
    let all_ids: Vec<&str> = pairs
        .iter()
        .flat_map(|(left, right, _)| [left.as_str(), right.as_str()])
        .collect();
    let by_id = load_candidates_by_ids(conn, &all_ids)?;
    let mut groups = Vec::with_capacity(pairs.len());
    for (left, right, reason_code) in pairs {
        let mut rows = vec![
            by_id
                .get(&left)
                .cloned()
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?,
            by_id
                .get(&right)
                .cloned()
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?,
        ];
        rows.sort_by(|a, b| {
            a.created_at
                .total_cmp(&b.created_at)
                .then_with(|| a.member.id.cmp(&b.member.id))
        });
        groups.push(SharedOffer {
            members: rows,
            reason_code,
        });
    }
    Ok(groups)
}

/// Fill in each record's proof artists and proven credit count, by the
/// one current-proof rule merges use (`identify::sql::CURRENT_PROOF`),
/// batched in 500-ID `json_each` chunks.
fn with_proofs(conn: &Connection, rows: &mut [Candidate]) -> Result<(), ReconcileError> {
    const CHUNK: usize = 500;
    if rows.is_empty() {
        return Ok(());
    }
    let mut unique: Vec<&str> = rows.iter().map(|r| r.member.id.as_str()).collect();
    unique.sort_unstable();
    unique.dedup();
    let mut proof_mbids =
        conn.prepare_cached(crate::reconcile::sql::PROVEN_MBIDS_BY_ARTISTS.text())?;
    let mut proven =
        conn.prepare_cached(crate::reconcile::sql::ARTIST_CREDIT_COUNTS_BY_ARTISTS.text())?;
    let mut mbids_by_artist: HashMap<String, Vec<String>> = HashMap::new();
    let mut counts_by_artist: HashMap<String, i64> = HashMap::new();
    for chunk in unique.chunks(CHUNK) {
        let ids_json = serde_json::to_string(chunk)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        for row in proof_mbids.query_map(params![ids_json], ArtistProofMbidRow::read)? {
            let row = row?;
            mbids_by_artist
                .entry(row.artist_id)
                .or_default()
                .push(row.artist_mbid);
        }
        for row in proven.query_map(params![ids_json], ArtistCreditCountRow::read)? {
            let row = row?;
            counts_by_artist.insert(row.artist_id, row.proven_credits);
        }
    }
    for row in rows.iter_mut() {
        row.proof_mbids = mbids_by_artist
            .get(&row.member.id)
            .cloned()
            .unwrap_or_default();
        row.member.counts.proven_credits =
            counts_by_artist.get(&row.member.id).copied().unwrap_or(0);
    }
    Ok(())
}

/// Automatic merges from the catalog action log, newest first, less the
/// joins an administrator undid. Rows whose payload does not name a
/// survivor and retired records are skipped.
fn merges(conn: &Connection) -> Result<Vec<MergeAction>, ReconcileError> {
    let rows: Vec<MergeActionRow> = conn
        .prepare_cached(crate::reconcile::sql::AUTOMATIC_MERGE_ACTIONS.text())?
        .query_map([], MergeActionRow::read)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let MergeActionRow {
                id,
                after_json,
                reason_code,
                created_at,
            } = row;
            let created_at = crate::clock::at_secs(created_at);
            let after: serde_json::Value = match serde_json::from_str(&after_json) {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!(action_id = id, %error, "artist merge action has unreadable JSON; not listed");
                    return None;
                }
            };
            let survivor_id = after.get("surviving_artist_id")?.as_str()?.to_owned();
            let retired_ids: Vec<String> = after
                .get("retired_artist_ids")?
                .as_array()?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            if retired_ids.is_empty() {
                return None;
            }
            let reason_code = reason_code.unwrap_or_default();
            Some(MergeAction {
                can_undo: reason_code == SAME_NAME_JOINED,
                id,
                basis: MergeBasisLabel::for_reason(&reason_code),
                reason_code,
                created_at,
                survivor_id,
                retired_ids,
                provider_mbid: after
                    .get("provider_artist_mbid")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned),
            })
        })
        .collect())
}

/// Artists of past merges (retired ones included), and every reference
/// each one has now.
#[allow(clippy::type_complexity)]
fn merged_artists(
    conn: &Connection,
    ids: &BTreeSet<&str>,
) -> Result<(BTreeMap<String, Member>, BTreeMap<String, i64>), ReconcileError> {
    let mut artists = BTreeMap::new();
    let mut totals = BTreeMap::new();
    if ids.is_empty() {
        return Ok((artists, totals));
    }
    let mut stmt = conn.prepare(&crate::reconcile::sql::merged_artist_rows(ListLen::new(
        ids.len(),
    )))?;
    let rows = stmt.query_map(params_from_iter(ids.iter()), |row| {
        let row = MergedArtist::read(row)?;
        Ok(Member {
            id: row.id,
            name: row.display_name,
            sort_name: row.sort_name,
            row_revision: row.row_revision,
            provider_mbid: row.provider_artist_id,
            disambiguation: row.disambiguation,
            counts: ReferenceCounts::default(),
        })
    })?;
    for member in rows {
        let member = member?;
        artists.insert(member.id.clone(), member);
    }
    for kind in <ReferenceKind as Choice>::all() {
        let mut stmt = conn.prepare(&references_of(kind, ListLen::new(ids.len())))?;
        let rows = stmt.query_map(params_from_iter(ids.iter()), ReferenceCount::read)?;
        for row in rows {
            let row = row?;
            *totals.entry(row.id).or_insert(0) += row.count;
        }
    }
    Ok((artists, totals))
}

/// How many records were merged automatically so far.
pub fn progress(conn: &Connection) -> Result<i64, ReconcileError> {
    let merged = conn.query_row(
        crate::reconcile::sql::AUTOMATIC_MERGE_COUNT.text(),
        [],
        |row| row.get(0),
    )?;
    Ok(merged)
}

/// Proofs, albums, and tracks the given artists are credited on. Capped
/// at 500 proofs, 250 albums, 500 tracks.
pub fn references(conn: &Connection, ids: &[String]) -> Result<GroupReferences, ReconcileError> {
    let unique: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    if unique.is_empty() {
        return Ok(GroupReferences::default());
    }
    let twice = || unique.iter().chain(unique.iter());
    let evidence = conn
        .prepare(&crate::reconcile::sql::group_credit_evidence(ListLen::new(
            unique.len(),
        )))?
        .query_map(params_from_iter(twice()), |row| {
            let row = EvidenceRow::read(row)?;
            Ok(CreditEvidence {
                subject_kind: row.subject_kind,
                subject_id: row.subject_id,
                subject_name: row.subject_name,
                source_local_artist_id: row.source_local_artist_id,
                local_artist_id: row.local_artist_id,
                artist_mbid: row.artist_mbid,
                canonical_name: row.canonical_name,
                credited_name: row.credited_name,
                join_phrase: row.join_phrase,
                release_mbid: row.release_mbid,
                release_track_mbid: row.release_track_mbid,
                album_identity_revision: row.album_identity_revision,
                track_identity_revision: row.track_identity_revision,
                evidence_hash: row.evidence_hash,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let owned = |row: &rusqlite::Row<'_>| {
        let row = OwnedRow::read(row)?;
        Ok(OwnedReference {
            id: row.id,
            name: row.title,
            row_revision: row.row_revision,
            identity_ready: row.identity_ready,
            exact_track_mapping_ready: row.exact_track_mapping_ready,
        })
    };
    let releases = conn
        .prepare(&crate::reconcile::sql::group_owned_albums(ListLen::new(
            unique.len(),
        )))?
        .query_map(params_from_iter(twice()), owned)?
        .collect::<rusqlite::Result<_>>()?;
    let tracks = conn
        .prepare(&crate::reconcile::sql::group_owned_tracks(ListLen::new(
            unique.len(),
        )))?
        .query_map(params_from_iter(unique.iter()), owned)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(GroupReferences {
        evidence,
        releases,
        tracks,
    })
}

/// Mark every pair of `artist_ids` as distinct at the revisions the
/// administrator saw, and close matching open merge suggestions. Refuses
/// when any record moved on or was merged. Returns the pairs recorded.
pub fn dismiss(
    tx: &Transaction<'_>,
    artist_ids: &[String],
    expected: &BTreeMap<String, i64>,
    actor_user_id: &str,
    now: f64,
) -> Result<usize, ReconcileError> {
    let unique: Vec<&str> = artist_ids
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unique.len() < 2 {
        return Err(ReconcileError::Invalid(reasons::GROUP_NOT_FOUND));
    }
    let mut revisions: BTreeMap<&str, i64> = BTreeMap::new();
    for id in &unique {
        let revision: Option<i64> = tx
            .query_row(
                crate::reconcile::sql::LIVE_ARTIST_REVISION.text(),
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        match revision {
            Some(current) if Some(current) == expected.get(*id).copied() => {
                revisions.insert(id, current);
            }
            _ => return Err(ReconcileError::Conflict(reasons::GROUP_STALE)),
        }
    }
    let mut insert = tx.prepare_cached(crate::reconcile::sql::WRITE_DISMISSAL.text())?;
    let mut pairs = 0;
    let pinned: Vec<(&str, i64)> = revisions.into_iter().collect();
    for (index, (left, left_revision)) in pinned.iter().enumerate() {
        for (right, right_revision) in &pinned[index + 1..] {
            insert.execute(params![
                left,
                right,
                left_revision,
                right_revision,
                actor_user_id,
                crate::clock::ms(now)
            ])?;
            pairs += 1;
        }
    }
    let mut values: Vec<rusqlite::types::Value> = vec![
        MergeCandidateState::Dismissed.as_str().to_owned().into(),
        crate::clock::ms(now).into(),
        MergeCandidateState::Open.as_str().to_owned().into(),
    ];
    for _ in 0..2 {
        values.extend(unique.iter().map(|id| (*id).to_owned().into()));
    }
    tx.execute(
        &crate::reconcile::sql::dismiss_group_candidates(ListLen::new(unique.len())),
        params_from_iter(values),
    )?;
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_kernel::db::{Db, DbError, Lane};

    #[test]
    fn batched_reconcile_store_loads_moved_shared_and_proof_counts() {
        let dir =
            droppedneedle_kernel::test_support::ScratchDir::new("reconcile-batch-parity").unwrap();
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
        let db = Db::open_for_tests(&path).unwrap();

        db.write_blocking(Lane::Foreground, "test.seed_reconcile", |tx| {
            tx.execute_batch(
                "INSERT INTO auth_users (id, display_name, role, created_at)
                   VALUES ('u1', 'Ada', 'admin', 1);
                 INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
                   VALUES
                     ('ar-left', 'Portishead', 'portishead', 'person', 10, 10),
                     ('ar-right', 'Portishead', 'portishead', 'person', 20, 20),
                     ('ar-old', 'Old Alias', 'old alias', 'person', 5, 5),
                     ('ar-dest', 'New Alias', 'new alias', 'person', 15, 15);
                 INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                   album_artist_id, grouping_source, created_at, updated_at)
                   VALUES
                     ('al1', 'r1', 'g1', 'Dummy', 'dummy', 'ar-left', 'automatic', 1, 1),
                     ('al2', 'r1', 'g2', 'Third', 'third', 'ar-right', 'automatic', 1, 1),
                     ('al3', 'r1', 'g3', 'Moved', 'moved', 'ar-dest', 'automatic', 1, 1);
                 INSERT INTO local_album_artists (local_album_id, local_artist_id, position, role, credited_name)
                   VALUES
                     ('al1', 'ar-left', 0, 'album_artist', 'Portishead'),
                     ('al2', 'ar-right', 0, 'album_artist', 'Portishead'),
                     ('al3', 'ar-dest', 0, 'album_artist', 'New Alias');
                 INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                   path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                   album_title, album_title_folded, file_format, ingest_source, imported_at,
                   membership_source)
                   VALUES
                     ('t1', 'al1', 'r1', '/m/1.flac', '1.flac', 'h1', 10, 1, 'sr1', 'Mysterons',
                      'mysterons', 'Dummy', 'dummy', 'flac', 'scan', 1, 'automatic'),
                     ('t2', 'al2', 'r1', '/m/2.flac', '2.flac', 'h2', 10, 1, 'sr2', 'Silence',
                      'silence', 'Third', 'third', 'flac', 'scan', 1, 'automatic'),
                     ('t3', 'al3', 'r1', '/m/3.flac', '3.flac', 'h3', 10, 1, 'sr3', 'Song',
                      'song', 'Moved', 'moved', 'flac', 'scan', 1, 'automatic');
                 INSERT INTO local_track_artists (local_track_id, local_artist_id, position, role, credited_name)
                   VALUES
                     ('t1', 'ar-left', 0, 'artist', 'Portishead'),
                     ('t2', 'ar-right', 0, 'artist', 'Portishead'),
                     ('t3', 'ar-dest', 0, 'artist', 'New Alias');
                 INSERT INTO local_album_external_identities
                   (local_album_id, provider, release_group_mbid, release_mbid, decision_source,
                    row_revision, selected_at)
                   VALUES ('al1', 'musicbrainz', 'rg-1', 'rel-1', 'automatic', 1, 1);
                 INSERT INTO local_track_external_identities
                   (local_track_id, provider, recording_mbid, release_mbid, release_track_mbid,
                    decision_source, row_revision, selected_at)
                   VALUES ('t1', 'musicbrainz', 'rec-1', 'rel-1', 'rt-1', 'automatic', 1, 1);
                 INSERT INTO library_artist_credit_proofs
                   (local_album_id, local_track_id, subject_kind, subject_id, credit_position,
                    source_local_artist_id, local_artist_id, artist_mbid, canonical_name,
                    credited_name, release_mbid, release_track_mbid,
                    album_identity_revision, track_identity_revision, evidence_hash,
                    created_at, updated_at)
                   VALUES
                     ('al1', NULL, 'album', 'al1', 0, 'ar-left', 'ar-left',
                      '11111111-1111-4111-8111-111111111111', 'Portishead', 'Portishead',
                      'rel-1', NULL, 1, NULL,
                      'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1),
                     ('al1', 't1', 'track', 't1', 0, 'ar-left', 'ar-left',
                      '11111111-1111-4111-8111-111111111111', 'Portishead', 'Portishead',
                      'rel-1', 'rt-1', 1, 1,
                      'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 1, 1);
                 INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at)
                   VALUES ('u1', 'artist', 'ar-old', 1);
                 INSERT INTO local_artist_merge_candidates
                   (id, left_artist_id, right_artist_id, reason_code, state, created_at, updated_at)
                   VALUES
                     ('mc-1', 'ar-left', 'ar-right', 'SHARED_PROVIDER_IDENTITY', 'open', 1, 1);",
            )?;
            tx.execute(
                "INSERT INTO local_artist_merge_candidates
                   (id, left_artist_id, right_artist_id, reason_code, state, created_at, updated_at)
                   VALUES ('mc-2', 'ar-old', 'ar-dest', ?1, 'open', 1, 1)",
                params![MOVED_BY_NAME],
            )?;
            Ok::<_, DbError>(())
        })
        .unwrap();

        let loaded = db
            .read_blocking("test.reconcile_inputs", |conn| {
                inputs(conn).map_err(|e| {
                    DbError::from(rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
                })
            })
            .unwrap();

        assert_eq!(loaded.candidates.len(), 2);
        let left = loaded
            .candidates
            .iter()
            .find(|c| c.member.id == "ar-left")
            .expect("ar-left");
        assert_eq!(
            left.proof_mbids,
            vec!["11111111-1111-4111-8111-111111111111"]
        );
        assert_eq!(left.member.counts.proven_credits, 2);

        assert_eq!(loaded.shared.len(), 1);
        assert_eq!(loaded.shared[0].members[0].member.id, "ar-left");
        assert_eq!(loaded.shared[0].members[1].member.id, "ar-right");
        assert_eq!(
            loaded.shared[0].members[0].proof_mbids,
            vec!["11111111-1111-4111-8111-111111111111"]
        );
        assert_eq!(loaded.shared[0].members[0].member.counts.proven_credits, 2);

        assert_eq!(loaded.moved.len(), 1);
        assert_eq!(loaded.moved[0][0].member.id, "ar-old");
        assert_eq!(loaded.moved[0][1].member.id, "ar-dest");
    }
}
