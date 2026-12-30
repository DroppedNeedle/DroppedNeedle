//! Pure crash-recovery and publish-step decision state machine.

use std::collections::BTreeSet;

use crate::publish::PublishError;
use crate::publish::journal::{FileJournal, JournalState, MgmtState};
use crate::publish::planner::PlanBundle;

use super::Refused;

/// What one pre-commit placement row's staged temp shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Temp {
    /// No regular file under the hidden name.
    Missing,
    /// The staged bytes, a file of its own.
    Staged,
    /// The staged bytes, and the same file as the destination: a
    /// link-then-unlink placement that stopped halfway.
    SameAsDest,
    /// Other bytes.
    Other,
}

/// What one pre-commit placement row's destination holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dest {
    /// No regular file.
    Free,
    /// The staged bytes, which are also the source's (no tag change).
    StagedAlsoSource,
    /// The staged bytes.
    Staged,
    /// The source's bytes.
    Source,
    /// The bytes of the file the row replaces there.
    Replaced,
    /// A file a sibling removal takes away, not set aside yet.
    Removed,
    /// A sibling moving row's source file, not yet set aside to `source_backup`.
    SiblingSource,
    /// Anything else.
    Other,
}

/// What one pre-commit placement row's backup shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Backup {
    /// None journaled, not there, or holding the bytes it should.
    Fine,
    /// Other bytes.
    Changed,
    /// Outside the library folders.
    Escapes,
}

/// A pre-commit placement row's evidence.
#[derive(Debug, Clone, Copy)]
pub(super) struct PlaceEvidence {
    pub temp: Temp,
    pub dest: Dest,
    pub backup: Backup,
    pub source_backup: Backup,
    /// The row writes its file in place (source is destination, or a
    /// case-only alias of it).
    pub in_place: bool,
    /// A write in place with no tag change, before its original was set
    /// aside: the destination is that original.
    pub unchanged_original: bool,
    pub source_safe: bool,
}

/// What a pre-commit two-hop case-only directory rename shows on disk.
#[derive(Debug)]
pub(super) enum DirRenameEvidence {
    /// Exact old directory name is present; ready for Hop 1 + Hop 2.
    Ready,
    /// Crashed after Hop 1: temp directory name is present; finish Hop 2.
    FinishHop2,
    /// Exact new directory name is present; Hop 2 already completed.
    Done,
    /// Must unwind back to old name.
    Unwind,
    /// Unexpected directory entries; flag for attention.
    Ambiguous(String),
}

/// A generated file being taken away (a `delete` row).
#[derive(Debug, Clone, Copy)]
pub(super) struct GeneratedEvidence {
    pub in_place: bool,
    pub aside: bool,
    /// One file under both names.
    pub linked: bool,
    pub dest_present: bool,
    pub aside_present: bool,
}

/// What one row shows, read once when a run starts.
pub(super) enum RowEvidence {
    /// Committed or terminal: nothing read for it on this path.
    Settled,
    /// A path that is unsafe or outside the library folders.
    Unsafe(String),
    Place(PlaceEvidence),
    Generated(GeneratedEvidence),
    Removal(RemovalEvidence),
    PutBack(crate::publish::put_back::Evidence),
    /// An added file, and whether its temp is gone (placed by rename).
    Add(crate::publish::add::Evidence, bool),
    /// A two-hop case-only directory rename.
    DirRename(DirRenameEvidence),
}

/// What a removal's pre-commit row shows on disk.
#[derive(Debug)]
pub(super) enum RemovalEvidence {
    /// Not set aside yet and still in place, or set aside with its bytes:
    /// a resume may finish it. A resume never touches the file's own name
    /// once the file is set aside, so whatever sits there now is left.
    Resume,
    /// The file never left (one file under both names, an interrupted
    /// link), it changed or went before it was set aside, or an unwind
    /// already put it home: the bundle unwinds, which touches nothing that
    /// is not the removal's.
    Unwind,
    /// A hidden copy that is not the removed file.
    Ambiguous(String),
}

