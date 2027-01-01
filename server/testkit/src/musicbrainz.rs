//! In-repo mock MusicBrainz (`/ws/2`) that answers only with recorded
//! documents.
//!
//! A request is answered when its path, its `inc` set and its one
//! distinguishing query parameter match a recording. Any other request
//! gets MusicBrainz's recorded not-found answer, so a missing recording
//! shows up as an absence, never as a document the service did not send.
//! Other parameters (`fmt`, `limit`, `offset`, the search text) are not
//! compared: a search answers with its recording whatever was searched.
//!
//! Sources of the recordings, beside each row below:
//! - `tests/fixtures/catalog/mb_*.json` were added with the catalog page
//!   tests on 2026-10-06 as recorded payloads; they carry no note of when
//!   or from which server version. Each is served for the request the
//!   search, artist or album page sends, whose includes the document
//!   carries.
//! - `tests/fixtures/musicbrainz/release_relations_*`, `release_names_*`
//!   and `artist_merged_*` were recorded read-only from the BrainzMash
//!   mirror on 2026-10-15 and 2026-10-17; the README beside them names
//!   each request.
//! - `tests/fixtures/musicbrainz/spotify_*` are written by hand in the
//!   shapes of the recorded release search and lookup, for the albums of
//!   the Spotify mock's playlist, and of a recorded recording search by
//!   ISRC, for the resolver's ISRC proof.

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::{
    extract::{Query, State},
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

use crate::usenet::ServerGuard;

/// The Radiohead artist id the catalog recordings describe.
const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

/// MusicBrainz's not-found body, recorded from BrainzMash on 2026-10-17
/// for `artist/5b0c7e7a-3f0e-4d4a-9a51-2f6c1d8e9b30`.
const NOT_FOUND: &str = include_str!("../../tests/fixtures/musicbrainz/artist_merged_missing.json");

/// One recorded answer and the request it answers.
struct Recording {
    /// Path under `/ws/2`.
    path: &'static str,
    /// The include set the request must carry, compared as a set.
    inc: &'static [&'static str],
    /// A query parameter the request must carry, with the value it must
    /// have or `None` for any value. `None` for a lookup by id.
    param: Option<(&'static str, Option<&'static str>)>,
    body: &'static str,
}

