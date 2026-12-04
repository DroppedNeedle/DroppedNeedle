//! Between identify's records and the matcher's inputs and outputs.

use std::collections::HashMap;

use super::models::{
    AlbumIdentity, CandidateEvidence, EvidenceClass, LocalAlbumFacts, TrackDiff, TrackEvidence,
};
use crate::matching::decide::{ACCEPT_ALBUM, ACCEPT_TRACK, REVIEW_CEILING};
use crate::matching::score::{FINGERPRINT_DISPUTED, FINGERPRINT_OVERRULED, LIBRARY_EXCLUDED};
use crate::matching::{EditionHints, LocalAlbum, LocalTrack, Release, ReleaseMatch, usable_mbid};
use droppedneedle_providers::musicbrainz::is_valid_mbid;

/// The release group the files name, lowercase: the one every indexed
/// file's tag names, else the group of the album's revisable match when
/// it has no release yet. A file without a valid group id, or files
/// naming two groups, name none. A person's match is never read here: an
/// automatic pass does not look at an album a person decided.
pub fn named_group(facts: &LocalAlbumFacts, current: Option<&AlbumIdentity>) -> Option<String> {
    let tagged: Option<Vec<String>> = facts
        .tracks
        .iter()
        .map(|track| valid_group(track.release_group_mbid.as_deref()))
        .collect();
    if let Some(tagged) = tagged
        && let Some(first) = tagged.first()
        && tagged.iter().all(|group| group == first)
    {
        return Some(first.clone());
    }
    current
        .filter(|row| {
            row.decision_source.is_revisable() && non_blank(row.release_mbid.as_deref()).is_none()
        })
        .and_then(|row| valid_group(row.release_group_mbid.as_deref()))
}

/// Whether any indexed file's tag names a well-formed release group other
/// than `group`. Files naming no group, or a malformed one, name nothing.
pub fn tags_name_another_group(facts: &LocalAlbumFacts, group: &str) -> bool {
    facts.tracks.iter().any(|track| {
        valid_group(track.release_group_mbid.as_deref())
            .is_some_and(|tagged| !tagged.eq_ignore_ascii_case(group))
    })
}

fn valid_group(value: Option<&str>) -> Option<String> {
    let group = value?.trim().to_ascii_lowercase();
    is_valid_mbid(&group).then_some(group)
}

/// The matcher's view of an album: its facts plus the AcoustID
/// recordings heard per track.
pub fn local_album(
    facts: &LocalAlbumFacts,
    fingerprints: &HashMap<String, Vec<String>>,
) -> LocalAlbum {
    let mut dropped = 0;
    let tracks: Vec<LocalTrack> = facts
        .tracks
        .iter()
        .map(|track| LocalTrack {
            id: track.local_track_id.clone(),
            title: track.title.clone(),
            artist: track.artist_name.clone(),
            track_number: track.track_number,
            disc_number: track.disc_number.max(1),
            duration_secs: track
                .duration_exact
                .or(track.duration_secs.map(|seconds| seconds as f64)),
            duration_measured: track.duration_measured,
            recording_mbid: usable_mbid(track.recording_mbid.as_deref(), &mut dropped),
            release_track_mbid: usable_mbid(track.release_track_mbid.as_deref(), &mut dropped),
            release_mbid: usable_mbid(track.release_mbid.as_deref(), &mut dropped),
            fingerprint_recordings: fingerprints
                .get(&track.local_track_id)
                .cloned()
                .unwrap_or_default(),
            isrcs: track.isrcs.clone(),
        })
        .collect();
    if dropped > 0 {
        tracing::debug!(
            album = facts.local_album_id,
            dropped,
            "malformed MusicBrainz ids in tags left out of matching"
        );
    }
    let folder = facts.tracks.iter().find_map(|track| {
        let dir = crate::scan::naming::grouping_directory(&track.relative_path);
        let leaf = dir.rsplit('/').next().unwrap_or(&dir).trim();
        (!leaf.is_empty() && leaf != ".").then(|| leaf.to_owned())
    });
    LocalAlbum {
        title: facts.title.clone(),
        artist: facts.album_artist_name.clone(),
        year: facts.year,
        is_compilation: facts.is_compilation,
        tracks,
        hints: hints(facts),
        folder,
    }
}

