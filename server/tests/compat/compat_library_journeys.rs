//! Compat client journeys through the whole app, over a library its own
//! scanner filled from the committed fixture tracks.
//!
//! Symfonium (Subsonic) and Finamp (Jellyfin) each run browse, stream,
//! favorite, playlist and scrobble; Jellify fetches `Latest` and plays the
//! stream URL with no auth headers, the token in its `api_key` query.
//! Arpeggi syncs its artist list and opens one artist. Feishin connects
//! over OpenSubsonic, then browses, plays, stars, scrobbles and makes a
//! playlist, mostly in form posts. Music Assistant syncs the library,
//! then plays, finds similar songs and scrobbles.
//! Every step lands in a `library_*` golden under `tests/fixtures/compat/`.
//! `COMPAT_BLESS=1` rewrites them, never in CI: review the diff before
//! committing.

use axum::http::{HeaderMap, StatusCode};
use serde_json::{Value, json};

use crate::common::compat::{
    CompatApp, PLAYER, Trace, assert_golden, bless_requested, library_goldens, named, rest,
};

/// Tripwires over the goldens: blessing is refused in CI, and no golden
/// recorded from the library carries a credential.
#[test]
fn goldens_are_safe() {
    assert_eq!(bless_requested(None, None), Ok(false));
    assert_eq!(bless_requested(None, Some("true")), Ok(false));
    assert_eq!(bless_requested(Some("1"), None), Ok(true));
    assert_eq!(bless_requested(Some("1"), Some("")), Ok(true));
    assert_eq!(bless_requested(Some("1"), Some("false")), Ok(true));
    assert_eq!(bless_requested(Some("1"), Some("0")), Ok(true));
    let refusal = bless_requested(Some("1"), Some("true")).expect_err("refused");
    assert!(
        refusal.contains("COMPAT_BLESS") && refusal.contains("CI"),
        "{refusal}"
    );

    let goldens = library_goldens();
    assert!(!goldens.is_empty(), "the library goldens are committed");
    let secret =
        regex::Regex::new(r"(?i)\b(p|t|s|api_key|apikey|token)=([^&\x22\s]+)").expect("pattern");
    for path in goldens {
        let text = std::fs::read_to_string(&path).expect("golden reads");
        for found in secret.captures_iter(&text) {
            assert_eq!(&found[2], "***", "{} carries {}", path.display(), &found[0]);
        }
        for word in ["AccessToken", "Bearer ", "-password-", "correct horse"] {
            assert!(!text.contains(word), "{} carries {word:?}", path.display());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn symfonium_browse_stream_favorite_playlist_scrobble() {
    let rig = CompatApp::start("compat-symfonium").await;
    let mut trace = Trace::new(&rig);
    let auth = rig.subsonic_auth("symfonium");
    let one = rig.file("one");

    trace.get(&rest("ping", &auth), &[]).await;
    let newest = trace
        .get(&rest("getAlbumList2?type=newest", &auth), &[])
        .await;
    let album_id = named(
        &newest["subsonic-response"]["albumList2"]["album"],
        "name",
        "Achtung Baby",
    )["id"]
        .as_str()
        .expect("album id")
        .to_owned();
    let album = trace
        .get(&rest(&format!("getAlbum?id={album_id}"), &auth), &[])
        .await;
    let album = &album["subsonic-response"]["album"];
    assert_eq!(album["songCount"], json!(1));
    let song = named(&album["song"], "title", "One")["id"]
        .as_str()
        .expect("song id")
        .to_owned();
    let stream = rest(&format!("stream?id={song}"), &auth);
    let full = trace.get(&stream, &[]).await;
    assert_eq!(full["byte_len"], json!(one.len()));
    let slice = trace.get(&stream, &[("Range", "bytes=0-49")]).await;
    assert_eq!(slice["byte_len"], json!(50));
    trace
        .get(&rest(&format!("star?id={song}"), &auth), &[])
        .await;
    let starred = trace.get(&rest("getStarred2", &auth), &[]).await;
    assert_eq!(
        starred["subsonic-response"]["starred2"]["song"][0]["id"],
        json!(song)
    );
    let created = trace
        .get(
            &rest(
                &format!("createPlaylist?name=Journey+Mix&songId={song}"),
                &auth,
            ),
            &[],
        )
        .await;
    let playlist_id = created["subsonic-response"]["playlist"]["id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    trace
        .get(&rest(&format!("getPlaylist?id={playlist_id}"), &auth), &[])
        .await;
    trace
        .get(
            &rest(&format!("scrobble?id={song}&submission=false"), &auth),
            &[],
        )
        .await;
    let playing = trace.get(&rest("getNowPlaying", &auth), &[]).await;
    let entries = playing["subsonic-response"]["nowPlaying"]["entry"]
        .as_array()
        .expect("now playing entries");
    assert_eq!(entries.len(), 1, "{playing}");
    assert_eq!(entries[0]["id"], json!(song));
    assert_eq!(entries[0]["username"], json!("alice"));
    assert_eq!(entries[0]["playerName"], json!("symfonium"));
    trace
        .get(
            &rest(&format!("scrobble?id={song}&submission=true"), &auth),
            &[],
        )
        .await;

    assert_golden("library_symfonium.trace.json", &trace.body());
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finamp_browse_stream_favorite_playlist_progress() {
    let rig = CompatApp::start("compat-finamp").await;
    let mut trace = Trace::new(&rig);
    let auth_value = rig.jellyfin_auth();
    let auth = [("X-Emby-Authorization", auth_value.as_str())];
    let user = rig.user_id.clone();
    let one = rig.file("one");

    trace.get("/jellyfin/System/Info/Public", &[]).await;
    // Finamp 1.0 opens the library it picked from Views by its id, and its
    // home screen fails when that fetch does.
    let views = trace
        .get(&format!("/jellyfin/Users/{user}/Views"), &auth)
        .await;
    let view_id = views["Items"][0]["Id"]
        .as_str()
        .expect("view id")
        .to_owned();
    for uri in [
        format!("/jellyfin/Users/{user}/Items/{view_id}"),
        format!("/jellyfin/Items/{view_id}"),
    ] {
        let view = trace.get(&uri, &auth).await;
        assert_eq!(view["Type"], json!("CollectionFolder"), "{uri}: {view}");
        assert_eq!(view["Id"], json!(view_id), "{uri}: {view}");
    }
    let listed = trace
        .get(
            &format!("/jellyfin/Users/{user}/Items?Ids={view_id}"),
            &auth,
        )
        .await;
    assert_eq!(
        listed["Items"][0]["Type"],
        json!("CollectionFolder"),
        "{listed}"
    );
    assert_eq!(listed["Items"][0]["Id"], json!(view_id), "{listed}");
    trace
        .call(
            "POST",
            "/jellyfin/Sessions/Capabilities?playableMediaTypes=Audio&supportsMediaControl=true",
            &auth,
            None,
        )
        .await;
    let items = trace
        .get(
            &format!("/jellyfin/Users/{user}/Items?includeItemTypes=Audio"),
            &auth,
        )
        .await;
    let track_id = named(&items["Items"], "Name", "One")["Id"]
        .as_str()
        .expect("track id")
        .to_owned();
    let info = trace
        .get(&format!("/jellyfin/Items/{track_id}/PlaybackInfo"), &auth)
        .await;
    let direct = info["MediaSources"][0]["DirectStreamUrl"]
        .as_str()
        .expect("direct stream url");
    let stream_url = direct
        .find("/jellyfin/")
        .map(|at| direct[at..].to_owned())
        .expect("a stream url under /jellyfin");
    let full = trace.get(&stream_url, &auth).await;
    assert_eq!(full["byte_len"], json!(one.len()));
    let slice = trace
        .get(&stream_url, &[auth[0], ("Range", "bytes=0-99")])
        .await;
    assert_eq!(slice["byte_len"], json!(100));

    let favorite = format!("/jellyfin/Users/{user}/FavoriteItems/{track_id}");
    trace.call("POST", &favorite, &auth, None).await;
    let favorites = trace
        .get(
            &format!("/jellyfin/Users/{user}/Items?includeItemTypes=Audio&IsFavorite=true"),
            &auth,
        )
        .await;
    assert_eq!(favorites["Items"][0]["Id"], json!(track_id));

    let created = trace
        .call(
            "POST",
            "/jellyfin/Playlists",
            &auth,
            Some(json!({ "Name": "Journey Mix", "Ids": [track_id] })),
        )
        .await;
    let playlist_id = created["Id"].as_str().expect("playlist id").to_owned();
    rig.jellyfin_ids_caught_up().await;
    let entries = trace
        .get(&format!("/jellyfin/Playlists/{playlist_id}/Items"), &auth)
        .await;
    assert_eq!(entries["Items"][0]["Id"], json!(track_id));

    // The reports name Finamp, and a progress report keeps it as the
    // presence entry's source.
    let finamp_value = format!("MediaBrowser Client=\"Finamp\", Token=\"{}\"", rig.secret);
    let finamp = [("X-Emby-Authorization", finamp_value.as_str())];
    for endpoint in ["Playing", "Playing/Progress"] {
        let uri = format!("/jellyfin/Sessions/{endpoint}");
        let body = json!({ "ItemId": track_id, "PositionTicks": -36_000_000_000_i64 });
        trace.call("POST", &uri, &finamp, Some(body)).await;
    }
    let admin = rig.app.login_admin().await;
    let (status, feed) = rig
        .app
        .call(
            "GET",
            "/api/v3/now-playing",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{feed}");
    assert_eq!(feed["sessions"].as_array().map(Vec::len), Some(1), "{feed}");
    let entry = &feed["sessions"][0];
    assert_eq!(entry["source"], json!("finamp"), "{feed}");
    let position = entry["progress_ms"].as_i64().expect("a position");
    assert!(position >= 0, "a negative position counts from 0: {feed}");
    let stopped = json!({
        "ItemId": track_id,
        "PositionTicks": 1_700_000_000_i64,
        "RunTimeTicks": 1_800_000_000_i64,
    });
    trace
        .call(
            "POST",
            "/jellyfin/Sessions/Playing/Stopped",
            &auth,
            Some(stopped),
        )
        .await;
    rig.app
        .until("the stop past the threshold counts as a play", || async {
            let plays: i64 = rig
                .app
                .db()
                .query_row(
                    "SELECT COUNT(*) FROM library_play_history WHERE track_name = 'One'",
                    [],
                    |row| row.get(0),
                )
                .expect("history counts");
            (plays == 1).then_some(())
        })
        .await;

    assert_golden("library_finamp.trace.json", &trace.body());
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellify_latest_then_headerless_play() {
    let rig = CompatApp::start("compat-jellify").await;
    let mut trace = Trace::new(&rig);
    let auth_value = rig.jellyfin_auth();
    let auth = [("X-Emby-Authorization", auth_value.as_str())];
    let teardrop = rig.file("teardrop");

    let latest = trace.get("/jellyfin/Items/Latest", &auth).await;
    assert_eq!(latest[0]["Type"], json!("MusicAlbum"));
    let album_id = named(&latest, "Name", "Mezzanine")["Id"]
        .as_str()
        .expect("album id");
    let tracks = trace
        .get(
            &format!(
                "/jellyfin/Users/{}/Items?parentId={album_id}&includeItemTypes=Audio",
                rig.user_id
            ),
            &auth,
        )
        .await;
    let track_id = tracks["Items"][0]["Id"].as_str().expect("track id");
    let stream_url = format!(
        "/jellyfin/Audio/{track_id}/stream.mp3?static=true&api_key={}",
        rig.secret
    );

    // No auth headers from here on; the token rides in the query.
    let full = trace.get(&stream_url, &[]).await;
    assert_eq!(full["byte_len"], json!(teardrop.len()));
    let slice = trace.get(&stream_url, &[("Range", "bytes=100-199")]).await;
    assert_eq!(slice["byte_len"], json!(100));
    let head = trace.call("HEAD", &stream_url, &[], None).await;
    assert!(head.is_null(), "HEAD has no body");
    let universal = stream_url.replace("/stream.mp3", "/universal");
    trace.get(&universal, &[]).await;

    assert_golden("library_jellify.trace.json", &trace.body());
    rig.stop().await;
}

/// Arpeggi's artist browsing, as recorded from Navidrome 0.62.0 in
/// `navidrome-0.62.0-arpeggi`. Its library sync is a search3 with no query
/// (Arpeggi-App issue #6), and it may ask getIndexes with its own clock time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arpeggi_syncs_artists_then_opens_one() {
    let rig = CompatApp::start("compat-arpeggi").await;
    let mut trace = Trace::new(&rig);
    let auth = rig.subsonic_auth("Arpeggi");

    trace.get(&rest("ping", &auth), &[]).await;
    trace.get(&rest("getMusicFolders", &auth), &[]).await;
    let sync = "search3?artistCount=500&artistOffset=0&albumCount=0&albumOffset=0\
                &songCount=0&songOffset=0&musicFolderId=1";
    let synced = trace.get(&rest(sync, &auth), &[]).await;
    let synced = &synced["subsonic-response"]["searchResult3"]["artist"];
    let artists = trace
        .get(&rest("getArtists?musicFolderId=1", &auth), &[])
        .await;
    let indexed = artists["subsonic-response"]["artists"]["index"]
        .as_array()
        .expect("artist index");
    let listed: Vec<&Value> = synced
        .as_array()
        .expect("synced artists")
        .iter()
        .chain(indexed.iter().flat_map(|index| {
            index["artist"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default()
        }))
        .collect();
    assert!(!listed.is_empty(), "{artists}");
    for artist in listed {
        assert!(artist["musicBrainzId"].is_string(), "{artist}");
    }

    let indexes = trace
        .get(
            &rest(
                "getIndexes?musicFolderId=1&ifModifiedSince=1760000000000",
                &auth,
            ),
            &[],
        )
        .await;
    let index = &indexes["subsonic-response"]["indexes"]["index"];
    assert!(
        index.as_array().is_some_and(|index| !index.is_empty()),
        "a clock time gets the full index: {indexes}"
    );

    let yuki = named(synced, "name", "ユキ")["id"]
        .as_str()
        .expect("artist id")
        .to_owned();
    let artist = trace
        .get(&rest(&format!("getArtist?id={yuki}"), &auth), &[])
        .await;
    let albums = artist["subsonic-response"]["artist"]["album"]
        .as_array()
        .expect("albums");
    assert!(!albums.is_empty(), "{artist}");
    for album in albums {
        for key in ["created", "displayArtist", "artists"] {
            assert!(album.get(key).is_some(), "{key} missing: {album}");
        }
        assert_eq!(album["musicBrainzId"], json!(""), "{album}");
    }

    assert_golden("library_arpeggi.trace.json", &trace.body());
    rig.stop().await;
}

/// Feishin 1.17.0 on OpenSubsonic, with the calls and parameters its source
/// sends at tag v1.17.0 (`src/renderer/api/subsonic/subsonic-api.ts`,
/// `subsonic-controller.ts` and `features/player/hooks/use-scrobble.ts`).
/// Every call says `c=Feishin` and `v=1.13.0` and carries the salt and
/// token made at sign-in. Connecting asks `getUser`, `ping`, the extensions
/// and `jukeboxControl` as GETs; once the extensions list `formPost`, every
/// API call is a form post except `getTranscodeDecision`, which goes as a
/// JSON POST, and the stream address stays a GET.
/// Playing asks `getTranscodeDecision`, then reports with `scrobble` and
/// `reportPlayback`: the listener shows as Feishin until the stop, and the
/// submission counts the play.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn feishin_connects_browses_plays_stars_scrobbles_and_makes_a_playlist() {
    use droppedneedle_auth::compat_auth::subsonic::md5_hex;

    let rig = CompatApp::start("compat-feishin").await;
    let mut trace = Trace::new(&rig);
    let one = rig.file("one");
    let salt = "k3Vq8LwZ2nXe";
    let token = md5_hex(&format!("{}{salt}", rig.secret));
    let credential = format!("u={PLAYER}&s={salt}&t={token}");
    let signed = format!("c=Feishin&f=json&v=1.13.0&{credential}");
    let get = |call: &str, params: &str| format!("/subsonic/rest/{call}.view?{signed}{params}");
    let post = |call: &str| format!("/subsonic/rest/{call}.view");
    let form = |params: &str| format!("{signed}{params}");

    // Adding the server: the username comes before the credential.
    let added = trace
        .get(
            &format!(
                "/subsonic/rest/getUser.view?c=Feishin&f=json&v=1.13.0\
                 &username={PLAYER}&s={salt}&t={token}&u={PLAYER}"
            ),
            &[],
        )
        .await;
    let user = &added["subsonic-response"]["user"];
    assert_eq!(user["username"], json!(PLAYER), "{added}");
    assert_eq!(user["adminRole"], json!(false), "{added}");
    // Opening it: the user again, then what the server supports.
    trace
        .get(&get("getUser", &format!("&username={PLAYER}")), &[])
        .await;
    let ping = trace.get(&get("ping", ""), &[]).await;
    assert_eq!(ping["subsonic-response"]["openSubsonic"], json!(true));
    assert!(ping["subsonic-response"]["serverVersion"].is_string());
    let extensions = trace.get(&get("getOpenSubsonicExtensions", ""), &[]).await;
    let listed: Vec<&str> = extensions["subsonic-response"]["openSubsonicExtensions"]
        .as_array()
        .expect("extensions")
        .iter()
        .filter_map(|extension| extension["name"].as_str())
        .collect();
    for name in ["formPost", "transcoding", "playbackReport"] {
        assert!(listed.contains(&name), "{name}: {extensions}");
    }
    // No jukebox here: a 404, which Feishin logs and carries on past.
    trace
        .get(&get("jukeboxControl", "&action=status"), &[])
        .await;

    // Browsing: the library folder menu, the home page's newest albums,
    // then one album.
    let folders = trace.form(&post("getMusicFolders"), &form("")).await;
    assert!(
        folders["subsonic-response"]["musicFolders"]["musicFolder"].is_array(),
        "{folders}"
    );
    let newest = trace
        .form(
            &post("getAlbumList2"),
            &form("&offset=0&size=20&type=newest"),
        )
        .await;
    let album_id = named(
        &newest["subsonic-response"]["albumList2"]["album"],
        "name",
        "Achtung Baby",
    )["id"]
        .as_str()
        .expect("album id")
        .to_owned();
    let album = trace
        .form(&post("getAlbum"), &form(&format!("&id={album_id}")))
        .await;
    let found = named(&album["subsonic-response"]["album"]["song"], "title", "One");
    feishin_reads_song(found);
    let song = found["id"].as_str().expect("song id").to_owned();

    // Playing: the web player asks how to play the song, then streams it
    // from the first byte and reports the start.
    let decision = trace
        .call(
            "POST",
            &get(
                "getTranscodeDecision",
                &format!("&mediaId={song}&mediaType=song"),
            ),
            &[],
            Some(feishin_web_player()),
        )
        .await;
    assert_eq!(
        decision["subsonic-response"]["transcodeDecision"]["canDirectPlay"],
        json!(true),
        "{decision}"
    );
    let stream = format!("/subsonic/rest/stream.view?id={song}&v=1.13.0&c=Feishin&{credential}");
    let played = trace.get(&stream, &[("Range", "bytes=0-")]).await;
    assert_eq!(played["byte_len"], json!(one.len()));
    let report = |state: &str, position_ms: i64| {
        form(&format!(
            "&ignoreScrobble=true&mediaId={song}&mediaType=song&playbackRate=1\
             &positionMs={position_ms}&state={state}"
        ))
    };
    trace
        .form(
            &post("scrobble"),
            &form(&format!("&id={song}&submission=false")),
        )
        .await;
    for state in ["starting", "playing"] {
        trace.form(&post("reportPlayback"), &report(state, 0)).await;
    }
    let admin = rig.app.login_admin().await;
    let listening = now_playing(&rig, &admin).await;
    assert_eq!(listening.len(), 1, "{listening:?}");
    assert_eq!(listening[0]["source"], json!("feishin"), "{listening:?}");

    // Starring it while it plays, then the favourites page.
    trace
        .form(&post("star"), &form(&format!("&id={song}")))
        .await;
    let starred = trace.form(&post("getStarred"), &form("")).await;
    feishin_reads_song(named(
        &starred["subsonic-response"]["starred"]["song"],
        "id",
        &song,
    ));

    // The listened time passes the threshold, then the queue ends.
    trace
        .form(
            &post("scrobble"),
            &form(&format!("&id={song}&submission=true")),
        )
        .await;
    let plays: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_play_history WHERE track_name = 'One'",
            [],
            |row| row.get(0),
        )
        .expect("history counts");
    assert_eq!(plays, 1, "the submission counts the play");
    // The fixture is under a second long, so the stop's position is 0.
    trace
        .form(&post("reportPlayback"), &report("stopped", 0))
        .await;
    assert_eq!(now_playing(&rig, &admin).await, Vec::<Value>::new());

    // A playlist is made empty, then the song is added from its menu.
    let created = trace
        .form(&post("createPlaylist"), &form("&name=Journey%20Mix"))
        .await;
    let playlist = &created["subsonic-response"]["playlist"];
    feishin_reads_playlist(playlist);
    let playlist_id = playlist["id"].as_str().expect("playlist id").to_owned();
    trace
        .form(
            &post("updatePlaylist"),
            &form(&format!("&playlistId={playlist_id}&songIdToAdd={song}")),
        )
        .await;
    let lists = trace.form(&post("getPlaylists"), &form("")).await;
    feishin_reads_playlist(named(
        &lists["subsonic-response"]["playlists"]["playlist"],
        "id",
        &playlist_id,
    ));
    let opened = trace
        .form(&post("getPlaylist"), &form(&format!("&id={playlist_id}")))
        .await;
    let entries = &opened["subsonic-response"]["playlist"]["entry"];
    assert_eq!(entries.as_array().map(Vec::len), Some(1), "{opened}");
    assert_eq!(entries[0]["id"], json!(song), "{opened}");
    feishin_reads_song(&entries[0]);

    assert_golden("library_feishin.trace.json", &trace.body());
    rig.stop().await;
}

/// Music Assistant 2.10.13's OpenSubsonic provider, as recorded against
/// a live server: sign-in, its library sync (artists, albums and songs
/// page by page, lyrics per song, podcasts and radio, playlists), then
/// track radio, a cover, a raw stream from the first byte and from the
/// middle, and the Subsonic Scrobbler plugin's scrobble. Paranoid Android
/// carries synced lyrics with an untimed line, which go out unsynced:
/// Music Assistant stops its whole track sync on a synced line without a
/// start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn music_assistant_sync_browse_play() {
    use droppedneedle_auth::compat_auth::subsonic::md5_hex;

    let rig = CompatApp::start("compat-music-assistant").await;
    std::fs::write(
        rig.app
            .config
            .root_app_dir
            .join("music/Radiohead/OK Computer/02 Paranoid Android.lrc"),
        "[00:00.50]A line with its time\nA line without one\n",
    )
    .expect("lyrics file writes");
    rig.app.scan_library().await;
    rig.wait_for_lyrics_mark("Paranoid Android").await;
    let one = rig.file("one");
    let salt = "Qm9vdHNTYWx0";
    let token = md5_hex(&format!("{}{salt}", rig.secret));
    let signed = format!("f=json&v=1.16.1&c=Music+Assistant&u={PLAYER}&s={salt}&t={token}");
    let get = |call: &str, params: &str| format!("/subsonic/rest/{call}.view?{signed}{params}");
    let made = rig
        .app
        .call("GET", &get("createPlaylist", "&name=Kitchen"), &[], None)
        .await
        .1;
    let playlist_id = made["subsonic-response"]["playlist"]["id"]
        .as_str()
        .expect("playlist id")
        .to_owned();

    let mut trace = Trace::new(&rig);
    trace.get(&get("ping", ""), &[]).await;
    trace.get(&get("getOpenSubsonicExtensions", ""), &[]).await;
    trace.get(&get("getArtists", ""), &[]).await;
    let albums = trace
        .get(
            &get(
                "getAlbumList2",
                "&type=alphabeticalByArtist&size=200&offset=0",
            ),
            &[],
        )
        .await;
    let empty = trace
        .get(
            &get(
                "getAlbumList2",
                "&type=alphabeticalByArtist&size=200&offset=200",
            ),
            &[],
        )
        .await;
    assert!(
        empty["subsonic-response"]["albumList2"]["album"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{empty}"
    );
    let album = named(
        &albums["subsonic-response"]["albumList2"]["album"],
        "name",
        "OK Computer",
    );
    let album_id = album["id"].as_str().expect("album id").to_owned();
    let cover_id = album["coverArt"].as_str().expect("cover id").to_owned();
    trace
        .get(&get("getAlbum", &format!("&id={album_id}")), &[])
        .await;
    trace
        .get(&get("getAlbumInfo2", &format!("&id={album_id}")), &[])
        .await;
    let page = "&query=&artistCount=0&artistOffset=0&albumCount=0&albumOffset=0&songCount=200";
    let songs = trace
        .get(&get("search3", &format!("{page}&songOffset=0")), &[])
        .await;
    trace
        .get(&get("search3", &format!("{page}&songOffset=200")), &[])
        .await;
    let songs = &songs["subsonic-response"]["searchResult3"]["song"];
    let song_id = |title: &str| {
        named(songs, "title", title)["id"]
            .as_str()
            .expect("song id")
            .to_owned()
    };
    let paranoid = song_id("Paranoid Android");
    let song = song_id("One");
    let (status, added) = rig
        .app
        .call(
            "GET",
            &get(
                "updatePlaylist",
                &format!("&playlistId={playlist_id}&songIdToAdd={song}"),
            ),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{added}");
    let lyrics = trace
        .get(&get("getLyricsBySongId", &format!("&id={paranoid}")), &[])
        .await;
    let structured = &lyrics["subsonic-response"]["lyricsList"]["structuredLyrics"][0];
    assert_eq!(structured["synced"], json!(false), "{lyrics}");
    assert!(
        structured["line"]
            .as_array()
            .expect("lines")
            .iter()
            .all(|line| line.get("start").is_none()),
        "{lyrics}"
    );
    trace
        .get(&get("getPodcasts", "&includeEpisodes=true"), &[])
        .await;
    trace.get(&get("getInternetRadioStations", ""), &[]).await;
    trace.get(&get("getPlaylists", ""), &[]).await;
    trace
        .get(&get("getPlaylist", &format!("&id={playlist_id}")), &[])
        .await;

    let similar = trace
        .get(
            &get("getSimilarSongs", &format!("&id={song}&count=25")),
            &[],
        )
        .await;
    assert_eq!(
        similar["subsonic-response"]["status"],
        json!("ok"),
        "{similar}"
    );
    trace
        .get(&get("getCoverArt", &format!("&id={cover_id}")), &[])
        .await;
    let stream = get(
        "stream",
        &format!("&id={song}&maxBitRate=0&format=raw&estimateContentLength=true&converted=false"),
    );
    let full = trace.get(&stream, &[("Range", "bytes=0-")]).await;
    assert_eq!(full["byte_len"], json!(one.len()));
    let middle = one.len() / 2;
    let rest = trace
        .get(&stream, &[("Range", &format!("bytes={middle}-"))])
        .await;
    assert_eq!(rest["byte_len"], json!(one.len() - middle));
    trace
        .get(
            &get("scrobble", &format!("&id={song}&submission=true")),
            &[],
        )
        .await;

    assert_golden("library_music_assistant.trace.json", &trace.body());
    rig.stop().await;
}

/// The client Feishin 1.17.0's web player describes to
/// `getTranscodeDecision` (`getStreamUrl`), in a browser that plays every
/// format it probes for (`CODEC_PROBES` in
/// `features/player/components/audio-players.tsx`), with the browser's user
/// agent as the platform.
fn feishin_web_player() -> Value {
    let plays = |codecs: &[&str], container: &str| {
        json!({
            "audioCodecs": codecs,
            "containers": [container],
            "protocols": ["http"],
        })
    };
    json!({
        "codecProfiles": [],
        "directPlayProfiles": [
            plays(&["mp3"], "mp3"),
            // Two of Feishin's probes are aac in mp4, so this comes twice.
            plays(&["aac"], "mp4"),
            plays(&["aac"], "aac"),
            plays(&["aac"], "mp4"),
            plays(&["opus"], "ogg"),
            plays(&["opus"], "webm"),
            plays(&["vorbis"], "ogg"),
            plays(&["vorbis"], "webm"),
            plays(&["flac"], "flac"),
            plays(&["pcm", "wav"], "wav"),
            plays(&["alac"], "mp4"),
        ],
        "maxAudioBitrate": 0,
        "maxTranscodingAudioBitrate": 0,
        "name": "Feishin",
        "platform": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
                     Chrome/138.0.0.0 Safari/537.36",
        "transcodingProfiles": [
            { "audioCodec": "flac", "container": "flac", "protocol": "http" },
            { "audioCodec": "opus", "container": "ogg", "protocol": "http" },
            { "audioCodec": "mp3", "container": "mp3", "protocol": "http" },
        ],
    })
}

/// What Feishin 1.17.0 reads from a song without checking it is there
/// (`normalizeSong` in `src/shared/api/subsonic/subsonic-normalize.ts`).
fn feishin_reads_song(song: &Value) {
    assert!(song["id"].is_string(), "{song}");
    assert!(
        song["contentType"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("audio/")),
        "{song}"
    );
}

/// What Feishin 1.17.0 reads from a playlist (`normalizePlaylist`).
fn feishin_reads_playlist(playlist: &Value) {
    assert!(playlist["id"].is_string(), "{playlist}");
    for number in ["duration", "songCount"] {
        assert!(playlist[number].is_number(), "{number}: {playlist}");
    }
    assert!(playlist["public"].is_boolean(), "{playlist}");
    assert_eq!(playlist["owner"], json!(PLAYER), "{playlist}");
}

/// The listeners the admin's now-playing feed shows.
async fn now_playing(rig: &CompatApp, admin: &str) -> Vec<Value> {
    let (status, feed) = rig
        .app
        .call(
            "GET",
            "/api/v3/now-playing",
            &[("authorization", admin)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{feed}");
    feed["sessions"].as_array().expect("sessions").clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subsonic_pinned_reference_shapes() {
    let rig = CompatApp::start("compat-pinned-subsonic").await;
    let mut trace = Trace::new(&rig);
    let auth = rig.subsonic_auth("pin-check");

    trace.get(&rest("ping", &auth), &[]).await;
    assert_golden("library_pinned_subsonic_ping.json", &trace.recorded());
    let newest = trace
        .get(&rest("getAlbumList2?type=newest", &auth), &[])
        .await;
    assert_golden(
        "library_pinned_subsonic_album_list2.json",
        &trace.recorded(),
    );
    let album_id = named(
        &newest["subsonic-response"]["albumList2"]["album"],
        "name",
        "Achtung Baby",
    )["id"]
        .as_str()
        .expect("album id")
        .to_owned();
    let album = trace
        .get(&rest(&format!("getAlbum?id={album_id}"), &auth), &[])
        .await;
    let song = album["subsonic-response"]["album"]["song"][0]["id"]
        .as_str()
        .expect("song id")
        .to_owned();
    trace
        .get(&rest(&format!("getSong?id={song}"), &auth), &[])
        .await;
    assert_golden("library_pinned_subsonic_song.json", &trace.recorded());
    trace
        .get(&rest(&format!("star?id={song}"), &auth), &[])
        .await;
    trace.get(&rest("getStarred2", &auth), &[]).await;
    assert_golden("library_pinned_subsonic_starred2.json", &trace.recorded());
    let created = trace
        .get(
            &rest(
                &format!("createPlaylist?name=Journey+Mix&songId={song}"),
                &auth,
            ),
            &[],
        )
        .await;
    let playlist_id = created["subsonic-response"]["playlist"]["id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    trace
        .get(&rest(&format!("getPlaylist?id={playlist_id}"), &auth), &[])
        .await;
    assert_golden("library_pinned_subsonic_playlist.json", &trace.recorded());
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_pinned_reference_shapes() {
    let rig = CompatApp::start("compat-pinned-jellyfin").await;
    let mut trace = Trace::new(&rig);
    let auth_value = rig.jellyfin_auth();
    let auth = [("X-Emby-Authorization", auth_value.as_str())];
    let user = rig.user_id.clone();

    trace.get("/jellyfin/System/Info/Public", &[]).await;
    assert_golden(
        "library_pinned_jellyfin_public_info.json",
        &trace.recorded(),
    );
    for (uri, pinned) in [
        (
            format!("/jellyfin/Users/{user}/Views"),
            "library_pinned_jellyfin_views.json",
        ),
        (
            format!("/jellyfin/Users/{user}/Items"),
            "library_pinned_jellyfin_items.json",
        ),
    ] {
        trace.get(&uri, &auth).await;
        assert_golden(pinned, &trace.recorded());
    }
    let latest = trace.get("/jellyfin/Items/Latest", &auth).await;
    assert_golden("library_pinned_jellyfin_latest.json", &trace.recorded());

    // The rig identifies no album and Mezzanine's tags hold no well-formed
    // MusicBrainz id, so it sends none.
    let mezzanine = named(&latest, "Name", "Mezzanine");
    assert_eq!(mezzanine["ProviderIds"], json!({}));

    let album_id = named(&latest, "Name", "Mezzanine")["Id"]
        .as_str()
        .expect("album id");
    let tracks = trace
        .get(
            &format!("/jellyfin/Users/{user}/Items?parentId={album_id}&includeItemTypes=Audio"),
            &auth,
        )
        .await;
    let track_id = tracks["Items"][0]["Id"]
        .as_str()
        .expect("track id")
        .to_owned();
    trace
        .get(&format!("/jellyfin/Items/{track_id}/PlaybackInfo"), &auth)
        .await;
    assert_golden(
        "library_pinned_jellyfin_playback_info.json",
        &trace.recorded(),
    );

    let created = trace
        .call(
            "POST",
            "/jellyfin/Playlists",
            &auth,
            Some(json!({ "Name": "Journey Mix", "Ids": [track_id] })),
        )
        .await;
    let playlist_id = created["Id"].as_str().expect("playlist id");
    rig.jellyfin_ids_caught_up().await;
    trace
        .get(&format!("/jellyfin/Playlists/{playlist_id}/Items"), &auth)
        .await;
    assert_golden(
        "library_pinned_jellyfin_playlist_items.json",
        &trace.recorded(),
    );

    // Nor does the rig identify an artist, so no artist sends an artist key.
    let artists = trace.get("/jellyfin/Artists", &auth).await;
    let radiohead = named(&artists["Items"], "Name", "Radiohead");
    assert_eq!(radiohead["ProviderIds"], json!({}));
    // As Jellyfin counts and times an artist: every album and song that
    // credits it, also one it only appears on (Artist One on Song A).
    assert_eq!(radiohead["ChildCount"], json!(3), "{radiohead}");
    let guest = named(&artists["Items"], "Name", "Artist One");
    assert_eq!(guest["ChildCount"], json!(2), "{guest}");
    assert!(guest["RunTimeTicks"].as_i64() > Some(0), "{guest}");
    rig.stop().await;
}

/// Player apps get only proven MusicBrainz ids. An album's come from the
/// files' tags until the app has matched it, then from the accepted match,
/// even where the tags say otherwise: Subsonic sends the release (the release
/// group when the match knows no release), Jellyfin both, and reading them
/// writes no identity. An artist row whose files name two MusicBrainz
/// artists for it, with no list pairing names and ids, is no single artist:
/// it gets no MusicBrainz id, on Subsonic or on a Jellyfin track.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn player_apps_send_only_proven_musicbrainz_ids() {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    const TAG_RELEASE: &str = "0da3b3e3-1111-4444-8888-aaaaaaaaaaaa";
    const TAG_GROUP: &str = "b1392450-e666-3926-a536-22c65f834433";
    const RELEASE: &str = "44444444-4444-4444-8444-444444444444";
    const GROUP: &str = "55555555-5555-4555-8555-555555555555";
    const FIRST: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    const SECOND: &str = "aaaaaaaa-0000-4000-8000-000000000002";
    let rig = CompatApp::start("compat-player-ids").await;

    // The composite artist: a copy tagged with two artist ids, scanned in.
    let music = rig.app.config.root_app_dir.join("music");
    let duet = music.join("Duo/Together/01.flac");
    std::fs::create_dir_all(duet.parent().expect("folder")).expect("folder made");
    std::fs::copy(music.join("Radiohead/OK Computer/01 Airbag.flac"), &duet).expect("copied");
    let one = |value: &str| vec![value.to_owned()];
    let both = vec![FIRST.to_owned(), SECOND.to_owned()];
    save_tags(
        &duet,
        &[
            TagEdit::verbatim(TagField::Album, one("Together")),
            TagEdit::verbatim(TagField::Artist, one("Jay-Z & Kanye West")),
            TagEdit::verbatim(TagField::AlbumArtist, one("Jay-Z & Kanye West")),
            TagEdit::verbatim(TagField::Artists, Vec::new()),
            TagEdit::verbatim(TagField::AlbumArtists, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzArtistId, both.clone()),
            TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, both),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
        ],
    )
    .expect("copy tagged");
    rig.app.scan_library().await;
    let (track, _, artist) = catalog_ids(&rig, "Duo/Together/01.flac");

    let answer = subsonic_ok(&rig, &format!("getArtist?id=ar-{artist}")).await;
    assert_eq!(
        answer["artist"]["musicBrainzId"],
        json!(""),
        "composite artist: {answer}"
    );
    rig.jellyfin_ids_caught_up().await;
    let token = rig.jellyfin_auth();
    let (status, item) = rig
        .app
        .call(
            "GET",
            &format!("/jellyfin/Items/{}", unkeyed_id("track", &track)),
            &[("X-Emby-Authorization", token.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "composite artist: {item}");
    assert_eq!(
        item["ProviderIds"].get("MusicBrainzArtist"),
        None,
        "composite artist: {item}"
    );

    // The album: its tags, then its accepted match, then a match with no
    // release.
    let (airbag, album, _) = catalog_ids(&rig, "Radiohead/OK Computer/01 Airbag.flac");
    let before = identity_rows(&rig);
    let (subsonic, jellyfin) = album_ids_sent(&rig, &album, &airbag).await;
    assert_eq!(subsonic, json!(TAG_RELEASE), "tags");
    assert_eq!(
        jellyfin,
        json!({"MusicBrainzAlbum": TAG_RELEASE, "MusicBrainzReleaseGroup": TAG_GROUP}),
        "tags"
    );
    assert_eq!(identity_rows(&rig), before, "reading wrote an identity");

    rig.app
        .seed(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at) \
             VALUES ('{album}', 'musicbrainz', '{GROUP}', '{RELEASE}', 'manual', 1) \
             ON CONFLICT (local_album_id, provider) DO UPDATE SET \
             release_group_mbid = excluded.release_group_mbid, \
             release_mbid = excluded.release_mbid, decision_source = 'manual'; \
             DELETE FROM library_album_match_state WHERE local_album_id = '{album}';"
        ))
        .await;
    let before = identity_rows(&rig);
    let (subsonic, jellyfin) = album_ids_sent(&rig, &album, &airbag).await;
    assert_eq!(subsonic, json!(RELEASE), "accepted match");
    assert_eq!(
        jellyfin,
        json!({"MusicBrainzAlbum": RELEASE, "MusicBrainzReleaseGroup": GROUP}),
        "accepted match"
    );
    assert_eq!(identity_rows(&rig), before, "reading wrote an identity");

    rig.app
        .seed_with(
            "UPDATE local_album_external_identities SET release_mbid = NULL \
             WHERE local_album_id = ?1",
            [album.as_str()],
        )
        .await;
    let (subsonic, jellyfin) = album_ids_sent(&rig, &album, &airbag).await;
    assert_eq!(subsonic, json!(GROUP), "match with no release");
    assert_eq!(
        jellyfin,
        json!({"MusicBrainzReleaseGroup": GROUP}),
        "match with no release"
    );
    rig.stop().await;
}

/// What Subsonic `getAlbum` sends as the album's `musicBrainzId`, and the
/// `ProviderIds` of the album a Jellyfin app reaches from its `track`.
async fn album_ids_sent(rig: &CompatApp, album: &str, track: &str) -> (Value, Value) {
    let subsonic = subsonic_ok(rig, &format!("getAlbum?id=al-{album}")).await;
    rig.jellyfin_ids_caught_up().await;
    let token = rig.jellyfin_auth();
    let auth = [("X-Emby-Authorization", token.as_str())];
    let (status, item) = rig
        .app
        .call_through_busy(
            "GET",
            &format!("/jellyfin/Items/{}", unkeyed_id("track", track)),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{item}");
    let album_id = item["AlbumId"].as_str().expect("AlbumId");
    let (status, album) = rig
        .app
        .call_through_busy("GET", &format!("/jellyfin/Items/{album_id}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{album}");
    (
        subsonic["album"]["musicBrainzId"].clone(),
        album["ProviderIds"].clone(),
    )
}

/// Every row of the external identity tables, in a fixed order.
fn identity_rows(rig: &CompatApp) -> Vec<String> {
    let db = rig.app.db();
    let mut rows = Vec::new();
    for sql in [
        "SELECT local_album_id || ' ' || release_group_mbid || ' ' || \
         COALESCE(release_mbid, '-') || ' ' || row_revision \
         FROM local_album_external_identities ORDER BY 1",
        "SELECT local_artist_id || ' ' || provider_artist_id || ' ' || row_revision \
         FROM local_artist_external_identities ORDER BY 1",
        "SELECT local_track_id || ' ' || COALESCE(recording_mbid, '-') || ' ' || \
         COALESCE(release_mbid, '-') FROM local_track_external_identities ORDER BY 1",
    ] {
        let mut statement = db.prepare(sql).expect("identity read");
        let read = statement
            .query_map([], |row| row.get::<_, String>(0))
            .expect("identity rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("identity row");
        rows.extend(read);
    }
    rows
}

fn header_str(map: &HeaderMap, name: &str) -> String {
    map.get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned()
}

/// A song's path, on Subsonic and on a Jellyfin track fetched by id, is
/// where its file sits under its own library folder, and says nothing of
/// where on the host that folder is. A second folder is added so a path
/// that carried its folder would show.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn song_paths_never_carry_the_host_path() {
    let rig = CompatApp::start("compat-song-path").await;
    let auth = rig.subsonic_auth("path-check");
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let extra = "Second Folder/Extra/01 Extra.flac";
    let second = rig.app.config.root_app_dir.join("second");
    let planted = second.join(extra);
    std::fs::create_dir_all(planted.parent().expect("album folder")).expect("mkdir");
    std::fs::copy(
        manifest.join("tests/fixtures/library/management_full.flac"),
        &planted,
    )
    .expect("fixture copies");
    rig.app.add_library_folder("second", &second).await;

    let layout: Value = serde_json::from_slice(
        &std::fs::read(manifest.join("tests/reference/compat/library.json")).expect("layout"),
    )
    .expect("layout parses");
    let mut expected: Vec<String> = layout["tracks"]
        .as_array()
        .expect("tracks")
        .iter()
        .map(|track| track["path"].as_str().expect("planted path").to_owned())
        .collect();
    expected.push(extra.to_owned());
    expected.sort();

    let (status, all) = rig
        .app
        .call(
            "GET",
            &rest("search3?query=&songCount=500", &auth),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    let mut paths = Vec::new();
    for found in all["subsonic-response"]["searchResult3"]["song"]
        .as_array()
        .expect("songs")
    {
        let id = found["id"].as_str().expect("song id");
        let (status, song) = rig
            .app
            .call("GET", &rest(&format!("getSong?id={id}"), &auth), &[], None)
            .await;
        assert_eq!(status, StatusCode::OK, "{song}");
        let path = song["subsonic-response"]["song"]["path"]
            .as_str()
            .unwrap_or_else(|| panic!("no path on {song}"))
            .to_owned();
        assert_eq!(found["path"], json!(path), "search and getSong agree");
        paths.push(path);
    }
    paths.sort();
    assert_eq!(paths, expected);
    let host = rig.app.config.root_app_dir.to_string_lossy().into_owned();
    for path in &paths {
        assert!(!path.starts_with('/'), "{path} is absolute");
        assert!(!path.contains(&host), "{path} carries the host path");
    }

    // Jellyfin sends the same path on a track fetched by id, and an empty
    // one on the library view, an album and an artist.
    let jellyfin = rig.jellyfin_auth();
    let auth = [("X-Emby-Authorization", jellyfin.as_str())];
    let (status, views) = rig
        .app
        .call("GET", "/jellyfin/UserViews", &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{views}");
    assert_eq!(views["Items"][0]["Path"], json!(""), "{views}");
    let (status, tracks) = rig
        .app
        .call(
            "GET",
            "/jellyfin/Items?includeItemTypes=Audio&Recursive=true",
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{tracks}");
    let first = &tracks["Items"][0];
    let mut jellyfin_paths = Vec::new();
    for track in tracks["Items"].as_array().expect("tracks") {
        let id = track["Id"].as_str().expect("track id");
        let (status, item) = rig
            .app
            .call("GET", &format!("/jellyfin/Items/{id}"), &auth, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{item}");
        jellyfin_paths.push(item["Path"].as_str().expect("track path").to_owned());
    }
    jellyfin_paths.sort();
    assert_eq!(jellyfin_paths, expected);
    for id in [&first["AlbumId"], &first["AlbumArtists"][0]["Id"]] {
        let id = id.as_str().expect("album or artist id");
        let (status, item) = rig
            .app
            .call("GET", &format!("/jellyfin/Items/{id}"), &auth, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{item}");
        assert_eq!(item["Path"], json!(""), "{item}");
    }
    rig.stop().await;
}

/// Identity, Range and HEAD semantics on the scanned files, identical on
/// the native, Subsonic and Jellyfin stream routes: the same status,
/// Content-Range, Content-Length, Accept-Ranges and bytes for every range,
/// and HEAD answers exactly what GET would, minus the body. Only a 416's
/// body is each protocol's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streaming_ranges_and_head_on_every_stream_route() {
    let rig = CompatApp::start("compat-ranges").await;
    let app = &rig.app;
    let auth = rig.subsonic_auth("matrix");
    let key = format!("api_key={}", rig.secret);
    let session = player_web_session(&rig).await;
    // Every route asks for a compressed answer, and a stream must not get one.
    let native = [
        ("authorization", session.as_str()),
        ("accept-encoding", "gzip, br"),
    ];
    let gzip = [("accept-encoding", "gzip, br")];

    let (_, items) = app
        .call(
            "GET",
            &format!("/jellyfin/Items?includeItemTypes=Audio&Recursive=true&{key}"),
            &[],
            None,
        )
        .await;
    let mut flac = String::new();
    let mut cases = Vec::new();
    for (title, file, content_type) in [
        ("One", "one", "audio/mpeg"),
        ("Airbag", "airbag", "audio/flac"),
    ] {
        let (_, found) = app
            .call(
                "GET",
                &rest(&format!("search3?query={title}&songCount=5"), &auth),
                &[],
                None,
            )
            .await;
        let song = named(
            &found["subsonic-response"]["searchResult3"]["song"],
            "title",
            title,
        )["id"]
            .as_str()
            .expect("song id")
            .to_owned();
        let local = song.strip_prefix("tr-").expect("a track id").to_owned();
        let item = named(&items["Items"], "Name", title)["Id"]
            .as_str()
            .expect("track id")
            .to_owned();
        if title == "Airbag" {
            flac = item.clone();
        }
        cases.push((
            [
                (
                    "native",
                    format!("/api/v3/stream/local/{local}"),
                    &native[..],
                ),
                (
                    "subsonic",
                    format!("/subsonic/rest/stream?id={song}&{auth}"),
                    &gzip[..],
                ),
                (
                    "jellyfin",
                    format!("/jellyfin/Audio/{item}/stream?{key}"),
                    &gzip[..],
                ),
            ],
            rig.file(file),
            content_type,
        ));
    }

    for (routes, file, content_type) in &cases {
        let total = file.len() as u64;
        for (route, url, headers) in routes {
            let (status, got, bytes) = app.raw("GET", url, headers, None).await;
            let case = format!("{route} {content_type}");
            assert_eq!(status, StatusCode::OK, "{case}");
            assert_eq!(header_str(&got, "content-type"), *content_type, "{case}");
            assert_eq!(header_str(&got, "accept-ranges"), "bytes", "{case}");
            assert_eq!(
                header_str(&got, "content-length"),
                total.to_string(),
                "{case}"
            );
            assert!(got.get("content-encoding").is_none(), "{case}");
            assert_eq!(&bytes, file, "{case}");
            let (status, got, bytes) = app.raw("HEAD", url, headers, None).await;
            assert_eq!(status, StatusCode::OK, "HEAD {case}");
            assert_eq!(
                header_str(&got, "content-length"),
                total.to_string(),
                "HEAD {case}"
            );
            assert!(bytes.is_empty(), "HEAD {case}");
        }

        let last = total - 1;
        let unsatisfiable = format!("bytes */{total}");
        let past_end = format!("bytes={total}-");
        let ranges: [(&str, u16, String, std::ops::Range<u64>); 9] = [
            ("bytes=10-19", 206, format!("bytes 10-19/{total}"), 10..20),
            ("bytes=0-1 ", 206, format!("bytes 0-1/{total}"), 0..2),
            (
                "bytes=-4",
                206,
                format!("bytes {}-{last}/{total}", total - 4),
                total - 4..total,
            ),
            (
                "bytes=90-",
                206,
                format!("bytes 90-{last}/{total}"),
                90..total,
            ),
            (&past_end, 416, unsatisfiable.clone(), 0..0),
            ("bytes=0-0,2-3", 416, unsatisfiable.clone(), 0..0),
            ("bytes=-0", 416, unsatisfiable.clone(), 0..0),
            ("bytes=abc", 416, unsatisfiable.clone(), 0..0),
            ("items=0-1", 416, unsatisfiable.clone(), 0..0),
        ];
        for method in ["GET", "HEAD"] {
            for (range, want, content_range, span) in &ranges {
                let mut answers = Vec::new();
                for (route, url, headers) in routes {
                    let mut headers = headers.to_vec();
                    headers.push(("Range", range));
                    let (status, got, bytes) = app.raw(method, url, &headers, None).await;
                    let case = format!("{method} {route} {content_type} {range:?}");
                    assert_eq!(status.as_u16(), *want, "{case}");
                    assert_eq!(header_str(&got, "content-range"), *content_range, "{case}");
                    if *want == 416 {
                        // Each protocol answers its own error body.
                        if method == "GET" && *route == "native" {
                            let error: Value = serde_json::from_slice(&bytes).expect("envelope");
                            assert_eq!(error["error"]["code"], json!("RANGE_NOT_SATISFIABLE"));
                        } else {
                            assert!(bytes.is_empty(), "{case}");
                        }
                        continue;
                    }
                    let len = span.end - span.start;
                    assert_eq!(
                        header_str(&got, "content-length"),
                        len.to_string(),
                        "{case}"
                    );
                    assert_eq!(header_str(&got, "accept-ranges"), "bytes", "{case}");
                    if method == "GET" {
                        assert_eq!(
                            bytes,
                            file[span.start as usize..span.end as usize],
                            "{case}"
                        );
                    } else {
                        assert!(bytes.is_empty(), "{case}");
                    }
                    answers.push((
                        status,
                        header_str(&got, "content-range"),
                        header_str(&got, "content-length"),
                        header_str(&got, "accept-ranges"),
                        bytes,
                    ));
                }
                assert!(
                    answers.windows(2).all(|pair| pair[0] == pair[1]),
                    "{method} {content_type} {range:?}: the routes differ"
                );
            }
        }
    }
    let airbag = cases[1].1.clone();

    // An unknown Subsonic id is the envelope with code 70 over 200;
    // Jellyfin's unknown ids are plain 404s.
    let missing = format!("/subsonic/rest/stream?id=tr-nope&{auth}");
    let (status, headers, bytes) = app.raw("GET", &missing, &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_str(&headers, "content-type"), "application/json");
    assert!(String::from_utf8_lossy(&bytes).contains("\"code\":70"));
    let (status, _, _) = app
        .raw(
            "GET",
            &format!("/jellyfin/Audio/nope/stream?{key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // No credentials, no audio.
    let (status, _, bytes) = app
        .raw("GET", &format!("/jellyfin/Audio/{flac}/stream"), &[], None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(bytes.is_empty());
    let (status, headers, _) = app.raw("GET", &cases[1].0[0].1, &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(header_str(&headers, "www-authenticate").starts_with("Bearer"));

    // The container suffix is cosmetic and `universal` serves the same bytes.
    for tail in ["stream.mp3", "universal"] {
        let uri = format!("/jellyfin/Audio/{flac}/{tail}?{key}");
        let (status, _, bytes) = app.raw("GET", &uri, &[], None).await;
        assert_eq!(status, StatusCode::OK, "{tail}");
        assert_eq!(bytes, airbag, "{tail}");
    }
    rig.stop().await;
}

/// One track's ids on each route, and the bitrate the scan read.
async fn stream_ids(
    rig: &CompatApp,
    auth: &str,
    items: &Value,
    title: &str,
) -> (String, String, String, i64) {
    let (_, found) = rig
        .app
        .call_through_busy(
            "GET",
            &rest(&format!("search3?query={title}&songCount=5"), auth),
            &[],
            None,
        )
        .await;
    let song = named(
        &found["subsonic-response"]["searchResult3"]["song"],
        "title",
        title,
    );
    let id = song["id"].as_str().expect("song id").to_owned();
    let bitrate = song["bitRate"].as_i64().expect("song bitrate");
    let local = id.strip_prefix("tr-").expect("a track id").to_owned();
    let item = named(&items["Items"], "Name", title)["Id"]
        .as_str()
        .expect("track id")
        .to_owned();
    (local, id, item, bitrate)
}

/// The one transcode decision on the native, Subsonic and Jellyfin stream
/// routes, from the track's own facts: a ceiling under the source bitrate
/// transcodes the same codec, a codec change transcodes, the original
/// stays direct whatever the ceiling, and HEAD of a transcode answers its
/// headers without starting ffmpeg. Every route answers the same status
/// and headers, and PlaybackInfo's transcoding address keeps the ceiling.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transcodes_alike_on_every_stream_route() {
    let rig = CompatApp::transcoding("compat-transcodes").await;
    let app = &rig.app;
    let auth = rig.subsonic_auth("matrix");
    let key = format!("api_key={}", rig.secret);
    let session = player_web_session(&rig).await;
    let bearer = [("authorization", session.as_str())];
    let (_, items) = app
        .call(
            "GET",
            &format!("/jellyfin/Items?includeItemTypes=Audio&Recursive=true&{key}"),
            &[],
            None,
        )
        .await;
    let (mp3, mp3_song, mp3_item, mp3_kbps) = stream_ids(&rig, &auth, &items, "One").await;
    let (flac, flac_song, flac_item, _) = stream_ids(&rig, &auth, &items, "Airbag").await;
    let ceiling = mp3_kbps / 2;
    let routes = |local: &str, native: &str, song: &str, subsonic: &str, item: &str, jf: &str| {
        [
            (
                "native",
                format!("/api/v3/stream/local/{local}?{native}"),
                &bearer[..],
            ),
            (
                "subsonic",
                format!("/subsonic/rest/stream?id={song}&{subsonic}&{auth}"),
                &[][..],
            ),
            (
                "jellyfin",
                format!("/jellyfin/Audio/{item}/stream?{jf}&{key}"),
                &[][..],
            ),
        ]
    };
    let under_ceiling = routes(
        &mp3,
        &format!("max_bitrate={ceiling}"),
        &mp3_song,
        &format!("maxBitRate={ceiling}"),
        &mp3_item,
        &format!("audioBitRate={}", ceiling * 1000),
    );
    let codec_change = routes(
        &flac,
        "format=mp3",
        &flac_song,
        "format=mp3",
        &flac_item,
        "audioCodec=mp3",
    );
    let original = routes(
        &flac,
        "format=raw&max_bitrate=64",
        &flac_song,
        "format=raw&maxBitRate=64",
        &flac_item,
        "static=true&audioBitRate=64000",
    );
    let out_kbps = ceiling.clamp(64, 320);
    let airbag = rig.file("airbag");
    let cases = [
        (
            "ceiling under the source",
            "GET",
            &under_ceiling,
            Some(format!("ffmpeg stand-in: mp3 {out_kbps}k\n").into_bytes()),
        ),
        (
            "codec change",
            "GET",
            &codec_change,
            Some(b"ffmpeg stand-in: mp3 192k\n".to_vec()),
        ),
        (
            "HEAD of a transcode",
            "HEAD",
            &codec_change,
            Some(Vec::new()),
        ),
        ("original", "GET", &original, None),
    ];
    for (case, method, routes, transcoded) in cases {
        let runs = rig.ffmpeg_runs("airbag").len();
        let mut answers = Vec::new();
        for (route, url, headers) in routes {
            // A busy answer streamed nothing, so asking again is safe.
            let (status, got, bytes) =
                crate::common::through_busy(|| app.raw(method, url, headers, None)).await;
            let label = format!("{case}: {route}");
            assert_eq!(status, StatusCode::OK, "{label}");
            assert!(got.get("content-encoding").is_none(), "{label}");
            match &transcoded {
                Some(body) => {
                    assert_eq!(header_str(&got, "content-type"), "audio/mpeg", "{label}");
                    assert_eq!(header_str(&got, "accept-ranges"), "none", "{label}");
                    assert_eq!(header_str(&got, "cache-control"), "no-store", "{label}");
                    assert_eq!(&bytes, body, "{label}");
                }
                None => {
                    assert_eq!(header_str(&got, "content-type"), "audio/flac", "{label}");
                    assert_eq!(header_str(&got, "accept-ranges"), "bytes", "{label}");
                    assert_eq!(bytes, airbag, "{label}");
                }
            }
            answers.push((
                header_str(&got, "content-type"),
                header_str(&got, "content-length"),
                header_str(&got, "accept-ranges"),
                header_str(&got, "cache-control"),
                bytes,
            ));
        }
        assert!(
            answers.windows(2).all(|pair| pair[0] == pair[1]),
            "{case}: the routes differ: {answers:?}"
        );
        if method == "HEAD" {
            assert_eq!(rig.ffmpeg_runs("airbag").len(), runs, "{case}: no ffmpeg");
        }
    }

    // PlaybackInfo's transcoding address carries the ceiling its decision
    // used, so a client that follows the address alone (as Jellify plays
    // the server address plus this) gets the transcode at that bitrate.
    let (status, info) = app
        .call(
            "GET",
            &format!(
                "/jellyfin/Items/{mp3_item}/PlaybackInfo?maxStreamingBitrate={}&{key}",
                ceiling * 1000
            ),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{info}");
    let address = info["MediaSources"][0]["TranscodingUrl"]
        .as_str()
        .expect("transcoding url");
    let (status, _, bytes) = app
        .raw("GET", &format!("/jellyfin{address}"), &[], None)
        .await;
    assert_eq!(status, StatusCode::OK, "transcoding address");
    assert_eq!(
        bytes,
        format!("ffmpeg stand-in: mp3 {}k\n", ceiling.clamp(64, 320)).into_bytes(),
        "transcoding address"
    );
    rig.stop().await;
}

/// Media paths skip the token buckets but not the auth-failure lockout, so
/// guessing passwords over `stream` still trips the backoff.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn media_path_auth_lockout_blocks_brute_force() {
    let rig = CompatApp::start("compat-lockout").await;
    let app = &rig.app;
    let auth = rig.subsonic_auth("probe");
    let (_, found) = app
        .call(
            "GET",
            &rest("search3?query=One&songCount=5", &auth),
            &[],
            None,
        )
        .await;
    let song = found["subsonic-response"]["searchResult3"]["song"][0]["id"]
        .as_str()
        .expect("song id")
        .to_owned();
    for guess in 0..5 {
        let guess = format!(
            "/subsonic/rest/stream?id={song}&u={PLAYER}&p=guess-{guess}&v=1.16.1&c=probe&f=json"
        );
        app.raw("GET", &guess, &[], None).await;
    }
    let url = rest(&format!("stream?id={song}"), &auth);
    let (status, headers, bytes) = app.raw("GET", &url, &[], None).await;
    assert_eq!(status, StatusCode::OK, "Subsonic rejects stay HTTP 200");
    assert!(!header_str(&headers, "retry-after").is_empty());
    let reject: Value = serde_json::from_slice(&bytes).expect("reject json");
    assert_eq!(reject["subsonic-response"]["error"]["code"], json!(0));
    rig.stop().await;
}

/// A Subsonic app still sending a revoked app password as `p` or `apiKey`,
/// or repeating one wrong password, is refused without locking out its
/// address. The revoked password goes under a new username each time, so
/// only its being revoked keeps it from counting.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_subsonic_app_does_not_lock_out_its_address() {
    let rig = CompatApp::start("compat-stale-lockout").await;
    let app = &rig.app;
    let dave = app.login_user("dave").await;
    let dave = [("authorization", dave.authorization.as_str())];
    let (status, created) = app
        .call_through_busy(
            "POST",
            "/api/v3/me/app-passwords",
            &dave,
            Some(json!({"name": "Old phone"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["id"].as_str().expect("id");
    let revoked = created["secret"].as_str().expect("secret");
    let uri = format!("/api/v3/me/app-passwords/{id}");
    let revoke = crate::common::through_busy(|| app.raw("DELETE", &uri, &dave, None)).await;
    assert_eq!(revoke.0, StatusCode::NO_CONTENT);

    let ping = "/subsonic/rest/ping?v=1.16.1&c=stale&f=json";
    for n in 0..10 {
        for refused in [
            format!("{ping}&u=dave{n}&p={revoked}"),
            format!("{ping}&apiKey={revoked}"),
            format!("{ping}&u={PLAYER}&p=mistyped"),
        ] {
            let (status, body) = app.call("GET", &refused, &[], None).await;
            assert_eq!(status, StatusCode::OK);
            assert_ne!(body["subsonic-response"]["error"]["code"], json!(0));
        }
    }
    let (_, body) = app
        .call("GET", &rest("ping", &rig.subsonic_auth("probe")), &[], None)
        .await;
    assert_eq!(body["subsonic-response"]["status"], json!("ok"), "{body}");
    rig.stop().await;
}

/// A device repeating one refused credential no longer locks out its
/// address, so the repeats take a bucket of the address's own: past its
/// burst they are told to wait before the credential is checked again. A
/// good credential from the same address is not held up. Both protocols.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_refused_credential_is_slowed_not_locked_out() {
    let rig = CompatApp::start("compat-repeat-bucket").await;
    let app = &rig.app;
    let ping = format!("/subsonic/rest/ping?u={PLAYER}&p=mistyped&v=1.16.1&c=stale&f=json");
    let mut slowed = false;
    for _ in 0..100 {
        let (status, headers, bytes) = app.raw("GET", &ping, &[], None).await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_slice(&bytes).expect("json answer");
        let code = body["subsonic-response"]["error"]["code"].clone();
        if code == json!(0) {
            assert!(!header_str(&headers, "retry-after").is_empty(), "{body}");
            slowed = true;
            break;
        }
        assert_eq!(code, json!(40), "{body}");
    }
    assert!(slowed, "the repeated password was never slowed");
    let (_, body) = app
        .call("GET", &rest("ping", &rig.subsonic_auth("probe")), &[], None)
        .await;
    assert_eq!(body["subsonic-response"]["status"], json!("ok"), "{body}");

    let stale = [("X-Emby-Token", "0123456789abcdef0123456789abcdef")];
    let mut slowed = false;
    for _ in 0..100 {
        let (status, headers, _) = app.raw("GET", "/jellyfin/Users/Me", &stale, None).await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            assert!(!header_str(&headers, "retry-after").is_empty());
            slowed = true;
            break;
        }
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert!(slowed, "the repeated token was never slowed");
    let auth = rig.jellyfin_auth();
    let (status, _) = app
        .call(
            "GET",
            "/jellyfin/Users/Me",
            &[("X-Emby-Authorization", auth.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    rig.stop().await;
}

/// `(name, id)` of each playlist a user's Subsonic app lists, by name.
async fn subsonic_playlists(rig: &CompatApp, auth: &str) -> Vec<(String, String)> {
    let (status, body) = rig
        .app
        .call_through_busy("GET", &rest("getPlaylists", auth), &[], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    listed(
        &body["subsonic-response"]["playlists"]["playlist"],
        "name",
        "id",
    )
}

/// The `subsonic-response` envelope of one Subsonic call.
async fn subsonic_body(rig: &CompatApp, call: &str, auth: &str) -> Value {
    let (status, body) = rig
        .app
        .call_through_busy("GET", &rest(call, auth), &[], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["subsonic-response"].clone()
}

/// `(name, id)` of each playlist a user's Jellyfin app lists, by name.
async fn jellyfin_playlists(rig: &CompatApp, auth: &str) -> Vec<(String, String)> {
    let (status, body) = rig
        .app
        .call_through_busy(
            "GET",
            "/jellyfin/Items?IncludeItemTypes=Playlist",
            &[("authorization", auth)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    listed(&body["Items"], "Name", "Id")
}

fn listed(items: &Value, name: &str, id: &str) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = items
        .as_array()
        .expect("a playlist list")
        .iter()
        .map(|item| {
            (
                item[name].as_str().expect("name").to_owned(),
                item[id].as_str().expect("id").to_owned(),
            )
        })
        .collect();
    rows.sort();
    rows
}

fn names(rows: &[(String, String)]) -> Vec<&str> {
    rows.iter().map(|(name, _)| name.as_str()).collect()
}

fn id_named<'a>(rows: &'a [(String, String)], name: &str) -> &'a str {
    &rows
        .iter()
        .find(|(listed, _)| listed == name)
        .expect("listed by its owner")
        .1
}

/// Whether a Subsonic and a Jellyfin app can each open a playlist by id.
async fn opens_by_id(
    rig: &CompatApp,
    (subsonic, subsonic_id): (&str, &str),
    (jellyfin, jellyfin_id): (&str, &str),
) -> (bool, bool) {
    let (_, read) = rig
        .app
        .call_through_busy(
            "GET",
            &rest(&format!("getPlaylist?id={subsonic_id}"), subsonic),
            &[],
            None,
        )
        .await;
    let (status, _) = rig
        .app
        .call_through_busy(
            "GET",
            &format!("/jellyfin/Items/{jellyfin_id}"),
            &[("authorization", jellyfin)],
            None,
        )
        .await;
    (
        read["subsonic-response"]["status"] == "ok",
        status == StatusCode::OK,
    )
}

/// The content type a Subsonic app gets for a playlist's cover.
async fn cover_type(rig: &CompatApp, id: &str, auth: &str) -> String {
    let uri = rest(&format!("getCoverArt?id={id}"), auth);
    let (status, headers, _) =
        crate::common::through_busy(|| rig.app.raw("GET", &uri, &[], None)).await;
    assert_eq!(status, StatusCode::OK);
    header_str(&headers, "content-type")
}

/// Apps list their own user's playlists and those shared with them. A
/// switch on Profile adds other people's public ones to the lists. A
/// public playlist opens by id, cover included, with the switch on or off,
/// and a private one not shared with the user never does. An editor
/// changes a shared playlist's songs from an app, and nothing else, and
/// the answer names the playlist's owner only by a name they chose.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apps_list_other_peoples_public_playlists_only_on_request() {
    let (rig, [_, _, song]) = covered_album("compat-public-playlists").await;
    let app = &rig.app;

    let ada = app.login_user("ada").await;
    let bob = app.login_user("bob").await;
    let ada_headers = [("authorization", ada.authorization.as_str())];
    let bob_headers = [("authorization", bob.authorization.as_str())];
    let subsonic = |name: &str, secret: &str| format!("u={name}&p={secret}&v=1.16.1&c=two&f=json");
    let jellyfin = |secret: &str| format!("MediaBrowser Client=\"Two\", Token=\"{secret}\"");
    let ada_secret = rig.app_password(&ada.authorization).await;
    let bob_secret = rig.app_password(&bob.authorization).await;
    let ada_subsonic = subsonic("ada", &ada_secret);
    let bob_subsonic = subsonic("bob", &bob_secret);
    let ada_jellyfin = jellyfin(&ada_secret);
    let bob_jellyfin = jellyfin(&bob_secret);

    // Each holds a song whose album has a cover, so a cover made from it
    // differs from the placeholder an unreadable playlist answers.
    for (name, public) in [("AdaPublic", true), ("AdaPrivate", false)] {
        let (status, made) = app
            .call_through_busy(
                "GET",
                &rest(
                    &format!("createPlaylist?name={name}&songId={song}"),
                    &ada_subsonic,
                ),
                &[],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{made}");
        let id = made["subsonic-response"]["playlist"]["id"]
            .as_str()
            .expect("playlist id");
        let (status, body) = app
            .call_through_busy(
                "GET",
                &rest(
                    &format!("updatePlaylist?playlistId={id}&public={public}"),
                    &ada_subsonic,
                ),
                &[],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, made) = app
        .call_through_busy(
            "POST",
            "/api/v3/playlists",
            &bob_headers,
            Some(json!({"name": "BobOwn"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    rig.jellyfin_ids_caught_up().await;

    let ada_sub = subsonic_playlists(&rig, &ada_subsonic).await;
    let ada_jf = jellyfin_playlists(&rig, &ada_jellyfin).await;
    assert_eq!(names(&ada_sub), ["AdaPrivate", "AdaPublic"]);
    assert_eq!(names(&ada_jf), ["AdaPrivate", "AdaPublic"]);

    // Both states of the switch read the same by id.
    let check_by_id = async |state: &str| {
        for (name, opens) in [("AdaPublic", true), ("AdaPrivate", false)] {
            assert_eq!(
                opens_by_id(
                    &rig,
                    (&bob_subsonic, id_named(&ada_sub, name)),
                    (&bob_jellyfin, id_named(&ada_jf, name)),
                )
                .await,
                (opens, opens),
                "{name} by id, switch {state}"
            );
        }
        // A made cover is the same on every ask, so a read that failed on a
        // loaded host (it answers the placeholder) is asked again.
        let public_id = id_named(&ada_sub, "AdaPublic");
        app.until("the public playlist's cover is made for bob", || async {
            (cover_type(&rig, public_id, &bob_subsonic).await != "image/webp").then_some(())
        })
        .await;
        assert_eq!(
            cover_type(&rig, id_named(&ada_sub, "AdaPrivate"), &bob_subsonic).await,
            "image/webp",
            "a private playlist's cover stays the placeholder, switch {state}"
        );
    };

    // Off for an account that never saved it.
    let (status, mine) = app
        .call_through_busy("GET", "/api/v3/me/connect-apps", &bob_headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    assert_eq!(
        mine,
        json!({"include_public_playlists": false, "include_smart_playlists": true})
    );
    assert_eq!(
        names(&subsonic_playlists(&rig, &bob_subsonic).await),
        ["BobOwn"]
    );
    assert_eq!(
        names(&jellyfin_playlists(&rig, &bob_jellyfin).await),
        ["BobOwn"]
    );
    check_by_id("off").await;

    // On: the public one joins bob's lists, and nobody else's list changes.
    let (status, saved) = app
        .call_through_busy(
            "PUT",
            "/api/v3/me/connect-apps",
            &bob_headers,
            Some(json!({"include_public_playlists": true, "include_smart_playlists": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        saved,
        json!({"include_public_playlists": true, "include_smart_playlists": true})
    );
    assert_eq!(
        names(&subsonic_playlists(&rig, &bob_subsonic).await),
        ["AdaPublic", "BobOwn"]
    );
    assert_eq!(
        names(&jellyfin_playlists(&rig, &bob_jellyfin).await),
        ["AdaPublic", "BobOwn"]
    );
    check_by_id("on").await;
    let (_, ada_mine) = app
        .call_through_busy("GET", "/api/v3/me/connect-apps", &ada_headers, None)
        .await;
    assert_eq!(
        ada_mine,
        json!({"include_public_playlists": false, "include_smart_playlists": true})
    );
    assert_eq!(
        names(&subsonic_playlists(&rig, &ada_subsonic).await),
        ["AdaPrivate", "AdaPublic"]
    );

    // Shared with bob: his lists hold it whatever the switch says.
    let (status, saved) = app
        .call_through_busy(
            "PUT",
            "/api/v3/me/connect-apps",
            &bob_headers,
            Some(json!({"include_public_playlists": false, "include_smart_playlists": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, listed) = app
        .call_through_busy("GET", "/api/v3/playlists", &ada_headers, None)
        .await;
    let private = listed["playlists"]
        .as_array()
        .expect("playlists")
        .iter()
        .find(|row| row["name"] == "AdaPrivate")
        .and_then(|row| row["id"].as_str())
        .expect("ada's private playlist")
        .to_owned();
    // Bob names himself under Profile, so the Share dialog lists him.
    let (status, named) = app
        .call_through_busy(
            "PATCH",
            "/api/v3/me",
            &bob_headers,
            Some(json!({"display_name": "Bob"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{named}");
    let (status, shared) = app
        .call_through_busy(
            "PUT",
            &format!("/api/v3/playlists/{private}/members"),
            &ada_headers,
            Some(json!({"user_ids": [bob.user_id]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{shared}");
    rig.jellyfin_ids_caught_up().await;
    assert_eq!(
        names(&subsonic_playlists(&rig, &bob_subsonic).await),
        ["AdaPrivate", "BobOwn"]
    );
    assert_eq!(
        names(&jellyfin_playlists(&rig, &bob_jellyfin).await),
        ["AdaPrivate", "BobOwn"]
    );

    // Let edit, bob adds a song from his app, which sends the name back as
    // it is; renaming it stays ada's.
    let (status, shared) = app
        .call_through_busy(
            "PUT",
            &format!("/api/v3/playlists/{private}/members"),
            &ada_headers,
            Some(json!({"user_ids": [bob.user_id], "editor_ids": [bob.user_id]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{shared}");
    let bob_sub = subsonic_playlists(&rig, &bob_subsonic).await;
    let shared_id = id_named(&bob_sub, "AdaPrivate");
    let bob_call = async |query: String| {
        let (status, body) = app
            .call_through_busy("GET", &rest(&query, &bob_subsonic), &[], None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["subsonic-response"].clone()
    };
    let read = bob_call(format!("getPlaylist?id={shared_id}")).await;
    assert_eq!(read["playlist"]["readonly"], false, "{read}");
    let added = bob_call(format!(
        "updatePlaylist?playlistId={shared_id}&name=AdaPrivate&songIdToAdd={song}"
    ))
    .await;
    assert_eq!(added["status"], "ok", "{added}");
    let read = bob_call(format!("getPlaylist?id={shared_id}")).await;
    assert_eq!(read["playlist"]["songCount"], 2, "{read}");
    let renamed = bob_call(format!("updatePlaylist?playlistId={shared_id}&name=Taken")).await;
    assert_eq!(renamed["status"], "failed", "{renamed}");
    // Saving its songs whole from bob's app names the owner as the read does.
    let saved = bob_call(format!(
        "createPlaylist?playlistId={shared_id}&songId={song}"
    ))
    .await;
    assert_eq!(saved["status"], "ok", "{saved}");
    assert_eq!(
        saved["playlist"]["owner"], read["playlist"]["owner"],
        "{saved}"
    );
    // A song saved from an app is stored under the web player's source
    // name, so it plays on the web too (#763).
    let (status, detail) = app
        .call_through_busy(
            "GET",
            &format!("/api/v3/playlists/{private}"),
            &ada_headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["tracks"][0]["source_type"], "local", "{detail}");
    assert_eq!(
        detail["tracks"][0]["available_sources"],
        json!(["local"]),
        "{detail}"
    );
    assert_eq!(
        names(&subsonic_playlists(&rig, &ada_subsonic).await),
        ["AdaPrivate", "AdaPublic"]
    );

    // Bob's saved smart playlists: shaped by seeded rules, complement, the
    // legacy rating batch, a saved limit and a limited random order. Three
    // tracks match `rating at_least 4`, with a fractional duration so
    // duration always sums rounded per-track seconds.
    app.seed(
        "UPDATE local_tracks SET duration_seconds = 180.7
         WHERE relative_path IN (
             'Radiohead/OK Computer/01 Airbag.flac',
             'U2/Achtung Baby/03 One.mp3',
             'Covered/Sleeve/01 Sleeve.flac'
         )"
        .to_owned(),
    )
    .await;
    app.seed_with(
        "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at)
         SELECT ?1, 'track', id, 5, 1 FROM local_tracks
         WHERE relative_path IN (
             'Radiohead/OK Computer/01 Airbag.flac',
             'U2/Achtung Baby/03 One.mp3',
             'Covered/Sleeve/01 Sleeve.flac'
         )",
        [&bob.user_id],
    )
    .await;
    let rating_rule = json!({
        "match": "all",
        "rules": [{"field": "rating", "op": "at_least", "value": 4}]
    });
    let not_rock_rule = json!({
        "match": "all",
        "rules": [{"field": "genre", "op": "is_not", "value": "Rock"}]
    });
    let smart_bodies = [
        (
            "BobSeed",
            json!({
                "name": "BobSeed", "rule_group": rating_rule.clone(),
                "sort": "title", "order": "desc", "limit": null
            }),
        ),
        (
            "BobLegacy",
            json!({
                "name": "BobLegacy", "rule_group": rating_rule.clone(),
                "sort": "title", "order": "asc", "limit": null
            }),
        ),
        (
            "BobNotRock",
            json!({
                "name": "BobNotRock", "rule_group": not_rock_rule.clone(),
                "sort": "title", "order": "asc", "limit": null
            }),
        ),
        (
            "BobLimit",
            json!({
                "name": "BobLimit", "rule_group": rating_rule.clone(),
                "sort": "title", "order": "asc", "limit": 2
            }),
        ),
        (
            "BobRandom",
            json!({
                "name": "BobRandom", "rule_group": rating_rule.clone(),
                "sort": "random", "order": "asc", "limit": 2
            }),
        ),
        (
            "BobRated",
            json!({
                "name": "BobRated", "rule_group": rating_rule.clone(),
                "sort": "rating", "order": "desc", "limit": null
            }),
        ),
    ];
    let mut smart_rows: Vec<(String, String)> = Vec::new();
    for (name, body) in smart_bodies {
        let (status, made) = app
            .call_through_busy("POST", "/api/v3/smart-playlists", &bob_headers, Some(body))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{name}: {made}");
        smart_rows.push((
            name.to_owned(),
            made["id"].as_str().expect("smart playlist id").to_owned(),
        ));
    }
    let smart_id = |name: &str| id_named(&smart_rows, name).to_owned();
    rig.jellyfin_ids_caught_up().await;
    let (one_track_id, one_album_id, _) = catalog_ids(&rig, "U2/Achtung Baby/03 One.mp3");
    let expected_not_rock: Vec<String> = {
        let conn = app.db();
        let mut stmt = conn
            .prepare(
                "SELECT t.id FROM local_tracks t WHERE t.availability = 'indexed' \
                 AND NOT EXISTS (SELECT 1 FROM local_track_genres g \
                 WHERE g.local_track_id = t.id AND g.folded_name = 'rock') \
                 ORDER BY t.title_folded ASC, t.id ASC",
            )
            .expect("non-rock query");
        let rows = stmt.query_map([], |row| row.get(0)).expect("non-rock rows");
        rows.map(|row| row.expect("non-rock id")).collect()
    };
    assert_eq!(expected_not_rock.len(), 6);
    let rock_ids: Vec<String> = {
        let conn = app.db();
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT t.id FROM local_tracks t JOIN local_track_genres g \
                 ON g.local_track_id = t.id WHERE g.folded_name = 'rock'",
            )
            .expect("rock query");
        let rows = stmt.query_map([], |row| row.get(0)).expect("rock rows");
        rows.map(|row| row.expect("rock id")).collect()
    };
    assert!(rock_ids.contains(&one_track_id));
    // One song is in a second library folder; both folders are complete.
    assert_eq!(expected_not_rock.len() + rock_ids.len(), 7);
    let smart_names = [
        "BobSeed",
        "BobLegacy",
        "BobNotRock",
        "BobLimit",
        "BobRandom",
        "BobRated",
    ];
    let mut expected = vec!["AdaPrivate", "BobOwn"];
    expected.extend(smart_names);
    expected.sort();

    // Listed on both protocols while the switch is on, after ordinary
    // playlists and in name order in Subsonic.
    let bob_sub = subsonic_playlists(&rig, &bob_subsonic).await;
    assert_eq!(names(&bob_sub), expected);
    let bob_jf = jellyfin_playlists(&rig, &bob_jellyfin).await;
    assert_eq!(names(&bob_jf), expected);
    let ordered = subsonic_body(&rig, "getPlaylists", &bob_subsonic).await;
    let ordered_rows = ordered["playlists"]["playlist"]
        .as_array()
        .expect("playlists");
    let mut smart_order = Vec::new();
    let mut seen_smart = false;
    for row in ordered_rows {
        let id = row["id"].as_str().expect("id");
        let name = row["name"].as_str().expect("name");
        if id.starts_with("sp-") {
            seen_smart = true;
            smart_order.push(name);
            assert_eq!(row["owner"], "bob", "{row}");
            assert_eq!(row["public"], false, "{row}");
            assert_eq!(row["readonly"], true, "{row}");
            assert_eq!(row["coverArt"], id, "{row}");
            assert!(row["created"].is_string(), "{row}");
            assert!(row["changed"].is_string(), "{row}");
        } else {
            assert!(
                !seen_smart,
                "smart playlist {name} listed before ordinary ones"
            );
        }
    }
    assert_eq!(
        smart_order,
        [
            "BobLegacy",
            "BobLimit",
            "BobNotRock",
            "BobRandom",
            "BobRated",
            "BobSeed"
        ]
    );
    let (_, jf_lists) = app
        .call_through_busy(
            "GET",
            "/jellyfin/Items?IncludeItemTypes=Playlist",
            &[("authorization", bob_jellyfin.as_str())],
            None,
        )
        .await;
    let jf_rows = jf_lists["Items"].as_array().expect("jellyfin playlists");
    let first_smart = jf_rows
        .iter()
        .position(|row| smart_names.iter().any(|name| row["Name"] == *name))
        .expect("a smart playlist listed");
    assert!(
        jf_rows[first_smart..]
            .iter()
            .all(|row| smart_names.iter().any(|name| row["Name"] == *name)),
        "Jellyfin lists smart playlists after ordinary ones: {jf_lists}"
    );

    // Each shape's count and length match its served songs on both protocols.
    for name in smart_names {
        let id = smart_id(name);
        let sub_id = format!("sp-{id}");
        let list_row = ordered_rows
            .iter()
            .find(|row| row["name"] == name)
            .expect("listed smart playlist");
        assert_eq!(list_row["id"], sub_id, "{list_row}");
        let listed_count = list_row["songCount"].as_i64().expect("songCount");
        let listed_duration = list_row["duration"].as_i64().expect("duration");
        let detail = subsonic_body(&rig, &format!("getPlaylist?id={sub_id}"), &bob_subsonic).await;
        assert_eq!(detail["status"], "ok", "{name}: {detail}");
        let playlist = &detail["playlist"];
        let entries = playlist["entry"].as_array().cloned().unwrap_or_default();
        assert_eq!(playlist["id"], sub_id, "{name}: {playlist}");
        assert_eq!(playlist["readonly"], true, "{name}: {playlist}");
        assert_eq!(playlist["public"], false, "{name}: {playlist}");
        assert_eq!(playlist["owner"], "bob", "{name}: {playlist}");
        assert_eq!(
            playlist["songCount"],
            entries.len() as i64,
            "{name}: {playlist}"
        );
        let entries_duration: i64 = entries
            .iter()
            .map(|entry| entry["duration"].as_i64().expect("entry duration"))
            .sum();
        assert_eq!(playlist["duration"], entries_duration, "{name}: {playlist}");
        assert_eq!(listed_count, entries.len() as i64, "{name}");
        assert_eq!(listed_duration, entries_duration, "{name}");
        match name {
            "BobSeed" | "BobLegacy" | "BobRated" => assert_eq!(listed_count, 3, "{name}"),
            "BobLimit" | "BobRandom" => {
                assert_eq!(listed_count, 2, "{name} saved limit 2 of 3")
            }
            _ => {}
        }
        let (status, web) = app
            .call_through_busy(
                "GET",
                &format!("/api/v3/smart-playlists/{id}"),
                &bob_headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{name}: {web}");
        assert_eq!(web["track_count"], listed_count, "{name}: {web}");
        let (status, web_tracks) = app
            .call_through_busy(
                "GET",
                &format!("/api/v3/smart-playlists/{id}/tracks?limit=50"),
                &bob_headers,
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{name}: {web_tracks}");
        let web_ids: Vec<String> = web_tracks["items"]
            .as_array()
            .expect("web track items")
            .iter()
            .map(|item| item["id"].as_str().expect("web track id").to_owned())
            .collect();
        let sub_order: Vec<String> = entries
            .iter()
            .map(|entry| {
                entry["id"]
                    .as_str()
                    .expect("entry id")
                    .strip_prefix("tr-")
                    .expect("track prefix")
                    .to_owned()
            })
            .collect();
        if name != "BobRandom" {
            assert_eq!(
                sub_order, web_ids,
                "{name}: Subsonic follows the web track order"
            );
            if matches!(name, "BobSeed" | "BobLegacy") {
                let titles: Vec<String> = web_tracks["items"]
                    .as_array()
                    .expect("web track items")
                    .iter()
                    .map(|item| item["title"].as_str().expect("web title").to_lowercase())
                    .collect();
                let mut sorted = titles.clone();
                sorted.sort();
                if name == "BobSeed" {
                    sorted.reverse();
                }
                assert_eq!(titles, sorted, "{name}: served order follows saved sort");
            }
        }
        if name == "BobNotRock" {
            assert_eq!(
                listed_count,
                expected_not_rock.len() as i64,
                "{name}: exact non-Rock count"
            );
            assert_eq!(
                web_ids, expected_not_rock,
                "{name}: exact non-Rock set and order"
            );
            assert!(
                web_ids.iter().all(|track| !rock_ids.contains(track)),
                "{name} excludes Rock tracks"
            );
        }

        let jf_row = jf_rows
            .iter()
            .find(|row| row["Name"] == name)
            .expect("jellyfin smart playlist row");
        let jf_id = jf_row["Id"].as_str().expect("jellyfin id");
        assert_eq!(jf_row["ChildCount"], listed_count, "{name}: {jf_row}");
        let expected_ticks = listed_duration * 10_000_000;
        assert_eq!(jf_row["RunTimeTicks"], expected_ticks, "{name}: {jf_row}");
        let (status, jf_detail) = app
            .call_through_busy(
                "GET",
                &format!("/jellyfin/Playlists/{jf_id}"),
                &[("authorization", bob_jellyfin.as_str())],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{name}: {jf_detail}");
        assert_eq!(jf_detail["Name"], name, "{name}: {jf_detail}");
        assert_eq!(jf_detail["OpenAccess"], false, "{name}: {jf_detail}");
        assert_eq!(
            jf_detail["ItemIds"].as_array().map(Vec::len),
            Some(entries.len()),
            "{name}: {jf_detail}"
        );
        let (status, jf_items) = app
            .call_through_busy(
                "GET",
                &format!("/jellyfin/Playlists/{jf_id}/Items"),
                &[("authorization", bob_jellyfin.as_str())],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{name}: {jf_items}");
        let items = jf_items["Items"].as_array().expect("jellyfin items");
        assert_eq!(
            jf_items["TotalRecordCount"],
            items.len(),
            "{name}: {jf_items}"
        );
        let items_duration: i64 = items
            .iter()
            .map(|item| {
                let ticks = item["RunTimeTicks"].as_i64().expect("item duration");
                (ticks as f64 / 10_000_000.0).round() as i64
            })
            .sum();
        assert_eq!(
            items_duration, listed_duration,
            "{name}: Jellyfin served songs sum to the listed duration"
        );
        let jf_order: Vec<String> = items
            .iter()
            .map(|item| {
                item["PlaylistItemId"]
                    .as_str()
                    .expect("jellyfin playlist item id")
                    .to_owned()
            })
            .collect();
        if name != "BobRandom" {
            assert_eq!(
                jf_order, web_ids,
                "{name}: Jellyfin follows the web track order"
            );
        }

        if name == "BobRandom" {
            // Paged walks stay deterministic and match the Subsonic detail's
            // order across requests, the daily revision seed holding still.
            let jf_page = |start: usize, limit: usize| {
                format!("/jellyfin/Playlists/{jf_id}/Items?StartIndex={start}&Limit={limit}")
            };
            let (status, page0) = app
                .call_through_busy(
                    "GET",
                    &jf_page(0, 1),
                    &[("authorization", bob_jellyfin.as_str())],
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{page0}");
            let (status, page1) = app
                .call_through_busy(
                    "GET",
                    &jf_page(1, 1),
                    &[("authorization", bob_jellyfin.as_str())],
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{page1}");
            let (_, again) = app
                .call_through_busy(
                    "GET",
                    &jf_page(0, 1),
                    &[("authorization", bob_jellyfin.as_str())],
                    None,
                )
                .await;
            assert_eq!(page0["TotalRecordCount"], 2, "{page0}");
            assert_eq!(page1["TotalRecordCount"], 2, "{page1}");
            assert_eq!(page0["Items"].as_array().map(Vec::len), Some(1));
            assert_eq!(page1["Items"].as_array().map(Vec::len), Some(1));
            assert_eq!(
                page0["Items"][0]["PlaylistItemId"],
                sub_order[0].as_str(),
                "Jellyfin page 0 matches the Subsonic served order"
            );
            assert_eq!(
                page1["Items"][0]["PlaylistItemId"],
                sub_order[1].as_str(),
                "Jellyfin page 1 matches the Subsonic served order"
            );
            assert_eq!(
                again["Items"][0]["Id"], page0["Items"][0]["Id"],
                "a repeated page keeps the same shuffled track"
            );
        }
        if name == "BobRated" {
            // Personal sorts page by StartIndex too.
            let (status, page) = app
                .call_through_busy(
                    "GET",
                    &format!("/jellyfin/Playlists/{jf_id}/Items?StartIndex=1&Limit=1"),
                    &[("authorization", bob_jellyfin.as_str())],
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{name}: {page}");
            assert_eq!(page["TotalRecordCount"], 3, "{name}: {page}");
            let page_items = page["Items"].as_array().expect("jellyfin page items");
            assert_eq!(page_items.len(), 1, "{name}: {page}");
            assert_eq!(
                page_items[0]["PlaylistItemId"], web_ids[1],
                "{name}: StartIndex=1 returns the second rated track"
            );
        }
    }

    // The seeded playlist's cover is made from its covered album, not the
    // placeholder.
    let seed_id = smart_id("BobSeed");
    let cover = cover_type(&rig, &format!("sp-{seed_id}"), &bob_subsonic).await;
    assert_ne!(cover, "image/webp", "smart playlist cover is made art");

    // Switch off removes them from both lists; opening by id still works.
    let (status, saved) = app
        .call_through_busy(
            "PUT",
            "/api/v3/me/connect-apps",
            &bob_headers,
            Some(json!({"include_public_playlists": false, "include_smart_playlists": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        names(&subsonic_playlists(&rig, &bob_subsonic).await),
        ["AdaPrivate", "BobOwn"]
    );
    assert_eq!(
        names(&jellyfin_playlists(&rig, &bob_jellyfin).await),
        ["AdaPrivate", "BobOwn"]
    );
    let seed_jf_id = id_named(&bob_jf, "BobSeed").to_owned();
    assert_eq!(
        opens_by_id(
            &rig,
            (&bob_subsonic, &format!("sp-{seed_id}")),
            (&bob_jellyfin, &seed_jf_id),
        )
        .await,
        (true, true),
        "smart playlist stays open by id with the switch off"
    );
    let (status, saved) = app
        .call_through_busy(
            "PUT",
            "/api/v3/me/connect-apps",
            &bob_headers,
            Some(json!({"include_public_playlists": false, "include_smart_playlists": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(
        names(&subsonic_playlists(&rig, &bob_subsonic).await),
        expected
    );
    assert_eq!(
        names(&jellyfin_playlists(&rig, &bob_jellyfin).await),
        expected
    );

    // Ada never sees or opens Bob's smart playlists.
    assert_eq!(
        names(&subsonic_playlists(&rig, &ada_subsonic).await),
        ["AdaPrivate", "AdaPublic"]
    );
    assert_eq!(
        names(&jellyfin_playlists(&rig, &ada_jellyfin).await),
        ["AdaPrivate", "AdaPublic"]
    );
    let foreign = subsonic_body(&rig, &format!("getPlaylist?id=sp-{seed_id}"), &ada_subsonic).await;
    assert_eq!(foreign["status"], "failed", "{foreign}");
    assert_eq!(foreign["error"]["code"], 70, "{foreign}");
    let missing = subsonic_body(&rig, "getPlaylist?id=sp-missing", &bob_subsonic).await;
    assert_eq!(missing["error"]["code"], 70, "{missing}");
    let (status, _) = app
        .call_through_busy(
            "GET",
            &format!("/jellyfin/Items/{seed_jf_id}"),
            &[("authorization", ada_jellyfin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "foreign smart playlist 404");

    // Subsonic writes, deletes and shares refuse with code 50 for the owner
    // and 70 for someone else; a no-op update answers ok.
    for (call, label) in [
        (
            format!("createPlaylist?playlistId=sp-{seed_id}&songId={song}"),
            "create",
        ),
        (
            format!("updatePlaylist?playlistId=sp-{seed_id}&name=Changed"),
            "rename",
        ),
        (
            format!("updatePlaylist?playlistId=sp-{seed_id}&public=true"),
            "public",
        ),
        (
            format!("updatePlaylist?playlistId=sp-{seed_id}&songIdToAdd={song}"),
            "add",
        ),
        (
            format!("updatePlaylist?playlistId=sp-{seed_id}&songIndexToRemove=0"),
            "remove",
        ),
        (format!("deletePlaylist?id=sp-{seed_id}"), "delete"),
    ] {
        let refused = subsonic_body(&rig, &call, &bob_subsonic).await;
        assert_eq!(refused["status"], "failed", "{label}: {refused}");
        assert_eq!(refused["error"]["code"], 50, "{label}: {refused}");
        assert_eq!(
            refused["error"]["message"], "Edit smart playlists in DroppedNeedle",
            "{label}: {refused}"
        );
        let foreign = subsonic_body(&rig, &call, &ada_subsonic).await;
        assert_eq!(foreign["error"]["code"], 70, "foreign {label}: {foreign}");
    }
    let noop = subsonic_body(
        &rig,
        &format!("updatePlaylist?playlistId=sp-{seed_id}&name=BobSeed&public=false"),
        &bob_subsonic,
    )
    .await;
    assert_eq!(noop["status"], "ok", "{noop}");

    app.seed_with(
        "UPDATE auth_users SET role = 'trusted' WHERE id = ?1",
        [&bob.user_id],
    )
    .await;
    app.seed_with(
        "UPDATE auth_users SET role = 'trusted' WHERE id = ?1",
        [&ada.user_id],
    )
    .await;
    rig.set_connect_apps(json!({"shares_enabled": true})).await;
    let share = subsonic_body(&rig, &format!("createShare?id=sp-{seed_id}"), &bob_subsonic).await;
    assert_eq!(share["status"], "failed", "{share}");
    assert_eq!(share["error"]["code"], 50, "{share}");
    assert_eq!(
        share["error"]["message"], "Smart playlists can't be shared",
        "{share}"
    );
    let foreign_share =
        subsonic_body(&rig, &format!("createShare?id=sp-{seed_id}"), &ada_subsonic).await;
    assert_eq!(foreign_share["status"], "failed", "{foreign_share}");
    assert_eq!(
        foreign_share["error"]["code"], 70,
        "foreign createShare checks ownership before refusal: {foreign_share}"
    );

    // Jellyfin add, remove and move answer bare 403 for the owner, 404 for
    // someone else.
    let add = format!("/jellyfin/Playlists/{seed_jf_id}/Items");
    let remove = format!("/jellyfin/Playlists/{seed_jf_id}/Items?EntryIds=x");
    let moved = format!("/jellyfin/Playlists/{seed_jf_id}/Items/x/Move/0");
    for (method, uri) in [
        ("POST", add.as_str()),
        ("DELETE", remove.as_str()),
        ("POST", moved.as_str()),
    ] {
        let (status, _) = app
            .call(
                method,
                uri,
                &[("authorization", bob_jellyfin.as_str())],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "owner {method} {uri}");
        let (status, _) = app
            .call(
                method,
                uri,
                &[("authorization", ada_jellyfin.as_str())],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "foreign {method} {uri}");
    }

    // A catalog-plan personal sort pages by StartIndex too.
    let (status, made) = app
        .call_through_busy(
            "POST",
            "/api/v3/smart-playlists",
            &bob_headers,
            Some(json!({
                "name": "BobBroadPlays",
                "rule_group": {
                    "match": "all",
                    "rules": [{"field": "duration", "op": "at_least", "value": 1}]
                },
                "sort": "play_count",
                "order": "desc",
                "limit": null
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let broad_id = made["id"].as_str().expect("broad smart id").to_owned();
    rig.jellyfin_ids_caught_up().await;
    let (_, broad_jf) = app
        .call_through_busy(
            "GET",
            "/jellyfin/Items?IncludeItemTypes=Playlist",
            &[("authorization", bob_jellyfin.as_str())],
            None,
        )
        .await;
    let broad_jf_id = broad_jf["Items"]
        .as_array()
        .expect("jellyfin playlists")
        .iter()
        .find(|row| row["Name"] == "BobBroadPlays")
        .and_then(|row| row["Id"].as_str())
        .expect("BobBroadPlays listed in Jellyfin")
        .to_owned();
    let (status, broad_web) = app
        .call_through_busy(
            "GET",
            &format!("/api/v3/smart-playlists/{broad_id}/tracks?limit=50"),
            &bob_headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{broad_web}");
    let broad_ids: Vec<String> = broad_web["items"]
        .as_array()
        .expect("broad web tracks")
        .iter()
        .map(|item| item["id"].as_str().expect("broad track id").to_owned())
        .collect();
    assert!(broad_ids.len() > 2, "{broad_web}");
    let (status, broad_page) = app
        .call_through_busy(
            "GET",
            &format!("/jellyfin/Playlists/{broad_jf_id}/Items?StartIndex=1&Limit=1"),
            &[("authorization", bob_jellyfin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{broad_page}");
    assert_eq!(
        broad_page["TotalRecordCount"],
        broad_ids.len(),
        "{broad_page}"
    );
    let broad_items = broad_page["Items"].as_array().expect("broad page items");
    assert_eq!(broad_items.len(), 1, "{broad_page}");
    assert_eq!(
        broad_items[0]["PlaylistItemId"], broad_ids[1],
        "catalog personal sort StartIndex=1 returns the second track"
    );

    // A restricted own library limits saved smart playlists too: removing an
    // album drops its songs from counts, durations and served entries.
    app.seed_with(
        "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = ?1",
        [&bob.user_id],
    )
    .await;
    app.seed_with(
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         SELECT ?1, id, 'added', 1 FROM local_albums",
        [&bob.user_id],
    )
    .await;
    let removal = Some(json!({"album_ids": [one_album_id]}));
    let (status, _, removed) = crate::common::through_busy(|| {
        app.raw(
            "DELETE",
            "/api/v3/me/library/albums",
            &bob_headers,
            removal.clone(),
        )
    })
    .await;
    assert_eq!(
        status,
        StatusCode::NO_CONTENT,
        "remove One's album: {}",
        String::from_utf8_lossy(&removed)
    );
    let (airbag_track, _, _) = catalog_ids(&rig, "Radiohead/OK Computer/01 Airbag.flac");
    let (sleeve_track, _, _) = catalog_ids(&rig, "Covered/Sleeve/01 Sleeve.flac");

    let listed_seed = subsonic_body(&rig, "getPlaylists", &bob_subsonic).await;
    let listed_row = listed_seed["playlists"]["playlist"]
        .as_array()
        .expect("playlists")
        .iter()
        .find(|row| row["name"] == "BobSeed")
        .expect("BobSeed listed");
    assert_eq!(listed_row["songCount"], 2, "{listed_row}");
    assert_eq!(listed_row["duration"], 362, "{listed_row}");
    let detail = subsonic_body(&rig, &format!("getPlaylist?id=sp-{seed_id}"), &bob_subsonic).await;
    assert_eq!(detail["status"], "ok", "{detail}");
    let playlist = &detail["playlist"];
    assert_eq!(playlist["songCount"], 2, "{playlist}");
    assert_eq!(playlist["duration"], 362, "{playlist}");
    let entries = playlist["entry"].as_array().expect("entries");
    assert_eq!(entries.len(), 2, "{playlist}");
    let served_ids: Vec<String> = entries
        .iter()
        .map(|entry| {
            entry["id"]
                .as_str()
                .expect("entry id")
                .strip_prefix("tr-")
                .expect("track prefix")
                .to_owned()
        })
        .collect();
    assert!(
        served_ids.contains(&airbag_track) && served_ids.contains(&sleeve_track),
        "{served_ids:?}"
    );
    assert!(
        !served_ids.contains(&one_track_id),
        "removed album's song leaves the served entries: {served_ids:?}"
    );

    let (_, jf_now) = app
        .call_through_busy(
            "GET",
            "/jellyfin/Items?IncludeItemTypes=Playlist",
            &[("authorization", bob_jellyfin.as_str())],
            None,
        )
        .await;
    let jf_row = jf_now["Items"]
        .as_array()
        .expect("jellyfin playlists")
        .iter()
        .find(|row| row["Name"] == "BobSeed")
        .expect("BobSeed listed in Jellyfin");
    assert_eq!(jf_row["ChildCount"], 2, "{jf_row}");
    assert_eq!(jf_row["RunTimeTicks"], 362 * 10_000_000_i64, "{jf_row}");
    let (status, jf_items) = app
        .call_through_busy(
            "GET",
            &format!("/jellyfin/Playlists/{seed_jf_id}/Items"),
            &[("authorization", bob_jellyfin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{jf_items}");
    assert_eq!(jf_items["TotalRecordCount"], 2, "{jf_items}");
    let jf_items = jf_items["Items"].as_array().expect("jellyfin items");
    assert_eq!(jf_items.len(), 2, "{jf_items:?}");
    let jf_ids: Vec<String> = jf_items
        .iter()
        .map(|item| {
            item["PlaylistItemId"]
                .as_str()
                .expect("jellyfin playlist item id")
                .to_owned()
        })
        .collect();
    assert!(
        jf_ids.contains(&airbag_track) && jf_ids.contains(&sleeve_track),
        "{jf_ids:?}"
    );
    assert!(
        !jf_ids.contains(&one_track_id),
        "removed album's song leaves Jellyfin served entries: {jf_ids:?}"
    );
    let jf_duration: i64 = jf_items
        .iter()
        .map(|item| {
            (item["RunTimeTicks"].as_i64().expect("item ticks") as f64 / 10_000_000.0).round()
                as i64
        })
        .sum();
    assert_eq!(jf_duration, 362, "Jellyfin served durations drop the album");
    rig.stop().await;
}

/// Apps show another user's playlist owner only by the name the owner
/// chose, else an empty owner. The owner's own lists keep their username.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_peoples_playlists_name_their_owner_only_by_a_chosen_name() {
    let rig = CompatApp::start("compat-playlist-owner").await;
    let app = &rig.app;

    let ada = app.login_user("ada").await;
    let bob = app.login_user("bob").await;
    let ada_headers = [("authorization", ada.authorization.as_str())];
    let bob_headers = [("authorization", bob.authorization.as_str())];
    let ada_secret = rig.app_password(&ada.authorization).await;
    let bob_secret = rig.app_password(&bob.authorization).await;
    let ada_subsonic = format!("u=ada&p={ada_secret}&v=1.16.1&c=two&f=json");
    let bob_subsonic = format!("u=bob&p={bob_secret}&v=1.16.1&c=two&f=json");

    let (status, made) = app
        .call_through_busy(
            "GET",
            &rest("createPlaylist?name=AdaPublic", &ada_subsonic),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let id = made["subsonic-response"]["playlist"]["id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    let (status, body) = app
        .call_through_busy(
            "GET",
            &rest(
                &format!("updatePlaylist?playlistId={id}&public=true"),
                &ada_subsonic,
            ),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, saved) = app
        .call_through_busy(
            "PUT",
            "/api/v3/me/connect-apps",
            &bob_headers,
            Some(json!({"include_public_playlists": true, "include_smart_playlists": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    // The owner an app shows for the playlist: in its list, then by its id.
    let owner_read_by = async |auth: &str| {
        let (status, listed) = app
            .call_through_busy("GET", &rest("getPlaylists", auth), &[], None)
            .await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let (status, detail) = app
            .call_through_busy(
                "GET",
                &rest(&format!("getPlaylist?id={id}"), auth),
                &[],
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        let rows = &listed["subsonic-response"]["playlists"]["playlist"];
        let in_list = named(rows, "name", "AdaPublic")["owner"].clone();
        let by_id = detail["subsonic-response"]["playlist"]["owner"].clone();
        (in_list, by_id)
    };
    assert_eq!(
        owner_read_by(ada_subsonic.as_str()).await,
        (json!("ada"), json!("ada"))
    );
    assert_eq!(
        owner_read_by(bob_subsonic.as_str()).await,
        (json!(""), json!(""))
    );

    // Ada chooses a name under Profile: bob reads it, and her own lists still
    // carry her username.
    let (status, renamed) = app
        .call_through_busy(
            "PATCH",
            "/api/v3/me",
            &ada_headers,
            Some(json!({"display_name": "Ada Lovelace"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(
        owner_read_by(ada_subsonic.as_str()).await,
        (json!("ada"), json!("ada"))
    );
    assert_eq!(
        owner_read_by(bob_subsonic.as_str()).await,
        (json!("Ada Lovelace"), json!("Ada Lovelace"))
    );
    rig.stop().await;
}

/// The address every request in these journeys is sent to.
const SENT_TO: &str = "http://test.local";

/// The library with an album whose folder holds a `cover.png`, and the
/// Subsonic ids of that album, its artist and its one song.
async fn covered_album(tag: &str) -> (CompatApp, [String; 3]) {
    let rig = CompatApp::start(tag).await;
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let second = rig.app.config.root_app_dir.join("second");
    let album = second.join("Covered/Sleeve");
    std::fs::create_dir_all(&album).expect("mkdir");
    std::fs::copy(
        manifest.join("tests/fixtures/library/management_full.flac"),
        album.join("01 Sleeve.flac"),
    )
    .expect("fixture copies");
    image::RgbImage::from_pixel(600, 600, image::Rgb([200, 10, 10]))
        .save(album.join("cover.png"))
        .expect("cover writes");
    rig.app.add_library_folder("second", &second).await;
    // The scan run ends before the art sweep that follows it records the
    // cover, and until then every picture is the placeholder.
    rig.app
        .until("the covered album's art is recorded", || async {
            rig.app
                .db()
                .query_row(
                    "SELECT 1 FROM local_album_artwork w JOIN local_tracks t \
                     ON t.local_album_id = w.local_album_id \
                     WHERE t.relative_path = 'Covered/Sleeve/01 Sleeve.flac'",
                    [],
                    |_| Ok(()),
                )
                .ok()
        })
        .await;
    let auth = rig.subsonic_auth("pictures");
    let (_, all) = rig
        .app
        .call(
            "GET",
            &rest("search3?query=&songCount=500", &auth),
            &[],
            None,
        )
        .await;
    let song = all["subsonic-response"]["searchResult3"]["song"]
        .as_array()
        .expect("songs")
        .iter()
        .find(|song| song["path"] == "Covered/Sleeve/01 Sleeve.flac")
        .expect("the covered song")
        .clone();
    let album_id = song["albumId"].as_str().expect("album id").to_owned();
    let (_, album) = rig
        .app
        .call(
            "GET",
            &rest(&format!("getAlbum?id={album_id}"), &auth),
            &[],
            None,
        )
        .await;
    let artist_id = album["subsonic-response"]["album"]["artistId"]
        .as_str()
        .expect("album artist id")
        .to_owned();
    let song_id = song["id"].as_str().expect("song id").to_owned();
    (rig, [album_id, artist_id, song_id])
}

/// The path and query of an open picture link, after checking it is
/// absolute at the address the request was sent to and carries nothing
/// but the id, the signature, the size and an album's cover version.
fn picture_path(link: &Value) -> String {
    let link = link.as_str().unwrap_or_else(|| panic!("no link: {link}"));
    let path = link
        .strip_prefix(SENT_TO)
        .unwrap_or_else(|| panic!("{link} is not under {SENT_TO}"));
    let query = path
        .strip_prefix("/subsonic/img?")
        .unwrap_or_else(|| panic!("{link} is not a picture link"));
    let keys: Vec<&str> = query
        .split('&')
        .map(|pair| pair.split_once('=').map_or(pair, |(key, _)| key))
        .collect();
    assert!(
        matches!(
            keys.as_slice(),
            ["id", "sig", "size"] | ["id", "sig", "size", "cv"]
        ),
        "{link}"
    );
    path.to_owned()
}

/// The three links of a `getAlbumInfo2` or `getArtistInfo2` answer.
fn info_links(info: &Value) -> Vec<String> {
    ["smallImageUrl", "mediumImageUrl", "largeImageUrl"]
        .iter()
        .map(|key| picture_path(&info[key]))
        .collect()
}

/// Album and artist picture links open with no credentials, and the picture
/// address opens nothing else. The links of `getAlbumInfo2`,
/// `getArtistInfo2` and an artist's `artistImageUrl` are absolute at the
/// address the app used, carry no credential, and answer a picture with
/// `nosniff`, a sandbox policy and a one-day cache to a request that signs
/// in with nothing. The album's picture is the one `getCoverArt` gives a
/// signed-in user, and the same request gets the same link every time.
/// Each refusal is the same empty 404: a signature with one character
/// changed, an album's signature on its artist's id, on a readable
/// playlist's id or on a song's id, no signature, and a good link while
/// the Subsonic API is off. None of them counts as a failed sign-in: the
/// client that sent them still signs in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subsonic_picture_links_open_only_what_they_sign() {
    let (rig, [album_id, artist_id, song_id]) = covered_album("compat-picture-links").await;
    let app = &rig.app;
    let auth = rig.subsonic_auth("pictures");
    let get = |call: String| {
        let auth = auth.clone();
        async move { app.call("GET", &rest(&call, &auth), &[], None).await.1 }
    };

    let album_info = get(format!("getAlbumInfo2?id={album_id}")).await;
    let album_links = info_links(&album_info["subsonic-response"]["albumInfo"]);
    let again = get(format!("getAlbumInfo2?id={album_id}")).await;
    assert_eq!(
        info_links(&again["subsonic-response"]["albumInfo"]),
        album_links
    );
    let artist_info = get(format!("getArtistInfo2?id={artist_id}")).await;
    let mut links = info_links(&artist_info["subsonic-response"]["artistInfo2"]);
    let artists = get("getArtists".to_owned()).await;
    let artist = artists["subsonic-response"]["artists"]["index"]
        .as_array()
        .expect("index")
        .iter()
        .flat_map(|bucket| bucket["artist"].as_array().expect("artists").iter())
        .find(|artist| artist["id"] == artist_id.as_str())
        .expect("the album artist in getArtists")
        .clone();
    links.push(picture_path(&artist["artistImageUrl"]));
    links.extend(album_links.iter().cloned());

    for link in &links {
        let (status, headers, body) = app.raw("GET", link, &[], None).await;
        assert_eq!(status, StatusCode::OK, "{link}");
        assert!(
            header_str(&headers, "content-type").starts_with("image/"),
            "{link}"
        );
        assert_eq!(header_str(&headers, "x-content-type-options"), "nosniff");
        assert_eq!(
            header_str(&headers, "content-security-policy"),
            "sandbox; default-src 'none'"
        );
        assert_eq!(
            header_str(&headers, "cache-control"),
            "public, max-age=86400",
            "{link}"
        );
        assert!(!body.is_empty(), "{link}");
    }

    let (_, _, opened) = app.raw("GET", &album_links[2], &[], None).await;
    let (status, headers, served) = app
        .raw(
            "GET",
            &rest(&format!("getCoverArt?id={album_id}&size=1200"), &auth),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_str(&headers, "content-type"), "image/png");
    assert_eq!(opened, served);

    // The refusals.
    let link = picture_path(&album_info["subsonic-response"]["albumInfo"]["mediumImageUrl"]);
    let (status, _, _) = app.raw("GET", &link, &[], None).await;
    assert_eq!(status, StatusCode::OK, "the link opens");
    let sig = link
        .split('&')
        .find_map(|pair| pair.strip_prefix("sig="))
        .expect("signature")
        .to_owned();
    let (_, made) = app
        .call(
            "GET",
            &rest(&format!("createPlaylist?name=Mine&songId={song_id}"), &auth),
            &[],
            None,
        )
        .await;
    let playlist_id = made["subsonic-response"]["playlist"]["id"]
        .as_str()
        .expect("playlist id")
        .to_owned();

    let flipped = format!(
        "{}{}",
        if sig.starts_with('0') { '1' } else { '0' },
        &sig[1..]
    );
    let refused = [
        link.replace(&sig, &flipped),
        format!("/subsonic/img?id={artist_id}&sig={sig}&size=500"),
        format!("/subsonic/img?id={playlist_id}&sig={sig}&size=500"),
        format!("/subsonic/img?id={song_id}&sig={sig}&size=500"),
        format!("/subsonic/img?id={album_id}&size=500"),
    ];
    for path in &refused {
        let (status, _, body) = app.raw("GET", path, &[], None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(body.is_empty(), "{path}");
    }

    let admin = app.login_admin().await;
    let admin = [("authorization", admin.as_str())];
    let switch = |on: bool| async move {
        let (_, mut apps) = app
            .call("GET", "/api/v3/settings/connect-apps", &admin, None)
            .await;
        apps["subsonic_enabled"] = json!(on);
        let (status, saved) = app
            .call("PUT", "/api/v3/settings/connect-apps", &admin, Some(apps))
            .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
    };
    switch(false).await;
    let (status, _, body) = app.raw("GET", &link, &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "while Subsonic is off");
    assert!(body.is_empty());
    switch(true).await;

    let (_, ping) = app.call("GET", &rest("ping", &auth), &[], None).await;
    assert_eq!(ping["subsonic-response"]["status"], "ok", "{ping}");
    rig.stop().await;
}

/// Player apps are told each user's role. A player trusts
/// `IsAdministrator`: only the admin role is reported as one, at sign-in
/// and on "who am I"; a trusted user is not one. The admin's setting for
/// who may download library files holds: a user it excludes is told so and
/// is refused at the download addresses; a user it admits is told so and
/// is served. Playing is not downloading: everyone still streams, and still
/// gets the original file from the address a Jellyfin app plays it from.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn player_apps_report_each_role() {
    let rig = CompatApp::start("compat-download-setting").await;
    let app = &rig.app;
    let users = [
        (PLAYER, rig.secret.clone()),
        ("tris", rig.trusted_secret("tris").await),
        ("admin", rig.admin_secret().await),
    ];
    let admin = app.login_admin().await;
    let admin = [("authorization", admin.as_str())];

    let (_, items) = app
        .call(
            "GET",
            &format!(
                "/jellyfin/Items?includeItemTypes=Audio&Recursive=true&api_key={}",
                rig.secret
            ),
            &[],
            None,
        )
        .await;
    let flac = named(&items["Items"], "Name", "Airbag")["Id"]
        .as_str()
        .expect("track id")
        .to_owned();
    let (_, found) = app
        .call(
            "GET",
            &rest(
                "search3?query=One&songCount=5",
                &rig.subsonic_auth("journey"),
            ),
            &[],
            None,
        )
        .await;
    let mp3 = named(
        &found["subsonic-response"]["searchResult3"]["song"],
        "title",
        "One",
    )["id"]
        .as_str()
        .expect("song id")
        .to_owned();
    let (airbag, one) = (rig.file("airbag"), rig.file("one"));

    let mut wrong: Vec<String> = Vec::new();
    for (setting, admitted) in [
        ("everyone", [true, true, true]),
        ("trusted", [false, true, true]),
        ("admin", [false, false, true]),
    ] {
        let (status, mut security) = app
            .call("GET", "/api/v3/settings/security", &admin, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{security}");
        security["library_download_access"] = json!(setting);
        let (status, saved) = app
            .call("PUT", "/api/v3/settings/security", &admin, Some(security))
            .await;
        assert_eq!(status, StatusCode::OK, "{saved}");

        for ((name, secret), may) in users.iter().zip(admitted) {
            let case = format!("{name}, downloads for {setting}");
            let key = format!("api_key={secret}");

            let (status, echo) = app
                .call(
                    "POST",
                    "/jellyfin/Users/AuthenticateByName",
                    &[],
                    Some(json!({"Username": name, "Pw": secret})),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{case}");
            let (status, me) = app
                .call("GET", &format!("/jellyfin/Users/Me?{key}"), &[], None)
                .await;
            assert_eq!(status, StatusCode::OK, "{case}");
            assert_eq!(echo["User"]["Name"], json!(name), "{case}");
            for (policy, at) in [
                (&echo["User"]["Policy"], "sign-in"),
                (&me["Policy"], "who am I"),
            ] {
                assert_eq!(
                    policy["IsAdministrator"],
                    json!(*name == "admin"),
                    "{case}: IsAdministrator at {at}"
                );
                let told = &policy["EnableContentDownloading"];
                if *told != json!(may) {
                    wrong.push(format!("{case}: EnableContentDownloading {told} at {at}"));
                }
            }
            for method in ["GET", "HEAD"] {
                let uri = format!("/jellyfin/Items/{flac}/Download?{key}");
                let (status, headers, bytes) = app.raw(method, &uri, &[], None).await;
                let served = status == StatusCode::OK
                    && header_str(&headers, "content-disposition")
                        == "attachment; filename=\"Airbag.flac\""
                    && (method == "HEAD" || bytes == airbag);
                let refused = status == StatusCode::FORBIDDEN && bytes.is_empty();
                if !(if may { served } else { refused }) {
                    wrong.push(format!(
                        "{case}: {method} /Items/Download is {status} with {} bytes",
                        bytes.len()
                    ));
                }
            }
            // Playing is not downloading: the address an app plays the
            // original from, and the stream, serve everyone.
            for tail in [format!("Items/{flac}/File"), format!("Audio/{flac}/stream")] {
                let uri = format!("/jellyfin/{tail}?{key}");
                let (status, headers, bytes) = app.raw("GET", &uri, &[], None).await;
                let attached = !header_str(&headers, "content-disposition").is_empty();
                if status != StatusCode::OK || bytes != airbag || attached {
                    wrong.push(format!("{case}: GET {tail} is {status}"));
                }
            }

            let auth = format!("u={name}&p={secret}&v=1.16.1&c=journey&f=json");
            let (_, user) = app
                .call(
                    "GET",
                    &rest(&format!("getUser?username={name}"), &auth),
                    &[],
                    None,
                )
                .await;
            let told = &user["subsonic-response"]["user"]["downloadRole"];
            if *told != json!(may) {
                wrong.push(format!("{case}: downloadRole {told}"));
            }
            for method in ["GET", "HEAD"] {
                let uri = rest(&format!("download?id={mp3}"), &auth);
                let (status, headers, bytes) = app.raw(method, &uri, &[], None).await;
                let kind = header_str(&headers, "content-type");
                let served = kind == "audio/mpeg" && (method == "HEAD" || bytes == one);
                // A Subsonic refusal is an answer: code 50, not authorized.
                let code = serde_json::from_slice::<Value>(&bytes)
                    .map(|body| body["subsonic-response"]["error"]["code"].clone());
                let refused = kind == "application/json"
                    && (method == "HEAD" || code.is_ok_and(|code| code == json!(50)));
                if !(status == StatusCode::OK && if may { served } else { refused }) {
                    wrong.push(format!(
                        "{case}: {method} Subsonic download is {status} with {} bytes",
                        bytes.len()
                    ));
                }
            }
            let uri = rest(&format!("stream?id={mp3}"), &auth);
            let (status, _, bytes) = app.raw("GET", &uri, &[], None).await;
            if status != StatusCode::OK || bytes != one {
                wrong.push(format!("{case}: Subsonic stream is {status}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    rig.stop().await;
}

/// Served under a base path, the app hands a Jellyfin app addresses that
/// carry it, and the address it gives for a track plays the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_addresses_carry_the_base_path() {
    let mut rig = CompatApp::start("compat-base-path").await;
    rig.app.config.base_path = "/music".to_owned();
    rig.app = rig.app.restart().await;
    rig.jellyfin_ids_caught_up().await;
    let app = &rig.app;
    let key = format!("api_key={}", rig.secret);

    let (status, info) = app
        .call("GET", "/music/jellyfin/System/Info/Public", &[], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!(info["LocalAddress"], "http://test.local/music/jellyfin");

    let (_, items) = app
        .call(
            "GET",
            &format!("/music/jellyfin/Items?includeItemTypes=Audio&Recursive=true&{key}"),
            &[],
            None,
        )
        .await;
    let track = named(&items["Items"], "Name", "Airbag")["Id"]
        .as_str()
        .expect("track id")
        .to_owned();
    let (status, playback) = app
        .call(
            "GET",
            &format!("/music/jellyfin/Items/{track}/PlaybackInfo?{key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{playback}");
    let stream = playback["MediaSources"][0]["DirectStreamUrl"]
        .as_str()
        .expect("direct stream address");
    let path = stream
        .strip_prefix("http://test.local")
        .unwrap_or_else(|| panic!("{stream} is not at the address the app used"));
    assert!(path.starts_with("/music/jellyfin/Audio/"), "{stream}");
    let (status, _, bytes) = app.raw("GET", path, &[], None).await;
    assert_eq!(status, StatusCode::OK, "{stream}");
    assert!(bytes == rig.file("airbag"), "{stream} serves another file");
    rig.stop().await;
}

/// `sha256("kind:internal")[:32]`: every Jellyfin id before album and
/// artist ids were keyed, and still the id of a track.
fn unkeyed_id(kind: &str, internal: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(format!("{kind}:{internal}").as_bytes()))[..32].to_owned()
}

/// Jellyfin ids of the covered album: what a signed-in app is handed for
/// the album, its artist and its song, and the album's and artist's old
/// unkeyed ids.
struct CoveredIds {
    album: String,
    artist: String,
    track: String,
    old_album: String,
    old_artist: String,
}

/// The covered album's ids, read as a signed-in Jellyfin app reads them.
/// Its artist is given a MusicBrainz id and a cached picture so the
/// artist's picture has something to serve.
async fn covered_jellyfin(tag: &str) -> (CompatApp, CoveredIds) {
    let (rig, _) = covered_album(tag).await;
    let (track, album, artist): (String, String, String) = rig
        .app
        .db()
        .query_row(
            "SELECT t.id, t.local_album_id, a.album_artist_id FROM local_tracks t \
             JOIN local_albums a ON a.id = t.local_album_id \
             WHERE t.relative_path = 'Covered/Sleeve/01 Sleeve.flac'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("the covered song's catalog ids");
    let mbid = "5b11f4ce-a62d-471e-81fc-a69a8278c7da";
    rig.app
        .seed_with(
            "INSERT OR REPLACE INTO local_artist_external_identities \
             (local_artist_id, provider, provider_artist_id, decision_source, selected_at) \
             VALUES (?1, 'musicbrainz', ?2, 'manual', 1000)",
            [artist.as_str(), mbid],
        )
        .await;
    plant_artist_picture(&rig, mbid).await;

    let token = rig.jellyfin_auth();
    let auth = [("X-Emby-Authorization", token.as_str())];
    let track_id = unkeyed_id("track", &track);
    let (status, item) = rig
        .app
        .call("GET", &format!("/jellyfin/Items/{track_id}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{item}");
    assert_eq!(item["Id"], json!(track_id), "a track keeps its unkeyed id");
    let album_id = item["AlbumId"].as_str().expect("AlbumId").to_owned();
    let artist_id = item["AlbumArtists"][0]["Id"]
        .as_str()
        .expect("album artist id")
        .to_owned();
    let (_, albums) = rig
        .app
        .call(
            "GET",
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum&Recursive=true",
            &auth,
            None,
        )
        .await;
    assert!(
        albums["Items"]
            .as_array()
            .expect("albums")
            .iter()
            .any(|listed| listed["Id"] == json!(album_id)),
        "{albums}"
    );
    let ids = CoveredIds {
        album: album_id,
        artist: artist_id,
        track: track_id,
        old_album: unkeyed_id("album", &album),
        old_artist: unkeyed_id("artist", &artist),
    };
    (rig, ids)
}

/// Put a picture for the artist `mbid` in the cover cache, as a fetch from
/// a provider stores one.
async fn plant_artist_picture(rig: &CompatApp, mbid: &str) {
    let mut png = Vec::new();
    image::RgbImage::from_pixel(4, 4, image::Rgb([10, 200, 10]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("picture encodes");
    droppedneedle_catalog::artwork::cache::ArtworkCache::new(
        rig.app.config.cache_dir.join("covers"),
        64 * 1024 * 1024,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .put(Some(&format!("artist:{mbid}")), png, "image/png")
    .await;
}

/// One picture request with no credentials, or with `api_key` when given,
/// asked again while the app answers busy.
async fn picture(
    rig: &CompatApp,
    id: &str,
    api_key: Option<&str>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let uri = format!(
        "/jellyfin/Items/{id}/Images/Primary{}",
        api_key.map_or(String::new(), |key| format!("?api_key={key}"))
    );
    crate::common::through_busy(|| rig.app.raw("GET", &uri, &[], None)).await
}

/// The ids a Jellyfin app is handed for the covered album, and its old
/// ones. The picture address opens only for ids the server handed out: the
/// album's and the artist's ids from a signed-in answer open with no
/// credentials, as an image with `nosniff` and a sandbox policy, sized by
/// the width the app asks for. Their old unkeyed ids, which anyone can work
/// out from public data, are an empty 404 with or without a valid token,
/// and so is a track's id; the track points at its album's picture
/// instead. None of these refusals counts as a failed sign-in. A signed-in
/// app that stored an album's old unkeyed id still reaches the album
/// through it: the item answers with its current id, browsing it lists its
/// tracks and favouriting it sticks. With no token the same address is a
/// 401.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_covered_album_ids() {
    let (rig, ids) = covered_jellyfin("compat-jellyfin-pictures").await;
    for id in [&ids.album, &ids.artist] {
        let (status, headers, body) = picture(&rig, id, None).await;
        assert_eq!(status, StatusCode::OK, "{id}");
        assert!(
            header_str(&headers, "content-type").starts_with("image/"),
            "{id}"
        );
        assert_eq!(header_str(&headers, "x-content-type-options"), "nosniff");
        assert_eq!(
            header_str(&headers, "content-security-policy"),
            "sandbox; default-src 'none'"
        );
        assert_eq!(
            header_str(&headers, "cache-control"),
            "public, max-age=86400",
            "asked for without a tag, as Finamp asks"
        );
        assert!(!body.is_empty(), "{id}");
    }
    // The width asked picks the 250, 500 or 1200 picture, and the largest
    // never enlarges the 600 pixel cover.
    for (query, side) in [("", 500), ("?width=200", 250), ("?maxWidth=2000", 600)] {
        let uri = format!("/jellyfin/Items/{}/Images/Primary{query}", ids.album);
        let (_, _, body) = rig.app.raw("GET", &uri, &[], None).await;
        let width = image::load_from_memory(&body).expect("a picture").width();
        assert_eq!(width, side, "{uri}");
    }

    let token = rig.jellyfin_auth();
    let auth = [("X-Emby-Authorization", token.as_str())];
    let (_, track) = rig
        .app
        .call(
            "GET",
            &format!("/jellyfin/Items/{}", ids.track),
            &auth,
            None,
        )
        .await;
    assert_eq!(track["AlbumId"], json!(ids.album));
    assert!(track["AlbumPrimaryImageTag"].is_string(), "{track}");
    assert_eq!(track["ImageTags"], json!({}), "{track}");

    let unknown = "0123456789abcdef0123456789abcdef".to_owned();
    let refused = [
        (&ids.old_album, None),
        (&ids.old_album, Some(rig.secret.as_str())),
        (&ids.old_artist, None),
        (&ids.old_artist, Some(rig.secret.as_str())),
        (&ids.track, None),
        (&unknown, None),
    ];
    for (id, api_key) in refused {
        let (status, _, body) = picture(&rig, id, api_key).await;
        assert_eq!(
            (status, body.len()),
            (StatusCode::NOT_FOUND, 0),
            "{id} with {api_key:?}"
        );
    }
    let (status, me) = rig.app.call("GET", "/jellyfin/Users/Me", &auth, None).await;
    assert_eq!(status, StatusCode::OK, "{me}");

    // The old album id, signed in.
    let old = &ids.old_album;
    let (status, item) = rig
        .app
        .call("GET", &format!("/jellyfin/Items/{old}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{item}");
    assert_eq!(item["Id"], json!(ids.album));
    let (_, children) = rig
        .app
        .call(
            "GET",
            &format!("/jellyfin/Items?ParentId={old}"),
            &auth,
            None,
        )
        .await;
    let listed: Vec<&Value> = children["Items"]
        .as_array()
        .expect("children")
        .iter()
        .map(|child| &child["Id"])
        .collect();
    assert_eq!(listed, [&json!(ids.track)], "{children}");
    let (status, marked) = rig
        .app
        .call(
            "POST",
            &format!("/jellyfin/UserFavoriteItems/{old}"),
            &auth,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(marked["ItemId"], json!(ids.album), "{marked}");
    let (_, favourites) = rig
        .app
        .call(
            "GET",
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum&Recursive=true&IsFavorite=true",
            &auth,
            None,
        )
        .await;
    assert_eq!(
        favourites["Items"][0]["Id"],
        json!(ids.album),
        "{favourites}"
    );

    let (status, _) = rig
        .app
        .call("GET", &format!("/jellyfin/Items/{old}"), &[], None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "old id with no token");
    rig.stop().await;
}

/// The local track, album and album artist ids of the song at `path`.
fn catalog_ids(rig: &CompatApp, path: &str) -> (String, String, String) {
    rig.app
        .db()
        .query_row(
            "SELECT t.id, t.local_album_id, a.album_artist_id FROM local_tracks t \
             JOIN local_albums a ON a.id = t.local_album_id WHERE t.relative_path = ?1",
            [path],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// Fold the album holding `track` into `into`, as an admin does from the
/// album tools.
async fn merge_albums(rig: &CompatApp, track: &str, into: &str) {
    let admin = rig.app.login_admin().await;
    let admin = [("authorization", admin.as_str())];
    let mut selection = json!({"track_ids": [track], "target_album_id": into});
    let (status, preview) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/merge-preview",
            &admin,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    selection["preview_token"] = preview["preview_token"].clone();
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/merge",
            &admin,
            Some(selection),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Merge the artist `from` into `into`, as an admin does.
async fn merge_artists(rig: &CompatApp, from: &str, into: &str) {
    let admin = rig.app.login_admin().await;
    let admin = [("authorization", admin.as_str())];
    let mut selection = json!({"source_artist_ids": [from], "surviving_artist_id": into});
    let (status, preview) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/artists/merge-preview",
            &admin,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    selection["preview_token"] = preview["preview_token"].clone();
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/artists/merge",
            &admin,
            Some(selection),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The Jellyfin id a signed-in app is handed for the album called `name`.
async fn jellyfin_album_id(rig: &CompatApp, name: &str) -> String {
    let token = rig.jellyfin_auth();
    let (_, albums) = rig
        .app
        .call_through_busy(
            "GET",
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum&Recursive=true",
            &[("X-Emby-Authorization", token.as_str())],
            None,
        )
        .await;
    named(&albums["Items"], "Name", name)["Id"]
        .as_str()
        .expect("album id")
        .to_owned()
}

/// The Jellyfin id a signed-in app is handed for the album artist of the
/// track `track`.
async fn jellyfin_artist_id(rig: &CompatApp, track: &str) -> String {
    rig.jellyfin_ids_caught_up().await;
    let token = rig.jellyfin_auth();
    let (status, item) = rig
        .app
        .call_through_busy(
            "GET",
            &format!("/jellyfin/Items/{}", unkeyed_id("track", track)),
            &[("X-Emby-Authorization", token.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{item}");
    item["AlbumArtists"][0]["Id"]
        .as_str()
        .expect("album artist id")
        .to_owned()
}

/// The `Id` a signed-in Jellyfin app is answered for the item `id`, and
/// the ids of the tracks listed under it as a parent.
async fn jellyfin_item(rig: &CompatApp, id: &str) -> (Value, Vec<String>) {
    let token = rig.jellyfin_auth();
    let auth = [("X-Emby-Authorization", token.as_str())];
    let (status, item) = rig
        .app
        .call_through_busy("GET", &format!("/jellyfin/Items/{id}"), &auth, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{id}: {item}");
    let (_, children) = rig
        .app
        .call_through_busy(
            "GET",
            &format!("/jellyfin/Items?ParentId={id}"),
            &auth,
            None,
        )
        .await;
    let mut listed: Vec<String> = children["Items"]
        .as_array()
        .unwrap_or_else(|| panic!("{id}: {children}"))
        .iter()
        .map(|child| child["Id"].as_str().expect("child id").to_owned())
        .collect();
    listed.sort();
    (item["Id"].clone(), listed)
}

/// The Subsonic answer to `call`, which must succeed.
async fn subsonic_ok(rig: &CompatApp, call: &str) -> Value {
    let auth = rig.subsonic_auth("merged");
    let (_, body) = rig
        .app
        .call_through_busy("GET", &rest(call, &auth), &[], None)
        .await;
    let answer = &body["subsonic-response"];
    assert_eq!(answer["status"], json!("ok"), "{call}: {body}");
    answer.clone()
}

/// Every row `sql` reads, one line each, for a failure message.
fn rows_of(rig: &CompatApp, sql: &str) -> String {
    let db = rig.app.db();
    let mut statement = db.prepare(sql).expect("diagnostic query prepares");
    let width = statement.column_count();
    let read: Vec<String> = statement
        .query_map([], |row| {
            (0..width)
                .map(|at| {
                    row.get::<_, rusqlite::types::Value>(at)
                        .map(|value| format!("{value:?}"))
                })
                .collect::<rusqlite::Result<Vec<_>>>()
                .map(|cells| cells.join(" | "))
        })
        .expect("diagnostic query runs")
        .collect::<rusqlite::Result<_>>()
        .expect("diagnostic rows read");
    read.join("\n")
}

/// A player app that saved an album before it was merged into another
/// still opens it, at the album that holds it now, also after a second
/// merge and a restart. Subsonic: `getAlbum` answers the surviving album
/// with its id, `getMusicDirectory` and `getCoverArt` answer as for that
/// album's id, and starring the old id stars it. Jellyfin, signed in, for
/// both ids the album was handed out under: the item answers with the
/// current id and lists the album's tracks, also as the first request of
/// a new process; with no token it is a 401. The picture address answers
/// the keyed id as the album that holds it now, in the process that listed
/// it and as the first request after a restart, and never the unkeyed one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merged_albums_keep_their_ids_in_player_apps() {
    let mut rig = CompatApp::start("compat-merged-albums").await;
    let (airbag, ok_computer, _) = catalog_ids(&rig, "Radiohead/OK Computer/01 Airbag.flac");
    let (paranoid, _, _) = catalog_ids(&rig, "Radiohead/OK Computer/02 Paranoid Android.flac");
    let (teardrop, mezzanine, _) = catalog_ids(&rig, "Massive Attack/Mezzanine/04 Teardrop.m4a");
    let (one, achtung, _) = catalog_ids(&rig, "U2/Achtung Baby/03 One.mp3");
    let keyed = jellyfin_album_id(&rig, "Mezzanine").await;
    let unkeyed = unkeyed_id("album", &mezzanine);
    let ok_computer_id = jellyfin_album_id(&rig, "OK Computer").await;
    let achtung_id = jellyfin_album_id(&rig, "Achtung Baby").await;

    merge_albums(&rig, &teardrop, &ok_computer).await;
    let old = format!("al-{mezzanine}");
    let album = subsonic_ok(&rig, &format!("getAlbum?id={old}")).await;
    assert_eq!(album["album"]["id"], json!(format!("al-{ok_computer}")));
    let survivor = subsonic_ok(&rig, &format!("getMusicDirectory?id=al-{ok_computer}")).await;
    assert_eq!(
        subsonic_ok(&rig, &format!("getMusicDirectory?id={old}")).await,
        survivor
    );
    let auth = rig.subsonic_auth("merged");
    let cover = rig
        .app
        .raw(
            "GET",
            &rest(&format!("getCoverArt?id=al-{ok_computer}"), &auth),
            &[],
            None,
        )
        .await;
    let (status, _, bytes) = rig
        .app
        .raw(
            "GET",
            &rest(&format!("getCoverArt?id={old}"), &auth),
            &[],
            None,
        )
        .await;
    assert_eq!((status, bytes), (cover.0, cover.2));
    subsonic_ok(&rig, &format!("star?id={old}")).await;
    let starred = subsonic_ok(&rig, "getStarred2").await;
    assert_eq!(
        starred["starred2"]["album"][0]["id"],
        json!(format!("al-{ok_computer}")),
        "{starred}"
    );

    let mut tracks: Vec<String> = [&airbag, &paranoid, &teardrop]
        .iter()
        .map(|track| unkeyed_id("track", track))
        .collect();
    tracks.sort();
    for id in [&keyed, &unkeyed] {
        assert_eq!(
            jellyfin_item(&rig, id).await,
            (json!(ok_computer_id), tracks.clone())
        );
        let (status, _) = rig
            .app
            .call("GET", &format!("/jellyfin/Items/{id}"), &[], None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{id}");
    }
    let (status, _, body) = picture(&rig, &unkeyed, None).await;
    assert_eq!((status, body.len()), (StatusCode::NOT_FOUND, 0));
    // The survivor has no picture in this library, and its miss names it.
    for id in [&ok_computer_id, &keyed] {
        let (status, _, body) = picture(&rig, id, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).expect("a JSON answer"),
            json!("OK Computer does not have an image of type Primary")
        );
    }

    merge_albums(&rig, &airbag, &achtung).await;
    let album = subsonic_ok(&rig, &format!("getAlbum?id={old}")).await;
    assert_eq!(album["album"]["id"], json!(format!("al-{achtung}")));
    tracks.push(unkeyed_id("track", &one));
    tracks.sort();
    for id in [&keyed, &unkeyed] {
        rig.app = rig.app.restart().await;
        rig.jellyfin_ids_caught_up().await;
        assert_eq!(
            jellyfin_item(&rig, id).await,
            (json!(achtung_id), tracks.clone()),
            "{id} after a restart"
        );
    }
    rig.app = rig.app.restart().await;
    rig.jellyfin_ids_caught_up().await;
    let (status, _, body) = picture(&rig, &keyed, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).expect("a JSON answer"),
        json!("Achtung Baby does not have an image of type Primary")
    );
    rig.stop().await;
}

/// A player app that saved an artist before two merges in a row opens the
/// last artist through the first one's Subsonic id and Jellyfin id. An
/// album known by an alias of an older kind opens on Subsonic, while
/// Jellyfin, which never handed that alias out, has no id for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn merged_artists_and_album_aliases_open_in_player_apps() {
    let rig = CompatApp::start("compat-merged-artists").await;
    let (teardrop, _, massive_attack) =
        catalog_ids(&rig, "Massive Attack/Mezzanine/04 Teardrop.m4a");
    let (airbag, _, radiohead) = catalog_ids(&rig, "Radiohead/OK Computer/01 Airbag.flac");
    let (one, _, u2) = catalog_ids(&rig, "U2/Achtung Baby/03 One.mp3");
    let (_, bokou, _) = catalog_ids(&rig, "ユキ/望厚/01 桃源へ.flac");
    let keyed = jellyfin_artist_id(&rig, &teardrop).await;
    let radiohead_id = jellyfin_artist_id(&rig, &airbag).await;
    let u2_id = jellyfin_artist_id(&rig, &one).await;
    let old = format!("ar-{massive_attack}");

    merge_artists(&rig, &massive_attack, &radiohead).await;
    let artist = subsonic_ok(&rig, &format!("getArtist?id={old}")).await;
    assert_eq!(artist["artist"]["id"], json!(format!("ar-{radiohead}")));
    assert_eq!(jellyfin_item(&rig, &keyed).await.0, json!(radiohead_id));

    merge_artists(&rig, &radiohead, &u2).await;
    let artist = subsonic_ok(&rig, &format!("getArtist?id={old}")).await;
    assert_eq!(artist["artist"]["id"], json!(format!("ar-{u2}")));
    for id in [&keyed, &unkeyed_id("artist", &massive_attack)] {
        assert_eq!(jellyfin_item(&rig, id).await.0, json!(u2_id), "{id}");
    }

    let legacy = "8c2a6c8e-61a3-4a31-9a0f-3a4c5e6b7d80";
    rig.app
        .seed_with(
            "INSERT INTO local_album_aliases (alias, local_album_id, kind, created_at) \
             VALUES (?1, ?2, 'legacy_release_group', 1)",
            [legacy, bokou.as_str()],
        )
        .await;
    let album = subsonic_ok(&rig, &format!("getAlbum?id=al-{legacy}")).await;
    assert_eq!(album["album"]["id"], json!(format!("al-{bokou}")));
    let token = rig.jellyfin_auth();
    let (status, _) = rig
        .app
        .call(
            "GET",
            &format!("/jellyfin/Items/{}", unkeyed_id("album", legacy)),
            &[("X-Emby-Authorization", token.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.stop().await;
}

/// An artist row proven by its files to be MusicBrainz artist x merges at
/// the next scan into the row a person links to x, and a player app that
/// saved the merged artist opens the survivor: Subsonic `getArtist`
/// answers with the survivor's id, Jellyfin signed in with the survivor's
/// `Id`, and with no token it is a 401.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_artist_merged_by_its_musicbrainz_id_opens_in_player_apps() {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    const ARTIST: &str = "aaaaaaaa-0000-4000-8000-000000000001";
    let rig = CompatApp::start("compat-converged-artist").await;
    let (teardrop, _, linked) = catalog_ids(&rig, "Massive Attack/Mezzanine/04 Teardrop.m4a");
    let music = rig.app.config.root_app_dir.join("music");
    let live = music.join("MA/Live/01.flac");
    std::fs::create_dir_all(live.parent().expect("folder")).expect("folder made");
    std::fs::copy(music.join("Radiohead/OK Computer/01 Airbag.flac"), &live).expect("copied");
    let one = |value: &str| vec![value.to_owned()];
    save_tags(
        &live,
        &[
            TagEdit::verbatim(TagField::Album, one("Live")),
            TagEdit::verbatim(TagField::Artist, one("MA")),
            TagEdit::verbatim(TagField::Artists, one("MA")),
            TagEdit::verbatim(TagField::AlbumArtist, one("MA")),
            TagEdit::verbatim(TagField::AlbumArtists, one("MA")),
            TagEdit::verbatim(TagField::MusicBrainzArtistId, one(ARTIST)),
            TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, one(ARTIST)),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
        ],
    )
    .expect("copy tagged");
    rig.app.scan_library().await;
    let (live_track, _, merged) = catalog_ids(&rig, "MA/Live/01.flac");
    assert_ne!(merged, linked);
    // Jellyfin reads its ids once, so only after the new file is in.
    let saved = jellyfin_artist_id(&rig, &live_track).await;
    let survivor_id = jellyfin_artist_id(&rig, &teardrop).await;

    rig.app
        .seed_with(
            "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
             provider_artist_id, decision_source, selected_at) \
             VALUES (?1, 'musicbrainz', ?2, 'manual', 1)",
            [linked.as_str(), ARTIST],
        )
        .await;
    rig.app.scan_library().await;

    let artist = subsonic_ok(&rig, &format!("getArtist?id=ar-{merged}")).await;
    assert_eq!(
        artist["artist"]["id"],
        json!(format!("ar-{linked}")),
        "{}",
        rows_of(
            &rig,
            &format!(
                "SELECT id, display_name, retired_into_artist_id FROM local_artists \
                 WHERE id IN ('{merged}', '{linked}')"
            )
        ),
    );
    assert_eq!(jellyfin_item(&rig, &saved).await.0, json!(survivor_id));
    let (status, _) = rig
        .app
        .call("GET", &format!("/jellyfin/Items/{saved}"), &[], None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    rig.stop().await;
}

/// A track whose file was deleted while a copy of it stays, both mapped
/// to the same release track of the album's edition, continues into the
/// copy, and the id a player app saved for it opens the copy. Subsonic:
/// `getSong` answers the copy with its id, `stream` serves the copy's
/// bytes (a range too), starring the old id stars the copy and a scrobble files under
/// it. Jellyfin, signed in: the old id answers with the copy's id, also as
/// the first request of a new process, and is a 401 with no token. The
/// web reads of the track and its stream, GET and HEAD, follow it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_continued_track_opens_by_its_old_id() {
    let mut rig = CompatApp::start("compat-continued-track").await;
    let (old, album, _) = catalog_ids(&rig, "U2/Achtung Baby/03 One.mp3");
    let music = rig.app.config.root_app_dir.join("music");
    std::fs::copy(
        music.join("U2/Achtung Baby/03 One.mp3"),
        music.join("U2/Achtung Baby/03 One (copy).mp3"),
    )
    .expect("copied");
    rig.app.scan_library().await;
    let (copy, copy_album, _) = catalog_ids(&rig, "U2/Achtung Baby/03 One (copy).mp3");
    assert_eq!(copy_album, album);
    let release = "33333333-3333-4333-8333-333333333333";
    rig.app
        .seed(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at) \
             VALUES ('{album}', 'musicbrainz', 'rg-3', '{release}', 'manual', 1) \
             ON CONFLICT (local_album_id, provider) DO UPDATE SET \
             release_mbid = excluded.release_mbid, decision_source = 'manual'; \
             DELETE FROM library_album_match_state WHERE local_album_id = '{album}'; \
             INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
             VALUES ('{old}', 'musicbrainz', 'rec-one', '{release}', 'rt-one', 'manual', 1), \
             ('{copy}', 'musicbrainz', 'rec-one', '{release}', 'rt-one', 'manual', 1) \
             ON CONFLICT (local_track_id, provider) DO UPDATE SET \
             release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid;"
        ))
        .await;
    let bytes = rig.file("one");
    std::fs::remove_file(music.join("U2/Achtung Baby/03 One.mp3")).expect("original deleted");
    rig.app.scan_library().await;

    let (_, answer) = rig
        .app
        .call(
            "GET",
            &rest(
                &format!("getSong?id=tr-{old}"),
                &rig.subsonic_auth("merged"),
            ),
            &[],
            None,
        )
        .await;
    assert_eq!(
        answer["subsonic-response"]["status"],
        json!("ok"),
        "{answer}\ntracks:\n{}\naliases:\n{}",
        rows_of(
            &rig,
            &format!("SELECT id, availability FROM local_tracks WHERE local_album_id = '{album}'")
        ),
        rows_of(
            &rig,
            "SELECT alias, local_track_id FROM local_track_aliases"
        ),
    );
    let song = &answer["subsonic-response"];
    assert_eq!(song["song"]["id"], json!(format!("tr-{copy}")), "{song}");
    let auth = rig.subsonic_auth("merged");
    let (status, headers, body) = rig
        .app
        .raw(
            "GET",
            &rest(&format!("stream?id=tr-{old}"), &auth),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header_str(&headers, "content-length"),
        bytes.len().to_string()
    );
    assert_eq!(body, bytes);
    let (status, _, body) = rig
        .app
        .raw(
            "GET",
            &rest(&format!("stream?id=tr-{old}"), &auth),
            &[("Range", "bytes=0-49")],
            None,
        )
        .await;
    assert_eq!(
        (status, body.as_slice()),
        (StatusCode::PARTIAL_CONTENT, &bytes[..50])
    );
    subsonic_ok(&rig, &format!("star?id=tr-{old}")).await;
    let starred = subsonic_ok(&rig, "getStarred2").await;
    assert_eq!(
        starred["starred2"]["song"][0]["id"],
        json!(format!("tr-{copy}")),
        "{starred}"
    );
    subsonic_ok(&rig, &format!("scrobble?id=tr-{old}&submission=true")).await;
    let filed: (i64, i64) = rig
        .app
        .db()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM library_play_history WHERE local_track_id = ?1), \
             (SELECT COUNT(*) FROM library_play_history WHERE local_track_id = ?2)",
            [&copy, &old],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("plays read");
    assert_eq!(filed, (1, 0));

    let admin = rig.app.login_admin().await;
    let admin = [("authorization", admin.as_str())];
    let (status, _, body) = rig
        .app
        .raw("GET", &format!("/api/v3/stream/local/{old}"), &admin, None)
        .await;
    assert_eq!((status, body), (StatusCode::OK, bytes.clone()));
    let (status, headers, body) = rig
        .app
        .raw("HEAD", &format!("/api/v3/stream/local/{old}"), &admin, None)
        .await;
    assert_eq!((status, body.len()), (StatusCode::OK, 0));
    assert_eq!(
        header_str(&headers, "content-length"),
        bytes.len().to_string()
    );

    let (old_id, copy_id) = (unkeyed_id("track", &old), unkeyed_id("track", &copy));
    assert_eq!(jellyfin_item(&rig, &old_id).await.0, json!(copy_id));
    rig.app = rig.app.restart().await;
    rig.jellyfin_ids_caught_up().await;
    assert_eq!(
        jellyfin_item(&rig, &old_id).await.0,
        json!(copy_id),
        "after a restart"
    );
    let (status, _) = rig
        .app
        .call("GET", &format!("/jellyfin/Items/{old_id}"), &[], None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    rig.stop().await;
}

/// One Subsonic call as `auth`, answered 200: its `subsonic-response`.
async fn subsonic(rig: &CompatApp, call: &str, auth: &str) -> Value {
    let (status, body) = rig
        .app
        .call_through_busy("GET", &rest(call, auth), &[], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{call}: {body}");
    body["subsonic-response"].clone()
}

/// `(userRating, averageRating)` of a song or album, null where absent.
async fn ratings(rig: &CompatApp, call: &str, key: &str, auth: &str) -> (Value, Value) {
    let item = &subsonic(rig, call, auth).await[key];
    (item["userRating"].clone(), item["averageRating"].clone())
}

/// A rating set in a Subsonic app is the user's own: another user sees
/// their own, and an average that counts both. It survives a restart, 0
/// clears it, and a merged album's ratings move to the album it went
/// into, where a user who rated both keeps the survivor's. A rating on an
/// unknown id is 70, and nothing is stored without sign-in or with a
/// wrong password (40). A rated album that is gone leaves the highest
/// list's pages full.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subsonic_ratings_are_per_user_and_follow_a_merge() {
    let mut rig = CompatApp::start("compat-ratings").await;
    let mine = rig.subsonic_auth("ratings");
    let login = rig.app.login_user("listener").await;
    let theirs = format!(
        "u=listener&p={}&v=1.16.1&c=ratings&f=json",
        rig.app_password(&login.authorization).await
    );
    let all = subsonic(&rig, "search3?query=&songCount=500", &mine).await;
    let song = |title: &str, key: &str| -> String {
        all["searchResult3"]["song"]
            .as_array()
            .expect("songs")
            .iter()
            .find(|song| song["title"] == title)
            .expect("the song")[key]
            .as_str()
            .expect("an id")
            .to_owned()
    };
    let (track, kept, merged) = (
        song("Airbag", "id"),
        song("Airbag", "albumId"),
        song("Teardrop", "albumId"),
    );
    let teardrop = song("Teardrop", "id");
    let rate = |id: &str, rating: u8| format!("setRating?id={id}&rating={rating}");
    let ok = |answer: &Value| assert_eq!(answer["status"], "ok", "{answer}");
    let get_song = format!("getSong?id={track}");

    ok(&subsonic(&rig, &rate(&track, 4), &mine).await);
    ok(&subsonic(&rig, &rate(&track, 2), &theirs).await);
    assert_eq!(
        ratings(&rig, &get_song, "song", &mine).await,
        (json!(4), json!(3))
    );
    assert_eq!(
        ratings(&rig, &get_song, "song", &theirs).await,
        (json!(2), json!(3))
    );
    ok(&subsonic(&rig, &rate(&track, 0), &theirs).await);
    assert_eq!(
        ratings(&rig, &get_song, "song", &mine).await,
        (json!(4), json!(4))
    );
    assert_eq!(
        ratings(&rig, &get_song, "song", &theirs).await,
        (Value::Null, json!(4))
    );

    rig.app = rig.app.restart().await;
    assert_eq!(
        ratings(&rig, &get_song, "song", &mine).await,
        (json!(4), json!(4)),
        "after a restart"
    );

    let refused = subsonic(&rig, &rate("tr-no-such-track", 3), &mine).await;
    assert_eq!(refused["error"]["code"], 70, "{refused}");
    let (status, anonymous) = rig
        .app
        .call(
            "GET",
            &format!(
                "/subsonic/rest/{}&v=1.16.1&c=ratings&f=json",
                rate(&kept, 1)
            ),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{anonymous}");
    assert_eq!(
        anonymous["subsonic-response"]["error"]["code"], 10,
        "{anonymous}"
    );
    let wrong = theirs.replacen("&p=", "&p=wrong", 1);
    let refused = subsonic(&rig, &rate(&kept, 1), &wrong).await;
    assert_eq!(refused["error"]["code"], 40, "{refused}");
    let stored: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_user_ratings WHERE item_id = ?1",
            [&kept[3..]],
            |row| row.get(0),
        )
        .expect("ratings read");
    assert_eq!(stored, 0, "no rating without sign-in");

    ok(&subsonic(&rig, &rate(&merged, 2), &mine).await);
    ok(&subsonic(&rig, &rate(&merged, 3), &theirs).await);
    ok(&subsonic(&rig, &rate(&kept, 5), &theirs).await);
    let local = |id: &str| id[3..].to_owned();
    let admin = rig.app.login_admin().await;
    let headers = [("authorization", admin.as_str())];
    let selection = json!({"track_ids": [local(&teardrop)], "target_album_id": local(&kept)});
    let (status, preview) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/merge-preview",
            &headers,
            Some(selection.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let mut apply = selection;
    apply["preview_token"] = preview["preview_token"].clone();
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/library/albums/merge",
            &headers,
            Some(apply),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let get_album = format!("getAlbum?id={kept}");
    assert_eq!(
        ratings(&rig, &get_album, "album", &mine).await,
        (json!(2), json!(3.5))
    );
    assert_eq!(
        ratings(&rig, &get_album, "album", &theirs).await,
        (json!(5), json!(3.5))
    );
    let highest = subsonic(&rig, "getAlbumList2?type=highest", &mine).await;
    assert_eq!(highest["albumList2"]["album"][0]["id"], json!(kept));
    rig.app
        .seed_with(
            "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
             SELECT user_id, 'album', 'album-gone', 5, rated_at FROM catalog_user_ratings \
             WHERE item_id = ?1 AND rating = 2",
            [local(&kept)],
        )
        .await;
    let page = subsonic(&rig, "getAlbumList2?type=highest&size=1", &mine).await;
    assert_eq!(
        page["albumList2"]["album"],
        json!([highest["albumList2"]["album"][0]]),
        "a gone album leaves the page full"
    );
    let left: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_user_ratings WHERE item_id = ?1",
            [local(&merged)],
            |row| row.get(0),
        )
        .expect("ratings read");
    assert_eq!(left, 0);
    rig.stop().await;
}

/// The player's web session: the account `login_user` made, signed in again.
async fn player_web_session(rig: &CompatApp) -> String {
    let (status, body) = rig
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
    assert_eq!(status, StatusCode::OK, "{body}");
    format!("Bearer {}", body["token"].as_str().expect("session token"))
}

/// One web rating call as `session`: its status and answer.
async fn rate_on_web(
    rig: &CompatApp,
    session: &str,
    kind: &str,
    id: &str,
    rating: u8,
) -> (StatusCode, Value) {
    rig.app
        .call(
            "PUT",
            &format!("/api/v3/ratings/{kind}/{id}"),
            &[("authorization", session)],
            Some(json!({ "rating": rating })),
        )
        .await
}

/// The web lookup of `ids` (album, track, artist) as `session`.
async fn web_ratings(rig: &CompatApp, session: &str, ids: [&str; 3]) -> Value {
    let (status, body) = rig
        .app
        .call(
            "POST",
            "/api/v3/ratings/lookup",
            &[("authorization", session)],
            Some(json!({
                "album_ids": [ids[0]],
                "track_ids": [ids[1]],
                "artist_ids": [ids[2]],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// One web favourite call as `session`: its status and answer.
async fn favorite_on_web(
    rig: &CompatApp,
    session: &str,
    kind: &str,
    id: &str,
    favorited: bool,
) -> (StatusCode, Value) {
    rig.app
        .call(
            "PUT",
            &format!("/api/v3/favorites/{kind}/{id}"),
            &[("authorization", session)],
            Some(json!({ "favorited": favorited })),
        )
        .await
}

/// A rating set on the web is the one a Subsonic app shows, and the other
/// way round. Each user, the admin included, sees only their own; 0
/// clears; a bad rating or kind is a 400 and an unknown id a 404 that
/// stores nothing. A heart set on the web is the star a Subsonic app
/// shows, and the web's favourites list holds it; an unknown id is a 404
/// that stores nothing. A merged album's old id rates and hearts the album
/// it went into. An app's track rating follows the sharing switch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_and_subsonic_apps_share_ratings_and_favorites() {
    let rig = CompatApp::start("compat-web-ratings").await;
    let (track, album, artist) = catalog_ids(&rig, "Radiohead/OK Computer/01 Airbag.flac");
    let (teardrop, mezzanine, _) = catalog_ids(&rig, "Massive Attack/Mezzanine/04 Teardrop.m4a");
    let mine = rig.subsonic_auth("web-ratings");
    let web = player_web_session(&rig).await;
    let ids = [album.as_str(), track.as_str(), artist.as_str()];
    let get_song = format!("getSong?id=tr-{track}");
    let none = json!({"albums": {}, "tracks": {}, "artists": {}});

    // Ratings.
    let (status, body) = rate_on_web(&rig, &web, "track", &track, 4).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"kind": "track", "item_id": track, "rating": 4, "recording_copy_ids": []})
    );
    assert_eq!(
        subsonic(&rig, &get_song, &mine).await["song"]["userRating"],
        4
    );

    let set = subsonic(&rig, &format!("setRating?id=al-{album}&rating=3"), &mine).await;
    assert_eq!(set["status"], "ok", "{set}");
    assert_eq!(
        web_ratings(&rig, &web, ids).await,
        json!({"albums": {(album.as_str()): 3}, "tracks": {(track.as_str()): 4}, "artists": {}})
    );
    let (status, body) = rate_on_web(&rig, &web, "artist", &artist, 5).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer = subsonic(&rig, &format!("getArtist?id=ar-{artist}"), &mine).await;
    assert_eq!(answer["artist"]["userRating"], 5, "{answer}");

    let theirs = rig.app.login_user("listener").await.authorization;
    assert_eq!(web_ratings(&rig, &theirs, ids).await, none);
    let (status, body) = rate_on_web(&rig, &theirs, "track", &track, 2).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(web_ratings(&rig, &web, ids).await["tracks"][&track], 4);
    let admin = rig.app.login_admin().await;
    assert_eq!(web_ratings(&rig, &admin, ids).await, none);

    let (status, body) = rate_on_web(&rig, &web, "track", &track, 0).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rating"], 0);
    assert_eq!(
        subsonic(&rig, &get_song, &mine).await["song"]["userRating"],
        Value::Null
    );
    assert_eq!(web_ratings(&rig, &web, ids).await["tracks"], json!({}));

    let (status, body) = rate_on_web(&rig, &web, "track", &track, 6).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = rate_on_web(&rig, &web, "playlist", &track, 3).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = rate_on_web(&rig, &web, "track", "no-such-track", 3).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let stored: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_user_ratings WHERE item_id = 'no-such-track'",
            [],
            |row| row.get(0),
        )
        .expect("ratings read");
    assert_eq!(stored, 0);

    // Favourites.
    let starred =
        || async { subsonic(&rig, "getStarred2", &mine).await["starred2"]["album"].clone() };
    let (status, body) = favorite_on_web(&rig, &web, "album", &album, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"kind": "album", "item_id": album, "favorited": true})
    );
    assert_eq!(starred().await[0]["id"], json!(format!("al-{album}")));
    let (status, listed) = rig
        .app
        .call(
            "GET",
            "/api/v3/library/albums?favorites=true",
            &[("authorization", web.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed["total"], 1, "{listed}");
    assert_eq!(listed["items"][0]["id"], json!(album), "{listed}");
    assert_eq!(listed["items"][0]["favorite"], true, "{listed}");

    for kind in ["album", "artist", "track"] {
        let (status, body) = favorite_on_web(&rig, &web, kind, "no-such-item", true).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{kind}: {body}");
    }
    let stored: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_user_favorites WHERE item_id = 'no-such-item'",
            [],
            |row| row.get(0),
        )
        .expect("favourites read");
    assert_eq!(stored, 0);

    // A merged album's old id.
    merge_albums(&rig, &teardrop, &album).await;
    let (status, body) = rate_on_web(&rig, &web, "album", &mezzanine, 2).await;
    assert_eq!(status, StatusCode::OK, "rating: {body}");
    assert_eq!(body["item_id"], json!(album), "rating");
    let survivor = subsonic(&rig, &format!("getAlbum?id=al-{album}"), &mine).await;
    assert_eq!(survivor["album"]["userRating"], 2, "{survivor}");
    let (status, body) = favorite_on_web(&rig, &web, "album", &mezzanine, false).await;
    assert_eq!(status, StatusCode::OK, "favourite: {body}");
    assert_eq!(body["item_id"], json!(album), "favourite");
    let left = starred().await;
    assert!(left.as_array().is_none_or(Vec::is_empty), "{left}");

    // An app's track rating follows the web's sharing switch: off, it rates
    // the one file; on, every verified copy of the recording.
    let (android, _, _) = catalog_ids(&rig, "Radiohead/OK Computer/02 Paranoid Android.flac");
    rig.app
        .seed(format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at) \
             VALUES ('{album}', 'musicbrainz', 'rg-ok', 'r-ok', 'manual', 1) \
             ON CONFLICT (local_album_id, provider) DO UPDATE SET \
             release_mbid = excluded.release_mbid, decision_source = 'manual'; \
             DELETE FROM library_album_match_state WHERE local_album_id = '{album}'; \
             INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
             VALUES ('{track}', 'musicbrainz', 'dddddddd-0000-4000-8000-000000000001', \
             'r-ok', 'rt-1', 'manual', 1), ('{android}', 'musicbrainz', \
             'dddddddd-0000-4000-8000-000000000001', 'r-ok', 'rt-2', 'manual', 1) \
             ON CONFLICT (local_track_id, provider) DO UPDATE SET \
             recording_mbid = excluded.recording_mbid, release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid;"
        ))
        .await;
    let copy_rating = || async {
        subsonic(&rig, &format!("getSong?id=tr-{android}"), &mine).await["song"]["userRating"]
            .clone()
    };
    let set = subsonic(&rig, &format!("setRating?id=tr-{track}&rating=3"), &mine).await;
    assert_eq!(set["status"], "ok", "{set}");
    assert_eq!(copy_rating().await, Value::Null, "sharing off");
    let (status, body) = rig
        .app
        .call(
            "PUT",
            "/api/v3/me/rating-sharing",
            &[("authorization", web.as_str())],
            Some(json!({"enabled": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Turning it on converges the copies in the background first.
    rig.app
        .until("the copies converge", || async {
            (copy_rating().await == 3).then_some(())
        })
        .await;
    let set = subsonic(&rig, &format!("setRating?id=tr-{track}&rating=5"), &mine).await;
    assert_eq!(set["status"], "ok", "{set}");
    assert_eq!(copy_rating().await, 5, "sharing on");
    rig.stop().await;
}

/// LRCLIB as the lyrics lookup sees it, counting every lookup: its recorded
/// found answer for "Paranoid Android", its recorded 404 for anything else.
async fn counted_lyrics_server() -> (
    String,
    droppedneedle_testkit::usenet::ServerGuard,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use axum::extract::Query;
    use axum::http::header::CONTENT_TYPE;
    use axum::response::IntoResponse;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let asked = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let get = move |Query(query): Query<HashMap<String, String>>| {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            if query.get("track_name").map(String::as_str) != Some("Paranoid Android") {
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
        }
    };
    let router = axum::Router::new().route("/lrclib/api/get", axum::routing::get(get));
    let (base, server) = droppedneedle_testkit::usenet::serve_loopback(router)
        .await
        .expect("lyrics server starts");
    (base, server, asked)
}

/// Lyrics a file carries come first, and only those tracks are marked.
/// With a `.lrc` beside Airbag, Jellyfin lists Airbag with lyrics and a
/// `Lyric` stream and Paranoid Android with neither; Airbag's lyrics come
/// from its file on both protocols, with no online lookup, and listing
/// never looks anything up. Paranoid Android's come from LRCLIB while the
/// lookup is on, after exactly one lookup. With it off, Airbag still reads
/// from its file and Paranoid Android gets Jellyfin's 404, with no lookup.
/// The address needs sign-in like the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lyrics_come_from_the_file_first() {
    use std::sync::atomic::Ordering;

    let (lrclib, server, asked) = counted_lyrics_server().await;
    let rig = CompatApp::start_as_recorded(
        "compat-lyrics",
        crate::common::outbound_at(&lrclib),
        "jellyfin-10.10.6-lyrics",
    )
    .await;
    // The lookup skips a track shorter than a second, as every fixture is.
    rig.app
        .seed(
            "UPDATE local_tracks SET duration_seconds = 200 \
             WHERE relative_path = 'Radiohead/OK Computer/02 Paranoid Android.flac'",
        )
        .await;
    rig.set_lyrics_lookup(true).await;
    rig.wait_for_lyrics_mark("Airbag").await;

    let token = rig.jellyfin_auth();
    let auth = [("X-Emby-Authorization", token.as_str())];
    let app = &rig.app;
    let get = move |uri: String| async move { app.call("GET", &uri, &auth, None).await };
    let (_, tracks) = get("/jellyfin/Items?Recursive=true&IncludeItemTypes=Audio".to_owned()).await;
    let airbag = named(&tracks["Items"], "Name", "Airbag");
    let album = airbag["AlbumId"].as_str().expect("album id").to_owned();
    let airbag = airbag["Id"].as_str().expect("track id").to_owned();
    let paranoid = named(&tracks["Items"], "Name", "Paranoid Android")["Id"]
        .as_str()
        .expect("track id")
        .to_owned();

    let (status, listed) = get(format!("/jellyfin/Items?ParentId={album}")).await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        named(&listed["Items"], "Name", "Airbag")["HasLyrics"],
        json!(true)
    );
    assert_eq!(
        named(&listed["Items"], "Name", "Paranoid Android")["HasLyrics"],
        json!(false)
    );
    for (id, streams) in [
        (&airbag, json!(["Audio", "Lyric"])),
        (&paranoid, json!(["Audio"])),
    ] {
        let (status, info) = rig
            .app
            .call(
                "POST",
                &format!("/jellyfin/Items/{id}/PlaybackInfo"),
                &auth,
                Some(json!({"UserId": rig.user_id, "DeviceProfile": {}})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{info}");
        let types: Vec<Value> = info["MediaSources"][0]["MediaStreams"]
            .as_array()
            .expect("streams")
            .iter()
            .map(|stream| stream["Type"].clone())
            .collect();
        assert_eq!(json!(types), streams, "{id}");
    }

    let from_file = json!({
        "Metadata": {"IsSynced": true},
        "Lyrics": [
            {"Text": "Paper lanterns over the quiet field", "Start": 0},
            {"Text": "Velvet engines hum a borrowed tune", "Start": 4_000_000},
            {"Text": "", "Start": 8_000_000},
            {"Text": "Every window counts the passing moon", "Start": 12_000_000},
        ],
    });
    let (status, lyrics) = get(format!("/jellyfin/Audio/{airbag}/Lyrics")).await;
    assert_eq!((status, &lyrics), (StatusCode::OK, &from_file));
    let player = rig.subsonic_auth("lyrics");
    let found = subsonic(&rig, "search3?query=Airbag&songCount=1", &player).await;
    let song = found["searchResult3"]["song"][0]["id"]
        .as_str()
        .expect("song id")
        .to_owned();
    let answer = subsonic(&rig, &format!("getLyricsBySongId?id={song}"), &player).await;
    let structured = &answer["lyricsList"]["structuredLyrics"];
    assert_eq!(structured.as_array().map(Vec::len), Some(1), "{structured}");
    assert_eq!(structured[0]["synced"], json!(true));
    assert_eq!(
        structured[0]["line"][1],
        json!({"value": "Velvet engines hum a borrowed tune", "start": 400})
    );
    assert_eq!(
        asked.load(Ordering::SeqCst),
        0,
        "file lyrics and lists never look up"
    );

    let (status, lyrics) = get(format!("/jellyfin/Audio/{paranoid}/Lyrics")).await;
    assert_eq!(status, StatusCode::OK, "{lyrics}");
    assert_eq!(
        lyrics["Lyrics"],
        json!([
            {"Text": "First line of the song", "Start": 1_500_000},
            {"Text": "Second line of the song", "Start": 71_300_000},
        ])
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    rig.set_lyrics_lookup(false).await;
    let (status, lyrics) = get(format!("/jellyfin/Audio/{airbag}/Lyrics")).await;
    assert_eq!((status, &lyrics), (StatusCode::OK, &from_file));
    let (status, missing) = get(format!("/jellyfin/Audio/{paranoid}/Lyrics")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(
        (&missing["title"], &missing["status"]),
        (&json!("Not Found"), &json!(404))
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1, "no lookup while it is off");

    let (status, _) = rig
        .app
        .call(
            "GET",
            &format!("/jellyfin/Audio/{airbag}/Lyrics"),
            &[],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    rig.stop().await;
    server.abort();
}

/// A Jellyfin GET as the app with `auth` sends it, answered 200.
async fn jellyfin_get(rig: &CompatApp, auth: &str, uri: &str) -> Value {
    let (status, body) = rig
        .app
        .call_through_busy("GET", uri, &[("X-Emby-Authorization", auth)], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    body
}

/// The names a Jellyfin list holds, in its order.
async fn jellyfin_names(rig: &CompatApp, auth: &str, uri: &str) -> Vec<String> {
    jellyfin_get(rig, auth, uri).await["Items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["Name"].as_str().expect("a name").to_owned())
        .collect()
}

/// `(Played, PlayCount, has a LastPlayedDate)` of one item's `UserData`.
fn play_state(user_data: &Value) -> (Value, Value, bool) {
    (
        user_data["Played"].clone(),
        user_data["PlayCount"].clone(),
        user_data["LastPlayedDate"].is_string(),
    )
}

/// Marking played and unplayed in Finamp (legacy paths) and Jellify
/// (modern routes) is kept for the caller alone, whoever the path or a
/// `userId` names, and only Jellyfin answers weigh it. A track marked
/// unplayed counts only its later plays, and a track marked played with
/// none counts once, newest in the history sort. One played track does not
/// make a two-track album played; marking the album marks both, and
/// unmarking it unmarks both. The play history, Subsonic's play counts and
/// the other user's answers stay as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_played_marks_are_the_callers_and_leave_plays_alone() {
    let rig = CompatApp::start("compat-played-marks").await;
    let client = |name: &str, device: &str, token: &str| {
        format!(
            "MediaBrowser Client=\"{name}\", Device=\"{device}\", DeviceId=\"{device}\", \
             Token=\"{token}\""
        )
    };
    let finamp = client("Finamp", "pixel", &rig.secret);
    let jellify = client("Jellify", "iphone", &rig.secret);
    let subsonic_auth = rig.subsonic_auth("marks");
    let login = rig.app.login_user("bystander").await;
    let other = client(
        "Finamp",
        "tablet",
        &rig.app_password(&login.authorization).await,
    );
    let other_id = jellyfin_get(&rig, &other, "/jellyfin/Users/Me").await["Id"]
        .as_str()
        .expect("the other user's id")
        .to_owned();

    let tracks_uri = "/jellyfin/Items?Recursive=true&IncludeItemTypes=Audio";
    let tracks = jellyfin_get(&rig, &finamp, tracks_uri).await;
    let jf_track = |title: &str| {
        named(&tracks["Items"], "Name", title)["Id"]
            .as_str()
            .expect("a track id")
            .to_owned()
    };
    let (one, teardrop, airbag, paranoid) = (
        jf_track("One"),
        jf_track("Teardrop"),
        jf_track("Airbag"),
        jf_track("Paranoid Android"),
    );
    let ok_computer = named(&tracks["Items"], "Name", "Airbag")["AlbumId"]
        .as_str()
        .expect("the album id")
        .to_owned();
    let songs = subsonic(&rig, "search3?query=&songCount=500", &subsonic_auth).await;
    let song = |title: &str| {
        named(&songs["searchResult3"]["song"], "title", title)["id"]
            .as_str()
            .expect("a song id")
            .to_owned()
    };
    let state = |auth: &str, id: &str| {
        let (rig, auth, uri) = (&rig, auth.to_owned(), format!("/jellyfin/Items/{id}"));
        async move { play_state(&jellyfin_get(rig, &auth, &uri).await["UserData"]) }
    };
    let watched = [&one, &teardrop, &airbag, &paranoid, &ok_computer];
    let mut bystander = Vec::new();
    for id in watched {
        bystander.push(state(&other, id).await);
    }
    let plays = || -> i64 {
        rig.app
            .db()
            .query_row("SELECT COUNT(*) FROM library_play_history", [], |row| {
                row.get(0)
            })
            .expect("plays count")
    };
    let now_ms = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("a clock after 1970")
            .as_millis() as i64
    };
    // A play from a Subsonic app `ago` seconds back, waited for.
    let scrobble = |title: &str, ago: i64| {
        let call = format!(
            "scrobble?id={}&submission=true&time={}",
            song(title),
            now_ms() - ago * 1000
        );
        let (rig, auth) = (&rig, subsonic_auth.clone());
        async move {
            let before = plays();
            assert_eq!(subsonic(rig, &call, &auth).await["status"], "ok");
            rig.app
                .until("the play is recorded", || async {
                    (plays() > before).then_some(())
                })
                .await;
        }
    };
    let mark = |auth: &str, method: &str, uri: String| {
        let (rig, auth, method) = (&rig, auth.to_owned(), method.to_owned());
        async move {
            let (status, answer) = rig
                .app
                .call(
                    &method,
                    &uri,
                    &[("X-Emby-Authorization", auth.as_str())],
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{method} {uri}: {answer}");
            play_state(&answer)
        }
    };
    let subsonic_plays = |title: &str| {
        let (rig, call, auth) = (
            &rig,
            format!("getSong?id={}", song(title)),
            subsonic_auth.clone(),
        );
        async move { subsonic(rig, &call, &auth).await["song"]["playCount"].clone() }
    };
    let played = (json!(true), json!(1), true);
    let unplayed = (json!(false), json!(0), false);

    // A track with a play, marked unplayed in Finamp on a path naming the
    // other user: the mark is the caller's, and the play is kept.
    scrobble("One", 3600).await;
    assert_eq!(state(&finamp, &one).await, played);
    let recorded = plays();
    let answer = mark(
        &finamp,
        "DELETE",
        format!("/jellyfin/Users/{other_id}/PlayedItems/{one}"),
    )
    .await;
    assert_eq!(answer, unplayed);
    assert_eq!(state(&finamp, &one).await, unplayed);
    let filtered = |filter: &str| format!("{tracks_uri}&Filters={filter}");
    assert!(
        !jellyfin_names(&rig, &finamp, &filtered("IsPlayed"))
            .await
            .contains(&"One".to_owned())
    );
    assert!(
        jellyfin_names(&rig, &finamp, &filtered("IsUnplayed"))
            .await
            .contains(&"One".to_owned())
    );
    assert_eq!(plays(), recorded);
    assert_eq!(subsonic_plays("One").await, json!(1));

    // A stop after the mark counts again. A mark and a play both read the
    // clock, a play in whole seconds, so the mark moves back a minute.
    rig.app
        .seed("UPDATE catalog_user_play_marks SET marked_unplayed_at = marked_unplayed_at - 60000")
        .await;
    let (status, _) = rig
        .app
        .call(
            "POST",
            "/jellyfin/Sessions/Playing/Stopped",
            &[("X-Emby-Authorization", finamp.as_str())],
            Some(json!({"ItemId": one})),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    rig.app
        .until("the stop counts", || async {
            (state(&finamp, &one).await.1 == json!(1)).then_some(())
        })
        .await;
    assert_eq!(state(&finamp, &one).await, played);

    // A track never played, marked played in Jellify with another user's
    // id as `userId`: one play, dated now, ahead of a play two hours old.
    scrobble("Song A", 7200).await;
    let recorded = plays();
    let teardrop_plays = subsonic_plays("Teardrop").await;
    let answer = mark(
        &jellify,
        "POST",
        format!("/jellyfin/UserPlayedItems/{teardrop}?userId={other_id}"),
    )
    .await;
    assert_eq!(answer, played);
    assert_eq!(state(&jellify, &teardrop).await, played);
    let recent = jellyfin_names(
        &rig,
        &jellify,
        &format!("{tracks_uri}&SortBy=DatePlayed&SortOrder=Descending"),
    )
    .await;
    let at = |title: &str| {
        recent
            .iter()
            .position(|name| name == title)
            .expect("listed")
    };
    assert!(at("Teardrop") < at("Song A"), "{recent:?}");
    assert_eq!(plays(), recorded);
    assert_eq!(subsonic_plays("Teardrop").await, teardrop_plays);

    // One of the album's two tracks played: the album is not played. The
    // album marked played marks both, and unmarked, unmarks both.
    scrobble("Airbag", 3600).await;
    let recorded = plays();
    let albums_uri = "/jellyfin/Items?Recursive=true&IncludeItemTypes=MusicAlbum";
    let albums = |filter: &str| {
        let (rig, uri) = (&rig, format!("{albums_uri}&Filters={filter}"));
        let auth = finamp.clone();
        async move { jellyfin_names(rig, &auth, &uri).await }
    };
    let ok = "OK Computer".to_owned();
    assert_eq!(state(&finamp, &ok_computer).await.0, json!(false));
    assert!(!albums("IsPlayed").await.contains(&ok));
    assert!(albums("IsUnplayed").await.contains(&ok));
    let answer = mark(
        &finamp,
        "POST",
        format!("/jellyfin/Users/{other_id}/PlayedItems/{ok_computer}"),
    )
    .await;
    assert_eq!(answer.0, json!(true));
    assert_eq!(state(&finamp, &ok_computer).await.0, json!(true));
    for track in [&airbag, &paranoid] {
        assert_eq!(state(&finamp, track).await, played);
    }
    assert!(albums("IsPlayed").await.contains(&ok));
    let answer = mark(
        &jellify,
        "DELETE",
        format!("/jellyfin/UserPlayedItems/{ok_computer}"),
    )
    .await;
    assert_eq!(answer, unplayed);
    for item in [&ok_computer, &airbag, &paranoid] {
        assert_eq!(state(&jellify, item).await, unplayed);
    }
    assert!(!albums("IsPlayed").await.contains(&ok));
    assert_eq!(plays(), recorded);
    assert_eq!(subsonic_plays("Airbag").await, json!(1));
    assert_eq!(subsonic_plays("One").await, json!(2));

    // The other user saw none of it.
    for (id, before) in watched.into_iter().zip(&bystander) {
        assert_eq!(&state(&other, id).await, before, "{id}");
    }
    assert!(
        jellyfin_names(&rig, &other, &filtered("IsPlayed"))
            .await
            .is_empty()
    );
    rig.stop().await;
}

/// An artist starred in an app is a seed in its person's next taste
/// build, as a heart from the web UI is. The library's tracks of their
/// weekly set reach their apps as "This week's set", made by the app and
/// read-only, listed for nobody else, and gone after "Forget my history".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_stars_are_taste_and_the_set_reaches_its_owners_apps() {
    const RADIOHEAD: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    const MEZZANINE: &str = "6ee4a7b4-1f2c-3d5e-8a9b-0c1d2e3f4a5b";
    const MASSIVE_ATTACK: &str = "10adbe5e-a2c0-4bf3-8249-2b4cbf6e6ca8";
    const SET_NAME: &str = "This week's set";
    let rig = CompatApp::start("compat-discover-apps").await;
    let auth = rig.subsonic_auth("journey");
    let alice: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE username = ?1",
            [PLAYER],
            |row| row.get(0),
        )
        .expect("the player's account");
    rig.app
        .seed(format!(
            "INSERT OR REPLACE INTO local_artist_external_identities \
             (local_artist_id, provider, provider_artist_id, decision_source, selected_at) \
             SELECT id, 'musicbrainz', '{RADIOHEAD}', 'manual', 1000 FROM local_artists \
             WHERE display_name = 'Radiohead';
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) \
             SELECT id, 'musicbrainz', '{MEZZANINE}', 'manual', 1 FROM local_albums \
             WHERE title = 'Mezzanine';"
        ))
        .await;

    let seeded = || {
        rig.app
            .db()
            .query_row(
                "SELECT COALESCE(MAX(is_seed), 0) FROM catalog_taste_artists \
                 WHERE user_id = ?1 AND artist_mbid_lower = ?2",
                [alice.as_str(), RADIOHEAD],
                |row| row.get::<_, i64>(0),
            )
            .expect("taste rows read")
            == 1
    };
    let rebuild = || async {
        rig.app
            .state()
            .catalog
            .discover
            .taste
            .run_once(&alice, |_| Ok(()))
            .await
            .expect("the taste build runs");
    };
    rebuild().await;
    assert!(!seeded(), "Radiohead is no seed before the star");
    let artists = subsonic(&rig, "getArtists", &auth).await;
    let radiohead = artists["artists"]["index"]
        .as_array()
        .expect("index")
        .iter()
        .flat_map(|index| index["artist"].as_array().cloned().unwrap_or_default())
        .find(|artist| artist["name"] == "Radiohead")
        .expect("Radiohead listed")["id"]
        .as_str()
        .expect("artist id")
        .to_owned();
    let starred = subsonic(&rig, &format!("star?artistId={radiohead}"), &auth).await;
    assert_eq!(starred["status"], "ok", "{starred}");
    rebuild().await;
    assert!(seeded(), "the star made Radiohead a seed");

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after 1970")
        .as_millis() as i64;
    let week_start = now_ms - 86_400_000;
    rig.app
        .seed(format!(
            "INSERT INTO catalog_weekly_sets (user_id, week_start_at, built_at, short_reason, \
             plays_counted, seeds, shelf_artists, shelf_albums, linked, tastes) \
             VALUES ('{alice}', {week_start}, {week_start}, NULL, 3, 1, 0, 0, 0, '{{}}');
             INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no, \
             release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name, \
             reason_line, evidence) VALUES ('{alice}', {week_start}, 1, '{MEZZANINE}', \
             '{MEZZANINE}', 'Mezzanine', '{MASSIVE_ATTACK}', 'Massive Attack', 'Close to Radiohead.', \
             '{{}}');"
        ))
        .await;
    let (status, body) = rig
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
    assert_eq!(status, StatusCode::OK, "{body}");
    let web = format!("Bearer {}", body["token"].as_str().expect("session token"));
    for on in [false, true] {
        let (status, body) = rig
            .app
            .call_through_busy(
                "PUT",
                "/api/v3/discover/prefs",
                &[("authorization", web.as_str())],
                Some(json!({"set_day": "friday", "depth": "next_door", "app_playlists": on})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let playlists = |auth: String| {
        let rig = &rig;
        async move {
            let listed = subsonic(rig, "getPlaylists", &auth).await;
            listed["playlists"]["playlist"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        }
    };
    let set = rig
        .app
        .until("the set's playlist", || async {
            playlists(auth.clone())
                .await
                .into_iter()
                .find(|playlist| playlist["name"] == SET_NAME)
        })
        .await;
    let id = set["id"].as_str().expect("playlist id").to_owned();
    let songs = subsonic(&rig, &format!("getPlaylist?id={id}"), &auth).await;
    let titles: Vec<&str> = songs["playlist"]["entry"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|song| song["title"].as_str().expect("title"))
        .collect();
    assert_eq!(titles, ["Teardrop"], "the set's album the library holds");
    let renamed = subsonic(
        &rig,
        &format!("updatePlaylist?playlistId={id}&name=Mine"),
        &auth,
    )
    .await;
    assert_eq!(renamed["status"], "failed", "{renamed}");

    let (status, listed) = rig
        .app
        .call_through_busy(
            "GET",
            "/api/v3/playlists",
            &[("authorization", web.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert!(
        listed["playlists"]
            .as_array()
            .expect("playlists")
            .iter()
            .all(|playlist| playlist["name"] != SET_NAME),
        "the web leaves it out: {listed}"
    );
    let (status, refused) = rig
        .app
        .call_through_busy(
            "POST",
            "/api/v3/playlists",
            &[("authorization", web.as_str())],
            Some(json!({"name": "Mine", "source_ref": "discover-list:week-set"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "nobody makes one by hand: {refused}"
    );

    let bob = rig.app.login_user("bob").await;
    let bob_auth = format!(
        "u=bob&p={}&v=1.16.1&c=journey&f=json",
        rig.app_password(&bob.authorization).await
    );
    assert!(
        playlists(bob_auth)
            .await
            .iter()
            .all(|playlist| playlist["name"] != SET_NAME),
        "another person never sees it"
    );

    let (status, body) = rig
        .app
        .call(
            "DELETE",
            "/api/v3/discover/history",
            &[("authorization", web.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(
        playlists(auth.clone())
            .await
            .iter()
            .all(|playlist| playlist["name"] != SET_NAME),
        "forgotten with the set it was built from"
    );
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opensubsonic_report_playback_skips_not_scrobbled() {
    let rig = CompatApp::start("os-report-playback").await;
    let auth = rig.subsonic_auth("feishin");
    rig.app
        .seed_with(
            "UPDATE local_tracks SET duration_seconds = 180.0 WHERE relative_path = ?1",
            ["Radiohead/OK Computer/01 Airbag.flac"],
        )
        .await;

    let (status, found) = rig
        .app
        .call_through_busy("GET", &rest("search3?query=Airbag", &auth), &[], None)
        .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    let airbag = named(
        &found["subsonic-response"]["searchResult3"]["song"],
        "title",
        "Airbag",
    )["id"]
        .as_str()
        .expect("song id")
        .to_owned();

    let send_report = |position_ms: i64, ignore_scrobble: bool| {
        let rig = &rig;
        let uri = rest(
            &format!(
                "reportPlayback?mediaId={airbag}&mediaType=song&positionMs={position_ms}&state=stopped&ignoreScrobble={ignore_scrobble}"
            ),
            &auth,
        );
        async move {
            let (status, body) = rig.app.call_through_busy("GET", &uri, &[], None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["subsonic-response"]["status"], json!("ok"), "{body}");
        }
    };
    let play_count = || -> i64 {
        rig.app
            .db()
            .query_row(
                "SELECT COUNT(*) FROM library_play_history WHERE track_name = 'Airbag'",
                [],
                |row| row.get(0),
            )
            .expect("play count")
    };
    let events = || -> Vec<(i64, String, bool)> {
        let conn = rig.app.db();
        let mut stmt = conn
            .prepare(
                "SELECT listened_ms, ended_by, counted FROM media_playback_events \
                 WHERE track_name = 'Airbag' ORDER BY rowid ASC",
            )
            .expect("prepare");
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)? != 0,
            ))
        })
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows")
    };

    // 5s on a 180s track is below threshold: no scrobble, playback event recorded as stopped.
    send_report(5_000, false).await;
    assert_eq!(play_count(), 0, "5s stop must not scrobble a 180s track");
    assert_eq!(
        events(),
        vec![(5_000, "stopped".to_owned(), false)],
        "below-threshold stop must still record playback event with counted=false"
    );

    // 170s with ignoreScrobble=true: no scrobble, playback event still recorded as finished + counted=false.
    send_report(170_000, true).await;
    assert_eq!(play_count(), 0, "ignoreScrobble=true must never scrobble");
    assert_eq!(
        events(),
        vec![
            (5_000, "stopped".to_owned(), false),
            (170_000, "finished".to_owned(), false),
        ],
        "ignoreScrobble=true stop must still record playback event"
    );

    // 170s on a 180s track (> 90% native threshold) with ignoreScrobble=false: counts as a play.
    send_report(170_000, false).await;
    assert_eq!(play_count(), 1, "170s stop on 180s track must scrobble");
    assert_eq!(
        events(),
        vec![
            (5_000, "stopped".to_owned(), false),
            (170_000, "finished".to_owned(), false),
            (170_000, "finished".to_owned(), true),
        ]
    );

    rig.stop().await;
}
