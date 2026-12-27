//! Album-level artist credit proofs and staleness tracking.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use sha2::{Digest as _, Sha256};

use super::settle::settle;
use crate::corrections::continuation::accepted_release;
use crate::identify::merged_ids;
use crate::identify::sql::{
    AlbumReleaseRevision, CreditRow, MappedTrack, STALE_ALBUMS, StoredProof, WAITS_FOR_DOCUMENT,
};
use crate::identify::sqlite::stored_release;
use crate::identity::reads::release_input_hash;
use crate::matching::model::{ArtistNames, CreditedArtist, Release};
use crate::scan::sqlite_store::artists::SENTINEL_ARTIST_IDS;
use droppedneedle_kernel::db::fold_text;
use droppedneedle_kernel::db::statement::Statement;

/// How many albums, and how many linked rows, one sweep looks at.
pub const SWEEP_BATCH: usize = 50;

/// Where proving an album's artists stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreditState {
    /// The album's match is not an accepted one, or its release's
    /// document is not on file.
    WaitingForIdentity,
    /// The album's credits do not line up with the release's one for one.
    AmbiguousCreditStructure,
    /// The album's credits line up with the release's.
    Projected,
}

droppedneedle_kernel::spelled!(CreditState {
    WaitingForIdentity => "waiting_for_identity",
    AmbiguousCreditStructure => "ambiguous_credit_structure",
    Projected => "projected",
});

/// What a credit proof is for: an album credit or a track credit.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ProofSubject {
    Album,
    Track,
}

droppedneedle_kernel::spelled!(ProofSubject {
    Album => "album",
    Track => "track",
});

/// Have the next sweep work album `album` through again: which rows its
/// credits point at, the names they are credited as or an artist id they
/// hold changed in a way the stamp does not see.
pub(crate) fn mark_stale(conn: &Connection, album: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(crate::identify::sql::MARK_STALE.text())?
        .execute(params![album])?;
    Ok(())
}

/// The reason of an album whose accepted release has no document on file.
pub(crate) const RELEASE_DOCUMENT_MISSING: &str = "RELEASE_DOCUMENT_MISSING";
/// The reason of an album whose accepted release MusicBrainz answered it
/// does not have. The album is offered for identification again, and its
/// document is not asked for while the reason stands; the album's next
/// pass, after its match or credits change, sets it back to missing.
pub(crate) const RELEASE_NOT_FOUND: &str = "RELEASE_NOT_FOUND";
/// The reason of an album whose accepted release's document MusicBrainz
/// refused in a way asking again will not change (an id it refuses, a
/// redirect not followed, a document that does not read). Its document is
/// not asked for while the reason stands, as for [`RELEASE_NOT_FOUND`].
pub(crate) const RELEASE_DOCUMENT_REFUSED: &str = "RELEASE_DOCUMENT_REFUSED";

/// Whether row `artist` is credited on a live album that waits for its
/// release's document. Such an album proves nothing yet and contradicts
/// nothing, so the app's link of a row nothing proves stays meanwhile: a
/// link carried from v2 outlives the first sweep after the upgrade.
pub(super) fn waits_for_document(conn: &Connection, artist: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(WAITS_FOR_DOCUMENT.text())?.query_row(
        params![
            artist,
            RELEASE_DOCUMENT_MISSING,
            RELEASE_NOT_FOUND,
            RELEASE_DOCUMENT_REFUSED
        ],
        |row| row.get(0),
    )
}

/// Why album `album`'s document will not come ([`RELEASE_NOT_FOUND`] or
/// [`RELEASE_DOCUMENT_REFUSED`]), while its stamp is the one that answer
/// was recorded under: a pass over an unchanged match does not ask again.
fn settled_reason(conn: &Connection, album: &str) -> rusqlite::Result<Option<String>> {
    conn.prepare_cached(crate::identify::sql::SETTLED_REASON.text())?
        .query_row(
            params![album, RELEASE_NOT_FOUND, RELEASE_DOCUMENT_REFUSED],
            |row| row.get(0),
        )
        .optional()
}

