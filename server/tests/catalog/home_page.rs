//! Home and the genre page over a real database: the first visit answers
//! with the library shelves at once and builds the rest in the background,
//! the built page carries the listening shelves with ownership marked and
//! genre tiles drawn from the collection, a restart serves the built
//! shelves at once, the genre page joins owned and popular rows, and a
//! collage whose art file is gone falls back to a gradient. A release
//! group the sitewide chart lists twice is one popular album. Your Top
//! Albums comes from plays in the app while there are enough of them. The
//! Discover teaser is the week's next pick, and Milestone Anniversaries is a
//! Home shelf.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use droppedneedle_catalog::artwork::cache::ArtworkCache;
use droppedneedle_catalog::discover::facts::KeptFacts;
use droppedneedle_catalog::discover::genre::GenrePages;
use droppedneedle_catalog::discover::genre::artwork::GenreArt;
use droppedneedle_catalog::discover::home::library::HomeLibrary;
use droppedneedle_catalog::discover::home::{HomeInputs, LiveHome};
use droppedneedle_catalog::discover::listening::{
    ArtistRow, ListenedAlbum, ListeningData, LovedTrack, TagAlbum, UserMusic,
};
use droppedneedle_catalog::discover::models::{
    ArtworkKind, PromptService, SectionItem, SectionKey, SectionZone, ShelfSource,
};
use droppedneedle_catalog::discover::page::shelves::shelf_of;
use droppedneedle_catalog::discover::page::{DiscoverPages, PageInputs};
use droppedneedle_catalog::discover::queue::store::QueueDb;
use droppedneedle_catalog::local::store::LocalCatalog;
use droppedneedle_catalog::local::stores::{After, AlbumFilter, AlbumSort};
use droppedneedle_catalog::local::view::LibraryView;
use droppedneedle_kernel::clock::{Clock, SystemClock};
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_library::sound::SoundSearch;

use crate::discover_queue::{Script, after_commits};

fn test_covers(dir: &crate::common::ScratchDir, clock: Arc<dyn Clock>) -> ArtworkCache {
    ArtworkCache::new(dir.join("covers"), 1024 * 1024, clock)
}

const OWNED_RG: &str = "0a1b2c3d-0000-4000-8000-000000000001";
const OTHER_RG: &str = "0a1b2c3d-0000-4000-8000-000000000002";
const OWNED_ARTIST: &str = "0a1b2c3d-0000-4000-8000-0000000000a1";
const OTHER_ARTIST: &str = "0a1b2c3d-0000-4000-8000-0000000000a2";

fn artist(name: &str, mbid: &str) -> ArtistRow {
    ArtistRow {
        name: name.to_owned(),
        mbid: Some(mbid.to_owned()),
        listen_count: Some(10),
    }
}

/// A ListenBrainz user who listens to shoegaze. The sitewide chart lists
/// one release group twice, as ListenBrainz's can.
fn home_script() -> Script {
    Script {
        user: UserMusic {
            listenbrainz: Some("ada".to_owned()),
            ..UserMusic::default()
        },
        sitewide_artists: vec![artist("Everyone", OTHER_ARTIST)],
        sitewide_albums: vec![
            ListenedAlbum {
                release_group_mbid: Some(OWNED_RG.to_owned()),
                title: "First Light".to_owned(),
                artist_name: "Aurora".to_owned(),
                artist_mbid: Some(OWNED_ARTIST.to_owned()),
                listen_count: 400,
            },
            ListenedAlbum {
                release_group_mbid: Some(OWNED_RG.to_owned()),
                title: "First Light".to_owned(),
                artist_name: "Aurora".to_owned(),
                artist_mbid: Some(OWNED_ARTIST.to_owned()),
                listen_count: 900,
            },
        ],
        loved: vec![LovedTrack {
            name: "Opener".to_owned(),
            artist_name: "Aurora".to_owned(),
            artist_mbid: None,
            album_name: Some("First Light".to_owned()),
            recording_mbid: None,
            image_url: None,
        }],
        genres: vec![("Shoegaze".to_owned(), 40)],
        tag_artists: vec![
            artist("Aurora", OWNED_ARTIST),
            artist("Everyone", OTHER_ARTIST),
        ],
        tag_albums: vec![TagAlbum {
            release_group_mbid: OTHER_RG.to_owned(),
            title: "Elsewhere".to_owned(),
            artist_name: "Everyone".to_owned(),
            artist_mbid: None,
            year: Some(1991),
        }],
        ..Script::default()
    }
}

#[tokio::test]
async fn home_and_genre_pages_build_from_library_and_listening() {
    let dir = crate::common::ScratchDir::new("home-page");
    let cover = dir.join("cover.png");
    std::fs::write(&cover, b"\x89PNG\r\n\x1a\nnot really").expect("cover written");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let seed = format!(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('user-1', 'Ada', 'user', 0); \
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('a1', 'Aurora', 'aurora', 'group', 1, 1); \
         INSERT INTO local_artist_external_identities (local_artist_id, provider, \
         provider_artist_id, decision_source, selected_at) \
         VALUES ('a1', 'musicbrainz', '{OWNED_ARTIST}', 'manual', 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
         created_at, updated_at, year) VALUES ('al1', 'r1', 'g1', 'First Light', 'first light', \
         'Aurora', 'aurora', 'a1', 'automatic', 1, 1, 1990); \
         INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         VALUES ('al1', 0, 'a1', 'main'); \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
         release_group_mbid, decision_source, selected_at) \
         VALUES ('al1', 'musicbrainz', '{OWNED_RG}', 'manual', 1); \
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, availability, ingest_source, \
         imported_at, membership_source) VALUES ('t1', 'al1', 'r1', '{track}', 't1.flac', \
         'h1', 1, 1, 's1', 'Opener', 'opener', 'First Light', 'first light', 'flac', 'indexed', \
         'scan', 1, 'automatic'); \
         INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
         VALUES ('t1', 0, 'Shoegaze', 'shoegaze', 'local'); \
         INSERT INTO local_album_artwork (local_album_id, source, source_locator, content_hash, \
         version, updated_at) VALUES ('al1', 'folder', '{}', 'abc123', 3, 1); \
         INSERT INTO library_play_history (id, user_id, track_name, artist_name, album_name, \
         played_at) VALUES ('p1', 'user-1', 'Opener', 'Aurora', 'First Light', \
         1790848800000);",
        cover.display(),
        track = dir.join("t1.flac").display()
    );
    runtime
        .db()
        .write(Lane::Foreground, "home seed", move |tx| {
            tx.execute_batch(&seed).map_err(DbError::from)
        })
        .await
        .expect("seed");
    let db = runtime.db().clone();
    let listening = ListeningData::new(
        Arc::new(home_script()),
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), Arc::new(SystemClock)),
    );
    let art = Arc::new(GenreArt::new(HomeLibrary::new(db.clone())));
    let settings = crate::common::config_store(&dir);
    let integrations = || {
        droppedneedle_catalog::discover::content::IntegrationSettings::new(
            &settings,
            Arc::new(crate::common::bundles::NoDownloadSource),
        )
    };
    let warm =
        crate::common::bundles::cover_warm_at(&db, Arc::new(ManualClock::at(1_790_000_000_000)));
    let home_over = || {
        let clock = Arc::new(ManualClock::at(1_790_000_000_000));
        LiveHome::new(HomeInputs {
            listening: listening.clone(),
            db: runtime.db().clone(),
            catalog: LocalCatalog::new(db.clone()),
            clock: clock.clone(),
            integrations: integrations(),
            warm: warm.clone(),
            covers: test_covers(&dir, clock.clone()),
            discover: DiscoverPages::new(PageInputs {
                listening: listening.clone(),
                queue_db: QueueDb::new(db.clone()),
                db: db.clone(),
                catalog: LocalCatalog::new(db.clone()),
                clock,
                advanced: settings.live(),
                integrations: integrations(),
                warm: warm.clone(),
                forgets: Default::default(),
                sound: SoundSearch::new(db.clone(), settings.live()),
            }),
            forgets: Default::default(),
            personalization: settings.live(),
        })
    };
    let home = home_over();

    // First visit: library shelves at once, the rest building.
    let first = home.page(&crate::common::whole_view("user-1"), false).await;
    assert!(first.refreshing);
    let Some(SectionItem::Album(recent)) =
        shelf_of(&first.sections, SectionKey::RecentlyAdded).and_then(|shelf| shelf.items.first())
    else {
        panic!("recently added holds the album");
    };
    assert_eq!(recent.local_id.as_deref(), Some("al1"));
    assert_eq!(
        recent.cover_url.as_deref(),
        Some("/api/v3/covers/album/al1?size=500&v=3")
    );
    assert!(shelf_of(&first.sections, SectionKey::RecentlyPlayed).is_some());
    assert!(shelf_of(&first.sections, SectionKey::TrendingArtists).is_none());

    // The build ends by saving its shelves, a commit.
    let page = after_commits(&db, "the home build kept its shelves", || async {
        let page = home.page(&crate::common::whole_view("user-1"), false).await;
        shelf_of(&page.sections, SectionKey::TrendingArtists)
            .is_some()
            .then_some(page)
    })
    .await;
    assert!(shelf_of(&page.sections, SectionKey::FavoriteArtists).is_some());
    let popular_shelf = shelf_of(&page.sections, SectionKey::PopularAlbums);
    assert_eq!(
        popular_shelf.map(|shelf| shelf.items.len()),
        Some(1),
        "one release group is one popular album"
    );
    let Some(SectionItem::Album(popular)) = popular_shelf.and_then(|shelf| shelf.items.first())
    else {
        panic!("popular albums built");
    };
    assert_eq!(popular.listen_count, Some(900), "with its higher count");
    assert!(popular.in_library, "owned albums are marked");
    assert_eq!(popular.local_id.as_deref(), Some("al1"));
    assert!(
        page.service_prompts
            .iter()
            .any(|p| p.service == PromptService::DownloadClient)
    );

    // A restart serves the built shelves at once, without a build.
    let restarted = home_over()
        .page(&crate::common::whole_view("user-1"), false)
        .await;
    assert!(!restarted.refreshing, "the saved shelves are fresh");
    assert!(shelf_of(&restarted.sections, SectionKey::TrendingArtists).is_some());
    assert!(shelf_of(&restarted.sections, SectionKey::RecentlyPlayed).is_some());

    // The genre page: owned and popular rows side by side, with its collage artwork.
    let genre = GenrePages::new(db.clone(), listening, art.clone(), warm)
        .detail(&crate::common::whole_view("user-1"), "Shoegaze", 50, 0, 0)
        .await;
    assert_eq!(genre.genre_artwork.kind, ArtworkKind::Collage);
    assert_eq!(genre.genre_artwork.albums[0].album_id, "al1");
    assert_eq!(genre.genre_artwork.albums[0].cover_version, 3);
    let library = genre.library.expect("library lane");
    assert_eq!(library.albums[0].local_id.as_deref(), Some("al1"));
    assert_eq!(library.artists[0].album_count, Some(1));
    assert_eq!(library.artists[0].listen_count, None);
    let popular = genre.popular.expect("popular lane");
    assert!(popular.artists[0].in_library);
    assert!(!popular.artists[1].in_library);
    assert_eq!(popular.albums[0].release_date.as_deref(), Some("1991"));
    assert!(!popular.has_more_artists);
    assert_eq!(genre.genre_artwork.kind, ArtworkKind::Collage);

    // Art the scan finds gone is not shown again: dropping its row bumps
    // the genre's revision, so the remembered collage is replaced.
    std::fs::remove_file(&cover).expect("cover removed");
    runtime
        .db()
        .write(Lane::Foreground, "art gone", |tx| {
            tx.execute(
                "DELETE FROM local_album_artwork WHERE local_album_id = 'al1'",
                [],
            )?;
            Ok::<_, DbError>(())
        })
        .await
        .expect("art row removed");
    assert_eq!(
        art.one(&crate::common::whole_view("user-1"), "Shoegaze")
            .await
            .kind,
        ArtworkKind::Gradient
    );
}