/// The next step for one row.
pub(super) enum RowStep {
    /// Nothing to do before the commit.
    Skip,
    /// The file is placed; only its row lags.
    RecordPlaced,
    /// Place the staged temp onto the free destination.
    Place,
    /// Set the file at the destination aside under the row's backup, then
    /// place.
    SetAsideThenPlace,
    /// Set the removed file aside under its hidden name.
    SetAsideRemoval,
    /// Put a removed file's copy home.
    PlacePutBack,
    /// Set the generated file aside.
    SetAsideGenerated,
    /// Execute two-hop case-only directory rename (Hop 1 + Hop 2, or Hop 2).
    RenameDir,
    /// The row cannot finish; the bundle unwinds.
    Unwind,
    /// Another file is in the way; the bundle unwinds without touching it.
    Refuse(Refused),
    /// The evidence is ambiguous.
    Attention(String),
}

/// The next step for the bundle.
pub(super) enum BundleStep {
    Attention(String),
    /// Some row committed: verify and clean up.
    Committed,
    /// Unwind, with a reason to log and the refusal, if one caused it.
    Unwind(String, Option<Refused>),
    /// Finish every row in order, then commit.
    Resume(Vec<RowStep>),
}

/// The bundle's rows, read with what they show.
pub(super) struct Gathered {
    pub rows: Vec<RowEvidence>,
    /// An earlier unwind found no safe way to put a file back.
    pub put_back_refused: bool,
}

/// Decide the bundle's next step from its rows, what they show and its
/// recorded plan. Reads nothing.
pub(super) fn decide(
    bundle_id: &str,
    journals: &[FileJournal],
    gathered: Gathered,
    plan: Option<&PlanBundle>,
) -> BundleStep {
    let mut steps = Vec::with_capacity(journals.len());
    for (journal, evidence) in journals.iter().zip(gathered.rows) {
        let step = row_step(journal, evidence);
        if let RowStep::Attention(reason) = step {
            return BundleStep::Attention(reason);
        }
        steps.push(step);
    }
    if journals.iter().any(|journal| {
        matches!(
            journal.state,
            JournalState::Committed | JournalState::CleanupPending
        )
    }) {
        return BundleStep::Committed;
    }
    // A compensated or needs-attention row means an unwind already began
    // and stopped, between two rows or on an error. Such a bundle can
    // never commit, so it is never resumed.
    let unwinding = journals.iter().any(|journal| {
        matches!(
            journal.state,
            JournalState::Compensated | JournalState::NeedsAttention
        )
    });
    if unwinding && gathered.put_back_refused {
        return BundleStep::Attention(format!(
            "bundle {bundle_id} has a file with no safe way back onto its name"
        ));
    }
    if unwinding {
        return BundleStep::Unwind("an unwind began and stopped".into(), None);
    }
    let refused = steps
        .iter()
        .position(|step| matches!(step, RowStep::Refuse(_)))
        .and_then(|index| match steps.swap_remove(index) {
            RowStep::Refuse(refused) => Some(refused),
            RowStep::Skip
            | RowStep::RecordPlaced
            | RowStep::Place
            | RowStep::SetAsideThenPlace
            | RowStep::SetAsideRemoval
            | RowStep::PlacePutBack
            | RowStep::SetAsideGenerated
            | RowStep::RenameDir
            | RowStep::Unwind
            | RowStep::Attention(_) => None,
        });
    if let Some(refused) = refused {
        return BundleStep::Unwind("a file is in the way".into(), Some(refused));
    }
    if steps.iter().any(|step| matches!(step, RowStep::Unwind)) {
        return BundleStep::Unwind("a file cannot be finished".into(), None);
    }
    let Some(plan) = plan.filter(|plan| staged_in_full(plan, journals)) else {
        return BundleStep::Unwind("it stopped before every file staged".into(), None);
    };
    if let Some(reason) = commit_shape(journals, plan) {
        return BundleStep::Unwind(
            reason.clone(),
            Some(Refused {
                reason: format!("bundle {bundle_id} cannot commit: {reason}"),
                error: PublishError::Journal(
                    format!("bundle {bundle_id} cannot commit: {reason}").into(),
                ),
            }),
        );
    }
    BundleStep::Resume(steps)
}

/// Whether every row `prepare` writes for the plan exists and is past
/// `Prepared` (its temp written and its before-state kept). A bundle that
/// stopped partway through staging can look complete on disk, so only its
/// recorded plan can tell.
fn staged_in_full(plan: &PlanBundle, journals: &[FileJournal]) -> bool {
    if journals
        .iter()
        .any(|journal| journal.state == JournalState::Prepared)
    {
        return false;
    }
    let present: BTreeSet<&str> = journals.iter().map(|journal| journal.id.as_str()).collect();
    crate::publish::publisher::journal_ids(plan)
        .iter()
        .all(|id| present.contains(id.as_str()))
}

