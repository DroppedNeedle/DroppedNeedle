//! The production auth stores and services over scratch SQLite databases.
//!
//! What lives here is what only the real adapters can prove: hashing pins,
//! the v2 bcrypt import path, sealed federated tokens, decrypt-free app
//! passwords, and the guards that must hold inside one write transaction
//! (atomic account creation, the last-admin rule, the app-password cap,
//! the first federated admin) plus the sweeps that keep auth tables small.

use crate::common::Probe;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use droppedneedle_auth::LibrarySetting;
use droppedneedle_auth::compat_auth::subsonic::md5_hex;
use droppedneedle_auth::federated::FederatedError;
use droppedneedle_auth::federated::users::{FederatedProfile, find_or_create_federated_user};
use droppedneedle_auth::prod::{
    OWASP_M_COST_KIB, OWASP_P_COST, OWASP_T_COST, Passwords, StoredPassword, Verdict,
};
use droppedneedle_auth::session::store::{NewSession, SessionKind, SessionRecord};
use droppedneedle_auth::session::tokens;
use droppedneedle_auth::sqlite::{AuthDb, LoginWrite, UserConnections, Users};
use droppedneedle_auth::users::hibp::{HibpHttp, HibpHttpError, HibpScreen};
use droppedneedle_auth::users::models::{
    AppPasswordRecord, LocalCredential, PasswordReset, UserRecord,
};
use droppedneedle_auth::users::roles::{Role, SessionKind as UserSessionKind};
use droppedneedle_auth::users::services;
use droppedneedle_auth::users::stores::{BoxFuture, RoleChange, UserDeletion};
use droppedneedle_kernel::clock::SystemClock;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::runtime_config::crypto::Crypto;
use droppedneedle_kernel::runtime_config::sections::SecuritySettings;
use rusqlite::params;

use crate::auth_e2e::{E2e, call};
use crate::common::auth::{AuthRig, password_hash, test_admin};

/// Fixed test clock: 2023-11-14T22:13:20Z.
const TEST_NOW: i64 = 1_700_000_000;
/// v2-style legacy hash (bcrypt cost 12) of `correct horse battery staple`.
const LEGACY_BCRYPT: &str = "$2b$12$H1xO3d1.j6f.mzdNztsl/elXm4PG9ZcXMLsN4nN7jScoFYouUwFSC";
/// Password behind [`LEGACY_BCRYPT`].
const LEGACY_PASSWORD: &str = "correct horse battery staple";

async fn fixture(name: &str) -> AuthRig {
    let rig = AuthRig::new(&format!("stores-{name}")).await;
    rig.clock().set(TEST_NOW * 1000);
    rig
}

fn count(fx: &AuthRig, sql: &str) -> i64 {
    fx.runtime().db().one(sql, [])
}

fn user_row(id: &str, username: &str, role: Role) -> UserRecord {
    UserRecord {
        id: id.to_owned(),
        username: Some(username.to_owned()),
        username_display: Some(username.to_owned()),
        display_name: format!("{username} Doe"),
        email: None,
        avatar_url: None,
        role,
        created_at: TEST_NOW,
        last_login_at: None,
        library: LibrarySetting::WHOLE,
    }
}

fn session_row(id: &str, user_id: &str, token: &str, at: i64) -> SessionRecord {
    SessionRecord {
        id: id.to_owned(),
        user_id: user_id.to_owned(),
        token_hash: tokens::hash_token(token),
        kind: SessionKind::Standard,
        label: None,
        issued_at: at,
        expires_at: tokens::expires_at(at),
        last_seen_at: at,
        revoked: false,
        user_agent: None,
    }
}

fn new_session(user_id: &str, token: &str, at: i64) -> NewSession {
    NewSession {
        user_id: user_id.to_owned(),
        token_hash: tokens::hash_token(token),
        issued_at: at,
        user_agent: None,
    }
}

fn app_password(id: &str, user_id: &str, secret: &str, crypto: &Crypto) -> AppPasswordRecord {
    AppPasswordRecord {
        id: id.to_owned(),
        user_id: user_id.to_owned(),
        name: id.to_owned(),
        secret_sha256: tokens::hash_token(secret),
        secret_encrypted: crypto.encrypt(secret).unwrap(),
        created_at: TEST_NOW,
        last_used_at: None,
        last_client: None,
    }
}

