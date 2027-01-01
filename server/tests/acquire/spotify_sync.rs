//! Playlist sync: a playlist imported from Spotify, or Liked Songs, takes
//! Spotify's new songs by itself, and one from ListenBrainz takes
//! ListenBrainz's. A Spotify pass asks for the playlist's version first and
//! reads its songs only when it changed; a ListenBrainz pass reads once a day.
//! New songs are added once, at the end (Liked Songs at the top), and nothing
//! is ever removed, moved or added back.

use axum::http::StatusCode;
use droppedneedle_acquire::imports::spotify_albums::{
    SpotifyAlbum, pick_own_group, pick_own_group_unproven,
};
use droppedneedle_acquire::imports::spotify_oauth::SpotifyConnection;
use droppedneedle_providers::musicbrainz::models::RecordingSearchHit;
use droppedneedle_testkit::imports::{
    MockRecorder, MockServer, SPOTIFY_LIKED_DEFAULT, SPOTIFY_REFRESH, SPOTIFY_SCOPES,
    SPOTIFY_TOKEN, SPOTIFY_USER_ID, serve_spotify, spotify_track,
};
use droppedneedle_testkit::musicbrainz::{
    MockMusicBrainz, sync_artist, sync_group, sync_recording,
};
use serde_json::{Value, json};

use crate::common::library::libraries_holding;
use crate::common::{Login, TestApp, closed_outbound};

/// The app with the Spotify mocks as Spotify, its app turned on, and the
/// MusicBrainz mock as MusicBrainz.
struct Rig {
    app: TestApp,
    spotify: MockRecorder,
    musicbrainz: MockMusicBrainz,
    listenbrainz: ListenBrainz,
    _servers: (MockServer, MockServer, MockServer),
}