/// Why a bundle could never commit, from its rows and plan alone: it has
/// nothing to commit, or a track it moves has no seal to check the catalog
/// against.
fn commit_shape(journals: &[FileJournal], plan: &PlanBundle) -> Option<String> {
    let tracks: Vec<(&str, MgmtState)> = journals
        .iter()
        .filter_map(|journal| journal.track_id.as_deref().zip(journal.commit_as))
        .collect();
    if tracks.is_empty()
        && plan.removal.is_none()
        && plan.put_back.is_none()
        && plan.added.is_none()
    {
        return Some("it has no committable track".to_owned());
    }
    tracks
        .iter()
        .find(|(track_id, mgmt)| {
            *mgmt != MgmtState::Imported
                && plan
                    .items
                    .iter()
                    .find(|item| item.track_id == *track_id)
                    .and_then(|item| item.commit_seal())
                    .is_none()
        })
        .map(|(track_id, _)| format!("track {track_id} has no seal"))
}

/// A file holds the destination of a row that was never placed (its
/// staged temp is still a file of its own). It is not ours: the bundle
/// unwinds, which takes only our own checked temp and leaves that file as
/// it is.
fn unplaced_destination_taken(journal: &FileJournal) -> RowStep {
    RowStep::Refuse(Refused {
        reason: format!(
            "another file holds the destination of journal {}",
            journal.id
        ),
        error: PublishError::Collision(
            format!(
                "late occupier at {}:{}",
                journal.dest_root, journal.dest_rel
            )
            .into(),
        )
        .file(&journal.dest_root, &journal.dest_rel),
    })
}

/// A removal, put-back or added file that cannot go ahead because its
/// file changed or its name is taken: the bundle unwinds with the
/// collision the caller reads as such.
fn taken_or_changed(journal: &FileJournal, what: &str) -> RowStep {
    RowStep::Refuse(Refused {
        reason: format!(
            "journal {}: {}:{} {what}",
            journal.id, journal.dest_root, journal.dest_rel
        ),
        error: PublishError::Collision(
            format!("{}:{} {what}", journal.dest_root, journal.dest_rel).into(),
        )
        .file(&journal.dest_root, &journal.dest_rel),
    })
}

