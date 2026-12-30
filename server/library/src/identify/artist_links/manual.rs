//! Reading and applying person-chosen artist links with namesake join guards.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::proofs::placeholder;
use super::settle::{
    LINK_CLEARED_BY_PERSON, LINK_SET_BY_PERSON, audit_link, row_ids, settle, touch_artist,
};
use crate::catalog_revision::bump_catalog;
use crate::corrections::artist_convergence::{CREDITS_MOVED, MOVED_BY_NAME, MOVED_WITH_ID};
use crate::corrections::same_name_joins;
use crate::identify::merged_ids;
use crate::identify::sql::{ArtistLinkRow, NamedArtist};
use crate::identify::stores::StoreError;
use crate::identity::DecisionSource;
use crate::scan::naming::artist_name_key;
use crate::scan::sqlite_store::artists::{SENTINEL_ARTIST_IDS, UNKEYED_NAMES};
use droppedneedle_kernel::db::{DbError, savepoint};

/// Who decided an artist's link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkSource {
    /// The app, from the album matches and the files.
    App,
    /// A person.
    Person,
    /// A person's choice carried over from v2.
    V2,
}

impl From<DecisionSource> for LinkSource {
    fn from(source: DecisionSource) -> Self {
        match source {
            DecisionSource::Manual => Self::Person,
            DecisionSource::LegacyImport => Self::V2,
            DecisionSource::Automatic | DecisionSource::Embedded => Self::App,
        }
    }
}

/// An artist's MusicBrainz link, as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredLink {
    pub mbid: String,
    pub source: LinkSource,
    /// The person who set it, while their account exists.
    pub selected_by: Option<String>,
    /// Unix milliseconds.
    pub selected_at_ms: i64,
}

/// An artist record's link and the revision a change must name.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtistLink {
    pub artist_revision: i64,
    pub link: Option<StoredLink>,
}

/// Why a person's change to an artist's link was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkRefusal {
    /// No artist record with that id.
    NotFound,
    /// Not a MusicBrainz artist id.
    InvalidId,
    /// One of MusicBrainz's special-purpose artists.
    SpecialPurpose,
    /// A sentinel, a Various Artists record or one merged into another.
    NotLinkable,
    /// The record changed since it was read.
    Stale,
    /// The change would put the record in a group with these others (id,
    /// name): another record holds the id, or would be proven it. Records
    /// are merged by an admin, never by a person's link.
    Shared(Vec<(String, String)>),
    /// The change would let records of the record's name join, these
    /// (id, name) among them ([`without_new_join`]).
    JoinsNamesakes(Vec<(String, String)>),
    /// Only a person's or v2's link can be cleared.
    NotPersons,
}

/// A person's change to an artist's link that did not land.
#[derive(Debug)]
pub enum ArtistLinkError {
    Refused(LinkRefusal),
    Store(StoreError),
}

impl std::fmt::Display for ArtistLinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(refusal) => write!(f, "artist link refused: {refusal:?}"),
            Self::Store(error) => error.fmt(f),
        }
    }
}

impl From<DbError> for ArtistLinkError {
    fn from(error: DbError) -> Self {
        Self::Store(error.into())
    }
}

impl From<rusqlite::Error> for ArtistLinkError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<StoreError> for ArtistLinkError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Row `artist`'s link and revision; `None` when there is no such row.
pub fn artist_link(conn: &Connection, artist: &str) -> rusqlite::Result<Option<ArtistLink>> {
    let revision: Option<i64> = conn
        .prepare_cached(crate::identify::sql::ARTIST_REVISION.text())?
        .query_row(params![artist], |row| row.get(0))
        .optional()?;
    let Some(artist_revision) = revision else {
        return Ok(None);
    };
    let link = conn
        .prepare_cached(crate::identify::sql::ARTIST_LINK_WITH_SELECTOR.text())?
        .query_row(params![artist], ArtistLinkRow::read)
        .map(|link| StoredLink {
            mbid: link.provider_artist_id,
            source: LinkSource::from(link.decision_source),
            selected_by: link.id,
            selected_at_ms: link.selected_at.0,
        })
        .optional()?;
    Ok(Some(ArtistLink {
        artist_revision,
        link,
    }))
}

