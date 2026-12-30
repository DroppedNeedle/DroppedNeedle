use super::*;
use crate::downloads::plan::ExpectedTrack;
use crate::slskd::folders::{RankRequest, rank_listing};

#[test]
fn title_conflict_demotes_to_possible_and_remains_unfit_for_edition_refit() {
    let tracklist: Vec<ExpectedTrack> = (1..=11)
        .map(|n| ExpectedTrack {
            track_number: n,
            disc_number: 1,
            duration_seconds: Some(210.0),
            recording_mbid: None,
            title: Some(format!("Expected Song {n}")),
            release_track_mbid: None,
            isrcs: Vec::new(),
        })
        .collect();
    let hits: Vec<SearchResult> = (1..=11)
        .map(|n| {
            let name = if n == 5 {
                "05 Completely Different Bonus.flac".to_owned()
            } else {
                format!("{n:02} Expected Song {n}.flac")
            };
            SearchResult {
                username: "peer".to_owned(),
                filename: format!("Music\\Album\\{name}"),
                parent_directory: String::new(),
                size: 1_000,
                extension: "flac".to_owned(),
                bitrate: None,
                bit_depth: Some(16),
                sample_rate: Some(44_100),
                duration: Some(210.0),
                has_free_slot: true,
                upload_speed: 100,
                queue_length: 0,
            }
        })
        .collect();
    let policy = DownloadPolicy::default();
    let no_cooldown = HashSet::new();
    let request = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Artist",
        album_title: "Album",
        edition_mode: EditionMode::AnyOfGroup,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let picks = rank_listing(&hits, request, &policy);
    assert_eq!(picks.len(), 1);
    assert_eq!(picks[0].coverage, 11);
    assert_eq!(picks[0].title_conflicts.len(), 1);

    let candidate =
        Candidate::from_listed_folder(picks[0].clone(), &policy, "Artist", "Album", false, None);
    assert_eq!(candidate.view.tier, CandidateTier::Possible);
    assert_eq!(candidate.view.note.code, CandidateNoteCode::TitleConflict);
    assert!(
        candidate.unfit_for_its_edition(),
        "TitleConflict candidate must remain eligible for fit_other_edition"
    );
}

#[test]
fn usenet_format_ignores_album_title_words_and_hard_edition_demotes_to_possible() {
    use crate::usenet::newznab::UsenetRelease;

    // Album titles containing format words never produce false format badges.
    assert_eq!(
        usenet_format(&[3000], "Artist - 320 (2020)", &["Artist", "320"]),
        None
    );
    assert_eq!(
        usenet_format(&[3000], "Artist - FLAC (2020)", &["Artist", "FLAC"]),
        None
    );
    assert_eq!(
        usenet_format(&[3000], "Artist - V0 (2020)", &["Artist", "V0"]),
        None
    );
    assert_eq!(
        usenet_format(&[3000], "Artist - 320 [FLAC]", &["Artist", "320"]),
        Some("FLAC".to_owned())
    );

    let names = ["Portishead", "Dummy"];
    assert_eq!(
        usenet_format(&[3040], "Portishead - Dummy [FLAC 24-96]", &names),
        Some("FLAC 24-bit".to_owned())
    );
    assert_eq!(
        usenet_format(&[3040], "Portishead - Dummy [FLAC]", &names),
        Some("FLAC".to_owned())
    );
    assert_eq!(
        usenet_format(&[3000], "Portishead - Dummy [MP3 320kbps 44.1kHz]", &names),
        Some("MP3 320".to_owned())
    );
    assert_eq!(
        usenet_format(&[3000], "Portishead - Dummy [256kbps]", &names),
        Some("MP3 256".to_owned())
    );
    assert_eq!(
        usenet_format(&[3000], "Portishead - Dummy [MP3 V0]", &names),
        Some("MP3 V0".to_owned())
    );
    assert_eq!(
        usenet_format(&[3000], "Portishead - Dummy [V2]", &names),
        Some("MP3 192".to_owned())
    );
    assert_eq!(
        usenet_format(&[3000], "Portishead - Dummy [128kbps]", &names),
        Some("MP3 128".to_owned())
    );
    assert_eq!(
        usenet_format(&[3010], "Portishead - Dummy", &names),
        Some("MP3".to_owned())
    );
    assert_eq!(
        usenet_format(&[3000], "Portishead - Dummy [AAC 256kbps]", &names),
        None
    );
    assert_eq!(
        usenet_format(&[3000], "Portishead - Dummy [ALAC 24-96]", &names),
        None
    );

    // Hard-marked release demotes to Possible + TitleUnclear (never Refused).
    let target = SearchTarget {
        artist: "Portishead".to_owned(),
        album_title: "Dummy".to_owned(),
        release_group_mbid: String::new(),
        year: Some(1994),
        tracklist: Vec::new(),
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: EditionMode::Pinned,
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    };
    let hit = IndexerResult {
        source: SourceTag::Usenet,
        usenet: UsenetRelease {
            indexer_id: "idx".to_owned(),
            indexer_name: "Idx".to_owned(),
            guid: "g1".to_owned(),
            title: "Portishead - Dummy [Discography] [FLAC]".to_owned(),
            nzb_url: "http://idx.invalid/nzb".to_owned(),
            size_bytes: 500_000_000,
            category_ids: vec![3040],
            grabs: None,
            files: None,
            usenet_date: None,
            password: 0,
        },
    };
    let candidate = Candidate::from_release(&hit, &target, &UsenetPolicy::v2_defaults(), vec![]);
    assert_eq!(candidate.view.tier, CandidateTier::Possible);
    assert_eq!(candidate.view.note.code, CandidateNoteCode::TitleUnclear);
    assert!(!candidate.is_refused());
}

