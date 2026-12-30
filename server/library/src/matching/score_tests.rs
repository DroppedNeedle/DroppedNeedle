use super::*;

fn release_of(tracks: &[(&str, u64)]) -> Release {
    Release {
        id: "release".to_owned(),
        release_group_id: "group".to_owned(),
        title: "Night Shift".to_owned(),
        tracks: tracks
            .iter()
            .zip(1..)
            .map(|((title, seconds), position)| ReleaseTrack {
                id: format!("track-{position}"),
                recording_id: format!("recording-{position}"),
                title: (*title).to_owned(),
                disc: 1,
                position,
                absolute_position: position,
                length_ms: Some(seconds * 1000),
                ..ReleaseTrack::default()
            })
            .collect(),
        ..Release::default()
    }
}

/// One file against `release`: its title, number, measured length and
/// the track position AcoustID heard.
fn one_file(release: &Release, title: &str, number: u32, seconds: f64, heard: u32) -> ReleaseMatch {
    let local = LocalAlbum {
        title: "Night Shift".to_owned(),
        tracks: vec![LocalTrack {
            id: "t1".to_owned(),
            title: title.to_owned(),
            track_number: number,
            disc_number: 1,
            duration_secs: Some(seconds),
            duration_measured: true,
            fingerprint_recordings: vec![format!("recording-{heard}")],
            ..LocalTrack::default()
        }],
        ..LocalAlbum::default()
    };
    match_release(&local, release, &HashMap::new())
}

/// "(Remaster)", "(LP Version)" and "feat." do not stop a title from
/// clearly fitting its plain track, so audio naming a neighbour of the
/// same length never moves the file. A track whose title fits better,
/// such as the remix, still wins over the plain one.
#[test]
fn a_decorated_title_still_holds_its_track() {
    let release = release_of(&[
        ("Night Drive", 200),
        ("Night Drive (Remix)", 200),
        ("Daybreak", 200),
    ]);
    for title in [
        "Night Drive (Remaster)",
        "Night Drive (LP Version)",
        "Night Drive (feat. Ana Lee)",
    ] {
        let matched = one_file(&release, title, 1, 200.0, 3);
        assert_eq!(matched.disputed, vec![0], "{title}");
        assert_eq!(matched.pair_for(0).map(|pair| pair.track), Some(0));
    }
    let remix = one_file(&release, "Night Drive (Remix)", 0, 200.0, 1);
    assert_eq!(remix.disputed, vec![0]);
    assert_eq!(remix.pair_for(0).map(|pair| pair.track), Some(1));
}

/// A file whose measured length is its own track's and more than
/// [`SAME_MASTER_SECS`] off the track AcoustID heard overrules the
/// fingerprint: it stays on its track without holding the release.
/// When the heard track is as long, the dispute stands.
#[test]
fn the_measured_length_overrules_a_fingerprint() {
    let release = release_of(&[("Night Drive", 200), ("Daybreak", 240)]);
    let matched = one_file(&release, "Night Drive", 1, 200.5, 2);
    assert!(matched.disputed.is_empty());
    assert_eq!(matched.overruled, vec![0]);
    assert_eq!(matched.pair_for(0).map(|pair| pair.track), Some(0));

    let close = release_of(&[("Night Drive", 200), ("Daybreak", 202)]);
    let matched = one_file(&close, "Night Drive", 1, 200.5, 2);
    assert_eq!(matched.disputed, vec![0]);
    assert_eq!(matched.pair_for(0).map(|pair| pair.track), Some(0));
}

