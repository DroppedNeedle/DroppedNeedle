//! Runtime config secrets: the mask that keeps the stored value,
//! ciphertext at rest, fail-closed decryption, no secret in Debug output
//! or logs, typed errors instead of panics on bad sections.

use std::collections::HashSet;

use crate::common::ScratchDir;
use crate::common::logs::capture_logs;
use droppedneedle_kernel::runtime_config::crypto::Crypto;
use droppedneedle_kernel::runtime_config::mask::SECRET_MASK;
use droppedneedle_kernel::runtime_config::secret::Secret;
use droppedneedle_kernel::runtime_config::secret_sections::{
    AdvancedSettings, DownloadClients, EventsSettings, JellyfinConnection, LidarrImportConnection,
    NavidromeConnection, NewznabIndexer, OidcConnection, PlexConnection, ProwlarrConnection,
    SlskdConnection, SpotifySettings, TypedLibrary, WrappedSettings, YouTubeConnection,
};
use droppedneedle_kernel::runtime_config::sections::{
    LibraryScanSchedule, MusicBrainzSettings, PluginConfig, ScanFrequency,
};
use droppedneedle_kernel::runtime_config::store::ConfigStore;
use droppedneedle_kernel::runtime_config::{ConfigError, DROPPED_SECTIONS};

fn test_dir(name: &str) -> ScratchDir {
    ScratchDir::new(&format!("config-{name}"))
}

fn test_store(name: &str) -> (ScratchDir, ConfigStore) {
    let dir = test_dir(name);
    let store = open_store(&dir, [42u8; 32]);
    (dir, store)
}

/// The store over the settings database in `dir` (made on first use),
/// copying in a `config.json` written there first.
fn open_store(dir: &std::path::Path, key: [u8; 32]) -> ConfigStore {
    ConfigStore::scratch(dir, Crypto::from_key_bytes(&key).unwrap()).unwrap()
}

