//! Discogs, iTunes, preview (iTunes), LRCLIB and Wikidata
//! clients against the scripted provider wire: the decode of each real
//! wire shape, identity gates, absence, the exact-id artist picture match,
//! LRCLIB's word timing and the lyrics it gives, and each provider's own
//! rate-limit defaults. What every other status becomes is pinned in `providers_core`.

use std::sync::Arc;
use std::time::Duration;

use droppedneedle_catalog::lyrics::candidate_lyrics;
use droppedneedle_library::tags::lyrics::parse_lyrics;
use droppedneedle_providers::executor::Method;
use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
use droppedneedle_providers::{
    PayloadKind, ProviderEndpoints, ProviderError, Providers, RequestPriority, TransportKind,
};
use droppedneedle_providers::{discogs, itunes, lrclib};

const PRIORITY: RequestPriority = RequestPriority::UserInitiated;

const DISCOGS: &str = "http://fake/discogs";
const ITUNES: &str = "http://fake/itunes/search";
const LRCLIB: &str = "http://fake/lrclib/api/get";

/// The providers over `wire`, unpaced, with the catalog family on a fake
/// host the scripted wire answers for.
fn catalog_providers(wire: &Arc<ScriptedWire>) -> Providers {
    Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            discogs: DISCOGS.to_owned(),
            itunes: ITUNES.to_owned(),
            lrclib: "http://fake/lrclib".to_owned(),
            wikidata: "http://fake/data".to_owned(),
            wikipedia: "http://fake/{lang}.wiki".to_owned(),
            commons: "http://fake/commons".to_owned(),
            ..ProviderEndpoints::closed()
        },
    )
}

/// One scripted answer: status, headers, body.
type Answer<'a> = (u16, &'a [(&'a str, &'a str)], &'a str);

/// A wire answering GETs of `url` with each of `answers` in turn.
fn scripted(url: &str, answers: &[Answer<'_>]) -> Arc<ScriptedWire> {
    let wire = Arc::new(ScriptedWire::new());
    for (status, headers, body) in answers {
        wire.answer(url, *status, headers, body.as_bytes().to_vec());
    }
    wire
}

/// A wire that never gets an answer from `url`.
fn unreachable(url: &str) -> Arc<ScriptedWire> {
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        url,
        Scripted::Transport(TransportKind::Connect),
    );
    wire
}

/// How long `row` rests after the last call.
fn resting(providers: &Providers, row: &str) -> Duration {
    providers.limiter(row).expect("rate row").cooling_for()
}

/// Verified against api.discogs.com/releases/{id} on 2026-10-21: tests/fixtures/discogs/release_249504.json.
const DISCOGS_RELEASE: &str = include_str!("../fixtures/discogs/release_249504.json");
/// Verified against api.discogs.com/database/search on 2026-10-21: tests/fixtures/discogs/search_found.json.
const DISCOGS_SEARCH: &str = include_str!("../fixtures/discogs/search_found.json");
/// No results, recorded on 2026-10-21: tests/fixtures/discogs/search_no_results.json.
const DISCOGS_SEARCH_NO_RESULTS: &str = include_str!("../fixtures/discogs/search_no_results.json");
/// Verified against itunes.apple.com/search on 2026-10-20: tests/fixtures/itunes/search_album.json.
const ITUNES_ALBUMS: &str = include_str!("../fixtures/itunes/search_album.json");
/// Verified against itunes.apple.com/search on 2026-10-20: tests/fixtures/itunes/search_track.json.
const ITUNES_SONG: &str = include_str!("../fixtures/itunes/search_track.json");
const LRCLIB_FOUND: &str = include_str!("../fixtures/lrclib/get_found.json");
/// Verified against lrclib.net/api/get/36210 on 2026-11-21: tests/fixtures/lrclib/get_found_words.json.
const LRCLIB_WORDS: &str = include_str!("../fixtures/lrclib/get_found_words.json");

const ENTITY: &str = "http://fake/data/w/api.php";
const EXTRACT: &str = "http://fake/en.wiki/w/api.php";
const CLAIMS: &str = "http://fake/data/w/api.php";
const COMMONS: &str = "http://fake/commons/w/api.php";

fn wb_entity_from_claims(id: &str, claims_json: &str) -> String {
    let mut obj: serde_json::Value =
        serde_json::from_str(claims_json).expect("recorded claims fixture parses");
    obj.as_object_mut()
        .expect("claims fixture is a JSON object")
        .insert("id".to_owned(), serde_json::Value::String(id.to_owned()));
    serde_json::json!({ "entities": { id: obj } }).to_string()
}

fn release_url(id: &str) -> String {
    format!("{DISCOGS}/releases/{id}")
}

/// One catalog call, reduced to whether it found something.
#[derive(Clone, Copy, Debug)]
enum Ask {
    DiscogsRelease,
    ItunesAlbum,
    ItunesPreview,
    ItunesAlbumTracks,
    Lyrics,
    WikidataTitle,
    WikipediaExtract,
    WikidataClaim,
}

impl Ask {
    fn url(self) -> String {
        match self {
            Ask::DiscogsRelease => release_url("1"),
            Ask::ItunesAlbum | Ask::ItunesPreview | Ask::ItunesAlbumTracks => ITUNES.to_owned(),
            Ask::Lyrics => LRCLIB.to_owned(),
            Ask::WikidataTitle => ENTITY.to_owned(),
            Ask::WikipediaExtract => EXTRACT.to_owned(),
            Ask::WikidataClaim => CLAIMS.to_owned(),
        }
    }

    async fn send(self, providers: &Providers) -> Result<bool, ProviderError> {
        match self {
            Ask::DiscogsRelease => providers
                .discogs
                .get_release("1", 1.0, PRIORITY)
                .await
                .map(|found| found.is_some()),
            Ask::ItunesAlbum => providers
                .itunes
                .find_album("A", "B", "US", PRIORITY)
                .await
                .map(|found| found.is_some()),
            Ask::ItunesPreview => providers
                .previews
                .itunes_track_preview("A", "T", PRIORITY)
                .await
                .map(|found| found.is_some()),
            Ask::ItunesAlbumTracks => providers
                .previews
                .itunes_album_tracks("A", "C", 4, PRIORITY)
                .await
                .map(|tracks| !tracks.is_empty()),
            Ask::Lyrics => providers
                .lrclib
                .get_exact_lyrics_at(None, "T", "A", "C", 60, PRIORITY)
                .await
                .map(|lookup| lookup.found),
            Ask::WikidataTitle => providers
                .wikidata
                .wikipedia_title_from_wikidata("Q44190", "en", PRIORITY)
                .await
                .map(|found| found.is_some()),
            Ask::WikipediaExtract => providers
                .wikidata
                .wikipedia_extract("X", "en", PRIORITY)
                .await
                .map(|found| found.is_some()),
            Ask::WikidataClaim => providers
                .wikidata
                .claim_string("Q44190", "P18", PRIORITY)
                .await
                .map(|found| found.is_some()),
        }
    }
}

