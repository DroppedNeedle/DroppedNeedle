//! Exporter tests: the exporter refuses a v2 instance without its key
//! file, and otherwise carries exactly the migrated set (accounts, settings,
//! follows) into a sealed envelope.

use std::collections::HashMap;
use std::path::Path;

use droppedneedle_kernel::runtime_config::Secret;
use droppedneedle_tool::export::exporter::V2_COPY_PREFIX;
use droppedneedle_tool::export::{
    ExportError, ExportRequest, HashScheme, LeftBehind, LeftBehindKind, Opener, ParsedExport,
    SealError, export_v2, export_v2_to_file, fernet::FernetKey, parse_export, unseal,
};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

const PASSPHRASE: &str = "operator passphrase";
const INSTANCE_ID: &str = "9f2c4a1e-0000-4000-8000-0123456789ab";

/// Scratch v2 root, removed when the test ends.
fn scratch_dir(name: &str) -> crate::common::ScratchDir {
    let dir = crate::common::ScratchDir::new(name);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::create_dir_all(dir.join("cache")).unwrap();
    dir
}

fn request(v2_root: &Path) -> ExportRequest {
    ExportRequest {
        v2: droppedneedle_tool::export::v2dir::V2Dirs::under_root(v2_root),
        db_path: None,
        passphrase: Secret::new(PASSPHRASE),
        exported_at: Some("2026-09-28T12:00:00Z".to_owned()),
        v2_commit: Some("cf7278a1".to_owned()),
    }
}

/// A missing, empty, unparseable or wrong v2 key refuses the export, writes
/// no output and never mints a key file.
#[test]
fn a_bad_v2_key_refuses_with_no_output() {
    for (label, env, code) in [
        ("missing key file", None, "V2_KEY_NOT_FOUND"),
        (
            "key file without a key",
            Some("# no key here\nOTHER=1\n"),
            "V2_KEY_INVALID",
        ),
        (
            "unparseable key",
            Some("DATA_ENC_KEY=not-a-key\n"),
            "V2_KEY_INVALID",
        ),
    ] {
        let dir = scratch_dir("bad-key");
        if let Some(env) = env {
            std::fs::write(dir.join("config/.env"), env).unwrap();
        }
        std::fs::write(dir.join("config/config.json"), "{}").unwrap();
        let out = dir.join("export.json");

        let error = export_v2(&request(&dir), &dir.join("export.bundle.sqlite")).unwrap_err();
        assert_eq!(error.code(), code, "case: {label}");
        if env.is_none() {
            assert!(
                matches!(error, ExportError::V2KeyNotFound { .. }),
                "case: {label}"
            );
        }

        let error = export_v2_to_file(&request(&dir), &out).unwrap_err();
        assert_eq!(error.code(), code, "case: {label}");
        assert!(
            !out.exists(),
            "case: {label}: a refused export must not write a file"
        );
        if env.is_none() {
            let key_file = droppedneedle::bootstrap::data_dirs::key_file_path(&dir.join("config"));
            assert!(!key_file.exists(), "case: {label}: no key file is minted");
        }
    }

    // A token that fails its MAC means the v2 key is wrong: refuse instead
    // of exporting the ciphertext as the secret.
    let (dir, _key) = fixture_v2_root();
    let other = FernetKey::generate().unwrap();
    std::fs::write(
        dir.join("config/.env"),
        format!("DATA_ENC_KEY='{}'\n", other.to_base64()),
    )
    .unwrap();
    let out = dir.join("export.json");
    let error = export_v2_to_file(&request(&dir), &out).unwrap_err();
    assert_eq!(error.code(), "V2_KEY_MISMATCH", "case: wrong v2 key");
    assert!(!out.exists(), "case: wrong v2 key");
}