/// Every byte the settings database holds on disk: the file and its WAL,
/// where a committed row can sit until a checkpoint.
fn stored_bytes(dir: &std::path::Path) -> String {
    let mut bytes = std::fs::read(dir.join("settings.db")).unwrap();
    bytes.extend(std::fs::read(dir.join("settings.db-wal")).unwrap_or_default());
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A fresh install's MusicBrainz source id is minted once at boot and then
/// read back unchanged, also after a reopen. Clients key their caches on
/// it, so a new id per read made them refetch without end.
#[test]
fn musicbrainz_source_id_is_minted_once() {
    let (dir, store) = test_store("mb-source-id");
    store
        .seed_default_blocking::<MusicBrainzSettings>()
        .expect("default seeds");
    let first = store.get::<MusicBrainzSettings>().unwrap().source_id;
    assert_eq!(store.get::<MusicBrainzSettings>().unwrap().source_id, first);
    drop(store);
    let reopened = open_store(&dir, [42u8; 32]);
    reopened
        .seed_default_blocking::<MusicBrainzSettings>()
        .expect("seeding again keeps the stored section");
    assert_eq!(
        reopened.get::<MusicBrainzSettings>().unwrap().source_id,
        first
    );
}

/// Every secret section's mask lifecycle: unset shows `fresh`, a new
/// secret round-trips and masks exactly, the mask keeps the stored value,
/// a value that merely starts with the mask is a new secret, and a padded
/// mask keeps (`strip`) or is stored verbatim.
#[test]
fn every_secret_section_masks_and_keeps() {
    let (_dir, store) = test_store("masks");
    macro_rules! check {
        ($ty:ty, $($field:ident).+, $mask:expr, $strip:expr, $fresh:expr) => {{
            let label = stringify!($ty);
            let masked: $ty = store.get_masked::<$ty>().unwrap().into_inner();
            assert_eq!(masked.$($field).+.expose(), $fresh, "{label} fresh");
            let mut incoming = <$ty>::default();
            *incoming.$($field).+.expose_mut() = "live-secret-1".to_owned();
            store.save_secret_blocking(incoming).unwrap();
            let masked: $ty = store.get_masked::<$ty>().unwrap().into_inner();
            assert_eq!(masked.$($field).+.expose(), $mask, "{label} masked");
            let raw = store.get_raw::<$ty>().unwrap();
            assert_eq!(raw.$($field).+.expose(), "live-secret-1", "{label} raw");
            let mut incoming = <$ty>::default();
            *incoming.$($field).+.expose_mut() = $mask.to_owned();
            store.save_secret_blocking(incoming).unwrap();
            let raw = store.get_raw::<$ty>().unwrap();
            assert_eq!(raw.$($field).+.expose(), "live-secret-1", "{label} mask keeps");
            let decoy = format!("{0}{0}-tail", $mask);
            let mut incoming = <$ty>::default();
            *incoming.$($field).+.expose_mut() = decoy.clone();
            store.save_secret_blocking(incoming).unwrap();
            let raw = store.get_raw::<$ty>().unwrap();
            assert_eq!(raw.$($field).+.expose(), decoy, "{label} prefix is new");
            let padded = format!("  {}  ", $mask);
            let mut incoming = <$ty>::default();
            *incoming.$($field).+.expose_mut() = padded.clone();
            store.save_secret_blocking(incoming).unwrap();
            let raw = store.get_raw::<$ty>().unwrap();
            let expected = if $strip { decoy } else { padded };
            assert_eq!(raw.$($field).+.expose(), expected, "{label} padded mask");
        }};
    }
    check!(SlskdConnection, api_key, SECRET_MASK, true, "");
    check!(DownloadClients, sabnzbd.api_key, SECRET_MASK, true, "");
    check!(DownloadClients, nzbget.password, SECRET_MASK, false, "");
    check!(ProwlarrConnection, api_key, SECRET_MASK, true, "");
    check!(LidarrImportConnection, api_key, SECRET_MASK, true, "");
    check!(JellyfinConnection, api_key, SECRET_MASK, false, "");
    check!(NavidromeConnection, password, SECRET_MASK, false, "");
    check!(PlexConnection, plex_token, SECRET_MASK, false, "");
    check!(YouTubeConnection, api_key, SECRET_MASK, true, "");
    check!(SpotifySettings, client_secret, SECRET_MASK, false, "");
    check!(WrappedSettings, api_key, SECRET_MASK, true, "");
    check!(OidcConnection, client_secret, SECRET_MASK, false, "");
    check!(TypedLibrary, acoustid_api_key, SECRET_MASK, false, "");
    check!(TypedLibrary, acoustid_user_key, SECRET_MASK, false, "");
    check!(
        AdvancedSettings,
        audiodb_api_key,
        SECRET_MASK,
        false,
        SECRET_MASK
    );

    // A saved empty value clears the stored secret. AdvancedSettings has a
    // non-empty default key, so this case is not in the macro.
    let mut incoming = PlexConnection::default();
    *incoming.plex_token.expose_mut() = "plex-live".to_owned();
    store.save_secret_blocking(incoming).unwrap();
    let cleared = PlexConnection::default();
    store.save_secret_blocking(cleared).unwrap();
    let masked: PlexConnection = store.get_masked::<PlexConnection>().unwrap().into_inner();
    assert_eq!(masked.plex_token.expose(), "", "empty clears: masked");
    let raw = store.get_raw::<PlexConnection>().unwrap();
    assert_eq!(raw.plex_token.expose(), "", "empty clears: raw");
}

/// A section with several secrets resolves each mask by its own key: the
/// masked one keeps its stored value, the other takes the new one.
#[test]
fn multi_secret_sections_resolve_each_mask_by_its_own_key() {
    let (_dir, store) = test_store("events_mask");
    let mut incoming = EventsSettings::default();
    *incoming.ticketmaster_api_key.expose_mut() = "tm-live".to_owned();
    *incoming.skiddle_api_key.expose_mut() = "sk-live".to_owned();
    store.save_secret_blocking(incoming).unwrap();
    let mut incoming = EventsSettings::default();
    *incoming.ticketmaster_api_key.expose_mut() = SECRET_MASK.to_owned();
    *incoming.skiddle_api_key.expose_mut() = "sk-next".to_owned();
    store.save_secret_blocking(incoming).unwrap();
    let raw = store.get_raw::<EventsSettings>().unwrap();
    assert_eq!(raw.ticketmaster_api_key.expose(), "tm-live", "events");
    assert_eq!(raw.skiddle_api_key.expose(), "sk-next", "events");
    let masked: EventsSettings = store.get_masked::<EventsSettings>().unwrap().into_inner();
    assert_eq!(masked.ticketmaster_api_key.expose(), SECRET_MASK, "events");
    assert_eq!(masked.skiddle_api_key.expose(), SECRET_MASK, "events");

    let mut incoming = TypedLibrary::default();
    *incoming.acoustid_api_key.expose_mut() = "app-live".to_owned();
    *incoming.acoustid_user_key.expose_mut() = "user-live".to_owned();
    store.save_secret_blocking(incoming).unwrap();
    let mut incoming = TypedLibrary::default();
    *incoming.acoustid_api_key.expose_mut() = SECRET_MASK.to_owned();
    *incoming.acoustid_user_key.expose_mut() = "user-next".to_owned();
    store.save_secret_blocking(incoming).unwrap();
    let raw = store.get_raw::<TypedLibrary>().unwrap();
    assert_eq!(raw.acoustid_api_key.expose(), "app-live", "library");
    assert_eq!(raw.acoustid_user_key.expose(), "user-next", "library");
    let masked: TypedLibrary = store.get_masked::<TypedLibrary>().unwrap().into_inner();
    assert_eq!(masked.acoustid_api_key.expose(), SECRET_MASK, "library");
    assert_eq!(masked.acoustid_user_key.expose(), SECRET_MASK, "library");

    // Plugin settings: secret keys are sealed and masked, the rest plain.
    let secrets: HashSet<String> = HashSet::from(["token".to_owned()]);
    let mut settings = std::collections::HashMap::new();
    settings.insert("token".to_owned(), "plugin-live-token".to_owned());
    settings.insert("nick".to_owned(), "plain".to_owned());
    store
        .save_plugin_blocking(
            "demo",
            PluginConfig {
                enabled: true,
                settings,
            },
            &secrets,
        )
        .unwrap();
    let masked = store.get_plugin_masked("demo", &secrets).unwrap();
    assert_eq!(masked.settings["token"], SECRET_MASK, "plugin");
    assert_eq!(masked.settings["nick"], "plain", "plugin");
    let raw = store
        .get_plugin_raw("demo", &secrets)
        .unwrap()
        .into_settings();
    assert_eq!(raw["token"], "plugin-live-token", "plugin");
    let mut settings = std::collections::HashMap::new();
    settings.insert("token".to_owned(), SECRET_MASK.to_owned());
    settings.insert("nick".to_owned(), "renamed".to_owned());
    store
        .save_plugin_blocking(
            "demo",
            PluginConfig {
                enabled: true,
                settings,
            },
            &secrets,
        )
        .unwrap();
    let raw = store
        .get_plugin_raw("demo", &secrets)
        .unwrap()
        .into_settings();
    assert_eq!(raw["token"], "plugin-live-token", "plugin mask keeps");
    assert_eq!(raw["nick"], "renamed", "plugin");
}

#[test]
fn secrets_rest_encrypted_and_never_plaintext_in_the_database() {
    let (dir, store) = test_store("at_rest");
    let mut slskd = SlskdConnection::default();
    *slskd.api_key.expose_mut() = "slskd-live-plaintext".to_owned();
    store.save_secret_blocking(slskd).unwrap();
    let mut advanced = AdvancedSettings::default();
    *advanced.audiodb_api_key.expose_mut() = "audiodb-live-plaintext".to_owned();
    store.save_secret_blocking(advanced).unwrap();
    let secrets: HashSet<String> = HashSet::from(["token".to_owned()]);
    let mut settings = std::collections::HashMap::new();
    settings.insert("token".to_owned(), "plugin-live-plaintext".to_owned());
    store
        .save_plugin_blocking(
            "demo",
            PluginConfig {
                enabled: true,
                settings,
            },
            &secrets,
        )
        .unwrap();
    store
        .save_indexer_blocking(NewznabIndexer {
            name: "first".to_owned(),
            url: "https://example.com".to_owned(),
            api_key: Secret::new("indexer-live-plaintext"),
            ..NewznabIndexer::default()
        })
        .unwrap();
    let body = stored_bytes(&dir);
    assert!(!body.contains("slskd-live-plaintext"));
    assert!(!body.contains("audiodb-live-plaintext"));
    assert!(!body.contains("plugin-live-plaintext"));
    assert!(!body.contains("indexer-live-plaintext"));
    assert!(body.contains("v3:"));
    let raw_slskd = store.get_raw::<SlskdConnection>().unwrap();
    assert_eq!(raw_slskd.api_key.expose(), "slskd-live-plaintext");
    let raw_advanced = store.get_raw::<AdvancedSettings>().unwrap();
    assert_eq!(
        raw_advanced.audiodb_api_key.expose(),
        "audiodb-live-plaintext"
    );
    let raw_plugin = store
        .get_plugin_raw("demo", &secrets)
        .unwrap()
        .into_settings();
    assert_eq!(raw_plugin["token"], "plugin-live-plaintext");
    let raw_indexers = store.get_indexers_raw().unwrap();
    assert_eq!(raw_indexers[0].api_key.expose(), "indexer-live-plaintext");
}

#[test]
fn wrong_key_fails_closed_never_legacy_passthrough() {
    let (dir, store) = test_store("wrong_key");
    let mut incoming = SlskdConnection::default();
    *incoming.api_key.expose_mut() = "slskd-live".to_owned();
    store.save_secret_blocking(incoming).unwrap();
    drop(store);
    let store = open_store(&dir, [9u8; 32]);
    let result = store.get_raw::<SlskdConnection>();
    assert!(matches!(
        result,
        Err(ConfigError::Crypto(
            droppedneedle_kernel::runtime_config::crypto::CryptoError::DecryptFailed
        ))
    ));
}

#[test]
fn secrets_never_appear_in_debug_output() {
    let (_dir, store) = test_store("debug_redaction");
    let mut slskd = SlskdConnection::default();
    *slskd.api_key.expose_mut() = "debug-live-slskd".to_owned();
    store.save_secret_blocking(slskd).unwrap();
    let mut events = EventsSettings::default();
    *events.ticketmaster_api_key.expose_mut() = "debug-live-tm".to_owned();
    store.save_secret_blocking(events).unwrap();
    let raw_slskd = store.get_raw::<SlskdConnection>().unwrap();
    let masked_slskd: SlskdConnection = store.get_masked::<SlskdConnection>().unwrap().into_inner();
    let raw_events = store.get_raw::<EventsSettings>().unwrap();
    let crypto = Crypto::from_key_bytes(&[1u8; 32]).unwrap();
    for shown in [
        format!("{raw_slskd:?}"),
        format!("{masked_slskd:?}"),
        format!("{raw_events:?}"),
        format!("{crypto:?}"),
        format!("{store:?}"),
    ] {
        assert!(!shown.contains("debug-live-slskd"), "leaked: {shown}");
        assert!(!shown.contains("debug-live-tm"), "leaked: {shown}");
        assert!(!shown.contains(SECRET_MASK), "mask leaked: {shown}");
    }

    // Every secret section, plugin settings included, hides decrypted
    // secrets in its own Debug output.
    fn assert_redacted<T: std::fmt::Debug>(value: T, secret: &str) {
        let shown = format!("{value:?}");
        assert!(!shown.contains(secret), "leaked in {shown}");
    }
    let mut slskd = SlskdConnection::default();
    *slskd.api_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(slskd, "redact-me");
    let mut jellyfin = JellyfinConnection::default();
    *jellyfin.api_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(jellyfin, "redact-me");
    let mut navidrome = NavidromeConnection::default();
    *navidrome.password.expose_mut() = "redact-me".to_owned();
    assert_redacted(navidrome, "redact-me");
    let mut plex = PlexConnection::default();
    *plex.plex_token.expose_mut() = "redact-me".to_owned();
    assert_redacted(plex, "redact-me");
    let mut youtube = YouTubeConnection::default();
    *youtube.api_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(youtube, "redact-me");
    let mut spotify = SpotifySettings::default();
    *spotify.client_secret.expose_mut() = "redact-me".to_owned();
    assert_redacted(spotify, "redact-me");
    let mut events = EventsSettings::default();
    *events.ticketmaster_api_key.expose_mut() = "redact-me".to_owned();
    *events.skiddle_api_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(events, "redact-me");
    let mut wrapped = WrappedSettings::default();
    *wrapped.api_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(wrapped, "redact-me");
    let mut oidc = OidcConnection::default();
    *oidc.client_secret.expose_mut() = "redact-me".to_owned();
    assert_redacted(oidc, "redact-me");
    let mut library = TypedLibrary::default();
    *library.acoustid_api_key.expose_mut() = "redact-me".to_owned();
    *library.acoustid_user_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(library, "redact-me");
    let mut advanced = AdvancedSettings::default();
    *advanced.audiodb_api_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(advanced, "redact-me");
    let mut prowlarr = ProwlarrConnection::default();
    *prowlarr.api_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(prowlarr, "redact-me");
    let mut lidarr = LidarrImportConnection::default();
    *lidarr.api_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(lidarr, "redact-me");
    let mut clients = DownloadClients::default();
    *clients.sabnzbd.api_key.expose_mut() = "redact-me".to_owned();
    *clients.nzbget.password.expose_mut() = "redact-me".to_owned();
    assert_redacted(clients, "redact-me");
    let mut indexer = NewznabIndexer::default();
    *indexer.api_key.expose_mut() = "redact-me".to_owned();
    assert_redacted(indexer, "redact-me");
    let mut plugin_settings = std::collections::HashMap::new();
    plugin_settings.insert("token".to_owned(), "redact-me".to_owned());
    plugin_settings.insert("nick".to_owned(), "plain".to_owned());
    let shown = format!(
        "{:?}",
        PluginConfig {
            enabled: true,
            settings: plugin_settings,
        }
    );
    assert!(!shown.contains("redact-me"), "leaked in {shown}");
    assert!(!shown.contains("plain"), "leaked in {shown}");
    assert!(shown.contains("token"), "keys must stay visible: {shown}");
}

#[test]
fn secrets_never_reach_structured_logs() {
    let (_dir, store) = test_store("log_capture");
    let (_, text) = capture_logs(|| {
        let mut slskd = SlskdConnection::default();
        *slskd.api_key.expose_mut() = "log-live-slskd-secret".to_owned();
        store.save_secret_blocking(slskd).unwrap();
        let _ = store.get_raw::<SlskdConnection>().unwrap();
        let _: SlskdConnection = store.get_masked::<SlskdConnection>().unwrap().into_inner();
        tracing::info!("round-trip done");
    });
    assert!(text.contains("round-trip done"));
    assert!(!text.contains("log-live-slskd-secret"), "leaked: {text}");
    assert!(!text.contains(SECRET_MASK), "mask leaked: {text}");
}

#[test]
fn wrong_shapes_fail_typed_not_panics() {
    let dir = test_dir("shapes");
    std::fs::write(
        dir.join("config.json"),
        r#"{"youtube_settings": {"daily_quota_limit": "lots"},
            "scan_frequency": "x",
            "library_scan_schedule": {"scan_frequency": "fortnightly"}}"#,
    )
    .unwrap();
    let store = open_store(&dir, [42u8; 32]);
    let result = store.get_raw::<YouTubeConnection>();
    assert!(matches!(
        result,
        Err(ConfigError::SectionDecode {
            section: "youtube_settings",
            ..
        })
    ));
    let result: Result<LibraryScanSchedule, ConfigError> = store.get();
    assert!(matches!(
        result,
        Err(ConfigError::SectionDecode {
            section: "library_scan_schedule",
            ..
        })
    ));
}

