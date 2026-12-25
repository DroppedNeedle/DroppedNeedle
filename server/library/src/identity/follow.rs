//! Two rows of one album, and which match survives: a scan that follows a
//! retag onto a new row, and a merge of two rows across scans.
//!
//! Nothing automatic picks between two different choices people made: both
//! settles refuse before writing. Otherwise a person's match beats an
//! automatic one, and the match that moves takes a revision neither row
//! has had, so nothing kept for either row reads as current against it.
//!
//! A person's decline (they took the match off, or an automatic edition
//! was undone with nothing put back) belongs to the files and follows them
//! to the row that keeps them. An automatic match found for them meanwhile
//! is dropped, with no undo: it would only bring back what they declined.
//! Only a person's match ends a decline.

use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use super::automatic::clear_all_release_rows;
use super::remap::{RemapOrigin, queue_placement, queue_remap};
use super::sql;
use super::{DecisionSource, DeclineReason, PROVIDER, Rows, decline_reason, delete_album_row};
use crate::catalog_revision::raise_catalog;
use crate::identify::queue::bump_identification_stream;

/// An album's match, as far as settling two rows of one album reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AlbumMatch {
    release_group: String,
    /// `None` for a match that names only the release group.
    release: Option<String>,
    source: DecisionSource,
}

impl AlbumMatch {
    fn of(conn: &Connection, album_id: &str) -> rusqlite::Result<Option<Self>> {
        conn.prepare_cached(sql::MATCH_OF.text())?
            .query_row(params![album_id, PROVIDER], |row| {
                Ok(Self {
                    release_group: row.get(0)?,
                    release: row.get(1)?,
                    source: row.get(2)?,
                })
            })
            .optional()
    }

    /// Automatic and embedded matches stay revisable. A person's is one
    /// made by hand or one carried over from v2.
    fn revisable(&self) -> bool {
        self.source.is_revisable()
    }

    /// Whether this match and `other`, both a person's, are two different
    /// choices.
    ///
    /// A match carried over from v2 may name only the release group: a
    /// release of that group on the other row is the same album, said more
    /// exactly. A match a person made with no release is "leave unmanaged"
    /// or a custom edition, a decision of its own: a release on the other
    /// row is a different choice even within the group. Otherwise the two
    /// are the same when they name the same group and the same release.
    fn differs_from(&self, other: &Self) -> bool {
        if self.release_group != other.release_group {
            return true;
        }
        // Only a v2 choice may name the group alone and mean the release.
        let imported = |chosen: &Self| chosen.source == DecisionSource::LegacyImport;
        match (&self.release, &other.release) {
            (None, Some(_)) => !imported(self),
            (Some(_), None) => !imported(other),
            (mine, theirs) => mine != theirs,
        }
    }
}

/// Whether two rows of one album each hold a match a person chose (or an
/// imported one) and the two are different choices
/// ([`AlbumMatch::differs_from`]). Nothing automatic picks between two
/// people's choices.
pub(crate) fn chosen_matches_differ(
    conn: &Connection,
    album_id: &str,
    other_album_id: &str,
) -> rusqlite::Result<bool> {
    let (Some(one), Some(other)) = (
        AlbumMatch::of(conn, album_id)?,
        AlbumMatch::of(conn, other_album_id)?,
    ) else {
        return Ok(false);
    };
    Ok(!one.revisable() && !other.revisable() && one.differs_from(&other))
}

/// Whether the album's match is a release someone chose: made by a person
/// or carried over from v2, and naming a release. An automatic match does
/// not count, though it names a release too.
pub(crate) fn release_chosen(conn: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    Ok(AlbumMatch::of(conn, album_id)?
        .is_some_and(|chosen| chosen.source.is_persons_choice() && chosen.release.is_some()))
}

/// Whether the album's match is one a person chose or v2 carried, naming
/// a release or not ("leave unmanaged" and a custom edition name none).
pub(crate) fn match_chosen(conn: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    Ok(AlbumMatch::of(conn, album_id)?.is_some_and(|chosen| !chosen.revisable()))
}

/// Effective standing of one local album row when settling two rows of an
/// album. Defensive precedence if a corrupt row ever holds both a revisable
/// identity and a decline flag: `Persons > Declined > Revisable > None`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AlbumStanding {
    None,
    Revisable(AlbumMatch),
    Declined(DeclineReason),
    Persons(AlbumMatch),
}

impl AlbumStanding {
    fn of(conn: &Connection, album_id: &str) -> rusqlite::Result<Self> {
        let matched = AlbumMatch::of(conn, album_id)?;
        let decline = decline_reason(conn, album_id)?;
        Ok(match (matched, decline) {
            (Some(m), _) if !m.revisable() => Self::Persons(m),
            (_, Some(reason)) => Self::Declined(reason),
            (Some(m), None) => Self::Revisable(m),
            (None, None) => Self::None,
        })
    }
}

/// Direction of settlement between `src` (retired/gone) and `dst` (surviving).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettleMode {
    /// `old` -> `new` across scans or pair join (`new` is newer; keeps
    /// `Revisable` on tie).
    RetagMerge,
    /// `gone` -> `kept` during scan follow (`gone` is newer; replaces
    /// `Revisable` on tie).
    Follow,
}

/// What happens to pending identification reviews already open on `dst`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DstReviews {
    LeaveAlone,
    Drop,
    Dismiss,
}

/// Concrete match and decline transition selected by [`resolve_two_rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum MatchAction {
    /// Leave `dst` as is (and delete `src`'s match row if requested).
    KeepDst { delete_src_match: bool },
    /// Move `src`'s match (with its match state and remap) onto `dst`.
    CarryMatch { chosen: bool },
    /// Move (or copy in split) `src`'s decline onto `dst`, dropping `dst`'s
    /// revisable match when present.
    CarryDecline {
        drop_dst_revisable: Option<AlbumMatch>,
    },
    /// Keep `dst`'s decline and drop `src`'s revisable match and its track
    /// rows on both albums.
    DropSrcRevisableForDstDecline(AlbumMatch),
}

