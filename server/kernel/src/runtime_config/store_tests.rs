use super::*;
use crate::runtime_config::secret_sections::SlskdConnection;

#[test]
fn a_reference_through_plain_still_refuses_to_serialize() {
    let dir = TestDir::new("store");
    let store =
        ConfigStore::scratch(dir.path(), Crypto::from_key_bytes(&[3u8; 32]).unwrap()).unwrap();
    store
        .save_secret_blocking(SlskdConnection {
            api_key: "opened-sentinel".into(),
            ..SlskdConnection::default()
        })
        .unwrap();
    let plain = store.get_raw::<SlskdConnection>().unwrap();
    let response = axum::response::IntoResponse::into_response(axum::Json(&*plain));
    assert_eq!(
        response.status(),
        axum::http::StatusCode::INTERNAL_SERVER_ERROR
    );
    let body = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
        .unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("opened-sentinel"));
    let live = store.live::<SlskdConnection>().get().unwrap();
    assert!(serde_json::to_value(&**live).is_err());
}

/// A secret section whose stored row no longer decodes is replaced by
/// a save, so the work that waits on it can resume.
#[test]
fn a_save_replaces_a_secret_section_that_does_not_decode() {
    let dir = TestDir::new("store");
    let store =
        ConfigStore::scratch(dir.path(), Crypto::from_key_bytes(&[3u8; 32]).unwrap()).unwrap();
    store
        .change(
            DurableLane::Foreground,
            "test.damage",
            SlskdConnection::KEY,
            |_| Ok::<_, ConfigError>(Change::Write(serde_json::json!({"api_key": 7}), ())),
        )
        .unwrap();
    assert!(store.live::<SlskdConnection>().get().is_err());
    store
        .save_secret_blocking(SlskdConnection {
            api_key: "fresh".into(),
            ..SlskdConnection::default()
        })
        .unwrap();
    let live = store.live::<SlskdConnection>().get().unwrap();
    assert_eq!(live.api_key.expose(), "fresh");
}

/// A save that sends the mask over a row that does not decode is
/// refused: it has no secret to keep, and the stored one is left as it
/// was rather than wiped.
#[test]
fn a_masked_save_over_a_section_that_does_not_decode_is_refused() {
    let dir = TestDir::new("store");
    let store =
        ConfigStore::scratch(dir.path(), Crypto::from_key_bytes(&[3u8; 32]).unwrap()).unwrap();
    let damaged = serde_json::json!({
        "enabled": true,
        "url": 7,
        "api_key": store.inner.crypto.encrypt("kept").unwrap(),
    });
    let written = damaged.clone();
    store
        .change(
            DurableLane::Foreground,
            "test.damage",
            SlskdConnection::KEY,
            |_| Ok::<_, ConfigError>(Change::Write(written, ())),
        )
        .unwrap();
    let refused = store.save_secret_blocking(SlskdConnection {
        enabled: true,
        api_key: crate::runtime_config::mask::SECRET_MASK.into(),
        ..SlskdConnection::default()
    });
    assert!(matches!(refused, Err(ConfigError::SectionDecode { .. })));
    assert_eq!(store.entry(SlskdConnection::KEY).unwrap().value, damaged);
}

#[test]
fn live_follows_each_commit_and_notices_fire() {
    let dir = TestDir::new("store");
    let store =
        ConfigStore::scratch(dir.path(), Crypto::from_key_bytes(&[3u8; 32]).unwrap()).unwrap();
    let live = store.live::<SlskdConnection>();
    let mut notice = live.subscribe();
    let before = live.get().unwrap();
    assert!(Arc::ptr_eq(&before, &live.get().unwrap()));
    store
        .save_secret_blocking(SlskdConnection {
            api_key: "first".into(),
            ..SlskdConnection::default()
        })
        .unwrap();
    assert!(notice.has_changed().unwrap());
    assert_eq!(*notice.borrow_and_update(), 1);
    assert_eq!(live.get().unwrap().api_key.expose(), "first");
}

#[test]
fn live_caches_default_even_when_key_absent_from_snapshot() {
    let dir = TestDir::new("store-default-cache");
    let store =
        ConfigStore::scratch(dir.path(), Crypto::from_key_bytes(&[4u8; 32]).unwrap()).unwrap();
    store
        .inner
        .snapshot
        .write()
        .unwrap()
        .remove(SlskdConnection::KEY);
    assert!(store.entry(SlskdConnection::KEY).is_none());

    let live = store.live::<SlskdConnection>();
    let first = live.get().unwrap();
    let second = live.get().unwrap();
    assert!(
        Arc::ptr_eq(&first, &second),
        "unwritten default sections must reuse the cached Arc"
    );

    store
        .save_secret_blocking(SlskdConnection {
            api_key: "saved".into(),
            ..SlskdConnection::default()
        })
        .unwrap();
    assert_eq!(live.get().unwrap().api_key.expose(), "saved");
}

#[test]
fn validate_resolved_rejects_blank_resolved_secret_on_save_and_update() {
    use crate::runtime_config::mask::SECRET_MASK;
    use crate::runtime_config::secret_sections::PlexConnection;

    let dir = TestDir::new("store-validate-resolved");
    let store =
        ConfigStore::scratch(dir.path(), Crypto::from_key_bytes(&[6u8; 32]).unwrap()).unwrap();

    let err = store
        .save_secret_blocking(PlexConnection {
            plex_url: "http://plex:32400".to_owned(),
            plex_token: SECRET_MASK.into(),
            login_enabled: true,
            ..PlexConnection::default()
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
    assert_eq!(store.revision(PlexConnection::KEY), 0);

    let err = store
        .update_secret_blocking::<PlexConnection, String, _>(|masked| {
            let mut next = masked.into_inner();
            next.plex_url = "http://plex:32400".to_owned();
            next.plex_token = "   ".into();
            next.login_enabled = true;
            Ok(next)
        })
        .unwrap_err();
    assert!(matches!(
        err,
        UpdateError::Config(ConfigError::Validation {
            section: "plex_settings",
            field: "plex_token",
            ..
        })
    ));
    assert_eq!(store.revision(PlexConnection::KEY), 0);
}