/// One Fernet-encrypted value plus one legacy-plaintext value, so the
/// fixture proves both v2 decrypt paths end up sealed.
fn fixture_config(key: &FernetKey) -> Value {
    json!({
        "instance_id": INSTANCE_ID,
        "jellyfin_url": "http://jellyfin.lan:8096",
        "contact_email": "ops@example.org",
        "port": 8688,
        "user_preferences": {"primary_types": ["Album"], "secondary_types": []},
        "download_client": {"enabled": true, "api_key": "legacy-plaintext-slskd"},
        "download_clients": {"sabnzbd": {"enabled": true, "api_key": key.encrypt("sab-key").unwrap()}},
        "indexers": [
            {"name": "first", "url": "https://one.example", "api_key": key.encrypt("one-key").unwrap()},
            {"name": "second", "url": "https://two.example", "api_key": key.encrypt("two-key").unwrap()}
        ],
        "prowlarr": {"enabled": false, "api_key": key.encrypt("prowlarr-key").unwrap()},
        "lastfm_settings": {
            "api_key": key.encrypt("lfm-key").unwrap(),
            "shared_secret": key.encrypt("lfm-secret").unwrap(),
            "session_key": "",
            "username": "dj",
            "enabled": true
        },
        "library_settings": {
            "library_roots": [{"id": "root-1", "path": "/music", "label": "Music", "policy": "automatic", "rules": []}],
            "staging_path": "/staging",
            "naming_template": "{artist}/{album}",
            "acoustid_api_key": key.encrypt("acoustid-key").unwrap(),
            "enabled": true
        },
        "advanced_settings": {
            "audiodb_enabled": true,
            "audiodb_api_key": "plaintext-audiodb-key",
            "http_timeout": 30,
            "artist_discovery_warm_interval": 60
        },
        "download_policy": {
            "quality_min": "mp3_320",
            "quality_max": "lossless",
            "quality_recipe_status": "non_convertible",
            "quality_recipe_error": "dropped codecs"
        },
        "musicbrainz_settings": {
            "source_mode": "official",
            "api_url": "https://musicbrainz.org/ws/2",
            "pending_brainzmash": {"x": 1},
            "source_quarantined": true,
            "quarantine_reason": "flapping",
            "clamped_to_official_limits": true
        },
        "_internal": {
            "plex_client_id": "client-1",
            "droppedneedle_device_id": "device-1",
            "brainzmash_consent_admin": true,
            "audiodb_sweep_cursor": "cursor"
        },
        "plugins": {
            "demo": {"enabled": true, "version": "1.0", "settings": {"token": "plugin-secret", "theme": "dark"}}
        },
        "library_sync_settings": {"sync_frequency": "daily"},
        "library_scan_dirty_scopes": {"scopes": ["a"]},
        "local_files_settings": {"x": 1},
        "home_settings": {"x": 1},
        "_legacy_lidarr": {"api_key": "must-not-survive"}
    })
}

