//! Discovery batch journey: a batch files real album requests under the
//! normal approval rules in the same write as the batch, skips what
//! someone already asked for, answers a retried create with the batch it
//! made, stays private to its owner, keeps where it was made, and its
//! removal cancels only what it caused and never recycles a plain user's
//! albums, an album the server held before, or one in someone's library.

use droppedneedle_acquire::requests::batches::DiscoveryBatches;
use droppedneedle_acquire::requests::batches::models::{
    BatchOutcome, DiscoveryBatchCreate, DiscoveryBatchItemIn,
};
use droppedneedle_acquire::requests::error::RequestsError;
use droppedneedle_auth::session::store::SessionKind;
use droppedneedle_auth::{Principal, Role};
use droppedneedle_catalog::discover::record::MadeFrom;

use crate::common::auth::test_principal;

const MBID_A: &str = "11111111-1111-4111-8111-111111111111";
const MBID_B: &str = "22222222-2222-4222-8222-222222222222";
const MBID_C: &str = "33333333-3333-4333-8333-333333333333";
const MBID_D: &str = "55555555-5555-4555-8555-555555555555";
const MBID_E: &str = "66666666-6666-4666-8666-666666666666";
const KEY: &str = "44444444-4444-4444-8444-444444444444";

async fn request_rows(db: &droppedneedle_acquire::db::AcquireDb) -> i64 {
    db.write("test.count_requests", |tx| {
        Ok(tx.query_row("SELECT COUNT(*) FROM request_history", [], |row| row.get(0))?)
    })
    .await
    .expect("request count")
}

/// A plain user signed in, as the session gate would hand the handler.
fn user(user_id: &str) -> Principal {
    test_principal(user_id, Role::User, "sess-batches", SessionKind::Standard)
}

fn batch(name: &str, ids: &[&str]) -> DiscoveryBatchCreate {
    DiscoveryBatchCreate {
        name: name.to_owned(),
        source_section: "fresh_releases".to_owned(),
        items: ids
            .iter()
            .map(|id| DiscoveryBatchItemIn {
                musicbrainz_id: (*id).to_owned(),
                artist_id: String::new(),
                title: format!("Album {}", &id[..2]),
                artist_name: "Someone".to_owned(),
            })
            .collect(),
        idempotency_key: None,
        made_from: None,
    }
}