/// Have the next sweep work through again every live album matched to
/// release `release_mbid` (lowercased), once its document is on file.
/// Release ids are stored as MusicBrainz gives them, with no spaces, so
/// the lookup goes through the index on `lower(release_mbid)`.
pub(crate) fn mark_release_stale(conn: &Connection, release_mbid: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(crate::identify::sql::MARK_RELEASE_STALE.text())?
        .execute(params![release_mbid])?;
    Ok(())
}

/// Up to `limit` releases whose document a live album waits for, the
/// longest wait first, leaving out any whose current document (`?2`, the
/// document version's hash) is on file already.
pub(crate) fn releases_waiting(
    conn: &Connection,
    input_hash: &str,
    limit: usize,
) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(crate::identify::sql::RELEASES_WAITING.text())?
        .query_map(
            params![RELEASE_DOCUMENT_MISSING, input_hash, limit as i64],
            |row| row.get(0),
        )?
        .collect()
}

/// Record on the albums waiting for release `release_mbid`'s (lowercased)
/// document why it will not come: `reason` is [`RELEASE_NOT_FOUND`] or
/// [`RELEASE_DOCUMENT_REFUSED`]. Returns those albums.
pub(crate) fn release_settled(
    conn: &Connection,
    release_mbid: &str,
    reason: &str,
    now_ms: i64,
) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(crate::identify::sql::RELEASE_SETTLED.text())?
        .query_map(
            params![RELEASE_DOCUMENT_MISSING, reason, now_ms, release_mbid],
            |row| row.get(0),
        )?
        .collect()
}

/// Up to `limit` albums a sweep should work through again.
pub fn stale_albums(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(STALE_ALBUMS.text())?
        .query_map(params![limit as i64, release_input_hash()], |row| {
            row.get(0)
        })?
        .collect()
}

/// Up to `limit` rows the app linked, after `cursor` in id order.
pub fn automatic_links_after(
    conn: &Connection,
    cursor: &str,
    limit: usize,
) -> rusqlite::Result<Vec<String>> {
    conn.prepare_cached(crate::identify::sql::AUTOMATIC_LINKS_FROM.text())?
        .query_map(params![cursor, limit as i64], |row| row.get(0))?
        .collect()
}

/// One credit of a side, as the catalog holds it.
struct LocalCredit {
    position: i64,
    artist: String,
    /// The name it is credited as, else the row's name.
    name: String,
    /// A live row that is neither a sentinel nor a Various Artists row.
    provable: bool,
    /// The id the credit's file holds, if any.
    file_id: Option<String>,
}

fn side_credits(
    conn: &Connection,
    statement: Statement,
    subject: &str,
) -> rusqlite::Result<Vec<LocalCredit>> {
    conn.prepare_cached(statement.text())?
        .query_map(
            params![subject, SENTINEL_ARTIST_IDS[0], SENTINEL_ARTIST_IDS[1]],
            |row| {
                let credit = CreditRow::read(row)?;
                let name = credit
                    .credited_name
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or(credit.display_name);
                Ok(LocalCredit {
                    position: credit.position,
                    artist: credit.local_artist_id,
                    name,
                    provable: credit.provable,
                    file_id: credit.artist_mbid,
                })
            },
        )?
        .collect()
}

/// The release credit's ids (lowercased, MusicBrainz's current ones),
/// when the side lines up with them: as many credits, positions in order,
/// distinct UUIDs, and no row twice.
fn lined_up(side: &[LocalCredit], ids: Vec<String>) -> Option<Vec<String>> {
    if side.is_empty() || side.len() != ids.len() {
        return None;
    }
    if side
        .iter()
        .enumerate()
        .any(|(index, credit)| credit.position != index as i64)
    {
        return None;
    }
    let rows: BTreeSet<&str> = side.iter().map(|credit| credit.artist.as_str()).collect();
    let distinct: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    let valid = ids
        .iter()
        .all(|id| id.len() == 36 && uuid::Uuid::parse_str(id).is_ok());
    (valid && distinct.len() == ids.len() && rows.len() == side.len()).then_some(ids)
}