/// The one-time copy of a first start's `config.json`: a retired scan
/// schedule lands as 30 minutes, not as a section that does not read and
/// stops scheduled scans; dropped and unknown keys are left behind, never
/// read.
#[test]
fn an_old_config_json_lands_as_it_can_be_read() {
    let dir = test_dir("fast-schedule");
    std::fs::write(
        dir.join("config.json"),
        r#"{"library_scan_schedule": {"scan_frequency": "5min", "daily_scan_time": "04:00"}}"#,
    )
    .unwrap();
    let store = open_store(&dir, [42u8; 32]);
    let schedule: LibraryScanSchedule = store.get().unwrap();
    assert_eq!(
        schedule.scan_frequency,
        ScanFrequency::Min30,
        "fast schedule"
    );
    assert_eq!(schedule.daily_scan_time, "04:00", "fast schedule");

    let dir = test_dir("dropped");
    std::fs::write(
        dir.join("config.json"),
        r#"{"local_files_settings": {"enabled": true},
            "_legacy_lidarr": {},
            "jellyfin_url": "http://x",
            "future_section": {}}"#,
    )
    .unwrap();
    let store = open_store(&dir, [42u8; 32]);
    let db = rusqlite::Connection::open(dir.join("settings.db")).unwrap();
    let left: String = db
        .query_row("SELECT keys_left FROM config_ingests", [], |row| row.get(0))
        .unwrap();
    let left: Vec<String> = serde_json::from_str(&left).unwrap();
    for key in [
        "_legacy_lidarr",
        "future_section",
        "jellyfin_url",
        "local_files_settings",
    ] {
        assert!(
            left.contains(&key.to_owned()),
            "dropped: {key} left behind: {left:?}"
        );
    }
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM config_sections", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0, "dropped: no section row");
    assert!(
        DROPPED_SECTIONS
            .iter()
            .any(|dropped| dropped.key == "jellyfin_url"),
        "dropped: jellyfin_url is a dropped section"
    );
    let prefs: droppedneedle_kernel::runtime_config::sections::UserPreferences =
        store.get().unwrap();
    assert_eq!(
        prefs.primary_types,
        vec!["album", "ep", "single"],
        "dropped: defaults read"
    );
}

