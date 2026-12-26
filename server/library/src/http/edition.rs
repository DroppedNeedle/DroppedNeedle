//! Edition routes: one album's edition and the person's say over it.
//!
//! - `GET /library/albums/{id}/edition`: where the edition stands and why.
//! - `PUT /library/albums/{id}/edition`: choose any release as the edition.
//! - `DELETE /library/albums/{id}/edition`: "Let DroppedNeedle choose".
//! - `POST /library/albums/{id}/edition/confirm`: "That's right".
//! - `POST /library/albums/{id}/edition/undo`: take back the last change.
//! - `POST /library/albums/{id}/edition/custom`: keep the files as they are
//!   as a custom edition of a release's group (admins).
//! - `POST /library/albums/{id}/edition/leave-unmanaged`: drop the exact
//!   edition and keep Library Management away from the album (admins).
//! - `GET /library/albums/{id}/edition/plan`: what taking an edition would
//!   do to the files (kept, duplicate, other version, extra) and which
//!   tracks are missing. Planning another release than the album's own is
//!   for curators.
//! - `POST /library/albums/{id}/edition/extras/remove`: move picked
//!   extras to the recycle bin (Put back is on the album's removals).
//! - `PUT /library/albums/{id}/edition/files/{track_id}`: match one file
//!   to a track of the album's edition by hand.
//! - `DELETE /library/albums/{id}/edition/files/{track_id}`: undo that
//!   match.
//! - `POST /library/albums/{id}/edition/tags`: preview the edition's tags
//!   in the album's files, as the folder's profile writes them; then
//!   `GET .../tags/{job_id}` to read it, `POST .../tags/{job_id}/apply` to
//!   write it, and `POST .../tags/{job_id}/undo` to plan putting it back.
//! - `GET /library/unconfirmed`: albums whose match waits for a look, or
//!   that someone marked "Looks wrong".
//! - `PUT /library/albums/{id}/looks-wrong`: mark the album's match as
//!   looking wrong, or take your own mark back (any signed-in user).
//! - `DELETE /library/albums/{id}/looks-wrong`: a curator finds nothing
//!   wrong, and every mark on the album goes.
//!
//! Changing an edition is for curators (admins and trusted users), as
//! pinning was; reading is open to every signed-in user. Every change sends
//! the `identity_revision` the page read, and one read before the edition
//! moved is refused with `STALE_REVISION`.

use axum::{
    Json,
    extract::{Path, State},
};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::page::{Page, PageRequest};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::blocking;
use super::error::refused;
use super::models::PenaltyView;
use super::operations::ReasonView;
use crate::corrections::CopyJoinBlock;
use crate::edition::models::EditionChoice;
use crate::edition::plan::FileFate;
use crate::edition::plan::PlanReading;
use crate::edition::status::EditionKind;
use crate::edition::status::EditionState;
use crate::edition::status::EditionStatus;
use crate::edition::status::Waiting;
use crate::edition::status::WaitingAlbum;
use crate::identify::models::CandidateEvidence;
use crate::jobs::models::OperationError;
use crate::jobs::service::Operations;
use crate::jobs::{ManagementPhase, OperationState};
use crate::management::automatic::AutomaticWrites;
use crate::management::edition_tags::{EditionTagsError, EditionTagsJob};
use crate::management::models::{FieldMutation, ManagementError, PlannedItem, PreviewHandle};
use crate::management::service::{ApplyRequest, Management};
use crate::reasons;
use crate::removal::{Doomed, ExtrasError, Mutations};
use crate::wiring::LibraryServices;
use droppedneedle_auth::{Admin, Curator, User};

/// Largest page of the unconfirmed list.
const PAGE_MAX: usize = 200;

/// Edition routes.
pub fn routes() -> Routes<LibraryServices> {
    Routes::new()
        .user(routes!(get_edition))
        .curator(routes!(choose_edition, hand_back_edition))
        .curator(routes!(confirm_edition))
        .curator(routes!(undo_edition))
        .admin(routes!(seal_custom_edition))
        .admin(routes!(leave_unmanaged))
        .user(routes!(plan_edition))
        .curator(routes!(remove_extras))
        .curator(routes!(match_edition_file, unmatch_edition_file))
        .curator(routes!(create_edition_tags))
        .curator(routes!(get_edition_tags))
        .curator(routes!(apply_edition_tags))
        .curator(routes!(undo_edition_tags))
        .user(routes!(list_unconfirmed))
        .user(routes!(mark_looks_wrong))
        .curator(routes!(clear_looks_wrong))
}

/// One candidate the matcher scored, as the edition picker shows it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionCandidateView {
    pub release_group_mbid: String,
    pub release_mbid: Option<String>,
    pub album_title: String,
    pub album_artist_name: String,
    /// Files the release accounts for.
    pub matched_files: usize,
    /// One minus the distance.
    pub score: f64,
    /// Matcher distance, 0 for a perfect match.
    pub distance: f64,
    /// What the distance is made of, largest share first.
    pub penalties: Vec<PenaltyView>,
    /// Candidate release date, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    /// Candidate country code, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Candidate medium formats, when known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_formats: Vec<String>,
    /// Candidate release disambiguation, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disambiguation: Option<String>,
    /// Total tracks on the candidate release, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tracks: Option<usize>,
    /// Per-track local-vs-candidate diffs, when recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub track_diffs: Vec<super::models::TrackDiffView>,
}

impl From<&CandidateEvidence> for EditionCandidateView {
    fn from(candidate: &CandidateEvidence) -> Self {
        Self {
            release_group_mbid: candidate.release_group_mbid.clone(),
            release_mbid: candidate.release_mbid.clone(),
            album_title: candidate.album_title.clone(),
            album_artist_name: candidate.album_artist_name.clone(),
            matched_files: candidate.supported_count(),
            score: candidate.score,
            distance: candidate.distance,
            penalties: candidate
                .penalties
                .iter()
                .map(|penalty| PenaltyView {
                    name: penalty.name.clone(),
                    share: penalty.share,
                })
                .collect(),
            release_date: candidate.release_date.clone(),
            country: candidate.country.clone(),
            media_formats: candidate.media_formats.clone(),
            disambiguation: candidate.disambiguation.clone(),
            total_tracks: candidate.total_tracks,
            track_diffs: candidate
                .track_evidence
                .iter()
                .filter_map(|evidence| {
                    let diff = evidence.diff.as_ref()?;
                    Some(super::models::TrackDiffView {
                        local_track_id: evidence.local_track_id.clone(),
                        local_title: diff.local_title.clone(),
                        candidate_title: diff.candidate_title.clone(),
                        local_duration_secs: diff.local_duration_secs,
                        candidate_duration_secs: diff.candidate_duration_secs,
                        duration_delta_secs: diff.duration_delta_secs,
                        local_disc_number: diff.local_disc_number,
                        local_track_number: diff.local_track_number,
                        candidate_disc_number: diff.candidate_disc_number,
                        candidate_track_position: diff.candidate_track_position,
                        pair_distance: diff.pair_distance,
                    })
                })
                .collect(),
        }
    }
}

