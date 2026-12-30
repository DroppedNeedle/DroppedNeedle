use super::helpers::{library_links, titles_agree, titles_agree_at_place};
use crate::collections::sql::LibraryCopyCandidate;

fn candidate(entry: (&str, i64), track: (&str, &str, i64)) -> LibraryCopyCandidate {
    LibraryCopyCandidate {
        entry_id: "entry".to_owned(),
        entry_title: entry.0.to_owned(),
        entry_disc: 1,
        entry_track: Some(entry.1),
        track_id: track.0.to_owned(),
        track_title: track.1.to_owned(),
        track_disc: 1,
        track_number: track.2,
    }
}

/// A credit dropped at the place never beats the same title elsewhere,
/// on the same copy or another edition's, and links only what is left.
#[test]
fn a_loose_match_at_the_place_links_only_when_nothing_strict_does() {
    let entry = ("Opener (feat. Aurora)", 3);
    let one_copy = [
        candidate(entry, ("t3", "Opener (feat. Nightfall)", 3)),
        candidate(entry, ("t9", "Opener (feat. Aurora)", 9)),
    ];
    assert_eq!(
        library_links(&one_copy),
        [("entry".to_owned(), "t9".to_owned())]
    );
    let two_editions = [
        candidate(entry, ("a3", "Opener (feat. Nightfall)", 3)),
        candidate(entry, ("b3", "Opener (feat. Aurora) - Remaster", 3)),
    ];
    assert_eq!(
        library_links(&two_editions),
        [("entry".to_owned(), "b3".to_owned())]
    );
    let loose_only = [
        candidate(("Night & Day", 2), ("t1", "Opener", 1)),
        candidate(("Night & Day", 2), ("t2", "Night and Day", 2)),
    ];
    assert_eq!(
        library_links(&loose_only),
        [("entry".to_owned(), "t2".to_owned())]
    );
    // Elsewhere on the album, a remaster or bonus-track note is let go;
    // another recording's note is not.
    for (entry, linked) in [
        ("Opener - Bonus Track", Some("t5")),
        ("Opener (2026 Remastered)", Some("t5")),
        ("Opener - Remastered 2011", Some("t5")),
        ("Opener - Acoustic Version", None),
    ] {
        let elsewhere = [
            candidate((entry, 12), ("t5", "Opener", 5)),
            candidate((entry, 12), ("t9", "Opener (Live)", 9)),
        ];
        assert_eq!(
            library_links(&elsewhere),
            linked
                .map(|track| ("entry".to_owned(), track.to_owned()))
                .into_iter()
                .collect::<Vec<_>>(),
            "{entry:?}"
        );
    }
    // Punctuation-only titles stay distinct and blank entries stay unlinked.
    let punctuation_only = [
        candidate(("!", 2), ("t1", "?", 1)),
        candidate(("!", 2), ("t2", "!", 2)),
    ];
    assert_eq!(
        library_links(&punctuation_only),
        [("entry".to_owned(), "t2".to_owned())]
    );
    let blank_entry = [
        candidate(("", 1), ("t1", "?", 1)),
        candidate(("", 1), ("t2", "!", 2)),
    ];
    assert_eq!(library_links(&blank_entry), []);
}

#[test]
fn titles_agree_across_typography_and_suffixes() {
    for (entry, track) in [
        ("Opener", "Opener"),
        ("Don’t Stop", "Don't Stop"),
        ("Re-Entry", "Re‐Entry"),
        ("Song", "Song - 2011 Remaster"),
        ("Opener - Live", "Opener (live)"),
        ("CAFÉ", "cafe"),
        ("Song 2011 Remaster", "Song"),
        ("Song (feat. X)", "Song"),
        ("Song (feat. X)", "Song (feat. X) - Remaster"),
        ("What Did We Do", "What Did We Do?"),
        ("Move On!", "Move on"),
        ("Ka Pua U'i", "Ka Pua U\u{02bb}i"),
        ("It\u{00b4}s Raining", "It's Raining"),
        ("the countdown\u{2026}", "the countdown"),
        ("Oh, Happy Day", "Oh Happy Day"),
        ("Opener (SOUND | SPIRIT)", "Opener (SOUND SPIRIT)"),
        ("?", "?"),
        ("!", "!"),
        ("...", "\u{2026}"),
    ] {
        assert!(titles_agree(entry, track), "{entry:?} / {track:?}");
    }
    for (entry, track) in [
        ("Opener (feat. Aurora) (Live)", "Opener (live)"),
        ("Opener [feat. Aurora] - Radio Version", "Opener (radio)"),
        (
            "Second Song (Aurora & Nightfall feat. Opener) - Remix",
            "Second Song (remix)",
        ),
        ("Night & Day", "Night and Day"),
        ("Rock N Roll", "Rock 'n' Roll"),
        ("Dawn / Dusk 12/24", "Dawn/Dusk 12/24"),
        ("Song (feat. A)", "Song (feat. B)"),
        ("Night ＆ Day（feat. Aurora）", "Night and Day"),
        ("It\u{00b4}s Raining", "It's Raining"),
        ("Ka Pua U'i", "Ka Pua U\u{02bb}i"),
    ] {
        assert!(titles_agree_at_place(entry, track), "{entry:?} / {track:?}");
    }
    for (entry, track) in [
        ("Opener", "Second Song"),
        ("", "Second Song"),
        ("Intro", ""),
        ("?", "!"),
        ("Go", "Gone"),
        ("Love", "Lovesong"),
        ("Lovesong", "Love"),
        ("The Song", "Song"),
        ("Opener (Acoustic)", "Opener (Live)"),
        ("Opener (with Strings)", "Opener (Live)"),
        ("Opener (feat. Aurora)", "Opener (Acoustic)"),
    ] {
        assert!(!titles_agree(entry, track), "{entry:?} / {track:?}");
        assert!(
            !titles_agree_at_place(entry, track),
            "{entry:?} / {track:?}"
        );
    }
}