fn row_step(journal: &FileJournal, evidence: RowEvidence) -> RowStep {
    let published = journal.state == JournalState::Published;
    let staged = journal.state == JournalState::Staged;
    match evidence {
        RowEvidence::Settled => RowStep::Skip,
        RowEvidence::Unsafe(reason) => RowStep::Attention(reason),
        RowEvidence::Place(evidence) => place_step(journal, evidence),
        RowEvidence::Generated(evidence) => {
            // One file under both names: an unwind linked it home and
            // stopped, or the link test before a set-aside stopped before
            // removing its link. In both the file is in place.
            if evidence.in_place && evidence.linked {
                return RowStep::Unwind;
            }
            if (evidence.in_place && evidence.aside_present)
                || (evidence.aside && evidence.dest_present)
                || (!evidence.in_place && evidence.dest_present)
                || (!evidence.aside && evidence.aside_present)
            {
                return RowStep::Attention(format!(
                    "journal {} generated file changed",
                    journal.id
                ));
            }
            match (evidence.in_place, evidence.aside, published) {
                (false, false, false | true) => RowStep::Unwind,
                (true | false, true | false, true) => RowStep::Skip,
                (true | false, true | false, false) => RowStep::SetAsideGenerated,
            }
        }
        RowEvidence::Removal(evidence) => match (evidence, published) {
            (RemovalEvidence::Ambiguous(reason), false | true) => RowStep::Attention(reason),
            (RemovalEvidence::Unwind, true) => RowStep::Unwind,
            (RemovalEvidence::Unwind, false) => {
                taken_or_changed(journal, "changed while it was being removed")
            }
            (RemovalEvidence::Resume, true) => RowStep::Skip,
            (RemovalEvidence::Resume, false) => RowStep::SetAsideRemoval,
        },
        RowEvidence::PutBack(evidence) => match (evidence, published) {
            (crate::publish::put_back::Evidence::Ambiguous(reason), false | true) => {
                RowStep::Attention(reason)
            }
            (crate::publish::put_back::Evidence::Unwind, true) => RowStep::Unwind,
            (crate::publish::put_back::Evidence::Unwind, false) if staged => {
                taken_or_changed(journal, "is taken by another file")
            }
            (crate::publish::put_back::Evidence::Unwind, false) => RowStep::Unwind,
            (crate::publish::put_back::Evidence::Resume, true) => RowStep::Skip,
            (crate::publish::put_back::Evidence::Resume, false) => RowStep::PlacePutBack,
        },
        RowEvidence::Add(evidence, temp_gone) => match (evidence, published, temp_gone) {
            (crate::publish::add::Evidence::Ambiguous(reason), false | true, false | true) => {
                RowStep::Attention(reason)
            }
            (crate::publish::add::Evidence::Unwind, true, false | true) => RowStep::Unwind,
            (crate::publish::add::Evidence::Unwind, false, false | true) if staged => {
                taken_or_changed(journal, "is taken by another file")
            }
            (crate::publish::add::Evidence::Unwind, false, false | true) => RowStep::Unwind,
            (crate::publish::add::Evidence::Resume, true, false | true) => RowStep::Skip,
            (crate::publish::add::Evidence::Resume, false, true) => RowStep::RecordPlaced,
            (crate::publish::add::Evidence::Resume, false, false) => RowStep::Place,
        },
        RowEvidence::DirRename(evidence) => match (evidence, staged, published) {
            (DirRenameEvidence::Ambiguous(reason), _, _) => RowStep::Attention(reason),
            (DirRenameEvidence::Unwind, _, _) => RowStep::Unwind,
            (DirRenameEvidence::Ready | DirRenameEvidence::FinishHop2, true, false) => {
                RowStep::RenameDir
            }
            (DirRenameEvidence::Ready | DirRenameEvidence::FinishHop2, _, _) => RowStep::Unwind,
            (DirRenameEvidence::Done, false, true) => RowStep::Skip,
            (DirRenameEvidence::Done, true, false) => RowStep::RecordPlaced,
            (DirRenameEvidence::Done, _, _) => RowStep::Unwind,
        },
    }
}