#[test]
fn argon2id_params_match_the_owasp_pin() {
    assert_eq!(
        (OWASP_M_COST_KIB, OWASP_T_COST, OWASP_P_COST),
        (19456, 2, 1)
    );
    let passwords = Passwords::new();
    let hash = passwords.hash(LEGACY_PASSWORD).unwrap();
    assert!(
        hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "{hash}"
    );
    assert_ne!(hash, passwords.hash(LEGACY_PASSWORD).unwrap(), "salted");
    let stored = |scheme: &str, hash: &str| StoredPassword {
        scheme: scheme.to_owned(),
        hash: hash.to_owned(),
    };
    assert_eq!(
        passwords.verify(LEGACY_PASSWORD, Some(&stored("argon2id", &hash))),
        Verdict::Verified { rehash: None }
    );
    // Scheme dispatch reads the tag only; untagged or unknown rows fail.
    assert!(matches!(
        passwords.verify(LEGACY_PASSWORD, Some(&stored("bcrypt", LEGACY_BCRYPT))),
        Verdict::Verified { rehash: Some(_) }
    ));
    for (scheme, hash) in [
        ("argon2id", LEGACY_BCRYPT),
        ("bcrypt", hash.as_str()),
        ("", ""),
    ] {
        assert_eq!(
            passwords.verify(LEGACY_PASSWORD, Some(&stored(scheme, hash))),
            Verdict::Wrong,
            "{scheme} {hash}"
        );
    }
}