/// Where one album's edition stands.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionStatusView {
    pub album_id: String,
    /// `chosen` (by a person), `confirmed`, `unconfirmed` (a best guess),
    /// `unmatched` (keeps its own tags), or `unidentified`.
    pub state: EditionState,
    pub release_group_mbid: Option<String>,
    pub release_mbid: Option<String>,
    /// Who chose the edition, for a chosen one.
    pub chosen_by_user_id: Option<String>,
    /// When it was chosen (epoch seconds), for a chosen one.
    pub chosen_at: Option<f64>,
    /// Why the edition is what it is, and what to do about it.
    pub reason: ReasonView,
    /// The closest candidates, best first (for a guess or no match).
    pub candidates: Vec<EditionCandidateView>,
    /// The last edition change can still be taken back.
    pub undo_available: bool,
    /// The identity's row revision, 0 when the album has none. A guarded
    /// write echoes it.
    pub identity_revision: i64,
    /// `release` (a MusicBrainz release), `custom` (a custom edition),
    /// `group_only` (a release group with no release chosen) or `none`.
    pub edition_kind: EditionKind,
    /// Set while the chosen edition's files are still being placed on it.
    pub placing: Option<EditionPlacingView>,
    /// An identification of the album is queued or running, as after
    /// "Let DroppedNeedle choose".
    pub identifying: bool,
    /// The app writes the edition's tags and file names by itself after a
    /// choice: the album's folder manages it automatically and nothing
    /// holds it back.
    pub files_by_itself: bool,
    /// That write is still to happen.
    pub writing: bool,
    /// A file of the album sits in a folder that keeps its own tags (the
    /// Local metadata policy, of the folder or a path rule): the app
    /// writes no tags or names there, and downloads land as they came.
    pub keeps_own_tags: bool,
    /// The release group every file's tags name, when the guess fits
    /// another (`NAMED_GROUP_DIFFERS`): its editions are worth a look.
    pub named_release_group_mbid: Option<String>,
    /// Titles of the files whose audio sounds like another track of the
    /// guess (`AUDIO_DISAGREES`).
    pub disputed_tracks: Vec<String>,
    /// The caller marked the album's match "Looks wrong".
    pub looks_wrong: bool,
    /// How many people marked it.
    pub looks_wrong_count: u32,
}

/// A match reason, with the album's own facts in its sentence where it
/// names them.
fn match_reason_view(
    reason: reasons::Reason,
    album: &str,
    guess: Option<&CandidateEvidence>,
) -> ReasonView {
    let disputed = guess.map_or(0, |guess| {
        guess
            .track_evidence
            .iter()
            .filter(|track| {
                track
                    .evidence_kinds
                    .iter()
                    .any(|kind| kind == crate::matching::score::FINGERPRINT_DISPUTED)
            })
            .count()
    });
    let facts = reasons::MatchFacts {
        album,
        guess: guess.map(|guess| guess.album_title.as_str()),
        disputed,
    };
    let mut view = ReasonView::from(reason);
    if let Some(message) = reasons::match_sentence(reason.code, facts) {
        view.message = message;
    }
    view
}

/// The chosen edition's files are still being placed on it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionPlacingView {
    /// Failed tries so far; above 0 means MusicBrainz did not answer.
    pub attempts: u32,
}

impl EditionStatusView {
    fn of(
        status: EditionStatus,
        writes: AutomaticWrites,
        keeps_own_tags: bool,
        (looks_wrong, looks_wrong_count): (bool, u32),
    ) -> Self {
        let reason = match_reason_view(
            status.reason,
            &status.album_title,
            crate::edition::status::guess_of(&status.candidates, status.release_mbid.as_deref()),
        );
        Self {
            looks_wrong,
            looks_wrong_count,
            named_release_group_mbid: status.named_release_group_mbid,
            disputed_tracks: status.disputed_tracks,
            keeps_own_tags,
            identity_revision: status.identity_revision,
            edition_kind: status.edition_kind,
            placing: status
                .placing_attempts
                .map(|attempts| EditionPlacingView { attempts }),
            identifying: status.identifying,
            files_by_itself: writes.by_itself,
            writing: writes.pending,
            album_id: status.local_album_id,
            state: status.state,
            release_group_mbid: status.release_group_mbid,
            release_mbid: status.release_mbid,
            chosen_by_user_id: status.chosen_by_user_id,
            chosen_at: status.chosen_at,
            reason,
            candidates: status.candidates.iter().map(Into::into).collect(),
            undo_available: status.undo_available,
        }
    }
}

/// Choose an edition.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ChooseEditionBody {
    /// Any MusicBrainz release, from this album's release group or another.
    pub release_mbid: String,
    /// The `identity_revision` the edition status showed.
    pub expected_identity_revision: i64,
    /// Take the release even when it fits none of the files ("Use
    /// anyway"): no file is placed, and each reaches a track only by a
    /// match by hand. A release that fits a file is chosen as without it.
    #[serde(default)]
    pub use_anyway: bool,
}

/// The edition revision a change was decided on.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct EditionRevisionBody {
    /// The `identity_revision` the edition status showed.
    pub expected_identity_revision: i64,
}

/// The edition revision a removal was decided on.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct EditionRevisionQuery {
    /// The `identity_revision` the edition status or plan showed.
    pub expected_identity_revision: i64,
}

/// A file a retag would rewrite to the chosen edition's tags.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RetagFileView {
    pub track_id: String,
    pub root_id: String,
    pub rel_path: String,
}

/// What choosing an edition did.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionChoiceView {
    /// The surviving album id (may differ from the requested album when
    /// copies joined immediately).
    pub album_id: String,
    pub release_group_mbid: String,
    pub release_mbid: String,
    /// Files placed on a track of the edition: pass these to a retag
    /// preview to write the edition's tags into them.
    pub retag_files: Vec<RetagFileView>,
    /// Files the edition has no track for. They keep their recording.
    pub extra_track_ids: Vec<String>,
    /// Titles of the edition's tracks no file holds.
    pub missing_titles: Vec<String>,
    /// The album's edition as it now stands.
    pub status: EditionStatusView,
    /// Surviving album id when the requested album retired into another
    /// copy immediately; absent when the requested album itself survived.
    pub joined_into_album_id: Option<String>,
    /// Number of copies merged into the survivor immediately.
    pub joined_copy_count: usize,
    /// Why another live accepted copy on the same release stayed apart.
    pub copy_join_blocked: Option<CopyJoinBlock>,
}

