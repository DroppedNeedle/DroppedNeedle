//! The candidate pool over a real database and the production builder:
//! from a person's taste rows and the kept facts the pool job stores
//! candidates with their paths and the build's counts, asks no provider,
//! holds to every gate of what a pick may be, keeps a co-credited album,
//! keeps the rows it had while lists are missing, and walks a large ranking
//! only as far as the album lists it waits for. Another person's pool is
//! never touched.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use droppedneedle_catalog::discover::engine::candidate::PathKind;
use droppedneedle_catalog::discover::engine::pool_store;
use droppedneedle_catalog::discover::engine::select::{self, Exposure, Floors, Share};
use droppedneedle_catalog::discover::services::DiscoverDeps;
use droppedneedle_kernel::clock::Clock as _;
use droppedneedle_kernel::db::Db;

use crate::common::Probe;
use crate::common::auth::AuthRig;
use crate::discover_common::{
    DAY, MINUTE, Script, USER, album, albums, build_pool, counted, deps_with as deps, fetched, id,
    insert, list, own, pool_due, stored, taste_artist_sql, taste_build_sql, taste_group_sql,
};

/// user-1's taste build: `seeds` (id, weight, group), `groups` (number,
/// share) and the other artists they know. Each seed's band links are kept
/// as none.
fn taste(seeds: &[(&str, f64, i64)], groups: &[(i64, f64)], known: &[&str], at: i64) -> String {
    let mut rows = taste_build_sql(USER, at, 10, 0, 1, seeds.len(), (None, None));
    for (no, share) in groups {
        rows += &taste_group_sql(USER, *no, &format!("anchor-{no}"), "Anchor", *share);
    }
    for (seed, weight, group) in seeds {
        rows += &taste_artist_sql(
            USER,
            seed,
            &format!("Seed {}", &seed[..8]),
            5,
            0,
            *weight,
            Some(*group),
        );
        rows += &fetched(seed, "band_links", "musicbrainz", "none", at);
    }
    for artist in known {
        rows += &taste_artist_sql(USER, artist, "Known", 1, 0, 0.1, None);
    }
    rows
}

const USERS: &str = "INSERT INTO auth_users (id, display_name, role, created_at) \
     VALUES ('user-1', 'Ada', 'user', 0), ('user-2', 'Bob', 'user', 0); \
     INSERT INTO catalog_discover_pool_builds (user_id, built_at, incomplete, waiting_for, \
     seeds_used, neighbours_found, known_left_out, hubs_left_out, artists_ranked, \
     artists_without_album, new_artist_candidates, source_pick_candidates, gap_candidates, \
     shelf_candidates, fresh_candidates, thread_candidates) \
     VALUES ('user-2', 7, 0, '[]', 1, 1, 0, NULL, 1, 0, 1, 0, 0, 0, 0, 0); \
     INSERT INTO catalog_discover_candidates (user_id, release_group_mbid_lower, \
     rank, kind, title, artist_mbid, artist_name, credited_artist_mbids, \
     support, group_no, group_support) VALUES ('user-2', 'bobs-album', 0, \
     'new_artist', 'Bob''s', 'bobs-artist', 'Bob''s artist', '[]', 1.0, 0, 1.0);";

fn bobs(db: &Db) -> Vec<String> {
    db.column(
        "SELECT user_id || built_at FROM catalog_discover_pool_builds WHERE user_id = 'user-2' \
         UNION ALL SELECT release_group_mbid_lower FROM catalog_discover_candidates \
         WHERE user_id = 'user-2'",
        [],
    )
}

async fn build(deps: &DiscoverDeps) {
    build_pool(deps, USER).await;
}

fn calls(script: &Script) -> usize {
    script.similar_reads.load(Ordering::SeqCst)
        + script.listener_reads.load(Ordering::SeqCst)
        + script.discography_reads.lock().expect("reads").len()
        + script.count_reads.lock().expect("reads").len()
        + script.user_artist_reads.load(Ordering::SeqCst)
        + script.all_time_reads.load(Ordering::SeqCst)
        + script.user_album_reads.load(Ordering::SeqCst)
}

type BuildRow = (bool, i64, i64, i64, Option<i64>, i64, i64, i64);

