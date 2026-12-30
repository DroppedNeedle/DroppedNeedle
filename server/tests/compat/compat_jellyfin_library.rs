//! The Jellyfin wire contract over the whole app and a library its own
//! scanner filled: gates and system routes, login, the query dialects of
//! Finamp, Jellify and Manet, pictures, both favourite dialects, played
//! markers, audio routes, PlaybackInfo, session reports and how each
//! playback ended, playlists and token transports.
//!
//! The rig is given no ffmpeg, so nothing transcodes and every answer is
//! the same on a host with ffmpeg and one without. The transcoding rig is
//! given the committed stand-in, which answers one line naming the muxer
//! and bitrate it was asked for.
//!
//! The app locks out an address after five failed sign-ins. Requests that
//! are meant to fail come through a proxy from an address of their own,
//! so one refusal never turns the next answer into a 429.

use std::sync::atomic::{AtomicU8, Ordering};

use axum::http::{HeaderMap, StatusCode};
use droppedneedle_auth::compat_auth::jellyfin::server_id;
use serde_json::{Value, json};

use crate::common::compat::{CompatApp, PLAYER, named, rest};
use droppedneedle_compat::jellyfin::{Access, ROUTES, Verb};

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("json body")
    }

    /// Status and body length, for the empty answers.
    fn bare(&self) -> (u16, usize) {
        (self.status.as_u16(), self.body.len())
    }
}

/// The authorization header Finamp sends.
fn finamp(token: &str) -> String {
    format!("MediaBrowser Client=\"Finamp\", Device=\"Test\", DeviceId=\"dev1\", Token=\"{token}\"")
}

/// One request, asked again while the app answers busy.
async fn raw(
    rig: &CompatApp,
    method: &str,
    uri: &str,
    mut headers: Vec<(&str, &str)>,
    auth: Option<&str>,
    body: Option<Value>,
) -> Reply {
    if let Some(auth) = auth {
        headers.push(("authorization", auth));
    }
    let (status, headers, body) =
        crate::common::through_busy(|| rig.app.raw(method, uri, &headers, body.clone())).await;
    Reply {
        status,
        headers,
        body,
    }
}

