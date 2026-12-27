//! Edition status, plan, choice, and unconfirmed-queue HTTP view models.

use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::corrections::CopyJoinBlock;
use crate::edition::plan::{FileFate, PlanReading};
use crate::edition::status::{EditionKind, EditionState, EditionStatus, WaitingAlbum};
use crate::http::models::{self, PenaltyView};
use crate::http::operations::ReasonView;
use crate::http::repairs::AutomaticEditionUndoInfoView;
use crate::identify::models::CandidateEvidence;
use crate::management::automatic::AutomaticWrites;
use crate::reasons;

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
    pub track_diffs: Vec<models::TrackDiffView>,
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
                    Some(models::TrackDiffView {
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
    /// Revisions to echo when undoing the album's last automatic edition
    /// acceptance; populated for admins only while the undo still applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automatic_undo: Option<AutomaticEditionUndoInfoView>,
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
    pub(super) fn of(
        status: EditionStatus,
        writes: AutomaticWrites,
        keeps_own_tags: bool,
        (looks_wrong, looks_wrong_count): (bool, u32),
        is_admin: bool,
    ) -> Self {
        let reason = match_reason_view(
            status.reason,
            &status.album_title,
            crate::edition::status::guess_of(&status.candidates, status.release_mbid.as_deref()),
        );
        let automatic_undo = is_admin.then_some(status.automatic_undo).flatten().map(
            |(expected_album_revision, expected_identity_revision)| AutomaticEditionUndoInfoView {
                expected_album_revision,
                expected_identity_revision,
            },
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
            automatic_undo,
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
        let kept_count = plan.kept().count();
        let (duplicate_count, other_version_count, extra_count) = (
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
