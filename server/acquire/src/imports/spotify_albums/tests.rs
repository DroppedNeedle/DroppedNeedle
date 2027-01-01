use std::sync::Arc;

use droppedneedle_kernel::runtime_config::ConfigStore;
use droppedneedle_kernel::runtime_config::crypto::Crypto;
use droppedneedle_kernel::runtime_config::sections::MbSourceMode;
use droppedneedle_kernel::test_support::ScratchDir;
use droppedneedle_providers::musicbrainz::models::ReleaseGroupRef;
use droppedneedle_providers::test_support::ScriptedWire;

use super::matching::{
    AlbumTitleMatcher, GroupKind, Proven, TitleMatch, by_isrc, by_search_cached, isrc_search,
    kind_of, pick, prove, title_forms,
};
use super::*;

const MB_ROOT: &str = "http://127.0.0.1:9/musicbrainz/ws/2";
const GROUP_A: &str = "5907a1b0-0000-4000-8000-000000000101";
const GROUP_B: &str = "5907a1b0-0000-4000-8000-000000000102";
const REL_1: &str = "5907a1b0-0000-4000-8000-000000000301";
const REL_2: &str = "5907a1b0-0000-4000-8000-000000000302";
const REL_3: &str = "5907a1b0-0000-4000-8000-000000000303";
const JSON_HEADER: &[(&str, &str)] = &[("content-type", "application/json")];

async fn by_search(
    view: &MusicBrainzView,
    album: &SpotifyAlbum,
) -> Result<BTreeMap<String, Proven>, ProviderError> {
    let reads = IsrcReads {
        view: view.clone(),
        cache: ProviderCacheStore::new(
            droppedneedle_kernel::db::cache::CacheDb::scratch(),
            std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
        ),
        namespace: "test".to_owned(),
        priority: RequestPriority::BackgroundSync,
    };
    by_search_cached(&reads, album).await
}

fn scripted_view(wire: Arc<ScriptedWire>) -> MusicBrainzView {
    let providers = Providers::unpaced(wire);
    let settings = MusicBrainzSettings {
        source_mode: MbSourceMode::Official,
        selected_source_mode: MbSourceMode::Official,
        ..MusicBrainzSettings::default()
    };
    providers.musicbrainz.fixed(
        providers.musicbrainz.source_from(&settings),
        RequestPriority::BackgroundSync,
    )
}

/// The cached ISRC reads over `view`, on a cache of their own.
fn reads(view: &MusicBrainzView) -> IsrcReads {
    IsrcReads {
        view: view.clone(),
        cache: Providers::unpaced(Arc::new(ScriptedWire::new())).cache,
        namespace: "test".to_owned(),
        priority: RequestPriority::BackgroundSync,
    }
}

/// One cached Spotify album proof, read through the batched cache lookup.
async fn known_group(resolver: &AlbumResolver, spotify_id: &str) -> Option<String> {
    resolver
        .known_groups(&[spotify_id.to_owned()])
        .await
        .get(spotify_id)
        .cloned()
}

fn group_ref(primary_type: Option<&str>, secondary_types: &[&str]) -> ReleaseGroupRef {
    ReleaseGroupRef {
        id: GROUP_A.to_owned(),
        title: Some("Sample".to_owned()),
        first_release_date: None,
        primary_type: primary_type.map(str::to_owned),
        primary_type_id: None,
        secondary_types: secondary_types.iter().map(|s| (*s).to_owned()).collect(),
        artist_credit: Vec::new(),
        disambiguation: None,
        genres: Vec::new(),
    }
}

fn search_hit(rel_id: &str, group_id: &str, title: &str, artist: &str, kind: &str) -> String {
    format!(
        r#"{{"id":"{rel_id}","title":"{title}","artist-credit":[{{"name":"{artist}","artist":{{"id":"5907a1b0-0000-4000-8000-000000000401","name":"{artist}"}}}}],"release-group":{{"id":"{group_id}","title":"{title}","primary-type":"{kind}","secondary-types":[]}}}}"#
    )
}

fn release_doc(
    rel_id: &str,
    group_id: &str,
    title: &str,
    kind: &str,
    tracks: &[(&str, Option<&str>, &[&str])],
) -> String {
    let track_json: Vec<String> = tracks
        .iter()
        .enumerate()
        .map(|(index, (rec_title, track_title, isrcs))| {
            let isrcs_json: Vec<String> = isrcs.iter().map(|i| format!(r#""{i}""#)).collect();
            let title_field = match track_title {
                Some(t) => format!(r#""title":"{t}","#),
                None => String::new(),
            };
            format!(
                r#"{{"id":"5907a1b0-0000-4000-8000-00000000050{index}",{title_field}"recording":{{"id":"5907a1b0-0000-4000-8000-00000000060{index}","title":"{rec_title}","isrcs":[{}]}}}}"#,
                isrcs_json.join(",")
            )
        })
        .collect();
    format!(
        r#"{{"id":"{rel_id}","title":"{title}","release-group":{{"id":"{group_id}","title":"{title}","primary-type":"{kind}","secondary-types":[]}},"media":[{{"position":1,"tracks":[{}]}}]}}"#,
        track_json.join(",")
    )
}

#[tokio::test]
async fn title_key_keeps_symbols_distinct_and_blanks_never_match() {
    assert_eq!(title_key("+"), "+");
    assert_eq!(title_key("÷"), "÷");
    assert_ne!(title_key("+"), title_key("÷"));
    assert_eq!(title_key("( )"), "( )");
    assert_eq!(title_key("   "), "");

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Song","releases":[
                {{"id":"{REL_1}","title":"÷","track-count":12,"release-group":{{"id":"{GROUP_A}","title":"÷","primary-type":"Album","secondary-types":[]}}}},
                {{"id":"{REL_2}","title":"","track-count":12,"release-group":{{"id":"{GROUP_A}","title":"","primary-type":"Album","secondary-types":[]}}}}
            ]}}]}}"#
        ),
    );
    let view = scripted_view(wire);

    let mut plus = SpotifyAlbum {
        title: "+".to_owned(),
        artist: "Ed Sheeran".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(12),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    plus.add_isrc("QZAAA2600001");
    assert!(
        by_isrc(&reads(&view), &plus)
            .await
            .expect("mb answers")
            .is_empty(),
        "+ must not match ÷"
    );

    let mut blank = plus.clone();
    blank.title = "   ".to_owned();
    assert!(
        by_isrc(&reads(&view), &blank)
            .await
            .expect("mb answers")
            .is_empty(),
        "blank title must never match"
    );
}