/// Two tracks whose titles differ by one digit both pass the title
/// gate: audio naming the other one still never moves the file off
/// the track its title and number match exactly.
#[test]
fn audio_never_moves_a_file_to_a_near_namesake() {
    let track = |position: u32, title: &str| ReleaseTrack {
        id: format!("track-{position}"),
        recording_id: format!("recording-{position}"),
        title: title.to_owned(),
        disc: 1,
        position,
        absolute_position: position,
        length_ms: Some(90_000),
        ..ReleaseTrack::default()
    };
    let release = Release {
        id: "release".to_owned(),
        release_group_id: "group".to_owned(),
        title: "Night Shift".to_owned(),
        tracks: vec![track(1, "Interlude 1"), track(2, "Interlude 2")],
        ..Release::default()
    };
    let local = LocalAlbum {
        title: "Night Shift".to_owned(),
        tracks: vec![LocalTrack {
            id: "t1".to_owned(),
            title: "Interlude 1".to_owned(),
            track_number: 1,
            disc_number: 1,
            duration_secs: Some(90.0),
            duration_measured: true,
            fingerprint_recordings: vec!["recording-2".to_owned()],
            ..LocalTrack::default()
        }],
        ..LocalAlbum::default()
    };
    let matched = match_release(&local, &release, &HashMap::new());
    assert_eq!(matched.disputed, vec![0]);
    assert_eq!(matched.pair_for(0).map(|pair| pair.track), Some(0));
}

/// An album with no title passes the title gate only when an embedded
/// id proves every file.
#[test]
fn an_empty_album_title_needs_proof() {
    let release = release_of(&[("Night Drive", 200)]);
    let album = |recording: Option<&str>| LocalAlbum {
        tracks: vec![LocalTrack {
            id: "t1".to_owned(),
            title: "Night Drive".to_owned(),
            track_number: 1,
            disc_number: 1,
            duration_secs: Some(200.0),
            duration_measured: true,
            recording_mbid: recording.map(str::to_owned),
            ..LocalTrack::default()
        }],
        ..LocalAlbum::default()
    };
    assert!(!match_release(&album(None), &release, &HashMap::new()).names_agree);
    assert!(match_release(&album(Some("recording-1")), &release, &HashMap::new()).names_agree);
}

