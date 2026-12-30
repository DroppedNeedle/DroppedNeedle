//! The index-window commit: catalog rows built from tags, the inventory
//! marks for every row the window covered, the run counters, and the
//! identify offers for the albums it touched, all in one transaction. A
//! crash either lands the whole window or none of it, so a resumed run
//! picks up at the first unprocessed row with nothing counted twice.
//!
//! Catalog rows: display names come from tags, then
//! the path parse, then placeholders, each with its provenance; artists
//! key by name and sort name.
//!
//! Ids survive moves (the Navidrome approach). An album carries a
//! persistent key (release MBID, else the tagged album artist and title),
//! so when its files move or are organized the album row follows them
//! with its identity and reviews. Copies of one album in different
//! folders still stay separate albums. A file that appears where a
//! track's file just went away continues that track (same album names,
//! disc and track number, plus the same recording MBID or the same title
//! and duration), so
//! favorites, history and playlists follow a moved file. A file read before
//! its old copy went (its new folder scanned first) continues the old
//! track at a later run end instead. When every track
//! of an album is retagged into a new album in one run, the old row takes
//! the new name instead of being left behind. When the retag is seen by
//! more than one run, the end of the run that sees the rest merges the old
//! row into the new one. Other music at a track's path (a length more than
//! five seconds off, and a recording id or tagged title that differs) is a
//! new track: the old row stays on its album, missing, with its history.
//! A new FLAC copy of the same recording at a track's path (same album,
//! disc and track, and another sample rate, bit depth, channel count or a
//! length more than a second off) makes the app forget its record of the
//! old file, so the copy is managed as a file the app never wrote.

use std::collections::{BTreeMap, BTreeSet};

use super::artists::{self, Credit, Own, upsert_artist};
use super::retag_pairs::{self, RetagPairReason, RetagPairState};
use super::*;
use crate::catalog_actions::ActionKind;
use crate::catalog_actions::CatalogAction;
use crate::catalog_actions::record_action;
use crate::catalog_revision::bump_catalog;
use crate::corrections::artist_convergence::record_move;
use crate::corrections::continuation::Pair;
use crate::corrections::release_join::{Verdict, judge};
use crate::corrections::retag_merge::{
    JoinCause, MergeOutcome, album_has_record, live_work, merge_retagged,
};
use crate::identify::artist_links::{mark_stale, placeholder};
use crate::identify::queue::offer_again;
use crate::identify::relook::backlog_room;
use crate::identify::sqlite::{
    chosen_matches_differ, match_chosen, offer_album, release_chosen, retarget_references,
    settle_followed_match,
};
use crate::identity::follow::{copy_decline_to_first_half, merge_carried_decline};
use crate::management::{automatic, takeover};
use crate::matching::model::EditionHints;
use crate::matching::strings::strip_featuring_boundary;
use crate::publish::HIDDEN_PREFIX;
use crate::scan::models::{
    Availability, EndPassName, GenreSource, GroupingSource, InventoryState, Phase, TagProvenance,
};
use crate::scan::naming::{
    VARIOUS_ARTISTS, album_folder, album_grouping_key, album_name_key, artist_name_key,
    disc_number_from_path, grouping_directory, is_disc_directory, parse_names_for_row,
    untagged_album_artist, without_featured,
};
use crate::scan::store::{EditionFill, IndexWindow, LengthFill, WindowOutcome};
use crate::tags::{AudioArtistCredit, AudioTag};
use droppedneedle_kernel::db::savepoint;

pub(super) use crate::scan::naming::{UNKNOWN_ARTIST, UNKNOWN_ARTIST_ID, stable_id};

mod album;
mod compilation;
mod end_passes;
mod follow;
mod published;
mod tags;
#[cfg(test)]
mod tests;
mod track;
mod window;

use album::*;
use compilation::*;
use follow::*;
use tags::*;
use track::*;
use window::*;

pub(crate) use album::automatic_album_for;
pub(crate) use end_passes::tried;
pub(super) use end_passes::{
    END_PASSES, albums_left, carry_failed_pair, carry_pairs, carry_run_pair,
    join_across_scans_album, join_across_scans_albums, keep_departures_of, moved_track_candidates,
    moved_track_pair, offer_held_back_album, offer_held_back_albums, owe_end_passes,
};
pub(crate) use follow::{RetagPair, awaits_retag, waits_for_the_rest};
pub(crate) use published::{
    PublishedAlbumTrack, PublishedStatAction, refresh_published_track,
    sync_published_album_groupings,
};
pub(super) use track::DURATION_TOLERANCE_SECONDS;
pub(crate) use track::{Adopted, adopt_file, adoptable_track_id};
pub(super) use window::{commit_window, give_up_window, split_window};

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}