fn build_row(db: &Db) -> BuildRow {
    db.row(
        "SELECT incomplete, seeds_used, neighbours_found, known_left_out, hubs_left_out, \
         artists_ranked, artists_without_album, new_artist_candidates \
         FROM catalog_discover_pool_builds WHERE user_id = 'user-1'",
        [],
    )
}

fn wanted_lists(db: &Db) -> i64 {
    db.one(
        "SELECT COUNT(*) FROM catalog_fact_fetches WHERE kind = 'albums' \
         AND source = 'musicbrainz' AND wanted_at IS NOT NULL",
        [],
    )
}

/// Two taste groups. Every artist the seeds point at has one album, and
/// each but two is kept out by one gate of what a pick may be: owned,
/// being fetched, hidden, the artist known, the artist turned down, a
/// single, a live set, a demo, and an artist with nothing left. Two kept
/// in: an album two seeds agree on, and a Cult of Luna album with Julie
/// Christmas on it, found through Cult of Luna, whom the person does not
/// know; the same co-credit owned stays out. The job asks no provider. With
/// one seed's list gone the rows stay as they were, the list is wanted and
/// the build says it is incomplete. Gates that move apply when the pool is
/// read. Bob's pool is never touched.
#[tokio::test]
async fn discover_pool_keeps_what_a_pick_may_be_from_kept_facts_alone() {
    let dir = crate::common::ScratchDir::new("discover-pool");
    let rig = AuthRig::new("discover-pool").await;
    let db = rig.platform.db.clone();
    let at = rig.clock().now_ms() - DAY;
    let (s1, s2, s3, julie) = (id(1, 1), id(1, 2), id(1, 3), id(1, 4));
    let names = [
        "agreed",
        "owned",
        "fetching",
        "hidden",
        "known",
        "turned-down",
        "single",
        "live",
        "demo",
        "nothing",
        "cult",
    ];
    let artist = |name: &str| id(2, names.iter().position(|n| *n == name).expect("named"));
    let group = |name: &str| id(3, names.iter().position(|n| *n == name).expect("named"));
    let collab = id(3, 99);

    let mut rows = String::from(USERS);
    rows += &taste(
        &[
            (&s1, 2.0, 0),
            (&s2, 1.0, 0),
            (&s3, 1.5, 1),
            (&julie, 1.0, 1),
        ],
        &[(0, 0.6), (1, 0.4)],
        &[&artist("known")],
        at,
    );
    let pointed = |names: &[&str]| -> Vec<(String, f64)> {
        names
            .iter()
            .enumerate()
            .map(|(n, name)| (artist(name), 100.0 - n as f64))
            .collect()
    };
    rows += &list(
        &s1,
        &pointed(&["agreed", "owned", "fetching", "hidden", "known"]),
        at,
    );
    rows += &list(&s2, &pointed(&["agreed", "turned-down", "single"]), at);
    rows += &list(&s3, &pointed(&["live", "demo", "nothing"]), at);
    rows += &list(&julie, &pointed(&["cult"]), at);
    for name in names {
        rows += &counted(&artist(name), 10_000, at);
        let (primary, secondary) = match name {
            "single" => ("Single", "[]"),
            "live" => ("Album", "[\"Live\"]"),
            "demo" => ("EP", "[\"Demo\"]"),
            _ => ("Album", "[]"),
        };
        let own_group = group(name);
        let kept = match name {
            "nothing" => Vec::new(),
            "cult" => vec![
                album(&own_group, "Album", "[]", &[&artist("cult"), &julie]),
                album(&collab, "Album", "[]", &[&artist("cult"), &julie]),
            ],
            _ => vec![album(&own_group, primary, secondary, &[&artist(name)])],
        };
        rows += &albums(&artist(name), &kept, at);
    }
    rows += &format!(
        "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
         album_title, requested_at, status) VALUES ('{fetching}', '{fetching}', 'Someone', \
         'Wanted', 1, 'pending'); \
         INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
         created_at) VALUES ('user-1', 'album', '{hidden}', 'no', 1), \
         ('user-1', 'artist', '{turned_down}', 'not_artist', 1);",
        fetching = group("fetching"),
        hidden = group("hidden"),
        turned_down = artist("turned-down"),
    );
    insert(&db, rows).await;
    own(&db, &[group("owned"), collab.clone()]).await;
    let bob = bobs(&db);
    let script = Arc::new(Script::default());
    let deps = deps(&rig, &dir, Arc::clone(&script));

    build(&deps).await;
    assert_eq!(calls(&script), 0, "the job asked no provider");
    let (agreed, mariner) = (group("agreed"), group("cult"));
    assert_eq!(stored(&db), [agreed.clone(), mariner.clone()]);
    assert_eq!(
        build_row(&db),
        (false, 4, 11, 1, Some(0), 9, 7, 2),
        "seeds, neighbours, known, hubs, ranked, without an album, candidates"
    );
    let paths: Vec<(String, String, String, Option<String>)> = db.rows(
        "SELECT release_group_mbid_lower, kind, artist_mbid, known_credit_mbid \
         FROM catalog_discover_candidate_paths WHERE user_id = 'user-1' \
         ORDER BY release_group_mbid_lower, path_no",
        [],
    );
    assert_eq!(
        paths,
        [
            (agreed.clone(), "seed".to_owned(), s1.clone(), None),
            (agreed.clone(), "seed".to_owned(), s2.clone(), None),
            (
                mariner.clone(),
                "seed".to_owned(),
                julie.clone(),
                Some(julie.clone())
            ),
        ],
        "one path a pointing seed, strongest first; the known credit noted"
    );
    let groups: Vec<(String, Option<i64>)> = db.rows(
        "SELECT release_group_mbid_lower, group_no FROM catalog_discover_candidates \
         WHERE user_id = 'user-1' ORDER BY rank",
        [],
    );
    assert_eq!(
        groups,
        [(agreed.clone(), Some(0)), (mariner.clone(), Some(1))]
    );

    // s1's list is gone: the rows stay as they were, and the list is wanted.
    insert(
        &db,
        format!(
            "DELETE FROM catalog_artist_neighbours WHERE artist_mbid = '{s1}'; \
             DELETE FROM catalog_fact_fetches WHERE artist_mbid = '{s1}' AND kind = 'neighbours';"
        ),
    )
    .await;
    build(&deps).await;
    assert_eq!(
        stored(&db),
        [agreed.clone(), mariner.clone()],
        "the rows stay"
    );
    assert!(build_row(&db).0, "the build says it is incomplete");
    let wanted: i64 = db.one(
        "SELECT COUNT(*) FROM catalog_fact_fetches WHERE artist_mbid = ?1 \
         AND kind = 'neighbours' AND wanted_at IS NOT NULL",
        [&s1],
    );
    assert_eq!(wanted, 1, "the missing list is wanted");
    assert_eq!(calls(&script), 0, "still nothing asked");

    // What moves is applied as the pool is read.
    let now = rig.clock().now_ms();
    let read = pool_store::ranked(&db, "user-1", now).await.expect("pool");
    assert_eq!(read.len(), 2);
    assert!(read[0].paths.iter().all(|path| path.kind == PathKind::Seed));
    insert(
        &db,
        format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('al-late', 'r1', 'g-late', 'Owned', 'owned', 'a1', 'automatic', 1, 1); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) \
             VALUES ('al-late', 'musicbrainz', '{agreed}', 'manual', 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('t-late', 'al-late', 'r1', \
             '/music/t-late.flac', 't-late.flac', 'h-late', 1, 1, 's-late', 'Song', 'song', \
             'Owned', 'owned', 'flac', 'indexed', 'scan', 1, 'automatic'); \
             INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
             created_at) VALUES ('user-1', 'artist', '{cult}', 'not_artist', 2);",
            cult = artist("cult")
        ),
    )
    .await;
    let read = pool_store::ranked(&db, "user-1", now).await.expect("pool");
    assert!(read.is_empty(), "owned and turned down since: {read:?}");
    assert_eq!(stored(&db).len(), 2, "the rows wait for the next build");

    assert_eq!(bobs(&db), bob, "Bob's pool is untouched");
}

