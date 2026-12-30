use super::pairing::{leading_number, title_fit};
use super::*;

fn hit(user: &str, path: &str, duration: f64, free: bool) -> SearchResult {
    SearchResult {
        username: user.to_owned(),
        filename: path.to_owned(),
        parent_directory: String::new(),
        size: 1,
        extension: "flac".to_owned(),
        bitrate: None,
        bit_depth: Some(16),
        sample_rate: Some(44_100),
        duration: Some(duration),
        has_free_slot: free,
        upload_speed: 1,
        queue_length: 0,
    }
}

fn track(number: i64, title: &str, seconds: f64) -> ExpectedTrack {
    ExpectedTrack {
        track_number: number,
        disc_number: 1,
        duration_seconds: Some(seconds),
        recording_mbid: None,
        title: Some(title.to_owned()),
        release_track_mbid: None,
        isrcs: Vec::new(),
    }
}

/// A whole album leaves extra audio in the recipe behind only when the
/// release is pinned and every one of its tracks paired under its own
/// title: a folder short of a track, or one filling a track with a file
/// named for another song, may hold the real file under a name that did
/// not pair, and a preferred release may land as another edition the
/// extra files make whole. Non-audio sidecars are never enqueued.
#[test]
fn whole_album_leaves_unpaired_audio_only_for_a_fully_paired_pin() {
    let two = [track(1, "Alpha", 200.0), track(2, "Beta", 210.0)];
    let three = [
        track(1, "Alpha", 200.0),
        track(2, "Beta", 210.0),
        track(3, "Gamma", 220.0),
    ];
    let misnamed = [track(1, "Alpha", 200.0), track(2, "Gamma", 210.0)];
    let hits = [
        hit("peer", r"Share\Album\01 Alpha.flac", 200.0, true),
        hit("peer", r"Share\Album\02 Beta.flac", 210.0, true),
        hit("peer", r"Share\Album\03 Bonus Interview.flac", 300.0, true),
        SearchResult {
            extension: "jpg".to_owned(),
            ..hit("peer", r"Share\Album\cover.jpg", 0.0, true)
        },
    ];
    let paired = [r"Share\Album\01 Alpha.flac", r"Share\Album\02 Beta.flac"].as_slice();
    let everything = [
        r"Share\Album\01 Alpha.flac",
        r"Share\Album\02 Beta.flac",
        r"Share\Album\03 Bonus Interview.flac",
    ]
    .as_slice();
    let cases: [(&str, &[ExpectedTrack], EditionMode, &[&str]); 4] = [
        (
            "a pin every track paired",
            &two,
            EditionMode::Pinned,
            paired,
        ),
        (
            "a pin short of a track",
            &three,
            EditionMode::Pinned,
            everything,
        ),
        (
            "a preference every track paired",
            &two,
            EditionMode::AnyOfGroup,
            everything,
        ),
        (
            "a pin with a track filled by another title",
            &misnamed,
            EditionMode::Pinned,
            everything,
        ),
    ];
    let policy = DownloadPolicy::default();
    let no_cooldown = HashSet::new();
    for (case, tracklist, edition_mode, fetched) in cases {
        let request = RankRequest {
            tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        for picks in [
            rank_folders(&hits, request, &policy),
            rank_listing(&hits, request, &policy),
        ] {
            assert_eq!(picks.len(), 1, "{case}");
            let filenames: Vec<_> = picks[0]
                .files
                .iter()
                .map(|file| file.filename.as_str())
                .collect();
            assert_eq!(filenames, fetched, "{case}");
            assert_eq!(picks[0].held, fetched.len(), "{case}");
        }
    }
}

#[test]
fn to_fetch_excludes_sidecars_lrc_log_cue_jpg() {
    let two = [track(1, "Alpha", 200.0), track(2, "Beta", 210.0)];
    let sidecar = |name: &str, ext: &str| SearchResult {
        extension: ext.to_owned(),
        ..hit("peer", name, 0.0, true)
    };
    let hits = [
        hit("peer", r"Share\Album\01 Alpha.flac", 200.0, true),
        hit("peer", r"Share\Album\02 Beta.flac", 210.0, true),
        sidecar(r"Share\Album\01 Alpha.lrc", "lrc"),
        sidecar(r"Share\Album\Album.log", "log"),
        sidecar(r"Share\Album\Album.cue", "cue"),
        sidecar(r"Share\Album\cover.jpg", "jpg"),
        sidecar(r"Share\Album\info.txt", "txt"),
    ];
    let policy = DownloadPolicy::default();
    let no_cooldown = HashSet::new();
    for (label, tracklist) in [("with tracklist", two.as_slice()), ("empty tracklist", &[])] {
        let request = RankRequest {
            tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        for picks in [
            rank_folders(&hits, request, &policy),
            rank_listing(&hits, request, &policy),
        ] {
            assert_eq!(picks.len(), 1, "{label}");
            let filenames: Vec<_> = picks[0]
                .files
                .iter()
                .map(|file| file.filename.as_str())
                .collect();
            assert_eq!(
                filenames,
                [r"Share\Album\01 Alpha.flac", r"Share\Album\02 Beta.flac"],
                "{label}: non-audio sidecars must never be enqueued"
            );
            assert_eq!(picks[0].held, 2, "{label}");
        }
    }
}

/// How `rank_folders` picks: an unlisted format refuses a folder only
/// when it is a track, an album folder beats a lone track and fetches
/// only the wanted file, a peer's separate disc folders join, and a folder
/// holding none of the tracks is never picked. A whole album with a
/// tracklist ranks on the tracks a folder holds, then prefers less extra
/// audio; a request for named tracks ranks on how many of them a folder
/// holds.
#[test]
fn rank_folders_cases() {
    // A format the recipe does not list refuses a folder only when it is
    // the album: a bonus file is left behind, a track never is.
    let tracklist = vec![
        track(1, "Safe From Harm", 331.0),
        track(2, "One Love", 288.0),
    ];
    let flac = |name: &str, seconds: f64| hit("p", &format!("M\\A\\{name}"), seconds, true);
    let other = |name: &str, seconds: f64, extension: &str| SearchResult {
        extension: extension.to_owned(),
        bitrate: Some(320),
        ..flac(name, seconds)
    };
    let album = [
        flac("01 Safe From Harm.flac", 331.0),
        flac("02 One Love.flac", 288.0),
    ];
    let no_cooldown = HashSet::new();
    let request = |tracklist| RankRequest {
        tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Massive Attack",
        album_title: "Blue Lines",
        edition_mode: EditionMode::Pinned,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let policy = DownloadPolicy::default();

    for stray in [
        other("Bonus Interview.ogg", 90.0, "ogg"),
        other("Video Edit.mp4", 90.0, "mp4"),
    ] {
        let mut hits = album.to_vec();
        hits.push(stray);
        let picks = rank_folders(&hits, request(&tracklist), &policy);
        assert_eq!(picks.len(), 1, "unlisted bonus: the album is taken");
        assert_eq!(picks[0].files.len(), 2, "unlisted bonus: without the stray");
    }

    let half = [
        flac("01 Safe From Harm.flac", 331.0),
        other("02 One Love.ogg", 288.0, "ogg"),
    ];
    assert!(
        rank_folders(&half, request(&tracklist), &policy).is_empty(),
        "unlisted track: the folder is refused"
    );
    let listed = rank_listing(&half, request(&tracklist), &policy);
    assert!(
        listed[0].out_of_band,
        "unlisted track: a person may still take it"
    );

    let mut unknown = album.to_vec();
    unknown.push(other("Bonus Interview.ogg", 90.0, "ogg"));
    assert!(
        rank_folders(&unknown, request(&[]), &policy).is_empty(),
        "with no tracklist nothing says it is a stray"
    );

    // A folder that holds none of the tracks is listed for a person to
    // pick, but an automatic pick never takes it.
    let stranger = hit("stranger", "M\\Other\\Unrelated Song.flac", 500.0, true);
    let mut hits = album.to_vec();
    hits.push(stranger.clone());
    let listing = rank_listing(&hits, request(&tracklist), &policy);
    assert!(
        listing[1].holds_nothing() && !listing[0].holds_nothing(),
        "a folder with no track is listed last"
    );
    let picks = rank_folders(&hits, request(&tracklist), &policy);
    assert_eq!(picks.len(), 1, "never taken automatically");
    assert_eq!(picks[0].username, "p");
    assert!(
        rank_folders(&[stranger], request(&tracklist), &policy).is_empty(),
        "nothing else to take"
    );

    // An album folder beats a lone track, and only the wanted file is
    // fetched from it.
    let tracklist = vec![
        track(1, "Safe From Harm", 331.0),
        track(2, "One Love", 288.0),
        track(3, "Blue Lines", 261.0),
        track(4, "Be Thankful", 249.0),
    ];
    let hits = vec![
        hit(
            "lone",
            "Singles\\Massive Attack - One Love.flac",
            288.0,
            true,
        ),
        hit(
            "album",
            "Music\\Blue Lines\\01 Safe From Harm.flac",
            331.0,
            false,
        ),
        hit("album", "Music\\Blue Lines\\02 One Love.flac", 289.0, false),
        hit(
            "album",
            "Music\\Blue Lines\\03 Blue Lines.flac",
            261.0,
            false,
        ),
        hit(
            "album",
            "Music\\Blue Lines\\04 Be Thankful.flac",
            249.0,
            false,
        ),
        // A wrong-length "02" never pairs with track 2.
        hit("short", "x\\Blue Lines\\02 One Love.flac", 120.0, true),
    ];
    let wanted = [TrackPosition { disc: 1, track: 2 }];
    let picks = rank_folders(
        &hits,
        RankRequest {
            tracklist: &tracklist,
            wanted: &wanted,
            single_track: true,
            artist_name: "Massive Attack",
            album_title: "Blue Lines",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        },
        &DownloadPolicy::default(),
    );
    let users: Vec<&str> = picks.iter().map(|pick| pick.username.as_str()).collect();
    assert_eq!(users, ["album", "lone"], "lone track");
    assert!(!picks[0].lone_track && picks[1].lone_track, "lone track");
    assert_eq!(picks[0].coverage, 4, "lone track");
    let names: Vec<&str> = picks[0].files.iter().map(|f| f.filename.as_str()).collect();
    assert_eq!(
        names,
        ["Music\\Blue Lines\\02 One Love.flac"],
        "lone track: only the wanted file"
    );

    // A peer's separate disc folders join into one album.
    let mut tracklist = vec![track(1, "Alpha", 200.0), track(2, "Beta", 210.0)];
    let mut second = vec![track(1, "Gamma", 220.0), track(2, "Delta", 230.0)];
    for track in &mut second {
        track.disc_number = 2;
    }
    tracklist.extend(second);
    let hits = vec![
        hit("p", "m\\Album (Disc 1)\\01 Alpha.flac", 200.0, true),
        hit("p", "m\\Album (Disc 1)\\02 Beta.flac", 210.0, true),
        hit("p", "m\\Album (Disc 2)\\01 Gamma.flac", 220.0, true),
        hit("p", "m\\Album (Disc 2)\\02 Delta.flac", 230.0, true),
        hit("q", "x\\Album\\01 Alpha.flac", 200.0, true),
        hit("q", "x\\Album\\02 Beta.flac", 210.0, true),
        hit("q", "x\\Album\\03 Gamma.flac", 220.0, true),
    ];
    let picks = rank_folders(
        &hits,
        RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        },
        &DownloadPolicy::default(),
    );
    assert_eq!(picks[0].username, "p", "disc folders");
    assert_eq!(picks[0].coverage, 4, "disc folders: both discs count");
    assert_eq!(
        picks[0].files.len(),
        4,
        "disc folders: every disc is fetched"
    );

    // A whole album ranks on the tracks a folder holds, then prefers less
    // extra audio. The single's folder and the album folder both hold
    // the one track, and both peers have the same upload slot.
    let tracklist = vec![track(1, "One Love", 200.0)];
    let mut hits = vec![hit("single", "M\\Single\\01 One Love.flac", 200.0, false)];
    hits.push(hit("album", "M\\Album\\05 One Love.flac", 200.0, false));
    for number in (1..=12).filter(|number| *number != 5) {
        hits.push(hit(
            "album",
            &format!("M\\Album\\{number:02} Bonus.flac"),
            45.0,
            false,
        ));
    }
    let picks = rank_folders(
        &hits,
        RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        },
        &DownloadPolicy::default(),
    );
    assert_eq!(picks.len(), 2, "whole album: both folders are candidates");
    assert_eq!(
        picks[0].username, "single",
        "whole album: less extra audio, at equal tracks"
    );
    assert!(picks.iter().all(|pick| pick.files.len() == 1));

    // A request for named tracks still ranks on how many of them a folder
    // holds, ahead of a free upload slot.
    let tracklist = vec![
        track(1, "One", 200.0),
        track(2, "Two", 210.0),
        track(3, "Three", 220.0),
        track(4, "Four", 230.0),
    ];
    let wanted = [
        TrackPosition { disc: 1, track: 2 },
        TrackPosition { disc: 1, track: 3 },
    ];
    let hits = vec![
        hit("more", "M\\More\\01 One.flac", 200.0, false),
        hit("more", "M\\More\\02 Two.flac", 210.0, false),
        hit("more", "M\\More\\03 Three.flac", 220.0, false),
        hit("fewer", "M\\Fewer\\01 One.flac", 200.0, true),
        hit("fewer", "M\\Fewer\\02 Two.flac", 210.0, true),
        hit("fewer", "M\\Fewer\\04 Four.flac", 230.0, true),
    ];
    let picks = rank_folders(
        &hits,
        RankRequest {
            tracklist: &tracklist,
            wanted: &wanted,
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        },
        &DownloadPolicy::default(),
    );
    assert_eq!(picks[0].username, "more", "get missing tracks: more held");
    assert_eq!(picks[0].held, 2, "get missing tracks: both wanted tracks");
}

/// A file named for another song pairs only when nothing better does:
/// a title at a shifted number wins over number and length alone. A
/// folder whose names fill tracks under other titles still ranks and can
/// be picked, but after every folder holding as much whose names agree.
/// When no name agrees, the folder is the album only if it holds nearly
/// every track and little else: another album, whose numbers and lengths
/// always fit some track, holds nothing.
#[test]
fn title_conflicts_pair_last_and_rank_after_clean_folders() {
    let titles = [
        "Northern Lights",
        "Blue Sky",
        "Harbour",
        "Long Road",
        "Candle",
        "Glass",
        "Morning",
        "Home",
    ];
    let tracklist: Vec<ExpectedTrack> = (1..)
        .zip(titles)
        .map(|(number, title)| track(number, title, 207.0 + 3.0 * number as f64))
        .collect();
    let mut hits = vec![
        hit(
            "a-conflict",
            "Music\\Album\\01 Paper Boats.flac",
            210.0,
            true,
        ),
        hit("a-conflict", "Music\\Album\\02 Blue Sky.flac", 213.0, true),
        hit("generic", "Music\\Album\\01 Track 1.flac", 210.0, true),
        hit("generic", "Music\\Album\\02.flac", 213.0, true),
        hit(
            "shifted",
            "Music\\Album\\02 Northern Lights.flac",
            210.0,
            true,
        ),
        hit("shifted", "Music\\Album\\03 Blue Sky.flac", 213.0, true),
        hit("stranger", "Music\\Other\\01 Paper Boats.flac", 210.0, true),
        hit("stranger", "Music\\Other\\02 Tin Roof.flac", 420.0, true),
    ];
    // All but the last track.
    let translated = [
        "Nordlys",
        "Himmel",
        "Havn",
        "Landevei",
        "Stearinlys",
        "Rute",
        "Gryning",
    ];
    for (track, title) in tracklist.iter().zip(translated) {
        hits.push(hit(
            "translated",
            &format!("Music\\Album\\{:02} {title}.flac", track.track_number),
            track.duration_seconds.expect("a length"),
            true,
        ));
    }
    let no_cooldown = HashSet::new();
    let request = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Artist",
        album_title: "Album",
        edition_mode: EditionMode::Pinned,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let picks = rank_folders(&hits, request, &DownloadPolicy::default());
    let order: Vec<_> = picks
        .iter()
        .map(|pick| {
            (
                pick.username.as_str(),
                pick.coverage,
                pick.title_conflicts.len(),
            )
        })
        .collect();
    assert_eq!(
        order,
        [
            ("translated", 7, 7),
            ("generic", 2, 0),
            ("shifted", 2, 0),
            ("a-conflict", 2, 1)
        ]
    );
    let conflict = &picks[3].title_conflicts[0];
    assert_eq!(
        (conflict.file.as_str(), conflict.title.as_str()),
        ("01 Paper Boats.flac", "Northern Lights")
    );

    // On a one-track release, a file named for another song never counts
    // toward it, whether it sits alone or inside another album.
    let single = RankRequest {
        tracklist: &tracklist[..1],
        ..request
    };
    let holding =
        |hits: &[SearchResult]| rank_folders(hits, single, &DownloadPolicy::default()).len();
    let mut shared = vec![hit("p", "Music\\Other\\01 Nordlys.flac", 210.0, true)];
    assert_eq!(holding(&shared), 0, "a lone file under another title");
    for number in 2..=9 {
        let name = format!("Music\\Other\\{number:02} Song {number}.flac");
        shared.push(hit("p", &name, 210.0, true));
    }
    assert_eq!(holding(&shared), 0, "the first song of another album");
}

#[test]
fn names_and_disc_folders_read() {
    assert_eq!(
        folder_of("a\\Album\\CD2\\01.flac"),
        ("a\\Album".to_owned(), Some(2))
    );
    assert_eq!(
        leading_number("1-03 Title", true, ""),
        (Some(1), Some(3), " Title")
    );
    assert_eq!(leading_number("203 Title", true, "").0, Some(2));
    assert_eq!(leading_number("10cc - Song", false, "").1, None);
    assert_eq!(leading_number("1999 Mix", false, "").1, None);
    assert_eq!(folder_of("a\\Album\\[CD2]\\01.flac").1, Some(2));
    assert_eq!(folder_of("a\\Album\\Disc One\\01.flac").0, "a\\Album");
    assert_eq!(
        folder_of("a\\Album (Disc 2)\\01.flac"),
        ("a\\Album (Disc 2)".to_owned(), Some(2))
    );
    assert_eq!(folder_of("a\\Album CD 3\\01.flac").1, Some(3));
    assert_eq!(folder_of("a\\Abcd 2\\01.flac").1, None);
}

#[test]
fn rumours_24bit_flac_with_one_soft_fadeout_drift_beats_mp3_and_stays_recommended() {
    use crate::search_jobs::candidates::{Candidate, CandidateTier};

    let mut tracklist: Vec<ExpectedTrack> = (1..=10)
        .map(|n| track(n, &format!("Track {n}"), 210.0))
        .collect();
    tracklist.push(track(11, "Gold Dust Woman", 301.0));

    let mut hits: Vec<SearchResult> = Vec::new();
    for n in 1..=11 {
        let title = if n == 11 {
            "Gold Dust Woman".to_owned()
        } else {
            format!("Track {n}")
        };
        let flac_dur = if n == 11 { 312.0 } else { 210.0 };
        let mp3_dur = if n == 11 { 301.0 } else { 210.0 };
        hits.push(SearchResult {
            bit_depth: Some(24),
            sample_rate: Some(96_000),
            ..hit(
                "hi-res",
                &format!("Music\\Rumours 24bit\\{n:02} {title}.flac"),
                flac_dur,
                true,
            )
        });
        hits.push(SearchResult {
            extension: "mp3".to_owned(),
            bitrate: Some(192),
            bit_depth: None,
            sample_rate: Some(44_100),
            ..hit(
                "lossy",
                &format!("Music\\Rumours MP3\\{n:02} {title}.mp3"),
                mp3_dur,
                true,
            )
        });
    }

    let no_cooldown = HashSet::new();
    let request = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Fleetwood Mac",
        album_title: "Rumours",
        edition_mode: EditionMode::AnyOfGroup,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let picks = rank_listing(&hits, request, &DownloadPolicy::default());
    assert_eq!(picks.len(), 2);
    assert_eq!(
        picks[0].username, "hi-res",
        "24-bit FLAC with one +11s fade-out drift must beat 192k MP3"
    );
    assert_eq!(picks[0].duration_misses, 0);
    assert_eq!(picks[0].soft_duration_drifts, 1);
    let candidate = Candidate::from_folder(picks[0].clone());
    assert_eq!(candidate.view.tier, CandidateTier::Recommended);
    assert_eq!(
        candidate.view.note.code,
        crate::search_jobs::candidates::CandidateNoteCode::MinorLengthDrift
    );
}

#[test]
fn missing_peer_or_mb_duration_is_not_a_duration_miss() {
    use crate::search_jobs::candidates::{Candidate, CandidateTier};

    let tracklist = vec![
        ExpectedTrack {
            duration_seconds: None,
            ..track(1, "Alpha", 200.0)
        },
        track(2, "Beta", 210.0),
    ];
    let hits = vec![
        hit("peer", "Music\\Album\\01 Alpha.flac", 200.0, true),
        SearchResult {
            duration: None,
            ..hit("peer", "Music\\Album\\02 Beta.flac", 210.0, true)
        },
    ];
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
    let picks = rank_listing(&hits, request, &DownloadPolicy::default());
    assert_eq!(picks.len(), 1);
    assert_eq!(
        picks[0].duration_misses, 0,
        "missing peer or MB duration must never count as a duration miss"
    );
    let candidate = Candidate::from_folder(picks[0].clone());
    assert_eq!(candidate.view.tier, CandidateTier::Recommended);
}

#[test]
fn single_search_prefers_standalone_folder_and_falls_back_to_parent_album_track_only_paired() {
    use crate::search_jobs::candidates::{Candidate, CandidateTier};

    let tracklist = vec![track(1, "Pray", 195.0)];
    let no_cooldown = HashSet::new();
    let request = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Vana",
        album_title: "Pray",
        edition_mode: EditionMode::AnyOfGroup,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let policy = DownloadPolicy::default();

    // Part 1: Standalone single folder ranks ahead of a single-hit parent album folder
    // (even when the parent peer has a free slot and higher quality/speed) and a full
    // 12-track parent album folder.
    let mut parent_single_hit = hit(
        "parent-1hit",
        r"Share\Vana - Bleeding Heart (2026)\03 Pray.flac",
        195.0,
        true,
    );
    parent_single_hit.bit_depth = Some(24);
    parent_single_hit.sample_rate = Some(96_000);
    let standalone = hit(
        "standalone",
        r"Share\Vana - Pray (2025) [FLAC]\01 - Pray.flac",
        195.0,
        false,
    );
    let singles_dir = hit("singles-dir", r"Share\Vana\Singles\Pray.flac", 195.0, false);
    let middle = hit("middle", r"Share\Vana\01 - Pray.flac", 195.0, false);
    let mut parent_full = vec![hit(
        "parent-full",
        r"Share\Bleeding Heart (2026)\03 Pray.flac",
        195.0,
        true,
    )];
    for n in (1..=12).filter(|&n| n != 3) {
        parent_full.push(hit(
            "parent-full",
            &format!(r"Share\Bleeding Heart (2026)\{n:02} Other Track {n}.flac"),
            210.0,
            true,
        ));
    }

    let mut all_hits = vec![
        parent_single_hit.clone(),
        standalone.clone(),
        singles_dir.clone(),
        middle.clone(),
    ];
    all_hits.extend(parent_full.clone());

    let picks = rank_folders(&all_hits, request, &policy);
    assert_eq!(picks.len(), 5);
    assert_eq!(
        picks[0].single_folder_fit, 0,
        "standalone single folder must get tier 0"
    );
    assert!(
        matches!(picks[0].username.as_str(), "standalone" | "singles-dir")
            && matches!(picks[1].username.as_str(), "standalone" | "singles-dir"),
        "tier 0 folders must rank ahead of tier 1 and tier 2: {:?}",
        picks
            .iter()
            .map(|p| (&p.username, p.single_folder_fit))
            .collect::<Vec<_>>()
    );
    assert_eq!(picks[2].username, "middle");
    assert_eq!(picks[2].single_folder_fit, 1);
    assert_eq!(picks[3].single_folder_fit, 2);
    assert_eq!(picks[4].single_folder_fit, 2);

    // Part 2: When ONLY the 12-track parent album folder exists, it ranks #1,
    // enqueues ONLY `03 Pray.flac` (`files.len() == 1`), preserves all 12 hits in
    // `folder_hits` (so `fit_other_edition` is never starved), and scores Recommended.
    let fallback_picks = rank_folders(&parent_full, request, &policy);
    assert_eq!(fallback_picks.len(), 1);
    let pick = &fallback_picks[0];
    assert_eq!(pick.username, "parent-full");
    assert_eq!(pick.single_folder_fit, 2);
    assert_eq!(
        pick.files.len(),
        1,
        "1-track single must only enqueue the paired track in AnyOfGroup mode"
    );
    assert_eq!(
        pick.files[0].filename,
        r"Share\Bleeding Heart (2026)\03 Pray.flac"
    );
    assert_eq!(
        pick.folder_hits.len(),
        12,
        "folder_hits must retain all 12 raw hits for fit_other_edition"
    );
    let candidate = Candidate::from_folder(pick.clone());
    assert_eq!(
        candidate.view.tier,
        CandidateTier::Recommended,
        "parent-album fallback must still score Recommended"
    );

    // Part 3: Year-only / all-noise album title ("1989") still gets tier 0
    // for a matching standalone single folder.
    let year_tracklist = vec![track(1, "Style", 210.0)];
    let year_request = RankRequest {
        tracklist: &year_tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Artist",
        album_title: "1989",
        edition_mode: EditionMode::AnyOfGroup,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let year_hits = vec![
        hit(
            "standalone-year",
            r"Share\Artist - 1989 [FLAC]\01 - Style.flac",
            210.0,
            false,
        ),
        hit(
            "parent-year",
            r"Share\Artist - Other Album (2024)\04 - Style.flac",
            210.0,
            true,
        ),
    ];
    let year_picks = rank_folders(&year_hits, year_request, &policy);
    assert_eq!(year_picks.len(), 2);
    assert_eq!(year_picks[0].username, "standalone-year");
    assert_eq!(year_picks[0].single_folder_fit, 0);
    assert_eq!(year_picks[1].single_folder_fit, 2);

    // Part 4: One-track single song-title and mix/version checks.
    let single_pos = [TrackPosition { disc: 1, track: 1 }];
    let cases: &[(&str, &str, &str, &str, &str, bool, bool)] = &[
        // (label, artist, album, track_title, path, single_track, expect_accepted)
        (
            "unrelated song on 1-track single",
            "Vana",
            "Low Tide",
            "Low Tide",
            r"Share\Vana - Low Tide\01 Other Song.flac",
            false,
            false,
        ),
        (
            "unrelated song when album adds (Single)",
            "Vana",
            "Low Tide (Single)",
            "Low Tide",
            r"Share\Vana - Low Tide\01 Other Song.flac",
            false,
            false,
        ),
        (
            "unrelated song on single_track request",
            "Vana",
            "Low Tide",
            "Low Tide",
            r"Share\Vana - Low Tide\01 Other Song.flac",
            true,
            false,
        ),
        (
            "numbered-only file still accepted",
            "Vana",
            "Low Tide",
            "Low Tide",
            r"Share\Vana - Low Tide\01.flac",
            false,
            true,
        ),
        (
            "artist_underscore loose filename still accepted",
            "Vana",
            "Low Tide",
            "Low Tide",
            r"Share\Vana - Low Tide\01 Vana_Low Tide.flac",
            false,
            true,
        ),
        (
            "missing remix rejected",
            "Vana",
            "Low Tide (Night remix)",
            "Low Tide (Night remix)",
            r"Share\Vana - Low Tide\01 Low Tide.flac",
            false,
            false,
        ),
        (
            "different remix rejected",
            "Vana",
            "Low Tide (Night remix)",
            "Low Tide (Night remix)",
            r"Share\Vana - Low Tide\01 Low Tide (Other remix).flac",
            false,
            false,
        ),
        (
            "missing mix rejected",
            "Vana",
            "Low Tide (Dawn mix)",
            "Low Tide (Dawn mix)",
            r"Share\Vana - Low Tide\01 Low Tide.flac",
            false,
            false,
        ),
        (
            "different mix rejected",
            "Vana",
            "Low Tide (Dawn mix)",
            "Low Tide (Dawn mix)",
            r"Share\Vana - Low Tide\01 Low Tide (Other mix).flac",
            false,
            false,
        ),
        (
            "remix rejected for plain studio single",
            "Vana",
            "Low Tide",
            "Low Tide",
            r"Share\Vana - Low Tide\01 Low Tide (Night remix).flac",
            false,
            false,
        ),
        (
            "named mix rejected for plain studio single",
            "Vana",
            "Low Tide",
            "Low Tide",
            r"Share\Vana - Low Tide\01 Low Tide (Dawn mix).flac",
            false,
            false,
        ),
        (
            "valid remix with (Explicit) accepted",
            "Vana",
            "Low Tide (Night remix)",
            "Low Tide (Night remix)",
            r"Share\Vana - Low Tide\01 Low Tide (Night Remix) (Explicit).flac",
            false,
            true,
        ),
        (
            "valid remix with [2025] accepted",
            "Vana",
            "Low Tide (Night remix)",
            "Low Tide (Night remix)",
            r"Share\Vana - Low Tide\01 Low Tide (Night Remix) [2025].flac",
            false,
            true,
        ),
        (
            "valid remix with [FLAC] accepted",
            "Vana",
            "Low Tide (Night remix)",
            "Low Tide (Night remix)",
            r"Share\Vana - Low Tide\01 Low Tide (Night Remix) [FLAC].flac",
            false,
            true,
        ),
        (
            "valid remix with (feat. Guest) accepted",
            "Vana",
            "Low Tide (Night remix)",
            "Low Tide (Night remix)",
            r"Share\Vana - Low Tide\01 Low Tide (Night Remix) (feat. Guest).flac",
            false,
            true,
        ),
        (
            "valid remix with artist prefix and brackets accepted",
            "Vana",
            "Low Tide (Night remix)",
            "Low Tide (Night remix)",
            r"Share\Vana - Low Tide\01 Vana - Low Tide [Night Remix].flac",
            false,
            true,
        ),
        (
            "valid mix with dash separator accepted",
            "Vana",
            "Low Tide (Dawn mix)",
            "Low Tide (Dawn mix)",
            r"Share\Vana - Low Tide\01 Low Tide - Dawn Mix.flac",
            false,
            true,
        ),
        (
            "base title containing mix accepted",
            "Vana",
            "Mix Tape",
            "Mix Tape",
            r"Share\Vana - Mix Tape\01 Mix Tape (2015 Remaster).flac",
            false,
            true,
        ),
        (
            "artist name containing version word accepted",
            "Live",
            "Lightning Crashes",
            "Lightning Crashes",
            r"Share\Live - Lightning Crashes\01 Live - Lightning Crashes.flac",
            false,
            true,
        ),
        (
            "original mix target accepts plain filename",
            "Vana",
            "Low Tide (Original Mix)",
            "Low Tide (Original Mix)",
            r"Share\Vana - Low Tide\01 Low Tide.flac",
            false,
            true,
        ),
        (
            "original mix target rejects different named mix",
            "Vana",
            "Low Tide (Original Mix)",
            "Low Tide (Original Mix)",
            r"Share\Vana - Low Tide\01 Low Tide (Club Mix).flac",
            false,
            false,
        ),
    ];
    for &(label, artist, album, track_title, path, single_track, expect_accepted) in cases {
        let one = [track(1, track_title, 195.0)];
        let candidate_hits = [hit("peer", path, 195.0, true)];
        for edition_mode in [EditionMode::Pinned, EditionMode::AnyOfGroup] {
            let req = RankRequest {
                tracklist: &one,
                wanted: if single_track { &single_pos } else { &[] },
                single_track,
                artist_name: artist,
                album_title: album,
                edition_mode,
                cooled_down_peers: &no_cooldown,
                held_tier: None,
            };
            let picks = rank_folders(&candidate_hits, req, &policy);
            assert_eq!(
                picks.len(),
                usize::from(expect_accepted),
                "{label} ({edition_mode:?})"
            );
        }
    }
}

#[test]
fn folder_edition_markers_hard_vs_soft_and_miss_reason() {
    use crate::reason::Reason;
    use crate::search_jobs::candidates::{Candidate, CandidateNoteCode, CandidateTier};
    use crate::target::soulseek::{SoulseekMiss, miss};

    let tracklist = vec![track(1, "Dreams", 254.0), track(2, "The Chain", 268.0)];
    let no_cooldown = HashSet::new();
    let request = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Fleetwood Mac",
        album_title: "Rumours",
        edition_mode: EditionMode::AnyOfGroup,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let policy = DownloadPolicy::default();

    let live_hits = vec![
        hit(
            "live-peer",
            r"Music\Rumours (Live 1977)\01 Dreams.flac",
            254.0,
            true,
        ),
        hit(
            "live-peer",
            r"Music\Rumours (Live 1977)\02 The Chain.flac",
            268.0,
            true,
        ),
        hit(
            "karaoke-peer",
            r"Music\Rumours (Karaoke)\01 Dreams.flac",
            254.0,
            true,
        ),
        hit(
            "karaoke-peer",
            r"Music\Rumours (Karaoke)\02 The Chain.flac",
            268.0,
            true,
        ),
    ];
    // Hard-marked folders are excluded from automatic picks.
    assert!(rank_folders(&live_hits, request, &policy).is_empty());
    // Manual listing keeps them, demoted to Possible with TitleUnclear.
    let listed = rank_listing(&live_hits, request, &policy);
    assert_eq!(listed.len(), 2);
    for pick in &listed {
        assert!(matches!(
            pick.edition_marker,
            Some(EditionMarkerSeverity::Hard(_))
        ));
        let candidate = Candidate::from_folder(pick.clone());
        assert_eq!(candidate.view.tier, CandidateTier::Possible);
        assert_eq!(candidate.view.note.code, CandidateNoteCode::TitleUnclear);
        assert!(
            candidate
                .view
                .note
                .text
                .starts_with("Folder name looks like a "),
            "{}",
            candidate.view.note.text
        );
    }
    // When only Hard-marked folders exist, miss() keeps Reason::NoSource (not NothingAllowed).
    let SoulseekMiss::Nothing { reason, .. } =
        miss(&live_hits, request, &policy, Reason::NoSource, "none")
    else {
        panic!("expected miss");
    };
    assert_eq!(reason, Reason::NoSource);

    // Soft markers stay usable in rank_folders, ranked strictly below unmarked folders.
    // Ancestor-only "Discography" is NOT flagged.
    let mixed = vec![
        hit(
            "soft-definitive",
            r"Music\Rumours (Definitive Edition)\01 Dreams.flac",
            254.0,
            true,
        ),
        hit(
            "soft-definitive",
            r"Music\Rumours (Definitive Edition)\02 The Chain.flac",
            268.0,
            true,
        ),
        hit(
            "soft-demos",
            r"Music\Rumours (Bonus Demos)\01 Dreams.flac",
            254.0,
            true,
        ),
        hit(
            "soft-demos",
            r"Music\Rumours (Bonus Demos)\02 The Chain.flac",
            268.0,
            true,
        ),
        hit(
            "clean-ancestor",
            r"Music\Fleetwood Mac\Discography\Rumours\01 Dreams.flac",
            254.0,
            false,
        ),
        hit(
            "clean-ancestor",
            r"Music\Fleetwood Mac\Discography\Rumours\02 The Chain.flac",
            268.0,
            false,
        ),
    ];
    let picks = rank_folders(&mixed, request, &policy);
    assert_eq!(picks.len(), 3);
    assert_eq!(picks[0].username, "clean-ancestor");
    assert_eq!(picks[0].edition_marker, None);
    assert!(matches!(
        picks[1].edition_marker,
        Some(EditionMarkerSeverity::Soft(_))
    ));
    assert!(matches!(
        picks[2].edition_marker,
        Some(EditionMarkerSeverity::Soft(_))
    ));
    // Soft-marked complete folder keeps Recommended in manual listing.
    let soft_candidate = Candidate::from_folder(picks[1].clone());
    assert_eq!(soft_candidate.view.tier, CandidateTier::Recommended);

    // Legitimate live album ("Live at Leeds") is never flagged, including through fit_edition.
    let live_album_tracks = vec![
        track(1, "Young Man Blues", 285.0),
        track(2, "My Generation", 865.0),
    ];
    let live_album_hits = vec![
        hit(
            "who-peer",
            r"Music\The Who - Live at Leeds (1970)\01 Young Man Blues.flac",
            285.0,
            true,
        ),
        hit(
            "who-peer",
            r"Music\The Who - Live at Leeds (1970)\02 My Generation.flac",
            865.0,
            true,
        ),
    ];
    let live_req = RankRequest {
        tracklist: &live_album_tracks,
        wanted: &[],
        single_track: false,
        artist_name: "The Who",
        album_title: "Live at Leeds",
        edition_mode: EditionMode::AnyOfGroup,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let mut live_picks = rank_folders(&live_album_hits, live_req, &policy);
    assert_eq!(live_picks.len(), 1);
    assert_eq!(live_picks[0].edition_marker, None);
    let mut pick = live_picks.remove(0);
    pick.total = 3;
    let mut cand =
        Candidate::from_listed_folder(pick, &policy, "The Who", "Live at Leeds", false, None);
    assert!(
        cand.fit_edition(&live_album_tracks, EditionMode::AnyOfGroup)
            .is_some(),
        "Live at Leeds must fit through ListedFolder::fit_edition without false Hard flag"
    );
    assert_eq!(cand.view.tier, CandidateTier::Recommended);
}

#[test]
fn filters_sample_zero_byte_and_locked_files_including_to_fetch() {
    use super::super::models::SlskdUserSearchResponse;
    use super::super::repository::parse_search_responses;

    // parse_search_responses drops is_locked and size <= 0.
    let resp: SlskdUserSearchResponse = serde_json::from_value(serde_json::json!({
        "username": "peer",
        "hasFreeUploadSlot": true,
        "uploadSpeed": 200_000,
        "queueLength": 0,
        "files": [
            {"filename": "Music\\Album\\01 Sampler.flac", "size": 10_000, "bitDepth": 16, "sampleRate": 44100, "length": 200.0},
            {"filename": "Music\\Album\\02 Locked.flac", "size": 10_000, "isLocked": true, "bitDepth": 16, "sampleRate": 44100, "length": 210.0},
            {"filename": "Music\\Album\\03 Zero.flac", "size": 0, "bitDepth": 16, "sampleRate": 44100, "length": 210.0},
            {"filename": "Music\\Album\\00-sample.flac", "size": 5_000, "bitDepth": 16, "sampleRate": 44100, "length": 30.0},
        ]
    }))
    .expect("decodes");
    let parsed = parse_search_responses(&[resp]);
    let parsed_names: Vec<&str> = parsed.iter().map(|h| h.filename.as_str()).collect();
    assert_eq!(
        parsed_names,
        [
            r"Music\Album\01 Sampler.flac",
            r"Music\Album\00-sample.flac"
        ]
    );

    // Direct 0-byte and sample hits are excluded from BOTH audio and to_fetch
    // (including in AnyOfGroup mode where !only_paired); "01 Sampler.flac" is kept.
    let mut hits = parsed;
    hits.push(SearchResult {
        size: 0,
        ..hit("peer", r"Music\Album\04 Empty.flac", 180.0, true)
    });
    let tracklist = vec![track(1, "Sampler", 200.0), track(2, "Missing", 210.0)];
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
    let picks = rank_folders(&hits, request, &DownloadPolicy::default());
    assert_eq!(picks.len(), 1);
    let fetched: Vec<&str> = picks[0].files.iter().map(|f| f.filename.as_str()).collect();
    assert_eq!(fetched, [r"Music\Album\01 Sampler.flac"]);
    assert_eq!(picks[0].held, 1);
    assert_eq!(picks[0].folder_audio_count, 1);
}

#[test]
fn title_fit_short_titles_ampersand_artist_prefix_and_mutual_parens() {
    let check = |path: &str, title: &str, artist: &str, album: &str| -> TitleFit {
        let h = hit("p", path, 200.0, true);
        let facts = FileFacts::read(&h, false, artist);
        title_fit(&facts, Some(title), artist, album)
    };
    // Artist prefix + short title "Go".
    assert_eq!(
        check(
            r"Share\Rumours\01 - Fleetwood Mac - Go.flac",
            "Go",
            "Fleetwood Mac",
            "Rumours",
        ),
        TitleFit::Strong
    );
    // Short title "One" with parenthetical suffix vs "Someone" vs unbracketed remastered.
    assert_eq!(
        check(
            r"Share\Album\02 One (2015 Remaster).flac",
            "One",
            "Artist",
            "Album"
        ),
        TitleFit::Strong
    );
    assert_eq!(
        check(r"Share\Album\03 Someone.flac", "One", "Artist", "Album"),
        TitleFit::Conflict
    );
    assert_eq!(
        check(
            r"Share\Album\02 One Remastered.flac",
            "One",
            "Artist",
            "Album"
        ),
        TitleFit::Loose
    );
    // Ampersand normalization on both sides.
    assert_eq!(
        check(
            r"Share\Album\01 Rock & Roll.flac",
            "Rock and Roll",
            "Led Zeppelin",
            "IV",
        ),
        TitleFit::Strong
    );
    // Mutual parenthetical suffixes with agreeing versions.
    assert_eq!(
        check(
            r"Share\Album\01 Song (feat. X).flac",
            "Song (2015 Remaster)",
            "Artist",
            "Album",
        ),
        TitleFit::Strong
    );
    // Live track on Live at Leeds passes versions_agree.
    assert_eq!(
        check(
            r"Share\Live at Leeds\01 My Generation (Live).flac",
            "My Generation",
            "The Who",
            "Live at Leeds",
        ),
        TitleFit::Strong
    );
    // Unstripped VA prefix with a base title containing "mix" passes, while an
    // added mix qualifier still conflicts.
    assert_eq!(
        check(
            r"Share\Comp\05 Brand New - Mix Tape.flac",
            "Mix Tape",
            "Various Artists",
            "Comp",
        ),
        TitleFit::Loose
    );
    assert_eq!(
        check(
            r"Share\Comp\05 Brand New - Mix Tape (Dawn Mix).flac",
            "Mix Tape",
            "Various Artists",
            "Comp",
        ),
        TitleFit::Conflict
    );
    // Multi-track mix edition whose album title names the mix accepts plain
    // filenames while rejecting a different mix or a generic remix album.
    assert_eq!(
        check(
            r"Share\Abbey Road\01 Come Together.flac",
            "Come Together (2019 Mix)",
            "The Beatles",
            "Abbey Road (2019 Mix)",
        ),
        TitleFit::Strong
    );
    assert_eq!(
        check(
            r"Share\Abbey Road\01 Come Together (Other Mix).flac",
            "Come Together (2019 Mix)",
            "The Beatles",
            "Abbey Road (2019 Mix)",
        ),
        TitleFit::Conflict
    );
    assert_eq!(
        check(
            r"Share\Remixes\01 Low Tide.flac",
            "Low Tide (Night Remix)",
            "Vana",
            "Low Tide (Remixes)",
        ),
        TitleFit::Conflict
    );
}

#[test]
fn leading_number_vinyl_sides_guards_short_titles_and_artists() {
    assert_eq!(
        leading_number("A1 - Song", false, "Pink Floyd"),
        (None, Some(1), " - Song")
    );
    assert_eq!(
        leading_number("B2 - Song", false, "Pink Floyd"),
        (None, None, " - Song")
    );
    assert_eq!(leading_number("A1", false, "Artist"), (None, None, "A1"));
    assert_eq!(leading_number("B2", false, "Artist"), (None, None, "B2"));
    assert_eq!(
        leading_number("D12 - Purple Pills", false, "Various Artists"),
        (None, None, "D12 - Purple Pills")
    );
    assert_eq!(
        leading_number("A1 - Caught in the Middle", false, "A1"),
        (None, None, "A1 - Caught in the Middle")
    );

    let tracklist = vec![track(1, "Speak to Me", 90.0), track(2, "Money", 382.0)];
    let hits = vec![
        hit("vinyl", r"Share\DSOTM\A1 - Speak to Me.flac", 90.0, true),
        hit("vinyl", r"Share\DSOTM\B2 - Money.flac", 382.0, true),
    ];
    let no_cooldown = HashSet::new();
    let picks = rank_folders(
        &hits,
        RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Pink Floyd",
            album_title: "The Dark Side of the Moon",
            edition_mode: EditionMode::AnyOfGroup,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        },
        &DownloadPolicy::default(),
    );
    assert_eq!(picks.len(), 1);
    assert_eq!(picks[0].coverage, 2);
    assert!(picks[0].title_conflicts.is_empty());
}

#[test]
fn disc_of_guards_bit_depth_sample_rate_and_join_disc_folders_dedupes() {
    for rejected in [
        "Album [CD 16-44]",
        "Album [CD 16/44.1]",
        "Album [CD 24-48]",
        "Album [CD 24/48]",
        "Album [CD 24 / 96]",
        "Album [CD 24 - 96]",
        "Album [CD 24-96]",
        "Album [CD 24/192]",
        "Album (CD 24-bit)",
        "Album [CD 24bit]",
        "Album [CD 48kHz]",
        "Album CD 1994",
    ] {
        assert_eq!(disc_of(rejected), None, "must reject {rejected}");
    }

    assert_eq!(disc_of("Disc 1 of 2"), Some((1, true)));
    assert_eq!(disc_of("Disc 1/2"), Some((1, true)));
    assert_eq!(disc_of("Disc 1 - Original"), Some((1, true)));
    assert_eq!(disc_of("CD2 (Bonus)"), Some((2, true)));
    assert_eq!(disc_of("Album (Disc 1 of 2)"), Some((1, false)));
    assert!(is_whole_disc_dir("Disc 1 - Original"));
    assert!(!is_whole_disc_dir("Album (Disc 1 of 2)"));
    assert!(!is_whole_disc_dir("Album [CD 24-96]"));

    let mut tracklist = vec![track(1, "Alpha", 200.0)];
    let mut d2 = track(1, "Beta", 210.0);
    d2.disc_number = 2;
    tracklist.push(d2);

    let no_cooldown = HashSet::new();
    let req = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Artist",
        album_title: "Album",
        edition_mode: EditionMode::Pinned,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let policy = DownloadPolicy::default();

    // Matching parent, stem, and format: emits 1 merged pick (not 2).
    let matching = vec![
        hit("p", r"Share\Album (Disc 1 of 2)\01 Alpha.flac", 200.0, true),
        hit("p", r"Share\Album (Disc 2 of 2)\01 Beta.flac", 210.0, true),
    ];
    let picks = rank_folders(&matching, req, &policy);
    assert_eq!(picks.len(), 1, "absorbed sibling folder must be consumed");
    assert_eq!(picks[0].coverage, 2);
    assert_eq!(picks[0].files.len(), 2);

    // Cross-format (FLAC + MP3) must NOT join.
    let cross_format = vec![
        hit("p", r"Share\Album (Disc 1)\01 Alpha.flac", 200.0, true),
        SearchResult {
            extension: "mp3".to_owned(),
            bitrate: Some(320),
            bit_depth: None,
            ..hit("p", r"Share\Album (Disc 2)\01 Beta.mp3", 210.0, true)
        },
    ];
    let picks = rank_folders(&cross_format, req, &policy);
    assert_eq!(picks.len(), 2, "cross-format disc folders must not join");
    assert!(picks.iter().all(|p| p.coverage == 1));

    // Unrelated parent folders must NOT join.
    let unrelated_parent = vec![
        hit(
            "p",
            r"Share\ParentA\Album (Disc 1)\01 Alpha.flac",
            200.0,
            true,
        ),
        hit(
            "p",
            r"Share\ParentB\Album (Disc 2)\01 Beta.flac",
            210.0,
            true,
        ),
    ];
    let picks = rank_folders(&unrelated_parent, req, &policy);
    assert_eq!(picks.len(), 2, "different parent dirs must not join");
    assert!(picks.iter().all(|p| p.coverage == 1));
}

#[test]
fn peer_transferability_prefers_fast_short_queue_over_zero_speed_free_slot() {
    let tracklist = vec![track(1, "Alpha", 200.0)];
    let no_cooldown = HashSet::new();
    let req = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Artist",
        album_title: "Album",
        edition_mode: EditionMode::Pinned,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };
    let hits = vec![
        SearchResult {
            has_free_slot: true,
            queue_length: 0,
            upload_speed: 0,
            ..hit("zero-free", r"Share\Album\01 Alpha.flac", 200.0, true)
        },
        SearchResult {
            has_free_slot: false,
            queue_length: 2,
            upload_speed: 200_000,
            ..hit("fast-short-q", r"Share\Album\01 Alpha.flac", 200.0, false)
        },
        SearchResult {
            has_free_slot: true,
            queue_length: 0,
            upload_speed: 10_000,
            ..hit("slow-free", r"Share\Album\01 Alpha.flac", 200.0, true)
        },
        SearchResult {
            has_free_slot: true,
            queue_length: 0,
            upload_speed: 500_000,
            ..hit("fast-free", r"Share\Album\01 Alpha.flac", 200.0, true)
        },
    ];
    let picks = rank_folders(&hits, req, &DownloadPolicy::default());
    let order: Vec<&str> = picks.iter().map(|p| p.username.as_str()).collect();
    assert_eq!(
        order,
        ["fast-free", "fast-short-q", "slow-free", "zero-free"]
    );
}

#[test]
fn peer_cooldown_demotes_failed_and_give_way_peers_until_expiry() {
    use super::super::client::SlskdClient;
    use super::super::http::{HttpFault, HttpReply, SlskdHttp};
    use super::super::repository::SlskdRepository;
    use droppedneedle_kernel::test_support::ManualClock;
    use std::sync::Arc;

    struct UnusedHttp;
    impl SlskdHttp for UnusedHttp {
        async fn get(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            unreachable!()
        }
        async fn post(&self, _: &[&str], _: Vec<u8>) -> Result<HttpReply, HttpFault> {
            unreachable!()
        }
        async fn delete(&self, _: &[&str], _: &[(&str, &str)]) -> Result<HttpReply, HttpFault> {
            unreachable!()
        }
    }

    let clock = Arc::new(ManualClock::at(1_000_000));
    let repo = SlskdRepository::new(
        SlskdClient::new(UnusedHttp),
        "http://slskd.invalid",
        "key",
        std::env::temp_dir().join("slskd-cooldown-test"),
        DownloadPolicy::default(),
        clock.clone(),
    );
    repo.record_peer_cooldown("FastFailed");
    assert!(repo.peer_in_cooldown("fastfailed"));
    assert!(repo.peer_in_cooldown("FastFailed"));

    let tracklist = vec![track(1, "Alpha", 200.0)];
    let hits = vec![
        SearchResult {
            has_free_slot: true,
            queue_length: 0,
            upload_speed: 500_000,
            ..hit("FastFailed", r"Share\Album\01 Alpha.flac", 200.0, true)
        },
        SearchResult {
            has_free_slot: false,
            queue_length: 10,
            upload_speed: 10_000,
            ..hit("SlowHealthy", r"Share\Album\01 Alpha.flac", 200.0, false)
        },
    ];

    let active = repo.active_cooldown_peers();
    let req = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Artist",
        album_title: "Album",
        edition_mode: EditionMode::Pinned,
        cooled_down_peers: &active,
        held_tier: None,
    };
    let picks = rank_folders(&hits, req, &DownloadPolicy::default());
    assert_eq!(picks[0].username, "SlowHealthy");
    assert!(!picks[0].cooled_down);
    assert_eq!(picks[1].username, "FastFailed");
    assert!(picks[1].cooled_down);

    // Advance past 30-minute cooldown -> FastFailed wins again.
    clock.advance(30 * 60 * 1_000 + 1);
    assert!(!repo.peer_in_cooldown("FastFailed"));
    let expired = repo.active_cooldown_peers();
    assert!(expired.is_empty());
    let req_after = RankRequest {
        cooled_down_peers: &expired,
        ..req
    };
    let picks_after = rank_folders(&hits, req_after, &DownloadPolicy::default());
    assert_eq!(picks_after[0].username, "FastFailed");
    assert!(!picks_after[0].cooled_down);
}