#[test]
fn album_titles_agree_across_subtitles_artist_names_and_ordinals() {
    assert!(same_title("Latitude 42º", "Latitude 42°"));
    assert!(
        !same_title("Album 2: Chill Beats", "Album 2"),
        "non-ISRC title comparison stays strict on colon subtitles"
    );
    assert!(
        !same_title("Part 1: Overture", "Part 1: Finale"),
        "track/listing title comparison must not strip colon subtitles"
    );
    assert_eq!(
        title_key("Symphony Nº 5"),
        title_key("Symphony No. 5"),
        "ordinal sign after a letter stays an ordinal, not a degree"
    );
    assert_eq!(
        title_key("Symphony Nº 5"),
        title_key("Symphony № 5"),
        "ordinal sign after N matches numero sign"
    );

    let album = SpotifyAlbum {
        title: "8 Great Hits Aurora Current".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("compilation".to_owned()),
        total_tracks: Some(8),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    let matcher = AlbumTitleMatcher::new(&album);
    assert_eq!(
        matcher.match_release("8 Great Hits Aurora Current"),
        Some(TitleMatch::Exact)
    );
    assert_eq!(
        matcher.match_release("8 Great Hits"),
        Some(TitleMatch::Loose)
    );
    assert_eq!(
        matcher.match_release("8 Great Hits: Greatest Collection"),
        Some(TitleMatch::Loose)
    );

    let named = SpotifyAlbum {
        title: "Aurora Current".to_owned(),
        ..album.clone()
    };
    let named_matcher = AlbumTitleMatcher::new(&named);
    assert_eq!(
        named_matcher.match_release("Aurora Current"),
        Some(TitleMatch::Exact)
    );
    assert_eq!(
        named_matcher.match_release(""),
        None,
        "a title that is only the artist's name keeps its name"
    );

    let subtitled = SpotifyAlbum {
        title: "Album 2: Chill Beats".to_owned(),
        ..album.clone()
    };
    let sub_matcher = AlbumTitleMatcher::new(&subtitled);
    assert_eq!(
        sub_matcher.match_release("Album 2"),
        Some(TitleMatch::Loose)
    );
    assert_eq!(sub_matcher.match_release("Chill Beats"), None);

    let bare = SpotifyAlbum {
        title: "Album 2".to_owned(),
        ..album.clone()
    };
    let bare_matcher = AlbumTitleMatcher::new(&bare);
    assert_eq!(
        bare_matcher.match_release("Album 2: Chill Beats"),
        Some(TitleMatch::Loose)
    );

    let vol1 = SpotifyAlbum {
        title: "Greatest Hits: Vol. 1".to_owned(),
        ..album.clone()
    };
    assert_eq!(
        AlbumTitleMatcher::new(&vol1).match_release("Greatest Hits: Vol. 2"),
        None,
        "subtitle stripping is strictly one-sided"
    );

    let short_prefix = SpotifyAlbum {
        title: "1: Prologue".to_owned(),
        ..album
    };
    assert_eq!(
        AlbumTitleMatcher::new(&short_prefix).match_release("1"),
        None,
        "single-character prefix before colon is too short to strip"
    );
}

#[tokio::test]
async fn by_isrc_strips_musicbrainz_edition_suffix_and_validates_isrcs() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Signal","releases":[
                {{"id":"{REL_1}","title":"Night Signals (Original Soundtrack)","track-count":12,"release-group":{{"id":"{GROUP_A}","title":"Night Signals","primary-type":"Album","secondary-types":["Soundtrack"]}}}}
            ]}}]}}"#
        ),
    );
    let view = scripted_view(wire.clone());

    let mut album = SpotifyAlbum {
        title: "Night Signals".to_owned(),
        artist: "Various Artists".to_owned(),
        kind: Some("compilation".to_owned()),
        total_tracks: Some(12),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    // Invalid value inserted directly into the pub field must be skipped.
    album.isrcs.insert("BAD OR artist:x".to_owned());
    album.add_isrc("QZAAA2600001");

    let proven = by_isrc(&reads(&view), &album).await.expect("mb answers");
    assert!(
        proven.contains_key(GROUP_A),
        "MB release with trailing edition note should match on ISRC lookup"
    );

    let sent = wire.sent();
    assert_eq!(sent.len(), 1, "invalid ISRC skipped, valid ISRC hits once");
    assert_eq!(sent[0].query("query").as_deref(), Some("isrc:QZAAA2600001"));
    assert_eq!(sent[0].query("limit").as_deref(), Some("25"));

    album.title = "Night Signals: Music From the Series".to_owned();
    let proven = by_isrc(&reads(&view), &album).await.expect("mb answers");
    assert!(
        proven.contains_key(GROUP_A),
        "a subtitle after a colon is a loose ISRC title form"
    );

    let mut trailing_artist = album.clone();
    trailing_artist.title = "Night Signals Aurora Current".to_owned();
    trailing_artist.artist = "Aurora Current".to_owned();
    let proven = by_isrc(&reads(&view), &trailing_artist)
        .await
        .expect("mb answers");
    assert!(
        proven.contains_key(GROUP_A),
        "a trailing copy of the artist's name is a loose ISRC title form"
    );

    let tie_wire = Arc::new(ScriptedWire::new());
    tie_wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Signal","releases":[
                {{"id":"{REL_1}","title":"Night Signals","track-count":12,"release-group":{{"id":"{GROUP_A}","title":"Night Signals","primary-type":"Album","secondary-types":[]}}}},
                {{"id":"{REL_2}","title":"Night Signals: Music From the Series","track-count":12,"release-group":{{"id":"{GROUP_B}","title":"Night Signals: Music From the Series","primary-type":"Album","secondary-types":["Soundtrack"]}}}},
                {{"id":"{REL_3}","title":"Greatest Hits: Vol. 2","track-count":12,"release-group":{{"id":"{GROUP_B}","title":"Greatest Hits: Vol. 2","primary-type":"Album","secondary-types":["Compilation"]}}}}
            ]}}]}}"#
        ),
    );
    let tie_view = scripted_view(tie_wire);

    let mut exact_vs_loose = album.clone();
    exact_vs_loose.title = "Night Signals".to_owned();
    let proven = by_isrc(&reads(&tie_view), &exact_vs_loose)
        .await
        .expect("mb answers");
    assert_eq!(
        proven.keys().cloned().collect::<Vec<_>>(),
        vec![GROUP_A.to_owned()],
        "exact title match must beat loose subtitle match"
    );

    let mut vol_conflict = album.clone();
    vol_conflict.title = "Greatest Hits: Vol. 1".to_owned();
    let proven = by_isrc(&reads(&tie_view), &vol_conflict)
        .await
        .expect("mb answers");
    assert!(
        proven.is_empty(),
        "two different colon subtitles must never match each other"
    );

    let comp_wire = Arc::new(ScriptedWire::new());
    comp_wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Signal","artist-credit":[{{"name":"Foo","artist":{{"id":"5907a1b0-0000-4000-8000-000000000401","name":"Foo"}}}}],"releases":[
                {{"id":"{REL_1}","title":"Foo","status":"Official","date":"1997-02-10","track-count":12,"artist-credit":[{{"name":"Foo","artist":{{"id":"5907a1b0-0000-4000-8000-000000000401","name":"Foo"}}}}],"release-group":{{"id":"{GROUP_A}","title":"Foo","primary-type":"Album","secondary-types":[]}}}}
            ]}}]}}"#
        ),
    );
    let comp_view = scripted_view(comp_wire);

    let mut comp_album = album.clone();
    comp_album.title = "Foo: The Best Of".to_owned();
    comp_album.artist = "Foo".to_owned();
    comp_album.kind = Some("compilation".to_owned());
    let (comp_proven, comp_hits) = isrc_search(&reads(&comp_view), &comp_album)
        .await
        .expect("mb answers");
    let recording_hits: Vec<RecordingSearchHit> =
        comp_hits.into_iter().map(|(_, hit)| hit).collect();
    let own = pick_own_group(&comp_album, &recording_hits);
    assert_eq!(
        (
            comp_proven.is_empty(),
            own.as_ref().map(|group| group.group.as_str())
        ),
        (true, Some(GROUP_A)),
        "loose subtitle match must not prove a compilation as a plain studio album or veto pick_own_group"
    );

    let mut studio_album = comp_album;
    studio_album.kind = Some("album".to_owned());
    let studio_proven = by_isrc(&reads(&comp_view), &studio_album)
        .await
        .expect("mb answers");
    assert!(
        studio_proven.contains_key(GROUP_A),
        "non-compilation albums still prove studio albums via loose subtitle match"
    );
}