/// Row `artist` as a person's change finds it: its link, or a refusal
/// when it is not there or changed since `expected_revision`.
fn person_target(
    tx: &Transaction<'_>,
    artist: &str,
    expected_revision: i64,
) -> Result<(ArtistLink, bool), ArtistLinkError> {
    let provable: Option<bool> = tx
        .prepare_cached(crate::identify::sql::PERSON_TARGET.text())?
        .query_row(
            params![artist, SENTINEL_ARTIST_IDS[0], SENTINEL_ARTIST_IDS[1]],
            |row| row.get(0),
        )
        .optional()?;
    let (Some(provable), Some(current)) = (provable, artist_link(tx, artist)?) else {
        return Err(ArtistLinkError::Refused(LinkRefusal::NotFound));
    };
    if current.artist_revision != expected_revision {
        return Err(ArtistLinkError::Refused(LinkRefusal::Stale));
    }
    Ok((current, provable))
}

fn named_artist(row: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String)> {
    let found = NamedArtist::read(row)?;
    Ok((found.id, found.display_name))
}

/// The live records other than `artist` that a link of `artist` to
/// `mbid` would group it with, as (id, name), at most ten: any record
/// holding `mbid` by a link, and any record its credits' files or a
/// current proof name as `mbid`, unless a person or v2 linked that record
/// to another id.
fn sharing(conn: &Connection, artist: &str, mbid: &str) -> rusqlite::Result<Vec<(String, String)>> {
    conn.prepare_cached(crate::identify::sql::SHARING.text())?
        .query_map(
            params![mbid, artist, SENTINEL_ARTIST_IDS[0], SENTINEL_ARTIST_IDS[1]],
            named_artist,
        )?
        .collect()
}

/// The live rows an open recorded move of `artist`'s credits points at,
/// as (id, name), at most ten. While `artist` holds a link, the merge that
/// follows such a move is held back; clearing the link would let it run.
fn follows_out(conn: &Connection, artist: &str) -> rusqlite::Result<Vec<(String, String)>> {
    conn.prepare_cached(crate::identify::sql::FOLLOWS_OUT.text())?
        .query_map(
            params![artist, MOVED_BY_NAME, MOVED_WITH_ID, CREDITS_MOVED],
            named_artist,
        )?
        .collect()
}

/// The live rows waiting to follow their credits into `artist`, those
/// proven to be `mbid` when one is given, as (id, name), at most ten. A
/// link of `artist` to that id, or clearing its link, could let such a
/// merge run.
fn follows_in(
    conn: &Connection,
    artist: &str,
    mbid: Option<&str>,
) -> rusqlite::Result<Vec<(String, String)>> {
    conn.prepare_cached(crate::identify::sql::FOLLOWS_IN.text())?
        .query_map(params![artist, CREDITS_MOVED, mbid], named_artist)?
        .collect()
}

/// The records a person's link of `artist` to `mbid` would group it with
/// ([`sharing`]) or let a waiting merge fold into it ([`follows_in`]), as
/// (id, name), at most ten. A link by hand is never written while any is
/// left: merging records is an admin's.
pub(crate) fn would_group(
    conn: &Connection,
    artist: &str,
    mbid: &str,
) -> rusqlite::Result<Vec<(String, String)>> {
    let mut others: BTreeSet<(String, String)> = sharing(conn, artist, mbid)?.into_iter().collect();
    others.extend(follows_in(conn, artist, Some(mbid))?);
    Ok(others.into_iter().take(10).collect())
}