#[test]
fn upgrade_refuses_equal_or_lower_and_unknown_mp3_over_mp3_320() {
    let tracklist = vec![ExpectedTrack {
        track_number: 1,
        disc_number: 1,
        duration_seconds: Some(200.0),
        recording_mbid: None,
        title: Some("Alpha".to_owned()),
        release_track_mbid: None,
        isrcs: Vec::new(),
    }];
    let file = |peer: &str, ext: &str, bitrate: Option<i32>, bit_depth: Option<i32>| SearchResult {
        username: peer.to_owned(),
        filename: format!("Music\\Album\\01 Alpha.{ext}"),
        parent_directory: String::new(),
        size: 10_000_000,
        extension: ext.to_owned(),
        bitrate,
        bit_depth,
        sample_rate: Some(44_100),
        duration: Some(200.0),
        has_free_slot: true,
        upload_speed: 500_000,
        queue_length: 0,
    };
    let policy = DownloadPolicy {
        quality_min: "low".to_owned(),
        quality_max: "lossless".to_owned(),
        quality_recipe: droppedneedle_kernel::runtime_config::sections::recipe_for_range(
            "low",
            "lossless",
            &[],
        ),
        ..DownloadPolicy::default()
    };
    let no_cooldown = HashSet::new();
    let hits = vec![
        file("mp3-320", "mp3", Some(320), None),
        file("mp3-256", "mp3", Some(256), None),
        file("mp3-unknown", "mp3", None, None),
        file("flac-peer", "flac", None, Some(16)),
    ];
    let req_320 = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Artist",
        album_title: "Album",
        edition_mode: EditionMode::Pinned,
        cooled_down_peers: &no_cooldown,
        held_tier: Some(QualityTier::Mp3_320),
    };
    let listed = rank_listing(&hits, req_320, &policy);
    let flagged: HashMap<&str, bool> = listed
        .iter()
        .map(|pick| (pick.username.as_str(), pick.not_an_upgrade))
        .collect();
    assert!(flagged["mp3-320"]);
    assert!(flagged["mp3-256"]);
    assert!(flagged["mp3-unknown"]);
    assert!(!flagged["flac-peer"]);

    let auto = rank_folders(&hits, req_320, &policy);
    let auto_peers: Vec<&str> = auto.iter().map(|pick| pick.username.as_str()).collect();
    assert_eq!(auto_peers, ["flac-peer"]);

    // With held_tier = Mp3_192, known FLAC and MP3 320 outrank unknown-bitrate MP3,
    // while MP3 192 is excluded.
    let hits_192 = vec![
        file("mp3-unknown", "mp3", None, None),
        file("mp3-192", "mp3", Some(192), None),
        file("mp3-320", "mp3", Some(320), None),
        file("flac-peer", "flac", None, Some(16)),
    ];
    let req_192 = RankRequest {
        held_tier: Some(QualityTier::Mp3_192),
        ..req_320
    };
    let ranked_192 = rank_folders(&hits_192, req_192, &policy);
    let peers_192: Vec<&str> = ranked_192
        .iter()
        .map(|pick| pick.username.as_str())
        .collect();
    assert_eq!(peers_192, ["flac-peer", "mp3-320", "mp3-unknown"]);

    // Bit-depth-less ALAC .m4a (> 320 kbps) can still be lossless, while 256 kbps AAC .m4a cannot.
    assert_eq!(
        max_possible_tier("m4a", Some(900), None),
        QualityTier::Lossless
    );
    assert_eq!(
        max_possible_tier("m4a", Some(256), None),
        QualityTier::Mp3_256
    );
}