/// What each recorded answer means once read: the values a page shows, and
/// absence where the provider says "no such".
#[tokio::test]
async fn recorded_catalog_answers_read_as_answered() {
    // Discogs release: unknown fields tolerated, values read.
    let wire = scripted(&release_url("249504"), &[(200, &[], DISCOGS_RELEASE)]);
    let release = catalog_providers(&wire)
        .discogs
        .get_release("249504", 1.0, PRIORITY)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(release.release_id, "249504", "discogs release");
    assert_eq!(
        release.master_id.as_deref(),
        Some("96559"),
        "discogs release"
    );
    assert_eq!(
        release.barcode.as_deref(),
        Some("5012394144777"),
        "discogs release"
    );
    assert_eq!(release.media.len(), 1, "discogs release");
    assert_eq!(
        release.media[0].tracks[0].duration_seconds,
        Some(212.0),
        "discogs release"
    );
    let debug = format!("{release:?}");
    assert!(!debug.contains("images"), "discogs release");
    assert!(!debug.contains("community"), "discogs release");

    // Discogs search.
    let wire = scripted(
        &format!("{DISCOGS}/database/search"),
        &[(200, &[], DISCOGS_SEARCH)],
    );
    let candidates = catalog_providers(&wire)
        .discogs
        .search_releases("Nirvana Nevermind", 5, 1.0, PRIORITY)
        .await
        .unwrap();
    assert_eq!(candidates.len(), 5, "discogs search");
    let first = &candidates[0];
    assert_eq!(first.release_id, "7097051", "discogs search");
    assert_eq!(first.master_id.as_deref(), Some("13814"), "discogs search");
    assert_eq!(first.artist_name, "Nirvana", "discogs search");
    assert_eq!(first.title, "Nevermind", "discogs search");
    assert_eq!(first.year, Some(2015), "discogs search");
    assert_eq!(first.label.as_deref(), Some("DGC"), "discogs search");
    assert_eq!(
        first.catalogue_number.as_deref(),
        Some("424 425-1"),
        "discogs search"
    );
    assert_eq!(
        first.format_summary.as_deref(),
        Some("Vinyl, LP, Album, Reissue, Repress"),
        "discogs search"
    );
    assert_eq!(
        candidates[4].year, None,
        "discogs search: the fifth hit has no year key"
    );

    // Discogs search with no results.
    let wire = scripted(
        &format!("{DISCOGS}/database/search"),
        &[(200, &[], DISCOGS_SEARCH_NO_RESULTS)],
    );
    let candidates = catalog_providers(&wire)
        .discogs
        .search_releases("zxqvjkwpq", 5, 1.0, PRIORITY)
        .await
        .unwrap();
    assert!(candidates.is_empty(), "discogs search with no results");

    // iTunes previews.
    let wire = scripted(ITUNES, &[(200, &[], ITUNES_SONG)]);
    let found = catalog_providers(&wire)
        .previews
        .itunes_track_preview("Nirvana", "Smells Like Teen Spirit", PRIORITY)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.title, "Smells Like Teen Spirit", "itunes preview");
    assert_eq!(found.duration_s, Some(30), "itunes preview");

    // LRCLIB.
    let wire = scripted(LRCLIB, &[(200, &[], LRCLIB_FOUND)]);
    let found = catalog_providers(&wire)
        .lrclib
        .get_exact_lyrics_at(
            None,
            "Bohemian Rhapsody",
            "Queen",
            "A Night at the Opera",
            355,
            PRIORITY,
        )
        .await
        .unwrap();
    assert!(found.found, "lrclib");
    let candidate = found.candidate.unwrap();
    assert_eq!(candidate.provider_id, 19080, "lrclib");
    assert_eq!(candidate.track_name, "Bohemian Rhapsody", "lrclib");
    assert!(candidate.plain_lyrics.is_some(), "lrclib");
    assert!(candidate.synced_lyrics.is_some(), "lrclib");
    assert!(!candidate.instrumental, "lrclib");
    let sent = wire.sent();
    assert_eq!(
        sent[0].query("track_name").as_deref(),
        Some("Bohemian Rhapsody"),
        "lrclib"
    );
    assert_eq!(sent[0].query("duration").as_deref(), Some("355"), "lrclib");

    // Wikidata entity reads its title.
    let wire = scripted(
        ENTITY,
        &[(
            200,
            &[],
            include_str!("../fixtures/wikidata/entity_found.json"),
        )],
    );
    let title = catalog_providers(&wire)
        .wikidata
        .wikipedia_title_from_wikidata("Q44190", "en", PRIORITY)
        .await
        .unwrap();
    assert_eq!(title.as_deref(), Some("Radiohead"), "wikidata entity");

    // A redirected id answers with its target under the target's own id, and
    // the target's title is the one read.
    let wire = scripted(
        CLAIMS,
        &[(
            200,
            &[],
            include_str!("../fixtures/wikidata/entity_redirect.json"),
        )],
    );
    let title = catalog_providers(&wire)
        .wikidata
        .wikipedia_title_from_wikidata("Q13165295", "en", PRIORITY)
        .await
        .unwrap();
    assert_eq!(title.as_deref(), Some("Universe"), "wikidata redirected id");

    // Recorded "no such" answers read as absence: a title with no page, a
    // title no page can carry, a property with no statement, an id that names
    // no entity, a merged item's claims, and a file with no image info.
    let extract = |wire: Arc<ScriptedWire>| async move {
        catalog_providers(&wire)
            .wikidata
            .wikipedia_extract("X", "en", PRIORITY)
            .await
    };
    let missing = include_str!("../fixtures/wikidata/extract_not_found.json");
    assert_eq!(
        extract(scripted(EXTRACT, &[(200, &[], missing)]))
            .await
            .unwrap(),
        None,
        "wikipedia extract not found"
    );
    let invalid = include_str!("../fixtures/wikidata/extract_invalid.json");
    assert_eq!(
        extract(scripted(EXTRACT, &[(200, &[], invalid)]))
            .await
            .unwrap(),
        None,
        "wikipedia extract invalid title"
    );

    let claim = |wire: Arc<ScriptedWire>| async move {
        catalog_providers(&wire)
            .wikidata
            .claim_string("Q44190", "P18", PRIORITY)
            .await
    };
    let no_statement = wb_entity_from_claims(
        "Q44190",
        include_str!("../fixtures/wikidata/claims_no_statement.json"),
    );
    assert_eq!(
        claim(scripted(CLAIMS, &[(200, &[], no_statement.as_str())]))
            .await
            .unwrap(),
        None,
        "wikidata claims, no statement"
    );
    let no_entity = include_str!("../fixtures/wikidata/claims_no_such_entity.json");
    assert_eq!(
        claim(scripted(CLAIMS, &[(200, &[], no_entity)]))
            .await
            .unwrap(),
        None,
        "wikidata claims, no such entity"
    );
    let invalid_id = include_str!("../fixtures/wikidata/claims_invalid_id.json");
    assert_eq!(
        claim(scripted(CLAIMS, &[(200, &[], invalid_id)]))
            .await
            .unwrap(),
        None,
        "wikidata claims, invalid id"
    );
    let p18_entity = wb_entity_from_claims(
        "Q44190",
        include_str!("../fixtures/wikidata/claims_p18_found.json"),
    );
    let wire = scripted(CLAIMS, &[(200, &[], p18_entity.as_str())]);
    wire.answer(
        COMMONS,
        200,
        &[],
        include_str!("../fixtures/wikidata/commons_imageinfo_not_found.json"),
    );
    let image = catalog_providers(&wire)
        .wikidata
        .get_artist_image("Q44190", PRIORITY)
        .await
        .unwrap();
    assert_eq!(image, None, "commons file without image info");

    // An artist whose link names a merged item still gets its picture in one
    // Wikidata call via `wbgetentities` with `redirects=yes` returning the
    // target entity (`Q1`) directly.
    let redirected_claims = wb_entity_from_claims(
        "Q1",
        include_str!("../fixtures/wikidata/claims_redirect_target_p18.json"),
    );
    let wire = scripted(CLAIMS, &[(200, &[], redirected_claims.as_str())]);
    wire.answer(
        COMMONS,
        200,
        &[],
        include_str!("../fixtures/wikidata/commons_imageinfo_found.json"),
    );
    let image = catalog_providers(&wire)
        .wikidata
        .get_artist_image("Q13165295", PRIORITY)
        .await
        .unwrap();
    assert!(image.is_some(), "merged item");
    let sent = wire.sent();
    let entity_calls: Vec<_> = sent
        .iter()
        .filter(|request| request.query("action").as_deref() == Some("wbgetentities"))
        .map(|request| (request.query("ids"), request.query("redirects")))
        .collect();
    assert_eq!(
        entity_calls,
        [(Some("Q13165295".to_owned()), Some("yes".to_owned()))],
        "merged item resolves in one wbgetentities call"
    );
    assert_eq!(
        sent.last()
            .and_then(|request| request.query("titles"))
            .as_deref(),
        Some("File:NASA-HS201427a-HubbleUltraDeepField2014-20140603.jpg"),
        "merged item"
    );
}

