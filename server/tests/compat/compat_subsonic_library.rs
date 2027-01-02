//! Subsonic wire contract through the whole app, over a library its own
//! scanner filled: envelopes, error codes, response shapes per endpoint,
//! cover art, binary endpoints, the transcode decision, transcoded streams,
//! mutations and the rate budget a form post takes. The library is the one
//! `reference/compat/library.json` lays out. Only the transcoding app is
//! given an ffmpeg: the committed stand-in.

use axum::http::{HeaderMap, StatusCode};
use serde_json::{Value, json};

use crate::common::compat::{CompatApp, PLAYER, named};

/// One answer as it came.
struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    fn content_type(&self) -> &str {
        self.header("content-type").unwrap_or("")
    }
}

/// `/subsonic/rest/{endpoint}` with `pairs` form-encoded as its query.
fn uri(endpoint: &str, pairs: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse("http://test.local/").expect("base parses");
    url.query_pairs_mut().extend_pairs(pairs);
    format!("/subsonic/rest/{endpoint}?{}", url.query().unwrap_or(""))
}

/// One request with `pairs` as its query, extra headers, and `body` under
/// `content_type`, asked again while the app answers busy.
async fn request_with_headers(
    rig: &CompatApp,
    method: &str,
    endpoint: &str,
    pairs: &[(&str, &str)],
    mut headers: Vec<(&str, &str)>,
    content_type: Option<&str>,
    body: &[u8],
) -> Answer {
    if let Some(kind) = content_type {
        headers.push(("content-type", kind));
    }
    let target = uri(endpoint, pairs);
    let (status, headers, body) =
        crate::common::through_busy(|| rig.app.raw_bytes(method, &target, &headers, body.to_vec()))
            .await;
    Answer {
        status,
        headers,
        body,
    }
}

/// One request with `pairs` as its query and `body` under `content_type`,
/// asked again while the app answers busy.
async fn request(
    rig: &CompatApp,
    method: &str,
    endpoint: &str,
    pairs: &[(&str, &str)],
    content_type: Option<&str>,
    body: &[u8],
) -> Answer {
    request_with_headers(rig, method, endpoint, pairs, Vec::new(), content_type, body).await
}

/// A request carrying only `pairs`, no credentials of its own.
async fn unsigned(rig: &CompatApp, method: &str, endpoint: &str, pairs: &[(&str, &str)]) -> Answer {
    request(rig, method, endpoint, pairs, None, &[]).await
}

/// An unsigned request sent from a distinct forwarded address so refusal
/// checks across phases never share a lockout counter.
async fn unsigned_from(
    rig: &CompatApp,
    method: &str,
    endpoint: &str,
    pairs: &[(&str, &str)],
    from: &str,
) -> Answer {
    request_with_headers(
        rig,
        method,
        endpoint,
        pairs,
        vec![("x-forwarded-for", from)],
        None,
        &[],
    )
    .await
}

/// A Subsonic app signed in as one account, as the client `golden`.
struct Client<'a> {
    rig: &'a CompatApp,
    user: String,
    secret: String,
}

impl<'a> Client<'a> {
    fn player(rig: &'a CompatApp) -> Self {
        Self {
            rig,
            user: PLAYER.to_owned(),
            secret: rig.secret.clone(),
        }
    }

    async fn admin(rig: &'a CompatApp) -> Self {
        Self {
            rig,
            user: "admin".to_owned(),
            secret: rig.admin_secret().await,
        }
    }

    async fn user(rig: &'a CompatApp, name: &str) -> Self {
        let login = rig.app.login_user(name).await;
        Self {
            rig,
            user: name.to_owned(),
            secret: rig.app_password(&login.authorization).await,
        }
    }

    /// The credentials, then `pairs`.
    fn signed<'s>(&'s self, pairs: &[(&'s str, &'s str)]) -> Vec<(&'s str, &'s str)> {
        let mut all = vec![
            ("u", self.user.as_str()),
            ("p", self.secret.as_str()),
            ("v", "1.16.1"),
            ("c", "golden"),
        ];
        all.extend_from_slice(pairs);
        all
    }

    async fn send(&self, method: &str, endpoint: &str, pairs: &[(&str, &str)]) -> Answer {
        unsigned(self.rig, method, endpoint, &self.signed(pairs)).await
    }

    async fn get(&self, endpoint: &str, pairs: &[(&str, &str)]) -> Answer {
        self.send("GET", endpoint, pairs).await
    }

    /// A POST with `body` under `content_type`; `pairs` go in the query.
    async fn post(
        &self,
        endpoint: &str,
        pairs: &[(&str, &str)],
        content_type: &str,
        body: &[u8],
    ) -> Answer {
        let signed = self.signed(pairs);
        request(
            self.rig,
            "POST",
            endpoint,
            &signed,
            Some(content_type),
            body,
        )
        .await
    }

    /// A form post, as an app that uses `formPost` sends every call: the
    /// credentials and `pairs` in the body, nothing in the query.
    async fn form(&self, endpoint: &str, pairs: &[(&str, &str)]) -> Answer {
        let mut body = reqwest::Url::parse("http://test.local/").expect("base parses");
        body.query_pairs_mut().extend_pairs(self.signed(pairs));
        let body = body.query().unwrap_or("").as_bytes().to_vec();
        request(
            self.rig,
            "POST",
            endpoint,
            &[],
            Some("application/x-www-form-urlencoded"),
            &body,
        )
        .await
    }

    /// The JSON answer to `endpoint`, which must succeed.
    async fn ok(&self, endpoint: &str, pairs: &[(&str, &str)]) -> Value {
        let mut all = vec![("f", "json")];
        all.extend_from_slice(pairs);
        let answer = self.get(endpoint, &all).await;
        let body: Value = serde_json::from_slice(&answer.body).expect("json answer");
        assert_eq!(
            body["subsonic-response"]["status"], "ok",
            "{endpoint}: {body}"
        );
        body["subsonic-response"].clone()
    }
}

/// Subsonic ids of the scanned library, by name.
struct Ids {
    songs: Value,
    albums: Value,
    artists: Value,
}

impl Ids {
    async fn read(client: &Client<'_>) -> Self {
        let all = client
            .ok(
                "search3",
                &[("query", ""), ("songCount", "500"), ("albumCount", "500")],
            )
            .await;
        let artists = client.ok("getArtists", &[]).await;
        let artists = artists["artists"]["index"]
            .as_array()
            .expect("index")
            .iter()
            .flat_map(|index| index["artist"].as_array().cloned().unwrap_or_default())
            .collect();
        Self {
            songs: all["searchResult3"]["song"].clone(),
            albums: all["searchResult3"]["album"].clone(),
            artists: Value::Array(artists),
        }
    }

    fn song(&self, title: &str) -> String {
        id_of(named(&self.songs, "title", title))
    }

    fn album(&self, name: &str) -> String {
        id_of(named(&self.albums, "name", name))
    }

    fn artist(&self, name: &str) -> String {
        id_of(named(&self.artists, "name", name))
    }
}

fn id_of(item: &Value) -> String {
    item["id"].as_str().expect("id").to_owned()
}

fn assert_ok(answer: &Answer, case: &str) {
    let text = answer.text();
    assert_eq!(answer.status, StatusCode::OK, "{case}");
    assert!(
        text.contains("status=\"ok\"") || text.contains("\"status\":\"ok\""),
        "{case}: {text}"
    );
}

fn assert_code(answer: &Answer, code: u32, case: &str) {
    let text = answer.text();
    assert_eq!(answer.status, StatusCode::OK, "{case}");
    assert_eq!(answer.content_type(), "application/xml", "{case}");
    assert!(text.contains("status=\"failed\""), "{case}: {text}");
    assert!(text.contains(&format!("code=\"{code}\"")), "{case}: {text}");
}

/// Turn the Subsonic API on or off in Settings, as the admin does.
async fn set_subsonic(rig: &CompatApp, enabled: bool) {
    let admin = rig.app.login_admin().await;
    let admin = [("authorization", admin.as_str())];
    let (status, mut apps) = rig
        .app
        .call("GET", "/api/v3/settings/connect-apps", &admin, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{apps}");
    apps["subsonic_enabled"] = json!(enabled);
    let (status, saved) = rig
        .app
        .call("PUT", "/api/v3/settings/connect-apps", &admin, Some(apps))
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
}

const XML_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><subsonic-response xmlns=\"http://subsonic.org/restapi\"";
/// `serverVersion` is DroppedNeedle's own version.
const ATTRS: &str = concat!(
    "version=\"1.16.1\" type=\"DroppedNeedle\" serverVersion=\"",
    env!("CARGO_PKG_VERSION"),
    "\" openSubsonic=\"true\""
);

/// Read-only and disjoint additive Subsonic wire-shape checks sharing one
/// booted app: pure read-only phases run first over the untouched scanned
/// library, then additive non-interfering wire-shape phases, then the
/// terminal disabled-API check right before shutdown. Mutating, rate-limit,
/// sound-analysis, transcoding, unscanned, restricted-library and fault
/// tests stay isolated on their own boots.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subsonic_read_wire_shapes() {
    let (outbound_origin, server) = wire_shape_outbound_server().await;
    let rig = CompatApp::start_with(
        "compat-sub-read-wire-shapes",
        crate::common::outbound_at(&outbound_origin),
    )
    .await;
    // Identification, repairs, management and operations move the catalog
    // revision as they work; stop them so the read-shape assertions see a
    // stable catalog. The scan loop stays for the scans these phases run.
    rig.hold_library_mutations().await;
    let client = Client::player(&rig);
    // Split read-only phases across two regular-user principals so both stay
    // well inside the per-principal 120-request browse burst without sleeping.
    let reader = Client::user(&rig, "bob").await;
    let ids = Ids::read(&client).await;

    // Layer 1: strictly read-only checks over the untouched scanned library.
    phase_envelopes_are_byte_exact(&rig, &reader).await;
    phase_xml_leaves_out_empty_values(&reader, &ids).await;
    phase_similar_songs_take_a_song_or_album_id(&reader, &ids).await;
    phase_search3_counts_go_up_to_the_cap(&reader).await;
    phase_transcode_decision_needs_a_json_post_for_an_existing_song(&rig, &reader, &ids).await;
    phase_error_codes(&rig, &reader, &ids).await;
    phase_binary_endpoints_render_errors_as_text(&rig, &client, &ids).await;

    // Layer 2: disjoint additive wire-shape checks in non-interfering order.
    phase_album_lists_name_the_release_type_of_their_tracks(&rig, &reader, &ids).await;
    phase_search3_finds_a_song_links_library_copy(&rig, &reader).await;
    phase_response_shapes(&rig, &client, &ids).await;
    phase_synced_lyrics_with_an_untimed_line_go_out_unsynced(&rig, &client, &ids).await;
    phase_cover_art_buckets_caching_and_misses(&rig, &client, &ids).await;
    phase_artist_info_lists_the_library_artists_kept_as_similar(&rig, &client, &ids).await;

    // Layer 3: terminal disabled-API check right before shutdown.
    phase_disabled_subsonic_api(&rig, &client).await;

    rig.stop().await;
    server.abort();
}

async fn phase_envelopes_are_byte_exact(rig: &CompatApp, client: &Client<'_>) {
    let ok = format!("{XML_HEAD} status=\"ok\" {ATTRS}");
    let cases = [
        (
            client.get("ping", &[]).await,
            "application/xml",
            format!("{ok}/>"),
        ),
        (
            client.get("ping", &[("f", "json")]).await,
            "application/json",
            concat!(
                "{\"subsonic-response\":{\"status\":\"ok\",\"version\":\"1.16.1\",\"type\":\"DroppedNeedle\",\"serverVersion\":\"",
                env!("CARGO_PKG_VERSION"),
                "\",\"openSubsonic\":true}}"
            )
            .to_owned(),
        ),
        // Endpoint names casefold and drop `.view`.
        (
            client.get("GETLICENSE", &[]).await,
            "application/xml",
            format!("{ok}><license valid=\"true\"/></subsonic-response>"),
        ),
        // Extensions are public and list every served extension.
        (
            unsigned(rig, "GET", "getOpenSubsonicExtensions", &[]).await,
            "application/xml",
            format!("{ok}><openSubsonicExtensions name=\"apiKeyAuthentication\"><versions>1</versions></openSubsonicExtensions><openSubsonicExtensions name=\"formPost\"><versions>1</versions></openSubsonicExtensions><openSubsonicExtensions name=\"transcodeOffset\"><versions>1</versions></openSubsonicExtensions><openSubsonicExtensions name=\"songLyrics\"><versions>1</versions><versions>2</versions></openSubsonicExtensions><openSubsonicExtensions name=\"playbackReport\"><versions>1</versions></openSubsonicExtensions><openSubsonicExtensions name=\"indexBasedQueue\"><versions>1</versions></openSubsonicExtensions><openSubsonicExtensions name=\"transcoding\"><versions>1</versions></openSubsonicExtensions></subsonic-response>"),
        ),
        (
            unsigned_from(rig, "GET", "ping", &[], "198.51.100.1").await,
            "application/xml",
            format!(
                "{XML_HEAD} status=\"failed\" {ATTRS}><error code=\"10\" message=\"Required parameter is missing.\"/></subsonic-response>"
            ),
        ),
    ];
    for (answer, content_type, expected) in cases {
        assert_eq!(answer.status, StatusCode::OK, "envelopes: {expected}");
        assert_eq!(answer.content_type(), content_type, "envelopes: {expected}");
        assert_eq!(answer.text(), expected, "envelopes");
    }
    assert_ok(&client.get("Ping.VIEW", &[]).await, "envelopes: ping.view");

    // Credentials that are neither one password, one token pair nor one
    // API key. Sent from their own address so refusal counts stay isolated.
    let malformed: [&[(&str, &str)]; 3] = [
        &[("u", PLAYER), ("t", "abc")],
        &[("u", PLAYER), ("p", "secret"), ("t", "a"), ("s", "b")],
        &[("u", PLAYER), ("u", PLAYER), ("p", "secret")],
    ];
    for pairs in malformed {
        let answer = unsigned_from(rig, "GET", "ping", pairs, "198.51.100.1").await;
        assert_code(&answer, 10, &format!("envelopes malformed: {pairs:?}"));
    }

    // An unknown method is a plain 404 in every format, for GET and POST.
    for format in ["json", "xml", "jsonp"] {
        for method in ["GET", "POST"] {
            let answer = client.send(method, "nope", &[("f", format)]).await;
            assert_eq!(
                (answer.status, answer.content_type()),
                (StatusCode::NOT_FOUND, "text/plain"),
                "envelopes unknown: {method} {format}"
            );
            assert_eq!(answer.text(), "404 page not found\n", "envelopes unknown");
        }
    }

    // JSONP wraps only a safe callback name, otherwise falls back to JSON.
    let answer = client
        .get("ping", &[("f", "jsonp"), ("callback", "app.cb$1")])
        .await;
    assert_eq!(
        answer.content_type(),
        "application/javascript",
        "envelopes jsonp"
    );
    let text = answer.text();
    assert!(
        text.starts_with("app.cb$1({\"subsonic-response\":") && text.ends_with("});"),
        "envelopes jsonp: {text}"
    );
    let answer = client
        .get("ping", &[("f", "jsonp"), ("callback", "alert(1)")])
        .await;
    assert_eq!(
        answer.content_type(),
        "application/json",
        "envelopes unsafe jsonp"
    );
    assert!(
        answer.text().starts_with("{\"subsonic-response\":"),
        "envelopes unsafe jsonp"
    );
}

/// The OpenSubsonic values JSON sends empty are left out of XML, as
/// Navidrome 0.62.0 leaves them out (recording
/// `navidrome-0.62.0-plays/getAlbum.xml`): an empty date or replay gain, an
/// empty string, a zero count, an empty list.
async fn phase_xml_leaves_out_empty_values(client: &Client<'_>, ids: &Ids) {
    let album = ids.album("Mezzanine");
    let json = client.ok("getAlbum", &[("id", &album)]).await;
    let (album_json, song_json) = (&json["album"], &json["album"]["song"][0]);
    for (value, empty) in [
        (&album_json["originalReleaseDate"], json!({})),
        (&album_json["userRating"], json!(0)),
        (&album_json["explicitStatus"], json!("")),
        (&album_json["moods"], json!([])),
        (&song_json["comment"], json!("")),
        (&song_json["bpm"], json!(0)),
    ] {
        assert_eq!(*value, empty, "xml_empty: JSON sends every value: {json}");
    }
    let listed = client.ok("getAlbumList", &[("type", "newest")]).await;
    assert_eq!(
        listed["albumList"]["album"][0]["replayGain"],
        json!({}),
        "xml_empty"
    );

    for (endpoint, pairs) in [
        ("getAlbum", vec![("id", album.as_str())]),
        ("getAlbumList", vec![("type", "newest")]),
    ] {
        let answer = client.get(endpoint, &pairs).await;
        assert_ok(&answer, &format!("xml_empty: {endpoint}"));
        let xml = answer.text();
        for left_out in [
            "<originalReleaseDate",
            "<replayGain/>",
            "<moods",
            "<recordLabels",
            " comment=\"\"",
            " bpm=\"0\"",
            " userRating=\"0\"",
            " explicitStatus=\"\"",
            " version=\"\"",
            " bitDepth=\"0\"",
        ] {
            assert!(
                !xml.contains(left_out),
                "xml_empty: {endpoint} sends {left_out}: {xml}"
            );
        }
        assert!(xml.contains(" duration=\""), "xml_empty: {endpoint}: {xml}");
    }
    let album_xml = client.get("getAlbum", &[("id", &album)]).await.text();
    assert!(
        album_xml.contains("<releaseDate year=\"1998\""),
        "xml_empty: {album_xml}"
    );
}

async fn phase_error_codes(rig: &CompatApp, client: &Client<'_>, ids: &Ids) {
    /// Endpoint, query pairs and the expected Subsonic error code.
    type Case<'a> = (&'a str, Vec<(&'a str, &'a str)>, u32);
    let (one, airbag) = (ids.song("One"), ids.song("Airbag"));
    let (one, airbag) = (one.as_str(), airbag.as_str());

    let authed: Vec<Case> = vec![
        ("ping", vec![("f", "yaml")], 10),
        ("getArtists", vec![("musicFolderId", "2")], 70),
        ("getArtist", vec![("id", one)], 70),
        ("getArtist", vec![("id", "xx-1")], 70),
        ("getSong", vec![("id", "tr-nope")], 70),
        ("getAlbumList2", vec![], 10),
        (
            "getAlbumList2",
            vec![("type", "byYear"), ("fromYear", "2020")],
            10,
        ),
        (
            "getAlbumList2",
            vec![("type", "newest"), ("fromYear", "2020")],
            10,
        ),
        ("getAlbumList2", vec![("type", "byGenre")], 10),
        ("getMusicDirectory", vec![("id", one)], 70),
        ("getPlaylist", vec![("id", "pl-nope")], 70),
        ("createPlaylist", vec![], 10),
        ("star", vec![], 10),
        ("star", vec![("id", "tr-nope")], 70),
        ("setRating", vec![("id", one), ("rating", "6")], 10),
        ("setRating", vec![("id", "tr-nope"), ("rating", "3")], 70),
        ("setRating", vec![("id", one)], 10),
        ("scrobble", vec![], 10),
        (
            "scrobble",
            vec![("id", one), ("id", airbag), ("time", "1")],
            0,
        ),
        (
            "reportPlayback",
            vec![("mediaId", one), ("mediaType", "song"), ("positionMs", "1")],
            10,
        ),
        (
            "createBookmark",
            vec![("id", "tr-nope"), ("position", "10")],
            70,
        ),
        ("getAlbumInfo2", vec![("id", "al-nope")], 70),
        ("getLyrics", vec![], 10),
        ("getSongsByGenre", vec![], 10),
        ("getUser", vec![], 10),
        ("startScan", vec![], 50),
        ("getTopSongs", vec![("artist", "Nobody")], 70),
        ("getSimilarSongs", vec![("id", "ar-nope")], 70),
        ("getSimilarSongs", vec![("id", "tr-nope")], 70),
        ("getSimilarSongs", vec![("id", "ge-rock")], 70),
        (
            "getTranscodeStream",
            vec![("mediaId", one), ("mediaType", "song")],
            10,
        ),
        (
            "getTranscodeDecision",
            vec![("mediaId", airbag), ("mediaType", "song")],
            10,
        ),
        ("savePlayQueue", vec![("id", one), ("id", airbag)], 10),
        ("savePlayQueue", vec![("current", one)], 10),
        (
            "savePlayQueueByIndex",
            vec![("id", one), ("currentIndex", "4")],
            10,
        ),
    ];
    for (endpoint, pairs, code) in authed {
        assert_code(
            &client.get(endpoint, &pairs).await,
            code,
            &format!("error_codes: {endpoint} {pairs:?}"),
        );
    }

    // The app password is also an API key, on its own.
    let key = [("apiKey", rig.secret.as_str()), ("c", "golden")];
    assert_ok(
        &unsigned(rig, "GET", "ping", &key).await,
        "error_codes: apiKey alone",
    );
    let refused: [Case; 3] = [
        (
            "ping",
            vec![("u", PLAYER), ("p", "wrong"), ("c", "golden")],
            40,
        ),
        ("ping", vec![("apiKey", "nope"), ("c", "golden")], 44),
        (
            "ping",
            vec![("apiKey", rig.secret.as_str()), ("u", PLAYER)],
            43,
        ),
    ];
    for (endpoint, pairs, code) in refused {
        let answer = unsigned_from(rig, "GET", endpoint, &pairs, "198.51.100.2").await;
        assert_code(
            &answer,
            code,
            &format!("error_codes refused: {endpoint} {pairs:?}"),
        );
    }
}