/// Pure settlement plan for two rows of one album.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SettlementPlan {
    action: MatchAction,
    dst_reviews: DstReviews,
    /// True iff `dst` ends in `AlbumStanding::Declined(_)`.
    dst_ends_declined: bool,
    /// True iff `dst`'s match or decline row changes.
    dst_standing_changes: bool,
}

/// Two differing person-chosen matches cannot be reconciled automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refused;

/// Pure algebraic decision function covering all 5x5 standing pairs across
/// both [`SettleMode::RetagMerge`] and [`SettleMode::Follow`].
///
/// Precedence lattice:
/// 1. `Persons` vs differing `Persons` -> `Err(Refused)`.
/// 2. `Persons` vs equal `Persons` -> keep release-naming row over group-only
///    `legacy_import`; on tie keep `dst`.
/// 3. `Persons` beats `Declined`, `Revisable`, and `None`, dismissing `dst`'s
///    pending reviews when moving onto `dst`.
/// 4. `Declined` vs `Declined` -> `DetachedByPerson` outranks
///    `AutomaticEditionUndone`; on tie or weaker `src`, keep `dst` untouched
///    (preserving `dst`'s candidates and live `AUTOMATIC_EDITION_CLEARED_TO_REVIEW`).
/// 5. `Declined` beats `Revisable` and `None`.
/// 6. `Revisable` vs `Revisable` -> `Follow` takes `src` (`gone`, newer);
///    `RetagMerge` keeps `dst` (`new`, newer).
/// 7. `Revisable` beats `None`.
fn resolve_two_rows(
    src: AlbumStanding,
    dst: AlbumStanding,
    mode: SettleMode,
) -> Result<SettlementPlan, Refused> {
    use AlbumStanding::{Declined, None, Persons, Revisable};
    match (src, dst) {
        (Persons(s), Persons(d)) => {
            if s.differs_from(&d) {
                return Err(Refused);
            }
            if d.release.is_none()
                && d.source == DecisionSource::LegacyImport
                && s.release.is_some()
            {
                Ok(SettlementPlan {
                    action: MatchAction::CarryMatch { chosen: true },
                    dst_reviews: DstReviews::Dismiss,
                    dst_ends_declined: false,
                    dst_standing_changes: true,
                })
            } else {
                Ok(SettlementPlan {
                    action: MatchAction::KeepDst {
                        delete_src_match: true,
                    },
                    dst_reviews: DstReviews::LeaveAlone,
                    dst_ends_declined: false,
                    dst_standing_changes: false,
                })
            }
        }
        (Persons(_), _) => Ok(SettlementPlan {
            action: MatchAction::CarryMatch { chosen: true },
            dst_reviews: DstReviews::Dismiss,
            dst_ends_declined: false,
            dst_standing_changes: true,
        }),
        (src, Persons(_)) => Ok(SettlementPlan {
            action: MatchAction::KeepDst {
                delete_src_match: matches!(src, Revisable(_)),
            },
            dst_reviews: DstReviews::LeaveAlone,
            dst_ends_declined: false,
            dst_standing_changes: false,
        }),
        (Declined(sr), Declined(dr)) => {
            if sr > dr {
                Ok(SettlementPlan {
                    action: MatchAction::CarryDecline {
                        drop_dst_revisable: Option::None,
                    },
                    dst_reviews: DstReviews::Drop,
                    dst_ends_declined: true,
                    dst_standing_changes: true,
                })
            } else {
                Ok(SettlementPlan {
                    action: MatchAction::KeepDst {
                        delete_src_match: false,
                    },
                    dst_reviews: DstReviews::LeaveAlone,
                    dst_ends_declined: true,
                    dst_standing_changes: false,
                })
            }
        }
        (Declined(_), Revisable(d)) => Ok(SettlementPlan {
            action: MatchAction::CarryDecline {
                drop_dst_revisable: Some(d),
            },
            dst_reviews: DstReviews::Drop,
            dst_ends_declined: true,
            dst_standing_changes: true,
        }),
        (Declined(_), None) => Ok(SettlementPlan {
            action: MatchAction::CarryDecline {
                drop_dst_revisable: Option::None,
            },
            dst_reviews: DstReviews::Drop,
            dst_ends_declined: true,
            dst_standing_changes: true,
        }),
        (Revisable(s), Declined(_)) => Ok(SettlementPlan {
            action: MatchAction::DropSrcRevisableForDstDecline(s),
            dst_reviews: DstReviews::LeaveAlone,
            dst_ends_declined: true,
            dst_standing_changes: false,
        }),
        (None, Declined(_)) => Ok(SettlementPlan {
            action: MatchAction::KeepDst {
                delete_src_match: false,
            },
            dst_reviews: DstReviews::LeaveAlone,
            dst_ends_declined: true,
            dst_standing_changes: false,
        }),
        (Revisable(_), None) => Ok(SettlementPlan {
            action: MatchAction::CarryMatch { chosen: false },
            dst_reviews: DstReviews::Drop,
            dst_ends_declined: false,
            dst_standing_changes: true,
        }),
        (Revisable(_), Revisable(_)) => match mode {
            SettleMode::Follow => Ok(SettlementPlan {
                action: MatchAction::CarryMatch { chosen: false },
                dst_reviews: DstReviews::Drop,
                dst_ends_declined: false,
                dst_standing_changes: true,
            }),
            SettleMode::RetagMerge => Ok(SettlementPlan {
                action: MatchAction::KeepDst {
                    delete_src_match: false,
                },
                dst_reviews: DstReviews::LeaveAlone,
                dst_ends_declined: false,
                dst_standing_changes: false,
            }),
        },
        (None, Revisable(_) | None) => Ok(SettlementPlan {
            action: MatchAction::KeepDst {
                delete_src_match: false,
            },
            dst_reviews: DstReviews::LeaveAlone,
            dst_ends_declined: false,
            dst_standing_changes: false,
        }),
    }
}