/// Which edition to plan.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct EditionPlanQuery {
    /// Any MusicBrainz release; the album's current edition when absent.
    pub release_mbid: Option<String>,
}

/// One track of the planned edition.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionPlanTrackView {
    pub disc_number: u32,
    pub position: u32,
    pub title: String,
    pub recording_mbid: String,
    pub release_track_mbid: String,
    pub length_ms: Option<u64>,
    /// The file that holds this track; absent when the track is missing.
    pub local_track_id: Option<String>,
}

/// One of the album's files and what the edition makes of it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionPlanFileView {
    pub local_track_id: String,
    pub title: String,
    pub disc_number: u32,
    pub track_number: u32,
    /// The file's length, when the scan read it.
    pub length_ms: Option<u64>,
    /// An `other_version` file's edition track still counts as missing.
    pub fate: FileFate,
    /// The edition track the file keeps, duplicates or is another version
    /// of.
    pub edition_disc_number: Option<u32>,
    pub edition_position: Option<u32>,
    /// A sentence about the file's tags, when they need one:
    /// `TRACK_ID_CORRECTED` on a kept file whose track ID belongs to
    /// another edition (it is matched by its recording, and the ID is
    /// corrected when the album's MusicBrainz tags are written), or
    /// `ISRC_CORRECTED` on a kept file matched by its ISRC because its
    /// MusicBrainz IDs belong to another release (they are corrected the
    /// same way), or `TRACK_ID_ELSEWHERE` on a file that is not kept
    /// because its track ID belongs to another edition and it has no
    /// recording ID. Absent otherwise.
    pub note: Option<ReasonView>,
    /// A person matched this file to its edition track by hand, and the
    /// match stands: "Undo match" can take it back.
    pub matched_by_hand: bool,
    /// DroppedNeedle has written this file since a person matched it by
    /// hand, so "Undo match" is refused until that write is undone from
    /// History. False whenever `matched_by_hand` is false.
    pub match_written: bool,
    /// The edition track no file holds that this file may be matched to
    /// by hand: the one its disc and track number name, or on a whole
    /// album its place in file order. Set only on a file the edition does
    /// not place; nothing applies it by itself.
    pub suggested: Option<EditionSuggestionView>,
}

/// An edition track suggested for a file.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionSuggestionView {
    pub disc_number: u32,
    pub position: u32,
    pub release_track_mbid: String,
}

/// A medium of an edition that carries video, not downloadable audio.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct VideoDiscView {
    pub disc_number: u32,
    /// Its format as MusicBrainz names it, such as `DVD-Video`.
    pub format: String,
}

/// What MusicBrainz says about the planned edition.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionFactsView {
    pub title: String,
    pub disambiguation: Option<String>,
    /// Release date as MusicBrainz gives it (`YYYY`, `YYYY-MM` or
    /// `YYYY-MM-DD`).
    pub date: Option<String>,
    pub country: Option<String>,
    pub status: Option<String>,
    /// One format per medium that names one, in medium order.
    pub formats: Vec<String>,
    pub disc_count: u32,
    /// The edition's audio tracks: a video disc's tracks are not counted.
    pub track_count: u32,
    /// The media that carry video: their tracks are listed but never
    /// counted or fetched.
    pub video_discs: Vec<VideoDiscView>,
    /// The first label.
    pub label: Option<String>,
    /// The first catalog number.
    pub catalog_number: Option<String>,
    pub barcode: Option<String>,
}

/// What taking an edition would do to the album, before anything changes.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionPlanView {
    pub album_id: String,
    pub release_group_mbid: String,
    pub release_mbid: String,
    pub title: String,
    pub artist_name: String,
    /// The edition is already the album's edition.
    pub is_current: bool,
    /// The edition belongs to the album's current release group (false
    /// for an album with none).
    pub same_album: bool,
    /// The album identity's row revision the plan was read at, 0 when the
    /// album has none. Matching a file by hand echoes it.
    pub identity_revision: i64,
    pub edition: EditionFactsView,
    pub kept_count: usize,
    /// Audio tracks of the edition no file holds, including those a file
    /// is another version of. A video disc's tracks are not counted.
    pub missing_count: usize,
    /// Missing tracks no file is another version of: what "Get missing
    /// tracks" asks for.
    pub unowned_count: usize,
    pub duplicate_count: usize,
    pub other_version_count: usize,
    pub extra_count: usize,
    pub tracks: Vec<EditionPlanTrackView>,
    pub files: Vec<EditionPlanFileView>,
}

impl From<PlanReading> for EditionPlanView {
    fn from(reading: PlanReading) -> Self {
        let PlanReading {
            plan,
            identity_revision,
            matched_by_hand,
            match_written,
        } = reading;
        let count = |fate: FileFate| plan.files.iter().filter(|file| file.fate == fate).count();
        let (kept_count, duplicate_count, other_version_count, extra_count) = (
            count(FileFate::Keep),
            count(FileFate::Duplicate),
            count(FileFate::OtherVersion),
            count(FileFate::Extra),
        );
        let missing_count = plan.missing().count();
        let unowned_count = plan.unowned().count();
        let edition = plan.edition;
        Self {
            kept_count,
            missing_count,
            unowned_count,
            duplicate_count,
            other_version_count,
            extra_count,
            same_album: plan.same_album,
            identity_revision,
            edition: EditionFactsView {
                title: edition.title,
                disambiguation: edition.disambiguation,
                date: edition.date,
                country: edition.country,
                status: edition.status,
                formats: edition.formats,
                disc_count: edition.disc_count,
                track_count: edition.track_count,
                video_discs: edition
                    .video_discs
                    .into_iter()
                    .zip(edition.video_formats)
                    .map(|(disc_number, format)| VideoDiscView {
                        disc_number,
                        format,
                    })
                    .collect(),
                label: edition.label,
                catalog_number: edition.catalog_number,
                barcode: edition.barcode,
            },
            album_id: plan.local_album_id,
            release_group_mbid: plan.release_group_mbid,
            release_mbid: plan.release_mbid,
            title: plan.title,
            artist_name: plan.artist_name,
            is_current: plan.is_current,
            tracks: plan
                .tracks
                .into_iter()
                .map(|track| EditionPlanTrackView {
                    disc_number: track.disc,
                    position: track.position,
                    title: track.title,
                    recording_mbid: track.recording_mbid,
                    release_track_mbid: track.release_track_mbid,
                    length_ms: track.length_ms,
                    local_track_id: track.local_track_id,
                })
                .collect(),
            files: plan
                .files
                .into_iter()
                .map(|file| EditionPlanFileView {
                    matched_by_hand: matched_by_hand.contains(&file.local_track_id),
                    match_written: match_written.contains(&file.local_track_id),
                    local_track_id: file.local_track_id,
                    title: file.title,
                    disc_number: file.disc,
                    track_number: file.track,
                    length_ms: file.length_ms,
                    fate: file.fate,
                    edition_disc_number: file.edition_track.map(|(disc, _)| disc),
                    edition_position: file.edition_track.map(|(_, position)| position),
                    note: file.note.map(ReasonView::from),
                    suggested: file.suggested.map(|track| EditionSuggestionView {
                        disc_number: track.disc,
                        position: track.position,
                        release_track_mbid: track.release_track_mbid,
                    }),
                })
                .collect(),
        }
    }
}