#[test]
fn release_group_kind_classifies_compilations_and_studio_albums() {
    let secondary =
        |items: &[&str]| -> Vec<String> { items.iter().map(|item| (*item).to_owned()).collect() };
    assert_eq!(
        kind_of(Some("Album"), &secondary(&[]), false),
        GroupKind::Studio
    );
    assert_eq!(
        kind_of(Some("EP"), &secondary(&[]), false),
        GroupKind::Studio
    );
    assert_eq!(
        kind_of(Some("Single"), &secondary(&[]), false),
        GroupKind::Studio
    );
    assert_eq!(
        kind_of(Some("Album"), &secondary(&["Compilation"]), false),
        GroupKind::Compilation
    );
    assert_eq!(
        kind_of(Some("Album"), &secondary(&["Soundtrack"]), false),
        GroupKind::Compilation
    );
    assert_eq!(
        kind_of(Some("Album"), &secondary(&[]), true),
        GroupKind::Compilation,
        "Various Artists credit makes a plain group a compilation"
    );
    assert_eq!(
        kind_of(Some("Album"), &secondary(&["Live"]), false),
        GroupKind::Other
    );
}

#[test]
fn proven_fits_handles_case_and_soundtracks() {
    let soundtrack = Proven::new(&group_ref(Some("Album"), &["Soundtrack"]));
    assert!(soundtrack.fits(Some("compilation")));
    assert!(soundtrack.fits(Some("COMPILATION")));
    assert!(soundtrack.fits(Some("album")));
    assert!(soundtrack.fits(Some("ALBUM")));
    assert!(!soundtrack.fits(Some("single")));
    assert!(!soundtrack.fits(Some("SINGLE")));

    let compilation = Proven::new(&group_ref(Some("Album"), &["Compilation"]));
    assert!(compilation.fits(Some("Compilation")));
    assert!(!compilation.fits(Some("album")));
    assert!(!compilation.fits(Some("ALBUM")));

    let single = Proven::new(&group_ref(Some("Single"), &[]));
    assert!(single.fits(Some("SINGLE")));
    assert!(!single.fits(Some("ALBUM")));
}

#[tokio::test]
async fn listing_rejects_one_track_single_without_isrcs() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_1, GROUP_A, "Solo Drop", "Aurora Current", "Single")
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Solo Drop",
            "Single",
            &[("Solo Drop", Some("Solo Drop"), &[])],
        ),
    );
    let view = scripted_view(wire);

    let album = SpotifyAlbum {
        title: "Solo Drop".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("single".to_owned()),
        total_tracks: Some(1),
        songs: BTreeSet::from(["Solo Drop".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    assert_eq!(
        prove(&reads(&view), &album).await.expect("mb answers"),
        None,
        "1-track single with zero ISRCs must stay unresolved"
    );
}

#[tokio::test]
async fn listing_requires_known_album_kind() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_1, GROUP_A, "Quiet Harbor", "Aurora Current", "Album")
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Quiet Harbor",
            "Album",
            &[
                ("Low Tide", Some("Low Tide"), &[]),
                ("Undertow", Some("Undertow"), &[]),
            ],
        ),
    );
    let view = scripted_view(wire);

    for kind in [None, Some("unknown".to_owned())] {
        let album = SpotifyAlbum {
            title: "Quiet Harbor".to_owned(),
            artist: "Aurora Current".to_owned(),
            kind: kind.clone(),
            total_tracks: Some(2),
            songs: BTreeSet::from(["Low Tide".to_owned()]),
            isrcs: BTreeSet::new(),
        };
        assert_eq!(
            prove(&reads(&view), &album).await.expect("mb answers"),
            None,
            "kind {kind:?} must not match by listing"
        );
    }
}

#[tokio::test]
async fn listing_rejects_blank_and_symbol_mismatches() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{},{}]}}"#,
            search_hit(REL_1, GROUP_A, "Quiet Harbor", "", "Album"),
            search_hit(REL_2, GROUP_B, "÷", "÷", "Album")
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Quiet Harbor",
            "Album",
            &[("", Some(""), &[]), ("Track Two", Some("Track Two"), &[])],
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_2}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_2,
            GROUP_B,
            "÷",
            "Album",
            &[("÷", Some("÷"), &[]), ("Two", Some("Two"), &[])],
        ),
    );
    let view = scripted_view(wire);

    let blank_artist = SpotifyAlbum {
        title: "Quiet Harbor".to_owned(),
        artist: "   ".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::from(["Track Two".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    assert_eq!(
        prove(&reads(&view), &blank_artist)
            .await
            .expect("mb answers"),
        None,
        "blank artist must not match empty MB artist credit"
    );

    let blank_song = SpotifyAlbum {
        title: "Quiet Harbor".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::from(["   ".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    let wire_song = Arc::new(ScriptedWire::new());
    wire_song.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_1, GROUP_A, "Quiet Harbor", "Aurora Current", "Album")
        ),
    );
    wire_song.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Quiet Harbor",
            "Album",
            &[("", Some(""), &[]), ("Track Two", Some("Track Two"), &[])],
        ),
    );
    assert_eq!(
        prove(&reads(&scripted_view(wire_song)), &blank_song)
            .await
            .expect("mb answers"),
        None,
        "blank song must not match empty MB track title"
    );

    let symbol_mismatch = SpotifyAlbum {
        title: "+".to_owned(),
        artist: "+".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::from(["+".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    assert_eq!(
        prove(&reads(&view), &symbol_mismatch)
            .await
            .expect("mb answers"),
        None,
        "punctuation-only + must not match ÷ in listing"
    );
}

#[tokio::test]
async fn by_search_does_not_let_listing_suppress_isrc_proof() {
    // Part A: Hit 1 of Group A matches by listing, Hit 2 of Group A carries
    // the ISRC, Hit 3 of Group B (a Single) also carries the ISRC.
    // Group A must not be skipped on Hit 2.
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{},{},{}]}}"#,
            search_hit(REL_1, GROUP_A, "Glass Bloom", "Aurora Current", "Album"),
            search_hit(REL_2, GROUP_A, "Glass Bloom", "Aurora Current", "Album"),
            search_hit(REL_3, GROUP_B, "Glass Bloom", "Aurora Current", "Single")
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Glass Bloom",
            "Album",
            &[
                ("Track 1", Some("Track 1"), &[]),
                ("Track 2", Some("Track 2"), &[]),
            ],
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_2}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_2,
            GROUP_A,
            "Glass Bloom",
            "Album",
            &[
                ("Track 1", Some("Track 1"), &["QZAAA2600099"]),
                ("Track 2", Some("Track 2"), &[]),
            ],
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_3}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_3,
            GROUP_B,
            "Glass Bloom",
            "Single",
            &[("Track 1", Some("Track 1"), &["QZAAA2600099"])],
        ),
    );
    let view = scripted_view(wire);

    let mut album = SpotifyAlbum {
        title: "Glass Bloom".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::from(["Track 1".to_owned(), "Track 2".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    album.add_isrc("QZAAA2600099");

    let proven = by_search(&view, &album).await.expect("mb answers");
    assert!(
        proven.contains_key(GROUP_A),
        "Group A must not be suppressed by an earlier listing match"
    );
    assert_eq!(pick(&album, proven).as_deref(), Some(GROUP_A));

    // Part B: Form 1 ("Glass Bloom (Deluxe)") matches Group B by listing,
    // while Form 2 ("Glass Bloom") proves Group A by ISRC.
    let wire_forms = Arc::new(ScriptedWire::new());
    wire_forms.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(
                REL_1,
                GROUP_B,
                "Glass Bloom (Deluxe)",
                "Aurora Current",
                "Album"
            )
        ),
    );
    wire_forms.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_2, GROUP_A, "Glass Bloom", "Aurora Current", "Album")
        ),
    );
    wire_forms.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_B,
            "Glass Bloom (Deluxe)",
            "Album",
            &[
                ("Track 1", Some("Track 1"), &[]),
                ("Track 2", Some("Track 2"), &[]),
            ],
        ),
    );
    wire_forms.answer(
        &format!("{MB_ROOT}/release/{REL_2}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_2,
            GROUP_A,
            "Glass Bloom",
            "Album",
            &[
                ("Track 1", Some("Track 1"), &["QZAAA2600099"]),
                ("Track 2", Some("Track 2"), &[]),
            ],
        ),
    );

    let mut deluxe = album.clone();
    deluxe.title = "Glass Bloom (Deluxe)".to_owned();
    let proven_forms = by_search(&scripted_view(wire_forms), &deluxe)
        .await
        .expect("mb answers");
    assert_eq!(
        pick(&deluxe, proven_forms).as_deref(),
        Some(GROUP_A),
        "ISRC proof on a later title form must win over a listing match on the first"
    );
}