/// Drop the automatic match of `match_album` because a person declined
/// the album its files now belong to: the match row with both its undo
/// rows, and on every album in `albums_with_files` the automatic track rows
/// on its release (whatever each file's availability; rows the tags carried
/// leave the release and keep their recording).
fn drop_for_decline(
    tx: &Transaction<'_>,
    match_album: &str,
    albums_with_files: &[&str],
    release: Option<&str>,
    now: f64,
) -> rusqlite::Result<()> {
    delete_album_row(tx, match_album, Rows::Any)?;
    if let Some(release) = release {
        for album in albums_with_files {
            clear_all_release_rows(tx, album, release, now)?;
        }
    }
    Ok(())
}

/// Drop any stray revisable album row on `album` (and if it named a release,
/// clean its track rows across `albums_with_files`) when `album` carries a
/// person's decline.
fn drop_stray_revisable_on_declined(
    tx: &Transaction<'_>,
    album: &str,
    albums_with_files: &[&str],
    now: f64,
) -> rusqlite::Result<()> {
    if let Some(found) = AlbumMatch::of(tx, album)?
        && found.revisable()
    {
        drop_for_decline(tx, album, albums_with_files, found.release.as_deref(), now)?;
    }
    Ok(())
}

/// The two rows hold different chosen matches: the caller keeps both.
fn refused() -> rusqlite::Error {
    rusqlite::Error::InvalidParameterName("the two rows hold different chosen matches".to_owned())
}

/// Shared settlement executor for both [`settle_followed_match`] and
/// [`settle_merged_match`].
fn apply_settlement(
    tx: &Transaction<'_>,
    src: &str,
    dst: &str,
    mode: SettleMode,
    now: f64,
) -> rusqlite::Result<SettlementPlan> {
    let plan = resolve_two_rows(
        AlbumStanding::of(tx, src)?,
        AlbumStanding::of(tx, dst)?,
        mode,
    )
    .map_err(|Refused| refused())?;
    let managed_on_src = if mode == SettleMode::Follow {
        tx.prepare_cached(sql::MANAGEMENT_QUEUED.text())?
            .query_row(params![src], |row| row.get(0))?
    } else {
        false
    };
    let mut reviews = tx
        .prepare_cached(sql::MOVE_CLOSED_REVIEWS.text())?
        .execute(params![src, dst])?;
    reviews += tx
        .prepare_cached(sql::DROP_REVIEWS.text())?
        .execute(params![src])?;
    reviews += match plan.dst_reviews {
        DstReviews::LeaveAlone => 0,
        DstReviews::Drop => tx
            .prepare_cached(sql::DROP_PENDING_REVIEWS.text())?
            .execute(params![dst])?,
        DstReviews::Dismiss => tx
            .prepare_cached(sql::DISMISS_PENDING_REVIEWS.text())?
            .execute(params![dst, crate::clock::ms(now)])?,
    };
    match &plan.action {
        MatchAction::CarryDecline { drop_dst_revisable } => {
            if let Some(dropped) = drop_dst_revisable {
                drop_for_decline(tx, dst, &[src, dst], dropped.release.as_deref(), now)?;
            } else {
                drop_stray_revisable_on_declined(tx, dst, &[src, dst], now)?;
            }
            drop_stray_revisable_on_declined(tx, src, &[src, dst], now)?;
            tx.prepare_cached(sql::CLEAR_FLAG.text())?
                .execute(params![dst])?;
            tx.prepare_cached(sql::MOVE_MATCH_STATE.text())?
                .execute(params![src, dst])?;
        }
        MatchAction::DropSrcRevisableForDstDecline(dropped) => {
            drop_for_decline(tx, src, &[src, dst], dropped.release.as_deref(), now)?;
            drop_stray_revisable_on_declined(tx, dst, &[src, dst], now)?;
        }
        MatchAction::CarryMatch { chosen } => {
            carry_match(tx, src, dst, *chosen, now)?;
        }
        MatchAction::KeepDst { delete_src_match } => {
            if *delete_src_match {
                delete_album_row(tx, src, Rows::Any)?;
            }
            if plan.dst_ends_declined {
                drop_stray_revisable_on_declined(tx, src, &[src, dst], now)?;
                drop_stray_revisable_on_declined(tx, dst, &[src, dst], now)?;
            }
        }
    }
    if plan.dst_ends_declined {
        for statement in [sql::DROP_REMAP, sql::DROP_CUSTOM] {
            tx.prepare_cached(statement.text())?.execute(params![dst])?;
        }
        crate::management::automatic::drop_unstamped(tx, dst)?;
    } else if mode == SettleMode::Follow
        && (managed_on_src || matches!(plan.action, MatchAction::CarryMatch { .. }))
    {
        crate::management::automatic::queue(tx, dst, now)?;
    }
    if reviews > 0 {
        bump_identification_stream(tx)?;
    }
    queue_placement(tx, dst, now)?;
    Ok(plan)
}

/// Settle the matches of two rows of one album before `gone` is deleted
/// and `kept` carries on: a scan made `gone` for the album while it was
/// being retagged, and a match or a review landed on it before the scan
/// had read the rest. When each row holds a match a person chose and the
/// two differ ([`chosen_matches_differ`]) it is refused with an error,
/// before anything is written: the caller keeps both rows.
///
/// Precedence follows [`resolve_two_rows`] in [`SettleMode::Follow`]:
/// `Persons > Declined (DetachedByPerson > AutomaticEditionUndone) > Revisable > None`.
pub(crate) fn settle_followed_match(
    tx: &Transaction<'_>,
    gone: &str,
    kept: &str,
    now: f64,
) -> rusqlite::Result<()> {
    apply_settlement(tx, gone, kept, SettleMode::Follow, now)?;
    Ok(())
}