async fn rig(tag: &str) -> Rig {
    let (api, accounts, covers, spotify) = serve_spotify().await.expect("the mock serves");
    let musicbrainz = MockMusicBrainz::start().await.expect("the mock serves");
    let listenbrainz = ListenBrainz::default();
    let app = TestApp::start_with(
        tag,
        droppedneedle::bootstrap::Outbound {
            listenbrainz: listenbrainz.serve().await,
            brainzmash: musicbrainz.base_url(),
            spotify_api: api.base_url.clone(),
            spotify_accounts: accounts.base_url.clone(),
            spotify_cover_cdn: Some(covers.base_url.clone()),
            ..closed_outbound()
        },
    )
    .await;
    let admin = app.login_admin().await;
    let (status, body) = app
        .call(
            "PUT",
            "/api/v3/acquire/spotify/settings",
            &[("authorization", admin.as_str())],
            Some(json!({
                "client_id": "test-client",
                "client_secret": "test-secret",
                "enabled": true,
                "spotify_redirect_origin": "",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    Rig {
        app,
        spotify,
        musicbrainz,
        listenbrainz,
        _servers: (api, accounts, covers),
    }
}

/// ListenBrainz on loopback: one playlist holding the songs set, the album
/// of each, and any token good. It keeps the paths it is asked for.
#[derive(Clone, Default)]
struct ListenBrainz(std::sync::Arc<std::sync::Mutex<(Vec<u32>, Vec<String>)>>);

impl ListenBrainz {
    fn set(&self, songs: &[u32]) {
        self.0.lock().expect("lock").0 = songs.to_vec();
    }

    /// The paths asked for since the last look.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().expect("lock").1)
    }

    async fn serve(&self) -> String {
        let router = axum::Router::new()
            .fallback(listenbrainz_answer)
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binds");
        let origin = format!("http://{}", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        origin
    }
}

async fn listenbrainz_answer(
    axum::extract::State(lb): axum::extract::State<ListenBrainz>,
    uri: axum::http::Uri,
) -> axum::Json<Value> {
    let path = uri.path().to_owned();
    let mut held = lb.0.lock().expect("lock");
    held.1.push(path.clone());
    let songs = held.0.clone();
    axum::Json(if path == "/1/validate-token" {
        json!({"code": 200, "message": "Token valid.", "valid": true, "user_name": "ada-lb"})
    } else if path.starts_with("/1/playlist/") {
        let track = |n: &u32| {
            json!({"title": format!("Song {n}"), "creator": "Aurora Current",
                "album": format!("Album {n}"),
                "identifier": [format!("https://musicbrainz.org/recording/{}", sync_recording(*n))]})
        };
        json!({"playlist": {"title": "Road trip", "creator": "ada-lb",
            "track": songs.iter().map(track).collect::<Vec<_>>()}})
    } else {
        songs
            .iter()
            .map(|n| {
                let album = json!({"release": {"release_group_mbid": sync_group(*n)}});
                (sync_recording(*n), album)
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    })
}

impl Rig {
    /// `who`'s Spotify link, granted `scopes`, with `access_token` good
    /// for a long while.
    async fn link(&self, who: &Login, scopes: &str, access_token: &str) {
        self.app
            .state()
            .acquire
            .imports
            .spotify_links
            .upsert(
                &who.user_id,
                &SpotifyConnection {
                    access_token: access_token.to_owned(),
                    refresh_token: SPOTIFY_REFRESH.to_owned(),
                    expires_at_unix: 4_000_000_000,
                    username: "Mock Listener".to_owned(),
                    spotify_user_id: SPOTIFY_USER_ID.to_owned(),
                    scopes: scopes.to_owned(),
                },
            )
            .await
            .expect("the link saves");
    }

    async fn call(
        &self,
        who: &Login,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        self.app
            .call(
                method,
                uri,
                &[("authorization", who.authorization.as_str())],
                body,
            )
            .await
    }

    /// Import Spotify playlist `spotify_id` as `who` and wait for its
    /// `rows` rows.
    async fn import(&self, who: &Login, spotify_id: &str, rows: usize) -> String {
        let path = if spotify_id == "liked" {
            "/api/v3/acquire/spotify/liked-songs/import".to_owned()
        } else {
            format!("/api/v3/acquire/spotify/playlists/{spotify_id}/import")
        };
        let (status, body) = self
            .call(who, "POST", &path, Some(json!({"name": "Road Trip"})))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let playlist_id = body["playlist_id"]
            .as_str()
            .expect("playlist id")
            .to_owned();
        self.app
            .until("the imported rows", || async {
                (titles(&self.app, &playlist_id).len() == rows
                    && !self.import_waiting(who, spotify_id))
                .then_some(())
            })
            .await;
        playlist_id
    }

    /// Whether `who`'s import of `spotify_id` is queued or running.
    fn import_waiting(&self, who: &Login, spotify_id: &str) -> bool {
        self.app
            .db()
            .query_row(
                "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'spotify.import' \
                 AND idempotency_key = ?1 AND state IN ('queued', 'running')",
                [format!("spotify:import:{}:{spotify_id}", who.user_id)],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
            > 0
    }

    /// How many passes of `playlist_id` are in `state`.
    fn passes(&self, playlist_id: &str, state: &str) -> i64 {
        self.app
            .db()
            .query_row(
                "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'spotify.sync' \
                 AND idempotency_key = ?1 AND state = ?2",
                [format!("spotify:sync:{playlist_id}"), state.to_owned()],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// Turn the sync of `playlist_id` on or off as `who`.
    async fn switch(&self, who: &Login, playlist_id: &str, enabled: bool) -> (StatusCode, Value) {
        self.call(
            who,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": enabled})),
        )
        .await
    }

    /// When the last pass of `playlist_id` finished, unix ms.
    fn checked_at(&self, playlist_id: &str) -> Option<i64> {
        self.app
            .db()
            .query_row(
                "SELECT checked_at FROM acquire_playlist_syncs WHERE playlist_id = ?1",
                [playlist_id],
                |row| row.get(0),
            )
            .ok()
            .flatten()
    }

    /// The sync row's failure and kept version.
    fn failure_and_version(&self, playlist_id: &str) -> (Option<String>, Option<String>) {
        self.app
            .db()
            .query_row(
                "SELECT failure, snapshot_id FROM acquire_playlist_syncs WHERE playlist_id = ?1",
                [playlist_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("the sync row reads")
    }

    /// Queue a pass of `spotify_id`'s synced playlist the way a person
    /// does, through the import route, and wait until the pass has run:
    /// it finished, or it recorded a failure.
    async fn pass(&self, who: &Login, spotify_id: &str, playlist_id: &str) {
        let before = (self.checked_at(playlist_id), self.failures(playlist_id));
        let path = if spotify_id == "liked" {
            "/api/v3/acquire/spotify/liked-songs/import".to_owned()
        } else {
            format!("/api/v3/acquire/spotify/playlists/{spotify_id}/import")
        };
        let (status, body) = self
            .call(who, "POST", &path, Some(json!({"name": "Road Trip"})))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        self.app
            .until("a sync pass", || async {
                let now = (self.checked_at(playlist_id), self.failures(playlist_id));
                (now != before).then_some(())
            })
            .await;
    }

    fn failures(&self, playlist_id: &str) -> i64 {
        self.app
            .db()
            .query_row(
                "SELECT failures FROM acquire_playlist_syncs WHERE playlist_id = ?1",
                [playlist_id],
                |row| row.get(0),
            )
            .unwrap_or(0)
    }

    /// The Spotify paths called from call number `mark` on.
    fn calls_since(&self, mark: usize) -> Vec<String> {
        self.spotify.snapshot().spotify_paths[mark..].to_vec()
    }

    fn mark(&self) -> usize {
        self.spotify.snapshot().spotify_paths.len()
    }

    async fn reset_phase(&self) {
        self.app
            .until("running spotify jobs settle", || async {
                let running: i64 = self
                    .app
                    .db()
                    .query_row(
                        "SELECT COUNT(*) FROM durable_jobs \
                         WHERE kind IN ('spotify.sync', 'spotify.import') AND state = 'running'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                (running == 0).then_some(())
            })
            .await;
        self.app
            .seed(
                "DELETE FROM durable_jobs WHERE kind IN ('spotify.sync', 'spotify.import'); \
                 DELETE FROM acquire_playlist_syncs; \
                 DELETE FROM catalog_playlist_source_songs; \
                 DELETE FROM catalog_playlist_tracks; \
                 DELETE FROM catalog_playlist_members; \
                 DELETE FROM catalog_playlists; \
                 DELETE FROM request_history_requesters; \
                 DELETE FROM request_history_dismissals; \
                 DELETE FROM request_history; \
                 DELETE FROM download_idempotency_keys; \
                 UPDATE download_tasks SET status = 'cancelled', cleared_at = 1 \
                   WHERE status NOT IN ('completed', 'partial', 'failed', 'cancelled');",
            )
            .await;
    }
}

fn titles(app: &TestApp, playlist_id: &str) -> Vec<String> {
    app.db()
        .prepare(
            "SELECT track_name FROM catalog_playlist_tracks WHERE playlist_id = ?1 \
             ORDER BY position",
        )
        .unwrap()
        .query_map([playlist_id], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// Spotify track number `n`, on an album of its own.
fn song(n: u32) -> Value {
    spotify_track(
        &format!("sp-song-{n}"),
        &format!("Song {n}"),
        "Aurora Current",
        (&format!("sp-album-{n}"), &format!("Album {n}")),
        &format!("QZSYN26{n:05}"),
    )
}

/// Spotify track number `n` on the named album.
fn album_song(n: u32, album_id: &str, album_name: &str) -> Value {
    spotify_track(
        &format!("sp-album-song-{n}"),
        &format!("Song {n}"),
        "Aurora Current",
        (album_id, album_name),
        &format!("QZSYN26{n:05}"),
    )
}

/// Playlist sync lifecycle: backfilling ISRCs on old entries, incremental
/// updates/deletes/save-failure recovery, seeding pre-source-song playlists,
/// racing queued imports, Liked Songs top-insertion/scopes, saved albums
/// as favorites and requests, followed artists as follows, and turning
/// sync off / refused token recovery.
#[tokio::test]
async fn spotify_sync_playlist_lifecycle_and_recovery() {
    let rig = rig("spotify-sync-lifecycle").await;
    let ada = rig.app.login_user("ada").await;
    rig.link(&ada, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;

    old_entries_take_their_isrcs_and_find_their_albums(&rig, &ada).await;
    rig.reset_phase().await;
    a_synced_playlist_takes_new_songs_once_and_keeps_the_rest(&rig, &ada).await;
    rig.reset_phase().await;
    a_playlist_imported_before_is_seeded_without_duplicates(&rig, &ada).await;
    rig.reset_phase().await;
    an_import_queued_before_sync_leaves_the_playlist_to_it(&rig, &ada).await;
    rig.reset_phase().await;
    mid_fetch_sync_enable_leaves_playlist_to_sync(&rig, &ada).await;
    rig.reset_phase().await;
    replace_from_source_unless_commits_and_rolls_back_atomically(&rig, &ada).await;
    rig.reset_phase().await;
    liked_songs_take_new_likes_at_the_top_from_the_first_page(&rig, &ada).await;
    rig.reset_phase().await;
    saved_albums_become_favorites_and_requests(&rig, &ada).await;
    rig.reset_phase().await;
    followed_artists_are_followed_on_proof(&rig, &ada).await;
    rig.reset_phase().await;
    a_listenbrainz_playlist_takes_new_songs_once_a_day(&rig, &ada).await;
    rig.reset_phase().await;
    // Runs last because it configures the mock accounts server to refuse refreshes.
    sync_off_cancels_and_a_refused_link_reads_not_linked(&rig, &ada).await;

    rig.app.stop().await;
}

/// Entries imported before playlists kept ISRCs get them from Spotify's
/// songs: when sync first pairs them with the songs they are, and on a
/// later read of a playlist paired before. Each song is then looked up by
/// its ISRC at once, so its album is found.
async fn old_entries_take_their_isrcs_and_find_their_albums(rig: &Rig, ada: &Login) {
    // Imported under other album ids, so nothing proven then is reused.
    let imported = |n: u32| {
        spotify_track(
            &format!("sp-song-{n}"),
            &format!("Song {n}"),
            "Aurora Current",
            (&format!("sp-then-{n}"), &format!("Album {n}")),
            &format!("QZSYN26{n:05}"),
        )
    };
    rig.spotify
        .set_playlist("sp-older", "v1", vec![imported(1), imported(2)]);
    let playlist_id = rig.import(ada, "sp-older", 2).await;
    rig.spotify
        .set_playlist("sp-older", "v2", vec![song(1), song(2)]);
    // As an import before ISRCs were kept left them: no ISRC, no album.
    let forget = |also: &str| {
        format!(
            "UPDATE catalog_playlist_tracks SET isrc = NULL, album_id = NULL, \
             recording_mbid = NULL WHERE playlist_id = '{playlist_id}'; {also}"
        )
    };
    rig.app
        .seed(forget(&format!(
            "DELETE FROM catalog_playlist_source_songs WHERE playlist_id = '{playlist_id}'"
        )))
        .await;
    let filed = || -> Vec<(Option<String>, Option<String>)> {
        let db = rig.app.db();
        let mut statement = db
            .prepare(
                "SELECT isrc, album_id FROM catalog_playlist_tracks \
                 WHERE playlist_id = ?1 ORDER BY position",
            )
            .unwrap();
        statement
            .query_map([&playlist_id], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let found = || {
        vec![
            (Some("QZSYN2600001".to_owned()), Some(sync_group(1))),
            (Some("QZSYN2600002".to_owned()), Some(sync_group(2))),
        ]
    };

    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    assert_eq!(filed(), found(), "paired entries take their ISRCs");

    // A playlist paired before this: its songs were looked for without
    // ISRCs and wait for their next look.
    rig.app
        .seed(forget(&format!(
            "UPDATE catalog_playlist_source_songs SET looks = 1, \
             look_again_at = 9999999999999 WHERE playlist_id = '{playlist_id}'"
        )))
        .await;
    rig.spotify
        .set_playlist("sp-older", "v3", vec![song(1), song(2)]);
    rig.pass(ada, "sp-older", &playlist_id).await;
    assert_eq!(filed(), found(), "a later read fills them and looks again");
}

/// Turning sync on reads the playlist once. A pass at the same version
/// asks Spotify one question and reads no songs; a new version adds the
/// new song at the end, once. A song removed here is not added back, and
/// one removed on Spotify stays. A save that fails keeps the old version,
/// so the next pass adds the song once. An editor may read the sync but
/// not change it.
async fn a_synced_playlist_takes_new_songs_once_and_keeps_the_rest(rig: &Rig, ada: &Login) {
    rig.spotify
        .set_playlist("sp-sync", "v1", vec![song(1), song(2)]);
    let playlist_id = rig.import(ada, "sp-sync", 2).await;

    let mark = rig.mark();
    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], true, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    assert_eq!(
        rig.calls_since(mark),
        ["/playlists/sp-sync", "/playlists/sp-sync/items"],
        "the first pass reads the songs once"
    );
    assert_eq!(titles(&rig.app, &playlist_id), ["Song 1", "Song 2"]);

    let mark = rig.mark();
    rig.pass(ada, "sp-sync", &playlist_id).await;
    assert_eq!(
        rig.calls_since(mark),
        ["/playlists/sp-sync"],
        "unchanged: one question, and the import route queued a pass, not an import"
    );

    rig.spotify
        .set_playlist("sp-sync", "", vec![song(1), song(2)]);
    let mark = rig.mark();
    rig.pass(ada, "sp-sync", &playlist_id).await;
    assert_eq!(
        rig.calls_since(mark),
        ["/playlists/sp-sync", "/playlists/sp-sync/items"],
        "no version reads as changed"
    );

    rig.spotify
        .set_playlist("sp-sync", "v2", vec![song(1), song(2), song(3)]);
    rig.pass(ada, "sp-sync", &playlist_id).await;
    assert_eq!(
        titles(&rig.app, &playlist_id),
        ["Song 1", "Song 2", "Song 3"]
    );

    let entry: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1 \
             AND track_name = 'Song 2'",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    let (status, body) = rig
        .call(
            ada,
            "DELETE",
            &format!("/api/v3/playlists/{playlist_id}/tracks/{entry}"),
            None,
        )
        .await;
    assert!(status.is_success(), "{status} {body}");
    rig.spotify
        .set_playlist("sp-sync", "v3", vec![song(2), song(3), song(4)]);
    rig.pass(ada, "sp-sync", &playlist_id).await;
    assert_eq!(
        titles(&rig.app, &playlist_id),
        ["Song 1", "Song 3", "Song 4"],
        "a song removed here stays removed, and one removed on Spotify stays"
    );

    rig.app
        .seed(
            "CREATE TRIGGER test_refuse_songs BEFORE INSERT ON catalog_playlist_source_songs \
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .await;
    rig.spotify
        .set_playlist("sp-sync", "v4", vec![song(3), song(4), song(5)]);
    rig.pass(ada, "sp-sync", &playlist_id).await;
    assert_eq!(
        rig.failure_and_version(&playlist_id),
        (Some("save_failed".to_owned()), Some("v3".to_owned())),
        "a failed save keeps the version before it"
    );
    rig.app.seed("DROP TRIGGER test_refuse_songs").await;
    rig.pass(ada, "sp-sync", &playlist_id).await;
    assert_eq!(
        titles(&rig.app, &playlist_id),
        ["Song 1", "Song 3", "Song 4", "Song 5"]
    );
    assert_eq!(
        rig.failure_and_version(&playlist_id),
        (None, Some("v4".to_owned()))
    );

    let bo = rig.app.login_user("bobby").await;
    rig.app
        .seed(format!(
            "INSERT INTO catalog_playlist_members (playlist_id, user_id, added_at, can_edit) \
             VALUES ('{playlist_id}', '{}', 0, 1)",
            bo.user_id
        ))
        .await;
    let (status, body) = rig
        .call(
            &bo,
            "GET",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], true);
    let (status, _) = rig.switch(&bo, &playlist_id, false).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "only the owner switches it");
}

/// A playlist imported before its songs were kept takes its first pass's
/// songs once: the rows already there are paired with the songs they are,
/// and only the new one is added.
async fn a_playlist_imported_before_is_seeded_without_duplicates(rig: &Rig, ada: &Login) {
    rig.spotify
        .set_playlist("sp-old", "v1", vec![song(1), song(2)]);
    let playlist_id = rig.import(ada, "sp-old", 2).await;
    rig.app
        .seed(format!(
            "DELETE FROM catalog_playlist_source_songs WHERE playlist_id = '{playlist_id}'"
        ))
        .await;
    rig.spotify
        .set_playlist("sp-old", "v2", vec![song(1), song(2), song(3)]);

    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    assert_eq!(
        titles(&rig.app, &playlist_id),
        ["Song 1", "Song 2", "Song 3"]
    );
    let kept: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_playlist_source_songs s \
             JOIN catalog_playlist_tracks e ON e.id = s.entry_id WHERE s.playlist_id = ?1",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept, 3, "each row is kept as the song it is");
}

/// An import queued before its playlist's sync was turned on never
/// replaces what the sync keeps: the pass waits for it, and the import,
/// finding sync on, writes nothing and leaves the playlist to the pass. A
/// song taken before and since removed on Spotify stays.
async fn an_import_queued_before_sync_leaves_the_playlist_to_it(rig: &Rig, ada: &Login) {
    rig.spotify
        .set_playlist("sp-race", "v1", vec![song(1), song(2)]);
    let playlist_id = rig.import(ada, "sp-race", 2).await;
    let payload = json!({
        "user_id": ada.user_id,
        "spotify_playlist_id": "sp-race",
        "playlist_id": playlist_id,
    });
    rig.app
        .seed(format!(
            "INSERT INTO durable_jobs (kind, idempotency_key, state, attempts, not_before_at, \
             payload_json, created_at, updated_at) VALUES ('spotify.import', \
             'spotify:import:{}:sp-race', 'queued', 0, 9000000000000, '{payload}', 0, 0)",
            ada.user_id
        ))
        .await;
    rig.spotify
        .set_playlist("sp-race", "v2", vec![song(1), song(2), song(3)]);

    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            (rig.passes(&playlist_id, "done") > 0).then_some(())
        })
        .await;
    rig.spotify
        .set_playlist("sp-race", "v3", vec![song(2), song(3)]);
    rig.app
        .seed(
            "UPDATE durable_jobs SET not_before_at = 0 \
             WHERE kind = 'spotify.import' AND state = 'queued'",
        )
        .await;
    rig.app
        .until("the import", || async {
            (!rig.import_waiting(ada, "sp-race") && rig.passes(&playlist_id, "running") == 0)
                .then_some(())
        })
        .await;
    rig.app
        .seed(
            "UPDATE durable_jobs SET not_before_at = 0 \
             WHERE kind = 'spotify.sync' AND state = 'queued'",
        )
        .await;
    rig.pass(ada, "sp-race", &playlist_id).await;

    assert_eq!(
        titles(&rig.app, &playlist_id),
        ["Song 1", "Song 2", "Song 3"],
        "the import replaced nothing"
    );
    let kept: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_playlist_source_songs WHERE playlist_id = ?1",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept, 3, "every song the playlist took is still kept");
}

/// Enabling sync while an import is parked mid-fetch (past the pre-fetch check,
/// holding `spotify.import` in `running`) causes the import to detect `enabled`
/// atomically inside `replace_tracks_unless_synced`, wake sync, and return
/// without overwriting the playlist; the deferred sync pass then appends the
/// new song while preserving the song removed on Spotify.
async fn mid_fetch_sync_enable_leaves_playlist_to_sync(rig: &Rig, ada: &Login) {
    rig.spotify
        .set_playlist("sp-mid", "v1", vec![song(1), song(2)]);
    let playlist_id = rig.import(ada, "sp-mid", 2).await;
    assert_eq!(titles(&rig.app, &playlist_id), ["Song 1", "Song 2"]);
    let kept_before: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_playlist_source_songs WHERE playlist_id = ?1",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept_before, 2);

    // Spotify removes Song 1 and adds Song 3 while we gate the re-import fetch.
    rig.spotify
        .set_playlist("sp-mid", "v2", vec![song(2), song(3)]);
    let (entered, release) = rig.spotify.gate_playlist_items("sp-mid");

    let (status, body) = rig
        .call(
            ada,
            "POST",
            "/api/v3/acquire/spotify/playlists/sp-mid/import",
            Some(json!({"name": "Road Trip"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Wait until the import is past the pre-fetch `left_to_sync` check and
    // actively parked inside `/playlists/sp-mid/items`.
    entered.notified().await;

    // Enable sync while the import is mid-fetch; the initial sync pass runs,
    // sees `import_waiting == true`, re-queues itself behind the running import,
    // and finishes (`done > 0`).
    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("sync pass defers behind running import", || async {
            (rig.passes(&playlist_id, "done") > 0
                && rig.passes(&playlist_id, "running") == 0
                && rig.passes(&playlist_id, "queued") > 0)
                .then_some(())
        })
        .await;

    // Reset `next_check_at` to a sentinel so we can assert `wake_in_tx` bumps it.
    rig.app
        .seed(format!(
            "UPDATE acquire_playlist_syncs SET next_check_at = 1 \
             WHERE playlist_id = '{playlist_id}'"
        ))
        .await;

    let _ = release.send(());
    rig.app
        .until("mid-fetch import settles without replacing", || async {
            (!rig.import_waiting(ada, "sp-mid")).then_some(())
        })
        .await;

    assert_eq!(
        titles(&rig.app, &playlist_id),
        ["Song 1", "Song 2"],
        "late import must not overwrite playlist after mid-fetch sync enable"
    );
    let next_check_at: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT next_check_at FROM acquire_playlist_syncs WHERE playlist_id = ?1",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        next_check_at > 1,
        "wake_in_tx must bump next_check_at (got {next_check_at})"
    );
    assert!(
        rig.passes(&playlist_id, "queued") > 0,
        "spotify.sync pass must remain queued"
    );

    // Clear the deferred 15s queued row so `rig.pass` wakes and runs immediately
    // without sleeping or racing against a pre-claimed job.
    rig.app
        .seed(
            "DELETE FROM durable_jobs \
             WHERE kind = 'spotify.sync' AND state = 'queued'",
        )
        .await;
    rig.pass(ada, "sp-mid", &playlist_id).await;

    assert_eq!(
        titles(&rig.app, &playlist_id),
        ["Song 1", "Song 2", "Song 3"],
        "sync preserved Song 1 and appended Song 3"
    );
    let kept_after: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_playlist_source_songs WHERE playlist_id = ?1",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept_after, 3, "every synced song is recorded");
}

/// Direct single-transaction commit, rollback, and ownership-first proof for
/// `OwnedPlaylists::replace_from_source_unless`:
/// - `Ok(true)`: commits closure writes in 1 transaction without touching playlist rows.
/// - `Err(_)`: rolls back closure writes and leaves playlist rows unchanged.
/// - Non-owner caller: returns `Ok(Some(Written::Missing))` without running `unless`.
/// - `Ok(false)`: replaces playlist rows in 1 transaction.
async fn replace_from_source_unless_commits_and_rolls_back_atomically(rig: &Rig, ada: &Login) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use droppedneedle_catalog::collections::store::PlaylistStore;
    use droppedneedle_catalog::collections::store::playlists::{
        NewEntry, SourceAlbum, SourceEntry, Written,
    };
    use droppedneedle_kernel::db::DbError;

    const SENTINEL_COMMIT: i64 = 8_000_000_000_000;
    const SENTINEL_ROLLBACK: i64 = 7_000_000_000_000;

    #[derive(Debug)]
    enum ProbeError {
        Db(DbError),
        Boom,
    }
    impl std::fmt::Display for ProbeError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Db(err) => write!(f, "{err}"),
                Self::Boom => write!(f, "probe boom"),
            }
        }
    }
    impl From<DbError> for ProbeError {
        fn from(err: DbError) -> Self {
            Self::Db(err)
        }
    }

    rig.spotify
        .set_playlist("sp-atom", "v1", vec![song(1), song(2)]);
    let playlist_id = rig.import(ada, "sp-atom", 2).await;
    // Far-future next_check_at keeps the background due tick idle during commit counting.
    rig.app
        .seed(format!(
            "INSERT INTO acquire_playlist_syncs (playlist_id, enabled, whole_albums, \
             enabled_at, next_check_at) VALUES ('{playlist_id}', 1, 0, 1, 9000000000000)"
        ))
        .await;

    let collections_db = rig.app.state().catalog.collections.db.clone();
    let playlists = PlaylistStore::new(collections_db.clone());
    let commits = collections_db.commits();
    let replacement = || {
        vec![SourceEntry {
            song_id: "sp-song-9".to_owned(),
            album: SourceAlbum::default(),
            entry: NewEntry {
                track_name: "Song 9".to_owned(),
                artist_name: "Aurora Current".to_owned(),
                album_name: "Album 9".to_owned(),
                source_type: "spotify".to_owned(),
                ..NewEntry::default()
            },
            album_pick: None,
        }]
    };
    let read_next_check = || -> i64 {
        rig.app
            .db()
            .query_row(
                "SELECT next_check_at FROM acquire_playlist_syncs WHERE playlist_id = ?1",
                [&playlist_id],
                |row| row.get(0),
            )
            .unwrap()
    };

    // Case A: `unless` writes and returns Ok(true) -> Ok(None), 1 commit, tracks untouched.
    let before_a = *commits.borrow();
    let pid_a = playlist_id.clone();
    let out_a = playlists
        .owned_by(&ada.user_id)
        .replace_from_source_unless(&playlist_id, replacement(), move |tx, _now| {
            tx.execute(
                "UPDATE acquire_playlist_syncs SET next_check_at = ?1 WHERE playlist_id = ?2",
                rusqlite::params![SENTINEL_COMMIT, &pid_a],
            )
            .map_err(DbError::from)?;
            Ok::<bool, ProbeError>(true)
        })
        .await
        .expect("case A succeeds");
    assert!(out_a.is_none(), "unless=true must skip replace");
    assert_eq!(titles(&rig.app, &playlist_id), ["Song 1", "Song 2"]);
    assert_eq!(read_next_check(), SENTINEL_COMMIT);
    assert!(
        *commits.borrow() - before_a <= 1,
        "case A must commit in at most 1 transaction"
    );

    // Case B: `unless` writes then returns Err -> rollback of closure write + tracks untouched.
    let pid_b = playlist_id.clone();
    let out_b = playlists
        .owned_by(&ada.user_id)
        .replace_from_source_unless(&playlist_id, replacement(), move |tx, _now| {
            tx.execute(
                "UPDATE acquire_playlist_syncs SET next_check_at = ?1 WHERE playlist_id = ?2",
                rusqlite::params![SENTINEL_ROLLBACK, &pid_b],
            )
            .map_err(DbError::from)?;
            Err::<bool, ProbeError>(ProbeError::Boom)
        })
        .await;
    assert!(matches!(out_b, Err(ProbeError::Boom)));
    assert_eq!(titles(&rig.app, &playlist_id), ["Song 1", "Song 2"]);
    assert_eq!(
        read_next_check(),
        SENTINEL_COMMIT,
        "failed unless closure must roll back its SQLite write"
    );

    // Case D: non-owner caller returns Ok(Some(Written::Missing)) without invoking `unless`.
    let unless_ran = Arc::new(AtomicBool::new(false));
    let ran_flag = Arc::clone(&unless_ran);
    let pid_d = playlist_id.clone();
    let out_d = playlists
        .owned_by("not-ada-owner")
        .replace_from_source_unless(&playlist_id, replacement(), move |tx, _now| {
            ran_flag.store(true, Ordering::SeqCst);
            tx.execute(
                "UPDATE acquire_playlist_syncs SET next_check_at = ?1 WHERE playlist_id = ?2",
                rusqlite::params![SENTINEL_ROLLBACK, &pid_d],
            )
            .map_err(DbError::from)?;
            Ok::<bool, ProbeError>(true)
        })
        .await
        .expect("case D returns Missing cleanly");
    assert!(
        matches!(out_d, Some(Written::Missing)),
        "non-owner must get Written::Missing, got {out_d:?}"
    );
    assert!(
        !unless_ran.load(Ordering::SeqCst),
        "non-owner call must never invoke `unless`"
    );
    assert_eq!(read_next_check(), SENTINEL_COMMIT);
    assert_eq!(titles(&rig.app, &playlist_id), ["Song 1", "Song 2"]);

    // Case C: `unless` returns Ok(false) -> Ok(Some(Written::Done(()))), 1 commit, tracks replaced.
    let before_c = *commits.borrow();
    let out_c = playlists
        .owned_by(&ada.user_id)
        .replace_from_source_unless(&playlist_id, replacement(), |_tx, _now| {
            Ok::<bool, ProbeError>(false)
        })
        .await
        .expect("case C succeeds");
    assert!(matches!(out_c, Some(Written::Done(()))));
    assert_eq!(titles(&rig.app, &playlist_id), ["Song 9"]);
    assert!(
        *commits.borrow() - before_c <= 1,
        "case C must commit in at most 1 transaction"
    );
}

/// Liked Songs is read newest first, only to the first page holding a
/// song already taken, and its new likes go at the top in Spotify's order.
/// Its sync needs the scope that reads it.
async fn liked_songs_take_new_likes_at_the_top_from_the_first_page(rig: &Rig, ada: &Login) {
    rig.link(ada, "playlist-read-private", SPOTIFY_TOKEN).await;
    let (status, body) = rig
        .call(
            ada,
            "POST",
            "/api/v3/acquire/spotify/liked-songs/import",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    rig.link(ada, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let playlist_id = rig.import(ada, "liked", SPOTIFY_LIKED_DEFAULT).await;
    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    assert_eq!(titles(&rig.app, &playlist_id).len(), SPOTIFY_LIKED_DEFAULT);

    let mut liked = vec![song(7), song(8)];
    liked.extend((0..SPOTIFY_LIKED_DEFAULT).map(|n| {
        spotify_track(
            &format!("sp-liked-{n}"),
            &format!("Liked {n}"),
            "Aurora Current",
            ("sp-album-liked", "Liked Album"),
            &format!("QZLIK26{n:05}"),
        )
    }));
    rig.spotify.set_liked(liked);
    let mark = rig.mark();
    rig.pass(ada, "liked", &playlist_id).await;
    assert_eq!(
        rig.calls_since(mark),
        ["/me/tracks"],
        "one page holds a song already taken"
    );
    let titles = titles(&rig.app, &playlist_id);
    assert_eq!(titles.len(), SPOTIFY_LIKED_DEFAULT + 2);
    assert_eq!(
        titles[..3],
        ["Song 7", "Song 8", "Liked 0"],
        "new likes on top"
    );

    // Song 7 is in the library: as it links it becomes Ada's favorite,
    // once, and one she unfavorites stays so.
    rig.app
        .seed(format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES ('alb-lk-7', 'r', \
             'g-lk-7', 'Album 7', 'album 7', '00000000-0000-4000-8000-000000000002', \
             'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source) VALUES ('trk-lk-7', 'alb-lk-7', 'r', '/m/lk-7', 'lk-7', \
             'h-lk-7', 1, 1, '1:1', 'Song 7', 'song 7', 'Album 7', 'album 7', 'flac', 'scan', 1, \
             'automatic'); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) VALUES ('alb-lk-7', \
             'musicbrainz', '{}', 'manual', 1);",
            sync_group(7)
        ))
        .await;
    let open_and_read_favorites = || async {
        let (status, body) = rig
            .call(
                ada,
                "POST",
                &format!("/api/v3/playlists/{playlist_id}/resolve-sources"),
                None,
            )
            .await;
        assert!(status.is_success(), "{status} {body}");
        rig.app
            .db()
            .prepare(
                "SELECT item_id FROM catalog_user_favorites \
                 WHERE user_id = ?1 AND item_kind = 'track'",
            )
            .unwrap()
            .query_map([&ada.user_id], |row| row.get(0))
            .unwrap()
            .collect::<Result<Vec<String>, _>>()
            .unwrap()
    };
    assert_eq!(open_and_read_favorites().await, ["trk-lk-7"]);
    let (status, body) = rig
        .call(
            ada,
            "PUT",
            "/api/v3/favorites/track/trk-lk-7",
            Some(json!({"favorited": false})),
        )
        .await;
    assert!(status.is_success(), "{status} {body}");
    assert!(open_and_read_favorites().await.is_empty());

    rig.link(ada, "playlist-read-private", SPOTIFY_TOKEN).await;
    rig.switch(ada, &playlist_id, false).await;
    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "SPOTIFY_RECONNECT_NEEDED");
}

/// A ListenBrainz playlist syncs the same way with Spotify turned off: its
/// songs are read once a day, whatever the passes between; a new one is
/// added at the end with its album; and one removed by hand, even before
/// sync was on, is never added back. Turning sync on needs the link.
async fn a_listenbrainz_playlist_takes_new_songs_once_a_day(rig: &Rig, ada: &Login) {
    const PLAYLIST: &str = "11111111-1111-4111-8111-111111111111";
    let (status, body) = rig
        .call(
            ada,
            "PUT",
            "/api/v3/me/connections/listenbrainz",
            Some(json!({"username": "ada-lb", "user_token": "ada-token", "import_history": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.listenbrainz.set(&[61, 62]);
    let (status, body) = rig
        .call(
            ada,
            "POST",
            &format!("/api/v3/acquire/listenbrainz/playlists/{PLAYLIST}/import"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let playlist_id = body["playlist_id"].as_str().expect("id").to_owned();
    let remove = async |title: &str| {
        let entry: String = rig
            .app
            .db()
            .query_row(
                "SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1 AND track_name = ?2",
                [&playlist_id, title],
                |row| row.get(0),
            )
            .unwrap();
        let path = format!("/api/v3/playlists/{playlist_id}/tracks/{entry}");
        let (status, body) = rig.call(ada, "DELETE", &path, None).await;
        assert!(status.is_success(), "{body}");
    };
    remove("Song 61").await;

    rig.listenbrainz.asked();
    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "listenbrainz", "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    assert_eq!(titles(&rig.app, &playlist_id), ["Song 62"]);
    let read = format!("/1/playlist/{PLAYLIST}");
    assert_eq!(rig.listenbrainz.asked(), [read.as_str()]);

    rig.listenbrainz.set(&[61, 62, 63]);
    let store = rig.app.state().acquire.spotify_sync.store().clone();
    let pass = async || {
        let before = rig.checked_at(&playlist_id);
        assert!(store.wake(&playlist_id).await.expect("the pass queues"));
        rig.app
            .until("a pass", || async {
                (rig.checked_at(&playlist_id) != before).then_some(())
            })
            .await;
    };
    pass().await;
    assert_eq!(rig.listenbrainz.asked(), [""; 0], "read once a day");
    rig.app
        .seed(format!(
            "UPDATE acquire_playlist_syncs SET read_at = 0 WHERE playlist_id = '{playlist_id}'"
        ))
        .await;
    pass().await;
    assert_eq!(rig.listenbrainz.asked().first(), Some(&read));
    assert_eq!(titles(&rig.app, &playlist_id), ["Song 62", "Song 63"]);
    let album: Option<String> = rig
        .app
        .db()
        .query_row(
            "SELECT album_id FROM catalog_playlist_tracks WHERE playlist_id = ?1 \
             AND track_name = 'Song 63'",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(album, Some(sync_group(63)));

    rig.app
        .seed(format!(
            "UPDATE acquire_playlist_syncs SET next_check_at = 0 WHERE playlist_id = '{playlist_id}'"
        ))
        .await;
    let now = store.now_ms();
    let due = store.due(now, false, true).await.expect("due reads");
    assert_eq!(
        due,
        std::slice::from_ref(&playlist_id),
        "due with Spotify turned off"
    );
    let skipped = store.due(now, true, false).await.expect("due reads");
    assert!(
        skipped.is_empty(),
        "ListenBrainz playlist skipped while ListenBrainz reads are off: {skipped:?}"
    );

    // Reconnecting ListenBrainz wakes a not_linked ListenBrainz sync without
    // waking a not_linked Spotify sync.
    let far_future = now + 24 * 3600 * 1000;
    let spotify_pl = "pl-sp-unlinked-wake";
    rig.app
        .seed(format!(
            "INSERT INTO catalog_playlists (id, user_id, name, source_ref, is_public, created_at, updated_at) \
             VALUES ('{spotify_pl}', '{}', 'Spotify Unlinked', 'spotify:unlinked-wake', 0, 1, 1); \
             INSERT INTO acquire_playlist_syncs \
             (playlist_id, enabled, whole_albums, enabled_at, next_check_at, failures, failure) \
             VALUES ('{spotify_pl}', 1, 0, 100, {far_future}, 1, 'not_linked'); \
             UPDATE acquire_playlist_syncs SET failure = 'not_linked', next_check_at = {far_future} \
             WHERE playlist_id = '{playlist_id}'",
            ada.user_id
        ))
        .await;
    let (status, body) = rig
        .call(
            ada,
            "PUT",
            "/api/v3/me/connections/listenbrainz",
            Some(json!({"username": "ada-lb", "user_token": "ada-token", "import_history": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let next_of = |id: &str| -> i64 {
        rig.app
            .db()
            .query_row(
                "SELECT next_check_at FROM acquire_playlist_syncs WHERE playlist_id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert!(
        next_of(&playlist_id) < far_future,
        "reconnecting ListenBrainz must wake its not_linked sync"
    );
    assert_eq!(
        next_of(spotify_pl),
        far_future,
        "reconnecting ListenBrainz must not wake a not_linked Spotify sync"
    );

    let (status, body) = rig
        .call(ada, "DELETE", "/api/v3/me/connections/listenbrainz", None)
        .await;
    assert!(status.is_success(), "{body}");
    rig.switch(ada, &playlist_id, false).await;
    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "LISTENBRAINZ_NOT_LINKED");
}

/// Turning sync off cancels its queued pass. A link Spotify no longer
/// honours (the token refused, then the refresh refused) is recorded as
/// one closed reason, never Spotify's own words.
/// Saved albums: held albums join the user's library (favorited only once
/// `added`, never while `asked` for restricted users), missing proven albums
/// file as one `import` Approval Card for plain users, lazy 1-then-2 track
/// ISRC fetching skips track 2 when track 1 proves the album and falls back
/// to track 2 otherwise, and re-importing caches track ISRCs so neither
/// proven nor recently-unproven albums re-fetch tracks from Spotify.
async fn saved_albums_become_favorites_and_requests(rig: &Rig, ada: &Login) {
    rig.link(ada, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.app
        .seed(format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES ('alb-sv-71', \
             'r', 'g-sv-71', 'Album 71', 'album 71', '00000000-0000-4000-8000-000000000002', \
             'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source) VALUES ('trk-sv-71', 'alb-sv-71', 'r', '/m/sv-71', 'sv-71', \
             'h-sv-71', 1, 1, '1:1', 'Song 71', 'song 71', 'Album 71', 'album 71', \
             'flac', 'scan', 1, 'automatic'); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) VALUES ('alb-sv-71', \
             'musicbrainz', '{}', 'manual', 1);",
            sync_group(71)
        ))
        .await;
    let artist = "Aurora Current";
    let sv_track = |id: &str, title: &str, album_id: &str, album_title: &str, isrc: &str| {
        spotify_track(id, title, artist, (album_id, album_title), isrc)
    };
    rig.spotify.set_saved_albums(vec![
        (
            "spSv71",
            "Album 71",
            artist,
            vec![
                sv_track(
                    "spTrack71a",
                    "Song 71",
                    "spSv71",
                    "Album 71",
                    "QZSYN2600071",
                ),
                sv_track(
                    "spTrack71b",
                    "Song 71 B",
                    "spSv71",
                    "Album 71",
                    "QZSYN2600999",
                ),
            ],
        ),
        (
            "spSv72",
            "Album 72",
            artist,
            vec![
                sv_track(
                    "spTrack72u",
                    "Unmatched 72",
                    "spSv72",
                    "Album 72",
                    "QZSYN2600902",
                ),
                sv_track(
                    "spTrack72b",
                    "Song 72",
                    "spSv72",
                    "Album 72",
                    "QZSYN2600072",
                ),
            ],
        ),
        (
            "spSv73",
            "Album 73",
            artist,
            vec![
                sv_track(
                    "bad-id/73",
                    "Invalid Id",
                    "spSv73",
                    "Album 73",
                    "QZSYN2600903",
                ),
                sv_track(
                    "spTrack73a",
                    "Song 73",
                    "spSv73",
                    "Album 73",
                    "QZSYN2600073",
                ),
            ],
        ),
        (
            "spSv901",
            "Album 901",
            artist,
            vec![sv_track(
                "spTrack901a",
                "Song 901",
                "spSv901",
                "Album 901",
                "QZSYN2600901",
            )],
        ),
    ]);
    let (status, body) = rig
        .call(ada, "GET", "/api/v3/acquire/spotify/playlists", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["saved_albums"]["album_count"], 4, "{body}");
    let favorites_of = |who: &Login| -> Vec<String> {
        rig.app
            .db()
            .prepare(
                "SELECT item_id FROM catalog_user_favorites \
                 WHERE user_id = ?1 AND item_kind = 'album'",
            )
            .unwrap()
            .query_map([&who.user_id], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let track_paths = || -> Vec<String> {
        rig.spotify
            .snapshot()
            .spotify_paths
            .into_iter()
            .filter(|path| path.starts_with("/tracks/"))
            .collect()
    };

    import_saved_albums_for(rig, ada).await;
    let (_, body) = rig
        .call(ada, "GET", "/api/v3/acquire/spotify/playlists", None)
        .await;
    assert_eq!(body["saved_albums"]["importing"], false, "{body}");
    assert_eq!(
        favorites_of(ada),
        ["alb-sv-71"],
        "the album the library has"
    );
    let added: String = rig
        .app
        .db()
        .query_row(
            "SELECT state FROM library_user_albums WHERE user_id = ?1 AND local_album_id = 'alb-sv-71'",
            [&ada.user_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(added, "added", "it joins the user's library");
    let mut expected_groups = vec![sync_group(72), sync_group(73)];
    expected_groups.sort();
    assert_eq!(
        requests_of(&rig.app, ada),
        (expected_groups.clone(), 2),
        "both missing proven albums wait for approval; the unknown one is left"
    );
    let paths = track_paths();
    assert_eq!(
        paths.len(),
        5,
        "lazy 1-then-2 skips spTrack71b and invalid bad-id/73: {paths:?}"
    );
    assert!(
        !paths.iter().any(|p| p.contains("spTrack71b")),
        "track 2 is never fetched when track 1 proves the album: {paths:?}"
    );
    assert!(
        paths.iter().any(|p| p.contains("spTrack72b")),
        "track 2 IS fetched when track 1 did not prove the album: {paths:?}"
    );

    // Plain user's missing saved albums land as ONE grouped Approval Card.
    let adm = admin(rig).await;
    assert_eq!(
        badge(rig, &adm).await,
        1,
        "grouped card counts as 1 on badge"
    );
    let (status, singles) = rig
        .call(&adm, "GET", "/api/v3/requests/approvals", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{singles}");
    assert_eq!(
        singles["count"], 0,
        "card items stay off standalone single approvals: {singles}"
    );
    let (status, cards) = rig
        .call(&adm, "GET", "/api/v3/requests/approvals/batches", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{cards}");
    let card_list = cards["cards"].as_array().expect("cards array");
    assert_eq!(card_list.len(), 1, "one grouped approval card: {cards}");
    assert_eq!(card_list[0]["source"], "import", "{cards}");
    assert_eq!(card_list[0]["name"], "Spotify Saved Albums", "{cards}");
    assert_eq!(card_list[0]["waiting"], 2, "{cards}");
    let batch_id = card_list[0]["id"].as_str().expect("batch id").to_owned();

    // Re-importing asks for nothing twice and hits 0 new Spotify track reads.
    import_saved_albums_for(rig, ada).await;
    assert_eq!(favorites_of(ada), ["alb-sv-71"]);
    assert_eq!(requests_of(&rig.app, ada), (expected_groups, 2));
    assert_eq!(
        track_paths().len(),
        5,
        "proven albums and cached unproven track ISRCs trigger 0 repeat track reads"
    );

    // Admin decides the grouped import card: approve 72, reject 73.
    let (status, decided) = rig
        .call(
            &adm,
            "POST",
            &format!("/api/v3/requests/approvals/batches/{batch_id}/decide"),
            Some(json!({"approve": [sync_group(72)]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["approved"], 1, "{decided}");
    assert_eq!(decided["rejected"], 1, "{decided}");
    assert_eq!(badge(rig, &adm).await, 0, "card leaves badge once decided");

    // Restricted user whose adds wait for approval: held album enters `asked`
    // and is NOT favorited until approved.
    let bea = rig.app.login_user("bea_saved").await;
    rig.link(&bea, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.app
        .seed(format!(
            "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = '{}';",
            bea.user_id
        ))
        .await;
    rig.spotify.set_saved_albums(vec![(
        "spSv71",
        "Album 71",
        artist,
        vec![sv_track(
            "spTrack71a",
            "Song 71",
            "spSv71",
            "Album 71",
            "QZSYN2600071",
        )],
    )]);
    import_saved_albums_for(rig, &bea).await;
    let bea_state: String = rig
        .app
        .db()
        .query_row(
            "SELECT state FROM library_user_albums WHERE user_id = ?1 AND local_album_id = 'alb-sv-71'",
            [&bea.user_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(bea_state, "asked", "restricted user add waits for approval");
    assert!(
        favorites_of(&bea).is_empty(),
        "asked album must NOT be favorited before approval"
    );

    // Once approved, re-importing favorites the now-added album.
    let (status, decided_add) = rig
        .call(
            &adm,
            "POST",
            &format!(
                "/api/v3/requests/approvals/library-adds/{}/decide",
                bea.user_id
            ),
            Some(json!({"approve_ids": ["alb-sv-71"], "reject_ids": []})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decided_add}");
    import_saved_albums_for(rig, &bea).await;
    assert_eq!(
        favorites_of(&bea),
        ["alb-sv-71"],
        "approved held album becomes favorite on re-import"
    );

    rig.app
        .seed(
            "DELETE FROM acquire_discovery_batches; \
             DELETE FROM catalog_user_favorites WHERE item_id = 'alb-sv-71'; \
             DELETE FROM library_user_albums WHERE local_album_id = 'alb-sv-71'; \
             DELETE FROM local_album_external_identities WHERE local_album_id = 'alb-sv-71'; \
             DELETE FROM local_tracks WHERE id = 'trk-sv-71'; \
             DELETE FROM local_albums WHERE id = 'alb-sv-71';",
        )
        .await;
}

/// Followed artists: each one MusicBrainz links to its Spotify page is
/// followed (with canonical MB name and auto-download off), already-followed
/// artists keep their name and auto-download setting untouched, unlinked
/// artists are left out, lookups are batched into one `/ws/2/url` call and
/// cached under the Spotify id, and a link without the follow scope is told
/// to reconnect on both `/playlists` and `/link`.
async fn followed_artists_are_followed_on_proof(rig: &Rig, ada: &Login) {
    rig.link(ada, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    // Seed an already-followed artist with a distinct canonical name and
    // auto_download = 1 so we prove import never overwrites existing follows.
    rig.app
        .seed(format!(
            "INSERT INTO acquire_followed_artists \
             (user_id, artist_mbid, artist_mbid_lower, artist_name, auto_download, \
              followed_at, updated_at) \
             VALUES ('{}', '{mbid}', '{mbid}', 'Canonical Artist Two', 1, 1000, 1000);",
            ada.user_id,
            mbid = sync_artist(2)
        ))
        .await;
    rig.spotify.set_followed(&[
        ("spArtist0001", "Spotify Alias 1"),
        ("spArtist0002", "Spotify Alias 2"),
        ("spArtist0901", "Artist 901"),
    ]);
    let (status, body) = rig
        .call(ada, "GET", "/api/v3/acquire/spotify/playlists", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["followed_artists"]["access"], "ready", "{body}");
    assert_eq!(body["followed_artists"]["artist_count"], 3, "{body}");
    let follows = || -> Vec<(String, String, i64, i64)> {
        rig.app
            .db()
            .prepare(
                "SELECT artist_mbid_lower, artist_name, auto_download, updated_at \
                 FROM acquire_followed_artists \
                 WHERE user_id = ?1 ORDER BY artist_mbid_lower",
            )
            .unwrap()
            .query_map([&ada.user_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let url_reads = || {
        rig.musicbrainz
            .calls()
            .iter()
            .filter(|call| call.starts_with("/ws/2/url"))
            .count()
    };
    let import = || async {
        let before_id: i64 = rig
            .app
            .db()
            .query_row(
                "SELECT COALESCE(MAX(id), 0) FROM durable_jobs WHERE kind = 'spotify.import'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let (status, body) = rig
            .call(
                ada,
                "POST",
                "/api/v3/acquire/spotify/followed-artists/import",
                None,
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        rig.app
            .until("the followed artists import", || async {
                let state: Option<String> = rig
                    .app
                    .db()
                    .query_row(
                        "SELECT state FROM durable_jobs WHERE kind = 'spotify.import' \
                         AND idempotency_key LIKE '%:artists' AND id > ?1 \
                         ORDER BY id DESC LIMIT 1",
                        [before_id],
                        |row| row.get(0),
                    )
                    .ok();
                (state.as_deref() == Some("done")).then_some(())
            })
            .await;
    };
    let url_before = url_reads();
    import().await;
    let rows = follows();
    assert_eq!(rows.len(), 2, "unlinked artist 901 is left out: {rows:?}");
    assert_eq!(rows[0].0, sync_artist(1));
    assert_eq!(
        rows[0].1, "Artist 1",
        "new follow uses canonical MB artist name, not Spotify alias"
    );
    assert_eq!(rows[0].2, 0, "new follow has auto_download off");
    assert_eq!(rows[1].0, sync_artist(2));
    assert_eq!(
        rows[1].1, "Canonical Artist Two",
        "already-followed artist keeps its stored name"
    );
    assert_eq!(
        rows[1].2, 1,
        "already-followed artist keeps its auto_download setting"
    );
    assert_eq!(
        rows[1].3, 1000,
        "already-followed artist row is untouched (no redundant write)"
    );
    assert_eq!(
        url_reads() - url_before,
        1,
        "all 3 artists resolved in one batched /ws/2/url call"
    );
    import().await;
    assert_eq!(follows(), rows, "re-import changes nothing");
    assert_eq!(
        url_reads() - url_before,
        1,
        "answers are kept under the Spotify id"
    );

    rig.link(ada, "user-library-read", SPOTIFY_TOKEN).await;
    let (_, link_body) = rig
        .call(ada, "GET", "/api/v3/acquire/spotify/link", None)
        .await;
    assert_eq!(
        link_body["liked_songs"], "ready",
        "library scope still ready: {link_body}"
    );
    assert_eq!(
        link_body["followed_artists"], "needs_reconnect",
        "profile link reports followed_artists needs_reconnect: {link_body}"
    );
    let (_, body) = rig
        .call(ada, "GET", "/api/v3/acquire/spotify/playlists", None)
        .await;
    assert_eq!(
        body["followed_artists"]["access"], "needs_reconnect",
        "{body}"
    );
    let (status, body) = rig
        .call(
            ada,
            "POST",
            "/api/v3/acquire/spotify/followed-artists/import",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "SPOTIFY_RECONNECT_NEEDED");
    rig.app.seed("DELETE FROM acquire_followed_artists").await;
}

async fn sync_off_cancels_and_a_refused_link_reads_not_linked(rig: &Rig, ada: &Login) {
    rig.link(ada, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.spotify.set_playlist("sp-gone", "v1", vec![song(1)]);
    let playlist_id = rig.import(ada, "sp-gone", 1).await;

    let (status, body) = rig.switch(ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    rig.link(ada, SPOTIFY_SCOPES, "a-token-spotify-refuses")
        .await;
    rig.spotify.refuse_refresh(400, "invalid_grant");
    rig.pass(ada, "sp-gone", &playlist_id).await;
    assert_eq!(
        rig.failure_and_version(&playlist_id).0.as_deref(),
        Some("not_linked")
    );
    let (status, body) = rig
        .call(
            ada,
            "GET",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["failure"], "not_linked", "{body}");
    assert!(
        !body.to_string().contains("invalid_grant"),
        "no words of Spotify's: {body}"
    );

    rig.app
        .seed(format!(
            "UPDATE acquire_playlist_syncs SET next_check_at = 0 WHERE playlist_id = '{playlist_id}'"
        ))
        .await;
    rig.app
        .state()
        .acquire
        .spotify_sync
        .store()
        .enqueue_all(vec![playlist_id.clone()])
        .await
        .expect("the pass queues");
    let (status, body) = rig.switch(ada, &playlist_id, false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false);
    let live: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM durable_jobs WHERE kind = 'spotify.sync' AND idempotency_key = ?1 \
             AND state IN ('queued', 'running')",
            [format!("spotify:sync:{playlist_id}")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(live, 0, "turning sync off cancels its pass");
}

/// The keys of the requests `who` filed (`track:` and a recording, or a
/// release group), sorted, with how many wait for an admin's approval.
fn requests_of(app: &TestApp, who: &Login) -> (Vec<String>, usize) {
    let rows: Vec<(String, String)> = app
        .db()
        .prepare(
            "SELECT musicbrainz_id_lower, status FROM request_history \
             WHERE user_id = ?1 ORDER BY musicbrainz_id_lower",
        )
        .unwrap()
        .query_map([&who.user_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let waiting = rows
        .iter()
        .filter(|(_, status)| status == "awaiting_approval")
        .count();
    (rows.into_iter().map(|(key, _)| key).collect(), waiting)
}

/// The album title the request for `key` was filed under.
fn requested_album(app: &TestApp, key: &str) -> String {
    app.db()
        .query_row(
            "SELECT album_title FROM request_history WHERE musicbrainz_id_lower = ?1",
            [key],
            |row| row.get(0),
        )
        .unwrap()
}

/// Run `who`'s saved albums import job and wait for it to finish.
async fn import_saved_albums_for(rig: &Rig, who: &Login) {
    let before_id: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COALESCE(MAX(id), 0) FROM durable_jobs WHERE kind = 'spotify.import'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let (status, body) = rig
        .call(
            who,
            "POST",
            "/api/v3/acquire/spotify/saved-albums/import",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let key = format!("spotify:import:{}:albums", who.user_id);
    rig.app
        .until("the saved albums import", || async {
            let state: Option<String> = rig
                .app
                .db()
                .query_row(
                    "SELECT state || ':' || COALESCE(last_error, '') FROM durable_jobs \
                     WHERE kind = 'spotify.import' AND idempotency_key = ?1 AND id > ?2 \
                     ORDER BY id DESC LIMIT 1",
                    rusqlite::params![key, before_id],
                    |row| row.get(0),
                )
                .ok();
            (state.as_deref() == Some("done:")).then_some(())
        })
        .await;
}

/// `songs` as `who`'s Spotify playlist `spotify_id`, imported and synced,
/// its first pass run.
async fn synced(rig: &Rig, who: &Login, spotify_id: &str, songs: Vec<Value>) -> String {
    let rows = songs.len();
    rig.spotify.set_playlist(spotify_id, "v1", songs);
    let playlist_id = rig.import(who, spotify_id, rows).await;
    let (status, body) = rig.switch(who, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    playlist_id
}

/// An admin's call.
async fn admin(rig: &Rig) -> Login {
    Login {
        user_id: String::new(),
        authorization: rig.app.login_admin().await,
    }
}

/// Approve, turn down or take back `playlist_id`'s requests as `admin`,
/// and wait for the pass an approval queues.
async fn decide(rig: &Rig, admin: &Login, playlist_id: &str, verb: &str) {
    let before = rig.checked_at(playlist_id);
    let (status, body) = rig
        .call(
            admin,
            "POST",
            &format!("/api/v3/requests/playlist-sync-approvals/{playlist_id}/{verb}"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true, "{body}");
    if verb == "approve" {
        rig.app
            .until("the approved pass", || async {
                (rig.checked_at(playlist_id) != before).then_some(())
            })
            .await;
    }
}

async fn set_role(rig: &Rig, admin: &Login, who: &Login, role: &str) {
    let (status, body) = rig
        .call(
            admin,
            "PUT",
            &format!("/api/v3/admin/users/{}/role", who.user_id),
            Some(json!({"role": role})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The number on an admin's approvals badge.
async fn badge(rig: &Rig, admin: &Login) -> u64 {
    let (status, body) = rig
        .call(admin, "GET", "/api/v3/requests/approvals/count", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["count"].as_u64().expect("a count")
}

/// The sync as `who` reads it.
async fn sync_of(rig: &Rig, who: &Login, playlist_id: &str) -> Value {
    let (status, body) = rig
        .call(
            who,
            "GET",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// Grants, roles, request-missing interaction, quotas, refused songs, pass
/// budgets, and waiting-grant behavior sharing one app boot.
#[tokio::test]
async fn spotify_sync_grants_budgets_and_requests() {
    let rig = rig("spotify-sync-grants").await;
    let admin = admin(&rig).await;

    // Runs first while the MusicBrainz cache is cold so the import ISRC read
    // count is exact.
    a_plain_users_sync_requests_only_under_its_grant(&rig, &admin).await;
    rig.reset_phase().await;
    a_trusted_sync_asks_for_each_album_once(&rig, &admin).await;
    rig.reset_phase().await;
    request_missing_leaves_the_syncs_songs_to_it(&rig, &admin).await;
    rig.reset_phase().await;
    a_full_quota_holds_and_an_ended_request_is_never_asked_again(&rig, &admin).await;
    rig.reset_phase().await;
    a_refused_song_waits_for_its_next_look(&rig, &admin).await;
    rig.reset_phase().await;
    a_backlog_already_asked_for_keeps_to_the_pass_budget(&rig, &admin).await;
    rig.reset_phase().await;
    a_sync_waiting_for_its_grant_still_finds_albums(&rig).await;
    rig.reset_phase().await;
    a_waiting_pass_visits_only_songs_without_an_album(&rig).await;

    rig.app.stop().await;
}

/// A plain user's synced playlist asks an admin once, and requests nothing
/// and asks MusicBrainz nothing until a yes. After the yes its songs are
/// requested by themselves, as songs that wait for no approval, 25 a pass
/// until it has caught up, from the ISRC reads the import made. The yes also
/// approves the library albums its songs are on, for a person whose adds
/// wait, and no album of a song they put in the list themselves. Once the
/// yes is taken back new songs are still added, nothing is requested and
/// their albums wait.
async fn a_plain_users_sync_requests_only_under_its_grant(rig: &Rig, admin: &Login) {
    let ada = rig.app.login_user("ada").await;
    rig.link(&ada, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let before_import = rig.musicbrainz.calls().len();
    let playlist_id = synced(rig, &ada, "sp-grant", (1..=30).map(song).collect()).await;
    let after_import = rig.musicbrainz.calls().len();
    assert_eq!(
        after_import - before_import,
        30,
        "the import proves each album by one ISRC read"
    );
    assert_eq!(
        requests_of(&rig.app, &ada).0.len(),
        0,
        "nothing before a yes"
    );
    assert_eq!(sync_of(rig, &ada, &playlist_id).await["grant"], "waiting");
    let (status, asks) = rig
        .call(
            admin,
            "GET",
            "/api/v3/requests/playlist-sync-approvals",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{asks}");
    assert_eq!(asks["count"], 1, "{asks}");
    assert_eq!(asks["items"][0]["playlist_id"], playlist_id.as_str());
    assert_eq!(asks["items"][0]["song_count"], 30);
    assert_eq!(badge(rig, admin).await, 1, "the ask counts on the badge");

    decide(rig, admin, &playlist_id, "approve").await;
    assert_eq!(badge(rig, admin).await, 0, "and leaves it once approved");
    let (filed, waiting) = requests_of(&rig.app, &ada);
    assert_eq!(filed.len(), 25, "25 songs a pass: {filed:?}");
    assert_eq!(waiting, 0, "songs under the grant wait for no approval");
    assert!(
        filed.contains(&format!("track:{}", sync_recording(1))),
        "{filed:?}"
    );
    assert_eq!(
        rig.musicbrainz.calls().len(),
        after_import,
        "the walk reads the ISRCs the import read"
    );

    rig.pass(&ada, "sp-grant", &playlist_id).await;
    assert_eq!(
        requests_of(&rig.app, &ada).0.len(),
        30,
        "the rest next pass"
    );
    assert_eq!(
        sync_of(rig, &ada, &playlist_id).await["progress"],
        "caught_up"
    );

    // The library holds songs 90 and 91, and one nobody synced. Ada's adds
    // wait for an admin now.
    let mut held = format!(
        "UPDATE auth_users SET library_mode = 'own', adds_need_approval = 1 WHERE id = '{}';",
        ada.user_id
    );
    for (n, group) in [
        (90, Some(sync_group(90))),
        (91, Some(sync_group(91))),
        (92, None),
    ] {
        held.push_str(&format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES ('alb-{n}', 'r', \
             'g-{n}', 'Album {n}', 'album {n}', '00000000-0000-4000-8000-000000000002', \
             'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source) VALUES ('trk-{n}', 'alb-{n}', 'r', '/m/{n}', '{n}', 'h-{n}', 1, \
             1, '1:1', 'Song {n}', 'song {n}', 'Album {n}', 'album {n}', 'flac', 'scan', 1, \
             'automatic');"
        ));
        if let Some(group) = group {
            held.push_str(&format!(
                "INSERT INTO local_album_external_identities (local_album_id, provider, \
                 release_group_mbid, decision_source, selected_at) VALUES ('alb-{n}', \
                 'musicbrainz', '{group}', 'manual', 1);"
            ));
        }
    }
    rig.app.seed(held).await;
    let (status, body) = rig
        .call(
            &ada,
            "POST",
            &format!("/api/v3/playlists/{playlist_id}/tracks"),
            Some(
                json!({"tracks": [{"track_name": "Song 92", "artist_name": "Aurora Current",
                "album_name": "Album 92", "source_type": "local", "track_source_id": "trk-92"}]}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let place_of = |n: u32| {
        libraries_holding(&rig.app.db(), &format!("alb-{n}"))
            .first()
            .and_then(|row| row.rsplit(' ').next().map(str::to_owned))
    };
    assert_eq!(
        place_of(92).as_deref(),
        Some("asked"),
        "the grant is the sync's, not the list's"
    );
    let bring = |version: &'static str, n: u32| {
        let songs = (1..=30).chain(90..=n).map(song).collect();
        rig.spotify.set_playlist("sp-grant", version, songs);
        let (ada, playlist_id) = (&ada, &playlist_id);
        async move {
            rig.pass(ada, "sp-grant", playlist_id).await;
            // Opening the list links a song whose album the pass found.
            let (status, body) = rig
                .call(
                    ada,
                    "POST",
                    &format!("/api/v3/playlists/{playlist_id}/resolve-sources"),
                    None,
                )
                .await;
            assert!(status.is_success(), "{status} {body}");
        }
    };
    bring("v2", 90).await;
    assert_eq!(
        place_of(90).as_deref(),
        Some("added"),
        "a song the approved sync took"
    );
    let favorites: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_user_favorites WHERE user_id = ?1",
            [&ada.user_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(favorites, 0, "regular playlists do not auto-favorite");

    let under_grant = requests_of(&rig.app, &ada).0.len();
    decide(rig, admin, &playlist_id, "revoke").await;
    bring("v3", 91).await;
    assert_eq!(
        titles(&rig.app, &playlist_id).len(),
        33,
        "new songs still come"
    );
    assert_eq!(place_of(91).as_deref(), Some("asked"), "under no grant");
    assert_eq!(
        requests_of(&rig.app, &ada).0.len(),
        under_grant,
        "nothing more is requested"
    );
    assert_eq!(sync_of(rig, &ada, &playlist_id).await["grant"], "revoked");
}

/// A trusted user's sync needs no grant, and asking for whole albums asks
/// once for an album two of its songs are on. Demoted to a plain user, the
/// owner's next pass asks an admin and requests nothing.
async fn a_trusted_sync_asks_for_each_album_once(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_albums").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let mut twin = song(901);
    twin["album"] = song(1)["album"].clone();
    rig.spotify
        .set_playlist("sp-albums", "v1", vec![song(1), twin.clone(), song(3)]);
    let playlist_id = rig.import(&tess, "sp-albums", 3).await;
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["grant"], "not_needed", "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    let mut asked = vec![sync_group(1), sync_group(3)];
    assert_eq!(
        requests_of(&rig.app, &tess),
        (asked.clone(), 0),
        "one ask an album"
    );

    // Album 1 lands as an edition without songs 1 and 901, and the library
    // already holds album 61 without song 61: each is then asked for by
    // itself, once. Song 901 is not on album 1 in MusicBrainz, so it waits.
    let mut held = format!(
        "UPDATE request_history SET status = 'imported' WHERE musicbrainz_id_lower = '{}';",
        sync_group(1)
    );
    for n in [1, 61] {
        held.push_str(&format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES ('alb-ed-{n}', \
             'r', 'g-ed-{n}', 'Album {n}', 'album {n}', '00000000-0000-4000-8000-000000000002', \
             'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, ingest_source, imported_at, \
             membership_source) VALUES ('trk-ed-{n}', 'alb-ed-{n}', 'r', '/m/ed-{n}', 'ed-{n}', \
             'h-ed-{n}', 1, 1, '1:1', 'Other Song', 'other song', 'Album {n}', 'album {n}', \
             'flac', 'scan', 1, 'automatic'); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) VALUES ('alb-ed-{n}', \
             'musicbrainz', '{}', 'manual', 1);",
            sync_group(n)
        ));
    }
    rig.app.seed(held).await;
    rig.spotify.set_playlist(
        "sp-albums",
        "v1b",
        vec![song(1), twin.clone(), song(3), song(61)],
    );
    rig.pass(&tess, "sp-albums", &playlist_id).await;
    asked.extend([1, 61].map(|n| format!("track:{}", sync_recording(n))));
    assert_eq!(
        requests_of(&rig.app, &tess),
        (asked.clone(), 0),
        "songs on a held album are asked for by themselves"
    );
    let (look_901, done_901) = next_look_of(&rig.app, &playlist_id, "sp-song-901");
    assert!(
        look_901.is_some() && done_901,
        "unresolvable song on a held album backs off instead of retrying every pass: {look_901:?}"
    );
    // Album 3 lands with Song 3 (no ISRC/recording tags) while Spotify has no
    // new songs: follow_landed links the library copy first instead of filing
    // a duplicate solo request.
    rig.app
        .seed(format!(
            "UPDATE request_history SET status = 'imported' WHERE musicbrainz_id_lower = '{g3}'; \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
              album_artist_id, grouping_source, created_at, updated_at) VALUES ('alb-ed-3', \
              'r', 'g-ed-3', 'Album 3', 'album 3', '00000000-0000-4000-8000-000000000002', \
              'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
              path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
              album_title, album_title_folded, file_format, ingest_source, imported_at, \
              membership_source) VALUES ('trk-ed-3', 'alb-ed-3', 'r', '/m/ed-3', 'ed-3', \
              'h-ed-3', 1, 1, '1:1', 'Song 3', 'song 3', 'Album 3', 'album 3', \
              'flac', 'scan', 1, 'automatic'); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
              release_group_mbid, decision_source, selected_at) VALUES ('alb-ed-3', \
              'musicbrainz', '{g3}', 'manual', 1);",
            g3 = sync_group(3)
        ))
        .await;
    rig.spotify.set_playlist(
        "sp-albums",
        "v1c",
        vec![song(1), twin.clone(), song(3), song(61)],
    );
    rig.pass(&tess, "sp-albums", &playlist_id).await;
    assert_eq!(
        requests_of(&rig.app, &tess),
        (asked.clone(), 0),
        "and only once, linking a landed copy without filing a solo ask"
    );
    let linked_3: Option<String> = rig
        .app
        .db()
        .query_row(
            "SELECT library_file_id FROM catalog_playlist_tracks \
             WHERE playlist_id = ?1 AND track_name = 'Song 3'",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        linked_3.as_deref(),
        Some("trk-ed-3"),
        "follow_landed links the landed library track"
    );

    // A song skipped because its recording was already rejected in
    // request_history stays done at the track level even after the ledger
    // prunes that rejection and the library holds its album without it.
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .seed(format!(
            "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
              album_title, requested_at, status, request_kind, track_title, \
              track_release_group_mbid) VALUES ('track:{rec}', '{rec}', 'Aurora Current', \
              'Album 62', 1, 'rejected', 'track', 'Song 62', '{grp}')",
            rec = sync_recording(62),
            grp = sync_group(62),
        ))
        .await;
    rig.spotify.set_playlist(
        "sp-albums",
        "v1d",
        vec![song(1), twin.clone(), song(3), song(61), song(62)],
    );
    rig.pass(&tess, "sp-albums", &playlist_id).await;
    assert_eq!(
        requests_of(&rig.app, &tess),
        (asked.clone(), 0),
        "rejected track is skipped"
    );
    rig.app
        .seed(format!(
            "DELETE FROM request_history WHERE musicbrainz_id_lower = 'track:{rec}'; \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
              album_artist_id, grouping_source, created_at, updated_at) VALUES ('alb-ed-62', \
              'r', 'g-ed-62', 'Album 62', 'album 62', '00000000-0000-4000-8000-000000000002', \
              'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
              path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
              album_title, album_title_folded, file_format, ingest_source, imported_at, \
              membership_source) VALUES ('trk-ed-62', 'alb-ed-62', 'r', '/m/ed-62', 'ed-62', \
              'h-ed-62', 1, 1, '1:1', 'Other Song', 'other song', 'Album 62', 'album 62', \
              'flac', 'scan', 1, 'automatic'); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
              release_group_mbid, decision_source, selected_at) VALUES ('alb-ed-62', \
              'musicbrainz', '{grp}', 'manual', 1);",
            rec = sync_recording(62),
            grp = sync_group(62),
        ))
        .await;
    rig.spotify.set_playlist(
        "sp-albums",
        "v1e",
        vec![song(1), twin, song(3), song(61), song(62)],
    );
    rig.pass(&tess, "sp-albums", &playlist_id).await;
    assert_eq!(
        requests_of(&rig.app, &tess),
        (asked.clone(), 0),
        "pruned track rejection is never re-requested by follow_landed"
    );
    rig.app
        .seed(
            "DELETE FROM local_album_external_identities WHERE local_album_id LIKE 'alb-ed-%'; \
             DELETE FROM local_tracks WHERE id LIKE 'trk-ed-%'; \
             DELETE FROM local_albums WHERE id LIKE 'alb-ed-%';",
        )
        .await;

    set_role(rig, admin, &tess, "user").await;
    rig.spotify
        .set_playlist("sp-albums", "v2", vec![song(1), song(3), song(4)]);
    rig.pass(&tess, "sp-albums", &playlist_id).await;
    let grant: Option<String> = rig
        .app
        .db()
        .query_row(
            "SELECT grant_state FROM acquire_playlist_syncs WHERE playlist_id = ?1",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        grant.as_deref(),
        Some("pending"),
        "a demoted owner asks an admin"
    );
    assert_eq!(
        requests_of(&rig.app, &tess),
        (asked, 0),
        "and requests nothing"
    );
}

/// Songs a sync is about to ask for are not offered by Request missing:
/// the count leaves their albums out and the whole-playlist press leaves
/// them to the sync. A song the sync tried and could not ask for (its next
/// look put off) is offered again, and a press on one entry still asks
/// for it.
async fn request_missing_leaves_the_syncs_songs_to_it(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_banner").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.spotify
        .set_playlist("sp-banner", "v1", (1..=30).map(song).collect());
    let playlist_id = rig.import(&tess, "sp-banner", 30).await;
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    assert_eq!(requests_of(&rig.app, &tess).0.len(), 25, "25 a pass");

    let state_path = format!("/api/v3/playlists/{playlist_id}/request-state");
    let state_of = || async {
        let (status, state) = rig.call(&tess, "GET", &state_path, None).await;
        assert_eq!(status, StatusCode::OK, "{state}");
        let entries = state["entries"].as_array().expect("entries");
        assert!(
            entries
                .iter()
                .all(|entry| entry["spotify_album_id"].as_str().is_some()),
            "every missing Spotify song names its Spotify album: {state}"
        );
        let queued: Vec<String> = entries
            .iter()
            .filter(|entry| entry["state"] == "queued")
            .filter_map(|entry| entry["entry_id"].as_str().map(str::to_owned))
            .collect();
        (state["requestable_albums"].clone(), queued)
    };
    let (requestable, queued) = state_of().await;
    assert_eq!((requestable, queued.len()), (json!(0), 5));

    rig.app
        .seed(format!(
            "UPDATE catalog_playlist_source_songs SET looks = 1, look_again_at = 9000000000000 \
             WHERE playlist_id = '{playlist_id}' AND entry_id = '{}'",
            queued[4]
        ))
        .await;
    let (requestable, queued) = state_of().await;
    assert_eq!(
        (requestable, queued.len()),
        (json!(1), 4),
        "a song put off is offered again"
    );

    let press_path = format!("/api/v3/playlists/{playlist_id}/request-missing");
    let press = |entry_id: Option<&str>| {
        rig.call(
            &tess,
            "POST",
            &press_path,
            Some(json!({
                "idempotency_key": uuid::Uuid::new_v4().to_string(),
                "entry_id": entry_id,
            })),
        )
    };
    let (status, pressed) = press(None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{pressed}");
    assert_eq!(pressed["requested"], 1, "only the song put off: {pressed}");
    let (status, pressed) = press(Some(&queued[0])).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{pressed}");
    assert_eq!(pressed["requested"], 1, "{pressed}");
}

/// A full quota holds a sync's requests, and the songs are requested once
/// there is room. A request that ended is never asked again, even once the
/// request list forgets it.
async fn a_full_quota_holds_and_an_ended_request_is_never_asked_again(rig: &Rig, admin: &Login) {
    let quin = rig.app.login_user("quin").await;
    let quota = |count: u32| {
        let (rig, admin, quin) = (rig, admin, &quin);
        async move {
            let (status, body) = rig
                .call(
                    admin,
                    "PUT",
                    &format!("/api/v3/admin/users/{}/quota", quin.user_id),
                    Some(json!({"request_quota_count": count, "request_quota_days": 7})),
                )
                .await;
            assert!(status.is_success(), "{status} {body}");
        }
    };
    quota(1).await;
    rig.link(&quin, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let playlist_id = synced(rig, &quin, "sp-quota", vec![song(4), song(5)]).await;
    decide(rig, admin, &playlist_id, "approve").await;
    let song_4 = format!("track:{}", sync_recording(4));
    assert_eq!(
        requests_of(&rig.app, &quin).0,
        std::slice::from_ref(&song_4)
    );
    assert_eq!(sync_of(rig, &quin, &playlist_id).await["hold"], "quota");

    rig.app
        .seed(format!(
            "UPDATE request_history SET status = 'rejected' WHERE musicbrainz_id_lower = '{song_4}'; \
             DELETE FROM request_history WHERE musicbrainz_id_lower = '{song_4}'"
        ))
        .await;
    quota(10).await;
    rig.pass(&quin, "sp-quota", &playlist_id).await;
    assert_eq!(
        requests_of(&rig.app, &quin).0,
        [format!("track:{}", sync_recording(5))],
        "the held song is asked for, and the one followed up is never asked again"
    );
    assert_eq!(sync_of(rig, &quin, &playlist_id).await["hold"], Value::Null);
}

/// When `playlist_id`'s song `song_id` is looked at next, and whether the
/// sync is done with it.
fn next_look_of(app: &TestApp, playlist_id: &str, song_id: &str) -> (Option<i64>, bool) {
    app.db()
        .query_row(
            "SELECT look_again_at, followed_up_at IS NOT NULL FROM catalog_playlist_source_songs \
             WHERE playlist_id = ?1 AND source_song_id = ?2",
            [playlist_id, song_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// A song the requests refuse for a reason the next pass would meet again
/// (here a title that names nothing) is looked at again later and stops
/// counting as left, rather than being tried every pass.
async fn a_refused_song_waits_for_its_next_look(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_refused").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let mut nameless = song(7);
    nameless["name"] = json!("Unknown");
    let playlist_id = synced(rig, &tess, "sp-refused", vec![nameless]).await;

    assert_eq!(requests_of(&rig.app, &tess).0.len(), 0, "nothing filed");
    let (look, done) = next_look_of(&rig.app, &playlist_id, "sp-song-7");
    assert!(look.is_some() && !done, "looked at again later: {look:?}");
    let sync = sync_of(rig, &tess, &playlist_id).await;
    assert_eq!(sync["songs_left"], 0, "{sync}");
}

/// A backlog of songs whose albums were asked for before costs a pass no
/// more MusicBrainz reads than its budget, even once the cached answers
/// are gone.
async fn a_backlog_already_asked_for_keeps_to_the_pass_budget(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_budget").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.spotify
        .set_playlist("sp-budget", "v1", (1..=40).map(song).collect());
    let playlist_id = rig.import(&tess, "sp-budget", 40).await;
    let asked: Vec<String> = (1..=40)
        .map(|n| {
            format!(
                "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
                 album_title, requested_at, status) VALUES ('{group}', '{group}', \
                 'Aurora Current', 'Album {n}', 1, 'imported')",
                group = sync_group(n)
            )
        })
        .collect();
    rig.app.seed(asked.join("; ")).await;
    let (status, body) = rig
        .call(
            admin,
            "POST",
            "/api/v3/admin/cache/clear",
            Some(json!({"scope": "provider_data"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let before = rig.musicbrainz.calls().len();
    let (status, body) = rig.switch(&tess, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    let reads = rig.musicbrainz.calls().len() - before;
    assert!(
        reads <= 25,
        "{reads} MusicBrainz reads in one pass, past the 25 a pass may make"
    );
    assert_eq!(
        requests_of(&rig.app, &tess).0.len(),
        0,
        "nothing asked again"
    );
}

/// Before an admin approves a plain user's sync, its new songs still get
/// their albums, by proof, and nothing is requested.
async fn a_sync_waiting_for_its_grant_still_finds_albums(rig: &Rig) {
    let ada = rig.app.login_user("ada_waiting").await;
    rig.link(&ada, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let playlist_id = synced(rig, &ada, "sp-waiting", vec![song(1)]).await;
    rig.spotify
        .set_playlist("sp-waiting", "v2", vec![song(1), song(2)]);
    rig.pass(&ada, "sp-waiting", &playlist_id).await;

    let album: Option<String> = rig
        .app
        .db()
        .query_row(
            "SELECT album_id FROM catalog_playlist_tracks WHERE playlist_id = ?1 \
             AND track_name = 'Song 2'",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(album, Some(sync_group(2)), "the new song has its album");
    assert_eq!(requests_of(&rig.app, &ada).0.len(), 0, "nothing requested");
    assert_eq!(sync_of(rig, &ada, &playlist_id).await["grant"], "waiting");
}

/// While its grant waits, a pass reads only the songs that still need an
/// album: a song that has one is not visited at all, even one that plays
/// already, so the pass reads no library rows for it.
async fn a_waiting_pass_visits_only_songs_without_an_album(rig: &Rig) {
    let ada = rig.app.login_user("ada_reads").await;
    rig.link(&ada, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.spotify
        .set_playlist("sp-waiting-reads", "v1", (1..=60).map(song).collect());
    let playlist_id = rig.import(&ada, "sp-waiting-reads", 60).await;
    rig.app
        .seed(format!(
            "UPDATE catalog_playlist_tracks SET available_sources = '[\"jellyfin\"]' \
             WHERE playlist_id = '{playlist_id}' AND track_name = 'Song 60'"
        ))
        .await;
    let (status, body) = rig.switch(&ada, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;

    assert_eq!(sync_of(rig, &ada, &playlist_id).await["grant"], "waiting");
    let followed: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM catalog_playlist_source_songs \
             WHERE playlist_id = ?1 AND followed_up_at IS NOT NULL",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(followed, 0, "the song that plays waits for the grant too");
}

/// The recordings MusicBrainz finds for _Bohemian Rhapsody_'s ISRC,
/// recorded on 2026-11-24 and cut to six releases: two various-artists
/// compilations (one in an untyped group), _A Night at the Opera_ twice,
/// a 1975 single and a Queen compilation.
const BOHEMIAN: &str = include_str!("../fixtures/musicbrainz/sync_isrc_bohemian_rhapsody.json");
const NIGHT_AT_THE_OPERA: &str = "6b47c9a0-b9e1-3df9-a5e8-50a6ce0dbdbd";
const THE_1975_SINGLE: &str = "361a28b7-4588-44a6-8c96-86c1efb8258f";
const ON_THE_ALBUM: &str = "b1a9c0e9-d987-4042-ae91-78d6a3267d69";
const VARIOUS_ARTISTS: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

/// The fixture's hits, changed by `edit` first.
fn hits(edit: impl FnOnce(&mut Value)) -> Vec<RecordingSearchHit> {
    let mut document: Value = serde_json::from_str(BOHEMIAN).expect("the fixture reads");
    edit(&mut document["recordings"]);
    serde_json::from_value(document["recordings"].take()).expect("the hits decode")
}

/// Spotify's filing of the song.
fn filed(title: &str, artist: &str, kind: &str) -> SpotifyAlbum {
    SpotifyAlbum {
        title: title.to_owned(),
        artist: artist.to_owned(),
        kind: Some(kind.to_owned()),
        total_tracks: Some(20),
        songs: Default::default(),
        isrcs: Default::default(),
    }
}

/// Each release of the fixture's second recording, the one on the album.
fn releases(recordings: &mut Value) -> &mut Vec<Value> {
    recordings[1]["releases"].as_array_mut().expect("releases")
}

/// A song Spotify files on a compilation is asked for on the artist's own
/// album when its ISRC's recording is there, and only then.
#[test]
fn a_compilation_song_moves_to_the_artists_own_album_only_on_proof() {
    let compilation = filed("Pop Classics", "Various Artists", "compilation");
    let moved = pick_own_group(&compilation, &hits(|_| {})).expect("moved");
    assert_eq!(moved.group, NIGHT_AT_THE_OPERA, "album beats single");
    assert_eq!(moved.title, "A Night at the Opera");
    assert_eq!(moved.recording.as_deref(), Some(ON_THE_ALBUM));

    let tied = hits(|recordings| {
        let mut twin = releases(recordings)[2].clone();
        twin["release-group"]["id"] = json!("a0000000-0000-4000-8000-000000000001");
        releases(recordings).push(twin);
    });
    assert_eq!(
        pick_own_group(&compilation, &tied),
        None,
        "two albums on one date refuse"
    );

    let coarse = hits(|recordings| {
        let mut twin = releases(recordings)[2].clone();
        twin["date"] = json!("1975");
        twin["release-group"]["id"] = json!("a0000000-0000-4000-8000-000000000003");
        releases(recordings).push(twin);
    });
    assert_eq!(
        pick_own_group(&compilation, &coarse),
        None,
        "a year and a full date in it may be one day: a tie"
    );

    let credited_elsewhere = hits(|recordings| {
        for release in releases(recordings).iter_mut() {
            if release["release-group"]["id"] == NIGHT_AT_THE_OPERA {
                release["artist-credit"][0]["artist"]["id"] = json!(VARIOUS_ARTISTS);
            }
        }
    });
    assert_eq!(
        pick_own_group(&compilation, &credited_elsewhere).map(|own| own.group),
        Some(THE_1975_SINGLE.to_owned()),
        "a group credited to another artist is not the artist's own"
    );

    let special = hits(|recordings| {
        for recording in recordings.as_array_mut().expect("recordings") {
            recording["artist-credit"][0]["artist"]["id"] = json!(VARIOUS_ARTISTS);
        }
    });
    assert_eq!(
        pick_own_group(&compilation, &special),
        None,
        "a special-purpose artist refuses"
    );

    let disagree = hits(|recordings| {
        recordings[0]["artist-credit"][0]["artist"]["id"] =
            json!("a0000000-0000-4000-8000-000000000002");
    });
    assert_eq!(
        pick_own_group(&compilation, &disagree),
        None,
        "artists that disagree refuse"
    );

    let soundtrack_only = hits(|recordings| {
        releases(recordings)
            .retain(|release| release["artist-credit"][0]["artist"]["id"] == VARIOUS_ARTISTS);
    });
    assert_eq!(
        pick_own_group(&compilation, &soundtrack_only),
        None,
        "a recording only on compilations stays as filed"
    );

    let album = filed("A Night at the Opera", "Queen", "album");
    assert_eq!(
        pick_own_group(&album, &hits(|_| {})),
        None,
        "an album Spotify files as the artist's own is left alone"
    );

    let unlisted_single = filed("Rhapsody Sessions", "Queen", "single");
    assert_eq!(
        pick_own_group(&unlisted_single, &hits(|_| {})),
        None,
        "proven-mode compilation rule never moves an unlisted single"
    );
    assert_eq!(
        pick_own_group_unproven(&unlisted_single, &hits(|_| {})).map(|own| own.group),
        Some(NIGHT_AT_THE_OPERA.to_owned()),
        "an unproven single MusicBrainz doesn't list goes to the album with its recording"
    );
    let listed_single = filed(
        "Bohemian Rhapsody / I’m in Love With My Car",
        "Queen",
        "single",
    );
    assert_eq!(
        pick_own_group_unproven(&listed_single, &hits(|_| {})),
        None,
        "a single MusicBrainz lists is left alone"
    );
    let unlisted_album = filed("Rhapsody Sessions", "Queen", "album");
    assert_eq!(
        pick_own_group_unproven(&unlisted_album, &hits(|_| {})),
        None,
        "an album MusicBrainz doesn't list waits for MusicBrainz"
    );
}

/// A song on a Spotify single MusicBrainz doesn't list is asked for on the
/// artist's album that has its recording, and its row says where Spotify
/// lists it.
async fn a_song_on_a_single_musicbrainz_lacks_goes_to_the_artists_album(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_single").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let mut single = on_a_compilation();
    single["album"] = json!({
        "id": "sp-rhapsody-sessions", "name": "Rhapsody Sessions", "images": [],
        "artists": [{"name": "Queen"}], "album_type": "single", "total_tracks": 1,
    });
    let playlist_id = synced(rig, &tess, "sp-single", vec![single]).await;
    assert_eq!(
        filings(&rig.app, &playlist_id),
        vec![(
            Some(NIGHT_AT_THE_OPERA.to_owned()),
            "A Night at the Opera".to_owned(),
            Some("own_album".to_owned()),
        )]
    );
    assert_eq!(
        requests_of(&rig.app, &tess).0,
        [format!("track:{ON_THE_ALBUM}")]
    );
    let (status, state) = rig
        .call(
            &tess,
            "GET",
            &format!("/api/v3/playlists/{playlist_id}/request-state"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(
        state["entries"][0]["listed_on"], "Rhapsody Sessions",
        "{state}"
    );
}

/// An already-proven Spotify single whose `rg_studio` cache is cold stays on
/// its proven release group and is never moved by the unlisted-single rule.
async fn a_proven_single_stays_on_its_proven_group(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_proven_single").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let mut single = on_a_compilation();
    single["album"] = json!({
        "id": "sp-proven-rhapsody-single", "name": "Rhapsody Sessions", "images": [],
        "artists": [{"name": "Queen"}], "album_type": "single", "total_tracks": 1,
    });
    rig.spotify
        .set_playlist("sp-proven-single", "v1", vec![single]);
    let playlist_id = rig.import(&tess, "sp-proven-single", 1).await;
    rig.app
        .seed(format!(
            "UPDATE catalog_playlist_tracks SET album_id = '{THE_1975_SINGLE}' \
             WHERE playlist_id = '{playlist_id}'"
        ))
        .await;
    let (status, body) = rig
        .call(
            admin,
            "POST",
            "/api/v3/admin/cache/clear",
            Some(json!({"scope": "provider_data"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = rig.switch(&tess, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    assert_eq!(
        filings(&rig.app, &playlist_id),
        vec![(
            Some(THE_1975_SINGLE.to_owned()),
            "Rhapsody Sessions".to_owned(),
            None,
        )],
        "an already-proven single with cold rg_studio cache stays on its proven group"
    );
    let track_group: Option<String> = rig
        .app
        .db()
        .query_row(
            "SELECT track_release_group_mbid FROM request_history \
             WHERE musicbrainz_id_lower = ?1",
            [format!("track:{ON_THE_ALBUM}")],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        track_group.as_deref(),
        Some(THE_1975_SINGLE),
        "requested on the single's proven group"
    );
}

/// _Bohemian Rhapsody_ as Spotify files it on a various-artists
/// compilation, with the ISRC the recorded MusicBrainz answer is for.
fn on_a_compilation() -> Value {
    json!({
        "id": "sp-bohemian", "type": "track", "name": "Bohemian Rhapsody",
        "artists": [{"name": "Queen"}],
        "album": {
            "id": "sp-pop-classics", "name": "Pop Classics", "images": [],
            "artists": [{"name": "Various Artists"}],
            "album_type": "compilation", "total_tracks": 24,
        },
        "external_ids": {"isrc": "GBUM71029604"},
        "track_number": 1, "disc_number": 1, "duration_ms": 354_000,
    })
}

/// The release group of the compilation Spotify files the song on.
const POP_CLASSICS: &str = "5679aa05-3efc-4bdf-ac5b-084800a5f14f";

/// The entry's album and name, and its source row's pick.
fn filing(app: &TestApp, playlist_id: &str) -> (Option<String>, String, Option<String>) {
    app.db()
        .query_row(
            "SELECT e.album_id, e.album_name, s.album_pick FROM catalog_playlist_tracks e \
             JOIN catalog_playlist_source_songs s ON s.entry_id = e.id WHERE e.playlist_id = ?1",
            [playlist_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

/// Moving compilation songs onto the artist's own album, keeping them on
/// Spotify's album, unlisted compilations, unproven studio albums, and
/// request cancellation semantics sharing one app boot.
#[tokio::test]
async fn spotify_sync_compilation_move_and_keep() {
    let rig = rig("spotify-sync-compilation").await;
    let mut admin = admin(&rig).await;
    admin.user_id = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM auth_users WHERE role = 'admin'",
            [],
            |row| row.get(0),
        )
        .unwrap();

    a_moved_song_can_be_kept_on_spotifys_album(&rig, &admin).await;
    rig.reset_phase().await;
    a_song_on_a_compilation_musicbrainz_lacks_goes_to_the_artists_album(&rig, &admin).await;
    rig.reset_phase().await;
    a_song_on_a_single_musicbrainz_lacks_goes_to_the_artists_album(&rig, &admin).await;
    rig.reset_phase().await;
    a_proven_single_stays_on_its_proven_group(&rig, &admin).await;
    rig.reset_phase().await;
    unproven_non_compilation_songs_make_no_extra_isrc_calls(&rig, &admin).await;
    rig.reset_phase().await;
    keeping_spotifys_album_leaves_someone_elses_ask_standing(&rig, &admin).await;
    rig.reset_phase().await;
    keeping_spotifys_album_takes_back_what_was_filed(&rig, &admin).await;
    rig.reset_phase().await;
    whole_albums_ask_for_a_compilations_song_by_itself(&rig, &admin).await;
    rig.reset_phase().await;
    whole_albums_ask_for_each_compilation_song_by_itself(&rig, &admin).await;
    rig.reset_phase().await;
    whole_albums_keep_an_earlier_moved_song_whole(&rig, &admin).await;
    rig.reset_phase().await;
    whole_albums_classify_musicbrainz_compilations(&rig, &admin).await;
    rig.reset_phase().await;
    whole_albums_ask_for_listenbrainz_compilation_song_by_itself(&rig, &admin).await;

    rig.app.stop().await;
}

/// Asking for whole albums asks for a song only a various-artists
/// compilation holds by itself, on that compilation, and still asks for
/// the album of a song on its artist's own album.
async fn whole_albums_ask_for_a_compilations_song_by_itself(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_sampler").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let mut sampler = song(801);
    sampler["album"]["name"] = json!("Compilation 801");
    sampler["album"]["artists"] = json!([{"name": "Various Artists"}]);
    sampler["album"]["album_type"] = json!("compilation");
    rig.spotify
        .set_playlist("sp-sampler", "v1", vec![sampler, song(3)]);
    let playlist_id = rig.import(&tess, "sp-sampler", 2).await;
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    let song_key = format!("track:{}", sync_recording(801));
    assert_eq!(
        requests_of(&rig.app, &tess),
        (vec![sync_group(3), song_key.clone()], 0),
        "the compilation's song by itself, the other song's album whole"
    );
    let on: Option<String> = rig
        .app
        .db()
        .query_row(
            "SELECT track_release_group_mbid FROM request_history \
             WHERE musicbrainz_id_lower = ?1",
            [&song_key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(on, Some(sync_group(801)), "asked for on the compilation");
}

/// Two distinct songs on one compilation in Whole albums mode are both
/// asked for by themselves: the first track request covers only itself.
async fn whole_albums_ask_for_each_compilation_song_by_itself(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_two_compilation").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let compilation = json!({
        "id": "sp-compilation-600", "name": "Compilation 600", "images": [],
        "artists": [{"name": "Various Artists"}],
        "album_type": "compilation", "total_tracks": 24,
    });
    let tracks: Vec<Value> = [601, 602]
        .into_iter()
        .map(|n| {
            let mut track = song(n);
            track["album"] = compilation.clone();
            track["track_number"] = json!(n - 600);
            track
        })
        .collect();
    rig.spotify.set_playlist("sp-two-compilation", "v1", tracks);
    let playlist_id = rig.import(&tess, "sp-two-compilation", 2).await;
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    let mut asked: Vec<String> = [601, 602]
        .into_iter()
        .map(|n| format!("track:{}", sync_recording(n)))
        .collect();
    asked.sort();
    assert_eq!(
        requests_of(&rig.app, &tess),
        (asked.clone(), 0),
        "both songs on the compilation are asked for by themselves"
    );
    for n in [601, 602] {
        let key = format!("track:{}", sync_recording(n));
        let on: Option<String> = rig
            .app
            .db()
            .query_row(
                "SELECT track_release_group_mbid FROM request_history \
                 WHERE musicbrainz_id_lower = ?1",
                [&key],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            on,
            Some(sync_group(600)),
            "song {n} asked for on the compilation"
        );
    }
}

/// A song moved onto its artist's own album in an earlier pass still asks
/// for that album whole in Whole albums mode.
async fn whole_albums_keep_an_earlier_moved_song_whole(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_moved_whole").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.spotify
        .set_playlist("sp-moved-whole", "v1", vec![on_a_compilation()]);
    let playlist_id = rig.import(&tess, "sp-moved-whole", 1).await;
    rig.app
        .seed(format!(
            "UPDATE catalog_playlist_tracks SET album_id = '{NIGHT_AT_THE_OPERA}', \
             album_name = 'A Night at the Opera', recording_mbid = '{ON_THE_ALBUM}' \
             WHERE playlist_id = '{playlist_id}'; \
             UPDATE catalog_playlist_source_songs SET album_pick = 'own_album' \
             WHERE playlist_id = '{playlist_id}'"
        ))
        .await;
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    assert_eq!(
        requests_of(&rig.app, &tess),
        (vec![NIGHT_AT_THE_OPERA.to_owned()], 0),
        "a song moved before still asks for its own album whole"
    );
    assert_eq!(
        requested_album(&rig.app, NIGHT_AT_THE_OPERA),
        "A Night at the Opera"
    );
}

/// MusicBrainz-typed compilations and soundtracks ask for their song by
/// itself even when Spotify says it is a plain album by one artist, while a
/// Spotify compilation MusicBrainz proves is a plain studio album is asked
/// for whole. ISRC-resolved songs read no extra MusicBrainz pages.
async fn whole_albums_classify_musicbrainz_compilations(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_mb_compilation").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let mut compilation = song(802);
    compilation["album"]["name"] = json!("Compilation 802");
    let mut soundtrack = song(751);
    soundtrack["album"]["name"] = json!("Soundtrack 751");
    let mut studio = song(5);
    studio["album"]["artists"] = json!([{"name": "Various Artists"}]);
    studio["album"]["album_type"] = json!("compilation");
    rig.spotify.set_playlist(
        "sp-mb-compilation",
        "v1",
        vec![compilation, soundtrack, studio],
    );
    let playlist_id = rig.import(&tess, "sp-mb-compilation", 3).await;
    let before_sync = rig.musicbrainz.calls().len();
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    let mut asked = vec![
        sync_group(5),
        format!("track:{}", sync_recording(751)),
        format!("track:{}", sync_recording(802)),
    ];
    asked.sort();
    assert_eq!(
        requests_of(&rig.app, &tess),
        (asked, 0),
        "MusicBrainz compilations by themselves, the mis-typed studio album whole"
    );
    assert_eq!(
        rig.musicbrainz.calls().len(),
        before_sync,
        "classification cached by the import costs the walk no extra reads"
    );
    for (n, group) in [(751, sync_group(751)), (802, sync_group(802))] {
        let key = format!("track:{}", sync_recording(n));
        let on: Option<String> = rig
            .app
            .db()
            .query_row(
                "SELECT track_release_group_mbid FROM request_history \
                 WHERE musicbrainz_id_lower = ?1",
                [&key],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(on, Some(group), "song {n} asked for on its compilation");
    }
}

/// A ListenBrainz playlist song on a compilation has no Spotify filing or
/// ISRC, so MusicBrainz's release-group classification decides: it is asked
/// for by itself, not as the whole compilation.
async fn whole_albums_ask_for_listenbrainz_compilation_song_by_itself(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_lb_compilation").await;
    set_role(rig, admin, &tess, "trusted").await;
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            "/api/v3/me/connections/listenbrainz",
            Some(json!({"username": "ada-lb", "user_token": "ada-token", "import_history": false})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    const PLAYLIST: &str = "22222222-2222-4222-8222-222222222222";
    rig.listenbrainz.set(&[803]);
    let (status, body) = rig
        .call(
            &tess,
            "POST",
            &format!("/api/v3/acquire/listenbrainz/playlists/{PLAYLIST}/import"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let playlist_id = body["playlist_id"]
        .as_str()
        .expect("playlist id")
        .to_owned();
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    let key = format!("track:{}", sync_recording(803));
    assert_eq!(
        requests_of(&rig.app, &tess),
        (vec![key.clone()], 0),
        "a ListenBrainz compilation song is asked for by itself"
    );
    let on: Option<String> = rig
        .app
        .db()
        .query_row(
            "SELECT track_release_group_mbid FROM request_history \
             WHERE musicbrainz_id_lower = ?1",
            [&key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(on, Some(sync_group(803)), "asked for on the compilation");
}

/// A song Spotify files on a compilation is asked for on the artist's own
/// album, and its row says where Spotify lists it. Its owner may keep it
/// on Spotify's album instead: the entry goes back there, the sync's
/// waiting request for the moved album is cancelled, the next pass asks
/// for the song on Spotify's album, and the rule never moves it again.
async fn a_moved_song_can_be_kept_on_spotifys_album(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_kept").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let playlist_id = synced(rig, &tess, "sp-kept", vec![on_a_compilation()]).await;
    assert_eq!(
        filing(&rig.app, &playlist_id),
        (
            Some(NIGHT_AT_THE_OPERA.to_owned()),
            "A Night at the Opera".to_owned(),
            Some("own_album".to_owned())
        ),
        "asked for on the artist's own album"
    );
    let song = format!("track:{ON_THE_ALBUM}");
    assert_eq!(requests_of(&rig.app, &tess).0, std::slice::from_ref(&song));
    assert_eq!(
        requested_album(&rig.app, &song),
        "A Night at the Opera",
        "asked for under its own album's title, in the pass that moved it"
    );
    let (status, state) = rig
        .call(
            &tess,
            "GET",
            &format!("/api/v3/playlists/{playlist_id}/request-state"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{state}");
    assert_eq!(state["entries"][0]["listed_on"], "Pop Classics", "{state}");
    let entry: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();

    let bo = rig.app.login_user("bobby_kept").await;
    let keep = format!("/api/v3/playlists/{playlist_id}/tracks/{entry}/spotify-album");
    let (status, _) = rig.call(&bo, "POST", &keep, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "only the owner keeps it");
    let before = rig.checked_at(&playlist_id);
    let status_of = || -> String {
        rig.app
            .db()
            .query_row(
                "SELECT status FROM request_history WHERE musicbrainz_id_lower = ?1",
                [&song],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(status_of(), "downloading", "the request has started");
    let (status, started) = rig.call(&tess, "POST", &keep, None).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    assert_eq!(
        started["cancelled"], false,
        "a started request is left alone"
    );
    assert_eq!(status_of(), "downloading");
    rig.app
        .until("the pass the choice queues", || async {
            (rig.checked_at(&playlist_id) != before).then_some(())
        })
        .await;

    // Moved again, with its request still waiting for approval: that
    // request is cancelled, and the song asked for on Spotify's album.
    rig.app
        .seed(format!(
            "UPDATE request_history SET status = 'awaiting_approval' \
             WHERE musicbrainz_id_lower = '{song}'; \
             UPDATE catalog_playlist_tracks SET album_id = '{NIGHT_AT_THE_OPERA}', \
             album_name = 'A Night at the Opera', recording_mbid = '{ON_THE_ALBUM}' \
             WHERE playlist_id = '{playlist_id}'; \
             UPDATE catalog_playlist_source_songs SET album_pick = 'own_album', \
             filed_kind = 'track', filed_key = '{ON_THE_ALBUM}' \
             WHERE playlist_id = '{playlist_id}'"
        ))
        .await;
    let before = rig.checked_at(&playlist_id);
    let (status, kept) = rig.call(&tess, "POST", &keep, None).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(kept["album_id"], POP_CLASSICS, "{kept}");
    assert_eq!(kept["cancelled"], true, "{kept}");
    rig.app
        .until("the pass the choice queues", || async {
            (rig.checked_at(&playlist_id) != before).then_some(())
        })
        .await;
    assert_eq!(
        filing(&rig.app, &playlist_id),
        (
            Some(POP_CLASSICS.to_owned()),
            "Pop Classics".to_owned(),
            Some("kept_spotify".to_owned())
        ),
        "the song stays on Spotify's album"
    );
    let asked_on: (String, Option<String>) = rig
        .app
        .db()
        .query_row(
            "SELECT status, track_release_group_mbid FROM request_history \
             WHERE musicbrainz_id_lower = ?1",
            [&song],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_ne!(asked_on.0, "cancelled", "asked for again");
    assert_eq!(
        asked_on.1.as_deref(),
        Some(POP_CLASSICS),
        "on Spotify's album"
    );

    let (status, body) = rig.call(&tess, "POST", &keep, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "ALBUM_NOT_MOVED");
}

/// Every entry's album and name, and its source row's pick, in playlist order.
fn filings(app: &TestApp, playlist_id: &str) -> Vec<(Option<String>, String, Option<String>)> {
    app.db()
        .prepare(
            "SELECT e.album_id, e.album_name, s.album_pick FROM catalog_playlist_tracks e \
             JOIN catalog_playlist_source_songs s ON s.entry_id = e.id WHERE e.playlist_id = ?1 \
             ORDER BY e.position",
        )
        .unwrap()
        .query_map([playlist_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A compilation MusicBrainz does not list still sends its song to the
/// artist's own album by the song's ISRC: nothing proves Spotify's album,
/// but the rule for compilations does not need it. Another artist's song
/// on the same unlisted compilation is not placed on that album, and
/// keeping Spotify's album survives the woken pass.
async fn a_song_on_a_compilation_musicbrainz_lacks_goes_to_the_artists_album(
    rig: &Rig,
    admin: &Login,
) {
    let tess = rig.app.login_user("tess_unlisted").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let mut bohemian = on_a_compilation();
    bohemian["album"]["id"] = json!("sp-road-hits");
    bohemian["album"]["name"] = json!("Road Trip Hits");
    let mut other = bohemian.clone();
    other["id"] = json!("sp-road-other");
    other["name"] = json!("Midnight Drive");
    other["artists"] = json!([{"name": "Boreal Static"}]);
    other["external_ids"] = json!({"isrc": "QZSYN2600901"});
    other["track_number"] = json!(2);
    let playlist_id = synced(rig, &tess, "sp-unlisted", vec![bohemian, other]).await;
    assert_eq!(
        filings(&rig.app, &playlist_id),
        vec![
            (
                Some(NIGHT_AT_THE_OPERA.to_owned()),
                "A Night at the Opera".to_owned(),
                Some("own_album".to_owned()),
            ),
            (None, "Road Trip Hits".to_owned(), None),
        ],
        "only the matching song moves; another artist's song on the same compilation stays unplaced"
    );
    assert_eq!(
        requests_of(&rig.app, &tess).0,
        [format!("track:{ON_THE_ALBUM}")]
    );
    assert_eq!(
        requested_album(&rig.app, &format!("track:{ON_THE_ALBUM}")),
        "A Night at the Opera",
        "asked for under its own album's title, in the pass that moved it"
    );

    let entry: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM catalog_playlist_tracks \
             WHERE playlist_id = ?1 AND track_name = 'Bohemian Rhapsody'",
            [&playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    let keep = format!("/api/v3/playlists/{playlist_id}/tracks/{entry}/spotify-album");
    let before = rig.checked_at(&playlist_id);
    let (status, kept) = rig.call(&tess, "POST", &keep, None).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    assert_eq!(
        kept["album_id"],
        Value::Null,
        "nothing proves Spotify's album"
    );
    rig.app
        .until("the pass the choice queues", || async {
            (rig.checked_at(&playlist_id) != before).then_some(())
        })
        .await;
    assert_eq!(
        filings(&rig.app, &playlist_id),
        vec![
            (
                None,
                "Road Trip Hits".to_owned(),
                Some("kept_spotify".to_owned()),
            ),
            (None, "Road Trip Hits".to_owned(), None),
        ],
        "kept on Spotify's album after the woken pass"
    );
}

/// An unproven regular studio album (`album_type = "album"`, not Various
/// Artists) never triggers extra MusicBrainz ISRC reads from the unlisted
/// compilation check.
async fn unproven_non_compilation_songs_make_no_extra_isrc_calls(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_studio").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let studio_album = json!({
        "id": "sp-unlisted-studio", "name": "Unlisted Studio", "images": [],
        "artists": [{"name": "Aurora Current"}], "album_type": "album", "total_tracks": 10,
    });
    let tracks: Vec<Value> = (901..=904)
        .map(|n| {
            let mut track = song(n);
            track["album"] = studio_album.clone();
            track
        })
        .collect();
    rig.spotify.set_playlist("sp-unproven-studio", "v1", tracks);
    let playlist_id = rig.import(&tess, "sp-unproven-studio", 4).await;

    let before_sync = rig.musicbrainz.calls().len();
    let (status, body) = rig.switch(&tess, &playlist_id, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    let extra = &rig.musicbrainz.calls()[before_sync..];
    assert!(
        extra.is_empty(),
        "unproven non-compilation songs must not query MusicBrainz from own_album_unproven: {extra:?}"
    );
    assert_eq!(
        filings(&rig.app, &playlist_id),
        vec![(None, "Unlisted Studio".to_owned(), None); 4]
    );
    assert!(requests_of(&rig.app, &tess).0.is_empty());
    let (status, state) = rig
        .call(
            &tess,
            "GET",
            &format!("/api/v3/playlists/{playlist_id}/request-state"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{state}");
    let albums: Vec<(&Value, &Value)> = state["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| (&entry["state"], &entry["spotify_album_id"]))
        .collect();
    assert_eq!(
        albums,
        vec![(&json!("no_album_yet"), &json!("sp-unlisted-studio")); 4],
        "a song with no album names its Spotify album, for Harmony"
    );
}

/// `playlist_id`'s one entry, and the path that keeps it on Spotify's album.
fn keep_path(app: &TestApp, playlist_id: &str) -> String {
    let entry: String = app
        .db()
        .query_row(
            "SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1",
            [playlist_id],
            |row| row.get(0),
        )
        .unwrap();
    format!("/api/v3/playlists/{playlist_id}/tracks/{entry}/spotify-album")
}

/// The status of the request for `key`, and who asked for it.
fn asked_by(app: &TestApp, key: &str) -> (String, Vec<String>) {
    let status: String = app
        .db()
        .query_row(
            "SELECT status FROM request_history WHERE musicbrainz_id_lower = ?1",
            [key],
            |row| row.get(0),
        )
        .unwrap();
    let who = app
        .db()
        .prepare(
            "SELECT user_id FROM request_history_requesters \
             WHERE musicbrainz_id_lower = ?1 ORDER BY user_id",
        )
        .unwrap()
        .query_map([key], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    (status, who)
}

/// An admin keeping a moved song on Spotify's album takes back the sync's
/// ask for the moved album only while nobody else asked for it: another
/// person's ask for it stands.
async fn keeping_spotifys_album_leaves_someone_elses_ask_standing(rig: &Rig, admin: &Login) {
    rig.link(admin, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.spotify
        .set_playlist("sp-shared", "v1", vec![on_a_compilation()]);
    let playlist_id = rig.import(admin, "sp-shared", 1).await;
    let (status, body) = rig
        .call(
            admin,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    let bobby = rig.app.login_user("bobby_shared").await;
    let (status, body) = rig
        .call(
            &bobby,
            "POST",
            "/api/v3/requests/albums",
            Some(json!({
                "musicbrainz_id": NIGHT_AT_THE_OPERA,
                "artist": "Queen",
                "album": "A Night at the Opera",
            })),
        )
        .await;
    assert!(status.is_success(), "{status} {body}");
    rig.app
        .seed(format!(
            "UPDATE request_history SET status = 'queued', download_task_id = NULL \
             WHERE musicbrainz_id_lower = '{NIGHT_AT_THE_OPERA}'"
        ))
        .await;
    assert_eq!(
        asked_by(&rig.app, NIGHT_AT_THE_OPERA).1.len(),
        2,
        "the sync and bobby both asked"
    );

    let (status, body) = rig
        .call(admin, "POST", &keep_path(&rig.app, &playlist_id), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, who) = asked_by(&rig.app, NIGHT_AT_THE_OPERA);
    assert_eq!(status, "queued", "bobby's ask stands");
    assert!(who.contains(&bobby.user_id), "{who:?}");
}

#[tokio::test]
async fn manual_album_match_override_and_clear() {
    let rig = rig("spotify-manual-match").await;
    let admin = admin(&rig).await;
    let tess = rig.app.login_user("tess_manual").await;
    set_role(&rig, &admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;

    let manual_track = |n: u32| {
        spotify_track(
            &format!("sp-song-{n}"),
            &format!("Song {n}"),
            "Aurora Current",
            ("sp-manual-album", "Manual Album"),
            &format!("QZSYN26{n:05}"),
        )
    };
    rig.spotify.set_playlist(
        "sp-manual-1",
        "v1",
        vec![manual_track(901), manual_track(902), manual_track(903)],
    );
    let list_a = rig.import(&tess, "sp-manual-1", 3).await;
    rig.spotify.set_playlist(
        "sp-manual-2",
        "v1",
        vec![manual_track(901), manual_track(902)],
    );
    let list_b = rig.import(&tess, "sp-manual-2", 2).await;

    // Missing Spotify rows expose album metadata; matched rows still name
    // their Spotify album so the UI can gate Harmony itself.
    let (status, state) = rig
        .call(
            &tess,
            "GET",
            &format!("/api/v3/playlists/{list_a}/request-state"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{state}");
    let entries = state["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 3);
    for entry in entries {
        assert_eq!(entry["state"], "no_album_yet", "{entry}");
        assert_eq!(entry["spotify_album_id"], "sp-manual-album");
        assert_eq!(entry["spotify_album_songs"], 3);
        assert_eq!(entry["spotify_album_compilation"], false);
        assert_eq!(entry["spotify_album_override"], false);
        assert_eq!(entry["manual_match"], false);
    }
    rig.spotify.set_playlist("sp-auto", "v1", vec![song(1)]);
    let list_auto = rig.import(&tess, "sp-auto", 1).await;
    let (_, auto_state) = rig
        .call(
            &tess,
            "GET",
            &format!("/api/v3/playlists/{list_auto}/request-state"),
            None,
        )
        .await;
    let auto_entries = auto_state["entries"].as_array().expect("entries");
    assert_eq!(auto_entries.len(), 1);
    assert_ne!(auto_entries[0]["state"], "no_album_yet");
    assert_eq!(auto_entries[0]["spotify_album_id"], "sp-album-1");
    assert_eq!(auto_entries[0]["manual_match"], false);

    let entry_of = |playlist_id: &str, offset: i64| -> String {
        rig.app
            .db()
            .query_row(
                "SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1 \
                 ORDER BY position LIMIT 1 OFFSET ?2",
                rusqlite::params![playlist_id, offset],
                |row| row.get(0),
            )
            .unwrap()
    };
    let entry_a0 = entry_of(&list_a, 0);
    let target = sync_group(7);
    rig.app
        .seed(format!(
            "UPDATE catalog_playlist_tracks SET recording_mbid = \
             '11111111-2222-4333-8444-555555555555' WHERE id = '{entry_a0}'"
        ))
        .await;

    // Owner-only match: another user gets 404.
    let bo = rig.app.login_user("bobby_manual").await;
    let match_path = format!("/api/v3/playlists/{list_a}/tracks/{entry_a0}/album-match");
    let body = json!({"release_group_mbid": target, "scope": "album"});
    let (status, _) = rig.call(&bo, "PUT", &match_path, Some(body.clone())).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "only the owner matches");
    let (status, _) = rig.call(&bo, "DELETE", &match_path, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "only the owner clears");

    // Album scope matches every sibling in this playlist and the owner's
    // other playlists, clears recording ids and saves the override.
    let (status, matched) = rig.call(&tess, "PUT", &match_path, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{matched}");
    assert_eq!(matched["album_id"], target, "{matched}");
    assert_eq!(matched["album_name"], "Album 7", "{matched}");
    assert_eq!(matched["updated_entries"], 5, "{matched}");
    assert_eq!(matched["updated_playlists"], 2, "{matched}");
    assert_eq!(matched["scope_saved"], true, "{matched}");
    assert_eq!(matched["cancelled"], false, "{matched}");
    let manual = Some("manual".to_owned());
    let expected_a = vec![(Some(target.clone()), "Album 7".to_owned(), manual.clone()); 3];
    let expected_b = vec![(Some(target.clone()), "Album 7".to_owned(), manual.clone()); 2];
    assert_eq!(filings(&rig.app, &list_a), expected_a);
    assert_eq!(filings(&rig.app, &list_b), expected_b);
    let recording: Option<String> = rig
        .app
        .db()
        .query_row(
            "SELECT recording_mbid FROM catalog_playlist_tracks WHERE id = ?1",
            [&entry_a0],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(recording, None, "manual match clears recording_mbid");
    let (override_group, override_title): (String, String) = rig
        .app
        .db()
        .query_row(
            "SELECT release_group_mbid, album_title FROM acquire_spotify_album_overrides \
             WHERE user_id = ?1 AND spotify_album_id = 'sp-manual-album'",
            [&tess.user_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(override_group, target);
    assert_eq!(override_title, "Album 7");
    let (_, state) = rig
        .call(
            &tess,
            "GET",
            &format!("/api/v3/playlists/{list_a}/request-state"),
            None,
        )
        .await;
    let entries = state["entries"].as_array().expect("entries");
    assert!(
        entries.iter().all(|entry| entry["manual_match"] == true),
        "{state}"
    );
    assert!(
        entries
            .iter()
            .all(|entry| entry["spotify_album_override"] == true),
        "album-scope match exposes the saved override: {state}"
    );
    assert!(
        entries.iter().all(|entry| entry["state"] == "requestable"),
        "{state}"
    );

    // A new import of the same Spotify album uses the saved override with
    // 0 MusicBrainz calls and no per-track ISRC reads.
    let mb_before = rig.musicbrainz.calls().len();
    let spotify_before = rig.mark();
    rig.spotify
        .set_playlist("sp-manual-3", "v1", vec![manual_track(904)]);
    let list_c = rig.import(&tess, "sp-manual-3", 1).await;
    assert_eq!(
        rig.musicbrainz.calls().len(),
        mb_before,
        "override import makes 0 MusicBrainz calls"
    );
    assert!(
        !rig.calls_since(spotify_before)
            .iter()
            .any(|path| path.starts_with("/tracks/")),
        "override import skips Spotify track ISRC reads"
    );
    assert_eq!(
        filings(&rig.app, &list_c),
        vec![(Some(target.clone()), "Album 7".to_owned(), manual.clone())]
    );

    // Saved Albums re-import uses the override with 0 MB calls and 0 track reads.
    rig.spotify.set_saved_albums(vec![(
        "sp-manual-album",
        "Manual Album",
        "Aurora Current",
        vec![manual_track(905)],
    )]);
    let mb_before = rig.musicbrainz.calls().len();
    let spotify_before = rig.mark();
    import_saved_albums_for(&rig, &tess).await;
    assert_eq!(
        rig.musicbrainz.calls().len(),
        mb_before,
        "override saved album makes 0 MusicBrainz calls"
    );
    assert!(
        !rig.calls_since(spotify_before)
            .iter()
            .any(|path| path.starts_with("/tracks/")),
        "override saved album skips Spotify track ISRC reads"
    );
    assert_eq!(requested_album(&rig.app, &target), "Album 7");

    // Sync walk applies the override to a newly added song with 0 MB calls.
    rig.spotify
        .set_playlist("sp-manual-sync", "v1", vec![manual_track(906)]);
    let list_sync = rig.import(&tess, "sp-manual-sync", 1).await;
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{list_sync}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&list_sync).map(|_| ())
        })
        .await;
    rig.spotify.set_playlist(
        "sp-manual-sync",
        "v2",
        vec![manual_track(906), manual_track(907)],
    );
    let mb_before = rig.musicbrainz.calls().len();
    rig.pass(&tess, "sp-manual-sync", &list_sync).await;
    assert_eq!(
        rig.musicbrainz.calls().len(),
        mb_before,
        "sync walk override makes 0 MusicBrainz calls"
    );
    assert_eq!(
        filings(&rig.app, &list_sync),
        vec![
            (Some(target.clone()), "Album 7".to_owned(), manual.clone()),
            (Some(target.clone()), "Album 7".to_owned(), manual.clone()),
        ]
    );

    // A shared waiting request is withdrawn when a manual match moves every
    // song off its old filed key.
    let withdraw_track = |n: u32| {
        spotify_track(
            &format!("sp-song-{n}"),
            &format!("Song {n}"),
            "Aurora Current",
            ("sp-withdraw-album", "Withdraw Album"),
            &format!("QZSYN26{n:05}"),
        )
    };
    rig.spotify.set_playlist(
        "sp-withdraw",
        "v1",
        vec![withdraw_track(920), withdraw_track(921)],
    );
    let list_w = rig.import(&tess, "sp-withdraw", 2).await;
    let entry_w0 = entry_of(&list_w, 0);
    let old_group = sync_group(20);
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{list_w}/tracks/{entry_w0}/album-match"),
            Some(json!({"release_group_mbid": old_group, "scope": "album"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{list_w}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the withdraw playlist pass", || async {
            rig.checked_at(&list_w).map(|_| ())
        })
        .await;
    assert_eq!(requested_album(&rig.app, &old_group), "Album 20");
    rig.app
        .seed(format!(
            "UPDATE request_history SET status = 'awaiting_approval', download_task_id = NULL \
             WHERE musicbrainz_id_lower = '{old_group}'"
        ))
        .await;
    let new_group = sync_group(21);
    let (status, moved) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{list_w}/tracks/{entry_w0}/album-match"),
            Some(json!({"release_group_mbid": new_group, "scope": "album"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(moved["cancelled"], true, "{moved}");
    assert_eq!(asked_by(&rig.app, &old_group).0, "cancelled");

    // A compilation album's entry scope changes only the clicked song and
    // saves no per-account override.
    let comp_track = |n: u32| {
        let mut track = manual_track(n);
        track["album"]["id"] = json!("sp-comp-album");
        track["album"]["name"] = json!("Comp Hits");
        track["album"]["album_type"] = json!("compilation");
        track["album"]["artists"] = json!([{"name": "Various Artists"}]);
        track
    };
    rig.spotify
        .set_playlist("sp-comp", "v1", vec![comp_track(910), comp_track(911)]);
    let list_comp = rig.import(&tess, "sp-comp", 2).await;
    let (_, comp_state) = rig
        .call(
            &tess,
            "GET",
            &format!("/api/v3/playlists/{list_comp}/request-state"),
            None,
        )
        .await;
    assert_eq!(
        comp_state["entries"][0]["spotify_album_compilation"], true,
        "{comp_state}"
    );
    assert_eq!(comp_state["entries"][0]["spotify_album_songs"], 2);
    let comp_entry = entry_of(&list_comp, 0);
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{list_comp}/tracks/{comp_entry}/album-match"),
            Some(json!({"release_group_mbid": sync_group(8), "scope": "entry"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["updated_entries"], 1, "{body}");
    assert_eq!(body["scope_saved"], false, "{body}");
    assert_eq!(
        filings(&rig.app, &list_comp),
        vec![
            (Some(sync_group(8)), "Album 8".to_owned(), manual.clone()),
            (None, "Comp Hits".to_owned(), None),
        ]
    );
    let comp_override: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM acquire_spotify_album_overrides \
             WHERE user_id = ?1 AND spotify_album_id = 'sp-comp-album'",
            [&tess.user_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        comp_override, 0,
        "compilation scope entry saves no override"
    );

    // Clearing resets source-backed rows, removes the override and is undoable.
    let (status, cleared) = rig.call(&tess, "DELETE", &match_path, None).await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["album_id"], serde_json::Value::Null, "{cleared}");
    assert_eq!(cleared["album_name"], "Manual Album", "{cleared}");
    assert_eq!(
        cleared["updated_entries"], 8,
        "all manual rows on the Spotify album clear: {cleared}"
    );
    assert_eq!(cleared["updated_playlists"], 4, "{cleared}");
    assert_eq!(cleared["scope_saved"], false, "{cleared}");
    assert_eq!(
        filings(&rig.app, &list_a),
        vec![(None, "Manual Album".to_owned(), None); 3]
    );
    assert_eq!(
        filings(&rig.app, &list_b),
        vec![(None, "Manual Album".to_owned(), None); 2]
    );
    let overrides: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM acquire_spotify_album_overrides \
             WHERE user_id = ?1 AND spotify_album_id = 'sp-manual-album'",
            [&tess.user_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(overrides, 0, "clear deletes the saved override");
    let (_, state) = rig
        .call(
            &tess,
            "GET",
            &format!("/api/v3/playlists/{list_a}/request-state"),
            None,
        )
        .await;
    assert!(
        state["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .all(|entry| entry["state"] == "no_album_yet"
                && entry["manual_match"] == false
                && entry["spotify_album_override"] == false),
        "{state}"
    );

    // Matching again works (undoable), with entry scope updating only the row.
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &match_path,
            Some(json!({"release_group_mbid": target, "scope": "entry"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["updated_entries"], 1, "{body}");
    assert_eq!(body["scope_saved"], false, "{body}");
    assert_eq!(
        filings(&rig.app, &list_a),
        vec![
            (Some(target.clone()), "Album 7".to_owned(), manual.clone()),
            (None, "Manual Album".to_owned(), None),
            (None, "Manual Album".to_owned(), None),
        ]
    );

    // A playable entry refuses both match and clear with 409 ENTRY_CHANGED.
    rig.app
        .seed(format!(
            "UPDATE catalog_playlist_tracks SET source_type = 'local', \
             available_sources = '[\"local\"]' WHERE id = '{entry_a0}'"
        ))
        .await;
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &match_path,
            Some(json!({"release_group_mbid": target, "scope": "entry"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "ENTRY_CHANGED", "{body}");
    let (status, body) = rig.call(&tess, "DELETE", &match_path, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "ENTRY_CHANGED", "{body}");

    rig.app.stop().await;
}

#[tokio::test]
async fn clearing_one_compilation_match_leaves_other_manual_match_untouched() {
    let rig = rig("spotify-comp-clear").await;
    let admin = admin(&rig).await;
    let tess = rig.app.login_user("tess_comp_clear").await;
    set_role(&rig, &admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let comp_track = |n: u32| {
        let mut track = spotify_track(
            &format!("sp-comp-song-{n}"),
            &format!("Comp Song {n}"),
            "Aurora Current",
            ("sp-comp-clear", "Comp Clear"),
            &format!("QZSYN26{n:05}"),
        );
        track["album"]["album_type"] = json!("compilation");
        track["album"]["artists"] = json!([{"name": "Various Artists"}]);
        track
    };
    rig.spotify.set_playlist(
        "sp-comp-clear",
        "v1",
        vec![comp_track(930), comp_track(931)],
    );
    let playlist_id = rig.import(&tess, "sp-comp-clear", 2).await;
    let entries: Vec<String> = rig
        .app
        .db()
        .prepare("SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1 ORDER BY position")
        .unwrap()
        .query_map([&playlist_id], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let first_group = sync_group(30);
    let second_group = sync_group(31);
    for (entry, group) in [(&entries[0], &first_group), (&entries[1], &second_group)] {
        let (status, body) = rig
            .call(
                &tess,
                "PUT",
                &format!("/api/v3/playlists/{playlist_id}/tracks/{entry}/album-match"),
                Some(json!({"release_group_mbid": group, "scope": "entry"})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["updated_entries"], 1, "{body}");
    }
    let manual = Some("manual".to_owned());
    assert_eq!(
        filings(&rig.app, &playlist_id),
        vec![
            (
                Some(first_group.clone()),
                "Album 30".to_owned(),
                manual.clone()
            ),
            (
                Some(second_group.clone()),
                "Album 31".to_owned(),
                manual.clone()
            ),
        ]
    );
    let (status, cleared) = rig
        .call(
            &tess,
            "DELETE",
            &format!(
                "/api/v3/playlists/{playlist_id}/tracks/{}/album-match",
                entries[0]
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["updated_entries"], 1, "{cleared}");
    assert_eq!(cleared["album_name"], "Comp Clear", "{cleared}");
    let after = filings(&rig.app, &playlist_id);
    assert_eq!(after[0].1, "Comp Clear");
    assert_eq!(after[0].2, None, "the clicked song resets to automatic");
    assert_ne!(after[0].0, Some(first_group), "{after:?}");
    assert_eq!(
        after[1],
        (Some(second_group), "Album 31".to_owned(), manual),
        "the other entry-scoped compilation match stays untouched"
    );

    // A stale DELETE on an automatic source-backed entry is refused.
    let (status, body) = rig
        .call(
            &tess,
            "DELETE",
            &format!(
                "/api/v3/playlists/{playlist_id}/tracks/{}/album-match",
                entries[0]
            ),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "ALBUM_NOT_MANUAL", "{body}");
    rig.app.stop().await;
}

#[tokio::test]
async fn url_proofs_feed_import_saved_albums_and_walk_without_isrc_or_track_reads() {
    let rig = rig("spotify-url-proofs").await;
    let admin = admin(&rig).await;
    let tess = rig.app.login_user("tess_url_proof").await;
    set_role(&rig, &admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let import_group = sync_group(40);
    let saved_group = sync_group(41);
    let walk_group = sync_group(42);
    rig.musicbrainz
        .set_album_group("spUrlAlbum01", &import_group);
    rig.musicbrainz
        .set_album_group("spUrlSaved01", &saved_group);
    rig.musicbrainz.set_album_group("spUrlWalk01", &walk_group);

    rig.spotify.set_playlist(
        "sp-url-import",
        "v1",
        vec![album_song(950, "spUrlAlbum01", "Url Album")],
    );
    let mb_before = rig.musicbrainz.calls().len();
    let spotify_before = rig.mark();
    let list_import = rig.import(&tess, "sp-url-import", 1).await;
    let calls = rig.musicbrainz.calls()[mb_before..].to_vec();
    assert_eq!(calls.len(), 1, "one URL proof call: {calls:?}");
    assert!(calls[0].starts_with("/ws/2/url"), "{calls:?}");
    let spotify_calls = rig.calls_since(spotify_before);
    assert!(
        spotify_calls
            .iter()
            .all(|path| !path.starts_with("/tracks/")),
        "playlist import reads no track ISRCs: {spotify_calls:?}"
    );
    assert_eq!(
        filings(&rig.app, &list_import),
        vec![(Some(import_group.clone()), "Url Album".to_owned(), None)]
    );

    rig.spotify.set_saved_albums(vec![(
        "spUrlSaved01",
        "Url Saved",
        "Aurora Current",
        vec![album_song(951, "spUrlSaved01", "Url Saved")],
    )]);
    let mb_before = rig.musicbrainz.calls().len();
    let spotify_before = rig.mark();
    import_saved_albums_for(&rig, &tess).await;
    let calls = rig.musicbrainz.calls()[mb_before..].to_vec();
    assert_eq!(calls.len(), 1, "one URL proof call: {calls:?}");
    assert!(calls[0].starts_with("/ws/2/url"), "{calls:?}");
    let spotify_calls = rig.calls_since(spotify_before);
    assert!(
        spotify_calls
            .iter()
            .all(|path| !path.starts_with("/tracks/")),
        "saved albums read no track ISRCs: {spotify_calls:?}"
    );
    assert_eq!(requested_album(&rig.app, &saved_group), "Url Saved");

    let uma = rig.app.login_user("uma_url_walk").await;
    rig.link(&uma, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.spotify
        .set_playlist("spUrlWalk01", "v1", vec![song(12)]);
    let list_walk = rig.import(&uma, "spUrlWalk01", 1).await;
    let (status, body) = rig.switch(&uma, &list_walk, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&list_walk).map(|_| ())
        })
        .await;
    rig.spotify.set_playlist(
        "spUrlWalk01",
        "v2",
        vec![song(12), album_song(952, "spUrlWalk01", "Walk Url")],
    );
    let mb_before = rig.musicbrainz.calls().len();
    let spotify_before = rig.mark();
    rig.pass(&uma, "spUrlWalk01", &list_walk).await;
    let calls = rig.musicbrainz.calls()[mb_before..].to_vec();
    assert_eq!(calls.len(), 1, "walk uses one URL proof call: {calls:?}");
    assert!(calls[0].starts_with("/ws/2/url"), "{calls:?}");
    let spotify_calls = rig.calls_since(spotify_before);
    assert!(
        spotify_calls
            .iter()
            .all(|path| !path.starts_with("/tracks/")),
        "sync walk reads no track ISRCs: {spotify_calls:?}"
    );
    let rows = filings(&rig.app, &list_walk);
    assert_eq!(rows[1], (Some(walk_group), "Walk Url".to_owned(), None));
    rig.app.stop().await;
}

#[tokio::test]
async fn url_prefetch_outage_preserves_overrides_and_cached_proofs() {
    let rig = rig("spotify-url-outage").await;
    let admin = admin(&rig).await;
    let tess = rig.app.login_user("tess_outage").await;
    set_role(&rig, &admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let cached_group = sync_group(43);
    let override_group = sync_group(44);
    rig.musicbrainz
        .set_album_group("spCachedAlbum01", &cached_group);

    rig.spotify.set_playlist(
        "sp-cache-seed",
        "v1",
        vec![album_song(960, "spCachedAlbum01", "Cached Album")],
    );
    let _ = rig.import(&tess, "sp-cache-seed", 1).await;

    rig.spotify.set_playlist(
        "sp-override-seed",
        "v1",
        vec![album_song(961, "spOverrideAlbum01", "Override Album")],
    );
    let override_seed = rig.import(&tess, "sp-override-seed", 1).await;
    let seed_entry: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1 LIMIT 1",
            [&override_seed],
            |row| row.get(0),
        )
        .unwrap();
    let (status, matched) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{override_seed}/tracks/{seed_entry}/album-match"),
            Some(json!({"release_group_mbid": override_group, "scope": "album"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{matched}");
    assert_eq!(matched["scope_saved"], true, "{matched}");

    rig.musicbrainz.fail_urls(true);

    rig.spotify.set_playlist(
        "sp-outage-import",
        "v1",
        vec![
            album_song(962, "spCachedAlbum01", "Cached Album"),
            album_song(963, "spOverrideAlbum01", "Override Album"),
            album_song(964, "spOutageAlbum01", "Outage Album"),
        ],
    );
    let mb_before = rig.musicbrainz.calls().len();
    let list_outage = rig.import(&tess, "sp-outage-import", 3).await;
    let calls = rig.musicbrainz.calls()[mb_before..].to_vec();
    assert!(
        !calls.is_empty(),
        "the uncached album tried the URL prefetch"
    );
    assert!(
        calls.iter().all(|call| call.starts_with("/ws/2/url")),
        "outage stops further MusicBrainz dialing: {calls:?}"
    );
    assert_eq!(
        filings(&rig.app, &list_outage),
        vec![
            (Some(cached_group.clone()), "Cached Album".to_owned(), None),
            (
                Some(override_group.clone()),
                "Album 44".to_owned(),
                Some("manual".to_owned())
            ),
            (None, "Outage Album".to_owned(), None),
        ]
    );

    rig.spotify.set_saved_albums(vec![
        (
            "spCachedAlbum01",
            "Cached Album",
            "Aurora Current",
            vec![album_song(965, "spCachedAlbum01", "Cached Album")],
        ),
        (
            "spOverrideAlbum01",
            "Override Album",
            "Aurora Current",
            vec![album_song(966, "spOverrideAlbum01", "Override Album")],
        ),
    ]);
    let mb_before = rig.musicbrainz.calls().len();
    let spotify_before = rig.mark();
    import_saved_albums_for(&rig, &tess).await;
    assert_eq!(
        rig.musicbrainz.calls().len(),
        mb_before,
        "cached proof and override saved albums dial MusicBrainz not at all"
    );
    let spotify_calls = rig.calls_since(spotify_before);
    assert!(
        spotify_calls
            .iter()
            .all(|path| !path.starts_with("/tracks/")),
        "cached proof and override saved albums read no track ISRCs: {spotify_calls:?}"
    );
    assert_eq!(requested_album(&rig.app, &cached_group), "Cached Album");
    assert_eq!(requested_album(&rig.app, &override_group), "Album 44");

    let uma = rig.app.login_user("uma_outage_walk").await;
    rig.link(&uma, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    rig.spotify.set_playlist(
        "sp-uma-override-seed",
        "v1",
        vec![album_song(973, "spOverrideAlbum01", "Override Album")],
    );
    let uma_seed = rig.import(&uma, "sp-uma-override-seed", 1).await;
    let uma_entry: String = rig
        .app
        .db()
        .query_row(
            "SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1 LIMIT 1",
            [&uma_seed],
            |row| row.get(0),
        )
        .unwrap();
    let (status, matched) = rig
        .call(
            &uma,
            "PUT",
            &format!("/api/v3/playlists/{uma_seed}/tracks/{uma_entry}/album-match"),
            Some(json!({"release_group_mbid": override_group, "scope": "album"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{matched}");
    rig.spotify.set_playlist(
        "sp-outage-walk",
        "v1",
        vec![album_song(967, "spCachedAlbum01", "Cached Album")],
    );
    let list_walk = rig.import(&uma, "sp-outage-walk", 1).await;
    let (status, body) = rig.switch(&uma, &list_walk, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&list_walk).map(|_| ())
        })
        .await;
    rig.spotify.set_playlist(
        "sp-outage-walk",
        "v2",
        vec![
            album_song(967, "spCachedAlbum01", "Cached Album"),
            album_song(968, "spCachedAlbum01", "Cached Album"),
            album_song(969, "spOverrideAlbum01", "Override Album"),
            album_song(970, "spOutageWalk01", "Outage Walk Album"),
        ],
    );
    let mb_before = rig.musicbrainz.calls().len();
    rig.pass(&uma, "sp-outage-walk", &list_walk).await;
    let calls = rig.musicbrainz.calls()[mb_before..].to_vec();
    assert!(
        !calls.is_empty(),
        "the uncached album tried the URL prefetch"
    );
    assert!(
        calls.iter().all(|call| call.starts_with("/ws/2/url")),
        "walk outage stops further MusicBrainz dialing: {calls:?}"
    );
    let rows = filings(&rig.app, &list_walk);
    assert_eq!(
        rows[1],
        (Some(cached_group), "Cached Album".to_owned(), None)
    );
    assert_eq!(
        rows[2],
        (
            Some(override_group.clone()),
            "Album 44".to_owned(),
            Some("manual".to_owned())
        )
    );
    assert_eq!(rows[3], (None, "Outage Walk Album".to_owned(), None));
    let overrides: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM acquire_spotify_album_overrides \
             WHERE user_id = ?1 AND spotify_album_id = 'spOverrideAlbum01'",
            [&tess.user_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(overrides, 1, "the outage keeps the saved override");
    rig.app.stop().await;
}

#[tokio::test]
async fn clearing_entry_match_removes_album_override_and_prevents_ghost_reapply() {
    let rig = rig("spotify-m1-clear").await;
    let admin = admin(&rig).await;
    let tess = rig.app.login_user("tess_m1_clear").await;
    set_role(&rig, &admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let album_group = sync_group(45);
    let entry_group = sync_group(46);
    rig.spotify.set_playlist(
        "sp-m1-clear",
        "v1",
        vec![
            album_song(971, "spM1Album01", "M1 Album"),
            album_song(972, "spM1Album01", "M1 Album"),
        ],
    );
    let playlist_id = rig.import(&tess, "sp-m1-clear", 2).await;
    let entries: Vec<String> = rig
        .app
        .db()
        .prepare("SELECT id FROM catalog_playlist_tracks WHERE playlist_id = ?1 ORDER BY position")
        .unwrap()
        .query_map([&playlist_id], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let match_path =
        |entry: &str| format!("/api/v3/playlists/{playlist_id}/tracks/{entry}/album-match");
    let (status, matched) = rig
        .call(
            &tess,
            "PUT",
            &match_path(&entries[0]),
            Some(json!({"release_group_mbid": album_group, "scope": "album"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{matched}");
    assert_eq!(matched["updated_entries"], 2, "{matched}");
    assert_eq!(matched["scope_saved"], true, "{matched}");
    let (status, entry_matched) = rig
        .call(
            &tess,
            "PUT",
            &match_path(&entries[0]),
            Some(json!({"release_group_mbid": entry_group, "scope": "entry"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{entry_matched}");
    assert_eq!(entry_matched["updated_entries"], 1, "{entry_matched}");
    assert_eq!(entry_matched["scope_saved"], false, "{entry_matched}");
    let manual = Some("manual".to_owned());
    assert_eq!(
        filings(&rig.app, &playlist_id),
        vec![
            (Some(entry_group), "Album 46".to_owned(), manual.clone()),
            (
                Some(album_group.clone()),
                "Album 45".to_owned(),
                manual.clone()
            ),
        ]
    );
    let (_, state) = rig
        .call(
            &tess,
            "GET",
            &format!("/api/v3/playlists/{playlist_id}/request-state"),
            None,
        )
        .await;
    assert_eq!(
        state["entries"][0]["spotify_album_override"], true,
        "entry-scoped match still sees the album override: {state}"
    );
    let (status, cleared) = rig
        .call(&tess, "DELETE", &match_path(&entries[0]), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["updated_entries"], 2, "{cleared}");
    let overrides: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM acquire_spotify_album_overrides \
             WHERE user_id = ?1 AND spotify_album_id = 'spM1Album01'",
            [&tess.user_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(overrides, 0, "DELETE removes the album override");
    assert_eq!(
        filings(&rig.app, &playlist_id),
        vec![(None, "M1 Album".to_owned(), None); 2]
    );

    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    rig.app
        .until("the first pass", || async {
            rig.checked_at(&playlist_id).map(|_| ())
        })
        .await;
    assert_eq!(
        filings(&rig.app, &playlist_id),
        vec![(None, "M1 Album".to_owned(), None); 2],
        "the next pass does not re-apply the cleared override"
    );
    let ghost_requests: i64 = rig
        .app
        .db()
        .query_row(
            "SELECT COUNT(*) FROM request_history WHERE musicbrainz_id_lower = ?1",
            [&album_group],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(ghost_requests, 0, "no request for the cleared override");
    rig.app.stop().await;
}

/// Keeping a moved song takes back what the sync filed for it, even after
/// the owner turned Whole albums on: the song's own request. Turning Whole
/// albums on while sync is on starts a pass at once.
async fn keeping_spotifys_album_takes_back_what_was_filed(rig: &Rig, admin: &Login) {
    let tess = rig.app.login_user("tess_filed").await;
    set_role(rig, admin, &tess, "trusted").await;
    rig.link(&tess, SPOTIFY_SCOPES, SPOTIFY_TOKEN).await;
    let playlist_id = synced(rig, &tess, "sp-filed", vec![on_a_compilation()]).await;
    let song = format!("track:{ON_THE_ALBUM}");
    assert_eq!(requests_of(&rig.app, &tess).0, std::slice::from_ref(&song));
    let passes = rig.passes(&playlist_id, "done");
    let (status, body) = rig
        .call(
            &tess,
            "PUT",
            &format!("/api/v3/playlists/{playlist_id}/sync"),
            Some(json!({"enabled": true, "whole_albums": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["whole_albums"], true, "{body}");
    rig.app
        .until("the pass Whole albums starts", || async {
            (rig.passes(&playlist_id, "done") > passes).then_some(())
        })
        .await;
    rig.app
        .seed(format!(
            "UPDATE request_history SET status = 'awaiting_approval', download_task_id = NULL \
             WHERE musicbrainz_id_lower = '{song}'"
        ))
        .await;

    let (status, body) = rig
        .call(&tess, "POST", &keep_path(&rig.app, &playlist_id), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cancelled"], true, "{body}");
    assert_eq!(asked_by(&rig.app, &song).0, "cancelled");
}