#[test]
fn soulseek_enforces_max_size_mb_ignored_terms_and_required_terms_on_leaf_and_files() {
    use crate::reason::Reason;
    use crate::target::soulseek::{SoulseekMiss, miss};

    let tracklist = vec![ExpectedTrack {
        track_number: 1,
        disc_number: 1,
        duration_seconds: Some(200.0),
        recording_mbid: None,
        title: Some("Alpha".to_owned()),
        release_track_mbid: None,
        isrcs: Vec::new(),
    }];
    let make = |peer: &str, path: &str, size: i64| SearchResult {
        username: peer.to_owned(),
        filename: path.to_owned(),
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
    let mb = 1024 * 1024_i64;
    let policy = DownloadPolicy {
        max_size_mb: 100,
        ignored_terms: vec!["vinyl".to_owned()],
        required_terms: vec!["web".to_owned()],
        ..DownloadPolicy::default()
    };
    let no_cooldown = HashSet::new();
    let req = RankRequest {
        tracklist: &tracklist,
        wanted: &[],
        single_track: false,
        artist_name: "Artist",
        album_title: "Album",
        edition_mode: EditionMode::Pinned,
        cooled_down_peers: &no_cooldown,
        held_tier: None,
    };

    // Ancestor share folder "Vinyl" must NOT trip ignored_terms; leaf "(WEB)"
    // satisfies required_terms; 30 MB fits inside the 100 MB cap.
    let clean = make(
        "clean",
        r"D:\Share\Vinyl\Artist\Album (WEB)\01 Alpha.flac",
        30 * mb,
    );
    let ignored_leaf = make(
        "ignored-leaf",
        r"D:\Share\Artist\Album (WEB) (Vinyl Rip)\01 Alpha.flac",
        30 * mb,
    );
    let ignored_file = make(
        "ignored-file",
        r"D:\Share\Artist\Album (WEB)\01 Alpha (Vinyl).flac",
        30 * mb,
    );
    // Ancestor share folder "WEB" must NOT satisfy required_terms when absent
    // from leaf folder and file basenames.
    let missing_req = make(
        "missing-req",
        r"D:\Share\WEB\Artist\Album (CD)\01 Alpha.flac",
        30 * mb,
    );
    let over_cap = make(
        "over-cap",
        r"D:\Share\Artist\Album (WEB)\01 Alpha.flac",
        150 * mb,
    );

    let all_hits = vec![
        over_cap.clone(),
        ignored_leaf.clone(),
        ignored_file.clone(),
        missing_req.clone(),
        clean.clone(),
    ];

    // Automatic picks exclude all refused folders and keep only the clean folder.
    let auto = rank_folders(&all_hits, req, &policy);
    let auto_peers: Vec<&str> = auto.iter().map(|pick| pick.username.as_str()).collect();
    assert_eq!(auto_peers, ["clean"]);

    // Manual listing keeps clean first and partitions refused folders to the end
    // with exact refusal codes.
    let listed = rank_listing(&all_hits, req, &policy);
    assert_eq!(listed[0].username, "clean");
    assert!(listed[0].refusals.is_empty());
    let refusal_map: HashMap<&str, Vec<CandidateRefusal>> = listed[1..]
        .iter()
        .map(|pick| (pick.username.as_str(), pick.refusals.clone()))
        .collect();
    assert_eq!(refusal_map["over-cap"], vec![CandidateRefusal::OverSizeCap]);
    assert_eq!(
        refusal_map["ignored-leaf"],
        vec![CandidateRefusal::IgnoredTerm]
    );
    assert_eq!(
        refusal_map["ignored-file"],
        vec![CandidateRefusal::IgnoredTerm]
    );
    assert_eq!(
        refusal_map["missing-req"],
        vec![CandidateRefusal::RequiredTermMissing]
    );

    // When only size-capped or term-refused folders exist, miss reports NothingAllowed.
    for only in [&over_cap, &ignored_leaf, &missing_req] {
        let SoulseekMiss::Nothing { reason, .. } = miss(
            std::slice::from_ref(only),
            req,
            &policy,
            Reason::NoSource,
            "none",
        ) else {
            panic!("expected miss");
        };
        assert_eq!(reason, Reason::NothingAllowed, "peer {}", only.username);
    }

    // u64::MAX max_size_mb does not overflow.
    let huge_cap = DownloadPolicy {
        max_size_mb: u64::MAX,
        ..DownloadPolicy::default()
    };
    let huge_picks = rank_folders(std::slice::from_ref(&over_cap), req, &huge_cap);
    assert_eq!(huge_picks.len(), 1);
    assert!(huge_picks[0].refusals.is_empty());
}