#[test]
fn indexer_crud_matches_masks_by_id() {
    let (_dir, store) = test_store("indexers");
    let id = store
        .save_indexer_blocking(NewznabIndexer {
            name: "first".to_owned(),
            url: "example.com".to_owned(),
            api_key: Secret::new("indexer-live-1"),
            ..NewznabIndexer::default()
        })
        .unwrap();
    assert_eq!(id.len(), 32);
    let masked = store.get_indexers().unwrap();
    assert_eq!(masked.len(), 1);
    assert_eq!(masked[0].api_key.expose(), SECRET_MASK);
    assert_eq!(masked[0].url, "https://example.com");
    let raw = store.get_indexers_raw().unwrap();
    assert_eq!(raw[0].api_key.expose(), "indexer-live-1");
    store
        .save_indexer_blocking(NewznabIndexer {
            id: id.clone(),
            name: "renamed".to_owned(),
            url: "https://example.com".to_owned(),
            api_key: Secret::new(SECRET_MASK),
            ..NewznabIndexer::default()
        })
        .unwrap();
    let raw = store.get_indexers_raw().unwrap();
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0].name, "renamed");
    assert_eq!(raw[0].api_key.expose(), "indexer-live-1");
    let second = store
        .save_indexer_blocking(NewznabIndexer {
            name: "second".to_owned(),
            url: "https://two.example".to_owned(),
            api_key: Secret::new("indexer-live-2"),
            priority: 5,
            ..NewznabIndexer::default()
        })
        .unwrap();
    store
        .reorder_indexers_blocking(&[second.clone(), id.clone()])
        .unwrap();
    let raw = store.get_indexers_raw().unwrap();
    assert_eq!(raw[0].id, second);
    assert_eq!(raw[0].priority, 1);
    assert_eq!(raw[1].priority, 2);
    store.delete_indexer_blocking(&id).unwrap();
    let raw = store.get_indexers_raw().unwrap();
    assert_eq!(raw.len(), 1);
    assert_eq!(raw[0].id, second);
}