#[tokio::test]
async fn listing_uses_canonical_release_and_track_display_titles() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_1, GROUP_A, "Search Alias", "Aurora Current", "Album")
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Canonical Album",
            "Album",
            &[("First Song", None, &[]), ("Second Song", None, &[])],
        ),
    );
    let view = scripted_view(wire);

    let album = SpotifyAlbum {
        title: "Canonical Album".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::from(["First Song".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    assert_eq!(
        prove(&reads(&view), &album)
            .await
            .expect("mb answers")
            .as_deref(),
        Some(GROUP_A),
        "listing should use release.title and track.display_title()"
    );
}

#[tokio::test]
async fn listing_accepts_single_artist_album_compilation_for_matching_artist() {
    let wire_for = |artist: &str| {
        let wire = Arc::new(ScriptedWire::new());
        wire.answer(
            &format!("{MB_ROOT}/release"),
            200,
            JSON_HEADER,
            format!(
                r#"{{"releases":[{{"id":"{REL_1}","title":"Anthology","artist-credit":[{{"name":"{artist}","artist":{{"id":"5907a1b0-0000-4000-8000-000000000401","name":"{artist}"}}}}],"release-group":{{"id":"{GROUP_A}","title":"Anthology","primary-type":"Album","secondary-types":["Compilation"]}}}}]}}"#
            ),
        );
        wire.answer(
            &format!("{MB_ROOT}/release/{REL_1}"),
            200,
            JSON_HEADER,
            format!(
                r#"{{"id":"{REL_1}","title":"Anthology","release-group":{{"id":"{GROUP_A}","title":"Anthology","primary-type":"Album","secondary-types":["Compilation"]}},"media":[{{"position":1,"tracks":[{{"id":"5907a1b0-0000-4000-8000-000000000501","title":"First Song","recording":{{"id":"5907a1b0-0000-4000-8000-000000000601","title":"First Song","isrcs":[]}}}},{{"id":"5907a1b0-0000-4000-8000-000000000502","title":"Second Song","recording":{{"id":"5907a1b0-0000-4000-8000-000000000602","title":"Second Song","isrcs":[]}}}}]}}]}}"#
            ),
        );
        wire
    };
    let album = |artist: &str| SpotifyAlbum {
        title: "Anthology".to_owned(),
        artist: artist.to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::from(["First Song".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    let positive = wire_for("Aurora Current");
    assert_eq!(
        prove(&reads(&scripted_view(positive)), &album("Aurora Current"))
            .await
            .expect("mb answers")
            .as_deref(),
        Some(GROUP_A),
        "a single-artist Album + Compilation group lists a non-compilation Spotify album"
    );
    let negative = wire_for("Aurora Current");
    assert_eq!(
        prove(&reads(&scripted_view(negative)), &album("Different Artist"))
            .await
            .expect("mb answers"),
        None,
        "the single-artist compilation exception requires the artist to match"
    );
}

#[tokio::test]
async fn cache_key_distinguishes_song_boundaries() {
    let dir = ScratchDir::new("spotify-albums-cache").expect("scratch dir");
    let crypto = Crypto::from_key_bytes(&[7; 32]).expect("crypto");
    let store = ConfigStore::scratch(dir.path(), crypto).expect("config store");
    store
        .save(MusicBrainzSettings {
            source_mode: MbSourceMode::Official,
            selected_source_mode: MbSourceMode::Official,
            ..MusicBrainzSettings::default()
        })
        .await
        .expect("mb settings save");

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_1, GROUP_A, "Boundary Album", "Aurora Current", "Album")
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Boundary Album",
            "Album",
            &[("A B", Some("A B"), &[]), ("C", Some("C"), &[])],
        ),
    );
    let providers = Providers::unpaced(wire);
    let resolver = AlbumResolver::new(&providers, store.live());

    let first = SpotifyAlbum {
        title: "Boundary Album".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::from(["A B".to_owned(), "C".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    assert_eq!(
        resolver
            .resolve(&first, RequestPriority::BackgroundSync)
            .await
            .expect("mb answers")
            .as_deref(),
        Some(GROUP_A)
    );

    let second = SpotifyAlbum {
        songs: BTreeSet::from(["A".to_owned(), "B C".to_owned()]),
        ..first
    };
    assert_eq!(
        resolver
            .resolve(&second, RequestPriority::BackgroundSync)
            .await
            .expect("mb answers"),
        None,
        "songs {{\"A B\", \"C\"}} and {{\"A\", \"B C\"}} must not share a cache key"
    );
}

#[tokio::test]
async fn resolve_for_shares_spotify_album_id_and_caches_studio_flag() {
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto, sections::MbSourceMode};
    use droppedneedle_kernel::test_support::ScratchDir;

    let dir = ScratchDir::new("spotify-albums-id-cache").expect("scratch dir");
    let crypto = Crypto::from_key_bytes(&[9; 32]).expect("crypto");
    let store = ConfigStore::scratch(dir.path(), crypto).expect("config store");
    store
        .save(MusicBrainzSettings {
            source_mode: MbSourceMode::Official,
            selected_source_mode: MbSourceMode::Official,
            ..MusicBrainzSettings::default()
        })
        .await
        .expect("mb settings save");

    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_1, GROUP_A, "Shared Album", "Aurora Current", "Album")
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Shared Album",
            "Album",
            &[
                ("Track One", Some("Track One"), &[]),
                ("Track Two", Some("Track Two"), &[]),
            ],
        ),
    );
    let providers = Providers::unpaced(wire.clone());
    let resolver = AlbumResolver::new(&providers, store.live());

    let playlist_one = SpotifyAlbum {
        title: "Shared Album".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::from(["Track One".to_owned(), "Track Two".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    assert_eq!(
        resolver
            .resolve_for(
                Some("sp-album-1"),
                &playlist_one,
                RequestPriority::BackgroundSync
            )
            .await
            .expect("mb answers")
            .as_deref(),
        Some(GROUP_A)
    );
    let calls_after_first = wire.sent().len();
    assert_eq!(calls_after_first, 2, "search + proof release lookup");
    assert!(
        resolver.is_known_studio_group(GROUP_A).await,
        "studio album must be cached so own_album skips per-track ISRC lookups"
    );

    let playlist_two = SpotifyAlbum {
        songs: BTreeSet::from(["Track One".to_owned()]),
        ..playlist_one
    };
    assert_eq!(
        resolver
            .resolve_for(
                Some("sp-album-1"),
                &playlist_two,
                RequestPriority::BackgroundSync
            )
            .await
            .expect("mb answers")
            .as_deref(),
        Some(GROUP_A)
    );
    assert_eq!(
        wire.sent().len(),
        calls_after_first,
        "same Spotify album ID on a second playlist must hit cache with 0 MB calls"
    );
}

#[tokio::test]
async fn spotify_artists_batches_over_500_ids_and_preserves_24h_miss_ttl() {
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto, sections::MbSourceMode};
    use droppedneedle_kernel::test_support::{ManualClock, ScratchDir};

    let dir = ScratchDir::new("spotify-artists-batch-500").expect("scratch dir");
    let crypto = Crypto::from_key_bytes(&[9; 32]).expect("crypto");
    let store = ConfigStore::scratch(dir.path(), crypto).expect("config store");
    store
        .save(MusicBrainzSettings {
            source_mode: MbSourceMode::Official,
            selected_source_mode: MbSourceMode::Official,
            ..MusicBrainzSettings::default()
        })
        .await
        .expect("mb settings save");

    let clock = Arc::new(ManualClock::at(1_700_000_000_000));
    let wire = Arc::new(ScriptedWire::new());
    let providers = Providers::over_wire(
        wire.clone(),
        clock.clone(),
        droppedneedle_providers::ProviderEndpoints {
            musicbrainz: MB_ROOT.to_owned(),
            ..droppedneedle_providers::ProviderEndpoints::closed()
        },
    );
    let resolver = AlbumResolver::new(&providers, store.live());
    let cancel = CancellationToken::new();

    // Pre-seed 515 valid Spotify artist IDs in cache (spanning two 500-key
    // chunks) and leave 1 miss + 1 live ID to verify URL resolution and
    // 24h miss expiry (`ISRC_POLICY.miss`, not 30d `keep_until`).
    let settings = store
        .live::<MusicBrainzSettings>()
        .read()
        .expect("settings");
    let ns = format!("{}:g{}", settings.source_id, settings.generation);
    let mut ids: Vec<String> = (0..515).map(|i| format!("spArtist{i:04}")).collect();
    for (i, id) in ids.iter().enumerate() {
        let key = CacheKey::new(Source::MusicBrainz, &[&ns, "spotify_artist_proof", id]);
        let artist = ProvenArtist {
            mbid: format!("11111111-1111-4111-8111-{i:012}"),
            name: format!("Artist {i}"),
        };
        providers
            .cache
            .keep(&key, ISRC_POLICY, &Fetched::Found(artist));
    }
    ids.push("spMissed01".to_owned());

    // Queue both answers up front (ScriptedWire retains the last queued
    // answer when queue.len() == 1): call #1 returns 404 (24h miss), call
    // #2 after 25h returns the recovered artist.
    wire.answer(
        &format!("{MB_ROOT}/url"),
        404,
        JSON_HEADER,
        r#"{"error":"Not Found"}"#,
    );
    wire.answer(
        &format!("{MB_ROOT}/url"),
        200,
        JSON_HEADER,
        r#"{"resource":"https://open.spotify.com/artist/spMissed01","relations":[{"type":"free streaming","type-id":"769085a1-c2f7-4c24-a532-2375a77693bd","artist":{"id":"22222222-2222-4222-8222-222222222222","name":"Recovered Artist"}}]}"#,
    );
    let found = resolver
        .spotify_artists(&ids, RequestPriority::BackgroundSync, &cancel)
        .await
        .expect("batch resolves")
        .expect("not cancelled");
    assert_eq!(
        found.len(),
        515,
        "all 515 cached artists decoded across >500 chunks"
    );
    assert_eq!(
        wire.sent().len(),
        1,
        "only the 1 uncached artist dialed out"
    );

    // Immediately repeating hits the 24h negative cache (0 new calls).
    let repeat = resolver
        .spotify_artists(&ids, RequestPriority::BackgroundSync, &cancel)
        .await
        .expect("repeat resolves")
        .expect("not cancelled");
    assert_eq!(repeat.len(), 515);
    assert_eq!(
        wire.sent().len(),
        1,
        "negative cache avoids re-query within 24h"
    );

    // Advance 25 hours (past 24h ISRC_POLICY.miss, well inside 30d keep_until):
    // spMissed01 must be queried again while the 515 hits stay cached.
    clock.advance(25 * 3_600 * 1_000);
    let after_25h = resolver
        .spotify_artists(&ids, RequestPriority::BackgroundSync, &cancel)
        .await
        .expect("post-24h resolves")
        .expect("not cancelled");
    assert_eq!(after_25h.len(), 516, "expired miss must re-query after 24h");
    assert_eq!(
        after_25h.get("spMissed01").map(|a| a.name.as_str()),
        Some("Recovered Artist")
    );
    assert_eq!(wire.sent().len(), 2, "only expired miss dialed out at 25h");
}

async fn album_resolver_fixture(
    dir: &ScratchDir,
    wire: Arc<ScriptedWire>,
    clock: Arc<droppedneedle_kernel::test_support::ManualClock>,
) -> (AlbumResolver, Providers, ConfigStore, String) {
    let crypto = Crypto::from_key_bytes(&[11; 32]).expect("crypto");
    let store = ConfigStore::scratch(dir.path(), crypto).expect("config store");
    store
        .save(MusicBrainzSettings {
            source_mode: MbSourceMode::Official,
            selected_source_mode: MbSourceMode::Official,
            ..MusicBrainzSettings::default()
        })
        .await
        .expect("mb settings save");
    let providers = Providers::over_wire(
        wire,
        clock,
        droppedneedle_providers::ProviderEndpoints {
            musicbrainz: MB_ROOT.to_owned(),
            ..droppedneedle_providers::ProviderEndpoints::closed()
        },
    );
    let settings = store
        .live::<MusicBrainzSettings>()
        .read()
        .expect("settings");
    let namespace = format!("{}:g{}", settings.source_id, settings.generation);
    let resolver = AlbumResolver::new(&providers, store.live());
    (resolver, providers, store, namespace)
}

fn url_answer(resource: &str, relations: &str) -> String {
    format!(r#"{{"resource":"{resource}","relations":[{relations}]}}"#)
}

fn url_batch_answer(entries: &[(&str, &str)]) -> String {
    let urls: Vec<String> = entries
        .iter()
        .map(|(resource, relations)| {
            format!(r#"{{"resource":"{resource}","relations":[{relations}]}}"#)
        })
        .collect();
    format!(r#"{{"urls":[{}]}}"#, urls.join(","))
}

fn relation_group(group_id: &str) -> String {
    format!(
        r#"{{"type":"streaming","type-id":"11111111-1111-4111-8111-111111111111","release-group":{{"id":"{group_id}"}}}}"#
    )
}

fn relation_release(release_id: &str) -> String {
    format!(
        r#"{{"type":"streaming","type-id":"22222222-2222-4222-8222-222222222222","release":{{"id":"{release_id}"}}}}"#
    )
}

#[tokio::test]
async fn spotify_album_urls_proves_single_group_and_caches_positive_hit() {
    let dir = ScratchDir::new("spotify-album-url-single").expect("scratch dir");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let wire = Arc::new(ScriptedWire::new());
    let url = format!("{MB_ROOT}/url");
    wire.answer(
        &url,
        200,
        JSON_HEADER,
        url_answer(
            "https://open.spotify.com/album/spAlbum1/",
            &relation_group(GROUP_A),
        ),
    );
    let (resolver, _providers, _store, _ns) =
        album_resolver_fixture(&dir, wire.clone(), clock.clone()).await;
    let cancel = CancellationToken::new();
    let found = resolver
        .spotify_album_urls(
            &["spAlbum1".to_owned()],
            RequestPriority::BackgroundSync,
            &cancel,
        )
        .await
        .expect("url resolves")
        .expect("not cancelled");
    assert_eq!(found.get("spAlbum1").map(String::as_str), Some(GROUP_A));
    let sent = wire.sent();
    assert_eq!(sent.len(), 1);
    let inc = sent[0].query("inc").unwrap_or_default();
    assert!(
        inc.contains("release-group-rels") && inc.contains("release-rels"),
        "{inc}"
    );
    assert_eq!(
        known_group(&resolver, "spAlbum1").await.as_deref(),
        Some(GROUP_A)
    );
    let repeat = resolver
        .spotify_album_urls(
            &["spAlbum1".to_owned()],
            RequestPriority::BackgroundSync,
            &cancel,
        )
        .await
        .expect("cached url resolves")
        .expect("not cancelled");
    assert_eq!(repeat.get("spAlbum1").map(String::as_str), Some(GROUP_A));
    assert_eq!(wire.sent().len(), 1, "positive cache avoids a second call");
    clock.advance(8 * 24 * 3_600 * 1_000);
    assert_eq!(
        known_group(&resolver, "spAlbum1").await,
        None,
        "the 7-day spotify_album_id proof expires inside the 30-day URL cache"
    );
    let refreshed = resolver
        .spotify_album_urls(
            &["spAlbum1".to_owned()],
            RequestPriority::BackgroundSync,
            &cancel,
        )
        .await
        .expect("url cache hit resolves")
        .expect("not cancelled");
    assert_eq!(refreshed.get("spAlbum1").map(String::as_str), Some(GROUP_A));
    assert_eq!(
        known_group(&resolver, "spAlbum1").await.as_deref(),
        Some(GROUP_A),
        "URL cache hit refreshes spotify_album_id"
    );
    assert_eq!(
        wire.sent().len(),
        1,
        "refreshing spotify_album_id from a URL cache hit dials nothing"
    );
}

#[tokio::test]
async fn spotify_album_urls_accepts_multiple_releases_in_one_group_and_caches_kind() {
    let dir = ScratchDir::new("spotify-album-url-releases").expect("scratch dir");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/url"),
        200,
        JSON_HEADER,
        url_answer(
            "https://open.spotify.com/album/spAlbum2",
            &format!("{},{}", relation_release(REL_1), relation_release(REL_2)),
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(REL_1, GROUP_A, "Sample", "Album", &[("A", None, &[])]),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_2}"),
        200,
        JSON_HEADER,
        release_doc(REL_2, GROUP_A, "Sample", "Album", &[("A", None, &[])]),
    );
    let (resolver, _providers, _store, _ns) =
        album_resolver_fixture(&dir, wire.clone(), clock).await;
    let found = resolver
        .spotify_album_urls(
            &["spAlbum2".to_owned()],
            RequestPriority::BackgroundSync,
            &CancellationToken::new(),
        )
        .await
        .expect("url resolves")
        .expect("not cancelled");
    assert_eq!(found.get("spAlbum2").map(String::as_str), Some(GROUP_A));
    assert!(
        resolver.is_known_studio_group(GROUP_A).await,
        "fetched release caches the group kind"
    );
}

#[tokio::test]
async fn spotify_album_urls_refuses_ambiguous_groups_and_more_than_five_releases() {
    let dir = ScratchDir::new("spotify-album-url-ambiguous").expect("scratch dir");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/url"),
        200,
        JSON_HEADER,
        url_answer(
            "https://open.spotify.com/album/spTie",
            &format!("{},{}", relation_group(GROUP_A), relation_group(GROUP_B)),
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/url"),
        200,
        JSON_HEADER,
        url_answer(
            "https://open.spotify.com/album/spMany",
            &(0..6)
                .map(|n| relation_release(&format!("5907a1b0-0000-4000-8000-0000000009{n:02}")))
                .collect::<Vec<_>>()
                .join(","),
        ),
    );
    let (resolver, _providers, _store, _ns) =
        album_resolver_fixture(&dir, wire.clone(), clock).await;
    let found = resolver
        .spotify_album_urls(
            &["spTie".to_owned()],
            RequestPriority::BackgroundSync,
            &CancellationToken::new(),
        )
        .await
        .expect("tie resolves")
        .expect("not cancelled");
    assert!(found.is_empty(), "two linked groups stay unresolved");
    let before = wire.sent().len();
    let many = resolver
        .spotify_album_urls(
            &["spMany".to_owned()],
            RequestPriority::BackgroundSync,
            &CancellationToken::new(),
        )
        .await
        .expect("many resolves")
        .expect("not cancelled");
    assert!(
        many.is_empty(),
        "more than five linked releases stay unresolved"
    );
    assert_eq!(
        wire.sent().len() - before,
        1,
        "ambiguous many-release link does not fetch releases"
    );
}

#[tokio::test]
async fn spotify_album_urls_transient_error_does_not_poison_miss_cache() {
    let dir = ScratchDir::new("spotify-album-url-transient").expect("scratch dir");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let wire = Arc::new(ScriptedWire::new());
    let url = format!("{MB_ROOT}/url");
    wire.answer(&url, 400, JSON_HEADER, r#"{"error":"bad request"}"#);
    wire.answer(
        &url,
        200,
        JSON_HEADER,
        url_answer(
            "https://open.spotify.com/album/spRetry",
            &relation_group(GROUP_A),
        ),
    );
    let (resolver, _providers, _store, _ns) =
        album_resolver_fixture(&dir, wire.clone(), clock).await;
    let cancel = CancellationToken::new();
    assert!(
        resolver
            .spotify_album_urls(
                &["spRetry".to_owned()],
                RequestPriority::BackgroundSync,
                &cancel,
            )
            .await
            .is_err(),
        "transient outage propagates"
    );
    let found = resolver
        .spotify_album_urls(
            &["spRetry".to_owned()],
            RequestPriority::BackgroundSync,
            &cancel,
        )
        .await
        .expect("retry resolves")
        .expect("not cancelled");
    assert_eq!(found.get("spRetry").map(String::as_str), Some(GROUP_A));
    assert_eq!(wire.sent().len(), 2, "failed batch cached nothing");
}

#[tokio::test]
async fn spotify_album_urls_negative_miss_uses_its_own_cache_key_and_ttl() {
    let dir = ScratchDir::new("spotify-album-url-miss").expect("scratch dir");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let wire = Arc::new(ScriptedWire::new());
    let url = format!("{MB_ROOT}/url");
    wire.answer(
        &url,
        200,
        JSON_HEADER,
        url_answer("https://open.spotify.com/album/spMiss", ""),
    );
    let (resolver, providers, _store, namespace) =
        album_resolver_fixture(&dir, wire.clone(), clock.clone()).await;
    let cancel = CancellationToken::new();
    let found = resolver
        .spotify_album_urls(
            &["spMiss".to_owned()],
            RequestPriority::BackgroundSync,
            &cancel,
        )
        .await
        .expect("miss resolves")
        .expect("not cancelled");
    assert!(found.is_empty());
    assert_eq!(known_group(&resolver, "spMiss").await, None);
    let id_key = CacheKey::new(
        Source::MusicBrainz,
        &[&namespace, "spotify_album_id", "spMiss"],
    );
    assert!(
        providers.cache.get_bytes(&id_key).await.is_none(),
        "negative miss never writes spotify_album_id"
    );
    let repeat = resolver
        .spotify_album_urls(
            &["spMiss".to_owned()],
            RequestPriority::BackgroundSync,
            &cancel,
        )
        .await
        .expect("repeat miss resolves")
        .expect("not cancelled");
    assert!(repeat.is_empty());
    assert_eq!(wire.sent().len(), 1, "negative cache avoids a repeat call");
    clock.advance(25 * 3_600 * 1_000);
    let _ = resolver
        .spotify_album_urls(
            &["spMiss".to_owned()],
            RequestPriority::BackgroundSync,
            &cancel,
        )
        .await
        .expect("expired miss resolves")
        .expect("not cancelled");
    assert_eq!(wire.sent().len(), 2, "expired miss re-queries after 24h");
}

#[tokio::test]
async fn spotify_album_urls_batches_multiple_ids_and_matches_http_forms() {
    let dir = ScratchDir::new("spotify-album-url-batch").expect("scratch dir");
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        1_700_000_000_000,
    ));
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/url"),
        200,
        JSON_HEADER,
        url_batch_answer(&[
            (
                "http://open.spotify.com/album/spBatchA",
                &relation_group(GROUP_A),
            ),
            (
                "https://open.spotify.com/album/spBatchB/",
                &relation_group(GROUP_B),
            ),
        ]),
    );
    let (resolver, _providers, _store, _ns) =
        album_resolver_fixture(&dir, wire.clone(), clock).await;
    let found = resolver
        .spotify_album_urls(
            &["spBatchA".to_owned(), "spBatchB".to_owned()],
            RequestPriority::BackgroundSync,
            &CancellationToken::new(),
        )
        .await
        .expect("batch resolves")
        .expect("not cancelled");
    assert_eq!(found.len(), 2);
    assert_eq!(found.get("spBatchA").map(String::as_str), Some(GROUP_A));
    assert_eq!(found.get("spBatchB").map(String::as_str), Some(GROUP_B));
    assert_eq!(wire.sent().len(), 1, "two ids share one batched /url call");
}

#[tokio::test]
async fn isrc_proof_matches_release_group_title_when_release_title_differs() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Song","releases":[
                {{"id":"{REL_1}","title":"Some Other Release Name","track-count":2,"release-group":{{"id":"{GROUP_A}","title":"Double A","primary-type":"Single","secondary-types":[]}}}}
            ]}}]}}"#
        ),
    );
    let mut album = SpotifyAlbum {
        title: "Double A".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("single".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    album.add_isrc("QZAAA2600001");
    let proven = by_isrc(&reads(&scripted_view(wire)), &album)
        .await
        .expect("mb answers");
    assert!(
        proven.contains_key(GROUP_A),
        "release-group title proves the album"
    );
}

#[tokio::test]
async fn loose_compilation_guard_is_symmetric() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Song","releases":[
                {{"id":"{REL_1}","title":"Foo","track-count":12,"release-group":{{"id":"{GROUP_A}","title":"Foo","primary-type":"Album","secondary-types":["Compilation"]}}}}
            ]}}]}}"#
        ),
    );
    let mut album = SpotifyAlbum {
        title: "Foo: The Best Of".to_owned(),
        artist: "Foo".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(12),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    album.add_isrc("QZAAA2600001");
    let proven = by_isrc(&reads(&scripted_view(wire)), &album)
        .await
        .expect("mb answers");
    assert!(
        proven.is_empty(),
        "non-compilation loose match must not prove a compilation group"
    );
}