/// Home over a ListenBrainz user whose weekly playlist is dated `date`,
/// on a clock at 2026-09-21 15:33 UTC: whether the built shelves hold it.
async fn home_shows_weekly(date: &str) -> bool {
    let dir = crate::common::ScratchDir::new("home-weekly");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db().clone();
    db.write(Lane::Foreground, "home seed", |tx| {
        tx.execute(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('user-1', 'Ada', 'user', 0)",
            [],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("seed");
    let listening = ListeningData::new(
        Arc::new(Script {
            weekly: Some(crate::discover_page::weekly_playlist(date)),
            ..home_script()
        }),
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), Arc::new(SystemClock)),
    );
    let settings = crate::common::config_store(&dir);
    let integrations = || {
        droppedneedle_catalog::discover::content::IntegrationSettings::new(
            &settings,
            Arc::new(crate::common::bundles::NoDownloadSource),
        )
    };
    let clock = Arc::new(ManualClock::at(1_790_000_000_000));
    let warm = crate::common::bundles::cover_warm_at(&db, clock.clone());
    let home = LiveHome::new(HomeInputs {
        listening: listening.clone(),
        db: db.clone(),
        catalog: LocalCatalog::new(db.clone()),
        clock: clock.clone(),
        integrations: integrations(),
        warm: warm.clone(),
        covers: test_covers(&dir, clock.clone()),
        discover: DiscoverPages::new(PageInputs {
            listening,
            queue_db: QueueDb::new(db.clone()),
            db: db.clone(),
            catalog: LocalCatalog::new(db.clone()),
            clock,
            advanced: settings.live(),
            integrations: integrations(),
            warm,
            forgets: Default::default(),
            sound: SoundSearch::new(db.clone(), settings.live()),
        }),
        forgets: Default::default(),
        personalization: settings.live(),
    });
    home.page(&crate::common::whole_view("user-1"), false).await;
    let page = after_commits(&db, "the home build kept its shelves", || async {
        let page = home.page(&crate::common::whole_view("user-1"), false).await;
        shelf_of(&page.sections, SectionKey::TrendingArtists)
            .is_some()
            .then_some(page)
    })
    .await;
    page.sections
        .iter()
        .any(|section| section.key == SectionKey::WeeklyExploration)
}

/// Home over a ListenBrainz user who played the first `albums` of four
/// library albums in the app during the last 30 days (the first most), and
/// the fourth 40 days ago: its built Your Top Albums shelf, as (source,
/// album ids), and how often ListenBrainz was asked for their top albums.
async fn top_albums_after_plays(albums: usize) -> ((String, Vec<String>), usize) {
    let dir = crate::common::ScratchDir::new("home-top-albums");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db().clone();
    let now = 1_790_000_000_000_i64;
    let day = 86_400_000;
    let mut seed = String::from(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('user-1', 'Ada', 'user', 0); \
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1, 1);",
    );
    for n in 1..=4 {
        seed.push_str(&format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('al{n}', 'r1', 'g{n}', 'Album {n}', 'album {n}', 'a1', 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('t{n}', 'al{n}', 'r1', '/music/t{n}.flac', \
             't{n}.flac', 'h{n}', 1, 1, 's{n}', 'Song', 'song', 'Album {n}', 'album {n}', \
             'flac', 'indexed', 'scan', 1, 'automatic');"
        ));
        let (count, at) = if n == 4 {
            (5, now - 40 * day)
        } else if n <= albums {
            (5 - n, now - day)
        } else {
            (0, now)
        };
        for play in 0..count {
            seed.push_str(&format!(
                "INSERT INTO library_play_history (id, user_id, local_track_id, \
                 local_album_id, local_artist_id, track_name, artist_name, played_at) \
                 VALUES ('p{n}-{play}', 'user-1', 't{n}', 'al{n}', 'a1', 'Song', 'Aurora', \
                 {at});"
            ));
        }
    }
    db.write(Lane::Foreground, "home seed", move |tx| {
        tx.execute_batch(&seed).map_err(DbError::from)
    })
    .await
    .expect("seed");
    let script = Arc::new(Script {
        user_albums: vec![ListenedAlbum {
            release_group_mbid: Some(OTHER_RG.to_owned()),
            title: "Elsewhere".to_owned(),
            artist_name: "Everyone".to_owned(),
            artist_mbid: Some(OTHER_ARTIST.to_owned()),
            listen_count: 30,
        }],
        ..home_script()
    });
    let network: Arc<Script> = Arc::clone(&script);
    let listening = ListeningData::new(
        network,
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), Arc::new(SystemClock)),
    );
    let settings = crate::common::config_store(&dir);
    let integrations = || {
        droppedneedle_catalog::discover::content::IntegrationSettings::new(
            &settings,
            Arc::new(crate::common::bundles::NoDownloadSource),
        )
    };
    let clock = Arc::new(ManualClock::at(now));
    let warm = crate::common::bundles::cover_warm_at(&db, clock.clone());
    let home = LiveHome::new(HomeInputs {
        listening: listening.clone(),
        db: db.clone(),
        catalog: LocalCatalog::new(db.clone()),
        clock: clock.clone(),
        integrations: integrations(),
        warm: warm.clone(),
        covers: test_covers(&dir, clock.clone()),
        discover: DiscoverPages::new(PageInputs {
            listening,
            queue_db: QueueDb::new(db.clone()),
            db: db.clone(),
            catalog: LocalCatalog::new(db.clone()),
            clock,
            advanced: settings.live(),
            integrations: integrations(),
            warm,
            forgets: Default::default(),
            sound: SoundSearch::new(db.clone(), settings.live()),
        }),
        forgets: Default::default(),
        personalization: settings.live(),
    });
    home.page(&crate::common::whole_view("user-1"), false).await;
    let page = after_commits(&db, "the home build kept its shelves", || async {
        let page = home.page(&crate::common::whole_view("user-1"), false).await;
        shelf_of(&page.sections, SectionKey::TrendingArtists)
            .is_some()
            .then_some(page)
    })
    .await;
    let shelf = shelf_of(&page.sections, SectionKey::YourTopAlbums).expect("your top albums");
    let ids = shelf
        .items
        .iter()
        .filter_map(|item| match item {
            SectionItem::Album(album) => album.local_id.clone().or(album.musicbrainz_id.clone()),
            _ => None,
        })
        .collect();
    let source = serde_json::to_value(shelf.source).expect("source encodes");
    let reads = script.user_album_reads.load(Ordering::SeqCst);
    ((source.as_str().unwrap_or_default().to_owned(), ids), reads)
}

/// Your Top Albums comes from the person's own plays in the app over the
/// last 30 days, most played first, with no ListenBrainz read; with fewer
/// than three albums played, ListenBrainz's top albums stand in.
#[tokio::test]
async fn your_top_albums_come_from_plays_in_the_app() {
    let local = vec!["al1".to_owned(), "al2".to_owned(), "al3".to_owned()];
    assert_eq!(
        top_albums_after_plays(3).await,
        (("local".to_owned(), local), 0)
    );
    assert_eq!(
        top_albums_after_plays(2).await,
        (("listenbrainz".to_owned(), vec![OTHER_RG.to_owned()]), 1)
    );
}