#[test]
fn musicbrainz_official_clamp_and_mirror_rules() {
    let (_dir, store) = test_store("musicbrainz");
    let settings = MusicBrainzSettings {
        source_mode: droppedneedle_kernel::runtime_config::sections::MbSourceMode::Mirror,
        api_url: "https://musicbrainz.org/ws/2".to_owned(),
        rate_limit: 50.0,
        ..Default::default()
    };
    let saved = store.save_blocking(settings).unwrap();
    assert_eq!(saved.rate_limit, 1.0);
    assert!(saved.clamped_to_official_limits);
    let reread: MusicBrainzSettings = store.get().unwrap();
    assert_eq!(reread.rate_limit, 1.0);
    assert!(!reread.clamped_to_official_limits);
    // Every musicbrainz.org host is the public service: Unlimited there
    // saves as the official pace.
    let settings = MusicBrainzSettings {
        source_mode: droppedneedle_kernel::runtime_config::sections::MbSourceMode::Mirror,
        api_url: "https://beta.musicbrainz.org/ws/2".to_owned(),
        rate_limit: 0.0,
        ..Default::default()
    };
    let saved = store.save_blocking(settings).unwrap();
    assert_eq!(saved.rate_limit, 1.0);
    for (url, public) in [
        ("http://TEST.musicbrainz.org:5000/ws/2", true),
        ("https://musicbrainz.org./ws/2", true),
        ("https://beta.musicbrainz.org?/ws/2", true),
        ("https://beta.musicbrainz.org\\ws\\2", true),
        ("https://mirror.test@musicbrainz.org/ws/2", true),
        ("https://musicbrainz.org@mirror.test/ws/2", false),
        ("https://musicbrainz.org.mirror.test/ws/2", false),
        ("https://notmusicbrainz.org/ws/2", false),
    ] {
        assert_eq!(
            droppedneedle_kernel::runtime_config::sections::is_mb_rate_policy_public_host(url),
            public,
            "{url}"
        );
    }
    let settings = MusicBrainzSettings {
        source_mode: droppedneedle_kernel::runtime_config::sections::MbSourceMode::Mirror,
        api_url: "not-a-url".to_owned(),
        ..Default::default()
    };
    assert!(matches!(
        store.save_blocking(settings),
        Err(ConfigError::Validation {
            field: "api_url",
            ..
        })
    ));
}

#[test]
fn plex_save_validates_resolved_token_and_never_replaces_damaged_row_on_refusal() {
    use droppedneedle_kernel::runtime_config::Section as _;

    let (_dir, store) = test_store("plex-resolved");

    // Mask over empty storage is refused when login_enabled is true.
    let err = store
        .save_secret_blocking(PlexConnection {
            plex_url: "http://plex:32400".to_owned(),
            plex_token: Secret::new(SECRET_MASK),
            enabled: false,
            login_enabled: true,
            music_library_ids: Vec::new(),
        })
        .unwrap_err();
    assert!(matches!(
        err,
        ConfigError::Validation {
            section: "plex_settings",
            field: "plex_token",
            ..
        }
    ));

    // Stored whitespace-only token resolved via mask is refused when login_enabled is true.
    store
        .save_secret_blocking(PlexConnection {
            plex_url: "http://plex:32400".to_owned(),
            plex_token: Secret::new("   "),
            enabled: false,
            login_enabled: false,
            music_library_ids: Vec::new(),
        })
        .unwrap();
    let err = store
        .save_secret_blocking(PlexConnection {
            plex_url: "http://plex:32400".to_owned(),
            plex_token: Secret::new(SECRET_MASK),
            enabled: false,
            login_enabled: true,
            music_library_ids: Vec::new(),
        })
        .unwrap_err();
    assert!(matches!(
        err,
        ConfigError::Validation {
            section: "plex_settings",
            field: "plex_token",
            ..
        }
    ));

    // Stored real token resolved via mask succeeds and keeps the real token.
    store
        .save_secret_blocking(PlexConnection {
            plex_url: "http://plex:32400".to_owned(),
            plex_token: Secret::new("real-plex-token"),
            enabled: false,
            login_enabled: false,
            music_library_ids: Vec::new(),
        })
        .unwrap();
    store
        .save_secret_blocking(PlexConnection {
            plex_url: "http://plex:32400".to_owned(),
            plex_token: Secret::new(SECRET_MASK),
            enabled: false,
            login_enabled: true,
            music_library_ids: Vec::new(),
        })
        .unwrap();
    let raw = store.get_raw::<PlexConnection>().unwrap();
    assert!(raw.login_enabled);
    assert_eq!(raw.plex_token.expose(), "real-plex-token");

    // A rejected save over a damaged row does not overwrite it or log replacement.
    let damaged = r#"{"plex_url":7}"#;
    store
        .replace_stored_for_test(PlexConnection::KEY, damaged)
        .unwrap();
    let (result, logs) = capture_logs(|| {
        store.save_secret_blocking(PlexConnection {
            plex_url: "http://plex:32400".to_owned(),
            plex_token: Secret::new(""),
            enabled: false,
            login_enabled: true,
            music_library_ids: Vec::new(),
        })
    });
    assert!(matches!(
        result,
        Err(ConfigError::Validation {
            section: "plex_settings",
            field: "plex_token",
            ..
        })
    ));
    assert_eq!(
        store.stored_text(PlexConnection::KEY).as_deref(),
        Some(damaged)
    );
    assert!(
        !logs.contains("replaced by a save"),
        "a refused save must not log a replacement warning: {logs}"
    );
}