#[tokio::test]
async fn by_search_prefilters_hits_and_gates_carries_with_title_matcher() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_1, GROUP_A, "Unrelated Title", "Aurora Current", "Album")
        ),
    );
    let mut album = SpotifyAlbum {
        title: "Glass Bloom".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    album.add_isrc("QZAAA2600099");
    let view = scripted_view(wire.clone());
    let proven = by_search(&view, &album).await.expect("mb answers");
    assert!(proven.is_empty());
    assert_eq!(
        wire.sent().len(),
        1,
        "unrelated search hit never fetches its proof release"
    );

    // Search hit matches by title, but the canonical release/group title
    // does not: the ISRC-carrying branch stays gated by the matcher.
    let gate_wire = Arc::new(ScriptedWire::new());
    gate_wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_1, GROUP_A, "Glass Bloom", "Aurora Current", "Album")
        ),
    );
    gate_wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Canonical Other",
            "Album",
            &[("Track 1", Some("Track 1"), &["QZAAA2600099"])],
        ),
    );
    let proven = by_search(&scripted_view(gate_wire), &album)
        .await
        .expect("mb answers");
    assert!(
        proven.is_empty(),
        "carries branch must require a matching canonical release title"
    );
}

#[tokio::test]
async fn listing_allows_partial_isrcs_on_unmatched_tracks_and_blocks_contradictions() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_1, GROUP_A, "Quiet Harbor", "Aurora Current", "Album")
        ),
    );
    wire.answer(
        &format!("{MB_ROOT}/release/{REL_1}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_1,
            GROUP_A,
            "Quiet Harbor",
            "Album",
            &[
                ("Track One", Some("Track One"), &[]),
                ("Track Two", Some("Track Two"), &["QZAAA2600777"]),
            ],
        ),
    );
    let view = scripted_view(wire);
    let album = SpotifyAlbum {
        title: "Quiet Harbor".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::from(["Track One".to_owned(), "Track Two".to_owned()]),
        isrcs: BTreeSet::new(),
    };
    assert_eq!(
        prove(&reads(&view), &album)
            .await
            .expect("mb answers")
            .as_deref(),
        Some(GROUP_A),
        "a matched track with no ISRCs is allowed even when another track has ISRCs"
    );

    let bad_wire = Arc::new(ScriptedWire::new());
    bad_wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        r#"{"recordings":[]}"#,
    );
    bad_wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"releases":[{}]}}"#,
            search_hit(REL_2, GROUP_A, "Quiet Harbor", "Aurora Current", "Album")
        ),
    );
    bad_wire.answer(
        &format!("{MB_ROOT}/release/{REL_2}"),
        200,
        JSON_HEADER,
        release_doc(
            REL_2,
            GROUP_A,
            "Quiet Harbor",
            "Album",
            &[
                ("Track One", Some("Track One"), &["QZAAA2600888"]),
                ("Track Two", Some("Track Two"), &[]),
            ],
        ),
    );
    let mut with_isrc = album.clone();
    with_isrc.add_isrc("QZAAA2600099");
    assert_eq!(
        prove(&reads(&scripted_view(bad_wire)), &with_isrc)
            .await
            .expect("mb answers"),
        None,
        "a matched playlist song with an ISRC rejects a contradicting MB track ISRC"
    );
}