/// The step for a pre-commit placement row. Every combination of state,
/// temp and destination is named: one not covered by a rule needs
/// attention.
fn place_step(journal: &FileJournal, evidence: PlaceEvidence) -> RowStep {
    let foreign = || {
        RowStep::Attention(format!(
            "journal {} destination holds foreign bytes",
            journal.id
        ))
    };
    let duplicate = || {
        RowStep::Attention(format!(
            "journal {} has duplicate staged locations",
            journal.id
        ))
    };
    let impossible = || {
        RowStep::Attention(format!(
            "journal {} shows one file with two contents",
            journal.id
        ))
    };
    let users_copy = || unplaced_destination_taken(journal);
    use Dest as D;
    use JournalState as S;
    use Temp as T;
    let step = match (journal.state, evidence.temp, evidence.dest) {
        // Still being staged, its temp part written (a tag write's row
        // learns its hash only once staged): it is our own part copy, and
        // the unwind takes it.
        (S::Prepared, T::Other, D::Other) => foreign(),
        (
            S::Prepared,
            T::Other,
            D::Free
            | D::Staged
            | D::StagedAlsoSource
            | D::Source
            | D::Replaced
            | D::Removed
            | D::SiblingSource,
        ) => RowStep::Unwind,
        (
            S::Staged
            | S::Published
            | S::Committed
            | S::CleanupPending
            | S::Cleaned
            | S::Compensated
            | S::NeedsAttention,
            T::Other,
            D::Free
            | D::Staged
            | D::StagedAlsoSource
            | D::Source
            | D::Replaced
            | D::Removed
            | D::SiblingSource
            | D::Other,
        ) => {
            return RowStep::Attention(format!("journal {} staged bytes changed", journal.id));
        }
        // Still being staged: the bundle unwinds.
        (S::Prepared, T::Missing | T::SameAsDest, D::Other) => foreign(),
        (S::Prepared, T::Staged, D::Other) => foreign(),
        // An unchanged write in place: the destination is the original.
        (S::Prepared, T::Staged, D::StagedAlsoSource) if evidence.unchanged_original => {
            RowStep::Unwind
        }
        (S::Prepared, T::Staged, D::Staged | D::StagedAlsoSource) => duplicate(),
        (
            S::Prepared,
            T::Missing,
            D::Free
            | D::Staged
            | D::StagedAlsoSource
            | D::Source
            | D::Replaced
            | D::Removed
            | D::SiblingSource,
        ) => RowStep::Unwind,
        (
            S::Prepared,
            T::SameAsDest,
            D::Free
            | D::Staged
            | D::StagedAlsoSource
            | D::Source
            | D::Replaced
            | D::Removed
            | D::SiblingSource,
        ) => RowStep::Unwind,
        (
            S::Prepared,
            T::Staged,
            D::Free | D::Source | D::Replaced | D::Removed | D::SiblingSource,
        ) => RowStep::Unwind,
        // Staged, not placed yet.
        (S::Staged, T::Missing, D::Staged | D::StagedAlsoSource) => RowStep::RecordPlaced,
        (
            S::Staged,
            T::Missing,
            D::Free | D::Source | D::Replaced | D::Removed | D::SiblingSource,
        ) => RowStep::Unwind,
        (S::Staged, T::Missing, D::Other) => foreign(),
        (S::Staged, T::SameAsDest, D::Staged | D::StagedAlsoSource) => RowStep::Place,
        (
            S::Staged,
            T::SameAsDest,
            D::Free | D::Source | D::Replaced | D::Removed | D::SiblingSource | D::Other,
        ) => impossible(),
        (S::Staged, T::Staged, D::Free | D::Removed | D::SiblingSource) => RowStep::Place,
        (S::Staged, T::Staged, D::Replaced) => RowStep::SetAsideThenPlace,
        (S::Staged, T::Staged, D::Source) if evidence.in_place => RowStep::SetAsideThenPlace,
        (S::Staged, T::Staged, D::Source) => users_copy(),
        (S::Staged, T::Staged, D::StagedAlsoSource) if evidence.unchanged_original => {
            RowStep::SetAsideThenPlace
        }
        (S::Staged, T::Staged, D::StagedAlsoSource | D::Staged | D::Other) => {
            unplaced_destination_taken(journal)
        }
        // Placed.
        (S::Published, T::Missing | T::SameAsDest, D::Staged | D::StagedAlsoSource) => {
            RowStep::Skip
        }
        (
            S::Published,
            T::Missing,
            D::Free | D::Source | D::Replaced | D::Removed | D::SiblingSource,
        ) => RowStep::Unwind,
        (S::Published, T::Missing | T::SameAsDest | T::Staged, D::Other) => foreign(),
        (
            S::Published,
            T::SameAsDest,
            D::Free | D::Source | D::Replaced | D::Removed | D::SiblingSource,
        ) => impossible(),
        (S::Published, T::Staged, D::Staged | D::StagedAlsoSource) => duplicate(),
        // An unwind took the placed copy off and stopped before the temp
        // went.
        (
            S::Published,
            T::Staged,
            D::Free | D::Source | D::Replaced | D::Removed | D::SiblingSource,
        ) => RowStep::Unwind,
        (
            S::Committed | S::CleanupPending | S::Cleaned | S::Compensated | S::NeedsAttention,
            T::Missing | T::Staged | T::SameAsDest,
            D::Free
            | D::Staged
            | D::StagedAlsoSource
            | D::Source
            | D::Replaced
            | D::Removed
            | D::SiblingSource
            | D::Other,
        ) => RowStep::Skip,
    };
    if matches!(step, RowStep::Attention(_)) {
        return step;
    }
    match evidence.backup {
        Backup::Escapes => {
            return RowStep::Attention(format!("journal {} backup escapes sandbox", journal.id));
        }
        Backup::Changed => {
            return RowStep::Attention(format!("journal {} backup bytes changed", journal.id));
        }
        Backup::Fine => {}
    }
    match evidence.source_backup {
        Backup::Escapes => {
            return RowStep::Attention(format!(
                "journal {} source backup escapes sandbox",
                journal.id
            ));
        }
        Backup::Changed => {
            return RowStep::Attention(format!(
                "journal {} source backup bytes changed",
                journal.id
            ));
        }
        Backup::Fine => {}
    }
    if !evidence.source_safe {
        return RowStep::Attention(format!("journal {} source unsafe", journal.id));
    }
    step
}