/// A disabled API answers code 0 before any lookup or auth.
async fn phase_disabled_subsonic_api(rig: &CompatApp, client: &Client<'_>) {
    set_subsonic(rig, false).await;
    for endpoint in ["ping", "nope"] {
        let answer = client.get(endpoint, &[]).await;
        assert_code(&answer, 0, &format!("disabled_api: {endpoint}"));
        assert!(
            answer.text().contains("disabled"),
            "disabled_api: {endpoint}"
        );
    }
}

/// Track radio (Music Assistant sends a song id): a song or album id stands
/// for its album artist, so both answer the songs the artist's own id does.
async fn phase_similar_songs_take_a_song_or_album_id(client: &Client<'_>, ids: &Ids) {
    let titles = |answer: Value| {
        let mut titles: Vec<String> = answer["similarSongs"]["song"]
            .as_array()
            .expect("songs")
            .iter()
            .map(|song| song["title"].as_str().expect("title").to_owned())
            .collect();
        titles.sort();
        titles
    };
    let by_artist = titles(
        client
            .ok("getSimilarSongs", &[("id", &ids.artist("Radiohead"))])
            .await,
    );
    assert_eq!(by_artist, ["Airbag", "Paranoid Android"], "similar_songs");
    for id in [ids.song("Airbag"), ids.album("OK Computer")] {
        let answer = client.ok("getSimilarSongs", &[("id", &id)]).await;
        assert_eq!(titles(answer), by_artist, "similar_songs: {id}");
    }
}

/// An album's release types in every list that names it, not only in
/// `getAlbum`: the type most of its tracks carry, lowercased, plus
/// "compilation" for a compilation, and "album" when no track names one.
async fn phase_album_lists_name_the_release_type_of_their_tracks(
    rig: &CompatApp,
    client: &Client<'_>,
    ids: &Ids,
) {
    rig.app
        .seed(
            "UPDATE local_tracks SET release_type = ' EP ' WHERE title = 'Airbag'; \
             UPDATE local_tracks SET release_type = 'ep' WHERE title = 'Paranoid Android'; \
             UPDATE local_tracks SET release_type = 'Single' WHERE title = 'Teardrop'; \
             UPDATE local_tracks SET release_type = 'Soundtrack' WHERE title = 'Song A'; \
             UPDATE local_tracks SET release_type = '  ' WHERE title = 'One'",
        )
        .await;
    let expected = [
        ("OK Computer", json!(["ep"])),
        ("Mezzanine", json!(["single"])),
        ("Now Thats Music", json!(["soundtrack", "compilation"])),
        ("Achtung Baby", json!(["album"])),
        ("望厚", json!(["album"])),
    ];
    let types_in = |albums: &Value, name: &str| named(albums, "name", name)["releaseTypes"].clone();

    let listed = client
        .ok(
            "getAlbumList2",
            &[("type", "alphabeticalByName"), ("size", "50")],
        )
        .await;
    let searched = client
        .ok(
            "search3",
            &[("query", ""), ("albumCount", "50"), ("songCount", "0")],
        )
        .await;
    for (name, types) in &expected {
        assert_eq!(
            &types_in(&listed["albumList2"]["album"], name),
            types,
            "release_types list {name}"
        );
        assert_eq!(
            &types_in(&searched["searchResult3"]["album"], name),
            types,
            "release_types search {name}"
        );
        let album = client.ok("getAlbum", &[("id", &ids.album(name))]).await;
        assert_eq!(
            &album["album"]["releaseTypes"], types,
            "release_types getAlbum {name}"
        );
    }
    let artist = client
        .ok("getArtist", &[("id", &ids.artist("Radiohead"))])
        .await;
    assert_eq!(
        types_in(&artist["artist"]["album"], "OK Computer"),
        json!(["ep"]),
        "release_types getArtist"
    );
}

/// The library's six tracks planted around Airbag, at these angles: their
/// distances from it are 0.0038, 0.0055, 0.0152 and 0.0219, and Paranoid
/// Android, at 60 degrees, is past the cut-off. 桃源へ is left out of
/// `planted` so a test can plant it last.
const SOUNDS: [(&str, f64); 5] = [
    ("Airbag", 0.0),
    ("Teardrop", 5.0),
    ("One", -6.0),
    ("Song A", 10.0),
    ("Paranoid Android", 60.0),
];
const LAST_SOUND: (&str, f64) = ("桃源へ", -12.0);