/// An answer missing its identity, too large, or not naming the one entity
/// asked for is unusable, with the payload kind that says why.
#[tokio::test]
async fn catalog_answers_without_their_identity_are_unusable() {
    let lrclib_base = r#"{"id": 42, "trackName": "T", "artistName": "A",
        "albumName": "C", "duration": 120.0, "instrumental": true}"#;
    let long_text = "x".repeat(lrclib::MAX_LYRICS_CHARACTERS + 1);
    let rows: Vec<(&str, Ask, String, PayloadKind)> = vec![
        (
            "discogs release id 0",
            Ask::DiscogsRelease,
            r#"{"id": 0, "title": "No Identity"}"#.to_owned(),
            PayloadKind::Contract,
        ),
        (
            "discogs release without a title",
            Ask::DiscogsRelease,
            r#"{"id": 5, "title": ""}"#.to_owned(),
            PayloadKind::Contract,
        ),
        (
            "lrclib id 0",
            Ask::Lyrics,
            lrclib_base.replace("42", "0"),
            PayloadKind::Contract,
        ),
        (
            "lrclib blank track name",
            Ask::Lyrics,
            lrclib_base.replace("\"T\"", "\"  \""),
            PayloadKind::Contract,
        ),
        (
            "lrclib empty artist",
            Ask::Lyrics,
            lrclib_base.replace("\"A\"", "\"\""),
            PayloadKind::Contract,
        ),
        (
            "lrclib empty album",
            Ask::Lyrics,
            lrclib_base.replace("\"C\"", "\"\""),
            PayloadKind::Contract,
        ),
        (
            "lrclib zero duration",
            Ask::Lyrics,
            lrclib_base.replace("120.0", "0.0"),
            PayloadKind::Contract,
        ),
        (
            "lrclib body over the byte cap",
            Ask::Lyrics,
            "x".repeat(lrclib::MAX_LYRICS_BYTES + 1),
            PayloadKind::TooLarge,
        ),
        (
            "lrclib lyrics over the character cap",
            Ask::Lyrics,
            format!(
                r#"{{"id": 1, "trackName": "T", "artistName": "A", "albumName": "C",
            "duration": 60.0, "instrumental": false, "plainLyrics": "{long_text}"}}"#
            ),
            PayloadKind::Contract,
        ),
        (
            "wikidata answer with no entity",
            Ask::WikidataTitle,
            r#"{"entities": {}}"#.to_owned(),
            PayloadKind::Decode,
        ),
        (
            "wikidata answer with two entities, neither the one asked",
            Ask::WikidataTitle,
            r#"{"entities": {"Q1": {"id": "Q1"}, "Q2": {"id": "Q2"}}}"#.to_owned(),
            PayloadKind::Decode,
        ),
        (
            "wikidata API error that names no missing entity",
            Ask::WikidataClaim,
            r#"{"error": {"code": "maxlag"}}"#.to_owned(),
            PayloadKind::Contract,
        ),
    ];
    for (case, ask, body, kind) in rows {
        let wire = scripted(&ask.url(), &[(200, &[], body.as_str())]);
        let error = ask.send(&catalog_providers(&wire)).await.expect_err(case);
        assert!(
            matches!(&error, ProviderError::Payload { kind: got, .. } if *got == kind),
            "{case}: {error:?}"
        );
    }
}