/// The edition hints most files agree on.
fn hints(facts: &LocalAlbumFacts) -> EditionHints {
    fn common(values: impl Iterator<Item = Option<String>>) -> Option<String> {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for value in values.flatten() {
            match counts.iter_mut().find(|(seen, _)| *seen == value) {
                Some((_, count)) => *count += 1,
                None => counts.push((value, 1)),
            }
        }
        counts
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(value, _)| value)
    }
    let files: Vec<EditionHints> = facts
        .tracks
        .iter()
        .map(|track| {
            EditionHints::of_file(
                track.media.as_deref(),
                track.barcode.as_deref(),
                track.catalog_number.as_deref(),
                track.release_country.as_deref(),
                track.total_discs,
                track.disc_number,
            )
        })
        .collect();
    EditionHints {
        media: common(files.iter().map(|file| file.media.clone())),
        barcode: common(files.iter().map(|file| file.barcode.clone())),
        catalog_number: common(files.iter().map(|file| file.catalog_number.clone())),
        country: common(files.iter().map(|file| file.country.clone())),
        total_discs: common(
            files
                .iter()
                .map(|file| file.total_discs.map(|total| total.to_string())),
        )
        .and_then(|total| total.parse().ok()),
    }
}

/// The barcode and catalog number keys more than half of the album's
/// indexed files carry; the other hints are left empty. A value on half
/// the files or fewer names no edition: it can be a stray copy.
pub fn edition_ids(facts: &LocalAlbumFacts) -> EditionHints {
    edition_ids_of(
        facts
            .tracks
            .iter()
            .map(|track| (track.barcode.as_deref(), track.catalog_number.as_deref())),
    )
}

/// [`edition_ids`] over each indexed file's raw barcode and catalog number.
pub fn edition_ids_of<'a>(
    files: impl IntoIterator<Item = (Option<&'a str>, Option<&'a str>)>,
) -> EditionHints {
    let files: Vec<(Option<String>, Option<String>)> = files
        .into_iter()
        .map(|(barcode, catalog)| {
            (
                barcode.and_then(EditionHints::barcode_key),
                catalog.and_then(EditionHints::catalog_key),
            )
        })
        .collect();
    let majority = |values: Vec<&String>| -> Option<String> {
        let mut counts: Vec<(&String, usize)> = Vec::new();
        for value in values {
            match counts.iter_mut().find(|(seen, _)| *seen == value) {
                Some((_, count)) => *count += 1,
                None => counts.push((value, 1)),
            }
        }
        counts
            .into_iter()
            .find(|(_, count)| count * 2 > files.len())
            .map(|(value, _)| value.clone())
    };
    EditionHints {
        barcode: majority(files.iter().filter_map(|file| file.0.as_ref()).collect()),
        catalog_number: majority(files.iter().filter_map(|file| file.1.as_ref()).collect()),
        ..EditionHints::default()
    }
}