/// Home's teaser is the first pick of the caller's set for this week they
/// have not answered, with its reason and its place in the set, and stays
/// on it while the next set is due but not built; once every pick is
/// answered it says so with the week's albums; with no set it is absent. Every read behind it is local: its whole answer
/// comes before the background build has read anything. Milestone
/// Anniversaries is a Home shelf of library albums with a round birthday
/// this year, oldest first.
#[tokio::test]
async fn home_teaser_is_the_next_pick_and_anniversaries_are_home() {
    use droppedneedle_catalog::discover::engine::weekly::{self, SetDay, day_on_or_before};

    let dir = crate::common::ScratchDir::new("home-teaser");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db().clone();
    let now = 1_790_000_000_000_i64;
    let this_year = 2026;
    let week = day_on_or_before(now, SetDay::DEFAULT);
    let group = |n: u8| format!("0a1b2c3d-0000-4000-8000-0000000000b{n}");
    let mut seed = String::from(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('user-1', 'Ada', 'user', 0), ('user-2', 'Bo', 'user', 0); \
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1, 1);",
    );
    for (n, year) in [(1, this_year - 10), (2, this_year - 30), (3, this_year - 7)] {
        seed += &format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at, year) \
             VALUES ('al{n}', 'r1', 'g{n}', 'Album {n}', 'album {n}', 'a1', 'automatic', 1, 1, \
             {year}); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('t{n}', 'al{n}', 'r1', '/music/t{n}.flac', \
             't{n}.flac', 'h{n}', 1, 1, 's{n}', 'Song', 'song', 'Album {n}', 'album {n}', \
             'flac', 'indexed', 'scan', 1, 'automatic');"
        );
    }
    seed += &format!(
        "INSERT INTO catalog_taste_builds (user_id, built_at, plays_counted, \
         imported_listens_counted, artists_played, seeds, incomplete) \
         VALUES ('user-1', {week}, 40, 0, 3, 3, 0); \
         INSERT INTO catalog_weekly_sets (user_id, week_start_at, built_at, plays_counted, \
         seeds, shelf_artists, shelf_albums, linked, tastes) \
         VALUES ('user-1', {week}, {week}, 40, 3, 1, 3, 0, '[]');"
    );
    for n in 1..=3 {
        seed += &format!(
            "INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no, \
             release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name, \
             primary_type, first_release_date, reason_line, evidence) VALUES ('user-1', \
             {week}, {n}, '{g}', '{g}', 'Pick {n}', '{OTHER_ARTIST}', 'Someone', 'Album', \
             '2016-03-01', 'Close to Aurora, number {n}.', '{{}}');",
            g = group(n)
        );
    }
    seed += &format!(
        "INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
         release_group_mbid, created_at) VALUES ('user-1', 'album', '{g}', 'no', '{g}', {now});",
        g = group(1)
    );
    db.write(Lane::Foreground, "home seed", move |tx| {
        tx.execute_batch(&seed).map_err(DbError::from)
    })
    .await
    .expect("seed");
    let listening = ListeningData::new(
        Arc::new(home_script()),
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), Arc::new(SystemClock)),
    );
    let settings = crate::common::config_store(&dir);
    let integrations = || {
        droppedneedle_catalog::discover::content::IntegrationSettings::new(
            &settings,
            Arc::new(crate::common::bundles::NoDownloadSource),
        )
    };
    let clock = Arc::new(ManualClock::at(now));
    let warm = crate::common::bundles::cover_warm_at(&db, clock.clone());
    let home = LiveHome::new(HomeInputs {
        listening: listening.clone(),
        db: db.clone(),
        catalog: LocalCatalog::new(db.clone()),
        clock: clock.clone(),
        integrations: integrations(),
        warm: warm.clone(),
        covers: test_covers(&dir, clock.clone()),
        discover: DiscoverPages::new(PageInputs {
            listening,
            queue_db: QueueDb::new(db.clone()),
            db: db.clone(),
            catalog: LocalCatalog::new(db.clone()),
            clock,
            advanced: settings.live(),
            integrations: integrations(),
            warm,
            forgets: Default::default(),
            sound: SoundSearch::new(db.clone(), settings.live()),
        }),
        forgets: Default::default(),
        personalization: settings.live(),
    });

    // The first visit answers before any provider shelf is built.
    let first = home.page(&crate::common::whole_view("user-1"), false).await;
    assert!(first.refreshing);
    assert!(shelf_of(&first.sections, SectionKey::TrendingArtists).is_none());
    let teaser = first.discover_preview.expect("a set is out");
    let next = teaser.next.expect("an open pick");
    assert_eq!(
        (
            next.pick_no,
            next.album.title.as_str(),
            next.reason.as_str()
        ),
        (2, "Pick 2", "Close to Aurora, number 2."),
        "the first pick not answered, with its reason"
    );
    assert_eq!(next.album.year, Some(2016));
    assert_eq!(teaser.albums.len(), 3, "2 of 3 this week");
    assert_eq!(teaser.next_set_at, week + 7 * 86_400_000);
    let a_week_on = week + 8 * 86_400_000;
    let kept = weekly::teaser(&db, &crate::common::whole_view("user-1"), a_week_on)
        .await
        .expect("the teaser reads")
        .and_then(|teaser| teaser.next);
    assert_eq!(
        kept.map(|pick| pick.pick_no),
        Some(2),
        "while the next set is due, last week's open pick stays"
    );
    // When taste is absent while due, Discover answers nothing_yet and teaser agrees (None).
    db.write(Lane::Foreground, "drop taste", |tx| {
        tx.execute(
            "DELETE FROM catalog_taste_builds WHERE user_id = 'user-1'",
            [],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("drop taste");
    assert!(
        weekly::teaser(&db, &crate::common::whole_view("user-1"), a_week_on)
            .await
            .expect("the teaser reads")
            .is_none(),
        "teaser agrees with nothing_yet when due without taste"
    );

    let anniversaries: Vec<(String, Option<String>)> =
        shelf_of(&first.sections, SectionKey::Anniversaries)
            .expect("an anniversaries shelf")
            .items
            .iter()
            .filter_map(|item| match item {
                SectionItem::Album(album) => {
                    Some((album.title.clone(), album.release_date.clone()))
                }
                _ => None,
            })
            .collect();
    assert_eq!(
        anniversaries,
        [
            ("Album 2".to_owned(), Some((this_year - 30).to_string())),
            ("Album 1".to_owned(), Some((this_year - 10).to_string())),
        ],
        "round birthdays only, oldest first"
    );

    let answered = format!(
        "INSERT INTO catalog_discover_feedback (user_id, target, target_mbid_lower, kind, \
         release_group_mbid, created_at) VALUES ('user-1', 'album', '{a}', 'know_it', '{a}', \
         {now}), ('user-1', 'album', '{b}', 'not_now', '{b}', {now});",
        a = group(2),
        b = group(3)
    );
    db.write(Lane::Foreground, "answers", move |tx| {
        tx.execute_batch(&answered).map_err(DbError::from)
    })
    .await
    .expect("answers");
    let all = home
        .page(&crate::common::whole_view("user-1"), false)
        .await
        .discover_preview
        .expect("the set is still out");
    assert_eq!(all.next, None, "every pick answered");
    assert_eq!(all.albums.len(), 3, "the week's albums, for the covers");
    assert_eq!(
        weekly::teaser(&db, &crate::common::whole_view("user-1"), a_week_on)
            .await
            .expect("the teaser reads"),
        None,
        "a due week with every pick answered has nothing to show"
    );

    assert_eq!(
        home.page(&crate::common::whole_view("user-2"), false)
            .await
            .discover_preview,
        None,
        "no set, no teaser"
    );
}

/// Home shows the weekly exploration playlist only while it is this
/// week's: the one dated 14 September is gone a week later.
#[tokio::test]
async fn home_shows_only_this_weeks_playlist() {
    assert!(!home_shows_weekly("2026-09-14T00:21:44.054723+00:00").await);
    assert!(home_shows_weekly("2026-09-21T00:00:00+00:00").await);
}

/// Latest Releases reads across the whole library by original release date,
/// agrees with All Albums and the decade shelves, skips undated albums,
/// retired albums and albums without indexed tracks, sits in YourLibrary
/// between LibraryAlbums and Anniversaries, and hides when switched off in
/// section preferences.
#[tokio::test]
async fn home_latest_releases_orders_by_original_date_and_respects_toggle() {
    let dir = crate::common::ScratchDir::new("home-latest-releases");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db().clone();
    let now = 1_790_000_000_000_i64;
    let mut seed = String::from(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('user-1', 'Ada', 'user', 0); \
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('a1', 'Aurora', 'aurora', 'group', 1, 1);",
    );
    // 16 recently added albums with older release years (1981..=1996) that
    // fill the top 15 of Recently Added; 1996 also triggers Anniversaries in 2026.
    for n in 1..=16_i64 {
        let year = 1980 + n;
        let created_at = 100 + n;
        seed += &format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at, year) \
             VALUES ('al-old-{n}', 'r1', 'g-old-{n}', 'Catalog {n}', 'catalog {n}', 'a1', \
             'automatic', {created_at}, {created_at}, {year}); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('t-old-{n}', 'al-old-{n}', 'r1', \
             '/music/old-{n}.flac', 'old-{n}.flac', 'h-old-{n}', 1, 1, 's-old-{n}', 'Song', \
             'song', 'Catalog {n}', 'catalog {n}', 'flac', 'indexed', 'scan', 1, 'automatic');"
        );
    }
    // Added long before the newest 15, but newest release years: 2026 and two 2025 ties.
    for (id, title, created_at, year) in [
        ("al-newest", "Brand New", 10, 2026),
        ("al-tie-early", "Tie Early", 20, 2025),
        ("al-tie-late", "Tie Late", 30, 2025),
    ] {
        seed += &format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at, year) \
             VALUES ('{id}', 'r1', 'g-{id}', '{title}', '{title}', 'a1', 'automatic', \
             {created_at}, {created_at}, {year}); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('t-{id}', '{id}', 'r1', \
             '/music/{id}.flac', '{id}.flac', 'h-{id}', 1, 1, 's-{id}', 'Song', 'song', \
             '{title}', '{title}', 'flac', 'indexed', 'scan', 1, 'automatic');"
        );
    }
    // Excluded: null release year, retired album, and album with only a missing track.
    seed += "\
        INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at, year) \
         VALUES ('al-null', 'r1', 'g-null', 'Untagged Year', 'untagged year', 'a1', \
         'automatic', 200, 200, NULL); \
        INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, availability, ingest_source, \
         imported_at, membership_source) VALUES ('t-null', 'al-null', 'r1', \
         '/music/null.flac', 'null.flac', 'h-null', 1, 1, 's-null', 'Song', 'song', \
         'Untagged Year', 'untagged year', 'flac', 'indexed', 'scan', 1, 'automatic'); \
        INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at, year, retired_into_album_id) \
         VALUES ('al-retired', 'r1', 'g-retired', 'Retired Album', 'retired album', 'a1', \
         'automatic', 201, 201, 2027, 'al-newest'); \
        INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, availability, ingest_source, \
         imported_at, membership_source) VALUES ('t-retired', 'al-retired', 'r1', \
         '/music/retired.flac', 'retired.flac', 'h-retired', 1, 1, 's-retired', 'Song', 'song', \
         'Retired Album', 'retired album', 'flac', 'indexed', 'scan', 1, 'automatic'); \
        INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, grouping_source, created_at, updated_at, year) \
         VALUES ('al-missing', 'r1', 'g-missing', 'Missing Track Album', 'missing track album', \
         'a1', 'automatic', 202, 202, 2028); \
        INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, availability, ingest_source, \
         imported_at, membership_source) VALUES ('t-missing', 'al-missing', 'r1', \
         '/music/missing.flac', 'missing.flac', 'h-missing', 1, 1, 's-missing', 'Song', 'song', \
         'Missing Track Album', 'missing track album', 'flac', 'missing', 'scan', 1, 'automatic'); \
         UPDATE local_albums SET year = 2016, original_release_date = '1976-08-25' \
         WHERE id = 'al-old-1'; \
         UPDATE local_albums SET year = NULL, original_release_date = '1982' \
         WHERE id = 'al-old-2'; \
         UPDATE local_albums SET year = 2026, original_release_date = '2025-11' \
         WHERE id = 'al-tie-early'; \
         UPDATE local_albums SET original_release_date = '2025-06-20' WHERE id = 'al-tie-late'; \
         UPDATE local_albums SET original_release_date = 'unknown' WHERE id = 'al-newest';";

    db.write(Lane::Foreground, "latest releases seed", move |tx| {
        tx.execute_batch(&seed).map_err(DbError::from)
    })
    .await
    .expect("seed");

    let listening = ListeningData::new(
        Arc::new(Script::default()),
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), Arc::new(SystemClock)),
    );
    let settings = crate::common::config_store(&dir);
    let integrations = || {
        droppedneedle_catalog::discover::content::IntegrationSettings::new(
            &settings,
            Arc::new(crate::common::bundles::NoDownloadSource),
        )
    };
    let clock = Arc::new(ManualClock::at(now));
    let warm = crate::common::bundles::cover_warm_at(&db, clock.clone());
    let home = LiveHome::new(HomeInputs {
        listening: listening.clone(),
        db: db.clone(),
        catalog: LocalCatalog::new(db.clone()),
        clock: clock.clone(),
        integrations: integrations(),
        warm: warm.clone(),
        covers: test_covers(&dir, clock.clone()),
        discover: DiscoverPages::new(PageInputs {
            listening,
            queue_db: QueueDb::new(db.clone()),
            db: db.clone(),
            catalog: LocalCatalog::new(db.clone()),
            clock,
            advanced: settings.live(),
            integrations: integrations(),
            warm,
            forgets: Default::default(),
            sound: SoundSearch::new(db.clone(), settings.live()),
        }),
        forgets: Default::default(),
        personalization: settings.live(),
    });

    let page = home.page(&crate::common::whole_view("user-1"), false).await;
    let section = page
        .sections
        .iter()
        .find(|section| section.key == SectionKey::LatestReleases)
        .expect("latest releases section");
    assert_eq!(section.zone, SectionZone::YourLibrary);
    let pos = |key: SectionKey| {
        page.sections
            .iter()
            .position(|section| section.key == key)
            .expect("section present")
    };
    assert!(
        pos(SectionKey::LibraryAlbums) < pos(SectionKey::LatestReleases)
            && pos(SectionKey::LatestReleases) < pos(SectionKey::Anniversaries),
        "Latest Releases sits after Library Albums and before Anniversaries"
    );

    let shelf = shelf_of(&page.sections, SectionKey::LatestReleases).expect("latest releases");
    assert_eq!(shelf.title, "Latest Releases");
    assert_eq!(shelf.source, Some(ShelfSource::Library));
    let albums: Vec<(String, Option<String>)> = shelf
        .items
        .iter()
        .filter_map(|item| match item {
            SectionItem::Album(album) => Some((album.title.clone(), album.release_date.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(albums.len(), 19);
    assert_eq!(
        &albums[..4],
        &[
            ("Brand New".to_owned(), Some("2026".to_owned())),
            ("Tie Early".to_owned(), Some("2025".to_owned())),
            ("Tie Late".to_owned(), Some("2025".to_owned())),
            ("Catalog 16".to_owned(), Some("1996".to_owned())),
        ],
        "original dates beat reissue years, including when only the month is known"
    );
    assert_eq!(
        albums.last(),
        Some(&("Catalog 1".to_owned(), Some("1976".to_owned())))
    );
    for forbidden in ["Untagged Year", "Retired Album", "Missing Track Album"] {
        assert!(
            !albums.iter().any(|(title, _)| title == forbidden),
            "{forbidden} must be skipped"
        );
    }

    let anniversaries: Vec<(String, Option<String>)> =
        shelf_of(&page.sections, SectionKey::Anniversaries)
            .expect("anniversaries shelf")
            .items
            .iter()
            .filter_map(|item| match item {
                SectionItem::Album(album) => {
                    Some((album.title.clone(), album.release_date.clone()))
                }
                _ => None,
            })
            .collect();
    assert_eq!(
        anniversaries,
        [
            ("Catalog 1".to_owned(), Some("1976".to_owned())),
            ("Catalog 6".to_owned(), Some("1986".to_owned())),
            ("Catalog 16".to_owned(), Some("1996".to_owned())),
        ],
        "anniversaries use original release year (1976 turning 50 before 1986 turning 40 and 1996 turning 30)"
    );

    let catalog = LocalCatalog::new(db.clone());
    let filter = AlbumFilter::default();
    let first = catalog
        .list_albums(
            &LibraryView::everything(),
            &filter,
            AlbumSort::Year,
            true,
            2,
            &After::default(),
        )
        .await
        .expect("newest albums");
    let after = After {
        key: first.next,
        ..After::default()
    };
    let rest = catalog
        .list_albums(
            &LibraryView::everything(),
            &filter,
            AlbumSort::Year,
            true,
            20,
            &after,
        )
        .await
        .expect("continue original-date order");
    let titles: Vec<_> = first
        .items
        .iter()
        .chain(&rest.items)
        .map(|a| a.title.as_str())
        .collect();
    assert!(
        titles[..albums.len()]
            .iter()
            .copied()
            .eq(albums.iter().map(|a| a.0.as_str()))
    );
    assert_eq!(titles.last(), Some(&"Untagged Year"));

    let oldest_first = catalog
        .list_albums(
            &LibraryView::everything(),
            &filter,
            AlbumSort::Year,
            false,
            2,
            &After::default(),
        )
        .await
        .expect("oldest albums first page");
    let oldest_after = After {
        key: oldest_first.next,
        ..After::default()
    };
    let oldest_rest = catalog
        .list_albums(
            &LibraryView::everything(),
            &filter,
            AlbumSort::Year,
            false,
            20,
            &oldest_after,
        )
        .await
        .expect("continue oldest original-date order");
    let oldest_titles: Vec<_> = oldest_first
        .items
        .iter()
        .chain(&oldest_rest.items)
        .map(|a| a.title.as_str())
        .collect();
    assert!(
        oldest_titles[..albums.len()]
            .iter()
            .copied()
            .eq(albums.iter().rev().map(|a| a.0.as_str()))
    );
    assert_eq!(oldest_titles.last(), Some(&"Untagged Year"));

    let decades = catalog
        .decades(&LibraryView::everything())
        .await
        .expect("decades");
    assert_eq!((decades[0].decade, decades[0].album_count), (1970, 1));
    assert!(!decades.iter().any(|shelf| shelf.decade == 2010));
    let filter = AlbumFilter {
        decade: Some(1970),
        ..AlbumFilter::default()
    };
    let decade = catalog
        .list_albums(
            &LibraryView::everything(),
            &filter,
            AlbumSort::Year,
            false,
            20,
            &After::default(),
        )
        .await
        .expect("1970s albums");
    assert_eq!(decade.total, 1);
    assert_eq!(
        (decade.items[0].id.as_str(), decade.items[0].year),
        ("al-old-1", Some(1976))
    );

    let hide_latest = serde_json::json!({
        "version": 1,
        "show_year_in_review": true,
        "items": [],
        "hidden": ["latest_releases"]
    })
    .to_string();
    db.write(Lane::Foreground, "hide latest releases", move |tx| {
        tx.execute(
            "INSERT INTO app_page_layouts (user_id, page, revision, document_json, updated_at) \
             VALUES ('user-1', 'home', 1, ?1, 1)",
            [&hide_latest],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("disable latest releases");

    let hidden = home.page(&crate::common::whole_view("user-1"), false).await;
    assert!(
        shelf_of(&hidden.sections, SectionKey::LatestReleases).is_none(),
        "hidden in Home page layout suppresses Latest Releases"
    );
}

#[tokio::test]
async fn home_layout_skipping_zero_lb_calls_local_covers_and_24_row_cap() {
    use droppedneedle_catalog::discover::engine::weekly::{SetDay, day_on_or_before};

    let dir = crate::common::ScratchDir::new("home-layout-skip");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db().clone();
    let now = 1_790_000_000_000_i64;
    let week = day_on_or_before(now, SetDay::DEFAULT);

    let mut seed = String::from(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('user-1', 'Ada', 'user', 0), ('user-2', 'Bo', 'user', 0); \
         INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('a1', 'Aurora', 'aurora', 'group', 1, 1);",
    );
    for n in 1..=26_i64 {
        let year = 1995 + n;
        seed += &format!(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
             created_at, updated_at, year) \
             VALUES ('al-{n}', 'r1', 'g-{n}', 'Album {n}', 'album {n}', 'Aurora', 'aurora', \
             'a1', 'automatic', {n}, {n}, {year}); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('t-{n}', 'al-{n}', 'r1', '/m/t-{n}.flac', \
             't-{n}.flac', 'h-{n}', 1, 1, 's-{n}', 'Track {n}', 'track {n}', 'Album {n}', \
             'album {n}', 'flac', 'indexed', 'scan', 1, 'automatic');"
        );
    }
    seed += &format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at, \
          retired_into_artist_id) VALUES \
          ('a-old', 'Aurora Old', 'aurora old', 'group', 1, 1, 'a1'), \
          ('a-guest', 'Guest Soloist', 'guest soloist', 'person', 1, 1, NULL); \
         INSERT INTO local_artist_external_identities \
          (local_artist_id, provider, provider_artist_id, decision_source, selected_at) VALUES \
          ('a-guest', 'musicbrainz', '66666666-6666-6666-6666-666666666666', 'manual', 1), \
          ('00000000-0000-4000-8000-000000000001', 'musicbrainz', \
           '89ad4ac3-39f7-470e-963a-56509c546377', 'manual', 1); \
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
          album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
          created_at, updated_at, year, retired_into_album_id) VALUES \
          ('al-old', 'r1', 'g-old', 'Album 2 Old', 'album 2 old', 'Aurora', 'aurora', \
           'a-old', 'automatic', 2, 2, 1997, 'al-2'), \
          ('al-va', 'r1', 'g-va', 'Compilation Hits', 'compilation hits', 'Various Artists', \
           'various artists', '00000000-0000-4000-8000-000000000001', 'automatic', 3, 3, 2005, NULL); \
         INSERT INTO local_album_external_identities \
          (local_album_id, provider, release_group_mbid, decision_source, selected_at) VALUES \
          ('al-3', 'musicbrainz', '55555555-5555-5555-5555-555555555555', 'manual', 1); \
         INSERT INTO local_album_artwork (local_album_id, source, version, updated_at) \
          VALUES ('al-1', 'folder', 4, 1), ('al-2', 'folder', 9, 1); \
         INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
          local_artist_id, release_group_mbid, track_name, artist_name, album_name, played_at) VALUES \
          ('p-local', 'user-1', 't-1', 'al-1', 'a1', NULL, 'Track 1', 'Aurora', 'Album 1', {now}), \
          ('p-merged', 'user-1', 't-2', 'al-old', 'a-old', NULL, 'Track 2', 'Aurora', 'Album 2', {t2}), \
          ('p-retired-only', 'user-1', NULL, 'al-old', 'a-old', NULL, 'Track 2 Ghost', 'Aurora', 'Album 2', {t3}), \
          ('p-dead-rg', 'user-1', NULL, NULL, NULL, '55555555-5555-5555-5555-555555555555', \
           'Dead Cover Track', 'Someone', 'Dead Cover Album', {t4}), \
          ('p-va-track', 'user-1', NULL, 'al-va', 'a-guest', NULL, 'Guest Cut', 'Guest Soloist', \
           'Compilation Hits', {t5}), \
          ('p-va-only', 'user-1', NULL, 'al-va', NULL, NULL, 'VA Cut', 'Various Artists', \
           'Compilation Hits', {t6}), \
          ('p-dead-local', 'user-1', 't-3', 'al-3', 'a1', '55555555-5555-5555-5555-555555555555', \
           'Track 3', 'Aurora', 'Album 3', {t7}); \
         INSERT INTO catalog_weekly_sets (user_id, week_start_at, built_at, plays_counted, \
         seeds, shelf_artists, shelf_albums, linked, tastes) \
         VALUES ('user-1', {week}, {week}, 40, 3, 1, 3, 0, '[]'); \
         INSERT INTO catalog_weekly_set_picks (user_id, week_start_at, pick_no, \
         release_group_mbid_lower, release_group_mbid, title, artist_mbid, artist_name, \
         primary_type, first_release_date, reason_line, evidence) VALUES ('user-1', {week}, 1, \
         '{OTHER_RG}', '{OTHER_RG}', 'Pick 1', '{OTHER_ARTIST}', 'Someone', 'Album', '2020-01-01', \
         'Reason', '{{}}');",
        t2 = now - 1000,
        t3 = now - 2000,
        t4 = now - 3000,
        t5 = now - 4000,
        t6 = now - 5000,
        t7 = now - 6000,
    );
    db.write(Lane::Foreground, "home layout seed", move |tx| {
        tx.execute_batch(&seed).map_err(DbError::from)
    })
    .await
    .expect("seed");

    let script = Arc::new(Script {
        weekly: Some(crate::discover_page::weekly_playlist(
            "2026-09-21T00:00:00+00:00",
        )),
        user_albums: vec![ListenedAlbum {
            release_group_mbid: Some(OTHER_RG.to_owned()),
            title: "Elsewhere".to_owned(),
            artist_name: "Everyone".to_owned(),
            artist_mbid: Some(OTHER_ARTIST.to_owned()),
            listen_count: 30,
        }],
        ..home_script()
    });
    let network: Arc<Script> = Arc::clone(&script);
    let listening = ListeningData::new(
        network,
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), Arc::new(SystemClock)),
    );
    let settings = crate::common::config_store(&dir);
    let integrations = || {
        droppedneedle_catalog::discover::content::IntegrationSettings::new(
            &settings,
            Arc::new(crate::common::bundles::NoDownloadSource),
        )
    };
    let clock = Arc::new(ManualClock::at(now));
    let warm = crate::common::bundles::cover_warm_at(&db, clock.clone());
    let covers = test_covers(&dir, clock.clone());
    covers
        .put_miss(
            "caa:release-group:55555555-5555-5555-5555-555555555555:500",
            3600,
        )
        .await;
    let home = LiveHome::new(HomeInputs {
        listening: listening.clone(),
        db: db.clone(),
        catalog: LocalCatalog::new(db.clone()),
        clock: clock.clone(),
        integrations: integrations(),
        warm: warm.clone(),
        covers,
        discover: DiscoverPages::new(PageInputs {
            listening,
            queue_db: QueueDb::new(db.clone()),
            db: db.clone(),
            catalog: LocalCatalog::new(db.clone()),
            clock,
            advanced: settings.live(),
            integrations: integrations(),
            warm,
            forgets: Default::default(),
            sound: SoundSearch::new(db.clone(), settings.live()),
        }),
        forgets: Default::default(),
        personalization: settings.live(),
    });

    // Hide all 6 provider shelves + discover_preview_card in user-1's personal Home layout.
    // Also place `recently_added` in BOTH `items` and `hidden` plus non-string entries in
    // `hidden`: `items` must win over `hidden` and non-string entries must be ignored.
    let hide_providers_doc = serde_json::json!({
        "version": 1,
        "show_year_in_review": true,
        "items": [
            { "kind": "builtin", "id": "bi_recently_added", "widget": "recently_added", "width": "full" }
        ],
        "hidden": [
            "recently_added",
            42,
            null,
            "popular_albums",
            "trending_artists",
            "weekly_exploration",
            "your_top_albums",
            "genre_list",
            "favorite_artists",
            "discover_preview_card"
        ]
    })
    .to_string();
    db.write(Lane::Foreground, "hide providers", move |tx| {
        tx.execute(
            "INSERT INTO app_page_layouts (user_id, page, revision, document_json, updated_at) \
             VALUES ('user-1', 'home', 1, ?1, 1)",
            [&hide_providers_doc],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("insert layout");

    let page = home.page(&crate::common::whole_view("user-1"), false).await;
    assert!(
        !page.refreshing,
        "hiding all 6 provider shelves must not kick off a background refresh"
    );
    assert!(
        page.discover_preview.is_none(),
        "hiding discover_preview_card must skip loading the discover teaser"
    );
    assert!(
        home.warm("user-1").await,
        "warm must return true when all 6 provider shelves are hidden so scheduler keeps normal cadence"
    );
    let lb_calls = script.sitewide_artist_reads.load(Ordering::SeqCst)
        + script.sitewide_album_reads.load(Ordering::SeqCst)
        + script.user_album_reads.load(Ordering::SeqCst)
        + script.loved_reads.load(Ordering::SeqCst)
        + script.genre_reads.load(Ordering::SeqCst)
        + script.weekly_reads.load(Ordering::SeqCst);
    assert_eq!(
        lb_calls, 0,
        "zero ListenBrainz calls when all 6 provider shelves are hidden"
    );

    // 24-row cap on Home library shelves (26 albums seeded -> 24 returned), and `items` won
    // over `hidden` for `recently_added` even with non-string entries in `hidden`.
    let recent = shelf_of(&page.sections, SectionKey::RecentlyAdded).expect("recently added");
    assert_eq!(recent.items.len(), 24, "RecentlyAdded serves up to 24 rows");
    let Some(SectionItem::Album(newest_artless)) = recent.items.first() else {
        panic!("expected Album item in RecentlyAdded");
    };
    assert_eq!(newest_artless.local_id.as_deref(), Some("al-26"));
    assert_eq!(
        newest_artless.cover_url, None,
        "artless unlinked local album omits cover_url"
    );
    let latest = shelf_of(&page.sections, SectionKey::LatestReleases).expect("latest releases");
    assert_eq!(
        latest.items.len(),
        24,
        "LatestReleases serves up to 24 rows"
    );
    assert_eq!(
        droppedneedle_catalog::discover::new_releases::ON_HOME,
        14,
        "Home NewFromYourArtists cap supports a 3-row Full widget"
    );

    // RecentlyPlayed attaches local artwork cover_url on local-only plays, resolves merged
    // albums/artists (both via live track and via retired_into_*), and omits known-missing
    // release-group fallback cover URLs.
    let played = shelf_of(&page.sections, SectionKey::RecentlyPlayed).expect("recently played");
    let tracks: Vec<&droppedneedle_catalog::discover::models::TrackRef> = played
        .items
        .iter()
        .map(|item| match item {
            SectionItem::Track(track) => track,
            other => panic!("expected Track item in RecentlyPlayed, got {other:?}"),
        })
        .collect();
    assert_eq!(tracks.len(), 7);
    assert_eq!(
        tracks[0].cover_url.as_deref(),
        Some("/api/v3/covers/album/al-1?size=250&v=4"),
        "local-only play carries local album artwork cover_url"
    );
    assert_eq!(tracks[0].local_album_id.as_deref(), Some("al-1"));
    assert_eq!(tracks[0].local_artist_id.as_deref(), Some("a1"));

    assert_eq!(
        tracks[1].local_album_id.as_deref(),
        Some("al-2"),
        "play whose track moved onto survivor album prefers live track's album"
    );
    assert_eq!(tracks[1].local_artist_id.as_deref(), Some("a1"));
    assert_eq!(
        tracks[1].cover_url.as_deref(),
        Some("/api/v3/covers/album/al-2?size=250&v=9")
    );

    assert_eq!(
        tracks[2].local_album_id.as_deref(),
        Some("al-2"),
        "trackless play on retired album follows retired_into_album_id to survivor"
    );
    assert_eq!(tracks[2].local_artist_id.as_deref(), Some("a1"));
    assert_eq!(
        tracks[2].cover_url.as_deref(),
        Some("/api/v3/covers/album/al-2?size=250&v=9")
    );

    assert_eq!(
        tracks[3].cover_url, None,
        "known-missing release-group fallback cover URL is omitted"
    );

    assert_eq!(tracks[4].local_album_id.as_deref(), Some("al-va"));
    assert_eq!(
        tracks[4].local_artist_id.as_deref(),
        Some("a-guest"),
        "track on a VA compilation links to the track's own artist, not Various Artists"
    );
    assert_eq!(
        tracks[4].artist_id.as_deref(),
        Some("66666666-6666-6666-6666-666666666666")
    );

    assert_eq!(tracks[5].local_album_id.as_deref(), Some("al-va"));
    assert_eq!(
        tracks[5].cover_url, None,
        "artless unlinked local play omits cover_url"
    );
    assert_eq!(
        tracks[5].local_artist_id, None,
        "play resolving to Various Artists must not leak a local artist link"
    );
    assert_eq!(
        tracks[5].artist_id, None,
        "play resolving to Various Artists must not leak a MusicBrainz artist id"
    );

    assert_eq!(tracks[6].local_album_id.as_deref(), Some("al-3"));
    assert_eq!(
        tracks[6].cover_url, None,
        "local play without local art omits cover_url when its release group is in missing_covers"
    );

    // Hiding all built-in shelves empties page.sections completely and skips all local reads.
    let hide_all_doc = serde_json::json!({
        "version": 1,
        "show_year_in_review": true,
        "items": [],
        "hidden": [
            "popular_albums",
            "trending_artists",
            "weekly_exploration",
            "your_top_albums",
            "genre_list",
            "favorite_artists",
            "recently_played",
            "recently_added",
            "new_from_your_artists",
            "library_artists",
            "library_albums",
            "latest_releases",
            "anniversaries",
            "discover_preview_card"
        ]
    })
    .to_string();
    db.write(Lane::Foreground, "hide all home builtins", move |tx| {
        tx.execute(
            "UPDATE app_page_layouts SET document_json = ?1 WHERE user_id = 'user-1' AND page = 'home'",
            [&hide_all_doc],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("update layout");

    let empty = home.page(&crate::common::whole_view("user-1"), false).await;
    assert!(empty.sections.is_empty());
    assert!(empty.discover_preview.is_none());
    assert!(!empty.refreshing);

    // PersonalizationMode::Force overrides user-1's personal row with the shared house layout.
    let shared_doc = serde_json::json!({
        "version": 1,
        "show_year_in_review": true,
        "items": [],
        "hidden": [
            "popular_albums",
            "trending_artists",
            "weekly_exploration",
            "your_top_albums",
            "genre_list",
            "favorite_artists",
            "library_artists",
            "library_albums",
            "latest_releases",
            "anniversaries",
            "new_from_your_artists",
            "discover_preview_card"
        ]
    })
    .to_string();
    db.write(Lane::Foreground, "seed shared house layout", move |tx| {
        tx.execute(
            "INSERT INTO app_shared_page_layouts (page, revision, document_json, updated_at) \
             VALUES ('home', 1, ?1, 1)",
            [&shared_doc],
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("insert shared layout");

    settings
        .save(
            droppedneedle_kernel::runtime_config::sections::Personalization {
                mode: droppedneedle_kernel::runtime_config::sections::PersonalizationMode::Force,
            },
        )
        .await
        .expect("save force mode");

    let forced = home.page(&crate::common::whole_view("user-1"), false).await;
    let forced_keys: Vec<SectionKey> = forced.sections.iter().map(|s| s.key).collect();
    assert_eq!(
        forced_keys,
        vec![SectionKey::RecentlyPlayed, SectionKey::RecentlyAdded],
        "Force mode applies shared house layout over user-1's personal row"
    );
    assert!(!forced.refreshing);

    // PersonalizationMode::HouseDefault lets rowless user-2 inherit shared layout while
    // user-1 keeps their own empty personal layout.
    settings
        .save(droppedneedle_kernel::runtime_config::sections::Personalization {
            mode: droppedneedle_kernel::runtime_config::sections::PersonalizationMode::HouseDefault,
        })
        .await
        .expect("save house_default mode");

    assert!(
        home.page(&crate::common::whole_view("user-1"), false)
            .await
            .sections
            .is_empty(),
        "user-1 keeps personal layout in house_default mode"
    );
    let inherited = home.page(&crate::common::whole_view("user-2"), false).await;
    assert!(
        shelf_of(&inherited.sections, SectionKey::RecentlyAdded).is_some(),
        "rowless user-2 inherits shared house layout in house_default mode"
    );
    assert!(
        shelf_of(&inherited.sections, SectionKey::LibraryArtists).is_none(),
        "rowless user-2 inherits shared house hidden sections"
    );
    assert!(!inherited.refreshing);

    let total_lb_calls = script.sitewide_artist_reads.load(Ordering::SeqCst)
        + script.sitewide_album_reads.load(Ordering::SeqCst)
        + script.user_album_reads.load(Ordering::SeqCst)
        + script.loved_reads.load(Ordering::SeqCst)
        + script.genre_reads.load(Ordering::SeqCst)
        + script.weekly_reads.load(Ordering::SeqCst);
    assert_eq!(
        total_lb_calls, 0,
        "still zero ListenBrainz calls across all checks"
    );
}

#[tokio::test]
async fn your_top_albums_skips_accounts_and_jellyfin_resolution() {
    use droppedneedle_catalog::discover::charts::LiveCharts;
    use droppedneedle_catalog::discover::listening::band_links::BandLink;
    use droppedneedle_catalog::discover::listening::{
        JellyfinList, ListenSource, ListeningNetwork, LovedTrack, PlayedArtist, Read,
        SourceContext, StatsRange, TagAlbum, UserMusic, WeeklyPlaylist,
    };
    use droppedneedle_catalog::discover::ports::BoxFuture;
    use droppedneedle_catalog::metadata::artist::ReleaseGroupItem;
    use droppedneedle_providers::RequestPriority;
    use droppedneedle_providers::listenbrainz::{
        ArtistPopularity, ReleaseGroupCounts, ScoredSimilarArtist,
    };
    use std::collections::HashMap;

    struct LbOnlyNetwork(Arc<Script>);

    impl ListeningNetwork for LbOnlyNetwork {
        fn source(&self) -> SourceContext {
            self.0.source()
        }
        fn accounts<'a>(&'a self, _user_id: &'a str) -> BoxFuture<'a, UserMusic> {
            panic!("your_top_albums must use listenbrainz_account instead of accounts()")
        }
        fn listenbrainz_account<'a>(&'a self, _user_id: &'a str) -> BoxFuture<'a, Option<String>> {
            Box::pin(async { Some("ada".to_owned()) })
        }
        fn listenbrainz_ready(&self) -> bool {
            self.0.listenbrainz_ready()
        }
        fn sitewide_artists(
            &self,
            range: StatsRange,
            count: u32,
            offset: u32,
            priority: RequestPriority,
        ) -> Read<'_, Vec<ArtistRow>> {
            self.0.sitewide_artists(range, count, offset, priority)
        }
        fn sitewide_albums(
            &self,
            range: StatsRange,
            count: u32,
            offset: u32,
            priority: RequestPriority,
        ) -> Read<'_, Vec<ListenedAlbum>> {
            self.0.sitewide_albums(range, count, offset, priority)
        }
        fn user_artists<'a>(
            &'a self,
            username: &'a str,
            range: StatsRange,
            count: u32,
            offset: u32,
            priority: RequestPriority,
        ) -> Read<'a, Vec<ArtistRow>> {
            self.0
                .user_artists(username, range, count, offset, priority)
        }
        fn user_albums<'a>(
            &'a self,
            username: &'a str,
            range: StatsRange,
            count: u32,
            offset: u32,
            priority: RequestPriority,
        ) -> Read<'a, Vec<ListenedAlbum>> {
            self.0.user_albums(username, range, count, offset, priority)
        }
        fn scored_similar<'a>(
            &'a self,
            artist_mbid: &'a str,
            priority: RequestPriority,
        ) -> Read<'a, Vec<ScoredSimilarArtist>> {
            self.0.scored_similar(artist_mbid, priority)
        }
        fn artist_listeners<'a>(
            &'a self,
            artist_mbids: &'a [String],
            priority: RequestPriority,
        ) -> Read<'a, HashMap<String, ArtistPopularity>> {
            self.0.artist_listeners(artist_mbids, priority)
        }
        fn discography<'a>(
            &'a self,
            artist_mbid: &'a str,
            priority: RequestPriority,
        ) -> Read<'a, Option<Vec<ReleaseGroupItem>>> {
            self.0.discography(artist_mbid, priority)
        }
        fn band_links<'a>(
            &'a self,
            artist_mbid: &'a str,
            priority: RequestPriority,
        ) -> Read<'a, Option<Vec<BandLink>>> {
            self.0.band_links(artist_mbid, priority)
        }
        fn release_group_counts<'a>(
            &'a self,
            release_group_mbids: &'a [String],
            priority: RequestPriority,
        ) -> Read<'a, HashMap<String, ReleaseGroupCounts>> {
            self.0.release_group_counts(release_group_mbids, priority)
        }
        fn genres<'a>(
            &'a self,
            username: &'a str,
            priority: RequestPriority,
        ) -> Read<'a, Vec<(String, i64)>> {
            self.0.genres(username, priority)
        }
        fn loved<'a>(
            &'a self,
            username: &'a str,
            count: u32,
            priority: RequestPriority,
        ) -> Read<'a, Vec<LovedTrack>> {
            self.0.loved(username, count, priority)
        }
        fn weekly_playlist<'a>(
            &'a self,
            user_id: &'a str,
            username: &'a str,
            priority: RequestPriority,
        ) -> Read<'a, Option<WeeklyPlaylist>> {
            self.0.weekly_playlist(user_id, username, priority)
        }
        fn recording_groups<'a>(
            &'a self,
            user_id: &'a str,
            recording_mbids: &'a [String],
            priority: RequestPriority,
        ) -> Read<'a, HashMap<String, String>> {
            self.0.recording_groups(user_id, recording_mbids, priority)
        }
        fn tag_albums<'a>(
            &'a self,
            tag: &'a str,
            limit: u32,
            offset: u32,
            priority: RequestPriority,
        ) -> Read<'a, Vec<TagAlbum>> {
            self.0.tag_albums(tag, limit, offset, priority)
        }
        fn tag_artists<'a>(
            &'a self,
            tag: &'a str,
            limit: u32,
            offset: u32,
            priority: RequestPriority,
        ) -> Read<'a, Vec<ArtistRow>> {
            self.0.tag_artists(tag, limit, offset, priority)
        }
        fn release_group_of<'a>(
            &'a self,
            release_mbid: &'a str,
            priority: RequestPriority,
        ) -> Read<'a, Option<String>> {
            self.0.release_group_of(release_mbid, priority)
        }
        fn jellyfin_artists<'a>(
            &'a self,
            user_id: &'a str,
            list: JellyfinList,
            limit: u32,
        ) -> Read<'a, Vec<ArtistRow>> {
            self.0.jellyfin_artists(user_id, list, limit)
        }
        fn jellyfin_plays<'a>(
            &'a self,
            user_id: &'a str,
            limit: u32,
        ) -> Read<'a, Vec<PlayedArtist>> {
            self.0.jellyfin_plays(user_id, limit)
        }
    }

    let dir = crate::common::ScratchDir::new("charts-lb-only-account");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db().clone();
    let clock: Arc<dyn droppedneedle_kernel::clock::Clock> = Arc::new(SystemClock);
    let script = Arc::new(Script {
        user_albums: vec![ListenedAlbum {
            release_group_mbid: Some(OTHER_RG.to_owned()),
            title: "Kid A".to_owned(),
            artist_name: "Radiohead".to_owned(),
            artist_mbid: Some(OTHER_ARTIST.to_owned()),
            listen_count: 42,
        }],
        ..home_script()
    });
    let listening = ListeningData::new(
        Arc::new(LbOnlyNetwork(script)),
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), clock.clone()),
    );
    let charts = LiveCharts::new(listening, db, clock);
    let page = charts
        .your_top_albums(
            &crate::common::whole_view("user-1"),
            StatsRange::ThisMonth,
            10,
            0,
            ListenSource::Listenbrainz,
        )
        .await
        .expect("your_top_albums succeeds without calling accounts()");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].title, "Kid A");
}