#[test]
fn live_date_graded_year_symmetric_media_count_and_solo_track_artist() {
    use crate::matching::{CreditedArtist, EditionHints, ReleaseMedium};

    // 1. Live-show date disagreement adds heavy live_date penalty (weight 5.0).
    let mut live_release = release_of(&[("Opening", 240)]);
    live_release.title = "Live at Brixton 1995-03-15".to_owned();
    live_release.date = Some("1995-03-15".to_owned());
    live_release.media = vec![ReleaseMedium {
        position: 1,
        format: Some("CD".to_owned()),
        title: None,
        track_count: 1,
    }];
    let mut live_local = LocalAlbum {
        title: "Live at Brixton".to_owned(),
        folder: Some("Band/1995-03-14 Brixton".to_owned()),
        tracks: vec![LocalTrack {
            id: "t1".to_owned(),
            title: "Opening".to_owned(),
            track_number: 1,
            disc_number: 1,
            duration_secs: Some(240.0),
            duration_measured: true,
            ..LocalTrack::default()
        }],
        ..LocalAlbum::default()
    };
    let mismatched = match_release(&live_local, &live_release, &HashMap::new());
    assert!(
        mismatched
            .distance
            .shares_excluding(&[])
            .iter()
            .any(|s| s.name == "live_date"),
        "disagreeing live dates must trigger live_date penalty"
    );
    assert!(mismatched.library_distance() > 0.35);

    live_local.folder = Some("Band/1995-03-15 Brixton".to_owned());
    let matching_live = match_release(&live_local, &live_release, &HashMap::new());
    assert!(
        !matching_live
            .distance
            .shares_excluding(&[])
            .iter()
            .any(|s| s.name == "live_date"),
        "matching live dates must not penalize"
    );

    // 2. Graded year penalty softens 1-year release-date drift (0 -> 0.0,
    // 1 -> 0.5, >=2 -> 1.0) on dated releases while skipping undated ones.
    let mut dated = release_of(&[("Opening", 240)]);
    dated.date = Some("1990-01-01".to_owned());
    dated.original_date = Some("1990-01-01".to_owned());
    let year_local = |year: i32| LocalAlbum {
        title: "Night Shift".to_owned(),
        year: Some(year),
        tracks: vec![LocalTrack {
            id: "t1".to_owned(),
            title: "Opening".to_owned(),
            track_number: 1,
            disc_number: 1,
            duration_secs: Some(240.0),
            duration_measured: true,
            ..LocalTrack::default()
        }],
        ..LocalAlbum::default()
    };
    let d0 = match_release(&year_local(1990), &dated, &HashMap::new()).library_distance();
    let d1 = match_release(&year_local(1991), &dated, &HashMap::new()).library_distance();
    let d2 = match_release(&year_local(1992), &dated, &HashMap::new()).library_distance();
    let d10 = match_release(&year_local(2000), &dated, &HashMap::new()).library_distance();
    assert_eq!(d0, 0.0);
    assert!(d1 > d0 && d1 < d2, "d0={d0} d1={d1} d2={d2}");
    assert!(
        (d2 - d10).abs() < 1e-9,
        "capped at 1.0 from 2 years onward: d2={d2} d10={d10}"
    );

    // 3. Symmetric media_count: penalizes 1-disc vs 2-disc ONLY when total_discs is Some.
    let mut two_disc = release_of(&[("Opening", 240)]);
    two_disc.media = vec![
        ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 1,
        },
        ReleaseMedium {
            position: 2,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 0,
        },
    ];
    let mut unknown_total = year_local(1990);
    unknown_total.year = None;
    let mut one_disc_tagged = unknown_total.clone();
    one_disc_tagged.hints = EditionHints::of_file(None, None, None, None, Some(1), 1);
    assert_eq!(one_disc_tagged.hints.total_discs, Some(1));
    assert!(
        !match_release(&unknown_total, &two_disc, &HashMap::new())
            .distance
            .shares_excluding(&[])
            .iter()
            .any(|s| s.name == "media_count")
    );
    assert!(
        match_release(&one_disc_tagged, &two_disc, &HashMap::new())
            .distance
            .shares_excluding(&[])
            .iter()
            .any(|s| s.name == "media_count")
    );

    // 4. Non-VA track_artist_solo strips featuring and lightly penalizes wrong artist.
    let mut solo_rel = release_of(&[("Opening", 240)]);
    solo_rel.artists = vec![CreditedArtist {
        id: "a1".to_owned(),
        name: "Alice".to_owned(),
        ..CreditedArtist::default()
    }];
    solo_rel.tracks[0].artists = solo_rel.artists.clone();
    let solo_local = |track_artist: &str| LocalAlbum {
        title: "Night Shift".to_owned(),
        artist: "Alice".to_owned(),
        tracks: vec![LocalTrack {
            id: "t1".to_owned(),
            title: "Opening".to_owned(),
            artist: track_artist.to_owned(),
            track_number: 1,
            disc_number: 1,
            duration_secs: Some(240.0),
            duration_measured: true,
            ..LocalTrack::default()
        }],
        ..LocalAlbum::default()
    };
    let feat_pair = match_release(&solo_local("Alice feat. Guest"), &solo_rel, &HashMap::new())
        .pair_for(0)
        .expect("paired")
        .distance;
    let wrong_pair = match_release(&solo_local("Different Band"), &solo_rel, &HashMap::new())
        .pair_for(0)
        .expect("paired")
        .distance;
    assert_eq!(
        feat_pair, 0.0,
        "featuring variation must not penalize solo track"
    );
    let the_pair = match_release(&solo_local("The Alice"), &solo_rel, &HashMap::new())
        .pair_for(0)
        .expect("paired")
        .distance;
    assert_eq!(
        the_pair, 0.0,
        "leading 'The ' variation must not penalize solo track"
    );
    // Non-ASCII artist names whose byte offset 4 falls mid-character must not panic.
    let mut hangul_rel = solo_rel.clone();
    hangul_rel.tracks[0].artists[0].name = "볼빨간사춘기".to_owned();
    let hangul_pair = match_release(&solo_local("볼빨간사춘기"), &hangul_rel, &HashMap::new())
        .pair_for(0)
        .expect("paired")
        .distance;
    assert_eq!(hangul_pair, 0.0, "multi-byte UTF-8 artist matches cleanly");
    assert!(
        wrong_pair > 0.0 && wrong_pair < 0.2,
        "wrong track artist gets gentle solo penalty: {wrong_pair}"
    );
}