fn non_blank(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// One candidate as a curator and the sealing code see it. Paired tracks
/// within the track threshold are supported and carry the release's
/// recording and release-track ids; a vetoed track is contradictory. A
/// file whose length overruled its fingerprint says so.
pub fn candidate_evidence(
    local: &LocalAlbum,
    release: &Release,
    matched: &ReleaseMatch,
) -> CandidateEvidence {
    let track_evidence = local
        .tracks
        .iter()
        .enumerate()
        .map(|(index, track)| {
            let base_diff = |candidate: Option<&crate::matching::ReleaseTrack>,
                             pair_distance: Option<f64>| {
                let candidate_duration_secs = candidate
                    .and_then(|c| c.length_ms)
                    .map(|ms| ms as f64 / 1000.0);
                let duration_delta_secs = match (track.duration_secs, candidate_duration_secs) {
                    (Some(local_secs), Some(cand_secs)) => Some(local_secs - cand_secs),
                    _ => None,
                };
                TrackDiff {
                    local_title: track.title.clone(),
                    candidate_title: candidate.map(|c| c.title.clone()),
                    local_duration_secs: track.duration_secs,
                    candidate_duration_secs,
                    duration_delta_secs,
                    local_disc_number: track.disc_number,
                    local_track_number: track.track_number,
                    candidate_disc_number: candidate.map(|c| c.disc),
                    candidate_track_position: candidate.map(|c| c.position),
                    pair_distance,
                }
            };
            if let Some(conflict) = matched.conflicts.iter().find(|c| c.local == index) {
                return TrackEvidence {
                    local_track_id: track.id.clone(),
                    classification: EvidenceClass::Contradictory,
                    evidence_kinds: vec![conflict.kind.code().to_owned()],
                    recording_mbid: None,
                    release_track_mbid: None,
                    diff: Some(base_diff(None, None)),
                };
            }
            match matched.pair_for(index) {
                Some(pair) => {
                    let candidate = &release.tracks[pair.track];
                    let close = pair.distance <= ACCEPT_TRACK;
                    let mut evidence_kinds = vec![if close {
                        pair.support.code().to_owned()
                    } else {
                        "distant_pair".to_owned()
                    }];
                    if matched.overruled.contains(&index) {
                        evidence_kinds.push(FINGERPRINT_OVERRULED.to_owned());
                    }
                    if matched.disputed.contains(&index) {
                        evidence_kinds.push(FINGERPRINT_DISPUTED.to_owned());
                    }
                    TrackEvidence {
                        local_track_id: track.id.clone(),
                        classification: if close {
                            EvidenceClass::Supported
                        } else {
                            EvidenceClass::Unknown
                        },
                        evidence_kinds,
                        recording_mbid: Some(candidate.recording_id.clone()),
                        release_track_mbid: Some(candidate.id.clone()),
                        diff: Some(base_diff(Some(candidate), Some(pair.distance))),
                    }
                }
                None => TrackEvidence {
                    local_track_id: track.id.clone(),
                    classification: EvidenceClass::Unknown,
                    evidence_kinds: vec!["unmatched".to_owned()],
                    recording_mbid: None,
                    release_track_mbid: None,
                    diff: Some(base_diff(None, None)),
                },
            }
        })
        .collect();
    let distance = matched.library_distance();
    let reason_code = if !matched.conflicts.is_empty() {
        "CONFLICTING_TRACK_EVIDENCE"
    } else if matched.names_agree
        && distance <= ACCEPT_ALBUM
        && matched.worst_track() <= ACCEPT_TRACK
    {
        "CLOSE_MATCH"
    } else if distance <= REVIEW_CEILING {
        "WEAK_MATCH"
    } else {
        "DISTANT_MATCH"
    };
    let mut media_formats: Vec<String> = Vec::new();
    for medium in &release.media {
        if let Some(format) = medium
            .format
            .as_deref()
            .map(str::trim)
            .filter(|format| !format.is_empty())
            && !media_formats.iter().any(|seen| seen == format)
        {
            media_formats.push(format.to_owned());
        }
    }
    CandidateEvidence {
        candidate_key: format!("{}:{}", release.release_group_id, release.id),
        release_group_mbid: release.release_group_id.clone(),
        release_mbid: Some(release.id.clone()),
        album_title: release.title.clone(),
        album_artist_name: release.artist_text(),
        track_evidence,
        score: (1.0 - distance).clamp(0.0, 1.0),
        reason_code: reason_code.to_owned(),
        distance,
        penalties: matched.distance.shares_excluding(LIBRARY_EXCLUDED),
        release_date: release.date.clone(),
        country: release.country.clone(),
        media_formats,
        disambiguation: release.disambiguation.clone(),
        total_tracks: Some(release.tracks.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identify::models::{DecisionSource, LocalTrackFacts};

    const G: &str = "11111111-1111-1111-1111-111111111111";
    const H: &str = "22222222-2222-2222-2222-222222222222";

    fn facts(groups: &[Option<&str>]) -> LocalAlbumFacts {
        LocalAlbumFacts {
            tracks: groups
                .iter()
                .map(|group| LocalTrackFacts {
                    release_group_mbid: group.map(str::to_owned),
                    ..LocalTrackFacts::default()
                })
                .collect(),
            ..LocalAlbumFacts::default()
        }
    }

    fn row(group: &str, release: Option<&str>, source: DecisionSource) -> AlbumIdentity {
        AlbumIdentity {
            local_album_id: "album".to_owned(),
            provider: "musicbrainz".to_owned(),
            release_group_mbid: Some(group.to_owned()),
            release_mbid: release.map(str::to_owned),
            decision_source: source,
            row_revision: 1,
        }
    }

    #[test]
    fn the_group_the_files_name() {
        let upper = G.to_ascii_uppercase();
        let auto = DecisionSource::Automatic;
        let cases: Vec<(&str, LocalAlbumFacts, Option<AlbumIdentity>, Option<&str>)> = vec![
            (
                "every file names G",
                facts(&[Some(G), Some(&upper)]),
                None,
                Some(G),
            ),
            ("files name G and H", facts(&[Some(G), Some(H)]), None, None),
            (
                "one file names nothing",
                facts(&[Some(G), None]),
                None,
                None,
            ),
            (
                "one file is blank",
                facts(&[Some(G), Some(" ")]),
                None,
                None,
            ),
            (
                "one file is malformed",
                facts(&[Some(G), Some("G")]),
                None,
                None,
            ),
            (
                "a revisable group-only match",
                facts(&[None]),
                Some(row(H, None, DecisionSource::Embedded)),
                Some(H),
            ),
            (
                "an exact match names none",
                facts(&[None]),
                Some(row(H, Some("release"), auto)),
                None,
            ),
            (
                "a person's group-only match names none",
                facts(&[None]),
                Some(row(H, None, DecisionSource::Manual)),
                None,
            ),
            (
                "a malformed group-only match names none",
                facts(&[None]),
                Some(row("not-an-id", None, auto)),
                None,
            ),
            (
                "the tags come before the match",
                facts(&[Some(G)]),
                Some(row(H, None, auto)),
                Some(G),
            ),
        ];
        let wrong: Vec<String> = cases
            .into_iter()
            .filter_map(|(name, facts, current, expected)| {
                let got = named_group(&facts, current.as_ref());
                (got.as_deref() != expected).then(|| format!("{name}: got {got:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn a_file_naming_another_group() {
        let upper = G.to_ascii_uppercase();
        let cases: Vec<(&str, LocalAlbumFacts, bool)> = vec![
            ("every file names G", facts(&[Some(G), Some(&upper)]), false),
            ("no file names a group", facts(&[None, None]), false),
            (
                "one file names H, one nothing",
                facts(&[Some(H), None]),
                true,
            ),
            ("files name G and H", facts(&[Some(G), Some(H)]), true),
            (
                "a malformed group names nothing",
                facts(&[Some("H"), None]),
                false,
            ),
        ];
        let wrong: Vec<&str> = cases
            .into_iter()
            .filter(|(_, facts, expected)| tags_name_another_group(facts, G) != *expected)
            .map(|(name, _, _)| name)
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn legacy_candidates_json_deserializes_and_fresh_evidence_populates_track_diffs() {
        // Legacy persisted row lacking release metadata and per-track diff fields.
        let legacy = r#"[{
            "candidate_key": "rg1:rel1",
            "release_group_mbid": "rg1",
            "release_mbid": "rel1",
            "album_title": "Old Album",
            "album_artist_name": "Old Artist",
            "track_evidence": [{
                "local_track_id": "t1",
                "classification": "supported",
                "evidence_kinds": ["embedded_id"],
                "recording_mbid": "rec1",
                "release_track_mbid": "rt1"
            }],
            "score": 0.95,
            "reason_code": "CLOSE_MATCH",
            "distance": 0.05,
            "penalties": [{"name": "year", "share": 0.05}]
        }]"#;
        let parsed: Vec<CandidateEvidence> =
            serde_json::from_str(legacy).expect("legacy candidates_json must deserialize");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].release_date, None);
        assert!(parsed[0].media_formats.is_empty());
        assert_eq!(parsed[0].track_evidence[0].diff, None);

        // Fresh candidate_evidence populates release metadata and track diffs.
        let release = crate::matching::Release {
            id: "rel-1".to_owned(),
            release_group_id: "rg-1".to_owned(),
            title: "Night Shift".to_owned(),
            date: Some("1999-05-01".to_owned()),
            country: Some("GB".to_owned()),
            disambiguation: Some("UK Press".to_owned()),
            media: vec![crate::matching::ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: 1,
            }],
            tracks: vec![crate::matching::ReleaseTrack {
                id: "rt-1".to_owned(),
                recording_id: "rec-1".to_owned(),
                title: "Opening Track".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: Some(200_000),
                ..crate::matching::ReleaseTrack::default()
            }],
            ..crate::matching::Release::default()
        };
        let local = crate::matching::LocalAlbum {
            title: "Night Shift".to_owned(),
            tracks: vec![crate::matching::LocalTrack {
                id: "t1".to_owned(),
                title: "Opening Track".to_owned(),
                track_number: 1,
                disc_number: 1,
                duration_secs: Some(201.5),
                ..crate::matching::LocalTrack::default()
            }],
            ..crate::matching::LocalAlbum::default()
        };
        let matched = crate::matching::match_release(&local, &release, &HashMap::new());
        let evidence = candidate_evidence(&local, &release, &matched);
        assert_eq!(evidence.release_date.as_deref(), Some("1999-05-01"));
        assert_eq!(evidence.country.as_deref(), Some("GB"));
        assert_eq!(evidence.media_formats, vec!["CD".to_owned()]);
        assert_eq!(evidence.disambiguation.as_deref(), Some("UK Press"));
        assert_eq!(evidence.total_tracks, Some(1));
        let diff = evidence.track_evidence[0]
            .diff
            .as_ref()
            .expect("track diff");
        assert_eq!(diff.local_title, "Opening Track");
        assert_eq!(diff.candidate_title.as_deref(), Some("Opening Track"));
        assert_eq!(diff.duration_delta_secs, Some(1.5));
        assert_eq!(diff.candidate_disc_number, Some(1));
        assert_eq!(diff.candidate_track_position, Some(1));

        let edition_view = crate::http::edition::EditionCandidateView::from(&evidence);
        assert_eq!(edition_view.country.as_deref(), Some("GB"));
        assert_eq!(edition_view.track_diffs.len(), 1);
        assert_eq!(edition_view.track_diffs[0].duration_delta_secs, Some(1.5));
    }
}