/// Whether the credit's name is the release's for `mbid`: as credited
/// there, or one of the artist's MusicBrainz names when those are stored.
fn names_agree(
    credit: &str,
    release: &CreditedArtist,
    mbid: &str,
    names: Option<&ArtistNames>,
) -> bool {
    let folded = fold_text(credit);
    if folded.is_empty() {
        return false;
    }
    if fold_text(&release.name) == folded {
        return true;
    }
    names
        .and_then(|names| names.artists.get(mbid))
        .is_some_and(|artist| {
            fold_text(&artist.name) == folded
                || artist
                    .aliases
                    .iter()
                    .flatten()
                    .any(|alias| fold_text(&alias.name) == folded)
        })
}

/// One of MusicBrainz's special-purpose artists, given an id.
pub fn placeholder(mbid: &str) -> bool {
    droppedneedle_kernel::text::is_placeholder_artist_mbid(mbid)
}

/// One proven position, as stored.
struct Proof {
    track: Option<String>,
    subject: String,
    position: i64,
    artist: String,
    mbid: String,
    canonical: String,
    credited: String,
    sort: String,
    join: String,
    release: String,
    release_track: Option<String>,
    album_revision: i64,
    track_revision: Option<i64>,
}

impl Proof {
    fn kind(&self) -> ProofSubject {
        if self.track.is_some() {
            ProofSubject::Track
        } else {
            ProofSubject::Album
        }
    }