/// A cold build over a ranking of 1,200 artists, none of whose album lists
/// is kept, wants exactly 80 lists and keeps nothing yet. Once they arrive
/// (five artists with nothing to offer) a visit queues the pool again, and
/// that build wants one more list for each of the five.
#[tokio::test]
async fn discover_pool_cold_build_wants_80_lists_then_one_more_for_each_empty() {
    let dir = crate::common::ScratchDir::new("discover-pool-cold");
    let rig = AuthRig::new("discover-pool-cold").await;
    let db = rig.platform.db.clone();
    let at = rig.clock().now_ms() - DAY;
    let seed = id(1, 1);
    let ranked: Vec<(String, f64)> = (0..1_200)
        .map(|n| (id(2, n), 10_000.0 - n as f64))
        .collect();
    let mut rows = String::from(USERS);
    rows += &taste(&[(&seed, 1.0, 0)], &[(0, 1.0)], &[], at);
    rows += &list(&seed, &ranked, at);
    for (artist, _) in &ranked {
        rows += &counted(artist, 1_000, at);
    }
    insert(&db, rows).await;
    let bob = bobs(&db);
    let script = Arc::new(Script::default());
    let deps = deps(&rig, &dir, Arc::clone(&script));

    build(&deps).await;
    assert_eq!(
        wanted_lists(&db),
        80,
        "a cold build wants 80 lists and no more"
    );
    assert!(stored(&db).is_empty());
    let (incomplete, waiting): (bool, i64) = db.row(
        "SELECT incomplete, json_array_length(waiting_for) FROM catalog_discover_pool_builds \
         WHERE user_id = 'user-1'",
        [],
    );
    assert_eq!((incomplete, waiting), (true, 80));
    assert!(!pool_due(&rig).await, "not due while the lists are missing");

    // The 80 lists arrive: the first five have nothing, the rest one album.
    rig.clock().advance(MINUTE);
    let now = rig.clock().now_ms();
    let mut rows = String::new();
    for (n, (artist, _)) in ranked.iter().take(80).enumerate() {
        let groups = id(3, n);
        let kept = if n < 5 {
            Vec::new()
        } else {
            vec![album(&groups, "Album", "[]", &[artist])]
        };
        rows += &albums(artist, &kept, now);
    }
    insert(&db, rows).await;
    assert!(pool_due(&rig).await, "due once they arrive");
    build(&deps).await;
    assert_eq!(wanted_lists(&db), 5, "one more list for each with nothing");
    assert_eq!(stored(&db).len(), 75);
    let wanted: Vec<String> = db.column(
        "SELECT artist_mbid FROM catalog_fact_fetches WHERE kind = 'albums' \
         AND wanted_at IS NOT NULL ORDER BY artist_mbid",
        [],
    );
    let next: Vec<String> = ranked[80..85]
        .iter()
        .map(|(artist, _)| artist.clone())
        .collect();
    assert_eq!(wanted, next, "the next five in the ranking");
    assert_eq!(calls(&script), 0, "the job asked no provider");
    assert_eq!(bobs(&db), bob, "Bob's pool is untouched");
}

