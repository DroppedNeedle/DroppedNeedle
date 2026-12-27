use droppedneedle_kernel::runtime_config::sections::recipe_for_range;

use super::*;
use crate::deemix::models::{Artist, TracklistAnswer};
use crate::target::TrackWant;

fn recorded(json: &str) -> Tracklist {
    serde_json::from_str::<TracklistAnswer>(json)
        .expect("the recording decodes")
        .into_tracklist()
        .expect("the recording reads")
        .expect("the recording has tracks")
}

fn in_rainbows() -> Tracklist {
    recorded(include_str!(
        "../../../tests/fixtures/deemix/tracklist_album.json"
    ))
}

fn mellon_collie() -> Tracklist {
    recorded(include_str!(
        "../../../tests/fixtures/deemix/tracklist_album_multidisc.json"
    ))
}

/// The release as MusicBrainz would give it for the Deezer album:
/// lengths `drift` seconds off, ISRCs when `isrcs` is set.
fn release_of(album: &Tracklist, drift: f64, isrcs: bool) -> Vec<ExpectedTrack> {
    album
        .tracks
        .iter()
        .map(|track| ExpectedTrack {
            track_number: i64::from(track.track_position),
            disc_number: i64::from(track.disk_number),
            duration_seconds: track.duration.map(|seconds| f64::from(seconds) + drift),
            recording_mbid: None,
            title: Some(track.title_short.clone()),
            release_track_mbid: None,
            isrcs: if isrcs {
                track.isrc.iter().cloned().collect()
            } else {
                Vec::new()
            },
        })
        .collect()
}

fn target(album: &str, artist: &str, tracklist: Vec<ExpectedTrack>, mode: Mode) -> SearchTarget {
    SearchTarget {
        artist: artist.to_owned(),
        album_title: album.to_owned(),
        release_group_mbid: String::new(),
        year: None,
        tracklist,
        barcode: None,
        wanted: Vec::new(),
        track: None,
        edition_mode: if mode == Mode::Preferred {
            crate::edition::EditionMode::AnyOfGroup
        } else {
            crate::edition::EditionMode::Pinned
        },
        tracklist_unread: false,
        is_upgrade: false,
        held_tier: None,
    }
}

fn song(mut target: SearchTarget, disc: u32, track: u32) -> SearchTarget {
    target.edition_mode = crate::edition::EditionMode::Pinned;
    target.wanted = vec![TrackPosition { disc, track }];
    target.track = Some(TrackWant {
        artist: target.artist.clone(),
        title: String::new(),
        duration_seconds: None,
        no_album: None,
    });
    target
}

/// A Deezer track: disc, position, length, ISRC, title and version.
type TrackRow<'a> = (u32, u32, Option<u32>, Option<&'a str>, &'a str, &'a str);