/// The titles of a list of songs, in order.
fn titles_of(songs: &Value) -> Vec<String> {
    songs
        .as_array()
        .map(|songs| {
            songs
                .iter()
                .map(|song| song["title"].as_str().expect("title").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The extension names `getOpenSubsonicExtensions` lists.
async fn extension_names(rig: &CompatApp) -> Vec<String> {
    let answer = unsigned(rig, "GET", "getOpenSubsonicExtensions", &[("f", "json")]).await;
    let body: Value = serde_json::from_slice(&answer.body).expect("json answer");
    body["subsonic-response"]["openSubsonicExtensions"]
        .as_array()
        .expect("extensions")
        .iter()
        .map(|extension| extension["name"].as_str().expect("name").to_owned())
        .collect()
}

/// While sound analysis is off, or has analysed fewer than nine in ten of
/// the library's tracks (five of six here), the sound endpoints are unknown
/// methods, the extension is not listed and similar songs answer the album
/// artist's tracks. Once it covers nine in ten: similar songs walk by sound from the song, getSonicSimilarTracks
/// lists the nearest first with `1 - distance`, findSonicPath starts and
/// ends on the songs it was given, and both answer the shapes pinned in
/// `subsonic_sonic_match.json` (JSON) and `subsonic_sonic_match_xml.json`
/// (Navidrome's XML).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sound_answers_similar_songs_and_the_sonic_endpoints() {
    use crate::common::compat::{Trace, assert_golden};

    let rig = CompatApp::start("compat-sub-sound").await;
    let client = Client::player(&rig);
    let ids = Ids::read(&client).await;
    let airbag = ids.song("Airbag");
    let not_served = |answer: Answer, case: &str| {
        assert_eq!(
            (answer.status, answer.content_type()),
            (StatusCode::NOT_FOUND, "text/plain"),
            "{case}"
        );
    };
    let sorted = |mut titles: Vec<String>| {
        titles.sort();
        titles
    };
    let fallback = ["Airbag", "Paranoid Android"];

    for (title, degrees) in SOUNDS {
        rig.plant_sound(title, degrees).await;
    }
    for on in [false, true] {
        rig.set_sound_analysis(on).await;
        assert!(
            !extension_names(&rig)
                .await
                .contains(&"sonicSimilarity".to_owned()),
            "listed while on is {on} and five of six tracks are analysed"
        );
        not_served(
            client
                .get("getSonicSimilarTracks", &[("id", &airbag)])
                .await,
            "similar tracks not served",
        );
        let answer = client.ok("getSimilarSongs", &[("id", &airbag)]).await;
        assert_eq!(
            sorted(titles_of(&answer["similarSongs"]["song"])),
            fallback,
            "the album artist's songs while on is {on}"
        );
    }

    rig.set_sound_analysis(false).await;
    rig.plant_sound(LAST_SOUND.0, LAST_SOUND.1).await;
    rig.set_sound_analysis(true).await;
    assert!(
        extension_names(&rig)
            .await
            .contains(&"sonicSimilarity".to_owned()),
        "listed once nine in ten are analysed"
    );
    for endpoint in ["getSonicSimilarTracks", "findSonicPath"] {
        let answer = unsigned(&rig, "GET", endpoint, &[("id", &airbag)]).await;
        assert_code(&answer, 10, &format!("{endpoint} without credentials"));
    }
    let walked = ["Teardrop", "Song A", "One", "桃源へ"];
    for (endpoint, key) in [
        ("getSimilarSongs", "similarSongs"),
        ("getSimilarSongs2", "similarSongs2"),
    ] {
        let answer = client.ok(endpoint, &[("id", &airbag)]).await;
        assert_eq!(titles_of(&answer[key]["song"]), walked, "{endpoint}");
    }
    let answer = client
        .ok("getSimilarSongs", &[("id", &ids.song("Paranoid Android"))])
        .await;
    assert_eq!(
        sorted(titles_of(&answer["similarSongs"]["song"])),
        fallback,
        "nothing near enough answers the album artist's songs"
    );

    let mut trace = Trace::new(&rig);
    let auth = rig.subsonic_auth("golden");
    let nearest = trace
        .get(
            &crate::common::compat::rest(&format!("getSonicSimilarTracks?id={airbag}"), &auth),
            &[],
        )
        .await;
    let matches = &nearest["subsonic-response"]["sonicMatch"];
    assert_eq!(
        matches
            .as_array()
            .expect("matches")
            .iter()
            .map(|found| found["entry"]["title"].as_str().expect("title"))
            .collect::<Vec<_>>(),
        ["Teardrop", "One", "Song A", "桃源へ"],
        "nearest first"
    );
    assert!(
        (matches[0]["similarity"].as_f64().expect("similarity") - 0.9962).abs() < 1e-4,
        "{matches}"
    );
    let path = trace
        .get(
            &crate::common::compat::rest(
                &format!(
                    "findSonicPath?startSongId={airbag}&endSongId={}&count=3",
                    ids.song("桃源へ")
                ),
                &auth,
            ),
            &[],
        )
        .await;
    let steps = &path["subsonic-response"]["sonicMatch"];
    assert_eq!(
        steps
            .as_array()
            .expect("path")
            .iter()
            .map(|found| found["entry"]["title"].as_str().expect("title"))
            .collect::<Vec<_>>(),
        ["Airbag", "One", "桃源へ"],
        "the path starts and ends on the songs given"
    );
    assert_eq!(steps[0]["similarity"], json!(1.0), "{steps}");
    assert_golden("subsonic_sonic_match.json", &trace.body());

    let id = regex::Regex::new("[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
        .expect("id pattern");
    let time = regex::Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?Z").expect("time");
    for (method, form) in [("GET", false), ("POST", true)] {
        let pairs = [("id", airbag.as_str()), ("count", "1")];
        let answer = if form {
            client.form("getSonicSimilarTracks", &pairs).await
        } else {
            client.get("getSonicSimilarTracks", &pairs).await
        };
        assert_eq!(answer.content_type(), "application/xml", "{method}");
        let xml = answer.text().replace(
            &format!("serverVersion=\"{}\"", env!("CARGO_PKG_VERSION")),
            "serverVersion=\"<version>\"",
        );
        let xml = time.replace_all(&xml, "<time>");
        let xml = id.replace_all(&xml, "<id>");
        assert_golden("subsonic_sonic_match_xml.json", &json!({ "xml": xml }));
    }

    // OpenSubsonic `moods` hydration from `library_track_sound_tags` + `CompatSound` `SkipProfile`.
    rig.app
        .seed(
            "INSERT INTO library_track_sound_tags \
             (local_track_id, analysis_version, tag_slug, score, stat_revision) \
             SELECT id, (SELECT MAX(analysis_version) FROM library_sound_analyses), 'chill', 200, stat_revision \
             FROM local_tracks WHERE title = 'Airbag' \
             UNION ALL \
             SELECT id, (SELECT MAX(analysis_version) FROM library_sound_analyses), 'electronic', 180, stat_revision \
             FROM local_tracks WHERE title = 'Airbag'",
        )
        .await;
    let song = client.ok("getSong", &[("id", airbag.as_str())]).await;
    assert_eq!(
        song["song"]["moods"],
        json!(["Chill", "Electronic"]),
        "OpenSubsonic getSong must hydrate curated sound tags into moods: {song}"
    );

    let now_ms = rig.app.state().catalog.sound.clock.now_ms();
    rig.app
        .seed(format!(
            "INSERT INTO media_playback_events \
             (id, user_id, local_track_id, track_name, artist_name, source, client, \
              started_at, ended_at, listened_ms, duration_ms, ended_by, came_from, counted) \
             SELECT 'compat-sk-1-' || u.id, u.id, t.id, t.title, 'Massive Attack', 'local', 'subsonic', \
                    {}, {}, 12000, 200000, 'skipped', 'library', 0 \
             FROM auth_users u, local_tracks t \
             WHERE t.title = 'Teardrop' \
             UNION ALL \
             SELECT 'compat-sk-2-' || u.id, u.id, t.id, t.title, 'Massive Attack', 'local', 'subsonic', \
                    {}, {}, 12000, 200000, 'skipped', 'library', 0 \
             FROM auth_users u, local_tracks t \
             WHERE t.title = 'Teardrop'",
            now_ms - 75_000,
            now_ms - 60_000,
            now_ms - 135_000,
            now_ms - 120_000,
        ))
        .await;
    let after_skip = client
        .ok(
            "getSonicSimilarTracks",
            &[("id", airbag.as_str()), ("count", "4")],
        )
        .await;
    let after_titles: Vec<&str> = after_skip["sonicMatch"]
        .as_array()
        .expect("sonicMatch")
        .iter()
        .map(|m| m["entry"]["title"].as_str().expect("title"))
        .collect();
    assert!(
        !after_titles.contains(&"Teardrop"),
        "CompatSound must respect user's SkipProfile and exclude rested Teardrop: {after_titles:?}"
    );
    rig.stop().await;
}

/// getArtistInfo lists, from the similar-artists answer Discover keeps,
/// only the artists the library holds, in that answer's order (score over
/// listeners, so the famous U2 goes after Massive Attack), in each
/// endpoint's shape. An artist with no kept answer lists none, and asking
/// records nothing as wanted.
async fn phase_artist_info_lists_the_library_artists_kept_as_similar(
    rig: &CompatApp,
    client: &Client<'_>,
    ids: &Ids,
) {
    const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    const U2: &str = "a3cb23fc-acd3-4ce0-8f36-1e5aa6a18432";
    const MASSIVE_ATTACK: &str = "10adbe5e-a2c0-4bf3-8249-2b4cbf6e6ca8";
    const ELSEWHERE: &str = "00000000-0000-4000-8000-0000000000aa";
    for (name, mbid) in [
        ("Radiohead", RADIOHEAD),
        ("U2", U2),
        ("Massive Attack", MASSIVE_ATTACK),
    ] {
        rig.app
            .seed_with(
                "INSERT OR REPLACE INTO local_artist_external_identities \
                 (local_artist_id, provider, provider_artist_id, decision_source, selected_at) \
                 SELECT id, 'musicbrainz', ?2, 'manual', 1000 FROM local_artists \
                 WHERE display_name = ?1",
                [name, mbid],
            )
            .await;
    }
    rig.app
        .seed(format!(
            "INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, outcome, fetched_at, \
             due_at, read_at) VALUES ('{RADIOHEAD}', 'neighbours', 'listenbrainz_labs', \
             'found', 1, 1, 1);
             INSERT INTO catalog_artist_neighbours (artist_mbid, source, rank, neighbour_mbid, \
             neighbour_name, score) VALUES \
             ('{RADIOHEAD}', 'listenbrainz_labs', 0, '{U2}', 'U2', 1.0), \
             ('{RADIOHEAD}', 'listenbrainz_labs', 1, '{ELSEWHERE}', 'Elsewhere', 0.9), \
             ('{RADIOHEAD}', 'listenbrainz_labs', 2, '{MASSIVE_ATTACK}', 'Massive Attack', 0.5);
             INSERT INTO catalog_fact_fetches (artist_mbid, kind, source, outcome, fetched_at, \
             due_at, read_at) VALUES ('{U2}', 'listeners', 'listenbrainz', 'found', 1, 1, 1), \
             ('{ELSEWHERE}', 'listeners', 'listenbrainz', 'found', 1, 1, 1), \
             ('{MASSIVE_ATTACK}', 'listeners', 'listenbrainz', 'found', 1, 1, 1);
             INSERT INTO catalog_artist_listeners (artist_mbid, listeners, listens) VALUES \
             ('{U2}', 1000000, 1), ('{ELSEWHERE}', 100, 1), ('{MASSIVE_ATTACK}', 10000, 1);"
        ))
        .await;
    let fetch_rows = || {
        rig.app
            .db()
            .query_row("SELECT COUNT(*) FROM catalog_fact_fetches", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("fetch rows count")
    };
    let names = |answer: &Value, key: &str| -> Vec<String> {
        answer[key]["similarArtist"]
            .as_array()
            .expect("similar artists")
            .iter()
            .map(|artist| artist["name"].as_str().expect("name").to_owned())
            .collect()
    };
    let radiohead = ids.artist("Radiohead");
    let info2 = client.ok("getArtistInfo2", &[("id", &radiohead)]).await;
    assert_eq!(
        names(&info2, "artistInfo2"),
        ["Massive Attack", "U2"],
        "artist_info"
    );
    assert_eq!(
        info2["artistInfo2"]["similarArtist"][0]["id"],
        json!(ids.artist("Massive Attack")),
        "artist_info"
    );
    assert!(
        info2["artistInfo2"]["similarArtist"][0]["albumCount"].is_number(),
        "artist_info: an ID3 artist: {info2}"
    );
    let info = client.ok("getArtistInfo", &[("id", &radiohead)]).await;
    assert_eq!(
        names(&info, "artistInfo"),
        ["Massive Attack", "U2"],
        "artist_info"
    );
    assert!(
        info["artistInfo"]["similarArtist"][0]["albumCount"].is_null(),
        "artist_info: a file-structure artist: {info}"
    );
    let one = client
        .ok("getArtistInfo2", &[("id", &radiohead), ("count", "1")])
        .await;
    assert_eq!(
        names(&one, "artistInfo2"),
        ["Massive Attack"],
        "artist_info count=1"
    );
    let before = fetch_rows();
    let u2 = client
        .ok("getArtistInfo2", &[("id", &ids.artist("U2"))])
        .await;
    assert_eq!(
        names(&u2, "artistInfo2"),
        Vec::<String>::new(),
        "artist_info u2"
    );
    assert_eq!(
        fetch_rows(),
        before,
        "artist_info: nothing is wanted for U2"
    );
}

/// OpenSubsonic requires a start on every line of a synced set, and Music
/// Assistant drops its whole track sync on a line without one: synced
/// lyrics with an untimed line go out unsynced, with no times at all.
async fn phase_synced_lyrics_with_an_untimed_line_go_out_unsynced(
    rig: &CompatApp,
    client: &Client<'_>,
    ids: &Ids,
) {
    std::fs::write(
        rig.app
            .config
            .root_app_dir
            .join("music/Radiohead/OK Computer/01 Airbag.lrc"),
        "[00:00.50]A line with its time\nA line without one\n",
    )
    .expect("lyrics file writes");
    rig.app.scan_library().await;
    rig.wait_for_lyrics_mark("Airbag").await;
    let airbag = ids.song("Airbag");
    for enhanced in ["false", "true"] {
        let answer = client
            .ok(
                "getLyricsBySongId",
                &[("id", &airbag), ("enhanced", enhanced)],
            )
            .await;
        let structured = &answer["lyricsList"]["structuredLyrics"][0];
        assert_eq!(
            structured["synced"],
            json!(false),
            "untimed_lyrics({enhanced}): {answer}"
        );
        assert_eq!(
            structured["line"],
            json!([
                {"value": "A line with its time"},
                {"value": "A line without one"},
            ]),
            "untimed_lyrics({enhanced}): {answer}"
        );
        assert!(
            structured
                .get("cueLine")
                .is_none_or(|cues| cues.as_array().is_some_and(Vec::is_empty)),
            "untimed_lyrics({enhanced}): {answer}"
        );
    }
}

/// A playlist an app sees as two songs, S1 and S2, holding four entries
/// `[H1, S1, H2, S2]`: H1 waits for a download (no library file) and H2's
/// file is gone. A Spotify source row names S1. Returns its Subsonic id
/// and the entry ids in that order.
async fn hidden_songs_playlist(rig: &CompatApp, ids: &Ids, name: &str) -> (String, [String; 4]) {
    let client = Client::player(rig);
    let songs = ["Airbag", "One", "Teardrop", "Paranoid Android"].map(|title| ids.song(title));
    let mut pairs = vec![("name", name)];
    pairs.extend(songs.iter().map(|song| ("songId", song.as_str())));
    let made = client.ok("createPlaylist", &pairs).await;
    let playlist = id_of(&made["playlist"]);
    let pid = playlist.trim_start_matches("pl-").to_owned();
    let entries = entry_order(rig, &pid);
    let [h1, s1, h2, s2]: [String; 4] = entries.try_into().expect("four entries");
    rig.app
        .seed(format!(
            "UPDATE catalog_playlist_tracks SET library_file_id = NULL, album_id = NULL, \
             source_type = 'youtube' WHERE id = '{h1}'; \
             UPDATE catalog_playlist_tracks SET library_file_id = 'gone-file' WHERE id = '{h2}'; \
             INSERT INTO catalog_playlist_source_songs (playlist_id, source_song_id, entry_id, \
             seen_at) VALUES ('{pid}', 'spotify-song-1', '{s1}', 1)"
        ))
        .await;
    let shown = client.ok("getPlaylist", &[("id", &playlist)]).await;
    let titles: Vec<&str> = shown["playlist"]["entry"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["title"].as_str().expect("title"))
        .collect();
    assert_eq!(
        titles,
        ["One", "Paranoid Android"],
        "the app sees S1 and S2"
    );
    (playlist, [h1, s1, h2, s2])
}

/// The entry ids of playlist `pid`, in order.
fn entry_order(rig: &CompatApp, pid: &str) -> Vec<String> {
    let db = rig.app.db();
    let mut stmt = db
        .prepare("SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1 ORDER BY position")
        .expect("prepares");
    stmt.query_map([pid], |row| row.get(0))
        .expect("reads")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// The entry playlist `pid`'s Spotify source row points at.
fn source_entry(rig: &CompatApp, pid: &str) -> Option<String> {
    rig.app
        .db()
        .query_row(
            "SELECT entry_id FROM catalog_playlist_source_songs WHERE playlist_id = ?1",
            [pid],
            |row| row.get(0),
        )
        .expect("source row reads")
}

/// A Subsonic app's playlist edits count only the songs it is shown, so
/// songs waiting for a download and entries whose file is gone are never
/// removed or moved by them. Removing index 0 removes S1, and an index
/// past the shown list removes nothing. A rewrite keeps the hidden entries
/// at their places and the kept songs' entry ids (and so their source
/// rows), by the owner or by an editor, and dropping a song deletes only
/// its entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playlist_edits_change_only_the_songs_an_app_sees() {
    let rig = CompatApp::start("compat-sub-hidden-songs").await;
    let owner = Client::player(&rig);
    let ids = Ids::read(&owner).await;
    let (one, paranoid) = (ids.song("One"), ids.song("Paranoid Android"));
    let pid = |playlist: &str| playlist.trim_start_matches("pl-").to_owned();

    let (playlist, [h1, _, h2, s2]) = hidden_songs_playlist(&rig, &ids, "Remove first").await;
    owner
        .ok(
            "updatePlaylist",
            &[("playlistId", &playlist), ("songIndexToRemove", "0")],
        )
        .await;
    assert_eq!(
        entry_order(&rig, &pid(&playlist)),
        [h1.as_str(), h2.as_str(), s2.as_str()]
    );

    let (playlist, entries) = hidden_songs_playlist(&rig, &ids, "Remove past").await;
    owner
        .ok(
            "updatePlaylist",
            &[("playlistId", &playlist), ("songIndexToRemove", "2")],
        )
        .await;
    assert_eq!(entry_order(&rig, &pid(&playlist)), entries);

    let (playlist, [h1, s1, h2, s2]) = hidden_songs_playlist(&rig, &ids, "Reversed").await;
    owner
        .ok(
            "createPlaylist",
            &[
                ("playlistId", &playlist),
                ("songId", &paranoid),
                ("songId", &one),
            ],
        )
        .await;
    assert_eq!(
        entry_order(&rig, &pid(&playlist)),
        [h1.as_str(), s2.as_str(), h2.as_str(), s1.as_str()]
    );
    assert_eq!(source_entry(&rig, &pid(&playlist)).as_ref(), Some(&s1));

    let (playlist, [h1, s1, h2, _]) = hidden_songs_playlist(&rig, &ids, "Dropped").await;
    owner
        .ok(
            "createPlaylist",
            &[("playlistId", &playlist), ("songId", &one)],
        )
        .await;
    assert_eq!(
        entry_order(&rig, &pid(&playlist)),
        [h1.as_str(), s1.as_str(), h2.as_str()]
    );

    let (playlist, [h1, s1, h2, s2]) = hidden_songs_playlist(&rig, &ids, "Edited").await;
    let editor = Client::admin(&rig).await;
    rig.app
        .seed(format!(
            "INSERT INTO catalog_playlist_members (playlist_id, user_id, can_edit, added_at) \
             SELECT '{}', id, 1, 1 FROM auth_users WHERE username = 'admin'",
            pid(&playlist)
        ))
        .await;
    editor
        .ok(
            "createPlaylist",
            &[
                ("playlistId", &playlist),
                ("songId", &paranoid),
                ("songId", &one),
            ],
        )
        .await;
    assert_eq!(
        entry_order(&rig, &pid(&playlist)),
        [h1.as_str(), s2.as_str(), h2.as_str(), s1.as_str()]
    );
    assert_eq!(source_entry(&rig, &pid(&playlist)).as_ref(), Some(&s1));
    rig.stop().await;
}

/// Syncing clients page search3 through its counts. Artist and album counts of
/// 1000 and a song count of 2000 answer ok at offsets 0 and 1000; one past the
/// cap is the parameter error, never a shorter page.
async fn phase_search3_counts_go_up_to_the_cap(client: &Client<'_>) {
    for offset in ["0", "1000"] {
        client
            .ok(
                "search3",
                &[
                    ("query", ""),
                    ("artistCount", "1000"),
                    ("artistOffset", offset),
                    ("albumCount", "1000"),
                    ("songCount", "2000"),
                ],
            )
            .await;
    }
    let over = client
        .get("search3", &[("query", ""), ("artistCount", "2001")])
        .await;
    assert_code(&over, 10, "search_cap: artistCount above the cap");
}

/// Combined outbound loopback server for the shared read wire-shape suite:
/// iTunes/MusicBrainz for Apple Music song links plus LRCLIB for lyrics lookup.
async fn wire_shape_outbound_server() -> (String, droppedneedle_testkit::usenet::ServerGuard) {
    use axum::extract::Query;
    use axum::http::header::CONTENT_TYPE;
    use axum::response::IntoResponse;
    use std::collections::HashMap;

    let itunes_lookup = |Query(query): Query<HashMap<String, String>>| async move {
        let answer = if query.get("id").map(String::as_str) == Some("1440783625") {
            let mut body: serde_json::Value =
                serde_json::from_str(include_str!("../fixtures/itunes/lookup_song.json"))
                    .expect("itunes fixture");
            body["results"][0]["trackName"] = json!("One");
            body["results"][0]["artistName"] = json!("U2");
            body["results"][0]["trackTimeMillis"] = json!(276_000);
            body
        } else {
            json!({"resultCount": 0, "results": []})
        };
        ([(CONTENT_TYPE, "application/json")], answer.to_string()).into_response()
    };
    let recordings = |Query(query): Query<HashMap<String, String>>| async move {
        let found = query
            .get("query")
            .is_some_and(|q| q.contains(r#"recording:"One" AND artist:"U2""#));
        let hits = if found {
            json!([{
                "id": "rec-link-one",
                "score": 100,
                "title": "One",
                "length": 276_000,
                "artist-credit": [{"name": "U2", "artist": {"id": "artist-u2", "name": "U2"}}],
                "releases": [{
                    "id": "rel-link-one",
                    "title": "Achtung Baby",
                    "status": "Official",
                    "release-group": {"id": "rg-link-one", "title": "Achtung Baby", "primary-type": "Album"},
                }],
            }])
        } else {
            json!([])
        };
        (
            [(CONTENT_TYPE, "application/json")],
            json!({"count": hits.as_array().map_or(0, Vec::len), "offset": 0, "recordings": hits})
                .to_string(),
        )
            .into_response()
    };
    let lrclib_get = |Query(query): Query<HashMap<String, String>>| async move {
        if query.get("track_name").map(String::as_str) != Some("One") {
            return (
                StatusCode::NOT_FOUND,
                [(CONTENT_TYPE, "application/json")],
                include_str!("../fixtures/lrclib/get_not_found.json"),
            )
                .into_response();
        }
        (
            [(CONTENT_TYPE, "application/json")],
            include_str!("../fixtures/lrclib/get_found.json"),
        )
            .into_response()
    };
    let router = axum::Router::new()
        .route("/itunes/lookup", axum::routing::get(itunes_lookup))
        // The app reads MusicBrainz through BrainzMash, its default source.
        .route("/brainzmash/recording", axum::routing::get(recordings))
        .route("/lrclib/api/get", axum::routing::get(lrclib_get));
    droppedneedle_testkit::usenet::serve_loopback(router)
        .await
        .expect("wire shape outbound server starts")
}

/// An app searching a song link gets the library's copy of the song it
/// names, and no artists or albums; a link MusicBrainz knows nothing for
/// finds nothing, never a text search of the link.
async fn phase_search3_finds_a_song_links_library_copy(rig: &CompatApp, client: &Client<'_>) {
    rig.app
        .seed(
            "UPDATE local_tracks SET embedded_recording_mbid = 'rec-link-one' \
             WHERE relative_path = 'U2/Achtung Baby/03 One.mp3'; \
             UPDATE local_track_external_identities SET recording_mbid = 'rec-link-one' \
             WHERE local_track_id = (SELECT id FROM local_tracks \
             WHERE relative_path = 'U2/Achtung Baby/03 One.mp3')",
        )
        .await;

    let found = client
        .ok(
            "search3",
            &[("query", "https://music.apple.com/us/song/one/1440783625")],
        )
        .await;
    let result = &found["searchResult3"];
    let titles: Vec<&str> = result["song"]
        .as_array()
        .map(|songs| {
            songs
                .iter()
                .filter_map(|song| song["title"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(titles, vec!["One"], "song_link: {found}");
    assert!(
        result["artist"].as_array().is_none_or(Vec::is_empty),
        "song_link: {found}"
    );
    assert!(
        result["album"].as_array().is_none_or(Vec::is_empty),
        "song_link: {found}"
    );

    let other = client
        .ok(
            "search3",
            &[("query", "https://music.apple.com/us/song/99999999999")],
        )
        .await;
    assert!(
        other["searchResult3"]["song"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "song_link miss: {other}"
    );
}

async fn phase_response_shapes(rig: &CompatApp, client: &Client<'_>, ids: &Ids) {
    type Case<'a> = (&'a str, Vec<(&'a str, &'a str)>, Vec<&'a str>, Vec<&'a str>);
    // The lyrics lookup skips a track shorter than a second, as every
    // fixture track is.
    rig.app
        .seed(
            "UPDATE local_tracks SET duration_seconds = 200 \
             WHERE relative_path = 'U2/Achtung Baby/03 One.mp3'",
        )
        .await;
    // Word-timed lyrics beside Teardrop: two singers, background vocals and
    // a French translation.
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/library/lyrics_words.ttml"),
        rig.app
            .config
            .root_app_dir
            .join("music/Massive Attack/Mezzanine/04 Teardrop.ttml"),
    )
    .expect("lyrics file copies");
    rig.app.scan_library().await;
    rig.wait_for_lyrics_mark("Teardrop").await;
    // Give One a second genre the way a scan writes a two-genre tag: two rows
    // in local_track_genres plus the joined scalar text on track and album.
    rig.app
        .seed(
            "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
             SELECT id, 1, 'Shoegaze', 'shoegaze', 'local' FROM local_tracks \
             WHERE relative_path = 'U2/Achtung Baby/03 One.mp3'; \
             UPDATE local_tracks SET genre = 'Rock; Shoegaze', genre_folded = 'rock; shoegaze' \
             WHERE relative_path = 'U2/Achtung Baby/03 One.mp3'; \
             UPDATE local_albums SET primary_genre = 'Rock; Shoegaze' \
             WHERE id = (SELECT local_album_id FROM local_tracks \
             WHERE relative_path = 'U2/Achtung Baby/03 One.mp3'); \
             UPDATE library_catalog_revision SET value = value + 1;",
        )
        .await;
    let (one, airbag) = (ids.song("One"), ids.song("Airbag"));
    let teardrop = ids.song("Teardrop");
    let ok_computer = ids.album("OK Computer");
    let (u2, radiohead) = (ids.artist("U2"), ids.artist("Radiohead"));

    // Articles are ignored when bucketing.
    use droppedneedle_compat::subsonic::browse::index_letter;
    assert_eq!(index_letter("The Beatles"), 'B');
    assert_eq!(index_letter("Los Lobos"), 'L');
    assert_eq!(index_letter("ユキ"), 'ユ');

    // lastModified is when the library last changed, in milliseconds, as
    // apps read it (#696). Only its echo means unchanged, and a change to the
    // library moves it on.
    let indexes = client.ok("getIndexes", &[]).await;
    let changed_at = indexes["indexes"]["lastModified"]
        .as_i64()
        .expect("lastModified");
    assert!(
        changed_at > 1_700_000_000_000,
        "response_shapes: a time: {changed_at}"
    );
    assert_eq!(
        client.ok("getArtists", &[]).await["artists"]["lastModified"],
        changed_at,
        "response_shapes: both answers say the same"
    );
    let earlier = (changed_at - 1).to_string();
    let echoed = changed_at.to_string();
    let unchanged = client
        .get("getIndexes", &[("ifModifiedSince", &echoed)])
        .await
        .text();
    assert!(
        unchanged.contains(&format!("lastModified=\"{changed_at}\""))
            && !unchanged.contains("<index "),
        "response_shapes: unchanged {unchanged}"
    );
    let changed = client
        .get("getIndexes", &[("ifModifiedSince", &earlier)])
        .await
        .text();
    assert!(
        changed.contains("<index "),
        "response_shapes: changed {changed}"
    );
    rig.app
        .seed("UPDATE library_catalog_revision SET value = value + 1".to_owned())
        .await;
    let moved = client.ok("getIndexes", &[]).await["indexes"]["lastModified"]
        .as_i64()
        .expect("lastModified");
    assert!(
        moved > changed_at,
        "response_shapes: {moved} after {changed_at}"
    );

    // What the calls below read: a playlist with two songs and an entry
    // with no library file, a star, a song playing, a queue and a bookmark.
    let made = client
        .ok(
            "createPlaylist",
            &[("name", "Mix"), ("songId", &one), ("songId", &airbag)],
        )
        .await;
    let playlist = id_of(&made["playlist"]);
    let bearer = player_session(rig).await;
    let (status, added) = rig
        .app
        .call(
            "POST",
            &format!(
                "/api/v3/playlists/{}/tracks",
                playlist.trim_start_matches("pl-")
            ),
            &[("authorization", bearer.as_str())],
            Some(json!({"tracks": [{
                "track_name": "Elsewhere",
                "artist_name": "Nobody",
                "album_name": "Nowhere",
                "source_type": "youtube",
            }]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "response_shapes: {added}");
    client.ok("star", &[("id", &one)]).await;
    client
        .ok("scrobble", &[("id", &one), ("submission", "false")])
        .await;
    client
        .ok(
            "savePlayQueue",
            &[("id", &one), ("current", &one), ("position", "1000")],
        )
        .await;
    client
        .ok(
            "createBookmark",
            &[("id", &one), ("position", "5000"), ("comment", "chorus")],
        )
        .await;

    let parent = format!("parent=\"{radiohead}\"");
    let cover = format!("coverArt=\"{playlist}\"");
    let cases: Vec<Case> = vec![
        (
            "getMusicFolders",
            vec![],
            vec!["musicFolder id=\"1\""],
            vec![],
        ),
        (
            "getArtists",
            vec![("musicFolderId", "1"), ("musicFolderId", "1")],
            vec![],
            vec![],
        ),
        // Album artists only: the compilation's track artist is no entry.
        (
            "getArtists",
            vec![],
            vec![
                "ignoredArticles=\"The El La Los Las Le Les\"",
                "<index name=\"M\">",
                "<index name=\"R\">",
                "<index name=\"U\">",
                "<index name=\"V\">",
                "<index name=\"ユ\">",
            ],
            vec!["<index name=\"A\">"],
        ),
        ("getArtist", vec![("id", &u2)], vec!["Achtung Baby"], vec![]),
        (
            "getAlbum",
            vec![("id", &ok_computer)],
            vec![
                "Airbag",
                "Paranoid Android",
                "mediaType=\"song\"",
                "channelCount=\"2\"",
            ],
            vec![],
        ),
        (
            "getSong",
            vec![("id", &airbag)],
            vec![
                "contentType=\"audio/flac\"",
                "suffix=\"flac\"",
                "<genres name=\"Alternative Rock\"/>",
            ],
            vec!["transcodedContentType"],
        ),
        (
            "getAlbumList2",
            vec![("type", "byYear"), ("fromYear", "0"), ("toYear", "2000")],
            vec!["OK Computer", "Achtung Baby", "Mezzanine"],
            vec!["Now Thats Music"],
        ),
        (
            "getAlbumList2",
            vec![("type", "byGenre"), ("genre", "Rock")],
            vec![
                "Achtung Baby",
                "genre=\"Rock\"",
                "<genres name=\"Rock\"/>",
                "<genres name=\"Shoegaze\"/>",
            ],
            vec!["OK Computer", "Rock; Shoegaze"],
        ),
        (
            "getAlbumList2",
            vec![("type", "byGenre"), ("genre", "Shoegaze")],
            vec![
                "Achtung Baby",
                "genre=\"Rock\"",
                "<genres name=\"Rock\"/>",
                "<genres name=\"Shoegaze\"/>",
            ],
            vec!["OK Computer", "Rock; Shoegaze"],
        ),
        (
            "getAlbumList",
            vec![("type", "newest")],
            vec!["<albumList", "isDir=\"true\""],
            vec![],
        ),
        (
            "getRandomSongs",
            vec![("size", "5")],
            vec!["<randomSongs"],
            vec![],
        ),
        (
            "getMusicDirectory",
            vec![("id", "1")],
            vec!["Radiohead", "isDir=\"true\""],
            vec![],
        ),
        (
            "getMusicDirectory",
            vec![("id", &u2)],
            vec!["Achtung Baby"],
            vec![],
        ),
        (
            "getMusicDirectory",
            vec![("id", &ok_computer)],
            vec!["Airbag", &parent],
            vec![],
        ),
        // Missing, empty and quoted-empty queries match everything.
        (
            "search3",
            vec![("songCount", "10")],
            vec!["title=\"One\"", "title=\"Airbag\""],
            vec![],
        ),
        (
            "search3",
            vec![("query", ""), ("songCount", "10")],
            vec!["title=\"One\""],
            vec![],
        ),
        (
            "search3",
            vec![("query", "\"\""), ("songCount", "10")],
            vec!["title=\"One\""],
            vec![],
        ),
        (
            "search3",
            vec![("query", "''"), ("songCount", "10")],
            vec!["title=\"One\""],
            vec![],
        ),
        (
            "search3",
            vec![("query", "  "), ("songCount", "10")],
            vec!["title=\"One\""],
            vec![],
        ),
        (
            "search3",
            vec![("query", "\"Airbag\""), ("songCount", "10")],
            vec!["title=\"Airbag\""],
            vec!["title=\"One\""],
        ),
        (
            "search2",
            vec![("query", "Radiohead")],
            vec!["<searchResult2", "name=\"Radiohead\""],
            vec![],
        ),
        // Playlist counts and entries cover streamable tracks only.
        (
            "getPlaylists",
            vec![],
            vec!["songCount=\"2\"", &cover],
            vec![],
        ),
        (
            "getPlaylist",
            vec![("id", &playlist)],
            vec![
                "songCount=\"2\"",
                "title=\"One\"",
                "title=\"Airbag\"",
                "owner=\"alice\"",
            ],
            vec!["Elsewhere"],
        ),
        (
            "getStarred",
            vec![],
            vec!["<starred", "title=\"One\""],
            vec![],
        ),
        (
            "getNowPlaying",
            vec![],
            vec![
                "username=\"alice\"",
                "minutesAgo=\"0\"",
                "playerId=\"0\"",
                "playerName=\"golden\"",
                "title=\"One\"",
            ],
            vec![],
        ),
        (
            "getPlayQueue",
            vec![],
            vec!["position=\"1000\"", "changedBy=\"golden\"", "title=\"One\""],
            vec![],
        ),
        (
            "getPlayQueueByIndex",
            vec![],
            vec!["currentIndex=\"0\""],
            vec![],
        ),
        (
            "getBookmarks",
            vec![],
            vec![
                "position=\"5000\"",
                "comment=\"chorus\"",
                "username=\"alice\"",
            ],
            vec![],
        ),
        // Picture links are absolute at the address the app used, signed,
        // and carry no credential.
        (
            "getArtistInfo2",
            vec![("id", &u2)],
            vec![
                "<artistInfo2",
                "smallImageUrl=\"http://test.local/subsonic/img?id=",
            ],
            vec!["apiKey", "p="],
        ),
        (
            "getArtistInfo",
            vec![("id", &u2)],
            vec!["<artistInfo "],
            vec!["apiKey", "p="],
        ),
        (
            "getAlbumInfo2",
            vec![("id", &ok_computer)],
            vec!["<albumInfo "],
            vec![],
        ),
        (
            "getAlbumInfo",
            vec![("id", &ok_computer)],
            vec!["<albumInfo "],
            vec![],
        ),
        // Without `enhanced`, songLyrics 1 exactly: the main track, starts
        // only.
        (
            "getLyricsBySongId",
            vec![("id", &one)],
            vec![concat!(
                "<lyricsList><structuredLyrics lang=\"und\" synced=\"true\" displayArtist=\"U2\" displayTitle=\"One\">",
                "<line start=\"150\">First line of the song</line>",
                "<line start=\"7130\">Second line of the song</line>",
                "</structuredLyrics></lyricsList>",
            )],
            vec!["kind=", "end=", "cueLine"],
        ),
        (
            "getLyricsBySongId",
            vec![("id", &teardrop)],
            vec!["<line start=\"1000\">Wörding two (echo)</line>"],
            vec!["kind=", "end=", "cueLine", "<agent", "lang=\"fr\""],
        ),
        // With it, songLyrics 2: line, agent and cueLine children in that
        // order, a cue line's value as an attribute, then the translation.
        (
            "getLyricsBySongId",
            vec![("id", &teardrop), ("enhanced", "true")],
            vec![concat!(
                "<lyricsList>",
                "<structuredLyrics kind=\"main\" lang=\"en\" synced=\"true\" displayArtist=\"Massive Attack\" displayTitle=\"Teardrop\">",
                "<line start=\"1000\" end=\"4000\">Wörding two (echo)</line>",
                "<line start=\"5000\" end=\"6500\">Rock &amp; roll</line>",
                "<line start=\"10000\" end=\"11000\">Exact</line>",
                "<agent id=\"v1\" role=\"main\" name=\"Singer One\"/>",
                "<agent id=\"v2\" role=\"voice\" name=\"Singer Two\"/>",
                "<agent id=\"bg\" role=\"bg\"/>",
                "<cueLine index=\"0\" agentId=\"v1\" start=\"1000\" end=\"4000\" value=\"Wörding two\">",
                "<cue start=\"1000\" end=\"1500\" byteStart=\"0\" byteEnd=\"4\">Wörd</cue>",
                "<cue start=\"1500\" end=\"2000\" byteStart=\"5\" byteEnd=\"7\">ing</cue>",
                "<cue start=\"2000\" end=\"2500\" byteStart=\"9\" byteEnd=\"11\">two</cue>",
                "</cueLine>",
                "<cueLine index=\"0\" agentId=\"bg\" start=\"3000\" end=\"4500\" value=\"(echo)\">",
                "<cue start=\"3000\" end=\"4500\" byteStart=\"0\" byteEnd=\"5\">(echo)</cue>",
                "</cueLine>",
                "<cueLine index=\"1\" agentId=\"v2\" start=\"5500\" end=\"6500\" value=\"Rock &amp; roll\">",
                "<cue start=\"5500\" end=\"6000\" byteStart=\"0\" byteEnd=\"3\">Rock</cue>",
                "<cue start=\"6000\" end=\"6500\" byteStart=\"5\" byteEnd=\"10\">&amp; roll</cue>",
                "</cueLine>",
                "<cueLine index=\"2\" agentId=\"v1\" start=\"10567\" end=\"11000\" value=\"Exact\">",
                "<cue start=\"10567\" end=\"10800\" byteStart=\"0\" byteEnd=\"4\">Exact</cue>",
                "</cueLine>",
                "</structuredLyrics>",
                "<structuredLyrics kind=\"translation\" lang=\"fr\" synced=\"true\" displayArtist=\"Massive Attack\" displayTitle=\"Teardrop\">",
                "<line start=\"1000\" end=\"4000\">Un</line>",
                "<line start=\"5000\" end=\"6500\">Deux mots</line>",
                "<line start=\"10000\" end=\"11000\">Exacte</line>",
                "</structuredLyrics>",
                "</lyricsList>",
            )],
            vec![],
        ),
        (
            "getLyricsBySongId",
            vec![("id", &airbag)],
            vec!["<lyricsList"],
            vec!["<structuredLyrics"],
        ),
        (
            "getLyrics",
            vec![("artist", "U2"), ("title", "One")],
            vec!["First line of the song", "Second line of the song"],
            vec![],
        ),
        (
            "getLyrics",
            vec![("title", "No Such Song")],
            vec!["<lyrics"],
            vec!["First line of the song"],
        ),
        (
            "getGenres",
            vec![],
            vec![
                "<genre songCount=\"1\" albumCount=\"1\">Rock</genre>",
                "<genre songCount=\"1\" albumCount=\"1\">Shoegaze</genre>",
            ],
            vec!["Rock; Shoegaze"],
        ),
        (
            "getSongsByGenre",
            vec![("genre", "Rock"), ("count", "2")],
            vec![
                "title=\"One\"",
                "genre=\"Rock\"",
                "<genres name=\"Rock\"/>",
                "<genres name=\"Shoegaze\"/>",
            ],
            vec!["title=\"Airbag\"", "genre=\"Rock;Shoegaze\""],
        ),
        (
            "getSongsByGenre",
            vec![("genre", "Shoegaze"), ("count", "2")],
            vec![
                "title=\"One\"",
                "genre=\"Rock\"",
                "<genres name=\"Rock\"/>",
                "<genres name=\"Shoegaze\"/>",
            ],
            vec!["title=\"Airbag\"", "genre=\"Rock;Shoegaze\""],
        ),
        // getUser always describes the caller.
        (
            "getUser",
            vec![("username", "ignored-anyone")],
            vec![
                "username=\"alice\"",
                "adminRole=\"false\"",
                "streamRole=\"true\"",
                "maxBitRate=\"320\"",
            ],
            vec![],
        ),
        (
            "getScanStatus",
            vec![],
            vec![
                "scanning=\"false\"",
                "count=\"6\"",
                "folderCount=\"5\"",
                "scanType=\"incremental\"",
            ],
            vec![],
        ),
        (
            "getTopSongs",
            vec![("artist", "U2")],
            vec!["title=\"One\""],
            vec![],
        ),
        (
            "getSimilarSongs2",
            vec![("id", &u2)],
            vec!["title=\"One\""],
            vec![],
        ),
        (
            "getSimilarSongs",
            vec![("id", &u2)],
            vec!["title=\"One\""],
            vec![],
        ),
        (
            "setRating",
            vec![("id", &one), ("rating", "4")],
            vec![],
            vec![],
        ),
        (
            "scrobble",
            vec![("id", &one), ("time", "1700000000000")],
            vec![],
            vec![],
        ),
        (
            "scrobble",
            vec![("id", &one), ("submission", "false")],
            vec![],
            vec![],
        ),
        (
            "reportPlayback",
            vec![
                ("mediaId", &one),
                ("mediaType", "song"),
                ("positionMs", "1000"),
                ("state", "playing"),
            ],
            vec![],
            vec![],
        ),
    ];
    for (endpoint, pairs, present, absent) in cases {
        let answer = client.get(endpoint, &pairs).await;
        let case = format!("response_shapes: {endpoint} {pairs:?}");
        assert_ok(&answer, &case);
        let text = answer.text();
        for needle in present {
            assert!(text.contains(needle), "{case}: missing {needle}\n{text}");
        }
        for needle in absent {
            assert!(
                !text.contains(needle),
                "{case}: unexpected {needle}\n{text}"
            );
        }
    }

    // songLyrics 2 in JSON: the main cue line comes first on a shared
    // index, a cue's value is its slice of the cue line's value, and the
    // translation follows with no word timing.
    let enhanced = client
        .ok(
            "getLyricsBySongId",
            &[("id", &teardrop), ("enhanced", "true")],
        )
        .await;
    let main = json!({
        "kind": "main",
        "lang": "en",
        "synced": true,
        "line": [
            {"value": "Wörding two (echo)", "start": 1000, "end": 4000},
            {"value": "Rock & roll", "start": 5000, "end": 6500},
            {"value": "Exact", "start": 10000, "end": 11000},
        ],
        "agents": [
            {"id": "v1", "role": "main", "name": "Singer One"},
            {"id": "v2", "role": "voice", "name": "Singer Two"},
            {"id": "bg", "role": "bg"},
        ],
        "cueLine": [
            {"index": 0, "agentId": "v1", "start": 1000, "end": 4000, "value": "Wörding two", "cue": [
                {"start": 1000, "end": 1500, "value": "Wörd", "byteStart": 0, "byteEnd": 4},
                {"start": 1500, "end": 2000, "value": "ing", "byteStart": 5, "byteEnd": 7},
                {"start": 2000, "end": 2500, "value": "two", "byteStart": 9, "byteEnd": 11},
            ]},
            {"index": 0, "agentId": "bg", "start": 3000, "end": 4500, "value": "(echo)", "cue": [
                {"start": 3000, "end": 4500, "value": "(echo)", "byteStart": 0, "byteEnd": 5},
            ]},
            {"index": 1, "agentId": "v2", "start": 5500, "end": 6500, "value": "Rock & roll", "cue": [
                {"start": 5500, "end": 6000, "value": "Rock", "byteStart": 0, "byteEnd": 3},
                {"start": 6000, "end": 6500, "value": "& roll", "byteStart": 5, "byteEnd": 10},
            ]},
            {"index": 2, "agentId": "v1", "start": 10567, "end": 11000, "value": "Exact", "cue": [
                {"start": 10567, "end": 10800, "value": "Exact", "byteStart": 0, "byteEnd": 4},
            ]},
        ],
        "displayArtist": "Massive Attack",
        "displayTitle": "Teardrop",
    });
    let french = json!({
        "kind": "translation",
        "lang": "fr",
        "synced": true,
        "line": [
            {"value": "Un", "start": 1000, "end": 4000},
            {"value": "Deux mots", "start": 5000, "end": 6500},
            {"value": "Exacte", "start": 10000, "end": 11000},
        ],
        "displayArtist": "Massive Attack",
        "displayTitle": "Teardrop",
    });
    assert_eq!(
        enhanced["lyricsList"]["structuredLyrics"],
        json!([main, french]),
        "response_shapes: {enhanced}"
    );
    assert_code(
        &client
            .get(
                "getLyricsBySongId",
                &[("id", &teardrop), ("enhanced", "maybe")],
            )
            .await,
        10,
        "response_shapes: enhanced=maybe",
    );

    // A scan's time and length are a time and a whole number.
    let status = client.ok("getScanStatus", &[]).await;
    let scan = &status["scanStatus"];
    assert!(
        scan["lastScan"]
            .as_str()
            .is_some_and(|at| at.ends_with('Z'))
            && scan["elapsedTime"].is_u64(),
        "response_shapes: {scan}"
    );

    // An offset page of the unfiltered song list is the next song in it.
    let all = client
        .ok("search3", &[("query", ""), ("songCount", "10")])
        .await;
    let second = client
        .ok(
            "search3",
            &[
                ("songCount", "1"),
                ("songOffset", "1"),
                ("artistCount", "0"),
                ("albumCount", "0"),
            ],
        )
        .await;
    assert_eq!(
        second["searchResult3"]["song"],
        json!([all["searchResult3"]["song"][1]]),
        "response_shapes: {second}"
    );

    // Album lists: newest first; byYear direction follows the bounds' order.
    let newest = client.ok("getAlbumList2", &[("type", "newest")]).await;
    let created: Vec<&str> = newest["albumList2"]["album"]
        .as_array()
        .expect("albums")
        .iter()
        .map(|album| album["created"].as_str().expect("created"))
        .collect();
    assert!(
        created.windows(2).all(|pair| pair[0] >= pair[1]),
        "response_shapes: {newest}"
    );
    let names = |list: Value| -> Vec<String> {
        list["albumList2"]["album"]
            .as_array()
            .expect("albums")
            .iter()
            .map(|album| album["name"].as_str().expect("name").to_owned())
            .collect()
    };
    let up = [("type", "byYear"), ("fromYear", "1990"), ("toYear", "2000")];
    assert_eq!(
        names(client.ok("getAlbumList2", &up).await),
        ["Achtung Baby", "OK Computer", "Mezzanine"],
        "response_shapes: byYear up"
    );
    let down = [("type", "byYear"), ("fromYear", "2000"), ("toYear", "1990")];
    assert_eq!(
        names(client.ok("getAlbumList2", &down).await),
        ["Mezzanine", "OK Computer", "Achtung Baby"],
        "response_shapes: byYear down"
    );
}

/// The `authorization` header value of the player's own session.
async fn player_session(rig: &CompatApp) -> String {
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(json!({
                "username": PLAYER,
                "password": format!("{PLAYER}-password-1234"),
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    format!("Bearer {}", body["token"].as_str().expect("session token"))
}

const SLEEVE: [u8; 3] = [200, 10, 10];
const PORTRAIT: [u8; 3] = [10, 200, 10];

/// A square PNG of one colour, `side` pixels wide.
fn png(colour: [u8; 3], side: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbImage::from_pixel(side, side, image::Rgb(colour))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .expect("picture encodes");
    bytes
}

/// Add a folder holding one album with a `cover.png`, and give its artist
/// a MusicBrainz id and a cached picture. Returns the Subsonic ids of the
/// album, its artist and its song.
async fn covered(rig: &CompatApp, client: &Client<'_>) -> [String; 3] {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let second = rig.app.config.root_app_dir.join("second");
    let folder = second.join("Covered/Sleeve");
    std::fs::create_dir_all(&folder).expect("mkdir");
    std::fs::copy(
        manifest.join("tests/fixtures/library/management_full.flac"),
        folder.join("01 Sleeve.flac"),
    )
    .expect("fixture copies");
    std::fs::write(folder.join("cover.png"), png(SLEEVE, 600)).expect("cover writes");
    rig.app.add_library_folder("second", &second).await;

    let all = client
        .ok("search3", &[("query", ""), ("songCount", "500")])
        .await;
    let song = all["searchResult3"]["song"]
        .as_array()
        .expect("songs")
        .iter()
        .find(|song| song["path"] == "Covered/Sleeve/01 Sleeve.flac")
        .expect("the covered song")
        .clone();
    let album = song["albumId"].as_str().expect("album id").to_owned();
    let artist = client.ok("getAlbum", &[("id", &album)]).await["album"]["artistId"]
        .as_str()
        .expect("album artist id")
        .to_owned();

    let mbid = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";
    rig.app
        .seed_with(
            "INSERT OR REPLACE INTO local_artist_external_identities \
             (local_artist_id, provider, provider_artist_id, decision_source, selected_at) \
             VALUES (?1, 'musicbrainz', ?2, 'manual', 1000)",
            [artist.trim_start_matches("ar-"), mbid],
        )
        .await;
    droppedneedle_catalog::artwork::cache::ArtworkCache::new(
        rig.app.config.cache_dir.join("covers"),
        64 * 1024 * 1024,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .put(
        Some(&format!("artist:{mbid}")),
        png(PORTRAIT, 600),
        "image/png",
    )
    .await;
    [album, artist, id_of(&song)]
}

async fn phase_cover_art_buckets_caching_and_misses(
    rig: &CompatApp,
    client: &Client<'_>,
    ids: &Ids,
) {
    let [album, artist, song] = covered(rig, client).await;
    let immutable = Some("public, max-age=31536000, immutable");
    // A resized cover is a JPEG; one served at its own size keeps its PNG.
    for (id, size, colour, side, kind) in [
        (&album, None, SLEEVE, 500, "image/jpeg"),
        (&album, Some("100"), SLEEVE, 250, "image/jpeg"),
        // The largest bucket never enlarges a smaller picture.
        (&album, Some("2000"), SLEEVE, 600, "image/png"),
        (&song, None, SLEEVE, 500, "image/jpeg"),
        (&artist, None, PORTRAIT, 500, "image/jpeg"),
    ] {
        let mut pairs = vec![("id", id.as_str())];
        pairs.extend(size.map(|size| ("size", size)));
        let answer = client.get("getCoverArt", &pairs).await;
        assert_eq!(
            (answer.status, answer.content_type()),
            (StatusCode::OK, kind),
            "cover_art: {id} {size:?}"
        );
        assert_eq!(
            answer.header("cache-control"),
            immutable,
            "cover_art: {id} {size:?}"
        );
        let picture = image::load_from_memory(&answer.body)
            .expect("a picture")
            .to_rgb8();
        let corner = picture.get_pixel(0, 0).0;
        assert_eq!(picture.width(), side, "cover_art: {id} {size:?}");
        assert!(
            corner
                .iter()
                .zip(colour)
                .all(|(got, want)| got.abs_diff(want) <= 30),
            "cover_art: {id} {size:?}: corner {corner:?}, wanted {colour:?}"
        );
    }
    let made = client
        .ok("createPlaylist", &[("name", "Sleeves"), ("songId", &song)])
        .await;
    let playlist = client
        .get("getCoverArt", &[("id", &id_of(&made["playlist"]))])
        .await;
    assert_eq!(
        playlist.header("cache-control"),
        Some("private, max-age=3600"),
        "cover_art playlist"
    );
    // A playlist mosaic is drawn opaque, so it comes as a JPEG.
    assert_eq!(
        playlist.content_type(),
        "image/jpeg",
        "cover_art playlist jpeg"
    );
    // A known album without art gets a WebP placeholder drawn from its id:
    // the same id always gets the same bytes, another album other colours.
    // An unknown id is code 70, enveloped, as Navidrome 0.62.0 answers it.
    let mut drawn = Vec::new();
    for id in [
        ids.album("Achtung Baby"),
        ids.album("Achtung Baby"),
        ids.album("OK Computer"),
    ] {
        let placeholder = client.get("getCoverArt", &[("id", &id)]).await;
        assert_eq!(
            (placeholder.status, placeholder.content_type()),
            (StatusCode::OK, "image/webp"),
            "cover_art placeholder: {id}"
        );
        assert_eq!(
            placeholder.header("cache-control"),
            Some("public, max-age=86400"),
            "cover_art placeholder: {id}"
        );
        drawn.push(placeholder.body);
    }
    assert_eq!(drawn[0], drawn[1], "cover_art: one album, one placeholder");
    assert_ne!(
        drawn[0], drawn[2],
        "cover_art: two albums, two placeholders"
    );
    for id in ["al-nope", "xx-1"] {
        let answer = client.get("getCoverArt", &[("id", id)]).await;
        assert_code(&answer, 70, &format!("cover_art unknown: {id}"));
    }

    // An artist with no MusicBrainz link gets the picture the web UI shows,
    // the mosaic of their albums' art, at the bucket the size asks for. One
    // with no art keeps its placeholder. This gives two albums above art, so
    // it runs after their placeholders.
    let radiohead = format!("ar-{}", two_covers_for_radiohead(rig).await);
    let info = client.ok("getArtist", &[("id", &radiohead)]).await;
    assert_eq!(
        info["artist"]["coverArt"],
        radiohead.as_str(),
        "cover_art mosaic: {info}"
    );
    for (size, side) in [(Some("100"), 250), (None, 500)] {
        let mut pairs = vec![("id", radiohead.as_str())];
        pairs.extend(size.map(|size| ("size", size)));
        let answer = client.get("getCoverArt", &pairs).await;
        assert_eq!(
            (answer.status, answer.content_type()),
            (StatusCode::OK, "image/jpeg"),
            "cover_art mosaic {size:?}"
        );
        assert_quadrants(&answer.body, side, [RED, GREEN, GREEN, RED]);
    }
    let bare = client
        .get("getCoverArt", &[("id", &ids.artist("Massive Attack"))])
        .await;
    assert_eq!(
        (bare.status, bare.content_type()),
        (StatusCode::OK, "image/webp"),
        "cover_art: an artist with no art"
    );
}

pub(crate) const RED: [u8; 3] = [220, 20, 20];
pub(crate) const GREEN: [u8; 3] = [20, 200, 20];

/// Gives Radiohead, an artist with no MusicBrainz link, folder art on two
/// albums: red on OK Computer, and green on Achtung Baby, which is made to
/// credit them too. Their picture is then those two covers crosswise.
/// Returns Radiohead's local id.
pub(crate) async fn two_covers_for_radiohead(rig: &CompatApp) -> String {
    let music = rig.app.config.root_app_dir.join("music");
    let album_of = |path: &str| -> (String, String) {
        rig.app
            .db()
            .query_row(
                "SELECT a.id, a.album_artist_id FROM local_tracks t \
                 JOIN local_albums a ON a.id = t.local_album_id WHERE t.relative_path = ?1",
                [path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("the album")
    };
    let (ok_computer, radiohead) = album_of("Radiohead/OK Computer/01 Airbag.flac");
    let (achtung_baby, _) = album_of("U2/Achtung Baby/03 One.mp3");
    for (album, folder, colour) in [
        (&ok_computer, "Radiohead/OK Computer", RED),
        (&achtung_baby, "U2/Achtung Baby", GREEN),
    ] {
        let cover = music.join(folder).join("cover.png");
        std::fs::write(&cover, png(colour, 300)).expect("cover writes");
        rig.app
            .seed_with(
                "INSERT INTO local_album_artwork \
             (local_album_id, source, source_locator, version, updated_at) \
             VALUES (?1, 'folder', ?2, 1, 1)",
                [album.as_str(), cover.to_str().expect("utf-8 path")],
            )
            .await;
    }
    rig.app
        .seed_with(
            "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         SELECT ?1, MAX(position) + 1, ?2, 'main' FROM local_album_artists \
         WHERE local_album_id = ?1",
            [achtung_baby.as_str(), radiohead.as_str()],
        )
        .await;
    radiohead
}

/// Checks `body` is a `side` pixel JPEG whose quadrants (left to right,
/// top to bottom) show `quadrants`.
pub(crate) fn assert_quadrants(body: &[u8], side: u32, quadrants: [[u8; 3]; 4]) {
    let picture = image::load_from_memory_with_format(body, image::ImageFormat::Jpeg)
        .expect("a JPEG")
        .to_rgb8();
    assert_eq!(picture.dimensions(), (side, side));
    let (near, far) = (side / 4, side * 3 / 4);
    for ((x, y), want) in [(near, near), (far, near), (near, far), (far, far)]
        .into_iter()
        .zip(quadrants)
    {
        let got = picture.get_pixel(x, y).0;
        assert!(
            got.iter()
                .zip(want)
                .all(|(got, want)| got.abs_diff(want) <= 30),
            "pixel at ({x}, {y}) is {got:?}, wanted {want:?}"
        );
    }
}

async fn phase_binary_endpoints_render_errors_as_text(
    rig: &CompatApp,
    client: &Client<'_>,
    ids: &Ids,
) {
    use base64::Engine as _;

    let one = ids.song("One");

    let answer = client.get("stream", &[("id", &one)]).await;
    assert_eq!(answer.header("content-encoding"), None, "binary stream");
    assert_eq!(answer.body, rig.file("one"), "binary stream body");

    let answer = client.get("download", &[("id", &one)]).await;
    assert_eq!(
        answer.header("content-disposition"),
        Some("attachment; filename=\"One.mp3\""),
        "binary download"
    );
    use droppedneedle_compat::subsonic::stream::download_filename;
    assert_eq!(download_filename("a/b:c*d", "MP3"), "a_b_c_d.mp3");
    assert_eq!(download_filename("...", "flac"), "track.flac");

    let avatar = png([10, 10, 200], 8);
    let session = player_session(rig).await;
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/me/avatar",
            &[("authorization", session.as_str())],
            Some(json!({
                "content_type": "image/png",
                "image_base64": base64::engine::general_purpose::STANDARD.encode(&avatar),
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "binary avatar upload: {body}");
    let answer = client.get("getAvatar", &[("username", PLAYER)]).await;
    assert_eq!(
        (answer.content_type(), answer.body.as_slice()),
        ("image/png", avatar.as_slice()),
        "binary getAvatar"
    );
    let answer = client
        .get("getAvatar", &[("username", "someone-else")])
        .await;
    assert_eq!(
        (answer.status, answer.content_type()),
        (StatusCode::FORBIDDEN, "text/plain"),
        "binary getAvatar other user"
    );
    assert_eq!(
        answer.text(),
        "Avatar access is limited to the authenticated user",
        "binary getAvatar refusal text"
    );

    // Auth failures stay enveloped on binary endpoints. A stream, download
    // or cover miss is enveloped too; other not-found answers stay text.
    use droppedneedle_compat::subsonic::dispatch_uses_envelope;
    assert!(dispatch_uses_envelope(50, "stream"));
    assert!(dispatch_uses_envelope(40, "getavatar"));
    assert!(dispatch_uses_envelope(70, "stream"));
    assert!(dispatch_uses_envelope(70, "getsong"));
    assert!(!dispatch_uses_envelope(70, "getavatar"));
    assert_code(
        &client.get("download", &[("id", "no-such-id")]).await,
        70,
        "binary download miss",
    );
}

async fn phase_transcode_decision_needs_a_json_post_for_an_existing_song(
    rig: &CompatApp,
    client: &Client<'_>,
    ids: &Ids,
) {
    let airbag = ids.song("Airbag");
    let song = [("mediaId", airbag.as_str()), ("mediaType", "song")];
    // A client that names no profile it can play gets no playback path.
    let bare = br#"{"name":"Feishin","platform":"web","maxAudioBitrate":0}"#;
    let text = client
        .post("getTranscodeDecision", &song, "application/json", bare)
        .await
        .text();
    for needle in [
        "<transcodeDecision",
        "canDirectPlay=\"false\"",
        "canTranscode=\"false\"",
    ] {
        assert!(text.contains(needle), "transcode_decision: {text}");
    }
    let flac = br#"{"name":"Feishin","platform":"web","maxAudioBitrate":0,
        "directPlayProfiles":[{"containers":["flac"],"audioCodecs":["flac"],"protocols":["http"]}]}"#;
    let text = client
        .post("getTranscodeDecision", &song, "application/json", flac)
        .await
        .text();
    assert!(
        text.contains("canDirectPlay=\"true\""),
        "transcode_decision: {text}"
    );
    // The signed parameters of a direct play stream the original file.
    let params = regex::Regex::new("transcodeParams=\"([^\"]+)\"")
        .expect("pattern")
        .captures(&text)
        .unwrap_or_else(|| panic!("no transcodeParams: {text}"))[1]
        .to_owned();
    let stream = client
        .get(
            "getTranscodeStream",
            &[
                ("mediaId", &airbag),
                ("mediaType", "song"),
                ("transcodeParams", &params),
            ],
        )
        .await;
    assert_eq!(stream.body, rig.file("airbag"), "transcode_decision direct");

    // Symfonium sends empty audioCodecs/protocols and maxAudioChannels: 0 for
    // "no limit", and protocol matching is case-insensitive.
    let symfonium_direct = br#"{"name":"Symfonium","platform":"Android","maxAudioBitrate":0,
        "directPlayProfiles":[{"containers":["flac"],"audioCodecs":[],"protocols":[],"maxAudioChannels":0}]}"#;
    let text = client
        .post(
            "getTranscodeDecision",
            &song,
            "application/json",
            symfonium_direct,
        )
        .await
        .text();
    assert!(
        text.contains("canDirectPlay=\"true\""),
        "transcode_decision symfonium: {text}"
    );
    let params = regex::Regex::new("transcodeParams=\"([^\"]+)\"")
        .expect("pattern")
        .captures(&text)
        .unwrap_or_else(|| panic!("no transcodeParams: {text}"))[1]
        .to_owned();
    let stream = client
        .get(
            "getTranscodeStream",
            &[
                ("mediaId", &airbag),
                ("mediaType", "song"),
                ("transcodeParams", &params),
            ],
        )
        .await;
    assert_eq!(
        stream.body,
        rig.file("airbag"),
        "transcode_decision symfonium stream"
    );

    let upper_http = br#"{"name":"Symfonium","platform":"Android","maxAudioBitrate":0,
        "directPlayProfiles":[{"containers":["flac"],"audioCodecs":[],"protocols":["HTTP"],"maxAudioChannels":0}]}"#;
    let text = client
        .post(
            "getTranscodeDecision",
            &song,
            "application/json",
            upper_http,
        )
        .await
        .text();
    assert!(
        text.contains("canDirectPlay=\"true\""),
        "transcode_decision upper http: {text}"
    );

    /// Query pairs, content type, body and a needle the answer carries.
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a str, &'a [u8], &'a str);
    let minimal = br#"{"name":"x","platform":"y"}"#;
    let cases: [Case; 7] = [
        (
            &song,
            "application/x-www-form-urlencoded",
            b"{}",
            "requires JSON",
        ),
        (
            &song,
            "application/json",
            br#"{"name":"x","platform":"y","bogus":1}"#,
            "code=\"10\"",
        ),
        (
            &song,
            "application/json",
            br#"{"name":"x","platform":"y","directPlayProfiles":[{"containers":["flac"],"maxAudioChannels":-1}]}"#,
            "Invalid direct-play profile",
        ),
        (
            &song,
            "application/json",
            br#"{"name":"x","platform":"y","transcodingProfiles":[{"container":"mp3","audioCodec":"mp3","protocol":"http","maxAudioChannels":129}]}"#,
            "Invalid transcoding profile",
        ),
        (
            &song,
            "application/json",
            br#"{"name":"x","platform":"y","directPlayProfiles":[{"containers":["flac"],"protocols":["ftp"]}]}"#,
            "Invalid direct-play profile",
        ),
        (
            &[("mediaId", airbag.as_str()), ("mediaType", "podcast")],
            "application/json",
            minimal,
            "Only song",
        ),
        (
            &[("mediaId", "tr-nope"), ("mediaType", "song")],
            "application/json",
            minimal,
            "code=\"70\"",
        ),
    ];
    for (pairs, content_type, body, needle) in cases {
        let text = client
            .post("getTranscodeDecision", pairs, content_type, body)
            .await
            .text();
        assert!(text.contains(needle), "transcode_decision {needle}: {text}");
    }
    assert!(
        client
            .get("getTranscodeDecision", &song)
            .await
            .text()
            .contains("requires POST"),
        "transcode_decision GET"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutations_persist() {
    let rig = CompatApp::start("compat-sub-mutations").await;
    let client = Client::player(&rig);
    let ids = Ids::read(&client).await;
    let (one, airbag, teardrop) = (ids.song("One"), ids.song("Airbag"), ids.song("Teardrop"));
    let ok_computer = ids.album("OK Computer");

    // Playlists: create, replace contents by id, rename and remove by index,
    // delete.
    let text = client
        .get("createPlaylist", &[("name", "New"), ("songId", &one)])
        .await
        .text();
    assert!(
        text.contains("name=\"New\"") && text.contains("songCount=\"1\""),
        "{text}"
    );
    let made = client
        .ok("createPlaylist", &[("name", "Other"), ("songId", &one)])
        .await;
    let playlist = id_of(&made["playlist"]);
    let text = client
        .get(
            "createPlaylist",
            &[("playlistId", &playlist), ("songId", &teardrop)],
        )
        .await
        .text();
    assert!(
        text.contains("songCount=\"1\"")
            && text.contains("title=\"Teardrop\"")
            && !text.contains("title=\"One\""),
        "{text}"
    );
    client
        .ok(
            "createPlaylist",
            &[
                ("playlistId", &playlist),
                ("songId", &one),
                ("songId", &airbag),
            ],
        )
        .await;
    let updated = client
        .get(
            "updatePlaylist",
            &[
                ("playlistId", &playlist),
                ("name", "Renamed"),
                ("songIndexToRemove", "0"),
            ],
        )
        .await;
    assert_ok(&updated, "updatePlaylist");
    let text = client.get("getPlaylist", &[("id", &playlist)]).await.text();
    assert!(
        text.contains("name=\"Renamed\"") && text.contains("songCount=\"1\""),
        "{text}"
    );
    assert_ok(
        &client.get("deletePlaylist", &[("id", &playlist)]).await,
        "deletePlaylist",
    );
    assert_code(
        &client.get("getPlaylist", &[("id", &playlist)]).await,
        70,
        "deleted",
    );

    // Stars.
    assert_ok(
        &client
            .get("star", &[("id", &airbag), ("albumId", &ok_computer)])
            .await,
        "star",
    );
    let text = client.get("getStarred2", &[]).await.text();
    assert!(
        text.contains("title=\"Airbag\"") && text.contains("name=\"OK Computer\""),
        "{text}"
    );
    assert_ok(&client.get("unstar", &[("id", &airbag)]).await, "unstar");

    // Play queues: `current` must reference a queued song.
    let text = client
        .get("savePlayQueue", &[("id", &one), ("current", &teardrop)])
        .await
        .text();
    assert!(text.contains("must reference a queued song"), "{text}");
    let saved = client
        .get(
            "savePlayQueue",
            &[("id", &airbag), ("current", &airbag), ("position", "5")],
        )
        .await;
    assert_ok(&saved, "savePlayQueue");
    assert!(
        client
            .get("getPlayQueue", &[])
            .await
            .text()
            .contains(&format!("current=\"{airbag}\""))
    );
    let saved = client
        .get(
            "savePlayQueueByIndex",
            &[("id", &one), ("currentIndex", "0")],
        )
        .await;
    assert_ok(&saved, "savePlayQueueByIndex");
    // A song the library no longer holds never refuses the save: reads leave
    // it out, and when it was current the next song plays from its start.
    let saved = client
        .get(
            "savePlayQueue",
            &[
                ("id", &one),
                ("id", "tr-nope"),
                ("id", &airbag),
                ("current", "tr-nope"),
                ("position", "5"),
            ],
        )
        .await;
    assert_ok(&saved, "savePlayQueue with a gone song");
    let text = client.get("getPlayQueue", &[]).await.text();
    assert!(
        text.contains(&format!("current=\"{airbag}\""))
            && text.contains("position=\"0\"")
            && text.matches("<entry").count() == 2,
        "{text}"
    );
    let text = client.get("getPlayQueueByIndex", &[]).await.text();
    assert!(
        text.contains("currentIndex=\"1\"") && text.contains("position=\"0\""),
        "{text}"
    );
    // The web player shares that queue: it resumes it by the same rule, an
    // app resumes what it saves, and each save reaches only the saver's tabs.
    const QUEUE: &str = "/api/v3/me/play-queue";
    let (status, login) = rig
        .app
        .call_through_busy(
            "POST",
            "/api/v3/auth/login",
            &[],
            Some(json!({
                "username": PLAYER,
                "password": format!("{PLAYER}-password-1234"),
                "transport": "bearer",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{login}");
    let bearer = format!("Bearer {}", login["token"].as_str().expect("token"));
    let alice = [("authorization", bearer.as_str())];
    // An ALAC file: the scan calls it m4a, and only ALAC has a bit depth.
    rig.app
        .seed("UPDATE local_tracks SET file_format = 'm4a', bit_depth = 16 WHERE title = 'Airbag'")
        .await;
    let (status, queue) = rig.app.call_through_busy("GET", QUEUE, &alice, None).await;
    assert_eq!(status, StatusCode::OK, "{queue}");
    assert_eq!(
        queue["tracks"][1]["format"],
        json!("alac"),
        "the web player needs the codec: {queue}"
    );
    let text = client.get("getPlayQueue", &[]).await.text();
    assert!(
        text.contains("suffix=\"m4a\""),
        "an app needs the file's suffix: {text}"
    );
    assert_eq!(
        (
            &queue["tracks"][0]["title"],
            &queue["tracks"][1]["title"],
            &queue["current_index"],
            &queue["position_ms"],
            &queue["changed_by"],
        ),
        (
            &json!("One"),
            &json!("Airbag"),
            &json!(1),
            &json!(0),
            &json!("golden")
        ),
        "{queue}"
    );
    let mut events = rig
        .app
        .state()
        .events
        .subscribe(login["user"]["id"].as_str().expect("user id"));
    let track = |sid: &str| sid.trim_start_matches("tr-").to_owned();
    let (status, saved) = rig
        .app
        .call_through_busy(
            "PUT",
            QUEUE,
            &alice,
            Some(json!({
                "track_ids": [track(&airbag), "gone", track(&one)],
                "current_index": 2,
                "position_ms": 1500,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let text = client.get("getPlayQueue", &[]).await.text();
    assert!(
        text.contains(&format!("current=\"{one}\""))
            && text.contains("position=\"1500\"")
            && text.contains("changedBy=\"DroppedNeedle web player\"")
            && text.matches("<entry").count() == 2,
        "{text}"
    );
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), events.next())
            .await
            .expect("a frame in time")
            .expect("the stream is open");
        let heard: Value = match frame.name() {
            "play_queue_changed" => serde_json::from_str(frame.data()).expect("json"),
            _ => continue,
        };
        if heard["changed_by"] == "DroppedNeedle web player" {
            assert_eq!(heard["changed_at"], saved["changed_at"], "{heard}");
            break;
        }
    }
    let bob = rig.app.login_user("bob").await;
    let bob = [("authorization", bob.authorization.as_str())];
    let (status, theirs) = rig.app.call_through_busy("GET", QUEUE, &bob, None).await;
    assert_eq!(status, StatusCode::OK, "{theirs}");
    assert_eq!(
        (&theirs["tracks"], &theirs["current_index"]),
        (&json!([]), &Value::Null),
        "{theirs}"
    );
    // Stale ids alone never replace the queue an app saved.
    let (status, refused) = rig
        .app
        .call_through_busy(
            "PUT",
            QUEUE,
            &alice,
            Some(json!({"track_ids": ["gone"], "current_index": 0, "position_ms": 0})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // Bookmarks.
    assert_ok(
        &client
            .get("createBookmark", &[("id", &airbag), ("position", "10")])
            .await,
        "create",
    );
    assert_ok(
        &client.get("deleteBookmark", &[("id", &airbag)]).await,
        "delete",
    );

    // Admin-only calls succeed for an admin.
    let admin = Client::admin(&rig).await;
    let user = admin.get("getUser", &[("username", "x")]).await;
    assert!(
        user.text().contains("adminRole=\"true\"") && user.text().contains("shareRole=\"false\""),
        "{}",
        user.text()
    );
    // shareRole says whether the caller may share: on once shares are on,
    // and never for a plain user.
    rig.set_connect_apps(json!({"shares_enabled": true})).await;
    let user = admin.get("getUser", &[("username", "x")]).await;
    assert!(
        user.text().contains("shareRole=\"true\""),
        "{}",
        user.text()
    );
    let user = client.get("getUser", &[("username", "x")]).await;
    assert!(
        user.text().contains("shareRole=\"false\""),
        "{}",
        user.text()
    );
    let scan = admin.get("startScan", &[]).await;
    assert!(scan.text().contains("scanning=\"true\""), "{}", scan.text());
    rig.stop().await;
}

/// An app that uses `formPost` (Feishin) sends every call as a POST, so the
/// endpoint decides the budget: a page's burst of reads takes the browse
/// budget and is answered, while writes still stop after 20 at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn form_posts_take_the_budget_of_their_endpoint() {
    let rig = CompatApp::start("compat-sub-form-budget").await;
    let client = Client::player(&rig);
    let ids = Ids::read(&client).await;
    let (album, song) = (ids.album("OK Computer"), ids.song("Airbag"));
    for read in 0..40 {
        let answer = client.form("getSong.view", &[("id", &song)]).await;
        assert_ok(&answer, &format!("read {read}"));
    }
    // The write budget refills five a second, so the burst may run past 20
    // on a slow host, but never stops before.
    let mut limited = Vec::new();
    for write in 0..40 {
        let answer = client.form("star.view", &[("albumId", &album)]).await;
        if answer.text().contains("Rate limit exceeded") {
            limited.push(write);
        } else {
            assert_ok(&answer, &format!("write {write}"));
        }
    }
    assert!(
        limited.first().is_some_and(|first| *first >= 20),
        "{limited:?}"
    );
    rig.stop().await;
}

/// A first Music Assistant sync pages the songs and opens every album with
/// `getAlbum` then `getAlbumInfo2`, and one refusal ends it. So both are
/// answered even with the browse budget spent, which other reads still
/// share, and sent as a form post too. Without sign-in they stay refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_library_sync_outlasts_the_browse_budget() {
    let rig = CompatApp::start("compat-sub-sync-budget").await;
    let client = Client::player(&rig);
    let ids = Ids::read(&client).await;
    let album = ids.album("OK Computer");
    let page = client
        .get("search3", &[("query", ""), ("songCount", "200")])
        .await;
    assert_ok(&page, "song page");
    // The budget refills 30 a second, so the pings go out 40 at a time to
    // outrun it on a slow host too.
    let mut limited = false;
    for _ in 0..50 {
        let pings = (0..40).map(|_| client.get("ping", &[]));
        for answer in futures_util::future::join_all(pings).await {
            if answer.text().contains("Rate limit exceeded") {
                limited = true;
            } else {
                assert_ok(&answer, "ping");
            }
        }
        if limited {
            break;
        }
    }
    assert!(limited, "the browse budget never ran out");
    for opened in 0..200 {
        for read in ["getAlbum.view", "getAlbumInfo2.view"] {
            let answer = client.get(read, &[("id", &album)]).await;
            assert_ok(&answer, &format!("{read} of album {opened}"));
        }
        let answer = client.form("getAlbum.view", &[("id", &album)]).await;
        assert_ok(&answer, &format!("form post of album {opened}"));
    }
    for read in ["getAlbum", "getAlbumInfo2"] {
        let answer = unsigned(&rig, "GET", read, &[("id", &album)]).await;
        assert_code(&answer, 10, &format!("{read} without sign-in"));
    }
    rig.stop().await;
}

/// With an ffmpeg (the stand-in) songs name what they transcode to, and a
/// transcode streams without ranges or caching, answers HEAD without
/// running ffmpeg and carries a length only when asked to estimate one.
/// Signed transcode parameters stop working once transcoding is off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transcoding_streams() {
    let rig = CompatApp::transcoding("compat-sub-transcoding").await;
    let client = Client::player(&rig);
    let ids = Ids::read(&client).await;
    let (one, airbag) = (ids.song("One"), ids.song("Airbag"));

    let text = client.get("getSong", &[("id", &one)]).await.text();
    assert!(
        text.contains("transcodedContentType=\"audio/mpeg\"")
            && text.contains("transcodedSuffix=\"mp3\""),
        "{text}"
    );

    let opus = [("id", one.as_str()), ("format", "opus")];
    // HEAD answers the transcode headers without running ffmpeg.
    let head = client.send("HEAD", "stream", &opus).await;
    assert_eq!(
        (head.status, head.content_type()),
        (StatusCode::OK, "audio/ogg")
    );
    assert!(head.body.is_empty());
    assert!(rig.ffmpeg_runs("one").is_empty(), "HEAD ran ffmpeg");

    let stream = client.get("stream", &opus).await;
    assert_eq!(
        (stream.status, stream.content_type()),
        (StatusCode::OK, "audio/ogg")
    );
    assert_eq!(stream.header("accept-ranges"), Some("none"));
    assert_eq!(stream.header("cache-control"), Some("no-store"));
    assert!(
        stream.text().starts_with("ffmpeg stand-in: ogg "),
        "{}",
        stream.text()
    );
    assert_eq!(rig.ffmpeg_runs("one").len(), 1);

    // Live transcodes accept estimateContentLength=true on the wire but omit
    // Content-Length (RFC 9110 Section 8.6).
    let estimate = [
        ("id", airbag.as_str()),
        ("format", "mp3"),
        ("maxBitRate", "128"),
        ("estimateContentLength", "true"),
    ];
    let stream = client.get("stream", &estimate).await;
    assert_eq!(stream.text(), "ffmpeg stand-in: mp3 128k\n");
    assert_eq!(stream.header("content-length"), None);
    assert_eq!(stream.header("accept-ranges"), Some("none"));
    assert_eq!(stream.header("cache-control"), Some("no-store"));

    // Signed parameters for a transcode stream it, until transcoding is
    // turned off.
    let song = [("mediaId", airbag.as_str()), ("mediaType", "song")];
    let mp3_only = br#"{"name":"Feishin","platform":"web","maxAudioBitrate":0,
        "transcodingProfiles":[{"container":"mp3","audioCodec":"mp3","protocol":"http"}]}"#;
    let text = client
        .post("getTranscodeDecision", &song, "application/json", mp3_only)
        .await
        .text();
    assert!(text.contains("canTranscode=\"true\""), "{text}");
    let params = regex::Regex::new("transcodeParams=\"([^\"]+)\"")
        .expect("pattern")
        .captures(&text)
        .unwrap_or_else(|| panic!("no transcodeParams: {text}"))[1]
        .to_owned();
    let signed = [
        ("mediaId", airbag.as_str()),
        ("mediaType", "song"),
        ("transcodeParams", params.as_str()),
    ];
    let stream = client.get("getTranscodeStream", &signed).await;
    assert_eq!(stream.text(), "ffmpeg stand-in: mp3 320k\n");

    // Give the synthetic FLAC fixture a realistic bitrate so Symfonium's
    // bitrate cap triggers transcoding while uncapped direct-plays it.
    rig.app
        .seed_with(
            "UPDATE local_tracks SET bit_rate = 900 WHERE relative_path = ?1",
            ["Radiohead/OK Computer/01 Airbag.flac"],
        )
        .await;

    let symfonium_opus = br#"{"name":"Symfonium","platform":"Android","maxAudioBitrate":128000,
        "directPlayProfiles":[{"containers":["flac","mp3","ogg","opus"],"audioCodecs":[],"protocols":[],"maxAudioChannels":0}],
        "transcodingProfiles":[{"container":"ogg","audioCodec":"opus","protocol":"http","maxAudioChannels":0}]}"#;
    let text = client
        .post(
            "getTranscodeDecision",
            &song,
            "application/json",
            symfonium_opus,
        )
        .await
        .text();
    for needle in [
        "canDirectPlay=\"false\"",
        "canTranscode=\"true\"",
        "container=\"ogg\"",
        "codec=\"opus\"",
        "audioChannels=\"2\"",
        "audioBitrate=\"128000\"",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }
    let opus_params = regex::Regex::new("transcodeParams=\"([^\"]+)\"")
        .expect("pattern")
        .captures(&text)
        .unwrap_or_else(|| panic!("no transcodeParams: {text}"))[1]
        .to_owned();
    let opus_stream = client
        .get(
            "getTranscodeStream",
            &[
                ("mediaId", airbag.as_str()),
                ("mediaType", "song"),
                ("transcodeParams", opus_params.as_str()),
            ],
        )
        .await;
    assert_eq!(
        (opus_stream.status, opus_stream.content_type()),
        (StatusCode::OK, "audio/ogg")
    );
    assert_eq!(opus_stream.text(), "ffmpeg stand-in: ogg 128k\n");

    let symfonium_mp3 = br#"{"name":"Symfonium","platform":"Android","maxAudioBitrate":192000,
        "directPlayProfiles":[{"containers":["flac","mp3"],"audioCodecs":[],"protocols":[],"maxAudioChannels":0}],
        "transcodingProfiles":[{"container":"mp3","audioCodec":"mp3","protocol":"HTTP","maxAudioChannels":0}]}"#;
    let text = client
        .post(
            "getTranscodeDecision",
            &song,
            "application/json",
            symfonium_mp3,
        )
        .await
        .text();
    for needle in [
        "canDirectPlay=\"false\"",
        "canTranscode=\"true\"",
        "container=\"mp3\"",
        "codec=\"mp3\"",
        "audioChannels=\"2\"",
        "audioBitrate=\"192000\"",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }
    let mp3_params = regex::Regex::new("transcodeParams=\"([^\"]+)\"")
        .expect("pattern")
        .captures(&text)
        .unwrap_or_else(|| panic!("no transcodeParams: {text}"))[1]
        .to_owned();
    assert!(
        mp3_params
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "{mp3_params}"
    );
    let mp3_stream = client
        .get(
            "getTranscodeStream",
            &[
                ("mediaId", airbag.as_str()),
                ("mediaType", "song"),
                ("transcodeParams", mp3_params.as_str()),
            ],
        )
        .await;
    assert_eq!(
        (mp3_stream.status, mp3_stream.content_type()),
        (StatusCode::OK, "audio/mpeg")
    );
    assert_eq!(mp3_stream.text(), "ffmpeg stand-in: mp3 192k\n");

    // Asking for the track's own format/codec direct-plays when uncapped,
    // still honors maxBitRate (unlike format=raw), and rejects mismatches or
    // unsupported formats with Subsonic error code 10.
    let airbag_runs_before = rig.ffmpeg_runs("airbag").len();
    let flac_direct = client
        .get("stream", &[("id", airbag.as_str()), ("format", "flac")])
        .await;
    assert_eq!(
        (flac_direct.status, flac_direct.content_type()),
        (StatusCode::OK, "audio/flac")
    );
    assert_eq!(flac_direct.body, rig.file("airbag"));
    assert_eq!(
        rig.ffmpeg_runs("airbag").len(),
        airbag_runs_before,
        "format=flac on FLAC track must direct-play without spawning ffmpeg"
    );

    let flac_capped = client
        .get(
            "stream",
            &[
                ("id", airbag.as_str()),
                ("format", "flac"),
                ("maxBitRate", "128"),
            ],
        )
        .await;
    assert_eq!(
        (flac_capped.status, flac_capped.content_type()),
        (StatusCode::OK, "audio/mpeg")
    );
    assert_eq!(
        flac_capped.text(),
        "ffmpeg stand-in: mp3 128k\n",
        "format=flac with maxBitRate=128 must transcode instead of acting like raw"
    );

    let teardrop = ids.song("Teardrop");
    let aac_direct = client
        .get("stream", &[("id", teardrop.as_str()), ("format", "aac")])
        .await;
    assert_eq!(
        (aac_direct.status, aac_direct.content_type()),
        (StatusCode::OK, "audio/mp4")
    );
    assert_eq!(aac_direct.body, rig.file("teardrop"));

    let mismatch = client
        .get("stream", &[("id", one.as_str()), ("format", "flac")])
        .await
        .text();
    assert!(
        mismatch.contains("status=\"failed\"") && mismatch.contains("code=\"10\""),
        "mismatched format=flac on MP3 must return Subsonic code 10: {mismatch}"
    );
    let unsupported = client
        .get("stream", &[("id", airbag.as_str()), ("format", "wma")])
        .await
        .text();
    assert!(
        unsupported.contains("status=\"failed\"") && unsupported.contains("code=\"10\""),
        "unsupported format=wma must return Subsonic code 10: {unsupported}"
    );

    rig.set_connect_apps(json!({"transcoding_enabled": false}))
        .await;
    let refused = client.get("getTranscodeStream", &signed).await;
    assert_eq!(
        (refused.status, refused.content_type()),
        (StatusCode::NOT_FOUND, "text/plain")
    );
    assert!(
        refused.text().contains("Transcoding is disabled"),
        "{}",
        refused.text()
    );
    rig.stop().await;
}

/// Request parsing bounds and XML escaping: both guard against hostile input.
#[test]
fn request_limits_and_xml_escaping() {
    use droppedneedle_compat::subsonic::params::{
        MAX_REQUEST_PARAMETER_BYTES, check_limits, decode_pairs,
    };
    use droppedneedle_compat::subsonic::value::{SubsonicFormat, render_error};

    assert_eq!(MAX_REQUEST_PARAMETER_BYTES, 64 * 1024);
    assert_eq!(
        decode_pairs(b"a=1&b=x+y&q=%22%22").expect("decodes"),
        vec![
            ("a".to_owned(), "1".to_owned()),
            ("b".to_owned(), "x y".to_owned()),
            ("q".to_owned(), "\"\"".to_owned()),
        ]
    );
    for bad in [&b"a=%"[..], b"a=%zz", b"a=%2", &[0xff]] {
        assert_eq!(decode_pairs(bad).expect_err("rejects").code, 10, "{bad:?}");
    }
    let pair = |key: &str, value: String| vec![(key.to_owned(), value)];
    assert!(check_limits(&pair("a", "b".to_owned())).is_ok());
    assert_eq!(
        check_limits(&pair("", "b".to_owned()))
            .expect_err("empty key")
            .code,
        10
    );
    assert_eq!(
        check_limits(&pair("a", "x".repeat(9000)))
            .expect_err("long value")
            .code,
        10
    );
    let many = vec![("a".to_owned(), "b".to_owned()); 2000];
    assert_eq!(check_limits(&many).expect_err("too many").code, 10);

    let xml = render_error(0, "x\x07\x1b&<>\"", SubsonicFormat::Xml, None, "s", "v").body_text();
    assert!(
        xml.contains("message=\"x&amp;&lt;&gt;&quot;\"") && !xml.contains('\x07'),
        "{xml}"
    );
}

/// A read that finds the database busy answers 503 with `Retry-After` in
/// both protocols, so an app asks again instead of showing an empty
/// library: Subsonic in its failed envelope with code 0, Jellyfin with an
/// empty body. The compat routers run over a database with one pooled
/// reader for the collections and a short wait for it; the test holds that
/// reader, so the playlist read gives up as busy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_read_answers_503_with_retry_after_in_both_protocols() {
    use std::net::SocketAddr;
    use std::time::Duration;

    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use droppedneedle_auth::users::roles::Role;
    use droppedneedle_catalog::collections::CollectionsState;
    use droppedneedle_catalog::collections::db::CollectionsDb;
    use droppedneedle_catalog::local::store::LocalCatalog;
    use droppedneedle_compat::CompatSetup;
    use droppedneedle_compat::setup::CompatDeps;
    use droppedneedle_kernel::db::{DbConfig, LaneLimits, open_runtime};
    use droppedneedle_kernel::runtime_config::sections::ConnectApps;
    use tower::ServiceExt as _;

    const SECRET: &str = "alice-app-secret";
    let scope = crate::common::TestApp::start("busy-read-scope").await;
    let dir = crate::common::ScratchDir::new("busy-read");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let runtime = open_runtime(&DbConfig::new(
        &path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .expect("runtime opens");
    // The collections read through a runtime of one pooled reader and a
    // short wait for it; the test holds that reader.
    let mut starved = DbConfig::new(
        &path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_lane_limits(LaneLimits::patient())
    .with_read_wait(Duration::from_millis(100));
    starved.readers = 1;
    let starved = open_runtime(&starved).await.expect("starved runtime opens");
    let platform = crate::common::TestPlatform::on(runtime.db(), &dir)
        .build()
        .await;
    let auth = crate::common::auth::AuthRig::on(&platform);
    let user = auth.seed_user("alice", Role::User).await;
    auth.seed_app_password(&user.id, SECRET).await;
    let (library, _) = crate::common::library::library_at(&platform);
    let playback = crate::common::playback_store(&platform);
    let catalog_setup = crate::common::bundles::catalog_setup_at(
        &platform,
        auth.deps.clone(),
        crate::common::catalog_inputs(&platform),
        &library,
        CollectionsState::new(
            CollectionsDb::new(starved.db().clone(), platform.clock.clone()),
            LocalCatalog::new(runtime.db().clone()),
            droppedneedle_kernel::jobs::queue::JobQueue::new(
                starved.db().clone(),
                platform.clock.clone(),
            ),
            platform.settings.live(),
            platform.settings.live(),
        ),
        None,
        playback.clone(),
    );
    let collections = crate::common::bundles::collections_at(&platform);
    let acquire = crate::common::bundles::acquire_at(
        &platform,
        auth.deps.clone(),
        &library,
        &collections.stores,
    );
    let media = crate::common::bundles::media_at(
        &platform,
        auth.deps.clone(),
        &library,
        &catalog_setup,
        &acquire,
        playback,
    );
    platform
        .settings
        .save_blocking(ConnectApps {
            subsonic_enabled: true,
            jellyfin_enabled: true,
            ..ConnectApps::default()
        })
        .expect("connect apps save");
    let deps = CompatDeps::over_reads(
        &platform,
        auth.deps.clone(),
        media.playback.clone(),
        media.stream.engine.clone(),
        media.whole_files.clone(),
        media.library_files.clone(),
        library.scans.clone(),
        &catalog_setup,
        library.sound.clone(),
        &droppedneedle_providers::Providers::closed(),
    );
    let compat = CompatSetup::build(deps);
    compat
        .jellyfin_ids()
        .fill()
        .pass()
        .await
        .expect("jellyfin ids load");
    let router = scope.request_scope(compat.router());
    let ask = |uri: String, authorization: Option<String>| {
        let router = router.clone();
        async move {
            let mut request = axum::http::Request::get(uri);
            if let Some(authorization) = authorization {
                request = request.header("authorization", authorization);
            }
            let mut request = request.body(Body::empty()).expect("request builds");
            request
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
            let response = router.oneshot(request).await.expect("router answers");
            let status = response.status();
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("body reads");
            (status, retry_after, body.to_vec())
        }
    };
    let subsonic = uri(
        "getPlaylists",
        &[
            ("u", "alice"),
            ("p", SECRET),
            ("v", "1.16.1"),
            ("c", "test"),
            ("f", "json"),
        ],
    );
    let jellyfin = "/jellyfin/Items?IncludeItemTypes=Playlist".to_owned();
    let token = Some(format!("MediaBrowser Client=\"Test\", Token=\"{SECRET}\""));

    // The playlist list reads on the starved runtime's one reader: hold it.
    let (entered, inside) = std::sync::mpsc::channel();
    let (let_go, release) = std::sync::mpsc::channel::<()>();
    let held = {
        let db = starved.db().clone();
        std::thread::spawn(move || {
            db.read_blocking("test.held", |_| {
                entered.send(()).expect("test waits");
                release.recv().expect("test lets go");
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
        })
    };
    inside.recv().expect("reader held");
    let (status, retry_after, body) = ask(subsonic.clone(), None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(retry_after.as_deref(), Some("1"));
    let envelope: Value = serde_json::from_slice(&body).expect("envelope is json");
    assert_eq!(envelope["subsonic-response"]["status"], "failed");
    assert_eq!(envelope["subsonic-response"]["error"]["code"], 0);
    let (status, retry_after, body) = ask(jellyfin.clone(), token.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(retry_after.as_deref(), Some("1"));
    assert!(body.is_empty());

    let_go.send(()).expect("reader lets go");
    held.join().expect("reader joins").expect("held read");
    // The one reader is free again, though a background read may have it
    // for a moment: ask again while the answer is busy, as a client would.
    let freed = |uri: String, authorization: Option<String>| {
        let ask = &ask;
        async move {
            let deadline = std::time::Instant::now() + crate::common::PATIENCE;
            loop {
                let status = ask(uri.clone(), authorization.clone()).await.0;
                if status != StatusCode::SERVICE_UNAVAILABLE || std::time::Instant::now() > deadline
                {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    };
    assert_eq!(freed(subsonic, None).await, StatusCode::OK);
    assert_eq!(freed(jellyfin, token).await, StatusCode::OK);
    drop(router);
    scope.stop().await;
}

/// A busy answer to a write means nothing was written, so asking again is
/// safe. `createPlaylist` reads everything it needs before its one write:
/// with the playlist and favorites reads busy it answers 503 with
/// `Retry-After` and no playlist exists, and asking again once they are
/// free makes exactly one playlist holding the song. The compat routers
/// run over one database file whose collections go through a runtime with
/// one pooled reader and a short wait for it; the test holds that reader.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_playlist_create_writes_nothing_and_asking_again_makes_one() {
    use std::net::SocketAddr;
    use std::time::Duration;

    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use droppedneedle_auth::users::roles::Role;
    use droppedneedle_catalog::collections::CollectionsState;
    use droppedneedle_catalog::collections::db::CollectionsDb;
    use droppedneedle_catalog::local::store::LocalCatalog;
    use droppedneedle_compat::CompatSetup;
    use droppedneedle_compat::setup::CompatDeps;
    use droppedneedle_kernel::db::{DbConfig, LaneLimits, open_runtime};
    use droppedneedle_kernel::runtime_config::sections::ConnectApps;
    use tower::ServiceExt as _;

    const SECRET: &str = "alice-app-secret";
    let scope = crate::common::TestApp::start("busy-write-scope").await;
    let dir = crate::common::ScratchDir::new("busy-write");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let main = open_runtime(&DbConfig::new(
        &path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .expect("runtime opens");
    let mut starved = DbConfig::new(
        &path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .with_lane_limits(LaneLimits::patient())
    .with_read_wait(Duration::from_millis(100));
    starved.readers = 1;
    let starved = open_runtime(&starved).await.expect("starved runtime opens");
    let platform = crate::common::TestPlatform::on(main.db(), &dir)
        .build()
        .await;
    let auth = crate::common::auth::AuthRig::on(&platform);
    let user = auth.seed_user("alice", Role::User).await;
    auth.seed_app_password(&user.id, SECRET).await;
    rusqlite::Connection::open(&path)
        .expect("database opens")
        .execute_batch(crate::compat_catalog::LIBRARY)
        .expect("catalog seeds");
    let (library, _) = crate::common::library::library_at(&platform);
    let playback = crate::common::playback_store(&platform);
    let catalog_setup = crate::common::bundles::catalog_setup_at(
        &platform,
        auth.deps.clone(),
        crate::common::catalog_inputs(&platform),
        &library,
        CollectionsState::new(
            CollectionsDb::new(starved.db().clone(), platform.clock.clone()),
            LocalCatalog::new(main.db().clone()),
            droppedneedle_kernel::jobs::queue::JobQueue::new(
                starved.db().clone(),
                platform.clock.clone(),
            ),
            platform.settings.live(),
            platform.settings.live(),
        ),
        None,
        playback.clone(),
    );
    let collections = crate::common::bundles::collections_at(&platform);
    let acquire = crate::common::bundles::acquire_at(
        &platform,
        auth.deps.clone(),
        &library,
        &collections.stores,
    );
    let media = crate::common::bundles::media_at(
        &platform,
        auth.deps.clone(),
        &library,
        &catalog_setup,
        &acquire,
        playback,
    );
    platform
        .settings
        .save_blocking(ConnectApps {
            subsonic_enabled: true,
            ..ConnectApps::default()
        })
        .expect("connect apps save");
    let deps = CompatDeps::over_reads(
        &platform,
        auth.deps.clone(),
        media.playback.clone(),
        media.stream.engine.clone(),
        media.whole_files.clone(),
        media.library_files.clone(),
        library.scans.clone(),
        &catalog_setup,
        library.sound.clone(),
        &droppedneedle_providers::Providers::closed(),
    );
    let router = scope.request_scope(CompatSetup::build(deps).router());
    let create = uri(
        "createPlaylist",
        &[
            ("u", "alice"),
            ("p", SECRET),
            ("v", "1.16.1"),
            ("c", "test"),
            ("f", "json"),
            ("name", "Mix"),
            ("songId", "tr-trk-1"),
        ],
    );
    let ask = || {
        let router = router.clone();
        let create = create.clone();
        async move {
            let mut request = axum::http::Request::get(create)
                .body(Body::empty())
                .expect("request builds");
            request
                .extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
            let response = router.oneshot(request).await.expect("router answers");
            let status = response.status();
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("body reads");
            let body: Value = serde_json::from_slice(&body).expect("envelope is json");
            (status, retry_after, body)
        }
    };
    let rows = || {
        let db = rusqlite::Connection::open(&path).expect("database opens");
        let count = |table: &str| {
            db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("rows count")
        };
        (count("catalog_playlists"), count("catalog_playlist_tracks"))
    };

    // The starved runtime's one reader, held until the busy answer is in.
    let (release, released) = std::sync::mpsc::channel::<()>();
    let (holding, held) = tokio::sync::oneshot::channel();
    let holder = tokio::spawn({
        let db = starved.db().clone();
        async move {
            db.read("hold the reader", move |_| {
                holding.send(()).ok();
                released.recv_timeout(crate::common::PATIENCE).ok();
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .await
        }
    });
    held.await.expect("reader held");
    let (status, retry_after, body) = ask().await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(retry_after.as_deref(), Some("1"));
    assert_eq!(body["subsonic-response"]["error"]["code"], 0);
    assert_eq!(rows(), (0, 0), "a busy answer wrote nothing");

    drop(release);
    holder.await.expect("holder ends").expect("holder reads");
    // The one reader is free again, though a background read may have it
    // for a moment: ask again while the answer is busy, as a client would.
    let deadline = std::time::Instant::now() + crate::common::PATIENCE;
    let (status, _, body) = loop {
        let answer = ask().await;
        if answer.0 != StatusCode::SERVICE_UNAVAILABLE || std::time::Instant::now() > deadline {
            break answer;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["subsonic-response"]["playlist"]["songCount"], 1);
    assert_eq!(rows(), (1, 1), "asking again made one playlist");
    drop(router);
    scope.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_and_download_honour_etag_if_match_if_range_and_non_ascii() {
    use axum::body::Body;
    use axum::http::{HeaderValue, Request, header};

    let rig = CompatApp::transcoding("compat-sub-etag").await;
    let client = Client::player(&rig);
    let ids = Ids::read(&client).await;
    let one = ids.song("One");
    let file = rig.file("one");

    let sub_uri = |endpoint: &str, extra: &[(&str, &str)]| {
        let mut pairs = vec![("id", one.as_str())];
        pairs.extend_from_slice(extra);
        uri(endpoint, &client.signed(&pairs))
    };
    let send_req = |req: Request<Body>| {
        let app = &rig.app;
        async move {
            let response = app.request(req).await;
            let status = response.status();
            let headers = response.headers().clone();
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .expect("body reads")
                .to_vec();
            (status, headers, bytes)
        }
    };

    // 1) Direct stream and download both return strong ETag.
    let direct_uri = sub_uri("stream", &[("format", "raw")]);
    let download_uri = sub_uri("download", &[]);
    let (status, headers, body) = send_req(
        Request::builder()
            .method("GET")
            .uri(&direct_uri)
            .header("host", "test.local")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, file);
    let etag = headers
        .get(header::ETAG)
        .expect("ETag present on Subsonic stream")
        .to_str()
        .expect("ascii etag")
        .to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");

    // 2) Matching If-Match -> 200; mismatched -> 412; multi-header -> 200; non-ASCII -> 412 (fail closed!).
    for uri in [&direct_uri, &download_uri] {
        let ok = send_req(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("host", "test.local")
                .header(header::IF_MATCH, &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(ok.0, StatusCode::OK, "{uri}");

        let stale = send_req(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("host", "test.local")
                .header(header::IF_MATCH, "\"stale\"")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(stale.0, StatusCode::PRECONDITION_FAILED, "{uri}");

        let multi = send_req(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("host", "test.local")
                .header(header::IF_MATCH, "\"other\"")
                .header(header::IF_MATCH, &etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(multi.0, StatusCode::OK, "multi If-Match on {uri}");

        let non_ascii = send_req(
            Request::builder()
                .method("GET")
                .uri(uri)
                .header("host", "test.local")
                .header(
                    header::IF_MATCH,
                    HeaderValue::from_bytes(b"\"\xff\"").unwrap(),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(
            non_ascii.0,
            StatusCode::PRECONDITION_FAILED,
            "non-ASCII If-Match must fail closed (412) on {uri}"
        );
    }

    // 3) Matching If-Range + Range -> 206; mismatched or non-ASCII If-Range + Range -> 200 full body.
    let ranged = send_req(
        Request::builder()
            .method("GET")
            .uri(&direct_uri)
            .header("host", "test.local")
            .header(header::RANGE, "bytes=0-3")
            .header(header::IF_RANGE, &etag)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(ranged.0, StatusCode::PARTIAL_CONTENT);
    assert_eq!(ranged.2, &file[..4]);

    let mismatch_range = send_req(
        Request::builder()
            .method("GET")
            .uri(&direct_uri)
            .header("host", "test.local")
            .header(header::RANGE, "bytes=0-3")
            .header(header::IF_RANGE, "\"stale\"")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(mismatch_range.0, StatusCode::OK);
    assert_eq!(mismatch_range.2, file);

    let non_ascii_range = send_req(
        Request::builder()
            .method("GET")
            .uri(&direct_uri)
            .header("host", "test.local")
            .header(header::RANGE, "bytes=0-3")
            .header(
                header::IF_RANGE,
                HeaderValue::from_bytes(b"\"\xff\"").unwrap(),
            )
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        non_ascii_range.0,
        StatusCode::OK,
        "non-ASCII If-Range must fail closed to 200 full body"
    );
    assert_eq!(non_ascii_range.2, file);

    // 4) Transcoded Subsonic stream: If-Match: * -> 200; specific tag -> 412.
    let transcode_uri = sub_uri("stream", &[("format", "opus")]);
    let star = send_req(
        Request::builder()
            .method("GET")
            .uri(&transcode_uri)
            .header("host", "test.local")
            .header(header::IF_MATCH, "*")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(star.0, StatusCode::OK);

    let tagged = send_req(
        Request::builder()
            .method("GET")
            .uri(&transcode_uri)
            .header("host", "test.local")
            .header(header::IF_MATCH, "\"any-tag\"")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(tagged.0, StatusCode::PRECONDITION_FAILED);

    rig.stop().await;
}

/// Multi-album-artist ownership and credits in Subsonic / OpenSubsonic:
/// co-album-artists appear in `getArtists` / `search3`, `getArtist` lists the
/// joint album under each co-album-artist, and `getAlbum`, `getAlbumList2`,
/// `getSong` and `getMusicDirectory` expose the full joint display string and
/// deduplicated `artists` / `albumArtists` arrays with local encoded IDs and
/// optional MusicBrainz IDs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_album_artist_ownership_and_credits_in_subsonic() {
    const HOWARD_MBID: &str = "11111111-2222-4333-8444-555555555555";
    let rig = CompatApp::unscanned("subsonic-multi-album-artist").await;
    rig.app
        .seed(&format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES
                 ('alan', 'Alan Menken', 'alan menken', 'person', 1000, 1000),
                 ('howard', 'Howard Ashman', 'howard ashman', 'person', 1100, 1100),
                 ('tim', 'Tim Rice', 'tim rice', 'person', 1200, 1200),
                 ('robin', 'Robin Williams', 'robin williams', 'person', 1300, 1300);
             INSERT INTO local_artist_external_identities
                 (local_artist_id, provider, provider_artist_id, decision_source, selected_at)
                 VALUES ('howard', 'musicbrainz', '{HOWARD_MBID}', 'manual', 1100);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_name, album_artist_name_folded, album_artist_id, year,
                 grouping_source, created_at, updated_at) VALUES
                 ('al-joint', 'r1', 'g-joint', 'Aladdin', 'aladdin',
                  'Alan Menken, Howard Ashman & Tim Rice', 'alan menken, howard ashman & tim rice',
                  'alan', 1992, 'automatic', 1000, 1000);
             INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES
                 ('al-joint', 0, 'alan', 'main'),
                 ('al-joint', 1, 'howard', 'main'),
                 ('al-joint', 2, 'tim', 'main'),
                 ('al-joint', 3, 'howard', 'main');
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash,
                 file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name,
                 artist_name_folded, album_title, album_title_folded, album_artist_name,
                 album_artist_name_folded, disc_number, track_number, year, duration_seconds,
                 file_format, availability, ingest_source, imported_at, membership_source) VALUES
                 ('tj1', 'al-joint', 'r1', '/m/01.flac', '01.flac', 'hj1', 4000000, 1, 'sj1',
                  'Friend Like Me', 'friend like me', 'Robin Williams', 'robin williams',
                  'Aladdin', 'aladdin', 'Alan Menken, Howard Ashman & Tim Rice',
                  'alan menken, howard ashman & tim rice', 1, 1, 1992, 148.0, 'flac', 'indexed',
                  'scan', 1000, 'automatic');
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES
                 ('tj1', 0, 'robin', 'main'),
                 ('tj1', 1, 'howard', 'main');"
        ))
        .await;

    let client = Client::player(&rig);

    // 1) getArtists and search3 list all 3 album artists (not track-only guest Robin) with albumCount = 1.
    let artists_resp = client.ok("getArtists", &[]).await;
    let artists: Vec<Value> = artists_resp["artists"]["index"]
        .as_array()
        .expect("index")
        .iter()
        .flat_map(|idx| idx["artist"].as_array().cloned().unwrap_or_default())
        .collect();
    let names: Vec<&str> = artists
        .iter()
        .map(|a| a["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, ["Alan Menken", "Howard Ashman", "Tim Rice"]);
    for a in &artists {
        assert_eq!(a["albumCount"], 1, "{a}");
    }
    let alan_id = id_of(&artists[0]);
    let howard_id = id_of(&artists[1]);
    let tim_id = id_of(&artists[2]);

    let search_all = client
        .ok(
            "search3",
            &[("query", ""), ("artistCount", "50"), ("albumCount", "50")],
        )
        .await;
    let search_names: Vec<&str> = search_all["searchResult3"]["artist"]
        .as_array()
        .expect("search artists")
        .iter()
        .map(|a| a["name"].as_str().expect("name"))
        .collect();
    assert_eq!(search_names, ["Alan Menken", "Howard Ashman", "Tim Rice"]);

    // 2) getArtist returns the joint album for position 1 (Howard) and position 2 (Tim).
    let mut album_id = String::new();
    for (label, id) in [("howard", &howard_id), ("tim", &tim_id)] {
        let artist = client.ok("getArtist", &[("id", id)]).await;
        assert_eq!(artist["artist"]["albumCount"], 1, "{label}: {artist}");
        let albums = artist["artist"]["album"].as_array().expect("artist albums");
        assert_eq!(albums.len(), 1, "{label}: {artist}");
        assert_eq!(albums[0]["name"], "Aladdin");
        assert_eq!(
            albums[0]["displayArtist"],
            "Alan Menken, Howard Ashman & Tim Rice"
        );
        album_id = id_of(&albums[0]);
    }

    let check_artist_credits = |list: &Value, context: &str| {
        let arr = list
            .as_array()
            .unwrap_or_else(|| panic!("{context}: {list}"));
        assert_eq!(
            arr.len(),
            3,
            "{context} should have 3 deduplicated album artists: {list}"
        );
        assert_eq!(arr[0]["id"], alan_id, "{context} pos 0 id");
        assert_eq!(arr[0]["name"], "Alan Menken", "{context} pos 0 name");
        assert!(
            arr[0].get("musicBrainzId").is_none(),
            "{context} pos 0 unlinked mbid"
        );

        assert_eq!(arr[1]["id"], howard_id, "{context} pos 1 local encoded id");
        assert_eq!(arr[1]["name"], "Howard Ashman", "{context} pos 1 name");
        assert_eq!(
            arr[1]["musicBrainzId"], HOWARD_MBID,
            "{context} pos 1 linked mbid"
        );

        assert_eq!(arr[2]["id"], tim_id, "{context} pos 2 id");
        assert_eq!(arr[2]["name"], "Tim Rice", "{context} pos 2 name");
        assert!(
            arr[2].get("musicBrainzId").is_none(),
            "{context} pos 2 unlinked mbid"
        );
    };

    // 3) getAlbum and getAlbumList2 emit full joint displayArtist and all 3 artists; songs emit albumArtists.
    let album_resp = client.ok("getAlbum", &[("id", &album_id)]).await;
    let album = &album_resp["album"];
    assert_eq!(
        album["displayArtist"],
        "Alan Menken, Howard Ashman & Tim Rice"
    );
    assert_eq!(album["artistId"], alan_id);
    check_artist_credits(&album["artists"], "getAlbum.artists");

    let songs = album["song"].as_array().expect("album songs");
    assert_eq!(songs.len(), 1);
    let song_id = id_of(&songs[0]);
    assert_eq!(
        songs[0]["displayAlbumArtist"],
        "Alan Menken, Howard Ashman & Tim Rice"
    );
    check_artist_credits(&songs[0]["albumArtists"], "getAlbum.song.albumArtists");

    let song_resp = client.ok("getSong", &[("id", &song_id)]).await;
    assert_eq!(
        song_resp["song"]["displayAlbumArtist"],
        "Alan Menken, Howard Ashman & Tim Rice"
    );
    check_artist_credits(&song_resp["song"]["albumArtists"], "getSong.albumArtists");

    let list_resp = client
        .ok("getAlbumList2", &[("type", "alphabeticalByName")])
        .await;
    let listed = list_resp["albumList2"]["album"].as_array().expect("albums");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0]["displayArtist"],
        "Alan Menken, Howard Ashman & Tim Rice"
    );
    check_artist_credits(&listed[0]["artists"], "getAlbumList2.artists");

    // 4) Directory view (to_album_child) also carries all 3 artists for co-album-artist Howard.
    let dir_resp = client.ok("getMusicDirectory", &[("id", &howard_id)]).await;
    let children = dir_resp["directory"]["child"].as_array().expect("children");
    assert_eq!(children.len(), 1);
    assert_eq!(
        children[0]["displayArtist"],
        "Alan Menken, Howard Ashman & Tim Rice"
    );
    check_artist_credits(&children[0]["artists"], "getMusicDirectory.artists");
    check_artist_credits(
        &children[0]["albumArtists"],
        "getMusicDirectory.albumArtists",
    );

    rig.stop().await;
}

/// The playback rule, on every route that plays or downloads a library
/// file. A person whose library is restricted (an own library whose adds
/// wait) plays a track only when its album is approved into their library,
/// or someone who may play it put it in a playlist they can read; the
/// native, Subsonic and Jellyfin streams and the download all answer
/// anything else as an unknown id. A song of a live Jam they are in plays
/// too, and an album downloads as the songs of it they may play. Their
/// apps' lists hold only their own library, with a `lastModified` of their
/// own that moves with it, and they cannot widen what they play by adding
/// a song to someone else's playlist. Anyone else plays every track.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restricted_library_plays_only_what_it_may() {
    let rig = CompatApp::start("compat-playback-rule").await;
    let client = Client::player(&rig);
    let ids = Ids::read(&client).await;
    let (one, airbag) = (ids.song("One"), ids.song("Airbag"));
    let local = |id: &str| id.trim_start_matches("tr-").to_owned();
    let (one_file, airbag_file) = (local(&one), local(&airbag));
    let token = rig.jellyfin_auth();
    let jellyfin_track = |title: &'static str| {
        let token = token.clone();
        let rig = &rig;
        async move {
            let (status, body) = rig
                .app
                .call(
                    "GET",
                    &format!(
                        "/jellyfin/Items?Recursive=true&IncludeItemTypes=Audio&SearchTerm={title}"
                    ),
                    &[("X-Emby-Authorization", token.as_str())],
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body["Items"][0]["Id"]
                .as_str()
                .expect("jellyfin id")
                .to_owned()
        }
    };
    let (one_jf, airbag_jf) = (jellyfin_track("One").await, jellyfin_track("Airbag").await);
    let alice = player_session(&rig).await;
    let alice_id: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE username = ?1",
            [PLAYER],
            |row| row.get(0),
        )
        .expect("the player's id");
    let album_of = |file: &str| -> String {
        rig.app
            .db()
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [file],
                |row| row.get(0),
            )
            .expect("the track's album")
    };
    // What each route answers `who` for `file`: plays, or is unknown.
    let plays = |who: String, file: String, jf: String| {
        let (client, rig, token) = (&client, &rig, token.clone());
        async move {
            let native = rig
                .app
                .raw(
                    "GET",
                    &format!("/api/v3/stream/local/{file}"),
                    &[("authorization", who.as_str())],
                    None,
                )
                .await
                .0;
            let download = rig
                .app
                .raw(
                    "GET",
                    &format!("/api/v3/download/local/track/{file}"),
                    &[("authorization", who.as_str())],
                    None,
                )
                .await
                .0;
            let subsonic = client
                .get(
                    "stream",
                    &[("id", &format!("tr-{file}")), ("format", "raw")],
                )
                .await;
            let subsonic = if subsonic.content_type().starts_with("audio/") {
                200
            } else {
                assert_code(&subsonic, 70, &file);
                404
            };
            let jellyfin = rig
                .app
                .raw(
                    "GET",
                    &format!("/jellyfin/Audio/{jf}/stream?static=true"),
                    &[("X-Emby-Authorization", token.as_str())],
                    None,
                )
                .await
                .0;
            [
                native.as_u16(),
                download.as_u16(),
                subsonic,
                jellyfin.as_u16(),
            ]
        }
    };
    const PLAYS: [u16; 4] = [200, 200, 200, 200];
    const UNKNOWN: [u16; 4] = [404, 404, 404, 404];
    assert_eq!(
        plays(alice.clone(), one_file.clone(), one_jf.clone()).await,
        PLAYS,
        "a whole library plays anything"
    );
    let changed = || async {
        client.ok("getIndexes", &[]).await["indexes"]["lastModified"]
            .as_i64()
            .expect("lastModified")
    };
    let everyone = changed().await;

    // Restricted, with Airbag's album approved: that plays, One does not,
    // and the lists hold the one album.
    rig.app
        .seed(format!(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = '{alice_id}'; \
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES ('{alice_id}', '{}', 'added', 1), ('{alice_id}', '{}', 'asked', 2);",
            album_of(&airbag_file),
            album_of(&one_file),
        ))
        .await;
    assert_eq!(
        plays(alice.clone(), airbag_file.clone(), airbag_jf.clone()).await,
        PLAYS
    );
    assert_eq!(
        plays(alice.clone(), one_file.clone(), one_jf.clone()).await,
        UNKNOWN,
        "an ask waits"
    );
    let albums = client
        .ok("getAlbumList2", &[("type", "alphabeticalByName")])
        .await;
    let names: Vec<&str> = albums["albumList2"]["album"]
        .as_array()
        .expect("albums")
        .iter()
        .map(|album| album["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, ["OK Computer"], "the lists keep the library");
    rig.app
        .seed(format!(
            "INSERT INTO library_play_history (id, user_id, local_track_id, track_name, \
             artist_name, played_at) VALUES ('h-airbag', '{alice_id}', '{airbag_file}', \
             'Airbag', 'Radiohead', 1), ('h-one', '{alice_id}', '{one_file}', 'One', 'U2', 2);"
        ))
        .await;
    let recent = client.ok("getAlbumList2", &[("type", "recent")]).await;
    assert_eq!(
        recent["albumList2"]["album"][0]["name"],
        json!("OK Computer")
    );
    assert_eq!(
        recent["albumList2"]["album"].as_array().map(Vec::len),
        Some(1),
        "her plays keep the library too: {recent}"
    );
    let (status, items) = rig
        .app
        .call(
            "GET",
            "/jellyfin/Items?Recursive=true&IncludeItemTypes=MusicAlbum",
            &[("X-Emby-Authorization", token.as_str())],
            None,
        )
        .await;
    assert_eq!(
        (status, items["TotalRecordCount"].as_u64()),
        (StatusCode::OK, Some(1))
    );
    let mine = changed().await;
    assert_ne!(
        mine, everyone,
        "a library of one's own has a time of its own"
    );
    rig.app
        .seed(format!(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             SELECT '{alice_id}', local_album_id, 'added', 3 FROM local_tracks \
             WHERE id = (SELECT id FROM local_tracks WHERE title = 'Teardrop')",
        ))
        .await;
    assert!(changed().await > mine, "it moves with the library");

    // Bob, who sees the whole library, shares a playlist holding One with
    // her: it plays for her while he may play it, and not once his own
    // library is restricted without it.
    let bob = rig.app.login_user("bob").await;
    rig.app
        .seed(format!(
            "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
             VALUES ('bobs', 'Bob', 1, 1, '{bob}', 0); \
             INSERT INTO catalog_playlist_members (playlist_id, user_id, can_edit, added_at) \
             VALUES ('bobs', '{alice_id}', 1, 1); \
             INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
             artist_name, album_name, source_type, created_at, library_file_id) \
             VALUES ('e-one', 'bobs', 0, 'One', 'U2', 'Achtung Baby', 'local', 1, '{one_file}');",
            bob = bob.user_id,
        ))
        .await;
    assert_eq!(
        plays(alice.clone(), one_file.clone(), one_jf.clone()).await,
        PLAYS,
        "a playlist of someone who may play it"
    );
    assert_eq!(
        plays(bob.authorization.clone(), one_file.clone(), one_jf.clone()).await[0],
        200
    );
    // She may add to his playlist only what she may play.
    let added = client
        .get(
            "updatePlaylist",
            &[
                ("playlistId", "pl-bobs"),
                (
                    "songIdToAdd",
                    &format!("tr-{}", local(&ids.song("Paranoid Android"))),
                ),
            ],
        )
        .await;
    assert_ok(&added, "a song of hers");
    let refused = client
        .get(
            "updatePlaylist",
            &[
                ("playlistId", "pl-bobs"),
                ("songIdToAdd", &format!("tr-{}", local(&ids.song("Song A")))),
            ],
        )
        .await;
    assert_code(&refused, 50, "a song she may not play");
    let (status, _) = rig
        .app
        .call(
            "POST",
            "/api/v3/playlists/bobs/tracks",
            &[("authorization", alice.as_str())],
            Some(json!({"tracks": [
                {"track_name": "Unheard", "artist_name": "U2", "album_name": "Achtung Baby"}
            ]})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "nor a song with no file");
    // An album downloads as the songs of it she may play.
    let zipped = |album: String| {
        let (rig, alice) = (&rig, alice.clone());
        async move {
            let (status, _, body) = rig
                .app
                .raw(
                    "GET",
                    &format!("/api/v3/download/local/album/{album}"),
                    &[("authorization", alice.as_str())],
                    None,
                )
                .await;
            let songs = (status == StatusCode::OK).then(|| {
                zip::ZipArchive::new(std::io::Cursor::new(body))
                    .expect("an album archive")
                    .len()
            });
            (status.as_u16(), songs)
        }
    };
    assert_eq!(zipped(album_of(&one_file)).await, (200, Some(1)));
    rig.app
        .seed(format!(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = '{}';",
            bob.user_id
        ))
        .await;
    assert_eq!(
        plays(alice.clone(), one_file.clone(), one_jf).await,
        UNKNOWN,
        "nor his, once his adds wait"
    );
    assert_eq!(zipped(album_of(&one_file)).await, (404, None));
    // Moving the songs she was shown adds nothing, so needs no check.
    let paranoid = ids.song("Paranoid Android");
    let one_song = format!("tr-{one_file}");
    let moved = client
        .get(
            "createPlaylist",
            &[
                ("playlistId", "pl-bobs"),
                ("songId", paranoid.as_str()),
                ("songId", one_song.as_str()),
            ],
        )
        .await;
    assert_ok(&moved, "a reorder of his playlist");

    // With OK Computer back to an ask for both, a song of it in a live Jam
    // she is in plays, and the album downloads as that one song.
    let ok_computer = album_of(&airbag_file);
    rig.app
        .seed(format!(
            "UPDATE library_user_albums SET state = 'asked' \
             WHERE local_album_id = '{ok_computer}'; \
             INSERT INTO catalog_jams (id, host_user_id, name, playing_json, created_at, \
             expires_at) VALUES ('jam', '{bob}', 'Jam', '{{}}', 1, 9000000000000); \
             INSERT INTO catalog_jam_people (jam_id, user_id, state) \
             VALUES ('jam', '{bob}', 'joined'), ('jam', '{alice_id}', 'joined'); \
             INSERT INTO catalog_jam_songs (jam_id, track_id, place) \
             VALUES ('jam', '{airbag_file}', 0);",
            bob = bob.user_id,
        ))
        .await;
    assert_eq!(plays(alice.clone(), airbag_file, airbag_jf).await, PLAYS);
    assert_eq!(zipped(ok_computer).await, (200, Some(1)));
    rig.stop().await;
}

/// On a partial album (owning only `Airbag` of `OK Computer`, `Paranoid Android`
/// absent), a restricted own-mode user:
/// - never sees `Paranoid Android` in `tracks_of_recordings` (Subsonic song links)
///   or `artist_songs` (artist top songs),
/// - gets 70 / empty when seeding `getSimilarSongs`, `getSonicSimilarTracks`, or
///   `findSonicPath` (either start or end) with hidden `Paranoid Android`,
/// - gets trimmed `songCount == 1` on `getAlbumList2?type=recent` / `frequent`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partial_album_hides_unowned_tracks_in_song_links_sound_and_history() {
    let rig = CompatApp::start("compat-sub-partial").await;
    for (title, degrees) in SOUNDS {
        rig.plant_sound(title, degrees).await;
    }
    rig.plant_sound(LAST_SOUND.0, LAST_SOUND.1).await;
    rig.set_sound_analysis(true).await;

    let admin_client = Client::player(&rig);
    let ids = Ids::read(&admin_client).await;
    let airbag_sub = ids.song("Airbag");
    let paranoid_sub = ids.song("Paranoid Android");
    let one_sub = ids.song("One");
    let airbag_id = airbag_sub.strip_prefix("tr-").unwrap().to_owned();
    let paranoid_id = paranoid_sub.strip_prefix("tr-").unwrap().to_owned();
    let one_id = one_sub.strip_prefix("tr-").unwrap().to_owned();

    let (ok_computer_id, radiohead_mbid, one_album_id): (String, String, String) = {
        let conn = rig.app.db();
        let album_id: String = conn
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&airbag_id],
                |row| row.get(0),
            )
            .unwrap();
        let artist_id: String = conn
            .query_row(
                "SELECT album_artist_id FROM local_albums WHERE id = ?1",
                [&album_id],
                |row| row.get(0),
            )
            .unwrap();
        let one_album: String = conn
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&one_id],
                |row| row.get(0),
            )
            .unwrap();
        let mbid = "99999999-1111-4111-8111-111111111101".to_owned();
        drop(conn);
        rig.app
            .seed(format!(
                "INSERT INTO local_artist_external_identities \
                 (local_artist_id, provider, provider_artist_id, decision_source, selected_at) \
                 VALUES ('{artist_id}', 'musicbrainz', '{mbid}', 'manual', 1) \
                 ON CONFLICT (local_artist_id, provider) DO UPDATE SET provider_artist_id = excluded.provider_artist_id; \
                 UPDATE local_tracks SET embedded_recording_mbid = 'aaaaaaaa-1111-4111-8111-111111111101' WHERE id = '{airbag_id}'; \
                 UPDATE local_tracks SET embedded_recording_mbid = 'aaaaaaaa-1111-4111-8111-111111111102' WHERE id = '{paranoid_id}';"
            ))
            .await;
        (album_id, mbid, one_album)
    };

    // Create a restricted own-mode user `ada` who owns `Airbag` (partial on OK Computer)
    // and whole `One`'s album, with a play on `Airbag` so history lists OK Computer.
    let ada_auth = rig.app.login_user("ada").await;
    let ada_id = ada_auth.user_id.clone();
    let ada_pw = rig.app_password(&ada_auth.authorization).await;
    rig.app
        .seed(format!(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = '{ada_id}'; \
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES \
               ('{ada_id}', '{ok_computer_id}', 'added', 1000), \
               ('{ada_id}', '{one_album_id}', 'added', 1000); \
             INSERT INTO library_user_partial_albums (user_id, local_album_id) \
               VALUES ('{ada_id}', '{ok_computer_id}'); \
             INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
               VALUES ('{ada_id}', '{paranoid_id}', 'absent', 1000); \
             INSERT INTO library_play_history \
               (id, user_id, local_track_id, local_album_id, track_name, artist_name, played_at) \
               VALUES ('ph-ada-1', '{ada_id}', '{airbag_id}', '{ok_computer_id}', 'Airbag', 'Radiohead', 1700000000000);"
        ))
        .await;
    let ada_client = Client {
        rig: &rig,
        user: "ada".to_owned(),
        secret: ada_pw,
    };

    // 1. Blocker #2: `tracks_of_recordings` and `artist_songs` exclude hidden `Paranoid Android`.
    let ada_principal = droppedneedle_auth::Principal::acting_for(
        ada_id.clone(),
        droppedneedle_auth::Role::User,
        droppedneedle_auth::LibrarySetting::from_stored(droppedneedle_auth::LibraryMode::Own, true),
        Some("ada".to_owned()),
    );
    let ada_view = droppedneedle_catalog::local::view::LibraryView::mine(&ada_principal);
    let rec_hits = rig
        .app
        .state()
        .catalog
        .local
        .catalog
        .tracks_of_recordings(
            &ada_view,
            &[
                "aaaaaaaa-1111-4111-8111-111111111101".to_owned(),
                "aaaaaaaa-1111-4111-8111-111111111102".to_owned(),
            ],
        )
        .await
        .expect("tracks_of_recordings");
    let rec_titles: Vec<&str> = rec_hits.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(
        rec_titles,
        vec!["Airbag"],
        "tracks_of_recordings must exclude unowned track on partial album"
    );
    let top_songs = rig
        .app
        .state()
        .catalog
        .local
        .catalog
        .artist_songs(&ada_view, &radiohead_mbid)
        .await
        .expect("artist_songs");
    let top_titles: Vec<&str> = top_songs.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(
        top_titles,
        vec!["Airbag"],
        "artist_songs must exclude unowned track on partial album"
    );

    // 2. Blocker #3: Subsonic sound endpoints reject hidden seed track IDs.
    let sim = ada_client
        .get("getSimilarSongs", &[("id", &paranoid_sub)])
        .await;
    assert_code(&sim, 70, "getSimilarSongs rejects hidden partial track");
    let sonic_sim = ada_client
        .get("getSonicSimilarTracks", &[("id", &paranoid_sub)])
        .await;
    assert_code(
        &sonic_sim,
        70,
        "getSonicSimilarTracks rejects hidden partial track",
    );
    let path_hidden_start = ada_client
        .get(
            "findSonicPath",
            &[("startSongId", &paranoid_sub), ("endSongId", &one_sub)],
        )
        .await;
    assert_code(
        &path_hidden_start,
        70,
        "findSonicPath rejects hidden startSongId",
    );
    let path_hidden_end = ada_client
        .get(
            "findSonicPath",
            &[("startSongId", &airbag_sub), ("endSongId", &paranoid_sub)],
        )
        .await;
    assert_code(
        &path_hidden_end,
        70,
        "findSonicPath rejects hidden endSongId",
    );
    // Sanity: owned `Airbag` succeeds and NEVER returns `Paranoid Android`.
    let owned_sim = ada_client
        .ok("getSonicSimilarTracks", &[("id", &airbag_sub)])
        .await;
    assert!(
        !owned_sim.to_string().contains("Paranoid Android"),
        "owned sonic similar must not leak hidden track: {owned_sim}"
    );

    // 3. Major #7: Subsonic history album lists report trimmed songCount == 1 for partial OK Computer.
    for kind in ["recent", "frequent"] {
        let body = ada_client.ok("getAlbumList2", &[("type", kind)]).await;
        let albums = body["albumList2"]["album"]
            .as_array()
            .unwrap_or_else(|| panic!("expected albums for {kind}: {body}"));
        let okc = albums
            .iter()
            .find(|a| a["name"] == "OK Computer")
            .unwrap_or_else(|| panic!("expected OK Computer in {kind}: {body}"));
        assert_eq!(
            okc["songCount"],
            json!(1),
            "history album {kind} must report trimmed partial songCount == 1: {okc}"
        );
    }
    rig.stop().await;
}