/// Which albums the unconfirmed list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WaitingState {
    /// Matched by a guess nobody confirmed.
    Unconfirmed,
    /// Not matched at all.
    Unmatched,
    /// Someone marked the match "Looks wrong", whatever its state.
    LooksWrong,
}

/// Paging for the unconfirmed list.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct UnconfirmedQuery {
    /// Default: `unconfirmed`.
    #[param(inline)]
    pub state: Option<WaitingState>,
    /// Page size, 1 to 200 (default 50); more is read as 200.
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

/// One album whose match waits for a look.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WaitingAlbumView {
    pub album_id: String,
    /// The album as its files have it.
    pub title: String,
    pub artist_name: String,
    /// `unconfirmed` or `unmatched`; in the "Looks wrong" list, any state.
    pub state: EditionState,
    pub release_mbid: Option<String>,
    pub release_group_mbid: Option<String>,
    pub reason: ReasonView,
    /// When it was listed (epoch seconds): the match, or the newest
    /// "Looks wrong" mark.
    pub updated_at: f64,
    /// The identity's row revision, 0 when the album has none. "That's
    /// right" echoes it.
    pub identity_revision: i64,
    /// What "That's right" confirms, for a best guess.
    pub guess: Option<WaitingGuessView>,
    /// Indexed files the album holds.
    pub file_count: u32,
    /// How many people marked the match "Looks wrong".
    pub looks_wrong_count: u32,
}

/// The guess an album holds, as its row in the list names it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WaitingGuessView {
    pub title: String,
    pub artist_name: String,
    pub release_group_mbid: String,
    pub release_mbid: Option<String>,
    /// Files the guess accounts for closely.
    pub matched_files: u32,
}

impl From<WaitingAlbum> for WaitingAlbumView {
    fn from(album: WaitingAlbum) -> Self {
        let reason = match_reason_view(album.reason, &album.title, album.guess.as_ref());
        Self {
            guess: album.guess.map(|guess| WaitingGuessView {
                matched_files: u32::try_from(guess.supported_count()).unwrap_or(u32::MAX),
                title: guess.album_title,
                artist_name: guess.album_artist_name,
                release_group_mbid: guess.release_group_mbid,
                release_mbid: guess.release_mbid,
            }),
            file_count: album.file_count,
            looks_wrong_count: album.looks_wrong,
            album_id: album.local_album_id,
            title: album.title,
            artist_name: album.artist_name,
            state: album.state,
            release_mbid: album.release_mbid,
            release_group_mbid: album.release_group_mbid,
            reason,
            updated_at: album.updated_at,
            identity_revision: album.identity_revision,
        }
    }
}

fn read_status(
    ops: &Operations,
    management: &Management,
    album_id: &str,
    user_id: &str,
) -> Result<EditionStatusView, OperationError> {
    let status = ops
        .edition_status(album_id)?
        .ok_or(OperationError::NotFound(reasons::ALBUM_NOT_FOUND))?;
    let managed = |error| match error {
        ManagementError::Busy(cause) => OperationError::Busy(cause),
        other => OperationError::Store(other.to_string()),
    };
    let writes = management.writes_by_itself(album_id).map_err(managed)?;
    let keeps_own_tags = management.keeps_own_tags(album_id).map_err(managed)?;
    let looks_wrong = ops.looks_wrong_of(album_id, user_id)?;
    Ok(EditionStatusView::of(
        status,
        writes,
        keeps_own_tags,
        looks_wrong,
    ))
}

/// The album's edition as `user_id` reads it: their own "Looks wrong" mark
/// is theirs.
async fn status_of(
    services: &LibraryServices,
    album_id: &str,
    user_id: &str,
) -> Result<EditionStatusView, ApiError> {
    let ops = services.operations.clone();
    let management = services.management.clone();
    let (album_id, user_id) = (album_id.to_owned(), user_id.to_owned());
    blocking(move || read_status(&ops, &management, &album_id, &user_id)).await
}

/// Where the album's edition stands, and why.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition",
    params(("album_id" = String, Path, description = "Local album id")),
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album"),
    )
)]
pub async fn get_edition(
    State(services): State<LibraryServices>,
    User(caller): User,
    Path(album_id): Path<String>,
) -> Result<Json<EditionStatusView>, ApiError> {
    Ok(Json(
        status_of(&services, &album_id, caller.user_id()).await?,
    ))
}

