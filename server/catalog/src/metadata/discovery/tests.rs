use super::super::models::TopSong;
use super::top_songs::{best_group, has_official_studio_release, own_copies, song_group};
use crate::metadata::library::LocalArtistSong;
use droppedneedle_providers::musicbrainz::RecordingSearchRelease;
use droppedneedle_providers::musicbrainz::{RecordingRelease, RecordingSearchHit, ReleaseGroupRef};

fn rg(
    id: &str,
    primary: Option<&str>,
    secondary: &[&str],
    first_date: Option<&str>,
) -> ReleaseGroupRef {
    ReleaseGroupRef {
        id: id.to_owned(),
        title: None,
        first_release_date: first_date.map(str::to_owned),
        primary_type: primary.map(str::to_owned),
        primary_type_id: None,
        secondary_types: secondary.iter().map(|s| (*s).to_owned()).collect(),
        artist_credit: Vec::new(),
        disambiguation: None,
        genres: Vec::new(),
    }
}

fn rec_release(
    status: Option<&str>,
    date: Option<&str>,
    group: Option<ReleaseGroupRef>,
) -> RecordingRelease {
    RecordingRelease {
        id: "rel-id".to_owned(),
        status: status.map(str::to_owned),
        date: date.map(str::to_owned),
        release_group: group,
        artist_credit: Vec::new(),
    }
}

fn search_hit(title: Option<&str>, releases: Vec<RecordingRelease>) -> RecordingSearchHit {
    RecordingSearchHit {
        id: "rec-id".to_owned(),
        title: title.map(str::to_owned),
        artist_credit: Vec::new(),
        length: None,
        video: None,
        score: None,
        ext_score: None,
        isrcs: Vec::new(),
        releases: releases
            .into_iter()
            .map(|r| RecordingSearchRelease {
                id: r.id,
                title: None,
                status: r.status,
                date: r.date,
                artist_credit: Vec::new(),
                release_group: r.release_group,
                track_count: None,
            })
            .collect(),
    }
}

#[test]
fn best_group_falls_back_to_release_date_when_group_first_date_is_empty_or_blank() {
    let original = rg("RG-ORIGINAL", Some("Album"), &[], Some(""));
    let later = rg("RG-LATER", Some("Album"), &[], Some("2010-01-01"));
    let blank = rg("RG-BLANK-DATE", Some("Album"), &[], Some("   "));
    let winner = best_group(
        [
            (true, &later, Some("2010-01-01")),
            (true, &blank, Some("   ")),
            (true, &original, Some(" 1997-06-16 ")),
        ]
        .into_iter(),
    );
    assert_eq!(winner.as_deref(), Some("rg-original"));
}

#[test]
fn best_group_ranks_official_then_primary_type_then_earliest_and_demotes_gathered() {
    let soundtrack = rg("RG-OST", Some(" Album "), &["Soundtrack"], Some("2001"));
    let ep = rg("RG-EP", Some("EP"), &[], Some("1995"));
    let single = rg("RG-SINGLE", Some("Single"), &[], Some("1990"));
    let live = rg("RG-LIVE", Some("Album"), &["LIVE"], Some("1985"));
    let mixtape = rg("RG-MIX", Some("Album"), &[" Mixtape/Street "], Some("1984"));
    let comp = rg("RG-COMP", Some("Album"), &["Compilation"], Some("1983"));
    let dj = rg("RG-DJ", Some("Album"), &["DJ-Mix"], Some("1982"));
    let remix = rg("RG-REMIX", Some("Album"), &["Remix"], Some("1981"));
    let unknown = rg("RG-OTHER", None, &[], Some("1980"));
    let bootleg = rg("RG-BOOT", Some("Album"), &[], Some("1970"));

    // Official Album (Soundtrack stays un-gathered) beats everything else.
    assert_eq!(
        best_group(
            [
                (false, &bootleg, None),
                (true, &unknown, None),
                (true, &comp, None),
                (true, &single, None),
                (true, &ep, None),
                (true, &soundtrack, None),
            ]
            .into_iter()
        )
        .as_deref(),
        Some("rg-ost")
    );
    // Official EP beats Single and gathered Albums.
    assert_eq!(
        best_group(
            [
                (true, &single, None),
                (true, &live, None),
                (true, &ep, None)
            ]
            .into_iter()
        )
        .as_deref(),
        Some("rg-ep")
    );
    // Official Single beats every gathered secondary type and unknown primary.
    assert_eq!(
        best_group(
            [
                (true, &live, None),
                (true, &mixtape, None),
                (true, &comp, None),
                (true, &dj, None),
                (true, &remix, None),
                (true, &unknown, None),
                (true, &single, None),
            ]
            .into_iter()
        )
        .as_deref(),
        Some("rg-single")
    );
    // Official gathered/unknown still beats unofficial studio Album.
    assert_eq!(
        best_group([(false, &bootleg, None), (true, &remix, None)].into_iter()).as_deref(),
        Some("rg-remix")
    );
    // Tie-break on same rank & date uses lowercased id.
    let tie_b = rg("RG-B", Some("Album"), &[], Some("2000"));
    let tie_a = rg("RG-A", Some("Album"), &[], Some("2000"));
    assert_eq!(
        best_group([(true, &tie_b, None), (true, &tie_a, None)].into_iter()).as_deref(),
        Some("rg-a")
    );
}