#[tokio::test]
async fn batch_files_requests_and_removal_cancels_only_its_own() {
    let (requests, db, _dispatch) = crate::acquire_requests::requests_state().await;
    for (id, name) in [("u-ada", "Ada"), ("u-bob", "Bob")] {
        db.add_user(id, name, "user").await.expect("user row");
    }
    let batches = DiscoveryBatches::new(&requests);

    // Bob asks for C first; Ada's batch then skips it as a duplicate. A
    // retried create with the same key answers the batch it made and
    // files nothing twice.
    let bobs_ask = DiscoveryBatchCreate {
        idempotency_key: Some(KEY.to_owned()),
        ..batch("Bob's", &[MBID_C])
    };
    let bobs = batches
        .create(&user("u-bob"), &bobs_ask)
        .await
        .expect("bob's batch");
    assert_eq!(bobs.id, KEY);
    let again = batches
        .create(&user("u-bob"), &bobs_ask)
        .await
        .expect("bob's retry");
    assert_eq!(again.id, KEY);
    assert_eq!(batches.list("u-bob").await.expect("bob's list").len(), 1);
    assert_eq!(request_rows(&db).await, 1);
    let adas = batches
        .create(
            &user("u-ada"),
            &DiscoveryBatchCreate {
                made_from: Some(MadeFrom::DiscoverShelf),
                ..batch("", &[MBID_A, MBID_B, MBID_C, MBID_A])
            },
        )
        .await
        .expect("ada's batch");
    assert_eq!(adas.name, "Discovery batch");
    assert_eq!(adas.item_count, 3);
    let outcome = |id: &str| {
        adas.items
            .iter()
            .find(|item| item.musicbrainz_id == id)
            .map(|item| (item.outcome, item.request_status.clone()))
    };
    // A plain user's requests wait for approval, as any request would.
    let waiting = Some("awaiting_approval".to_owned());
    assert_eq!(
        outcome(MBID_A),
        Some((BatchOutcome::Requested, waiting.clone()))
    );
    assert_eq!(
        outcome(MBID_B),
        Some((BatchOutcome::Requested, waiting.clone()))
    );
    assert_eq!(
        outcome(MBID_C),
        Some((BatchOutcome::SkippedDuplicate, waiting.clone()))
    );
    assert_eq!(adas.pending_count, 2);
    // The batch keeps where it was made, and so do the asks it filed.
    let places = db
        .write("test.batch_places", |tx| {
            let mut rows = Vec::new();
            for query in [
                "SELECT user_id || ':' || COALESCE(made_from, '-') \
                 FROM acquire_discovery_batches ORDER BY user_id",
                "SELECT user_id || ':' || COALESCE(made_from, '-') \
                 FROM request_history_requesters ORDER BY user_id, musicbrainz_id_lower",
            ] {
                let found = tx
                    .prepare(query)?
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows.push(found);
            }
            Ok(rows)
        })
        .await
        .expect("places");
    assert_eq!(
        places,
        [
            vec!["u-ada:discover_shelf", "u-bob:-"],
            vec!["u-ada:discover_shelf", "u-ada:discover_shelf", "u-bob:-"],
        ]
    );

    // Only already-owned or already-requested albums: nothing to file.
    assert!(matches!(
        batches
            .create(&user("u-ada"), &batch("Again", &[MBID_C]))
            .await,
        Err(RequestsError::InvalidInput { .. })
    ));

    // Another user's batch reads as missing, and stays out of their list.
    assert!(matches!(
        batches.detail(&user("u-bob"), &adas.id).await,
        Err(RequestsError::NotFound)
    ));
    assert!(matches!(
        batches.remove(&user("u-bob"), &adas.id, true).await,
        Err(RequestsError::NotFound)
    ));
    let listed = batches.list("u-bob").await.expect("bob's list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, bobs.id);

    // Album A lands in the library.
    db.write("test.land_album", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('artist-a', 'Someone', 'someone', 'person', 0, 0);",
        )?;
        Ok(())
    })
    .await
    .expect("artist");
    land(&db, "a", MBID_A).await;

    // Removing Ada's batch cancels her pending request for B, leaves Bob's
    // C alone, and never recycles A: plain users don't recycle albums.
    let removed = batches
        .remove(&user("u-ada"), &adas.id, true)
        .await
        .expect("removal");
    assert_eq!(
        (
            removed.cancelled_requests,
            removed.removed_albums,
            removed.kept
        ),
        (1, 0, 2)
    );
    assert!(batches.list("u-ada").await.expect("ada's list").is_empty());
    let bob = batches
        .detail(&user("u-bob"), &bobs.id)
        .await
        .expect("bob's batch");
    assert_eq!(bob.items[0].request_status, waiting);

    // An admin's batch: the server already holds D, though nothing proves
    // its edition, so D joins their library and is skipped. E is asked for
    // and lands, and Bob keeps it in his own library. Removing the batch
    // with its albums recycles neither.
    db.add_user("u-root", "Root", "admin")
        .await
        .expect("admin row");
    let root = test_principal("u-root", Role::Admin, "sess-root", SessionKind::Standard);
    land(&db, "d", MBID_D).await;
    let roots = batches
        .create(&root, &batch("Root's", &[MBID_D, MBID_E]))
        .await
        .expect("root's batch");
    let d = roots
        .items
        .iter()
        .find(|item| item.musicbrainz_id == MBID_D);
    assert_eq!(
        d.map(|item| item.outcome),
        Some(BatchOutcome::SkippedInLibrary)
    );
    land(&db, "e", MBID_E).await;
    db.write("test.bob_adds_e", |tx| {
        tx.execute_batch(
            "UPDATE auth_users SET library_mode = 'own' WHERE id = 'u-bob'; \
             INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES ('u-bob', 'album-e', 'added', 1);",
        )?;
        Ok(())
    })
    .await
    .expect("bob's add");
    let removed = batches
        .remove(&root, &roots.id, true)
        .await
        .expect("root's removal");
    assert_eq!(
        (removed.removed_albums, removed.waiting, removed.kept),
        (0, 0, 2),
        "neither album goes to the recycle bin"
    );
    assert!(
        batches
            .list("u-root")
            .await
            .expect("root's list")
            .is_empty(),
        "no removal was tried, so nothing is left to retry"
    );
}

/// Album `<n>` of release group `mbid` lands in the library with one song.
async fn land(db: &droppedneedle_acquire::db::AcquireDb, n: &str, mbid: &str) {
    let sql = format!(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at) VALUES \
         ('album-{n}', 'root-1', 'g-{n}', 'Album {n}', 'album {n}', 'artist-a', 'manual', 0, 0); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, decision_source, selected_at) VALUES \
         ('album-{n}', 'musicbrainz', '{mbid}', 'manual', 0); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, ingest_source, imported_at, \
         membership_source) VALUES ('track-{n}', 'album-{n}', 'root-1', '/music/{n}.flac', \
         '{n}.flac', 'hash-{n}', 1, 0, 'stat-{n}', 'One', 'one', 'Album {n}', 'album {n}', \
         'flac', 'scan', 0, 'manual');"
    );
    db.write("test.land_album", move |tx| {
        tx.execute_batch(&sql)?;
        Ok(())
    })
    .await
    .expect("landed album");
}