#[tokio::test]
async fn multi_suffix_title_forms_cap_by_search_queries_at_two() {
    assert!(
        title_forms("Album (Deluxe) [Remastered] - Single")
            .iter()
            .any(|form| form == "Album"),
        "multi-suffix title strips brackets and one dash"
    );
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/release"),
        200,
        JSON_HEADER,
        r#"{"releases":[]}"#,
    );
    let album = SpotifyAlbum {
        title: "Album (Deluxe) [Remastered] - Single".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    let _ = by_search(&scripted_view(wire.clone()), &album)
        .await
        .expect("mb answers");
    let sent = wire.sent();
    assert_eq!(
        sent.len(),
        2,
        "by_search_cached sends at most full + base queries"
    );
    let first = sent[0].query("query").unwrap_or_default();
    let second = sent[1].query("query").unwrap_or_default();
    assert!(first.contains("Deluxe"), "{first}");
    assert!(
        second.contains("Album") && !second.contains("Deluxe"),
        "{second}"
    );
}

#[test]
fn matcher_loose_forms_handle_ampersand_and_apostrophes() {
    let album = SpotifyAlbum {
        title: "Rock & Roll".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(10),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    assert_eq!(
        AlbumTitleMatcher::new(&album).match_release("Rock and Roll"),
        Some(TitleMatch::Loose)
    );
    let apostrophe = SpotifyAlbum {
        title: "Don't Stop".to_owned(),
        ..album
    };
    assert_eq!(
        AlbumTitleMatcher::new(&apostrophe).match_release("Dont Stop"),
        Some(TitleMatch::Loose)
    );
}

#[tokio::test]
async fn second_isrc_disambiguates_ties_and_exact_single_group_breaks_early() {
    let wire = Arc::new(ScriptedWire::new());
    let recording = format!("{MB_ROOT}/recording");
    wire.answer(
        &recording,
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Song","releases":[
                {{"id":"{REL_1}","title":"Sample","track-count":2,"release-group":{{"id":"{GROUP_A}","title":"Sample","primary-type":"Album","secondary-types":[]}}}},
                {{"id":"{REL_2}","title":"Sample","track-count":2,"release-group":{{"id":"{GROUP_B}","title":"Sample","primary-type":"Album","secondary-types":[]}}}}
            ]}}]}}"#
        ),
    );
    wire.answer(
        &recording,
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000202","title":"Song","releases":[
                {{"id":"{REL_3}","title":"Sample","track-count":2,"release-group":{{"id":"{GROUP_B}","title":"Sample","primary-type":"Album","secondary-types":[]}}}}
            ]}}]}}"#
        ),
    );
    let mut album = SpotifyAlbum {
        title: "Sample".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    album.add_isrc("QZAAA2600001");
    album.add_isrc("QZAAA2600002");
    let view = scripted_view(wire.clone());
    let proven = by_isrc(&reads(&view), &album).await.expect("mb answers");
    assert_eq!(pick(&album, proven).as_deref(), Some(GROUP_B));
    assert_eq!(wire.sent().len(), 2, "tie tries the second ISRC");

    let single_wire = Arc::new(ScriptedWire::new());
    single_wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Song","releases":[
                {{"id":"{REL_1}","title":"Sample","track-count":2,"release-group":{{"id":"{GROUP_A}","title":"Sample","primary-type":"Album","secondary-types":[]}}}}
            ]}}]}}"#
        ),
    );
    let proven = by_isrc(&reads(&scripted_view(single_wire.clone())), &album)
        .await
        .expect("mb answers");
    assert_eq!(pick(&album, proven).as_deref(), Some(GROUP_A));
    assert_eq!(
        single_wire.sent().len(),
        1,
        "one exact group breaks early without asking the second ISRC"
    );
}