#[test]
fn best_group_ignores_blank_ids_and_empty_input() {
    assert_eq!(best_group(std::iter::empty()), None);
    let blank = rg("   ", Some("Album"), &[], Some("1990"));
    assert_eq!(best_group([(true, &blank, Some("1990"))].into_iter()), None);
    let valid = rg(" RG-VALID ", Some("Single"), &[], Some("2020"));
    assert_eq!(
        best_group([(true, &blank, Some("1990")), (true, &valid, None)].into_iter()).as_deref(),
        Some("rg-valid")
    );
}

#[test]
fn has_official_studio_release_accepts_official_album_or_ep_and_rejects_gathered_singles_bootlegs_and_blank_ids()
 {
    assert!(has_official_studio_release(&[rec_release(
        Some(" Official "),
        Some("2001"),
        Some(rg("rg-1", Some(" Album "), &["Soundtrack"], Some("2001"))),
    )]));
    assert!(has_official_studio_release(&[rec_release(
        Some("official"),
        None,
        Some(rg("rg-2", Some("ep"), &[], None)),
    )]));
    for rejected in [
        rec_release(
            Some("Official"),
            None,
            Some(rg("rg-s", Some("Single"), &[], None)),
        ),
        rec_release(
            Some("Official"),
            None,
            Some(rg("rg-c", Some("Album"), &["Compilation"], None)),
        ),
        rec_release(
            Some("Official"),
            None,
            Some(rg("rg-l", Some("Album"), &["Live"], None)),
        ),
        rec_release(
            Some("Official"),
            None,
            Some(rg("rg-r", Some("Album"), &["Remix"], None)),
        ),
        rec_release(
            Some("Bootleg"),
            None,
            Some(rg("rg-b", Some("Album"), &[], None)),
        ),
        rec_release(
            Some("Promotion"),
            None,
            Some(rg("rg-p", Some("Album"), &[], None)),
        ),
        rec_release(Some("Official"), None, None),
        rec_release(
            Some("Official"),
            None,
            Some(rg("   ", Some("Album"), &[], None)),
        ),
    ] {
        assert!(
            !has_official_studio_release(&[rejected]),
            "should reject non-studio or invalid release"
        );
    }
}

#[test]
fn song_group_folds_titles_and_prefers_studio_search_hit_over_named_compilation() {
    let named = [rec_release(
        Some("Official"),
        Some("2010"),
        Some(rg("RG-COMP", Some("Album"), &["Compilation"], Some("2010"))),
    )];
    let hits = [
        search_hit(
            Some("Unrelated Song"),
            vec![rec_release(
                Some("Official"),
                Some("1990"),
                Some(rg("RG-WRONG", Some("Album"), &[], Some("1990"))),
            )],
        ),
        search_hit(
            Some("La Noyee!"),
            vec![rec_release(
                Some("Official"),
                Some("1998"),
                Some(rg("RG-STUDIO", Some("Album"), &[], Some("1998"))),
            )],
        ),
    ];
    assert_eq!(
        song_group(&named, "La Noyée", &hits).as_deref(),
        Some("rg-studio")
    );
}