#[tokio::test]
async fn your_albums_daily_crate_shuffle_excludes_recently_added_and_rotates_next_day() {
    use std::collections::HashSet;

    let dir = crate::common::ScratchDir::new("home-daily-crate");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db().clone();
    let settings = crate::common::config_store(&dir.join("settings"));
    db.write(Lane::Foreground, "test.seed_crate", |tx| {
        tx.execute(
            "INSERT INTO auth_users (id, display_name, role, created_at)
             VALUES ('user-1', 'Ada', 'user', 0), ('user-2', 'Bea', 'user', 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar-1', 'Crate Artist', 'crate artist', 'person', 1000, 1000)",
            [],
        )?;
        for i in 0..30_i64 {
            let al = format!("al-{i:02}");
            let tr = format!("tr-{i:02}");
            let title = format!("Album {i:02}");
            let title_folded = format!("album {i:02}");
            let ts = 1_700_000_000_000_i64 + i * 60_000;
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, album_artist_name, year, grouping_source, created_at, updated_at)
                 VALUES (?1, 'r1', ?1, ?2, ?3, 'ar-1', 'Crate Artist', 2020, 'automatic', ?4, ?4)",
                rusqlite::params![al, title, title_folded, ts],
            )?;
            tx.execute(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                 album_title, album_title_folded, file_format, bit_rate, ingest_source,
                 imported_at, membership_source, availability)
                 VALUES (?1, ?2, 'r1', ?3, ?3, ?1, 100, 1, 'rev1', 'Song', 'song', ?4, ?5,
                 'flac', 900, 'scan', ?6, 'automatic', 'indexed')",
                rusqlite::params![tr, al, format!("crate/{al}.flac"), title, title_folded, ts],
            )?;
        }
        Ok::<_, DbError>(())
    })
    .await
    .unwrap();

    let day1 = 1_790_000_000_000_i64;
    let day2 = day1 + 86_400_000;
    let clock = Arc::new(ManualClock::at(day1));
    let listening = ListeningData::new(
        Arc::new(Script::default()),
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), clock.clone()),
    );
    let integrations = || {
        droppedneedle_catalog::discover::content::IntegrationSettings::new(
            &settings,
            Arc::new(crate::common::bundles::NoDownloadSource),
        )
    };
    let warm = crate::common::bundles::cover_warm_at(&db, clock.clone());
    let home = LiveHome::new(HomeInputs {
        listening: listening.clone(),
        db: db.clone(),
        catalog: LocalCatalog::new(db.clone()),
        clock: clock.clone(),
        integrations: integrations(),
        warm: warm.clone(),
        covers: test_covers(&dir, clock.clone()),
        discover: DiscoverPages::new(PageInputs {
            listening,
            queue_db: QueueDb::new(db.clone()),
            db: db.clone(),
            catalog: LocalCatalog::new(db.clone()),
            clock: clock.clone(),
            advanced: settings.live(),
            integrations: integrations(),
            warm,
            forgets: Default::default(),
            sound: SoundSearch::new(db.clone(), settings.live()),
        }),
        forgets: Default::default(),
        personalization: settings.live(),
    });

    let view = crate::common::whole_view("user-1");
    let ids_of =
        |sections: &[droppedneedle_catalog::discover::models::PageSection], key| -> Vec<String> {
            shelf_of(sections, key)
                .expect("shelf present")
                .items
                .iter()
                .filter_map(|item| match item {
                    SectionItem::Album(a) => a.local_id.clone(),
                    _ => None,
                })
                .collect()
        };

    let first = home.page(&view, false).await;
    let second = home.page(&view, false).await;
    let recent_ids: HashSet<String> = ids_of(&first.sections, SectionKey::RecentlyAdded)
        .into_iter()
        .collect();
    let crate_day1_a = ids_of(&first.sections, SectionKey::LibraryAlbums);
    let crate_day1_b = ids_of(&second.sections, SectionKey::LibraryAlbums);

    assert_eq!(
        crate_day1_a, crate_day1_b,
        "deterministic within the same UTC day"
    );
    assert_eq!(crate_day1_a.len(), 6, "30 total minus 24 in Recently Added");
    assert!(
        crate_day1_a.iter().all(|id| !recent_ids.contains(id)),
        "Your Albums must exclude albums already shown in Recently Added"
    );

    // "Your Artists" sets album_count and leaves listen_count None.
    let artists_shelf = shelf_of(&first.sections, SectionKey::LibraryArtists).expect("artists");
    let SectionItem::Artist(top_artist) = &artists_shelf.items[0] else {
        panic!("expected artist item");
    };
    assert_eq!(top_artist.album_count, Some(30));
    assert_eq!(top_artist.listen_count, None);

    // Different user on the same UTC day gets a different deterministic crate order.
    let other_user = home.page(&crate::common::whole_view("user-2"), false).await;
    let crate_user2 = ids_of(&other_user.sections, SectionKey::LibraryAlbums);
    assert_eq!(crate_user2.len(), 6);
    assert_ne!(
        crate_day1_a, crate_user2,
        "daily crate shuffle must be seeded per user"
    );

    // Next UTC day rotates the deterministic crate order.
    clock.set(day2);
    let next_day = home.page(&view, false).await;
    let crate_day2 = ids_of(&next_day.sections, SectionKey::LibraryAlbums);
    assert_eq!(crate_day2.len(), 6);
    assert_ne!(
        crate_day1_a, crate_day2,
        "crate shuffle rotates on a new UTC day"
    );
}

