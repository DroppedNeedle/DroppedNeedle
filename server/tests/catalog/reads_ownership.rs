//! Owning a release group: the catalog's pages and Discover, and
//! acquisition's want, search, follow and edition reads, give one answer
//! from one definition. A match taken off or withdrawn is never brought
//! back by the files' tags; a guess the tags contradict owns only the group
//! the tags name; an album with no match owns the group all its files name.

use std::collections::HashSet;

use crate::common::ScratchDir;
use droppedneedle_acquire::edition::{EditionBasis, chosen_edition, library_holds};
use droppedneedle_catalog::discover::ownership;
use droppedneedle_catalog::metadata::library::{EditionEvidence, LocalCatalog};
use droppedneedle_kernel::db::DbRuntime;

/// An MBID-shaped release group or release id.
fn mbid(kind: u16, n: u16) -> String {
    format!("0a0b0c0d-{kind:04x}-4000-8000-{n:012x}")
}

fn group(n: u16) -> String {
    mbid(1, n)
}

fn release(n: u16) -> String {
    mbid(2, n)
}

/// The SQL for album `id` (titled `id`) with one indexed file per entry of
/// `tags` naming that release group (`None`: no id in the file), its match
/// row `(group, release)` by identification, and its match flag
/// `(state, reason)`.
fn album(
    id: &str,
    row: Option<(&str, &str)>,
    flag: Option<(&str, &str)>,
    tags: &[Option<&str>],
) -> String {
    let mut sql = format!(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, grouping_source, \
         created_at, updated_at) VALUES ('{id}', 'r1', '{id}', '{id}', '{id}', 'Aurora', \
         'aurora', 'a1', 1994, 'automatic', 1000, 1000);"
    );
    for (n, tag) in tags.iter().enumerate() {
        let tag = tag.map_or("NULL".to_owned(), |tag| format!("'{tag}'"));
        sql.push_str(&format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
             duration_seconds, file_format, availability, ingest_source, imported_at, \
             membership_source, embedded_release_group_mbid) VALUES ('{id}-{n}', '{id}', 'r1', \
             '/m/{id}-{n}.flac', '{id}-{n}.flac', 'h-{id}-{n}', 4000, 1, 's', 'Song {n}', \
             'song {n}', 'Aurora', 'aurora', '{id}', '{id}', 'Aurora', 'aurora', 1, {}, 1994, \
             200.0, 'flac', 'indexed', 'scan', 1000.0, 'automatic', {tag});",
            n + 1
        ));
    }
    if let Some((group, release)) = row {
        sql.push_str(&format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at) \
             VALUES ('{id}', 'musicbrainz', '{group}', '{release}', 'automatic', 1000);"
        ));
    }
    if let Some((state, reason)) = flag {
        sql.push_str(&format!(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             candidates_json, updated_at) VALUES ('{id}', '{state}', '{reason}', '[]', 1000);"
        ));
    }
    sql
}

struct World {
    runtime: DbRuntime,
    /// Declared last so the database closes before the directory goes.
    _scratch: ScratchDir,
}

async fn world(albums: String) -> World {
    let sql = "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
               updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1000, 1000);"
        .to_owned()
        + &albums;
    let dir = ScratchDir::new("reads-ownership");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    runtime
        .db()
        .write(
            droppedneedle_kernel::db::Lane::Foreground,
            "ownership seed",
            move |tx| {
                tx.execute_batch(&sql)
                    .map_err(droppedneedle_kernel::db::DbError::from)
            },
        )
        .await
        .expect("seed runs");
    World {
        runtime,
        _scratch: dir,
    }
}

/// What every reader says of one release group.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Answers {
    /// The wanted watcher, a taskless request, a follower's auto-download
    /// and search ask this.
    holds: bool,
    /// Catalog pages, Discover and radio mark the album owned.
    owned: bool,
    /// The whole owned set Weekly Mix reads.
    in_owned_set: bool,
    /// Discover's charts and queue link to this album.
    discover_links: Option<String>,
    /// The catalog page opens this album.
    page_opens: Option<String>,
    /// The album status view lists these albums.
    status: Vec<String>,
    /// A download of the group is pinned to this release.
    pinned: Option<String>,
    /// The album page's play and quick play open this album.
    plays: Option<String>,
    /// The Download button and the card overlay fetch this album's files.
    downloads: Option<String>,
    /// Discover's Missing Essentials and its mixes count the group as the
    /// library's.
    in_discover_library: bool,
}

async fn answers(world: &World, group: &str) -> Answers {
    let db = world.runtime.db();
    let catalog = LocalCatalog::new(db.clone());
    let asked = [group.to_owned()];
    let set: HashSet<String> = catalog
        .all_owned_release_groups()
        .await
        .expect("owned set")
        .into_iter()
        .collect();
    Answers {
        holds: library_holds(db, group).await.expect("holds"),
        owned: catalog
            .owned_albums(&asked)
            .await
            .expect("owned")
            .contains(group),
        in_owned_set: set.contains(group),
        discover_links: ownership::marks(
            db,
            &droppedneedle_catalog::local::view::LibraryView::everything(),
            &[group],
            &[],
            &[],
        )
        .await
        .expect("discover ownership")
        .albums
        .remove(group)
        .map(|held| held.local_id),
        page_opens: catalog
            .album(group)
            .await
            .expect("page")
            .map(|album| album.title),
        status: droppedneedle_catalog::local::store::LocalCatalog::new(db.clone())
            .status_albums(group)
            .await
            .expect("status"),
        pinned: chosen_edition(db, group)
            .await
            .expect("edition")
            .map(|edition| edition.release_mbid),
        plays: droppedneedle_catalog::local::store::LocalCatalog::new(db.clone())
            .get_album_by_release_group(group)
            .await
            .expect("album by group")
            .map(|album| album.id),
        downloads: droppedneedle_media::stream::local_files::FileCatalog::new(db.clone())
            .album_by_mbid(group)
            .await
            .expect("album files by group"),
        in_discover_library: droppedneedle_catalog::discover::page::library::LibraryReads::new(
            db.clone(),
        )
        .owned_albums(&droppedneedle_catalog::local::view::LibraryView::everything())
        .await
        .expect("discover's library")
        .iter()
        .any(|album| album.release_group_mbid == group),
    }
}

fn owned_by(album: &str) -> Answers {
    Answers {
        holds: true,
        owned: true,
        in_owned_set: true,
        discover_links: Some(album.to_owned()),
        page_opens: Some(album.to_owned()),
        status: vec![album.to_owned()],
        pinned: None,
        plays: Some(album.to_owned()),
        downloads: Some(album.to_owned()),
        in_discover_library: true,
    }
}

fn owned_by_nothing() -> Answers {
    Answers {
        holds: false,
        owned: false,
        in_owned_set: false,
        discover_links: None,
        page_opens: None,
        status: Vec::new(),
        pinned: None,
        plays: None,
        downloads: None,
        in_discover_library: false,
    }
}

// A person took the match off: the files still name the group, but no
// reader counts the album as owning it, so a want stays open.
#[tokio::test]
async fn a_person_detached_album_settles_no_want_and_shows_no_ownership() {
    let g = group(1);
    let world = world(album(
        "al-detached",
        None,
        Some(("unmatched", "DETACHED_BY_PERSON")),
        &[Some(&g), Some(&g)],
    ))
    .await;
    assert_eq!(answers(&world, &g).await, owned_by_nothing());
}

// A recheck withdrew the match: its tags do not bring it back.
#[tokio::test]
async fn a_withdrawn_match_settles_no_want() {
    let g = group(1);
    let world = world(album(
        "al-withdrawn",
        None,
        Some(("unmatched", "IDENTITY_FAILED_RECHECK")),
        &[Some(&g), Some(&g)],
    ))
    .await;
    assert_eq!(answers(&world, &g).await, owned_by_nothing());
}

// A guess outside the group the files name fulfils no want of the group
// it guessed, hides nothing in Discover (Missing Essentials and the mixes
// included), pins no download to its release, and neither plays nor
// downloads by that group.
#[tokio::test]
async fn a_named_group_guess_fulfils_no_want_hides_nothing_and_pins_nothing() {
    let (guessed, named) = (group(1), group(2));
    let world = world(album(
        "al-guess",
        Some((&guessed, &release(1))),
        Some(("unconfirmed", "NAMED_GROUP_DIFFERS")),
        &[Some(&named), Some(&named)],
    ))
    .await;
    assert_eq!(answers(&world, &guessed).await, owned_by_nothing());
}

// The same album owns the group all its files name, and opens there.
#[tokio::test]
async fn a_named_group_guess_counts_for_the_group_its_tags_name() {
    let (guessed, named) = (group(1), group(2));
    let world = world(album(
        "al-guess",
        Some((&guessed, &release(1))),
        Some(("unconfirmed", "NAMED_GROUP_DIFFERS")),
        &[Some(&named), Some(&named)],
    ))
    .await;
    assert_eq!(answers(&world, &named).await, owned_by("al-guess"));
}

// The album views say which album's guess its files contradict, so the
// web UI opens it as its own page rather than the group it guessed.
#[tokio::test]
async fn album_views_name_a_guess_its_files_contradict() {
    let (guessed, named) = (group(1), group(2));
    let world = world(
        album(
            "al-guess",
            Some((&guessed, &release(1))),
            Some(("unconfirmed", "NAMED_GROUP_DIFFERS")),
            &[Some(&named)],
        ) + &album(
            "al-match",
            Some((&named, &release(2))),
            None,
            &[Some(&named)],
        ),
    )
    .await;
    let catalog =
        droppedneedle_catalog::local::store::LocalCatalog::new(world.runtime.db().clone());
    let contradicted = |id: &'static str| {
        let catalog = &catalog;
        async move {
            catalog
                .get_album(id)
                .await
                .expect("album")
                .expect("album exists")
                .guess_contradicted
        }
    };
    assert!(contradicted("al-guess").await);
    assert!(!contradicted("al-match").await);
}

// A doubted guess inside the group still owns it and keeps its edition.
#[tokio::test]
async fn a_same_group_guess_still_owns() {
    let g = group(1);
    let world = world(album(
        "al-weak",
        Some((&g, &release(1))),
        Some(("unconfirmed", "WEAK_MATCH")),
        &[Some(&g)],
    ))
    .await;
    assert_eq!(
        answers(&world, &g).await,
        Answers {
            pinned: Some(release(1)),
            ..owned_by("al-weak")
        }
    );
}