/// Choose the album's edition: any release, from this album's release
/// group or another. Files the edition has no track for keep their
/// recording; nothing automatic changes the choice afterwards. With
/// `use_anyway`, a release that fits none of the files is taken placing
/// none: the files lose any track they had, and the album waits for its
/// files to be matched by hand.
#[utoipa::path(
    put,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = ChooseEditionBody,
    responses(
        (status = 200, description = "The choice and what it did", body = EditionChoiceView),
        (status = 400, description = "Not a release id, or the release fits none of the files and `use_anyway` is not set"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album, or MusicBrainz does not know the release"),
        (status = 409, description = "The album's edition changed since it was read (STALE_REVISION)"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn choose_edition(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<ChooseEditionBody>,
) -> Result<Json<EditionChoiceView>, ApiError> {
    let ops = services.operations.clone();
    let choice: EditionChoice = ops
        .choose_edition(
            &album_id,
            &body.release_mbid,
            body.expected_identity_revision,
            Some(caller.user_id()),
            body.use_anyway,
        )
        .await?;
    let status = status_of(&services, &choice.local_album_id, caller.user_id()).await?;
    Ok(Json(EditionChoiceView {
        album_id: choice.local_album_id,
        release_group_mbid: choice.release_group_mbid,
        release_mbid: choice.release_mbid,
        retag_files: choice
            .placed
            .into_iter()
            .map(|file| RetagFileView {
                track_id: file.local_track_id,
                root_id: file.root_id,
                rel_path: file.relative_path,
            })
            .collect(),
        extra_track_ids: choice.extra_track_ids,
        missing_titles: choice.missing_titles,
        status,
        joined_into_album_id: choice.joined_into_album_id,
        joined_copy_count: choice.joined_copy_count,
        copy_join_blocked: choice.copy_join_blocked,
    }))
}

/// "Let DroppedNeedle choose": drop the person's choice and pick the best
/// fit for the files again.
#[utoipa::path(
    delete,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition",
    params(("album_id" = String, Path, description = "Local album id"), EditionRevisionQuery),
    responses(
        (status = 200, description = "The album's edition, identification queued", body = EditionStatusView),
        (status = 400, description = "No revision given"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album"),
        (status = 409, description = "The album's edition changed since it was read (STALE_REVISION)"),
    )
)]
pub async fn hand_back_edition(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidQuery(query): ValidQuery<EditionRevisionQuery>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, user) = (album_id.clone(), caller.user_id().to_owned());
    let expected = query.expected_identity_revision;
    blocking(move || ops.hand_back_edition(&album, expected, &user)).await?;
    Ok(Json(
        status_of(&services, &album_id, caller.user_id()).await?,
    ))
}

/// "That's right": confirm the album's unconfirmed best guess.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/confirm",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = EditionRevisionBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album"),
        (status = 409, description = "Nothing waits for confirmation, or the edition changed since it was read (STALE_REVISION)"),
    )
)]
pub async fn confirm_edition(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<EditionRevisionBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, user) = (album_id.clone(), caller.user_id().to_owned());
    let expected = body.expected_identity_revision;
    let survivor = blocking(move || ops.confirm_match(&album, expected, &user)).await?;
    Ok(Json(
        status_of(&services, &survivor, caller.user_id()).await?,
    ))
}

/// Take back the album's last edition change.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/undo",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = EditionRevisionBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required, or admin role to undo \"Leave this album unmanaged\" (FORBIDDEN)"),
        (status = 404, description = "No change to take back"),
        (status = 409, description = "The edition changed since it was read, or again since the change (STALE_REVISION)"),
    )
)]
pub async fn undo_edition(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<EditionRevisionBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, user) = (album_id.clone(), caller.user_id().to_owned());
    let expected = body.expected_identity_revision;
    let admin = Admin::try_from(caller.principal().clone()).ok();
    blocking(move || ops.undo_edition_choice(&album, expected, &user, admin.as_ref())).await?;
    Ok(Json(
        status_of(&services, &album_id, caller.user_id()).await?,
    ))
}

/// Seal a custom edition.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct CustomEditionBody {
    /// A MusicBrainz release of the group the files are kept under.
    pub release_mbid: String,
    /// The `identity_revision` the edition status showed.
    pub expected_identity_revision: i64,
}

/// Leave the album unmanaged.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct LeaveUnmanagedBody {
    /// The `identity_revision` the edition status showed.
    pub expected_identity_revision: i64,
}

/// Keep the album's files as they are, as a custom edition of the
/// release's group: the tags, positions and file list are frozen as they
/// are now, and the release group becomes the album's chosen match.
/// Undo with `.../edition/undo`.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/custom",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = CustomEditionBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 400, description = "Not a release id, or the files cannot be sealed under that release group (CUSTOM_EDITION_NOT_SEALABLE)"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown album, or MusicBrainz does not know the release"),
        (status = 409, description = "The album changed since it was read (STALE_REVISION)"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn seal_custom_edition(
    State(services): State<LibraryServices>,
    caller: Admin,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<CustomEditionBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    services
        .operations
        .seal_custom_edition(
            &album_id,
            &body.release_mbid,
            body.expected_identity_revision,
            caller.user_id(),
        )
        .await?;
    Ok(Json(
        status_of(&services, &album_id, caller.user_id()).await?,
    ))
}

/// Leave the album unmanaged: its exact edition goes (the release group
/// stays as the person's choice) and Library Management leaves its files
/// alone until "Manage it again". Undo with `.../edition/undo`.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/leave-unmanaged",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = LeaveUnmanagedBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown album"),
        (status = 409, description = "The album's edition changed since it was read (STALE_REVISION)"),
    )
)]
pub async fn leave_unmanaged(
    State(services): State<LibraryServices>,
    caller: Admin,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<LeaveUnmanagedBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, user) = (album_id.clone(), caller.user_id().to_owned());
    blocking(move || ops.leave_unmanaged(&album, body.expected_identity_revision, &user)).await?;
    Ok(Json(
        status_of(&services, &album_id, caller.user_id()).await?,
    ))
}

