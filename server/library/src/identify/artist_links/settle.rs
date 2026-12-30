//! Planning, settling, and auditing automatic artist links from current proofs.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::proofs::{placeholder, waits_for_document};
use crate::catalog_actions::{ActionKind, ArtistAction, record_artist_action};
use crate::catalog_revision::bump_catalog;
use crate::identify::merged_ids;
use crate::identify::sql::{ArtistEligibility, ArtistLinkSource, ROW_IDS};
use crate::identity::DecisionSource;
use crate::scan::sqlite_store::artists::SENTINEL_ARTIST_IDS;
use droppedneedle_kernel::db::savepoint;

/// A change to one row's link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkChange {
    /// The row is linked to this id, replacing the app's link it had.
    Link { artist: String, mbid: String },
    /// The app's link of the row goes.
    Unlink {
        artist: String,
        reason: UnlinkReason,
    },
}

/// Why the app's link of a row goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnlinkReason {
    /// Nothing proves the row is the id it is linked to any more.
    NotProven,
    /// Another row holds the id by a person's or v2's link.
    GaveWay,
}

impl UnlinkReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotProven => LINK_NOT_PROVEN,
            Self::GaveWay => LINK_GAVE_WAY,
        }
    }
}

/// The audit's reasons: the app linked a row its proofs and files name,
/// the app's link went because nothing proves it any more or gave way to
/// a person's link on another row, or a person set or cleared the link.
pub const LINK_PROVEN: &str = "ARTIST_LINK_PROVEN";
pub const LINK_NOT_PROVEN: &str = "ARTIST_LINK_NOT_PROVEN";
pub const LINK_GAVE_WAY: &str = "ARTIST_LINK_GAVE_WAY";
pub const LINK_SET_BY_PERSON: &str = "ARTIST_LINK_SET_BY_PERSON";
pub const LINK_CLEARED_BY_PERSON: &str = "ARTIST_LINK_CLEARED_BY_PERSON";

/// The ids row `artist` is proven to be, when it is a row that can be:
/// live, not a sentinel and not a Various Artists row.
pub(super) fn row_ids(conn: &Connection, artist: &str) -> rusqlite::Result<BTreeSet<String>> {
    conn.prepare_cached(ROW_IDS.text())?
        .query_map(params![artist], |row| row.get(0))?
        .collect()
}

/// What settling `rows` would change, by the link rule: a row with a
/// person's or v2's link is left alone; a row proven to be exactly one
/// non-placeholder id `x` is linked to it unless another row holds `x`
/// (the oldest row wins among rows settled together); any other row loses
/// the app's link, except a row proven nothing while an album crediting it
/// waits for its release's document. Reads only.
pub fn plan(conn: &Connection, rows: &[String]) -> rusqlite::Result<Vec<LinkChange>> {
    Ok(plan_rows(conn, rows)?.changes)
}

/// What settling some rows would change, and the ids that disagree on
/// them: every id of a row proven to be more than one, and for a row a
/// person or v2 linked, its link's id and ids when they name another.
struct Planned {
    changes: Vec<LinkChange>,
    conflicts: BTreeSet<String>,
}