fn fixture_db(path: &Path) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE auth_users (id TEXT PRIMARY KEY, display_name TEXT NOT NULL,
          email TEXT UNIQUE, avatar_url TEXT, role TEXT NOT NULL DEFAULT 'user',
          created_at TEXT NOT NULL, last_login_at TEXT, username TEXT,
          username_display TEXT);
         CREATE TABLE auth_providers (id TEXT PRIMARY KEY,
          user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
          provider TEXT NOT NULL, provider_uid TEXT NOT NULL, provider_data TEXT,
          created_at TEXT NOT NULL, UNIQUE (provider, provider_uid));
         CREATE TABLE connect_app_passwords (id TEXT PRIMARY KEY,
          user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
          name TEXT NOT NULL, secret_sha256 TEXT NOT NULL UNIQUE,
          secret_encrypted TEXT NOT NULL, created_at TEXT NOT NULL,
          last_used_at TEXT, last_client TEXT, revoked INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE auth_password_recovery_codes (user_id TEXT PRIMARY KEY
          REFERENCES auth_users(id) ON DELETE CASCADE, code_hash TEXT NOT NULL UNIQUE,
          created_at TEXT NOT NULL, expires_at TEXT NOT NULL);
         CREATE TABLE user_followed_artists (user_id TEXT NOT NULL
          REFERENCES auth_users(id) ON DELETE CASCADE, artist_mbid TEXT NOT NULL,
          artist_mbid_lower TEXT NOT NULL, artist_name TEXT NOT NULL,
          auto_download INTEGER NOT NULL DEFAULT 0, followed_at REAL NOT NULL,
          updated_at REAL NOT NULL, PRIMARY KEY (user_id, artist_mbid_lower));
         CREATE TABLE auto_download_approvals (user_id TEXT NOT NULL
          REFERENCES auth_users(id) ON DELETE CASCADE, artist_mbid TEXT NOT NULL,
          artist_mbid_lower TEXT NOT NULL, artist_name TEXT NOT NULL,
          state TEXT NOT NULL DEFAULT 'pending', requested_at REAL NOT NULL,
          reviewed_by_id TEXT, reviewed_by_name TEXT, reviewed_at REAL,
          batch_id TEXT, source TEXT, PRIMARY KEY (user_id, artist_mbid_lower));",
    )
    .unwrap();
    db.execute(
        "INSERT INTO auth_users (id, display_name, email, avatar_url, role,
          created_at, last_login_at, username, username_display)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            "user-1",
            "Ada",
            "ada@example.com",
            Option::<String>::None,
            "admin",
            "2026-01-01T00:00:00Z",
            "2026-09-01T00:00:00Z",
            "ada",
            "Ada",
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO auth_providers (id, user_id, provider, provider_uid,
          provider_data, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        params![
            "prov-1",
            "user-1",
            "local",
            "ada",
            r#"{"password_hash": "$2b$12$abcdefghijklmnopqrstuvwxyz0123456789ABCDEF"}"#,
            "2026-01-01T00:00:00Z",
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO auth_providers (id, user_id, provider, provider_uid,
          provider_data, created_at) VALUES (?, ?, ?, ?, ?, ?)",
        params![
            "prov-2",
            "user-1",
            "plex",
            "plex-uid-9",
            "gAAAAABopaque-blob",
            "2026-02-01T00:00:00Z",
        ],
    )
    .unwrap();
    let env = std::fs::read_to_string(path.parent().unwrap().parent().unwrap().join("config/.env"))
        .unwrap();
    let encoded = env
        .lines()
        .find_map(|line| line.strip_prefix("DATA_ENC_KEY="))
        .unwrap()
        .trim_matches('\'');
    let key = FernetKey::from_base64(encoded).unwrap();
    db.execute(
        "INSERT INTO connect_app_passwords (id, user_id, name, secret_sha256,
          secret_encrypted, created_at, last_used_at, last_client, revoked)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            "ap-1",
            "user-1",
            "phone",
            "sha-active",
            key.encrypt("app-secret-active").unwrap(),
            "2026-03-01T00:00:00Z",
            "2026-09-02T00:00:00Z",
            "Symfonium",
            0,
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO connect_app_passwords (id, user_id, name, secret_sha256,
          secret_encrypted, created_at, last_used_at, last_client, revoked)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            "ap-2",
            "user-1",
            "old-laptop",
            "sha-revoked",
            key.encrypt("app-secret-revoked").unwrap(),
            "2026-04-01T00:00:00Z",
            Option::<String>::None,
            Option::<String>::None,
            1,
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO auth_password_recovery_codes (user_id, code_hash,
          created_at, expires_at) VALUES (?, ?, ?, ?)",
        params![
            "user-1",
            "code-hash-1",
            "2026-05-01T00:00:00Z",
            "2026-05-02T00:00:00Z",
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO user_followed_artists (user_id, artist_mbid,
          artist_mbid_lower, artist_name, auto_download, followed_at,
          updated_at) VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![
            "user-1",
            "123E4567-E89B-12D3-A456-426614174000",
            "123e4567-e89b-12d3-a456-426614174000",
            "Example Artist",
            1,
            1_700_000_000.0f64,
            1_700_000_100.0f64,
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO auto_download_approvals (user_id, artist_mbid,
          artist_mbid_lower, artist_name, state, requested_at, reviewed_by_id,
          reviewed_by_name, reviewed_at, batch_id, source)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            "user-1",
            "123E4567-E89B-12D3-A456-426614174000",
            "123e4567-e89b-12d3-a456-426614174000",
            "Example Artist",
            "pending",
            1_700_000_200.0f64,
            Option::<String>::None,
            Option::<String>::None,
            Option::<f64>::None,
            Option::<String>::None,
            "lidarr",
        ],
    )
    .unwrap();
}

fn fixture_v2_root() -> (crate::common::ScratchDir, FernetKey) {
    let dir = scratch_dir("full");
    let key = FernetKey::generate().unwrap();
    std::fs::write(
        dir.join("config/.env"),
        format!("DATA_ENC_KEY='{}'\n", key.to_base64()),
    )
    .unwrap();
    std::fs::write(
        dir.join("config/config.json"),
        serde_json::to_string(&fixture_config(&key)).unwrap(),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("plugins/demo")).unwrap();
    std::fs::write(
        dir.join("plugins/demo/plugin.toml"),
        "[plugin]\nname = \"demo\"\nversion = \"1.0\"\napi_version = 1\n\
         entrypoint = \"demo:Demo\"\ncapabilities = [\"indexer\"]\n\
         [[settings]]\nkey = \"token\"\nlabel = \"Token\"\nsecret = true\n\
         [[settings]]\nkey = \"theme\"\nlabel = \"Theme\"\n\
         [[capability]]\nid = \"indexer\"\ntarget_source = \"usenet\"\n",
    )
    .unwrap();
    fixture_db(&dir.join("cache/library.db"));
    (dir, key)
}