/// The records of `artist`'s name, `artist` among them, that the
/// same-name rule joins as things stand, as (id, name): the live ordinary
/// records of its folded name whose names have its `artist_name_key`, as
/// the run end's join groups them.
fn joined_namesakes(
    tx: &Transaction<'_>,
    artist: &str,
) -> rusqlite::Result<BTreeSet<(String, String)>> {
    let Some(own) = tx
        .prepare_cached(crate::identify::sql::ARTIST_NAME_FOLDED.text())?
        .query_row(
            params![artist, SENTINEL_ARTIST_IDS[0], SENTINEL_ARTIST_IDS[1]],
            crate::identify::sql::ArtistNameFolded::read,
        )
        .optional()?
    else {
        return Ok(BTreeSet::new());
    };
    let key = artist_name_key(&own.display_name);
    if key.is_empty() || UNKEYED_NAMES.contains(&key.as_str()) {
        return Ok(BTreeSet::new());
    }
    let Some(group) =
        crate::corrections::artist_convergence::namesake_groups(tx, &own.folded_name)?.remove(&key)
    else {
        return Ok(BTreeSet::new());
    };
    if group.len() < 2 {
        return Ok(BTreeSet::new());
    }
    let ids: Vec<String> = group.iter().map(|(id, _)| id.clone()).collect();
    let joined = same_name_joins(tx, &ids)?;
    Ok(group
        .into_iter()
        .filter(|(id, _)| joined.contains(id))
        .collect())
}

/// Why [`without_new_join`] took a change back.
enum TakenBack<E> {
    /// It would let these records join.
    Joins(Vec<(String, String)>),
    /// It failed.
    Failed(E),
}

/// Make a person's `change` to row `artist`'s link, and take it back with
/// everything it wrote when it lets a record of the row's name join where
/// none joined before: a link set or cleared by hand never starts a merge.
/// A change taken back answers the records the join would take in besides
/// `artist`, at most ten.
pub(crate) fn without_new_join<T, E: From<rusqlite::Error>>(
    tx: &Transaction<'_>,
    artist: &str,
    change: impl FnOnce() -> Result<T, E>,
) -> Result<Result<T, Vec<(String, String)>>, E> {
    let before = joined_namesakes(tx, artist)?;
    let kept = savepoint(tx, "artist_link_by_person", || {
        let changed = change().map_err(TakenBack::Failed)?;
        let after =
            joined_namesakes(tx, artist).map_err(|error| TakenBack::Failed(error.into()))?;
        if after.iter().any(|member| !before.contains(member)) {
            return Err(TakenBack::Joins(
                after
                    .into_iter()
                    .filter(|(id, _)| id != artist)
                    .take(10)
                    .collect(),
            ));
        }
        Ok(changed)
    })?;
    match kept {
        Ok(changed) => Ok(Ok(changed)),
        Err(TakenBack::Joins(others)) => Ok(Err(others)),
        Err(TakenBack::Failed(error)) => Err(error),
    }
}

/// [`without_new_join`] for a person's change through the routes, its
/// refusal [`LinkRefusal::JoinsNamesakes`].
fn refused_if_joining<T>(
    tx: &Transaction<'_>,
    artist: &str,
    change: impl FnOnce() -> Result<T, ArtistLinkError>,
) -> Result<T, ArtistLinkError> {
    without_new_join(tx, artist, change)?
        .map_err(|others| ArtistLinkError::Refused(LinkRefusal::JoinsNamesakes(others)))
}