fn built(title: &str, artist: &str, tracks: &[TrackRow<'_>]) -> Tracklist {
    Tracklist {
        id: 1,
        title: title.to_owned(),
        artist: Artist {
            name: artist.to_owned(),
        },
        explicit_lyrics: Some(false),
        tracks: tracks
            .iter()
            .enumerate()
            .map(
                |(index, (disc, position, duration, isrc, title, version))| Track {
                    id: 100 + u64::try_from(index).unwrap_or_default(),
                    disk_number: *disc,
                    track_position: *position,
                    duration: *duration,
                    isrc: isrc.map(str::to_owned),
                    title_short: (*title).to_owned(),
                    title_version: (*version).to_owned(),
                    readable: true,
                },
            )
            .collect(),
    }
}

fn expected(
    disc: i64,
    number: i64,
    duration: Option<f64>,
    isrc: Option<&str>,
    title: &str,
) -> ExpectedTrack {
    ExpectedTrack {
        track_number: number,
        disc_number: disc,
        duration_seconds: duration,
        recording_mbid: None,
        title: Some(title.to_owned()),
        release_track_mbid: None,
        isrcs: isrc.iter().map(|isrc| (*isrc).to_owned()).collect(),
    }
}

/// The rows that do not give what they should, for one assert that
/// lists them all.
fn wrong_rows<T: PartialEq + std::fmt::Debug>(
    rows: impl IntoIterator<Item = (String, T, T)>,
) -> String {
    rows.into_iter()
        .filter(|(_, got, want)| got != want)
        .map(|(case, got, want)| format!("{case}: got {got:?}, want {want:?}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `album` with the track at `index` retitled, its ISRC dropped so
/// only the title can pair it.
fn retitled(album: &Tracklist, index: usize, short: &str, version: &str) -> Tracklist {
    let mut album = album.clone();
    album.tracks[index].isrc = None;
    album.tracks[index].title_short = short.to_owned();
    album.tracks[index].title_version = version.to_owned();
    album
}

/// The In Rainbows release without ISRCs, the track at `index` titled
/// `title` as MusicBrainz would.
fn rainbows_titled(rainbows: &Tracklist, index: usize, title: &str) -> SearchTarget {
    let mut release = release_of(rainbows, 0.0, false);
    release[index].title = Some(title.to_owned());
    target("In Rainbows", "Radiohead", release, Mode::Pin)
}

/// One tracklist against one target a row: whether it fits under the
/// target's mode, and for a fit how many pairs were by ISRC.
#[test]
fn a_tracklist_fits_the_edition_only_by_its_rules() {
    let rainbows = in_rainbows();
    let collie = mellon_collie();
    let rainbows_release = |drift, isrcs, mode| {
        target(
            "In Rainbows",
            "Radiohead",
            release_of(&rainbows, drift, isrcs),
            mode,
        )
    };
    let nine_of_ten = |mode| {
        let mut release = release_of(&rainbows, 0.4, true);
        release.pop();
        target("In Rainbows", "Radiohead", release, mode)
    };

    // The CD release: titles without Deezer's "(Remastered 2012)", its
    // 28 tracks on one disc numbered through, lengths a few seconds off.
    let cd_twin = {
        let mut release = release_of(&collie, -4.0, true);
        for (index, track) in release.iter_mut().enumerate() {
            track.disc_number = 1;
            track.track_number = i64::try_from(index + 1).unwrap_or_default();
        }
        target(
            "Mellon Collie and the Infinite Sadness",
            "The Smashing Pumpkins",
            release,
            Mode::Pin,
        )
    };

    // The same two discs as MusicBrainz spells them, with no ISRCs.
    let collie_as_musicbrainz = {
        let mut release = release_of(&collie, 1.0, false);
        let spelled = [
            (8, "Love (feat. James Iha)"),
            (9, "Cupid de Locke"),
            (16, "Thirty\u{2010}Three"),
            (19, "Tales of a Scorched Earth"),
            (22, "X.Y.U."),
            (25, "Lily (My One and Only)"),
        ];
        for (index, title) in spelled {
            release[index].title = Some(title.to_owned());
        }
        target(
            "Mellon Collie and the Infinite Sadness",
            "The Smashing Pumpkins",
            release,
            Mode::Pin,
        )
    };

    let mut unreadable = rainbows.clone();
    unreadable.tracks[4].readable = false;

    let with_bonus = |album: &Tracklist, position: u32| {
        let mut album = album.clone();
        let mut bonus = album.tracks[9].clone();
        bonus.disk_number = 1;
        bonus.track_position = position;
        bonus.isrc = None;
        bonus.title_short = "Someone Else".to_owned();
        album.tracks.push(bonus);
        album
    };
    let compilation = {
        let mut album = with_bonus(&rainbows, 11);
        album.title = "Alternative Classics".to_owned();
        album.artist.name = "Various Artists".to_owned();
        album
    };
    let other_artist = {
        let mut album = rainbows.clone();
        album.artist.name = "Various Artists".to_owned();
        album
    };
    let bonus_first = {
        let mut album = rainbows.clone();
        for track in &mut album.tracks {
            track.track_position += 1;
        }
        with_bonus(&album, 1)
    };
    // The album on disc 2 with a bonus disc before it: every track at
    // its own place, the extra before them.
    let on_disc_two = {
        let mut release = release_of(&rainbows, 0.0, true);
        for track in &mut release {
            track.disc_number = 2;
        }
        target("In Rainbows", "Radiohead", release, Mode::Preferred)
    };
    let bonus_disc_first = {
        let mut album = rainbows.clone();
        for track in &mut album.tracks {
            track.disk_number = 2;
        }
        with_bonus(&album, 1)
    };
    // The first two tracks swapped and a bonus at the end.
    let reordered = {
        let mut album = with_bonus(&rainbows, 11);
        album.tracks[0].track_position = 2;
        album.tracks[1].track_position = 1;
        album
    };

    let live = retitled(&rainbows, 2, "Nude", "(Live From The Basement)");
    let remix = retitled(&rainbows, 6, "Reckoner", "(Remix)");
    let live_in_short = retitled(&rainbows, 0, "15 Step (Live)", "");
    let one_live = retitled(&rainbows, 0, "One", "(Live)");
    let four_tet = retitled(&rainbows, 6, "Reckoner", "(Four Tet Remix)");
    let radio_edit = retitled(&rainbows, 2, "Nude", "(Radio Edit)");
    let live_forever_live = retitled(&rainbows, 0, "Live Forever", "(Live)");
    let live_forever = retitled(&rainbows, 0, "Live Forever", "(Remastered)");
    let isrc_live = {
        let mut album = rainbows.clone();
        album.tracks[2].title_version = "(Live)".to_owned();
        album
    };
    let live_album = {
        let mut album = rainbows.clone();
        album.title = "In Rainbows Live".to_owned();
        for track in &mut album.tracks {
            track.isrc = None;
            track.title_version = "(Live)".to_owned();
        }
        album
    };

    // Two discs asked for, one on Deezer: the first two tracks pair by
    // position, the third only by its ISRC.
    let discs_target = target(
        "Album",
        "Artist",
        vec![
            expected(1, 1, Some(200.0), None, "One"),
            expected(1, 2, Some(210.0), None, "Two"),
            expected(2, 1, Some(220.0), Some("GBAAA0000003"), "Three"),
        ],
        Mode::Pin,
    );
    let one_disc = built(
        "Album",
        "Artist",
        &[
            (1, 1, Some(200), None, "One", ""),
            (1, 2, Some(210), None, "Two", ""),
            (1, 3, Some(220), Some("GBAAA0000003"), "Three", ""),
        ],
    );
    let one_disc_long = built(
        "Album",
        "Artist",
        &[
            (1, 1, Some(200), None, "One", ""),
            (1, 2, Some(210), None, "Two", ""),
            (1, 3, Some(231), Some("GBAAA0000003"), "Three", ""),
        ],
    );

    // One recording at two places. The track at the second place holds
    // the ISRC; the first carries another, so only its title and length
    // pair it. Taking the second for the first by title would leave the
    // second unpaired.
    let shared_isrc_target = target(
        "Album",
        "Artist",
        vec![
            expected(1, 1, Some(200.0), Some("GBAAA0000001"), "Intro"),
            expected(1, 2, Some(200.0), Some("GBAAA0000001"), "Intro"),
        ],
        Mode::Pin,
    );
    let shared_isrc = built(
        "Album",
        "Artist",
        &[
            (1, 1, Some(200), Some("GBAAA0000009"), "Intro", ""),
            (1, 2, Some(200), Some("GBAAA0000001"), "Intro", ""),
        ],
    );

    // Deezer's ISRCs at the first `count` positions are another
    // recording's.
    let mismatched = |count: usize| {
        let mut album = rainbows.clone();
        for track in album.tracks.iter_mut().take(count) {
            track.isrc = Some(format!("USXXX{:07}", track.id % 10_000_000));
        }
        album
    };
    let mismatched_all = mismatched(10);
    let mismatched_half = mismatched(5);
    let mismatched_four = mismatched(4);
    let isrcs_on_four = {
        let mut release = release_of(&rainbows, 0.0, true);
        for track in release.iter_mut().skip(4) {
            track.isrcs.clear();
        }
        target("In Rainbows", "Radiohead", release, Mode::Pin)
    };

    let lengthless = {
        let mut release = release_of(&rainbows, 0.0, false);
        for track in &mut release {
            track.duration_seconds = None;
        }
        release
    };

    type Row<'a> = (&'a str, SearchTarget, &'a Tracklist, Result<usize, Misfit>);
    let rows: Vec<Row<'_>> = vec![
        (
            "exact pin by ISRC",
            rainbows_release(1.4, true, Mode::Pin),
            &rainbows,
            Ok(10),
        ),
        (
            "ISRC pair 9 s off",
            rainbows_release(9.0, true, Mode::Pin),
            &rainbows,
            Ok(10),
        ),
        (
            "ISRC pair at its place 11 s off",
            rainbows_release(11.0, true, Mode::Pin),
            &rainbows,
            Ok(10),
        ),
        (
            "ISRC pair at its place 31 s off",
            rainbows_release(31.0, true, Mode::Pin),
            &rainbows,
            Err(Misfit::TargetTrackUnpaired),
        ),
        (
            "ISRC pair by title 11 s off",
            discs_target.clone(),
            &one_disc_long,
            Err(Misfit::TargetTrackUnpaired),
        ),
        (
            "pin by position",
            rainbows_release(2.5, false, Mode::Pin),
            &rainbows,
            Ok(0),
        ),
        (
            "position pin with a length 11 s off",
            rainbows_release(11.0, false, Mode::Pin),
            &rainbows,
            Err(Misfit::TargetTrackUnpaired),
        ),
        ("digital twin of a CD pin", cd_twin, &collie, Ok(28)),
        (
            "MusicBrainz's spelling of the titles",
            collie_as_musicbrainz,
            &collie,
            Ok(0),
        ),
        (
            "same-position ISRC pairs come first",
            shared_isrc_target,
            &shared_isrc,
            Ok(1),
        ),
        (
            "bonus track under a pin",
            nine_of_ten(Mode::Pin),
            &rainbows,
            Err(Misfit::ExtraTracks),
        ),
        (
            "bonus track under a preference",
            nine_of_ten(Mode::Preferred),
            &rainbows,
            Ok(9),
        ),
        (
            "bonus-track edition by another artist",
            nine_of_ten(Mode::Preferred),
            &other_artist,
            Err(Misfit::ExtraTracks),
        ),
        (
            "compilation under a preference",
            rainbows_release(0.0, true, Mode::Preferred),
            &compilation,
            Err(Misfit::ExtraTracks),
        ),
        (
            "bonus track before the album under a preference",
            rainbows_release(0.0, true, Mode::Preferred),
            &bonus_first,
            Err(Misfit::ExtraTracks),
        ),
        (
            "bonus disc before the album under a preference",
            on_disc_two,
            &bonus_disc_first,
            Err(Misfit::ExtraTracks),
        ),
        (
            "tracks out of place with a bonus under a preference",
            rainbows_release(0.0, true, Mode::Preferred),
            &reordered,
            Err(Misfit::ExtraTracks),
        ),
        (
            "live version",
            rainbows_release(0.0, false, Mode::Pin),
            &live,
            Err(Misfit::TargetTrackUnpaired),
        ),
        (
            "live version left in the short title",
            rainbows_release(0.0, false, Mode::Pin),
            &live_in_short,
            Err(Misfit::TargetTrackUnpaired),
        ),
        (
            "live version asked for",
            rainbows_titled(&rainbows, 2, "Nude (Live)"),
            &live,
            Ok(0),
        ),
        (
            "short live title asked for",
            rainbows_titled(&rainbows, 0, "One (Live)"),
            &one_live,
            Ok(0),
        ),
        (
            "remix version",
            rainbows_release(0.0, false, Mode::Pin),
            &remix,
            Err(Misfit::TargetTrackUnpaired),
        ),
        (
            "remix asked for, studio track",
            rainbows_titled(&rainbows, 6, "Reckoner (Remix)"),
            &rainbows,
            Err(Misfit::TargetTrackUnpaired),
        ),
        (
            "remix asked for",
            rainbows_titled(&rainbows, 6, "Reckoner (Four Tet Remix)"),
            &four_tet,
            Ok(0),
        ),
        (
            "radio edit asked for",
            rainbows_titled(&rainbows, 2, "Nude (Radio Edit)"),
            &radio_edit,
            Ok(0),
        ),
        (
            "a version word in the song's own name",
            rainbows_titled(&rainbows, 0, "Live Forever"),
            &live_forever,
            Ok(0),
        ),
        (
            "a live take of a song named for it",
            rainbows_titled(&rainbows, 0, "Live Forever"),
            &live_forever_live,
            Err(Misfit::TargetTrackUnpaired),
        ),
        (
            "live album named live",
            target(
                "In Rainbows Live",
                "Radiohead",
                release_of(&rainbows, 0.0, false),
                Mode::Pin,
            ),
            &live_album,
            Ok(0),
        ),
        (
            "ISRC pair at its place with a version",
            rainbows_release(0.0, true, Mode::Pin),
            &isrc_live,
            Ok(10),
        ),
        (
            "unreadable needed track",
            rainbows_release(0.0, true, Mode::Pin),
            &unreadable,
            Err(Misfit::Unreadable),
        ),
        (
            "unreadable wanted song",
            song(rainbows_release(0.0, true, Mode::Pin), 1, 5),
            &unreadable,
            Err(Misfit::Unreadable),
        ),
        (
            "song beside an unreadable track",
            song(rainbows_release(0.0, true, Mode::Pin), 1, 7),
            &unreadable,
            Ok(10),
        ),
        (
            "song from a bonus-track edition",
            song(nine_of_ten(Mode::Pin), 1, 3),
            &rainbows,
            Ok(9),
        ),
        // Target resolution takes the wanted positions from the same
        // release, so it never makes this shape; the row guards it.
        (
            "song whose track the release lacks",
            song(nine_of_ten(Mode::Pin), 1, 10),
            &rainbows,
            Err(Misfit::WantedUnpaired),
        ),
        (
            "disc-count difference",
            discs_target,
            &one_disc,
            Err(Misfit::DiscCount),
        ),
        (
            "mostly mismatched ISRCs under a pin",
            rainbows_release(0.0, true, Mode::Pin),
            &mismatched_all,
            Err(Misfit::IsrcMismatch),
        ),
        (
            "half the ISRCs mismatched under a pin",
            rainbows_release(0.0, true, Mode::Pin),
            &mismatched_half,
            Ok(5),
        ),
        (
            "ISRCs on fewer than half the tracks, all mismatched",
            isrcs_on_four,
            &mismatched_four,
            Ok(0),
        ),
        (
            "mostly mismatched ISRCs under a preference",
            rainbows_release(0.0, true, Mode::Preferred),
            &mismatched_all,
            Ok(0),
        ),
        (
            "no lengths and no ISRCs under a pin",
            target("In Rainbows", "Radiohead", lengthless.clone(), Mode::Pin),
            &rainbows,
            Err(Misfit::NothingToGoOn),
        ),
        (
            "no lengths and no ISRCs under a preference",
            target("In Rainbows", "Radiohead", lengthless, Mode::Preferred),
            &rainbows,
            Ok(0),
        ),
    ];
    let wrong = wrong_rows(rows.into_iter().map(|(case, target, album, want)| {
        let got = fit(&target, album).map(|score| score.isrc_pairs);
        (case.to_owned(), got, want)
    }));
    assert!(wrong.is_empty(), "{wrong}");

    let mismatch_score = fit(
        &rainbows_release(0.0, true, Mode::Preferred),
        &mismatched_all,
    );
    assert_eq!(
        mismatch_score.map(|score| score.isrc_mismatches),
        Ok(10),
        "a preference counts the mismatches it lets through"
    );
}

/// The best of several fitting albums: ISRC pairs first, then close
/// lengths, fewer ISRC mismatches, explicit over clean, the closer title.
#[test]
fn the_best_fit_follows_the_score_order() {
    let rainbows = in_rainbows();
    let release = target(
        "In Rainbows",
        "Radiohead",
        release_of(&rainbows, 0.0, true),
        Mode::Preferred,
    );
    let mut explicit = rainbows.clone();
    explicit.id = 2;
    explicit.explicit_lyrics = Some(true);
    let mut no_isrcs = explicit.clone();
    no_isrcs.id = 3;
    for track in &mut no_isrcs.tracks {
        track.isrc = None;
    }
    let mut farther_title = rainbows.clone();
    farther_title.id = 4;
    farther_title.title = "In Rainbows (Deluxe)".to_owned();
    let mut off_lengths = explicit.clone();
    off_lengths.id = 5;
    for track in &mut off_lengths.tracks {
        track.duration = track.duration.map(|seconds| seconds + 2);
    }
    let mut twin = rainbows.clone();
    twin.id = 6;
    let mut clean_no_isrcs = no_isrcs.clone();
    clean_no_isrcs.id = 7;
    clean_no_isrcs.explicit_lyrics = Some(false);
    let mut explicit_mismatched = explicit.clone();
    explicit_mismatched.id = 8;
    for track in &mut explicit_mismatched.tracks {
        track.isrc = Some(format!("USXXX{:07}", track.id % 10_000_000));
    }

    let rows: Vec<(&str, Vec<Tracklist>, u64)> = vec![
        (
            "explicit beats clean",
            vec![rainbows.clone(), explicit.clone()],
            2,
        ),
        (
            "explicit beats clean in either order",
            vec![explicit.clone(), rainbows.clone()],
            2,
        ),
        (
            "ISRC pairs beat explicit",
            vec![no_isrcs.clone(), rainbows.clone()],
            14_880_659,
        ),
        (
            "close lengths beat explicit",
            vec![off_lengths, rainbows.clone()],
            14_880_659,
        ),
        (
            "fewer ISRC mismatches beat explicit",
            vec![explicit_mismatched, clean_no_isrcs],
            7,
        ),
        (
            "the closer title wins",
            vec![farther_title, rainbows.clone()],
            14_880_659,
        ),
        (
            "a tie keeps the first",
            vec![rainbows.clone(), twin],
            14_880_659,
        ),
    ];
    let wrong = wrong_rows(rows.into_iter().map(|(case, albums, want)| {
        let best = best_fit(&release, &albums).map(|(album, _)| album.id);
        (case.to_owned(), best, Some(want))
    }));
    assert!(wrong.is_empty(), "{wrong}");
    assert!(
        best_fit(&release, &[mellon_collie()]).is_none(),
        "nothing that fits is no pick"
    );
}

fn policy(min: &str, max: &str, order: &[&str]) -> UsenetPolicy {
    let order: Vec<String> = order.iter().map(|tier| (*tier).to_owned()).collect();
    UsenetPolicy {
        quality_min: QualityTier::parse(min).expect("a tier"),
        quality_max: QualityTier::parse(max).expect("a tier"),
        quality_recipe: recipe_for_range(min, max, &order),
        ..UsenetPolicy::default()
    }
}

fn flags(lossless: Option<bool>, hq: Option<bool>) -> AccountFlags {
    AccountFlags {
        can_stream_lossless: lossless,
        can_stream_hq: hq,
    }
}

const PLAIN: AddFor = AddFor {
    waived: false,
    upgrade: false,
    held_tier: None,
};
const WAIVED: AddFor = AddFor {
    waived: true,
    upgrade: false,
    held_tier: None,
};
const UPGRADE: AddFor = AddFor {
    waived: false,
    upgrade: true,
    held_tier: None,
};
const WAIVED_UPGRADE: AddFor = AddFor {
    waived: true,
    upgrade: true,
    held_tier: None,
};

/// The bitrate an add asks for, one account and set of settings a row,
/// and the step down after Deezer has no file at the first.
#[test]
fn the_bitrate_follows_the_account_and_the_settings() {
    use Bitrate::{Flac, Mp3At128, Mp3At320};
    let default = policy("mp3_320", "lossless", &[]);
    let mp3_first = policy("mp3_320", "lossless", &["mp3_320", "lossless"]);
    let anything = policy("low", "lossless", &[]);
    let lossless_only = policy("lossless", "lossless", &[]);
    let cutoff_320 = UsenetPolicy {
        quality_cutoff: QualityTier::Mp3_320,
        ..policy("low", "lossless", &[])
    };
    let paid = flags(Some(true), Some(true));
    let hq_only = flags(Some(false), Some(true));
    let free = flags(Some(false), Some(false));
    let unknown = flags(None, None);

    type Row<'a> = (
        &'a str,
        AccountFlags,
        &'a UsenetPolicy,
        AddFor,
        Option<Bitrate>,
    );
    let rows: &[Row<'_>] = &[
        ("paid", paid, &default, PLAIN, Some(Flac)),
        (
            "paid, MP3 first in the recipe",
            paid,
            &mp3_first,
            PLAIN,
            Some(Mp3At320),
        ),
        ("hq only", hq_only, &default, PLAIN, Some(Mp3At320)),
        (
            "hq only, lossless only",
            hq_only,
            &lossless_only,
            PLAIN,
            None,
        ),
        ("free", free, &default, PLAIN, None),
        ("free, any quality", free, &anything, PLAIN, Some(Mp3At128)),
        ("unknown flags", unknown, &default, PLAIN, Some(Flac)),
        (
            "unknown lossless, no hq",
            flags(None, Some(false)),
            &default,
            PLAIN,
            Some(Flac),
        ),
        ("waived, free", free, &lossless_only, WAIVED, Some(Mp3At128)),
        (
            "waived, hq only",
            hq_only,
            &lossless_only,
            WAIVED,
            Some(Mp3At320),
        ),
        (
            "waived, unknown flags",
            unknown,
            &default,
            WAIVED,
            Some(Flac),
        ),
        ("upgrade, paid", paid, &default, UPGRADE, Some(Flac)),
        (
            "upgrade below a lossless cutoff, hq only",
            hq_only,
            &default,
            UPGRADE,
            None,
        ),
        (
            "upgrade, MP3 first, lossless cutoff",
            paid,
            &mp3_first,
            UPGRADE,
            Some(Flac),
        ),
        (
            "upgrade, hq only, cutoff 320",
            hq_only,
            &cutoff_320,
            UPGRADE,
            Some(Mp3At320),
        ),
        (
            "upgrade, free, cutoff 320",
            free,
            &cutoff_320,
            UPGRADE,
            None,
        ),
        (
            "waived upgrade, free, cutoff 320",
            free,
            &cutoff_320,
            WAIVED_UPGRADE,
            None,
        ),
        (
            "upgrade over held mp3_320, hq only, cutoff 320",
            hq_only,
            &cutoff_320,
            AddFor {
                waived: false,
                upgrade: true,
                held_tier: Some(QualityTier::Mp3_320),
            },
            None,
        ),
        (
            "waived upgrade over held mp3_320, hq only",
            hq_only,
            &cutoff_320,
            AddFor {
                waived: true,
                upgrade: true,
                held_tier: Some(QualityTier::Mp3_320),
            },
            None,
        ),
        (
            "waived upgrade over held mp3_320, paid",
            paid,
            &cutoff_320,
            AddFor {
                waived: true,
                upgrade: true,
                held_tier: Some(QualityTier::Mp3_320),
            },
            Some(Flac),
        ),
    ];
    let wrong = wrong_rows(rows.iter().map(|(case, account, settings, add, want)| {
        (
            (*case).to_owned(),
            choose_bitrate(*account, settings, *add),
            *want,
        )
    }));
    assert!(wrong.is_empty(), "{wrong}");

    type Step<'a> = (
        &'a str,
        Bitrate,
        AccountFlags,
        &'a UsenetPolicy,
        AddFor,
        Option<Bitrate>,
    );
    let steps: &[Step<'_>] = &[
        (
            "no FLAC: MP3 320",
            Flac,
            paid,
            &default,
            PLAIN,
            Some(Mp3At320),
        ),
        (
            "no MP3 320 under the default",
            Mp3At320,
            paid,
            &default,
            PLAIN,
            None,
        ),
        (
            "no FLAC, lossless only",
            Flac,
            paid,
            &lossless_only,
            PLAIN,
            None,
        ),
        (
            "no FLAC, no hq: MP3 128",
            Flac,
            flags(Some(true), Some(false)),
            &anything,
            PLAIN,
            Some(Mp3At128),
        ),
        (
            "no MP3 320, any quality",
            Mp3At320,
            paid,
            &anything,
            PLAIN,
            Some(Mp3At128),
        ),
        (
            "waived, no FLAC",
            Flac,
            paid,
            &lossless_only,
            WAIVED,
            Some(Mp3At320),
        ),
        ("nothing below 128", Mp3At128, paid, &anything, WAIVED, None),
        (
            "upgrade, no FLAC, lossless cutoff",
            Flac,
            paid,
            &default,
            UPGRADE,
            None,
        ),
        (
            "upgrade, no FLAC, cutoff 320",
            Flac,
            paid,
            &cutoff_320,
            UPGRADE,
            Some(Mp3At320),
        ),
        (
            "upgrade, no MP3 320, cutoff 320",
            Mp3At320,
            paid,
            &cutoff_320,
            UPGRADE,
            None,
        ),
    ];
    let wrong = wrong_rows(
        steps
            .iter()
            .map(|(case, current, account, settings, add, want)| {
                (
                    (*case).to_owned(),
                    step_down(*current, *account, settings, *add),
                    *want,
                )
            }),
    );
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn bonus_track_reissue_accepts_related_artist_credit_and_rejects_tributes() {
    let base_tracks: [(&str, u32, &str); 11] = [
        ("Foxy Lady", 199, "USMC16700001"),
        ("Manic Depression", 222, "USMC16700002"),
        ("Red House", 230, "USMC16700003"),
        ("Can You See Me", 153, "USMC16700004"),
        ("Love or Confusion", 193, "USMC16700005"),
        ("I Don't Live Today", 235, "USMC16700006"),
        ("May This Be Love", 191, "USMC16700007"),
        ("Fire", 163, "USMC16700008"),
        ("Third Stone from the Sun", 404, "USMC16700009"),
        ("Remember", 168, "USMC16700010"),
        ("Are You Experienced", 254, "USMC16700011"),
    ];
    let bonus_tracks: [(&str, u32, &str); 6] = [
        ("Hey Joe", 210, "USMC16700012"),
        ("Stone Free", 216, "USMC16700013"),
        ("Purple Haze", 171, "USMC16700014"),
        ("51st Anniversary", 196, "USMC16700015"),
        ("The Wind Cries Mary", 200, "USMC16700016"),
        ("Highway Chile", 212, "USMC16700017"),
    ];
    let release: Vec<ExpectedTrack> = base_tracks
        .iter()
        .enumerate()
        .map(|(index, (title, secs, isrc))| {
            expected(
                1,
                i64::try_from(index + 1).unwrap_or_default(),
                Some(f64::from(*secs)),
                Some(isrc),
                title,
            )
        })
        .collect();
    let make_reissue = |artist: &str| {
        let rows: Vec<TrackRow<'_>> = base_tracks
            .iter()
            .chain(bonus_tracks.iter())
            .enumerate()
            .map(|(index, (title, secs, isrc))| {
                (
                    1,
                    u32::try_from(index + 1).unwrap_or_default(),
                    Some(*secs),
                    Some(*isrc),
                    *title,
                    "",
                )
            })
            .collect();
        built("Are You Experienced", artist, &rows)
    };

    let hendrix = make_reissue("Jimi Hendrix");
    let tribute = make_reissue("The Jimi Hendrix Tribute Band");
    let cover_band = make_reissue("Jimi Hendrix Cover Band");
    let karaoke = make_reissue("Jimi Hendrix Karaoke");
    let other_artist = make_reissue("Other Artist");

    let pref = target(
        "Are You Experienced",
        "The Jimi Hendrix Experience",
        release.clone(),
        Mode::Preferred,
    );
    let pin = target(
        "Are You Experienced",
        "The Jimi Hendrix Experience",
        release.clone(),
        Mode::Pin,
    );
    let song_target = song(
        target(
            "Are You Experienced",
            "The Jimi Hendrix Experience",
            release,
            Mode::Pin,
        ),
        1,
        1,
    );

    let rows: Vec<(&str, SearchTarget, &Tracklist, Result<usize, Misfit>)> = vec![
        (
            "shorter artist credit under Preferred",
            pref.clone(),
            &hendrix,
            Ok(11),
        ),
        (
            "shorter artist credit under Song",
            song_target.clone(),
            &hendrix,
            Ok(11),
        ),
        (
            "shorter artist credit still fails Pin",
            pin,
            &hendrix,
            Err(Misfit::ExtraTracks),
        ),
        (
            "tribute band under Preferred",
            pref.clone(),
            &tribute,
            Err(Misfit::ExtraTracks),
        ),
        (
            "tribute band under Song",
            song_target.clone(),
            &tribute,
            Err(Misfit::ExtraTracks),
        ),
        (
            "cover band under Preferred",
            pref.clone(),
            &cover_band,
            Err(Misfit::ExtraTracks),
        ),
        (
            "cover band under Song",
            song_target.clone(),
            &cover_band,
            Err(Misfit::ExtraTracks),
        ),
        (
            "karaoke under Preferred",
            pref.clone(),
            &karaoke,
            Err(Misfit::ExtraTracks),
        ),
        (
            "karaoke under Song",
            song_target.clone(),
            &karaoke,
            Err(Misfit::ExtraTracks),
        ),
        (
            "other artist under Preferred",
            pref,
            &other_artist,
            Err(Misfit::ExtraTracks),
        ),
        (
            "other artist under Song",
            song_target,
            &other_artist,
            Err(Misfit::ExtraTracks),
        ),
    ];
    let wrong = wrong_rows(rows.into_iter().map(|(case, target, album, want)| {
        let got = fit(&target, album).map(|score| score.isrc_pairs);
        (case.to_owned(), got, want)
    }));
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn song_request_fits_reordered_reissue_and_prefers_full_edition() {
    let us_1967: [(&str, u32, &str); 11] = [
        ("Purple Haze", 171, "USMC16700014"),
        ("Manic Depression", 222, "USMC16700002"),
        ("Hey Joe", 210, "USMC16700012"),
        ("Love or Confusion", 193, "USMC16700005"),
        ("May This Be Love", 191, "USMC16700007"),
        ("I Don't Live Today", 235, "USMC16700006"),
        ("The Wind Cries Mary", 200, "USMC16700016"),
        ("Fire", 163, "USMC16700008"),
        ("Third Stone from the Sun", 404, "USMC16700009"),
        ("Foxy Lady", 199, "USMC16700001"),
        ("Are You Experienced", 254, "USMC16700011"),
    ];
    let reissue_2002: [(&str, u32, &str); 17] = [
        ("Foxy Lady", 200, "USMC16700001"),
        ("Manic Depression", 223, "USMC16700002"),
        ("Red House", 230, "USMC16700003"),
        ("Can You See Me", 153, "USMC16700004"),
        ("Love or Confusion", 193, "USMC16700005"),
        ("I Don't Live Today", 235, "USMC16700006"),
        ("May This Be Love", 191, "USMC16700007"),
        ("Fire", 163, "USMC16700008"),
        ("Third Stone from the Sun", 404, "USMC16700009"),
        ("Remember", 168, "USMC16700010"),
        ("Are You Experienced", 254, "USMC16700011"),
        ("Hey Joe", 210, "USMC16700012"),
        ("Stone Free", 216, "USMC16700013"),
        ("Purple Haze", 172, "USMC16700014"),
        ("51st Anniversary", 196, "USMC16700015"),
        ("The Wind Cries Mary", 200, "USMC16700016"),
        ("Highway Chile", 212, "USMC16700017"),
    ];

    let make_release = |with_isrcs: bool, with_lengths: bool| -> Vec<ExpectedTrack> {
        us_1967
            .iter()
            .enumerate()
            .map(|(index, (title, secs, isrc))| {
                expected(
                    1,
                    i64::try_from(index + 1).unwrap_or_default(),
                    with_lengths.then_some(f64::from(*secs)),
                    with_isrcs.then_some(*isrc),
                    title,
                )
            })
            .collect()
    };
    let make_album = |id: u64, title: &str, artist: &str, with_isrcs: bool| {
        let rows: Vec<TrackRow<'_>> = reissue_2002
            .iter()
            .enumerate()
            .map(|(index, (name, secs, isrc))| {
                (
                    1,
                    u32::try_from(index + 1).unwrap_or_default(),
                    Some(*secs),
                    with_isrcs.then_some(*isrc),
                    *name,
                    "",
                )
            })
            .collect();
        let mut album = built(title, artist, &rows);
        album.id = id;
        album
    };

    let target_song_isrc = song(
        target(
            "Are You Experienced",
            "The Jimi Hendrix Experience",
            make_release(true, true),
            Mode::Pin,
        ),
        1,
        1,
    );
    let target_song_no_isrc = song(
        target(
            "Are You Experienced",
            "The Jimi Hendrix Experience",
            make_release(false, true),
            Mode::Pin,
        ),
        1,
        1,
    );
    let target_song_no_len = song(
        target(
            "Are You Experienced",
            "The Jimi Hendrix Experience",
            make_release(false, false),
            Mode::Pin,
        ),
        1,
        1,
    );

    let reissue_isrc = make_album(2, "Are You Experienced", "Jimi Hendrix", true);
    let reissue_no_isrc = make_album(3, "Are You Experienced", "Jimi Hendrix", false);
    let mut reissue_unreadable = reissue_isrc.clone();
    reissue_unreadable.tracks[13].readable = false;

    let no_overlap = built(
        "Are You Experienced",
        "Jimi Hendrix",
        &[
            (1, 1, Some(180), None, "Unrelated One", ""),
            (1, 2, Some(190), None, "Unrelated Two", ""),
            (1, 3, Some(172), None, "Purple Haze", ""),
        ],
    );
    let wrong_album = make_album(4, "Smash Hits", "Jimi Hendrix", true);
    let tribute = make_album(
        5,
        "Are You Experienced",
        "The Jimi Hendrix Tribute Band",
        true,
    );
    let deluxe = make_album(
        6,
        "Are You Experienced (Deluxe Edition)",
        "Jimi Hendrix",
        true,
    );
    let target_remastered = song(
        target(
            "Are You Experienced (Remastered)",
            "The Jimi Hendrix Experience",
            make_release(true, true),
            Mode::Pin,
        ),
        1,
        1,
    );

    // By ISRC on reordered 17-track reissue: fits and paired_track gives track 14 (id 113).
    let isrc_score = fit(&target_song_isrc, &reissue_isrc).expect("reissue fits by ISRC");
    assert_eq!(isrc_score.pairs, 1);
    assert_eq!(isrc_score.isrc_pairs, 1);
    assert_eq!(
        paired_track(
            &target_song_isrc,
            &reissue_isrc,
            TrackPosition { disc: 1, track: 1 }
        )
        .map(|track| track.id),
        Some(113)
    );

    // By title + length with album overlap (no ISRCs): fits and paired_track gives id 113.
    let title_score =
        fit(&target_song_no_isrc, &reissue_no_isrc).expect("reissue fits by title+length");
    assert_eq!(title_score.pairs, 1);
    assert_eq!(title_score.isrc_pairs, 0);
    assert_eq!(
        paired_track(
            &target_song_no_isrc,
            &reissue_no_isrc,
            TrackPosition { disc: 1, track: 1 }
        )
        .map(|track| track.id),
        Some(113)
    );

    // Missing lengths on non-ISRC reordered track cannot pair on title alone.
    assert_eq!(
        fit(&target_song_no_len, &reissue_no_isrc),
        Err(Misfit::TargetTrackUnpaired)
    );

    // Unreadable wanted track still fails with Unreadable.
    assert_eq!(
        fit(&target_song_isrc, &reissue_unreadable),
        Err(Misfit::Unreadable)
    );

    // Album with no other overlapping track fails when not matched by ISRC.
    assert_eq!(
        fit(&target_song_no_isrc, &no_overlap),
        Err(Misfit::TargetTrackUnpaired)
    );

    // Unrelated album title or tribute artist fails even with matching ISRC.
    assert_eq!(
        fit(&target_song_isrc, &wrong_album),
        Err(Misfit::ExtraTracks)
    );
    assert_eq!(fit(&target_song_isrc, &tribute), Err(Misfit::ExtraTracks));

    // Partial reissue (missing a non-wanted target track, so full pairing
    // fails with TargetTrackUnpaired) still fits by ISRC.
    let mut partial_reissue = reissue_isrc.clone();
    partial_reissue.tracks.remove(0);
    let partial_score =
        fit(&target_song_isrc, &partial_reissue).expect("partial reissue fits by ISRC");
    assert_eq!(partial_score.pairs, 1);
    assert_eq!(partial_score.isrc_pairs, 1);
    assert_eq!(
        paired_track(
            &target_song_isrc,
            &partial_reissue,
            TrackPosition { disc: 1, track: 1 }
        )
        .map(|track| track.id),
        Some(113)
    );
    let mut partial_wrong_album = partial_reissue.clone();
    partial_wrong_album.title = "Smash Hits".to_owned();
    assert_eq!(
        fit(&target_song_isrc, &partial_wrong_album),
        Err(Misfit::TargetTrackUnpaired)
    );
    let mut partial_tribute = partial_reissue;
    partial_tribute.artist.name = "The Jimi Hendrix Tribute Band".to_owned();
    assert_eq!(
        fit(&target_song_isrc, &partial_tribute),
        Err(Misfit::TargetTrackUnpaired)
    );

    // Edition suffixes on either side still agree.
    assert!(fit(&target_song_isrc, &deluxe).is_ok());
    assert!(fit(&target_remastered, &reissue_isrc).is_ok());

    // Mode::Preferred and Mode::Pin still reject the reordered reissue.
    let pref = target(
        "Are You Experienced",
        "The Jimi Hendrix Experience",
        make_release(true, true),
        Mode::Preferred,
    );
    let pin = target(
        "Are You Experienced",
        "The Jimi Hendrix Experience",
        make_release(true, true),
        Mode::Pin,
    );
    assert!(fit(&pref, &reissue_isrc).is_err());
    assert!(fit(&pin, &reissue_isrc).is_err());

    // Full-edition fit beats song-reissue fit in best_fit even when reissue comes first.
    let exact_rows: Vec<TrackRow<'_>> = us_1967
        .iter()
        .enumerate()
        .map(|(index, (name, secs, isrc))| {
            (
                1,
                u32::try_from(index + 1).unwrap_or_default(),
                Some(*secs),
                Some(*isrc),
                *name,
                "",
            )
        })
        .collect();
    let exact = built(
        "Are You Experienced",
        "The Jimi Hendrix Experience",
        &exact_rows,
    );
    let chosen = best_fit(&target_song_isrc, &[reissue_isrc, exact]).map(|(album, _)| album.id);
    assert_eq!(chosen, Some(1));
}

#[test]
fn position_match_accepts_up_to_10s_and_tiebreaks_by_closer_length() {
    let rainbows = in_rainbows();
    let make_release = |drift: f64, mode: Mode| {
        target(
            "In Rainbows",
            "Radiohead",
            release_of(&rainbows, drift, false),
            mode,
        )
    };

    // 4s, 9s, and 10s length drift fit by position; 11s fails.
    for drift in [4.0, 9.0, 10.0] {
        assert!(
            fit(&make_release(drift, Mode::Pin), &rainbows).is_ok(),
            "pin with {drift}s drift should fit"
        );
        assert!(
            fit(&make_release(drift, Mode::Preferred), &rainbows).is_ok(),
            "preferred with {drift}s drift should fit"
        );
    }
    assert_eq!(
        fit(&make_release(11.0, Mode::Pin), &rainbows),
        Err(Misfit::TargetTrackUnpaired)
    );
    assert_eq!(
        fit(&make_release(11.0, Mode::Preferred), &rainbows),
        Err(Misfit::TargetTrackUnpaired)
    );

    // Tiebreak order: close_pairs (<= 1s) > tight_pairs (<= 3s) > wider position match (<= 10s).
    let base = target(
        "In Rainbows",
        "Radiohead",
        release_of(&rainbows, 0.0, false),
        Mode::Preferred,
    );
    let shifted = |id: u64, delta: u32, explicit: bool| {
        let mut album = rainbows.clone();
        album.id = id;
        album.explicit_lyrics = Some(explicit);
        for track in &mut album.tracks {
            track.isrc = None;
            track.duration = track.duration.map(|s| s + delta);
        }
        album
    };
    let wide_7s_explicit = shifted(10, 7, true);
    let tight_2s_clean = shifted(11, 2, false);
    let close_1s_clean = shifted(12, 1, false);

    let wide_score = fit(&base, &wide_7s_explicit).expect("7s fits");
    assert_eq!(wide_score.close_pairs, 0);
    assert_eq!(wide_score.tight_pairs, 0);

    let tight_score = fit(&base, &tight_2s_clean).expect("2s fits");
    assert_eq!(tight_score.close_pairs, 0);
    assert_eq!(tight_score.tight_pairs, 10);

    let close_score = fit(&base, &close_1s_clean).expect("1s fits");
    assert_eq!(close_score.close_pairs, 10);
    assert_eq!(close_score.tight_pairs, 10);

    assert_eq!(
        best_fit(&base, &[wide_7s_explicit.clone(), tight_2s_clean.clone()])
            .map(|(album, _)| album.id),
        Some(11),
        "tight_pairs (<= 3s) must beat wider 7s match even when wider is explicit"
    );
    assert_eq!(
        best_fit(&base, &[tight_2s_clean, close_1s_clean]).map(|(album, _)| album.id),
        Some(12),
        "close_pairs (<= 1s) must beat tight_pairs (<= 3s)"
    );
}

#[test]
fn flattened_multidisc_deezer_album_aligns_in_preferred_and_song_modes_while_pin_stays_strict() {
    // Two-disc target with no ISRCs.
    let ordered_tracks = vec![
        expected(1, 1, Some(200.0), None, "Alpha"),
        expected(1, 2, Some(210.0), None, "Beta"),
        expected(2, 1, Some(220.0), None, "Gamma"),
        expected(2, 2, Some(230.0), None, "Delta"),
    ];
    // Same target tracks supplied out of order to prove canonical_ordinals sorts them.
    let unsorted_tracks = vec![
        expected(2, 2, Some(230.0), None, "Delta"),
        expected(1, 2, Some(210.0), None, "Beta"),
        expected(2, 1, Some(220.0), None, "Gamma"),
        expected(1, 1, Some(200.0), None, "Alpha"),
    ];
    let flattened = built(
        "Double Album",
        "Artist",
        &[
            (1, 1, Some(200), None, "Alpha", ""),
            (1, 2, Some(210), None, "Beta", ""),
            (1, 3, Some(220), None, "Gamma", ""),
            (1, 4, Some(230), None, "Delta", ""),
        ],
    );
    let flattened_with_bonus = built(
        "Double Album (Deluxe)",
        "Artist",
        &[
            (1, 1, Some(200), None, "Alpha", ""),
            (1, 2, Some(210), None, "Beta", ""),
            (1, 3, Some(220), None, "Gamma", ""),
            (1, 4, Some(230), None, "Delta", ""),
            (1, 5, Some(190), None, "Bonus Track", ""),
        ],
    );

    // Mode::Preferred fits both ordered and unsorted multi-disc targets, and with bonus tracks.
    let pref_ordered = target(
        "Double Album",
        "Artist",
        ordered_tracks.clone(),
        Mode::Preferred,
    );
    let pref_unsorted = target(
        "Double Album",
        "Artist",
        unsorted_tracks.clone(),
        Mode::Preferred,
    );
    assert_eq!(fit(&pref_ordered, &flattened).map(|s| s.pairs), Ok(4));
    assert_eq!(fit(&pref_unsorted, &flattened).map(|s| s.pairs), Ok(4));
    assert_eq!(
        fit(&pref_unsorted, &flattened_with_bonus).map(|s| s.pairs),
        Ok(4)
    );

    // Mode::Song targeting Disc 2 Track 1 fits and paired_track resolves Deezer track 3 (id 102),
    // even when expected tracks are unsorted and when a bonus track follows.
    let song_unsorted = song(
        target("Double Album", "Artist", unsorted_tracks, Mode::Pin),
        2,
        1,
    );
    assert_eq!(fit(&song_unsorted, &flattened).map(|s| s.pairs), Ok(4));
    assert_eq!(
        paired_track(
            &song_unsorted,
            &flattened,
            TrackPosition { disc: 2, track: 1 }
        )
        .map(|track| track.id),
        Some(102)
    );
    assert_eq!(
        fit(&song_unsorted, &flattened_with_bonus).map(|s| s.pairs),
        Ok(4)
    );
    assert_eq!(
        paired_track(
            &song_unsorted,
            &flattened_with_bonus,
            TrackPosition { disc: 2, track: 1 }
        )
        .map(|track| track.id),
        Some(102)
    );

    // Mode::Pin stays strict: never flattens non-ISRC disc 2 tracks (TargetTrackUnpaired)
    // and still returns Misfit::DiscCount when disc 2 pairs by ISRC alongside non-ISRC tracks.
    let pin_target = target("Double Album", "Artist", ordered_tracks, Mode::Pin);
    assert_eq!(
        fit(&pin_target, &flattened),
        Err(Misfit::TargetTrackUnpaired)
    );
    let pin_mixed_isrc = target(
        "Double Album",
        "Artist",
        vec![
            expected(1, 1, Some(200.0), None, "Alpha"),
            expected(1, 2, Some(210.0), None, "Beta"),
            expected(2, 1, Some(220.0), Some("GBAAA0000003"), "Gamma"),
            expected(2, 2, Some(230.0), Some("GBAAA0000004"), "Delta"),
        ],
        Mode::Pin,
    );
    let flattened_mixed_isrc = built(
        "Double Album",
        "Artist",
        &[
            (1, 1, Some(200), None, "Alpha", ""),
            (1, 2, Some(210), None, "Beta", ""),
            (1, 3, Some(220), Some("GBAAA0000003"), "Gamma", ""),
            (1, 4, Some(230), Some("GBAAA0000004"), "Delta", ""),
        ],
    );
    assert_eq!(
        fit(&pin_mixed_isrc, &flattened_mixed_isrc),
        Err(Misfit::DiscCount)
    );

    // Duplicate (disc, track) positions disable flattened alignment safely.
    let dup_target = target(
        "Double Album",
        "Artist",
        vec![
            expected(1, 1, Some(200.0), None, "Alpha"),
            expected(2, 1, Some(210.0), None, "Beta"),
            expected(2, 1, Some(220.0), None, "Gamma"),
        ],
        Mode::Preferred,
    );
    assert_eq!(
        fit(&dup_target, &flattened),
        Err(Misfit::TargetTrackUnpaired)
    );

    // Pass 1 (at_position ISRC, 30s) still requires exact same_position, so an ISRC track
    // on Disc 2 Track 1 with an 11s length gap against flattened Disc 1 Track 3 stays unpaired.
    let isrc_11s_target = target(
        "Double Album",
        "Artist",
        vec![
            expected(1, 1, Some(200.0), None, "Alpha"),
            expected(1, 2, Some(210.0), None, "Beta"),
            expected(2, 1, Some(220.0), Some("GBAAA0000003"), "Gamma"),
        ],
        Mode::Preferred,
    );
    let flattened_11s = built(
        "Double Album",
        "Artist",
        &[
            (1, 1, Some(200), None, "Alpha", ""),
            (1, 2, Some(210), None, "Beta", ""),
            (1, 3, Some(231), Some("GBAAA0000003"), "Gamma", ""),
        ],
    );
    assert_eq!(
        fit(&isrc_11s_target, &flattened_11s),
        Err(Misfit::TargetTrackUnpaired)
    );

    // isrc_mismatches counts mismatches at flattened ordinals too.
    let isrc_mismatch_target = target(
        "Double Album",
        "Artist",
        vec![
            expected(1, 1, Some(200.0), Some("GBAAA0000001"), "Alpha"),
            expected(2, 1, Some(220.0), Some("GBAAA0000002"), "Gamma"),
        ],
        Mode::Preferred,
    );
    let flattened_mismatch = built(
        "Double Album",
        "Artist",
        &[
            (1, 1, Some(200), Some("GBAAA0000001"), "Alpha", ""),
            (1, 2, Some(220), Some("USXXX9999999"), "Gamma", ""),
        ],
    );
    assert_eq!(
        fit(&isrc_mismatch_target, &flattened_mismatch).map(|s| s.isrc_mismatches),
        Ok(1)
    );
}