#[test]
fn md5_keeps_rfc_and_v2_spot_values() {
    assert_eq!(md5_hex(""), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(md5_hex("a"), "0cc175b9c0f1b6a831c399e269772661");
    assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(
        md5_hex("message digest"),
        "f96b697d7cb7938d525a2f31aaf161d0"
    );
    assert_eq!(
        md5_hex("abcdefghijklmnopqrstuvwxyz"),
        "c3fcd3d76192e4007dfb496cca67e13b"
    );
    assert_eq!(
        md5_hex("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
        "d174ab98d277d9f5a5611c2c9f419d9f"
    );
    assert_eq!(
        md5_hex("alice-secretpepper"),
        "22b231fb88294b6a25be3d978438fdc1"
    );
}

/// A deployment with one local user whose password is `hash` under
/// `scheme`.
async fn deployment_with(tag: &str, scheme: &'static str, hash: &'static str) -> E2e {
    let e2e = E2e::open(tag).await;
    let auth_db = AuthDb::new(e2e.db(), Arc::new(SystemClock));
    Users::new(&auth_db)
        .insert(user_row("user-1", "ada", Role::User))
        .await
        .unwrap();
    e2e.db()
        .write(Lane::Foreground, "test.seed", move |tx| {
            tx.execute(
                "INSERT INTO auth_providers (id, user_id, provider, provider_uid, hash_scheme, \
                 password_hash, created_at) VALUES ('cred-1', 'user-1', 'local', 'ada', ?, ?, 0)",
                params![scheme, hash],
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .unwrap();
    e2e
}

/// Sign in as `ada` through the login route; the answer's status.
async fn sign_in(e2e: &E2e, password: &str) -> StatusCode {
    let (status, _, _) = call(
        e2e.router(),
        "POST",
        "/api/v3/auth/login",
        &[],
        Some(serde_json::json!({
            "username": "ADA", "password": password, "transport": "bearer",
        })),
    )
    .await;
    status
}

/// `ada`'s local scheme, hash and `last_login_at`.
fn ada_row(e2e: &E2e) -> (String, String, Option<i64>) {
    let (scheme, hash): (String, String) = e2e.db().row(
        "SELECT hash_scheme, password_hash FROM auth_providers \
         WHERE user_id = 'user-1' AND provider = 'local'",
        [],
    );
    let last_login: Option<i64> = e2e.db().one(
        "SELECT last_login_at FROM auth_users WHERE id = 'user-1'",
        [],
    );
    (scheme, hash, last_login)
}

#[tokio::test]
async fn v2_bcrypt_rows_log_in_and_rehash_to_argon2id() {
    let e2e = deployment_with("bcrypt-login", "bcrypt", LEGACY_BCRYPT).await;
    assert_eq!(
        sign_in(&e2e, "wrong password here!").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(ada_row(&e2e).1, LEGACY_BCRYPT);

    assert_eq!(sign_in(&e2e, LEGACY_PASSWORD).await, StatusCode::OK);
    let (scheme, hash, last_login) = ada_row(&e2e);
    assert_eq!(scheme, "argon2id", "the login persisted the upgrade");
    assert!(
        hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "{hash}"
    );
    assert!(last_login.is_some(), "the login stamped last_login_at");
    assert_eq!(sign_in(&e2e, LEGACY_PASSWORD).await, StatusCode::OK);
}

/// The login write stores its session, rehash and `last_login_at` only
/// while the credential is still the one the login verified. A password
/// changed between the verify and the write keeps its new hash and gets
/// no session for the old one.
#[tokio::test]
async fn login_write_needs_the_credential_it_verified() {
    let fx = fixture("login-write").await;
    let user = fx.seed_user("ada", Role::User).await;
    let verified = StoredPassword {
        scheme: "argon2id".to_owned(),
        hash: password_hash().to_owned(),
    };
    let changed = Passwords::new().hash("a newer passphrase").unwrap();
    let current = StoredPassword {
        scheme: "argon2id".to_owned(),
        hash: changed.clone(),
    };
    assert!(
        fx.auth
            .users
            .change_local_hash(&user.id, password_hash(), "argon2id", &changed, "none")
            .await
            .unwrap()
    );
    let state = || async {
        let tokens = count(
            &fx,
            "SELECT COUNT(*) FROM auth_tokens WHERE user_id = 'user-ada'",
        );
        let stored = fx
            .auth
            .users
            .local_credential(&user.id)
            .await
            .unwrap()
            .unwrap();
        let last_login: Option<i64> = fx.runtime().db().one(
            "SELECT last_login_at FROM auth_users WHERE id = 'user-ada'",
            [],
        );
        (tokens, stored.hash, last_login)
    };

    let stale = fx
        .auth
        .sessions
        .insert_login(
            new_session(&user.id, "stale-token", TEST_NOW),
            &verified,
            Some("a rehash of the old password".to_owned()),
        )
        .await
        .unwrap();
    assert_eq!(stale, LoginWrite::CredentialChanged);
    assert_eq!(state().await, (0, changed.clone(), None));

    let rehash = Passwords::new().hash("a newer passphrase").unwrap();
    let written = fx
        .auth
        .sessions
        .insert_login(
            new_session(&user.id, "fresh-token", TEST_NOW),
            &current,
            Some(rehash.clone()),
        )
        .await
        .unwrap();
    assert_eq!(written, LoginWrite::Stored);
    assert_eq!(state().await, (1, rehash, Some(TEST_NOW * 1000)));
}

/// Two callers keep a turned-off link off when they save it again, and two
/// turn it on: `save` leaves `enabled` alone, `save_enabled` sets it.
#[tokio::test]
async fn saving_a_link_keeps_enabled_unless_told_to_enable() {
    let fx = fixture("link-enabled").await;
    fx.auth
        .users
        .insert(user_row("user-1", "ada", Role::User))
        .await
        .unwrap();
    let db = fx.runtime().db().clone();
    let links = UserConnections::new(db.clone(), fx.platform.clock.clone());
    let enabled = "SELECT enabled FROM user_connections";
    links.save("user-1", "listenbrainz", "first").await.unwrap();
    assert_eq!(count(&fx, enabled), 1);
    db.write(Lane::Foreground, "test.seed", |tx| {
        Ok::<_, DbError>(tx.execute("UPDATE user_connections SET enabled = 0", [])?)
    })
    .await
    .unwrap();

    links
        .save("user-1", "listenbrainz", "second")
        .await
        .unwrap();
    assert_eq!(count(&fx, enabled), 0);
    let document: String = db.one("SELECT connection_data FROM user_connections", []);
    assert_eq!(document, "second");

    links
        .save_enabled("user-1", "listenbrainz", "third")
        .await
        .unwrap();
    assert_eq!(count(&fx, enabled), 1);
}

#[tokio::test]
async fn sessions_reject_unknown_revoked_and_expired_tokens() {
    let fx = fixture("sessions").await;
    fx.auth
        .users
        .insert(user_row("user-1", "ada", Role::User))
        .await
        .unwrap();
    let sessions = &fx.auth.sessions;
    sessions
        .seed(session_row("live", "user-1", "live-token", TEST_NOW))
        .await
        .unwrap();
    sessions
        .seed(session_row("revoked", "user-1", "revoked-token", TEST_NOW))
        .await
        .unwrap();
    assert!(
        fx.auth
            .sessions
            .revoke_scoped("user-1", "revoked")
            .await
            .unwrap()
    );
    for (token, live) in [
        ("live-token", true),
        ("revoked-token", false),
        ("unknown", false),
    ] {
        let found = sessions
            .lookup_valid(&tokens::hash_token(token), TEST_NOW)
            .await
            .unwrap();
        assert_eq!(found.is_some(), live, "{token}");
    }
    let later = TEST_NOW + tokens::SESSION_MAX_AGE_SECS + 1;
    assert!(
        sessions
            .lookup_valid(&tokens::hash_token("live-token"), later)
            .await
            .unwrap()
            .is_none(),
        "absolute lifetime"
    );
}

#[tokio::test]
async fn logins_sweep_dead_token_rows() {
    let fx = fixture("token-sweep").await;
    fx.auth
        .users
        .insert(user_row("user-1", "ada", Role::User))
        .await
        .unwrap();
    let sessions = &fx.auth.sessions;
    let long_ago = TEST_NOW - 2 * tokens::SESSION_MAX_AGE_SECS;
    sessions
        .seed(session_row("expired", "user-1", "expired-token", long_ago))
        .await
        .unwrap();
    sessions
        .seed(session_row("revoked", "user-1", "revoked-token", TEST_NOW))
        .await
        .unwrap();
    fx.auth
        .sessions
        .revoke_scoped("user-1", "revoked")
        .await
        .unwrap();
    sessions
        .seed(session_row("fresh", "user-1", "fresh-token", TEST_NOW))
        .await
        .unwrap();
    assert_eq!(
        count(&fx, "SELECT COUNT(*) FROM auth_tokens"),
        1,
        "the next login removes rows no request can use"
    );
}

#[tokio::test]
async fn user_creation_is_one_transaction() {
    let fx = fixture("atomic-create").await;
    fx.auth
        .users
        .insert(user_row("user-1", "ada", Role::Admin))
        .await
        .unwrap();
    fx.auth
        .users
        .insert_local_credential(LocalCredential {
            id: "cred-taken".to_owned(),
            user_id: "user-1".to_owned(),
            scheme: "argon2id".to_owned(),
            hash: "h".to_owned(),
        })
        .await
        .unwrap();
    // The credential insert fails (its id is taken): the account row must
    // not survive without a password.
    let outcome = fx
        .auth
        .users
        .insert_with_local_credential(
            user_row("user-2", "grace", Role::User),
            LocalCredential {
                id: "cred-taken".to_owned(),
                user_id: "user-2".to_owned(),
                scheme: "argon2id".to_owned(),
                hash: "h".to_owned(),
            },
        )
        .await;
    assert!(outcome.is_err());
    assert!(fx.auth.users.get_by_id("user-2").await.unwrap().is_none());
}

#[tokio::test]
async fn first_user_insert_refuses_once_anyone_exists() {
    let fx = fixture("first-user").await;
    let users = &fx.auth.users;
    let credential = |id: &str, user_id: &str| LocalCredential {
        id: id.to_owned(),
        user_id: user_id.to_owned(),
        scheme: "argon2id".to_owned(),
        hash: "h".to_owned(),
    };
    // A federated first login got there first: setup must not add a
    // second admin.
    let mut federated = user_row("fed-1", "ignored", Role::Admin);
    federated.username = None;
    federated.username_display = None;
    users.insert(federated).await.unwrap();
    let created = users
        .insert_first_user(
            user_row("admin-1", "ada", Role::Admin),
            credential("cred-1", "admin-1"),
            session_row("tok-1", "admin-1", "token-1", 1_000),
        )
        .await
        .unwrap();
    assert!(!created);
    assert!(users.get_by_id("admin-1").await.unwrap().is_none());
}

#[tokio::test]
async fn last_admin_guard_runs_inside_the_write() {
    let fx = fixture("last-admin").await;
    let users = &fx.auth.users;
    users
        .insert(user_row("admin-1", "ada", Role::Admin))
        .await
        .unwrap();
    users
        .insert(user_row("admin-2", "grace", Role::Admin))
        .await
        .unwrap();
    // Two demotions racing: whichever runs second sees one admin left.
    let (first, second) = tokio::join!(
        users.set_role("admin-1", Role::User),
        users.set_role("admin-2", Role::User)
    );
    let mut outcomes = vec![first.unwrap(), second.unwrap()];
    outcomes.sort_by_key(|outcome| *outcome != RoleChange::Changed);
    assert_eq!(outcomes, vec![RoleChange::Changed, RoleChange::LastAdmin]);
    assert_eq!(
        count(&fx, "SELECT COUNT(*) FROM auth_users WHERE role = 'admin'"),
        1
    );
    let remaining = if users.get_by_id("admin-1").await.unwrap().unwrap().role == Role::Admin {
        "admin-1"
    } else {
        "admin-2"
    };
    assert_eq!(
        users.delete(remaining).await.unwrap(),
        UserDeletion::LastAdmin
    );
}

#[tokio::test]
async fn users_named_by_library_history_are_not_deleted() {
    let fx = fixture("restrict-delete").await;
    fx.auth
        .users
        .insert(user_row("admin-1", "ada", Role::Admin))
        .await
        .unwrap();
    fx.auth
        .users
        .insert(user_row("user-2", "grace", Role::User))
        .await
        .unwrap();
    // A side connection without foreign-key enforcement seeds the history
    // row without building the artists it names.
    let side = rusqlite::Connection::open(fx.runtime().path()).unwrap();
    side.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    side.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    side.execute(
        "INSERT INTO library_artist_reconciliation_dismissals (left_artist_id, \
         right_artist_id, left_artist_revision, right_artist_revision, dismissed_by_user_id, \
         created_at, updated_at) VALUES ('artist-a', 'artist-b', 1, 1, 'user-2', 1.0, 1.0)",
        params![],
    )
    .unwrap();
    drop(side);
    assert_eq!(
        fx.auth.users.delete("user-2").await.unwrap(),
        UserDeletion::Referenced(vec!["artist reconciliation dismissals"])
    );
    assert!(fx.auth.users.get_by_id("user-2").await.unwrap().is_some());

    // Once nothing names the account, it goes, and its plays, marks, their
    // album summary, its discover rows and discovery batches with it.
    // Another account's play and summary stay.
    let side = rusqlite::Connection::open(fx.runtime().path()).unwrap();
    side.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    side.execute_batch(
        "DELETE FROM library_artist_reconciliation_dismissals; \
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('artist-1', 'A', 'a', 'group', 1, 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) \
         VALUES ('album-1', 'root-1', 'g', 'T', 't', 'artist-1', 'automatic', 1, 1); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, availability, ingest_source, \
         imported_at, membership_source) VALUES ('track-1', 'album-1', 'root-1', '/m/1', \
         '1', 'h1', 1, 1, 's', 'S', 's', 'T', 't', 'flac', 'indexed', 'scan', 1, 'automatic'); \
         INSERT INTO library_play_history (id, user_id, local_album_id, track_name, \
         artist_name, played_at) VALUES ('play-2', 'user-2', 'album-1', 'S', 'A', 1000), \
         ('play-1', 'admin-1', 'album-1', 'S', 'A', 1000); \
         INSERT INTO catalog_user_play_marks (user_id, local_track_id, marked_played_at) \
         VALUES ('user-2', 'track-1', 2000); \
         INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
         created_at) VALUES ('user-2', 'album', 'rg', 'no', 1), \
         ('user-2', 'artist', 'a', 'not_artist', 1); \
         INSERT INTO catalog_cached_pages (user_id, page, source, listenbrainz, \
         payload, built_at) VALUES ('user-2', 'home', 's', 0, x'7b7d', 1); \
         INSERT INTO catalog_discover_activity (user_id, feature, source, used_at) \
         VALUES ('user-2', 'home', 's', 1); \
         INSERT INTO acquire_discovery_batches (id, user_id, name, created_at) \
         VALUES ('batch-2', 'user-2', 'B', 1); \
         INSERT INTO acquire_discovery_batch_items (batch_id, item_key, release_group_mbid, \
         outcome, added_at) VALUES ('batch-2', 'rg', 'rg', 'requested', 1);",
    )
    .unwrap();
    drop(side);
    assert_eq!(
        fx.auth.users.delete("user-2").await.unwrap(),
        UserDeletion::Deleted
    );
    assert_eq!(
        count(
            &fx,
            "SELECT (SELECT COUNT(*) FROM catalog_discover_feedback) \
             + (SELECT COUNT(*) FROM catalog_cached_pages) \
             + (SELECT COUNT(*) FROM catalog_discover_activity) \
             + (SELECT COUNT(*) FROM acquire_discovery_batches) \
             + (SELECT COUNT(*) FROM acquire_discovery_batch_items) \
             + (SELECT COUNT(*) FROM library_play_history WHERE user_id = 'user-2') \
             + (SELECT COUNT(*) FROM catalog_user_play_marks WHERE user_id = 'user-2') \
             + (SELECT COUNT(*) FROM library_user_album_plays WHERE user_id = 'user-2')"
        ),
        0
    );
    assert_eq!(
        count(
            &fx,
            "SELECT (SELECT COUNT(*) FROM library_play_history WHERE user_id = 'admin-1') \
             + (SELECT COUNT(*) FROM library_user_album_plays WHERE user_id = 'admin-1')"
        ),
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_password_cap_holds_under_parallel_creates() {
    let fx = fixture("ap-cap").await;
    fx.auth
        .users
        .insert(user_row("user-1", "ada", Role::User))
        .await
        .unwrap();
    let mut handles = Vec::new();
    for n in 0..services::MAX_ACTIVE_APP_PASSWORDS + 5 {
        let store = fx.auth.app_passwords.clone();
        let row = app_password(
            &format!("ap-{n}"),
            "user-1",
            &format!("s-{n}"),
            &fx.deps.crypto,
        );
        handles.push(tokio::spawn(async move {
            store
                .insert_capped(row, services::MAX_ACTIVE_APP_PASSWORDS)
                .await
        }));
    }
    let mut inserted = 0;
    for handle in handles {
        if handle.await.unwrap().unwrap() {
            inserted += 1;
        }
    }
    assert_eq!(inserted, services::MAX_ACTIVE_APP_PASSWORDS);
}

#[tokio::test]
async fn federated_tokens_are_sealed_at_rest() {
    let fx = fixture("federated").await;
    let profile = FederatedProfile {
        provider_uid: "sub-1".to_owned(),
        display_name: "Ada".to_owned(),
        email: None,
        email_verified: false,
        avatar_url: None,
        token_json: r#"{"access_token":"canary-at-9f27"}"#.to_owned(),
    };
    let user = find_or_create_federated_user(&fx.auth.federated, "oidc", &profile)
        .await
        .unwrap();
    let binding = fx
        .auth
        .federated
        .get_provider("oidc", "sub-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(binding.user_id, user.id);
    let raw: String = fx.runtime().db().one(
        "SELECT provider_data FROM auth_providers WHERE id = ?",
        rusqlite::params![&binding.id],
    );
    assert!(raw.starts_with("v3:") && !raw.contains("canary"), "{raw}");
    assert_eq!(fx.deps.crypto.decrypt(&raw).unwrap(), profile.token_json);
}

/// A new subject from the provider with the account's verified email joins
/// that account, which still names the provider once.
#[tokio::test]
async fn a_second_sign_on_subject_names_its_provider_once() {
    let fx = fixture("federated-two-subjects").await;
    let profile = |uid: &str| FederatedProfile {
        email: Some("ada@example.com".to_owned()),
        email_verified: true,
        ..federated_profile(uid)
    };
    let first = find_or_create_federated_user(&fx.auth.federated, "oidc", &profile("sub-1"))
        .await
        .unwrap();
    let second = find_or_create_federated_user(&fx.auth.federated, "oidc", &profile("sub-2"))
        .await
        .unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(
        fx.deps.users.provider_names(&first.id).await.unwrap(),
        ["oidc"]
    );
}

fn federated_profile(uid: &str) -> FederatedProfile {
    FederatedProfile {
        provider_uid: uid.to_owned(),
        display_name: format!("User {uid}"),
        email: None,
        email_verified: false,
        avatar_url: None,
        token_json: "{}".to_owned(),
    }
}

/// While the boot setup code is required, a federated sign-in must not
/// become the first admin: the create refuses and leaves no rows.
#[tokio::test]
async fn federated_first_admin_is_refused_while_setup_code_is_required() {
    let fx = fixture("federated-setup-code").await;
    let gated = fx
        .auth
        .federated
        .clone()
        .with_first_admin_setup_required(true);
    let profile = federated_profile("sub-1");
    assert_eq!(
        find_or_create_federated_user(&gated, "oidc", &profile).await,
        Err(FederatedError::SetupRequired)
    );
    assert_eq!(count(&fx, "SELECT COUNT(*) FROM auth_users"), 0);
    assert_eq!(count(&fx, "SELECT COUNT(*) FROM auth_providers"), 0);

    fx.auth
        .users
        .insert(user_row("admin-1", "ada", Role::Admin))
        .await
        .unwrap();
    let user = find_or_create_federated_user(&gated, "oidc", &profile)
        .await
        .expect("a later account is not the first admin");
    assert_eq!(user.role, "user");
}

/// Four first sign-ins racing an empty database cannot create an admin
/// while setup's code is required.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_federated_logins_cannot_bypass_setup_code() {
    let fx = fixture("federated-setup-race").await;
    let mut handles = Vec::new();
    for n in 0..4 {
        let store = fx
            .auth
            .federated
            .clone()
            .with_first_admin_setup_required(true);
        handles.push(tokio::spawn(async move {
            let profile = federated_profile(&format!("sub-{n}"));
            find_or_create_federated_user(&store, "oidc", &profile).await
        }));
    }
    for handle in handles {
        assert_eq!(handle.await.unwrap(), Err(FederatedError::SetupRequired));
    }
    assert_eq!(count(&fx, "SELECT COUNT(*) FROM auth_users"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_federated_logins_race_to_exactly_one_admin() {
    let fx = fixture("first-admin").await;
    let mut handles = Vec::new();
    for n in 0..4 {
        let store = fx.auth.federated.clone();
        handles.push(tokio::spawn(async move {
            let profile = FederatedProfile {
                provider_uid: format!("sub-{n}"),
                display_name: format!("User {n}"),
                email: None,
                email_verified: false,
                avatar_url: None,
                token_json: "{}".to_owned(),
            };
            find_or_create_federated_user(&store, "oidc", &profile).await
        }));
    }
    for handle in handles {
        handle.await.unwrap().unwrap();
    }
    assert_eq!(
        count(&fx, "SELECT COUNT(*) FROM auth_users WHERE role = 'admin'"),
        1
    );
}

#[tokio::test]
async fn companion_concurrent_remint_leaves_exactly_one_live_row() {
    let fx = fixture("remint-race").await;
    fx.auth
        .users
        .insert(user_row("user-1", "ada", Role::User))
        .await
        .unwrap();
    let mut handles = Vec::new();
    for n in 0..8u32 {
        let manager = fx.auth.sessions.clone();
        handles.push(tokio::spawn(async move {
            manager
                .replace_companion(
                    "user-1",
                    &tokens::hash_token(&format!("token-{n}")),
                    "phone",
                    TEST_NOW,
                    tokens::expires_at(TEST_NOW),
                )
                .await
        }));
    }
    for handle in handles {
        handle.await.unwrap().unwrap();
    }
    let rows = fx.auth.sessions.list_for_user("user-1").await.unwrap();
    assert_eq!(
        rows.iter()
            .filter(|row| row.kind == UserSessionKind::Companion)
            .count(),
        1
    );
}

/// HIBP range client that counts calls and reports nothing breached.
#[derive(Default)]
struct CountingHibp(std::sync::atomic::AtomicUsize);

impl HibpHttp for CountingHibp {
    fn range<'a>(
        &'a self,
        _prefix: &'a str,
    ) -> BoxFuture<'a, Result<std::collections::HashSet<String>, HibpHttpError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(std::collections::HashSet::new()) })
    }
}

#[tokio::test]
async fn recovery_reset_checks_the_code_first_then_revokes_and_consumes() {
    let fx = fixture("recovery").await;
    let mut deps = fx.deps.clone();
    let hibp = Arc::new(CountingHibp::default());
    deps.screen = HibpScreen::new(hibp.clone(), fx.config.live());
    fx.config
        .save_blocking(SecuritySettings {
            hibp_check: true,
            ..SecuritySettings::default()
        })
        .unwrap();
    deps.users
        .insert(user_row("user-1", "ada", Role::User))
        .await
        .unwrap();
    deps.users
        .insert_local_credential(LocalCredential {
            id: "cred-1".to_owned(),
            user_id: "user-1".to_owned(),
            scheme: "argon2id".to_owned(),
            hash: password_hash().to_owned(),
        })
        .await
        .unwrap();
    fx.auth
        .sessions
        .seed(session_row("sess-1", "user-1", "prior-token", TEST_NOW))
        .await
        .unwrap();
    let reset = |code: &str| PasswordReset {
        username: "ada".to_owned(),
        recovery_code: code.to_owned(),
        new_password: "a brand new password 99".to_owned(),
    };

    // A wrong code fails before the breach screen: the public route cannot
    // be used to drive HIBP lookups.
    assert!(
        services::reset_password(&deps, &reset("WRONG-CODE"))
            .await
            .is_err()
    );
    assert_eq!(hibp.0.load(Ordering::SeqCst), 0);

    let minted = services::admin_mint_recovery_code(&deps, &test_admin("admin-1"), "user-1")
        .await
        .unwrap();
    services::reset_password(&deps, &reset(&minted.recovery_code))
        .await
        .unwrap();
    assert_eq!(hibp.0.load(Ordering::SeqCst), 1);
    assert!(
        deps.sessions
            .list_for_user("user-1")
            .await
            .unwrap()
            .is_empty(),
        "reset kills prior sessions"
    );
    assert_eq!(
        count(&fx, "SELECT COUNT(*) FROM auth_password_recovery_codes"),
        0
    );

    // An account whose local row holds no password (a v2 account carried
    // without one) gets its first password from a host recovery code in
    // that row, which keeps its id.
    deps.users
        .insert(user_row("user-2", "cy", Role::User))
        .await
        .unwrap();
    fx.runtime()
        .db()
        .write(Lane::Foreground, "test.seed", |tx| {
            tx.execute(
                "INSERT INTO auth_providers (id, user_id, provider, provider_uid, created_at) \
                 VALUES ('cred-cy', 'user-2', 'local', 'cy', 1)",
                params![],
            )?;
            tx.execute(
                "INSERT INTO auth_password_recovery_codes (user_id, code_hash, created_at, \
                 expires_at) VALUES ('user-2', 'code-cy', ?1, ?2)",
                params![TEST_NOW * 1000, (TEST_NOW + 600) * 1000],
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .unwrap();
    assert!(
        deps.users
            .complete_recovery_first_password(
                LocalCredential {
                    id: "cred-cy-new".to_owned(),
                    user_id: "user-2".to_owned(),
                    scheme: "argon2id".to_owned(),
                    hash: password_hash().to_owned(),
                },
                "code-cy",
                TEST_NOW,
            )
            .await
            .unwrap()
    );
    assert_eq!(
        count(
            &fx,
            "SELECT COUNT(*) FROM auth_providers WHERE user_id = 'user-2' AND provider = 'local' \
             AND id = 'cred-cy' AND password_hash IS NOT NULL"
        ),
        1,
        "the empty row takes the password in place"
    );
    assert_eq!(
        count(
            &fx,
            "SELECT COUNT(*) FROM auth_providers WHERE user_id = 'user-2'"
        ),
        1
    );
}

#[tokio::test]
async fn oidc_states_consume_once_and_expired_ones_are_swept() {
    let fx = fixture("oidc-states").await;
    fx.runtime()
        .db()
        .write(Lane::Foreground, "test.seed", |tx| {
            tx.execute(
                "INSERT INTO auth_oidc_states (state, created_at, expires_at, code_verifier) \
                 VALUES ('stale', 1577836800000, 1577837400000, 'v')",
                params![],
            )?;
            Ok::<_, droppedneedle_kernel::db::DbError>(())
        })
        .await
        .unwrap();
    let states = &fx.auth.oidc_states;
    states.store_state("state-1", "verifier-1").await.unwrap();
    assert_eq!(
        count(&fx, "SELECT COUNT(*) FROM auth_oidc_states"),
        1,
        "storing a state sweeps expired ones"
    );
    assert_eq!(
        states.consume_state("state-1").await.unwrap().as_deref(),
        Some("verifier-1")
    );
    assert!(states.consume_state("state-1").await.unwrap().is_none());
}
