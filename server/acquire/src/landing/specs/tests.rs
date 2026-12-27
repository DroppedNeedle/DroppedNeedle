use super::super::matching::{FoundRelease, MatchState, SiblingCheck};
use super::artist_proof::{remote_folders, segments, segments_name};
use super::file_checks::WrongAlbum;
use super::match_checks::{CloseAlbumMatch, PinnedEdition};
use super::*;
use droppedneedle_library::matching::decide::ACCEPT_ALBUM;

/// The word helpers that feed match evidence: edition phrases are whole
/// words, remote folders skip the share root and local paths, an artist
/// tag agrees word for word, and content words drop editions and noise.
#[test]
fn landing_evidence_words() {
    let text = words("Led_Zeppelin-Live_EP Box.Set");
    assert!(has_phrase(&text, "live"), "edition phrase");
    assert!(has_phrase(&text, "box set"), "edition phrase");
    assert!(!has_phrase(&words("Alive"), "live"), "edition phrase");

    let names = vec![
        r"@@x\Music\Portishead\Singles\01 - Glory Box.flac".to_owned(),
        "/srv/Portishead/downloads/Singles/01 - Glory Box.flac".to_owned(),
    ];
    assert_eq!(
        remote_folders(&names, "01 - Glory Box.flac"),
        vec!["Music", "Portishead", "Singles"],
        "remote folders"
    );
    assert!(
        remote_folders(&names, "02 - Roads.flac").is_empty(),
        "remote folders"
    );

    assert!(
        words_within("Beethoven", "Ludwig van Beethoven"),
        "artist tag"
    );
    assert!(!words_within("Dan Romer", "Yan Qing"), "artist tag");

    let artist = words("Led Zeppelin");
    assert!(
        content_words("Led Zeppelin (Remastered) [Disc 1]", &artist).is_empty(),
        "content words"
    );
    assert_eq!(
        content_words("Led Zeppelin II", &artist),
        vec!["ii"],
        "content words"
    );
}

#[test]
fn fingerprints_hold_only_a_confident_other_recording() {
    let other = vec!["b".to_owned()];
    assert!(fingerprint_disagrees(&other, "a", Some(200.0), Some(260.0)));
    assert!(fingerprint_disagrees(&other, "a", Some(255.0), Some(260.0)));
    assert!(!fingerprint_disagrees(
        &other,
        "a",
        Some(258.0),
        Some(260.0)
    ));
    assert!(!fingerprint_disagrees(&["A".to_owned()], "a", None, None));
    assert!(!fingerprint_disagrees(&[], "a", Some(1.0), Some(260.0)));
}

/// Whether a file at `folder/stem`, paired with a track titled
/// `title`, is named as by `name`.
fn named(name: &str, folder: &str, stem: &str, title: &str) -> bool {
    let title = folded_words(title);
    let stem: Vec<Vec<String>> = segments(stem)
        .into_iter()
        .map(|segment| segment.into_iter().filter(|w| !title.contains(w)).collect())
        .filter(|segment: &Vec<String>| !segment.is_empty())
        .collect();
    segments_name(&segments(folder), &stem, name)
}

