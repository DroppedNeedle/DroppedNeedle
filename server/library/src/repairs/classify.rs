//! The verdict on one album, from what the matcher made of its files
//! against MusicBrainz. Pure: the service gathers the facts, this decides.
//!
//! Identity repair verdicts, on top of v3's matching engine: a candidate's
//! per-file evidence is the matcher's, and "the matcher would accept it"
//! is the candidate's `automatic_safe`.

use super::models::{FindingCode, Verdict};
use crate::reidentify::models::ReidentificationCandidate;

/// The album's identity as the check found it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityState {
    pub release_group_mbid: Option<String>,
    pub release_mbid: Option<String>,
    /// Someone chose it: a recheck reports, never removes.
    pub manual: bool,
}

fn same_group(identity: &IdentityState, candidate: &ReidentificationCandidate) -> bool {
    identity
        .release_group_mbid
        .as_deref()
        .is_none_or(|group| group.eq_ignore_ascii_case(&candidate.evidence.release_group_mbid))
}

/// Identity repair: does the album's linked release still hold up?
/// `candidate` is the linked release scored against the files (`None`
/// when MusicBrainz has no such release), `release_track_count` its size.
pub fn existing_match(
    identity: &IdentityState,
    candidate: Option<&ReidentificationCandidate>,
    release_track_count: usize,
    local_count: usize,
) -> Verdict {
    if identity.manual {
        return Verdict::new(FindingCode::ManualIdentity, "MANUAL_IDENTITY_REPORT_ONLY");
    }
    let Some(candidate) = candidate else {
        return Verdict::new(FindingCode::Unverifiable, "EVIDENCE_UNAVAILABLE");
    };
    let evidence = &candidate.evidence;
    let supported = evidence.supported_count();
    let contradictory = evidence.contradictory_count();
    // Only a whole-album copy is judged: a partial copy may be another
    // edition, which is a question for a person, not a detach.
    let complete = local_count > 0
        && release_track_count == local_count
        && evidence.track_evidence.len() == local_count;
    if complete && (supported == 0 || contradictory > 0) {
        let reason = if supported == 0 {
            "ZERO_SUPPORT"
        } else {
            "HARD_CONTRADICTION"
        };
        return Verdict::new(FindingCode::SafeDetach, reason).eligible();
    }
    if !same_group(identity, candidate) {
        return Verdict::new(FindingCode::NeedsReview, "SELECTED_RELEASE_CONFLICT");
    }
    if candidate.automatic_safe {
        Verdict::new(FindingCode::Valid, "CURRENT_IDENTITY_PASSES")
    } else {
        Verdict::new(FindingCode::NeedsReview, "NON_TERMINAL_SAFETY_CONCERN")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identify::models::{CandidateEvidence, EvidenceClass, TrackEvidence};
    use crate::reidentify::models::CandidateTrack;

    fn candidate(classes: &[EvidenceClass], safe: bool) -> ReidentificationCandidate {
        let evidence = CandidateEvidence {
            candidate_key: "rg:rel".to_owned(),
            release_group_mbid: "rg".to_owned(),
            release_mbid: Some("rel".to_owned()),
            album_title: "Album".to_owned(),
            album_artist_name: "Artist".to_owned(),
            track_evidence: classes
                .iter()
                .enumerate()
                .map(|(index, class)| TrackEvidence {
                    local_track_id: format!("t{index}"),
                    classification: *class,
                    evidence_kinds: Vec::new(),
                    recording_mbid: Some(format!("rec{index}")),
                    release_track_mbid: Some(format!("rt{index}")),
                    diff: None,
                })
                .collect(),
            score: 0.9,
            reason_code: String::new(),
            distance: 0.1,
            penalties: Vec::new(),
            ..CandidateEvidence::default()
        };
        ReidentificationCandidate {
            candidate_key: "rg:rel".to_owned(),
            automatic_safe: safe,
            evidence,
            artist_mbid: None,
            release_type: None,
            release_date: None,
            local_album_title: "Album".to_owned(),
            local_album_artist_name: "Artist".to_owned(),
            album_title_classification: EvidenceClass::Supported,
            album_artist_classification: EvidenceClass::Supported,
            tracks: (0..classes.len())
                .map(|index| CandidateTrack {
                    local_track_id: format!("t{index}"),
                    title: None,
                    disc_number: Some(1),
                    position: Some(index as u32 + 1),
                })
                .collect(),
            unmatched_expected_tracks: Vec::new(),
            unmatched_expected_track_ids: Vec::new(),
        }
    }

    fn automatic() -> IdentityState {
        IdentityState {
            release_group_mbid: Some("rg".to_owned()),
            release_mbid: Some("rel".to_owned()),
            manual: false,
        }
    }

    #[test]
    fn verdicts_follow_v2_rules() {
        use EvidenceClass::*;
        let id = automatic();
        // A whole copy with no supported file, or one contradicting file,
        // is safe to detach; a partial copy never is.
        let none = candidate(&[Unknown, Unknown], false);
        assert_eq!(
            existing_match(&id, Some(&none), 2, 2).finding_code,
            FindingCode::SafeDetach
        );
        assert_eq!(
            existing_match(&id, Some(&none), 3, 2).finding_code,
            FindingCode::NeedsReview
        );
        let veto = candidate(&[Supported, Contradictory], false);
        assert_eq!(
            existing_match(&id, Some(&veto), 2, 2).reason_code,
            "HARD_CONTRADICTION"
        );
        let good = candidate(&[Supported, Supported], true);
        assert_eq!(
            existing_match(&id, Some(&good), 2, 2).finding_code,
            FindingCode::Valid
        );
        let chosen = IdentityState { manual: true, ..id };
        assert_eq!(
            existing_match(&chosen, Some(&none), 2, 2).finding_code,
            FindingCode::ManualIdentity
        );
    }
}