/// LRCLIB's exact answer to `body`, which must be found.
async fn lrclib_candidate(body: &str) -> lrclib::LyricsCandidate {
    let wire = scripted(LRCLIB, &[(200, &[], body)]);
    let found = catalog_providers(&wire)
        .lrclib
        .get_exact_lyrics_at(None, "T", "A", "C", 60, PRIORITY)
        .await
        .unwrap();
    found.candidate.filter(|_| found.found).expect("found")
}

/// A record's lyricsfile gives word timing only when LRCLIB marks it
/// word-synced, it is version 1.0, some line has words, and it reads under
/// the YAML budget: no alias or anchor, not too deep, no duplicate key,
/// strict indentation. Otherwise the record is still found with its synced
/// text.
#[tokio::test]
async fn lrclib_word_timing_comes_only_from_a_safe_lyricsfile() {
    let candidate = lrclib_candidate(LRCLIB_WORDS).await;
    let words = candidate.word_synced.expect("recorded word timing");
    assert_eq!(words.lines.len(), 40, "recorded");
    let first = &words.lines[0];
    assert_eq!(
        (first.start_ms, first.end_ms),
        (200, Some(4020)),
        "recorded"
    );
    assert_eq!(first.words.len(), 8, "recorded");
    assert_eq!(
        first.words[1],
        lrclib::SyncedWord {
            text: "la ".to_owned(),
            start_ms: 399,
            end_ms: None
        },
        "recorded"
    );
    assert_eq!(
        first
            .words
            .iter()
            .map(|word| word.text.as_str())
            .collect::<String>(),
        first.text,
        "recorded: the words join to the line"
    );

    let line = "- text: la la\n  start_ms: 1000\n  end_ms: 2000\n  words:\n  - text: 'la '\n    start_ms: 1000\n  - text: la\n    start_ms: 1500\n";
    let deep = format!("  extra: {}1{}\n", "[".repeat(10), "]".repeat(10));
    // Each case: name, `hasWordSync`, lyricsfile, whether it gives word timing.
    let cases: Vec<(&str, bool, String, bool)> = vec![
        (
            "plain",
            true,
            format!("version: '1.0'\nlines:\n{line}"),
            true,
        ),
        (
            "alias and anchor",
            true,
            format!("version: '1.0'\nlines:\n- &line\n  {}- *line\n", &line[2..]),
            false,
        ),
        (
            "anchor",
            true,
            format!("version: '1.0'\nlines:\n- &line\n  {}", &line[2..]),
            false,
        ),
        (
            "over depth",
            true,
            format!("version: '1.0'\nlines:\n{line}{deep}"),
            false,
        ),
        (
            "duplicate key",
            true,
            format!("version: '1.0'\nlines:\n{line}  note: a\n  note: b\n"),
            false,
        ),
        (
            "under-indented quoted continuation",
            true,
            format!(
                "version: '1.0'\nlines:\n{}",
                line.replacen("la la", "\"la\nla\"", 1)
            ),
            false,
        ),
        (
            "tab before quoted continuation",
            true,
            format!(
                "version: '1.0'\nlines:\n{}",
                line.replacen("la la", "\"la\n\tla\"", 1)
            ),
            false,
        ),
        (
            "version 2.0",
            true,
            format!("version: '2.0'\nlines:\n{line}"),
            false,
        ),
        (
            "not marked word-synced",
            false,
            format!("version: '1.0'\nlines:\n{line}"),
            false,
        ),
        (
            "no line with words",
            true,
            "version: '1.0'\nlines:\n- text: la la\n  start_ms: 1000\n  end_ms: 2000\n".to_owned(),
            false,
        ),
    ];
    let mut wrong = Vec::new();
    for (case, has_word_sync, lyricsfile, timed) in cases {
        let body = serde_json::json!({
            "id": 7, "trackName": "T", "artistName": "A", "albumName": "C",
            "duration": 60.0, "instrumental": false, "hasWordSync": has_word_sync,
            "syncedLyrics": "[00:01.00] la la", "lyricsfile": lyricsfile,
        })
        .to_string();
        let candidate = lrclib_candidate(&body).await;
        assert!(candidate.synced_lyrics.is_some(), "{case}");
        if candidate.word_synced.is_some() != timed {
            wrong.push(case);
        }
    }
    assert!(wrong.is_empty(), "word timing read wrongly: {wrong:?}");
}

/// An answer with word timing gives lyrics with word cues; one without
/// gives the lines its synced text always gave.
#[tokio::test]
async fn lrclib_word_timing_reaches_the_lyrics() {
    let candidate = lrclib_candidate(LRCLIB_WORDS).await;
    let lyrics = candidate_lyrics(&candidate).unwrap().expect("lyrics");
    let lines = lyrics.main.lines();
    assert_eq!(lines.len(), 40, "word-synced");
    assert_eq!(lines[0].text(), "la la la la la la la la", "word-synced");
    assert_eq!(
        (lines[0].start_ms(), lines[0].end_ms()),
        (Some(200), Some(4020)),
        "word-synced"
    );
    let cues = lines[0].cue_lines()[0].cues();
    assert_eq!(cues.len(), 8, "word-synced");
    assert_eq!(
        (cues[1].start_ms(), cues[1].end_ms()),
        (399, 916),
        "word-synced"
    );
    assert_eq!(
        (cues[1].byte_start(), cues[1].byte_end()),
        (3, 4),
        "word-synced"
    );
    assert_eq!(cues[7].end_ms(), 4020, "word-synced: the line's end");

    let candidate = lrclib_candidate(LRCLIB_FOUND).await;
    assert_eq!(candidate.word_synced, None, "line-synced");
    let lyrics = candidate_lyrics(&candidate).unwrap().expect("lyrics");
    assert_eq!(
        Some(lyrics.clone()),
        parse_lyrics(
            candidate.plain_lyrics.as_deref(),
            candidate.synced_lyrics.as_deref()
        )
        .unwrap(),
        "line-synced"
    );
    assert!(
        lyrics
            .main
            .lines()
            .iter()
            .all(|line| line.cue_lines().is_empty()),
        "line-synced"
    );
}