fn sealed(value: &Value) -> &str {
    value.get("$sealed").unwrap().as_str().unwrap()
}

/// A full export, serialized and re-parsed the way the importer sees it.
fn exported() -> (String, droppedneedle_tool::export::ParsedExport) {
    let (dir, _key) = fixture_v2_root();
    let doc = export_v2(&request(&dir), &dir.join("export.bundle.sqlite")).unwrap();
    let text = doc.to_json_string().unwrap();
    let parsed = parse_export(&text).unwrap();
    assert!(parsed.warnings.is_empty());
    (text, parsed)
}

fn open(parsed: &droppedneedle_tool::export::ParsedExport, value: &Value) -> String {
    unseal(PASSPHRASE, &parsed.doc.secret_envelope, sealed(value)).unwrap()
}

/// One export of the full fixture carries exactly the migrated set: provenance,
/// accounts, sealed secrets, follows, filtered settings and a digest.
#[test]
fn one_export_carries_the_migrated_set() {
    let (text, parsed) = exported();

    // Provenance.
    assert_eq!(parsed.doc.instance_id, INSTANCE_ID);
    assert_eq!(parsed.doc.exported_at, "2026-09-28T12:00:00Z");
    assert_eq!(parsed.doc.v2_commit.as_deref(), Some("cf7278a1"));

    // Users, providers and the recovery code.
    let users = &parsed.doc.users;
    assert_eq!(users.len(), 1);
    let user = &users[0];
    assert_eq!(user.id, "user-1");
    assert_eq!(user.role, "admin");
    assert_eq!(user.username.as_deref(), Some("ada"));
    assert_eq!(user.providers.len(), 2);
    assert_eq!(user.providers[0].hash_scheme, HashScheme::Bcrypt);
    assert!(
        user.providers[0]
            .provider_data
            .as_deref()
            .unwrap()
            .contains("$2b$12$")
    );
    assert_eq!(user.providers[1].hash_scheme, HashScheme::Opaque);
    assert_eq!(
        user.providers[1].provider_data.as_deref(),
        Some("gAAAAABopaque-blob")
    );
    let recovery = user.recovery_code.as_ref().unwrap();
    assert_eq!(recovery.code_hash, "code-hash-1");
    assert!(!text.contains("prov-1"), "surrogate ids stay behind");

    // App passwords are sealed, revoked ones kept as revoked.
    let passwords = &parsed.doc.users[0].app_passwords;
    assert_eq!(passwords.len(), 2);
    assert!(!passwords[0].revoked);
    assert!(passwords[1].revoked, "revoked rows survive as revoked");
    let secrets: HashMap<&str, String> = passwords
        .iter()
        .map(|row| {
            (
                row.name.as_str(),
                unseal(PASSPHRASE, &parsed.doc.secret_envelope, &row.secret.sealed).unwrap(),
            )
        })
        .collect();
    assert_eq!(secrets["phone"], "app-secret-active");
    assert_eq!(secrets["old-laptop"], "app-secret-revoked");
    assert!(!text.contains("secret_sha256"), "hashes stay derived");

    // Follows and approvals.
    assert_eq!(parsed.doc.follows.len(), 1);
    assert_eq!(
        parsed.doc.follows[0].artist_mbid,
        "123E4567-E89B-12D3-A456-426614174000"
    );
    assert!(parsed.doc.follows[0].auto_download);
    assert_eq!(parsed.doc.approvals.len(), 1);
    assert_eq!(parsed.doc.approvals[0].source.as_deref(), Some("lidarr"));
    assert!(
        !text.contains("artist_mbid_lower"),
        "derived keys stay derived"
    );

    // Config secrets are sealed, Fernet and legacy plaintext alike.
    let settings = &parsed.doc.settings;
    assert_eq!(
        settings["user_preferences"]["primary_types"],
        json!(["Album"])
    );
    assert_eq!(
        open(&parsed, &settings["download_client"]["api_key"]),
        "legacy-plaintext-slskd"
    );
    assert_eq!(
        open(&parsed, &settings["download_clients"]["sabnzbd"]["api_key"]),
        "sab-key"
    );
    assert_eq!(
        open(&parsed, &settings["prowlarr"]["api_key"]),
        "prowlarr-key"
    );
    assert_eq!(
        open(&parsed, &settings["lastfm_settings"]["api_key"]),
        "lfm-key"
    );
    assert_eq!(
        open(&parsed, &settings["library_settings"]["acoustid_api_key"]),
        "acoustid-key"
    );
    assert_eq!(
        settings["library_settings"]["library_roots"][0]["id"],
        json!("root-1")
    );

    // Indexers keep their order.
    let indexers = settings["indexers"].as_array().unwrap();
    assert_eq!(indexers[0]["name"], json!("first"));
    assert_eq!(indexers[1]["name"], json!("second"));
    assert_eq!(open(&parsed, &indexers[0]["api_key"]), "one-key");
    assert_eq!(open(&parsed, &indexers[1]["api_key"]), "two-key");

    // Partial sections keep only what travels.
    let advanced = &settings["advanced_settings"];
    assert_eq!(
        open(&parsed, &advanced["audiodb_api_key"]),
        "plaintext-audiodb-key"
    );
    assert_eq!(advanced["http_timeout"], json!(30));
    assert!(
        advanced.get("artist_discovery_warm_interval").is_none(),
        "dropped tuning stays behind"
    );

    let policy = &settings["download_policy"];
    assert_eq!(policy["quality_min"], json!("mp3_320"));
    assert!(policy.get("quality_recipe_status").is_none());
    assert!(policy.get("quality_recipe_error").is_none());

    let brainz = &settings["musicbrainz_settings"];
    assert_eq!(brainz["source_mode"], json!("official"));
    assert!(brainz.get("pending_brainzmash").is_none());
    assert!(brainz.get("source_quarantined").is_none());

    let internal = settings["_internal"].as_object().unwrap();
    assert_eq!(internal.len(), 3);
    assert!(internal.contains_key("plex_client_id"));
    assert!(internal.contains_key("droppedneedle_device_id"));
    assert!(internal.contains_key("brainzmash_consent_admin"));

    let demo = &settings["plugins"]["demo"];
    assert_eq!(demo["enabled"], json!(true));
    assert_eq!(open(&parsed, &demo["settings"]["token"]), "plugin-secret");
    assert_eq!(demo["settings"]["theme"], json!("dark"));
    assert!(demo.get("version").is_none());

    // Vestigial sections are dropped.
    for dropped in [
        "library_sync_settings",
        "library_scan_dirty_scopes",
        "local_files_settings",
        "home_settings",
        "_legacy_lidarr",
    ] {
        assert!(
            settings.get(dropped).is_none(),
            "dropped section survives: {dropped}"
        );
    }
    assert!(
        !text.contains("must-not-survive"),
        "legacy plaintext never crosses"
    );

    // A top-level-only Jellyfin address lands in the section, and every
    // config key that does not travel is listed by name, its value kept out.
    assert_eq!(
        settings["jellyfin_settings"]["jellyfin_url"],
        "http://jellyfin.lan:8096"
    );
    let left = settings_left_behind(&parsed);
    for key in [
        "contact_email",
        "port",
        "_legacy_lidarr",
        "home_settings",
        "library_sync_settings",
        "advanced_settings.artist_discovery_warm_interval",
        "download_policy.quality_recipe_status",
        "musicbrainz_settings.source_quarantined",
        "_internal.audiodb_sweep_cursor",
    ] {
        assert!(left.contains(&key), "{key} is not listed: {left:?}");
    }
    for carried in [
        "jellyfin_url",
        "instance_id",
        "indexers",
        "user_preferences",
    ] {
        assert!(!left.contains(&carried), "{carried} is carried");
    }
    assert!(
        parsed
            .doc
            .notes
            .iter()
            .any(|note| note.starts_with("Set CONTACT_EMAIL=ops@example.org in your environment")),
        "{:?}",
        parsed.doc.notes
    );
    assert!(
        parsed
            .doc
            .notes
            .iter()
            .any(|note| note.contains("Jellyfin"))
    );

    // The digest authenticates every section.
    let opener = Opener::derive(PASSPHRASE, &parsed.doc.secret_envelope).unwrap();
    let mut root: Value = serde_json::from_str(&text).unwrap();
    opener.verify(&root).unwrap();
    root["users"][0]["display_name"] = json!("someone else");
    assert_eq!(opener.verify(&root), Err(SealError::DigestMismatch));
}

