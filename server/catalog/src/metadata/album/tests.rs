#[cfg(test)]
mod cases {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::{Path, State};
    use axum::http::{StatusCode, Uri};
    use axum::routing::get;
    use droppedneedle_kernel::clock::SystemClock;
    use droppedneedle_kernel::config::AppConfig;
    use droppedneedle_kernel::db::Db;
    use droppedneedle_kernel::db::cache::CacheDb;
    use droppedneedle_kernel::http_client::HttpClientFactory;
    use droppedneedle_kernel::ids::UuidGenerator;
    use droppedneedle_kernel::jobs::Supervisor;
    use droppedneedle_kernel::jobs::queue::JobQueue;
    use droppedneedle_kernel::platform::{Platform, PlatformParts};
    use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
    use droppedneedle_kernel::runtime_config::sections::{
        MbSourceMode, MusicBrainzSettings, UserPreferences,
    };
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_media::playback::listening::ListeningStore;
    use droppedneedle_providers::{ProviderEndpoints, Providers, RequestPriority};
    use serde_json::json;

    use crate::artwork::warm::CoverWarm;
    use crate::discover::facts::KeptFacts;
    use crate::metadata::library::LocalCatalog;
    use crate::metadata::ports::{NoDetails, NoFollows, NoPurchaseLinks};
    use crate::metadata::upstream::{CatalogSettings, Upstream};
    use crate::metadata::{Catalog, PageSources};

    struct TestSettings {
        api_url: String,
    }

    impl CatalogSettings for TestSettings {
        fn musicbrainz(&self) -> Option<MusicBrainzSettings> {
            Some(MusicBrainzSettings {
                source_mode: MbSourceMode::Mirror,
                api_url: self.api_url.clone(),
                rate_limit: 0.0,
                source_id: "test-mirror".to_owned(),
                ..MusicBrainzSettings::default()
            })
        }
        fn preferences(&self) -> UserPreferences {
            UserPreferences::default()
        }
        fn advanced(&self) -> AdvancedSettings {
            AdvancedSettings::default()
        }
        fn listenbrainz_enabled(&self) -> bool {
            false
        }
        fn store_region(&self) -> Option<String> {
            Some("US".to_owned())
        }
    }

    fn test_endpoints(base: &str) -> ProviderEndpoints {
        let unused = "http://127.0.0.1:1".to_owned();
        ProviderEndpoints {
            musicbrainz: format!("{base}/ws/2"),
            brainzmash: unused.clone(),
            coverart: unused.clone(),
            listenbrainz: unused.clone(),
            listenbrainz_labs: unused.clone(),
            lastfm: unused.clone(),
            audiodb: unused.clone(),
            acoustid: unused.clone(),
            discogs: unused.clone(),
            itunes: unused.clone(),
            lrclib: unused.clone(),
            wikidata: unused.clone(),
            wikipedia: "http://127.0.0.1:1/{lang}".to_owned(),
            commons: unused.clone(),
            ticketmaster: unused.clone(),
            skiddle: unused.clone(),
            jambase: unused.clone(),
            geocoding: unused.clone(),
            youtube: unused.clone(),
            youtube_oembed: unused.clone(),
            github_releases: unused.clone(),
            github_api: unused.clone(),
            github_codeload: unused.clone(),
            spotify_api: unused.clone(),
            spotify_links: unused.clone(),
            spotify_accounts: unused.clone(),
            spotify_cover_cdn: None,
            plex_tv: unused.clone(),
            pwned_passwords: unused.clone(),
            soundiiz: unused.clone(),
            sonos_control: unused.clone(),
            sonos_login: unused,
        }
    }

    type MockCallLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

    #[derive(Clone, Default)]
    struct MockState {
        calls: MockCallLog,
        groups: Arc<HashMap<String, serde_json::Value>>,
        search_pages: Arc<HashMap<(String, u32), serde_json::Value>>,
    }

