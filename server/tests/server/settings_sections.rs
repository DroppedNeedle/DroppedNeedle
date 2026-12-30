//! Settings sections: the masked secret round trip over HTTP (read masked,
//! a re-saved mask keeps the secret, verify tests the stored secret), unit
//! scaling, revision checks, the BrainzMash ceremony, the live probes
//! against a loopback stub, and section switches saved for a section that
//! has since gone.

use crate::common::auth::{AuthRig, test_principal, with_test_principal};
use crate::common::{self, ScratchDir};

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{FIXED_ID, FixedIdGenerator};
use droppedneedle::settings::effects::{Effects, SaveEffects};
use droppedneedle::settings::models::{
    LibrarySettingsSaveRequest, SectionPage, SectionPrefUpdateItem, SectionPrefsUpdate,
};
use droppedneedle::settings::musicbrainz::BRAINZMASH_DISCLOSURE_VERSION;
use droppedneedle::settings::section_prefs::{self, Masters, SectionPrefs};
use droppedneedle::settings::services::SettingsService;
use droppedneedle::settings::verify::{
    JellyfinVerdict, LiveProbes, NewznabVerdict, PlexVerdict, ProbeVerdict, ProwlarrVerdict,
    UsenetClientVerdict, UsenetMountDiagnosis, VerifyProbes, VersionVerdict,
};
use droppedneedle::settings::wiring::SettingsSetup;
use droppedneedle_auth::federated::settings::InstallIds;
use droppedneedle_auth::users::roles::{Role, SessionKind};
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::runtime_config::effects::Effect;
use droppedneedle_kernel::runtime_config::mask::SECRET_MASK;
use droppedneedle_kernel::runtime_config::secret_sections::{JellyfinConnection, TypedLibrary};
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tower::ServiceExt as _;

/// Post-save fan-out recorder: which sections fired, in order.
#[derive(Default)]
struct RecorderEffects {
    calls: Mutex<Vec<Effect>>,
}

impl RecorderEffects {
    fn calls(&self) -> Vec<Effect> {
        self.calls.lock().expect("recorder reads").clone()
    }
}

impl SaveEffects for RecorderEffects {
    fn run(&self, effect: Effect) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.calls.lock().expect("recorder writes").push(effect);
        })
    }
}

/// Scratch service with a recording fan-out.
fn scratch_service() -> (SettingsService, Arc<RecorderEffects>, ScratchDir) {
    let dir = ScratchDir::new("settings-sections");
    let crypto = Crypto::from_key_bytes(&[7u8; 32]).expect("test crypto builds");
    let store = Arc::new(ConfigStore::scratch(&dir, crypto).expect("store opens"));
    let effects = Arc::new(RecorderEffects::default());
    let (settled, runner) = Effects::new(store.clone(), effects.clone());
    tokio::spawn(runner.run(droppedneedle_kernel::jobs::CancellationToken::new()));
    let ids = Arc::new(FixedIdGenerator::new(FIXED_ID));
    (
        SettingsService::new(store, settled, ids, Arc::new(FakeProbes::passing())),
        effects,
        dir,
    )
}

/// Scripted verify probes: canned verdicts plus a call log. HTTP
/// tests run against this, never the network.
struct FakeProbes {
    calls: Mutex<Vec<String>>,
    valid: bool,
}

impl FakeProbes {
    fn passing() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            valid: true,
        }
    }

    fn failing() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            valid: false,
        }
    }

    fn recorded(&self, name: &str, args: &[&str]) {
        let mut calls = self.calls.lock().expect("fake log writes");
        calls.push(format!("{name}({})", args.join(",")));
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("fake log reads").clone()
    }

    fn verdict(&self, name: &str) -> ProbeVerdict {
        if self.valid {
            ProbeVerdict::ok(format!("fake {name} ok"))
        } else {
            ProbeVerdict::failed(format!("fake {name} failed"))
        }
    }
}

impl VerifyProbes for FakeProbes {
    fn jellyfin<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, JellyfinVerdict> {
        Box::pin(async move {
            self.recorded("jellyfin", &[url, key]);
            let base = self.verdict("jellyfin");
            JellyfinVerdict {
                valid: base.valid,
                message: base.message,
                users: vec![("u1".to_owned(), "Ada".to_owned())],
            }
        })
    }

    fn navidrome<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a str,
    ) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            self.recorded("navidrome", &[url, username, password]);
            self.verdict("navidrome")
        })
    }

    fn plex<'a>(&'a self, url: &'a str, token: &'a str) -> BoxFuture<'a, PlexVerdict> {
        Box::pin(async move {
            self.recorded("plex", &[url, token]);
            let base = self.verdict("plex");
            PlexVerdict {
                valid: base.valid,
                message: base.message,
                libraries: vec![("1".to_owned(), "Music".to_owned())],
            }
        })
    }

    fn plex_libraries<'a>(
        &'a self,
        url: &'a str,
        token: &'a str,
    ) -> BoxFuture<'a, Result<Vec<(String, String)>, String>> {
        Box::pin(async move {
            self.recorded("plex_libraries", &[url, token]);
            Ok(vec![("1".to_owned(), "Music".to_owned())])
        })
    }

    fn lastfm<'a>(&'a self, key: &'a str, secret: &'a str) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            self.recorded("lastfm", &[key, secret]);
            self.verdict("lastfm")
        })
    }

    fn youtube<'a>(&'a self, key: &'a str) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            self.recorded("youtube", &[key]);
            self.verdict("youtube")
        })
    }

    fn events_source<'a>(
        &'a self,
        source: droppedneedle_kernel::runtime_config::secret_sections::EventSource,
        key: &'a str,
    ) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            self.recorded(source.as_str(), &[key]);
            self.verdict(source.as_str())
        })
    }

    fn slskd<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, VersionVerdict> {
        Box::pin(async move {
            self.recorded("slskd", &[url, key]);
            VersionVerdict {
                valid: self.valid,
                version: Some("9.9".to_owned()),
                message: "fake slskd".to_owned(),
            }
        })
    }

    fn sabnzbd<'a>(
        &'a self,
        url: &'a str,
        key: &'a str,
        downloads_mount: &'a str,
    ) -> BoxFuture<'a, UsenetClientVerdict> {
        Box::pin(async move {
            self.recorded("sabnzbd", &[url, key, downloads_mount]);
            UsenetClientVerdict {
                valid: self.valid,
                version: Some("9.9".to_owned()),
                message: "fake sabnzbd".to_owned(),
                categories: vec!["music".to_owned()],
                complete_dir: Some("/complete".to_owned()),
                diagnosis: Some(UsenetMountDiagnosis {
                    mount_has_files: true,
                    resolvable_downloads: 1,
                    sampled_downloads: 1,
                    mount_message: None,
                }),
            }
        })
    }

    fn nzbget<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a str,
        downloads_mount: &'a str,
    ) -> BoxFuture<'a, UsenetClientVerdict> {
        Box::pin(async move {
            self.recorded("nzbget", &[url, username, password, downloads_mount]);
            UsenetClientVerdict {
                valid: self.valid,
                version: Some("25.4".to_owned()),
                message: "fake nzbget".to_owned(),
                categories: vec!["music".to_owned()],
                complete_dir: Some("/dst".to_owned()),
                diagnosis: Some(UsenetMountDiagnosis {
                    mount_has_files: true,
                    resolvable_downloads: 1,
                    sampled_downloads: 1,
                    mount_message: None,
                }),
            }
        })
    }

    fn prowlarr<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, ProwlarrVerdict> {
        Box::pin(async move {
            self.recorded("prowlarr", &[url, key]);
            ProwlarrVerdict {
                valid: self.valid,
                version: Some("9.9".to_owned()),
                message: "fake prowlarr".to_owned(),
                indexer_count: Some(2),
            }
        })
    }

    fn newznab<'a>(&'a self, url: &'a str, key: &'a str) -> BoxFuture<'a, NewznabVerdict> {
        Box::pin(async move {
            self.recorded("newznab", &[url, key]);
            NewznabVerdict {
                valid: self.valid,
                version: Some("9.9".to_owned()),
                message: "fake newznab".to_owned(),
                supports_audio_search: true,
                category_count: 3,
                suggested_url: None,
            }
        })
    }

    fn musicbrainz<'a>(
        &'a self,
        source: &'a droppedneedle_providers::musicbrainz::MbSource,
    ) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            self.recorded("musicbrainz", &[source.base_url()]);
            self.verdict("musicbrainz")
        })
    }

    fn oidc<'a>(&'a self, issuer: &'a str) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            self.recorded("oidc", &[issuer]);
            self.verdict("oidc")
        })
    }

    fn lyrics<'a>(&'a self, base: Option<&'a str>) -> BoxFuture<'a, ProbeVerdict> {
        Box::pin(async move {
            self.recorded("lyrics", &[base.unwrap_or("default")]);
            self.verdict("lyrics")
        })
    }
}

