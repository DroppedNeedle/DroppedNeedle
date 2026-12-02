//! Briefs for the reads every auth repository shares.

use droppedneedle_kernel::db::{Db, DbError, Lane};

/// A person counts as seen by a session used after the time, or an app
/// password used after it, whichever is newer; one seen by neither, or
/// only before it, does not.
#[tokio::test]
async fn seen_since_reads_sessions_and_app_passwords() {
    let db = Db::scratch("auth-seen-since").unwrap();
    db.write(Lane::Foreground, "test.seed", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, created_at) VALUES
                 ('by-session', 'A', 1), ('by-password', 'B', 1), ('old', 'C', 1),
                 ('never', 'D', 1);
             INSERT INTO auth_tokens (id, user_id, token_hash, issued_at, expires_at,
                 last_seen_at, revoked) VALUES
                 ('t1', 'by-session', 'h1', 1, 9000, 5000, 0),
                 ('t2', 'old', 'h2', 1, 9000, 900, 0),
                 ('t3', 'by-password', 'h3', 1, 9000, 800, 0);
             INSERT INTO auth_app_passwords (id, user_id, name, secret_sha256,
                 secret_encrypted, created_at, last_used_at, revoked) VALUES
                 ('p1', 'by-password', 'app', 's1', '', 1, 4000, 0),
                 ('p2', 'old', 'app', 's2', '', 1, NULL, 0);",
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .unwrap();

    assert_eq!(
        super::seen_since(&db, 1000).await.unwrap(),
        ["by-password", "by-session"]
    );
    assert_eq!(super::seen_since(&db, 4500).await.unwrap(), ["by-session"]);
    assert!(super::seen_since(&db, 5000).await.unwrap().is_empty());
}

#[tokio::test]
async fn api_keys_cap_expiry_revoke_demotion_and_sso_creator_fallback() {
    use std::sync::Arc;

    use droppedneedle_kernel::test_support::ManualClock;

    use crate::sqlite::{ApiKeys, AuthDb, NewApiKey, Users};
    use crate::users::models::ApiKeyScope;
    use crate::users::roles::Role;
    use crate::users::stores::RoleChange;

    let db = Db::scratch("auth-api-keys-store").unwrap();
    let clock = Arc::new(ManualClock::at(1_000 * 1_000));
    let auth_db = AuthDb::new(&db, Arc::clone(&clock) as _);
    let keys = ApiKeys::new(&auth_db);
    let users = Users::new(&auth_db);

    db.write(Lane::Foreground, "test.seed", |tx| {
        tx.execute_batch(
            "INSERT INTO auth_users (id, display_name, username, username_display, role, created_at) VALUES
                 ('a1', 'Local Admin', 'alice', 'Alice', 'admin', 1000),
                 ('a2', 'OIDC Admin', NULL, NULL, 'admin', 1000);",
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .unwrap();

    let make = |id: &str, user_id: &str, created_at: i64, expires_at: Option<i64>| NewApiKey {
        id: id.to_owned(),
        user_id: user_id.to_owned(),
        name: format!("Key {id}"),
        key_prefix: format!("dnk_{id}0000"),
        token_hash: format!("hash-{id}"),
        scope: ApiKeyScope::StatsHealth,
        created_at,
        expires_at,
    };

    // Cap = 2: first two succeed, third refused.
    assert!(
        keys.insert_capped(make("k1", "a1", 1_000, Some(1_100)), 1_000, 2)
            .await
            .unwrap()
    );
    assert!(
        keys.insert_capped(make("k2", "a2", 1_001, None), 1_001, 2)
            .await
            .unwrap()
    );
    assert!(
        !keys
            .insert_capped(make("k3", "a1", 1_002, None), 1_002, 2)
            .await
            .unwrap()
    );

    // List orders newest first and resolves SSO-only creator to display_name.
    let listed = keys.list().await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, "k2");
    assert_eq!(listed[0].created_by, "OIDC Admin");
    assert!(!listed[0].expired);
    assert_eq!(listed[1].id, "k1");
    assert_eq!(listed[1].created_by, "Alice");
    assert!(!listed[1].expired);

    // Valid lookup succeeds; seen_since stays untouched by API key usage.
    let valid = keys.lookup_valid("hash-k1", 1_050).await.unwrap().unwrap();
    assert_eq!(valid.id, "k1");
    assert_eq!(valid.scope, ApiKeyScope::StatsHealth);
    assert!(super::seen_since(&db, 0).await.unwrap().is_empty());

    // Advance past k1 expiry: lookup rejects, list marks expired, and active cap opens a slot.
    clock.set(1_200 * 1_000);
    assert!(keys.lookup_valid("hash-k1", 1_200).await.unwrap().is_none());
    let listed = keys.list().await.unwrap();
    assert!(listed.iter().find(|k| k.id == "k1").unwrap().expired);
    assert!(
        keys.insert_capped(make("k3", "a1", 1_200, None), 1_200, 2)
            .await
            .unwrap()
    );

    // Revoke works once, second call returns false.
    assert!(keys.revoke("k3").await.unwrap());
    assert!(!keys.revoke("k3").await.unwrap());
    assert!(keys.lookup_valid("hash-k3", 1_200).await.unwrap().is_none());

    // Demoting a2 revokes a2's keys atomically; re-promoting does NOT resurrect them.
    assert_eq!(
        users.set_role("a2", Role::User).await.unwrap(),
        RoleChange::Changed
    );
    assert!(keys.lookup_valid("hash-k2", 1_200).await.unwrap().is_none());
    assert!(keys.list().await.unwrap().iter().all(|k| k.id != "k2"));
    assert_eq!(
        users.set_role("a2", Role::Admin).await.unwrap(),
        RoleChange::Changed
    );
    assert!(keys.lookup_valid("hash-k2", 1_200).await.unwrap().is_none());
    assert!(keys.list().await.unwrap().iter().all(|k| k.id != "k2"));
}