/// An artist ListenBrainz counted and found no listeners for has none, and
/// stays under the floor; one not counted yet is not known to be under it,
/// and is selected.
#[tokio::test]
async fn discover_pool_an_artist_counted_with_no_listeners_is_under_the_floor() {
    let dir = crate::common::ScratchDir::new("discover-pool-floor");
    let rig = AuthRig::new("discover-pool-floor").await;
    let db = rig.platform.db.clone();
    let at = rig.clock().now_ms() - DAY;
    let seed = id(1, 1);
    let (none, unread) = (id(2, 1), id(2, 2));
    let (none_album, unread_album) = (id(3, 1), id(3, 2));
    let mut rows = String::from(USERS);
    rows += &taste(&[(&seed, 1.0, 0)], &[(0, 1.0)], &[], at);
    rows += &list(&seed, &[(none.clone(), 100.0), (unread.clone(), 90.0)], at);
    rows += &fetched(&none, "listeners", "listenbrainz", "none", at);
    rows += &albums(&none, &[album(&none_album, "Album", "[]", &[&none])], at);
    rows += &albums(
        &unread,
        &[album(&unread_album, "Album", "[]", &[&unread])],
        at,
    );
    insert(&db, rows).await;
    let deps = deps(&rig, &dir, Arc::new(Script::default()));
    let mut ada_events = rig.platform.events.subscribe(USER);
    let mut bob_events = rig.platform.events.subscribe("user-2");

    build(&deps).await;
    let frame = tokio::time::timeout(std::time::Duration::from_secs(2), ada_events.next())
        .await
        .expect("discover.pool_ready arrives")
        .expect("hub open");
    assert_eq!(frame.name(), "discover.pool_ready");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), bob_events.next())
            .await
            .is_err(),
        "discover.pool_ready is scoped to the pool owner only"
    );
    let listeners: Vec<(String, Option<i64>)> = db.rows(
        "SELECT artist_mbid, artist_listeners FROM catalog_discover_candidates \
         WHERE user_id = 'user-1' ORDER BY artist_mbid",
        [],
    );
    assert_eq!(listeners, [(none.clone(), Some(0)), (unread.clone(), None)]);
    let pool = pool_store::ranked(&db, "user-1", rig.clock().now_ms())
        .await
        .expect("pool");
    let shares = [Share {
        group: 0,
        share: 1.0,
    }];
    let picks = select::select(&pool, 8, &shares, &Exposure::default(), Floors::PROPOSED);
    let chosen: Vec<&str> = picks
        .picks
        .iter()
        .map(|pick| pick.release_group_mbid.as_str())
        .collect();
    assert_eq!(chosen, [unread_album.as_str()]);
}