// An album identification has not reached owns the group its files name
// (a file with no id names nothing), and the catalog opens it.
#[tokio::test]
async fn a_tag_only_album_is_owned_and_opens_on_catalog_and_acquire_alike() {
    let g = group(1);
    let world = world(album("al-tags", None, None, &[Some(&g), None])).await;
    assert_eq!(answers(&world, &g).await, owned_by("al-tags"));
}

// A tag-only album with files and a matched copy without files share a
// group: the page opens the tag-only album, so a download of the group is
// pinned to no release, never to the other copy's.
#[tokio::test]
async fn a_download_pins_no_release_when_the_page_opens_a_tag_only_copy() {
    let g = group(1);
    let world = world(
        album("al-tags", None, None, &[Some(&g), Some(&g)])
            + &album("al-no-files", Some((&g, &release(1))), None, &[]),
    )
    .await;
    let said = answers(&world, &g).await;
    assert_eq!(said.page_opens.as_deref(), Some("al-tags"), "{said:?}");
    assert_eq!(said.pinned, None, "{said:?}");
}

// An album with no indexed files, such as one removed to the recycle bin,
// pins no edition and holds no evidence for the catalog. Its manual choice
// takes effect again once its files are put back.
#[tokio::test]
async fn a_removed_album_with_a_manual_edition_pins_nothing_and_holds_no_evidence() {
    let (g, rel) = (group(1), release(1));
    let world = world(
        album("al-removed", Some((&g, &rel)), None, &[Some(&g)])
            + "UPDATE local_album_external_identities SET decision_source = 'manual' \
               WHERE local_album_id = 'al-removed';",
    )
    .await;
    let db = world.runtime.db();
    let catalog = LocalCatalog::new(db.clone());
    let removed = "UPDATE local_tracks SET availability = 'missing' \
                   WHERE local_album_id = 'al-removed';";
    db.write(
        droppedneedle_kernel::db::Lane::Foreground,
        "ownership remove",
        |tx| {
            tx.execute_batch(removed)
                .map_err(droppedneedle_kernel::db::DbError::from)
        },
    )
    .await
    .expect("removal runs");
    assert_eq!(
        chosen_edition(db, &g).await.expect("edition"),
        None,
        "a removed album pins nothing"
    );
    assert_eq!(
        catalog.edition_evidence(&g).await.expect("evidence"),
        EditionEvidence::default(),
        "a removed album holds no evidence"
    );

    let back = "UPDATE local_tracks SET availability = 'indexed' \
                WHERE local_album_id = 'al-removed';";
    db.write(
        droppedneedle_kernel::db::Lane::Foreground,
        "ownership put back",
        |tx| {
            tx.execute_batch(back)
                .map_err(droppedneedle_kernel::db::DbError::from)
        },
    )
    .await
    .expect("put back runs");
    let pinned = chosen_edition(db, &g).await.expect("edition");
    assert_eq!(
        pinned.map(|edition| (edition.release_mbid, edition.basis)),
        Some((rel.clone(), EditionBasis::Manual)),
        "the choice returns with the files"
    );
    assert_eq!(
        catalog
            .edition_evidence(&g)
            .await
            .expect("evidence")
            .chosen_release,
        Some(rel)
    );
}

// One file naming another group leaves the album owning neither.
#[tokio::test]
async fn one_stray_tag_owns_nothing() {
    let (g, stray) = (group(1), group(2));
    let world = world(album("al-mixed", None, None, &[Some(&g), Some(&stray)])).await;
    assert_eq!(answers(&world, &g).await, owned_by_nothing());
    assert_eq!(answers(&world, &stray).await, owned_by_nothing());
}

// Every reader gives one answer in every case, and an owned group always
// opens an album.
#[tokio::test]
async fn acquisition_and_the_catalog_agree_on_every_kind_of_album() {
    let g = |n| group(n);
    let cases = [
        album("al-plain", Some((&g(1), &release(1))), None, &[None]),
        album("al-tags", None, None, &[Some(&g(2)), Some(&g(2))]),
        album("al-mixed", None, None, &[Some(&g(3)), Some(&g(4))]),
        album(
            "al-detached",
            None,
            Some(("unmatched", "DETACHED_BY_PERSON")),
            &[Some(&g(5))],
        ),
        album(
            "al-nothing-found",
            None,
            Some(("unmatched", "NO_CANDIDATE")),
            &[Some(&g(6))],
        ),
        album(
            "al-guess",
            Some((&g(7), &release(7))),
            Some(("unconfirmed", "NAMED_GROUP_DIFFERS")),
            &[Some(&g(8))],
        ),
        album(
            "al-weak",
            Some((&g(9), &release(9))),
            Some(("unconfirmed", "WEAK_MATCH")),
            &[Some(&g(10))],
        ),
        album("al-junk", None, None, &[Some(&g(11)), Some("not-an-id")]),
        album("al-no-files", Some((&g(12), &release(12))), None, &[]),
        album("al-retired", None, None, &[Some(&g(13))])
            + "UPDATE local_albums SET retired_into_album_id = 'al-plain' \
               WHERE id = 'al-retired';",
    ];
    let world = world(cases.concat()).await;
    let mut owned = Vec::new();
    for n in 1..=13 {
        let said = answers(&world, &g(n)).await;
        let all = [
            said.holds,
            said.owned,
            said.in_owned_set,
            said.discover_links.is_some(),
            said.in_discover_library,
        ];
        assert!(
            all.iter().all(|answer| *answer == said.holds),
            "group {n}: {said:?}"
        );
        assert_eq!(said.plays, said.page_opens, "group {n} plays: {said:?}");
        assert_eq!(
            said.downloads,
            said.page_opens.clone().filter(|_| said.holds),
            "group {n} downloads: {said:?}"
        );
        if said.holds {
            assert!(
                said.page_opens.is_some() && !said.status.is_empty(),
                "group {n} opens: {said:?}"
            );
            owned.push(n);
        } else {
            assert_eq!(
                said.pinned, None,
                "unowned group {n} pins no edition: {said:?}"
            );
        }
    }
    assert_eq!(owned, vec![1, 2, 8, 9, 11]);
}

/// Each person's view of one library: every list, its letters and its
/// count, the genres, decades, formats and stats, the rule lists and the
/// marks, for people who see the whole library, the whole less one album,
/// their own three albums, and their own 1,001, over one catalog whose rows
/// are seeded directly. Every answer is held to a model of the catalog in
/// plain Rust, people's requests interleaved over one store, so a total one
/// person's request remembered is never another's.
mod views {
    use std::collections::{BTreeMap, BTreeSet};

    use axum::Router;
    use axum::http::StatusCode;
    use droppedneedle_auth::users::roles::{Role, SessionKind};
    use droppedneedle_auth::{LibraryMode, LibrarySetting};
    use droppedneedle_catalog::local::models::LibraryPlace;
    use droppedneedle_catalog::local::{self, LibraryDeps};
    use serde_json::Value;

    use crate::common::ScratchDir;
    use crate::common::auth::{AuthRig, test_principal, with_test_principal};
    use crate::reads_library::{deps, get, release_document};

    const ALBUMS: usize = 1100;

    /// Which albums a list keeps.
    type AlbumPick = Box<dyn Fn(&Album) -> bool>;
    const LETTERS: &[u8] = b"0abcdefghijklmnopqrstuvwxyz";

    /// One album of the model, `v-al{i:04}`.
    struct Album {
        i: usize,
        title: String,
        artist: usize,
        year: i64,
        format: &'static str,
        tracks: usize,
        rock: bool,
        zydeco: bool,
        guest: Option<usize>,
    }

    fn catalog() -> Vec<Album> {
        (0..ALBUMS)
            .map(|i| Album {
                i,
                title: format!("{} album {i:04}", LETTERS[(i * 7) % 27] as char),
                artist: i % 50,
                year: 1960 + (i % 40) as i64,
                format: ["flac", "mp3", "ogg"][i % 3],
                tracks: 1 + i % 2,
                rock: i % 7 == 0,
                zydeco: i % 60 == 0,
                guest: (i % 11 == 0).then_some((i / 11) % 5),
            })
            .collect()
    }

    fn album_id(i: usize) -> String {
        format!("v-al{i:04}")
    }

    fn artist_name(k: usize) -> String {
        format!("{} artist {k:02}", LETTERS[(k * 5) % 27] as char)
    }