/// A person links row `artist` to MusicBrainz artist `raw_mbid`. The id
/// is read lowercased, an id MusicBrainz merged as the one it was merged
/// into, and stored as the person's (`manual`), which the app's settling
/// never moves. A link that would group the row with another record
/// ([`would_group`]), or let records of its name join
/// ([`without_new_join`]), is refused: merging records is an admin's.
/// Returns the row's link after.
pub fn set_by_person(
    tx: &Transaction<'_>,
    artist: &str,
    raw_mbid: &str,
    expected_revision: i64,
    user_id: &str,
    now_ms: i64,
) -> Result<ArtistLink, ArtistLinkError> {
    let refused = |refusal| Err(ArtistLinkError::Refused(refusal));
    let mbid = raw_mbid.trim().to_ascii_lowercase();
    if mbid.len() != 36 || uuid::Uuid::parse_str(&mbid).is_err() {
        return refused(LinkRefusal::InvalidId);
    }
    let mbid = merged_ids::current_id(tx, &mbid)?;
    if placeholder(&mbid) {
        return refused(LinkRefusal::SpecialPurpose);
    }
    let (current, provable) = person_target(tx, artist, expected_revision)?;
    if !provable {
        return refused(LinkRefusal::NotLinkable);
    }
    let before = current.link.as_ref();
    if before.is_some_and(|link| link.mbid == mbid && link.source != LinkSource::App) {
        return Ok(current);
    }
    let others = would_group(tx, artist, &mbid)?;
    if !others.is_empty() {
        return refused(LinkRefusal::Shared(others));
    }
    let now = now_ms as f64 / 1000.0;
    refused_if_joining(tx, artist, || {
        tx.prepare_cached(crate::identify::sql::SET_BY_PERSON.text())?
            .execute(params![artist, mbid, user_id, crate::clock::ms(now)])?;
        touch_artist(tx, artist, now)?;
        audit_link(
            tx,
            user_id,
            artist,
            before.map(|link| link.mbid.as_str()),
            Some(&mbid),
            LINK_SET_BY_PERSON,
            now,
        )?;
        bump_catalog(tx)?;
        artist_link(tx, artist)?.ok_or(ArtistLinkError::Refused(LinkRefusal::NotFound))
    })
}

/// A person clears row `artist`'s link, set by a person or carried from
/// v2, and the row is settled again at once, so the app's own link comes
/// back where the album matches and files prove one. A clear after which
/// the row would be proven an id another record holds, or that its files
/// or proofs name, that would free a recorded move of credits to merge it
/// into another record or another record into it, or that lets records of
/// its name join ([`without_new_join`]), is refused: merging records is an
/// admin's. Returns the row's link after.
pub fn clear_by_person(
    tx: &Transaction<'_>,
    artist: &str,
    expected_revision: i64,
    user_id: &str,
    now_ms: i64,
) -> Result<ArtistLink, ArtistLinkError> {
    let (current, provable) = person_target(tx, artist, expected_revision)?;
    let Some(link) = current.link.filter(|link| link.source != LinkSource::App) else {
        return Err(ArtistLinkError::Refused(LinkRefusal::NotPersons));
    };
    let mut others: BTreeSet<(String, String)> = follows_out(tx, artist)?.into_iter().collect();
    others.extend(follows_in(tx, artist, None)?);
    if provable {
        for id in row_ids(tx, artist)? {
            if !placeholder(&id) {
                others.extend(sharing(tx, artist, &id)?);
            }
        }
    }
    if !others.is_empty() {
        return Err(ArtistLinkError::Refused(LinkRefusal::Shared(
            others.into_iter().take(10).collect(),
        )));
    }
    let now = now_ms as f64 / 1000.0;
    refused_if_joining(tx, artist, || {
        tx.prepare_cached(crate::identify::sql::CLEAR_BY_PERSON.text())?
            .execute(params![artist])?;
        touch_artist(tx, artist, now)?;
        audit_link(
            tx,
            user_id,
            artist,
            Some(&link.mbid),
            None,
            LINK_CLEARED_BY_PERSON,
            now,
        )?;
        bump_catalog(tx)?;
        settle(tx, &[artist.to_owned()], now_ms)?;
        artist_link(tx, artist)?.ok_or(ArtistLinkError::Refused(LinkRefusal::NotFound))
    })
}
