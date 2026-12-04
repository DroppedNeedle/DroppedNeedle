//! Identity types: who decided, what proves it, and what survives.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::matching::{PenaltyShare, Release};

pub use crate::identity::DecisionSource;

/// Per-track verdict against one candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceClass {
    Supported,
    Unknown,
    Contradictory,
}

/// Terminal outcomes of one identification attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentificationOutcome {
    Identified,
    EditionUncertain,
    NoCandidate,
    Ambiguous,
    Contradictory,
    InsufficientEvidence,
    KeptTagged,
    ProviderDeferred,
    Failed,
}

/// One candidate the matcher scored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CandidateEvidence {
    pub candidate_key: String,
    pub release_group_mbid: String,
    pub release_mbid: Option<String>,
    pub album_title: String,
    pub album_artist_name: String,
    pub track_evidence: Vec<TrackEvidence>,
    /// `1 - distance`, for sorting and display.
    pub score: f64,
    pub reason_code: String,
    /// Library distance from the matcher: 0 is a perfect match.
    #[serde(default)]
    pub distance: f64,
    /// What the distance is made of, largest share first.
    #[serde(default)]
    pub penalties: Vec<PenaltyShare>,
    /// Candidate release date (`YYYY`, `YYYY-MM`, or `YYYY-MM-DD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    /// Candidate country code (`US`, `GB`, `XW`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Candidate medium formats (`CD`, `Digital Media`, ...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_formats: Vec<String>,
    /// Candidate release disambiguation comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disambiguation: Option<String>,
    /// Total tracks on the candidate release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tracks: Option<usize>,
}

impl CandidateEvidence {
    pub fn supported_count(&self) -> usize {
        self.track_evidence
            .iter()
            .filter(|t| t.classification == EvidenceClass::Supported)
            .count()
    }

    pub fn contradictory_count(&self) -> usize {
        self.track_evidence
            .iter()
            .filter(|t| t.classification == EvidenceClass::Contradictory)
            .count()
    }
}

/// Track-level local-vs-candidate diff captured for transparent review and
/// edition-picker display.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackDiff {
    pub local_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_duration_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_duration_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_delta_secs: Option<f64>,
    #[serde(default)]
    pub local_disc_number: u32,
    #[serde(default)]
    pub local_track_number: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_disc_number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_track_position: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_distance: Option<f64>,
}

/// Per-track evidence inside one candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackEvidence {
    pub local_track_id: String,
    pub classification: EvidenceClass,
    pub evidence_kinds: Vec<String>,
    pub recording_mbid: Option<String>,
    pub release_track_mbid: Option<String>,
    /// Local-vs-candidate diff for this track, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<TrackDiff>,
}

/// The durable album identity row: what the library believes, and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumIdentity {
    pub local_album_id: String,
    pub provider: String,
    pub release_group_mbid: Option<String>,
    pub release_mbid: Option<String>,
    pub decision_source: DecisionSource,
    pub row_revision: u64,
}

/// The durable track identity row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackIdentity {
    pub local_track_id: String,
    pub provider: String,
    pub recording_mbid: Option<String>,
    pub release_track_mbid: Option<String>,
    pub decision_source: DecisionSource,
    pub row_revision: u64,
}

/// An automatic win to seal: the album's release and the supported
/// tracks' recordings. The store writes it in one go and never over a
/// curator's row.
#[derive(Debug, Clone, PartialEq)]
pub struct AutomaticSeal {
    pub local_album_id: String,
    pub release_group_mbid: String,
    pub release_mbid: Option<String>,
    pub tracks: Vec<TrackIdentity>,
    /// How sure the seal is: `None` is a confident match (any flag
    /// clears); a flag marks a best guess. Written with the seal.
    pub flag: Option<MatchFlag>,
}

/// The album identity row an automatic exact-edition seal replaced, as kept
/// in `library_automatic_edition_undo.prior_identity_json`. Keys are v2's
/// column names, and every field is optional, so snapshots v2 wrote read
/// too.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PriorAlbumIdentity {
    pub release_group_mbid: Option<String>,
    pub release_mbid: Option<String>,
    pub decision_source: Option<DecisionSource>,
    pub matcher_version: Option<String>,
    pub attempt_id: Option<String>,
    pub selected_by_user_id: Option<String>,
    pub selected_at: Option<f64>,
    pub row_revision: Option<i64>,
}

/// One track identity row the seal replaced, as kept in
/// `prior_track_identities_json` (v2 keys, every field optional).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PriorTrackIdentity {
    pub local_track_id: String,
    pub recording_mbid: Option<String>,
    pub release_mbid: Option<String>,
    pub release_track_mbid: Option<String>,
    pub medium_position: Option<i64>,
    pub release_track_position: Option<i64>,
    pub decision_source: Option<DecisionSource>,
    pub attempt_id: Option<String>,
    pub selected_at: Option<f64>,
}

/// A retired local id that keeps resolving to its survivor, so favorites
/// and play history never break.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alias {
    pub retired_id: String,
    pub surviving_id: String,
    pub kind: AliasKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)]
pub enum AliasKind {
    MergedAlbum,
    MergedArtist,
}

/// One durable identification queue job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdentifyJob {
    pub id: String,
    pub local_album_id: String,
    pub kind: IdentifyKind,
    pub priority: u32,
    pub state: JobState,
    pub attempts: u32,
    pub not_before_ms: u64,
    pub input_revision: String,
    pub requested_by_user_id: Option<String>,
    pub failure_code: Option<String>,
    /// When the claim that holds the job runs out (ms); `None` unless it
    /// is running. A landing names it, so an attempt whose lease another
    /// worker took over lands nothing.
    #[serde(default)]
    pub lease_expires_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IdentifyKind {
    Automatic,
    Manual,
    Historical,
}

