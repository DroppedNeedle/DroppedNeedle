use std::collections::HashMap;

use super::*;
use crate::matching::model::ReleaseMedium;
use crate::matching::model::{CreditedArtist, LocalTrack, ReleaseTrack};
use crate::matching::score::{ConflictKind, Support, match_release};

const TITLES: [&str; 8] = [
    "Lamplight",
    "Blue Hour",
    "Night Shift",
    "Last Train Home",
    "Harbour Lights",
    "Slow Fade",
    "Paper Moon",
    "Morning Line",
];

fn release(group: &str, title: &str, count: usize) -> Release {
    Release {
        id: format!("{group}-release"),
        release_group_id: group.to_owned(),
        title: title.to_owned(),
        artists: vec![CreditedArtist {
            id: "artist".to_owned(),
            name: "The Lanterns".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: (0..count)
            .map(|index| ReleaseTrack {
                genres: Vec::new(),
                id: format!("{group}-track-{index}"),
                recording_id: format!("recording-{index}"),
                title: TITLES[index].to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: index as u32 + 1,
                absolute_position: index as u32 + 1,
                length_ms: Some(200_000),
                isrcs: Vec::new(),
            })
            .collect(),
        ..Release::default()
    }
}

/// Files titled like the release, at a measured 200 s, plus `garbage`
/// ones (wrong title, length a minute and a half off), with recording
/// MBIDs when `ids` is set.
fn local(count: usize, garbage: usize, ids: bool) -> LocalAlbum {
    LocalAlbum {
        title: "Night Shift".to_owned(),
        artist: "The Lanterns".to_owned(),
        tracks: (0..count + garbage)
            .map(|index| LocalTrack {
                id: format!("t{index}"),
                title: if index < count {
                    TITLES[index].to_owned()
                } else {
                    "zzzz".to_owned()
                },
                track_number: index as u32 + 1,
                disc_number: 1,
                duration_secs: Some(if index < count { 200.0 } else { 290.0 }),
                duration_measured: true,
                recording_mbid: ids.then(|| format!("recording-{index}")),
                ..LocalTrack::default()
            })
            .collect(),
        ..LocalAlbum::default()
    }
}

fn verdict(local: &LocalAlbum, releases: &[Release]) -> Verdict {
    let matches: Vec<_> = releases
        .iter()
        .map(|release| match_release(local, release, &HashMap::new()))
        .collect();
    decide(local, releases, &matches, EditionPrefs::default())
}

#[test]
fn thresholds_and_gates() {
    let night = |count| release("group-a", "Night Shift", count);
    let weak = Verdict::Review(ReviewReason::WeakMatch);
    let cases: Vec<(&str, LocalAlbum, Vec<Release>, Verdict)> = vec![
        // One file that makes up the whole release closely is enough;
        // one file of a longer release is not.
        (
            "lone candidate, one plain track, complete",
            local(1, 0, false),
            vec![night(1)],
            Verdict::Identified(0),
        ),
        (
            "lone candidate, one plain track of two",
            local(1, 0, false),
            vec![night(2)],
            Verdict::Insufficient,
        ),
        (
            "lone candidate, one tagged track",
            local(1, 0, true),
            vec![night(1)],
            Verdict::Identified(0),
        ),
        (
            "lone candidate, two plain tracks",
            local(2, 0, false),
            vec![night(2)],
            Verdict::Identified(0),
        ),
        (
            "one unmatched file is allowed",
            local(3, 1, false),
            vec![night(4)],
            Verdict::Identified(0),
        ),
        (
            "two unmatched files are not",
            local(2, 2, false),
            vec![night(4)],
            weak,
        ),
        (
            "two bonus files on a complete eight-track release are allowed",
            local(8, 2, false),
            vec![night(8)],
            Verdict::Identified(0),
        ),
        (
            "two extra files around a complete two-track single are not",
            local(2, 2, false),
            vec![night(2)],
            weak,
        ),
        (
            "two groups within the margin",
            local(2, 0, false),
            vec![night(2), release("group-b", "Night Shift", 2)],
            Verdict::Review(ReviewReason::Ambiguous),
        ),
        (
            "edition words do not fail the title gate",
            local(2, 0, false),
            vec![release("group-a", "Night Shift (Deluxe Edition)", 2)],
            Verdict::Identified(0),
        ),
        (
            "another title fails the gate",
            local(4, 0, false),
            vec![release("group-a", "Night Shift Sessions", 4)],
            weak,
        ),
        (
            "embedded ids prove a retitled album",
            local(4, 0, true),
            vec![release("group-a", "Night Shift Sessions", 4)],
            Verdict::Identified(0),
        ),
    ];
    for (name, local, releases, expected) in cases {
        assert_eq!(verdict(&local, &releases), expected, "{name}");
    }
}

/// One untagged "Night Shift" fits the single and the first track of
/// the ten-track album equally well; it completes only the single.
#[test]
fn a_lone_file_goes_to_the_single_it_completes() {
    let mut album = release("album", "Night Shift", 1);
    album.tracks = (0..10)
        .map(|index| ReleaseTrack {
            id: format!("album-track-{index}"),
            recording_id: format!("album-recording-{index}"),
            title: if index == 0 {
                "Night Shift".to_owned()
            } else {
                format!("Album Track {index}")
            },
            position: index + 1,
            absolute_position: index + 1,
            ..album.tracks[0].clone()
        })
        .collect();
    let mut single = release("single", "Night Shift", 1);
    single.tracks[0].title = "Night Shift".to_owned();
    let mut file = local(1, 0, false);
    file.tracks[0].title = "Night Shift".to_owned();

    assert_eq!(
        verdict(&file, &[album.clone(), single.clone()]),
        Verdict::Identified(1)
    );

    // A single with a second track the files lack is no better a fit.
    let mut two_sided = single;
    two_sided.tracks.push(ReleaseTrack {
        id: "single-track-1".to_owned(),
        recording_id: "single-recording-1".to_owned(),
        title: "Blue Hour".to_owned(),
        position: 2,
        absolute_position: 2,
        ..two_sided.tracks[0].clone()
    });
    assert_eq!(
        verdict(&file, &[album, two_sided]),
        Verdict::Review(ReviewReason::Ambiguous)
    );
}

/// A one-track release of `group` titled `title`, its track `song`.
fn one_track(group: &str, title: &str, song: &str, status: Option<&str>) -> Release {
    let mut single = release(group, title, 1);
    single.tracks[0].title = song.to_owned();
    single.status = status.map(str::to_owned);
    single
}

/// One untagged file titled `song`, on an album titled `album`.
fn one_file(album: &str, song: &str) -> LocalAlbum {
    let mut file = local(1, 0, false);
    file.title = album.to_owned();
    file.tracks[0].title = song.to_owned();
    file
}

#[test]
fn what_a_complete_fit_needs() {
    let city = "Midnight In The Quiet City";
    let acoustic = "Midnight In The Quiet City (Acoustic)";
    let mut album = release("album", city, 1);
    album.tracks = (0..10)
        .map(|index| ReleaseTrack {
            id: format!("album-track-{index}"),
            recording_id: format!("album-recording-{index}"),
            title: if index == 0 {
                city.to_owned()
            } else {
                format!("Album Track {index}")
            },
            position: index + 1,
            absolute_position: index + 1,
            ..album.tracks[0].clone()
        })
        .collect();
    let official = Some("Official");
    let promotion = Some("Promotion");
    let cases: Vec<(&str, LocalAlbum, Vec<Release>, Verdict)> = vec![
        (
            "another version of the song is not the song",
            one_file("Sunrise", "Sunrise"),
            vec![one_track(
                "g",
                "Sunrise (Instrumental)",
                "Sunrise (Instrumental)",
                official,
            )],
            Verdict::Insufficient,
        ),
        (
            "nor does it break a tie with the album",
            one_file(city, city),
            vec![
                album.clone(),
                one_track("acoustic", acoustic, acoustic, official),
            ],
            Verdict::Review(ReviewReason::Ambiguous),
        ),
        (
            "a blank album title completes nothing",
            one_file("", "Night Shift"),
            vec![one_track("g", "Night Shift", "Night Shift", official)],
            Verdict::Insufficient,
        ),
        (
            "the Official single beats a promotional group",
            one_file("Night Shift", "Night Shift"),
            vec![
                one_track("promo", "Night Shift - Single", "Night Shift", promotion),
                one_track("single", "Night Shift", "Night Shift", official),
            ],
            Verdict::Identified(1),
        ),
        (
            "a group with no status is not promotional",
            one_file("Night Shift", "Night Shift"),
            vec![
                one_track("unknown", "Night Shift", "Night Shift", None),
                one_track("single", "Night Shift", "Night Shift", official),
            ],
            Verdict::Review(ReviewReason::Ambiguous),
        ),
    ];
    let wrong: Vec<String> = cases
        .into_iter()
        .filter_map(|(name, local, releases, expected)| {
            let got = verdict(&local, &releases);
            (got != expected).then(|| format!("{name}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Release `id` of `group`: the four recordings, its own track ids.
fn edition(group: &str, id: &str, title: &str) -> Release {
    let mut release = release(group, title, 4);
    release.id = id.to_owned();
    for (index, track) in release.tracks.iter_mut().enumerate() {
        track.id = format!("{id}-track-{index}");
    }
    release
}

/// Four files naming `release`, each with its recording and track.
fn named(release: &str) -> LocalAlbum {
    let mut album = local(4, 0, true);
    for (index, track) in album.tracks.iter_mut().enumerate() {
        track.release_mbid = Some(release.to_owned());
        track.release_track_mbid = Some(format!("{release}-track-{index}"));
    }
    album
}

fn scored(local: &LocalAlbum, releases: &[Release]) -> (Verdict, Vec<ReleaseMatch>) {
    let matches: Vec<_> = releases
        .iter()
        .map(|release| match_release(local, release, &HashMap::new()))
        .collect();
    let verdict = decide(local, releases, &matches, EditionPrefs::default());
    (verdict, matches)
}

/// The file's release id outranks its track id, as in Picard: a file
/// whose release id names R and whose recording is on R pairs on R as
/// if it had no track id when its track id belongs to another edition
/// (R2). Never stronger than that: not proof for the name gate, and
/// not naming its track for a release that needs confirmation.
#[test]
fn a_track_id_from_another_edition_is_set_aside() {
    let r = || edition("g", "r", "Night Shift");
    let r2 = || edition("g", "r2", "Night Shift");
    let stray = |mut album: LocalAlbum| {
        album.tracks[1].release_track_mbid = Some("r2-track-1".to_owned());
        album
    };

    // The rule, against the same album with file 2's track id removed.
    let mut clean = named("r");
    clean.tracks[1].release_track_mbid = None;
    let (verdict, matches) = scored(&stray(named("r")), &[r(), r2()]);
    let (clean_verdict, clean_matches) = scored(&clean, &[r(), r2()]);
    assert_eq!(verdict, Verdict::Identified(0));
    assert_eq!(clean_verdict, Verdict::Identified(0));
    assert!(matches[0].conflicts.is_empty());
    assert_eq!(matches[0].distance, clean_matches[0].distance);
    let pair = matches[0]
        .pair_for(1)
        .map(|pair| (pair.track, pair.support));
    assert_eq!(pair, Some((1, Support::TrackIdElsewhere)));
    let mut expected = clean_matches[0].pairs.clone();
    for pair in expected.iter_mut().filter(|pair| pair.local == 1) {
        pair.support = Support::TrackIdElsewhere;
    }
    assert_eq!(matches[0].pairs, expected);

    let mut no_recording = stray(named("r"));
    no_recording.tracks[1].recording_mbid = None;
    let mut no_recording_distant = no_recording.clone();
    no_recording_distant.tracks[1].duration_secs = Some(230.0);
    let mut not_on_r = stray(named("r"));
    not_on_r.tracks[1].recording_mbid = Some("recording-9".to_owned());
    let mut names_r2 = stray(named("r"));
    names_r2.tracks[1].release_mbid = Some("r2".to_owned());
    let mut live = r();
    live.secondary_types = vec!["Live".to_owned()];
    // A fit too loose to confirm the live release by itself.
    let mut loose_length = stray(named("r"));
    loose_length.tracks[0].duration_secs = Some(215.0);
    let mut retitled = r();
    retitled.title = "Night Shift Sessions".to_owned();
    let mut merged = r();
    merged.old_ids = vec!["r-old".to_owned()];
    let mut via_old_id = named("r");
    for (index, track) in via_old_id.tracks.iter_mut().enumerate() {
        track.release_mbid = Some("r-old".to_owned());
        track.release_track_mbid = Some(format!("r2-track-{index}"));
    }
    let mut all_r2 = named("r");
    for (index, track) in all_r2.tracks.iter_mut().enumerate() {
        track.release_track_mbid = Some(format!("r2-track-{index}"));
    }
    let cases: Vec<(&str, LocalAlbum, Vec<Release>, Verdict)> = vec![
        (
            "no recording id with unique title+duration match sets stale track id aside",
            no_recording.clone(),
            vec![r()],
            Verdict::Identified(0),
        ),
        (
            "no recording id without close title+duration match still vetoes",
            no_recording_distant.clone(),
            vec![r()],
            Verdict::Contradictory,
        ),
        (
            "a recording not on R vetoes",
            not_on_r.clone(),
            vec![r()],
            Verdict::Contradictory,
        ),
        (
            "file 2 names R2: its track id is ignored on R",
            names_r2.clone(),
            vec![r()],
            Verdict::Identified(0),
        ),
        (
            "a loosely fitting live release still needs every track named",
            loose_length,
            vec![live],
            Verdict::EditionUncertain(0),
        ),
        (
            "clean ids prove a retitled album",
            named("r"),
            vec![retitled.clone()],
            Verdict::Identified(0),
        ),
        (
            "a set-aside id proves nothing",
            stray(named("r")),
            vec![retitled],
            Verdict::Review(ReviewReason::WeakMatch),
        ),
        (
            "every file names R through a merged id",
            via_old_id,
            vec![merged],
            Verdict::Identified(0),
        ),
        (
            "every track id is R2's, R2 scored too",
            all_r2,
            vec![r(), r2()],
            Verdict::Identified(0),
        ),
    ];
    for (name, local, releases, expected) in cases {
        assert_eq!(scored(&local, &releases).0, expected, "{name}");
    }

    let (_, matches) = scored(&no_recording, &[r()]);
    assert!(matches[0].conflicts.is_empty());
    assert_eq!(
        matches[0].pair_for(1).map(|pair| pair.support),
        Some(Support::TrackIdElsewhere)
    );
    let (_, matches) = scored(&no_recording_distant, &[r()]);
    assert_eq!(matches[0].conflicts[0].kind, ConflictKind::ReleaseTrack);
    let (_, matches) = scored(&not_on_r, &[r()]);
    assert_eq!(matches[0].conflicts[0].kind, ConflictKind::Recording);
    let (_, matches) = scored(&names_r2, &[r()]);
    let support = matches[0].pair_for(1).map(|pair| pair.support);
    assert_eq!(support, Some(Support::EmbeddedId));

    // Two set-aside files on one recording: one takes the track.
    let mut twice = stray(named("r"));
    twice.tracks[2].recording_mbid = Some("recording-1".to_owned());
    twice.tracks[2].title = "Blue Hour".to_owned();
    twice.tracks[2].release_track_mbid = Some("r2-track-1".to_owned());
    let (_, matches) = scored(&twice, &[r()]);
    assert!(matches[0].conflicts.is_empty());
    assert_eq!(matches[0].unmatched.len(), 1);
    assert!([1, 2].contains(&matches[0].unmatched[0]));
    assert_eq!(matches[0].missing, vec![2]);

    // A recording on R twice: the file's disc and position pick it.
    let mut two_discs = r();
    two_discs.tracks[2].recording_id = "recording-1".to_owned();
    two_discs.tracks[2].title = "Blue Hour".to_owned();
    for (index, track) in two_discs.tracks.iter_mut().enumerate() {
        track.disc = index as u32 / 2 + 1;
        track.position = index as u32 % 2 + 1;
    }
    two_discs.media = (1..=2)
        .map(|position| ReleaseMedium {
            position,
            format: None,
            title: None,
            track_count: 2,
        })
        .collect();
    let mut late = stray(named("r"));
    late.tracks.truncate(2);
    late.tracks[1].disc_number = 2;
    late.tracks[1].track_number = 1;
    let (_, matches) = scored(&late, &[two_discs]);
    assert_eq!(matches[0].pair_for(1).map(|pair| pair.track), Some(2));
}

/// A file whose release id names R but whose recording and track ids
/// are on none of R's tracks (a ripper's tagging mistake) is matched
/// by its ISRC when a track of R carries it and the title and length
/// fit. Only when no release fits without it, and never on a release
/// the file does not name, a wrong track, a length past the grace, or
/// a track id R does carry.
#[test]
fn an_isrc_overrules_ids_on_none_of_the_named_release() {
    let isrc = |index: usize| format!("USAAA87{index:05}");
    let r = || {
        let mut release = edition("g", "r", "Night Shift");
        for (index, track) in release.tracks.iter_mut().enumerate() {
            track.isrcs = vec![isrc(index)];
        }
        release
    };
    // Files 2 to 4 carry another release's recording and track ids,
    // and their ISRC as a tagger may write it.
    let wrong = || {
        let mut album = named("r");
        for (index, track) in album.tracks.iter_mut().enumerate().skip(1) {
            track.recording_mbid = Some(format!("foreign-{index}"));
            track.release_track_mbid = Some(format!("foreign-track-{index}"));
            track.isrcs = vec![format!("us-aaa-87-{index:05}")];
        }
        album
    };
    let overruled = |local: &LocalAlbum, releases: &[Release]| {
        let mut matches: Vec<_> = releases
            .iter()
            .map(|release| match_release(local, release, &HashMap::new()))
            .collect();
        let verdict = decide_overruling_ids(
            local,
            releases,
            &mut matches,
            &HashMap::new(),
            EditionPrefs::default(),
        );
        (verdict, matches)
    };

    assert_eq!(scored(&wrong(), &[r()]).0, Verdict::Contradictory);
    let (verdict, matches) = overruled(&wrong(), &[r()]);
    assert_eq!(verdict, Verdict::Identified(0));
    assert!(matches[0].conflicts.is_empty());
    let supports: Vec<_> = (0..4)
        .map(|file| {
            matches[0]
                .pair_for(file)
                .map(|pair| (pair.track, pair.support))
        })
        .collect();
    assert_eq!(
        supports,
        [
            Some((0, Support::EmbeddedId)),
            Some((1, Support::Isrc)),
            Some((2, Support::Isrc)),
            Some((3, Support::Isrc)),
        ]
    );

    let mut no_release_id = wrong();
    no_release_id.tracks[1].release_mbid = None;
    let mut unknown_isrc = wrong();
    unknown_isrc.tracks[1].isrcs = vec!["GBXXX0000001".to_owned()];
    let mut retitled = wrong();
    retitled.tracks[1].title = "Harbour Lights".to_owned();
    let mut long = wrong();
    long.tracks[1].duration_secs = Some(211.0);
    let mut track_id_on_r = wrong();
    track_id_on_r.tracks[1].release_track_mbid = Some("r-track-1".to_owned());
    let mut no_isrc = wrong();
    no_isrc.tracks[1].isrcs.clear();
    let cases: Vec<(&str, LocalAlbum)> = vec![
        ("a file naming no release keeps its veto", no_release_id),
        ("an ISRC on no track of R", unknown_isrc),
        ("a title that does not fit the ISRC's track", retitled),
        ("a length past the grace", long),
        ("a track id that is on R", track_id_on_r),
        ("a file with no ISRC", no_isrc),
    ];
    for (name, local) in cases {
        assert_eq!(
            overruled(&local, &[r()]).0,
            Verdict::Contradictory,
            "{name}"
        );
    }

    // Two files fit one ISRC's track: the one left without it keeps its
    // veto.
    let mut twice = wrong();
    twice.tracks[2].title = "Blue Hour".to_owned();
    twice.tracks[2].isrcs = vec![isrc(1)];
    let rescored = match_release_by_isrc(&twice, &r(), &HashMap::new());
    assert_eq!(rescored.unmatched.len(), 1);
    let left = rescored.unmatched[0];
    assert!([1, 2].contains(&left));
    assert_eq!(
        rescored
            .conflicts
            .iter()
            .map(|c| c.local)
            .collect::<Vec<_>>(),
        [left]
    );
    assert_eq!(overruled(&twice, &[r()]).0, Verdict::Contradictory);

    // With no length the track number stands in for it.
    let mut unknown_length = wrong();
    unknown_length.tracks[1].duration_secs = None;
    assert_eq!(overruled(&unknown_length, &[r()]).0, Verdict::Identified(0));

    // R2 of the same group carries the files' own ids, R the ISRCs:
    // R2 stays a candidate without the overrule, so the album is
    // decided exactly as before, and R is not scored again.
    let mut r2 = r();
    r2.id = "r2".to_owned();
    for (index, track) in r2.tracks.iter_mut().enumerate().skip(1) {
        track.recording_id = format!("foreign-{index}");
        track.id = format!("foreign-track-{index}");
    }
    let releases = [r(), r2];
    let (verdict, matches) = overruled(&wrong(), &releases);
    assert_eq!((verdict, matches.clone()), scored(&wrong(), &releases));
    assert_ne!(verdict, Verdict::Contradictory);
    assert!(!matches[0].conflicts.is_empty());
    assert!(matches[1].conflicts.is_empty());
}

/// Untagged files confirm a live release or an unflagged compilation
/// only when they fit it almost exactly, and never when another
/// edition of the group could be another recording of the same songs.
#[test]
fn a_live_album_or_compilation_confirms_on_a_very_close_fit() {
    let typed = |kind: &str, id: &str| {
        let mut release = edition("g", id, "Night Shift");
        release.secondary_types = vec![kind.to_owned()];
        release
    };
    let other_night = |offset_ms: Option<i64>| {
        let mut release = typed("Live", "night-2");
        for (index, track) in release.tracks.iter_mut().enumerate() {
            track.recording_id = format!("night-2-recording-{index}");
            track.length_ms =
                offset_ms.and_then(|offset| track.length_ms.map(|ms| (ms as i64 + offset) as u64));
        }
        release
    };
    let mut five_seconds_off = local(4, 0, false);
    five_seconds_off.tracks[2].duration_secs = Some(205.0);
    let mut one_estimated = local(4, 0, false);
    one_estimated.tracks[1].duration_measured = false;
    let mut live_titles = local(4, 0, false);
    for track in &mut live_titles.tracks {
        track.title = format!("{} (Live)", track.title);
    }
    let cases: Vec<(&str, LocalAlbum, Vec<Release>, Verdict)> = vec![
        (
            "a live album fits closely",
            local(4, 0, false),
            vec![typed("Live", "night-1")],
            Verdict::Identified(0),
        ),
        (
            "an unflagged compilation fits closely",
            local(4, 0, false),
            vec![typed("Compilation", "best-of")],
            Verdict::Identified(0),
        ),
        (
            "titles that differ by (Live) are not nearly exact",
            live_titles,
            vec![typed("Live", "night-1")],
            Verdict::EditionUncertain(0),
        ),
        (
            "another night at the same lengths",
            local(4, 0, false),
            vec![typed("Live", "night-1"), other_night(Some(0))],
            Verdict::EditionUncertain(0),
        ),
        (
            "another night one second off",
            local(4, 0, false),
            vec![typed("Live", "night-1"), other_night(Some(1_000))],
            Verdict::EditionUncertain(0),
        ),
        (
            "another night with no lengths",
            local(4, 0, false),
            vec![typed("Live", "night-1"), other_night(None)],
            Verdict::EditionUncertain(0),
        ),
        (
            "a track five seconds off is not nearly exact",
            five_seconds_off,
            vec![typed("Live", "night-1")],
            Verdict::EditionUncertain(0),
        ),
        (
            "an estimated length is not a known one",
            one_estimated,
            vec![typed("Live", "night-1")],
            Verdict::EditionUncertain(0),
        ),
        (
            "another night five seconds off",
            local(4, 0, false),
            vec![typed("Live", "night-1"), other_night(Some(5_000))],
            Verdict::Identified(0),
        ),
    ];
    let wrong: Vec<String> = cases
        .into_iter()
        .filter_map(|(name, local, releases, expected)| {
            let got = verdict(&local, &releases);
            (got != expected).then(|| format!("{name}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn named_verdict(local: &LocalAlbum, releases: &[Release], named: &str) -> Verdict {
    let matches: Vec<_> = releases
        .iter()
        .map(|release| match_release(local, release, &HashMap::new()))
        .collect();
    let prefs = EditionPrefs {
        named_group: Some(named),
        ..EditionPrefs::default()
    };
    decide(local, releases, &matches, prefs)
}

/// The files' tags name album G. A tie goes to G; a release of
/// another group is only ever a guess; a live release of G won in a
/// tie stays unconfirmed.
#[test]
fn the_group_the_files_name() {
    let album = |first_ms: u64| {
        let mut album = release("album", "Night Shift", 1);
        album.tracks = (0..10)
            .map(|index| ReleaseTrack {
                id: format!("album-track-{index}"),
                recording_id: format!("album-recording-{index}"),
                title: if index == 0 {
                    "Night Shift".to_owned()
                } else {
                    format!("Album Track {index}")
                },
                position: index + 1,
                absolute_position: index + 1,
                length_ms: Some(if index == 0 { first_ms } else { 200_000 }),
                ..album.tracks[0].clone()
            })
            .collect();
        album
    };
    let single = one_track("single", "Night Shift", "Night Shift", Some("Official"));
    let file = one_file("Night Shift", "Night Shift");
    let mut live = edition("g", "night-1", "Night Shift");
    live.secondary_types = vec!["Live".to_owned()];
    let studio = edition("s", "studio", "Night Shift");
    let cases: Vec<(&str, LocalAlbum, Vec<Release>, &str, Verdict)> = vec![
        (
            "a tie goes to the named group",
            file.clone(),
            vec![album(200_000), single.clone()],
            "album",
            Verdict::Identified(0),
        ),
        (
            "a clearly better release of another group is a guess",
            file.clone(),
            vec![album(290_000), single.clone()],
            "album",
            Verdict::OutsideNamedGroup(1),
        ),
        (
            "so is a lone release of another group",
            file,
            vec![single],
            "album",
            Verdict::OutsideNamedGroup(0),
        ),
        (
            "a live release won in a tie stays unconfirmed",
            local(4, 0, false),
            vec![live, studio],
            "g",
            Verdict::EditionUncertain(0),
        ),
    ];
    let wrong: Vec<String> = cases
        .into_iter()
        .filter_map(|(name, local, releases, named, expected)| {
            let got = named_verdict(&local, &releases, named);
            (got != expected).then(|| format!("{name}: expected {expected:?}, got {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Files naming single S that carry album A's track ids: the release
/// id decides, and the name gate sends them to review when the album
/// title tag follows A.
#[test]
fn a_single_with_the_album_track_ids() {
    let album = edition("ga", "a", "Night Shift");
    let mut single = edition("gs", "s", "Blue Hour");
    single.tracks.truncate(2);
    for (index, track) in single.tracks.iter_mut().enumerate() {
        track.recording_id = format!("recording-{}", index + 1);
        track.title = TITLES[index + 1].to_owned();
    }
    let files = |title: &str| LocalAlbum {
        title: title.to_owned(),
        artist: "The Lanterns".to_owned(),
        tracks: (0..2)
            .map(|index| LocalTrack {
                id: format!("t{index}"),
                title: TITLES[index + 1].to_owned(),
                track_number: index as u32 + 1,
                disc_number: 1,
                duration_secs: Some(200.0),
                duration_measured: true,
                recording_mbid: Some(format!("recording-{}", index + 1)),
                release_mbid: Some("s".to_owned()),
                release_track_mbid: Some(format!("a-track-{}", index + 1)),
                ..LocalTrack::default()
            })
            .collect(),
        ..LocalAlbum::default()
    };
    let releases = [album, single];
    assert_eq!(
        scored(&files("Night Shift"), &releases).0,
        Verdict::Review(ReviewReason::WeakMatch)
    );
    assert_eq!(
        scored(&files("Blue Hour"), &releases).0,
        Verdict::Identified(1)
    );
}

/// "[none]", Picard's and MusicBrainz's catalog number for a release
/// without one, names no release: files saying it do not pick the
/// edition that says it over a closer one.
#[test]
fn a_none_catalog_number_names_no_edition() {
    let mut far = edition("g", "far", "Night Shift");
    far.catalog_numbers = vec!["[none]".to_owned()];
    far.tracks[0].length_ms = Some(230_000);
    let near = edition("g", "near", "Night Shift");
    let mut files = local(4, 0, false);
    files.hints.catalog_number = EditionHints::catalog_key("[none]");
    assert_eq!(scored(&files, &[far, near]).0, Verdict::Identified(1));
}

fn pressing(id: &str, country: &str, count: usize, track_ms: u64) -> Release {
    let mut release = release("group-a", "Night Shift", count.min(TITLES.len()));
    release.id = id.to_owned();
    release.status = Some("Official".to_owned());
    release.country = Some(country.to_owned());
    release.date = Some("2019-05-01".to_owned());
    release.media = vec![ReleaseMedium {
        position: 1,
        format: Some("CD".to_owned()),
        title: None,
        track_count: count as u32,
    }];
    release.tracks = (0..count)
        .map(|index| ReleaseTrack {
            genres: Vec::new(),
            id: format!("{id}-track-{index}"),
            recording_id: format!("recording-{index}"),
            title: TITLES
                .get(index)
                .copied()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Bonus Track {}", index + 1)),
            artists: Vec::new(),
            disc: 1,
            position: index as u32 + 1,
            absolute_position: index as u32 + 1,
            length_ms: Some(track_ms),
            isrcs: Vec::new(),
        })
        .collect();
    release
}

/// Two identical-tracklist regional CD pressings differing by 0.5 s tie
/// on the length grace band and follow saved EditionPreferences (US
/// beats Europe/Canada). A large album with one track past
/// `SAME_MASTER_SECS` and a tiny mean (< 0.05 s) never rounds back down
/// to 0 and still loses to a pressing inside the grace band.
#[test]
fn regional_pressings_within_length_grace_follow_edition_preferences() {
    let europe = pressing("rel-eu", "XE", 4, 200_000);
    let canada = pressing("rel-ca", "CA", 4, 200_100);
    let us = pressing("rel-us", "US", 4, 200_500);
    let files = local(4, 0, false);
    let releases = [europe, canada, us];
    let matches: Vec<_> = releases
        .iter()
        .map(|release| match_release(&files, release, &HashMap::new()))
        .collect();
    let preferences = Preferences::default();
    let verdict = decide(
        &files,
        &releases,
        &matches,
        EditionPrefs {
            preferences: Some(&preferences),
            ..EditionPrefs::default()
        },
    );
    assert_eq!(verdict, Verdict::Identified(2));

    // 65-track album: US has 64 exact tracks + 1 track off by 3.1 s
    // (max_gap > 3.0 s, mean = 3.1 / 65 = 0.0477 s < 0.05 s). Must stay
    // >= 1 and lose to EU whose tracks are all within 0.5 s grace.
    let mut us_outlier = pressing("rel-us-65", "US", 65, 200_000);
    us_outlier.tracks[0].length_ms = Some(203_100);
    let eu_grace = pressing("rel-eu-65", "XE", 65, 200_500);
    let large_files = LocalAlbum {
        title: "Night Shift".to_owned(),
        artist: "The Lanterns".to_owned(),
        tracks: (0..65)
            .map(|index| LocalTrack {
                id: format!("lt{index}"),
                title: TITLES
                    .get(index)
                    .copied()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Bonus Track {}", index + 1)),
                track_number: index as u32 + 1,
                disc_number: 1,
                duration_secs: Some(200.0),
                duration_measured: true,
                ..LocalTrack::default()
            })
            .collect(),
        ..LocalAlbum::default()
    };
    let large_releases = [us_outlier, eu_grace];
    let large_matches: Vec<_> = large_releases
        .iter()
        .map(|release| match_release(&large_files, release, &HashMap::new()))
        .collect();
    assert!(
        length_gap_band(&large_files, &large_releases[0], &large_matches[0]) >= 1,
        "outlier past SAME_MASTER_SECS with mean < 0.05 s must stay >= 1"
    );
    assert_eq!(
        length_gap_band(&large_files, &large_releases[1], &large_matches[1]),
        0
    );
    let large_verdict = decide(
        &large_files,
        &large_releases,
        &large_matches,
        EditionPrefs {
            preferences: Some(&preferences),
            ..EditionPrefs::default()
        },
    );
    assert_eq!(large_verdict, Verdict::Identified(1));
}

/// A 12-track album with 11 exact tracks and 1 track off by 15 s
/// (extended cut/remaster) does not collapse into the grace band and
/// still picks the matching-master pressing over a preferred-country
/// remaster.
#[test]
fn a_single_long_track_does_not_collapse_into_the_length_grace_band() {
    let mut us_remaster = pressing("rel-us-remaster", "US", 12, 200_000);
    us_remaster.tracks[5].length_ms = Some(215_000);
    let eu_original = pressing("rel-eu-original", "XE", 12, 200_000);
    let mut files = LocalAlbum {
        title: "Night Shift".to_owned(),
        artist: "The Lanterns".to_owned(),
        tracks: (0..12)
            .map(|index| LocalTrack {
                id: format!("t{index}"),
                title: TITLES
                    .get(index)
                    .copied()
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Bonus Track {}", index + 1)),
                track_number: index as u32 + 1,
                disc_number: 1,
                duration_secs: Some(200.0),
                duration_measured: true,
                ..LocalTrack::default()
            })
            .collect(),
        ..LocalAlbum::default()
    };
    // Mean gap on US remaster is 15 / 12 = 1.25 s (<= 2.0 s), but track 6
    // is off by 15 s (> 3.0 s SAME_MASTER_SECS), so EU original wins.
    files.tracks[5].duration_secs = Some(200.0);
    let releases = [us_remaster, eu_original];
    let matches: Vec<_> = releases
        .iter()
        .map(|release| match_release(&files, release, &HashMap::new()))
        .collect();
    let preferences = Preferences::default();
    let verdict = decide(
        &files,
        &releases,
        &matches,
        EditionPrefs {
            preferences: Some(&preferences),
            ..EditionPrefs::default()
        },
    );
    assert_eq!(verdict, Verdict::Identified(1));
}

/// A complementary 1-track partial copy prefers its live accepted
/// sibling's edition (same track count or a 16-track Deluxe within the
/// edition cohort, including when track lengths are absent). An
/// overlapping copy (same track or aliased recording), or one with an
/// explicit release id, barcode, contradicting country tag, or > 2.0 s
/// length gap does not defer to the sibling.
#[test]
fn a_complementary_sibling_copy_prefers_its_siblings_edition() {
    let preferences = Preferences::default();
    let us_standard = pressing("rel-us", "US", 13, 200_000);
    let ca_standard = pressing("rel-ca", "CA", 13, 200_000);
    let mut ca_deluxe = pressing("rel-ca-deluxe", "CA", 16, 200_000);
    ca_deluxe.disambiguation = Some("deluxe edition".to_owned());

    let one_track_file = |index: usize, duration: Option<f64>| LocalAlbum {
        title: "Night Shift".to_owned(),
        artist: "The Lanterns".to_owned(),
        tracks: vec![LocalTrack {
            id: format!("f-{index}"),
            title: TITLES[index].to_owned(),
            track_number: index as u32 + 1,
            disc_number: 1,
            duration_secs: duration,
            duration_measured: duration.is_some(),
            recording_mbid: Some(format!("recording-{index}")),
            ..LocalTrack::default()
        }],
        ..LocalAlbum::default()
    };

    let run_decide = |files: &LocalAlbum,
                      releases: &[Release],
                      siblings: &[SiblingCopy],
                      aliases: &HashMap<String, String>| {
        let matches: Vec<_> = releases
            .iter()
            .map(|release| match_release(files, release, aliases))
            .collect();
        let tagged = files.tagged_release();
        decide(
            files,
            releases,
            &matches,
            EditionPrefs {
                tagged: tagged.as_deref(),
                preferences: Some(&preferences),
                sibling_copies: siblings,
                recording_aliases: Some(aliases),
                ..EditionPrefs::default()
            },
        )
    };

    // 1. Disjoint sibling on Canada standard beats US preference.
    let sibling_ca = SiblingCopy {
        release_mbid: "rel-ca".to_owned(),
        held_tracks: HashSet::from(["rel-ca-track-0".to_owned()]),
        held_recordings: HashSet::from(["recording-0".to_owned()]),
    };
    let track2 = one_track_file(1, Some(200.0));
    assert_eq!(
        run_decide(
            &track2,
            &[us_standard.clone(), ca_standard.clone()],
            std::slice::from_ref(&sibling_ca),
            &HashMap::new()
        ),
        Verdict::Identified(1),
        "disjoint partial copy prefers sibling's pressing"
    );

    // 2. Disjoint sibling on 16-track Deluxe (same title + disambiguation,
    // within EDITION_COHORT) still wins over 13-track US standard, even
    // when track lengths are absent.
    let sibling_deluxe = SiblingCopy {
        release_mbid: "rel-ca-deluxe".to_owned(),
        held_tracks: HashSet::from(["rel-ca-deluxe-track-0".to_owned()]),
        held_recordings: HashSet::from(["recording-0".to_owned()]),
    };
    let track2_no_len = one_track_file(1, None);
    let mut ca_deluxe_no_len = ca_deluxe.clone();
    ca_deluxe_no_len.tracks[1].length_ms = None;
    assert_eq!(
        run_decide(
            &track2_no_len,
            &[us_standard.clone(), ca_deluxe_no_len],
            std::slice::from_ref(&sibling_deluxe),
            &HashMap::new()
        ),
        Verdict::Identified(1),
        "disjoint partial copy prefers 16-track deluxe sibling even without lengths"
    );

    // 3. Overlapping copy (same track) does NOT defer to sibling.
    let track1 = one_track_file(0, Some(200.0));
    assert_eq!(
        run_decide(
            &track1,
            &[us_standard.clone(), ca_standard.clone()],
            std::slice::from_ref(&sibling_ca),
            &HashMap::new()
        ),
        Verdict::Identified(0),
        "overlapping track stays with edition preferences"
    );

    // 4. Overlapping via aliased recording does NOT defer to sibling.
    let sibling_aliased = SiblingCopy {
        release_mbid: "rel-ca".to_owned(),
        held_tracks: HashSet::from(["rel-ca-track-99".to_owned()]),
        held_recordings: HashSet::from(["recording-old-1".to_owned()]),
    };
    let aliases = HashMap::from([("recording-old-1".to_owned(), "recording-1".to_owned())]);
    assert_eq!(
        run_decide(
            &track2,
            &[us_standard.clone(), ca_standard.clone()],
            std::slice::from_ref(&sibling_aliased),
            &aliases
        ),
        Verdict::Identified(0),
        "aliased recording overlap blocks sibling preference"
    );

    // 5. Explicit RELEASE_MBID tag beats sibling.
    let mut pinned = track2.clone();
    pinned.tracks[0].release_mbid = Some("rel-us".to_owned());
    assert_eq!(
        run_decide(
            &pinned,
            &[us_standard.clone(), ca_standard.clone()],
            std::slice::from_ref(&sibling_ca),
            &HashMap::new()
        ),
        Verdict::Identified(0),
        "explicit release MBID beats sibling"
    );

    // 6. Explicit BARCODE tag beats sibling.
    let mut us_barcode = us_standard.clone();
    us_barcode.barcode = Some("012345678905".to_owned());
    let mut with_barcode = track2.clone();
    with_barcode.hints.barcode = EditionHints::barcode_key("012345678905");
    assert_eq!(
        run_decide(
            &with_barcode,
            &[us_barcode, ca_standard.clone()],
            std::slice::from_ref(&sibling_ca),
            &HashMap::new()
        ),
        Verdict::Identified(0),
        "explicit barcode beats sibling"
    );

    // 7. Contradicting COUNTRY tag disqualifies sibling.
    let mut with_country = track2.clone();
    with_country.hints.country = Some("US".to_owned());
    assert_eq!(
        run_decide(
            &with_country,
            &[us_standard.clone(), ca_standard.clone()],
            std::slice::from_ref(&sibling_ca),
            &HashMap::new()
        ),
        Verdict::Identified(0),
        "contradicting country hint disqualifies sibling"
    );

    // 8. Track length off by > 2.0 s disqualifies sibling.
    let mut ca_longer = ca_standard.clone();
    ca_longer.tracks[1].length_ms = Some(203_000);
    assert_eq!(
        run_decide(
            &track2,
            &[us_standard.clone(), ca_longer],
            std::slice::from_ref(&sibling_ca),
            &HashMap::new()
        ),
        Verdict::Identified(0),
        "length difference > 2.0 s disqualifies sibling"
    );

    // 9. Contradicting BARCODE disqualifies sibling even when neither
    // candidate matches the file's barcode.
    let mut ca_other_barcode = ca_standard.clone();
    ca_other_barcode.barcode = Some("999999999999".to_owned());
    let mut unmatched_barcode = track2.clone();
    unmatched_barcode.hints.barcode = EditionHints::barcode_key("111111111111");
    assert_eq!(
        run_decide(
            &unmatched_barcode,
            &[us_standard.clone(), ca_other_barcode],
            std::slice::from_ref(&sibling_ca),
            &HashMap::new()
        ),
        Verdict::Identified(0),
        "contradicting barcode disqualifies sibling when neither candidate matches"
    );

    // 10. Contradicting tagged RELEASE_MBID disqualifies sibling even
    // when neither candidate is the tagged release.
    let both = [us_standard, ca_standard];
    let both_matches: Vec<_> = both
        .iter()
        .map(|release| match_release(&track2, release, &HashMap::new()))
        .collect();
    assert_eq!(
        decide(
            &track2,
            &both,
            &both_matches,
            EditionPrefs {
                tagged: Some("rel-other"),
                preferences: Some(&preferences),
                sibling_copies: std::slice::from_ref(&sibling_ca),
                ..EditionPrefs::default()
            },
        ),
        Verdict::Identified(0),
        "contradicting tagged release MBID disqualifies sibling"
    );
}

#[test]
fn edition_preferences_match_release_disambiguation() {
    let mut standard = release("g", "Night Shift", 3);
    standard.id = "r-std".to_owned();
    standard.country = Some("US".to_owned());
    standard.status = Some("Official".to_owned());
    standard.disambiguation = None;
    let mut deluxe = release("g", "Night Shift", 3);
    deluxe.id = "r-dlx".to_owned();
    deluxe.country = Some("US".to_owned());
    deluxe.status = Some("Official".to_owned());
    deluxe.disambiguation = Some("Deluxe Edition".to_owned());

    let local = local(3, 0, false);
    let releases = [deluxe, standard];
    let matches: Vec<_> = releases
        .iter()
        .map(|r| match_release(&local, r, &HashMap::new()))
        .collect();
    let prefs = Preferences::default();
    assert_eq!(
        decide(
            &local,
            &releases,
            &matches,
            EditionPrefs {
                preferences: Some(&prefs),
                ..EditionPrefs::default()
            },
        ),
        Verdict::Identified(1),
        "release.disambiguation should mark deluxe edition for original-album preference"
    );
}