#[tokio::test]
async fn your_albums_small_library_falls_back_when_all_albums_in_recently_added() {
    let dir = crate::common::ScratchDir::new("home-crate-small-fallback");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db().clone();
    let settings = crate::common::config_store(&dir.join("settings"));
    db.write(Lane::Foreground, "test.seed_small_crate", |tx| {
        tx.execute(
            "INSERT INTO auth_users (id, display_name, role, created_at)
             VALUES ('user-1', 'Ada', 'user', 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
             VALUES ('ar-1', 'Small Crate Artist', 'small crate artist', 'person', 1000, 1000)",
            [],
        )?;
        for i in 0..10_i64 {
            let al = format!("al-{i:02}");
            let tr = format!("tr-{i:02}");
            let title = format!("Small {i:02}");
            let title_folded = format!("small {i:02}");
            let ts = 1_700_000_000_000_i64 + i * 60_000;
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
                 album_artist_id, album_artist_name, year, grouping_source, created_at, updated_at)
                 VALUES (?1, 'r1', ?1, ?2, ?3, 'ar-1', 'Small Crate Artist', 2020, 'automatic', ?4, ?4)",
                rusqlite::params![al, title, title_folded, ts],
            )?;
            tx.execute(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                 album_title, album_title_folded, file_format, bit_rate, ingest_source,
                 imported_at, membership_source, availability)
                 VALUES (?1, ?2, 'r1', ?3, ?3, ?1, 100, 1, 'rev1', 'Song', 'song', ?4, ?5,
                 'flac', 900, 'scan', ?6, 'automatic', 'indexed')",
                rusqlite::params![tr, al, format!("small/{al}.flac"), title, title_folded, ts],
            )?;
        }
        Ok::<_, DbError>(())
    })
    .await
    .unwrap();

    let clock = Arc::new(ManualClock::at(1_790_000_000_000_i64));
    let listening = ListeningData::new(
        Arc::new(Script::default()),
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), clock.clone()),
    );
    let integrations = || {
        droppedneedle_catalog::discover::content::IntegrationSettings::new(
            &settings,
            Arc::new(crate::common::bundles::NoDownloadSource),
        )
    };
    let warm = crate::common::bundles::cover_warm_at(&db, clock.clone());
    let home = LiveHome::new(HomeInputs {
        listening: listening.clone(),
        db: db.clone(),
        catalog: LocalCatalog::new(db.clone()),
        clock: clock.clone(),
        integrations: integrations(),
        warm: warm.clone(),
        covers: test_covers(&dir, clock.clone()),
        discover: DiscoverPages::new(PageInputs {
            listening,
            queue_db: QueueDb::new(db.clone()),
            db: db.clone(),
            catalog: LocalCatalog::new(db.clone()),
            clock: clock.clone(),
            advanced: settings.live(),
            integrations: integrations(),
            warm,
            forgets: Default::default(),
            sound: SoundSearch::new(db.clone(), settings.live()),
        }),
        forgets: Default::default(),
        personalization: settings.live(),
    });

    let page = home.page(&crate::common::whole_view("user-1"), false).await;
    let recent = shelf_of(&page.sections, SectionKey::RecentlyAdded).expect("recently added");
    let crate_shelf = shelf_of(&page.sections, SectionKey::LibraryAlbums)
        .expect("small library must fall back instead of hiding Your Albums");
    assert_eq!(recent.items.len(), 10);
    assert_eq!(crate_shelf.items.len(), 10);
}