// --- service round-trips -----------------------------------------------------

/// Section saves through the service: Advanced tunables save and mask the
/// AudioDB key, and the masked echo leaves the row as it was; library
/// settings check their revision (a stale token is a 409) and mask the
/// AcoustID key.
#[tokio::test]
async fn section_saves_mask_and_check_revisions() {
    use droppedneedle_kernel::runtime_config::secret_sections::AdvancedSettings;
    use droppedneedle_kernel::runtime_config::{Masked, Section as _};

    let (service, effects, _scratch) = scratch_service();
    let body: Masked<AdvancedSettings> = serde_json::from_value(json!({
        "request_history_retention_days": 90,
        "audiodb_enabled": false,
        "audiodb_api_key": "audiodb-secret",
    }))
    .expect("decodes");
    let echoed = service.save_masked(body).await.expect("saves");
    assert_eq!(echoed.request_history_retention_days, 90);
    assert_eq!(echoed.audiodb_api_key.expose(), SECRET_MASK);
    assert!(effects.calls().is_empty(), "a save clears no cache");

    let stored = service
        .store
        .get_raw::<AdvancedSettings>()
        .expect("raw reads");
    assert_eq!(stored.request_history_retention_days, 90);
    assert_eq!(stored.audiodb_api_key.expose(), "audiodb-secret");

    // The echo re-saves cleanly: the mask keeps the stored key, the row is
    // left as it was, and the save still runs the section's effects.
    let revision = service.store.revision(AdvancedSettings::KEY);
    service.save_masked(echoed).await.expect("resaves");
    assert_eq!(service.store.revision(AdvancedSettings::KEY), revision);
    assert!(effects.calls().is_empty());
    let stored = service
        .store
        .get_raw::<AdvancedSettings>()
        .expect("raw reads");
    assert_eq!(stored.audiodb_api_key.expose(), "audiodb-secret");

    assert!(!stored.audiodb_enabled);

    // A row saved while the old deck's tuning was still a setting reads,
    // the fields nothing reads any more left out.
    service
        .store
        .replace_stored_for_test(
            AdvancedSettings::KEY,
            r#"{"request_history_retention_days": 45,
                "discover_queue_lastfm_mbid_max_lookups": 9,
                "discover_blend_listening_services": false,
                "discover_queue_size": 9,
                "discover_queue_auto_generate": false, "discover_queue_warm_cycle_build": false,
                "discover_queue_seed_artists": 3,
                "discover_queue_wildcard_slots": 2, "discover_queue_similar_artists_limit": 15,
                "discover_queue_albums_per_similar": 5,
                "discover_picks_genre_affinity_weight": 0.7, "discover_picks_count": 12}"#,
        )
        .expect("an old row is stored");
    let stored = service
        .store
        .get_raw::<AdvancedSettings>()
        .expect("an old row reads");
    assert_eq!(stored.request_history_retention_days, 45);

    // Library settings: the advanced saves above recorded no effect, so the
    // library save's effects are all the recorder holds.
    let view = service.get_library().await.expect("reads default");
    assert!(!view.policy_revision.is_empty());

    // Requests decode the way a client body would.
    let request = |settings: Value, revision: &str| -> LibrarySettingsSaveRequest {
        serde_json::from_value(json!({
            "settings": settings,
            "expected_policy_revision": revision,
        }))
        .expect("request decodes")
    };

    // Stale token rejected before anything persists.
    let stale = request(json!({}), "wrong");
    let error = service
        .save_library(stale, false)
        .await
        .expect_err("stale fails");
    assert!(matches!(
        error,
        droppedneedle_kernel::runtime_config::settings_error::SettingsError::StaleRevision { .. }
    ));

    let saved = service
        .save_library(
            request(
                json!({
                    "acoustid_api_key": "acoustid-secret",
                    "acoustid_user_key": "acoustid-user-secret",
                }),
                &view.policy_revision,
            ),
            false,
        )
        .await
        .expect("saves");
    assert_eq!(saved.settings.acoustid_api_key.expose(), SECRET_MASK);
    assert_eq!(saved.settings.acoustid_user_key.expose(), SECRET_MASK);
    assert_eq!(
        effects.calls(),
        [Effect::RefreshLibraryRoots],
        "a save takes the roots in and clears no cache"
    );
    let stored = service.store.get_raw::<TypedLibrary>().expect("raw reads");
    assert_eq!(stored.acoustid_api_key.expose(), "acoustid-secret");
    assert_eq!(stored.acoustid_user_key.expose(), "acoustid-user-secret");

    // Re-saving with the application key masked keeps it while updating the user key.
    let updated = service
        .save_library(
            request(
                json!({
                    "acoustid_api_key": SECRET_MASK,
                    "acoustid_user_key": "acoustid-user-next",
                }),
                &saved.policy_revision,
            ),
            false,
        )
        .await
        .expect("re-saves with mask");
    assert_eq!(updated.settings.acoustid_api_key.expose(), SECRET_MASK);
    assert_eq!(updated.settings.acoustid_user_key.expose(), SECRET_MASK);
    let stored = service.store.get_raw::<TypedLibrary>().expect("raw reads");
    assert_eq!(stored.acoustid_api_key.expose(), "acoustid-secret");
    assert_eq!(stored.acoustid_user_key.expose(), "acoustid-user-next");
}

