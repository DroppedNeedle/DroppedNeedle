//! Library journeys.
//!
//! The journeys run the production app on a scratch data directory
//! ([`TestApp`]) with MusicBrainz and AcoustID scripted at the two provider
//! ports. The background loops run as they do in production, so a journey
//! waits on what it can observe: a scan run's state, the identification
//! queue, a job's state. Rows are read and seeded through connections of
//! the journey's own to the app's database. Every folder is a fresh sandbox
//! under the scratch directory, planted from read-only fixture copies.
//!
//! The tests on `bare_library` are component tests: they step a worker or a
//! store by hand, on a library bundle with no app around it.

mod helpers;

mod auto_edition_copy_join;
mod credits_and_acoustid;
mod editions_and_management;
mod forget_empty_album;
mod hand_match_and_covers;
mod hands_off_and_imports;
mod management_workflow;
mod organize_collisions_and_merge_grouping;
mod removals_and_bin;
mod retags_and_continuations;
mod reviews_and_placement;
mod scan_and_identify;