#[test]
fn live_date_ignores_release_publication_date_and_dated_ancestor_folders() {
    use crate::matching::ReleaseMedium;

    // (a) Official live album published years after the concert date must
    // NOT trigger live_date when only release.date carries a later date.
    let mut official_live = release_of(&[("Opening", 240)]);
    official_live.title = "Live at Brixton".to_owned();
    official_live.disambiguation = None;
    official_live.date = Some("2005-11-01".to_owned());
    official_live.media = vec![ReleaseMedium {
        position: 1,
        format: Some("CD".to_owned()),
        title: None,
        track_count: 1,
    }];
    let local_concert = LocalAlbum {
        title: "Live at Brixton 1995-03-14".to_owned(),
        tracks: vec![LocalTrack {
            id: "t1".to_owned(),
            title: "Opening".to_owned(),
            track_number: 1,
            disc_number: 1,
            duration_secs: Some(240.0),
            duration_measured: true,
            ..LocalTrack::default()
        }],
        ..LocalAlbum::default()
    };
    let official_match = match_release(&local_concert, &official_live, &HashMap::new());
    assert!(
        !official_match
            .distance
            .shares_excluding(&[])
            .iter()
            .any(|s| s.name == "live_date"),
        "release.date must not be treated as a concert live_date"
    );

    // (b) A dated ancestor folder (e.g. 2024-01-15/Artist/Album) must NOT
    // inject a live date when the leaf album folder has no date.
    let mut show_release = release_of(&[("Opening", 240)]);
    show_release.title = "Live at Brixton 1995-03-15".to_owned();
    let dated_ancestor = LocalAlbum {
        title: "Live at Brixton".to_owned(),
        folder: Some("2024-01-15/Artist/Live at Brixton".to_owned()),
        tracks: vec![LocalTrack {
            id: "t1".to_owned(),
            title: "Opening".to_owned(),
            track_number: 1,
            disc_number: 1,
            duration_secs: Some(240.0),
            duration_measured: true,
            ..LocalTrack::default()
        }],
        ..LocalAlbum::default()
    };
    let ancestor_match = match_release(&dated_ancestor, &show_release, &HashMap::new());
    assert!(
        !ancestor_match
            .distance
            .shares_excluding(&[])
            .iter()
            .any(|s| s.name == "live_date"),
        "dated ancestor folder must not trigger live_date"
    );

    // And evidence::local_album stores only the leaf folder name.
    let facts = crate::identify::models::LocalAlbumFacts {
        local_album_id: "a-leaf".to_owned(),
        title: "Live at Brixton".to_owned(),
        album_artist_name: "Artist".to_owned(),
        tracks: vec![crate::identify::models::LocalTrackFacts {
            local_track_id: "t1".to_owned(),
            title: "Opening".to_owned(),
            relative_path: "2024-01-15/Artist/Live at Brixton/01.flac".to_owned(),
            ..crate::identify::models::LocalTrackFacts::default()
        }],
        ..crate::identify::models::LocalAlbumFacts::default()
    };
    let built = crate::identify::evidence::local_album(&facts, &HashMap::new());
    assert_eq!(built.folder.as_deref(), Some("Live at Brixton"));
}