/// What taking an edition would do: which files keep their place, which
/// are second copies, other versions or extras, and which edition tracks
/// are missing. Asks MusicBrainz for the release; changes nothing. The
/// album's own edition is open to every signed-in user; planning another
/// release is for curators, who can choose it.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/plan",
    params(("album_id" = String, Path, description = "Local album id"), EditionPlanQuery),
    responses(
        (status = 200, description = "The plan", body = EditionPlanView),
        (status = 400, description = "Bad release id, or the album has no edition to plan"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required to plan another release"),
        (status = 404, description = "Unknown album, or MusicBrainz does not know the release"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn plan_edition(
    State(ops): State<Operations>,
    User(caller): User,
    Path(album_id): Path<String>,
    ValidQuery(query): ValidQuery<EditionPlanQuery>,
) -> Result<Json<EditionPlanView>, ApiError> {
    if query.release_mbid.is_some() {
        Curator::try_from(caller)?;
    }
    let plan = ops
        .read_edition_plan(&album_id, query.release_mbid.as_deref())
        .await?;
    Ok(Json(plan.into()))
}

/// Match a file by hand.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct MatchFileBody {
    /// A track of the album's current edition that no file holds.
    pub release_track_mbid: String,
    /// The `identity_revision` the edition plan showed.
    pub expected_identity_revision: i64,
}

/// Match one file to a track of the album's edition by hand.
///
/// A file the edition did not place goes on a track no file holds, and
/// then counts as that track. On an edition the app picked, the edition
/// becomes the person's, as "Looks right" makes it. No file is read or
/// written.
#[utoipa::path(
    put,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/files/{track_id}",
    params(
        ("album_id" = String, Path, description = "Local album id"),
        ("track_id" = String, Path, description = "Local track id of the file"),
    ),
    request_body = MatchFileBody,
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 400, description = "The album has no edition, or the track is not on it"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album, or the file is not one of its files"),
        (status = 409, description = "The edition changed (STALE_REVISION), the file is already on a track, another file holds the track, or the album is a custom edition"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn match_edition_file(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path((album_id, track_id)): Path<(String, String)>,
    ValidJson(body): ValidJson<MatchFileBody>,
) -> Result<Json<EditionStatusView>, ApiError> {
    services
        .operations
        .match_file(
            &album_id,
            &track_id,
            &body.release_track_mbid,
            body.expected_identity_revision,
            caller.user_id(),
        )
        .await?;
    Ok(Json(
        status_of(&services, &album_id, caller.user_id()).await?,
    ))
}

/// Undo a file's match by hand.
///
/// The file's identity goes back to what it was before the match. Plays
/// and favorites that moved to it stay.
#[utoipa::path(
    delete,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/files/{track_id}",
    params(
        ("album_id" = String, Path, description = "Local album id"),
        ("track_id" = String, Path, description = "Local track id of the file"),
        EditionRevisionQuery,
    ),
    responses(
        (status = 200, description = "The album's edition", body = EditionStatusView),
        (status = 400, description = "No revision given"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album, not one of its files, or no match to undo"),
        (status = 409, description = "The edition or the match changed since (STALE_REVISION), or the app has written the file since"),
    )
)]
pub async fn unmatch_edition_file(
    State(services): State<LibraryServices>,
    caller: Curator,
    Path((album_id, track_id)): Path<(String, String)>,
    ValidQuery(query): ValidQuery<EditionRevisionQuery>,
) -> Result<Json<EditionStatusView>, ApiError> {
    let ops = services.operations.clone();
    let (album, track, user) = (album_id.clone(), track_id, caller.user_id().to_owned());
    let expected = query.expected_identity_revision;
    blocking(move || ops.unmatch_file(&album, &track, expected, &user)).await?;
    Ok(Json(
        status_of(&services, &album_id, caller.user_id()).await?,
    ))
}

/// Extra files to move to the recycle bin.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct RemoveExtrasBody {
    /// Local track ids the album's edition plan marks anything but `keep`.
    pub track_ids: Vec<String>,
    /// The `identity_revision` the edition plan showed.
    pub expected_identity_revision: i64,
    /// Remove it even when someone else has it in their library. An admin's
    /// word only: ignored for anyone else, who is refused (OTHERS_HAVE_IT).
    #[serde(default)]
    pub for_everyone: bool,
}

/// What removing extras did.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RemoveExtrasView {
    pub removed_track_ids: Vec<String>,
}

/// Move files the album's edition has no place for (second copies, other
/// versions and files not on it) to the recycle bin: every fate but
/// `keep`. Only files the current plan marks that way are accepted;
/// nothing runs on its own. The album's removals list it for Put back.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/extras/remove",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = RemoveExtrasBody,
    responses(
        (status = 200, description = "Files recycled", body = RemoveExtrasView),
        (status = 400, description = "A picked file keeps its place on the edition, or nothing was picked"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album or track"),
        (status = 409, description = "Someone else has a picked file in their library (OTHERS_HAVE_IT), the edition changed since the plan was read (STALE_REVISION), the library is busy or off, or a file is outside the library folders"),
        (status = 422, description = "A file could not be recycled; nothing changed"),
        (status = 503, description = "MusicBrainz is not answering"),
    )
)]
pub async fn remove_extras(
    State(mutations): State<Mutations>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<RemoveExtrasBody>,
) -> Result<Json<RemoveExtrasView>, ApiError> {
    let for_everyone = body.for_everyone && caller.is_admin();
    let (check, songs) = (mutations.clone(), body.track_ids.clone());
    let actor = caller.user_id().to_owned();
    blocking(move || check.check_others(Doomed::Tracks(&songs), &actor, for_everyone)).await?;
    let removed = mutations
        .remove_extras(
            &album_id,
            body.track_ids,
            body.expected_identity_revision,
            caller.user_id(),
        )
        .await
        .map_err(|error| match error {
            ExtrasError::Plan(error) => ApiError::from(error),
            ExtrasError::Remove(error) => ApiError::from(error),
        })?;
    Ok(Json(RemoveExtrasView {
        removed_track_ids: removed.track_ids,
    }))
}

/// Albums whose match is a best guess waiting for a look (or, with
/// `state=unmatched`, albums nothing fits). Newest first.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/unconfirmed",
    params(UnconfirmedQuery),
    responses(
        (status = 200, description = "One page of albums", body = Page<WaitingAlbumView>),
        (status = 400, description = "Unknown state or bad cursor"),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_unconfirmed(
    State(ops): State<Operations>,
    _caller: User,
    ValidQuery(query): ValidQuery<UnconfirmedQuery>,
) -> Result<Json<Page<WaitingAlbumView>>, ApiError> {
    let which = match query.state.unwrap_or(WaitingState::Unconfirmed) {
        WaitingState::Unconfirmed => Waiting::Unconfirmed,
        WaitingState::Unmatched => Waiting::Unmatched,
        WaitingState::LooksWrong => Waiting::LooksWrong,
    };
    let paging = PageRequest::<u32>::read(query.limit, query.cursor.as_deref(), 50, PAGE_MAX)?;
    let (limit, offset) = (paging.limit as u32, paging.after.unwrap_or(0));
    let (items, total) = blocking(move || ops.waiting_albums(which, limit, offset)).await?;
    let items = items.into_iter().map(Into::into).collect();
    Ok(Json(Page::at_offset(
        items,
        offset.into(),
        limit.into(),
        total,
    )))
}

/// Mark an album's match as looking wrong, or take the mark back.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct LooksWrongBody {
    pub looks_wrong: bool,
}

/// The caller's own "Looks wrong" mark.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct LooksWrongView {
    pub looks_wrong: bool,
}

/// "Looks wrong": mark the album's match as looking wrong, so curators
/// check it, or take your own mark back. Each person's mark is their own.
#[utoipa::path(
    put,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/looks-wrong",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = LooksWrongBody,
    responses(
        (status = 200, description = "The caller's mark", body = LooksWrongView),
        (status = 400, description = "No `looks_wrong` given"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "Unknown album"),
    )
)]
pub async fn mark_looks_wrong(
    State(ops): State<Operations>,
    User(caller): User,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<LooksWrongBody>,
) -> Result<Json<LooksWrongView>, ApiError> {
    let user = caller.user_id().to_owned();
    let looks_wrong = body.looks_wrong;
    blocking(move || ops.mark_looks_wrong(&album_id, &user, looks_wrong)).await?;
    Ok(Json(LooksWrongView { looks_wrong }))
}