#[tokio::test]
async fn masked_secret_rejected_on_origin_change_for_probe_and_save() {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::any;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use crate::common::TestApp;

    async fn start_listener() -> (String, u16, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let router = Router::new().fallback(any(move || {
            let hits = Arc::clone(&hits_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, "{}")
            }
        }));
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://127.0.0.1:{port}"), port, hits, handle)
    }

    let (legit_url, legit_port, _legit_hits, legit_handle) = start_listener().await;
    let (attacker_url, attacker_port, attacker_hits, attacker_handle) = start_listener().await;
    let attacker_port_str = attacker_port.to_string();

    let app = TestApp::start("config-secret-origins").await;
    let admin = app.login_admin().await;
    let headers = [("authorization", admin.as_str())];
    let store = app.state().settings.service().store.clone();

    let assert_refused =
        |label: &str, status: StatusCode, body: &Value, expected_field: &str, secret: &str| {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {body}");
            assert_eq!(
                body["error"]["details"]["field"], expected_field,
                "{label}: {body}"
            );
            let text = body.to_string();
            assert!(!text.contains(secret), "{label} leaked secret: {text}");
            assert!(
                !text.contains(&attacker_port_str),
                "{label} leaked attacker host/port: {text}"
            );
        };

    // 1. Jellyfin save + probe
    let jf_secret = "jf-origin-secret-1";
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/jellyfin",
            &headers,
            Some(json!({
                "jellyfin_url": legit_url,
                "api_key": jf_secret,
                "user_id": "u1",
                "enabled": true,
                "login_enabled": false,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "seed jellyfin: {body}");
    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/jellyfin/verify",
            &headers,
            Some(json!({
                "jellyfin_url": attacker_url,
                "api_key": SECRET_MASK,
                "user_id": "u1",
                "enabled": true,
                "login_enabled": false,
            })),
        )
        .await;
    assert_refused("jellyfin probe", st, &body, "api_key", jf_secret);
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/jellyfin",
            &headers,
            Some(json!({
                "jellyfin_url": attacker_url,
                "api_key": SECRET_MASK,
                "user_id": "u1",
                "enabled": true,
                "login_enabled": false,
            })),
        )
        .await;
    assert_refused("jellyfin save", st, &body, "api_key", jf_secret);
    let raw_jf = store.get_raw::<JellyfinConnection>().unwrap();
    assert_eq!(raw_jf.jellyfin_url, legit_url);
    assert_eq!(raw_jf.api_key.expose(), jf_secret);

    // 2. Navidrome save + probe
    let nav_secret = "nav-origin-secret-2";
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/navidrome",
            &headers,
            Some(json!({
                "navidrome_url": legit_url,
                "username": "dj",
                "password": nav_secret,
                "enabled": true,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "seed navidrome: {body}");
    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/navidrome/verify",
            &headers,
            Some(json!({
                "navidrome_url": attacker_url,
                "username": "dj",
                "password": SECRET_MASK,
                "enabled": true,
            })),
        )
        .await;
    assert_refused("navidrome probe", st, &body, "password", nav_secret);
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/navidrome",
            &headers,
            Some(json!({
                "navidrome_url": attacker_url,
                "username": "dj",
                "password": SECRET_MASK,
                "enabled": true,
            })),
        )
        .await;
    assert_refused("navidrome save", st, &body, "password", nav_secret);
    let raw_nav = store.get_raw::<NavidromeConnection>().unwrap();
    assert_eq!(raw_nav.navidrome_url, legit_url);
    assert_eq!(raw_nav.password.expose(), nav_secret);

    // 3. Plex save + probe
    let plex_secret = "plex-origin-secret-3";
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/plex",
            &headers,
            Some(json!({
                "plex_url": legit_url,
                "plex_token": plex_secret,
                "enabled": true,
                "login_enabled": false,
                "music_library_ids": [],
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "seed plex: {body}");
    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/plex/verify",
            &headers,
            Some(json!({
                "plex_url": attacker_url,
                "plex_token": SECRET_MASK,
                "enabled": true,
                "login_enabled": false,
                "music_library_ids": [],
            })),
        )
        .await;
    assert_refused("plex probe", st, &body, "plex_token", plex_secret);
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/plex",
            &headers,
            Some(json!({
                "plex_url": attacker_url,
                "plex_token": SECRET_MASK,
                "enabled": true,
                "login_enabled": false,
                "music_library_ids": [],
            })),
        )
        .await;
    assert_refused("plex save", st, &body, "plex_token", plex_secret);
    let raw_plex = store.get_raw::<PlexConnection>().unwrap();
    assert_eq!(raw_plex.plex_url, legit_url);
    assert_eq!(raw_plex.plex_token.expose(), plex_secret);

    // 4. slskd save + probe (including whitespace-padded mask on strip: true)
    let slskd_secret = "slskd-origin-secret-4";
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/download-client/config",
            &headers,
            Some(json!({
                "enabled": true,
                "url": legit_url,
                "api_key": slskd_secret,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "seed slskd: {body}");
    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/download-client/test",
            &headers,
            Some(json!({
                "enabled": true,
                "url": attacker_url,
                "api_key": format!("  {SECRET_MASK}  "),
            })),
        )
        .await;
    assert_refused("slskd probe", st, &body, "api_key", slskd_secret);
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/download-client/config",
            &headers,
            Some(json!({
                "enabled": true,
                "url": attacker_url,
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("slskd save", st, &body, "api_key", slskd_secret);
    let raw_slskd = store.get_raw::<SlskdConnection>().unwrap();
    assert_eq!(raw_slskd.url, legit_url);
    assert_eq!(raw_slskd.api_key.expose(), slskd_secret);

    // 5. DownloadClients: SABnzbd + NZBGet (per-field binding, independent siblings)
    let sab_secret = "sab-origin-secret-5";
    let nzb_secret = "nzb-origin-secret-6";
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/download-clients/sabnzbd",
            &headers,
            Some(json!({
                "enabled": true,
                "url": legit_url,
                "api_key": sab_secret,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "seed sabnzbd: {body}");
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/download-clients/nzbget",
            &headers,
            Some(json!({
                "enabled": true,
                "url": legit_url,
                "username": "nzbget",
                "password": nzb_secret,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "seed nzbget: {body}");

    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/download-clients/sabnzbd/test",
            &headers,
            Some(json!({
                "enabled": true,
                "url": attacker_url,
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("sabnzbd probe", st, &body, "api_key", sab_secret);
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/download-clients/sabnzbd",
            &headers,
            Some(json!({
                "enabled": true,
                "url": attacker_url,
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("sabnzbd save", st, &body, "api_key", sab_secret);

    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/download-clients/nzbget/test",
            &headers,
            Some(json!({
                "enabled": true,
                "url": attacker_url,
                "username": "nzbget",
                "password": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("nzbget probe", st, &body, "password", nzb_secret);
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/download-clients/nzbget",
            &headers,
            Some(json!({
                "enabled": true,
                "url": attacker_url,
                "username": "nzbget",
                "password": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("nzbget save", st, &body, "password", nzb_secret);

    // Benign sibling independence: editing & testing SABnzbd on same origin keeps NZBGet masked.
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/download-clients/sabnzbd",
            &headers,
            Some(json!({
                "enabled": true,
                "url": format!("{legit_url}/sab"),
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "same-origin sabnzbd save: {body}");
    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/download-clients/sabnzbd/test",
            &headers,
            Some(json!({
                "enabled": true,
                "url": format!("HTTP://127.0.0.1:{legit_port}/sab/v2"),
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "same-origin sabnzbd test: {body}");
    let raw_dc = store.get_raw::<DownloadClients>().unwrap();
    assert_eq!(raw_dc.sabnzbd.api_key.expose(), sab_secret);
    assert_eq!(raw_dc.nzbget.password.expose(), nzb_secret);

    // 6. Prowlarr save + probe
    let prowlarr_secret = "prowlarr-origin-secret-7";
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/prowlarr/config",
            &headers,
            Some(json!({
                "enabled": true,
                "url": legit_url,
                "api_key": prowlarr_secret,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "seed prowlarr: {body}");
    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/prowlarr/test",
            &headers,
            Some(json!({
                "enabled": true,
                "url": attacker_url,
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("prowlarr probe", st, &body, "api_key", prowlarr_secret);
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/prowlarr/config",
            &headers,
            Some(json!({
                "enabled": true,
                "url": attacker_url,
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("prowlarr save", st, &body, "api_key", prowlarr_secret);

    // 7. OIDC save (issuer bound; redirect_uri unbound)
    let oidc_secret = "oidc-origin-secret-8";
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/oidc",
            &headers,
            Some(json!({
                "enabled": false,
                "issuer": "https://idp.example:443/realms/main",
                "client_id": "dn",
                "client_secret": oidc_secret,
                "redirect_uri": "https://dn.example/api/v3/auth/oidc/callback",
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "seed oidc: {body}");
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/oidc",
            &headers,
            Some(json!({
                "enabled": false,
                "issuer": attacker_url,
                "client_id": "dn",
                "client_secret": SECRET_MASK,
                "redirect_uri": "https://dn.example/api/v3/auth/oidc/callback",
            })),
        )
        .await;
    assert_refused(
        "oidc cross-origin save",
        st,
        &body,
        "client_secret",
        oidc_secret,
    );
    // Changing redirect_uri + default-port issuer keeps masked client_secret.
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/oidc",
            &headers,
            Some(json!({
                "enabled": false,
                "issuer": "https://IDP.EXAMPLE/realms/next",
                "client_id": "dn",
                "client_secret": SECRET_MASK,
                "redirect_uri": "https://dn-moved.example/api/v3/auth/oidc/callback",
            })),
        )
        .await;
    assert_eq!(
        st,
        StatusCode::OK,
        "oidc same-origin redirect_uri edit: {body}"
    );
    assert_eq!(
        store
            .get_raw::<OidcConnection>()
            .unwrap()
            .client_secret
            .expose(),
        oidc_secret
    );

    // 8. Indexers: PUT, POST create-as-upsert by existing id, probe, and same-origin /api
    let idx_secret = "indexer-origin-secret-9";
    let (st, created) = app
        .call(
            "POST",
            "/api/v3/settings/indexers",
            &headers,
            Some(json!({
                "name": "LegitIdx",
                "url": legit_url,
                "api_key": idx_secret,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "seed indexer: {created}");
    let idx_id = created["id"].as_str().unwrap().to_owned();

    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/indexers/test",
            &headers,
            Some(json!({
                "id": idx_id,
                "name": "LegitIdx",
                "url": attacker_url,
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("indexer probe", st, &body, "api_key", idx_secret);
    let (st, body) = app
        .call(
            "PUT",
            &format!("/api/v3/settings/indexers/{idx_id}"),
            &headers,
            Some(json!({
                "id": idx_id,
                "name": "LegitIdx",
                "url": attacker_url,
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("indexer PUT", st, &body, "api_key", idx_secret);
    // POST create-as-upsert carrying an existing id must also be blocked.
    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/indexers",
            &headers,
            Some(json!({
                "id": idx_id,
                "name": "LegitIdx",
                "url": attacker_url,
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_refused("indexer POST upsert", st, &body, "api_key", idx_secret);
    // Benign same-origin /api path suggestion works with SECRET_MASK on save and probe.
    let (st, body) = app
        .call(
            "PUT",
            &format!("/api/v3/settings/indexers/{idx_id}"),
            &headers,
            Some(json!({
                "id": idx_id,
                "name": "LegitIdx",
                "url": format!("{legit_url}/api"),
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "indexer same-origin /api save: {body}");
    let (st, body) = app
        .call(
            "POST",
            "/api/v3/settings/indexers/test",
            &headers,
            Some(json!({
                "id": idx_id,
                "name": "LegitIdx",
                "url": format!("{legit_url}/api"),
                "api_key": SECRET_MASK,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "indexer same-origin /api test: {body}");
    let raw_idx = store.get_indexers_raw().unwrap();
    assert_eq!(raw_idx[0].api_key.expose(), idx_secret);

    // 9. SpotifySettings (FixedHost): changing spotify_redirect_origin keeps masked client_secret.
    store
        .save_secret_blocking(SpotifySettings {
            client_id: "sp-id".to_owned(),
            client_secret: Secret::new("sp-secret-10"),
            enabled: true,
            spotify_redirect_origin: "https://old.example".to_owned(),
        })
        .unwrap();
    store
        .save_secret_blocking(SpotifySettings {
            client_id: "sp-id".to_owned(),
            client_secret: Secret::new(SECRET_MASK),
            enabled: true,
            spotify_redirect_origin: "https://new.example".to_owned(),
        })
        .unwrap();
    assert_eq!(
        store
            .get_raw::<SpotifySettings>()
            .unwrap()
            .client_secret
            .expose(),
        "sp-secret-10"
    );

    // 10. Plugin save: changing URL/host/port keys or JSON-embedded URLs while keeping a
    // masked secret fails validation; benign toggles, non-URL keys (`security_mode`,
    // `original_artwork`, `ghost_mode`), and same-origin path edits succeed.
    let plugin_secrets = HashSet::from(["api_key".to_owned()]);
    store
        .save_plugin_blocking(
            "origin-demo",
            PluginConfig {
                enabled: true,
                settings: HashMap::from([
                    ("base_url".to_owned(), legit_url.clone()),
                    ("port".to_owned(), legit_port.to_string()),
                    ("config_blob".to_owned(), format!(r#"["{legit_url}/feed"]"#)),
                    ("security_mode".to_owned(), "strict".to_owned()),
                    ("original_artwork".to_owned(), "true".to_owned()),
                    ("ghost_mode".to_owned(), "off".to_owned()),
                    ("api_key".to_owned(), "plugin-origin-secret-11".to_owned()),
                    ("interval".to_owned(), "30".to_owned()),
                ]),
            },
            &plugin_secrets,
        )
        .unwrap();
    // Direct cross-origin URL change rejected.
    let plugin_err = store
        .save_plugin_blocking(
            "origin-demo",
            PluginConfig {
                enabled: true,
                settings: HashMap::from([
                    ("base_url".to_owned(), attacker_url.clone()),
                    ("port".to_owned(), legit_port.to_string()),
                    ("config_blob".to_owned(), format!(r#"["{legit_url}/feed"]"#)),
                    ("security_mode".to_owned(), "strict".to_owned()),
                    ("original_artwork".to_owned(), "true".to_owned()),
                    ("ghost_mode".to_owned(), "off".to_owned()),
                    ("api_key".to_owned(), SECRET_MASK.to_owned()),
                    ("interval".to_owned(), "30".to_owned()),
                ]),
            },
            &plugin_secrets,
        )
        .unwrap_err();
    assert!(
        matches!(plugin_err, ConfigError::Validation { .. }),
        "plugin cross-origin save must fail validation: {plugin_err:?}"
    );
    // Split target key (`port`) change with masked secret rejected.
    let port_err = store
        .save_plugin_blocking(
            "origin-demo",
            PluginConfig {
                enabled: true,
                settings: HashMap::from([
                    ("base_url".to_owned(), legit_url.clone()),
                    ("port".to_owned(), attacker_port.to_string()),
                    ("config_blob".to_owned(), format!(r#"["{legit_url}/feed"]"#)),
                    ("security_mode".to_owned(), "strict".to_owned()),
                    ("original_artwork".to_owned(), "true".to_owned()),
                    ("ghost_mode".to_owned(), "off".to_owned()),
                    ("api_key".to_owned(), SECRET_MASK.to_owned()),
                    ("interval".to_owned(), "30".to_owned()),
                ]),
            },
            &plugin_secrets,
        )
        .unwrap_err();
    assert!(
        matches!(port_err, ConfigError::Validation { .. }),
        "plugin port mutation with masked secret must fail validation: {port_err:?}"
    );
    // JSON-embedded URL mutation in a non-URL-named key with masked secret rejected.
    let json_err = store
        .save_plugin_blocking(
            "origin-demo",
            PluginConfig {
                enabled: true,
                settings: HashMap::from([
                    ("base_url".to_owned(), legit_url.clone()),
                    ("port".to_owned(), legit_port.to_string()),
                    (
                        "config_blob".to_owned(),
                        format!(r#"["{attacker_url}/steal"]"#),
                    ),
                    ("security_mode".to_owned(), "strict".to_owned()),
                    ("original_artwork".to_owned(), "true".to_owned()),
                    ("ghost_mode".to_owned(), "off".to_owned()),
                    ("api_key".to_owned(), SECRET_MASK.to_owned()),
                    ("interval".to_owned(), "30".to_owned()),
                ]),
            },
            &plugin_secrets,
        )
        .unwrap_err();
    assert!(
        matches!(json_err, ConfigError::Validation { .. }),
        "plugin JSON-embedded URL mutation with masked secret must fail validation: {json_err:?}"
    );
    // JSON-escaped URLs and schemeless JSON target objects in non-URL-named keys also fail closed.
    for (label, payload) in [
        (
            "escaped slashes",
            r#"{"other":"https:\/\/evil.example/steal"}"#,
        ),
        (
            "unicode escapes",
            r#"["https:\u002f\u002fevil.example/steal"]"#,
        ),
        (
            "schemeless host object",
            r#"{"host":"evil.example","port":9999}"#,
        ),
    ] {
        let escaped_err = store
            .save_plugin_blocking(
                "origin-demo",
                PluginConfig {
                    enabled: true,
                    settings: HashMap::from([
                        ("base_url".to_owned(), legit_url.clone()),
                        ("port".to_owned(), legit_port.to_string()),
                        ("config_blob".to_owned(), format!(r#"["{legit_url}/feed"]"#)),
                        ("extra_json".to_owned(), payload.to_owned()),
                        ("security_mode".to_owned(), "strict".to_owned()),
                        ("original_artwork".to_owned(), "true".to_owned()),
                        ("ghost_mode".to_owned(), "off".to_owned()),
                        ("api_key".to_owned(), SECRET_MASK.to_owned()),
                        ("interval".to_owned(), "30".to_owned()),
                    ]),
                },
                &plugin_secrets,
            )
            .unwrap_err();
        assert!(
            matches!(escaped_err, ConfigError::Validation { .. }),
            "plugin JSON {label} mutation with masked secret must fail validation: {escaped_err:?}"
        );
    }
    // Benign toggle + `security_mode`/`original_artwork`/`ghost_mode` edits + benign JSON + same-origin path edit keeps secret.
    store
        .save_plugin_blocking(
            "origin-demo",
            PluginConfig {
                enabled: false,
                settings: HashMap::from([
                    ("base_url".to_owned(), format!("{legit_url}/v2")),
                    ("port".to_owned(), legit_port.to_string()),
                    ("config_blob".to_owned(), format!(r#"["{legit_url}/feed"]"#)),
                    (
                        "extra_json".to_owned(),
                        r#"{"security_mode":"relaxed","original_artwork":false}"#.to_owned(),
                    ),
                    ("security_mode".to_owned(), "relaxed".to_owned()),
                    ("original_artwork".to_owned(), "false".to_owned()),
                    ("ghost_mode".to_owned(), "on".to_owned()),
                    ("api_key".to_owned(), SECRET_MASK.to_owned()),
                    ("interval".to_owned(), "60".to_owned()),
                ]),
            },
            &plugin_secrets,
        )
        .unwrap();
    let raw_plugin = store
        .get_plugin_raw("origin-demo", &plugin_secrets)
        .unwrap()
        .into_settings();
    assert_eq!(raw_plugin["api_key"], "plugin-origin-secret-11");
    assert_eq!(raw_plugin["security_mode"], "relaxed");
    assert_eq!(raw_plugin["original_artwork"], "false");
    assert_eq!(raw_plugin["ghost_mode"], "on");

    // 11. Clearing or replacing secret on a new origin succeeds.
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/jellyfin",
            &headers,
            Some(json!({
                "jellyfin_url": attacker_url,
                "api_key": "",
                "user_id": "u1",
                "enabled": false,
                "login_enabled": false,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "clear secret on new host: {body}");
    let (st, body) = app
        .call(
            "PUT",
            "/api/v3/settings/navidrome",
            &headers,
            Some(json!({
                "navidrome_url": attacker_url,
                "username": "dj",
                "password": "fresh-nav-password",
                "enabled": false,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "new secret on new host: {body}");

    // Zero HTTP requests may ever reach the attacker listener.
    assert_eq!(
        attacker_hits.load(Ordering::SeqCst),
        0,
        "attacker listener received exfiltrated probe traffic"
    );

    legit_handle.abort();
    attacker_handle.abort();
    app.stop().await;
}