fn plan_rows(conn: &Connection, rows: &[String]) -> rusqlite::Result<Planned> {
    struct Candidate {
        created: f64,
        artist: String,
        mbid: String,
        linked: bool,
    }
    let rows: BTreeSet<&String> = rows.iter().collect();
    let mut unlinks: BTreeMap<String, UnlinkReason> = BTreeMap::new();
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut conflicts: BTreeSet<String> = BTreeSet::new();
    for artist in rows {
        let row = conn
            .prepare_cached(crate::identify::sql::ARTIST_CREATED_AND_ELIGIBLE.text())?
            .query_row(
                params![artist, SENTINEL_ARTIST_IDS[0], SENTINEL_ARTIST_IDS[1]],
                ArtistEligibility::read,
            )
            .optional()?;
        let Some(ArtistEligibility {
            created_at: created,
            provable,
        }) = row
        else {
            continue;
        };
        let link: Option<(String, DecisionSource)> = conn
            .prepare_cached(crate::identify::sql::ARTIST_LINK_AND_SOURCE.text())?
            .query_row(params![artist], ArtistLinkSource::read)
            .map(|link| (link.provider_artist_id, link.decision_source))
            .optional()?;
        let ids = if provable {
            row_ids(conn, artist)?
        } else {
            BTreeSet::new()
        };
        if let Some((linked, source)) = &link
            && source.is_persons_choice()
        {
            if ids.iter().any(|id| id != linked) {
                conflicts.insert(linked.clone());
                conflicts.extend(ids);
            }
            continue;
        }
        if ids.len() > 1 {
            conflicts.extend(ids.iter().cloned());
        }
        let unproven = provable && ids.is_empty();
        let only = (ids.len() == 1)
            .then(|| ids.into_iter().next())
            .flatten()
            .filter(|mbid| !placeholder(mbid));
        match only {
            // The app's link gives way to a person's or v2's link to the
            // same id on another row.
            Some(mbid) if link.as_ref().is_some_and(|(linked, _)| *linked == mbid) => {
                if person_holds(conn, &mbid, artist)? {
                    unlinks.insert(artist.clone(), UnlinkReason::GaveWay);
                }
            }
            Some(mbid) => candidates.push(Candidate {
                created,
                artist: artist.clone(),
                mbid,
                linked: link.is_some(),
            }),
            None if link.is_some() && !(unproven && waits_for_document(conn, artist)?) => {
                unlinks.insert(artist.clone(), UnlinkReason::NotProven);
            }
            None => {}
        }
    }
    candidates.sort_by(|a, b| {
        a.mbid
            .cmp(&b.mbid)
            .then(a.created.total_cmp(&b.created))
            .then_with(|| a.artist.cmp(&b.artist))
    });
    let mut changes: Vec<LinkChange> = unlinks
        .iter()
        .map(|(artist, reason)| LinkChange::Unlink {
            artist: artist.clone(),
            reason: *reason,
        })
        .collect();
    // Every candidate's own link changes either way, so none of them
    // holds its old id any more.
    let moving: BTreeSet<String> = candidates
        .iter()
        .map(|candidate| candidate.artist.clone())
        .collect();
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for candidate in candidates {
        // Any other row keeping a link to the id, in whatever spelling,
        // owns it: a second link to it would clash.
        let holders: Vec<String> = conn
            .prepare_cached(crate::identify::sql::ARTISTS_LINKED_TO_MBID.text())?
            .query_map(params![candidate.mbid], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let owned = holders.iter().any(|holder| {
            *holder != candidate.artist && !unlinks.contains_key(holder) && !moving.contains(holder)
        });
        if owned || !taken.insert(candidate.mbid.clone()) {
            if candidate.linked {
                changes.push(LinkChange::Unlink {
                    artist: candidate.artist,
                    reason: UnlinkReason::NotProven,
                });
            }
        } else {
            changes.push(LinkChange::Link {
                artist: candidate.artist,
                mbid: candidate.mbid,
            });
        }
    }
    Ok(Planned { changes, conflicts })
}

/// Whether a row other than `artist` holds `mbid` by a person's or v2's
/// link.
fn person_holds(conn: &Connection, mbid: &str, artist: &str) -> rusqlite::Result<bool> {
    conn.prepare_cached(crate::identify::sql::PERSON_HOLDS.text())?
        .query_row(params![mbid, artist], |row| row.get(0))
}

/// Move the artist's `updated_at` (seconds) and revision once.
pub(crate) fn touch_artist(tx: &Transaction<'_>, artist: &str, now: f64) -> rusqlite::Result<()> {
    tx.prepare_cached(crate::identify::sql::TOUCH_ARTIST.text())?
        .execute(params![artist, crate::clock::ms(now)])?;
    Ok(())
}

/// Settle every row with an app link that holds one of `ids` through its
/// link, a credit's file id or a current proof, so a row whose files are
/// one artist but whose link is another is settled before that artist's
/// group is judged. A failure is rolled back and logged; the caller goes
/// on, and a later pass tries again.
pub(crate) fn settle_holders(
    tx: &Transaction<'_>,
    ids: &[String],
    now_ms: i64,
) -> rusqlite::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let settled = savepoint(tx, "artist_links", || {
        let mut rows: BTreeSet<String> = BTreeSet::new();
        for id in ids {
            let held = tx
                .prepare_cached(crate::identify::sql::SETTLE_HOLDERS.text())?
                .query_map(params![id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows.extend(held);
        }
        let rows: Vec<String> = rows.into_iter().collect();
        settle(tx, &rows, now_ms)
    })?;
    if let Err(error) = settled {
        if crate::scan::sqlite_store::is_interrupted(&error) {
            return Err(error);
        }
        tracing::warn!(%error, "the app's artist links could not be settled; a later pass tries again");
    }
    Ok(())
}

/// Settle the links of `rows` ([`plan`]) and apply the changes: the app's
/// links only, removals first, after a person's or v2's link to an id
/// MusicBrainz merged follows the merge. Each row whose link changed moves
/// its revision once, and the catalog moves once when anything changed.
/// The ids that disagree on a row are recorded to be checked. Returns the
/// ids newly linked.
pub fn settle(tx: &Transaction<'_>, rows: &[String], now_ms: i64) -> rusqlite::Result<Vec<String>> {
    let mut changed = merged_ids::follow_person_links(tx, rows, now_ms)?;
    let Planned { changes, conflicts } = plan_rows(tx, rows)?;
    merged_ids::nominate(tx, &conflicts, now_ms)?;
    let now = now_ms as f64 / 1000.0;
    let mut linked = Vec::new();
    for change in &changes {
        if let LinkChange::Unlink { artist, reason } = change
            && drop_app_link(tx, artist, reason.code(), now)?
        {
            changed = true;
        }
    }
    // A row taking an id another row of this settle is moving off can
    // only be linked once that row's old link is gone: remove every
    // moving row's old link before linking any.
    let mut before: BTreeMap<&str, Option<String>> = BTreeMap::new();
    for change in &changes {
        if let LinkChange::Link { artist, mbid } = change {
            before.insert(artist, app_link(tx, artist)?);
            tx.prepare_cached(crate::identify::sql::DROP_REVISABLE_LINK.text())?
                .execute(params![artist, mbid])?;
        }
    }
    for change in &changes {
        if let LinkChange::Link { artist, mbid } = change {
            let written = tx
                .prepare_cached(crate::identify::sql::WRITE_SETTLED_LINK.text())?
                .execute(params![artist, mbid, crate::clock::ms(now)])?;
            if written > 0 {
                touch_artist(tx, artist, now)?;
                let old = before.get(artist.as_str()).cloned().flatten();
                audit_link(
                    tx,
                    "system",
                    artist,
                    old.as_deref(),
                    Some(mbid),
                    LINK_PROVEN,
                    now,
                )?;
                changed = true;
                linked.push(mbid.clone());
            }
        }
    }
    if changed {
        bump_catalog(tx)?;
    }
    Ok(linked)
}

/// The id of row `artist`'s link when it is the app's own.
fn app_link(conn: &Connection, artist: &str) -> rusqlite::Result<Option<String>> {
    conn.prepare_cached(crate::identify::sql::APP_LINK.text())?
        .query_row(params![artist], |row| row.get(0))
        .optional()
}

/// Write the audit row of a change to row `artist`'s link from `before`
/// to `after` (`None` for no link), by `actor` (`system` for the app).
pub(crate) fn audit_link(
    tx: &Transaction<'_>,
    actor: &str,
    artist: &str,
    before: Option<&str>,
    after: Option<&str>,
    reason: &str,
    now: f64,
) -> rusqlite::Result<()> {
    let kind = match (before, after) {
        (None, _) => ActionKind::ArtistLinkSet,
        (Some(old), Some(new)) if old == new => ActionKind::ArtistLinkSet,
        (Some(_), Some(_)) => ActionKind::ArtistLinkMoved,
        (Some(_), None) => ActionKind::ArtistLinkRemoved,
    };
    record_artist_action(
        tx,
        ArtistAction {
            actor,
            kind,
            artist_id: artist,
            before: serde_json::json!({ "provider_artist_id": before }),
            after: serde_json::json!({ "provider_artist_id": after }),
            reason,
        },
        now,
    )?;
    Ok(())
}

/// Remove the app's link of row `artist`, if it has one: the row's
/// revision moves and the audit records why (`reason`). The one way the
/// app's link of a row goes. Returns whether a link went.
pub(crate) fn drop_app_link(
    tx: &Transaction<'_>,
    artist: &str,
    reason: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    let removed: Option<String> = tx
        .prepare_cached(crate::identify::sql::DROP_APP_LINK.text())?
        .query_row(params![artist], |row| row.get(0))
        .optional()?;
    let Some(removed) = removed else {
        return Ok(false);
    };
    touch_artist(tx, artist, now)?;
    audit_link(tx, "system", artist, Some(&removed), None, reason, now)?;
    Ok(true)
}
