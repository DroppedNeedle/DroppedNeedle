//! Catalog corrections: an administrator fixes how files are grouped into
//! albums, or folds duplicate artists together.
//!
//! - split: selected tracks of an album become a new album;
//! - merge: whole albums fold into another album;
//! - move: selected tracks join another album;
//! - reset grouping: tracks grouped by hand go back to automatic grouping;
//! - artist merge: duplicate artists fold into one survivor;
//! - artist convergence: at the end of a scan run, artist rows MusicBrainz
//!   proves to be one artist fold into one, with no one asking, and so do
//!   records of one name nothing tells apart, a join an administrator can
//!   undo;
//! - the upgrade from v2 folds v2's own Unknown Artist into the built-in one.
//!
//! Each is previewed first and applied with the preview's token
//! ([`crate::preview`]). They change catalog rows only, for the albums
//! and artists involved: no file is moved, renamed or retagged. Manual
//! grouping is locked, so later scans keep it. Album editions follow the
//! rules in [`edition`]. These are not undoable; a reset undoes
//! a split, merge or move.
//!
//! Layout: `models` holds the types, `reasons` the refusal and outcome
//! sentences, `membership` split, merge and move, `reset` reset grouping,
//! `edition` what happens to editions,
//! `artists` the artist merge, `artist_convergence` the automatic one,
//! `artist_join` the undo of a join by name,
//! `merge_basis` what each artist merge rests on,
//! `retag_merge` the join of an album
//! retagged across two scans, `retag_pairs` the pairs a person joins or
//! dismisses, `release_join` the join of an album whose files another
//! album replaced on the same edition, `copy_join` the join of copies of
//! one edition split across folders, `placement` a scanned file placed
//! on its album's edition by its own ids, `continuation` a missing track
//! continuing into the track that took its place, and `service` the entry
//! points.

pub(crate) mod artist_convergence;
pub(crate) mod artist_join;
mod artists;
pub mod continuation;
#[cfg(test)]
mod continuation_tests;
pub(crate) mod copy_join;
mod edition;
pub(crate) mod membership;
mod merge_basis;
pub mod models;
pub(crate) mod placement;
pub mod reasons;
pub(crate) mod release_join;
mod reset;
pub(crate) mod retag_merge;
mod retag_pairs;
pub(crate) mod same_group_join;
pub mod service;
pub(crate) mod sql;

pub use artist_convergence::{V2Fold, fold_v2_placeholder};
pub use copy_join::CopyJoinBlock;
pub(crate) use merge_basis::same_name_joins;
pub use merge_basis::{V2PlaceholderFacts, V2PlaceholderKept};
pub use service::Corrections;