/// How a scripted catalog call is answered.
enum Reply {
    Status(u16, &'static [(&'static str, &'static str)], &'static str),
    Unreachable,
}

/// The rest a rate row must be in after the call.
enum Rest {
    /// At least 59 seconds: a minute, less the time the call took.
    AMinute(&'static str),
    /// More than the first and at most the second number of seconds.
    Within(&'static str, u64, u64),
}

struct StatusRow {
    case: &'static str,
    ask: Ask,
    reply: Reply,
    expect: fn(&Result<bool, ProviderError>) -> bool,
    rest: Option<Rest>,
}

/// Each provider's 404 is absence and its own 429 rest default and cap hold;
/// every other status keeps its own meaning. Before, some providers read any
/// status but 200 and 429 (or 404) as an unusable answer or a transport failure.
#[tokio::test(start_paused = true)]
async fn catalog_statuses_keep_their_meaning() {
    let rows = [
        StatusRow {
            case: "discogs 429 with a wait",
            ask: Ask::DiscogsRelease,
            reply: Reply::Status(429, &[("retry-after", "7")], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { retry_after: Some(wait), .. }) if *wait == Duration::from_secs(7)),
            rest: None,
        },
        StatusRow {
            case: "discogs 429 without a wait rests a minute",
            ask: Ask::DiscogsRelease,
            reply: Reply::Status(429, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { .. })),
            rest: Some(Rest::AMinute(discogs::SOURCE)),
        },
        StatusRow {
            case: "discogs 429 with an unreadable wait rests a minute",
            ask: Ask::DiscogsRelease,
            reply: Reply::Status(429, &[("retry-after", "junk")], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { .. })),
            rest: Some(Rest::AMinute(discogs::SOURCE)),
        },
        StatusRow {
            case: "discogs 500",
            ask: Ask::DiscogsRelease,
            reply: Reply::Status(500, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::Server { status: 500, .. })),
            rest: None,
        },
        StatusRow {
            case: "discogs unreachable",
            ask: Ask::DiscogsRelease,
            reply: Reply::Unreachable,
            expect: |r| matches!(r, Err(ProviderError::Transport { .. })),
            rest: None,
        },
        StatusRow {
            case: "discogs bad json",
            ask: Ask::DiscogsRelease,
            reply: Reply::Status(200, &[], "not-json"),
            expect: |r| {
                matches!(
                    r,
                    Err(ProviderError::Payload {
                        kind: PayloadKind::Decode,
                        ..
                    })
                )
            },
            rest: None,
        },
        StatusRow {
            case: "discogs 418",
            ask: Ask::DiscogsRelease,
            reply: Reply::Status(418, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::BadRequest { status: 418, .. })),
            rest: None,
        },
        StatusRow {
            case: "discogs 404 is absence",
            ask: Ask::DiscogsRelease,
            reply: Reply::Status(404, &[], "{}"),
            expect: |r| matches!(r, Ok(false)),
            rest: None,
        },
        StatusRow {
            case: "itunes 429 with a wait",
            ask: Ask::ItunesAlbum,
            reply: Reply::Status(429, &[("retry-after", "9")], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { retry_after: Some(wait), .. }) if *wait == Duration::from_secs(9)),
            rest: None,
        },
        StatusRow {
            case: "itunes 429 without a wait rests a minute",
            ask: Ask::ItunesAlbum,
            reply: Reply::Status(429, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { .. })),
            rest: Some(Rest::AMinute(itunes::SOURCE)),
        },
        StatusRow {
            case: "itunes 500",
            ask: Ask::ItunesAlbum,
            reply: Reply::Status(500, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::Server { status: 500, .. })),
            rest: None,
        },
        StatusRow {
            case: "itunes 403",
            ask: Ask::ItunesAlbum,
            reply: Reply::Status(403, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::Forbidden { .. })),
            rest: None,
        },
        StatusRow {
            case: "itunes 404 is absence",
            ask: Ask::ItunesAlbum,
            reply: Reply::Status(404, &[], "{}"),
            expect: |r| matches!(r, Ok(false)),
            rest: None,
        },
        StatusRow {
            case: "itunes bad json",
            ask: Ask::ItunesAlbum,
            reply: Reply::Status(200, &[], "<html>"),
            expect: |r| {
                matches!(
                    r,
                    Err(ProviderError::Payload {
                        kind: PayloadKind::Decode,
                        ..
                    })
                )
            },
            rest: None,
        },
        StatusRow {
            case: "itunes preview 429 without a wait rests a minute",
            ask: Ask::ItunesPreview,
            reply: Reply::Status(429, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { .. })),
            rest: Some(Rest::AMinute(itunes::SOURCE)),
        },
        StatusRow {
            case: "itunes album tracks 404 is absence",
            ask: Ask::ItunesAlbumTracks,
            reply: Reply::Status(404, &[], "{}"),
            expect: |r| matches!(r, Ok(false)),
            rest: None,
        },
        StatusRow {
            case: "itunes preview bad json",
            ask: Ask::ItunesPreview,
            reply: Reply::Status(200, &[], "nope"),
            expect: |r| {
                matches!(
                    r,
                    Err(ProviderError::Payload {
                        kind: PayloadKind::Decode,
                        ..
                    })
                )
            },
            rest: None,
        },
        StatusRow {
            case: "lrclib 404 is absence",
            ask: Ask::Lyrics,
            reply: Reply::Status(
                404,
                &[],
                include_str!("../fixtures/lrclib/get_not_found.json"),
            ),
            expect: |r| matches!(r, Ok(false)),
            rest: None,
        },
        StatusRow {
            case: "lrclib 429 wait past thirty seconds is held to thirty",
            ask: Ask::Lyrics,
            reply: Reply::Status(429, &[("retry-after", "45")], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { retry_after: Some(wait), .. }) if *wait == Duration::from_secs(30)),
            rest: None,
        },
        StatusRow {
            case: "lrclib 429 without a wait rests two seconds",
            ask: Ask::Lyrics,
            reply: Reply::Status(429, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { .. })),
            rest: Some(Rest::Within(lrclib::SOURCE, 1, 2)),
        },
        StatusRow {
            case: "lrclib 500",
            ask: Ask::Lyrics,
            reply: Reply::Status(500, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::Server { status: 500, .. })),
            rest: None,
        },
        StatusRow {
            case: "lrclib 503",
            ask: Ask::Lyrics,
            reply: Reply::Status(
                503,
                &[("retry-after", "1")],
                include_str!("../fixtures/lrclib/get_busy.json"),
            ),
            expect: |r| matches!(r, Err(ProviderError::Unavailable { .. })),
            rest: None,
        },
        StatusRow {
            case: "lrclib 400",
            ask: Ask::Lyrics,
            reply: Reply::Status(400, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::BadRequest { status: 400, .. })),
            rest: None,
        },
        StatusRow {
            case: "lrclib bad json",
            ask: Ask::Lyrics,
            reply: Reply::Status(200, &[], "nope"),
            expect: |r| {
                matches!(
                    r,
                    Err(ProviderError::Payload {
                        kind: PayloadKind::Decode,
                        ..
                    })
                )
            },
            rest: None,
        },
        StatusRow {
            case: "wikipedia extract 404 is absence",
            ask: Ask::WikipediaExtract,
            reply: Reply::Status(404, &[], "{}"),
            expect: |r| matches!(r, Ok(false)),
            rest: None,
        },
        StatusRow {
            case: "wikipedia extract 500",
            ask: Ask::WikipediaExtract,
            reply: Reply::Status(500, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::Server { status: 500, .. })),
            rest: None,
        },
        StatusRow {
            case: "wikipedia extract 403",
            ask: Ask::WikipediaExtract,
            reply: Reply::Status(403, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::Forbidden { .. })),
            rest: None,
        },
        StatusRow {
            case: "wikipedia extract bad json",
            ask: Ask::WikipediaExtract,
            reply: Reply::Status(200, &[], "nope"),
            expect: |r| {
                matches!(
                    r,
                    Err(ProviderError::Payload {
                        kind: PayloadKind::Decode,
                        ..
                    })
                )
            },
            rest: None,
        },
        StatusRow {
            case: "wikipedia extract unreachable",
            ask: Ask::WikipediaExtract,
            reply: Reply::Unreachable,
            expect: |r| matches!(r, Err(ProviderError::Transport { .. })),
            rest: None,
        },
        StatusRow {
            case: "wikidata entity 429 with a wait",
            ask: Ask::WikidataTitle,
            reply: Reply::Status(429, &[("retry-after", "7")], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { retry_after: Some(wait), .. }) if *wait == Duration::from_secs(7)),
            rest: None,
        },
        StatusRow {
            case: "wikipedia extract 429 without a wait rests a minute",
            ask: Ask::WikipediaExtract,
            reply: Reply::Status(429, &[], "{}"),
            expect: |r| matches!(r, Err(ProviderError::RateLimited { .. })),
            rest: Some(Rest::AMinute("wikimedia-api")),
        },
    ];
    for row in rows {
        let wire = match row.reply {
            Reply::Status(status, headers, body) => {
                scripted(&row.ask.url(), &[(status, headers, body)])
            }
            Reply::Unreachable => unreachable(&row.ask.url()),
        };
        let providers = catalog_providers(&wire);
        let outcome = row.ask.send(&providers).await;
        assert!((row.expect)(&outcome), "{}: {outcome:?}", row.case);
        match row.rest {
            Some(Rest::AMinute(rate_row)) => {
                let rest = resting(&providers, rate_row);
                assert!(
                    rest >= Duration::from_secs(59),
                    "{}: rests {rest:?}",
                    row.case
                );
            }
            Some(Rest::Within(rate_row, above, at_most)) => {
                let rest = resting(&providers, rate_row);
                assert!(
                    rest > Duration::from_secs(above) && rest <= Duration::from_secs(at_most),
                    "{}: rests {rest:?}",
                    row.case
                );
            }
            None => {}
        }
    }
}