    fn seed_sql(albums: &[Album]) -> String {
        let mut sql = String::from(
            "INSERT INTO auth_users (id, display_name, role, created_at, library_mode, \
             adds_need_approval) VALUES ('u-whole', 'W', 'user', 1, 'whole', 0), \
             ('u-less', 'L', 'user', 1, 'whole', 0), ('u-few', 'F', 'user', 1, 'own', 0), \
             ('u-many', 'M', 'user', 1, 'own', 0), ('u-ask', 'A', 'user', 1, 'own', 1), \
             ('u-admin', 'R', 'admin', 1, 'whole', 0), ('u-none', 'N', 'user', 1, 'own', 0); \
             INSERT INTO acquire_new_release_feed (release_group_mbid_lower, \
             release_group_mbid, artist_mbid_lower, artist_name, title, discovered_at) \
             VALUES ('v-group-1', 'v-group-1', 'v-artist', 'V', 'one', 1);",
        );
        for k in 0..50 {
            let name = artist_name(k);
            sql.push_str(&format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                 updated_at) VALUES ('v-ar{k:02}', '{name}', '{name}', 'person', {k}, {k});"
            ));
        }
        for g in 0..5 {
            sql.push_str(&format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                 updated_at) VALUES ('v-gu{g}', 'guest {g}', 'guest {g}', 'person', 99, 99);"
            ));
        }
        for album in albums {
            let (i, id, k) = (album.i, album_id(album.i), album.artist);
            let (title, name) = (&album.title, artist_name(k));
            sql.push_str(&format!(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_name, album_artist_name_folded, album_artist_id, year, \
                 grouping_source, created_at, updated_at) VALUES ('{id}', 'r1', '{id}', \
                 '{title}', '{title}', '{name}', '{name}', 'v-ar{k:02}', {}, 'automatic', \
                 {}, 1); INSERT INTO local_album_artists (local_album_id, position, \
                 local_artist_id, role) VALUES ('{id}', 0, 'v-ar{k:02}', 'main');",
                album.year,
                1000 + i,
            ));
            for n in 0..album.tracks {
                let song = format!("{} song {i:04} {n}", LETTERS[(i + n) % 27] as char);
                sql.push_str(&format!(
                    "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
                     relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, \
                     title, title_folded, artist_name, artist_name_folded, album_title, \
                     album_title_folded, album_artist_name, album_artist_name_folded, \
                     disc_number, track_number, year, duration_seconds, file_format, \
                     availability, ingest_source, imported_at, membership_source) VALUES \
                     ('v-t{i:04}-{n}', '{id}', 'r1', '/m/{i}-{n}', '{i}-{n}', 'h{i}-{n}', 100, \
                     1, 's', '{song}', '{song}', '{name}', '{name}', '{title}', '{title}', \
                     '{name}', '{name}', 1, {}, {}, 200.0, '{}', 'indexed', 'scan', {}, \
                     'automatic'); INSERT INTO local_track_artists (local_track_id, position, \
                     local_artist_id, role) VALUES ('v-t{i:04}-{n}', 0, 'v-ar{k:02}', 'main');",
                    n + 1,
                    album.year,
                    album.format,
                    1000 + i,
                ));
                let genres = [(album.rock, "Rock"), (album.zydeco, "Zydeco")];
                for (position, (_, genre)) in genres.iter().filter(|(on, _)| *on).enumerate() {
                    sql.push_str(&format!(
                        "INSERT INTO local_track_genres (local_track_id, position, name, \
                         folded_name, source) VALUES ('v-t{i:04}-{n}', {position}, '{genre}', \
                         '{}', 'local');",
                        genre.to_lowercase()
                    ));
                }
            }
            if let Some(g) = album.guest {
                sql.push_str(&format!(
                    "INSERT INTO local_track_artists (local_track_id, position, \
                     local_artist_id, role) VALUES ('v-t{i:04}-0', 1, 'v-gu{g}', 'guest');"
                ));
            }
        }
        // An album whose file is gone and one merged away, both in every
        // own library: neither is listed or counted.
        sql.push_str(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, \
             grouping_source, created_at, updated_at) VALUES \
             ('v-empty', 'r1', 'v-empty', 'a empty', 'a empty', 'x', 'x', 'v-ar00', 1970, \
             'automatic', 5000, 1), \
             ('v-gone', 'r1', 'v-gone', 'a gone', 'a gone', 'x', 'x', 'v-ar00', 1970, \
             'automatic', 5000, 1); \
             UPDATE local_albums SET retired_into_album_id = 'v-al0001' WHERE id = 'v-gone'; \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
             duration_seconds, file_format, availability, ingest_source, imported_at, \
             membership_source) VALUES ('v-gone-t', 'v-empty', 'r1', '/m/gone', 'gone', \
             'hgone', 1, 1, 's', 'a gone', 'a gone', 'x', 'x', 'a empty', 'a empty', 'x', \
             'x', 1, 1, 1970, 1.0, 'flac', 'missing', 'scan', 1, 'automatic');",
        );
        let mut rows = |user: &str, albums: &mut dyn Iterator<Item = usize>, state: &str| {
            for i in albums {
                sql.push_str(&format!(
                    "INSERT INTO library_user_albums (user_id, local_album_id, state, \
                     changed_at) VALUES ('{user}', '{}', '{state}', {});",
                    album_id(i),
                    1000 + i
                ));
            }
        };
        rows("u-less", &mut [0].into_iter(), "removed");
        rows("u-few", &mut [0, 1, 77].into_iter(), "added");
        rows("u-many", &mut (99..ALBUMS), "added");
        rows("u-ask", &mut [2].into_iter(), "added");
        rows("u-ask", &mut [1].into_iter(), "asked");
        // Each person keeps album 0 for later and follows album 1's artist.
        for user in ["u-whole", "u-less", "u-few", "u-many", "u-none"] {
            sql.push_str(&format!(
                "INSERT INTO catalog_later_albums (user_id, release_group_mbid_lower, \
                 release_group_mbid, title, artist_name, added_at) VALUES \
                 ('{user}', 'v-group-0', 'v-group-0', 'zero', 'V', 1); \
                 INSERT INTO acquire_followed_artists (user_id, artist_mbid, \
                 artist_mbid_lower, artist_name, followed_at, updated_at) VALUES \
                 ('{user}', 'v-artist', 'v-artist', 'V', 1, 1);"
            ));
        }
        for user in ["u-few", "u-many"] {
            for noise in ["v-empty", "v-gone"] {
                sql.push_str(&format!(
                    "INSERT INTO library_user_albums (user_id, local_album_id, state, \
                     changed_at) VALUES ('{user}', '{noise}', 'added', 9000);"
                ));
            }
        }
        for user in ["u-whole", "u-less", "u-few", "u-many", "u-ask", "u-admin"] {
            for i in [0, 1, 77, 500, 1000] {
                sql.push_str(&format!(
                    "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, \
                     created_at) VALUES ('{user}', 'album', '{}', {i}), \
                     ('{user}', 'track', 'v-t{i:04}-0', {i});",
                    album_id(i)
                ));
            }
            for (i, stars) in [(1, 5), (500, 4), (77, 2)] {
                sql.push_str(&format!(
                    "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, \
                     rated_at) VALUES ('{user}', 'album', '{}', {stars}, 1), \
                     ('{user}', 'track', 'v-t{i:04}-0', {stars}, 1);",
                    album_id(i)
                ));
            }
            sql.push_str(&format!(
                "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
                 VALUES ('{user}', 'artist', 'v-ar27', 1), ('{user}', 'artist', 'v-ar00', 2), \
                 ('{user}', 'artist', 'v-ar-gone', 3), ('{user}', 'track', 'v-t-gone', 3); \
                 INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, \
                 rated_at) VALUES ('{user}', 'artist', 'v-ar01', 4, 1);"
            ));
        }
        // Copies 0 and 1 are identified, 0 on an edition of three tracks.
        for i in [0, 1] {
            sql.push_str(&format!(
                "INSERT INTO local_album_external_identities (local_album_id, provider, \
                 release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
                 ('{}', 'musicbrainz', 'v-group-{i}', 'v-release-{i}', 'manual', 1);",
                album_id(i)
            ));
        }
        sql
    }

    /// Someone asking: their account, how they sign in, what they see.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Who {
        Whole,
        Less,
        Few,
        Many,
        /// An own library with nothing in it.
        None,
    }

    impl Who {
        const ALL: [Self; 4] = [Self::Few, Self::Whole, Self::Less, Self::Many];

        fn id(self) -> &'static str {
            match self {
                Self::Whole => "u-whole",
                Self::Less => "u-less",
                Self::Few => "u-few",
                Self::Many => "u-many",
                Self::None => "u-none",
            }
        }

        fn mode(self) -> LibraryMode {
            match self {
                Self::Whole | Self::Less => LibraryMode::Whole,
                Self::Few | Self::Many | Self::None => LibraryMode::Own,
            }
        }

        /// Whether their library shows album `i`.
        fn sees(self, i: usize) -> bool {
            match self {
                Self::Whole => true,
                Self::Less => i != 0,
                Self::Few => [0, 1, 77].contains(&i),
                Self::Many => i >= 99,
                Self::None => false,
            }
        }
    }

    fn router(deps: &LibraryDeps, user: &str, role: Role, mode: LibraryMode, wait: bool) -> Router {
        let principal = test_principal(user, role, "sess-1", SessionKind::Standard)
            .with_library(LibrarySetting::from_stored(mode, wait));
        with_test_principal(
            local::routes().with_state(deps.clone()).into_router(),
            principal,
        )
    }

    async fn read(router: Router, path: &str) -> Value {
        let (status, body) = get(router, path).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }

    /// Every item of a list, page after page, and its total.
    async fn walk(app: impl Fn() -> Router, path: &str) -> (Vec<Value>, u64) {
        let joiner = if path.contains('?') { '&' } else { '?' };
        let mut items = Vec::new();
        let mut url = format!("{path}{joiner}limit=200");
        loop {
            let page = read(app(), &url).await;
            items.extend(page["items"].as_array().expect("items").iter().cloned());
            let total = page["total"].as_u64().expect("total");
            match page["next"].as_str() {
                Some(next) => url = format!("{path}{joiner}limit=200&after={next}"),
                None => return (items, total),
            }
        }
    }

    fn ids(items: &[Value]) -> Vec<String> {
        items
            .iter()
            .map(|item| item["id"].as_str().expect("id").to_owned())
            .collect()
    }

    /// What a letter index counts per letter key.
    fn letter_of(text: &str) -> String {
        match text.chars().next() {
            Some(c) if c.is_ascii_lowercase() => c.to_ascii_uppercase().to_string(),
            Some(c) if c > 'z' => "other".to_owned(),
            _ => "#".to_owned(),
        }
    }

    async fn letters(app: Router, path: &str) -> BTreeMap<String, u64> {
        read(app, path).await["letters"]
            .as_array()
            .expect("letters")
            .iter()
            .map(|bucket| {
                let key = bucket["key"].as_str().expect("key").to_owned();
                (key, bucket["count"].as_u64().expect("count"))
            })
            .collect()
    }

    fn tally<'a>(names: impl Iterator<Item = &'a str>) -> BTreeMap<String, u64> {
        let mut counted = BTreeMap::new();
        for name in names {
            *counted.entry(letter_of(name)).or_default() += 1;
        }
        counted
    }

    async fn post(app: Router, path: &str, body: Value) -> (StatusCode, Value) {
        send(app, "POST", path, body).await
    }

    async fn send(app: Router, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        use tower::ServiceExt as _;
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .method(method)
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .expect("request builds"),
            )
            .await
            .expect("router answers");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body reads");
        (
            status,
            serde_json::from_slice(&bytes).expect("body is json"),
        )
    }

    /// What a track search matches against: its title, artist and album.
    fn track_text(a: &Album, n: usize) -> String {
        let song = format!("{} song {:04} {n}", LETTERS[(a.i + n) % 27] as char, a.i);
        format!("{song} {} {}", artist_name(a.artist), a.title)
    }

    /// The Subsonic and Jellyfin reads of `who`'s library hold only what it
    /// shows: lists in a catalog order and a play-history order, random and
    /// filtered pages, artists, years, ids read back, and the key their
    /// `lastModified` moves with.
    async fn player_apps_keep_the_library(
        player: &local::store::LocalCatalog,
        who: Who,
        view: &local::view::LibraryView,
        albums: &[Album],
    ) {
        use local::player::{AlbumOrder, AlbumQuery, OrderKey, TrackOrder, TrackQuery};
        use local::stores::{ArtistScope, ArtistSort};
        let shown: Vec<&Album> = albums.iter().filter(|a| who.sees(a.i)).collect();
        let want: BTreeSet<String> = shown.iter().map(|a| album_id(a.i)).collect();
        let songs: usize = shown.iter().map(|a| a.tracks).sum();
        let listened = AlbumQuery {
            listener: Some(who.id().to_owned()),
            ..AlbumQuery::default()
        };
        for (query, order) in [
            (AlbumQuery::default(), AlbumOrder::Title),
            (listened, AlbumOrder::By(OrderKey::LastPlayed, true)),
        ] {
            let (page, total) = player
                .albums(view, &query, order, 5000, 0)
                .await
                .expect("player albums");
            let got: BTreeSet<String> = page.into_iter().map(|a| a.record.id).collect();
            assert_eq!(
                (got, total),
                (want.clone(), want.len() as u64),
                "{who:?} {order:?}"
            );
        }
        let album_of = |id: &str| -> String { format!("v-al{}", &id[3..7]) };
        let (tracks, total) = player
            .tracks(view, &TrackQuery::default(), TrackOrder::Natural, 5000, 0)
            .await
            .expect("player tracks");
        assert_eq!(
            (tracks.len(), total),
            (songs, songs as u64),
            "{who:?} tracks"
        );
        assert!(
            tracks.iter().all(|t| want.contains(&album_of(&t.id))),
            "{who:?}"
        );
        let drawn = player
            .track_page(view, &TrackQuery::default(), TrackOrder::Random, 50, 0)
            .await
            .expect("random tracks");
        assert_eq!(drawn.len(), songs.min(50), "{who:?} random");
        assert!(
            drawn.iter().all(|t| want.contains(&album_of(&t.id))),
            "{who:?}"
        );
        let rock = TrackQuery {
            genre: Some("Rock".to_owned()),
            ..TrackQuery::default()
        };
        let rock = player
            .track_page(view, &rock, TrackOrder::Album, 5000, 0)
            .await
            .expect("genre tracks");
        let rock_songs: usize = shown.iter().filter(|a| a.rock).map(|a| a.tracks).sum();
        assert_eq!(rock.len(), rock_songs, "{who:?} rock");
        let leads: BTreeSet<String> = shown
            .iter()
            .map(|a| format!("v-ar{:02}", a.artist))
            .collect();
        let named: BTreeSet<String> = player
            .album_artist_page(view, None, false, 500, 0)
            .await
            .expect("album artists")
            .into_iter()
            .map(|artist| artist.id)
            .collect();
        assert_eq!(named, leads, "{who:?} album artists");
        let (listed, total, _, _) = player
            .list_artists(
                view,
                ArtistScope::AlbumArtists,
                None,
                ArtistSort::Name,
                false,
                500,
                0,
            )
            .await
            .expect("artists at an offset");
        let listed: BTreeSet<String> = listed.into_iter().map(|artist| artist.id).collect();
        assert_eq!(
            (listed, total),
            (leads.clone(), leads.len() as u64),
            "{who:?}"
        );
        let years: BTreeSet<i64> = shown.iter().map(|a| a.year).collect();
        let got: BTreeSet<i64> = player
            .album_years(view)
            .await
            .expect("years")
            .into_iter()
            .collect();
        assert_eq!(got, years, "{who:?} years");
        let asked: Vec<String> = [0, 1, 2, 77, 99, 500].map(album_id).to_vec();
        let kept: BTreeSet<String> = player
            .albums_by_ids(view, view, &asked)
            .await
            .expect("albums by id")
            .into_iter()
            .map(|a| a.record.id)
            .collect();
        let want_kept: BTreeSet<String> = asked
            .iter()
            .filter(|id| want.contains(*id))
            .cloned()
            .collect();
        assert_eq!(kept, want_kept, "{who:?} albums by id");
        let (_, key) = player.revision_of(view).await.expect("change key");
        assert_eq!(
            key.is_empty(),
            matches!(who, Who::Whole),
            "{who:?} change key"
        );
    }

    fn rules(json: &str) -> String {
        url::form_urlencoded::byte_serialize(json.as_bytes()).collect()
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn each_person_sees_their_own_library() {
        let albums = catalog();
        let dir = ScratchDir::new("library-views");
        let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
        let sql = seed_sql(&albums);
        runtime
            .db()
            .write(
                droppedneedle_kernel::db::Lane::Foreground,
                "views",
                move |tx| {
                    tx.execute_batch(&sql)
                        .map_err(droppedneedle_kernel::db::DbError::from)
                },
            )
            .await
            .expect("seed runs");
        let store = droppedneedle_library::identify::sqlite::SqliteIdentifyStore::new(
            runtime.db().clone(),
            std::sync::Arc::new(droppedneedle_kernel::test_support::ManualClock::at(1)),
        );
        store
            .save_release(
                &release_document(
                    "v-release-0",
                    "v-group-0",
                    &albums[0].title,
                    &artist_name(0),
                    &["0 song 0000 0", "a song 0000 1", "b song 0000 2"],
                    &[],
                ),
                droppedneedle_kernel::db::Lane::Foreground,
            )
            .expect("edition kept");
        let rig = AuthRig::new("library-views").await;
        let shared = deps(&rig, runtime.db(), None);
        let as_who = |who: Who| {
            let shared = shared.clone();
            move || router(&shared, who.id(), Role::User, who.mode(), false)
        };

        // Albums: each filter and rule, by view, with letters and totals.
        let picks: Vec<(&str, AlbumPick)> = vec![
            ("", Box::new(|_| true)),
            ("sort=date_added&order=desc", Box::new(|_| true)),
            ("sort=year", Box::new(|_| true)),
            ("sort=artist", Box::new(|_| true)),
            ("sort=random", Box::new(|_| true)),
            ("genre=Zydeco", Box::new(|a| a.zydeco)),
            ("genre=Rock", Box::new(|a| a.rock)),
            ("decade=1970", Box::new(|a| (1970..1980).contains(&a.year))),
            ("formats=flac", Box::new(|a| a.format == "flac")),
            ("lossless=false", Box::new(|a| a.format != "flac")),
            ("min_tracks=2", Box::new(|a| a.tracks == 2)),
            ("q=album%2000", Box::new(|a| a.i < 100)),
            ("artist_id=v-ar03", Box::new(|a| a.artist == 3)),
            (
                "favorites=true",
                Box::new(|a| [0, 1, 77, 500, 1000].contains(&a.i)),
            ),
            ("rating=4", Box::new(|a| [1, 500].contains(&a.i))),
            ("missing_tracks=true", Box::new(|a| a.i == 0)),
        ];
        let zydeco_or_favourite = rules(
            r#"{"match":"any","rules":[{"field":"genre","op":"is","value":"Zydeco"},{"field":"favorite","value":true}]}"#,
        );
        let years = rules(
            r#"{"match":"all","rules":[{"field":"year","op":"between","min":1965,"max":1966}]}"#,
        );
        let mut picks = picks;
        let rule_pick: AlbumPick = Box::new(|a| a.zydeco || [0, 1, 77, 500, 1000].contains(&a.i));
        let year_pick: AlbumPick = Box::new(|a| (1965..=1966).contains(&a.year));
        let rule_path = format!("rule_group={zydeco_or_favourite}");
        let year_path = format!("rule_group={years}");
        picks.push((rule_path.as_str(), rule_pick));
        picks.push((year_path.as_str(), year_pick));
        for (query, keeps) in &picks {
            for view in ["mine", "server", "not_mine"] {
                for who in Who::ALL {
                    // Everyone's list is the same for all; one person's marks
                    // on it are enough.
                    if view == "server" && !matches!(who, Who::Few) {
                        continue;
                    }
                    let kept = |a: &Album| {
                        keeps(a)
                            && match view {
                                "mine" => who.sees(a.i),
                                "not_mine" => !who.sees(a.i),
                                _ => true,
                            }
                    };
                    let path = format!("/api/v3/library/albums?view={view}&{query}");
                    let (items, total) = walk(as_who(who), &path).await;
                    let got: BTreeSet<String> = ids(&items).into_iter().collect();
                    let want: BTreeSet<String> = albums
                        .iter()
                        .filter(|a| kept(a))
                        .map(|a| album_id(a.i))
                        .collect();
                    assert_eq!(got, want, "{who:?} {path}");
                    assert_eq!(total, want.len() as u64, "{who:?} {path}: total");
                    assert_eq!(items.len(), want.len(), "{who:?} {path}: no row twice");
                    for item in &items {
                        let i: usize = item["id"].as_str().unwrap()[4..].parse().unwrap();
                        let place = if who.sees(i) { "yours" } else { "on_server" };
                        assert_eq!(item["place"], place, "{who:?} {path}");
                    }
                    if query.is_empty() {
                        let mut order: Vec<&Album> = albums.iter().filter(|a| kept(a)).collect();
                        order.sort_by(|a, b| a.title.cmp(&b.title).then(a.i.cmp(&b.i)));
                        let order: Vec<String> = order.iter().map(|a| album_id(a.i)).collect();
                        assert_eq!(ids(&items), order, "{who:?} {path}: name order");
                    }
                    if query.starts_with("sort=date_added") {
                        let newest: Vec<usize> = items
                            .iter()
                            .map(|item| item["id"].as_str().unwrap()[4..].parse().unwrap())
                            .collect();
                        assert!(
                            newest.windows(2).all(|two| two[0] > two[1]),
                            "{who:?} {path}"
                        );
                    }
                    if query.is_empty() || query.starts_with("genre") || query.starts_with("rule") {
                        let path = format!("/api/v3/library/albums/letters?view={view}&{query}");
                        let want =
                            tally(albums.iter().filter(|a| kept(a)).map(|a| a.title.as_str()));
                        assert_eq!(letters(as_who(who)(), &path).await, want, "{who:?} {path}");
                    }
                }
            }
        }

        // Tracks.
        type TrackPick = Box<dyn Fn(&Album, usize) -> bool>;
        let track_picks: Vec<(String, TrackPick)> = vec![
            (String::new(), Box::new(|_, _| true)),
            ("sort=artist".into(), Box::new(|_, _| true)),
            ("sort=album".into(), Box::new(|_, _| true)),
            ("sort=random".into(), Box::new(|_, _| true)),
            ("genre=Zydeco".into(), Box::new(|a, _| a.zydeco)),
            ("genre=Rock".into(), Box::new(|a, _| a.rock)),
            ("formats=flac".into(), Box::new(|a, _| a.format == "flac")),
            (
                "q=song%2000".into(),
                Box::new(|a, n| track_text(a, n).contains("00")),
            ),
            (
                "q=00".into(),
                Box::new(|a, n| track_text(a, n).contains("00")),
            ),
            ("album_id=v-al0077".into(), Box::new(|a, _| a.i == 77)),
            (
                "artist_id=v-gu1".into(),
                Box::new(|a, n| n == 0 && a.guest == Some(1)),
            ),
            (
                "favorites=true".into(),
                Box::new(|a, n| n == 0 && [0, 1, 77, 500, 1000].contains(&a.i)),
            ),
            ("rating=5".into(), Box::new(|a, n| n == 0 && a.i == 1)),
            (
                format!("rule_group={years}"),
                Box::new(|a, _| (1965..=1966).contains(&a.year)),
            ),
        ];
        for (query, keeps) in &track_picks {
            for view in ["mine", "not_mine"] {
                for who in Who::ALL {
                    let path = format!("/api/v3/library/tracks?view={view}&{query}");
                    let (items, total) = walk(as_who(who), &path).await;
                    let got: BTreeSet<String> = ids(&items).into_iter().collect();
                    let want: BTreeSet<String> = albums
                        .iter()
                        .filter(|a| who.sees(a.i) == (view == "mine"))
                        .flat_map(|a| {
                            (0..a.tracks)
                                .filter(|n| keeps(a, *n))
                                .map(|n| format!("v-t{:04}-{n}", a.i))
                        })
                        .collect();
                    assert_eq!(got, want, "{who:?} {path}");
                    assert_eq!(total, want.len() as u64, "{who:?} {path}: total");
                    if query.is_empty() || query.starts_with("sort=artist") {
                        let path = format!("/api/v3/library/tracks/letters?view={view}&{query}");
                        let got = letters(as_who(who)(), &path).await;
                        let sum: u64 = got.values().sum();
                        assert_eq!(sum, want.len() as u64, "{who:?} {path}");
                    }
                }
            }
        }

        // Artists: who leads and appears on the albums each view keeps.
        for who in Who::ALL {
            for view in ["mine", "not_mine"] {
                let kept: Vec<&Album> = albums
                    .iter()
                    .filter(|a| who.sees(a.i) == (view == "mine"))
                    .collect();
                let mut led: BTreeMap<String, (u64, u64)> = BTreeMap::new();
                for a in &kept {
                    let entry = led.entry(format!("v-ar{:02}", a.artist)).or_default();
                    entry.0 += 1;
                    entry.1 += a.tracks as u64;
                }
                let mut appears: BTreeMap<String, u64> = BTreeMap::new();
                for a in kept.iter().filter_map(|a| a.guest) {
                    *appears.entry(format!("v-gu{a}")).or_default() += 1;
                }
                for (query, want) in [
                    (
                        "",
                        led.keys()
                            .chain(appears.keys())
                            .cloned()
                            .collect::<BTreeSet<_>>(),
                    ),
                    ("scope=album_artists", led.keys().cloned().collect()),
                    ("scope=contributors", appears.keys().cloned().collect()),
                    (
                        "sort=album_count&order=desc",
                        led.keys().chain(appears.keys()).cloned().collect(),
                    ),
                    (
                        "sort=date_added",
                        led.keys().chain(appears.keys()).cloned().collect(),
                    ),
                    (
                        "min_tracks=40",
                        led.iter()
                            .filter(|(_, (_, t))| *t >= 40)
                            .map(|(id, _)| id.clone())
                            .collect(),
                    ),
                    (
                        "favorites=true",
                        ["v-ar00", "v-ar27"]
                            .iter()
                            .map(|id| (*id).to_owned())
                            .filter(|id| led.contains_key(id))
                            .collect(),
                    ),
                    (
                        "rating=4",
                        ["v-ar01"]
                            .iter()
                            .map(|id| (*id).to_owned())
                            .filter(|id| led.contains_key(id))
                            .collect(),
                    ),
                ] {
                    let path = format!("/api/v3/library/artists?view={view}&{query}");
                    let (items, total) = walk(as_who(who), &path).await;
                    let got: BTreeSet<String> = ids(&items).into_iter().collect();
                    assert_eq!(got, want, "{who:?} {path}");
                    assert_eq!(total, want.len() as u64, "{who:?} {path}: total");
                    for item in &items {
                        let id = item["id"].as_str().unwrap();
                        let (count, _) = led.get(id).copied().unwrap_or_default();
                        assert_eq!(item["album_count"], count, "{who:?} {path} {id}");
                        let appearances = appears.get(id).copied().unwrap_or_default();
                        assert_eq!(
                            item["appearance_album_count"], appearances,
                            "{who:?} {path} {id}"
                        );
                    }
                    if query.starts_with("sort=album_count") {
                        let counts: Vec<u64> = items
                            .iter()
                            .map(|item| item["album_count"].as_u64().unwrap())
                            .collect();
                        assert!(
                            counts.windows(2).all(|two| two[0] >= two[1]),
                            "{who:?} {path}"
                        );
                    }
                    if query.is_empty() {
                        let page = read(as_who(who)(), &path).await;
                        assert_eq!(
                            page["album_artist_total"],
                            led.len() as u64,
                            "{who:?} {path}"
                        );
                        assert_eq!(
                            page["contributor_total"],
                            appears.len() as u64,
                            "{who:?} {path}"
                        );
                        let path = format!("/api/v3/library/artists/letters?view={view}");
                        let got: u64 = letters(as_who(who)(), &path).await.values().sum();
                        assert_eq!(got, want.len() as u64, "{who:?} {path}");
                    }
                }
            }
            // Offsets (few-removal single-statement, Members offset, and key_at)
            // plus cursor continuation across all 8 track sorts (including
            // mixed-direction desc album/artist) and album name order.
            for view in ["mine", "not_mine"] {
                for sort_q in [
                    "sort=title&order=asc",
                    "sort=title&order=desc",
                    "sort=date_added&order=asc",
                    "sort=date_added&order=desc",
                    "sort=album&order=asc",
                    "sort=album&order=desc",
                    "sort=artist&order=asc",
                    "sort=artist&order=desc",
                ] {
                    let base = format!("/api/v3/library/tracks?view={view}&{sort_q}");
                    let (full, total) = walk(as_who(who), &base).await;
                    let full_ids = ids(&full);
                    assert_eq!(full_ids.len() as u64, total, "{who:?} {base}");
                    let len = full_ids.len();
                    for off in [1, 63, 64, 65, 100, 333, 1000, 3000, len, len + 5] {
                        let page =
                            read(as_who(who)(), &format!("{base}&limit=7&offset={off}")).await;
                        let page_ids = ids(page["items"].as_array().unwrap());
                        let want_end = (off + 7).min(len);
                        let want = if off >= len {
                            &[][..]
                        } else {
                            &full_ids[off..want_end]
                        };
                        assert_eq!(page_ids, want, "{who:?} {base} offset={off}");
                        if let Some(next) = page["next"].as_str() {
                            let next_page =
                                read(as_who(who)(), &format!("{base}&limit=7&after={next}")).await;
                            let next_end = (want_end + 7).min(len);
                            assert_eq!(
                                ids(next_page["items"].as_array().unwrap()),
                                &full_ids[want_end..next_end],
                                "{who:?} {base} after offset={off}"
                            );
                        }
                    }
                }
                // Album few-removal offset path and cursor continuation.
                let album_base = format!("/api/v3/library/albums?view={view}");
                let (all_albums, _) = walk(as_who(who), &album_base).await;
                let all_album_ids = ids(&all_albums);
                for off in [
                    1,
                    64,
                    333,
                    1000,
                    all_album_ids.len(),
                    all_album_ids.len() + 5,
                    100000,
                ] {
                    let page =
                        read(as_who(who)(), &format!("{album_base}&limit=5&offset={off}")).await;
                    let end = (off + 5).min(all_album_ids.len());
                    let want = if off >= all_album_ids.len() {
                        &[][..]
                    } else {
                        &all_album_ids[off..end]
                    };
                    assert_eq!(
                        ids(page["items"].as_array().unwrap()),
                        want,
                        "{who:?} {album_base} offset={off}"
                    );
                }
                // Top-K descending count-ordered artists across scopes, small
                // limits (exercising `all_read = false` + `beats_edge`), and page 2.
                for scope_q in ["", "&scope=album_artists", "&scope=contributors"] {
                    for sort_q in [
                        "sort=album_count&order=desc",
                        "sort=appearance_count&order=desc",
                    ] {
                        let base = format!("/api/v3/library/artists?view={view}&{sort_q}{scope_q}");
                        let (full, _) = walk(as_who(who), &base).await;
                        let full_ids = ids(&full);
                        for lim in [1usize, 3, 10] {
                            let p1 = read(as_who(who)(), &format!("{base}&limit={lim}")).await;
                            let end1 = lim.min(full_ids.len());
                            assert_eq!(
                                ids(p1["items"].as_array().unwrap()),
                                &full_ids[..end1],
                                "{who:?} {base} lim={lim} p1"
                            );
                            if let Some(next) = p1["next"].as_str() {
                                let p2 = read(
                                    as_who(who)(),
                                    &format!("{base}&limit={lim}&after={next}"),
                                )
                                .await;
                                let end2 = (end1 + lim).min(full_ids.len());
                                assert_eq!(
                                    ids(p2["items"].as_array().unwrap()),
                                    &full_ids[end1..end2],
                                    "{who:?} {base} lim={lim} p2"
                                );
                            }
                        }
                    }
                }
            }
            // An artist's own page and album lists count the person's albums.
            let mine: Vec<&Album> = albums.iter().filter(|a| who.sees(a.i)).collect();
            let led27 = mine.iter().filter(|a| a.artist == 27).count() as u64;
            let artist = read(as_who(who)(), "/api/v3/library/artists/v-ar27").await;
            assert_eq!(artist["album_count"], led27, "{who:?}");
            let (items, total) = walk(as_who(who), "/api/v3/library/artists/v-ar27/albums").await;
            assert_eq!((items.len() as u64, total), (led27, led27), "{who:?}");
            let guest = mine.iter().filter(|a| a.guest == Some(1)).count() as u64;
            let (items, total) =
                walk(as_who(who), "/api/v3/library/artists/v-gu1/appearances").await;
            assert_eq!((items.len() as u64, total), (guest, guest), "{who:?}");

            // Genres, decades, formats and stats are the lists' own numbers.
            let tracks = |a: &&Album| a.tracks as u64;
            let mut genres = BTreeMap::new();
            let rock: fn(&Album) -> bool = |a| a.rock;
            let zydeco: fn(&Album) -> bool = |a| a.zydeco;
            for (name, on) in [("Rock", rock), ("Zydeco", zydeco)] {
                let with: Vec<&Album> = mine.iter().copied().filter(|a| on(a)).collect();
                if !with.is_empty() {
                    let counted = with.iter().map(|a| a.tracks as u64).sum::<u64>();
                    genres.insert(name.to_owned(), (counted, with.len() as u64));
                }
            }
            let got: BTreeMap<String, (u64, u64)> = read(as_who(who)(), "/api/v3/library/genres")
                .await["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| {
                    let name = g["name"].as_str().unwrap().to_owned();
                    (
                        name,
                        (
                            g["track_count"].as_u64().unwrap(),
                            g["album_count"].as_u64().unwrap(),
                        ),
                    )
                })
                .collect();
            assert_eq!(got, genres, "{who:?} genres");
            let mut decades = BTreeMap::new();
            for a in &mine {
                *decades.entry(a.year / 10 * 10).or_insert(0_u64) += 1;
            }
            let got: BTreeMap<i64, u64> =
                read(as_who(who)(), "/api/v3/library/decades").await["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|d| {
                        (
                            d["decade"].as_i64().unwrap(),
                            d["album_count"].as_u64().unwrap(),
                        )
                    })
                    .collect();
            assert_eq!(got, decades, "{who:?} decades");
            let mut formats = BTreeMap::new();
            for a in &mine {
                *formats.entry(a.format.to_owned()).or_insert(0_u64) += 1;
            }
            let got: BTreeMap<String, u64> = read(as_who(who)(), "/api/v3/library/albums/formats")
                .await["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| {
                    (
                        f["format"].as_str().unwrap().to_owned(),
                        f["album_count"].as_u64().unwrap(),
                    )
                })
                .collect();
            assert_eq!(got, formats, "{who:?} formats");
            let stats = read(as_who(who)(), "/api/v3/library/stats").await;
            assert_eq!(stats["total_albums"], mine.len() as u64, "{who:?} stats");
            assert_eq!(
                stats["total_tracks"],
                mine.iter().map(tracks).sum::<u64>(),
                "{who:?} stats"
            );
            let artists: BTreeSet<usize> = mine.iter().map(|a| a.artist).collect();
            let guests: BTreeSet<usize> = mine.iter().filter_map(|a| a.guest).collect();
            assert_eq!(
                stats["total_artists"],
                (artists.len() + guests.len()) as u64,
                "{who:?} stats"
            );
            let hearts = [0, 1, 77, 500, 1000]
                .iter()
                .filter(|i| who.sees(**i))
                .count() as u64;
            assert_eq!(stats["favorite_albums"], hearts, "{who:?} stats");
            assert_eq!(stats["favorite_tracks"], hearts, "{who:?} stats");
            // Each favourite count is what that Favourites list totals.
            for kind in ["albums", "tracks", "artists"] {
                let listed = read(
                    as_who(who)(),
                    &format!("/api/v3/library/{kind}?favorites=true&limit=1"),
                )
                .await;
                assert_eq!(
                    stats[format!("favorite_{kind}").as_str()],
                    listed["total"],
                    "{who:?} favourite {kind}"
                );
            }
            let flac = mine
                .iter()
                .filter(|a| a.format == "flac")
                .map(tracks)
                .sum::<u64>();
            assert_eq!(
                stats["format_breakdown"]["flac"].as_u64().unwrap_or(0),
                flac,
                "{who:?} stats"
            );

            // Recently added and suggestions keep to the library.
            let recent = read(as_who(who)(), "/api/v3/library/recently-added?limit=5").await;
            let mut newest: Vec<usize> = mine.iter().map(|a| a.i).collect();
            newest.sort_unstable_by(|a, b| b.cmp(a));
            newest.truncate(5);
            let newest: Vec<String> = newest.into_iter().map(album_id).collect();
            assert_eq!(
                ids(recent["items"].as_array().unwrap()),
                newest,
                "{who:?} recent"
            );
            let picked = read(
                as_who(who)(),
                "/api/v3/library/suggestions?limit=12&decade=1970",
            )
            .await;
            for track in picked["items"].as_array().unwrap() {
                let i: usize = track["album_id"].as_str().unwrap()[4..].parse().unwrap();
                assert!(who.sees(i), "{who:?} suggested {track}");
            }
        }

        // Marks on what opens by id.
        let few = as_who(Who::Few);
        assert_eq!(
            read(few(), "/api/v3/library/albums/v-al0001").await["place"],
            "yours"
        );
        assert_eq!(
            read(few(), "/api/v3/library/albums/v-al0005").await["place"],
            "on_server"
        );
        assert_eq!(
            read(few(), "/api/v3/library/albums/v-empty").await["place"],
            "not_held"
        );
        assert_eq!(
            read(few(), "/api/v3/library/albums/v-group-1/status").await["place"],
            "yours"
        );
        let matched = read(few(), "/api/v3/library/albums/match/v-al0005").await;
        assert_eq!(matched["items"][0]["place"], "on_server");
        let ask = |role| {
            let shared = shared.clone();
            move || router(&shared, "u-ask", role, LibraryMode::Own, true)
        };
        assert_eq!(
            read(ask(Role::User)(), "/api/v3/library/albums/v-al0001").await["place"],
            "waiting"
        );
        let (status, member) = post(
            ask(Role::User)(),
            "/api/v3/library/membership",
            serde_json::json!({"album_ids": ["v-group-0", "v-group-1"]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{member}");
        assert_eq!(
            member["places"],
            serde_json::json!([
                {"id": "v-group-0", "place": "on_server", "local_album_id": "v-al0000"},
                {"id": "v-group-1", "place": "waiting", "local_album_id": "v-al0001"},
            ])
        );
        // A playlist's songs carry their album and where it stands for the
        // reader, worked out with the list: waiting, on the server, or no
        // library file.
        runtime
            .db()
            .write(droppedneedle_kernel::db::Lane::Foreground, "list", |tx| {
                tx.execute_batch(
                    "INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, \
                     is_public) VALUES ('v-list', 'L', 0, 0, 'u-ask', 0); \
                     INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
                     artist_name, album_name, source_type, created_at, library_file_id) VALUES \
                     ('e0', 'v-list', 0, 'S', 'A', 'B', 'library', 0, 'v-t0001-0'), \
                     ('e1', 'v-list', 1, 'S', 'A', 'B', 'library', 0, 'v-t0005-0'), \
                     ('e2', 'v-list', 2, 'S', 'A', 'B', 'youtube', 0, NULL);",
                )
                .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .await
            .expect("list");
        let listed = droppedneedle_catalog::collections::store::PlaylistStore::new(
            droppedneedle_catalog::collections::db::CollectionsDb::new(
                runtime.db().clone(),
                std::sync::Arc::new(droppedneedle_kernel::test_support::ManualClock::at(1)),
            ),
        )
        .visible_to("u-ask")
        .tracks_placed(
            &droppedneedle_catalog::local::view::LibraryView::mine(
                &test_principal("u-ask", Role::User, "sess-1", SessionKind::Standard)
                    .with_library(LibrarySetting::from_stored(LibraryMode::Own, true)),
            ),
            "v-list",
        )
        .await
        .expect("placed list");
        let placed: Vec<(Option<&str>, Option<LibraryPlace>)> = listed
            .iter()
            .map(|track| (track.local_album_id.as_deref(), track.place))
            .collect();
        assert_eq!(
            placed,
            [
                (Some("v-al0001"), Some(LibraryPlace::Waiting)),
                (Some("v-al0005"), Some(LibraryPlace::OnServer)),
                (None, Some(LibraryPlace::NotHeld)),
            ]
        );
        // Discover marks a held group where it stands for the person, as the
        // membership answer does.
        let ask_view = droppedneedle_catalog::local::view::LibraryView::mine(
            &test_principal("u-ask", Role::User, "sess-1", SessionKind::Standard)
                .with_library(LibrarySetting::from_stored(LibraryMode::Own, true)),
        );
        let marks = droppedneedle_catalog::discover::ownership::marks(
            runtime.db(),
            &ask_view,
            &["v-group-0", "v-group-1"],
            &[],
            &[],
        )
        .await
        .expect("marks read");
        let place = |group: &str| marks.albums.get(group).map(|held| held.place);
        assert_eq!(place("v-group-0"), Some(LibraryPlace::OnServer));
        assert_eq!(place("v-group-1"), Some(LibraryPlace::Waiting));
        // Home's newest albums, Discover's library albums and radio's tracks
        // keep what each person's library shows; the Later pile, followed
        // releases and the catalog pages' marks place the rest.
        let track_ids: Vec<String> = (0..40).map(|i| format!("v-t{i:04}-0")).collect();
        let clock = std::sync::Arc::new(droppedneedle_kernel::test_support::ManualClock::at(1));
        let later = droppedneedle_catalog::discover::later::LaterPile::new(
            runtime.db().clone(),
            clock.clone(),
        );
        let follows = droppedneedle_catalog::collections::store::follows::FollowStore::new(
            droppedneedle_catalog::collections::db::CollectionsDb::new(runtime.db().clone(), clock),
        );
        let local =
            droppedneedle_catalog::metadata::library::LocalCatalog::new(runtime.db().clone());
        let reads =
            droppedneedle_catalog::discover::page::library::LibraryReads::with_catalog(&local);
        let player = droppedneedle_catalog::local::store::LocalCatalog::new(runtime.db().clone());
        for who in Who::ALL.into_iter().chain([Who::None]) {
            let view = droppedneedle_catalog::local::view::LibraryView::mine(
                &test_principal(who.id(), Role::User, "sess-1", SessionKind::Standard)
                    .with_library(LibrarySetting::from_stored(who.mode(), false)),
            );
            let number = |id: &str| -> usize { id[4..].parse().expect("album number") };
            let recent = droppedneedle_catalog::discover::home::library::HomeLibrary::new(
                runtime.db().clone(),
            )
            .recent_albums(&view, 5000)
            .await
            .expect("recent albums");
            let seen = albums.iter().filter(|a| who.sees(a.i)).count();
            assert_eq!(recent.len(), seen, "{who:?} recent albums");
            assert!(recent.iter().all(|album| who.sees(number(&album.local_id))));
            let home = droppedneedle_catalog::discover::home::library::HomeLibrary::new(
                runtime.db().clone(),
            );
            let top = home.top_artists(&view, 200).await.expect("top artists");
            let mut want_counts: BTreeMap<String, i64> = BTreeMap::new();
            for a in albums.iter().filter(|a| who.sees(a.i)) {
                *want_counts
                    .entry(format!("v-ar{:02}", a.artist))
                    .or_insert(0) += 1;
            }
            let got_counts: BTreeMap<String, i64> = top
                .iter()
                .map(|artist| (artist.local_id.clone(), artist.album_count))
                .collect();
            assert_eq!(got_counts, want_counts, "{who:?} top artists");
            let top_two = home.top_artists(&view, 2).await.expect("top two artists");
            assert_eq!(
                top_two
                    .iter()
                    .map(|a| (&a.local_id, a.album_count))
                    .collect::<Vec<_>>(),
                top.iter()
                    .take(2)
                    .map(|a| (&a.local_id, a.album_count))
                    .collect::<Vec<_>>(),
                "{who:?} top artists limit 2"
            );
            let groups: BTreeSet<String> = reads
                .owned_albums(&view)
                .await
                .expect("library albums")
                .into_iter()
                .map(|album| album.release_group_mbid)
                .collect();
            let want: BTreeSet<String> = [(0, "v-group-0"), (1, "v-group-1")]
                .into_iter()
                .filter(|(i, _)| who.sees(*i))
                .map(|(_, group)| group.to_owned())
                .collect();
            assert_eq!(groups, want, "{who:?} library albums");
            let tracks = droppedneedle_catalog::discover::radio::library::RadioLibrary::new(
                runtime.db().clone(),
            )
            .tracks_by_ids(&view, &track_ids)
            .await
            .expect("radio tracks");
            assert_eq!(
                tracks.len(),
                (0..40).filter(|i| who.sees(*i)).count(),
                "{who:?} radio tracks"
            );
            let pile = later
                .page(
                    &view,
                    droppedneedle_kernel::page::PageRequest {
                        limit: 10,
                        after: None,
                    },
                    None,
                )
                .await
                .expect("later pile");
            assert_eq!(pile.total, Some(u64::from(!who.sees(0))), "{who:?} later");
            let place = |i: usize| {
                if who.sees(i) {
                    LibraryPlace::Yours
                } else {
                    LibraryPlace::OnServer
                }
            };
            for owned_too in [true, false] {
                let filter = droppedneedle_catalog::collections::store::follows::ReleaseFilter {
                    scope: droppedneedle_catalog::collections::store::follows::ReleaseScope::All,
                    owned_too,
                    limit: 10,
                    offset: 0,
                };
                let (releases, total) = follows.releases(&view, &filter).await.expect("releases");
                let listed: Vec<_> = releases.iter().map(|r| (r.in_library, r.place)).collect();
                let want = if owned_too || !who.sees(1) {
                    vec![(true, place(1))]
                } else {
                    Vec::new()
                };
                assert_eq!(
                    (listed, total),
                    (want.clone(), want.len()),
                    "{who:?} releases"
                );
            }
            let marks = local
                .album_places_by_mbid(&view, &["v-group-0".to_owned(), "v-release-1".to_owned()])
                .await
                .expect("catalog marks");
            let marks: BTreeMap<String, LibraryPlace> = marks
                .into_iter()
                .map(|(id, held)| (id, held.place))
                .collect();
            assert_eq!(
                marks,
                [("v-group-0", place(0)), ("v-release-1", place(1))]
                    .into_iter()
                    .map(|(id, place)| (id.to_owned(), place))
                    .collect(),
                "{who:?} catalog marks"
            );
            player_apps_keep_the_library(&player, who, &view, &albums).await;
        }

        // One shared owner list answers every persona, and a catalog write
        // moves it: a newly owned album shows and a detached identity goes.
        let owned = |who: Who| {
            let view = droppedneedle_catalog::local::view::LibraryView::mine(
                &test_principal(who.id(), Role::User, "sess-1", SessionKind::Standard)
                    .with_library(LibrarySetting::from_stored(who.mode(), false)),
            );
            let reads = reads.clone();
            async move {
                reads
                    .owned_albums(&view)
                    .await
                    .expect("library albums")
                    .into_iter()
                    .map(|album| album.release_group_mbid)
                    .collect::<BTreeSet<String>>()
            }
        };
        let groups = |items: &[&str]| -> BTreeSet<String> {
            items.iter().map(|item| (*item).to_owned()).collect()
        };
        runtime
            .db()
            .write(
                droppedneedle_kernel::db::Lane::Foreground,
                "owner changes",
                |tx| {
                    tx.execute_batch(
                        "INSERT INTO library_user_albums (user_id, local_album_id, state, \
                         changed_at) VALUES ('u-few', 'v-al0002', 'added', 1); \
                         DELETE FROM local_album_external_identities \
                         WHERE local_album_id = 'v-al0001'; \
                         INSERT INTO local_album_external_identities (local_album_id, provider, \
                         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
                         ('v-al0002', 'musicbrainz', 'v-group-2', 'v-release-2', 'manual', 1); \
                         UPDATE library_catalog_revision SET value = value + 1 WHERE singleton = 1",
                    )
                    .map_err(droppedneedle_kernel::db::DbError::from)
                },
            )
            .await
            .expect("catalog write");
        assert_eq!(
            owned(Who::Few).await,
            groups(&["v-group-0", "v-group-2"]),
            "a newly owned album shows and a detached one goes at the next revision"
        );
        assert_eq!(
            owned(Who::Less).await,
            groups(&["v-group-2"]),
            "a whole library's owner list follows the same revision"
        );
        assert!(owned(Who::None).await.is_empty());
        // Put the seed back for the rest of the journey.
        runtime
            .db()
            .write(
                droppedneedle_kernel::db::Lane::Foreground,
                "owner restore",
                |tx| {
                    tx.execute_batch(
                        "DELETE FROM library_user_albums WHERE user_id = 'u-few' \
                         AND local_album_id = 'v-al0002'; \
                         DELETE FROM local_album_external_identities \
                         WHERE local_album_id = 'v-al0002'; \
                         INSERT INTO local_album_external_identities (local_album_id, provider, \
                         release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
                         ('v-al0001', 'musicbrainz', 'v-group-1', 'v-release-1', 'manual', 1); \
                         UPDATE library_catalog_revision SET value = value + 1 WHERE singleton = 1",
                    )
                    .map_err(droppedneedle_kernel::db::DbError::from)
                },
            )
            .await
            .expect("catalog restore");
        assert_eq!(
            owned(Who::Few).await,
            groups(&["v-group-0", "v-group-1"]),
            "the restored owner list is read at the newer revision"
        );

        // A restricted person's ask waits; promoted, it reads as theirs, with
        // no write, in the list, its count, letters and stats.
        for (role, want) in [
            (Role::User, vec!["v-al0002"]),
            (Role::Trusted, vec!["v-al0001", "v-al0002"]),
        ] {
            let (items, total) = walk(ask(role), "/api/v3/library/albums?sort=date_added").await;
            assert_eq!(ids(&items), want, "{role:?}");
            assert_eq!(total, want.len() as u64, "{role:?}");
            let stats = read(ask(role)(), "/api/v3/library/stats").await;
            assert_eq!(stats["total_albums"], want.len() as u64, "{role:?}");
            let got: u64 = letters(ask(role)(), "/api/v3/library/albums/letters")
                .await
                .values()
                .sum();
            assert_eq!(got, want.len() as u64, "{role:?}");
        }

        // A person's own change moves their key; an automatic one keeps their
        // stamp and moves the catalog revision in its write, as every catalog
        // write does: neither is answered from what was remembered before.
        let count = |who: Who| {
            let app = as_who(who);
            async move {
                read(app(), "/api/v3/library/albums?limit=1").await["total"]
                    .as_u64()
                    .unwrap()
            }
        };
        assert_eq!(count(Who::Few).await, 3);
        runtime
            .db()
            .write(droppedneedle_kernel::db::Lane::Foreground, "remove", |tx| {
                tx.execute_batch(
                    "UPDATE library_user_albums SET state = 'removed', changed_at = 99999 \
                     WHERE user_id = 'u-few' AND local_album_id = 'v-al0001'",
                )
                .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .await
            .expect("removes");
        assert_eq!(count(Who::Few).await, 2, "a removal moves the person's key");
        runtime
            .db()
            .write(droppedneedle_kernel::db::Lane::Foreground, "move", |tx| {
                tx.execute_batch(
                    "UPDATE local_tracks SET local_album_id = 'v-al0500' WHERE id = 'v-t0077-0'; \
                     UPDATE library_catalog_revision SET value = value + 1 WHERE singleton = 1",
                )?;
                droppedneedle_library::holdings::follow_moved_albums(tx)
                    .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .await
            .expect("moves");
        assert_eq!(
            count(Who::Few).await,
            3,
            "a song's album joins with it, at the next revision"
        );
        assert_eq!(count(Who::Whole).await, ALBUMS as u64);

        // In nobody's library: an admin's view, refused to anyone else.
        let admin = {
            let shared = shared.clone();
            move || router(&shared, "u-admin", Role::Admin, LibraryMode::Whole, false)
        };
        assert_eq!(
            walk(&admin, "/api/v3/library/albums?view=nobody").await.1,
            0,
            "a whole library removed nothing"
        );
        runtime
            .db()
            .write(droppedneedle_kernel::db::Lane::Foreground, "nobody", |tx| {
                tx.execute_batch(
                    "UPDATE auth_users SET library_mode = 'own' WHERE id = 'u-whole'; \
                     INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
                     VALUES ('u-admin', 'v-al0005', 'removed', 1), ('u-less', 'v-al0005', 'removed', 1);",
                )
                .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .await
            .expect("narrows");
        let (items, total) = walk(&admin, "/api/v3/library/albums?view=nobody").await;
        assert_eq!((ids(&items), total), (vec![album_id(5)], 1));
        let (items, _) = walk(&admin, "/api/v3/library/tracks?view=nobody").await;
        assert_eq!(ids(&items), ["v-t0005-0", "v-t0005-1"]);
        let (items, _) = walk(&admin, "/api/v3/library/artists?view=nobody").await;
        assert_eq!(ids(&items), ["v-ar05"]);
        let decades = read(admin(), "/api/v3/library/decades?view=nobody").await;
        assert_eq!(decades["items"][0]["album_count"], 1);
        for route in [
            "albums",
            "albums/letters",
            "albums/formats",
            "artists",
            "artists/letters",
            "tracks",
            "tracks/letters",
            "genres",
            "decades",
        ] {
            let path = format!("/api/v3/library/{route}?view=nobody");
            let (status, _) = get(as_who(Who::Many)(), &path).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
            let (status, _) = get(admin(), &path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
        }

        // An admin's picker places every account for that album, and an
        // admin add lands it as theirs, restricted or not, never waiting.
        let picker = "/api/v3/admin/users/library/albums/v-al0005";
        let (status, _) = get(as_who(Who::Many)(), picker).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let people = |body: Value| -> BTreeMap<String, (String, String)> {
            body["people"]
                .as_array()
                .expect("people")
                .iter()
                .map(|person| {
                    let field = |name: &str| person[name].as_str().expect(name).to_owned();
                    (field("user_id"), (field("library_mode"), field("place")))
                })
                .collect()
        };
        let placed = people(read(admin(), picker).await);
        let place = |placed: &BTreeMap<String, (String, String)>, user: &str| {
            placed
                .get(user)
                .map(|(mode, place)| format!("{mode} {place}"))
        };
        assert_eq!(place(&placed, "u-less").as_deref(), Some("whole on_server"));
        assert_eq!(place(&placed, "u-ask").as_deref(), Some("own on_server"));
        assert_eq!(placed.len(), 7);
        let (status, body) = post(
            admin(),
            "/api/v3/admin/users/library/albums",
            serde_json::json!({"album_ids": ["v-al0005", "v-nope"], "user_ids": ["u-ask", "u-less", "u-gone"]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let added: Vec<(String, String, String)> = body["added"]
            .as_array()
            .expect("added")
            .iter()
            .map(|row| {
                let field = |name: &str| row[name].as_str().expect(name).to_owned();
                (field("user_id"), field("album_id"), field("place"))
            })
            .collect();
        let row = |user: &str, album: &str, place: &str| {
            (user.to_owned(), album.to_owned(), place.to_owned())
        };
        assert_eq!(
            added,
            [
                row("u-ask", "v-al0005", "yours"),
                row("u-ask", "v-nope", "not_held"),
                row("u-less", "v-al0005", "yours"),
                row("u-less", "v-nope", "not_held"),
            ]
        );
        let placed = people(read(admin(), picker).await);
        assert_eq!(place(&placed, "u-ask").as_deref(), Some("own yours"));
        assert_eq!(place(&placed, "u-less").as_deref(), Some("whole yours"));
        assert_eq!(
            walk(&admin, "/api/v3/library/albums?view=nobody").await.1,
            0
        );

        // Leaving the whole library starts an own one with what the
        // person's requests brought; only an admin sets it.
        runtime
            .db()
            .write(droppedneedle_kernel::db::Lane::Foreground, "landed", |tx| {
                tx.execute_batch(
                    "INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id,                      artist_name, album_title, requested_at, status, user_id) VALUES                      ('v-group-1', 'v-group-1', 'V', 'one', 1, 'imported', 'u-less');                      INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower,                      requested_at) VALUES ('u-less', 'v-group-1', 1);",
                )
                .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .await
            .expect("landed request");
        let setting = "/api/v3/admin/users/u-less/library";
        let own = serde_json::json!({"library_mode": "own", "adds_need_approval": false});
        let (status, _) = send(as_who(Who::Many)(), "PUT", setting, own.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = send(admin(), "PUT", setting, own.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["library_mode"], "own");
        let (status, _) = send(admin(), "PUT", "/api/v3/admin/users/u-gone/library", own).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let own_less = || router(&shared, "u-less", Role::User, LibraryMode::Own, false);
        let (items, total) = walk(&own_less, "/api/v3/library/albums").await;
        let mut kept = ids(&items);
        kept.sort();
        assert_eq!(
            (kept, total),
            (vec![album_id(1), album_id(5)], 2),
            "the landed request's album, and the admin's add, kept"
        );

        // A switch to an own library whose adds wait keeps what an approval
        // covered: a landed request that was dispatched is theirs, and one
        // that landed while it waited for approval is an ask.
        runtime
            .db()
            .write(droppedneedle_kernel::db::Lane::Foreground, "landed", |tx| {
                tx.execute_batch(
                    "UPDATE auth_users SET library_mode = 'whole' WHERE id = 'u-whole'; \
                     INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, \
                     artist_name, album_title, requested_at, status, user_id, \
                     dispatch_authorized) VALUES ('v-group-0', 'v-group-0', 'V', 'zero', 1, \
                     'imported', 'u-whole', 1); \
                     INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower, \
                     requested_at) VALUES ('u-whole', 'v-group-0', 1), \
                     ('u-whole', 'v-group-1', 1);",
                )
                .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .await
            .expect("landed requests");
        let restricted = serde_json::json!({"library_mode": "own", "adds_need_approval": true});
        let path = "/api/v3/admin/users/u-whole/library";
        let (status, body) = send(admin(), "PUT", path, restricted).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let seeded = runtime
            .db()
            .write(droppedneedle_kernel::db::Lane::Foreground, "seeded", |tx| {
                tx.prepare(
                    "SELECT local_album_id || ' ' || state FROM library_user_albums \
                     WHERE user_id = 'u-whole' ORDER BY 1",
                )?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(droppedneedle_kernel::db::DbError::from)
            })
            .await
            .expect("seeded rows");
        assert_eq!(seeded, ["v-al0000 added", "v-al0001 asked"]);

        // Bulk add from view: admin nobody view (>100 albums, filtered + exclude_ids + non-admin 403),
        // and user not_mine view (unrestricted + restricted + exclude_ids + idempotent re-run).
        let (status, _) = post(
            as_who(Who::Many)(),
            "/api/v3/admin/users/library/albums/from-view",
            serde_json::json!({"user_ids": ["u-few"]}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        runtime
            .db()
            .write(
                droppedneedle_kernel::db::Lane::Foreground,
                "admin own for nobody bulk",
                |tx| {
                    tx.execute_batch(
                        "UPDATE auth_users SET library_mode = 'own' WHERE id = 'u-admin'; \
                         DELETE FROM library_user_albums WHERE user_id = 'u-many';",
                    )
                    .map_err(droppedneedle_kernel::db::DbError::from)
                },
            )
            .await
            .expect("admin own");
        let nobody_flac_page = read(
            admin(),
            "/api/v3/library/albums?view=nobody&formats=flac&limit=5",
        )
        .await;
        let nobody_flac_total = nobody_flac_page["total"].as_u64().unwrap();
        assert!(
            nobody_flac_total > 100,
            "need >100 nobody flac albums to exercise chunked writes, got {nobody_flac_total}"
        );
        let excluded_nobody = nobody_flac_page["items"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (status, body) = post(
            admin(),
            "/api/v3/admin/users/library/albums/from-view",
            serde_json::json!({
                "user_ids": ["u-few"],
                "filter": {"formats": "flac"},
                "exclude_ids": [excluded_nobody],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["albums"], nobody_flac_total - 1);
        assert_eq!(body["users"], 1);
        assert_eq!(body["added"], nobody_flac_total - 1);
        let remaining = read(
            admin(),
            "/api/v3/library/albums?view=nobody&formats=flac&limit=5",
        )
        .await;
        assert_eq!(remaining["total"], 1);
        assert_eq!(remaining["items"][0]["id"], excluded_nobody);

        // Unrestricted own-library user bulk-adds matching albums from On the server (not_mine).
        let none_user = as_who(Who::None);
        let not_mine_page = read(
            none_user(),
            "/api/v3/library/albums?view=not_mine&formats=flac&limit=5",
        )
        .await;
        let not_mine_total = not_mine_page["total"].as_u64().unwrap();
        assert!(
            not_mine_total > 100,
            "need >100 not_mine flac albums, got {not_mine_total}"
        );
        let excluded_mine = not_mine_page["items"][0]["id"].as_str().unwrap().to_owned();
        let bulk_body = serde_json::json!({
            "filter": {"formats": "flac"},
            "exclude_ids": [excluded_mine],
        });
        let (status, body) = post(
            none_user(),
            "/api/v3/me/library/albums/from-view",
            bulk_body.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["added"], not_mine_total - 1);
        assert_eq!(body["waiting"], 0);
        // Re-running the same bulk add is idempotent and writes nothing more.
        let (status, body) = post(
            none_user(),
            "/api/v3/me/library/albums/from-view",
            bulk_body,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["added"], 0);
        assert_eq!(body["waiting"], 0);
        let after_not_mine = read(
            none_user(),
            "/api/v3/library/albums?view=not_mine&formats=flac&limit=5",
        )
        .await;
        assert_eq!(after_not_mine["total"], 1);
        assert_eq!(after_not_mine["items"][0]["id"], excluded_mine);

        // A named local-only bulk add skips absent IDs and never asks for missing audio.
        let named = serde_json::json!({"album_ids": [excluded_mine.clone(), excluded_mine.clone(), "absent-album"]});
        let (status, body) =
            post(none_user(), "/api/v3/me/library/albums/held", named.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["added"], 1);
        assert_eq!(body["waiting"], 0);
        let (status, body) = post(none_user(), "/api/v3/me/library/albums/held", named).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["added"], 0, "named adds are idempotent");
        let restricted_named = read(
            ask(Role::User)(),
            "/api/v3/library/albums?view=not_mine&formats=mp3&limit=1",
        )
        .await;
        let named = serde_json::json!({"album_ids": [restricted_named["items"][0]["id"].clone()]});
        let (status, body) = post(
            ask(Role::User)(),
            "/api/v3/me/library/albums/held",
            named.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["added"], 0);
        assert_eq!(body["waiting"], 1, "restricted adds still require approval");
        let (_, body) = post(ask(Role::User)(), "/api/v3/me/library/albums/held", named).await;
        assert_eq!(body["waiting"], 0);
        let (status, _) = post(
            none_user(),
            "/api/v3/me/library/albums/held",
            serde_json::json!({"album_ids": []}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // Restricted own-library user bulk-asks matching albums: lands as waiting, idempotent re-run.
        let restricted_user = ask(Role::User);
        let restricted_page = read(
            restricted_user(),
            "/api/v3/library/albums?view=not_mine&formats=mp3&limit=5",
        )
        .await;
        let restricted_total = restricted_page["total"].as_u64().unwrap();
        assert!(restricted_total > 0);
        let (status, body) = post(
            restricted_user(),
            "/api/v3/me/library/albums/from-view",
            serde_json::json!({"filter": {"formats": "mp3"}}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["added"], 0);
        assert!(
            body["waiting"].as_u64().unwrap() > 0
                && body["waiting"].as_u64().unwrap() <= restricted_total
        );
        let (status, body) = post(
            restricted_user(),
            "/api/v3/me/library/albums/from-view",
            serde_json::json!({"filter": {"formats": "mp3"}}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["added"], 0);
        assert_eq!(body["waiting"], 0);

        drop(dir);
    }
}