    fn hash(&self, album: &str) -> String {
        let parts = [
            self.kind().as_str(),
            &self.subject,
            album,
            &self.position.to_string(),
            &self.artist,
            &self.mbid,
            &self.canonical,
            &self.credited,
            &self.sort,
            &self.join,
            &self.release,
            self.release_track.as_deref().unwrap_or(""),
            &self.album_revision.to_string(),
            &self
                .track_revision
                .map(|value| value.to_string())
                .unwrap_or_default(),
        ];
        let digest = Sha256::digest(parts.join("\u{1f}").as_bytes());
        digest.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// What one side proves, position by position: `false` when it does not
/// line up. A release id MusicBrainz merged counts as the id it was merged
/// into; the names are still looked up by the document's own id.
#[allow(clippy::too_many_arguments)]
fn prove_side(
    conn: &Connection,
    side: &[LocalCredit],
    credits: &[CreditedArtist],
    names: Option<&ArtistNames>,
    subject: &str,
    track: Option<(&str, &str, i64)>,
    release: &str,
    album_revision: i64,
    out: &mut Vec<Proof>,
) -> rusqlite::Result<bool> {
    let current = credits
        .iter()
        .map(|artist| merged_ids::current_id(conn, &artist.id))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let Some(ids) = lined_up(side, current) else {
        return Ok(false);
    };
    for ((credit, artist), mbid) in side.iter().zip(credits).zip(ids) {
        let own = artist.id.trim().to_ascii_lowercase();
        if placeholder(&mbid) || !credit.provable || !names_agree(&credit.name, artist, &own, names)
        {
            continue;
        }
        out.push(Proof::of(
            credit,
            artist,
            mbid,
            names,
            subject,
            track,
            release,
            album_revision,
        ));
    }
    Ok(true)
}

impl Proof {
    /// The proof that `credit` is `artist` of the release, as `mbid`.
    #[allow(clippy::too_many_arguments)]
    fn of(
        credit: &LocalCredit,
        artist: &CreditedArtist,
        mbid: String,
        names: Option<&ArtistNames>,
        subject: &str,
        track: Option<(&str, &str, i64)>,
        release: &str,
        album_revision: i64,
    ) -> Self {
        let own = artist.id.trim().to_ascii_lowercase();
        let canonical = names
            .and_then(|names| names.artists.get(&own))
            .map(|known| known.name.clone())
            .unwrap_or_else(|| artist.name.clone());
        Self {
            track: track.map(|(id, _, _)| id.to_owned()),
            subject: subject.to_owned(),
            position: credit.position,
            artist: credit.artist.clone(),
            mbid,
            canonical,
            credited: artist.name.clone(),
            sort: artist.sort_name.clone().unwrap_or_default(),
            join: artist.join.clone(),
            release: release.to_owned(),
            release_track: track.map(|(_, release_track, _)| release_track.to_owned()),
            album_revision,
            track_revision: track.map(|(_, _, revision)| revision),
        }
    }
}

/// The album's proof of its one artist `album_artist` standing in for a
/// track side that does not line up: the file credits one artist where
/// the release credits a lead and others (guests, a duet). The credit is
/// proven to be the lead when the lead is `album_artist`, the credit's
/// name agrees with the lead and no other credit of the track, it holds
/// none of the others' names (a combined tag such as "A feat. B" proves
/// nothing), and its file holds no other id.
#[allow(clippy::too_many_arguments)]
fn stand_in(
    conn: &Connection,
    side: &[LocalCredit],
    credits: &[CreditedArtist],
    names: Option<&ArtistNames>,
    album_artist: &str,
    track: (&str, &str, i64),
    release: &str,
    album_revision: i64,
    out: &mut Vec<Proof>,
) -> rusqlite::Result<()> {
    let [credit] = side else {
        return Ok(());
    };
    let Some((lead, others)) = credits.split_first() else {
        return Ok(());
    };
    if credit.position != 0
        || !credit.provable
        || credit
            .file_id
            .as_deref()
            .is_some_and(|id| !id.eq_ignore_ascii_case(album_artist))
        || merged_ids::current_id(conn, &lead.id)? != album_artist
    {
        return Ok(());
    }
    let agrees = |artist: &CreditedArtist| {
        names_agree(
            &credit.name,
            artist,
            &artist.id.trim().to_ascii_lowercase(),
            names,
        )
    };
    let folded = fold_text(&credit.name);
    let combined = others.iter().any(|other| {
        let name = fold_text(&other.name);
        !name.is_empty() && folded.contains(&name)
    });
    if !agrees(lead) || others.iter().any(agrees) || combined {
        return Ok(());
    }
    out.push(Proof::of(
        credit,
        lead,
        album_artist.to_owned(),
        names,
        track.0,
        Some(track),
        release,
        album_revision,
    ));
    Ok(())
}

/// What an album's accepted match proves: its proofs and its state.
fn prove(
    conn: &Connection,
    album: &str,
    document: &Release,
    release: &str,
    identity_release: &str,
    album_revision: i64,
) -> rusqlite::Result<(Vec<Proof>, CreditState, &'static str)> {
    let names = document.artist_names.as_ref();
    let mut proofs = Vec::new();
    let album_side = side_credits(conn, crate::identify::sql::ALBUM_CREDIT_ROWS, album)?;
    let lines_up = prove_side(
        conn,
        &album_side,
        &document.artists,
        names,
        album,
        None,
        identity_release,
        album_revision,
        &mut proofs,
    )?;
    // The album's one artist, when its credit lines up and is proven.
    let album_artist = (lines_up && album_side.len() == 1)
        .then(|| {
            proofs
                .iter()
                .find(|proof| proof.track.is_none() && proof.position == 0)
                .map(|proof| proof.mbid.clone())
        })
        .flatten();
    let tracks: Vec<(String, String, i64)> = conn
        .prepare_cached(crate::identify::sql::PROVE.text())?
        .query_map(params![album, release], |row| {
            let track = MappedTrack::read(row)?;
            Ok((track.id, track.release_track_mbid, track.row_revision))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (track, release_track, revision) in &tracks {
        let Some(on_release) = document.tracks.iter().find(|candidate| {
            candidate
                .id
                .trim()
                .eq_ignore_ascii_case(release_track.trim())
        }) else {
            continue;
        };
        let side = side_credits(conn, crate::identify::sql::TRACK_CREDIT_ROWS, track)?;
        let mapped = (track.as_str(), release_track.as_str(), *revision);
        let track_lines_up = prove_side(
            conn,
            &side,
            &on_release.artists,
            names,
            track,
            Some(mapped),
            identity_release,
            album_revision,
            &mut proofs,
        )?;
        if !track_lines_up && let Some(album_artist) = &album_artist {
            stand_in(
                conn,
                &side,
                &on_release.artists,
                names,
                album_artist,
                mapped,
                identity_release,
                album_revision,
                &mut proofs,
            )?;
        }
    }
    Ok(if lines_up {
        (proofs, CreditState::Projected, "CREDITS_LINE_UP")
    } else {
        (
            proofs,
            CreditState::AmbiguousCreditStructure,
            "ALBUM_CREDITS_DO_NOT_LINE_UP",
        )
    })
}

/// A proof that moved, at the same credit, from one row to another and
/// still proves the same artist: the credit's row changed under it (a
/// changed sort name, say), not who the credit is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedProof {
    pub from: String,
    pub to: String,
    pub mbid: String,
}

/// What [`link_album`] found: the ids worth judging for a merge, and the
/// proofs that moved to another row.
#[derive(Debug, Default)]
pub struct Linked {
    pub ids: Vec<String>,
    pub moved: Vec<MovedProof>,
}

/// Replace the album's proofs with `proofs`, writing only what differs.
/// Returns the rows of every proof removed or changed, and the proofs that
/// moved to another row with the same id.
fn store_proofs(
    tx: &Transaction<'_>,
    album: &str,
    proofs: &[Proof],
    now_ms: i64,
) -> rusqlite::Result<(BTreeSet<String>, Vec<MovedProof>)> {
    type Key = (ProofSubject, String, i64);
    let existing: Vec<StoredProof> = tx
        .prepare_cached(crate::identify::sql::STORED_PROOFS.text())?
        .query_map(params![album], StoredProof::read)?
        .collect::<rusqlite::Result<_>>()?;
    let wanted: BTreeMap<Key, (&Proof, String)> = proofs
        .iter()
        .map(|proof| {
            (
                (proof.kind(), proof.subject.clone(), proof.position),
                (proof, proof.hash(album)),
            )
        })
        .collect();
    let mut lost = BTreeSet::new();
    let mut moved = Vec::new();
    for stored in existing {
        let key: Key = (
            stored.subject_kind,
            stored.subject_id,
            stored.credit_position,
        );
        let kept = wanted
            .get(&key)
            .is_some_and(|(_, wanted)| *wanted == stored.evidence_hash);
        if kept {
            continue;
        }
        if let (Some(from), Some((proof, _))) = (&stored.source_local_artist_id, wanted.get(&key))
            && *from != proof.artist
            && stored.artist_mbid == proof.mbid
        {
            moved.push(MovedProof {
                from: from.clone(),
                to: proof.artist.clone(),
                mbid: stored.artist_mbid,
            });
        }
        lost.extend(stored.source_local_artist_id);
        lost.insert(stored.local_artist_id);
        if !wanted.contains_key(&key) {
            tx.prepare_cached(crate::identify::sql::DROP_PROOF.text())?
                .execute(params![key.0, key.1, key.2])?;
        }
    }
    for (proof, hash) in wanted.values() {
        tx.prepare_cached(crate::identify::sql::WRITE_PROOF.text())?
            .execute(params![
                proof.kind(),
                proof.subject,
                album,
                proof.track,
                proof.position,
                proof.artist,
                proof.mbid,
                proof.canonical,
                proof.credited,
                proof.sort,
                proof.join,
                proof.release,
                proof.release_track,
                proof.album_revision,
                proof.track_revision,
                hash,
                now_ms,
            ])?;
    }
    Ok((lost, moved))
}

/// Write the album's state with its stamp, or remove it (`None`), only
/// where it differs.
fn store_state(
    tx: &Transaction<'_>,
    album: &str,
    state: Option<(CreditState, &str)>,
    now_ms: i64,
) -> rusqlite::Result<()> {
    let Some((state, reason)) = state else {
        tx.prepare_cached(crate::identify::sql::CLEAR_RECONCILIATION_STATE.text())?
            .execute(params![album])?;
        return Ok(());
    };
    let stamp: String = tx
        .prepare_cached(crate::identify::sql::STORE_STATE.text())?
        .query_row(params![album], |row| row.get(0))?;
    tx.prepare_cached(crate::identify::sql::WRITE_RECONCILIATION_STATE.text())?
        .execute(params![album, stamp, state.as_str(), reason, now_ms])?;
    Ok(())
}

/// Work out what the album's match proves about its artists, store it,
/// and settle the links of every row credited on it and of every row that
/// lost a proof. Returns the ids the album proves and the ids newly
/// linked (the groups worth judging for a merge), and the proofs that
/// moved to another row. One transaction, no file read, nothing asked of
/// any outside service.
pub fn link_album(tx: &Transaction<'_>, album: &str, now_ms: i64) -> rusqlite::Result<Linked> {
    let live: Option<bool> = tx
        .prepare_cached(crate::identify::sql::ALBUM_IS_LIVE.text())?
        .query_row(params![album], |row| row.get(0))
        .optional()?;
    let Some(live) = live else {
        return Ok(Linked::default());
    };
    let identity = if live {
        tx.prepare_cached(crate::identify::sql::ALBUM_RELEASE_AND_REVISION.text())?
            .query_row(params![album], AlbumReleaseRevision::read)
            .optional()?
    } else {
        None
    };
    let (proofs, state) = match identity {
        None => (Vec::new(), None),
        Some(identity) => match accepted_release(tx, album)? {
            None => (
                Vec::new(),
                Some((CreditState::WaitingForIdentity, "MATCH_NOT_ACCEPTED")),
            ),
            Some(release) => match stored_release(tx, &release, 0.0)? {
                // A document not on file proves nothing and contradicts
                // nothing: the album's proofs and its rows' links stay as
                // they are until it lands ([`waits_for_document`]).
                None => {
                    let reason = settled_reason(tx, album)?;
                    store_state(
                        tx,
                        album,
                        Some((
                            CreditState::WaitingForIdentity,
                            reason.as_deref().unwrap_or(RELEASE_DOCUMENT_MISSING),
                        )),
                        now_ms,
                    )?;
                    return Ok(Linked::default());
                }
                Some(document) => {
                    let (proofs, state, reason) = prove(
                        tx,
                        album,
                        &document,
                        &release,
                        identity.release_mbid.as_deref().unwrap_or(&release),
                        identity.row_revision,
                    )?;
                    (proofs, Some((state, reason)))
                }
            },
        },
    };
    let (mut rows, moved) = store_proofs(tx, album, &proofs, now_ms)?;
    store_state(tx, album, state, now_ms)?;
    let credited: Vec<String> = tx
        .prepare_cached(crate::identify::sql::ARTISTS_CREDITED_ON_ALBUM.text())?
        .query_map(params![album], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    rows.extend(credited);
    let mut ids: BTreeSet<String> = proofs.into_iter().map(|proof| proof.mbid).collect();
    ids.extend(settle(tx, &rows.into_iter().collect::<Vec<_>>(), now_ms)?);
    Ok(Linked {
        ids: ids.into_iter().collect(),
        moved,
    })
}