/// The fixture export with its v2 config changed first.
fn exported_with(change: impl FnOnce(&mut Value)) -> ParsedExport {
    let (dir, _key) = fixture_v2_root();
    let path = dir.join("config/config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    change(&mut config);
    std::fs::write(&path, config.to_string()).unwrap();
    let doc = export_v2(&request(&dir), &dir.join("export.bundle.sqlite")).unwrap();
    parse_export(&doc.to_json_string().unwrap()).unwrap()
}

fn settings_left_behind(parsed: &ParsedExport) -> Vec<&str> {
    parsed
        .doc
        .left_behind
        .iter()
        .filter(|item| item.kind == LeftBehindKind::Setting)
        .map(|item| item.table.as_str())
        .collect()
}

/// Addresses move only when someone chose them: v2 defaults make no section
/// and no note, an address with a password or no web scheme never lands, the
/// section's own address wins, and a contact v3 would refuse is not offered.
#[test]
fn addresses_move_only_when_someone_chose_them() {
    let case = "retired contact, address with a password";
    let parsed = exported_with(|config| {
        config["contact_email"] = json!("contact@musicseerr.com");
        config["jellyfin_url"] = json!("http://user:secret@jellyfin.lan:8096");
    });
    assert!(
        !parsed
            .doc
            .notes
            .iter()
            .any(|note| note.contains("CONTACT_EMAIL")),
        "case: {case}"
    );
    assert!(
        !serde_json::to_string(&parsed.doc.settings)
            .unwrap()
            .contains("secret@"),
        "case: {case}"
    );
    assert!(
        settings_left_behind(&parsed).contains(&"jellyfin_url"),
        "case: {case}"
    );

    let case = "address with no web scheme";
    let parsed = exported_with(|config| config["jellyfin_url"] = json!("ftp://jellyfin.lan"));
    assert!(
        parsed.doc.settings.get("jellyfin_settings").is_none(),
        "case: {case}"
    );

    let case = "the section's own address wins";
    let parsed = exported_with(|config| {
        config["jellyfin_settings"] = json!({"jellyfin_url": "http://section:8096"});
    });
    assert_eq!(
        parsed.doc.settings["jellyfin_settings"]["jellyfin_url"], "http://section:8096",
        "case: {case}"
    );
    assert!(
        settings_left_behind(&parsed).contains(&"jellyfin_url"),
        "case: {case}"
    );
    assert!(
        !parsed
            .doc
            .notes
            .iter()
            .any(|note| note.contains("Jellyfin")),
        "case: {case}"
    );

    let case = "an empty section address takes the top-level one";
    let parsed = exported_with(|config| {
        config["jellyfin_settings"] = json!({"jellyfin_url": "", "enabled": true});
    });
    assert_eq!(
        parsed.doc.settings["jellyfin_settings"]["jellyfin_url"], "http://jellyfin.lan:8096",
        "case: {case}"
    );
    assert_eq!(
        parsed.doc.settings["jellyfin_settings"]["enabled"], true,
        "case: {case}"
    );

    let case = "v2 defaults";
    let parsed = exported_with(|config| {
        config["jellyfin_url"] = json!("http://jellyfin:8096");
        config["contact_email"] = json!("contact@droppedneedle.com");
    });
    assert!(
        parsed.doc.settings.get("jellyfin_settings").is_none(),
        "case: {case}"
    );
    assert!(
        parsed.doc.notes.is_empty(),
        "case: {case}: {:?}",
        parsed.doc.notes
    );
    assert!(
        settings_left_behind(&parsed).contains(&"contact_email"),
        "case: {case}"
    );

    // v3 refuses to start on a CONTACT_EMAIL with a space, so the note never
    // tells anyone to set one.
    let case = "a contact v3 would refuse";
    let parsed = exported_with(|config| config["contact_email"] = json!("ops at example"));
    assert!(
        parsed.doc.notes.iter().any(|note| {
            note.starts_with("Set CONTACT_EMAIL in your environment") && note.contains("ops at")
        }),
        "case: {case}: {:?}",
        parsed.doc.notes
    );

    // An install with neither case writes what it wrote before: nothing is
    // added to its settings, notes or list, and a table entry has no `kind`.
    let case = "neither case";
    let section = json!({"jellyfin_url": "http://jellyfin.lan:8096"});
    let parsed = exported_with(|config| {
        *config = json!({
            "instance_id": INSTANCE_ID,
            "jellyfin_url": "http://jellyfin.lan:8096",
            "jellyfin_settings": section,
        });
    });
    assert_eq!(
        parsed.doc.settings["jellyfin_settings"], section,
        "case: {case}"
    );
    assert_eq!(parsed.doc.settings.len(), 1, "case: {case}");
    assert!(
        parsed.doc.notes.is_empty(),
        "case: {case}: {:?}",
        parsed.doc.notes
    );
    assert!(parsed.doc.left_behind.is_empty(), "case: {case}");
    let table = LeftBehind {
        table: "t".to_owned(),
        rows: 1,
        reason: "r".to_owned(),
        kind: LeftBehindKind::Table,
    };
    assert!(
        serde_json::to_value(table).unwrap().get("kind").is_none(),
        "case: {case}"
    );
}

#[test]
fn export_to_file_writes_a_parseable_envelope() {
    let (dir, _key) = fixture_v2_root();
    let out = dir.join("export.json");
    export_v2_to_file(&request(&dir), &out).unwrap();
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(parse_export(&text).unwrap().warnings.is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&out).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the export holds password hashes");
        let bundle = droppedneedle_tool::export::bundle_path_for(&out);
        let mode = std::fs::metadata(&bundle).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the bundle holds listening history");
    }
}