/// The "Get it" link names the album asked for, or there is none. The recorded
/// search for Nevermind holds no Nevermind by Nirvana: its rows by other
/// artists, tribute albums included, fail the artist gate, and Nirvana's own
/// "MTV Unplugged In New York" fails the title gate.
#[tokio::test]
async fn itunes_link_names_the_album_asked_for_or_none() {
    let wire = scripted(ITUNES, &[(200, &[], ITUNES_ALBUMS)]);
    let found = catalog_providers(&wire)
        .itunes
        .find_album("Nirvana", "Nevermind", "US", PRIORITY)
        .await
        .unwrap();
    assert_eq!(found, None);
    let sent = wire.sent();
    assert_eq!(sent[0].query("term").as_deref(), Some("Nirvana Nevermind"));
    assert_eq!(sent[0].query("country").as_deref(), Some("US"));

    let wire = scripted(ITUNES, &[(200, &[], ITUNES_ALBUMS)]);
    let found = catalog_providers(&wire)
        .itunes
        .find_album("Nirvana", "Nirvana", "US", PRIORITY)
        .await
        .unwrap()
        .expect("the self-titled record is in the answer");
    assert_eq!(found.collection_name, "Nirvana");
    assert!(found.url.starts_with("https://music.apple.com/us/album/"));

    assert!(itunes::token_set_ratio("Nirvana", "Piano Tribute Players") < 80.0);
}

