use crate::metadata::search::RemoteKind;

use super::ranking::*;
use super::*;

fn album(id: Option<&str>, mbid: Option<&str>, score: i32) -> SearchResultItem {
    SearchResultItem {
        kind: SearchKind::Album,
        id: id.map(str::to_owned),
        title: "Visions".to_owned(),
        artist: None,
        year: None,
        musicbrainz_id: mbid.map(str::to_owned),
        in_library: id.is_some(),
        place: LibraryPlace::NotHeld,
        local_album_id: None,
        requested: false,
        score,
        disambiguation: None,
        type_info: None,
        art_missing: false,
        track: None,
        remote_track: None,
    }
}

#[test]
fn join_emits_one_row_per_release_group() {
    let local = vec![
        album(Some("copy-1"), Some("rg-1"), 100),
        album(Some("copy-2"), Some("RG-1"), 100),
        album(Some("other-1"), Some("rg-2"), 90),
        album(Some("other-2"), Some("rg-2"), 90),
        album(Some("loose"), None, 70),
    ];
    let remote = vec![RemoteHit {
        kind: RemoteKind::Album,
        mbid: "RG-1".to_owned(),
        title: "Visions".to_owned(),
        artist: None,
        year: None,
        disambiguation: None,
        type_info: None,
        score: 95,
        releases: None,
        track: None,
    }];
    let merged = best(join(local, remote), 10, "vis");
    let ids: Vec<_> = merged
        .iter()
        .map(|row| (row.id.as_deref(), row.musicbrainz_id.as_deref()))
        .collect();
    assert_eq!(
        ids,
        vec![
            (Some("copy-1"), Some("RG-1")),
            (Some("other-1"), Some("rg-2")),
            (Some("loose"), None),
        ]
    );
}

/// Each row: a hit that must rank strictly above another, as (library
/// tier, MusicBrainz score, held by the library).
#[test]
fn rank_puts_good_library_matches_first() {
    type Hit = (Option<i32>, Option<i32>, bool);
    let library = |tier: i32| -> Hit { (Some(tier), None, true) };
    let remote = |score: i32| -> Hit { (None, Some(score), false) };
    let claimed = |tier: i32, score: i32| -> Hit { (Some(tier), Some(score), true) };
    let cases: [(&str, Hit, Hit); 12] = [
        ("exact beats a perfect remote", library(100), remote(100)),
        ("prefix beats a perfect remote", library(90), remote(100)),
        ("exact beats a weak remote", library(100), remote(20)),
        ("exact beats prefix", library(100), library(90)),
        ("a strong remote beats substring", remote(95), library(70)),
        ("substring beats a weak remote", library(70), remote(60)),
        (
            "substring wins a tie with a remote",
            library(70),
            remote(70),
        ),
        (
            "a claimed prefix copy is boosted",
            claimed(90, 40),
            remote(100),
        ),
        (
            "a claimed substring takes the better score",
            claimed(70, 95),
            remote(90),
        ),
        (
            "a claimed substring is not boosted",
            library(90),
            claimed(70, 100),
        ),
        (
            "an owned remote wins a tie",
            (None, Some(80), true),
            remote(80),
        ),
        (
            "a weak claimed substring keeps its tier",
            claimed(70, 40),
            remote(69),
        ),
    ];
    for (name, above, below) in cases {
        let above = rank(above.0, above.1, above.2);
        let below = rank(below.0, below.1, below.2);
        assert!(above > below, "{name}: {above:?} vs {below:?}");
    }
    assert_eq!(
        rank(Some(70), Some(50), true),
        rank(Some(70), None, true),
        "a weak claimed substring ties its unclaimed copy"
    );
}

#[test]
fn equal_ranks_go_by_title_and_show_the_ranked_score() {
    let titled = |title: &str, item: SearchResultItem| SearchResultItem {
        title: title.to_owned(),
        ..item
    };
    let rows = vec![
        Candidate::local(titled("Zebra", album(Some("z"), None, 70))),
        Candidate {
            item: titled("Moon", album(None, Some("rg-m"), 95)),
            local_tier: Some(SCORE_SUBSTRING),
            remote_score: Some(95),
            releases: None,
            listens: None,
        },
        Candidate::local(titled("Ábaco", album(Some("a"), None, 70))),
    ];
    let order: Vec<(String, i32)> = ranked(rows, "o")
        .into_iter()
        .map(|(_, item)| (item.title, item.score))
        .collect();
    assert_eq!(
        order,
        vec![
            ("Moon".to_owned(), 95),
            ("Ábaco".to_owned(), 70),
            ("Zebra".to_owned(), 70),
        ]
    );
}