const RECORDINGS: &[Recording] = &[
    // catalog/mb_search_artists.json: artist search, and the Mirror
    // connection test (`artist?query=test&limit=1`).
    Recording {
        path: "/artist",
        inc: &[],
        param: Some(("query", None)),
        body: include_str!("../../tests/fixtures/catalog/mb_search_artists.json"),
    },
    // catalog/mb_search_release_groups.json: album search.
    Recording {
        path: "/release-group",
        inc: &[],
        param: Some(("query", None)),
        body: include_str!("../../tests/fixtures/catalog/mb_search_release_groups.json"),
    },
    // catalog/mb_artist_release_groups.json: Radiohead's release groups,
    // the artist page and an album's "More by".
    Recording {
        path: "/release-group",
        inc: &["artist-credits"],
        param: Some(("artist", Some(RADIOHEAD))),
        body: include_str!("../../tests/fixtures/catalog/mb_artist_release_groups.json"),
    },
    // catalog/mb_artist.json: Radiohead, as the artist page and search
    // ask for it.
    Recording {
        path: "/artist/a74b1b7f-71a5-4011-9441-d0b5e4122711",
        inc: &["aliases", "tags", "url-rels"],
        param: None,
        body: include_str!("../../tests/fixtures/catalog/mb_artist.json"),
    },
    // catalog/mb_release_group.json: OK Computer, as the album page asks
    // for it.
    Recording {
        path: "/release-group/b1392450-e666-3926-a536-22c65f834433",
        inc: &[
            "artist-credits",
            "genres",
            "media",
            "releases",
            "tags",
            "url-rels",
        ],
        param: None,
        body: include_str!("../../tests/fixtures/catalog/mb_release_group.json"),
    },
    // catalog/mb_release_cd.json: the OK Computer CD, as the album page
    // asks for each release of the group.
    Recording {
        path: "/release/6b1c7d8a-5f0e-4cd3-8e8f-0c1d3a7b9f65",
        inc: &[
            "artist-credits",
            "genres",
            "isrcs",
            "labels",
            "recordings",
            "release-groups",
            "url-rels",
        ],
        param: None,
        body: include_str!("../../tests/fixtures/catalog/mb_release_cd.json"),
    },
    // musicbrainz/release_relations_classical.json (2026-10-15).
    Recording {
        path: "/release/7ce871a0-34b2-40e0-a77e-39b1268f1f61",
        inc: &[
            "artist-rels",
            "recording-level-rels",
            "recordings",
            "work-level-rels",
            "work-rels",
        ],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/release_relations_classical.json"),
    },
    // musicbrainz/release_relations_pop.json (2026-10-15).
    Recording {
        path: "/release/863644bd-df97-3259-a17c-e0d51a6ffcc0",
        inc: &[
            "artist-rels",
            "recording-level-rels",
            "recordings",
            "work-level-rels",
            "work-rels",
        ],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/release_relations_pop.json"),
    },
    // musicbrainz/release_names_sakamoto.json (2026-10-15).
    Recording {
        path: "/release/82316878-b6ff-44da-8be3-96c253d36cc7",
        inc: &["aliases", "artist-credits", "recordings"],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/release_names_sakamoto.json"),
    },
    // musicbrainz/release_names_utada.json (2026-10-15).
    Recording {
        path: "/release/d4ed5eba-fa9d-4325-8279-093fccdb4a45",
        inc: &["aliases", "artist-credits", "recordings"],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/release_names_utada.json"),
    },
    // musicbrainz/release_names_classical.json (2026-10-15).
    Recording {
        path: "/release/7ce871a0-34b2-40e0-a77e-39b1268f1f61",
        inc: &[
            "aliases",
            "artist-credits",
            "artist-rels",
            "recording-level-rels",
            "recordings",
            "work-level-rels",
            "work-rels",
        ],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/release_names_classical.json"),
    },
    // musicbrainz/artist_merged_canonical.json (2026-10-17).
    Recording {
        path: "/artist/ffbcb0c1-37ad-4df8-a78d-e31bd590d7ea",
        inc: &[],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/artist_merged_canonical.json"),
    },
    // musicbrainz/spotify_*.json (hand-written): the two albums of the
    // Spotify mock's playlist, searched and proven by ISRC. The searches
    // answer only their own query, so no other release search finds them.
    Recording {
        path: "/release",
        inc: &[],
        param: Some((
            "query",
            Some(r#"release:"Neon Meridian" AND artist:"Aurora Current""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_search_neon.json"),
    },
    Recording {
        path: "/release/5907a1b0-0000-4000-8000-000000000a01",
        inc: &[
            "artist-credits",
            "genres",
            "isrcs",
            "labels",
            "recordings",
            "release-groups",
            "url-rels",
        ],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_release_neon.json"),
    },
    Recording {
        path: "/release",
        inc: &[],
        param: Some((
            "query",
            Some(r#"release:"Glass Tides" AND artist:"Boreal Static""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_search_glass.json"),
    },
    Recording {
        path: "/release/5907a1b0-0000-4000-8000-000000000a02",
        inc: &[
            "artist-credits",
            "genres",
            "isrcs",
            "labels",
            "recordings",
            "release-groups",
            "url-rels",
        ],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_release_glass.json"),
    },
    // musicbrainz/spotify_isrc_*.json (hand-written in the shape of a
    // recording search by `isrc:`, recorded from musicbrainz.org on
    // 2026-11-19): a soundtrack and a single beside it, and a same-named
    // album and single, each carrying the searched recording.
    Recording {
        path: "/recording",
        inc: &[],
        param: Some(("query", Some("isrc:QZAAA2600001"))),
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_isrc_soundtrack.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some(("query", Some("isrc:QZAAA2600002"))),
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_isrc_single.json"),
    },
    // musicbrainz/sync_isrc_bohemian_rhapsody.json (recorded from
    // musicbrainz.org on 2026-11-24, cut to six releases): a song on
    // various-artists compilations and on its artist's own album.
    Recording {
        path: "/recording",
        inc: &[],
        param: Some(("query", Some("isrc:GBUM71029604"))),
        body: include_str!("../../tests/fixtures/musicbrainz/sync_isrc_bohemian_rhapsody.json"),
    },
    // musicbrainz/file_album_*.json (hand-written in the shape of the
    // recorded recording search): the songs of a playlist file's albums,
    // searched by title, artist and album. Willow Fen's albums: one found,
    // a same-named EP, a one-track single, a soundtrack, two compilations
    // of one title, an album whose deluxe edition holds a bonus track, a
    // search that counts more than it shows, and a bootleg.
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(
                r#"recording:"Paper Lanterns" AND artist:"Willow Fen" AND release:"Harbour Lights""#,
            ),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_found.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(r#"recording:"Salt Road" AND artist:"Willow Fen" AND release:"Harbour Lights""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_found_second.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(r#"recording:"Tin Roof" AND artist:"Willow Fen" AND release:"Copper Sky""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_ep_tie.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(r#"recording:"Lone Star" AND artist:"Willow Fen" AND release:"Lone Star""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_single_only.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(r#"recording:"Paper Lanterns" AND artist:"Fen" AND release:"Harbour Lights""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_substring.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(r#"recording:"Night Drive" AND artist:"Willow Fen" AND release:"Midnight Run""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_soundtrack.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(r#"recording:"Bright Days" AND artist:"Willow Fen" AND release:"Greatest Hits""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_greatest_hits.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(r#"recording:"Copper Wire" AND artist:"Willow Fen" AND release:"Deep Water""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_two_songs_first.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(r#"recording:"Iron Gate" AND artist:"Willow Fen" AND release:"Deep Water""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_two_songs_second.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(r#"recording:"Common Song" AND artist:"Willow Fen" AND release:"Everyday""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_over_limit.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(
                r#"recording:"Ghost Light" AND artist:"Willow Fen" AND release:"Live at the Mill""#,
            ),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_bootleg.json"),
    },
    // musicbrainz/file_album_none.json: ISRCs MusicBrainz does not know, and
    // a listing search under an album title it has none of.
    Recording {
        path: "/recording",
        inc: &[],
        param: Some(("query", Some("isrc:QZBBB2600001"))),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_none.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some(("query", Some("isrc:QZBBB2600002"))),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_none.json"),
    },
    Recording {
        path: "/recording",
        inc: &[],
        param: Some((
            "query",
            Some(
                r#"recording:"Signal Fire" AND artist:"Aurora Current" AND release:"Another Night""#,
            ),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/file_album_none.json"),
    },
    // musicbrainz/spotify_listing_*.json (hand-written in the shapes of
    // the recorded release search and lookup): albums whose ISRCs
    // MusicBrainz doesn't know. Quiet Harbor's album lists no ISRCs, beside
    // a same-named single; Ember Line's release lists other ISRCs.
    Recording {
        path: "/release",
        inc: &[],
        param: Some((
            "query",
            Some(r#"release:"Quiet Harbor" AND artist:"Aurora Current""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_listing_search_harbor.json"),
    },
    Recording {
        path: "/release/5907a1b0-0000-4000-8000-000000000f15",
        inc: &[
            "artist-credits",
            "genres",
            "isrcs",
            "labels",
            "recordings",
            "release-groups",
            "url-rels",
        ],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_listing_release_harbor.json"),
    },
    Recording {
        path: "/release/5907a1b0-0000-4000-8000-000000000f16",
        inc: &[
            "artist-credits",
            "genres",
            "isrcs",
            "labels",
            "recordings",
            "release-groups",
            "url-rels",
        ],
        param: None,
        body: include_str!(
            "../../tests/fixtures/musicbrainz/spotify_listing_release_harbor_single.json"
        ),
    },
    Recording {
        path: "/release",
        inc: &[],
        param: Some((
            "query",
            Some(r#"release:"Ember Line" AND artist:"Aurora Current""#),
        )),
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_listing_search_ember.json"),
    },
    Recording {
        path: "/release/5907a1b0-0000-4000-8000-000000000f17",
        inc: &[
            "artist-credits",
            "genres",
            "isrcs",
            "labels",
            "recordings",
            "release-groups",
            "url-rels",
        ],
        param: None,
        body: include_str!("../../tests/fixtures/musicbrainz/spotify_listing_release_ember.json"),
    },
];

/// The first ISRC the synced songs of the Spotify journeys use:
/// `QZSYN26` and a five-digit song number.
pub const SYNC_ISRC_PREFIX: &str = "QZSYN26";

/// The release group the MusicBrainz mock puts synced song `n` on: an
/// album of its own, titled `Album n` as the Spotify mock's song is.
/// Songs 600 to 699 share one various-artists compilation, `Compilation
/// 600`, in `sync_group(600)`; 750 to 799 are on a soundtrack, `Soundtrack
/// n`; 800 to 899 are on a various-artists compilation, `Compilation n`;
/// 900 and up are ones MusicBrainz does not know.
#[must_use]
pub fn sync_group(n: u32) -> String {
    format!("5907a1b0-0000-4000-8000-0000000d{n:04}")
}

/// The recording the mock gives synced song `n`.
#[must_use]
pub fn sync_recording(n: u32) -> String {
    format!("5907a1b0-0000-4000-8000-0000000e{n:04}")
}

/// A recording search by the ISRC of synced song `n`, written by hand in
/// the shape of the recorded one (`search_recording_isrc_bohemian_rhapsody.json`):
/// one recording, by Aurora Current, on one official release of its own
/// album. Songs 600 to 699 share one various-artists compilation,
/// `Compilation 600`, in `sync_group(600)`; 750 to 799 are on a
/// soundtrack, `Soundtrack n`; 800 to 899 are on a various-artists
/// compilation only, `Compilation n`; 900 and up are ones MusicBrainz does
/// not know.
fn sync_isrc_answer(query: &str) -> Option<String> {
    let n: u32 = query
        .strip_prefix("isrc:")?
        .strip_prefix(SYNC_ISRC_PREFIX)?
        .parse()
        .ok()?;
    if n >= 900 {
        return Some(
            r#"{"created":"2026-11-24T00:00:00.000Z","count":0,"offset":0,"recordings":[]}"#
                .to_owned(),
        );
    }
    let artist = r#"{"name":"Aurora Current","artist":{"id":"5907a1b0-0000-4000-8000-000000000c01","name":"Aurora Current","sort-name":"Aurora Current"}}"#;
    let various_artists = r#"{"name":"Various Artists","artist":{"id":"89ad4ac3-39f7-470e-963a-56509c546377","name":"Various Artists","sort-name":"Various Artists"}}"#;
    let (group, title, credit, secondary) = if n >= 800 {
        (
            sync_group(n),
            format!("Compilation {n}"),
            various_artists,
            r#"["Compilation"]"#,
        )
    } else if n >= 750 {
        (
            sync_group(n),
            format!("Soundtrack {n}"),
            artist,
            r#"["Soundtrack"]"#,
        )
    } else if n >= 600 {
        (
            sync_group(600),
            "Compilation 600".to_owned(),
            various_artists,
            r#"["Compilation"]"#,
        )
    } else {
        (sync_group(n), format!("Album {n}"), artist, "[]")
    };
    Some(format!(
        r#"{{"created":"2026-11-24T00:00:00.000Z","count":1,"offset":0,"recordings":[{{"id":"{recording}","score":100,"title":"Song {n}","length":200000,"video":null,"artist-credit":[{artist}],"isrcs":["{prefix}{n:05}"],"releases":[{{"id":"5907a1b0-0000-4000-8000-0000000f{n:04}","title":"{title}","status":"Official","date":"2024-01-01","artist-credit":[{credit}],"release-group":{{"id":"{group}","title":"{title}","primary-type":"Album","secondary-types":{secondary}}},"track-count":10}}]}}]}}"#,
        recording = sync_recording(n),
        prefix = SYNC_ISRC_PREFIX,
    ))
}

/// A release-group lookup of a synced song's group, written by hand in the
/// shape MusicBrainz answers a canonical lookup with: plain studio albums
/// for the other synced songs, the shared compilation for 600 to 699,
/// soundtracks for 750 to 799, and compilations for 800 to 899.
fn sync_release_group_answer(path: &str) -> Option<String> {
    let n: u32 = path
        .strip_prefix("/release-group/5907a1b0-0000-4000-8000-0000000d")?
        .parse()
        .ok()?;
    if n >= 900 {
        return None;
    }
    let artist = r#"{"name":"Aurora Current","artist":{"id":"5907a1b0-0000-4000-8000-000000000c01","name":"Aurora Current","sort-name":"Aurora Current"}}"#;
    let various_artists = r#"{"name":"Various Artists","artist":{"id":"89ad4ac3-39f7-470e-963a-56509c546377","name":"Various Artists","sort-name":"Various Artists"}}"#;
    let (group, title, credit, secondary) = if n >= 800 {
        (
            sync_group(n),
            format!("Compilation {n}"),
            various_artists,
            r#"["Compilation"]"#,
        )
    } else if n >= 750 {
        (
            sync_group(n),
            format!("Soundtrack {n}"),
            artist,
            r#"["Soundtrack"]"#,
        )
    } else if n >= 600 {
        (
            sync_group(600),
            "Compilation 600".to_owned(),
            various_artists,
            r#"["Compilation"]"#,
        )
    } else {
        (sync_group(n), format!("Album {n}"), artist, "[]")
    };
    Some(format!(
        r#"{{"id":"{group}","title":"{title}","primary-type":"Album","secondary-types":{secondary},"artist-credit":[{credit}]}}"#
    ))
}

/// The artist the MusicBrainz mock links followed Spotify artist `n`'s page
/// to.
#[must_use]
pub fn sync_artist(n: u32) -> String {
    format!("5907a1b0-0000-4000-8000-0000000a{n:04}")
}

/// A URL lookup of followed Spotify artist `n`'s page
/// (`https://open.spotify.com/artist/spArtist` and four digits), written
/// by hand in the shape MusicBrainz answers with `inc=artist-rels`: one
/// artist linked to it. Artists numbered 900 and up have no link.
fn spotify_artist_answer(resource: &str) -> Option<String> {
    let n: u32 = resource
        .strip_prefix("https://open.spotify.com/artist/spArtist")?
        .parse()
        .ok()?;
    if n >= 900 {
        return None;
    }
    Some(format!(
        r#"{{"id":"5907a1b0-0000-4000-8000-0000000b{n:04}","resource":"{resource}","relations":[{{"type":"free streaming","type-id":"769085a1-c2f7-4c24-a532-2375a77693bd","target-type":"artist","direction":"backward","attributes":[],"artist":{{"id":"{artist}","name":"Artist {n}","sort-name":"Artist {n}"}}}}]}}"#,
        artist = sync_artist(n),
    ))
}

/// The recording for a request, if one was made for it.
fn find(path: &str, query: &HashMap<String, String>) -> Option<&'static str> {
    // `inc` arrives joined with `+`, which form decoding turns into spaces.
    let inc: BTreeSet<&str> = query
        .get("inc")
        .map(|value| {
            value
                .split([' ', '+'])
                .filter(|part| !part.is_empty())
                .collect()
        })
        .unwrap_or_default();
    RECORDINGS
        .iter()
        .find(|recording| {
            recording.path == path
                && recording.inc.iter().copied().collect::<BTreeSet<_>>() == inc
                && match recording.param {
                    Some((name, want)) => query
                        .get(name)
                        .is_some_and(|value| want.is_none_or(|want| want == value)),
                    None => !query.contains_key("query") && !query.contains_key("artist"),
                }
        })
        .map(|recording| recording.body)
}

/// The requests the mock answered, in order, as path and query.
type Calls = Arc<Mutex<Vec<String>>>;

/// Shared state of one running mock: its call log, the Spotify album URL
/// links it answers, and whether `/url` is out of service.
#[derive(Clone, Default)]
struct MockState {
    calls: Calls,
    album_groups: Arc<Mutex<HashMap<String, String>>>,
    fail_urls: Arc<AtomicBool>,
}

async fn answer(
    State(state): State<MockState>,
    uri: Uri,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Response {
    if let Ok(mut calls) = state.calls.lock() {
        calls.push(uri.to_string());
    }
    let query: HashMap<String, String> = pairs.iter().cloned().collect();
    let path = uri.path().strip_prefix("/ws/2").unwrap_or_default();
    if path == "/url" && state.fail_urls.load(Ordering::SeqCst) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            r#"{"error":"unavailable"}"#,
        )
            .into_response();
    }
    let synthetic = match path {
        "/recording" => query.get("query").and_then(|query| sync_isrc_answer(query)),
        "/url" => {
            let resources: Vec<&str> = pairs
                .iter()
                .filter(|(k, _)| k == "resource")
                .map(|(_, v)| v.as_str())
                .collect();
            let matched: Vec<String> = resources
                .iter()
                .filter_map(|resource| spotify_url_answer(resource, &state.album_groups))
                .collect();
            if matched.is_empty() {
                None
            } else if resources.len() > 1 {
                Some(format!(r#"{{"urls":[{}]}}"#, matched.join(",")))
            } else {
                matched.into_iter().next()
            }
        }
        _ => sync_release_group_answer(path),
    };
    if let Some(body) = synthetic {
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            body,
        )
            .into_response();
    }
    let (status, body) = match find(path, &query) {
        Some(body) => (StatusCode::OK, body),
        None => {
            eprintln!("mock musicbrainz: no recording for {uri}");
            (StatusCode::NOT_FOUND, NOT_FOUND)
        }
    };
    (
        status,
        [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
        body,
    )
        .into_response()
}

/// One `/ws/2/url` answer for `resource`: a followed artist link, or a
/// test-set Spotify album link to one release group.
fn spotify_url_answer(
    resource: &str,
    album_groups: &Mutex<HashMap<String, String>>,
) -> Option<String> {
    if let Some(answer) = spotify_artist_answer(resource) {
        return Some(answer);
    }
    let id = resource
        .strip_prefix("https://open.spotify.com/album/")
        .or_else(|| resource.strip_prefix("http://open.spotify.com/album/"))?
        .trim_end_matches('/');
    let group = album_groups.lock().ok()?.get(id).cloned()?;
    Some(format!(
        r#"{{"resource":"{resource}","relations":[{{"type":"streaming","type-id":"11111111-1111-4111-8111-111111111111","release-group":{{"id":"{group}"}}}}]}}"#
    ))
}

fn router(state: MockState) -> axum::Router {
    axum::Router::new().fallback(answer).with_state(state)
}

/// A running mock MusicBrainz. Point a client at [`Self::base_url`].
/// Dropping it stops the server.
pub struct MockMusicBrainz {
    addr: SocketAddr,
    calls: Calls,
    album_groups: Arc<Mutex<HashMap<String, String>>>,
    fail_urls: Arc<AtomicBool>,
    _guard: ServerGuard,
}

impl MockMusicBrainz {
    /// Serve the mock on an ephemeral loopback port.
    pub async fn start() -> Result<Self, String> {
        Self::start_at(SocketAddr::from(([127, 0, 0, 1], 0))).await
    }

    /// Serve the mock on the given address.
    pub async fn start_at(addr: SocketAddr) -> Result<Self, String> {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|error| format!("mock musicbrainz binds {addr}: {error}"))?;
        let addr = listener
            .local_addr()
            .map_err(|error| format!("mock musicbrainz has an address: {error}"))?;
        let state = MockState::default();
        let app = router(state.clone());
        let guard = ServerGuard::new(tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app).await {
                eprintln!("mock musicbrainz stopped: {error}");
            }
        }));
        Ok(Self {
            addr,
            calls: state.calls,
            album_groups: state.album_groups,
            fail_urls: state.fail_urls,
            _guard: guard,
        })
    }

    /// Answer `/ws/2/url` for Spotify album `album_id` with release group
    /// `group`.
    pub fn set_album_group(&self, album_id: &str, group: &str) {
        if let Ok(mut groups) = self.album_groups.lock() {
            groups.insert(album_id.to_owned(), group.to_owned());
        }
    }

    /// Answer `/ws/2/url` with 503 while `fail` is true.
    pub fn fail_urls(&self, fail: bool) {
        self.fail_urls.store(fail, Ordering::SeqCst);
    }

    /// Every request the mock answered so far, in order, as path and
    /// query: what a test counts MusicBrainz calls by.
    #[must_use]
    pub fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .map(|calls| calls.clone())
            .unwrap_or_default()
    }

    /// The `/ws/2` base a client is configured with.
    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://{}/ws/2", self.addr)
    }
}