/// iTunes previews tell an empty answer from an unreachable upstream.
#[tokio::test(start_paused = true)]
async fn preview_answers_tell_absence_from_refusal() {
    let wire = scripted(ITUNES, &[(200, &[], ITUNES_SONG)]);
    let found = catalog_providers(&wire)
        .previews
        .itunes_track_preview("Nirvana", "Smells Like Teen Spirit", PRIORITY)
        .await
        .unwrap();
    assert_eq!(
        found.unwrap().title,
        "Smells Like Teen Spirit",
        "itunes hit"
    );

    let wire = scripted(ITUNES, &[(200, &[], r#"{"resultCount":0,"results":[]}"#)]);
    let found = catalog_providers(&wire)
        .previews
        .itunes_track_preview("Nirvana", "No Such Track", PRIORITY)
        .await
        .unwrap();
    assert_eq!(found, None, "itunes empty");

    let wire = unreachable(ITUNES);
    let found = catalog_providers(&wire)
        .previews
        .itunes_track_preview("Nirvana", "Smells Like Teen Spirit", PRIORITY)
        .await;
    assert!(found.is_err(), "itunes dead must error, got {found:?}");
}

#[tokio::test]
async fn wikidata_quirk_bio_hop() {
    // A Wikidata URL hops entity -> sitelink -> extract.
    let entity = include_str!("../fixtures/wikidata/entity_found.json");
    let page = include_str!("../fixtures/wikidata/extract_found.json");
    let wire = scripted(ENTITY, &[(200, &[], entity)]);
    wire.answer(EXTRACT, 200, &[], page);
    let found = catalog_providers(&wire)
        .wikidata
        .get_bio_extract("https://www.wikidata.org/wiki/Q44190", "en", PRIORITY)
        .await
        .unwrap();
    assert_eq!(
        found.as_deref(),
        Some("Placeholder intro text for the Radiohead article.")
    );
    let sent = wire.sent();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].url.as_str().starts_with(ENTITY));
    assert_eq!(sent[0].query("action").as_deref(), Some("wbgetentities"));
    assert_eq!(sent[0].query("ids").as_deref(), Some("Q44190"));
    assert!(sent[1].url.as_str().starts_with(EXTRACT));
    assert_eq!(sent[1].query("titles").as_deref(), Some("Radiohead"));

    // A Wikipedia URL skips the entity hop, and its title is sent decoded
    // (encoded once by the query, never twice).
    let wire = scripted(EXTRACT, &[(200, &[], page)]);
    let found = catalog_providers(&wire)
        .wikidata
        .get_bio_extract(
            "https://en.wikipedia.org/wiki/Sigur_R%C3%B3s",
            "en",
            PRIORITY,
        )
        .await
        .unwrap();
    assert!(found.is_some());
    let sent = wire.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].query("titles").as_deref(), Some("Sigur_Rós"));
}

/// An artist's picture is found by exact id, never by name: only the one
/// item whose MusicBrainz artist id (P434) is the artist's matches, and only
/// a plain positive integer is taken as its Apple Music artist id (P2850).
#[tokio::test]
async fn wikidata_artist_picture_matches_by_exact_id() {
    const NIRVANA: &str = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";
    let hits = |total: u64, titles: &[&str]| {
        let search: Vec<_> = titles
            .iter()
            .map(|title| serde_json::json!({"ns": 0, "title": title, "pageid": 1}))
            .collect();
        serde_json::json!({"query": {"searchinfo": {"totalhits": total}, "search": search}})
            .to_string()
    };
    let searches = [
        (
            "one hit",
            include_str!("../fixtures/wikidata/search_p434.json").to_owned(),
            Some("Q11649"),
        ),
        (
            "no hit",
            include_str!("../fixtures/wikidata/search_p434_no_hits.json").to_owned(),
            None,
        ),
        ("two hits", hits(2, &["Q11649", "Q2"]), None),
        ("one hit of several", hits(3, &["Q11649"]), None),
        (
            "a hit that is not an item",
            hits(1, &["Property:P434"]),
            None,
        ),
    ];
    for (name, body, item) in searches {
        let wire = scripted(CLAIMS, &[(200, &[], body.as_str())]);
        let found = catalog_providers(&wire)
            .wikidata
            .item_for_musicbrainz_artist(NIRVANA, PRIORITY)
            .await
            .unwrap();
        assert_eq!(found.as_deref(), item, "{name}");
        assert_eq!(
            wire.sent()[0].query("srsearch").as_deref(),
            Some("haswbstatement:P434=5b11f4ce-a62d-471e-81fc-a69a8278c7da"),
            "{name}"
        );
    }

    let wire = scripted(CLAIMS, &[]);
    let by_name = catalog_providers(&wire)
        .wikidata
        .item_for_musicbrainz_artist("Nirvana", PRIORITY)
        .await
        .unwrap();
    assert_eq!(by_name, None);
    assert!(wire.sent().is_empty(), "a name is never searched");

    let claim = |value: serde_json::Value, rank: &str| serde_json::json!({"mainsnak": {"datavalue": {"value": value, "type": "string"}}, "rank": rank});
    let picture_ids = |body: String| async move {
        let wire = scripted(CLAIMS, &[(200, &[], body.as_str())]);
        catalog_providers(&wire)
            .wikidata
            .artist_picture_ids("Q11649", PRIORITY)
            .await
            .unwrap()
            .unwrap()
    };
    let apple_ids = [
        ("112018", Some(112_018)),
        ("0", None),
        ("-112018", None),
        ("+112018", None),
        (" 112018", None),
        ("112.018", None),
        ("112018a", None),
        ("", None),
        ("99999999999999999999999", None),
    ];
    for (value, id) in apple_ids {
        let body = serde_json::json!({
            "entities": {
                "Q11649": {
                    "id": "Q11649",
                    "claims": {"P2850": [claim(value.into(), "normal")]}
                }
            }
        });
        let ids = picture_ids(body.to_string()).await;
        assert_eq!(ids.apple_music_artist, id, "P2850 {value:?}");
    }
    let body = serde_json::json!({
        "entities": {
            "Q11649": {
                "id": "Q11649",
                "claims": {"P2850": [
                    claim("1".into(), "deprecated"),
                    claim(serde_json::json!({"id": "Q1"}), "normal"),
                    claim("112018".into(), "normal"),
                ]}
            }
        }
    });
    let ids = picture_ids(body.to_string()).await;
    assert_eq!(
        ids.apple_music_artist,
        Some(112_018),
        "deprecated and non-text claims are skipped"
    );

    let claims_all_entity = wb_entity_from_claims(
        "Q11649",
        include_str!("../fixtures/wikidata/claims_all.json"),
    );
    let wire = scripted(CLAIMS, &[(200, &[], claims_all_entity.as_str())]);
    let ids = catalog_providers(&wire)
        .wikidata
        .artist_picture_ids("Q11649", PRIORITY)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ids.apple_music_artist, Some(112_018));
    assert_eq!(ids.commons_file.as_deref(), Some("Nirvana around 1992.jpg"));
    assert_eq!(
        wire.sent()[0].query("action").as_deref(),
        Some("wbgetentities"),
        "one wbgetentities call reads both"
    );
    assert_eq!(
        wire.sent()[0].query("props").as_deref(),
        Some("claims"),
        "one call reads claims only"
    );
}