async fn send(
    rig: &CompatApp,
    method: &str,
    uri: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> Reply {
    raw(rig, method, uri, Vec::new(), auth, body).await
}

async fn get(rig: &CompatApp, uri: &str, auth: Option<&str>) -> Reply {
    send(rig, "GET", uri, auth, None).await
}

async fn json(rig: &CompatApp, uri: &str, auth: &str) -> Value {
    let reply = get(rig, uri, Some(auth)).await;
    assert_eq!(reply.status, StatusCode::OK, "{uri}");
    reply.json()
}

/// A request that is meant to be refused, sent through the local proxy
/// from an address no other refusal used.
async fn refused(
    rig: &CompatApp,
    method: &str,
    uri: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> Reply {
    static NEXT: AtomicU8 = AtomicU8::new(1);
    let from = format!("198.51.100.{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let headers = vec![("x-forwarded-for", from.as_str())];
    raw(rig, method, uri, headers, auth, body).await
}

/// The id of the item called `name` in the listing at `uri`.
async fn id_of(rig: &CompatApp, auth: &str, uri: &str, name: &str) -> String {
    let page = json(rig, uri, auth).await;
    named(&page["Items"], "Name", name)["Id"]
        .as_str()
        .expect("item id")
        .to_owned()
}

async fn track_id(rig: &CompatApp, auth: &str, name: &str) -> String {
    id_of(rig, auth, "/jellyfin/Items?IncludeItemTypes=Audio", name).await
}

async fn album_id(rig: &CompatApp, auth: &str, name: &str) -> String {
    id_of(
        rig,
        auth,
        "/jellyfin/Items?IncludeItemTypes=MusicAlbum",
        name,
    )
    .await
}

async fn artist_id(rig: &CompatApp, auth: &str, name: &str) -> String {
    id_of(rig, auth, "/jellyfin/Artists", name).await
}

/// The play count the caller sees on the track `id`.
async fn play_count(rig: &CompatApp, auth: &str, id: &str) -> i64 {
    json(rig, &format!("/jellyfin/Items/{id}"), auth).await["UserData"]["PlayCount"]
        .as_i64()
        .expect("PlayCount")
}

/// Play the track `id` to the end, as a player reports it, and wait until
/// the caller sees the play.
async fn play(rig: &CompatApp, auth: &str, id: &str) {
    let before = play_count(rig, auth, id).await;
    let stopped = send(
        rig,
        "POST",
        "/jellyfin/Sessions/Playing/Stopped",
        Some(auth),
        Some(json!({"ItemId": id})),
    )
    .await;
    assert_eq!(stopped.status, StatusCode::NO_CONTENT);
    rig.app
        .until("the play is counted", || async {
            (play_count(rig, auth, id).await > before).then_some(())
        })
        .await;
}

/// Turn the Jellyfin API on or off in Settings, as an admin does.
async fn set_jellyfin(rig: &CompatApp, enabled: bool) {
    let admin = rig.app.login_admin().await;
    let admin = [("authorization", admin.as_str())];
    let (status, mut apps) = rig
        .app
        .call("GET", "/api/v3/settings/connect-apps", &admin, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{apps}");
    apps["jellyfin_enabled"] = json!(enabled);
    let (status, saved) = rig
        .app
        .call("PUT", "/api/v3/settings/connect-apps", &admin, Some(apps))
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
}

/// Exact-key-set JSON comparison; `__UUID__` and `__ISO_NET__` match by
/// shape.
fn assert_shape(actual: &Value, expected: &Value, path: &str) {
    match (actual, expected) {
        (Value::String(got), Value::String(exp)) if exp == "__ISO_NET__" => {
            assert!(is_net_date(got), "{path}: {got} is not a Jellyfin date");
        }
        (Value::String(got), Value::String(exp)) if exp == "__UUID__" => {
            assert!(
                got.len() == 32 && got.bytes().all(|b| b.is_ascii_hexdigit()),
                "{path}: {got} is not a 32-hex id"
            );
        }
        (Value::Object(got), Value::Object(exp)) => {
            let mut got_keys: Vec<_> = got.keys().collect();
            let mut exp_keys: Vec<_> = exp.keys().collect();
            got_keys.sort();
            exp_keys.sort();
            assert_eq!(got_keys, exp_keys, "{path}: key sets differ");
            for key in exp.keys() {
                assert_shape(&got[key], &exp[key], &format!("{path}.{key}"));
            }
        }
        _ => assert_eq!(actual, expected, "{path}"),
    }
}

/// `2026-09-28T12:00:00.1234560Z`, as Jellyfin writes a date: seven
/// fractional digits even on whole seconds (Manet rejects fewer).
fn is_net_date(text: &str) -> bool {
    regex::Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{7}Z$")
        .expect("regex")
        .is_match(text)
}

/// The user DTO every Jellyfin client parses at login; Finamp rejects the
/// session when any of these keys is missing.
fn expected_user(name: &str, id: &str) -> Value {
    let mut user = json!({
        "Id": id,
        "Name": name,
        "ServerId": server_id(),
        "HasPassword": true,
        "HasConfiguredPassword": true,
        "HasConfiguredEasyPassword": false,
        "EnableAutoLogin": false,
        "LastLoginDate": "__ISO_NET__",
        "LastActivityDate": "__ISO_NET__",
        "Configuration": {
            "PlayDefaultAudioTrack": true,
            "SubtitleLanguagePreference": "",
            "DisplayMissingEpisodes": false,
            "GroupedFolders": [],
            "SubtitleMode": "Default",
            "DisplayCollectionsView": false,
            "EnableLocalPassword": false,
            "OrderedViews": [],
            "LatestItemsExcludes": [],
            "MyMediaExcludes": [],
            "HidePlayedInLatest": true,
            "RememberAudioSelections": true,
            "RememberSubtitleSelections": true,
            "EnableNextEpisodeAutoPlay": true,
            "CastReceiverId": "",
        },
    });
    user["Policy"] = json!({
        "IsAdministrator": false,
        "IsHidden": true,
        "IsDisabled": false,
        "EnableAllFolders": true,
        "EnabledFolders": [],
        "EnableAllChannels": false,
        "EnabledChannels": [],
        "EnableAllDevices": true,
        "EnabledDevices": [],
        "EnableMediaPlayback": true,
        // The rig has no ffmpeg, and transcoding is offered only while it
        // can be served.
        "EnableAudioPlaybackTranscoding": false,
        "EnableVideoPlaybackTranscoding": false,
        "EnablePlaybackRemuxing": false,
        "EnableContentDownloading": true,
        "EnableRemoteAccess": true,
        "EnableSyncTranscoding": false,
        "EnableUserPreferenceAccess": false,
        "EnableLiveTvAccess": false,
        "EnableLiveTvManagement": false,
        "EnableContentDeletion": false,
        "EnableMediaConversion": false,
        "EnablePublicSharing": false,
        "EnableRemoteControlOfOtherUsers": false,
        "EnableSharedDeviceControl": false,
        "InvalidLoginAttemptCount": 0,
        "RemoteClientBitrateLimit": 0,
        "SyncPlayAccess": "None",
        "BlockedTags": [],
        "AllowedTags": [],
        "AccessSchedules": [],
        "BlockUnratedItems": [],
    });
    // In parts: one `json!` this long passes the macro's recursion limit.
    let more = json!({
        "EnableCollectionManagement": false,
        "EnableSubtitleManagement": false,
        "EnableLyricManagement": false,
        "ForceRemoteSourceTranscoding": false,
        "EnableContentDeletionFromFolders": [],
        "LoginAttemptsBeforeLockout": -1,
        "MaxActiveSessions": 0,
        "BlockedMediaFolders": [],
        "BlockedChannels": [],
        "AuthenticationProviderId": "",
        "PasswordResetProviderId": "",
    });
    for (key, value) in more.as_object().expect("object") {
        user["Policy"][key] = value.clone();
    }
    user
}

/// Read-only and disjoint additive Jellyfin wire-shape checks sharing one
/// booted app: strictly read-only phases run first over the untouched scanned
/// library, then additive non-interfering phases (browse dialects, sound
/// similarity, cover mosaics, artist MBID, query token decoding), then the
/// terminal disabled-API walk right before shutdown. Mutating, transcoding,
/// lockout, v2-carry/restart, unscanned-scale, and fault-injection tests stay
/// isolated on their own boots.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jellyfin_read_wire_shapes() {
    let rig = CompatApp::start("jf-read-wire-shapes").await;
    let auth = finamp(&rig.secret);

    // Layer 1: strictly read-only checks over the untouched scanned library.
    phase_gates_and_system_routes(&rig, &auth).await;
    phase_login_echoes_the_app_password_and_users_me_matches(&rig, &auth).await;
    phase_audio_routes_stream_direct_while_transcoding_is_off(&rig, &auth).await;
    phase_finamp_file_universal_and_hls_routes(&rig, &auth).await;
    phase_playback_info_urls_play_and_transcode_fields_follow_policy(&rig, &auth).await;
    phase_token_transports_and_the_older_item_address(&rig, &auth).await;
    phase_every_route_is_public_or_signed_in_by_the_table(&rig).await;

    // Layer 2: disjoint additive read-shape checks in non-interfering order.
    phase_browse_query_dialects(&rig, &auth).await;
    phase_similar_and_instant_mix_answer_by_sound(&rig, &auth).await;
    phase_images_serve_anonymously(&rig, &auth).await;
    phase_an_identified_artist_sends_its_musicbrainz_id(&rig, &auth).await;
    phase_query_tokens_are_percent_decoded_exactly_once(&rig, &auth).await;

    // Layer 3: terminal disabled-API checks right before shutdown.
    phase_disabled_jellyfin_api(&rig, &auth).await;

    rig.stop().await;
}

async fn phase_gates_and_system_routes(rig: &CompatApp, auth: &str) {
    let denied = refused(rig, "GET", "/jellyfin/System/Info", None, None).await;
    assert_eq!(denied.bare(), (401, 0), "gates: System/Info unauth");
    let info = get(rig, "/jellyfin/System/Info", Some(auth)).await;
    assert_eq!(
        info.header("content-type"),
        "application/json",
        "gates: content-type"
    );
    let mut body = info.json();
    // Both depend on the build host; only that they are named is pinned.
    for key in ["OperatingSystemDisplayName", "SystemArchitecture"] {
        let value = body.as_object_mut().expect("object").remove(key);
        assert!(
            value.is_some_and(|value| value.as_str().is_some_and(|text| !text.is_empty())),
            "gates: {key} is named"
        );
    }
    assert_shape(
        &body,
        &json!({
            "LocalAddress": "http://test.local/jellyfin",
            "ServerName": "DroppedNeedle",
            "Version": "10.10.6",
            "ProductName": "Jellyfin Server",
            "OperatingSystem": "",
            "Id": server_id(),
            "StartupWizardCompleted": true,
            "HasPendingRestart": false,
            "IsShuttingDown": false,
            "SupportsLibraryMonitor": true,
            "WebSocketPortNumber": rig.app.config.port,
            "CompletedInstallations": [],
            "CanSelfRestart": false,
            "CanLaunchWebBrowser": false,
            "ProgramDataPath": "",
            "WebPath": "",
            "ItemsByNamePath": "",
            "CachePath": "",
            "LogPath": "",
            "InternalMetadataPath": "",
            "CastReceiverApplications": [],
            "HasUpdateAvailable": false,
            // The app was given no ffmpeg.
            "EncoderLocation": "NotFound",
            "TranscodingTempPath": "",
        }),
        "gates.$",
    );
    // No host path reaches the answer, so no value starts with a slash.
    assert!(
        info.json()
            .as_object()
            .expect("object")
            .values()
            .all(|value| !value.as_str().unwrap_or("").starts_with('/')),
        "gates: a System/Info value is a path"
    );
    // A trusted proxy (the app's peer here) that says https is believed.
    let forwarded = vec![
        ("x-forwarded-proto", "https"),
        ("x-forwarded-host", "music.example"),
    ];
    let proxied = raw(
        rig,
        "GET",
        "/jellyfin/System/Info",
        forwarded,
        Some(auth),
        None,
    )
    .await;
    assert_eq!(
        proxied.json()["LocalAddress"],
        "https://music.example/jellyfin",
        "gates: proxied LocalAddress"
    );

    let quick = get(rig, "/jellyfin/QuickConnect/Enabled", None).await;
    assert_eq!(
        (quick.status, quick.body.as_slice()),
        (StatusCode::OK, &b"false"[..]),
        "gates: QuickConnect"
    );
    // Signing out needs sign-in, as on a real server, and ends nothing: the
    // token is the app password, which keeps working.
    let anonymous = refused(rig, "POST", "/jellyfin/Sessions/Logout", None, None).await;
    assert_eq!(anonymous.bare(), (401, 0), "gates: anonymous logout");
    let logout = send(rig, "POST", "/jellyfin/Sessions/Logout", Some(auth), None).await;
    assert_eq!(logout.bare(), (204, 0), "gates: logout");
    assert_eq!(
        get(rig, "/jellyfin/Users/Me", Some(auth)).await.status,
        StatusCode::OK,
        "gates: Users/Me after logout"
    );
}

async fn phase_login_echoes_the_app_password_and_users_me_matches(rig: &CompatApp, auth: &str) {
    let login = "/jellyfin/Users/AuthenticateByName";
    // Finamp sends an undocumented `UserId`; the lenient decode accepts it.
    let body = json!({"Username": PLAYER, "Pw": rig.secret, "UserId": "zzz"});
    let echo = send(rig, "POST", login, None, Some(body)).await;
    assert_eq!(echo.status, StatusCode::OK, "login");
    let echo = echo.json();
    assert_shape(
        &echo,
        &json!({
            "User": expected_user(PLAYER, &rig.user_id),
            "AccessToken": rig.secret,
            "SessionInfo": {
                "Id": "__UUID__",
                "UserId": rig.user_id,
                "UserName": PLAYER,
                "LastActivityDate": "__ISO_NET__",
                "DeviceName": "",
                "IsActive": true,
                "SupportsRemoteControl": false,
                "SupportsMediaControl": false,
                "HasCustomDeviceName": false,
                "ServerId": server_id(),
                "PlayState": {
                    "CanSeek": false,
                    "IsPaused": false,
                    "IsMuted": false,
                    "RepeatMode": "RepeatNone",
                    "PlaybackOrder": "Default",
                },
                "AdditionalUsers": [],
                "Capabilities": {
                    "PlayableMediaTypes": [],
                    "SupportedCommands": [],
                    "SupportsMediaControl": false,
                    "SupportsPersistentIdentifier": false,
                },
                // The address the app sees the request come from.
                "RemoteEndPoint": "127.0.0.1",
                "PlayableMediaTypes": [],
                "LastPlaybackCheckIn": "0001-01-01T00:00:00.0000000Z",
                "ApplicationVersion": "",
                "NowPlayingQueue": [],
                "NowPlayingQueueFullItems": [],
                "SupportedCommands": [],
            },
            "ServerId": server_id(),
        }),
        "login.$",
    );

    // Client, device and version facts from the header land in SessionInfo.
    let header = "MediaBrowser Client=\"Jellify\", Device=\"Pixel\", DeviceId=\"abc\", \
                  Version=\"1.2.3\", Token=\"unused\"";
    let body = json!({"Username": PLAYER, "Pw": rig.secret});
    let jellify = send(rig, "POST", login, Some(header), Some(body))
        .await
        .json();
    assert_eq!(jellify["SessionInfo"]["Client"], "Jellify", "login");
    assert_eq!(jellify["SessionInfo"]["DeviceName"], "Pixel", "login");
    assert_eq!(jellify["SessionInfo"]["DeviceId"], "abc", "login");
    assert_eq!(
        jellify["SessionInfo"]["ApplicationVersion"], "1.2.3",
        "login"
    );
    assert_eq!(
        jellify["SessionInfo"]["Capabilities"]["SupportsPersistentIdentifier"], true,
        "login"
    );

    // A wrong app password and the account password both fail; no body is
    // a 400.
    for pw in ["nope".to_owned(), format!("{PLAYER}-password-1234")] {
        let body = json!({"Username": PLAYER, "Pw": pw});
        let reply = refused(rig, "POST", login, None, Some(body)).await;
        assert_eq!(reply.bare(), (401, 0), "login refused: {pw}");
    }
    assert_eq!(
        send(rig, "POST", login, None, None).await.status,
        StatusCode::BAD_REQUEST,
        "login empty body"
    );

    // `/Users/Me` and `/Users/{any id}` both answer the caller, equal to
    // the login echo's User but for the two dates, which move.
    let mut signed_in = echo["User"].clone();
    for date in ["LastLoginDate", "LastActivityDate"] {
        signed_in[date] = json!("__ISO_NET__");
    }
    for uri in ["/jellyfin/Users/Me", "/jellyfin/Users/someone-else"] {
        assert_shape(
            &json(rig, uri, auth).await,
            &signed_in,
            &format!("login.{uri}"),
        );
    }
}

async fn phase_browse_query_dialects(rig: &CompatApp, auth: &str) {
    // Give One a second genre the way a scan writes a two-genre tag.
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
    let names = |page: &Value| -> Vec<String> {
        let items = page.get("Items").unwrap_or(page);
        items
            .as_array()
            .expect("item list")
            .iter()
            .map(|item| item["Name"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    let airbag = track_id(rig, auth, "Airbag").await;
    let one_song = track_id(rig, auth, "One").await;
    let ok_computer = album_id(rig, auth, "OK Computer").await;
    let achtung_baby = album_id(rig, auth, "Achtung Baby").await;
    let guest = artist_id(rig, auth, "Artist One").await;
    let radiohead = artist_id(rig, auth, "Radiohead").await;
    let views = json(rig, "/jellyfin/UserViews", auth).await;
    let library = views["Items"][0]["Id"]
        .as_str()
        .expect("view id")
        .to_owned();
    play(rig, auth, &airbag).await;

    let none = "f".repeat(32);
    let newest_year_first = vec![
        "望厚",
        "Now Thats Music",
        "Mezzanine",
        "OK Computer",
        "Achtung Baby",
    ];
    let by_name = vec![
        "Achtung Baby",
        "Mezzanine",
        "Now Thats Music",
        "OK Computer",
        "望厚",
    ];
    // Every artist with music is listed; the catalog's empty placeholders
    // ("Unknown Artist" and a second "Various Artists") are not.
    let every_artist = vec![
        "Artist One",
        "Massive Attack",
        "Radiohead",
        "U2",
        "Various Artists",
        "ユキ",
    ];
    let cases: Vec<(String, Vec<&str>)> =
        vec![
        // Lowercase query keys bind, as ASP.NET binds them; children come in
        // track order.
        (
            format!("/jellyfin/Items?parentid={ok_computer}"),
            vec!["Airbag", "Paranoid Android"],
        ),
        // MusicArtist outranks MusicAlbum in IncludeItemTypes.
        (
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum,MusicArtist".to_owned(),
            every_artist.clone(),
        ),
        // Jellify's PremiereDate sort is year descending unless told otherwise.
        (
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum&SortBy=PremiereDate".to_owned(),
            newest_year_first.clone(),
        ),
        (
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum&SortBy=PremiereDate&SortOrder=Ascending"
                .to_owned(),
            newest_year_first.iter().rev().copied().collect(),
        ),
        (
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum&SortBy=Bogus".to_owned(),
            by_name.clone(),
        ),
        // StartIndex is the offset with or without SortBy, also when it is
        // not a multiple of Limit.
        (
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum&StartIndex=3&Limit=2".to_owned(),
            by_name[3..].to_vec(),
        ),
        // An unknown contributor yields nothing, never the whole catalog;
        // a guest artist resolves to the albums they appear on.
        (
            format!("/jellyfin/Items?IncludeItemTypes=MusicAlbum&ContributingArtistIds={none}"),
            vec![],
        ),
        (
            format!("/jellyfin/Items?IncludeItemTypes=MusicAlbum&ContributingArtistIds={guest}"),
            vec!["Now Thats Music"],
        ),
        // Ids skips unknown ids; the played filter keeps what was played.
        (format!("/jellyfin/Items?Ids={airbag},{none}"), vec!["Airbag"]),
        (
            "/jellyfin/Items?IncludeItemTypes=Audio&Filters=IsPlayed".to_owned(),
            vec!["Airbag"],
        ),
        // A non-library ParentId on Latest is empty.
        (format!("/jellyfin/Items/Latest?ParentId={ok_computer}"), vec![]),
        (
            "/jellyfin/Artists".to_owned(),
            every_artist.clone(),
        ),
        (
            "/jellyfin/Artists/AlbumArtists".to_owned(),
            vec!["Massive Attack", "Radiohead", "U2", "Various Artists", "ユキ"],
        ),
        (
            "/jellyfin/Genres".to_owned(),
            vec!["Alternative Rock", "Rock", "Shoegaze"],
        ),
        (
            "/jellyfin/MusicGenres".to_owned(),
            vec!["Alternative Rock", "Rock", "Shoegaze"],
        ),
        // Similar and InstantMix resolve through the artist; unknown is empty.
        (
            format!("/jellyfin/Items/{airbag}/Similar"),
            vec!["Airbag", "Paranoid Android"],
        ),
        (
            format!("/jellyfin/Artists/{radiohead}/InstantMix"),
            vec!["Airbag", "Paranoid Android"],
        ),
        (format!("/jellyfin/Items/{none}/Similar"), vec![]),
    ];
    for (uri, expected) in cases {
        let page = json(rig, &uri, auth).await;
        if uri.contains("Latest") {
            assert!(page.is_array(), "browse: {uri}: Latest is a bare array");
        }
        let items = page["Items"].as_array().or(page.as_array());
        for artist in items
            .into_iter()
            .flatten()
            .filter(|item| item["Type"] == "MusicArtist")
        {
            assert_ne!(
                artist["ChildCount"], 0,
                "browse: {uri}: an empty artist is listed"
            );
        }
        let mut got = names(&page);
        if uri.contains("Similar") || uri.contains("InstantMix") {
            got.sort();
            let mut want: Vec<String> = expected.iter().map(|s| (*s).to_owned()).collect();
            want.sort();
            assert_eq!(got, want, "browse: {uri}");
        } else {
            assert_eq!(got, expected, "browse: {uri}");
        }
    }
    // Asked for no total, the page's length is sent in its place, as
    // Jellyfin 10.10.6 does; asked for one, it is every match.
    for (types, every) in [("MusicAlbum", 5), ("Audio", 6)] {
        let uri = format!("/jellyfin/Items?IncludeItemTypes={types}&StartIndex=1&Limit=2");
        let counted = json(rig, &uri, auth).await;
        assert_eq!(counted["TotalRecordCount"], every, "browse: {uri}");
        let uri = format!("{uri}&EnableTotalRecordCount=false");
        let uncounted = json(rig, &uri, auth).await;
        assert_eq!(names(&uncounted), names(&counted), "browse: {uri}");
        assert_eq!(uncounted["TotalRecordCount"], 2, "browse: {uri}");
        assert_eq!(uncounted["StartIndex"], 1, "browse: {uri}");
    }
    // Latest is a bare array of albums, newest first; under the library it
    // is the same list, and Limit bounds it.
    let latest = json(rig, "/jellyfin/Items/Latest", auth).await;
    let mut all = names(&latest);
    assert!(latest.is_array(), "browse: Latest is a bare array");
    assert_eq!(
        names(
            &json(
                rig,
                &format!("/jellyfin/Items/Latest?ParentId={library}"),
                auth
            )
            .await
        ),
        all,
        "browse: Latest under library"
    );
    let one = json(rig, "/jellyfin/Users/x/Items/Latest?Limit=1", auth).await;
    assert!(one.is_array(), "browse: Latest is a bare array");
    assert_eq!(names(&one), all[..1], "browse: Latest Limit=1");
    all.sort();
    assert_eq!(all, by_name, "browse: Latest names");

    // Manet boots on these: the music view and the filter lists.
    assert_eq!(views["Items"][0]["CollectionType"], "music", "browse: view");
    let filters = json(rig, "/jellyfin/Items/Filters", auth).await;
    assert_eq!(
        filters,
        json!({
            "Genres": ["Alternative Rock", "Rock", "Shoegaze"],
            "Tags": [],
            "OfficialRatings": [],
            "Years": [1991, 1997, 1998, 2001, 2015],
        }),
        "browse: Filters"
    );
    // Multi-genre album and track both carry all split genres in Genres and GenreItems.
    for (label, id) in [("album", &achtung_baby), ("track", &one_song)] {
        let item = json(rig, &format!("/jellyfin/Items/{id}"), auth).await;
        assert_eq!(
            item["Genres"],
            json!(["Rock", "Shoegaze"]),
            "browse {label}: {item}"
        );
        let item_genres: Vec<&str> = item["GenreItems"]
            .as_array()
            .expect("GenreItems")
            .iter()
            .map(|g| g["Name"].as_str().expect("genre name"))
            .collect();
        assert_eq!(item_genres, ["Rock", "Shoegaze"], "browse {label}: {item}");
    }
    // .NET "O" dates keep seven fractional digits even on whole seconds.
    let album = json(rig, &format!("/jellyfin/Items/{ok_computer}"), auth).await;
    let created = album["DateCreated"].as_str().expect("DateCreated");
    assert!(is_net_date(created), "browse: {created}");
    // Unknown ids and genre ids (a genre is no item) 404 with the
    // problem object.
    let genres = json(rig, "/jellyfin/Genres", auth).await;
    let genre = genres["Items"][0]["Id"]
        .as_str()
        .expect("genre id")
        .to_owned();
    for id in [none, genre] {
        let reply = get(rig, &format!("/jellyfin/Items/{id}"), Some(auth)).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "browse 404: {id}");
        assert_eq!(reply.json()["title"], "Not Found", "browse 404: {id}");
    }
}

/// Once sound analysis covers the library, Similar and both InstantMix
/// routes answer the library's tracks that sound like the item, in a
/// station's walking order: a track seeds itself, an album and an artist
/// their tracks. Airbag sits at 0 degrees with the rest around it
/// (Paranoid Android far off), so every seed walks the same way. An unknown
/// id is still an empty result.
async fn phase_similar_and_instant_mix_answer_by_sound(rig: &CompatApp, auth: &str) {
    for (title, degrees) in [
        ("Airbag", 0.0),
        ("Teardrop", 5.0),
        ("One", -6.0),
        ("Song A", 10.0),
        ("桃源へ", -12.0),
        ("Paranoid Android", 60.0),
    ] {
        rig.plant_sound(title, degrees).await;
    }
    rig.set_sound_analysis(true).await;
    let airbag = track_id(rig, auth, "Airbag").await;
    let ok_computer = album_id(rig, auth, "OK Computer").await;
    let radiohead = artist_id(rig, auth, "Radiohead").await;
    let walked = ["Teardrop", "Song A", "One", "桃源へ"];
    for uri in [
        format!("/jellyfin/Items/{airbag}/Similar"),
        format!("/jellyfin/Items/{airbag}/InstantMix?Limit=10"),
        format!("/jellyfin/Items/{ok_computer}/InstantMix"),
        format!("/jellyfin/Artists/{radiohead}/InstantMix"),
    ] {
        let page = json(rig, &uri, auth).await;
        let got: Vec<&str> = page["Items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["Name"].as_str().expect("name"))
            .collect();
        assert_eq!(got, walked, "sound: {uri}");
    }
    let limited = json(
        rig,
        &format!("/jellyfin/Items/{airbag}/InstantMix?Limit=2"),
        auth,
    )
    .await;
    assert_eq!(
        limited["Items"].as_array().map(Vec::len),
        Some(2),
        "sound: Limit=2"
    );
    let none = "f".repeat(32);
    let empty = json(rig, &format!("/jellyfin/Items/{none}/InstantMix"), auth).await;
    assert_eq!(empty["Items"], json!([]), "sound: {empty}");
}

/// An artist matched to MusicBrainz sends that id as `MusicBrainzArtist`,
/// on the artist and on its tracks. (An album's ids are pinned by
/// `an_album_sends_the_accepted_ids_else_its_tags`.)
async fn phase_an_identified_artist_sends_its_musicbrainz_id(rig: &CompatApp, auth: &str) {
    const MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
    let local: String = rig
        .app
        .db()
        .query_row(
            "SELECT a.album_artist_id FROM local_tracks t \
             JOIN local_albums a ON a.id = t.local_album_id \
             WHERE t.relative_path = 'Radiohead/OK Computer/01 Airbag.flac'",
            [],
            |row| row.get(0),
        )
        .expect("the album artist");
    rig.app
        .seed_with(
            "INSERT OR REPLACE INTO local_artist_external_identities \
             (local_artist_id, provider, provider_artist_id, decision_source, selected_at) \
             VALUES (?1, 'musicbrainz', ?2, 'manual', 1000)",
            [local.as_str(), MBID],
        )
        .await;

    let artists = json(rig, "/jellyfin/Artists", auth).await;
    let radiohead = named(&artists["Items"], "Name", "Radiohead");
    assert_eq!(
        radiohead["ProviderIds"],
        json!({"MusicBrainzArtist": MBID}),
        "artist_mbid: {radiohead}"
    );
    let airbag = track_id(rig, auth, "Airbag").await;
    let track = json(rig, &format!("/jellyfin/Items/{airbag}"), auth).await;
    assert_eq!(
        track["ProviderIds"]["MusicBrainzArtist"], MBID,
        "artist_mbid: {track}"
    );
}

/// Pictures open without credentials; a miss names the item. An artist with
/// no MusicBrainz link shows the mosaic of their albums' art.
async fn phase_images_serve_anonymously(rig: &CompatApp, auth: &str) {
    use crate::compat_subsonic_library::{GREEN, RED, assert_quadrants, two_covers_for_radiohead};
    let views = json(rig, "/jellyfin/UserViews", auth).await;
    let library_id = views["Items"][0]["Id"].as_str().expect("view id");
    let library = get(
        rig,
        &format!("/jellyfin/Items/{library_id}/Images/Primary"),
        None,
    )
    .await;
    assert_eq!(
        (library.status, library.header("content-type")),
        (StatusCode::OK, "image/png"),
        "images: library primary"
    );
    // Asked for without a tag, as Finamp asks, a picture is kept a day.
    assert_eq!(
        library.header("cache-control"),
        "public, max-age=86400",
        "images: cache-control"
    );
    assert!(
        library.body.starts_with(b"\x89PNG\r\n\x1a\n"),
        "images: png"
    );

    // A miss is a 404 with no placeholder (unlike Subsonic), and an album
    // or artist miss names the item. Only Primary serves.
    let mezzanine = album_id(rig, auth, "Mezzanine").await;
    let massive = artist_id(rig, auth, "Massive Attack").await;
    for (id, name) in [(&mezzanine, "Mezzanine"), (&massive, "Massive Attack")] {
        let reply = get(rig, &format!("/jellyfin/Items/{id}/Images/Primary"), None).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "images miss: {name}");
        assert_eq!(
            reply.json(),
            json!(format!("{name} does not have an image of type Primary")),
            "images miss: {name}"
        );
    }
    let backdrop = get(
        rig,
        &format!("/jellyfin/Items/{mezzanine}/Images/Backdrop"),
        None,
    )
    .await;
    assert_eq!(backdrop.bare(), (404, 0), "images: Backdrop");

    // An artist with no MusicBrainz link advertises a picture when their
    // albums have art, and it is the mosaic the web UI shows, at the bucket
    // the size asks for. One with no art advertises none.
    two_covers_for_radiohead(rig).await;
    let artists = json(rig, "/jellyfin/Artists", auth).await;
    let radiohead = named(&artists["Items"], "Name", "Radiohead");
    assert!(
        radiohead["ImageTags"]["Primary"].is_string(),
        "images mosaic: {radiohead}"
    );
    let massive = named(&artists["Items"], "Name", "Massive Attack");
    assert_eq!(massive["ImageTags"], json!({}), "images bare: {massive}");
    let id = radiohead["Id"].as_str().expect("artist id");
    let reply = get(
        rig,
        &format!("/jellyfin/Items/{id}/Images/Primary?fillWidth=200"),
        None,
    )
    .await;
    assert_eq!(
        (reply.status, reply.header("content-type")),
        (StatusCode::OK, "image/jpeg"),
        "images mosaic"
    );
    assert_quadrants(&reply.body, 250, [RED, GREEN, GREEN, RED]);
}

/// A library or id read that fails is a server error with an empty body,
/// never an empty list or a missing item: an app that reads an empty 200
/// or a 404 drops what it holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_is_a_server_error_not_an_empty_answer() {
    let rig = CompatApp::start("jf-failed-read").await;
    let auth = finamp(&rig.secret);
    let mezzanine = album_id(&rig, &auth, "Mezzanine").await;
    let airbag = track_id(&rig, &auth, "Airbag").await;
    let picture = format!("/jellyfin/Items/{mezzanine}/Images/Primary");
    // The id fill has nothing left to write, so no pass races the renames.
    rig.jellyfin_ids_caught_up().await;
    assert_eq!(
        get(&rig, &picture, None).await.status,
        StatusCode::NOT_FOUND
    );

    rig.app
        .seed("ALTER TABLE local_albums RENAME TO local_albums_gone;")
        .await;
    let items = get(&rig, "/jellyfin/Items", Some(&auth)).await;
    assert_eq!(items.bare(), (500, 0));

    rig.app
        .seed("ALTER TABLE compat_jellyfin_ids RENAME TO compat_jellyfin_ids_gone;")
        .await;
    assert_eq!(get(&rig, &picture, None).await.bare(), (500, 0));

    // A playlist write reads every id first, so a failed read writes
    // nothing and asking again makes no second playlist.
    let create = format!("/jellyfin/Playlists?name=Retry&ids={airbag}");
    let created = send(&rig, "POST", &create, Some(&auth), None).await;
    assert_eq!(created.bare(), (500, 0));
    let playlists: i64 = rig
        .app
        .db()
        .query_row("SELECT COUNT(*) FROM catalog_playlists", [], |row| {
            row.get(0)
        })
        .expect("playlists count");
    assert_eq!(playlists, 0);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn favorite_dialects_and_played_markers() {
    let rig = CompatApp::start("jf-favorites").await;
    let auth = finamp(&rig.secret);
    let airbag = track_id(&rig, &auth, "Airbag").await;
    let one = track_id(&rig, &auth, "One").await;
    play(&rig, &auth, &airbag).await;
    let favorites = "/jellyfin/Items?IncludeItemTypes=Audio&IsFavorite=true";
    // Finamp adds through the legacy path.
    let added = send(
        &rig,
        "POST",
        &format!("/jellyfin/Users/x/FavoriteItems/{airbag}"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(added.status, StatusCode::OK);
    // The answer is the track's state as its own read gives it.
    let state = added.json();
    assert_eq!(
        (
            &state["ItemId"],
            &state["IsFavorite"],
            &state["Played"],
            &state["PlayCount"]
        ),
        (&json!(airbag), &json!(true), &json!(true), &json!(1)),
        "{state}"
    );
    assert!(state["LastPlayedDate"].is_string(), "{state}");
    for uri in [
        favorites,
        "/jellyfin/Items?IncludeItemTypes=Audio&Filters=IsFavorite",
    ] {
        let page = json(&rig, uri, &auth).await;
        assert_eq!(page["TotalRecordCount"], 1, "{uri}");
        assert_eq!(page["Items"][0]["UserData"]["IsFavorite"], true, "{uri}");
    }
    // The played filter narrows favourites too: the one favourite is played.
    for (filters, total) in [("IsFavorite,IsPlayed", 1), ("IsFavorite,IsUnplayed", 0)] {
        let uri = format!("/jellyfin/Items?IncludeItemTypes=Audio&Filters={filters}");
        assert_eq!(
            json(&rig, &uri, &auth).await["TotalRecordCount"],
            total,
            "{uri}"
        );
    }
    // Jellify removes through the modern path.
    let removed = send(
        &rig,
        "DELETE",
        &format!("/jellyfin/UserFavoriteItems/{airbag}"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(removed.json()["IsFavorite"], false);
    assert_eq!(json(&rig, favorites, &auth).await["TotalRecordCount"], 0);

    // A played mark records no play and shows nothing playing.
    let plays = || -> i64 {
        rig.app
            .db()
            .query_row("SELECT COUNT(*) FROM library_play_history", [], |row| {
                row.get(0)
            })
            .expect("plays count")
    };
    let before = plays();
    for uri in [
        format!("/jellyfin/Users/x/PlayedItems/{one}"),
        format!("/jellyfin/UserPlayedItems/{one}"),
    ] {
        let reply = send(&rig, "POST", &uri, Some(&auth), None).await;
        assert_eq!(reply.status, StatusCode::OK, "{uri}");
    }
    assert_eq!(plays(), before);
    assert_eq!(now_playing(&rig).await, json!([]));

    let unknown = "d".repeat(32);
    for uri in [
        format!("/jellyfin/UserFavoriteItems/{unknown}"),
        format!("/jellyfin/UserPlayedItems/{unknown}"),
    ] {
        let reply = send(&rig, "POST", &uri, Some(&auth), None).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
    }
    rig.stop().await;
}

/// Audio routes without ffmpeg: every accepted request streams the
/// file as it is, whatever container, codec or ceiling the app asks for.
async fn phase_audio_routes_stream_direct_while_transcoding_is_off(rig: &CompatApp, auth: &str) {
    let one = track_id(rig, auth, "One").await;
    let ok_computer = album_id(rig, auth, "OK Computer").await;
    let file = rig.file("one");
    let audio = |tail: &str| format!("/jellyfin/Audio/{one}/{tail}");
    // No credential at all: 401, so nobody streams or transcodes anonymously.
    let anonymous = refused(rig, "GET", &audio("stream.mp3?static=true"), None, None).await;
    assert_eq!(
        anonymous.status,
        StatusCode::UNAUTHORIZED,
        "audio: anonymous"
    );
    // Headerless players carry the token as `api_key`, the way PlaybackInfo
    // hands out its URLs.
    let direct = get(
        rig,
        &audio(&format!("stream.mp3?static=true&api_key={}", rig.secret)),
        None,
    )
    .await;
    assert_eq!(direct.status, StatusCode::OK, "audio: direct");
    assert!(
        direct.headers.get("content-encoding").is_none(),
        "audio: encoding"
    );
    assert!(direct.body == file, "audio: stream serves another file");

    // Unknown tails and non-track ids 404 on GET and HEAD alike.
    for (method, uri) in [
        ("GET", audio("bogus")),
        ("HEAD", audio("bogus")),
        ("GET", format!("/jellyfin/Audio/{ok_computer}/stream")),
    ] {
        let reply = send(rig, method, &uri, Some(auth), None).await;
        assert_eq!(reply.bare(), (404, 0), "audio: {method} {uri}");
    }

    for tail in [
        "universal?Container=mp3",
        "universal?Container=mp3%7Cmp4",
        "universal?Container=ogg&AudioCodec=opus",
        "stream?audioBitRate=64000",
    ] {
        let reply = get(rig, &audio(tail), Some(auth)).await;
        assert_eq!(reply.status, StatusCode::OK, "audio: {tail}");
        assert!(reply.body == file, "audio: {tail} serves another file");
    }
}

/// Finamp 1.0.1: direct play and downloads via `/Items/{id}/File`,
/// transcoded downloads via `/Audio/{id}/Universal` (capital U), and
/// transcoded playback via the HLS playlist, which is not offered while
/// the app has no ffmpeg.
async fn phase_finamp_file_universal_and_hls_routes(rig: &CompatApp, auth: &str) {
    let one = track_id(rig, auth, "One").await;
    let size = rig.file("one").len();
    let file = format!("/jellyfin/Items/{one}/File?ApiKey={}", rig.secret);
    let direct = get(rig, &file, None).await;
    assert_eq!(direct.bare(), (200, size), "finamp: File");
    assert_eq!(
        direct.header("accept-ranges"),
        "bytes",
        "finamp: accept-ranges"
    );
    let head = send(rig, "HEAD", &file, None, None).await;
    assert_eq!(head.bare(), (200, 0), "finamp: HEAD File");
    assert_eq!(
        head.header("content-length"),
        size.to_string(),
        "finamp: HEAD length"
    );
    let anonymous = refused(
        rig,
        "GET",
        &format!("/jellyfin/Items/{one}/File"),
        None,
        None,
    )
    .await;
    assert_eq!(
        anonymous.status,
        StatusCode::UNAUTHORIZED,
        "finamp: anonymous File"
    );

    let audio = |tail: &str| format!("/jellyfin/Audio/{one}/{tail}");
    let universal = get(
        rig,
        &audio(&format!("Universal?Container=mp3&ApiKey={}", rig.secret)),
        None,
    )
    .await;
    assert_eq!(universal.bare(), (200, size), "finamp: Universal");

    let query = format!(
        "audioCodec=aac&segmentContainer=ts&audioBitRate=128000&ApiKey={}",
        rig.secret
    );
    let playlist = get(rig, &audio(&format!("main.m3u8?{query}")), None).await;
    assert_eq!(playlist.status, StatusCode::NOT_FOUND, "finamp: HLS");
}

async fn phase_playback_info_urls_play_and_transcode_fields_follow_policy(
    rig: &CompatApp,
    auth: &str,
) {
    let one = track_id(rig, auth, "One").await;
    let info_uri = format!("/jellyfin/Items/{one}/PlaybackInfo");
    // The advertised direct URL plays with no auth header (Jellify, Manet).
    let info = json(rig, &info_uri, auth).await;
    let source = &info["MediaSources"][0];
    assert!(
        source.get("TranscodingUrl").is_none(),
        "playback_info: {source}"
    );
    let url = source["DirectStreamUrl"].as_str().expect("direct url");
    let path = url.strip_prefix("http://test.local").expect("origin");
    let played = get(rig, path, None).await;
    assert_eq!(
        played.bare(),
        (200, rig.file("one").len()),
        "playback_info: direct url"
    );

    // Without ffmpeg a low ceiling, in the query or in a POST body
    // (where Finamp's `UserId` is tolerated), still adds no transcoding
    // fields.
    let low = json(rig, &format!("{info_uri}?maxStreamingBitrate=64000"), auth).await;
    assert!(
        low["MediaSources"][0].get("TranscodingUrl").is_none(),
        "playback_info: {low}"
    );
    let body = json!({"MaxStreamingBitrate": 64000, "UserId": "zzz"});
    let posted = send(rig, "POST", &info_uri, Some(auth), Some(body)).await;
    assert_eq!(posted.status, StatusCode::OK, "playback_info POST");
    assert!(
        posted.json()["MediaSources"][0]
            .get("TranscodingUrl")
            .is_none(),
        "playback_info: transcoding offered without ffmpeg"
    );

    let unknown = format!("/jellyfin/Items/{}/PlaybackInfo", "c".repeat(32));
    assert_eq!(
        get(rig, &unknown, Some(auth)).await.status,
        StatusCode::NOT_FOUND,
        "playback_info unknown"
    );
}

/// With an ffmpeg (the stand-in) and transcoding on: the user policy and
/// System/Info offer it, a codec or a ceiling the source misses
/// transcodes, HLS plays, and PlaybackInfo adds the transcoding fields.
/// Turned off in Settings, transcoding is no longer offered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transcoding_answers_with_ffmpeg() {
    let rig = CompatApp::transcoding("jf-transcoding").await;
    let auth = finamp(&rig.secret);
    let one = track_id(&rig, &auth, "One").await;
    let transcoding = "EnableAudioPlaybackTranscoding";
    let login = "/jellyfin/Users/AuthenticateByName";
    let sign_in = || json!({"Username": PLAYER, "Pw": rig.secret});

    let echo = send(&rig, "POST", login, None, Some(sign_in()))
        .await
        .json();
    assert_eq!(echo["User"]["Policy"][transcoding], true);
    let me = json(&rig, "/jellyfin/Users/Me", &auth).await;
    assert_eq!(me["Policy"][transcoding], true);
    let info = json(&rig, "/jellyfin/System/Info", &auth).await;
    assert_eq!(info["EncoderLocation"], "System");

    // Accepted containers (first pipe variant wins) stream direct; a codec
    // mismatch or a client ceiling under the source bitrate transcodes, and
    // unknown codecs fall back to opus.
    let audio = |tail: &str| format!("/jellyfin/Audio/{one}/{tail}");
    for (tail, transcoded) in [
        ("universal?Container=mp3", None),
        ("universal?Container=mp3%7Cmp4", None),
        (
            "universal?Container=ogg&AudioCodec=opus",
            Some("ffmpeg stand-in: ogg "),
        ),
        (
            "universal?Container=ogg&AudioCodec=aac",
            Some("ffmpeg stand-in: ogg "),
        ),
        (
            "stream?audioBitRate=64000",
            Some("ffmpeg stand-in: mp3 64k\n"),
        ),
    ] {
        let reply = get(&rig, &audio(tail), Some(&auth)).await;
        assert_eq!(reply.status, StatusCode::OK, "{tail}");
        match transcoded {
            None => assert!(reply.body == rig.file("one"), "{tail} serves another file"),
            Some(marker) => {
                let body = String::from_utf8_lossy(&reply.body);
                assert!(body.starts_with(marker), "{tail}: {body}");
                assert_eq!(reply.header("accept-ranges"), "none", "{tail}");
            }
        }
    }

    // Finamp's transcoded playback: the HLS playlist and its one segment.
    let query = format!(
        "audioCodec=aac&segmentContainer=ts&audioBitRate=128000&ApiKey={}",
        rig.secret
    );
    let playlist = get(&rig, &audio(&format!("main.m3u8?{query}")), None).await;
    assert_eq!(playlist.status, StatusCode::OK);
    assert_eq!(
        playlist.header("content-type"),
        "application/vnd.apple.mpegurl"
    );
    let text = String::from_utf8(playlist.body).expect("utf-8 playlist");
    assert!(text.starts_with("#EXTM3U\n"), "{text}");
    assert!(text.contains("#EXT-X-PLAYLIST-TYPE:VOD"), "{text}");
    assert!(text.trim_end().ends_with("#EXT-X-ENDLIST"), "{text}");
    let segment = text
        .lines()
        .find(|line| !line.starts_with('#'))
        .expect("one segment line");
    assert_eq!(segment, format!("main.ts?{query}"));
    let head = send(
        &rig,
        "HEAD",
        &audio(&format!("main.m3u8?{query}")),
        None,
        None,
    )
    .await;
    assert_eq!(head.bare(), (200, 0));
    assert_eq!(head.header("content-length"), text.len().to_string());
    let ts = get(&rig, &audio(segment), None).await;
    assert_eq!(ts.status, StatusCode::OK);
    assert_eq!(
        String::from_utf8_lossy(&ts.body),
        "ffmpeg stand-in: mpegts 128k\n"
    );

    // PlaybackInfo offers transcoding; a low ceiling adds its fields.
    let info_uri = format!("/jellyfin/Items/{one}/PlaybackInfo");
    let info = json(&rig, &info_uri, &auth).await;
    let source = &info["MediaSources"][0];
    assert!(source.get("TranscodingUrl").is_none(), "{source}");
    assert_eq!(source["SupportsTranscoding"], true);
    let low = json(
        &rig,
        &format!("{info_uri}?maxStreamingBitrate=64000"),
        &auth,
    )
    .await;
    let source = &low["MediaSources"][0];
    // Relative to the address the app signed in with, which apps prefix.
    let transcode_url = source["TranscodingUrl"].as_str().expect("transcoding url");
    assert!(
        transcode_url.starts_with("/Audio/") && transcode_url.contains("AudioCodec=mp3"),
        "{transcode_url}"
    );
    assert_eq!(source["TranscodingSubProtocol"], "http");
    assert_eq!(source["TranscodingContainer"], "mp3");
    // Same through a POST body; an opus default rides the ogg container.
    rig.set_connect_apps(json!({"transcode_default_format": "opus"}))
        .await;
    let body = json!({"MaxStreamingBitrate": 64000, "UserId": "zzz"});
    let posted = send(&rig, "POST", &info_uri, Some(&auth), Some(body)).await;
    assert_eq!(posted.status, StatusCode::OK);
    assert_eq!(
        posted.json()["MediaSources"][0]["TranscodingContainer"],
        "ogg"
    );

    // Turned off, transcoding is offered nowhere.
    rig.set_connect_apps(json!({"transcoding_enabled": false}))
        .await;
    let echo = send(&rig, "POST", login, None, Some(sign_in()))
        .await
        .json();
    assert_eq!(echo["User"]["Policy"][transcoding], false);
    let me = json(&rig, "/jellyfin/Users/Me", &auth).await;
    assert_eq!(me["Policy"][transcoding], false);
    rig.stop().await;
}

/// The admin's view of who is listening: (track, progress, paused) per session.
async fn now_playing(rig: &CompatApp) -> Value {
    let admin = rig.app.login_admin().await;
    let (status, body) = rig
        .app
        .call(
            "GET",
            "/api/v3/now-playing",
            &[("authorization", admin.as_str())],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    Value::Array(
        body["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .map(|entry| {
                json!([
                    entry["track_name"],
                    entry["progress_ms"],
                    entry["is_paused"]
                ])
            })
            .collect(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_reports_drive_presence_and_scrobbles() {
    let rig = CompatApp::start("jf-sessions").await;
    let auth = finamp(&rig.secret);
    let post = |uri: &'static str, body: Option<Value>| {
        let rig = &rig;
        let auth = auth.clone();
        async move { send(rig, "POST", uri, Some(&auth), body).await.status }
    };
    let airbag = track_id(&rig, &auth, "Airbag").await;
    // Empty bodies, pings and capabilities accept silently.
    assert_eq!(
        post("/jellyfin/Sessions/Playing", None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        post("/jellyfin/Sessions/Playing/Ping", None).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        post("/jellyfin/Sessions/Capabilities/Full", Some(json!({}))).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(now_playing(&rig).await, json!([]));
    // Start shows the track as playing; progress moves it to the reported
    // position and paused state, and never counts a play.
    let start = json!({"ItemId": airbag, "PlaySessionId": "ps-1"});
    assert_eq!(
        post("/jellyfin/Sessions/Playing", Some(start)).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(now_playing(&rig).await, json!([["Airbag", null, false]]));
    let progress = json!({"ItemId": airbag, "PositionTicks": 20_000_000_i64, "IsPaused": true});
    assert_eq!(
        post("/jellyfin/Sessions/Playing/Progress", Some(progress)).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(now_playing(&rig).await, json!([["Airbag", 2000, true]]));
    assert_eq!(play_count(&rig, &auth, &airbag).await, 0);

    // Stopped always clears presence; it counts a play past 90%, or when
    // the position is omitted, but never below the threshold or on
    // failure. The ones that count go last: once they show, the others
    // would have.
    let runtime = 1_800_000_000_i64;
    let mut stops = Vec::new();
    for (name, body, counts) in [
        (
            "Paranoid Android",
            json!({"PositionTicks": 100_000_000_i64, "RunTimeTicks": runtime}),
            false,
        ),
        ("Teardrop", json!({"Failed": true}), false),
        (
            "One",
            json!({"PositionTicks": 1_700_000_000_i64, "RunTimeTicks": runtime}),
            true,
        ),
        ("Song A", json!({}), true),
    ] {
        let id = track_id(&rig, &auth, name).await;
        let start = json!({"ItemId": id});
        assert_eq!(
            post("/jellyfin/Sessions/Playing", Some(start)).await,
            StatusCode::NO_CONTENT
        );
        let mut body = body;
        body["ItemId"] = json!(id);
        assert_eq!(
            post("/jellyfin/Sessions/Playing/Stopped", Some(body.clone())).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(now_playing(&rig).await, json!([]), "{body}");
        stops.push((id, body, counts));
    }
    for (id, body, counts) in &stops {
        if *counts {
            rig.app
                .until("the play is counted", || async {
                    (play_count(&rig, &auth, id).await == 1).then_some(())
                })
                .await;
        } else {
            assert_eq!(play_count(&rig, &auth, id).await, 0, "{body}");
        }
    }
    for (id, body, counts) in &stops {
        assert_eq!(
            play_count(&rig, &auth, id).await,
            i64::from(*counts),
            "{body}"
        );
    }
    rig.stop().await;
}

/// The player's playback events, oldest first: (track, app, time heard,
/// how it ended, whether it counted).
fn playback_events(rig: &CompatApp) -> Vec<(String, String, i64, String, bool)> {
    rig.app
        .db()
        .prepare(
            "SELECT track_name, client, listened_ms, ended_by, counted \
             FROM media_playback_events ORDER BY rowid",
        )
        .expect("events query")
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .expect("events read")
        .collect::<Result<_, _>>()
        .expect("events decode")
}

/// A player app's stop records how the playback ended, beside what it
/// did before and with the same answer:
/// - Jellyfin: a stop at 30% is `stopped` at its position and counts no
///   play, one at 95% is `finished` and counts the play, a failed stop is
///   `failed` and counts nothing, a stop with no position is `unknown`
///   and counts, as before, and a position past the track's end is held
///   to its length;
/// - Subsonic: a `reportPlayback` stop is recorded under the app,
///   while one with `ignoreScrobble` and a `scrobble` call record nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_reports_record_how_each_playback_ended() {
    let rig = CompatApp::start("jf-playback-events").await;
    // Three minutes each, as the stops' run time says: the fixtures are
    // under a second long.
    rig.app
        .seed("UPDATE local_tracks SET duration_seconds = 180.0")
        .await;
    let auth = finamp(&rig.secret);
    let runtime = 1_800_000_000_i64;
    for (name, body) in [
        (
            "Paranoid Android",
            json!({"PositionTicks": 540_000_000_i64, "RunTimeTicks": runtime}),
        ),
        (
            "One",
            json!({"PositionTicks": 1_710_000_000_i64, "RunTimeTicks": runtime}),
        ),
        (
            "Teardrop",
            json!({"Failed": true, "PositionTicks": 100_000_000_i64}),
        ),
        ("Song A", json!({})),
        ("Airbag", json!({"PositionTicks": 3_000_000_000_i64})),
    ] {
        let mut body = body;
        body["ItemId"] = json!(track_id(&rig, &auth, name).await);
        let stopped = send(
            &rig,
            "POST",
            "/jellyfin/Sessions/Playing/Stopped",
            Some(&auth),
            Some(body),
        )
        .await;
        assert_eq!(stopped.bare(), (204, 0), "{name}");
    }
    let event = |name: &str, client: &str, heard: i64, ended_by: &str, counted: bool| {
        (
            name.to_owned(),
            client.to_owned(),
            heard,
            ended_by.to_owned(),
            counted,
        )
    };
    assert_eq!(
        playback_events(&rig),
        [
            event("Paranoid Android", "jellyfin", 54_000, "stopped", false),
            event("One", "jellyfin", 171_000, "finished", true),
            event("Teardrop", "jellyfin", 10_000, "failed", false),
            event("Song A", "jellyfin", 0, "unknown", true),
            event("Airbag", "jellyfin", 180_000, "finished", true),
        ]
    );
    let played = |name: &'static str| {
        let rig = &rig;
        let auth = auth.clone();
        async move { play_count(rig, &auth, &track_id(rig, &auth, name).await).await }
    };
    for (name, plays) in [
        ("Paranoid Android", 0),
        ("One", 1),
        ("Teardrop", 0),
        ("Song A", 1),
        ("Airbag", 1),
    ] {
        assert_eq!(played(name).await, plays, "{name}");
    }

    let subsonic = rig.subsonic_auth("events");
    let ask = |call: String| {
        let rig = &rig;
        let subsonic = subsonic.clone();
        async move {
            let (status, body) = rig
                .app
                .call_through_busy("GET", &rest(&call, &subsonic), &[], None)
                .await;
            assert_eq!(status, StatusCode::OK, "{call}: {body}");
            assert_eq!(
                body["subsonic-response"]["status"],
                json!("ok"),
                "{call}: {body}"
            );
            body
        }
    };
    let found = ask("search3?query=Airbag".to_owned()).await;
    let airbag = named(
        &found["subsonic-response"]["searchResult3"]["song"],
        "title",
        "Airbag",
    )["id"]
        .as_str()
        .expect("song id")
        .to_owned();
    let stop = |position_ms: i64, ignore: bool| {
        format!(
            "reportPlayback?mediaId={airbag}&mediaType=song&positionMs={position_ms}&state=stopped\
             &ignoreScrobble={ignore}"
        )
    };
    // Subsonic scrobble never writes a playback event; reportPlayback always
    // records how the playback ended, counting a play only when !ignoreScrobble
    // and the native threshold is reached.
    ask(format!("scrobble?id={airbag}&submission=true")).await;
    assert_eq!(playback_events(&rig).len(), 5, "scrobble records no event");
    ask(stop(0, true)).await;
    assert_eq!(
        playback_events(&rig)[5],
        event("Airbag", "subsonic", 0, "stopped", false)
    );
    ask(stop(0, false)).await;
    assert_eq!(
        playback_events(&rig)[6],
        event("Airbag", "subsonic", 0, "stopped", false)
    );
    ask(stop(170_000, false)).await;
    assert_eq!(
        playback_events(&rig)[7],
        event("Airbag", "subsonic", 170_000, "finished", true)
    );
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn playlists_create_add_move_remove() {
    let rig = CompatApp::start("jf-playlists").await;
    let auth = finamp(&rig.secret);
    let airbag = track_id(&rig, &auth, "Airbag").await;
    let paranoid = track_id(&rig, &auth, "Paranoid Android").await;
    let one = track_id(&rig, &auth, "One").await;
    let entries = |pid: &str| format!("/jellyfin/Playlists/{pid}/Items");
    // Unknown ids in the create body are skipped.
    let body = json!({"Name": "Road", "Ids": [airbag, "b".repeat(32)]});
    let created = send(&rig, "POST", "/jellyfin/Playlists", Some(&auth), Some(body)).await;
    let pid = created.json()["Id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    rig.jellyfin_ids_caught_up().await;
    let detail = json(&rig, &format!("/jellyfin/Playlists/{pid}"), &auth).await;
    assert_eq!(detail["Name"], "Road");
    assert_eq!(detail["ItemIds"], json!([airbag]));
    let page = json(&rig, &entries(&pid), &auth).await;
    let entry = page["Items"][0]["PlaylistItemId"]
        .as_str()
        .expect("entry id")
        .to_owned();

    // Add a second track, move the first entry to index 1, then remove it.
    let add = format!("{}?ids={paranoid}", entries(&pid));
    assert_eq!(
        send(&rig, "POST", &add, Some(&auth), None).await.status,
        StatusCode::NO_CONTENT
    );
    let moved = format!("{}/{entry}/Move/1", entries(&pid));
    assert_eq!(
        send(&rig, "POST", &moved, Some(&auth), None).await.status,
        StatusCode::NO_CONTENT
    );
    let page = json(&rig, &entries(&pid), &auth).await;
    assert_eq!(page["Items"][0]["Name"], "Paranoid Android");
    assert_eq!(page["Items"][1]["Name"], "Airbag");
    let remove = format!("{}?entryIds={entry}", entries(&pid));
    assert_eq!(
        send(&rig, "DELETE", &remove, Some(&auth), None)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let browse = json(&rig, "/jellyfin/Items?IncludeItemTypes=Playlist", &auth).await;
    assert_eq!(named(&browse["Items"], "Name", "Road")["ChildCount"], 1);

    // Query-parameter creation defaults the name.
    let created = send(
        &rig,
        "POST",
        &format!("/jellyfin/Playlists?ids={one}"),
        Some(&auth),
        None,
    )
    .await;
    let pid2 = created.json()["Id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    rig.jellyfin_ids_caught_up().await;
    let detail = json(&rig, &format!("/jellyfin/Playlists/{pid2}"), &auth).await;
    assert_eq!(detail["Name"], "Playlist");

    // Other users' playlists stay off the caller's list; the two-user
    // journey covers the switch that adds the public ones.
    let bob = rig.app.login_user("bob").await;
    let bob = [("authorization", bob.authorization.as_str())];
    for (name, public) in [("Bob Public", true), ("Bob Private", false)] {
        let (status, made) = rig
            .app
            .call(
                "POST",
                "/api/v3/playlists",
                &bob,
                Some(json!({"name": name})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let id = made["id"].as_str().expect("playlist id");
        let (status, body) = rig
            .app
            .call(
                "PATCH",
                &format!("/api/v3/playlists/{id}/visibility"),
                &bob,
                Some(json!({"is_public": public})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let browse = json(&rig, "/jellyfin/Items?IncludeItemTypes=Playlist", &auth).await;
    let mut listed: Vec<&str> = browse["Items"]
        .as_array()
        .expect("playlists")
        .iter()
        .filter_map(|item| item["Name"].as_str())
        .collect();
    listed.sort_unstable();
    assert_eq!(listed, ["Playlist", "Road"]);

    // A playlist id on a track route is a bare 404, never a native envelope.
    let reply = get(&rig, &format!("/jellyfin/Audio/{pid}/stream"), Some(&auth)).await;
    assert_eq!(reply.bare(), (404, 0));
    rig.stop().await;
}

/// A bad token is an empty 401; `api_key` in the query signs a request.
/// One item at the older address, the one with a user id in the path,
/// is the same item: the id is not read, the token decides whose library
/// answers.
async fn phase_token_transports_and_the_older_item_address(rig: &CompatApp, auth: &str) {
    let bad = refused(
        rig,
        "GET",
        "/jellyfin/Items",
        Some(&finamp("wrong-secret")),
        None,
    )
    .await;
    assert_eq!(bad.bare(), (401, 0), "tokens: bad token");
    let by_query = get(
        rig,
        &format!("/jellyfin/Items?api_key={}&Limit=0", rig.secret),
        None,
    )
    .await;
    assert_eq!(by_query.status, StatusCode::OK, "tokens: api_key query");

    let airbag = track_id(rig, auth, "Airbag").await;
    let newer = json(rig, &format!("/jellyfin/Items/{airbag}"), auth).await;
    for user in [rig.user_id.as_str(), "someone-else"] {
        let uri = format!("/jellyfin/Users/{user}/Items/{airbag}");
        assert_eq!(json(rig, &uri, auth).await, newer, "tokens: {user}");
        let anonymous = refused(rig, "GET", &uri, None, None).await;
        assert_eq!(anonymous.bare(), (401, 0), "tokens unauth: {user}");
    }
}

/// Point the app password `secret` at the token `token` instead, as one
/// made elsewhere could be: the Jellyfin API finds a token by its hash.
async fn retoken(rig: &CompatApp, secret: &str, token: &str) {
    use sha2::{Digest, Sha256};
    let hash = |raw: &str| hex::encode(Sha256::digest(raw.as_bytes()));
    let changed = rig
        .app
        .seed_with(
            "UPDATE auth_app_passwords SET secret_sha256 = ?1 WHERE secret_sha256 = ?2",
            [hash(token), hash(secret)],
        )
        .await;
    assert_eq!(changed, 1);
}

/// An app password ends in `=`. A player may send it as written or as
/// `%3D`, and both are the same token. The value is decoded once, and one
/// that does not decode is refused. A `+` stays a plus and is never a
/// space.
async fn phase_query_tokens_are_percent_decoded_exactly_once(rig: &CompatApp, auth: &str) {
    let one = track_id(rig, auth, "One").await;
    let secret = rig.secret.clone();
    let bare = secret.strip_suffix('=').expect("an app password ends in =");
    let first = secret.chars().next().expect("first character");
    let flipped = if first.is_ascii_uppercase() {
        first.to_ascii_lowercase()
    } else {
        first.to_ascii_uppercase()
    };
    let play =
        |key: &str, token: &str| format!("/jellyfin/Audio/{one}/stream?static=true&{key}={token}");
    for key in ["api_key", "ApiKey"] {
        for played in [
            secret.clone(),
            format!("{bare}%3D"),
            format!("{bare}%3d"),
            format!("%{:02X}{}%3D", u32::from(first), &bare[1..]),
        ] {
            let reply = get(rig, &play(key, &played), None).await;
            assert_eq!(reply.status, StatusCode::OK, "query_tokens: {key}={played}");
        }
        let mut refusals = vec![
            "wrong-secret%3D".to_owned(),
            // Encoded twice: decoded once it is the text `%3D`.
            format!("{bare}%253D"),
            // No trimming, no case folding, no padding added.
            bare.to_owned(),
            format!("{bare}%3D%20"),
            // Not percent-encoding, or not UTF-8 once decoded.
            format!("{bare}%3"),
            format!("{bare}%zz"),
            format!("{bare}%3D%ff"),
        ];
        if flipped != first {
            refusals.push(format!("{flipped}{}%3D", &bare[1..]));
        }
        for refused_token in refusals {
            let reply = refused(rig, "GET", &play(key, &refused_token), None, None).await;
            assert_eq!(
                reply.status,
                StatusCode::UNAUTHORIZED,
                "query_tokens refused: {key}={refused_token}"
            );
        }
    }
    // A token in a header is taken as written.
    let header = refused(
        rig,
        "GET",
        "/jellyfin/Items?Limit=0",
        Some(&finamp(&format!("{bare}%3D"))),
        None,
    )
    .await;
    assert_eq!(
        header.status,
        StatusCode::UNAUTHORIZED,
        "query_tokens header"
    );
    // A query token that does not decode refuses the request, even beside
    // a header token that is good.
    let beside = get(rig, "/jellyfin/Items?Limit=0", Some(auth)).await;
    assert_eq!(beside.status, StatusCode::OK, "query_tokens beside ok");
    let beside = refused(
        rig,
        "GET",
        "/jellyfin/Items?Limit=0&api_key=%zz",
        Some(auth),
        None,
    )
    .await;
    assert_eq!(
        beside.status,
        StatusCode::UNAUTHORIZED,
        "query_tokens beside bad"
    );

    // Plus and space: the player's token becomes `d+s=`, the admin's
    // `d s=`.
    retoken(rig, &secret, "d+s=").await;
    let admin = rig.admin_secret().await;
    retoken(rig, &admin, "d s=").await;
    for (token, name) in [
        ("d+s=", PLAYER),
        ("d%2Bs%3D", PLAYER),
        ("d%20s%3D", "admin"),
    ] {
        let me = json_anonymous(rig, &format!("/jellyfin/Users/Me?api_key={token}")).await;
        assert_eq!(me["Name"], json!(name), "query_tokens retoken: {token}");
    }
    retoken(rig, "d+s=", &secret).await;
    retoken(rig, "d s=", &admin).await;
}

async fn json_anonymous(rig: &CompatApp, uri: &str) -> Value {
    let reply = get(rig, uri, None).await;
    assert_eq!(reply.status, StatusCode::OK, "{uri}");
    reply.json()
}

/// The routes anyone may call while the API is on. Written out here, never
/// read from the table, so a row that turns public fails below.
const PUBLIC: [(&str, &str); 6] = [
    ("GET", "/jellyfin/System/Info/Public"),
    ("GET", "/jellyfin/QuickConnect/Enabled"),
    ("POST", "/jellyfin/Users/AuthenticateByName"),
    ("GET", "/jellyfin/Users/Public"),
    ("GET", "/jellyfin/Items/{item_id}/Images/{image_type}"),
    (
        "GET",
        "/jellyfin/Items/{item_id}/Images/{image_type}/{index}",
    ),
];

/// Every request of the walk comes from an address of its own, so no
/// refusal turns a later answer into a 429.
fn walker_address() -> String {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("10.77.{}.{}", n / 250, n % 250 + 1)
}

/// Each method of every row of the route table, each path parameter filled
/// with a dummy segment. A `GET` row also answers `HEAD` where the table
/// lists none.
fn walk() -> Vec<(&'static str, String, Access, &'static str)> {
    let mut requests = Vec::new();
    for row in ROUTES {
        let path = row
            .template
            .split('/')
            .map(|segment| {
                if segment.starts_with('{') {
                    "dummy"
                } else {
                    segment
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        let mut verbs = vec![row.verb.as_str()];
        let has_head = ROUTES
            .iter()
            .any(|other| other.template == row.template && other.verb == Verb::Head);
        if row.verb == Verb::Get && !has_head {
            verbs.push("HEAD");
        }
        for verb in verbs {
            requests.push((verb, path.clone(), row.access, row.template));
        }
    }
    requests
}

/// Who may call a route is the table's access column and nothing else:
/// with no token, every signed-in route answers an empty 401 and no public
/// one does, and a method a route does not serve is a 405.
async fn phase_every_route_is_public_or_signed_in_by_the_table(rig: &CompatApp) {
    let mut public: Vec<(&str, &str)> = ROUTES
        .iter()
        .filter(|row| row.access == Access::Public)
        .map(|row| (row.verb.as_str(), row.template))
        .collect();
    public.sort_unstable();
    let mut expected = PUBLIC.to_vec();
    expected.sort_unstable();
    assert_eq!(
        public, expected,
        "route_table: the public rows of the route table"
    );

    for (verb, path, access, template) in walk() {
        let from = walker_address();
        let headers = vec![("x-forwarded-for", from.as_str())];
        let reply = raw(rig, verb, &path, headers, None, None).await;
        let what = format!("route_table: {verb} {path}");
        match access {
            Access::SignedIn => assert_eq!(reply.bare(), (401, 0), "{what}"),
            Access::Public => {
                let expected = match (verb, template) {
                    ("POST", "/jellyfin/Users/AuthenticateByName") => StatusCode::BAD_REQUEST,
                    (_, template) if template.contains("/Images/") => StatusCode::NOT_FOUND,
                    _ => StatusCode::OK,
                };
                assert_eq!(reply.status, expected, "{what}");
            }
        }
    }
    for path in ["/jellyfin/Users/Public", "/jellyfin/users/public"] {
        let reply = get(rig, path, None).await;
        assert_eq!(reply.status, StatusCode::OK, "route_table: {path}");
        assert_eq!(reply.json(), json!([]), "route_table: {path}");
    }
    for (unserved, path) in unserved_methods() {
        let from = walker_address();
        let headers = vec![("x-forwarded-for", from.as_str())];
        let reply = raw(rig, unserved, &path, headers, None, None).await;
        let what = format!("route_table unserved: {unserved} {path}");
        assert_eq!(reply.status, StatusCode::METHOD_NOT_ALLOWED, "{what}");
    }
}

/// Turned off in Settings, every Jellyfin route 404s with an empty body,
/// signed in or not, a wrong method included, with CORS and no `Allow`.
async fn phase_disabled_jellyfin_api(rig: &CompatApp, auth: &str) {
    assert_eq!(
        get(rig, "/jellyfin/Users/Me", Some(auth)).await.status,
        StatusCode::OK,
        "disabled_api precondition: auth is valid while Jellyfin is on"
    );
    set_jellyfin(rig, false).await;
    for (uri, header) in [
        ("/jellyfin/System/Info/Public", None),
        ("/jellyfin/Items", Some(auth)),
    ] {
        assert_eq!(
            get(rig, uri, header).await.bare(),
            (404, 0),
            "disabled_api: {uri}"
        );
    }
    for (verb, path, _, _) in walk() {
        let from = walker_address();
        let headers = vec![("x-forwarded-for", from.as_str())];
        let reply = raw(rig, verb, &path, headers, None, None).await;
        assert_eq!(
            reply.bare(),
            (404, 0),
            "disabled_api: {verb} {path} with the API off"
        );
    }
    for (unserved, path) in unserved_methods() {
        let from = walker_address();
        let headers = vec![("x-forwarded-for", from.as_str())];
        let reply = raw(rig, unserved, &path, headers, None, None).await;
        let what = format!("disabled_api: {unserved} {path} with the API off");
        assert_eq!(reply.bare(), (404, 0), "{what}");
        assert_eq!(reply.header("access-control-allow-origin"), "*", "{what}");
        assert_eq!(reply.header("allow"), "", "{what}");
    }
}

/// One method each template of the route table does not serve, with its
/// path parameters filled as [`walk`] fills them.
fn unserved_methods() -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    for (_, path, _, template) in walk() {
        if out.iter().any(|(_, seen)| *seen == path) {
            continue;
        }
        let served = |method: &str| {
            ROUTES
                .iter()
                .any(|row| row.template == template && row.verb.as_str() == method)
        };
        let unserved = ["PATCH", "PUT", "DELETE", "POST"]
            .into_iter()
            .find(|method| !served(method))
            .expect("a method the template does not serve");
        out.push((unserved, path));
    }
    out
}

/// Only new guesses lock an address out. Wrong app passwords at sign-in
/// lock it; asking who may sign in never does. A device repeating one wrong
/// password or token, or still sending a revoked app password, is refused
/// every time without locking out its address: another app behind it then
/// signs in. Each case sends from an address of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sign_ins_lock_out_only_new_guesses() {
    let rig = CompatApp::start("jf-sign-in-lockout").await;
    let login = "/jellyfin/Users/AuthenticateByName";

    // New guesses lock the guesser out; the public list stays open to others.
    let guesser = vec![("x-forwarded-for", "10.78.0.1")];
    for guess in 0..5 {
        let body = json!({"Username": PLAYER, "Pw": format!("guess-{guess}")});
        let reply = raw(&rig, "POST", login, guesser.clone(), None, Some(body)).await;
        assert_eq!(reply.bare(), (401, 0), "guess {guess}");
    }
    let locked = raw(&rig, "GET", "/jellyfin/Users/Public", guesser, None, None).await;
    assert_eq!(locked.status, StatusCode::TOO_MANY_REQUESTS, "guesser");
    assert!(!locked.header("retry-after").is_empty(), "Retry-After");

    let asker = vec![("x-forwarded-for", "10.78.0.2")];
    for _ in 0..6 {
        let reply = raw(
            &rig,
            "GET",
            "/jellyfin/Users/Public",
            asker.clone(),
            None,
            None,
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "asker");
    }

    // A repeated wrong credential is counted once a minute. The sign-ins
    // stay under the public bucket's burst of 20; the token's repeats past
    // their own bucket's burst are told to wait.
    let household = vec![("x-forwarded-for", "10.78.2.1")];
    for _ in 0..19 {
        let body = json!({"Username": PLAYER, "Pw": "mistyped"});
        let reply = raw(&rig, "POST", login, household.clone(), None, Some(body)).await;
        assert_eq!(reply.bare(), (401, 0), "repeated password");
    }
    let stale = finamp("a-deleted-users-token");
    for _ in 0..50 {
        let me = "/jellyfin/Users/Me";
        let reply = raw(&rig, "GET", me, household.clone(), Some(&stale), None).await;
        assert!(
            matches!(reply.bare(), (401, 0) | (429, 0)),
            "repeated token: {:?}",
            reply.bare()
        );
    }
    let body = json!({"Username": PLAYER, "Pw": rig.secret});
    let signed_in = raw(&rig, "POST", login, household, None, Some(body)).await;
    assert_eq!(signed_in.status, StatusCode::OK, "after repeats");

    // A revoked app password.
    let dave = rig.app.login_user("dave").await;
    let dave = [("authorization", dave.authorization.as_str())];
    let (status, created) = rig
        .app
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
    let revoke = crate::common::through_busy(|| rig.app.raw("DELETE", &uri, &dave, None)).await;
    assert_eq!(revoke.0, StatusCode::NO_CONTENT);

    let household = vec![("x-forwarded-for", "10.78.1.1")];
    let old_phone = finamp(revoked);
    for _ in 0..50 {
        let reply = raw(
            &rig,
            "GET",
            "/jellyfin/Users/Me",
            household.clone(),
            Some(&old_phone),
            None,
        )
        .await;
        assert_eq!(reply.bare(), (401, 0), "revoked token");
    }
    for _ in 0..5 {
        let body = json!({"Username": "dave", "Pw": revoked});
        let reply = raw(&rig, "POST", login, household.clone(), None, Some(body)).await;
        assert_eq!(reply.bare(), (401, 0), "revoked sign-in");
    }

    let body = json!({"Username": PLAYER, "Pw": rig.secret});
    let signed_in = raw(&rig, "POST", login, household.clone(), None, Some(body)).await;
    assert_eq!(signed_in.status, StatusCode::OK, "after the revoked one");
    let token = signed_in.json()["AccessToken"]
        .as_str()
        .expect("access token")
        .to_owned();
    let me = raw(
        &rig,
        "GET",
        "/jellyfin/Users/Me",
        household,
        Some(&finamp(&token)),
        None,
    )
    .await;
    assert_eq!(me.status, StatusCode::OK, "after the revoked one");
    rig.stop().await;
}

/// A track id the upgrade carried from v2 is the id: after a restart the
/// listing answers it, since Finamp matches answers by the id it asked for,
/// and it streams with ranges and its auth. Before the row lands it is a 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_track_id_carried_from_v2_streams_and_is_handed_out() {
    const CARRIED: &str = "c0ffeec0ffeec0ffeec0ffeec0ffee00";
    let mut rig = CompatApp::start("jf-carried-id").await;
    let auth = finamp(&rig.secret);
    let one = track_id(&rig, &auth, "One").await;
    let stream = format!("/jellyfin/Audio/{CARRIED}/stream");
    assert_eq!(get(&rig, &stream, Some(&auth)).await.status, 404);

    let track: String = rig
        .app
        .db()
        .query_row(
            "SELECT internal_id FROM compat_jellyfin_ids WHERE jellyfin_id = ?1",
            [&one],
            |row| row.get(0),
        )
        .expect("the track's id is stored");
    rig.app
        .seed_with(
            "DELETE FROM compat_jellyfin_ids WHERE jellyfin_id = ?1",
            [&one],
        )
        .await;
    rig.app
        .seed_with(
            "INSERT INTO compat_jellyfin_ids (jellyfin_id, kind, internal_id, current) \
             VALUES (?1, 'track', ?2, 1)",
            [CARRIED, track.as_str()],
        )
        .await;
    rig.app = rig.app.restart().await;
    rig.jellyfin_ids_caught_up().await;

    assert_eq!(track_id(&rig, &auth, "One").await, CARRIED);
    let file = rig.file("one");
    assert_eq!(
        refused(&rig, "GET", &stream, None, None).await.status,
        StatusCode::UNAUTHORIZED
    );
    let whole = get(&rig, &stream, Some(&auth)).await;
    assert_eq!(whole.status, StatusCode::OK);
    assert!(whole.body == file, "stream serves another file");
    let part = raw(
        &rig,
        "GET",
        &stream,
        vec![("range", "bytes=0-9")],
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert!(part.body == file[..10], "the range serves another part");
    rig.stop().await;
}

/// The sign-in layer hands each handler its own caller: a private
/// playlist answers its owner, is not found for another user, and needs a
/// token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_private_playlist_answers_only_its_owner() {
    let rig = CompatApp::start("jf-private-playlist").await;
    let auth = finamp(&rig.secret);
    let created = send(
        &rig,
        "POST",
        "/jellyfin/Playlists",
        Some(&auth),
        Some(json!({"Name": "Mine"})),
    )
    .await;
    let pid = created.json()["Id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    rig.jellyfin_ids_caught_up().await;
    let uri = format!("/jellyfin/Playlists/{pid}");
    let carol = rig.app.login_user("carol").await;
    let carol = finamp(&rig.app_password(&carol.authorization).await);

    assert_eq!(
        refused(&rig, "GET", &uri, None, None).await.bare(),
        (401, 0)
    );
    assert_eq!(get(&rig, &uri, Some(&carol)).await.bare(), (404, 0));
    assert_eq!(json(&rig, &uri, &auth).await["Name"], "Mine");
    rig.stop().await;
}

/// No Jellyfin list answers more than 20,000 items, whatever its `Limit`
/// says, and its total still counts every match, so an app that pages gets
/// the rest. A scoped list asked for everything with `Limit=0` (an album
/// artist's tracks) stops at the same cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_stops_at_the_cap_and_counts_every_match() {
    const TRACKS: usize = 20_001;
    let rig = CompatApp::unscanned("jf-list-cap").await;
    // One album artist with a hundred tracks to an album: an album's
    // credit counts are worked out again for each track added to it.
    rig.app
        .seed(format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('art-big', 'Big Band', 'big band', 'group', 1, 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, \
             grouping_source, created_at, updated_at) \
             WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n \
             WHERE i < {TRACKS} / 100) \
             SELECT printf('alb-%03d', i), 'root', printf('big-%03d', i), \
             printf('Volume %03d', i), printf('volume %03d', i), 'Big Band', 'big band', \
             'art-big', 2000, 'automatic', 1, 1 FROM n; \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, track_number, duration_seconds, \
             file_format, ingest_source, imported_at, membership_source) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {TRACKS}) \
             SELECT printf('trk-%05d', i), printf('alb-%03d', i / 100), 'root', \
             printf('/music/big/%05d.flac', i), printf('big/%05d.flac', i), \
             printf('h%05d', i), 1000, 1, 'r1', printf('Track %05d', i), \
             printf('track %05d', i), 'Big Band', 'big band', printf('Volume %03d', i / 100), \
             printf('volume %03d', i / 100), 'Big Band', 'big band', i % 100 + 1, 60.0, \
             'flac', 'scan', i, 'automatic' FROM n; \
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             SELECT id, 0, 'art-big', 'main' FROM local_tracks WHERE id LIKE 'trk-%';"
        ))
        .await;
    rig.jellyfin_ids_caught_up().await;
    let auth = finamp(&rig.secret);
    let items = |page: &Value| page["Items"].as_array().expect("item list").len();

    let asked_for_all = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=Audio&Recursive=true&Limit=1000000",
        &auth,
    )
    .await;
    assert_eq!(items(&asked_for_all), 20_000);
    assert_eq!(asked_for_all["TotalRecordCount"], TRACKS);

    let rest = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=Audio&Recursive=true&StartIndex=20000&Limit=100",
        &auth,
    )
    .await;
    assert_eq!(items(&rest), 1);
    assert_eq!(rest["Items"][0]["Name"], "Track 20001");
    assert_eq!(rest["TotalRecordCount"], TRACKS);

    let band = artist_id(&rig, &auth, "Big Band").await;
    let everything = json(
        &rig,
        &format!(
            "/jellyfin/Items?IncludeItemTypes=Audio&Recursive=true&Limit=0&AlbumArtistIds={band}"
        ),
        &auth,
    )
    .await;
    assert_eq!(items(&everything), 20_000);
    assert_eq!(everything["TotalRecordCount"], TRACKS);
    rig.stop().await;
}

/// Finamp's "Download library" sends no `Limit`, and Jellyfin then answers
/// every match: its album and artist calls under the library view, and
/// its `Ids` batches, get every item, not the first 100. A list under an
/// artist still gets 100. Its call for
/// loose tracks (`Recursive=false` under the library view) answers none,
/// as only artists sit there in Jellyfin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finamps_library_download_gets_every_item() {
    const ALBUMS: usize = 150;
    let rig = CompatApp::unscanned("jf-finamp-download").await;
    rig.app
        .seed(format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {ALBUMS}) \
             SELECT printf('art-%03d', i), printf('Band %03d', i), printf('band %03d', i), \
             'group', 1, 1 FROM n; \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, \
             grouping_source, created_at, updated_at) \
             SELECT printf('alb-%03d', substr(id, 5)), 'root', printf('key-%s', id), \
             printf('Album %s', substr(id, 5)), printf('album %s', substr(id, 5)), \
             display_name, folded_name, id, 2000, 'automatic', 1, 1 FROM local_artists \
             WHERE id LIKE 'art-%'; \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, track_number, duration_seconds, \
             file_format, ingest_source, imported_at, membership_source) \
             SELECT printf('trk-%s', substr(id, 5)), id, 'root', \
             printf('/music/%s/01.flac', id), printf('%s/01.flac', id), printf('h-%s', id), \
             1000, 1, 'r1', 'Song', 'song', album_artist_name, album_artist_name_folded, \
             title, title_folded, album_artist_name, album_artist_name_folded, 1, 60.0, \
             'flac', 'scan', 1, 'automatic' FROM local_albums WHERE id LIKE 'alb-%'; \
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             SELECT id, 0, printf('art-%s', substr(id, 5)), 'main' FROM local_tracks \
             WHERE id LIKE 'trk-%';"
        ))
        .await;
    rig.jellyfin_ids_caught_up().await;
    let auth = finamp(&rig.secret);
    let views = json(&rig, "/jellyfin/UserViews", &auth).await;
    let library = views["Items"][0]["Id"]
        .as_str()
        .expect("view id")
        .to_owned();
    let user = &rig.user_id;
    let listed = |kind: &str, recursive: &str| {
        format!(
            "/jellyfin/Users/{user}/Items?ParentId={library}&IncludeItemTypes={kind}\
             &Recursive={recursive}"
        )
    };
    let items = |page: &Value| page["Items"].as_array().expect("item list").clone();

    let albums = json(&rig, &listed("MusicAlbum", "true"), &auth).await;
    assert_eq!(items(&albums).len(), ALBUMS);
    assert_eq!(albums["TotalRecordCount"], ALBUMS);

    let ids = items(&albums)
        .iter()
        .map(|album| album["Id"].as_str().expect("album id").to_owned())
        .collect::<Vec<_>>()
        .join(",");
    let batch = json(&rig, &format!("/jellyfin/Items?Ids={ids}"), &auth).await;
    assert_eq!(items(&batch).len(), ALBUMS);

    let artists = json(&rig, &listed("MusicArtist", "true"), &auth).await;
    assert!(
        items(&artists).len() > 100,
        "{}",
        artists["TotalRecordCount"]
    );

    // A parent the list does not narrow by (an artist, as Music Assistant
    // sends for an artist's albums) keeps the page of 100.
    let artist = items(&artists)[0]["Id"]
        .as_str()
        .expect("artist id")
        .to_owned();
    let under_artist = json(
        &rig,
        &format!("/jellyfin/Users/{user}/Items?ParentId={artist}&IncludeItemTypes=MusicAlbum"),
        &auth,
    )
    .await;
    assert_eq!(items(&under_artist).len(), 100);

    let loose = json(&rig, &listed("Audio", "false"), &auth).await;
    assert_eq!(items(&loose).len(), 0);
    assert_eq!(loose["TotalRecordCount"], 0);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_stream_honours_etag_if_match_and_if_range() {
    use axum::body::Body;
    use axum::http::{HeaderValue, Request, header};

    let rig = CompatApp::transcoding("jf-audio-etag").await;
    let auth = finamp(&rig.secret);
    let one = track_id(&rig, &auth, "One").await;
    let file = rig.file("one");
    let direct_uri = format!("/jellyfin/Audio/{one}/stream?static=true");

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

    // 1) Direct play returns a strong ETag.
    let direct = get(&rig, &direct_uri, Some(&auth)).await;
    assert_eq!(direct.status, StatusCode::OK);
    assert_eq!(direct.body, file);
    let etag = direct
        .headers
        .get(header::ETAG)
        .expect("ETag present on Jellyfin direct stream")
        .to_str()
        .expect("ascii etag")
        .to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");

    // 2) Matching If-Match -> 200; mismatched -> 412; multi-header -> 200; non-ASCII -> 412.
    let ok = raw(
        &rig,
        "GET",
        &direct_uri,
        vec![("if-match", &etag)],
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK);
    let bad = raw(
        &rig,
        "GET",
        &direct_uri,
        vec![("if-match", "\"stale\"")],
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(bad.status, StatusCode::PRECONDITION_FAILED);

    let multi = Request::builder()
        .method("GET")
        .uri(&direct_uri)
        .header("host", "test.local")
        .header(header::AUTHORIZATION, &auth)
        .header(header::IF_MATCH, "\"other\"")
        .header(header::IF_MATCH, &etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send_req(multi).await.0, StatusCode::OK);

    let non_ascii = Request::builder()
        .method("GET")
        .uri(&direct_uri)
        .header("host", "test.local")
        .header(header::AUTHORIZATION, &auth)
        .header(
            header::IF_MATCH,
            HeaderValue::from_bytes(b"\"\xff\"").unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(send_req(non_ascii).await.0, StatusCode::PRECONDITION_FAILED);

    // 3) Matching If-Range + Range -> 206; mismatched If-Range + Range -> 200 full body.
    let ranged = raw(
        &rig,
        "GET",
        &direct_uri,
        vec![("range", "bytes=0-3"), ("if-range", &etag)],
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(ranged.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(ranged.body, &file[..4]);

    let fallback = raw(
        &rig,
        "GET",
        &direct_uri,
        vec![("range", "bytes=0-3"), ("if-range", "\"stale\"")],
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(fallback.status, StatusCode::OK);
    assert_eq!(fallback.body, file);

    // 4) Transcoded Jellyfin stream: If-Match: * -> 200; specific tag -> 412.
    let transcode_uri =
        format!("/jellyfin/Audio/{one}/stream.mp3?audioCodec=mp3&audioBitRate=128000");
    let star = raw(
        &rig,
        "GET",
        &transcode_uri,
        vec![("if-match", "*")],
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(star.status, StatusCode::OK);
    let tagged = raw(
        &rig,
        "GET",
        &transcode_uri,
        vec![("if-match", "\"any-tag\"")],
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(tagged.status, StatusCode::PRECONDITION_FAILED);

    rig.stop().await;
}

/// Multi-album-artist ownership and credit arrays in Jellyfin:
/// `/Artists/AlbumArtists` lists every credited album artist (not track-only
/// guests) with accurate album/song counts and cumulative ticks, `/Items`
/// honours `AlbumArtistIds` and excludes owned joint albums from
/// `ContributingArtistIds`, `MusicAlbum` and `Audio` emit all album artists,
/// retired albums stay excluded, and marking a co-album-artist played marks
/// the joint album's tracks played.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_album_artist_ownership_and_credits_in_jellyfin() {
    let rig = CompatApp::unscanned("jf-multi-album-artist").await;
    rig.app
        .seed(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES
                 ('alan', 'Alan Menken', 'alan menken', 'person', 1000, 1000),
                 ('howard', 'Howard Ashman', 'howard ashman', 'person', 1100, 1100),
                 ('tim', 'Tim Rice', 'tim rice', 'person', 1200, 1200),
                 ('robin', 'Robin Williams', 'robin williams', 'person', 1300, 1300);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_name, album_artist_name_folded, album_artist_id, year,
                 grouping_source, created_at, updated_at, retired_into_album_id) VALUES
                 ('al-joint', 'r1', 'g-joint', 'Aladdin', 'aladdin',
                  'Alan Menken, Howard Ashman & Tim Rice', 'alan menken, howard ashman & tim rice',
                  'alan', 1992, 'automatic', 1000, 1000, NULL),
                 ('al-retired', 'r1', 'g-ret', 'Retired Joint', 'retired joint',
                  'Alan Menken, Howard Ashman & Tim Rice', 'alan menken, howard ashman & tim rice',
                  'alan', 1992, 'automatic', 900, 900, 'al-joint');
             INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES
                 ('al-joint', 0, 'alan', 'main'),
                 ('al-joint', 1, 'howard', 'main'),
                 ('al-joint', 2, 'tim', 'main'),
                 ('al-joint', 3, 'howard', 'main'),
                 ('al-retired', 0, 'alan', 'main'),
                 ('al-retired', 1, 'howard', 'main'),
                 ('al-retired', 2, 'tim', 'main');
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash,
                 file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name,
                 artist_name_folded, album_title, album_title_folded, album_artist_name,
                 album_artist_name_folded, disc_number, track_number, year, duration_seconds,
                 file_format, availability, ingest_source, imported_at, membership_source) VALUES
                 ('tj1', 'al-joint', 'r1', '/m/01.flac', '01.flac', 'hj1', 4000000, 1, 'sj1',
                  'Friend Like Me', 'friend like me', 'Robin Williams', 'robin williams',
                  'Aladdin', 'aladdin', 'Alan Menken, Howard Ashman & Tim Rice',
                  'alan menken, howard ashman & tim rice', 1, 1, 1992, 120.0, 'flac', 'indexed',
                  'scan', 1000, 'automatic'),
                 ('tj2', 'al-joint', 'r1', '/m/02.flac', '02.flac', 'hj2', 4000000, 1, 'sj2',
                  'A Whole New World', 'a whole new world', 'Alan Menken', 'alan menken',
                  'Aladdin', 'aladdin', 'Alan Menken, Howard Ashman & Tim Rice',
                  'alan menken, howard ashman & tim rice', 1, 2, 1992, 180.0, 'flac', 'indexed',
                  'scan', 1100, 'automatic'),
                 ('tr1', 'al-retired', 'r1', '/m/r1.flac', 'r1.flac', 'hr1', 3000000, 1, 'sr1',
                  'Retired Track', 'retired track', 'Alan Menken', 'alan menken',
                  'Retired Joint', 'retired joint', 'Alan Menken, Howard Ashman & Tim Rice',
                  'alan menken, howard ashman & tim rice', 1, 1, 1992, 99.0, 'flac', 'indexed',
                  'scan', 900, 'automatic');
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES
                 ('tj1', 0, 'robin', 'main'),
                 ('tj1', 1, 'howard', 'main'),
                 ('tj2', 0, 'alan', 'main'),
                 ('tr1', 0, 'alan', 'main');",
        )
        .await;
    rig.jellyfin_ids_caught_up().await;

    let auth = finamp(&rig.secret);
    let user = &rig.user_id;

    // 1) /Artists/AlbumArtists lists Alan, Howard, Tim (not Robin) with exact counts and ticks.
    let album_artists = json(&rig, "/jellyfin/Artists/AlbumArtists", &auth).await;
    assert_eq!(album_artists["TotalRecordCount"], 3, "{album_artists}");
    let aa_items = album_artists["Items"].as_array().expect("items");
    let aa_names: Vec<&str> = aa_items
        .iter()
        .map(|item| item["Name"].as_str().expect("name"))
        .collect();
    assert_eq!(aa_names, ["Alan Menken", "Howard Ashman", "Tim Rice"]);
    let alan_id = aa_items[0]["Id"].as_str().expect("alan id").to_owned();
    let howard_id = aa_items[1]["Id"].as_str().expect("howard id").to_owned();
    let tim_id = aa_items[2]["Id"].as_str().expect("tim id").to_owned();
    let robin_id = artist_id(&rig, &auth, "Robin Williams").await;

    for (label, id) in [("alan", &alan_id), ("howard", &howard_id), ("tim", &tim_id)] {
        let detail = json(&rig, &format!("/jellyfin/Users/{user}/Items/{id}"), &auth).await;
        assert_eq!(detail["AlbumCount"], 1, "{label}: {detail}");
        assert_eq!(detail["SongCount"], 2, "{label}: {detail}");
        assert_eq!(
            detail["CumulativeRunTimeTicks"], 3_000_000_000_i64,
            "{label}: {detail}"
        );
    }

    // 2) AlbumArtistIds returns Aladdin for Howard and Tim; ContributingArtistIds returns Aladdin
    // for track-only guest Robin and NOT for co-album-artist Howard.
    let mut aladdin_id = String::new();
    for (label, id) in [("howard", &howard_id), ("tim", &tim_id)] {
        let albums = json(
            &rig,
            &format!("/jellyfin/Items?IncludeItemTypes=MusicAlbum&AlbumArtistIds={id}"),
            &auth,
        )
        .await;
        assert_eq!(albums["TotalRecordCount"], 1, "{label}: {albums}");
        assert_eq!(albums["Items"][0]["Name"], "Aladdin");
        aladdin_id = albums["Items"][0]["Id"]
            .as_str()
            .expect("album id")
            .to_owned();
    }

    let robin_contrib = json(
        &rig,
        &format!("/jellyfin/Items?IncludeItemTypes=MusicAlbum&ContributingArtistIds={robin_id}"),
        &auth,
    )
    .await;
    assert_eq!(robin_contrib["TotalRecordCount"], 1, "{robin_contrib}");
    assert_eq!(robin_contrib["Items"][0]["Id"], aladdin_id);

    let howard_contrib = json(
        &rig,
        &format!("/jellyfin/Items?IncludeItemTypes=MusicAlbum&ContributingArtistIds={howard_id}"),
        &auth,
    )
    .await;
    assert_eq!(
        howard_contrib["TotalRecordCount"], 0,
        "co-album-artist must not appear under ContributingArtistIds: {howard_contrib}"
    );

    // 3) Audio query with AlbumArtistIds returns both live tracks and excludes the retired album's track.
    let howard_audio = json(
        &rig,
        &format!("/jellyfin/Items?IncludeItemTypes=Audio&AlbumArtistIds={howard_id}"),
        &auth,
    )
    .await;
    assert_eq!(howard_audio["TotalRecordCount"], 2, "{howard_audio}");
    let track_items = howard_audio["Items"].as_array().expect("audio items");
    assert_eq!(track_items.len(), 2);

    let expected_pairs = json!([
        {"Name": "Alan Menken", "Id": alan_id},
        {"Name": "Howard Ashman", "Id": howard_id},
        {"Name": "Tim Rice", "Id": tim_id},
    ]);

    // 4) MusicAlbum and Audio DTOs emit full AlbumArtist and all 3 AlbumArtists / ArtistItems / Artists.
    let album_dto = json(
        &rig,
        &format!("/jellyfin/Users/{user}/Items/{aladdin_id}"),
        &auth,
    )
    .await;
    assert_eq!(
        album_dto["AlbumArtist"],
        "Alan Menken, Howard Ashman & Tim Rice"
    );
    assert_eq!(album_dto["AlbumArtists"], expected_pairs);
    assert_eq!(album_dto["ArtistItems"], expected_pairs);
    assert_eq!(
        album_dto["Artists"],
        json!(["Alan Menken", "Howard Ashman", "Tim Rice"])
    );

    let tj1_id = track_items
        .iter()
        .find(|item| item["Name"] == "Friend Like Me")
        .expect("tj1")["Id"]
        .as_str()
        .expect("tj1 id")
        .to_owned();
    let tj2_id = track_items
        .iter()
        .find(|item| item["Name"] == "A Whole New World")
        .expect("tj2")["Id"]
        .as_str()
        .expect("tj2 id")
        .to_owned();
    let audio_dto = json(
        &rig,
        &format!("/jellyfin/Users/{user}/Items/{tj1_id}"),
        &auth,
    )
    .await;
    assert_eq!(
        audio_dto["AlbumArtist"],
        "Alan Menken, Howard Ashman & Tim Rice"
    );
    assert_eq!(audio_dto["AlbumArtists"], expected_pairs);

    // 5) Marking co-album-artist Howard played marks all tracks of Aladdin played.
    let marked = send(
        &rig,
        "POST",
        &format!("/jellyfin/Users/{user}/PlayedItems/{howard_id}"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(marked.status, StatusCode::OK, "mark co-album-artist played");
    for tid in [&tj1_id, &tj2_id] {
        let track = json(&rig, &format!("/jellyfin/Users/{user}/Items/{tid}"), &auth).await;
        assert_eq!(
            track["UserData"]["Played"], true,
            "marking co-album-artist played must mark {tid} played: {track}"
        );
    }

    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn started_bounded_start_time_and_favorites_filters_and_hls_head() {
    let rig = CompatApp::transcoding("jf-favorites-hls-head").await;
    let auth = finamp(&rig.secret);
    let user = rig.user_id.clone();

    let airbag = track_id(&rig, &auth, "Airbag").await;
    let one = track_id(&rig, &auth, "One").await;
    let ok_computer = album_id(&rig, &auth, "OK Computer").await;
    let radiohead = artist_id(&rig, &auth, "Radiohead").await;

    // 1. HEAD on Jellyfin HLS segment main.ts must answer 200 without spawning ffmpeg.
    let hls_head = send(
        &rig,
        "HEAD",
        &format!("/jellyfin/Audio/{airbag}/main.ts?AudioCodec=mp3&MaxStreamingBitrate=128000"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(
        hls_head.status,
        StatusCode::OK,
        "HEAD on Jellyfin HLS main.ts must succeed: {:?}",
        hls_head.headers
    );
    assert!(hls_head.body.is_empty());
    assert_eq!(hls_head.header("accept-ranges"), "none");
    assert!(
        hls_head.headers.get("content-length").is_none(),
        "HLS transcode HEAD must omit Content-Length: {:?}",
        hls_head.headers
    );
    assert!(
        rig.ffmpeg_runs("airbag").is_empty(),
        "HEAD on main.ts must not spawn ffmpeg"
    );

    // 2. Favorite Airbag, One, OK Computer, and Radiohead, then test combined filters.
    for id in [&airbag, &one, &ok_computer, &radiohead] {
        let starred = send(
            &rig,
            "POST",
            &format!("/jellyfin/Users/{user}/FavoriteItems/{id}"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(starred.status, StatusCode::OK, "star {id}");
    }

    let names = |body: &Value| -> Vec<String> {
        body["Items"]
            .as_array()
            .expect("Items")
            .iter()
            .map(|i| i["Name"].as_str().expect("Name").to_owned())
            .collect()
    };

    let by_artist = json(
        &rig,
        &format!("/jellyfin/Items?IncludeItemTypes=Audio&IsFavorite=true&ArtistIds={radiohead}"),
        &auth,
    )
    .await;
    assert_eq!(by_artist["TotalRecordCount"], 1, "{by_artist}");
    assert_eq!(names(&by_artist), vec!["Airbag"]);

    let by_search = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=Audio&IsFavorite=true&SearchTerm=One",
        &auth,
    )
    .await;
    assert_eq!(by_search["TotalRecordCount"], 1, "{by_search}");
    assert_eq!(names(&by_search), vec!["One"]);

    let by_parent = json(
        &rig,
        &format!("/jellyfin/Items?IncludeItemTypes=Audio&IsFavorite=true&ParentId={ok_computer}"),
        &auth,
    )
    .await;
    assert_eq!(by_parent["TotalRecordCount"], 1, "{by_parent}");
    assert_eq!(names(&by_parent), vec!["Airbag"]);

    let sorted_asc = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=Audio&IsFavorite=true&SortBy=SortName&SortOrder=Ascending",
        &auth,
    )
    .await;
    assert_eq!(names(&sorted_asc), vec!["Airbag", "One"]);

    let sorted_desc = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=Audio&IsFavorite=true&SortBy=SortName&SortOrder=Descending",
        &auth,
    )
    .await;
    assert_eq!(names(&sorted_desc), vec!["One", "Airbag"]);

    let fav_artists_items = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=MusicArtist&IsFavorite=true",
        &auth,
    )
    .await;
    assert_eq!(
        fav_artists_items["TotalRecordCount"], 1,
        "{fav_artists_items}"
    );
    assert_eq!(names(&fav_artists_items), vec!["Radiohead"]);

    let fav_artists = json(&rig, "/jellyfin/Artists?IsFavorite=true", &auth).await;
    assert_eq!(fav_artists["TotalRecordCount"], 1, "{fav_artists}");
    assert_eq!(names(&fav_artists), vec!["Radiohead"]);

    let fav_album_artists = json(
        &rig,
        "/jellyfin/Artists/AlbumArtists?IsFavorite=true",
        &auth,
    )
    .await;
    assert_eq!(
        fav_album_artists["TotalRecordCount"], 1,
        "{fav_album_artists}"
    );
    assert_eq!(names(&fav_album_artists), vec!["Radiohead"]);

    let fav_genres = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=MusicGenre&IsFavorite=true",
        &auth,
    )
    .await;
    assert_eq!(fav_genres["TotalRecordCount"], 0, "{fav_genres}");

    // Favorite MusicAlbum + ArtistIds / SearchTerm filters.
    let fav_albums = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=MusicAlbum&IsFavorite=true",
        &auth,
    )
    .await;
    assert_eq!(fav_albums["TotalRecordCount"], 1, "{fav_albums}");
    assert_eq!(names(&fav_albums), vec!["OK Computer"]);

    let fav_albums_by_artist = json(
        &rig,
        &format!(
            "/jellyfin/Items?IncludeItemTypes=MusicAlbum&IsFavorite=true&ArtistIds={radiohead}"
        ),
        &auth,
    )
    .await;
    assert_eq!(
        fav_albums_by_artist["TotalRecordCount"], 1,
        "{fav_albums_by_artist}"
    );
    assert_eq!(names(&fav_albums_by_artist), vec!["OK Computer"]);

    let fav_albums_search = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=MusicAlbum&IsFavorite=true&SearchTerm=Computer",
        &auth,
    )
    .await;
    assert_eq!(
        fav_albums_search["TotalRecordCount"], 1,
        "{fav_albums_search}"
    );
    assert_eq!(names(&fav_albums_search), vec!["OK Computer"]);

    let fav_albums_miss = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=MusicAlbum&IsFavorite=true&SearchTerm=NoMatch",
        &auth,
    )
    .await;
    assert_eq!(fav_albums_miss["TotalRecordCount"], 0, "{fav_albums_miss}");

    // Combined Filters=IsFavorite,IsPlayed and Filters=IsFavorite,IsUnplayed on tracks and albums.
    let marked_airbag = send(
        &rig,
        "POST",
        &format!("/jellyfin/Users/{user}/PlayedItems/{airbag}"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(marked_airbag.status, StatusCode::OK);

    let fav_played = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=Audio&Filters=IsFavorite,IsPlayed",
        &auth,
    )
    .await;
    assert_eq!(fav_played["TotalRecordCount"], 1, "{fav_played}");
    assert_eq!(names(&fav_played), vec!["Airbag"]);

    let fav_unplayed = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=Audio&Filters=IsFavorite,IsUnplayed",
        &auth,
    )
    .await;
    assert_eq!(fav_unplayed["TotalRecordCount"], 1, "{fav_unplayed}");
    assert_eq!(names(&fav_unplayed), vec!["One"]);

    let marked_album = send(
        &rig,
        "POST",
        &format!("/jellyfin/Users/{user}/PlayedItems/{ok_computer}"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(marked_album.status, StatusCode::OK);

    let fav_albums_played = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=MusicAlbum&Filters=IsFavorite,IsPlayed",
        &auth,
    )
    .await;
    assert_eq!(
        fav_albums_played["TotalRecordCount"], 1,
        "{fav_albums_played}"
    );
    assert_eq!(names(&fav_albums_played), vec!["OK Computer"]);

    let fav_albums_unplayed = json(
        &rig,
        "/jellyfin/Items?IncludeItemTypes=MusicAlbum&Filters=IsFavorite,IsUnplayed",
        &auth,
    )
    .await;
    assert_eq!(
        fav_albums_unplayed["TotalRecordCount"], 0,
        "{fav_albums_unplayed}"
    );

    // 3. Direct Jellyfin stream carries private, no-cache and honors If-None-Match -> 304.
    let stream_uri = format!("/jellyfin/Audio/{airbag}/stream?static=true");
    let first = get(&rig, &stream_uri, Some(&auth)).await;
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(first.header("cache-control"), "private, no-cache");
    let etag = first.header("etag").to_owned();
    assert!(!etag.is_empty(), "direct stream must carry ETag");
    let revalidated = raw(
        &rig,
        "GET",
        &stream_uri,
        vec![("if-none-match", etag.as_str())],
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(revalidated.status, StatusCode::NOT_MODIFIED);
    assert!(revalidated.body.is_empty());
    assert!(revalidated.headers.get("content-length").is_none());

    rig.stop().await;

    // 4. Jellyfin playing_stopped attributes plays to /Sessions/Playing start time
    //    (not stop time) and pops started entries on Failed=true and <90% stops.
    {
        use std::net::SocketAddr;
        use std::sync::Arc;

        use axum::body::Body;
        use axum::extract::ConnectInfo;
        use droppedneedle_auth::users::roles::Role;
        use droppedneedle_compat::CompatSetup;
        use droppedneedle_compat::setup::CompatDeps;
        use droppedneedle_kernel::db::{DbConfig, open_runtime};
        use droppedneedle_kernel::runtime_config::sections::ConnectApps;
        use droppedneedle_kernel::test_support::ManualClock;
        use tower::ServiceExt as _;

        use crate::common::probe::Probe as _;

        const SECRET: &str = "start-time-secret";
        let dir = crate::common::ScratchDir::new("jf-start-time");
        let db_path = dir.join("app.db");
        crate::common::migrated_db(&db_path);
        let clock = Arc::new(ManualClock::at(1_700_000_000_000));
        let runtime = open_runtime(&DbConfig::new(&db_path, clock.clone()))
            .await
            .expect("runtime opens");
        let platform = crate::common::TestPlatform::on(runtime.db(), &dir)
            .clock(clock.clone())
            .build()
            .await;
        let auth_rig = crate::common::auth::AuthRig::on(&platform);
        let u = auth_rig.seed_user("alice", Role::User).await;
        auth_rig.seed_app_password(&u.id, SECRET).await;
        runtime.exec(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
             VALUES ('artist-s', 'Radiohead', 'radiohead', 'group', 0, 0)",
            [],
        );
        runtime.exec(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('album-s', 'root-s', 'group-s', 'OK Computer', 'ok computer', \
             'artist-s', 'manual', 0, 0)",
            [],
        );
        runtime.exec(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, duration_seconds, \
             file_format, availability, ingest_source, imported_at, membership_source) \
             VALUES ('track-s', 'album-s', 'root-s', '/tmp/airbag.flac', 'airbag.flac', 'h1', \
             1000, 0, 's', 'Airbag', 'airbag', 'Radiohead', 'radiohead', 'OK Computer', \
             'ok computer', 180.0, 'flac', 'indexed', 'scan', 0, 'manual')",
            [],
        );
        let (library, _) = crate::common::library::library_at(&platform);
        let playback = crate::common::playback_store(&platform);
        let collections = crate::common::bundles::collections_at(&platform);
        let catalog_setup = crate::common::bundles::catalog_setup_at(
            &platform,
            auth_rig.deps.clone(),
            crate::common::catalog_inputs(&platform),
            &library,
            collections.wired(),
            None,
            playback.clone(),
        );
        let acquire = crate::common::bundles::acquire_at(
            &platform,
            auth_rig.deps.clone(),
            &library,
            &collections.stores,
        );
        let media = crate::common::bundles::media_at(
            &platform,
            auth_rig.deps.clone(),
            &library,
            &catalog_setup,
            &acquire,
            playback,
        );
        platform
            .settings
            .save_blocking(ConnectApps {
                jellyfin_enabled: true,
                ..ConnectApps::default()
            })
            .expect("connect apps save");
        let deps = CompatDeps::over_reads(
            &platform,
            auth_rig.deps.clone(),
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
            .expect("jellyfin ids fill");
        let router = compat.router();
        let jf_auth = finamp(SECRET);

        let call_jf = |method: &'static str, uri: &'static str, body: Option<Value>| {
            let router = router.clone();
            let jf_auth = jf_auth.clone();
            async move {
                let mut builder = axum::http::Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("authorization", jf_auth);
                let req_body = match body {
                    Some(payload) => {
                        builder = builder.header("content-type", "application/json");
                        Body::from(payload.to_string())
                    }
                    None => Body::empty(),
                };
                let mut req = builder.body(req_body).expect("request builds");
                req.extensions_mut()
                    .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
                let resp = router.oneshot(req).await.expect("response");
                let status = resp.status();
                let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                    .await
                    .expect("body reads");
                (status, bytes)
            }
        };

        let (status, items_bytes) =
            call_jf("GET", "/jellyfin/Items?IncludeItemTypes=Audio", None).await;
        assert_eq!(status, StatusCode::OK);
        let items: Value = serde_json::from_slice(&items_bytes).expect("items json");
        let jf_track_id = items["Items"][0]["Id"]
            .as_str()
            .expect("track id")
            .to_owned();

        let played_at_rows = || -> Vec<i64> {
            let conn = rusqlite::Connection::open(&db_path).expect("db opens");
            let mut stmt = conn
                .prepare("SELECT played_at FROM library_play_history ORDER BY rowid ASC")
                .expect("prepare");
            stmt.query_map([], |row| row.get::<_, i64>(0))
                .expect("query")
                .collect::<Result<Vec<_>, _>>()
                .expect("rows")
        };

        // 4a. Start at T=1_700_000_000, stop 175s later at >90%: played_at must be start time.
        let (s, _) = call_jf(
            "POST",
            "/jellyfin/Sessions/Playing",
            Some(json!({"ItemId": jf_track_id, "PlaySessionId": "ps-start"})),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        clock.advance(175_000);
        let (s, _) = call_jf(
            "POST",
            "/jellyfin/Sessions/Playing/Stopped",
            Some(json!({
                "ItemId": jf_track_id,
                "PlaySessionId": "ps-start",
                "PositionTicks": 1_750_000_000_i64,
                "RunTimeTicks": 1_800_000_000_i64,
            })),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(
            played_at_rows(),
            vec![1_700_000_000_000],
            "completed stop must attribute played_at to /Sessions/Playing start time"
        );

        // 4b. Failed=true stop pops started entry so a later stop does not inherit stale start time.
        clock.set(1_700_000_500_000);
        let (s, _) = call_jf(
            "POST",
            "/jellyfin/Sessions/Playing",
            Some(json!({"ItemId": jf_track_id, "PlaySessionId": "ps-fail"})),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        clock.advance(50_000);
        let (s, _) = call_jf(
            "POST",
            "/jellyfin/Sessions/Playing/Stopped",
            Some(json!({
                "ItemId": jf_track_id,
                "PlaySessionId": "ps-fail",
                "Failed": true,
            })),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(played_at_rows().len(), 1, "failed stop must not scrobble");
        clock.set(1_700_004_500_000);
        let (s, _) = call_jf(
            "POST",
            "/jellyfin/Sessions/Playing/Stopped",
            Some(json!({
                "ItemId": jf_track_id,
                "PlaySessionId": "ps-fail",
                "PositionTicks": 1_750_000_000_i64,
                "RunTimeTicks": 1_800_000_000_i64,
            })),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(
            played_at_rows(),
            vec![1_700_000_000_000, 1_700_004_500_000],
            "Failed=true stop must have popped ps-fail so later stop uses current time"
        );

        // 4c. <90% stop pops started entry so a later stop does not inherit stale start time.
        clock.set(1_700_009_000_000);
        let (s, _) = call_jf(
            "POST",
            "/jellyfin/Sessions/Playing",
            Some(json!({"ItemId": jf_track_id, "PlaySessionId": "ps-short"})),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        clock.advance(30_000);
        let (s, _) = call_jf(
            "POST",
            "/jellyfin/Sessions/Playing/Stopped",
            Some(json!({
                "ItemId": jf_track_id,
                "PlaySessionId": "ps-short",
                "PositionTicks": 300_000_000_i64,
                "RunTimeTicks": 1_800_000_000_i64,
            })),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(played_at_rows().len(), 2, "<90% stop must not scrobble");
        clock.set(1_700_009_200_000);
        let (s, _) = call_jf(
            "POST",
            "/jellyfin/Sessions/Playing/Stopped",
            Some(json!({
                "ItemId": jf_track_id,
                "PlaySessionId": "ps-short",
                "PositionTicks": 1_750_000_000_i64,
                "RunTimeTicks": 1_800_000_000_i64,
            })),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(
            played_at_rows(),
            vec![1_700_000_000_000, 1_700_004_500_000, 1_700_009_200_000],
            "<90% stop must have popped ps-short so later stop uses current time"
        );
    }
}

/// A restricted own-mode user holding only `Airbag` of `OK Computer`
/// (`Paranoid Android` absent) sees ONLY `Airbag` (with `TotalRecordCount == 1`)
/// on `/jellyfin/Items?ParentId=<album>` and `/jellyfin/Users/{id}/Items?ParentId=<album>`,
/// and gets an empty response when requesting `/jellyfin/Items/{hidden}/Similar`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn partial_album_children_and_similar_hide_unowned_tracks() {
    let rig = CompatApp::start("compat-jf-partial").await;
    for (title, degrees) in [
        ("Airbag", 0.0_f64),
        ("Paranoid Android", 12.0),
        ("Teardrop", 18.0),
        ("Song A", 24.0),
        ("One", 30.0),
        ("桃源へ", 36.0),
    ] {
        rig.plant_sound(title, degrees).await;
    }
    rig.set_sound_analysis(true).await;

    let admin_auth = rig.jellyfin_auth();
    let all_tracks = json(
        &rig,
        "/jellyfin/Items?Recursive=true&IncludeItemTypes=Audio",
        &admin_auth,
    )
    .await;
    let items = all_tracks["Items"].as_array().expect("items");
    let airbag_item = items
        .iter()
        .find(|it| it["Name"] == "Airbag")
        .expect("Airbag");
    let paranoid_item = items
        .iter()
        .find(|it| it["Name"] == "Paranoid Android")
        .expect("Paranoid Android");
    let ok_computer_jf = airbag_item["AlbumId"]
        .as_str()
        .expect("album id")
        .to_owned();
    let paranoid_jf = paranoid_item["Id"]
        .as_str()
        .expect("paranoid id")
        .to_owned();

    let (ok_computer_id, paranoid_id): (String, String) = {
        let conn = rig.app.db();
        let paranoid_id: String = conn
            .query_row(
                "SELECT id FROM local_tracks WHERE title = 'Paranoid Android'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let album_id: String = conn
            .query_row(
                "SELECT local_album_id FROM local_tracks WHERE id = ?1",
                [&paranoid_id],
                |row| row.get(0),
            )
            .unwrap();
        (album_id, paranoid_id)
    };

    // Create restricted own-mode user `ada` owning only `Airbag` on OK Computer.
    let ada = rig.app.login_user("ada").await;
    let ada_id = ada.user_id.clone();
    let ada_pw = rig.app_password(&ada.authorization).await;
    let ada_jf_auth = format!("MediaBrowser Client=\"PartialTest\", Token=\"{ada_pw}\"");
    rig.app
        .seed(format!(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = '{ada_id}'; \
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
               VALUES ('{ada_id}', '{ok_computer_id}', 'added', 1000); \
             INSERT INTO library_user_partial_albums (user_id, local_album_id) \
               VALUES ('{ada_id}', '{ok_computer_id}'); \
             INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
               VALUES ('{ada_id}', '{paranoid_id}', 'absent', 1000);"
        ))
        .await;

    let item_names = |v: &Value| -> Vec<String> {
        v["Items"]
            .as_array()
            .expect("Items")
            .iter()
            .map(|it| it["Name"].as_str().expect("Name").to_owned())
            .collect()
    };

    // 1. Blocker #4: Both `/Items?ParentId=` and `/Users/{id}/Items?ParentId=`
    // return ONLY `Airbag` with `TotalRecordCount == 1`, and album item metadata
    // reports trimmed `ChildCount == 1` and trimmed `RunTimeTicks`.
    let admin_album = json(
        &rig,
        &format!("/jellyfin/Items/{ok_computer_jf}"),
        &admin_auth,
    )
    .await;
    let admin_ticks = admin_album["RunTimeTicks"]
        .as_i64()
        .expect("admin album RunTimeTicks");
    let mut airbag_ticks = None;
    for uri in [
        format!("/jellyfin/Items?ParentId={ok_computer_jf}"),
        format!("/jellyfin/Users/{ada_id}/Items?ParentId={ok_computer_jf}"),
    ] {
        let body = json(&rig, &uri, &ada_jf_auth).await;
        assert_eq!(
            body["TotalRecordCount"],
            json!(1),
            "{uri} must report TotalRecordCount == 1: {body}"
        );
        assert_eq!(
            item_names(&body),
            vec!["Airbag".to_owned()],
            "{uri} must return only owned track Airbag: {body}"
        );
        airbag_ticks = body["Items"][0]["RunTimeTicks"].as_i64();
    }
    let airbag_ticks = airbag_ticks.expect("Airbag RunTimeTicks");
    assert!(
        airbag_ticks > 0 && airbag_ticks < admin_ticks,
        "partial album duration ({airbag_ticks}) must be strictly less than full album ({admin_ticks})"
    );
    for uri in [
        format!("/jellyfin/Items/{ok_computer_jf}"),
        format!("/jellyfin/Users/{ada_id}/Items/{ok_computer_jf}"),
    ] {
        let album_item = json(&rig, &uri, &ada_jf_auth).await;
        assert_eq!(
            album_item["ChildCount"],
            json!(1),
            "{uri} must report trimmed ChildCount == 1: {album_item}"
        );
        assert_eq!(
            album_item["RunTimeTicks"],
            json!(airbag_ticks),
            "{uri} must report trimmed RunTimeTicks == Airbag ({airbag_ticks}): {album_item}"
        );
    }

    // 2. Blocker #3: `/Items/{hidden}/Similar` returns 0 items (sound AND artist fallback blocked).
    let sim = json(
        &rig,
        &format!("/jellyfin/Items/{paranoid_jf}/Similar"),
        &ada_jf_auth,
    )
    .await;
    assert_eq!(
        sim["TotalRecordCount"],
        json!(0),
        "Similar on hidden partial track must be empty: {sim}"
    );
    assert!(
        item_names(&sim).is_empty(),
        "Similar on hidden partial track must leak no tracks: {sim}"
    );

    // 3. Major #7: FavoriteItems on partial album succeeds with caller view.
    let fav = send(
        &rig,
        "POST",
        &format!("/jellyfin/Users/{ada_id}/FavoriteItems/{ok_computer_jf}"),
        Some(&ada_jf_auth),
        None,
    )
    .await;
    assert_eq!(fav.status, StatusCode::OK, "FavoriteItems on partial album");
    rig.stop().await;
}
