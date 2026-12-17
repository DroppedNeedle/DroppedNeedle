use super::{CreditRow, credit_moves};

/// The moves between two credit lists, each credit keyed to a row of
/// its own exact name, as (from, to) names.
fn moves(before: &[&str], after: &[&str]) -> Vec<(String, String)> {
    let rows = |names: &[&str]| -> Vec<CreditRow> {
        (0i64..)
            .zip(names)
            .map(|(position, name)| (position, (*name).to_owned(), Some((*name).to_owned()), None))
            .collect()
    };
    let (before, after) = (rows(before), rows(after));
    credit_moves(&before, &after)
        .into_iter()
        .map(|(from, to)| (before[from].1.clone(), after[to].1.clone()))
        .collect()
}

fn moved(from: &str, to: &str) -> (String, String) {
    (from.to_owned(), to.to_owned())
}

/// A row on both sides never moves; what is left pairs by name, then
/// by position, then to every credit added; a drop alone is no move.
#[test]
fn credits_pair_by_name_then_position_and_a_drop_is_no_move() {
    assert_eq!(moves(&["A", "B"], &["B", "C"]), vec![moved("A", "C")]);
    assert_eq!(moves(&["B", "A"], &["A", "B"]), Vec::new());
    assert_eq!(moves(&["X", "Oh"], &["OH"]), vec![moved("Oh", "OH")]);
    assert_eq!(moves(&["Oh", "Y"], &["Y", "Z"]), vec![moved("Oh", "Z")]);
    assert_eq!(moves(&["Oh", "Y"], &["Y"]), Vec::new());
    assert_eq!(moves(&["Oh"], &["OH", "Y"]), vec![moved("Oh", "OH")]);
    assert_eq!(moves(&["Oh"], &["Ox", "Y"]), vec![moved("Oh", "Ox")]);
}

#[test]
fn compilation_prepass_rule_and_folder_disc_and_split_window() {
    use std::collections::BTreeMap;

    let unknown = super::artist_name_key(super::UNKNOWN_ARTIST);
    let mk = |album: &str, aa: bool, artist: &str, mbid: Option<&str>| super::DirectoryCompTrack {
        album_folded: super::fold_text(album),
        has_album_artist: aa,
        artist_key: super::artist_name_key(super::strip_featuring_boundary(artist)),
        release_mbid: mbid.map(str::to_owned),
        release_group_mbid: None,
    };

    // 3 distinct base artists, same album, no ALBUMARTIST -> compilation.
    let mut entries = BTreeMap::new();
    entries.insert(
        "01.flac".to_owned(),
        mk("Summer Mix", false, "Alice feat. Bob", None),
    );
    entries.insert(
        "02.flac".to_owned(),
        mk("Summer Mix", false, "Charlie", None),
    );
    entries.insert("03.flac".to_owned(), mk("Summer Mix", false, "Dana", None));
    assert!(super::directory_is_compilation(&entries, &unknown));

    // Single artist > 60% (4 of 6) -> NOT compilation.
    let mut dominated = BTreeMap::new();
    for i in 0..4 {
        dominated.insert(format!("{i}.flac"), mk("Mix", false, "Alice", None));
    }
    dominated.insert("4.flac".to_owned(), mk("Mix", false, "Bob", None));
    dominated.insert("5.flac".to_owned(), mk("Mix", false, "Charlie", None));
    assert!(!super::directory_is_compilation(&dominated, &unknown));

    // ALBUMARTIST present -> NOT compilation.
    let mut with_aa = entries.clone();
    with_aa.insert("01.flac".to_owned(), mk("Summer Mix", true, "Alice", None));
    assert!(!super::directory_is_compilation(&with_aa, &unknown));

    // Conflicting release_mbid -> NOT compilation.
    let mut conflict = entries.clone();
    conflict.insert(
        "01.flac".to_owned(),
        mk("Summer Mix", false, "Alice", Some("r1")),
    );
    conflict.insert(
        "02.flac".to_owned(),
        mk("Summer Mix", false, "Charlie", Some("r2")),
    );
    assert!(!super::directory_is_compilation(&conflict, &unknown));

    // Sentinel album -> NOT compilation.
    let mut sentinel = BTreeMap::new();
    sentinel.insert(
        "01.flac".to_owned(),
        mk("Unknown Album", false, "Alice", None),
    );
    sentinel.insert(
        "02.flac".to_owned(),
        mk("Unknown Album", false, "Bob", None),
    );
    sentinel.insert(
        "03.flac".to_owned(),
        mk("Unknown Album", false, "Charlie", None),
    );
    assert!(!super::directory_is_compilation(&sentinel, &unknown));

    // The pre-pass stops reading a folder once its entries rule a
    // compilation out: an album artist, a placeholder album or a conflict.
    // Too few entries or one dominant artist never stop it.
    assert!(super::rules_out(&with_aa));
    assert!(super::rules_out(&conflict));
    assert!(super::rules_out(&sentinel));
    assert!(!super::rules_out(&entries));
    assert!(!super::rules_out(&dominated));
    let mut two = entries.clone();
    two.remove("03.flac");
    assert!(!super::rules_out(&two));

    // Folder disc_number extraction works even when all text tags are present.
    let tag = crate::tags::AudioTag {
        title: "Song".to_owned(),
        artist: "Alice feat. Bob".to_owned(),
        album: "Double Album".to_owned(),
        disc_number: 1,
        disc_number_tagged: false,
        ..crate::tags::AudioTag::default()
    };
    let resolved =
        super::resolve_tags_for_path("Artist/Double Album/Disc 2/01 - Song.flac", &tag, true);
    assert_eq!(resolved.disc_number, 2);
    assert_eq!(resolved.album_artist, super::VARIOUS_ARTISTS);
    assert_eq!(
        resolved.earlier_album_artists,
        vec!["Alice feat. Bob", "Alice"]
    );

    // Explicit DISCNUMBER tag wins over folder name.
    let tagged = crate::tags::AudioTag {
        disc_number: 1,
        disc_number_tagged: true,
        ..tag
    };
    let resolved_tagged =
        super::resolve_tags_for_path("Artist/Double Album/Disc 2/01 - Song.flac", &tagged, false);
    assert_eq!(resolved_tagged.disc_number, 1);

    // split_window prefers the nearest directory boundary over midpoint.
    let mut window = super::IndexWindow {
        run_id: "run-1".to_owned(),
        through: ("r1".to_owned(), "B/Album2/02.flac".to_owned()),
        ..super::IndexWindow::default()
    };
    for path in [
        "A/Album1/01.flac",
        "A/Album1/02.flac",
        "B/Album2/01.flac",
        "B/Album2/02.flac",
        "B/Album2/03.flac",
        "B/Album2/04.flac",
    ] {
        window.counters.push((
            ("r1".to_owned(), path.to_owned()),
            super::Counter::Inspected,
            1,
        ));
    }
    let (first, second) = super::split_window(&window).expect("splits");
    assert_eq!(first.through.1, "A/Album1/02.flac");
    assert_eq!(
        second.after.as_ref().map(|(_, p)| p.as_str()),
        Some("A/Album1/02.flac")
    );
}