/// Custom LRCLIB origins route through the `lrclib-custom` limiter,
/// refuse blocked addresses without sending, and `verify_connection`
/// accepts LRCLIB 200/404 JSON while rejecting HTML or unrelated 404s.
#[tokio::test]
async fn lrclib_custom_base_routes_separately_and_verifies_lrclib_answers() {
    let custom_base = "http://127.0.0.1:3300";
    let custom_get = "http://127.0.0.1:3300/api/get";
    let public_get = "https://lrclib.net/api/get";
    let not_found = include_str!("../fixtures/lrclib/get_not_found.json");

    // 429 on custom host rests `lrclib-custom`, leaving `lrclib` clear.
    let wire = scripted(custom_get, &[(429, &[("retry-after", "5")], "{}")]);
    let providers = catalog_providers(&wire);
    let err = providers
        .lrclib
        .get_exact_lyrics_at(Some(custom_base), "T", "A", "C", 180, PRIORITY)
        .await
        .expect_err("429 errors");
    assert!(matches!(err, ProviderError::RateLimited { .. }), "{err:?}");
    assert!(
        wire.sent()[0].safe_lan,
        "custom LRCLIB must use safe_lan direct resolver"
    );
    assert!(!resting(&providers, "lrclib-custom").is_zero());
    assert!(resting(&providers, "lrclib").is_zero());
    assert!(std::ptr::eq(
        providers.lrclib.limiter_for(Some(custom_base)),
        providers.limiter("lrclib-custom").expect("custom row")
    ));
    assert!(std::ptr::eq(
        providers.lrclib.limiter_for(Some("https://lrclib.net")),
        providers.limiter("lrclib").expect("public row")
    ));
    assert!(std::ptr::eq(
        providers.lrclib.limiter_for(None),
        providers.limiter("lrclib").expect("public row")
    ));

    // Public lrclib.net override still routes through the `lrclib` row.
    let wire = scripted(public_get, &[(429, &[("retry-after", "5")], "{}")]);
    let providers = catalog_providers(&wire);
    let err = providers
        .lrclib
        .get_exact_lyrics_at(Some("https://lrclib.net"), "T", "A", "C", 180, PRIORITY)
        .await
        .expect_err("429 errors");
    assert!(matches!(err, ProviderError::RateLimited { .. }), "{err:?}");
    assert!(
        !wire.sent()[0].safe_lan,
        "public lrclib.net keeps the standard client"
    );
    assert!(!resting(&providers, "lrclib").is_zero());
    assert!(resting(&providers, "lrclib-custom").is_zero());

    // Blocked or non-http overrides refuse before sending anything.
    for blocked in ["http://169.254.169.254", "file:///etc/passwd"] {
        let wire = Arc::new(ScriptedWire::new());
        let providers = catalog_providers(&wire);
        let err = providers
            .lrclib
            .get_exact_lyrics_at(Some(blocked), "T", "A", "C", 180, PRIORITY)
            .await
            .expect_err("blocked refuses");
        assert!(
            matches!(err, ProviderError::Invalid { .. }),
            "{blocked}: {err:?}"
        );
        assert!(wire.sent().is_empty(), "{blocked}: nothing sent");
    }

    // verify_connection accepts 200 valid Lyrics JSON and 404 TrackNotFound JSON.
    for (status, headers, body, want_ok) in [
        (200, &[][..], LRCLIB_FOUND, true),
        (
            404,
            &[("content-type", "application/json")][..],
            not_found,
            true,
        ),
        (
            404,
            &[("content-type", "text/html")][..],
            "<html>404 Not Found</html>",
            false,
        ),
        (
            404,
            &[("content-type", "application/json")][..],
            r#"{"error":"not found"}"#,
            false,
        ),
        (
            404,
            &[("content-type", "application/json")][..],
            r#"{"statusCode": 404, "message": "Cannot GET /api/get"}"#,
            false,
        ),
        (
            200,
            &[("content-type", "text/html")][..],
            "<html>Welcome</html>",
            false,
        ),
    ] {
        let wire = scripted(custom_get, &[(status, headers, body)]);
        let providers = catalog_providers(&wire);
        let result = providers
            .lrclib
            .verify_connection(Some("http://127.0.0.1:3300/api/get/"), PRIORITY)
            .await;
        assert!(wire.sent()[0].safe_lan, "verify custom uses safe_lan");
        if want_ok {
            assert_eq!(result.as_deref(), Ok(custom_base), "{status} {body}");
        } else {
            assert!(
                matches!(result, Err(ProviderError::Payload { .. })),
                "{status} {body}: {result:?}"
            );
        }
    }

    // Real ReqwestWire path: loopback succeeds on lrclib-custom (safe_lan),
    // while always-blocked literals are refused before any socket opens.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback binds");
    let addr = listener.local_addr().expect("loopback addr");
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 1024];
        let _ = socket.read(&mut buf).await;
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{LRCLIB_FOUND}",
            LRCLIB_FOUND.len()
        );
        socket.write_all(reply.as_bytes()).await.expect("write");
    });
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http");
    let real_providers = Providers::unpaced_at(
        Arc::new(droppedneedle_providers::ReqwestWire::new(&http)),
        ProviderEndpoints::closed(),
    );
    let loopback_base = format!("http://{addr}");
    let found = real_providers
        .lrclib
        .get_exact_lyrics_at(Some(&loopback_base), "T", "A", "C", 355, PRIORITY)
        .await
        .expect("loopback lrclib-custom succeeds through safe_lan_client");
    assert!(found.found);
    server.await.expect("server finishes");
    for blocked in [
        "http://169.254.169.254",
        "http://0.0.0.0",
        "http://100.100.100.200",
        "http://[fe80::1]",
    ] {
        let err = real_providers
            .lrclib
            .get_exact_lyrics_at(Some(blocked), "T", "A", "C", 180, PRIORITY)
            .await
            .expect_err("blocked literal refused");
        assert!(
            matches!(err, ProviderError::Invalid { .. }),
            "{blocked}: {err:?}"
        );
    }

    // Missing identity on custom host carries `lrclib-custom` as its source.
    let wire = scripted(
        custom_get,
        &[(
            200,
            &[("content-type", "application/json")],
            r#"{"id": 0, "trackName": "T", "artistName": "A", "albumName": "C", "duration": 180.0}"#,
        )],
    );
    let providers = catalog_providers(&wire);
    let err = providers
        .lrclib
        .get_exact_lyrics_at(Some(custom_base), "T", "A", "C", 180, PRIORITY)
        .await
        .expect_err("id 0 rejected");
    assert_eq!(err.source(), "lrclib-custom");
}