/// A switch saved for a Discover section that has since gone reads as no
/// section and never fails a read or a save: the page lists only today's
/// sections, the weekly set reads as on though the deck it replaces was
/// off, and a save of today's keys lands. A client still sending a key
/// that has gone learns its list drifted.
#[tokio::test]
async fn a_switch_for_a_section_that_has_gone_never_fails_a_save() {
    let rig = AuthRig::new("section-prefs-gone").await;
    let db = rig.platform.db.clone();
    let user = rig.seed_user("ada", Role::User).await;
    let id = user.id.clone();
    db.write(Lane::Foreground, "test.seed", move |tx| {
        tx.execute(
            "INSERT INTO app_section_prefs (user_id, page, section_key, enabled, updated_at) \
             VALUES (?1, 'discover', 'discover_queue', 0, 1), \
             (?1, 'discover', 'top_picks', 0, 1)",
            [&id],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("old switches stored");
    let prefs = SectionPrefs::new(
        db.clone(),
        rig.platform.clock.clone(),
        crate::common::bundles::queue_app_lists_at(&rig.platform),
    );
    let masters = Masters {
        listenbrainz: true,
        sound_analysis: false,
    };
    let switch = |key: &str, enabled| SectionPrefsUpdate {
        page: SectionPage::Discover,
        sections: vec![SectionPrefUpdateItem {
            key: key.to_owned(),
            enabled,
        }],
    };
    let weekly_set = |items: &[droppedneedle::settings::models::SectionPrefItem]| {
        items
            .iter()
            .find(|item| item.key == "weekly_set")
            .map(|item| (item.title.clone(), item.enabled))
    };

    let listed = section_prefs::page(&prefs, &user.id, SectionPage::Discover, masters)
        .await
        .expect("the page reads");
    let keys: Vec<&str> = listed.iter().map(|item| item.key.as_str()).collect();
    assert!(
        !keys.contains(&"discover_queue") && !keys.contains(&"top_picks"),
        "{keys:?}"
    );
    assert_eq!(weekly_set(&listed), Some(("This week".to_owned(), true)));

    let saved = section_prefs::save_page(&prefs, &user.id, &switch("weekly_set", false), masters)
        .await
        .expect("a save lands");
    assert_eq!(weekly_set(&saved), Some(("This week".to_owned(), false)));

    let stale =
        section_prefs::save_page(&prefs, &user.id, &switch("top_picks", false), masters).await;
    assert!(
        matches!(stale, Err(SettingsError::InvalidInput { .. })),
        "{stale:?}"
    );
}

/// Home is laid out by its page layout, so the section switches cover
/// Discover and the sidebar only, and a switch for Home is refused.
#[tokio::test]
async fn section_switches_leave_home_to_its_layout() {
    let rig = AuthRig::new("home-leaves-section-prefs").await;
    let ada = rig.seed_user("ada", Role::User).await;
    let prefs = SectionPrefs::new(
        rig.platform.db.clone(),
        rig.platform.clock.clone(),
        crate::common::bundles::queue_app_lists_at(&rig.platform),
    );
    let masters = Masters {
        listenbrainz: true,
        sound_analysis: false,
    };
    let sidebar = SectionPrefsUpdate {
        page: SectionPage::Sidebar,
        sections: vec![SectionPrefUpdateItem {
            key: "youtube".to_owned(),
            enabled: false,
        }],
    };
    section_prefs::save_page(&prefs, &ada.id, &sidebar, masters)
        .await
        .expect("a sidebar switch saves");

    let all = section_prefs::full_response(&prefs, &ada.id, masters)
        .await
        .expect("the switches read");
    let pages: Vec<&str> = all.pages.keys().map(String::as_str).collect();
    assert_eq!(pages, ["discover", "sidebar"]);
    let off: Vec<&str> = all.pages["sidebar"]
        .iter()
        .filter(|item| !item.enabled)
        .map(|item| item.key.as_str())
        .collect();
    assert_eq!(off, ["youtube"]);

    let home = serde_json::from_value::<SectionPrefsUpdate>(json!({
        "page": "home",
        "sections": [{ "key": "your_music_card", "enabled": false }]
    }));
    assert!(home.is_err(), "{home:?}");
}

/// By ear follows the sound analysis switch in the section settings: turned
/// off while analysis is off, and there to switch while it is on.
#[tokio::test]
async fn the_sound_bench_is_turned_off_while_sound_analysis_is() {
    let rig = AuthRig::new("section-prefs-sound").await;
    let db = rig.platform.db.clone();
    let user = rig.seed_user("ada", Role::User).await;
    let prefs = SectionPrefs::new(
        db.clone(),
        rig.platform.clock.clone(),
        crate::common::bundles::queue_app_lists_at(&rig.platform),
    );
    let bench = |sound_analysis| {
        let prefs = &prefs;
        let user = &user.id;
        async move {
            let masters = Masters {
                listenbrainz: true,
                sound_analysis,
            };
            section_prefs::page(prefs, user, SectionPage::Discover, masters)
                .await
                .expect("the page reads")
                .into_iter()
                .find(|item| item.key == "sound_bench")
                .map(|item| (item.available, item.turned_off))
        }
    };
    assert_eq!(bench(false).await, Some((false, true)));
    assert_eq!(bench(true).await, Some((true, false)));
}

/// Two saves holding the same revision: exactly one lands, the other is
/// a stale-revision 409 instead of silently overwriting the first.
#[tokio::test]
async fn concurrent_library_saves_cannot_both_pass_the_revision_check() {
    let (service, _effects, _scratch) = scratch_service();
    let revision = service
        .get_library()
        .await
        .expect("reads default")
        .policy_revision;
    let request = |id: &str| -> LibrarySettingsSaveRequest {
        serde_json::from_value(json!({
            "settings": {"library_roots": [
                {"id": id, "path": format!("/music/{id}"), "label": id}
            ]},
            "expected_policy_revision": revision,
        }))
        .expect("request decodes")
    };
    let (first, second) = tokio::join!(
        service.save_library(request("a"), false),
        service.save_library(request("b"), false)
    );
    let stale = [&first, &second]
        .iter()
        .filter(|result| {
            matches!(
                result,
                Err(droppedneedle_kernel::runtime_config::settings_error::SettingsError::StaleRevision { .. })
            )
        })
        .count();
    assert_eq!((first.is_ok() as u8 + second.is_ok() as u8, stale), (1, 1));
}

// --- HTTP journeys -----------------------------------------------------------

/// One scratch deployment: the auth rig, scripted probes, wired settings.
struct Rig {
    settings: SettingsSetup,
    #[allow(dead_code)]
    auth: AuthRig,
    admin_id: String,
    probes: Arc<FakeProbes>,
}

impl Rig {
    async fn open(passing: bool) -> Self {
        let rig = AuthRig::new("settings").await;
        let admin = rig.seed_user("brenda", Role::Admin).await;
        let probes = Arc::new(if passing {
            FakeProbes::passing()
        } else {
            FakeProbes::failing()
        });
        let settings = crate::common::bundles::settings_at(&rig.platform, probes.clone());
        Self {
            settings,
            auth: rig,
            admin_id: admin.id,
            probes,
        }
    }

    /// The settings routes signed in as the admin.
    fn admin_app(&self) -> Router {
        let router = droppedneedle::settings::wiring::routes()
            .with_state(self.settings.clone())
            .into_router();
        with_test_principal(
            router,
            test_principal(&self.admin_id, Role::Admin, "sess-1", SessionKind::Standard),
        )
    }
}

async fn call(app: Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let request = builder
        .body(body.map_or_else(Body::empty, |json| {
            Body::from(serde_json::to_vec(&json).expect("body serializes"))
        }))
        .expect("request builds");
    let response = app.oneshot(request).await.expect("router answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body reads");
    let json: Value = serde_json::from_slice(&bytes).expect("body is json");
    (status, json)
}

/// Verify endpoints resolve masked secrets to the stored ones before
/// probing, and map verdicts into the shared shapes.
#[tokio::test]
async fn verify_resolves_masks_and_maps_verdicts() {
    let rig = Rig::open(true).await;

    // Seed a real Jellyfin key, then verify the masked echo: the fake
    // must observe the stored key, not the sentinel.
    let (status, saved) = call(
        rig.admin_app(),
        "PUT",
        "/api/v3/settings/jellyfin",
        Some(json!({
            "jellyfin_url": "http://jellyfin:8096",
            "api_key": "jellyfin-live",
            "user_id": "",
            "enabled": true,
            "login_enabled": false,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["api_key"], SECRET_MASK);
    let (status, read) = call(rig.admin_app(), "GET", "/api/v3/settings/jellyfin", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["api_key"], SECRET_MASK);
    // Re-saving the masked read keeps the stored key.
    let (status, _) = call(
        rig.admin_app(),
        "PUT",
        "/api/v3/settings/jellyfin",
        Some(read),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stored = rig
        .settings
        .service()
        .store
        .get_raw::<JellyfinConnection>()
        .expect("raw reads");
    assert_eq!(stored.api_key.expose(), "jellyfin-live");
    let (status, verdict) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/jellyfin/verify",
        Some(saved.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(verdict["success"], true);
    assert_eq!(verdict["users"][0]["name"], "Ada");
    assert!(
        rig.probes
            .calls()
            .iter()
            .any(|call| call == "jellyfin(http://jellyfin:8096,jellyfin-live)"),
        "probe saw the resolved key: {:?}",
        rig.probes.calls()
    );

    // Indexers resolve a masked key by id the same way.
    let (status, created) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/indexers",
        Some(json!({"name": "Stub", "url": "http://stub:8080/api", "api_key": "indexer-live"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, listed) = call(rig.admin_app(), "GET", "/api/v3/settings/indexers", None).await;
    assert_eq!(listed[0]["id"], created["id"]);
    assert_eq!(listed[0]["api_key"], SECRET_MASK);
    let (status, _) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/indexers/test",
        Some(listed[0].clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        rig.probes
            .calls()
            .iter()
            .any(|call| call == "newznab(http://stub:8080/api,indexer-live)"),
        "probe saw the stored indexer key: {:?}",
        rig.probes.calls()
    );

    // The Last.fm pair resolves its masks to the stored values too.
    let (status, saved) = call(
        rig.admin_app(),
        "PUT",
        "/api/v3/settings/lastfm",
        Some(json!({"enabled": true, "api_key": "lfm-live", "shared_secret": "lfm-secret"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["api_key"], SECRET_MASK);
    let (status, verdict) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/lastfm/verify",
        Some(saved),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(verdict["valid"], true);
    assert!(
        rig.probes
            .calls()
            .iter()
            .any(|call| call == "lastfm(lfm-live,lfm-secret)"),
        "probe saw the stored Last.fm pair: {:?}",
        rig.probes.calls()
    );

    // Live-events key test routes through the unified {source} path and
    // returns the JSON ApiError envelope on unknown source names.
    let (status, saved) = call(
        rig.admin_app(),
        "PUT",
        "/api/v3/settings/events",
        Some(json!({
            "enabled": true,
            "jambase_enabled": true,
            "jambase_api_key": "jb-live",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["jambase_api_key"], SECRET_MASK);
    let (status, verdict) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/events/test/jambase",
        Some(saved.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(verdict["valid"], true);
    assert!(
        rig.probes
            .calls()
            .iter()
            .any(|call| call == "jambase(jb-live)"),
        "probe saw the stored JamBase key: {:?}",
        rig.probes.calls()
    );
    let (status, bogus) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/events/test/bogus",
        Some(saved),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bogus}");
    assert_eq!(
        bogus["error"]["code"], "INVALID_INPUT",
        "unknown events source must answer in JSON ApiError envelope: {bogus}"
    );

    // A failing probe maps to a body verdict, never an error status.
    let rig = Rig::open(false).await;
    let (status, verdict) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/navidrome/verify",
        Some(json!({
            "navidrome_url": "http://navidrome:4533",
            "username": "ada",
            "password": "wrong",
            "enabled": true,
            "playlist_sync_enabled": false,
            "playlist_sync_path": "",
            "playlist_sync_scope": "public",
            "playlist_sync_remove_deleted": true,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(verdict["valid"], false);
}

/// The online lyrics lookup is on until an admin turns it off, a saved
/// "off" stays off, custom LRCLIB addresses validate and normalize, and
/// the test route checks submitted values without persisting them.
#[tokio::test]
async fn lyrics_lookup_on_by_default_off_stays_off() {
    let rig = Rig::open(true).await;
    let (status, read) = call(rig.admin_app(), "GET", "/api/v3/settings/lyrics", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["enabled"], true);
    assert!(read.get("base_url").is_none(), "{read}");

    let (status, saved) = call(
        rig.admin_app(),
        "PUT",
        "/api/v3/settings/lyrics",
        Some(json!({"enabled": false, "base_url": "http://lrclib:3300/api/get/"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["enabled"], false);
    assert_eq!(saved["base_url"], "http://lrclib:3300");

    let (status, read) = call(rig.admin_app(), "GET", "/api/v3/settings/lyrics", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read["enabled"], false);
    assert_eq!(read["base_url"], "http://lrclib:3300");

    for bad in [
        "file:///etc/passwd",
        "http://169.254.169.254",
        "http://user:pass@lrclib:3300",
        "http://lrclib:3300?a=1",
    ] {
        let (status, body) = call(
            rig.admin_app(),
            "PUT",
            "/api/v3/settings/lyrics",
            Some(json!({"enabled": true, "base_url": bad})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
        assert_eq!(body["error"]["details"]["field"], "base_url", "{body}");

        let (status, body) = call(
            rig.admin_app(),
            "POST",
            "/api/v3/settings/lyrics/test",
            Some(json!({"enabled": true, "base_url": bad})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "test {bad}: {body}");
        assert_eq!(body["error"]["details"]["field"], "base_url", "{body}");
    }

    let (status, verdict) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/lyrics/test",
        Some(json!({"enabled": true, "base_url": "http://lrclib-alt:3300/api/"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{verdict}");
    assert_eq!(verdict["valid"], true);
    let (status, verdict) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/lyrics/test",
        Some(json!({"enabled": true, "base_url": "   "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{verdict}");
    assert_eq!(verdict["valid"], true);
    assert!(
        rig.probes
            .calls()
            .iter()
            .any(|call| call == "lyrics(http://lrclib-alt:3300)"),
        "{:?}",
        rig.probes.calls()
    );
    assert!(
        rig.probes
            .calls()
            .iter()
            .any(|call| call == "lyrics(default)"),
        "{:?}",
        rig.probes.calls()
    );

    let (status, cleared) = call(
        rig.admin_app(),
        "PUT",
        "/api/v3/settings/lyrics",
        Some(json!({"enabled": true, "base_url": "   "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["enabled"], true);
    assert!(cleared.get("base_url").is_none(), "{cleared}");
}

/// Saving Plex settings requires a valid http/https URL and a non-blank
/// resolved token whenever Plex login is enabled, and rejects malformed
/// non-empty URLs even when login is off.
#[tokio::test]
async fn plex_settings_validate_url_and_resolved_token() {
    use droppedneedle_kernel::runtime_config::secret_sections::PlexConnection;

    let rig = Rig::open(true).await;

    let put = |body: Value| call(rig.admin_app(), "PUT", "/api/v3/settings/plex", Some(body));

    // login_enabled: true with blank plex_url -> 400 on plex_url.
    for blank in ["", "   "] {
        let (status, body) = put(json!({
            "plex_url": blank,
            "plex_token": "live-token",
            "enabled": false,
            "login_enabled": true,
            "music_library_ids": [],
        }))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{blank:?}: {body}");
        assert_eq!(body["error"]["details"]["field"], "plex_url", "{body}");
    }

    // Malformed plex_url -> 400 on plex_url (both with login_enabled true and false).
    for malformed in [
        "ftp://plex:32400",
        "HTTP://plex:32400",
        "http://@plex:32400",
        "http://user:pass@plex:32400",
        "http://plex:32400?x=1",
        "http://plex:32400#f",
        "http://plex:32400\nfoo",
    ] {
        for login_enabled in [true, false] {
            let (status, body) = put(json!({
                "plex_url": malformed,
                "plex_token": "live-token",
                "enabled": false,
                "login_enabled": login_enabled,
                "music_library_ids": [],
            }))
            .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{malformed:?} (login={login_enabled}): {body}"
            );
            assert_eq!(body["error"]["details"]["field"], "plex_url", "{body}");
        }
    }

    // login_enabled: true with valid URL and empty, unbacked-mask, or whitespace token -> 400 on plex_token.
    for bad_token in ["", SECRET_MASK, "   "] {
        let (status, body) = put(json!({
            "plex_url": "http://plex:32400",
            "plex_token": bad_token,
            "enabled": false,
            "login_enabled": true,
            "music_library_ids": [],
        }))
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_token:?}: {body}");
        assert_eq!(body["error"]["details"]["field"], "plex_token", "{body}");
    }

    // Previously stored whitespace-only token + SECRET_MASK + login_enabled: true -> 400 on plex_token.
    let (status, saved_ws) = put(json!({
        "plex_url": "http://plex:32400",
        "plex_token": "   ",
        "enabled": false,
        "login_enabled": false,
        "music_library_ids": [],
    }))
    .await;
    assert_eq!(status, StatusCode::OK, "{saved_ws}");
    assert_eq!(saved_ws["plex_token"], SECRET_MASK);

    let (status, body) = put(json!({
        "plex_url": "http://plex:32400",
        "plex_token": SECRET_MASK,
        "enabled": false,
        "login_enabled": true,
        "music_library_ids": [],
    }))
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["details"]["field"], "plex_token", "{body}");

    // Stored valid token + SECRET_MASK + valid URL + login_enabled: true -> 200 OK (mask keeps).
    let (status, saved) = put(json!({
        "plex_url": "http://plex:32400/",
        "plex_token": "live-plex-token",
        "enabled": false,
        "login_enabled": false,
        "music_library_ids": [],
    }))
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["plex_token"], SECRET_MASK);
    assert_eq!(saved["plex_url"], "http://plex:32400");

    let (status, enabled) = put(json!({
        "plex_url": "http://plex:32400",
        "plex_token": SECRET_MASK,
        "enabled": false,
        "login_enabled": true,
        "music_library_ids": [],
    }))
    .await;
    assert_eq!(status, StatusCode::OK, "{enabled}");
    assert_eq!(enabled["login_enabled"], true);
    assert_eq!(enabled["plex_token"], SECRET_MASK);
    let stored = rig
        .settings
        .service()
        .store
        .get_raw::<PlexConnection>()
        .expect("raw plex reads");
    assert_eq!(stored.plex_token.expose(), "live-plex-token");

    // Clearing URL and token while turning login_enabled off -> 200 OK.
    let (status, cleared) = put(json!({
        "plex_url": "",
        "plex_token": "",
        "enabled": false,
        "login_enabled": false,
        "music_library_ids": [],
    }))
    .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["login_enabled"], false);
    assert_eq!(cleared["plex_url"], "");
    assert_eq!(cleared["plex_token"], "");
}

/// The BrainzMash ceremony runs over HTTP: stage, consent, verify the
/// binding, activate. A stale binding is a 409.
#[tokio::test]
async fn brainzmash_ceremony_http() {
    let rig = Rig::open(true).await;
    let (status, staged) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/musicbrainz/brainzmash/stage",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let pending = staged["pending_brainzmash"].clone();
    assert!(pending.is_object());
    let binding = json!({
        "access_revision": pending["access_revision"],
        "source_id": pending["source_id"],
        "generation": pending["generation"],
        "disclosure_version": pending["disclosure_version"],
    });

    let (status, _) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/musicbrainz/brainzmash/consent",
        Some(binding.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, verified) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/musicbrainz/verify",
        Some(binding.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(verified["pending_brainzmash"]["verified"], true);

    let (status, active) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/musicbrainz/activate",
        Some(binding),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(active["source_mode"], "brainzmash");
    assert!(active["active_brainzmash"].is_object());

    // A stale binding no longer matches anything.
    let (status, stale) = call(
        rig.admin_app(),
        "POST",
        "/api/v3/settings/musicbrainz/activate",
        Some(json!({
            "access_revision": "stale",
            "source_id": "stale",
            "generation": 1,
            "disclosure_version": BRAINZMASH_DISCLOSURE_VERSION,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(stale["error"]["code"], "CONFLICT");
}

// --- probe helpers ---------------------------------------------------------------

// --- live probes against loopback stubs --------------------------------------

/// One stub origin answering every upstream shape the probes speak, the
/// Last.fm stand-in at `/2.0/` included. Query-driven dispatch keeps Plex
/// `/` and the Newznab homepage apart on the same root.
fn stub_app(lastfm_hits: Arc<std::sync::atomic::AtomicUsize>) -> Router {
    use axum::Json;
    use axum::extract::Query;
    use axum::http::HeaderMap;
    use axum::response::{Html, IntoResponse};

    async fn root(Query(query): Query<HashMap<String, String>>) -> impl IntoResponse {
        if query.contains_key("t") {
            // A bare indexer URL answers its homepage, not caps.
            return Html("<html>homepage</html>").into_response();
        }
        Json(json!({"MediaContainer": {"friendlyName": "StubPlex", "version": "1.40"}}))
            .into_response()
    }

    async fn api(Query(query): Query<HashMap<String, String>>) -> impl IntoResponse {
        if query.contains_key("t") {
            let caps = r#"<?xml version="1.0" encoding="UTF-8"?>
<caps><server title="Stub" version="2.0"/>
<limits max="100" default="50"/>
<searching><search available="yes"/><audio-search available="yes"/></searching>
<categories><category id="3000" name="Audio"><subcat id="3040" name="MP3"/></category></categories>
</caps>"#;
            return (
                [(axum::http::header::CONTENT_TYPE, "text/xml")],
                caps.to_owned(),
            )
                .into_response();
        }
        match query.get("mode").map(String::as_str) {
            Some("version") => Json(json!({"version": "4.3.0"})).into_response(),
            Some("get_cats") => Json(json!({"categories": ["movies", "music"]})).into_response(),
            Some("get_config") => Json(json!({
                "config": {"misc": {"complete_dir": "/downloads/complete"}}
            }))
            .into_response(),
            Some("history") => Json(json!({"history": {"slots": []}})).into_response(),
            _ => Json(json!({})).into_response(),
        }
    }

    Router::new()
        .route("/", axum::routing::get(root))
        .route("/api", axum::routing::get(api))
        .route(
            "/System/Info",
            axum::routing::get(|| async {
                Json(json!({"ServerName": "Stub", "Version": "10.11.0"}))
            }),
        )
        .route(
            "/Users",
            axum::routing::get(|| async { Json(json!([{"Id": "u1", "Name": "Ada"}])) }),
        )
        .route(
            "/rest/ping",
            axum::routing::get(|| async {
                Json(json!({"subsonic-response": {"status": "ok", "version": "1.16.1"}}))
            }),
        )
        .route(
            "/library/sections",
            axum::routing::get(|| async {
                Json(json!({"MediaContainer": {"Directory": [
                    {"key": "1", "title": "Music", "type": "artist"},
                    {"key": "2", "title": "TV", "type": "show"},
                ]}}))
            }),
        )
        .route(
            "/youtube/v3/videos",
            axum::routing::get(|Query(query): Query<HashMap<String, String>>| async move {
                let (status, body) = if query.get("key").map(String::as_str) == Some("bad") {
                    (
                        StatusCode::FORBIDDEN,
                        include_str!("../fixtures/youtube/videos_forbidden_part.json"),
                    )
                } else {
                    (
                        StatusCode::OK,
                        include_str!("../fixtures/youtube/videos_found.json"),
                    )
                };
                (
                    status,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    body,
                )
                    .into_response()
            }),
        )
        .route(
            "/attractions.json",
            axum::routing::get(|Query(query): Query<HashMap<String, String>>| async move {
                if query.get("apikey").map(String::as_str) == Some("limited") {
                    (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "120")]).into_response()
                } else {
                    Json(json!({"_embedded": {}})).into_response()
                }
            }),
        )
        .route(
            "/events/search/",
            axum::routing::get(|Query(query): Query<HashMap<String, String>>| async move {
                if query.get("api_key").map(String::as_str) == Some("bad") {
                    Json(json!({"error": 1, "errormessage": "bad key"}))
                } else {
                    Json(json!({"error": 0, "results": []}))
                }
            }),
        )
        .route(
            "/quota",
            axum::routing::get(|headers: HeaderMap| async move {
                if headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    == Some("Bearer bad")
                {
                    StatusCode::UNAUTHORIZED.into_response()
                } else {
                    (
                        StatusCode::OK,
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        include_str!("../fixtures/jambase/quota.json"),
                    )
                        .into_response()
                }
            }),
        )
        .route(
            "/api/v0/application",
            axum::routing::get(|headers: HeaderMap| async move {
                if headers
                    .get("x-api-key")
                    .and_then(|value| value.to_str().ok())
                    == Some("bad")
                {
                    StatusCode::UNAUTHORIZED.into_response()
                } else {
                    Json(json!({"version": {"current": "0.21.0"}})).into_response()
                }
            }),
        )
        .route(
            "/api/v1/system/status",
            axum::routing::get(|| async { Json(json!({"version": "1.2.3"})) }),
        )
        .route(
            "/api/v1/indexer",
            axum::routing::get(|| async {
                Json(json!([
                    {"id": 1, "name": "A", "protocol": "usenet", "enable": true},
                    {"id": 2, "name": "B", "protocol": "usenet", "enable": false},
                ]))
            }),
        )
        .route(
            "/artist",
            axum::routing::get(|| async { Json(json!({"artists": []})) }),
        )
        .route(
            "/boom/artist",
            axum::routing::get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        )
        .route(
            "/login/artist",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<title>Sign in</title>",
                )
            }),
        )
        .route("/plain/artist", axum::routing::get(|| async { "not json" }))
        .route(
            "/other/artist",
            axum::routing::get(|| async { Json(json!({"status": "ok"})) }),
        )
        .route(
            "/.well-known/openid-configuration",
            axum::routing::get(|| async { Json(json!({"issuer": "https://stub.example"})) }),
        )
        .route(
            "/lrclib-ok/api/get",
            axum::routing::get(|| async {
                Json(json!({
                    "id": 1,
                    "trackName": "test",
                    "artistName": "test",
                    "albumName": "test",
                    "duration": 180.0,
                    "instrumental": true
                }))
            }),
        )
        .route(
            "/lrclib-404/api/get",
            axum::routing::get(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({
                        "message": "Failed to find specified track",
                        "name": "TrackNotFound",
                        "statusCode": 404
                    })),
                )
            }),
        )
        .route(
            "/lrclib-html404/api/get",
            axum::routing::get(|| async {
                (
                    StatusCode::NOT_FOUND,
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<html>404 Not Found</html>",
                )
            }),
        )
        .merge(lastfm_stub(lastfm_hits))
}

/// Serve the stub on a loopback port; returns the base URL.
async fn serve_stub(lastfm_hits: Arc<std::sync::atomic::AtomicUsize>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("stub binds");
    let base = format!("http://{}", listener.local_addr().expect("addr reads"));
    tokio::spawn(async move {
        axum::serve(listener, stub_app(lastfm_hits))
            .await
            .expect("stub serves");
    });
    base
}

/// Every live probe passes against the stub and fails honestly: bad
/// credentials, rate limits, dead upstreams and an address that does not
/// parse are verdicts with the v2-shaped messages. The Last.fm check tells
/// a bad key from a wrong secret by Last.fm's own error code, and sends
/// nothing for a blank key.
#[tokio::test]
async fn live_probes_answer_honest_verdicts() {
    let lastfm_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let base = serve_stub(Arc::clone(&lastfm_hits)).await;
    let http = droppedneedle_kernel::http_client::HttpClientFactory::new().expect("http");
    let dir = ScratchDir::new("live-probes");
    let install = InstallIds::new(common::config_store(&dir));
    let probes = LiveProbes::new(
        http.same_host_redirects().clone(),
        http.no_redirect().clone(),
        http.public_no_redirect().clone(),
        &droppedneedle_providers::Providers::unpaced_at(
            Arc::new(droppedneedle_providers::ReqwestWire::new(&http)),
            droppedneedle_providers::ProviderEndpoints {
                youtube: base.clone(),
                ticketmaster: base.clone(),
                skiddle: base.clone(),
                jambase: base.clone(),
                lastfm: format!("{base}/2.0/"),
                ..droppedneedle_providers::ProviderEndpoints::closed()
            },
        ),
        install.clone(),
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );
    let dead = "http://127.0.0.1:9";
    let unreachable = LiveProbes::new(
        http.same_host_redirects().clone(),
        http.no_redirect().clone(),
        http.public_no_redirect().clone(),
        &droppedneedle_providers::Providers::closed(),
        install,
        Arc::new(droppedneedle_kernel::clock::SystemClock),
    );

    // A server address that does not parse names no server: the media
    // server checks say they could not connect, never that the server has
    // no such item.
    let address = "http://not a host";
    for message in [
        unreachable.jellyfin(address, "key").await.message,
        unreachable.navidrome(address, "ada", "pw").await.message,
        unreachable.plex(address, "token").await.message,
    ] {
        assert!(
            message.starts_with("Could not connect"),
            "unparseable address: {message}"
        );
    }

    let jellyfin = probes.jellyfin(&base, "key").await;
    assert!(jellyfin.valid);
    assert_eq!(jellyfin.users, vec![("u1".to_owned(), "Ada".to_owned())]);
    let jellyfin = probes.jellyfin(dead, "key").await;
    assert!(!jellyfin.valid);
    assert!(jellyfin.message.contains("Could not connect"));

    let navidrome = probes.navidrome(&base, "ada", "pw").await;
    assert!(navidrome.valid, "{}", navidrome.message);
    assert!(!probes.navidrome(dead, "ada", "pw").await.valid);

    let plex = probes.plex(&base, "token").await;
    assert!(plex.valid, "{}", plex.message);
    assert_eq!(plex.libraries, vec![("1".to_owned(), "Music".to_owned())]);
    assert!(!probes.plex(dead, "token").await.valid);
    let libraries = probes.plex_libraries(&base, "token").await.expect("lists");
    assert_eq!(libraries.len(), 1);

    let youtube = probes.youtube("key").await;
    assert!(youtube.valid);
    let youtube = probes.youtube("bad").await;
    assert!(!youtube.valid);
    assert_eq!(
        youtube.message,
        "API key is invalid or YouTube Data API is not enabled."
    );

    use droppedneedle_kernel::runtime_config::secret_sections::EventSource;
    assert!(
        probes
            .events_source(EventSource::Ticketmaster, "key")
            .await
            .valid
    );
    assert!(
        !unreachable
            .events_source(EventSource::Ticketmaster, "key")
            .await
            .valid
    );
    // A rate limit says to wait, not that the key is bad; while the row
    // rests, a check of another key gets the same answer without sending.
    for key in ["limited", "key"] {
        let resting = probes.events_source(EventSource::Ticketmaster, key).await;
        assert!(!resting.valid);
        assert_eq!(
            resting.message,
            "Ticketmaster asked us to wait; try again in about 2 minutes."
        );
    }
    assert!(
        probes
            .events_source(EventSource::Skiddle, "key")
            .await
            .valid
    );
    assert!(
        !probes
            .events_source(EventSource::Skiddle, "bad")
            .await
            .valid
    );
    assert_eq!(
        probes
            .events_source(EventSource::Skiddle, " ")
            .await
            .message,
        "An API key is required."
    );
    assert!(
        probes
            .events_source(EventSource::Jambase, "key")
            .await
            .valid
    );
    assert!(
        !probes
            .events_source(EventSource::Jambase, "bad")
            .await
            .valid
    );
    assert!(
        !unreachable
            .events_source(EventSource::Jambase, "key")
            .await
            .valid
    );
    assert_eq!(
        probes
            .events_source(EventSource::Jambase, " ")
            .await
            .message,
        "An API key is required."
    );

    let slskd = probes.slskd(&base, "key").await;
    assert!(slskd.valid, "{}", slskd.message);
    assert_eq!(slskd.version.as_deref(), Some("0.21.0"));
    assert!(!probes.slskd(&base, "bad").await.valid);

    let sabnzbd = probes.sabnzbd(&base, "key", "/mnt/downloads").await;
    assert!(sabnzbd.valid, "{}", sabnzbd.message);
    assert_eq!(sabnzbd.version.as_deref(), Some("4.3.0"));
    assert_eq!(
        sabnzbd.categories,
        vec!["movies".to_owned(), "music".to_owned()]
    );
    assert_eq!(sabnzbd.complete_dir.as_deref(), Some("/downloads/complete"));
    assert!(!probes.sabnzbd(dead, "key", "/mnt/downloads").await.valid);

    let nzbget_mock = droppedneedle_testkit::nzbget::NzbgetMock::new();
    nzbget_mock.state().credentials = Some(("nzbget".to_owned(), "pw".to_owned()));
    let (nzbget_base, _nzbget) =
        droppedneedle_testkit::usenet::serve_loopback(nzbget_mock.router())
            .await
            .expect("nzbget mock");
    let nzbget = probes
        .nzbget(&nzbget_base, "nzbget", "pw", "/mnt/downloads")
        .await;
    assert!(nzbget.valid, "{}", nzbget.message);
    assert_eq!(nzbget.version.as_deref(), Some("26.3"));
    assert_eq!(nzbget.categories, ["Movies", "Series", "Music", "Software"]);
    assert_eq!(nzbget.complete_dir.as_deref(), Some("/downloads/completed"));
    let refused = probes
        .nzbget(&nzbget_base, "nzbget", "wrong", "/mnt/downloads")
        .await;
    assert!(!refused.valid);
    assert!(
        refused.message.contains("username or password"),
        "{}",
        refused.message
    );

    let prowlarr = probes.prowlarr(&base, "key").await;
    assert!(prowlarr.valid, "{}", prowlarr.message);
    assert_eq!(prowlarr.version.as_deref(), Some("1.2.3"));
    assert_eq!(prowlarr.indexer_count, Some(1));
    assert!(!probes.prowlarr(dead, "key").await.valid);

    let newznab = probes.newznab(&format!("{base}/api"), "key").await;
    assert!(newznab.valid, "{}", newznab.message);
    assert!(newznab.supports_audio_search);
    assert_eq!(newznab.category_count, 1);
    // A bare site URL fails with the one-click /api fix.
    let homepage = probes.newznab(&base, "key").await;
    assert!(!homepage.valid);
    assert_eq!(
        homepage.suggested_url.as_deref(),
        Some(format!("{base}/api").as_str())
    );

    let mirror = |base_url: String| droppedneedle_providers::musicbrainz::MbSource::Mirror {
        base_url,
        rate_per_sec: 0.0,
    };
    assert!(probes.musicbrainz(&mirror(base.clone())).await.valid);
    let boom = probes.musicbrainz(&mirror(format!("{base}/boom"))).await;
    assert!(!boom.valid);
    assert_eq!(boom.message, "MusicBrainz verification returned HTTP 500.");
    let plain = probes.musicbrainz(&mirror(format!("{base}/plain"))).await;
    assert!(!plain.valid);
    assert_eq!(
        plain.message,
        "MusicBrainz sent an answer DroppedNeedle can't read. Check the URL."
    );
    let other = probes.musicbrainz(&mirror(format!("{base}/other"))).await;
    assert!(!other.valid);
    assert_eq!(
        other.message,
        "MusicBrainz sent an answer DroppedNeedle can't read. Check the URL."
    );
    let login = probes.musicbrainz(&mirror(format!("{base}/login"))).await;
    assert!(!login.valid);
    assert_eq!(
        login.message,
        "MusicBrainz didn't send an API answer. Check the URL or try again shortly."
    );

    let oidc = probes.oidc(&base).await;
    assert!(oidc.valid);
    assert!(!probes.oidc(&format!("{base}/noidc")).await.valid);
    assert!(!probes.oidc("  ").await.valid);

    let lrclib_ok = probes.lyrics(Some(&format!("{base}/lrclib-ok"))).await;
    assert!(lrclib_ok.valid, "{}", lrclib_ok.message);
    assert_eq!(lrclib_ok.message, format!("Connected to {base}/lrclib-ok"));
    let lrclib_404 = probes.lyrics(Some(&format!("{base}/lrclib-404"))).await;
    assert!(lrclib_404.valid, "{}", lrclib_404.message);
    let lrclib_html = probes.lyrics(Some(&format!("{base}/lrclib-html404"))).await;
    assert!(!lrclib_html.valid);
    assert_eq!(
        lrclib_html.message,
        "The address did not answer as an LRCLIB server."
    );

    let blank = probes.lastfm("  ", "lfm-secret").await;
    assert!(!blank.valid, "lastfm blank key");
    assert_eq!(blank.message, "An API key is required.");
    assert_eq!(
        lastfm_hits.load(Ordering::SeqCst),
        0,
        "a blank key sends nothing"
    );

    let key_only = probes.lastfm("lfm-key", "").await;
    assert!(!key_only.valid, "lastfm key without secret");
    assert_eq!(
        key_only.message,
        "The API key works. Add the shared secret."
    );

    let good = probes.lastfm("lfm-key", "lfm-secret").await;
    assert!(good.valid, "{}", good.message);
    assert_eq!(good.message, "Connected to Last.fm for scrobbling.");

    for (key, secret, message) in [
        ("wrong", "", "Last.fm says the API key is invalid."),
        (
            "wrong",
            "lfm-secret",
            "Last.fm says the API key is invalid.",
        ),
        (
            "lfm-key",
            "wrong",
            "The shared secret does not match the key.",
        ),
        (
            "lfm-suspended",
            "lfm-secret",
            "Last.fm has suspended this API key.",
        ),
    ] {
        let verdict = probes.lastfm(key, secret).await;
        assert!(!verdict.valid, "{key}/{secret}");
        assert_eq!(verdict.message, message, "{key}/{secret}");
    }
}

/// A Last.fm stand-in that knows one key pair and counts its requests.
/// Error bodies and statuses follow live probes against
/// `ws.audioscrobbler.com/2.0/` on 2026-10-26 and 2026-12-01:
/// - `auth.getToken` checks only `api_key` (200 with a token, 403 error 10 on
///   bad key) and ignores `api_sig`;
/// - `auth.getSession` with an unissued token checks `api_key` (403 error 10),
///   then `api_sig` (400 error 13), then the token (403 error 4);
/// - code 26 (suspended key) is from https://www.last.fm/api/errorcodes.
fn lastfm_stub(hits: Arc<std::sync::atomic::AtomicUsize>) -> Router {
    use axum::Json;
    use axum::extract::Query;
    use axum::response::IntoResponse;

    let api = move |Query(query): Query<HashMap<String, String>>| {
        let hits = Arc::clone(&hits);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            let refuse = |status: StatusCode, code: i64, message: &str| {
                (status, Json(json!({"error": code, "message": message}))).into_response()
            };
            match query.get("api_key").map(String::as_str) {
                Some("lfm-key") => {}
                Some("lfm-suspended") => {
                    return refuse(StatusCode::FORBIDDEN, 26, "Suspended API key");
                }
                _ => {
                    return refuse(
                        StatusCode::FORBIDDEN,
                        10,
                        "Invalid API key - You must be granted a valid key",
                    );
                }
            }
            match query.get("method").map(String::as_str) {
                Some("auth.getToken") => Json(json!({"token": "lfm-token"})).into_response(),
                Some("auth.getSession") => {
                    let unsigned: Vec<(String, String)> = query
                        .iter()
                        .filter(|(key, _)| *key != "api_sig")
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect();
                    let expected =
                        droppedneedle_providers::lastfm::api_sig(&unsigned, "lfm-secret");
                    if query.get("api_sig") != Some(&expected) {
                        refuse(
                            StatusCode::BAD_REQUEST,
                            13,
                            "Invalid method signature supplied",
                        )
                    } else {
                        refuse(
                            StatusCode::FORBIDDEN,
                            4,
                            "Unauthorized Token - This token has not been issued",
                        )
                    }
                }
                _ => refuse(StatusCode::FORBIDDEN, 33, "Pro Required"),
            }
        }
    };
    Router::new().route("/2.0/", axum::routing::get(api))
}

#[test]
fn verify_hibp_rejects_fifo_dev_zero_and_hides_path() {
    use droppedneedle::settings::verify::check_hibp_file;
    use std::time::{Duration, Instant};

    let dir = ScratchDir::new("hibp-verify-hardening");

    // Missing path must fail without echoing the caller's path.
    let sentinel = dir.join("secret-sentinel-missing-hibp.txt");
    let sentinel_str = sentinel.to_string_lossy().into_owned();
    let missing = check_hibp_file(&sentinel_str);
    assert!(!missing.valid);
    assert!(
        !missing.message.contains("secret-sentinel-missing-hibp.txt"),
        "HIBP failure echoed raw path: {}",
        missing.message
    );

    // Directory must fail cleanly without echoing its path.
    let dir_str = dir.to_string_lossy().into_owned();
    let as_dir = check_hibp_file(&dir_str);
    assert!(!as_dir.valid);
    assert!(!as_dir.message.contains(&dir_str));

    // Non-hex 40-char alphanumeric hash must be rejected.
    let non_hex = dir.join("non-hex.txt");
    std::fs::write(&non_hex, "ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ:12\n").unwrap();
    assert!(!check_hibp_file(&non_hex.to_string_lossy()).valid);

    // Regular file with 1 MiB and no newline must fail cleanly via bounded read.
    let giant_line = dir.join("no-newline.txt");
    std::fs::write(&giant_line, vec![b'A'; 1024 * 1024]).unwrap();
    let giant = check_hibp_file(&giant_line.to_string_lossy());
    assert!(!giant.valid);
    assert!(!giant.message.contains("AAAA"));

    // Special device nodes (/dev/zero, /dev/null) must fail non-blocking via fstat.
    #[cfg(unix)]
    for device in ["/dev/zero", "/dev/null"] {
        let started = Instant::now();
        let verdict = check_hibp_file(device);
        assert!(!verdict.valid, "{device} must be rejected");
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "{device} took {:?}",
            started.elapsed()
        );
        assert!(!verdict.message.contains(device));
    }

    // Valid 40-char hex SHA1:COUNT line (CRLF) succeeds.
    let valid = dir.join("valid-hibp.txt");
    std::fs::write(&valid, "000000005AD76BD555C1D6D771DE417A4B87E4B4:42\r\n").unwrap();
    let ok = check_hibp_file(&valid.to_string_lossy());
    assert!(ok.valid, "valid HIBP file rejected: {}", ok.message);

    // Writerless FIFO must fail non-blocking without hanging.
    #[cfg(unix)]
    {
        let fifo = dir.join("hibp.fifo");
        let c_path = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated path created by `CString::new`
        // that lives for the duration of the `mkfifo` syscall.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed");
        let fifo_str = fifo.to_string_lossy().into_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        let started = Instant::now();
        std::thread::spawn(move || {
            let verdict = check_hibp_file(&fifo_str);
            let _ = tx.send(verdict);
        });
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(verdict) => {
                assert!(
                    !verdict.valid,
                    "FIFO must be rejected as non-regular file: {}",
                    verdict.message
                );
                assert!(
                    started.elapsed() < Duration::from_millis(200),
                    "FIFO check took {:?}",
                    started.elapsed()
                );
            }
            Err(_) => {
                // Unblock the old blocking open(O_RDONLY) so the worker thread exits cleanly.
                let _ = std::fs::OpenOptions::new().write(true).open(&fifo);
                panic!("check_hibp_file hung on writerless FIFO");
            }
        }
    }
}