    async fn mock_rg(
        State(state): State<MockState>,
        Path(id): Path<String>,
    ) -> (StatusCode, String) {
        state
            .calls
            .lock()
            .unwrap()
            .push((format!("/ws/2/release-group/{id}"), None));
        match state.groups.get(&id) {
            Some(body) => (StatusCode::OK, body.to_string()),
            None => (StatusCode::NOT_FOUND, r#"{"error":"not found"}"#.to_owned()),
        }
    }

    async fn mock_release_search(State(state): State<MockState>, uri: Uri) -> (StatusCode, String) {
        let params: HashMap<String, String> =
            url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        let query = params.get("query").cloned().unwrap_or_default();
        let offset: u32 = params
            .get("offset")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        state.calls.lock().unwrap().push((
            "/ws/2/release".to_owned(),
            Some(format!("{query}@{offset}")),
        ));
        let rg = query
            .strip_prefix("rgid:")
            .unwrap_or(query.as_str())
            .to_owned();
        match state.search_pages.get(&(rg, offset)) {
            Some(body) => (StatusCode::OK, body.to_string()),
            None => (
                StatusCode::OK,
                json!({"count": 0, "offset": offset, "releases": []}).to_string(),
            ),
        }
    }

    fn release_json(
        id: &str,
        rg: &str,
        title: &str,
        status: &str,
        format: &str,
        country: &str,
        date: &str,
    ) -> serde_json::Value {
        json!({
            "id": id,
            "title": title,
            "status": status,
            "country": country,
            "date": date,
            "release-group": {"id": rg},
            "media": [{"position": 1, "format": format, "track-count": 11}]
        })
    }

    #[tokio::test]
    async fn select_edition_and_album_editions_share_page1_cache_and_sort_by_preferences() {
        const SMALL_RG: &str = "11111111-1111-4111-8111-111111111111";
        const LARGE_RG: &str = "22222222-2222-4222-8222-222222222222";
        const COLD_RG: &str = "33333333-3333-4333-8333-333333333333";

        const REL_BOOTLEG: &str = "aaaaaaaa-0000-4000-8000-000000000001";
        const REL_VINYL: &str = "aaaaaaaa-0000-4000-8000-000000000002";
        const REL_CASSETTE: &str = "aaaaaaaa-0000-4000-8000-000000000003";
        const REL_DIGITAL: &str = "aaaaaaaa-0000-4000-8000-000000000004";
        const REL_CD: &str = "aaaaaaaa-0000-4000-8000-000000000005";
        const REL_PAGE2: &str = "aaaaaaaa-0000-4000-8000-000000000099";

        let mut groups = HashMap::new();
        let mut search_pages = HashMap::new();

        // Small group (< 25 releases): Lucene order puts Bootleg/Vinyl/Cassette before Official US Digital/CD.
        let small_items = vec![
            release_json(
                REL_BOOTLEG,
                SMALL_RG,
                "Rumours",
                "Bootleg",
                "CD",
                "JP",
                "1980",
            ),
            release_json(
                REL_VINYL,
                SMALL_RG,
                "Rumours",
                "Official",
                "12\" Vinyl",
                "GB",
                "1977",
            ),
            release_json(
                REL_CASSETTE,
                SMALL_RG,
                "Rumours",
                "Official",
                "Cassette",
                "JP",
                "1977",
            ),
            release_json(
                REL_DIGITAL,
                SMALL_RG,
                "Rumours",
                "Official",
                "Digital Media",
                "US",
                "2004",
            ),
            release_json(REL_CD, SMALL_RG, "Rumours", "Official", "CD", "US", "1987"),
        ];
        groups.insert(
            SMALL_RG.to_owned(),
            json!({"id": SMALL_RG, "title": "Rumours", "primary-type": "Album", "releases": small_items}),
        );
        search_pages.insert(
            (SMALL_RG.to_owned(), 0),
            json!({"count": 5, "offset": 0, "releases": small_items}),
        );

        // Large group (>= 25 releases): the 25 group-lookup releases are all JP Cassettes;
        // page 0 of search has Official US Digital, and total = 120 with a page 1 release.
        let twenty_five_cassettes: Vec<_> = (0..25)
            .map(|i| {
                release_json(
                    &format!("bbbbbbbb-0000-4000-8000-0000000000{i:02}"),
                    LARGE_RG,
                    "Rumours",
                    "Official",
                    "Cassette",
                    "JP",
                    "1985",
                )
            })
            .collect();
        groups.insert(
            LARGE_RG.to_owned(),
            json!({"id": LARGE_RG, "title": "Rumours", "primary-type": "Album", "releases": twenty_five_cassettes}),
        );
        let mut large_page0 = twenty_five_cassettes.clone();
        large_page0.push(release_json(
            REL_DIGITAL,
            LARGE_RG,
            "Rumours",
            "Official",
            "Digital Media",
            "US",
            "2004",
        ));
        search_pages.insert(
            (LARGE_RG.to_owned(), 0),
            json!({"count": 120, "offset": 0, "releases": large_page0}),
        );
        search_pages.insert(
            (LARGE_RG.to_owned(), 100),
            json!({
                "count": 120,
                "offset": 100,
                "releases": [release_json(REL_PAGE2, LARGE_RG, "Rumours", "Official", "12\" Vinyl", "DE", "1977")]
            }),
        );

        // Cold large group (>= 25 releases) where album_editions_at runs FIRST.
        let cold_cassettes: Vec<_> = (0..25)
            .map(|i| {
                release_json(
                    &format!("cccccccc-0000-4000-8000-0000000000{i:02}"),
                    COLD_RG,
                    "Rumours",
                    "Official",
                    "Cassette",
                    "JP",
                    "1985",
                )
            })
            .collect();
        groups.insert(
            COLD_RG.to_owned(),
            json!({"id": COLD_RG, "title": "Rumours", "primary-type": "Album", "releases": cold_cassettes}),
        );
        let mut cold_page0 = cold_cassettes;
        cold_page0.push(release_json(
            REL_CD, COLD_RG, "Rumours", "Official", "CD", "US", "1987",
        ));
        search_pages.insert(
            (COLD_RG.to_owned(), 0),
            json!({"count": 26, "offset": 0, "releases": cold_page0}),
        );

        let state = MockState {
            calls: Arc::new(Mutex::new(Vec::new())),
            groups: Arc::new(groups),
            search_pages: Arc::new(search_pages),
        };
        let app = Router::new()
            .route("/ws/2/release-group/{id}", get(mock_rg))
            .route("/ws/2/release", get(mock_release_search))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let db = Db::scratch("album-editions-test").unwrap();
        let data_dir = db.path().parent().unwrap().to_path_buf();
        let clock = Arc::new(SystemClock);
        let crypto = Arc::new(Crypto::from_key_bytes(&[3u8; 32]).unwrap());
        let settings_store = Arc::new(
            ConfigStore::scratch(
                &data_dir.join("settings"),
                Crypto::from_key_bytes(&[3u8; 32]).unwrap(),
            )
            .unwrap(),
        );
        let platform = Platform::new(PlatformParts {
            config: AppConfig::with_root(0, &data_dir),
            db: db.clone(),
            settings: settings_store,
            crypto: crypto.clone(),
            http: HttpClientFactory::new().unwrap(),
            ids: Arc::new(UuidGenerator),
            supervisor: Supervisor::new(clock.clone(), Default::default()),
        });
        let base = format!("http://{addr}");
        let cache = CacheDb::open(&data_dir.join("cache"), db.path()).await;
        let providers = Arc::new(Providers::build(&platform, test_endpoints(&base), cache));
        let settings = Arc::new(TestSettings {
            api_url: format!("{base}/ws/2"),
        });
        let listening = ListeningStore::new(db.clone(), crypto, clock.clone());
        let queue = JobQueue::new(db.clone(), clock.clone());
        let catalog = Catalog::new(
            Upstream::new(providers, settings, listening),
            LocalCatalog::new(db.clone()),
            PageSources {
                follows: Arc::new(NoFollows),
                purchase_links: Arc::new(NoPurchaseLinks),
                details: Arc::new(NoDetails),
                cover_warm: CoverWarm::new(db.clone(), queue),
                facts: KeptFacts::new(db.clone(), clock),
            },
        );

        let search_calls = |rg: &str, offset: u32| -> usize {
            let needle = format!("rgid:{rg}@{offset}");
            state
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(path, q)| {
                    path == "/ws/2/release" && q.as_deref() == Some(needle.as_str())
                })
                .count()
        };

        // 1. Small group (< 25 releases): request_edition makes 0 search calls.
        let small_pick = catalog
            .request_edition(SMALL_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert_eq!(
            search_calls(SMALL_RG, 0),
            0,
            "<25 group must not fetch page 1"
        );
        assert!(
            matches!(small_pick.as_deref(), Some(REL_DIGITAL | REL_CD)),
            "expected Official Digital/CD, got {small_pick:?}"
        );

        // 2. album_editions_at sorts Lucene-order results with Official Digital/CD first, Bootleg last.
        let small_editions = catalog
            .album_editions_at(SMALL_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        let ids: Vec<&str> = small_editions
            .items
            .iter()
            .map(|e| e.release_mbid.as_str())
            .collect();
        assert!(
            matches!(ids[0], REL_DIGITAL | REL_CD) && matches!(ids[1], REL_DIGITAL | REL_CD),
            "Official Digital/CD must sort before Vinyl/Cassette/Bootleg: {ids:?}"
        );
        assert_eq!(
            *ids.last().unwrap(),
            REL_BOOTLEG,
            "Bootleg must sort last: {ids:?}"
        );

        // 3. Large group (>= 25 releases): request_edition fetches page 0 once and finds Official US Digital.
        let large_pick = catalog
            .request_edition(LARGE_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert_eq!(
            large_pick.as_deref(),
            Some(REL_DIGITAL),
            ">=25 group must fall back to page-1 search and pick Official US Digital"
        );
        assert_eq!(search_calls(LARGE_RG, 0), 1, "page 0 fetched once");
        assert_eq!(
            search_calls(LARGE_RG, 100),
            0,
            "page 1 not fetched by select_edition"
        );

        // 4. every_edition / album_editions_at reuses rg_editions_p1 (0 duplicate page-0 calls)
        //    and fetches page 1 without truncating.
        let large_editions = catalog
            .album_editions_at(LARGE_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert_eq!(
            search_calls(LARGE_RG, 0),
            1,
            "every_edition must reuse cached rg_editions_p1 without re-fetching page 0"
        );
        assert_eq!(
            search_calls(LARGE_RG, 100),
            1,
            "every_edition must fetch page 1 when total > 100"
        );
        assert!(
            large_editions
                .items
                .iter()
                .any(|e| e.release_mbid == REL_PAGE2),
            "page 1 release must not be truncated"
        );
        assert_eq!(
            large_editions.items[0].release_mbid, REL_DIGITAL,
            "Official US Digital must sort first"
        );

        // 5. Cold album_editions_at on >=25 group calls every_edition before select_edition: only 1 page-0 call.
        let cold_editions = catalog
            .album_editions_at(COLD_RG, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert_eq!(
            search_calls(COLD_RG, 0),
            1,
            "album_editions_at on cold cache must make only 1 page-0 call total"
        );
        assert_eq!(cold_editions.selected_release_mbid.as_deref(), Some(REL_CD));

        server.abort();
    }

    #[tokio::test]
    async fn album_plugin_details_short_circuits_with_zero_plugins() {
        const RG: &str = "44444444-4444-4444-8444-444444444444";

        let state = MockState::default();
        let app = Router::new()
            .route("/ws/2/release-group/{id}", get(mock_rg))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let db = Db::scratch("album-plugin-details-zero").unwrap();
        let data_dir = db.path().parent().unwrap().to_path_buf();
        let clock = Arc::new(SystemClock);
        let crypto = Arc::new(Crypto::from_key_bytes(&[7u8; 32]).unwrap());
        let settings_store = Arc::new(
            ConfigStore::scratch(
                &data_dir.join("settings"),
                Crypto::from_key_bytes(&[7u8; 32]).unwrap(),
            )
            .unwrap(),
        );
        let platform = Platform::new(PlatformParts {
            config: AppConfig::with_root(0, &data_dir),
            db: db.clone(),
            settings: settings_store,
            crypto: crypto.clone(),
            http: HttpClientFactory::new().unwrap(),
            ids: Arc::new(UuidGenerator),
            supervisor: Supervisor::new(clock.clone(), Default::default()),
        });
        let base = format!("http://{addr}");
        let cache = CacheDb::open(&data_dir.join("cache"), db.path()).await;
        let providers = Arc::new(Providers::build(&platform, test_endpoints(&base), cache));
        let settings = Arc::new(TestSettings {
            api_url: format!("{base}/ws/2"),
        });
        let listening = ListeningStore::new(db.clone(), crypto, clock.clone());
        let queue = JobQueue::new(db.clone(), clock.clone());
        let catalog = Catalog::new(
            Upstream::new(providers, settings, listening),
            LocalCatalog::new(db.clone()),
            PageSources {
                follows: Arc::new(NoFollows),
                purchase_links: Arc::new(NoPurchaseLinks),
                details: Arc::new(NoDetails),
                cover_warm: CoverWarm::new(db.clone(), queue),
                facts: KeptFacts::new(db.clone(), clock),
            },
        );

        let details = catalog.album_plugin_details(RG).await.unwrap();
        assert_eq!(details, crate::metadata::models::PluginDetails::default());
        assert!(
            state.calls.lock().unwrap().is_empty(),
            "album_plugin_details must make 0 MusicBrainz calls when no metadata plugins are installed"
        );
        server.abort();
    }

    #[tokio::test]
    async fn stored_incomplete_artist_rgs_is_not_walking() {
        use droppedneedle_providers::musicbrainz::cache::{
            CachedArtistReleaseGroups, CachedReleaseGroupItem, artist_release_groups_key,
        };
        use droppedneedle_providers::{Fetched, Policy};

        const ARTIST: &str = "55555555-5555-4555-8555-555555555555";
        const RG: &str = "66666666-6666-4666-8666-666666666666";

        let db = Db::scratch("stored-incomplete-artist-rgs").unwrap();
        let data_dir = db.path().parent().unwrap().to_path_buf();
        let clock = Arc::new(SystemClock);
        let crypto = Arc::new(Crypto::from_key_bytes(&[8u8; 32]).unwrap());
        let settings_store = Arc::new(
            ConfigStore::scratch(
                &data_dir.join("settings"),
                Crypto::from_key_bytes(&[8u8; 32]).unwrap(),
            )
            .unwrap(),
        );
        let platform = Platform::new(PlatformParts {
            config: AppConfig::with_root(0, &data_dir),
            db: db.clone(),
            settings: settings_store,
            crypto: crypto.clone(),
            http: HttpClientFactory::new().unwrap(),
            ids: Arc::new(UuidGenerator),
            supervisor: Supervisor::new(clock.clone(), Default::default()),
        });
        let base = "http://127.0.0.1:9";
        let cache = CacheDb::open(&data_dir.join("cache"), db.path()).await;
        let providers = Arc::new(Providers::build(&platform, test_endpoints(base), cache));
        let settings = Arc::new(TestSettings {
            api_url: format!("{base}/ws/2"),
        });
        let listening = ListeningStore::new(db.clone(), crypto, clock.clone());
        let queue = JobQueue::new(db.clone(), clock.clone());
        let catalog = Catalog::new(
            Upstream::new(providers.clone(), settings, listening),
            LocalCatalog::new(db.clone()),
            PageSources {
                follows: Arc::new(NoFollows),
                purchase_links: Arc::new(NoPurchaseLinks),
                details: Arc::new(NoDetails),
                cover_warm: CoverWarm::new(db.clone(), queue),
                facts: KeptFacts::new(db.clone(), clock),
            },
        );
        let (_, ns) = catalog
            .upstream()
            .musicbrainz(RequestPriority::UserInitiated);
        let key = artist_release_groups_key(&ns, ARTIST);
        providers.cache.keep(
            &key,
            Policy::DISCOGRAPHY,
            &Fetched::Found(CachedArtistReleaseGroups {
                items: vec![CachedReleaseGroupItem {
                    id: RG.to_owned(),
                    title: Some("Cap Album".to_owned()),
                    primary_type: Some("Album".to_owned()),
                    secondary_types: Vec::new(),
                    first_release_date: Some("2005-01-01".to_owned()),
                    artist_name: Some("Cap Band".to_owned()),
                    credited_artist_mbids: vec![ARTIST.to_owned()],
                }],
                complete: false,
                total: 1_200,
                artist_name: Some("Cap Band".to_owned()),
                release_fallback_checked: false,
            }),
        );
        let _ = providers.cache.fresh(&key).await;

        let list = catalog
            .release_groups(ARTIST, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert!(
            !list.walking,
            "stored incomplete follow_poll row must have walking == false"
        );
        assert!(!list.complete);
        assert_eq!(list.items.len(), 1);

        let complete = catalog
            .complete_release_groups(ARTIST, RequestPriority::UserInitiated)
            .await
            .unwrap();
        assert!(
            matches!(complete, Some(ref items) if items.len() == 1 && items[0].id == RG),
            "complete_release_groups must return Ok(Some(..)) for stored follow_poll row: {complete:?}"
        );
    }
}