#[test]
fn song_group_does_not_match_search_hits_when_title_key_is_empty() {
    let hits = [search_hit(
        Some("???"),
        vec![rec_release(
            Some("Official"),
            Some("1999"),
            Some(rg("RG-FALSE", Some("Album"), &[], Some("1999"))),
        )],
    )];
    assert_eq!(song_group(&[], "!!!", &hits), None);

    let named = [rec_release(
        Some("Official"),
        Some("2005"),
        Some(rg("RG-NAMED", Some("Album"), &[], Some("2005"))),
    )];
    assert_eq!(
        song_group(&named, "!!!", &hits).as_deref(),
        Some("rg-named")
    );
}

#[test]
fn song_group_falls_back_to_release_date_through_empty_group_first_date() {
    let named = [rec_release(
        Some("Official"),
        Some("2005"),
        Some(rg("RG-REISSUE", Some("Album"), &[], Some("2005"))),
    )];
    let hits = [search_hit(
        Some("Original Cut"),
        vec![rec_release(
            Some("Official"),
            Some("1995"),
            Some(rg("RG-ORIGINAL", Some("Album"), &[], Some(""))),
        )],
    )];
    assert_eq!(
        song_group(&named, "Original Cut", &hits).as_deref(),
        Some("rg-original")
    );
}

/// A song the library holds points at the user's copy, so the row
/// plays it, but only a copy on the artist's own album or on the album
/// the song is shown with: "Sur le fil" shown with "Le Phare" and owned
/// on the "Amélie" soundtrack goes there by its recording; "La Dispute",
/// owned on both, stays with "Le Phare"; "La Noyée" on a pianist's album
/// is a cover, not the user's copy, unless the song is shown with it.
#[test]
fn a_song_the_library_holds_shows_with_its_own_copy() {
    let song = |title: &str, recording: Option<&str>, group: &str| TopSong {
        title: title.to_owned(),
        artist_name: "Yann Tiersen".to_owned(),
        recording_mbid: recording.map(str::to_owned),
        release_group_mbid: Some(group.to_owned()),
        original_release_mbid: None,
        release_name: None,
        listen_count: Some(1),
        disc_number: None,
        track_number: None,
    };
    let copy = |title: &str, recording: Option<&str>, group: &str, track: u32| LocalArtistSong {
        title: title.to_owned(),
        recording_mbid: recording.map(str::to_owned),
        release_group_mbid: group.to_owned(),
        album_title: group.to_owned(),
        disc_number: 1,
        track_number: track,
        own_album: group != "piano",
    };
    let mut songs = vec![
        song("Sur le fil", Some("REC-SUR"), "phare"),
        song("La Dispute", None, "phare"),
        song("La Noyée", None, "phare"),
        song("La Noyée", None, "piano"),
    ];
    let owned = [
        copy("La Noyee", None, "piano", 7),
        copy("La Dispute", None, "amelie", 5),
        copy("Le fil", Some("rec-sur"), "amelie", 3),
        copy("La dispute", None, "phare", 2),
    ];
    own_copies(&mut songs, &owned);
    let placed: Vec<(&str, Option<&str>, Option<u32>)> = songs
        .iter()
        .map(|song| {
            (
                song.title.as_str(),
                song.release_group_mbid.as_deref(),
                song.track_number,
            )
        })
        .collect();
    assert_eq!(
        placed,
        [
            ("Sur le fil", Some("amelie"), Some(3)),
            ("La Dispute", Some("phare"), Some(2)),
            ("La Noyée", Some("phare"), None),
            ("La Noyée", Some("piano"), Some(7)),
        ]
    );
}