droppedneedle_kernel::spelled!(IdentifyKind {
    Automatic => "automatic",
    Manual => "manual",
    Historical => "historical",
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = IdentifyJobState)]
pub enum JobState {
    Queued,
    Running,
    Deferred,
    Succeeded,
    Failed,
    Attention,
}

droppedneedle_kernel::spelled!(JobState {
    Queued => "queued",
    Running => "running",
    Deferred => "deferred",
    Succeeded => "succeeded",
    Failed => "failed",
    Attention => "attention",
});

/// What AcoustID made of a kept fingerprint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FingerprintState {
    Matched,
    NoMatch,
    /// Not asked yet: the lookup waits.
    Deferred,
}

droppedneedle_kernel::spelled!(FingerprintState {
    Matched => "matched",
    NoMatch => "no_match",
    Deferred => "deferred",
});

/// One ambiguous case waiting on a curator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewItem {
    pub id: String,
    pub local_album_id: String,
    pub reason_code: String,
    pub candidates: Vec<CandidateEvidence>,
    pub state: ReviewState,
    pub resolved_by_user_id: Option<String>,
    pub selected_candidate_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Pending,
    Approved,
    Rejected,
    /// Closed without a decision; the album stays as it is.
    Dismissed,
    /// The album's files were taken out of the library.
    Excluded,
}

droppedneedle_kernel::spelled!(ReviewState {
    Pending => "pending",
    Approved => "approved",
    Rejected => "rejected",
    Dismissed => "dismissed",
    Excluded => "excluded",
});

/// Identity summary: the whole case for one album on one card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdentityBrief {
    pub local_album_id: String,
    pub identity: Option<AlbumIdentity>,
    pub outcome: Option<IdentificationOutcome>,
    pub reason_code: String,
    pub revisable: bool,
    pub protected_source: Option<DecisionSource>,
    pub candidates: Vec<CandidateEvidence>,
    pub pending_review_id: Option<String>,
    pub aliases: Vec<Alias>,
}

impl IdentityBrief {
    pub fn unresolved(local_album_id: &str, reason_code: &str) -> Self {
        Self {
            local_album_id: local_album_id.to_owned(),
            identity: None,
            outcome: None,
            reason_code: reason_code.to_owned(),
            revisable: true,
            protected_source: None,
            candidates: Vec::new(),
            pending_review_id: None,
            aliases: Vec::new(),
        }
    }
}

/// Local album facts the matcher reads: tags plus embedded provider ids.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalAlbumFacts {
    pub local_album_id: String,
    pub title: String,
    pub album_artist_name: String,
    pub year: Option<i32>,
    pub tracks: Vec<LocalTrackFacts>,
    /// Track ids whose membership is locked to another album.
    pub locked_track_ids: Vec<String>,
    /// Compilation flag from tags; composite credits need care.
    pub is_compilation: bool,
    /// The album's input revision, read with these facts.
    #[serde(default)]
    pub input_revision: String,
}

/// Local track facts the matcher reads.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalTrackFacts {
    pub local_track_id: String,
    pub title: String,
    pub artist_name: String,
    pub track_number: u32,
    pub disc_number: u32,
    pub duration_secs: Option<u64>,
    pub recording_mbid: Option<String>,
    pub release_track_mbid: Option<String>,
    pub release_mbid: Option<String>,
    pub release_group_mbid: Option<String>,
    /// Where the file lives, for fingerprinting.
    #[serde(default)]
    pub root_id: String,
    #[serde(default)]
    pub relative_path: String,
    /// The file's size and mtime revision, which keys stored prints.
    #[serde(default)]
    pub stat_revision: String,
    /// Length with its fraction of a second, when known.
    #[serde(default)]
    pub duration_exact: Option<f64>,
    /// The length was measured from the audio, not estimated from an
    /// MP3's bitrate. False when the scan has not said yet.
    #[serde(default)]
    pub duration_measured: bool,
    /// Edition hints from the tags (`MEDIA`, `BARCODE`, `CATALOGNUMBER`,
    /// `RELEASECOUNTRY`, `TOTALDISCS`).
    #[serde(default)]
    pub media: Option<String>,
    #[serde(default)]
    pub barcode: Option<String>,
    #[serde(default)]
    pub catalog_number: Option<String>,
    #[serde(default)]
    pub release_country: Option<String>,
    #[serde(default)]
    pub total_discs: Option<u32>,
    /// The file's ISRCs, as the scan stored them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isrcs: Vec<String>,
}

/// How sure identification is of an album's match, when it is not sure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchFlagState {
    /// The best guess is applied but nobody confirmed it.
    Unconfirmed,
    /// Nothing fits: the album keeps its own tags.
    Unmatched,
}

droppedneedle_kernel::spelled!(MatchFlagState {
    Unconfirmed => "unconfirmed",
    Unmatched => "unmatched",
});

/// An album's match flag: why identification is unsure, and the closest
/// candidates for a person to compare.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchFlag {
    pub state: MatchFlagState,
    pub reason_code: String,
    pub release_mbid: Option<String>,
    pub candidates: Vec<CandidateEvidence>,
}

/// Provider recall result: candidate releases with their tracklists,
/// plus what fingerprints and redirects added.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecallResult {
    pub releases: Vec<Release>,
    /// AcoustID recording MBIDs per local track id.
    pub fingerprint_support: HashMap<String, Vec<String>>,
    /// Retired recording MBIDs mapped to the ones MusicBrainz merged
    /// them into.
    pub recording_aliases: HashMap<String, String>,
    pub provider_deferred: bool,
    pub failure_code: Option<String>,
    /// The release group the files name, as recall resolved it: current
    /// and lowercase. `None` when they name none.
    pub named_group: Option<String>,
}