#[test]
fn fit_edition_refuses_soulseek_folder_failing_size_or_term_policy() {
    let mb = 1024 * 1024_i64;
    let track = |n: i64, title: &str| ExpectedTrack {
        track_number: n,
        disc_number: 1,
        duration_seconds: Some(200.0),
        recording_mbid: None,
        title: Some(title.to_owned()),
        release_track_mbid: None,
        isrcs: Vec::new(),
    };
    let edition_a = vec![track(1, "Alpha"), track(2, "Beta"), track(3, "Gamma")];
    let edition_b = vec![track(1, "Alpha"), track(2, "Beta")];
    let make = |folder: &str, file: &str, size: i64| SearchResult {
        username: "peer".to_owned(),
        filename: format!("{folder}\\{file}"),
        parent_directory: String::new(),
        size,
        extension: "flac".to_owned(),
        bitrate: None,
        bit_depth: Some(16),
        sample_rate: Some(44_100),
        duration: Some(200.0),
        has_free_slot: true,
        upload_speed: 500_000,
        queue_length: 0,
    };
    let no_cooldown = HashSet::new();
    let req_a = RankRequest {
        tracklist: &edition_a,
        wanted: &[],
        single_track: false,
        artist_name: "Artist",
        album_title: "Album",
        edition_mode: EditionMode::AnyOfGroup,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };

    // Case A: OverSizeCap on Edition B (60 MB + 60 MB = 120 MB > 100 MB cap).
    let size_policy = DownloadPolicy {
        max_size_mb: 100,
        ..DownloadPolicy::default()
    };
    let size_hits = vec![
        make("Music\\Album", "01 Alpha.flac", 60 * mb),
        make("Music\\Album", "02 Beta.flac", 60 * mb),
    ];
    let picks = rank_listing(&size_hits, req_a, &size_policy);
    assert_eq!(picks[0].refusals, vec![CandidateRefusal::OverSizeCap]);
    let mut cand = Candidate::from_listed_folder(
        picks[0].clone(),
        &size_policy,
        "Artist",
        "Album",
        false,
        None,
    );
    assert_eq!(cand.view.tier, CandidateTier::Refused);
    assert_eq!(cand.view.refusal, vec![CandidateRefusal::OverSizeCap]);
    assert!(
        cand.fit_edition(&edition_b, EditionMode::AnyOfGroup)
            .is_none(),
        "OverSizeCap folder must not be promoted by fit_edition"
    );

    // Case A2: Possible (title conflict on 1-track Edition 1 where only_paired = false
    // isn't triggered, or 1-track single edition where only track 1 fits within 100 MB):
    // refitting onto 2-track Edition B adds track 2, exceeding the 100 MB cap.
    let single_edition = vec![track(1, "Alpha")];
    let req_single = RankRequest {
        tracklist: &single_edition,
        ..req_a
    };
    let single_picks = rank_listing(&size_hits, req_single, &size_policy);
    assert!(single_picks[0].refusals.is_empty());
    let mut cand_single = Candidate::from_listed_folder(
        single_picks[0].clone(),
        &size_policy,
        "Artist",
        "Album",
        false,
        None,
    );
    assert!(!cand_single.is_refused());
    assert!(
        cand_single
            .fit_edition(&edition_b, EditionMode::AnyOfGroup)
            .is_none(),
        "refit that crosses max_size_mb must not promote"
    );

    // Case B: IgnoredTerm on Edition B.
    let ignored_policy = DownloadPolicy {
        ignored_terms: vec!["vinyl".to_owned()],
        ..DownloadPolicy::default()
    };
    let ignored_hits = vec![
        make("Music\\Album", "01 Alpha.flac", 30 * mb),
        make("Music\\Album", "02 Beta (Vinyl).flac", 30 * mb),
    ];
    let picks = rank_listing(&ignored_hits, req_a, &ignored_policy);
    assert_eq!(picks[0].refusals, vec![CandidateRefusal::IgnoredTerm]);
    let mut cand = Candidate::from_listed_folder(
        picks[0].clone(),
        &ignored_policy,
        "Artist",
        "Album",
        false,
        None,
    );
    assert_eq!(cand.view.tier, CandidateTier::Refused);
    assert_eq!(cand.view.refusal, vec![CandidateRefusal::IgnoredTerm]);
    assert!(
        cand.fit_edition(&edition_b, EditionMode::AnyOfGroup)
            .is_none(),
        "IgnoredTerm folder must not be promoted by fit_edition"
    );

    // Case C: RequiredTermMissing on Edition B.
    let required_policy = DownloadPolicy {
        required_terms: vec!["web".to_owned()],
        ..DownloadPolicy::default()
    };
    let missing_hits = vec![
        make("Music\\Album (CD)", "01 Alpha.flac", 30 * mb),
        make("Music\\Album (CD)", "02 Beta.flac", 30 * mb),
    ];
    let picks = rank_listing(&missing_hits, req_a, &required_policy);
    assert_eq!(
        picks[0].refusals,
        vec![CandidateRefusal::RequiredTermMissing]
    );
    let mut cand = Candidate::from_listed_folder(
        picks[0].clone(),
        &required_policy,
        "Artist",
        "Album",
        false,
        None,
    );
    assert_eq!(cand.view.tier, CandidateTier::Refused);
    assert_eq!(
        cand.view.refusal,
        vec![CandidateRefusal::RequiredTermMissing]
    );
    assert!(
        cand.fit_edition(&edition_b, EditionMode::AnyOfGroup)
            .is_none(),
        "RequiredTermMissing folder must not be promoted by fit_edition"
    );
}