#[tokio::test]
async fn pool_store_ranked_drops_newly_known_discovery_candidates_but_keeps_fresh() {
    let rig = AuthRig::new("discover-pool-known-recheck").await;
    let db = rig.platform.db.clone();
    let now = rig.clock().now_ms();
    let seed = id(1, 1);
    let known_artist = id(2, 10);
    let unknown_artist = id(2, 11);
    let rg_new = id(3, 1);
    let rg_source = id(3, 2);
    let rg_thread = id(3, 3);
    let rg_fresh = id(3, 4);
    let rg_keep = id(3, 5);
    let mut rows = String::from(USERS);
    rows += &taste(&[(&seed, 1.0, 0)], &[(0, 1.0)], &[&known_artist], now - DAY);
    for (rank, (rg, artist_id, kind, path_kind, source)) in [
        (
            &rg_new,
            &known_artist,
            "new_artist",
            "seed",
            "listenbrainz_labs",
        ),
        (
            &rg_source,
            &known_artist,
            "source_pick",
            "source",
            "listenbrainz",
        ),
        (&rg_thread, &known_artist, "thread", "seed", "musicbrainz"),
        (&rg_fresh, &known_artist, "fresh", "source", "listenbrainz"),
        (
            &rg_keep,
            &unknown_artist,
            "new_artist",
            "seed",
            "listenbrainz_labs",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let rank = rank as i64;
        rows += &format!(
            "INSERT INTO catalog_discover_candidates \
             (user_id, release_group_mbid_lower, rank, kind, title, artist_mbid, artist_name, \
              credited_artist_mbids, primary_type, first_release_date, album_listeners, \
              artist_listeners, support, group_no, group_support) \
             VALUES ('user-1', '{rg}', {rank}, '{kind}', 'Album {kind}', '{artist_id}', 'Artist', \
              '[\"{artist_id}\"]', 'Album', '2026-01-01', 100, 500, 1.0, 0, 1.0); \
             INSERT INTO catalog_discover_candidate_paths \
             (user_id, release_group_mbid_lower, path_no, kind, source, fetched_at, artist_mbid, \
              artist_name, artist_plays, artist_weight, artist_albums_owned, link_strength, \
              link_rank, link_of, named_by_labs, known_credit_mbid, link_closest_new, fact_role, \
              via_mbid, via_name, fact_artist_name) \
             VALUES ('user-1', '{rg}', 0, '{path_kind}', '{source}', {now}, '{seed}', 'Seed', \
              50, 1.0, 1, 0.9, 1, 10, 1, NULL, 0, NULL, NULL, NULL, NULL);"
        );
    }
    insert(&db, rows).await;

    let ranked = pool_store::ranked(&db, "user-1", now)
        .await
        .expect("ranked pool");
    let kept: Vec<&str> = ranked
        .iter()
        .map(|c| c.release_group_mbid.as_str())
        .collect();
    assert_eq!(
        kept,
        vec![rg_fresh.as_str(), rg_keep.as_str()],
        "newly known artist must drop new_artist/source_pick/thread while preserving fresh: {ranked:?}"
    );
}