#[tokio::test]
async fn popular_albums_dedupes_across_pages_and_missing_mbids() {
    use droppedneedle_catalog::discover::charts::LiveCharts;
    use droppedneedle_catalog::discover::listening::{ListenSource, StatsRange};

    let dir = crate::common::ScratchDir::new("charts-popular-dedupe");
    let runtime = crate::common::scratch_runtime(&dir.join("app.db")).await;
    let db = runtime.db().clone();
    let clock: Arc<dyn droppedneedle_kernel::clock::Clock> = Arc::new(SystemClock);
    let script = Arc::new(Script {
        sitewide_albums: vec![
            ListenedAlbum {
                release_group_mbid: Some(OWNED_RG.to_owned()),
                title: "Album A".to_owned(),
                artist_name: "Artist A".to_owned(),
                artist_mbid: Some(OWNED_ARTIST.to_owned()),
                listen_count: 500,
            },
            ListenedAlbum {
                release_group_mbid: None,
                title: "Untagged Gem".to_owned(),
                artist_name: "Indie Act".to_owned(),
                artist_mbid: None,
                listen_count: 400,
            },
            // Duplicate of Untagged Gem (missing MBID, different case) crossing page boundary.
            ListenedAlbum {
                release_group_mbid: None,
                title: "untagged gem".to_owned(),
                artist_name: "indie act".to_owned(),
                artist_mbid: None,
                listen_count: 450,
            },
            // Duplicate of Album A crossing page boundary.
            ListenedAlbum {
                release_group_mbid: Some(OWNED_RG.to_owned()),
                title: "Album A".to_owned(),
                artist_name: "Artist A".to_owned(),
                artist_mbid: Some(OWNED_ARTIST.to_owned()),
                listen_count: 300,
            },
            // Distinct self-titled release group with the same artist + title must stay separate.
            ListenedAlbum {
                release_group_mbid: Some(OTHER_RG.to_owned()),
                title: "Album A".to_owned(),
                artist_name: "Artist A".to_owned(),
                artist_mbid: Some(OWNED_ARTIST.to_owned()),
                listen_count: 200,
            },
        ],
        ..home_script()
    });
    let listening = ListeningData::new(
        script,
        droppedneedle_providers::Providers::closed().cache,
        KeptFacts::new(db.clone(), clock.clone()),
    );
    let charts = LiveCharts::new(listening, db, clock);
    let view = crate::common::whole_view("user-1");

    let p1 = charts
        .popular_albums(
            &view,
            StatsRange::ThisWeek,
            2,
            0,
            ListenSource::Listenbrainz,
        )
        .await
        .expect("page 1");
    assert_eq!(p1.items.len(), 2);
    assert!(p1.has_more);
    assert_eq!(p1.items[0].title, "Album A");
    assert_eq!(p1.items[0].musicbrainz_id.as_deref(), Some(OWNED_RG));
    assert!(p1.items[1].title.eq_ignore_ascii_case("Untagged Gem"));
    assert_eq!(p1.items[1].listen_count, Some(450));

    let p2 = charts
        .popular_albums(
            &view,
            StatsRange::ThisWeek,
            2,
            2,
            ListenSource::Listenbrainz,
        )
        .await
        .expect("page 2");
    assert_eq!(p2.items.len(), 1);
    assert!(!p2.has_more);
    assert_eq!(p2.items[0].title, "Album A");
    assert_eq!(p2.items[0].musicbrainz_id.as_deref(), Some(OTHER_RG));
}