#[tokio::test]
async fn pick_prefers_official_release_then_matching_artist_credit() {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Song","releases":[
                {{"id":"{REL_1}","title":"Sample","status":"Bootleg","artist-credit":[{{"name":"Aurora Current","artist":{{"id":"5907a1b0-0000-4000-8000-000000000401","name":"Aurora Current"}}}}],"track-count":2,"release-group":{{"id":"{GROUP_A}","title":"Sample","primary-type":"Album","secondary-types":[]}}}},
                {{"id":"{REL_2}","title":"Sample","status":"Official","artist-credit":[{{"name":"Aurora Current","artist":{{"id":"5907a1b0-0000-4000-8000-000000000401","name":"Aurora Current"}}}}],"track-count":2,"release-group":{{"id":"{GROUP_B}","title":"Sample","primary-type":"Album","secondary-types":[]}}}}
            ]}}]}}"#
        ),
    );
    let mut album = SpotifyAlbum {
        title: "Sample".to_owned(),
        artist: "Aurora Current".to_owned(),
        kind: Some("album".to_owned()),
        total_tracks: Some(2),
        songs: BTreeSet::new(),
        isrcs: BTreeSet::new(),
    };
    album.add_isrc("QZAAA2600001");
    let proven = by_isrc(&reads(&scripted_view(wire)), &album)
        .await
        .expect("mb answers");
    assert_eq!(
        pick(&album, proven).as_deref(),
        Some(GROUP_B),
        "Official release wins over Bootleg"
    );

    let artist_wire = Arc::new(ScriptedWire::new());
    artist_wire.answer(
        &format!("{MB_ROOT}/recording"),
        200,
        JSON_HEADER,
        format!(
            r#"{{"recordings":[{{"id":"5907a1b0-0000-4000-8000-000000000201","title":"Song","releases":[
                {{"id":"{REL_1}","title":"Sample","status":"Official","artist-credit":[{{"name":"Other Artist","artist":{{"id":"5907a1b0-0000-4000-8000-000000000402","name":"Other Artist"}}}}],"track-count":2,"release-group":{{"id":"{GROUP_A}","title":"Sample","primary-type":"Album","secondary-types":[]}}}},
                {{"id":"{REL_2}","title":"Sample","status":"Official","artist-credit":[{{"name":"Aurora Current","artist":{{"id":"5907a1b0-0000-4000-8000-000000000401","name":"Aurora Current"}}}}],"track-count":2,"release-group":{{"id":"{GROUP_B}","title":"Sample","primary-type":"Album","secondary-types":[]}}}}
            ]}}]}}"#
        ),
    );
    let proven = by_isrc(&reads(&scripted_view(artist_wire)), &album)
        .await
        .expect("mb answers");
    assert_eq!(
        pick(&album, proven).as_deref(),
        Some(GROUP_B),
        "matching artist credit breaks the tie"
    );
}