/// A curator finds nothing wrong with the album's match: every "Looks
/// wrong" mark on it goes. Choosing, confirming or handing back its
/// edition clears them too.
#[utoipa::path(
    delete,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/looks-wrong",
    params(("album_id" = String, Path, description = "Local album id")),
    responses(
        (status = 204, description = "No mark is left"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album"),
    )
)]
pub async fn clear_looks_wrong(
    State(ops): State<Operations>,
    _caller: Curator,
    Path(album_id): Path<String>,
) -> Result<axum::http::StatusCode, ApiError> {
    blocking(move || ops.clear_looks_wrong(&album_id)).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Writing the edition's tags.
// ---------------------------------------------------------------------------

impl From<EditionTagsError> for ApiError {
    fn from(error: EditionTagsError) -> Self {
        match error {
            EditionTagsError::Refused(reason) => refused(axum::http::StatusCode::CONFLICT, reason),
            EditionTagsError::Management(error) => error.into(),
        }
    }
}

/// Preview the edition's tags in the album's files.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct EditionTagsBody {
    /// The album's edition, as the edition status showed it.
    pub release_mbid: String,
    /// The `identity_revision` the edition status showed.
    pub expected_identity_revision: i64,
}

/// A tag write or its undo, queued, and the token that applies it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionTagsQueuedView {
    pub job_id: String,
    /// Pass to `.../apply`; it is shown once.
    pub preview_token: String,
    /// When the preview can no longer be applied (epoch seconds).
    pub expires_at: f64,
}

impl From<PreviewHandle> for EditionTagsQueuedView {
    fn from(handle: PreviewHandle) -> Self {
        Self {
            job_id: handle.job_id,
            preview_token: handle.preview_token,
            expires_at: handle.expires_at,
        }
    }
}

/// Where a tag write stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditionTagsStep {
    /// Queued behind other Library Management work.
    Waiting,
    /// The files are being read and planned.
    Planning,
    /// Planned: the files list what changes.
    Ready,
    /// Being written.
    Writing,
    /// Written.
    Done,
    /// Ended without being written; `reason` says why.
    Failed,
}

/// One tag that changes. Several values are joined with "; "; absent
/// means the tag is not there.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionTagChangeView {
    /// Tag field name, or `musicbrainz_ids` for the MusicBrainz ids,
    /// counted in `to`.
    pub field: String,
    pub from: Option<String>,
    pub to: Option<String>,
}

/// One file of a tag write and what it changes there.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionTagFileView {
    pub track_id: Option<String>,
    /// The file's path in its library folder.
    pub path: String,
    pub changes: Vec<EditionTagChangeView>,
    /// Tags outside the profile's fields that the write removes.
    pub removed_tags: Vec<String>,
    /// The embedded cover art changes.
    pub artwork_changed: bool,
    /// Files written next to it (a cover, a lyrics file), by path.
    pub added_files: Vec<String>,
    /// Why the file is left alone, when it is.
    pub blocked: Option<ReasonView>,
}

/// A tag write as the edition sheet shows it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct EditionTagsJobView {
    pub job_id: String,
    pub step: EditionTagsStep,
    /// This job puts an earlier tag write back.
    pub undo: bool,
    /// A finished write, whole or partial, that `.../undo` can still put
    /// back.
    pub undo_available: bool,
    /// Echo this on apply and undo.
    pub row_revision: i64,
    /// Planned, current and not expired.
    pub ready_to_apply: bool,
    pub expired: bool,
    /// Why a planned write can no longer be applied, in words.
    pub stale_reasons: Vec<String>,
    /// Why the job ended without writing, when it did.
    pub reason: Option<ReasonView>,
    /// Every planned file, once planning is done.
    pub files: Vec<EditionTagFileView>,
}

/// Fields shown first, in this order; the rest follow by name.
const SHOWN_FIRST: [&str; 10] = [
    "album",
    "album_artist",
    "title",
    "artist",
    "track_number",
    "disc_number",
    "date",
    "label",
    "catalog_number",
    "barcode",
];

fn tag_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(text) => (!text.is_empty()).then(|| text.clone()),
        serde_json::Value::Array(values) => {
            let parts: Vec<String> = values.iter().filter_map(tag_text).collect();
            (!parts.is_empty()).then(|| parts.join("; "))
        }
        other => Some(other.to_string()),
    }
}

fn tag_changes(mutations: &[FieldMutation]) -> Vec<EditionTagChangeView> {
    let rank = |name: &str| {
        SHOWN_FIRST
            .iter()
            .position(|shown| *shown == name)
            .unwrap_or(SHOWN_FIRST.len())
    };
    let (ids, mut shown): (Vec<&FieldMutation>, Vec<&FieldMutation>) = mutations
        .iter()
        .partition(|mutation| mutation.name.starts_with("musicbrainz_"));
    shown.sort_by(|a, b| (rank(&a.name), &a.name).cmp(&(rank(&b.name), &b.name)));
    let mut changes: Vec<EditionTagChangeView> = shown
        .into_iter()
        .map(|mutation| EditionTagChangeView {
            field: mutation.name.clone(),
            from: tag_text(&mutation.before),
            to: tag_text(&mutation.after),
        })
        .collect();
    if !ids.is_empty() {
        changes.push(EditionTagChangeView {
            field: "musicbrainz_ids".to_owned(),
            from: None,
            to: Some(format!("{} changed", ids.len())),
        });
    }
    changes
}

impl From<PlannedItem> for EditionTagFileView {
    fn from(item: PlannedItem) -> Self {
        let blocked = if item.eligibility.writes() {
            None
        } else {
            item.facts.reason.clone().map(|reason| ReasonView {
                code: reason.code,
                message: reason.message,
                action: reason.action,
            })
        };
        Self {
            track_id: item.track_id,
            path: item.source_rel,
            changes: tag_changes(&item.diff.field_mutations),
            removed_tags: item
                .diff
                .scrubbed_raw_tags
                .into_iter()
                .map(|tag| tag.key)
                .collect(),
            artwork_changed: item.diff.artwork_changed,
            added_files: item
                .diff
                .generated
                .into_iter()
                .map(|file| file.destination_relative_path)
                .collect(),
            blocked,
        }
    }
}