#[test]
fn a_path_names_the_artist_only_as_a_whole_piece() {
    let rows = [
        ("Daft Punk", "Punk Goes Pop Vol. 6", "05 - Get Lucky", false),
        (
            "Daft Punk",
            "Daft Punk - Discovery",
            "01 - One More Time",
            true,
        ),
        (
            "Daft Punk",
            "singles",
            "Daft Punk feat. Pharrell - Get Lucky",
            true,
        ),
        ("Pink Floyd", "Pink - Funhouse", "01 - So What", false),
        ("La Roux", "La Boheme", "01 - Aria", false),
        ("Air", "Air Supply - Greatest", "01 - Lost in Love", false),
        (
            "Air",
            "Air - Moon Safari (1998) [FLAC]",
            "01 - La Femme",
            true,
        ),
        ("Yes", "1971 Yes - Fragile", "01 - Roundabout", true),
        (
            "Tom Petty and the Heartbreakers",
            "Tom Petty - Damn the Torpedoes",
            "01 - Refugee",
            true,
        ),
        ("311", "311 - Grassroots", "01 - Lucky", true),
        ("311", "rips", "311 Lucky", false),
        (
            "Blink-182",
            "blink-182 - Enema of the State",
            "01 - Dumpweed",
            true,
        ),
        ("Sum 41", "Sum_41_-_Chuck", "01 - No Reason", true),
        (
            "The The",
            "The The - Soul Mining",
            "01 - I've Been Waitin'",
            true,
        ),
        (
            "Portishead",
            "Portishead-Dummy-WEB-FLAC-1994",
            "01-mysterons",
            true,
        ),
        ("Black Sabbath", "rips", "01 - Black Sabbath", false),
        (
            "Yan Qing",
            "Dan Romer - Original Score",
            "01 - The Arrival",
            false,
        ),
    ];
    for (name, folder, stem, expected) in rows {
        let title = stem.split(" - ").last().unwrap_or(stem);
        assert_eq!(
            named(name, folder, stem, title),
            expected,
            "{name} in {folder}/{stem}"
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn landed_track(
    path: &str,
    artist: &str,
    album_artist: Option<&str>,
    album: &str,
    title: &str,
    track_number: u32,
    year: Option<i32>,
    duration_seconds: Option<f64>,
    isrcs: &[&str],
) -> super::super::probe::LandedFile {
    use droppedneedle_library::tags::read::{EditionTags, HeaderInfo};
    use droppedneedle_library::tags::{AudioFormat, AudioTag};
    super::super::probe::LandedFile {
        path: PathBuf::from(path),
        format: AudioFormat::Flac,
        tag: AudioTag {
            title: title.to_owned(),
            artist: artist.to_owned(),
            album: album.to_owned(),
            album_artist: album_artist.map(str::to_owned),
            track_number,
            disc_number: 1,
            year,
            edition: EditionTags {
                isrcs: isrcs.iter().map(|value| (*value).to_owned()).collect(),
                ..EditionTags::default()
            },
            ..AudioTag::default()
        },
        header: HeaderInfo {
            duration_seconds,
            duration_measured: duration_seconds.is_some(),
            ..HeaderInfo::default()
        },
        size_bytes: 1_000,
    }
}

type TestReleaseTrack<'a> = (&'a str, &'a str, u32, Option<u64>, &'a [&'a str]);

fn test_release(
    artist: &str,
    title: &str,
    date: Option<&str>,
    tracks: &[TestReleaseTrack<'_>],
) -> droppedneedle_library::matching::Release {
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};
    Release {
        id: "rel-1".to_owned(),
        release_group_id: "rg-1".to_owned(),
        title: title.to_owned(),
        artists: vec![CreditedArtist {
            id: "art-1".to_owned(),
            name: artist.to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        date: date.map(str::to_owned),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: tracks.len() as u32,
        }],
        tracks: tracks
            .iter()
            .map(|(rec, track_title, pos, length_ms, isrcs)| ReleaseTrack {
                id: format!("trk-{pos}"),
                recording_id: (*rec).to_owned(),
                title: (*track_title).to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: *pos,
                absolute_position: *pos,
                length_ms: *length_ms,
                isrcs: isrcs.iter().map(|value| (*value).to_owned()).collect(),
                genres: Vec::new(),
            })
            .collect(),
        ..Release::default()
    }
}

fn close_album_verdict(
    target: &Target,
    landing: &Landing,
    release: droppedneedle_library::matching::Release,
    heard: Option<&HashMap<String, Vec<String>>>,
) -> (Verdict, MatchSummary) {
    let local = super::super::matching::local_album(&landing.audio, target);
    let summary = super::super::matching::choose(&local, vec![release], &HashMap::new(), target);
    let policy = QualityPolicy::default();
    let subject = Subject {
        target,
        landing,
        policy: &policy,
        matched: Some(&summary),
        heard,
    };
    let verdict = CloseAlbumMatch.check(&subject);
    (verdict, summary)
}

#[test]
fn artist_credit_mismatch_isrc_proof_and_denominator() {
    let target = Target {
        artist_name: "The Jimi Hendrix Experience".to_owned(),
        album_title: "Electric Ladyland".to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        is_track: true,
        recording_mbid: Some("rec-6".to_owned()),
        track_title: Some("All Along the Watchtower".to_owned()),
        ..Target::default()
    };
    let rel = test_release(
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some("1968-10-16"),
        &[
            (
                "rec-1",
                "And the Gods Made Love",
                1,
                Some(81_000),
                &["USQX90900099"],
            ),
            (
                "rec-6",
                "All Along the Watchtower",
                6,
                Some(242_000),
                &["USQX90900001"],
            ),
        ],
    );

    // Matching ISRC with reissue year + remaster album suffix: fails both
    // names_agree and library_distance(), and normalized_excluding("artist")
    // would exceed ACCEPT_ALBUM without preserving the denominator.
    let landing = Landing {
        audio: vec![landed_track(
            "/dl/06 - All Along the Watchtower.flac",
            "Jimi Hendrix",
            Some("Jimi Hendrix"),
            "Electric Ladyland (50th Anniversary Deluxe Edition)",
            "All Along the Watchtower",
            6,
            Some(2010),
            Some(241.0),
            &["US-QX9-09-00001"],
        )],
        ..Landing::default()
    };
    let (verdict, summary) = close_album_verdict(&target, &landing, rel.clone(), None);
    let found = summary.best().expect("release matched");
    assert!(!found.scored.names_agree, "artist fails name gate");
    assert!(
        found.scored.library_distance() > ACCEPT_ALBUM,
        "artist + reissue year + remaster pushes library_distance above ACCEPT_ALBUM"
    );
    assert!(
        found
            .scored
            .distance
            .normalized_excluding(&["missing_tracks", "artist"])
            > ACCEPT_ALBUM,
        "dropping artist from denominator would falsely exceed ACCEPT_ALBUM"
    );
    assert!(
        matches!(&verdict, Verdict::Accept { note: Some(note) } if note.contains("ISRC")),
        "expected ISRC confirmation note, got {verdict:?}"
    );

    // Length gap > 10s (LENGTH_GRACE_SECS) blocks ISRC proof.
    let long_gap = Landing {
        audio: vec![landed_track(
            "/dl/06 - All Along the Watchtower.flac",
            "Jimi Hendrix",
            Some("Jimi Hendrix"),
            "Electric Ladyland",
            "All Along the Watchtower",
            6,
            Some(1968),
            Some(255.0),
            &["USQX90900001"],
        )],
        ..Landing::default()
    };
    let (verdict, _) = close_album_verdict(&target, &long_gap, rel.clone(), None);
    assert!(
        matches!(
            verdict,
            Verdict::Hold {
                code: Reason::WeakMatch,
                ..
            }
        ),
        "length gap > 10s must not confirm by ISRC: {verdict:?}"
    );

    // Unrelated artist name cannot pass by ISRC, but can pass by AcoustID.
    let other_artist = Landing {
        audio: vec![landed_track(
            "/dl/06 - All Along the Watchtower.flac",
            "Some Other Credit",
            Some("Some Other Credit"),
            "Electric Ladyland",
            "All Along the Watchtower",
            6,
            Some(1968),
            Some(241.0),
            &["USQX90900001"],
        )],
        ..Landing::default()
    };
    let (verdict, _) = close_album_verdict(&target, &other_artist, rel.clone(), None);
    assert!(
        matches!(
            verdict,
            Verdict::Hold {
                code: Reason::WeakMatch,
                ..
            }
        ),
        "unrelated artist must not pass by ISRC: {verdict:?}"
    );
    let heard = HashMap::from([("0".to_owned(), vec!["rec-6".to_owned()])]);
    let (verdict, _) = close_album_verdict(&target, &other_artist, rel, Some(&heard));
    assert!(
        matches!(&verdict, Verdict::Accept { note: Some(note) } if note.contains("AcoustID")),
        "AcoustID confirms recording: {verdict:?}"
    );

    // Strict majority on Audio proof: 1/2 tie fails, 2/2 passes.
    let album_target = Target {
        artist_name: "The Jimi Hendrix Experience".to_owned(),
        album_title: "Electric Ladyland".to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        is_track: false,
        ..Target::default()
    };
    let album_rel = test_release(
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some("1968-10-16"),
        &[
            ("rec-1", "And the Gods Made Love", 1, Some(81_000), &[]),
            ("rec-2", "Have You Ever Been", 2, Some(132_000), &[]),
        ],
    );
    let album_landing = Landing {
        audio: vec![
            landed_track(
                "/dl/01.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "And the Gods Made Love",
                1,
                Some(1968),
                Some(81.0),
                &[],
            ),
            landed_track(
                "/dl/02.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "Have You Ever Been",
                2,
                Some(1968),
                Some(132.0),
                &[],
            ),
        ],
        ..Landing::default()
    };
    let tie = HashMap::from([
        ("0".to_owned(), vec!["rec-1".to_owned()]),
        ("1".to_owned(), vec!["rec-wrong".to_owned()]),
    ]);
    let (verdict, _) =
        close_album_verdict(&album_target, &album_landing, album_rel.clone(), Some(&tie));
    assert!(
        matches!(
            verdict,
            Verdict::Hold {
                code: Reason::WeakMatch,
                ..
            }
        ),
        "1/2 tie must stay held: {verdict:?}"
    );
    let both = HashMap::from([
        ("0".to_owned(), vec!["rec-1".to_owned()]),
        ("1".to_owned(), vec!["rec-2".to_owned()]),
    ]);
    let (verdict, _) = close_album_verdict(&album_target, &album_landing, album_rel, Some(&both));
    assert!(
        matches!(&verdict, Verdict::Accept { note: Some(note) } if note.contains("AcoustID")),
        "2/2 strict majority passes: {verdict:?}"
    );
}

#[test]
fn artist_credit_mismatch_tribute_and_multi_isrc_guards() {
    let heard = HashMap::from([("0".to_owned(), vec!["rec-1".to_owned()])]);

    // Tribute, cover, and karaoke markers are rejected even with copied ISRCs
    // and AcoustID audio matches.
    for (release_artist, tagged_artist) in [
        (
            "The Jimi Hendrix Experience",
            "The Jimi Hendrix Tribute Band",
        ),
        ("Pink Floyd", "Pink Floyd Tribute Band"),
        ("Pink Floyd", "Pink Floyd Karaoke"),
        ("Pink Floyd", "Pink Floyd Covers"),
    ] {
        let target = Target {
            artist_name: release_artist.to_owned(),
            album_title: "Album".to_owned(),
            release_group_mbid: "rg-1".to_owned(),
            is_track: true,
            recording_mbid: Some("rec-1".to_owned()),
            track_title: Some("Song".to_owned()),
            ..Target::default()
        };
        let rel = test_release(
            release_artist,
            "Album",
            Some("1973"),
            &[("rec-1", "Song", 1, Some(200_000), &["GBAYE7300001"])],
        );
        let landing = Landing {
            audio: vec![landed_track(
                "/dl/01.flac",
                tagged_artist,
                Some(tagged_artist),
                "Album",
                "Song",
                1,
                Some(1973),
                Some(200.0),
                &["GBAYE7300001"],
            )],
            ..Landing::default()
        };
        let (verdict, _) = close_album_verdict(&target, &landing, rel, Some(&heard));
        assert!(
            matches!(
                verdict,
                Verdict::Hold {
                    code: Reason::WeakMatch,
                    ..
                }
            ),
            "{tagged_artist} must stay held: {verdict:?}"
        );
    }

    // Multi-ISRC sets: intersecting matches; disjoint on any paired file blocks.
    let album_target = Target {
        artist_name: "The Jimi Hendrix Experience".to_owned(),
        album_title: "Electric Ladyland".to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        is_track: false,
        ..Target::default()
    };
    let rel = test_release(
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some("1968"),
        &[
            (
                "rec-1",
                "And the Gods Made Love",
                1,
                Some(81_000),
                &["USQX90900001", "GBAYE6800101"],
            ),
            (
                "rec-2",
                "Have You Ever Been",
                2,
                Some(132_000),
                &["GBAYE6800102", "GBAYE6800103"],
            ),
        ],
    );
    let intersecting = Landing {
        audio: vec![
            landed_track(
                "/dl/01.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "And the Gods Made Love",
                1,
                Some(1968),
                Some(81.0),
                &["USQX90900099", "US-QX9-09-00001"],
            ),
            landed_track(
                "/dl/02.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "Have You Ever Been",
                2,
                Some(1968),
                Some(132.0),
                &[],
            ),
        ],
        ..Landing::default()
    };
    let (verdict, _) = close_album_verdict(&album_target, &intersecting, rel.clone(), None);
    assert!(
        matches!(&verdict, Verdict::Accept { note: Some(note) } if note.contains("ISRC")),
        "intersecting multi-ISRC set passes: {verdict:?}"
    );

    let disjoint = Landing {
        audio: vec![
            landed_track(
                "/dl/01.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "And the Gods Made Love",
                1,
                Some(1968),
                Some(81.0),
                &["USQX90900001"],
            ),
            landed_track(
                "/dl/02.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "Have You Ever Been",
                2,
                Some(1968),
                Some(132.0),
                &["USQX90900098", "USQX90900099"],
            ),
        ],
        ..Landing::default()
    };
    let (verdict, _) = close_album_verdict(&album_target, &disjoint, rel, None);
    assert!(
        matches!(
            verdict,
            Verdict::Hold {
                code: Reason::WeakMatch,
                ..
            }
        ),
        "disjoint ISRC on track 2 must block ISRC proof: {verdict:?}"
    );
}

#[test]
fn artist_credit_mismatch_scopes_track_downloads_and_preserves_album_version() {
    let rel = test_release(
        "The Jimi Hendrix Experience",
        "Electric Ladyland",
        Some("1968"),
        &[
            (
                "rec-1",
                "And the Gods Made Love",
                1,
                Some(81_000),
                &["USQX90900001"],
            ),
            (
                "rec-6",
                "All Along the Watchtower",
                6,
                Some(242_000),
                &["USQX90900006"],
            ),
        ],
    );
    let target = Target {
        artist_name: "The Jimi Hendrix Experience".to_owned(),
        album_title: "Electric Ladyland".to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        is_track: true,
        recording_mbid: Some("rec-6".to_owned()),
        track_title: Some("All Along the Watchtower".to_owned()),
        ..Target::default()
    };

    // Extra file (track 1) with matching ISRC + AcoustID cannot vouch for
    // unverified requested track (track 6).
    let extra_only = Landing {
        audio: vec![
            landed_track(
                "/dl/01.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "And the Gods Made Love",
                1,
                Some(1968),
                Some(81.0),
                &["USQX90900001"],
            ),
            landed_track(
                "/dl/06.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some(1968),
                Some(241.0),
                &[],
            ),
        ],
        ..Landing::default()
    };
    let heard_extra = HashMap::from([("0".to_owned(), vec!["rec-1".to_owned()])]);
    let (verdict, _) = close_album_verdict(&target, &extra_only, rel.clone(), Some(&heard_extra));
    assert!(
        matches!(
            verdict,
            Verdict::Hold {
                code: Reason::WeakMatch,
                ..
            }
        ),
        "extra file must not vouch for requested track: {verdict:?}"
    );

    // Extra paired file with a disjoint ISRC still blocks ISRC proof.
    let extra_disjoint = Landing {
        audio: vec![
            landed_track(
                "/dl/01.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "And the Gods Made Love",
                1,
                Some(1968),
                Some(81.0),
                &["GBAYE9999999"],
            ),
            landed_track(
                "/dl/06.flac",
                "Jimi Hendrix",
                Some("Jimi Hendrix"),
                "Electric Ladyland",
                "All Along the Watchtower",
                6,
                Some(1968),
                Some(241.0),
                &["USQX90900006"],
            ),
        ],
        ..Landing::default()
    };
    let (verdict, _) = close_album_verdict(&target, &extra_disjoint, rel, None);
    assert!(
        matches!(
            verdict,
            Verdict::Hold {
                code: Reason::WeakMatch,
                ..
            }
        ),
        "disjoint ISRC on extra paired file must block ISRC proof: {verdict:?}"
    );

    // Single-from-album: album_version runs before artist_mismatch_proof,
    // and extra files with matching album tags cannot bypass AlbumVersionOnly.
    let single_rel = test_release(
        "Prince",
        "When Doves Cry",
        Some("1984"),
        &[
            (
                "rec-a",
                "When Doves Cry",
                1,
                Some(228_000),
                &["USWB18400001"],
            ),
            ("rec-b", "17 Days", 2, Some(234_000), &["USWB18400002"]),
            (
                "rec-c",
                "When Doves Cry (7\" Edit)",
                3,
                Some(220_000),
                &["USWB18400003"],
            ),
        ],
    );
    let single_target = Target {
        artist_name: "Prince".to_owned(),
        album_title: "When Doves Cry".to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        is_track: true,
        recording_mbid: Some("rec-a".to_owned()),
        track_title: Some("When Doves Cry".to_owned()),
        album_copy_proven: true,
        ..Target::default()
    };
    let single_landing = Landing {
        audio: vec![
            landed_track(
                "/dl/01.flac",
                "Prince & The Revolution",
                Some("Prince & The Revolution"),
                "Purple Rain",
                "When Doves Cry",
                1,
                Some(1984),
                Some(228.0),
                &["USWB18400001"],
            ),
            landed_track(
                "/dl/02.flac",
                "Prince & The Revolution",
                Some("Prince & The Revolution"),
                "When Doves Cry",
                "17 Days",
                2,
                Some(1984),
                Some(234.0),
                &["USWB18400002"],
            ),
            landed_track(
                "/dl/03.flac",
                "Prince & The Revolution",
                Some("Prince & The Revolution"),
                "When Doves Cry",
                "When Doves Cry (7\" Edit)",
                3,
                Some(1984),
                Some(220.0),
                &["USWB18400003"],
            ),
        ],
        ..Landing::default()
    };
    let heard_a = HashMap::from([("0".to_owned(), vec!["rec-a".to_owned()])]);
    let (verdict, _) = close_album_verdict(
        &single_target,
        &single_landing,
        single_rel.clone(),
        Some(&heard_a),
    );
    assert!(
        matches!(
            verdict,
            Verdict::Hold {
                code: Reason::AlbumVersionOnly,
                ..
            }
        ),
        "AlbumVersionOnly must not be bypassed: {verdict:?}"
    );

    // Even with album_copy_proven = false, extra files' matching album tags
    // cannot sway the requested file's own album tag check.
    let unproven_target = Target {
        album_copy_proven: false,
        ..single_target
    };
    let (verdict, _) = close_album_verdict(
        &unproven_target,
        &single_landing,
        single_rel,
        Some(&heard_a),
    );
    assert!(
        matches!(
            verdict,
            Verdict::Hold {
                code: Reason::WeakMatch,
                ..
            }
        ),
        "requested file's own mismatched album tag must stay held: {verdict:?}"
    );
}

#[test]
fn upgrade_release_preferred_accepts_same_group_and_rejects_other_group() {
    let target = Target {
        artist_name: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        release_mbid: Some("rel-a".to_owned()),
        edition_mode: EditionMode::AnyOfGroup,
        origin: "upgrade".to_owned(),
        ..Target::default()
    };
    let landing = Landing::default();
    let policy = QualityPolicy::default();

    // Another release in the SAME release group passes PinnedEdition.
    let same_release = droppedneedle_library::matching::Release {
        id: "rel-b".to_owned(),
        release_group_id: "rg-1".to_owned(),
        title: "Album".to_owned(),
        ..droppedneedle_library::matching::Release::default()
    };
    let same_scored = droppedneedle_library::matching::match_release(
        &droppedneedle_library::matching::LocalAlbum::default(),
        &same_release,
        &HashMap::new(),
    );
    let same_group = MatchSummary {
        state: MatchState::Matched,
        found: Some(FoundRelease {
            release: same_release,
            scored: same_scored,
        }),
        considered: vec![("rel-b".to_owned(), 0.0)],
        owned: crate::landing::ports::OwnedTracks::default(),
        album_copies: HashMap::new(),
        set_aside: HashMap::new(),
        other_album: None,
        preferred_group: None,
        sibling_check: SiblingCheck::None,
        single_from_parent: None,
    };
    let subject_same = Subject {
        target: &target,
        landing: &landing,
        policy: &policy,
        matched: Some(&same_group),
        heard: None,
    };
    assert!(matches!(
        PinnedEdition.check(&subject_same),
        Verdict::Accept { .. }
    ));

    // A release from a DIFFERENT release group is rejected as WrongAlbum.
    let other_release = droppedneedle_library::matching::Release {
        id: "rel-other".to_owned(),
        release_group_id: "rg-other".to_owned(),
        title: "Album".to_owned(),
        ..droppedneedle_library::matching::Release::default()
    };
    let other_scored = droppedneedle_library::matching::match_release(
        &droppedneedle_library::matching::LocalAlbum::default(),
        &other_release,
        &HashMap::new(),
    );
    let other_group = MatchSummary {
        found: Some(FoundRelease {
            release: other_release,
            scored: other_scored,
        }),
        ..same_group
    };
    let subject_other = Subject {
        target: &target,
        landing: &landing,
        policy: &policy,
        matched: Some(&other_group),
        heard: None,
    };
    assert!(matches!(
        PinnedEdition.check(&subject_other),
        Verdict::Reject(Rejection {
            code: Reason::WrongAlbum,
            ..
        })
    ));
}

#[test]
fn pinned_tracklist_mismatch_holds_only_on_person_pinned_attempt_and_fails_over_without_quarantine()
{
    let base_target = Target {
        artist_name: "Artist".to_owned(),
        album_title: "Album (Deluxe)".to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        release_mbid: Some("rel-deluxe".to_owned()),
        edition_mode: EditionMode::Pinned,
        origin: "user".to_owned(),
        ..Target::default()
    };
    let landing = Landing::default();
    let policy = QualityPolicy::default();
    let summary = MatchSummary {
        state: MatchState::Contradictory,
        found: None,
        considered: vec![("rel-deluxe".to_owned(), 1.0)],
        owned: crate::landing::ports::OwnedTracks::default(),
        album_copies: HashMap::new(),
        set_aside: HashMap::new(),
        other_album: None,
        preferred_group: None,
        sibling_check: SiblingCheck::TracklistDiffers {
            source_release_id: "rel-standard".to_owned(),
        },
        single_from_parent: None,
    };

    // Person-picked attempt holds with Reason::NotChosenEdition.
    let picked_target = Target {
        picked_by_person: true,
        ..base_target.clone()
    };
    let picked_subject = Subject {
        target: &picked_target,
        landing: &landing,
        policy: &policy,
        matched: Some(&summary),
        heard: None,
    };
    assert!(
        matches!(
            PinnedEdition.check(&picked_subject),
            Verdict::Hold {
                code: Reason::NotChosenEdition,
                ..
            }
        ),
        "person-picked tracklist mismatch must hold as NotChosenEdition"
    );

    // Automatic download or failover rejects as NotPinnedEdition with NO quarantine.
    let auto_subject = Subject {
        target: &base_target,
        landing: &landing,
        policy: &policy,
        matched: Some(&summary),
        heard: None,
    };
    assert!(
        matches!(
            PinnedEdition.check(&auto_subject),
            Verdict::Reject(Rejection {
                code: Reason::NotPinnedEdition,
                disposition: Disposition::Permanent,
                quarantine: None,
                ..
            })
        ),
        "automatic tracklist mismatch must reject without VerifyFailed quarantine"
    );
}

#[test]
fn pinned_different_release_group_still_rejects_and_quarantines() {
    let target = Target {
        artist_name: "Artist".to_owned(),
        album_title: "Album".to_owned(),
        release_group_mbid: "rg-1".to_owned(),
        release_mbid: Some("rel-pin".to_owned()),
        edition_mode: EditionMode::Pinned,
        picked_by_person: true,
        origin: "user".to_owned(),
        ..Target::default()
    };
    let landing = Landing::default();
    let policy = QualityPolicy::default();
    let summary = MatchSummary {
        state: MatchState::Contradictory,
        found: None,
        considered: vec![("rel-pin".to_owned(), 1.0)],
        owned: crate::landing::ports::OwnedTracks::default(),
        album_copies: HashMap::new(),
        set_aside: HashMap::new(),
        other_album: Some("rel-wrong-album".to_owned()),
        preferred_group: None,
        sibling_check: SiblingCheck::None,
        single_from_parent: None,
    };
    let subject = Subject {
        target: &target,
        landing: &landing,
        policy: &policy,
        matched: Some(&summary),
        heard: None,
    };
    assert!(
        matches!(
            PinnedEdition.check(&subject),
            Verdict::Reject(Rejection {
                code: Reason::WrongAlbum,
                disposition: Disposition::Permanent,
                quarantine: Some(QuarantineReason::VerifyFailed),
                ..
            })
        ),
        "different release group on pinned album must still reject as WrongAlbum and quarantine"
    );
}

#[test]
fn wrong_album_handles_self_titled_subtitled_multidisc_and_sequels() {
    let policy = QualityPolicy::default();
    let check = |artist: &str, wanted_album: &str, tagged_album: &str| -> Verdict {
        let target = Target {
            artist_name: artist.to_owned(),
            album_title: wanted_album.to_owned(),
            release_group_mbid: "rg-target".to_owned(),
            ..Target::default()
        };
        let landing = Landing {
            audio: vec![
                landed_track(
                    "/dl/01.flac",
                    artist,
                    Some(artist),
                    tagged_album,
                    "Track One",
                    1,
                    Some(1975),
                    Some(210.0),
                    &[],
                ),
                landed_track(
                    "/dl/02.flac",
                    artist,
                    Some(artist),
                    tagged_album,
                    "Track Two",
                    2,
                    Some(1975),
                    Some(220.0),
                    &[],
                ),
            ],
            ..Landing::default()
        };
        let subject = Subject {
            target: &target,
            landing: &landing,
            policy: &policy,
            matched: None,
            heard: None,
        };
        WrongAlbum.check(&subject)
    };

    let is_accept = |verdict: &Verdict| matches!(verdict, Verdict::Accept { .. });
    let is_wrong_album = |verdict: &Verdict| {
        matches!(
            verdict,
            Verdict::Reject(Rejection {
                code: Reason::WrongAlbum,
                disposition: Disposition::Permanent,
                quarantine: Some(QuarantineReason::VerifyFailed),
                ..
            })
        )
    };

    // Self-titled cases
    let v = check("Led Zeppelin", "Led Zeppelin", "Led Zeppelin");
    assert!(is_accept(&v), "self-titled exact match must pass: {v:?}");
    let v = check("Led Zeppelin", "Led Zeppelin", "Led Zeppelin II");
    assert!(
        is_wrong_album(&v),
        "self-titled sequel II must reject: {v:?}"
    );
    let v = check("Led Zeppelin", "Led Zeppelin", "Houses of the Holy");
    assert!(
        is_wrong_album(&v),
        "self-titled different album must reject: {v:?}"
    );

    // Subtitled album passes Phase 1 to Phase 2
    let v = check("Artist", "Album", "Album: The Complete Story");
    assert!(is_accept(&v), "subtitled album must pass Phase 1: {v:?}");

    // Multi-disc markers pass with zero false quarantine
    for disc_tag in ["The Wall (Disc 2)", "The Wall (CD 2)", "The Wall [2 CD]"] {
        let v = check("Pink Floyd", "The Wall", disc_tag);
        assert!(
            is_accept(&v),
            "multi-disc tag '{disc_tag}' must pass without false quarantine: {v:?}"
        );
    }

    // Numbered / Vol. sequels reject
    for sequel in ["Album 2", "Album Vol. 2"] {
        let v = check("Artist", "Album", sequel);
        assert!(
            is_wrong_album(&v),
            "sequel '{sequel}' must reject as WrongAlbum: {v:?}"
        );
    }

    // "Single" noise word folds cleanly
    let v = check("Vana", "Pray", "Pray - Single");
    assert!(is_accept(&v), "Pray - Single must pass: {v:?}");
}