/// Put the match of `from` on `to`, with its source, its chooser and its
/// "unsure" flag, at a revision neither album has had. The match on `to` and
/// what was made for it go. A person's match (`chosen`) keeps the remap
/// still waiting to place it on the files. What is left on `from` is the
/// caller's.
fn carry_match(
    tx: &Transaction<'_>,
    from: &str,
    to: &str,
    chosen: bool,
    now: f64,
) -> rusqlite::Result<()> {
    let remap: Option<(String, Option<String>, RemapOrigin)> = tx
        .prepare_cached(sql::REMAP_TO_CARRY.text())?
        .query_row(params![from], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?
        .filter(|_| chosen);
    let revision: i64 = tx
        .prepare_cached(sql::SHARED_REVISION.text())?
        .query_row(params![from, to], |row| row.get(0))?;
    raise_catalog(tx, revision)?;
    for statement in [
        sql::DELETE_ALBUM_ROWS,
        sql::CLEAR_FLAG,
        sql::FORGET_CHOICE_UNDO,
        sql::FORGET_AUTOMATIC_UNDO,
        sql::DROP_REMAP,
    ] {
        tx.prepare_cached(statement.text())?.execute(params![to])?;
    }
    tx.prepare_cached(sql::CARRY_ALBUM_ROW.text())?
        .execute(params![from, to])?;
    tx.prepare_cached(sql::MOVE_MATCH_STATE.text())?
        .execute(params![from, to])?;
    if let Some((release, chosen_by, origin)) = remap {
        queue_remap(tx, to, &release, chosen_by.as_deref(), now)?;
        tx.prepare_cached(sql::SET_REMAP_ORIGIN.text())?
            .execute(params![to, origin.as_str()])?;
    }
    Ok(())
}

/// Whether merging `old` into `new` puts the old row's match on `new`
/// ([`settle_merged_match`]).
pub(crate) fn merge_moves_match(conn: &Connection, old: &str, new: &str) -> rusqlite::Result<bool> {
    Ok(matches!(
        resolve_two_rows(
            AlbumStanding::of(conn, old)?,
            AlbumStanding::of(conn, new)?,
            SettleMode::RetagMerge,
        ),
        Ok(SettlementPlan {
            action: MatchAction::CarryMatch { .. },
            ..
        })
    ))
}

/// What merging `old` into `new` does with a person's decline on `old`
/// ([`merge_carried_decline`]).
pub(crate) struct CarriedDecline {
    /// The automatic match on `new` the decline drops.
    pub(crate) dropped: Option<DroppedMatch>,
}

/// An automatic match dropped for a person's decline.
#[derive(serde::Serialize)]
pub(crate) struct DroppedMatch {
    pub(crate) release_group_mbid: String,
    pub(crate) release_mbid: Option<String>,
}

/// Whether merging `old` into `new` carries a person's decline onto `new`
/// ([`settle_merged_match`]): `old` carries a decline that outranks `new`'s
/// standing (never downgrading or duplicating an equal/stronger decline on
/// `new`, and never overriding a person's match on `new`).
pub(crate) fn merge_carried_decline(
    conn: &Connection,
    old: &str,
    new: &str,
) -> rusqlite::Result<Option<CarriedDecline>> {
    Ok(
        match resolve_two_rows(
            AlbumStanding::of(conn, old)?,
            AlbumStanding::of(conn, new)?,
            SettleMode::RetagMerge,
        ) {
            Ok(SettlementPlan {
                action: MatchAction::CarryDecline { drop_dst_revisable },
                ..
            }) => Some(CarriedDecline {
                dropped: drop_dst_revisable.map(|staying| DroppedMatch {
                    release_group_mbid: staying.release_group,
                    release_mbid: staying.release,
                }),
            }),
            _ => None,
        },
    )
}

/// Make way on `new` for a decline `carried` onto it: the automatic match
/// it drops goes ([`drop_for_decline`]), and so do the reviews waiting on
/// `new`, which a person's decline answers. Returns how many reviews went.
fn take_decline(
    tx: &Transaction<'_>,
    carried: &CarriedDecline,
    new: &str,
    now: f64,
) -> rusqlite::Result<usize> {
    if let Some(dropped) = &carried.dropped {
        drop_for_decline(tx, new, &[new], dropped.release_mbid.as_deref(), now)?;
    } else {
        drop_stray_revisable_on_declined(tx, new, &[new], now)?;
    }
    tx.prepare_cached(sql::DROP_PENDING_REVIEWS.text())?
        .execute(params![new])
}

/// Give the first half of a retag, `new`, the decline of the album it
/// came from, `old`, which still holds the rest: a copy of the flag, as
/// [`merge_carried_decline`] decides, with the automatic match it drops,
/// any queued placement, active custom edition, unstamped automatic
/// management queue row, and the reviews waiting on `new` gone
/// ([`take_decline`]). Returns whether it copied one.
pub(crate) fn copy_decline_to_first_half(
    tx: &Transaction<'_>,
    old: &str,
    new: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    let Some(carried) = merge_carried_decline(tx, old, new)? else {
        return Ok(false);
    };
    let reviews = take_decline(tx, &carried, new, now)?;
    tx.prepare_cached(sql::COPY_MATCH_STATE.text())?
        .execute(params![old, new])?;
    for statement in [sql::DROP_REMAP, sql::DROP_CUSTOM] {
        tx.prepare_cached(statement.text())?.execute(params![new])?;
    }
    crate::management::automatic::drop_unstamped(tx, new)?;
    if reviews > 0 {
        bump_identification_stream(tx)?;
    }
    Ok(true)
}

/// Settle the matches of two rows of one album when `old` is merged into
/// `new` across two scans: the files left `old` in an earlier scan and sit
/// on `new`, which stays. Precedence follows [`resolve_two_rows`] in
/// [`SettleMode::RetagMerge`]. Returns whether the match or the decline on
/// `new` changed.
pub(crate) fn settle_merged_match(
    tx: &Transaction<'_>,
    old: &str,
    new: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    Ok(apply_settlement(tx, old, new, SettleMode::RetagMerge, now)?.dst_standing_changes)
}

#[cfg(test)]
mod tests {
    use droppedneedle_kernel::db::{Db, DbError, Lane};
    use droppedneedle_kernel::test_support::{ScratchDir, template};

    use super::*;

    fn test_db(label: &str) -> (ScratchDir, Db) {
        let dir = ScratchDir::new(label).unwrap();
        let path = dir.path().join("app.db");
        template::copy_to(&path).unwrap();
        let db = Db::open_for_tests(&path).unwrap();
        (dir, db)
    }

    fn flag(conn: &Connection, album: &str) -> Option<String> {
        conn.query_row(
            "SELECT reason_code FROM library_album_match_state WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
    }

    fn matched(conn: &Connection, album: &str) -> Option<String> {
        conn.query_row(
            "SELECT decision_source || ' ' || COALESCE(release_mbid, '-') \
             FROM local_album_external_identities WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .optional()
        .unwrap()
    }

    fn pending_reviews(conn: &Connection, album: &str) -> Vec<(String, String)> {
        conn.prepare(
            "SELECT id, reason_code FROM library_identify_reviews \
             WHERE local_album_id = ?1 AND state = 'pending' ORDER BY id",
        )
        .unwrap()
        .query_map([album], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
    }

    fn mgmt_queued(conn: &Connection, album: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM library_management_automatic_queue WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn seed_album(tx: &Transaction<'_>, id: &str) {
        tx.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             (?1, 'r', ?1, 'T', 't', '00000000-0000-4000-8000-000000000002', 'automatic', 1, 1)",
            [id],
        )
        .unwrap();
    }

    fn seed_track(tx: &Transaction<'_>, id: &str, album: &str, availability: &str) {
        tx.execute(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES \
             (?1, ?2, 'r', ?1, ?1, ?1, 0, 0, '0:0', 'S', 's', 'T', 't', 'flac', ?3, 'scan', 0, \
              'automatic')",
            params![id, album, availability],
        )
        .unwrap();
    }

    #[test]
    fn resolve_two_rows_covers_all_50_cells_and_persons_subcases() {
        use AlbumStanding::{Declined, None, Persons, Revisable};
        use DeclineReason::{AutomaticEditionUndone as Undo, DetachedByPerson as Det};
        use DstReviews::{Dismiss, Drop, LeaveAlone};
        use MatchAction::{CarryDecline, CarryMatch, DropSrcRevisableForDstDecline, KeepDst};
        use SettleMode::{Follow, RetagMerge};

        let rev_src = AlbumMatch {
            release_group: "rg-s".to_owned(),
            release: Some("rel-s".to_owned()),
            source: DecisionSource::Automatic,
        };
        let rev_dst = AlbumMatch {
            release_group: "rg-d".to_owned(),
            release: Some("rel-d".to_owned()),
            source: DecisionSource::Embedded,
        };
        let person_a = AlbumMatch {
            release_group: "rg-a".to_owned(),
            release: Some("rel-a".to_owned()),
            source: DecisionSource::Manual,
        };
        let person_b = AlbumMatch {
            release_group: "rg-b".to_owned(),
            release: Some("rel-b".to_owned()),
            source: DecisionSource::Manual,
        };
        let legacy_group_only = AlbumMatch {
            release_group: "rg-a".to_owned(),
            release: Option::None,
            source: DecisionSource::LegacyImport,
        };
        let manual_group_only = AlbumMatch {
            release_group: "rg-a".to_owned(),
            release: Option::None,
            source: DecisionSource::Manual,
        };

        let plan = |action, dst_reviews, dst_ends_declined, dst_standing_changes| {
            Ok(SettlementPlan {
                action,
                dst_reviews,
                dst_ends_declined,
                dst_standing_changes,
            })
        };

        // Exhaustive 5x5 matrix across both RetagMerge and Follow (50 cells).
        let kinds = ["none", "rev", "persons", "det", "undo"];
        let make = |kind: &str, is_src: bool| match kind {
            "none" => None,
            "rev" => Revisable(if is_src {
                rev_src.clone()
            } else {
                rev_dst.clone()
            }),
            "persons" => Persons(person_a.clone()),
            "det" => Declined(Det),
            "undo" => Declined(Undo),
            _ => unreachable!(),
        };

        let mut checked = 0usize;
        for mode in [RetagMerge, Follow] {
            for &sk in &kinds {
                for &dk in &kinds {
                    let got = resolve_two_rows(make(sk, true), make(dk, false), mode);
                    let expected = match (sk, dk, mode) {
                        ("none", "none" | "rev" | "persons", _) => plan(
                            KeepDst {
                                delete_src_match: false,
                            },
                            LeaveAlone,
                            false,
                            false,
                        ),
                        ("none", "det" | "undo", _) => plan(
                            KeepDst {
                                delete_src_match: false,
                            },
                            LeaveAlone,
                            true,
                            false,
                        ),
                        ("rev", "none", _) => plan(CarryMatch { chosen: false }, Drop, false, true),
                        ("rev", "rev", RetagMerge) => plan(
                            KeepDst {
                                delete_src_match: false,
                            },
                            LeaveAlone,
                            false,
                            false,
                        ),
                        ("rev", "rev", Follow) => {
                            plan(CarryMatch { chosen: false }, Drop, false, true)
                        }
                        ("rev", "persons", _) => plan(
                            KeepDst {
                                delete_src_match: true,
                            },
                            LeaveAlone,
                            false,
                            false,
                        ),
                        ("rev", "det" | "undo", _) => plan(
                            DropSrcRevisableForDstDecline(rev_src.clone()),
                            LeaveAlone,
                            true,
                            false,
                        ),
                        ("persons", "persons", _) => plan(
                            KeepDst {
                                delete_src_match: true,
                            },
                            LeaveAlone,
                            false,
                            false,
                        ),
                        ("persons", _, _) => {
                            plan(CarryMatch { chosen: true }, Dismiss, false, true)
                        }
                        ("det" | "undo", "none", _) => plan(
                            CarryDecline {
                                drop_dst_revisable: Option::None,
                            },
                            Drop,
                            true,
                            true,
                        ),
                        ("det" | "undo", "rev", _) => plan(
                            CarryDecline {
                                drop_dst_revisable: Some(rev_dst.clone()),
                            },
                            Drop,
                            true,
                            true,
                        ),
                        ("det" | "undo", "persons", _) => plan(
                            KeepDst {
                                delete_src_match: false,
                            },
                            LeaveAlone,
                            false,
                            false,
                        ),
                        ("det", "undo", _) => plan(
                            CarryDecline {
                                drop_dst_revisable: Option::None,
                            },
                            Drop,
                            true,
                            true,
                        ),
                        ("det", "det", _) | ("undo", "det" | "undo", _) => plan(
                            KeepDst {
                                delete_src_match: false,
                            },
                            LeaveAlone,
                            true,
                            false,
                        ),
                        _ => unreachable!(),
                    };
                    assert_eq!(got, expected, "cell ({sk}, {dk}, {mode:?})");
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, 50);

        // Persons vs Persons subcases (both modes).
        for mode in [RetagMerge, Follow] {
            // Differing persons -> Refused.
            assert_eq!(
                resolve_two_rows(Persons(person_a.clone()), Persons(person_b.clone()), mode),
                Err(Refused),
                "differing persons ({mode:?})"
            );
            // Manual group-only ("leave unmanaged") vs release in same group -> Refused.
            assert_eq!(
                resolve_two_rows(
                    Persons(person_a.clone()),
                    Persons(manual_group_only.clone()),
                    mode
                ),
                Err(Refused),
                "manual group-only differs from release ({mode:?})"
            );
            // Release-naming src refines group-only legacy_import dst.
            assert_eq!(
                resolve_two_rows(
                    Persons(person_a.clone()),
                    Persons(legacy_group_only.clone()),
                    mode
                ),
                plan(CarryMatch { chosen: true }, Dismiss, false, true),
                "release refines group-only legacy_import ({mode:?})"
            );
            // Group-only legacy_import src does not replace release-naming dst.
            assert_eq!(
                resolve_two_rows(
                    Persons(legacy_group_only.clone()),
                    Persons(person_a.clone()),
                    mode
                ),
                plan(
                    KeepDst {
                        delete_src_match: true
                    },
                    LeaveAlone,
                    false,
                    false
                ),
                "group-only legacy_import keeps release dst ({mode:?})"
            );
        }
    }

    #[test]
    fn settle_merged_match_preserves_new_decline_and_clears_old_revisable() {
        let (_dir, db) = test_db("merge-preserves-decline");
        db.write_blocking(Lane::Background, "test.merge", |tx| {
            for (suffix, reason) in [
                ("det", "DETACHED_BY_PERSON"),
                ("undo", "AUTOMATIC_EDITION_UNDONE"),
            ] {
                let old = format!("old-{suffix}");
                let new = format!("new-{suffix}");
                seed_album(tx, &old);
                seed_album(tx, &new);
                let t_old_idx = format!("t-old-idx-{suffix}");
                let t_old_miss = format!("t-old-miss-{suffix}");
                let t_old_emb = format!("t-old-emb-{suffix}");
                let t_new_idx = format!("t-new-idx-{suffix}");
                seed_track(tx, &t_old_idx, &old, "indexed");
                seed_track(tx, &t_old_miss, &old, "missing");
                seed_track(tx, &t_old_emb, &old, "indexed");
                seed_track(tx, &t_new_idx, &new, "indexed");
                tx.execute(
                    "INSERT INTO local_album_external_identities (local_album_id, provider, \
                     release_group_mbid, release_mbid, decision_source, selected_at) \
                     VALUES (?1, 'musicbrainz', 'rg-1', 'rel-1', 'automatic', 0)",
                    [&old],
                )?;
                for (track, src) in [
                    (&t_old_idx, "automatic"),
                    (&t_old_miss, "automatic"),
                    (&t_old_emb, "embedded"),
                    (&t_new_idx, "automatic"),
                ] {
                    tx.execute(
                        "INSERT INTO local_track_external_identities (local_track_id, provider, \
                         recording_mbid, release_mbid, release_track_mbid, decision_source, \
                         selected_at) VALUES (?1, 'musicbrainz', 'rec-1', 'rel-1', 'rt-1', ?2, 0)",
                        params![track, src],
                    )?;
                }
                tx.execute(
                    "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                     candidates_json, updated_at) VALUES (?1, 'unmatched', ?2, '[]', 7)",
                    params![&new, reason],
                )?;
                tx.execute(
                    "INSERT INTO library_management_automatic_queue \
                     (local_album_id, queued_at, not_before_at) VALUES (?1, 1, 1)",
                    [&new],
                )?;
                tx.execute(
                    "INSERT INTO library_edition_remap_queue (local_album_id, release_mbid, \
                     origin, queued_at) VALUES (?1, 'rel-stale', 'album_pin', 1)",
                    [&new],
                )?;
                // Also plant a stray pre-existing hybrid automatic row + track on `new`
                // to verify defensive cleanup clears hybrid track rows too.
                let t_new_hybrid = format!("t-new-hyb-{suffix}");
                seed_track(tx, &t_new_hybrid, &new, "indexed");
                tx.execute(
                    "INSERT INTO local_album_external_identities (local_album_id, provider, \
                     release_group_mbid, release_mbid, decision_source, selected_at) \
                     VALUES (?1, 'musicbrainz', 'rg-hyb', 'rel-hyb', 'automatic', 1)",
                    [&new],
                )?;
                tx.execute(
                    "INSERT INTO local_track_external_identities (local_track_id, provider, \
                     recording_mbid, release_mbid, release_track_mbid, decision_source, \
                     selected_at) VALUES (?1, 'musicbrainz', 'rec-h', 'rel-hyb', 'rt-h', \
                     'automatic', 1)",
                    [&t_new_hybrid],
                )?;
                if suffix == "undo" {
                    tx.execute(
                        "INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
                         candidates_json, state, created_at, updated_at) \
                         VALUES ('rev-undo', ?1, 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', \
                         'pending', 1, 1)",
                        [&new],
                    )?;
                }

                let changed = settle_merged_match(tx, &old, &new, 2.0)?;
                assert!(!changed, "{suffix}: dst standing did not change");
                assert_eq!(flag(tx, &new).as_deref(), Some(reason), "{suffix}");
                assert_eq!(matched(tx, &new), None, "{suffix}: must not resurrect");
                assert_eq!(matched(tx, &old), None, "{suffix}: old revisable dropped");
                assert_eq!(
                    mgmt_queued(tx, &new),
                    0,
                    "{suffix}: unstamped queue dropped"
                );
                let remaps: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM library_edition_remap_queue WHERE local_album_id = ?1",
                    [&new],
                    |row| row.get(0),
                )?;
                assert_eq!(remaps, 0, "{suffix}: stale remap dropped on declined dst");
                let auto_tracks: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM local_track_external_identities \
                     WHERE local_track_id IN (?1, ?2, ?3, ?4)",
                    params![&t_old_idx, &t_old_miss, &t_new_idx, &t_new_hybrid],
                    |row| row.get(0),
                )?;
                assert_eq!(
                    auto_tracks, 0,
                    "{suffix}: automatic tracks on both old (incl missing) and hybrid new cleared"
                );
                let emb: (String, Option<String>) = tx.query_row(
                    "SELECT recording_mbid, release_mbid FROM local_track_external_identities \
                     WHERE local_track_id = ?1",
                    [&t_old_emb],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(
                    emb,
                    ("rec-1".to_owned(), None),
                    "{suffix}: embedded keeps recording, loses release"
                );
                if suffix == "undo" {
                    assert_eq!(
                        pending_reviews(tx, &new),
                        vec![(
                            "rev-undo".to_owned(),
                            "AUTOMATIC_EDITION_CLEARED_TO_REVIEW".to_owned()
                        )],
                        "undo review on new must be preserved"
                    );
                }
            }
            Ok::<_, DbError>(())
        })
        .unwrap();
    }

    #[test]
    fn settle_merged_match_decline_precedence_and_review_preservation() {
        let (_dir, db) = test_db("merge-decline-precedence");
        db.write_blocking(Lane::Background, "test.precedence", |tx| {
            // (a) UNDO on old must NOT downgrade DET on new.
            seed_album(tx, "old-a");
            seed_album(tx, "new-a");
            tx.execute_batch(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES \
                 ('old-a', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', '[\"old\"]', 1), \
                 ('new-a', 'unmatched', 'DETACHED_BY_PERSON', '[]', 2);",
            )?;
            let changed = settle_merged_match(tx, "old-a", "new-a", 3.0)?;
            assert!(!changed);
            assert_eq!(flag(tx, "new-a").as_deref(), Some("DETACHED_BY_PERSON"));

            // (b) DET on old upgrades UNDO on new and drops stale CLEARED_TO_REVIEW.
            seed_album(tx, "old-b");
            seed_album(tx, "new-b");
            tx.execute_batch(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES \
                 ('old-b', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1), \
                 ('new-b', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', '[]', 2); \
                 INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
                 candidates_json, state, created_at, updated_at) VALUES \
                 ('rev-b', 'new-b', 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', 'pending', 1, 1);",
            )?;
            let changed = settle_merged_match(tx, "old-b", "new-b", 3.0)?;
            assert!(changed);
            assert_eq!(flag(tx, "new-b").as_deref(), Some("DETACHED_BY_PERSON"));
            assert!(pending_reviews(tx, "new-b").is_empty());

            // (c) UNDO + UNDO tie keeps new's row and its live CLEARED_TO_REVIEW review.
            seed_album(tx, "old-c");
            seed_album(tx, "new-c");
            tx.execute_batch(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES \
                 ('old-c', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', '[\"old\"]', 1), \
                 ('new-c', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', '[\"kept\"]', 2); \
                 INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
                 candidates_json, state, created_at, updated_at) VALUES \
                 ('rev-c', 'new-c', 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', 'pending', 1, 1);",
            )?;
            let changed = settle_merged_match(tx, "old-c", "new-c", 3.0)?;
            assert!(!changed);
            assert_eq!(
                flag(tx, "new-c").as_deref(),
                Some("AUTOMATIC_EDITION_UNDONE")
            );
            let candidates: String = tx.query_row(
                "SELECT candidates_json FROM library_album_match_state WHERE local_album_id = 'new-c'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(candidates, "[\"kept\"]");
            assert_eq!(
                pending_reviews(tx, "new-c"),
                vec![(
                    "rev-c".to_owned(),
                    "AUTOMATIC_EDITION_CLEARED_TO_REVIEW".to_owned()
                )]
            );
            Ok::<_, DbError>(())
        })
        .unwrap();
    }

    #[test]
    fn settle_followed_match_honors_gone_decline_and_cleans_kept() {
        let (_dir, db) = test_db("follow-decline");
        db.write_blocking(Lane::Background, "test.follow", |tx| {
            // (a) gone=DET, kept=Revisable + pending review + unstamped mgmt queue.
            seed_album(tx, "gone-a");
            seed_album(tx, "kept-a");
            seed_track(tx, "t-a", "kept-a", "indexed");
            tx.execute_batch(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES \
                 ('gone-a', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1); \
                 INSERT INTO local_album_external_identities (local_album_id, provider, \
                 release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
                 ('kept-a', 'musicbrainz', 'rg-1', 'rel-1', 'automatic', 0); \
                 INSERT INTO local_track_external_identities (local_track_id, provider, \
                 recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
                 VALUES ('t-a', 'musicbrainz', 'rec-1', 'rel-1', 'rt-1', 'automatic', 0); \
                 INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
                 candidates_json, state, created_at, updated_at) VALUES \
                 ('rev-a', 'kept-a', 'R', '[]', 'pending', 1, 1); \
                 INSERT INTO library_management_automatic_queue (local_album_id, queued_at, \
                 not_before_at) VALUES ('kept-a', 1, 1), ('gone-a', 1, 1);",
            )?;
            settle_followed_match(tx, "gone-a", "kept-a", 2.0)?;
            assert_eq!(flag(tx, "kept-a").as_deref(), Some("DETACHED_BY_PERSON"));
            assert_eq!(matched(tx, "kept-a"), None);
            assert!(pending_reviews(tx, "kept-a").is_empty());
            assert_eq!(mgmt_queued(tx, "kept-a"), 0);
            let tracks: i64 = tx.query_row(
                "SELECT COUNT(*) FROM local_track_external_identities WHERE local_track_id = 't-a'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(tracks, 0);

            // (b) gone=None (with mgmt queued), kept=DET -> must NOT queue mgmt on kept.
            seed_album(tx, "gone-b");
            seed_album(tx, "kept-b");
            tx.execute_batch(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES \
                 ('kept-b', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1); \
                 INSERT INTO library_management_automatic_queue (local_album_id, queued_at, \
                 not_before_at) VALUES ('gone-b', 1, 1);",
            )?;
            settle_followed_match(tx, "gone-b", "kept-b", 2.0)?;
            assert_eq!(flag(tx, "kept-b").as_deref(), Some("DETACHED_BY_PERSON"));
            assert_eq!(mgmt_queued(tx, "kept-b"), 0);

            // (c) gone=Persons, kept=UNDO with CLEARED_TO_REVIEW -> ends decline & dismisses review.
            seed_album(tx, "gone-c");
            seed_album(tx, "kept-c");
            tx.execute_batch(
                "INSERT INTO local_album_external_identities (local_album_id, provider, \
                 release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
                 ('gone-c', 'musicbrainz', 'rg-1', 'rel-1', 'manual', 0); \
                 INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES \
                 ('kept-c', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', '[]', 1); \
                 INSERT INTO library_identify_reviews (id, local_album_id, reason_code, \
                 candidates_json, state, created_at, updated_at) VALUES \
                 ('rev-c', 'kept-c', 'AUTOMATIC_EDITION_CLEARED_TO_REVIEW', '[]', 'pending', 1, 1);",
            )?;
            settle_followed_match(tx, "gone-c", "kept-c", 2.0)?;
            assert_eq!(flag(tx, "kept-c"), None);
            assert_eq!(matched(tx, "kept-c").as_deref(), Some("manual rel-1"));
            let review_state: String = tx.query_row(
                "SELECT state FROM library_identify_reviews WHERE id = 'rev-c'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(review_state, "dismissed");
            Ok::<_, DbError>(())
        })
        .unwrap();
    }

    #[test]
    fn copy_decline_to_first_half_respects_precedence_and_drops_management_queue() {
        let (_dir, db) = test_db("copy-decline-first-half");
        db.write_blocking(Lane::Background, "test.copy", |tx| {
            // (a) UNDO on old must NOT overwrite DET on new.
            seed_album(tx, "old-a");
            seed_album(tx, "new-a");
            tx.execute_batch(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES \
                 ('old-a', 'unmatched', 'AUTOMATIC_EDITION_UNDONE', '[]', 1), \
                 ('new-a', 'unmatched', 'DETACHED_BY_PERSON', '[]', 2);",
            )?;
            assert!(!copy_decline_to_first_half(tx, "old-a", "new-a", 3.0)?);
            assert_eq!(flag(tx, "new-a").as_deref(), Some("DETACHED_BY_PERSON"));

            // (b) DET on old drops Revisable + unstamped mgmt queue on new; repeat call is idempotent.
            seed_album(tx, "old-b");
            seed_album(tx, "new-b");
            tx.execute_batch(
                "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
                 candidates_json, updated_at) VALUES \
                 ('old-b', 'unmatched', 'DETACHED_BY_PERSON', '[]', 1); \
                 INSERT INTO local_album_external_identities (local_album_id, provider, \
                 release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
                 ('new-b', 'musicbrainz', 'rg-1', 'rel-1', 'automatic', 0); \
                 INSERT INTO library_management_automatic_queue (local_album_id, queued_at, \
                 not_before_at) VALUES ('new-b', 1, 1);",
            )?;
            assert!(copy_decline_to_first_half(tx, "old-b", "new-b", 3.0)?);
            assert_eq!(flag(tx, "new-b").as_deref(), Some("DETACHED_BY_PERSON"));
            assert_eq!(matched(tx, "new-b"), None);
            assert_eq!(mgmt_queued(tx, "new-b"), 0);
            assert!(!copy_decline_to_first_half(tx, "old-b", "new-b", 4.0)?);
            Ok::<_, DbError>(())
        })
        .unwrap();
    }
}