impl From<EditionTagsJob> for EditionTagsJobView {
    fn from(found: EditionTagsJob) -> Self {
        let detail = found.detail;
        let job = &detail.job;
        let step = match (job.state, Some(detail.phase)) {
            (OperationState::Succeeded, _) => EditionTagsStep::Done,
            (OperationState::Failed | OperationState::Cancelled | OperationState::Stopped, _) => {
                EditionTagsStep::Failed
            }
            (OperationState::Running, Some(ManagementPhase::Planning)) => EditionTagsStep::Planning,
            (_, Some(ManagementPhase::Ready)) => EditionTagsStep::Ready,
            (
                _,
                Some(
                    ManagementPhase::Applying
                    | ManagementPhase::Undoing
                    | ManagementPhase::Restoring
                    | ManagementPhase::Complete,
                ),
            ) => EditionTagsStep::Writing,
            _ => EditionTagsStep::Waiting,
        };
        Self {
            job_id: job.id.clone(),
            step,
            undo: found.undo,
            undo_available: found.undo_available,
            row_revision: job.row_revision,
            ready_to_apply: detail.ready_for_confirmation,
            expired: detail.expired,
            reason: job
                .terminal_code
                .as_deref()
                .filter(|_| step == EditionTagsStep::Failed)
                .map(|code| crate::reasons::terminal(code).into()),
            stale_reasons: detail.stale_reasons,
            files: found.items.into_iter().map(Into::into).collect(),
        }
    }
}

/// Apply a planned tag write, or its undo.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct EditionTagsApplyBody {
    pub preview_token: String,
    /// The `row_revision` the job showed.
    pub expected_row_revision: i64,
    /// Makes a retried apply answer with the same job.
    pub idempotency_key: String,
}

/// Plan putting a tag write back.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct EditionTagsUndoBody {
    /// The `row_revision` the written job showed.
    pub expected_row_revision: i64,
    /// Makes a retried undo answer with the same job.
    pub idempotency_key: String,
}

/// Preview the album's edition's tags in its files: the files placed on a
/// track of the edition, with the tags the album folder's profile writes
/// (its fields, scripts, overrides, artwork and lyrics). Nothing is
/// renamed or moved. Planning runs in the background; read the job until
/// it is ready, then apply it.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/tags",
    params(("album_id" = String, Path, description = "Local album id")),
    request_body = EditionTagsBody,
    responses(
        (status = 200, description = "The tag write, queued", body = EditionTagsQueuedView),
        (status = 400, description = "The folder's profile cannot be used"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown album"),
        (status = 409, description = "The edition changed (STALE_REVISION); the album has no edition from MusicBrainz, is left unmanaged, is still being placed, spans two folders or is written by itself; no file sits on the edition; the profile writes no tags; or the Library Management settings cannot be read"),
    )
)]
pub async fn create_edition_tags(
    State(management): State<Management>,
    caller: Curator,
    Path(album_id): Path<String>,
    ValidJson(body): ValidJson<EditionTagsBody>,
) -> Result<Json<EditionTagsQueuedView>, ApiError> {
    let caller = caller.into_principal();
    let handle = blocking(move || {
        management.create_edition_tags(
            &album_id,
            &body.release_mbid,
            body.expected_identity_revision,
            &caller,
        )
    })
    .await?;
    Ok(Json(handle.into()))
}

/// One of the album's tag writes, or the undo of one, that the caller
/// made; an admin reads any.
#[utoipa::path(
    get,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/tags/{job_id}",
    params(
        ("album_id" = String, Path, description = "Local album id"),
        ("job_id" = String, Path, description = "The tag write's job id"),
    ),
    responses(
        (status = 200, description = "The tag write", body = EditionTagsJobView),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown tag write, or another curator's"),
    )
)]
pub async fn get_edition_tags(
    State(management): State<Management>,
    caller: Curator,
    Path((album_id, job_id)): Path<(String, String)>,
) -> Result<Json<EditionTagsJobView>, ApiError> {
    let caller = caller.into_principal();
    let found = blocking(move || management.edition_tags(&album_id, &job_id, &caller)).await?;
    Ok(Json(found.into()))
}

/// Write a planned tag write, or put an earlier one back with its undo.
/// The files are written in the background.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/tags/{job_id}/apply",
    params(
        ("album_id" = String, Path, description = "Local album id"),
        ("job_id" = String, Path, description = "The tag write's job id"),
    ),
    request_body = EditionTagsApplyBody,
    responses(
        (status = 200, description = "Writing", body = EditionTagsJobView),
        (status = 400, description = "Wrong token, another curator's tag write, or no request key"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown tag write, or another curator's"),
        (status = 409, description = "Expired, changed since it was planned, or nothing to write"),
    )
)]
pub async fn apply_edition_tags(
    State(management): State<Management>,
    caller: Curator,
    Path((album_id, job_id)): Path<(String, String)>,
    ValidJson(body): ValidJson<EditionTagsApplyBody>,
) -> Result<Json<EditionTagsJobView>, ApiError> {
    let caller = caller.into_principal();
    let request = ApplyRequest {
        preview_token: body.preview_token,
        expected_row_revision: body.expected_row_revision,
        idempotency_key: body.idempotency_key,
        confirmation: true,
        selection: None,
    };
    let found =
        blocking(move || management.apply_edition_tags(&album_id, &job_id, request, &caller))
            .await?;
    Ok(Json(found.into()))
}

/// Plan putting a written tag write back, as a job read and applied like
/// the write itself.
#[utoipa::path(
    post,
    tag = "library management",
    path = "/api/v3/library/albums/{album_id}/edition/tags/{job_id}/undo",
    params(
        ("album_id" = String, Path, description = "Local album id"),
        ("job_id" = String, Path, description = "The written tag write's job id"),
    ),
    request_body = EditionTagsUndoBody,
    responses(
        (status = 200, description = "The undo, queued", body = EditionTagsQueuedView),
        (status = 400, description = "Bad body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Curator role required"),
        (status = 404, description = "Unknown tag write, or another curator's"),
        (status = 409, description = "Not written, already undone, changed since the page loaded, or the Library Management settings cannot be read"),
    )
)]
pub async fn undo_edition_tags(
    State(management): State<Management>,
    caller: Curator,
    Path((album_id, job_id)): Path<(String, String)>,
    ValidJson(body): ValidJson<EditionTagsUndoBody>,
) -> Result<Json<EditionTagsQueuedView>, ApiError> {
    let caller = caller.into_principal();
    let handle = blocking(move || {
        management.undo_edition_tags(
            &album_id,
            &job_id,
            body.expected_row_revision,
            &body.idempotency_key,
            &caller,
        )
    })
    .await?;
    Ok(Json(handle.into()))
}