// The stopped v2 database opens immutable: a WAL database exports
// without the exporter creating its shared-memory file. Writes v2 left in
// its -wal file are read from a recovered copy, which changes none of v2's
// files and is gone afterwards. A -wal file that cannot be read refuses.
#[test]
fn export_reads_the_database_immutable() {
    let (dir, _key) = fixture_v2_root();
    let db = dir.join("cache/library.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    drop(conn);
    let shm = dir.join("cache/library.db-shm");
    assert!(!shm.exists());
    export_v2(&request(&dir), &dir.join("export.bundle.sqlite")).unwrap();
    assert!(!shm.exists(), "an immutable open touches no side files");

    crate::tooling_cli::users_in_wal(&db, &["Carol"]);
    let entries = |folder: &Path| -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let v2_files = || {
        ["library.db", "library.db-wal", "library.db-shm"]
            .map(|name| std::fs::read(dir.join("cache").join(name)).unwrap())
    };
    let (cache_before, files_before) = (entries(&dir.join("cache")), v2_files());
    let doc = export_v2(&request(&dir), &dir.join("recovered.bundle.sqlite")).unwrap();
    assert!(doc.users.iter().any(|user| user.display_name == "Carol"));
    assert!(
        v2_files() == files_before,
        "v2's files are left as they were"
    );
    assert_eq!(entries(&dir.join("cache")), cache_before);
    let copies = entries(&dir)
        .into_iter()
        .filter(|name| name.to_string_lossy().starts_with(V2_COPY_PREFIX))
        .count();
    assert_eq!(copies, 0, "the copy is removed");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let wal = dir.join("cache/library.db-wal");
        std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads it anyway, and then there is nothing to refuse.
        if std::fs::read(&wal).is_err() {
            let error = export_v2(&request(&dir), &dir.join("refused.bundle.sqlite")).unwrap_err();
            assert_eq!(error.code(), "V2_WAL_UNREADABLE");
        }
        std::fs::set_permissions(&wal, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// Upgrading a v2 database with dangling user references and an absent/empty
/// `-wal` must never mutate the preserved v2 rollback backup, and must
/// normalize legacy 0x1F Soulseek quarantine identities while deduplicating
/// normalized twins and leaving Usenet 0x1F identities intact.
#[tokio::test]
async fn orphan_cleanup_never_mutates_empty_wal_backup_and_normalizes_0x1f() {
    use droppedneedle::bootstrap::data_dirs::DataDirs;
    use droppedneedle_kernel::config::AppConfig;
    use droppedneedle_tool::tooling::upgrade;

    for (label, enable_wal) in [("no-wal", false), ("empty-wal", true)] {
        let scratch = crate::common::ScratchDir::new(&format!("v2-backup-immut-{label}"));
        let root = scratch.join("data");
        droppedneedle_tool::test_support::fixture::build_v2_fixture(&root)
            .expect("v2 fixture builds");

        // Ensure contact_email is configured so upgrade does not stop on callbacks/email.
        let config_path = root.join("config").join("config.json");
        let mut config: Value =
            serde_json::from_slice(&std::fs::read(&config_path).expect("config reads"))
                .expect("config parses");
        config["contact_email"] = "ops@example.org".into();
        std::fs::write(&config_path, config.to_string()).expect("config writes");

        let v2_db_path = root.join("cache").join("library.db");
        {
            let conn = Connection::open(&v2_db_path).expect("open v2 db");
            // Seed Soulseek 0x1F + '/' colliding twins and a Usenet 0x1F identity.
            conn.execute(
                "INSERT INTO download_quarantine (source, identity, release_group_mbid, reason, quarantined_at) \
                 VALUES ('soulseek', ?1, 'rg-twin', 'corrupt', 1700000000.0)",
                ["alice\u{1f}Music\\Album\\01.flac"],
            )
            .expect("insert 0x1f soulseek quarantine");
            conn.execute(
                "INSERT INTO download_quarantine (source, identity, release_group_mbid, reason, quarantined_at) \
                 VALUES ('soulseek', ?1, 'rg-twin', 'verify_failed', 1700000010.0)",
                ["alice/Music\\Album\\01.flac"],
            )
            .expect("insert slash soulseek quarantine twin");
            conn.execute(
                "INSERT INTO download_quarantine (source, identity, release_group_mbid, reason, quarantined_at) \
                 VALUES ('usenet', ?1, 'rg-usenet', 'corrupt', 1700000020.0)",
                ["Release Title\u{1f}450"],
            )
            .expect("insert usenet 0x1f quarantine");

            if enable_wal {
                let mode: String = conn
                    .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
                    .expect("wal mode");
                assert_eq!(mode, "wal");
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                    .expect("truncate wal");
            }
        }
        // For the empty-wal case, also leave an explicit 0-byte -wal file to exercise WalState::Empty.
        if enable_wal {
            std::fs::write(root.join("cache").join("library.db-wal"), []).expect("empty wal");
        }

        let original_bytes = std::fs::read(&v2_db_path).expect("read original v2 db");
        let dirs = DataDirs::from_config(&AppConfig::with_root(0, &root));
        let req = upgrade::UpgradeRequest {
            dirs: dirs.clone(),
            keep_backup: true,
            v2_commit: None,
            base_path: String::new(),
            callbacks_changed: false,
            fault: None,
        };
        let mut orphans_removed = 0;
        let _upgraded = upgrade::run(&req, &mut |step| {
            if let upgrade::Step::OrphansRemoved(count) = step {
                orphans_removed = count;
            }
        })
        .await
        .unwrap_or_else(|err| panic!("case {label}: upgrade failed: {err}"));
        assert!(
            orphans_removed > 0,
            "case {label}: fixture must trigger DANGLING_USER_REF repair"
        );

        let backup_bytes =
            std::fs::read(dirs.cache_backup().join("library.db")).expect("read v2 backup db");
        assert!(
            backup_bytes == original_bytes,
            "case {label}: v2 rollback backup must be byte-for-byte untouched after orphan repair"
        );

        // Verify v3 download_quarantine normalized Soulseek 0x1F -> '/', deduped twins,
        // and kept Usenet 0x1F untouched.
        let v3_conn = Connection::open(&dirs.db_path).expect("open v3 db");
        let mut stmt = v3_conn
            .prepare(
                "SELECT source, identity, release_group_mbid FROM download_quarantine \
                 WHERE release_group_mbid IN ('rg-twin', 'rg-usenet') \
                 ORDER BY release_group_mbid, identity",
            )
            .expect("prepare quarantine query");
        let rows: Vec<(String, String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query quarantine")
            .collect::<Result<_, _>>()
            .expect("collect quarantine");
        assert_eq!(
            rows,
            vec![
                (
                    "soulseek".to_owned(),
                    "alice/Music\\Album\\01.flac".to_owned(),
                    "rg-twin".to_owned(),
                ),
                (
                    "usenet".to_owned(),
                    "Release Title\u{1f}450".to_owned(),
                    "rg-usenet".to_owned(),
                ),
            ],
            "case {label}: Soulseek 0x1F must normalize and deduplicate while Usenet keeps 0x1F"
        );
    }
}
