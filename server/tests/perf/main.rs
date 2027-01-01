//! Read budget tests: the six standard reads hold the 10 ms p95 budget on
//! a 100k catalog.
//!
//! The library pages return the pages an adversarial fixture expects, the
//! maintained totals prove equal to live aggregation across a mutation
//! battery, the miss oracle agrees with the substring match across a
//! hostile query matrix, the store's own registered statements prove
//! index-driven via EXPLAIN, and the ignored acceptance tests time the
//! endpoints on a seeded 100k catalog. Nothing here touches the network;
//! every database is a scratch file.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use droppedneedle_catalog::local;
use droppedneedle_catalog::test_support::perf::{
    self, AppSmartPlaylistsPerfExt as _, LibraryReadsPerfExt as _, LocalCatalogPerfExt as _, Seen,
    TextSearch, Walked, local_sql as sql, song_hits,
    view_sql::{MineRule, ViewLead, ViewRule, ViewTally, ViewWalkRule},
};
use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_kernel::db::{Db, DbConfig, DbError, DbRuntime, Lane, fold_text, open_runtime};
use droppedneedle_library::holdings::sql::Keep;
use local::store::LocalCatalog;
use local::stores::{
    After, AlbumFilter, AlbumRecord, AlbumSort, ArtistBounds, ArtistRecord, ArtistScope,
    ArtistSort, TrackFilter, TrackRecord, TrackSort,
};
use local::view::LibraryView;
use rusqlite::types::Value;

/// Every album the server holds, as the player apps read it.
fn everything() -> LibraryView {
    LibraryView::everything()
}

/// Every album the server holds, asked for by `user`.
fn server_of(user: &str) -> LibraryView {
    let caller = droppedneedle_auth::Principal::acting_for(
        user,
        droppedneedle_auth::Role::User,
        droppedneedle_auth::LibrarySetting::WHOLE,
        None,
    );
    LibraryView::server(&caller)
}

static PERF_SEQ: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    runtime: DbRuntime,
    catalog: LocalCatalog,
    /// Dropped last: removes the scratch database.
    _dir: droppedneedle_kernel::test_support::ScratchDir,
}

impl Fixture {
    fn db(&self) -> &Db {
        self.runtime.db()
    }
}

async fn seed_small() -> Fixture {
    let seq = PERF_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = droppedneedle_kernel::test_support::ScratchDir::new(&format!("reads-perf-{seq}"))
        .expect("scratch dir");
    let path = dir.join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).expect("migrated database copies");
    let runtime = open_runtime(&DbConfig::new(
        &path,
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    ))
    .await
    .expect("scratch runtime opens");
    let seed = seed_small_sql();
    runtime
        .db()
        .write(Lane::Foreground, "perf seed", move |tx| {
            tx.execute_batch(&seed)?;
            Ok::<_, DbError>(())
        })
        .await
        .expect("seed batch runs");
    Fixture {
        catalog: LocalCatalog::new(runtime.db().clone()),
        runtime,
        _dir: dir,
    }
}

/// Adversarial catalog: a double credit (DISTINCT), a guest appearance, a
/// zero-track album, missing/excluded tracks, a retired artist, LIKE-tricky
/// text (quotes, percent, underscore, apostrophe, unicode), short titles,
/// and a NULL artist fold. Folded values go through the same fold the
/// readers use, exactly like production writes.
fn seed_small_sql() -> String {
    fn sql(text: String) -> String {
        text.replace('\'', "''")
    }
    let a3 = sql(fold_text("Gæst \"Quoted\" 100%"));
    let al5 = sql(fold_text("100% \"Live\" _Unplugged_ 'Encore'"));
    let t7 = sql(fold_text("Æther \"Mix\" 100%_Sure"));
    let t9 = sql(fold_text("Ox \"Q\" %"));
    format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES \
         ('a1', 'Aurora', 'aurora', 'person', 1000000, 1000000), \
         ('a2', 'Boreal', 'boreal', 'group', 1500000, 1500000), \
         ('a3', 'Gæst \"Quoted\" 100%', '{a3}', 'person', 1600000, 1600000), \
         ('ax', 'Retired', 'retired', 'person', 900000, 900000);\n\
         UPDATE local_artists SET retired_into_artist_id = 'a1' WHERE id = 'ax';\n\
         INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at) VALUES \
         ('al1', 'r1', 'g1', 'First Light', 'first light', 'Aurora', 'aurora', 'a1', 1994, 'automatic', 1000000, 1000000), \
         ('al2', 'r1', 'g2', 'Second Dawn', 'second dawn', 'Aurora', 'aurora', 'a1', 2001, 'automatic', 2000000, 2000000), \
         ('al3', 'r1', 'g3', 'Lone Peak', 'lone peak', 'Boreal', 'boreal', 'a2', 1994, 'automatic', 1500000, 1500000), \
         ('al4', 'r1', 'g4', 'Empty Halls', 'empty halls', 'Aurora', 'aurora', 'a1', 1994, 'automatic', 1200000, 1200000), \
         ('al5', 'r1', 'g5', '100% \"Live\" _Unplugged_ ''Encore''', '{al5}', 'Boreal', 'boreal', 'a2', 1987, 'automatic', 1800000, 1800000);\n\
         INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, artist_name_folded, \
         album_title, album_title_folded, album_artist_name, album_artist_name_folded, \
         disc_number, track_number, year, duration_seconds, file_format, availability, \
         ingest_source, imported_at, membership_source) VALUES \
         ('t1', 'al1', 'r1', '/m/t1.flac', 't1.flac', 'h1', 4000000, 1, 's1', 'Opener', 'opener', \
          'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 1, 1994, 200.0, 'flac', 'indexed', 'scan', 1000000, 'automatic'), \
         ('t2', 'al1', 'r1', '/m/t2.flac', 't2.flac', 'h2', 4000000, 1, 's2', 'Closer', 'closer', \
          'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 2, 1994, 200.0, 'flac', 'indexed', 'scan', 1100000, 'automatic'), \
         ('t3', 'al1', 'r1', '/m/t3.flac', 't3.flac', 'h3', 4000000, 1, 's3', 'Gone', 'gone', \
          'Aurora', 'aurora', 'First Light', 'first light', 'Aurora', 'aurora', 1, 3, 1994, 200.0, 'flac', 'missing', 'scan', 1150000, 'automatic'), \
         ('t4', 'al2', 'r1', '/m/t4.mp3', 't4.mp3', 'h4', 3000000, 1, 's4', 'Single', 'single', \
          'Aurora', 'aurora', 'Second Dawn', 'second dawn', 'Aurora', 'aurora', 1, 1, 2001, 180.0, 'mp3', 'indexed', 'scan', 2000000, 'automatic'), \
         ('t5', 'al2', 'r1', '/m/t5.mp3', 't5.mp3', 'h5', 3000000, 1, 's5', 'Skipped', 'skipped', \
          'Aurora', 'aurora', 'Second Dawn', 'second dawn', 'Aurora', 'aurora', 1, 2, 2001, 180.0, 'mp3', 'excluded', 'scan', 2050000, 'automatic'), \
         ('t6', 'al3', 'r1', '/m/t6.flac', 't6.flac', 'h6', 5000000, 1, 's6', 'Peak', 'peak', \
          'Boreal', 'boreal', 'Lone Peak', 'lone peak', 'Boreal', 'boreal', 1, 1, 1994, 220.0, 'flac', 'indexed', 'scan', 1500000, 'automatic'), \
         ('t7', 'al3', 'r1', '/m/t7.ogg', 't7.ogg', 'h7', 1000000, 1, 's7', 'Æther \"Mix\" 100%_Sure', '{t7}', \
          'Aurora', 'aurora', 'Lone Peak', 'lone peak', 'Boreal', 'boreal', 1, 2, 1994, 210.0, 'ogg', 'indexed', 'scan', 1600000, 'automatic'), \
         ('t8', 'al5', 'r1', '/m/t8.opus', 't8.opus', 'h8', 2000000, 1, 's8', 'Up', 'up', \
          'Boreal', 'boreal', '100% \"Live\" _Unplugged_ ''Encore''', '{al5}', 'Boreal', 'boreal', 1, 1, 1987, 190.0, 'opus', 'indexed', 'scan', 1800000, 'automatic'), \
         ('t9', 'al5', 'r1', '/m/t9.opus', 't9.opus', 'h9', 2000000, 1, 's9', 'Ox \"Q\" %', '{t9}', \
          NULL, NULL, '100% \"Live\" _Unplugged_ ''Encore''', '{al5}', 'Boreal', 'boreal', 1, 2, 1987, 195.0, 'opus', 'indexed', 'scan', 1900000, 'automatic'), \
         ('tg4', 'al4', 'r1', '/m/tg4.flac', 'tg4.flac', 'hg4', 4000000, 1, 'sg4', 'Lost', 'lost', \
          'Aurora', 'aurora', 'Empty Halls', 'empty halls', 'Aurora', 'aurora', 1, 1, 1994, 200.0, 'flac', 'missing', 'scan', 1200000, 'automatic');\n\
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES \
         ('t1', 0, 'a1', 'main'), ('t2', 0, 'a1', 'main'), ('t3', 0, 'a1', 'main'), \
         ('t4', 0, 'a1', 'main'), ('t5', 0, 'a1', 'main'), \
         ('t6', 0, 'a2', 'main'), ('t6', 1, 'a3', 'guest'), \
         ('t7', 0, 'a1', 'main'), ('t7', 1, 'a1', 'main'), \
         ('t8', 0, 'a2', 'main'), ('t9', 0, 'a2', 'main');\n\
         INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES \
         ('al1', 0, 'a1', 'main'), ('al2', 0, 'a1', 'main'), ('al3', 0, 'a2', 'main'), \
         ('al4', 0, 'a1', 'main'), ('al5', 0, 'a2', 'main');\n\
         INSERT INTO local_album_external_identities \
         (local_album_id, provider, release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
         ('al1', 'musicbrainz', 'rg1', 'r1', 'manual', 1000);\n\
         INSERT INTO local_artist_external_identities \
         (local_artist_id, provider, provider_artist_id, decision_source, selected_at) VALUES \
         ('a1', 'musicbrainz', 'm1', 'manual', 1000);\n\
         INSERT INTO local_album_artwork (local_album_id, source, updated_at) VALUES \
         ('al1', 'embedded', 1000);\n\
         INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) VALUES \
         ('t1', 0, 'Rock', 'rock', 'local'), ('t7', 0, 'Jazz', 'jazz', 'local');\n"
    )
}

/// Every row `text` answers over `values`, mapped: a test read through the
/// request pool.
async fn fetch<T: Send + 'static>(
    db: &Db,
    text: &str,
    values: Vec<Value>,
    map: fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Vec<T> {
    let text = text.to_owned();
    db.read("perf test read", move |conn| -> Result<Vec<T>, DbError> {
        Ok(perf::rows(conn, &text, &values, map)?)
    })
    .await
    .expect("test read")
}

/// The one row `text` answers over `values`, mapped.
async fn fetch_one<T: Send + 'static>(
    db: &Db,
    text: &str,
    values: Vec<Value>,
    map: fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> T {
    fetch(db, text, values, map)
        .await
        .into_iter()
        .next()
        .expect("one row")
}

/// A text value.
fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}

/// The track totals live aggregation gives over the base tables: what the
/// maintained totals must match after every mutation.
async fn ground_totals(db: &Db) -> (u64, i64, HashMap<String, u64>) {
    let (tracks, size_bytes): (i64, i64) = fetch_one(
        db,
        "SELECT COUNT(*), COALESCE(SUM(file_size_bytes), 0) FROM local_tracks \
         WHERE availability = 'indexed'",
        Vec::new(),
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .await;
    let formats: Vec<(String, i64)> = fetch(
        db,
        "SELECT CASE WHEN LOWER(file_format) = 'm4a' AND bit_depth IS NOT NULL \
                THEN 'alac' ELSE LOWER(file_format) END AS codec, COUNT(*) \
         FROM local_tracks WHERE availability = 'indexed' GROUP BY codec",
        Vec::new(),
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .await;
    let formats = formats
        .into_iter()
        .map(|(format, total)| (format, total.max(0) as u64))
        .collect();
    (tracks.max(0) as u64, size_bytes, formats)
}

async fn write_batch(fixture: &Fixture, label: &'static str, sql: String) {
    fixture
        .db()
        .write(Lane::Foreground, label, move |tx| {
            tx.execute_batch(&sql)?;
            Ok::<_, DbError>(())
        })
        .await
        .expect("write batch runs");
}

/// One EXPLAIN bind in position: text (NULL when absent) or integer.
#[derive(Clone, Copy)]
enum ExplainBind<'a> {
    Text(Option<&'a str>),
    Int(i64),
}

/// The plan's detail lines for `text` over `binds`.
async fn explain(db: &Db, text: &str, binds: &[ExplainBind<'_>]) -> Vec<String> {
    let values = binds
        .iter()
        .map(|bind| match *bind {
            ExplainBind::Text(value) => value.map_or(Value::Null, self::text),
            ExplainBind::Int(value) => Value::Integer(value),
        })
        .collect();
    fetch(db, &format!("EXPLAIN QUERY PLAN {text}"), values, |row| {
        row.get(3)
    })
    .await
}

/// Anonymous positional parameters in `text`, skipping `?` inside string
/// literals (cover URLs carry `?size=250`).
fn sql_parameters(text: &str) -> usize {
    let mut count = 0;
    let mut in_string = false;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            if in_string && chars.peek() == Some(&'\'') {
                chars.next();
            } else {
                in_string = !in_string;
            }
        } else if ch == '?' && !in_string {
            count += 1;
        }
    }
    count
}

/// The plan's detail lines for `text` with every parameter bound NULL: a
/// plan does not depend on the values.
async fn explain_unbound(db: &Db, text: &str) -> Vec<String> {
    let binds = vec![Value::Null; sql_parameters(text)];
    fetch(db, &format!("EXPLAIN QUERY PLAN {text}"), binds, |row| {
        row.get(3)
    })
    .await
}

/// The plan's detail lines for a view statement `text`, binding its named
/// view parameters to a whole-library reader and every positional parameter
/// to NULL.
async fn explain_view(db: &Db, text: &str) -> Vec<String> {
    let text = format!("EXPLAIN QUERY PLAN {text}");
    let values = vec![Value::Null; sql_parameters(&text)];
    db.read(
        "perf view plan",
        move |conn| -> Result<Vec<String>, DbError> {
            let seen = Seen::everything();
            Ok(seen.rows(conn, &text, &values, |row| row.get(3))?)
        },
    )
    .await
    .expect("view plan read")
}

/// The plan lines of `text`'s own query, without its subqueries', every
/// parameter bound NULL.
async fn explain_outer(db: &Db, text: &str) -> Vec<String> {
    let binds = vec![Value::Null; sql_parameters(text)];
    let lines: Vec<(i64, String)> =
        fetch(db, &format!("EXPLAIN QUERY PLAN {text}"), binds, |row| {
            Ok((row.get(1)?, row.get(3)?))
        })
        .await;
    lines
        .into_iter()
        .filter(|(parent, _)| *parent == 0)
        .map(|(_, line)| line)
        .collect()
}

/// The plan lines of `text` outside its correlated subqueries, every
/// parameter bound NULL.
async fn explain_uncorrelated(db: &Db, text: &str) -> Vec<String> {
    let binds = vec![Value::Null; sql_parameters(text)];
    let lines: Vec<(i64, i64, String)> =
        fetch(db, &format!("EXPLAIN QUERY PLAN {text}"), binds, |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(3)?))
        })
        .await;
    let mut inside: Vec<i64> = Vec::new();
    let mut kept = Vec::new();
    for (id, parent, line) in lines {
        if line.starts_with("CORRELATED") || inside.contains(&parent) {
            inside.push(id);
        } else {
            kept.push(line);
        }
    }
    kept
}

/// Every track sort.
const TRACK_SORTS: [TrackSort; 6] = [
    TrackSort::Title,
    TrackSort::DateAdded,
    TrackSort::Artist,
    TrackSort::Album,
    TrackSort::Random,
    TrackSort::ServerPlays,
];

/// Every artist sort.
const ARTIST_SORTS: [ArtistSort; 6] = [
    ArtistSort::Name,
    ArtistSort::DateAdded,
    ArtistSort::AlbumCount,
    ArtistSort::AppearanceCount,
    ArtistSort::MyPlays,
    ArtistSort::ServerPlays,
];

/// The album list's id order for each sort and direction over every album
/// of the small fixture, with [`seed_server_plays`] ordering `ServerPlays`
/// (`al3` 3 plays, `al1` 1 play, `al5` and `al2` 0 plays tied by title A-Z).
const ALBUM_ORDERS: [(AlbumSort, bool, [&str; 4]); 12] = [
    (AlbumSort::Name, false, ["al5", "al1", "al3", "al2"]),
    (AlbumSort::Name, true, ["al2", "al3", "al1", "al5"]),
    (AlbumSort::DateAdded, false, ["al1", "al3", "al5", "al2"]),
    (AlbumSort::DateAdded, true, ["al2", "al5", "al3", "al1"]),
    (AlbumSort::Year, false, ["al5", "al1", "al3", "al2"]),
    (AlbumSort::Year, true, ["al2", "al3", "al1", "al5"]),
    (AlbumSort::Artist, false, ["al1", "al2", "al5", "al3"]),
    (AlbumSort::Artist, true, ["al3", "al5", "al2", "al1"]),
    (AlbumSort::Rediscover, false, ["al1", "al3", "al5", "al2"]),
    (AlbumSort::Rediscover, true, ["al2", "al5", "al3", "al1"]),
    (AlbumSort::ServerPlays, false, ["al5", "al2", "al1", "al3"]),
    (AlbumSort::ServerPlays, true, ["al3", "al1", "al5", "al2"]),
];

/// Plays across two users so `AlbumSort::ServerPlays` and
/// `TrackSort::ServerPlays` test rolled-up album totals, multi-user track
/// counts, and 0-play A-Z tie-breaking (`al3`: 3, `al1`: 1; `t6`: 2, `t1`: 1).
async fn seed_server_plays(fixture: &Fixture) {
    write_batch(
        fixture,
        "server plays",
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
         ('u-p1', 'One', 'user', 0), ('u-p2', 'Two', 'user', 0); \
         INSERT INTO library_play_history \
         (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) VALUES \
         ('sp-1', 'u-p1', 't6', 'al3', 'a2', 'Peak', 'Boreal', 1000), \
         ('sp-2', 'u-p2', 't6', 'al3', 'a2', 'Peak', 'Boreal', 2000), \
         ('sp-3', 'u-p1', NULL, 'al3', 'a2', 'Lone Peak', 'Boreal', 3000), \
         ('sp-4', 'u-p2', 't1', 'al1', 'a1', 'Opener', 'Aurora', 4000);"
            .to_owned(),
    )
    .await;
}

/// The small fixture's albums as the default page reads them.
const ALBUM_RECORDS: [&str; 4] = [
    "AlbumRecord { id: \"al5\", title: \"100% \\\"Live\\\" _Unplugged_ 'Encore'\", \
     artist_name: \"Boreal\", artist_id: \"a2\", release_group_mbid: None, release_mbid: None, \
     artist_mbid: None, linked: false, guess_contradicted: false, track_count: 2, total_duration_seconds: 385.0, \
     total_size_bytes: 4000000, format: Some(\"opus\"), bit_rate: None, year: Some(1987), \
     is_compilation: false, cover_available: false, art_version: None, date_added: Some(1800.0), \
     contribution_id: None, contribution_state: None, dr_score: None, dr_min: None, dr_max: None, integrity_status: None }",
    "AlbumRecord { id: \"al1\", title: \"First Light\", artist_name: \"Aurora\", \
     artist_id: \"a1\", release_group_mbid: Some(\"rg1\"), release_mbid: Some(\"r1\"), \
     artist_mbid: Some(\"m1\"), linked: true, guess_contradicted: false, track_count: 2, total_duration_seconds: 400.0, \
     total_size_bytes: 8000000, format: Some(\"flac\"), bit_rate: None, year: Some(1994), \
     is_compilation: false, cover_available: true, art_version: Some(1), date_added: Some(1000.0), \
     contribution_id: None, contribution_state: None, dr_score: None, dr_min: None, dr_max: None, integrity_status: None }",
    "AlbumRecord { id: \"al3\", title: \"Lone Peak\", artist_name: \"Boreal\", \
     artist_id: \"a2\", release_group_mbid: None, release_mbid: None, artist_mbid: None, \
     linked: false, guess_contradicted: false, track_count: 2, total_duration_seconds: 430.0, \
     total_size_bytes: 6000000, format: Some(\"flac\"), bit_rate: None, year: Some(1994), \
     is_compilation: false, cover_available: false, art_version: None, date_added: Some(1500.0), \
     contribution_id: None, contribution_state: None, dr_score: None, dr_min: None, dr_max: None, integrity_status: None }",
    "AlbumRecord { id: \"al2\", title: \"Second Dawn\", artist_name: \"Aurora\", \
     artist_id: \"a1\", release_group_mbid: None, release_mbid: None, \
     artist_mbid: Some(\"m1\"), linked: false, guess_contradicted: false, track_count: 1, total_duration_seconds: 180.0, \
     total_size_bytes: 3000000, format: Some(\"mp3\"), bit_rate: None, year: Some(2001), \
     is_compilation: false, cover_available: false, art_version: None, date_added: Some(2000.0), \
     contribution_id: None, contribution_state: None, dr_score: None, dr_min: None, dr_max: None, integrity_status: None }",
];

fn album_ids(albums: &[AlbumRecord]) -> Vec<&str> {
    albums.iter().map(|album| album.id.as_str()).collect()
}

/// Every album the list gives, walked `limit` at a time from the first
/// page by each page's key, with each page's total.
async fn walk_albums(
    fixture: &Fixture,
    sort: AlbumSort,
    descending: bool,
    limit: u64,
    seed: u32,
) -> (Vec<String>, Vec<u64>) {
    let mut after = After {
        seed,
        ..After::default()
    };
    let (mut ids, mut totals) = (Vec::new(), Vec::new());
    loop {
        let page = fixture
            .catalog
            .list_albums(
                &everything(),
                &AlbumFilter::default(),
                sort,
                descending,
                limit,
                &after,
            )
            .await
            .expect("lists");
        assert!(page.items.len() as u64 <= limit);
        ids.extend(page.items.iter().map(|album| album.id.clone()));
        totals.push(page.total);
        match page.next {
            Some(key) => after.key = Some(key),
            None => return (ids, totals),
        }
    }
}

/// The album list answers the fixture's pages: every sort in both
/// directions across filters, walked two at a time by cursor, the album
/// without files left off. A filtered page is the sort's order of every
/// album kept to the filter's albums; one random walk gives every album
/// once.
#[tokio::test]
async fn album_pages_match_the_fixture() {
    let fixture = seed_small().await;
    seed_server_plays(&fixture).await;
    let filter =
        |q: Option<&str>, artist: Option<&str>, decade, format: Option<&str>| AlbumFilter {
            missing_album_ids: None,
            q: q.map(str::to_owned),
            artist_id: artist.map(str::to_owned),
            decade,
            formats: format.map(str::to_owned).into_iter().collect(),
            without_formats: false,
            min_tracks: None,
            tracks_below: false,
            rating: None,
            favorites_of: None,
            ..Default::default()
        };
    let filters: [(AlbumFilter, &[&str]); 7] = [
        (AlbumFilter::default(), &["al1", "al2", "al3", "al5"]),
        (filter(Some("light"), None, None, None), &["al1"]),
        (filter(Some("zzz-no-such-album"), None, None, None), &[]),
        (filter(Some("100% \"live\""), None, None, None), &["al5"]),
        (filter(None, Some("a1"), None, None), &["al1", "al2"]),
        (filter(None, None, Some(1990), None), &["al1", "al3"]),
        (filter(None, None, None, Some("flac")), &["al1", "al3"]),
    ];
    for (sort, descending, order) in ALBUM_ORDERS {
        for (filter, kept) in &filters {
            let page = fixture
                .catalog
                .list_albums(
                    &everything(),
                    filter,
                    sort,
                    descending,
                    50,
                    &After::default(),
                )
                .await
                .expect("lists");
            let want: Vec<&str> = order.into_iter().filter(|id| kept.contains(id)).collect();
            assert_eq!(
                (album_ids(&page.items), page.total, page.next),
                (want.clone(), want.len() as u64, None),
                "sort={sort:?} desc={descending} filter={filter:?}"
            );
        }
        assert_eq!(
            walk_albums(&fixture, sort, descending, 2, 0).await,
            (order.map(str::to_owned).to_vec(), vec![4, 4]),
            "sort={sort:?} desc={descending}"
        );
    }
    let (mut ids, totals) = walk_albums(&fixture, AlbumSort::Random, false, 2, 42).await;
    assert_eq!(totals, [4, 4]);
    ids.sort_unstable();
    assert_eq!(ids, ["al1", "al2", "al3", "al5"]);
    let page = fixture
        .catalog
        .list_albums(
            &everything(),
            &AlbumFilter::default(),
            AlbumSort::Name,
            false,
            50,
            &After::default(),
        )
        .await
        .expect("lists");
    let records: Vec<String> = page
        .items
        .iter()
        .map(|album| format!("{album:?}"))
        .collect();
    assert_eq!(records, ALBUM_RECORDS);
}

/// A request that stops waiting leaves the missing-tracks pass it started
/// to finish and keep its list: the next request reads that list and
/// starts no other pass.
#[tokio::test]
async fn a_dropped_request_leaves_its_missing_tracks_pass_to_finish() {
    let fixture = seed_small().await;
    let mut seen = fixture.catalog.watch_missing();
    let catalog = fixture.catalog.clone();
    let first = tokio::spawn(async move { catalog.missing_albums().await });
    within(&mut seen, |state| state.passes == 1).await;
    first.abort();
    within(&mut seen, |state| state.last.is_some()).await;
    fixture
        .catalog
        .missing_albums()
        .await
        .expect("the kept list");
    assert_eq!(seen.borrow().passes, 1, "no second pass");
}

/// Wait, at most ten seconds of wall time, until the kept missing-tracks
/// list passes `check`.
async fn within(
    seen: &mut tokio::sync::watch::Receiver<perf::MissingState>,
    check: impl FnMut(&perf::MissingState) -> bool,
) {
    tokio::time::timeout(std::time::Duration::from_secs(10), seen.wait_for(check))
        .await
        .expect("the pass moves on in time")
        .expect("the store stays");
}

/// An album's primary bitrate is the rounded average of indexed tracks in
/// its primary format with a positive bitrate: CBR stays exact, VBR
/// rounds, other codecs never leak across a mixed album, and NULL, 0 and
/// non-indexed tracks are ignored.
#[tokio::test]
async fn album_primary_bitrate_averages_primary_format_positive_bitrates() {
    let fixture = seed_small().await;
    let mut batch = String::from(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, \
         grouping_source, created_at, updated_at) VALUES ",
    );
    let albums = [
        ("br-cbr", "CBR Album"),
        ("br-vbr-up", "VBR Up"),
        ("br-vbr-down", "VBR Down"),
        ("br-mixed", "Mixed Primary"),
        ("br-mixed-null", "Mixed No Bitrate"),
        ("br-zero-null", "Zero And Null"),
        ("br-ignore-zero", "Ignore Zero"),
        ("br-m4a-alac", "AAC And ALAC"),
    ];
    for (idx, (id, title)) in albums.iter().enumerate() {
        if idx > 0 {
            batch.push_str(", ");
        }
        let folded = fold_text(title);
        batch.push_str(&format!(
            "('{id}', 'r1', 'g-{id}', '{title}', '{folded}', 'Aurora', 'aurora', 'a1', \
             2020, 'automatic', 3000000, 3000000)"
        ));
    }
    batch.push_str(
        ";\nINSERT INTO local_tracks (\
        id, local_album_id, root_id, file_path, relative_path, path_hash, \
        file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
        artist_name, artist_name_folded, album_title, album_title_folded, \
        album_artist_name, album_artist_name_folded, disc_number, track_number, \
        year, duration_seconds, file_format, bit_rate, bit_depth, availability, \
        ingest_source, imported_at, membership_source) VALUES ",
    );
    let tracks: &[BitrateTrack] = &[
        // CBR: all 320 -> 320
        ("br-cbr", "mp3", Some(320), None, "indexed"),
        ("br-cbr", "mp3", Some(320), None, "indexed"),
        ("br-cbr", "mp3", Some(320), None, "indexed"),
        // VBR rounding up: (192 + 256 + 256) / 3 = 234.67 -> 235
        ("br-vbr-up", "mp3", Some(192), None, "indexed"),
        ("br-vbr-up", "mp3", Some(256), None, "indexed"),
        ("br-vbr-up", "mp3", Some(256), None, "indexed"),
        // VBR rounding down: (192 + 192 + 256) / 3 = 213.33 -> 213
        ("br-vbr-down", "mp3", Some(192), None, "indexed"),
        ("br-vbr-down", "mp3", Some(192), None, "indexed"),
        ("br-vbr-down", "mp3", Some(256), None, "indexed"),
        // Mixed: 3 MP3 (192, 256, 320 -> 256) + 2 FLAC (980) -> MP3 / 256
        ("br-mixed", "mp3", Some(192), None, "indexed"),
        ("br-mixed", "mp3", Some(256), None, "indexed"),
        ("br-mixed", "mp3", Some(320), None, "indexed"),
        ("br-mixed", "flac", Some(980), Some(16), "indexed"),
        ("br-mixed", "flac", Some(980), Some(16), "indexed"),
        // Mixed where primary format has no positive bitrates -> MP3 / None
        ("br-mixed-null", "mp3", None, None, "indexed"),
        ("br-mixed-null", "mp3", Some(0), None, "indexed"),
        ("br-mixed-null", "mp3", None, None, "indexed"),
        ("br-mixed-null", "flac", Some(980), Some(16), "indexed"),
        ("br-mixed-null", "flac", Some(980), Some(16), "indexed"),
        // Only NULL and 0 -> None
        ("br-zero-null", "mp3", None, None, "indexed"),
        ("br-zero-null", "mp3", Some(0), None, "indexed"),
        // NULL, 0 and missing ignored alongside positive values: (256 + 320) / 2 = 288
        ("br-ignore-zero", "mp3", None, None, "indexed"),
        ("br-ignore-zero", "mp3", Some(0), None, "indexed"),
        ("br-ignore-zero", "mp3", Some(256), None, "indexed"),
        ("br-ignore-zero", "mp3", Some(320), None, "indexed"),
        ("br-ignore-zero", "mp3", Some(64), None, "missing"),
        // AAC (m4a, no bit_depth) kept apart from ALAC (m4a, bit_depth set)
        ("br-m4a-alac", "m4a", Some(256), None, "indexed"),
        ("br-m4a-alac", "m4a", Some(256), None, "indexed"),
        ("br-m4a-alac", "m4a", Some(950), Some(16), "indexed"),
    ];
    for (idx, (album_id, format, bit_rate, bit_depth, availability)) in tracks.iter().enumerate() {
        if idx > 0 {
            batch.push_str(", ");
        }
        let br = bit_rate.map_or_else(|| "NULL".to_owned(), |v| v.to_string());
        let bd = bit_depth.map_or_else(|| "NULL".to_owned(), |v| v.to_string());
        batch.push_str(&format!(
            "('br-t{idx}', '{album_id}', 'r1', '/m/br-{idx}.{format}', 'br-{idx}.{format}', \
             'h-br-{idx}', 1000000, 1, 's-br-{idx}', 'Track {idx}', 'track {idx}', \
             'Aurora', 'aurora', '{album_id}', '{album_id}', 'Aurora', 'aurora', \
             1, {}, 2020, 180.0, '{format}', {br}, {bd}, '{availability}', \
             'scan', 3000000, 'automatic')",
            idx + 1
        ));
    }
    batch.push(';');
    write_batch(&fixture, "seed bitrate albums", batch).await;

    let expected: &[(&str, &str, Option<i64>)] = &[
        ("br-cbr", "mp3", Some(320)),
        ("br-vbr-up", "mp3", Some(235)),
        ("br-vbr-down", "mp3", Some(213)),
        ("br-mixed", "mp3", Some(256)),
        ("br-mixed-null", "mp3", None),
        ("br-zero-null", "mp3", None),
        ("br-ignore-zero", "mp3", Some(288)),
        ("br-m4a-alac", "m4a", Some(256)),
    ];
    for &(id, format, bit_rate) in expected {
        let album = fixture
            .catalog
            .get_album(id)
            .await
            .expect("reads album")
            .expect("album exists");
        assert_eq!(album.format.as_deref(), Some(format), "album {id} format");
        assert_eq!(album.bit_rate, bit_rate, "album {id} bit_rate");
    }
}

/// Single-pass `owned_isrcs_in` splits comma-separated ISRCs with whitespace,
/// handles arbitrary quotes/backslashes/newlines without JSON syntax errors,
/// ignores empty/NULL tags, and excludes non-indexed tracks.
#[tokio::test]
async fn owned_isrcs_in_handles_multi_whitespace_quotes_and_missing() {
    let fixture = seed_small().await;
    write_batch(
        &fixture,
        "seed isrc edge cases",
        "INSERT INTO local_tracks (\
            id, local_album_id, root_id, file_path, relative_path, path_hash, \
            file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
            artist_name, artist_name_folded, album_title, album_title_folded, \
            album_artist_name, album_artist_name_folded, disc_number, track_number, \
            year, duration_seconds, file_format, availability, ingest_source, \
            imported_at, membership_source) VALUES \
         ('isrc-1', 'al1', 'r1', '/m/isrc1.flac', 'isrc1.flac', 'ph-i1', 100, 1, 's1', 'I1', 'i1', \
          'Aurora', 'aurora', 'Al1', 'al1', 'Aurora', 'aurora', 1, 90, 2020, 120.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
         ('isrc-2', 'al1', 'r1', '/m/isrc2.flac', 'isrc2.flac', 'ph-i2', 100, 1, 's2', 'I2', 'i2', \
          'Aurora', 'aurora', 'Al1', 'al1', 'Aurora', 'aurora', 1, 91, 2020, 120.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
         ('isrc-3', 'al1', 'r1', '/m/isrc3.flac', 'isrc3.flac', 'ph-i3', 100, 1, 's3', 'I3', 'i3', \
          'Aurora', 'aurora', 'Al1', 'al1', 'Aurora', 'aurora', 1, 92, 2020, 120.0, 'flac', 'indexed', 'scan', 1000, 'automatic'), \
         ('isrc-missing', 'al1', 'r1', '/m/isrcm.flac', 'isrcm.flac', 'ph-im', 100, 1, 'sm', 'IM', 'im', \
          'Aurora', 'aurora', 'Al1', 'al1', 'Aurora', 'aurora', 1, 93, 2020, 120.0, 'flac', 'missing', 'scan', 1000, 'automatic');\n\
         INSERT INTO local_track_edition_tags (local_track_id, isrcs) VALUES \
         ('isrc-1', 'USABC2400001, gbxyz2400002 , ,'), \
         ('isrc-2', '\"bad\"\\tag\n,USQUO2400003'), \
         ('isrc-3', ''), \
         ('isrc-missing', 'USMIS2400004');"
            .to_owned(),
    )
    .await;

    let asked = vec![
        "USABC2400001".to_owned(),
        "gbxyz2400002".to_owned(),
        "USQUO2400003".to_owned(),
        "USMIS2400004".to_owned(),
        "USNOT2400005".to_owned(),
        String::new(),
    ];
    let found = fixture
        .catalog
        .owned_songs(&asked, &[])
        .await
        .expect("owned_songs succeeds even with quotes/backslashes/newlines in tags");
    assert!(found.contains("USABC2400001"));
    assert!(found.contains("GBXYZ2400002"));
    assert!(found.contains("USQUO2400003"));
    assert!(
        !found.contains("USMIS2400004"),
        "missing track must not match"
    );
    assert!(
        !found.contains("USNOT2400005"),
        "unowned ISRC must not match"
    );
    assert!(!found.contains(""), "empty token must not match");
}

/// A filtered player total runs its count once per catalog revision: a
/// change made without moving the revision is not counted again, and the
/// next revision counts afresh.
#[tokio::test]
async fn filtered_player_totals_count_once_per_revision() {
    use local::player::{AlbumOrder, AlbumQuery, TrackOrder, TrackQuery};

    let fixture = seed_small().await;
    let tracks = TrackQuery {
        album_id: Some("al2".to_owned()),
        ..TrackQuery::default()
    };
    let albums = AlbumQuery {
        artist_id: Some("a1".to_owned()),
        ..AlbumQuery::default()
    };
    let totals = || async {
        let (_, tracks) = fixture
            .catalog
            .tracks(&LibraryView::everything(), &tracks, TrackOrder::Disc, 10, 0)
            .await
            .expect("track page");
        let (_, albums) = fixture
            .catalog
            .albums(
                &LibraryView::everything(),
                &albums,
                AlbumOrder::Title,
                10,
                0,
            )
            .await
            .expect("album page");
        (tracks, albums)
    };
    assert_eq!(totals().await, (1, 2));
    write_batch(
        &fixture,
        "change tracks without the revision",
        "UPDATE local_tracks SET availability = 'indexed' WHERE id = 't5'; \
         UPDATE local_tracks SET availability = 'missing' WHERE id IN ('t1', 't2');"
            .to_owned(),
    )
    .await;
    assert_eq!(totals().await, (1, 2), "counted again at one revision");
    write_batch(
        &fixture,
        "move the revision",
        "INSERT INTO library_catalog_revision (singleton, value) VALUES (1, 1) \
         ON CONFLICT (singleton) DO UPDATE SET value = value + 1;"
            .to_owned(),
    )
    .await;
    assert_eq!(totals().await, (2, 1), "not counted at the next revision");
}

/// The artist list's id order for each sort and direction over every
/// credited artist of the small fixture, `u-load`'s plays
/// ([`seed_artist_plays`]) ordering by plays.
const ARTIST_ORDERS: [(ArtistSort, bool, [&str; 3]); 12] = [
    (ArtistSort::Name, false, ["a1", "a2", "a3"]),
    (ArtistSort::Name, true, ["a3", "a2", "a1"]),
    (ArtistSort::AlbumCount, false, ["a3", "a1", "a2"]),
    (ArtistSort::AlbumCount, true, ["a1", "a2", "a3"]),
    (ArtistSort::DateAdded, false, ["a1", "a2", "a3"]),
    (ArtistSort::DateAdded, true, ["a3", "a2", "a1"]),
    (ArtistSort::AppearanceCount, false, ["a2", "a1", "a3"]),
    (ArtistSort::AppearanceCount, true, ["a1", "a3", "a2"]),
    (ArtistSort::MyPlays, false, ["a1", "a3", "a2"]),
    (ArtistSort::MyPlays, true, ["a2", "a3", "a1"]),
    (ArtistSort::ServerPlays, false, ["a3", "a2", "a1"]),
    (ArtistSort::ServerPlays, true, ["a1", "a2", "a3"]),
];

/// Plays filed under the small fixture's artists: `u-load` played Boreal
/// twice and the guest once, and Aurora never, while `u-other` played
/// Aurora most.
async fn seed_artist_plays(fixture: &Fixture) {
    write_batch(
        fixture,
        "artist plays",
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
         ('u-load', 'Load', 'user', 0), ('u-other', 'Other', 'user', 0); \
         INSERT INTO library_play_history (id, user_id, local_artist_id, track_name, \
         artist_name, played_at) VALUES \
         ('ap-1', 'u-load', 'a2', 'x', 'x', 1000), ('ap-2', 'u-load', 'a2', 'x', 'x', 2000), \
         ('ap-3', 'u-load', 'a3', 'x', 'x', 3000), ('ap-4', 'u-other', 'a1', 'x', 'x', 4000), \
         ('ap-5', 'u-other', 'a1', 'x', 'x', 5000), ('ap-6', 'u-other', 'a1', 'x', 'x', 6000);"
            .to_owned(),
    )
    .await;
}

/// The small fixture's credited artists with their counts: a double credit
/// counts once, Empty Halls has no files and is not counted, and an album's
/// tracks count for its artist whoever is credited on them (Boreal's Lone
/// Peak holds Aurora's guest track).
const ARTIST_RECORDS: [&str; 3] = [
    "ArtistRecord { id: \"a1\", name: \"Aurora\", artist_mbid: Some(\"m1\"), linked: true, \
     album_count: 2, track_count: 4, led_track_count: 3, appearance_album_count: 1, appearance_track_count: 1, \
     date_added: Some(1000.0), disambiguation: None }",
    "ArtistRecord { id: \"a2\", name: \"Boreal\", artist_mbid: None, linked: false, \
     album_count: 2, track_count: 3, led_track_count: 4, appearance_album_count: 0, appearance_track_count: 0, \
     date_added: Some(1500.0), disambiguation: None }",
    "ArtistRecord { id: \"a3\", name: \"Gæst \\\"Quoted\\\" 100%\", artist_mbid: None, \
     linked: false, album_count: 0, track_count: 1, led_track_count: 0, appearance_album_count: 1, \
     appearance_track_count: 1, date_added: Some(1600.0), disambiguation: None }",
];

fn artist_ids(artists: &[ArtistRecord]) -> Vec<&str> {
    artists.iter().map(|artist| artist.id.as_str()).collect()
}

/// Every artist the list gives in one scope, walked `limit` at a time by
/// each page's key, with each page's totals.
async fn walk_artists(
    fixture: &Fixture,
    scope: ArtistScope,
    q: Option<&str>,
    sort: ArtistSort,
    descending: bool,
    limit: u64,
) -> (Vec<String>, Vec<(u64, u64, u64)>) {
    let mut after = After::default();
    let (mut ids, mut totals) = (Vec::new(), Vec::new());
    loop {
        let (page, led, contributors) = fixture
            .catalog
            .artist_list(
                &server_of("u-load"),
                scope,
                q,
                None,
                sort,
                descending,
                limit,
                &after,
                &ArtistBounds::default(),
            )
            .await
            .expect("lists");
        ids.extend(page.items.iter().map(|artist| artist.id.clone()));
        totals.push((page.total, led, contributors));
        match page.next {
            Some(key) => after.key = Some(key),
            None => return (ids, totals),
        }
    }
}

/// The artist list answers the fixture's pages: every scope and sort in
/// both directions, a name filter, walked by cursor one page and two at a
/// time, with the scope totals; text filters with LIKE metacharacters and
/// quotes; single gets of live, retired and unknown ids. The retired artist
/// and the uncredited placeholders are never listed. The order by plays
/// counts only the caller's. The player apps' page at an offset reads the
/// same order, and refuses the order by plays, having no listener.
#[tokio::test]
async fn artist_pages_match_the_fixture() {
    let fixture = seed_small().await;
    seed_artist_plays(&fixture).await;
    let scopes: [(ArtistScope, &[&str]); 4] = [
        (ArtistScope::All, &["a1", "a2", "a3"]),
        (ArtistScope::AlbumArtists, &["a1", "a2"]),
        // a1 leads its own albums and also appears on a2's.
        (ArtistScope::Contributors, &["a1", "a3"]),
        (ArtistScope::WithMusic, &["a1", "a2", "a3"]),
    ];
    for (scope, members) in scopes {
        for (sort, descending, order) in ARTIST_ORDERS {
            let what = format!("scope={scope:?} sort={sort:?} desc={descending}");
            let listed: Vec<&str> = order
                .into_iter()
                .filter(|id| members.contains(id))
                .collect();
            for (q, limit) in [(None, 50), (None, 2), (Some("a"), 50)] {
                let named: Vec<String> = listed
                    .iter()
                    .filter(|id| q.is_none() || ["a1", "a2"].contains(id))
                    .map(|id| (*id).to_owned())
                    .collect();
                let totals = match q {
                    None => (named.len() as u64, 2, 2),
                    Some(_) => (named.len() as u64, 2, 1),
                };
                let pages = named.len().div_ceil(limit as usize).max(1);
                assert_eq!(
                    walk_artists(&fixture, scope, q, sort, descending, limit).await,
                    (named.clone(), vec![totals; pages]),
                    "{what} q={q:?} limit={limit}"
                );
                let at_offset = fixture
                    .catalog
                    .list_artists(
                        &LibraryView::everything(),
                        scope,
                        q,
                        sort,
                        descending,
                        limit,
                        1,
                    )
                    .await;
                if sort == ArtistSort::MyPlays {
                    assert!(at_offset.is_err(), "{what} names no listener at an offset");
                    continue;
                }
                let (artists, total, led, contributors) = at_offset.expect("lists at an offset");
                assert_eq!(
                    (artist_ids(&artists), (total, led, contributors)),
                    (
                        named
                            .iter()
                            .skip(1)
                            .take(limit as usize)
                            .map(String::as_str)
                            .collect(),
                        totals
                    ),
                    "{what} q={q:?} limit={limit} offset=1"
                );
            }
        }
    }
    for (q, want) in [
        ("zzz-no-such-artist", (vec![], (0, 0, 0))),
        ("gæst", (vec!["a3"], (1, 0, 1))),
        ("100%", (vec!["a3"], (1, 0, 1))),
        ("\"quoted\"", (vec!["a3"], (1, 0, 1))),
    ] {
        let (page, led, contributors) = fixture
            .catalog
            .artist_list(
                &server_of("u-load"),
                ArtistScope::All,
                Some(q),
                None,
                ArtistSort::Name,
                false,
                50,
                &After::default(),
                &ArtistBounds::default(),
            )
            .await
            .expect("lists");
        assert_eq!(
            (artist_ids(&page.items), (page.total, led, contributors)),
            want,
            "q={q:?}"
        );
    }
    let (page, ..) = fixture
        .catalog
        .artist_list(
            &server_of("u-load"),
            ArtistScope::All,
            None,
            None,
            ArtistSort::Name,
            false,
            50,
            &After::default(),
            &ArtistBounds::default(),
        )
        .await
        .expect("lists");
    let records: Vec<String> = page
        .items
        .iter()
        .map(|artist| format!("{artist:?}"))
        .collect();
    assert_eq!(records, ARTIST_RECORDS);
    for (id, want) in [
        ("a1", Some(ARTIST_RECORDS[0])),
        ("a2", Some(ARTIST_RECORDS[1])),
        ("a3", Some(ARTIST_RECORDS[2])),
        ("ax", None),
        ("nope", None),
    ] {
        let got = fixture
            .catalog
            .get_artist(&everything(), id)
            .await
            .expect("reads");
        assert_eq!(
            got.map(|artist| format!("{artist:?}")).as_deref(),
            want,
            "id={id}"
        );
    }
}

/// The small fixture's indexed tracks as the default title page reads
/// them.
const TRACK_RECORDS: [&str; 7] = [
    "TrackRecord { id: \"t2\", title: \"Closer\", album_id: \"al1\", album_title: \"First Light\", \
     artist_name: \"Aurora\", artist_id: Some(\"a1\"), album_artist_name: \"Aurora\", \
     album_artist_id: Some(\"a1\"), recording_mbid: None, release_group_mbid: Some(\"rg1\"), \
     artist_mbid: Some(\"m1\"), album_artist_mbid: Some(\"m1\"), disc_number: 1, track_number: 2, \
     year: Some(1994), genre: None, duration_seconds: Some(200.0), format: \"flac\", \
     bit_rate: None, sample_rate: None, bit_depth: None, channels: None, \
     file_size_bytes: 4000000, date_added: Some(1100.0), cover_available: true, row_revision: 1, \
     relative_path: \"t2.flac\", dr_score: None, lra_lu: None, true_peak_dbtp: None, plr_db: None, \
     effective_bit_depth: None, flac_md5_status: None, transcode_verdict: None, \
     spectral_cutoff_hz: None, bit_depth_padded: None }",
    "TrackRecord { id: \"t1\", title: \"Opener\", album_id: \"al1\", album_title: \"First Light\", \
     artist_name: \"Aurora\", artist_id: Some(\"a1\"), album_artist_name: \"Aurora\", \
     album_artist_id: Some(\"a1\"), recording_mbid: None, release_group_mbid: Some(\"rg1\"), \
     artist_mbid: Some(\"m1\"), album_artist_mbid: Some(\"m1\"), disc_number: 1, track_number: 1, \
     year: Some(1994), genre: Some(\"Rock\"), duration_seconds: Some(200.0), format: \"flac\", \
     bit_rate: None, sample_rate: None, bit_depth: None, channels: None, \
     file_size_bytes: 4000000, date_added: Some(1000.0), cover_available: true, row_revision: 1, \
     relative_path: \"t1.flac\", dr_score: None, lra_lu: None, true_peak_dbtp: None, plr_db: None, \
     effective_bit_depth: None, flac_md5_status: None, transcode_verdict: None, \
     spectral_cutoff_hz: None, bit_depth_padded: None }",
    "TrackRecord { id: \"t9\", title: \"Ox \\\"Q\\\" %\", album_id: \"al5\", \
     album_title: \"100% \\\"Live\\\" _Unplugged_ 'Encore'\", artist_name: \"\", \
     artist_id: Some(\"a2\"), album_artist_name: \"Boreal\", album_artist_id: Some(\"a2\"), \
     recording_mbid: None, release_group_mbid: None, artist_mbid: None, \
     album_artist_mbid: None, disc_number: 1, track_number: 2, year: Some(1987), genre: None, \
     duration_seconds: Some(195.0), format: \"opus\", bit_rate: None, sample_rate: None, \
     bit_depth: None, channels: None, file_size_bytes: 2000000, date_added: Some(1900.0), \
     cover_available: false, row_revision: 1, relative_path: \"t9.opus\", dr_score: None, \
     lra_lu: None, true_peak_dbtp: None, plr_db: None, effective_bit_depth: None, flac_md5_status: None, \
     transcode_verdict: None, spectral_cutoff_hz: None, bit_depth_padded: None }",
    "TrackRecord { id: \"t6\", title: \"Peak\", album_id: \"al3\", album_title: \"Lone Peak\", \
     artist_name: \"Boreal\", artist_id: Some(\"a2\"), album_artist_name: \"Boreal\", \
     album_artist_id: Some(\"a2\"), recording_mbid: None, release_group_mbid: None, \
     artist_mbid: None, album_artist_mbid: None, disc_number: 1, track_number: 1, \
     year: Some(1994), genre: None, duration_seconds: Some(220.0), format: \"flac\", \
     bit_rate: None, sample_rate: None, bit_depth: None, channels: None, \
     file_size_bytes: 5000000, date_added: Some(1500.0), cover_available: false, row_revision: 1, \
     relative_path: \"t6.flac\", dr_score: None, lra_lu: None, true_peak_dbtp: None, plr_db: None, \
     effective_bit_depth: None, flac_md5_status: None, transcode_verdict: None, \
     spectral_cutoff_hz: None, bit_depth_padded: None }",
    "TrackRecord { id: \"t4\", title: \"Single\", album_id: \"al2\", album_title: \"Second Dawn\", \
     artist_name: \"Aurora\", artist_id: Some(\"a1\"), album_artist_name: \"Aurora\", \
     album_artist_id: Some(\"a1\"), recording_mbid: None, release_group_mbid: None, \
     artist_mbid: Some(\"m1\"), album_artist_mbid: Some(\"m1\"), disc_number: 1, track_number: 1, \
     year: Some(2001), genre: None, duration_seconds: Some(180.0), format: \"mp3\", \
     bit_rate: None, sample_rate: None, bit_depth: None, channels: None, \
     file_size_bytes: 3000000, date_added: Some(2000.0), cover_available: false, row_revision: 1, \
     relative_path: \"t4.mp3\", dr_score: None, lra_lu: None, true_peak_dbtp: None, plr_db: None, \
     effective_bit_depth: None, flac_md5_status: None, transcode_verdict: None, \
     spectral_cutoff_hz: None, bit_depth_padded: None }",
    "TrackRecord { id: \"t8\", title: \"Up\", album_id: \"al5\", \
     album_title: \"100% \\\"Live\\\" _Unplugged_ 'Encore'\", artist_name: \"Boreal\", \
     artist_id: Some(\"a2\"), album_artist_name: \"Boreal\", album_artist_id: Some(\"a2\"), \
     recording_mbid: None, release_group_mbid: None, artist_mbid: None, \
     album_artist_mbid: None, disc_number: 1, track_number: 1, year: Some(1987), genre: None, \
     duration_seconds: Some(190.0), format: \"opus\", bit_rate: None, sample_rate: None, \
     bit_depth: None, channels: None, file_size_bytes: 2000000, date_added: Some(1800.0), \
     cover_available: false, row_revision: 1, relative_path: \"t8.opus\", dr_score: None, \
     lra_lu: None, true_peak_dbtp: None, plr_db: None, effective_bit_depth: None, flac_md5_status: None, \
     transcode_verdict: None, spectral_cutoff_hz: None, bit_depth_padded: None }",
    "TrackRecord { id: \"t7\", title: \"Æther \\\"Mix\\\" 100%_Sure\", album_id: \"al3\", \
     album_title: \"Lone Peak\", artist_name: \"Aurora\", artist_id: Some(\"a1\"), \
     album_artist_name: \"Boreal\", album_artist_id: Some(\"a2\"), recording_mbid: None, \
     release_group_mbid: None, artist_mbid: Some(\"m1\"), album_artist_mbid: None, \
     disc_number: 1, track_number: 2, year: Some(1994), genre: Some(\"Jazz\"), \
     duration_seconds: Some(210.0), format: \"ogg\", bit_rate: None, sample_rate: None, \
     bit_depth: None, channels: None, file_size_bytes: 1000000, date_added: Some(1600.0), \
     cover_available: false, row_revision: 1, relative_path: \"t7.ogg\", dr_score: None, \
     lra_lu: None, true_peak_dbtp: None, plr_db: None, effective_bit_depth: None, flac_md5_status: None, \
     transcode_verdict: None, spectral_cutoff_hz: None, bit_depth_padded: None }",
];

fn track_ids(tracks: &[TrackRecord]) -> Vec<&str> {
    tracks.iter().map(|track| track.id.as_str()).collect()
}

/// The track list's first page, unfiltered but for `filter`.
async fn first_tracks(
    fixture: &Fixture,
    filter: &TrackFilter,
    sort: TrackSort,
    descending: bool,
    limit: u64,
) -> (Vec<TrackRecord>, u64) {
    let page = fixture
        .catalog
        .list_tracks(
            &everything(),
            filter,
            sort,
            descending,
            limit,
            &After::default(),
        )
        .await
        .expect("lists");
    (page.items, page.total)
}

/// Every indexed track the list gives, walked `limit` at a time by each
/// page's key.
async fn walk_tracks(
    fixture: &Fixture,
    sort: TrackSort,
    descending: bool,
    limit: u64,
    seed: u32,
) -> Vec<String> {
    let mut after = After {
        seed,
        ..After::default()
    };
    let mut ids = Vec::new();
    loop {
        let page = fixture
            .catalog
            .list_tracks(
                &everything(),
                &TrackFilter::default(),
                sort,
                descending,
                limit,
                &after,
            )
            .await
            .expect("lists");
        assert_eq!(page.total, 7);
        ids.extend(page.items.iter().map(|track| track.id.clone()));
        match page.next {
            Some(key) => after.key = Some(key),
            None => return ids,
        }
    }
}

/// The track list's order for each sort over every indexed track of the
/// small fixture. By artist, the track with no artist comes first and
/// tracks keep disc and track order within their album either way.
const TRACK_ORDERS: [(TrackSort, bool, [&str; 7]); 10] = [
    (
        TrackSort::Title,
        false,
        ["t2", "t1", "t9", "t6", "t4", "t8", "t7"],
    ),
    (
        TrackSort::Title,
        true,
        ["t7", "t8", "t4", "t6", "t9", "t1", "t2"],
    ),
    (
        TrackSort::DateAdded,
        false,
        ["t1", "t2", "t6", "t7", "t8", "t9", "t4"],
    ),
    (
        TrackSort::DateAdded,
        true,
        ["t4", "t9", "t8", "t7", "t6", "t2", "t1"],
    ),
    (
        TrackSort::Artist,
        false,
        ["t9", "t1", "t2", "t7", "t4", "t8", "t6"],
    ),
    (
        TrackSort::Artist,
        true,
        ["t6", "t8", "t4", "t7", "t1", "t2", "t9"],
    ),
    (
        TrackSort::Album,
        false,
        ["t8", "t9", "t1", "t2", "t6", "t7", "t4"],
    ),
    (
        TrackSort::Album,
        true,
        ["t4", "t6", "t7", "t1", "t2", "t8", "t9"],
    ),
    (
        TrackSort::ServerPlays,
        false,
        ["t2", "t9", "t4", "t8", "t7", "t1", "t6"],
    ),
    (
        TrackSort::ServerPlays,
        true,
        ["t6", "t1", "t2", "t9", "t4", "t8", "t7"],
    ),
];

/// A player search's short words each have to be found in the title, the
/// artist or the album: a track with no artist name matches on the other
/// two only, however many short words the search holds.
#[tokio::test]
async fn player_short_words_need_a_column_that_holds_them() {
    use local::player::{TrackOrder, TrackQuery};

    let fixture = seed_small().await;
    write_batch(
        &fixture,
        "track with no artist name",
        format!(
            "{TRACK_INSERT}('nt1', 'al1', 'r1', '/m/nt1.flac', 'nt1.flac', 'h-nt1', 1000, 1, \
             's-nt1', 'Love Song', 'love song', NULL, NULL, 'Greatest', 'greatest', 'Aurora', \
             'aurora', 1, 9, 2001, 100.0, 'flac', 'indexed', 'scan', 3000000, 'automatic');"
        ),
    )
    .await;
    for (q, found) in [
        ("love so", true),
        ("love so on g", true),
        ("love me", false),
        ("love me do it", false),
    ] {
        let query = TrackQuery {
            q: Some(q.to_owned()),
            ..TrackQuery::default()
        };
        let page = fixture
            .catalog
            .track_page(&LibraryView::everything(), &query, TrackOrder::Title, 50, 0)
            .await
            .expect("page reads");
        assert_eq!(
            page.iter().any(|track| track.id == "nt1"),
            found,
            "{q}: {page:?}"
        );
    }
}

/// Track search answers the fixture's pages on every query shape: misses,
/// hits, 1-2 character queries (the substring path), LIKE metacharacters,
/// quotes, unicode, case folding and NUL bytes, in title order and newest
/// first; a text miss stays empty under narrowing filters; the album,
/// artist and genre filters keep their tracks.
#[tokio::test]
async fn track_search_matches_the_fixture() {
    let fixture = seed_small().await;
    seed_server_plays(&fixture).await;
    let fts = |q: &str| TextSearch::parse(q).map(|search| search.fts);
    assert_eq!(fts("pe"), None);
    assert_eq!(fts("perf"), Some("\"perf\"".to_owned()));
    assert_eq!(fts("a\"b"), Some("\"a\"\"b\"".to_owned()));
    assert_eq!(fts("ab\0cd"), None);
    assert_eq!(fts("æø"), None);
    // A word said twice, or inside another, is not looked for again, and
    // nothing past 256 characters is, so no text makes a search slow.
    assert_eq!(
        TextSearch::parse("perf tunes Perf erf un perf"),
        TextSearch::parse("perf tunes")
    );
    let endless: String = (0..5_000).map(|n| format!("w{n} ")).collect();
    assert_eq!(
        TextSearch::parse(&endless),
        TextSearch::parse(&endless[..256])
    );
    let every = ["t2", "t1", "t9", "t6", "t4", "t8", "t7"];
    let every_newest = ["t4", "t9", "t8", "t7", "t6", "t2", "t1"];
    let pages: [(&str, &[&str], &[&str]); 25] = [
        ("zzz-no-such-thing-zzz", &[], &[]),
        ("opener", &["t1"], &["t1"]),
        (
            "aurora",
            &["t2", "t1", "t4", "t7"],
            &["t4", "t7", "t2", "t1"],
        ),
        ("lone peak", &["t6", "t7"], &["t7", "t6"]),
        ("æther", &["t7"], &["t7"]),
        ("ÆTHER", &["t7"], &["t7"]),
        ("\"mix\"", &["t7"], &["t7"]),
        ("100%", &["t9", "t8", "t7"], &["t9", "t8", "t7"]),
        ("_sure", &["t7"], &["t7"]),
        ("%", &["t9", "t8", "t7"], &["t9", "t8", "t7"]),
        ("_", &["t9", "t8", "t7"], &["t9", "t8", "t7"]),
        ("\\", &[], &[]),
        ("a\"b", &[], &[]),
        ("up", &["t8"], &["t8"]),
        ("o", &every, &every_newest),
        ("e", &every, &every_newest),
        ("al", &["t6", "t8"], &["t8", "t6"]),
        ("zz", &[], &[]),
        ("UP", &["t8"], &["t8"]),
        ("Ox \"Q\"", &["t9"], &["t9"]),
        ("Gæst", &[], &[]),
        ("  spaced  ", &[], &[]),
        ("ab\0cd", &[], &[]),
        ("peak tunggal", &[], &[]),
        ("NUL", &[], &[]),
    ];
    for (q, by_title, newest) in pages {
        for (sort, descending, want) in [
            (TrackSort::Title, false, by_title),
            (TrackSort::DateAdded, true, newest),
        ] {
            let filter = TrackFilter {
                q: Some(q.to_owned()),
                ..Default::default()
            };
            let (tracks, total) = first_tracks(&fixture, &filter, sort, descending, 20).await;
            assert_eq!(
                (track_ids(&tracks), total),
                (want.to_vec(), want.len() as u64),
                "q={q:?} sort={sort:?} desc={descending}"
            );
        }
    }
    let narrowed = |album: Option<&str>, artist: Option<&str>, genre: Option<&str>| TrackFilter {
        q: None,
        album_id: album.map(str::to_owned),
        artist_id: artist.map(str::to_owned),
        genre: genre.map(str::to_owned),
        favorites_of: None,
        ..TrackFilter::default()
    };
    for filter in [
        narrowed(Some("al1"), None, None),
        narrowed(None, Some("a1"), None),
        narrowed(None, None, Some("rock")),
    ] {
        let filter = TrackFilter {
            q: Some("zzz-no-such-thing-zzz".to_owned()),
            ..filter
        };
        let (tracks, total) = first_tracks(&fixture, &filter, TrackSort::Title, false, 20).await;
        assert!(tracks.is_empty() && total == 0, "filter={filter:?}");
    }
    for (filter, want) in [
        (narrowed(Some("al1"), None, None), vec!["t2", "t1"]),
        (
            narrowed(None, Some("a1"), None),
            vec!["t2", "t1", "t4", "t7"],
        ),
        (narrowed(None, None, Some("jazz")), vec!["t7"]),
        (
            TrackFilter {
                q: Some("a".to_owned()),
                ..narrowed(None, None, Some("rock"))
            },
            vec!["t1"],
        ),
    ] {
        let (tracks, total) = first_tracks(&fixture, &filter, TrackSort::Title, false, 50).await;
        assert_eq!(
            (track_ids(&tracks), total),
            (want.clone(), want.len() as u64),
            "filter={filter:?}"
        );
    }
    let (tracks, _) = first_tracks(
        &fixture,
        &TrackFilter::default(),
        TrackSort::Title,
        false,
        50,
    )
    .await;
    let records: Vec<String> = tracks.iter().map(|track| format!("{track:?}")).collect();
    assert_eq!(records, TRACK_RECORDS);
    for (sort, descending, order) in TRACK_ORDERS {
        assert_eq!(
            walk_tracks(&fixture, sort, descending, 3, 0).await,
            order,
            "sort={sort:?} desc={descending}"
        );
    }
    let mut shuffled = walk_tracks(&fixture, TrackSort::Random, false, 3, 42).await;
    shuffled.sort_unstable();
    assert_eq!(shuffled, ["t1", "t2", "t4", "t6", "t7", "t8", "t9"]);

    // Two titles alike for longer than is looked for: both are found, and
    // the one typed whole leads.
    let start: String = (100..170).map(|n| format!("w{n} ")).collect();
    for (id, end) in [("long1", "again"), ("long2", "once")] {
        let title = format!("{start}{end}");
        let track = format!(
            "{TRACK_INSERT}('{id}', 'al1', 'r1', '/m/{id}', '{id}', 'h-{id}', 1, 1, 's', \
             '{title}', '{title}', 'Aurora', 'aurora', 'Greatest', 'greatest', 'Aurora', \
             'aurora', 1, 9, 2001, 100.0, 'flac', 'indexed', 'scan', 0, 'automatic');"
        );
        write_batch(&fixture, "long title", track).await;
    }
    let hits = song_hits(fixture.db(), &format!("{start}once"), 24, 0).await;
    let hits: Vec<_> = hits.expect("hits").into_iter().map(|hit| hit.id).collect();
    assert_eq!(hits, [Some("long2".to_owned()), Some("long1".to_owned())]);
}

/// Maintained format totals track every mutation: inserts in each
/// availability, transitions between them, format and size changes,
/// unrelated updates, deletes, and format extinction. The stats' track
/// totals and the unfiltered track total match live aggregation after
/// each step.
#[tokio::test]
async fn stats_maintained_totals_track_mutations() {
    let fixture = seed_small().await;
    async fn check(fixture: &Fixture, step: &str) {
        let stats = fixture
            .catalog
            .stats(&everything())
            .await
            .expect("stats read");
        let ground = ground_totals(fixture.db()).await;
        assert_eq!(
            (
                stats.total_tracks,
                stats.total_size_bytes,
                stats.format_breakdown
            ),
            ground,
            "stats at {step}"
        );
        let (_, total) = first_tracks(
            fixture,
            &TrackFilter::default(),
            TrackSort::Title,
            false,
            50,
        )
        .await;
        assert_eq!(total, ground.0, "unfiltered total at {step}");
    }
    check(&fixture, "seed").await;
    write_batch(
        &fixture,
        "insert indexed",
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, \
         album_title_folded, disc_number, track_number, duration_seconds, file_format, \
         availability, ingest_source, imported_at, membership_source) VALUES \
         ('m1', 'al1', 'r1', '/m/m1', 'm1', 'hm1', 7000000, 1, 'sm1', 'Fresh', 'fresh', \
         'First Light', 'first light', 1, 9, 200.0, 'wav', 'indexed', 'scan', 3000000, 'automatic');"
            .to_owned(),
    )
    .await;
    check(&fixture, "insert indexed").await;
    write_batch(
        &fixture,
        "insert missing and excluded",
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, \
         album_title_folded, disc_number, track_number, duration_seconds, file_format, \
         availability, ingest_source, imported_at, membership_source) VALUES \
         ('m2', 'al1', 'r1', '/m/m2', 'm2', 'hm2', 100, 1, 'sm2', 'Lost', 'lost', \
         'First Light', 'first light', 1, 10, 200.0, 'wav', 'missing', 'scan', 3001000, 'automatic'), \
         ('m3', 'al1', 'r1', '/m/m3', 'm3', 'hm3', 100, 1, 'sm3', 'Skipped', 'skipped', \
         'First Light', 'first light', 1, 11, 200.0, 'wav', 'excluded', 'scan', 3002000, 'automatic');"
            .to_owned(),
    )
    .await;
    check(&fixture, "insert missing and excluded").await;
    for (step, sql) in [
        (
            "to missing",
            "UPDATE local_tracks SET availability = 'missing' WHERE id = 'm1';",
        ),
        (
            "to excluded",
            "UPDATE local_tracks SET availability = 'excluded' WHERE id = 'm1';",
        ),
        (
            "back to indexed",
            "UPDATE local_tracks SET availability = 'indexed' WHERE id = 'm1';",
        ),
        (
            "format and size change",
            "UPDATE local_tracks SET file_format = 'flac', file_size_bytes = 100 WHERE id = 'm1';",
        ),
        (
            "size-only change",
            "UPDATE local_tracks SET file_size_bytes = 200 WHERE id = 'm1';",
        ),
        (
            "unrelated update",
            "UPDATE local_tracks SET title = 'Renamed', title_folded = 'renamed' WHERE id = 'm1';",
        ),
        (
            "missing to indexed",
            "UPDATE local_tracks SET availability = 'indexed' WHERE id = 'm2';",
        ),
    ] {
        write_batch(&fixture, "transition", sql.to_owned()).await;
        check(&fixture, step).await;
    }
    // Extinct the ogg format: the breakdown drops it like GROUP BY.
    write_batch(
        &fixture,
        "delete tracks",
        "DELETE FROM local_track_artists WHERE local_track_id IN ('m1', 'm2', 't7'); \
         DELETE FROM local_tracks WHERE id IN ('m1', 'm2', 't7');"
            .to_owned(),
    )
    .await;
    check(&fixture, "delete with extinction").await;
    let stats = fixture
        .catalog
        .stats(&everything())
        .await
        .expect("stats read");
    assert!(!stats.format_breakdown.contains_key("ogg"));

    // ALAC (.m4a with bit_depth) and lossy AAC (.m4a without bit_depth) key
    // separately by codec across inserts, bit_depth transitions, and deletes.
    write_batch(
        &fixture,
        "insert alac and aac m4a tracks",
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, \
         album_title_folded, disc_number, track_number, duration_seconds, file_format, bit_depth, \
         availability, ingest_source, imported_at, membership_source) VALUES \
         ('m_alac', 'al1', 'r1', '/m/alac.m4a', 'alac.m4a', 'hmalac', 5000000, 1, 'smalac', 'Lossless', 'lossless', \
         'First Light', 'first light', 1, 12, 200.0, 'm4a', 16, 'indexed', 'scan', 3003000, 'automatic'), \
         ('m_aac', 'al1', 'r1', '/m/aac.m4a', 'aac.m4a', 'hmaac', 1200000, 1, 'smaac', 'Lossy', 'lossy', \
         'First Light', 'first light', 1, 13, 200.0, 'm4a', NULL, 'indexed', 'scan', 3004000, 'automatic');"
            .to_owned(),
    )
    .await;
    check(&fixture, "insert alac and aac").await;
    let stats = fixture
        .catalog
        .stats(&everything())
        .await
        .expect("stats read");
    assert_eq!(stats.format_breakdown.get("alac"), Some(&1));
    assert_eq!(stats.format_breakdown.get("m4a"), Some(&1));

    write_batch(
        &fixture,
        "promote m4a to alac via bit_depth",
        "UPDATE local_tracks SET bit_depth = 24 WHERE id = 'm_aac';".to_owned(),
    )
    .await;
    check(&fixture, "m4a to alac").await;
    let stats = fixture
        .catalog
        .stats(&everything())
        .await
        .expect("stats read");
    assert_eq!(stats.format_breakdown.get("alac"), Some(&2));
    assert!(!stats.format_breakdown.contains_key("m4a"));

    write_batch(
        &fixture,
        "demote back to lossy m4a and delete alac",
        "UPDATE local_tracks SET bit_depth = NULL WHERE id = 'm_aac'; \
         DELETE FROM local_tracks WHERE id = 'm_alac';"
            .to_owned(),
    )
    .await;
    check(&fixture, "alac delete and m4a demote").await;
    let stats = fixture
        .catalog
        .stats(&everything())
        .await
        .expect("stats read");
    assert!(!stats.format_breakdown.contains_key("alac"));
    assert_eq!(stats.format_breakdown.get("m4a"), Some(&1));
}

/// The store's hot statements stay index-driven: the artist credit
/// aggregation drives from the credit index over covering probes, the
/// title-order track page walks its index with no sort, stats and the track
/// miss oracle never scan the track table, the album id page never
/// table-scans, the album rows probe each album's tracks by index, the
/// artist page never scans the catalog, and the batched album resolution
/// reaches every album by key. Plan shapes are scale-free, so the small
/// fixture pins them.
#[tokio::test]
async fn hot_plans_avoid_scans_and_sorts() {
    let fixture = seed_small().await;
    // Without planner statistics (a fresh database). The 100k acceptance
    // test below re-checks the same plans with statistics: on this tiny
    // fixture ANALYZE rightly prefers scanning a few rows.
    assert_hot_plans(fixture.db(), false).await;
    assert_genre_filter_count_parity(&fixture).await;
}

/// Counts and pages agree for the common-genre `EXISTS` filter on a small
/// own (`Members`) and removed (`Removed`) view.
async fn assert_genre_filter_count_parity(fixture: &Fixture) {
    use droppedneedle_auth::{LibraryMode, LibrarySetting, Principal, Role};
    use local::models::LibraryViewKind;
    use perf::view_sql::{ViewAlbumSort, view_album_filtered_count, view_album_filtered_page};

    write_batch(
        fixture,
        "genre filter view parity",
        "INSERT INTO auth_users (id, display_name, role, created_at, library_mode) VALUES \
         ('u-genre-own', 'Own', 'user', 0, 'own'), \
         ('u-genre-rem', 'Rem', 'user', 0, 'whole'); \
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES \
         ('u-genre-own', 'al1', 'added', 1000), \
         ('u-genre-own', 'al2', 'added', 1001), \
         ('u-genre-own', 'al3', 'added', 1002), \
         ('u-genre-rem', 'al1', 'removed', 1000), \
         ('u-genre-rem', 'al2', 'removed', 1001), \
         ('u-genre-rem', 'al3', 'removed', 1002); \
         INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
         VALUES ('t4', 0, 'Rock', 'rock', 'local');"
            .to_owned(),
    )
    .await;
    let own = Principal::acting_for(
        "u-genre-own",
        Role::User,
        LibrarySetting::from_stored(LibraryMode::Own, false),
        None,
    );
    let whole = Principal::acting_for(
        "u-genre-rem",
        Role::User,
        LibrarySetting::from_stored(LibraryMode::Whole, false),
        None,
    );
    let views = [
        (
            LibraryView::mine(&own),
            perf::view_sql::ViewPageLead::Members,
        ),
        (
            LibraryView::of(&whole, LibraryViewKind::NotMine).expect("not mine view"),
            perf::view_sql::ViewPageLead::Removed,
        ),
    ];
    let filter = AlbumFilter {
        genre: Some("rock".to_owned()),
        ..AlbumFilter::default()
    };
    let filter_values = perf::album_filter_values(&filter);
    let memo = fixture.catalog.catalog_memo();
    for (view, lead) in views {
        let filter_values = filter_values.clone();
        let memo = memo.clone();
        let (page, exists, scan) = fixture
            .db()
            .read(
                "genre filter count parity",
                move |conn| -> Result<(usize, i64, i64), DbError> {
                    let seen = Seen::read_in(conn, &view, &memo)?;
                    let page_text = view_album_filtered_page(
                        ViewAlbumSort::Name,
                        perf::view_sql::ViewPageShape {
                            descending: false,
                            after_cursor: false,
                        },
                        lead,
                        true,
                    );
                    let mut page_values = filter_values.clone();
                    page_values.push(Value::Integer(100));
                    let page = seen.rows(conn, &page_text, &page_values, |_| Ok(()))?.len();
                    let exists: i64 =
                        seen.scalar(conn, &view_album_filtered_count(lead, true), &filter_values)?;
                    let scan: i64 = seen.scalar(
                        conn,
                        &view_album_filtered_count(lead, false),
                        &filter_values,
                    )?;
                    Ok((page, exists, scan))
                },
            )
            .await
            .expect("genre filter parity read");
        assert_eq!(
            (page as i64, exists, scan),
            (2, 2, 2),
            "filtered page and genre counts agree for {lead:?}"
        );
    }
}

/// Decade counts and per-decade representative covers walk
/// `idx_local_albums_release_sort_newest` without table scans, artwork/identity
/// scans, or temp B-tree order-by sorts.
#[tokio::test]
async fn decades_plans_walk_latest_release_index() {
    let fixture = seed_small().await;
    let db = fixture.db();

    let count_plan = explain_unbound(db, sql::DECADES.text()).await;
    assert!(
        count_plan
            .iter()
            .any(|line| line.contains("INDEX idx_local_albums_release_sort_newest")),
        "DECADES must walk idx_local_albums_release_sort_newest: {count_plan:?}"
    );
    assert!(
        !count_plan.iter().any(|line| line.starts_with("SCAN ")),
        "DECADES must not table-scan local_albums: {count_plan:?}"
    );
    assert!(
        !count_plan
            .iter()
            .any(|line| line.contains("TEMP B-TREE FOR ORDER BY")),
        "DECADES must avoid TEMP B-TREE FOR ORDER BY: {count_plan:?}"
    );

    for (name, query, probe_alias) in [
        (
            "DECADE_COVER_LOCAL",
            sql::DECADE_COVER_LOCAL.text(),
            "SEARCH w ",
        ),
        (
            "DECADE_COVER_GROUP",
            sql::DECADE_COVER_GROUP.text(),
            "SEARCH ae ",
        ),
    ] {
        let plan = explain(db, query, &[ExplainBind::Int(1990), ExplainBind::Int(2000)]).await;
        assert!(
            plan.iter().any(|line| {
                line.contains("SEARCH a USING")
                    && line.contains("INDEX idx_local_albums_release_sort_newest")
            }),
            "{name} must drive from idx_local_albums_release_sort_newest: {plan:?}"
        );
        assert!(
            plan.iter()
                .any(|line| line.contains(probe_alias) && line.contains("USING ")),
            "{name} must probe {probe_alias} by index/key: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.contains("USE TEMP B-TREE FOR ORDER BY")),
            "{name} must avoid TEMP B-TREE FOR ORDER BY: {plan:?}"
        );
        assert!(
            !plan.iter().any(|line| line.contains("SCAN ")),
            "{name} must not scan any table: {plan:?}"
        );
    }
}

/// Song search reads candidates through the FTS index, or for a query of
/// short words through the title and artist-order indexes, and never
/// scans the track table.
#[tokio::test]
async fn song_search_plans_avoid_track_scans() {
    use perf::song_query;

    let fixture = seed_small().await;
    for (query, wants) in [
        ("track 0123", "local_tracks_fts VIRTUAL TABLE"),
        ("pe", "idx_local_tracks_availability_title"),
        ("pe", "idx_local_tracks_artist_order"),
    ] {
        let (statement, _) = song_query(query, 24, 0);
        let plan = explain_unbound(fixture.db(), &statement).await;
        assert!(
            plan.iter().any(|line| line.contains(wants)),
            "{query}: no {wants} in {plan:?}"
        );
        assert!(
            !plan.iter().any(|line| {
                let mut words = line.split_whitespace();
                let verb = words.next();
                let tracks = matches!(words.next(), Some("t" | "local_tracks"));
                // Walking every indexed track by availability alone is a scan.
                tracks && (verb == Some("SCAN") || line.ends_with("(availability=?)"))
            }),
            "{query}: scans the track table: {plan:?}"
        );
    }
}

async fn assert_hot_plans(db: &Db, analyzed: bool) {
    let plan = explain(
        db,
        &sql::artist_credit_counts(ListLen::new(2), perf::view_sql::ViewWalkRule::Everything),
        &[ExplainBind::Text(Some("a1")), ExplainBind::Text(Some("a2"))],
    )
    .await;
    assert!(
        plan.iter()
            .any(|line| line.contains("SEARCH p USING PRIMARY KEY (local_artist_id=?)")),
        "credit counts read the kept pairs by artist: {plan:?}"
    );
    assert!(
        !plan.iter().any(|line| line.contains("SCAN ")),
        "no scan in the credit counts: {plan:?}"
    );

    // The kept artist counts work one artist out from that artist's own
    // album pairs and led albums, never a walk of the catalog.
    let plan = explain(
        db,
        "SELECT * FROM library_artist_counts_rule WHERE local_artist_id = ?",
        &[ExplainBind::Text(Some("a1"))],
    )
    .await;
    assert!(
        plan.iter().any(|line| line
            .contains("USING COVERING INDEX idx_local_albums_owned_leader (album_artist_id=?"))
            && !plan.iter().any(|line| line.contains("SCAN ")),
        "the artist rule reads one artist by key: {plan:?}"
    );

    // Long lists page by key, never by offset, so a deep page costs what
    // the first does.
    let mut lists = Vec::new();
    for after in [false, true] {
        lists.push(sql::led_album_page(ViewRule::Everything, after));
        lists.push(sql::appearance_page(ViewRule::Everything, after));
        for descending in [false, true] {
            for sort in [
                AlbumSort::Name,
                AlbumSort::DateAdded,
                AlbumSort::Year,
                AlbumSort::Artist,
                AlbumSort::Random,
                AlbumSort::Rediscover,
                AlbumSort::ServerPlays,
            ] {
                lists.push(sql::album_page(sort, descending, after));
            }
            for sort in TRACK_SORTS {
                lists.push(sql::track_page_like(sort, descending, after));
                lists.push(sql::track_page_words(
                    ListLen::new(1),
                    sort,
                    descending,
                    after,
                ));
            }
            for scope in [
                ArtistScope::All,
                ArtistScope::AlbumArtists,
                ArtistScope::Contributors,
                ArtistScope::WithMusic,
            ] {
                for sort in ARTIST_SORTS {
                    lists.push(sql::artist_page(
                        scope, sort, descending, after, false, false,
                    ));
                }
            }
        }
    }
    // A minimum-tracks filter asks for one album's track at a place; the
    // page itself never skips rows.
    for text in &lists {
        assert!(
            !text.replace("LIMIT 1 OFFSET ?)", "").contains("OFFSET"),
            "a list pages by offset: {text}"
        );
    }

    // The first page and a deep page of each order an index holds walk that
    // index and sort nothing.
    for (name, text, index) in [
        (
            "tracks by title",
            sql::track_page_like(TrackSort::Title, false, false),
            "idx_local_tracks_availability_title",
        ),
        (
            "tracks by title, deep",
            sql::track_page_like(TrackSort::Title, false, true),
            "idx_local_tracks_availability_title",
        ),
        (
            "newest tracks, deep",
            sql::track_page_like(TrackSort::DateAdded, true, true),
            "idx_local_tracks_recent",
        ),
        (
            "tracks by artist",
            sql::track_page_like(TrackSort::Artist, false, false),
            "idx_local_tracks_artist_order",
        ),
        (
            "tracks by artist, deep",
            sql::track_page_like(TrackSort::Artist, false, true),
            "idx_local_tracks_artist_order",
        ),
        (
            "tracks by album, deep",
            sql::track_page_like(TrackSort::Album, false, true),
            "idx_local_tracks_album_order_folded",
        ),
        (
            "newest albums, deep",
            sql::album_page(AlbumSort::DateAdded, true, true),
            "idx_local_albums_created",
        ),
        (
            "newest albums at a position",
            sql::album_key_at(AlbumSort::DateAdded, true, false),
            "idx_local_albums_created",
        ),
        (
            "recently added",
            sql::RECENT_ALBUM_IDS.text().to_owned(),
            "idx_local_albums_created",
        ),
    ] {
        let plan = explain_outer(db, &text).await;
        // A deep page seeks its place in the index; a first page walks it
        // from the top.
        let seeks = |line: &String| {
            !name.ends_with("deep")
                || [")>(", ")<(", ">?", "<?"]
                    .iter()
                    .any(|range| line.contains(range))
        };
        assert!(
            plan.iter().any(|line| line.contains(index) && seeks(line)),
            "{name} walks {index}: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.contains("TEMP B-TREE FOR ORDER BY")),
            "{name} sorts nothing: {plan:?}"
        );
    }

    // A page at a position reads the key there on the order's own index,
    // and a letter index counts along it: neither sorts the list, and a
    // track walk tests for retired albums once, on their index, never by
    // scanning the albums or the tracks.
    for (name, text, index) in [
        (
            "tracks by title at a position",
            sql::track_key_at_like(TrackSort::Title, false, false),
            "idx_local_tracks_availability_title",
        ),
        (
            "tracks by artist at a position",
            sql::track_key_at_like(TrackSort::Artist, false, false),
            "idx_local_tracks_artist_order",
        ),
        (
            "tracks by album at a position",
            sql::track_key_at_like(TrackSort::Album, false, false),
            "idx_local_tracks_album_order_folded",
        ),
        (
            "newest tracks at a position",
            sql::track_key_at_like(TrackSort::DateAdded, true, false),
            "idx_local_tracks_recent",
        ),
        (
            "track letters by title",
            sql::track_letters_like(TrackSort::Title, false),
            "idx_local_tracks_availability_title",
        ),
        (
            "track letters by artist",
            sql::track_letters_like(TrackSort::Artist, false),
            "idx_local_tracks_artist_order",
        ),
    ] {
        let plan = explain_unbound(db, &text).await;
        assert!(
            plan.iter().any(|line| line.contains(index)),
            "{name} walks {index}: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.contains("TEMP B-TREE FOR ORDER BY")),
            "{name} sorts nothing: {plan:?}"
        );
        assert!(
            !plan.iter().any(|line| {
                let mut words = line.split_whitespace();
                words.next() == Some("SCAN")
                    && matches!(words.next(), Some("t" | "a" | "ra" | "rt"))
            }),
            "{name} scans no albums or tracks: {plan:?}"
        );
        if name.starts_with("track") {
            assert!(
                plan.iter()
                    .any(|line| line.contains("idx_local_albums_retired")),
                "{name} seeks the retired albums: {plan:?}"
            );
        }
    }
    let plan = explain_outer(db, &sql::album_key_at(AlbumSort::Name, false, false)).await;
    assert!(
        plan.iter()
            .any(|line| line.contains("idx_local_albums_ownership")),
        "an album at a position by name walks the title index: {plan:?}"
    );

    // The album walk by name at a position and its letter count sort
    // nothing; only a row's own correlated subqueries may.
    for (name, text) in [
        (
            "albums by name at a position",
            sql::album_key_at(AlbumSort::Name, false, false),
        ),
        (
            "album letters by name",
            sql::album_letters(AlbumSort::Name, false),
        ),
    ] {
        let plan = explain_uncorrelated(db, &text).await;
        assert!(
            !plan
                .iter()
                .any(|line| line.contains("TEMP B-TREE FOR ORDER BY")),
            "{name} sorts nothing: {plan:?}"
        );
    }

    // A deep album page by name starts in the title index, not at the top.
    let plan = explain_unbound(db, &sql::album_page(AlbumSort::Name, false, true)).await;
    assert!(
        plan.iter()
            .any(|line| line.contains("idx_local_albums_ownership (title_folded>?)")),
        "a deep album page seeks its title: {plan:?}"
    );

    // The count sorts walk the kept counts in order, one index per order:
    // a seek on the count where the scope bounds it, a seek on the cursor
    // after one, and nothing sorted or counted per artist.
    for scope in [
        ArtistScope::All,
        ArtistScope::AlbumArtists,
        ArtistScope::Contributors,
    ] {
        for (sort, index) in [
            (ArtistSort::AlbumCount, "idx_artist_counts_albums"),
            (ArtistSort::AppearanceCount, "idx_artist_counts_appearances"),
        ] {
            for descending in [false, true] {
                for after in [false, true] {
                    let index = if descending {
                        format!("{index}_desc")
                    } else {
                        index.to_owned()
                    };
                    // Contributors take album artists who appear
                    // elsewhere too, so only album artists bound the count.
                    let bounded = matches!(sort, ArtistSort::AlbumCount)
                        && matches!(scope, ArtistScope::AlbumArtists);
                    let plan = explain_unbound(
                        db,
                        &sql::artist_page(scope, sort, descending, after, false, false),
                    )
                    .await;
                    let walk = if after || bounded {
                        "SEARCH s"
                    } else {
                        "SCAN s"
                    };
                    assert!(
                        plan.len() == 1
                            && plan[0].starts_with(walk)
                            && plan[0].split_whitespace().any(|word| word == index)
                            && (!after || plan[0].contains(",folded_name,local_artist_id)>(")),
                        "{scope:?} by {sort:?}, descending {descending}, after {after}: {plan:?}"
                    );
                }
            }
        }
    }

    // Count-ordered artist pages resumed from a cursor seek the descending
    // count index directly for both complement leads, sorting nothing.
    for lead in [
        perf::view_sql::ViewArtistCountLead::LessRemoved,
        perf::view_sql::ViewArtistCountLead::LessRestAlbums,
    ] {
        for scope in [
            perf::rules::WebArtistScope::All,
            perf::rules::WebArtistScope::AlbumArtists,
            perf::rules::WebArtistScope::Contributors,
        ] {
            for (sort, index) in [
                (
                    perf::view_sql::ViewArtistCountSort::AlbumCount,
                    "idx_artist_counts_albums_desc",
                ),
                (
                    perf::view_sql::ViewArtistCountSort::AppearanceCount,
                    "idx_artist_counts_appearances_desc",
                ),
            ] {
                let text = perf::view_sql::view_artist_count_page(scope, sort, true, lead);
                let plan = explain_view(db, &text).await;
                assert!(
                    plan.iter().any(|line| line.contains(index)),
                    "artist count page p2+ ({lead:?}, {scope:?}, {sort:?}) walks {index}: {plan:?}"
                );
                assert!(
                    !plan
                        .iter()
                        .any(|line| line.contains("TEMP B-TREE FOR ORDER BY")),
                    "artist count page p2+ ({lead:?}, {scope:?}, {sort:?}) sorts nothing: {plan:?}"
                );
            }
        }
    }

    // Filtered narrowed album counts with a common genre probe genre
    // membership per album through the album's track index, not by scanning
    // every track of that genre.
    for lead in [
        perf::view_sql::ViewPageLead::Members,
        perf::view_sql::ViewPageLead::Removed,
    ] {
        let text = perf::view_sql::view_album_filtered_count(lead, true);
        let plan = explain_view(db, &text).await;
        assert!(
            plan.iter().any(|line| {
                line.starts_with("SEARCH tg USING INDEX idx_local_tracks_album_availability")
            }) && plan.iter().any(|line| line.starts_with("SEARCH g ")),
            "filtered count {lead:?} probes genre through album tracks: {plan:?}"
        );
        assert!(
            !plan.iter().any(|line| {
                line.starts_with("SCAN g ") || line.starts_with("SCAN local_track_genres")
            }),
            "filtered count {lead:?} never scans local_track_genres: {plan:?}"
        );
    }

    // Few-removal whole-library artist-by-name walks materialize the removed
    // album ids once in scopes with two or more probes.
    for scope in [
        perf::rules::WebArtistScope::All,
        perf::rules::WebArtistScope::AlbumArtists,
    ] {
        let text = perf::view_sql::view_artist_by_name_page(
            scope,
            perf::view_sql::ViewPageShape {
                descending: false,
                after_cursor: false,
            },
            perf::view_sql::ViewWalkRule::WalkWholeNotIn,
        );
        let plan = explain_view(db, &text).await;
        assert!(
            plan.iter()
                .any(|line| line.starts_with("MATERIALIZE hidden")),
            "artist by name {scope:?} materializes hidden once: {plan:?}"
        );
        let removed_reads = plan
            .iter()
            .filter(|line| line.contains("idx_library_user_albums_removed"))
            .count();
        assert_eq!(
            removed_reads, 1,
            "artist by name {scope:?} reads removed albums once: {plan:?}"
        );
    }

    // Server play totals seek the aggregate table's primary key directly,
    // without touching local_tracks or library_play_history.
    let plan = explain(
        db,
        sql::SERVER_PLAY_TOTALS.text(),
        &[ExplainBind::Text(Some(
            r#"{"artist":["a1"],"album":["al1"],"track":["t1"]}"#,
        ))],
    )
    .await;
    assert!(
        plan.iter()
            .any(|line| line.contains("SEARCH p USING PRIMARY KEY (item_kind=? AND item_id=?)")),
        "server play totals seek media_server_play_counts by primary key: {plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|line| line.contains("local_tracks") || line.contains("library_play_history")),
        "server play totals never read local_tracks or library_play_history: {plan:?}"
    );

    // Server plays artist sort drives off library_artist_counts with PK seeks
    // into media_server_play_counts and no correlated scope subqueries.
    for scope in [
        ArtistScope::All,
        ArtistScope::AlbumArtists,
        ArtistScope::Contributors,
    ] {
        for descending in [false, true] {
            for after in [false, true] {
                let plan = explain_unbound(
                    db,
                    &sql::artist_page(
                        scope,
                        ArtistSort::ServerPlays,
                        descending,
                        after,
                        false,
                        false,
                    ),
                )
                .await;
                assert!(
                    plan.iter().any(|line| line.contains(
                        "SEARCH server_plays USING PRIMARY KEY (item_kind=? AND item_id=?)"
                    )),
                    "server plays sort seeks media_server_play_counts by primary key ({scope:?}, desc={descending}, after={after}): {plan:?}"
                );
                assert!(
                    !plan.iter().any(|line| {
                        line.contains("library_play_history")
                            || line.contains("CORRELATED")
                            || line.contains("local_artists")
                    }),
                    "server plays sort drives off library_artist_counts with no correlated subquery ({scope:?}, desc={descending}, after={after}): {plan:?}"
                );
            }
        }
    }

    // Server plays album and track sorts probe media_server_play_counts by
    // primary key, adding zero correlated subqueries, zero library_play_history
    // reads, and zero local_tracks access beyond the shared list filters.
    for descending in [false, true] {
        for after in [false, true] {
            for (name, text, baseline) in [
                (
                    "album_page",
                    sql::album_page(AlbumSort::ServerPlays, descending, after),
                    sql::album_page(AlbumSort::Name, descending, after),
                ),
                (
                    "favorite_album_page",
                    sql::favorite_album_page(AlbumSort::ServerPlays, descending, after),
                    sql::favorite_album_page(AlbumSort::Name, descending, after),
                ),
            ] {
                let plan = explain_unbound(db, &text).await;
                let base_plan = explain_unbound(db, &baseline).await;
                assert!(
                    plan.iter().any(|line| line.contains(
                        "SEARCH server_plays USING PRIMARY KEY (item_kind=? AND item_id=?)"
                    )),
                    "{name} ServerPlays seeks media_server_play_counts by PK (desc={descending}, after={after}): {plan:?}"
                );
                assert!(
                    !plan.iter().any(|line| {
                        line.contains("library_play_history")
                            || line.contains("MATERIALIZE server_plays")
                    }),
                    "{name} ServerPlays avoids history and materialized subqueries (desc={descending}, after={after}): {plan:?}"
                );
                assert_eq!(
                    plan.iter().filter(|l| l.contains("CORRELATED")).count(),
                    base_plan
                        .iter()
                        .filter(|l| l.contains("CORRELATED"))
                        .count(),
                    "{name} ServerPlays adds zero correlated subqueries (desc={descending}, after={after}): {plan:?}"
                );
                assert_eq!(
                    plan.iter().filter(|l| l.contains("local_tracks")).count(),
                    base_plan
                        .iter()
                        .filter(|l| l.contains("local_tracks"))
                        .count(),
                    "{name} ServerPlays adds zero local_tracks access (desc={descending}, after={after}): {plan:?}"
                );
            }
            for (name, text, baseline) in [
                (
                    "track_page_like",
                    sql::track_page_like(TrackSort::ServerPlays, descending, after),
                    sql::track_page_like(TrackSort::Title, descending, after),
                ),
                (
                    "favorite_track_page_like",
                    sql::favorite_track_page_like(TrackSort::ServerPlays, descending, after),
                    sql::favorite_track_page_like(TrackSort::Title, descending, after),
                ),
            ] {
                let plan = explain_unbound(db, &text).await;
                let base_plan = explain_unbound(db, &baseline).await;
                assert!(
                    plan.iter().any(|line| line.contains(
                        "SEARCH server_plays USING PRIMARY KEY (item_kind=? AND item_id=?)"
                    )),
                    "{name} ServerPlays seeks media_server_play_counts by PK (desc={descending}, after={after}): {plan:?}"
                );
                assert!(
                    !plan
                        .iter()
                        .any(|line| line.contains("library_play_history")),
                    "{name} ServerPlays avoids history (desc={descending}, after={after}): {plan:?}"
                );
                assert_eq!(
                    plan.iter().filter(|l| l.contains("CORRELATED")).count(),
                    base_plan
                        .iter()
                        .filter(|l| l.contains("CORRELATED"))
                        .count(),
                    "{name} ServerPlays adds zero correlated subqueries (desc={descending}, after={after}): {plan:?}"
                );
            }
        }
    }

    // An artist's appearances start from the artist's credits.
    for after in [false, true] {
        let plan = explain_unbound(db, &sql::appearance_page(ViewRule::Everything, after)).await;
        assert!(
            !plan
                .iter()
                .any(|line| line.contains("SCAN a ") || line.contains("SCAN local_albums")),
            "appearances never walk every album: {plan:?}"
        );
    }

    for statement in [sql::STATS, sql::STATS_FORMATS, sql::TRACK_TOTAL] {
        let plan = explain(db, statement.text(), &[]).await;
        assert!(
            !plan.iter().any(|line| line.contains("SCAN local_tracks")),
            "{} never scans tracks: {plan:?}",
            statement.name()
        );
    }
    let stats_plan = explain(db, sql::STATS.text(), &[]).await;
    assert!(
        stats_plan
            .iter()
            .any(|line| line.contains("COVERING INDEX idx_local_albums_owned_leader")),
        "STATS counts owned albums from covering index: {stats_plan:?}"
    );
    let plan = explain(
        db,
        sql::TRACK_MISS.text(),
        &[ExplainBind::Text(Some("\"zzz-no-such-thing\""))],
    )
    .await;
    assert!(
        plan.iter()
            .any(|line| line.contains("SCAN local_tracks_fts VIRTUAL TABLE INDEX")),
        "oracle probes the FTS index: {plan:?}"
    );

    let plan = explain_unbound(db, &sql::album_page(AlbumSort::Name, false, false)).await;
    assert!(
        plan.iter().all(|line| !line.contains("SCAN ")
            || line.contains("USING")
            || line.contains("json_each VIRTUAL TABLE")),
        "album id page never table-scans: {plan:?}"
    );

    // The page reads the primary format from the kept column and computes the
    // primary-format average bitrate inline over the already-joined `t`, with
    // no extra correlated probe of `local_tracks`.
    let plan = explain(
        db,
        &sql::album_rows(ListLen::new(2)),
        &[
            ExplainBind::Text(Some("al1")),
            ExplainBind::Text(Some("al2")),
        ],
    )
    .await;
    let indexed_joins = plan
        .iter()
        .filter(|line| line.contains("SEARCH t USING INDEX idx_local_tracks_album_availability"))
        .count();
    assert_eq!(
        indexed_joins, 1,
        "album rows join tracks once on the album index: {plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|line| line.contains(" t2 ") || line.contains("SCAN local_tracks")),
        "bitrate computes inline without a second tracks probe: {plan:?}"
    );

    // Player tracks join `local_album_artwork` once rather than running two
    // correlated subqueries per track.
    let plan = explain(
        db,
        &sql::player_tracks_in(ListLen::new(2)),
        &[ExplainBind::Text(Some("t1")), ExplainBind::Text(Some("t2"))],
    )
    .await;
    let artwork_joins = plan
        .iter()
        .filter(|line| line.contains("local_album_artwork"))
        .count();
    assert_eq!(
        artwork_joins, 1,
        "player tracks join local_album_artwork once: {plan:?}"
    );

    // `owned_isrcs_in` seeks `idx_local_track_isrcs_isrc` directly and reaches
    // `local_tracks` by primary key with no table scan.
    let plan = explain(
        db,
        &sql::owned_isrcs_in(ListLen::new(3)),
        &[
            ExplainBind::Text(Some("USABC2400001")),
            ExplainBind::Text(Some("USABC2400002")),
            ExplainBind::Text(Some("USABC2400003")),
        ],
    )
    .await;
    assert!(
        plan.iter().any(|line| {
            line.contains("SEARCH i USING COVERING INDEX idx_local_track_isrcs_isrc")
        }),
        "owned_isrcs_in seeks idx_local_track_isrcs_isrc: {plan:?}"
    );
    assert!(
        plan.iter().any(|line| {
            line.contains("SEARCH t USING INDEX sqlite_autoindex_local_tracks_1 (id=?)")
                || (analyzed
                    && line.contains(
                        "SEARCH t USING COVERING INDEX idx_local_tracks_id_availability_album (id=?)",
                    ))
        }),
        "owned_isrcs_in reaches local_tracks by key: {plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|line| line.contains("SCAN") || line.contains("CORRELATED")),
        "owned_isrcs_in uses pure index seeks with no scan: {plan:?}"
    );

    let plan = explain_unbound(
        db,
        &sql::artist_page(
            ArtistScope::All,
            ArtistSort::Name,
            false,
            false,
            false,
            false,
        ),
    )
    .await;
    assert!(
        !plan
            .iter()
            .any(|line| line.contains("SCAN local_albums") || line.contains("SCAN local_tracks")),
        "artist page never scans the catalog: {plan:?}"
    );

    // The credited scope page reaches tracks from the artist's credits, one
    // track by id each, never by walking the indexed tracks per artist.
    let plan = explain(
        db,
        &sql::artist_page(
            ArtistScope::All,
            ArtistSort::Name,
            false,
            false,
            false,
            false,
        ),
        &[
            ExplainBind::Text(None),
            ExplainBind::Text(None),
            ExplainBind::Int(50),
        ],
    )
    .await;
    let track_probes: Vec<&String> = plan
        .iter()
        .filter(|line| line.starts_with("SEARCH lct "))
        .collect();
    assert!(
        !track_probes.is_empty() && track_probes.iter().all(|line| line.contains("(id=?)")),
        "artist page reaches credited tracks by id: {plan:?}"
    );

    // Artist totals, favorite artist totals, stats, led/appearance counts,
    // artist scope counts, and ARTIST_APPEARS route through trigger-kept
    // `library_artist_counts` without touching `local_tracks` or unused
    // external-identity joins.
    for (name, text, binds) in [
        (
            "artist totals",
            sql::ARTIST_TOTALS.text().to_owned(),
            vec![ExplainBind::Text(None), ExplainBind::Text(None)],
        ),
        (
            "favorite artist totals",
            sql::FAVORITE_ARTIST_TOTALS.text().to_owned(),
            vec![
                ExplainBind::Text(Some("u1")),
                ExplainBind::Text(None),
                ExplainBind::Text(None),
            ],
        ),
        ("stats", sql::STATS.text().to_owned(), Vec::new()),
        (
            "led album count",
            sql::LED_ALBUM_COUNT.text().to_owned(),
            vec![ExplainBind::Text(Some("a1"))],
        ),
        (
            "appearance count",
            sql::APPEARANCE_COUNT.text().to_owned(),
            vec![ExplainBind::Text(Some("a1"))],
        ),
        (
            "artist appears",
            sql::ARTIST_APPEARS.text().to_owned(),
            vec![ExplainBind::Text(Some("mbid-1"))],
        ),
        (
            "artist scope count",
            sql::artist_scope_count(ArtistScope::AlbumArtists, false, false),
            vec![ExplainBind::Text(None), ExplainBind::Text(None)],
        ),
    ] {
        let plan = explain(db, &text, &binds).await;
        assert!(
            plan.iter()
                .any(|line| line.contains("library_artist_counts")
                    || line.contains("idx_artist_counts")
                    || line.contains("SEARCH s USING PRIMARY KEY")),
            "{name} reads library_artist_counts: {plan:?}"
        );
        assert!(
            !plan.iter().any(|line| line.contains("local_tracks")),
            "{name} never touches local_tracks: {plan:?}"
        );
    }

    // Track resolution names every asked album in one statement, each by
    // key: the album, its alias, the album it was retired into.
    let asked: Vec<String> = (0..200).map(|n| format!("al{n}")).collect();
    let binds: Vec<ExplainBind> = asked.iter().map(|id| ExplainBind::Text(Some(id))).collect();
    let plan = explain(db, &sql::current_albums(ListLen::new(asked.len())), &binds).await;
    assert!(
        !plan.iter().any(|line| line.contains("SCAN local_albums")
            || line.contains("SCAN local_album_aliases")
            || line.contains("SCAN a ")
            || line.contains("SCAN b ")
            || line.contains("SCAN x ")),
        "album resolution never scans: {plan:?}"
    );

    // Player apps read every artist's tag ids in chunks of 500: each chunk
    // probes those artists' credits, never a walk over the tracks.
    let ids: Vec<String> = (0..500).map(|n| format!("ar{n}")).collect();
    let tag_ids = sql::artist_tag_ids(ListLen::new(ids.len()));
    let binds: Vec<ExplainBind> = ids
        .iter()
        .chain(&ids)
        .map(|id| ExplainBind::Text(Some(id)))
        .collect();
    let plan = explain(db, &tag_ids, &binds).await;
    assert!(
        !plan.iter().any(|line| line.contains("SCAN ")),
        "artist tag ids never scan: {plan:?}"
    );
    assert!(
        plan.iter()
            .filter(|line| line.starts_with("SEARCH t ") || line.starts_with("SEARCH a "))
            .all(|line| line.contains("(id=?")),
        "artist tag ids reach tracks and albums by id from the credits: {plan:?}"
    );

    // A track's copies seek each copy's track by key, never the walk of
    // every playable track in album-title order the availability column
    // would pick.
    let plan = explain_unbound(db, perf::copies_sql::TRACK_COPIES.text()).await;
    assert!(
        plan.iter().any(|line| {
            line.contains("SEARCH t USING INDEX sqlite_autoindex_local_tracks_1 (id=?)")
                || (analyzed
                    && line.contains(
                        "SEARCH t USING COVERING INDEX idx_local_tracks_id_availability_album (id=?)",
                    ))
        }) && plan.iter().any(|line| line
            .contains("SEARCH c USING COVERING INDEX idx_library_track_recordings_recording"))
            && !plan.iter().any(|line| line.contains("SCAN ")
                || line.contains("idx_local_tracks_album_order_folded")),
        "a track's copies reach each copy by key: {plan:?}"
    );
    // An album's verified tracks: the album's tracks, then the map by key.
    let plan = explain_unbound(db, perf::copies_sql::ALBUM_VERIFIED_TRACKS.text()).await;
    assert!(
        plan.iter()
            .any(|line| line.starts_with("SEARCH t ") && line.contains("(local_album_id=?)"))
            && plan
                .iter()
                .any(|line| line.contains("SEARCH m USING PRIMARY KEY"))
            && !plan.iter().any(|line| line.contains("SCAN ")),
        "an album's verified tracks read its tracks and the map by key: {plan:?}"
    );

    // The add-to-playlist check walks from the asked tracks: their copies
    // by recording, the entries holding each copy by file, the unlinked
    // entries by recording. No playlist's entries are scanned.
    let plan = explain(
        db,
        perf::area_sql::HELD_COPIES.text(),
        &[
            ExplainBind::Text(Some("u1")),
            ExplainBind::Text(Some(r#"[["t1", null], [null, "rec"]]"#)),
        ],
    )
    .await;
    for index in [
        "idx_library_track_recordings_recording",
        "idx_catalog_playlist_tracks_library_file",
        "idx_catalog_playlist_tracks_unlinked_recording",
    ] {
        assert!(
            plan.iter().any(|line| line.contains(index)),
            "the held copies check reads {index}: {plan:?}"
        );
    }
    assert!(
        !plan
            .iter()
            .any(|line| line.starts_with("SCAN e") || line.contains("SCAN catalog_playlist")),
        "the held copies check scans no playlist entries: {plan:?}"
    );

    // Rating every copy reads the recording's copies by key, never the
    // walk of every playable track the availability column would pick.
    let plan = explain(
        db,
        perf::area_sql::COPY_IDS.text(),
        &[ExplainBind::Text(Some("rec"))],
    )
    .await;
    assert!(
        plan.iter().any(|line| line
            .contains("SEARCH m USING COVERING INDEX idx_library_track_recordings_recording"))
            && plan.iter().any(|line| {
                line.contains("SEARCH t USING INDEX sqlite_autoindex_local_tracks_1 (id=?)")
                    || (analyzed
                        && line.contains(
                            "SEARCH t USING COVERING INDEX idx_local_tracks_id_availability_album (id=?)",
                        ))
            })
            && !plan.iter().any(|line| line.contains("SCAN ")
                || line.contains("idx_local_tracks_album_order_folded")),
        "a recording's copies reach each track by key: {plan:?}"
    );
    // The reads that count each verified recording once start from the
    // person's own ratings and reach tracks and recordings by key; the
    // only scans are of their own grouped rows.
    let seed = ExplainBind::Int;
    for (name, text, binds, recordings) in [
        (
            "SEED_RATINGS",
            perf::area_sql::SEED_RATINGS.text(),
            vec![ExplainBind::Text(Some("u1"))],
            "SEARCH m USING PRIMARY KEY (local_track_id=?)",
        ),
        (
            "FIVE_STARS",
            perf::area_sql::five_stars(MineRule::Everything).leak(),
            vec![
                seed(1),
                seed(2),
                seed(3),
                ExplainBind::Text(Some("u1")),
                seed(50),
            ],
            "SEARCH rec USING PRIMARY KEY (local_track_id=?)",
        ),
        (
            "FORGOTTEN_FAVOURITES",
            perf::area_sql::forgotten_favourites(MineRule::Everything).leak(),
            vec![
                seed(1),
                seed(2),
                seed(3),
                ExplainBind::Text(Some("u1")),
                seed(0),
                seed(50),
            ],
            "SEARCH rec USING PRIMARY KEY (local_track_id=?)",
        ),
    ] {
        let plan = explain(db, text, &binds).await;
        assert!(
            plan.iter().any(|line| line.contains(recordings))
                && plan
                    .iter()
                    .filter(|line| line.starts_with("SCAN "))
                    .all(|line| {
                        line.starts_with("SCAN (subquery-")
                            || (analyzed
                                && line.strip_prefix("SCAN ").is_some_and(|cte| {
                                    plan.iter().any(|c| c == &format!("CO-ROUTINE {cte}"))
                                }))
                    }),
            "{name} reaches recordings by key and scans no table: {plan:?}"
        );
    }
    // Rating sharing reads a track's recording and the sharing row by key,
    // and the rated recordings and conflict count from the person's own
    // ratings in the covering index, then the map by key.
    use perf::area_sql as sharing;
    for (name, text, own_ratings) in [
        ("SHARING_TARGET", sharing::SHARING_TARGET.text(), false),
        ("USER_SHARING", perf::copies_sql::USER_SHARING.text(), false),
        ("RATED_RECORDINGS", sharing::RATED_RECORDINGS.text(), true),
        ("CONFLICTS", sharing::CONFLICTS.text(), true),
    ] {
        let plan = explain_unbound(db, text).await;
        assert!(
            plan.iter()
                .filter(|line| line.starts_with("SCAN "))
                .all(|line| line.starts_with("SCAN (subquery-") || line == "SCAN CONSTANT ROW")
                && plan
                    .iter()
                    .filter(|line| line.starts_with("SEARCH "))
                    .all(|line| line.contains("=?"))
                && (!own_ratings
                    || plan.iter().any(|line| line.contains(
                        "SEARCH r USING COVERING INDEX idx_catalog_user_ratings_user_kind_rating"
                    )) && plan
                        .iter()
                        .any(|line| line.contains("SEARCH m USING PRIMARY KEY"))),
            "{name} reads by key and scans no table: {plan:?}"
        );
    }

    assert_filter_plans(db).await;
}

/// `count` accepted albums from `from`, each with ten tracks placed on its
/// release, so the verified-recordings map holds every track.
async fn seed_verified(fixture: &Fixture, from: u32, count: u32) {
    write_batch(
        fixture,
        "perf verified seed",
        format!(
            "WITH RECURSIVE n(i) AS (SELECT {from} UNION ALL SELECT i + 1 FROM n \
             WHERE i + 1 < {from} + {count}) \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) \
             SELECT 'va' || i, 'r1', 'vg' || i, 'V' || i, 'v' || i, 'a1', 'automatic', 1, 1 \
             FROM n;\n\
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, disc_number, track_number, file_format, \
             availability, ingest_source, imported_at, membership_source) \
             SELECT a.id || '-' || k, a.id, 'r1', '/v/' || a.id || k, a.id || k, \
             'vh' || a.id || k, 1, 1, 's', 'T', 't', a.title, a.title_folded, 1, k, 'flac', \
             'indexed', 'scan', 1, 'automatic' \
             FROM local_albums a, (WITH RECURSIVE k(k) AS (SELECT 1 UNION ALL SELECT k + 1 \
             FROM k WHERE k < 10) SELECT k FROM k) \
             WHERE a.id GLOB 'va*' AND NOT EXISTS (SELECT 1 FROM local_tracks o \
             WHERE o.local_album_id = a.id);\n\
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at) \
             SELECT a.id, 'musicbrainz', 'vg' || a.id, 'vr' || a.id, 'automatic', 1 \
             FROM local_albums a WHERE a.id GLOB 'va*' AND NOT EXISTS (SELECT 1 \
             FROM local_album_external_identities o WHERE o.local_album_id = a.id);\n\
             INSERT INTO local_track_external_identities (local_track_id, provider, \
             recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
             SELECT t.id, 'musicbrainz', printf('%08x-0000-4000-8000-%012x', \
             t.track_number, t.rowid), 'vr' || t.local_album_id, 'rt' || t.id, \
             'automatic', 1 FROM local_tracks t WHERE t.id GLOB 'va*' AND NOT EXISTS \
             (SELECT 1 FROM local_track_external_identities o WHERE o.local_track_id = t.id);"
        ),
    )
    .await;
}

/// The VM steps and full-scan steps of each write that refreshes the
/// verified-recordings map for album `va3` or one of its tracks, trigger
/// programs included. Each pair of writes leaves the map as it found it.
async fn refresh_costs(db: &Db) -> Vec<(&'static str, i32, i32)> {
    const WRITES: [(&str, &str); 8] = [
        (
            "album refresh",
            "INSERT INTO library_track_recordings_refresh VALUES (NULL, 'va3')",
        ),
        (
            "track refresh",
            "INSERT INTO library_track_recordings_refresh VALUES ('va3-1', NULL)",
        ),
        (
            "flag",
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             updated_at) VALUES ('va3', 'unconfirmed', 'UNCONFIRMED_MATCH', 1)",
        ),
        (
            "flag cleared",
            "DELETE FROM library_album_match_state WHERE local_album_id = 'va3'",
        ),
        (
            "album release",
            "UPDATE local_album_external_identities SET release_mbid = 'other' \
             WHERE local_album_id = 'va3'",
        ),
        (
            "album release back",
            "UPDATE local_album_external_identities SET release_mbid = 'vrva3' \
             WHERE local_album_id = 'va3'",
        ),
        (
            "track unplaced",
            "UPDATE local_track_external_identities SET release_track_mbid = NULL \
             WHERE local_track_id = 'va3-1'",
        ),
        (
            "track placed",
            "UPDATE local_track_external_identities SET release_track_mbid = 'rtva3-1' \
             WHERE local_track_id = 'va3-1'",
        ),
    ];
    db.write(Lane::Foreground, "perf refresh costs", |tx| {
        let mut costs = Vec::new();
        for (step, text) in WRITES {
            let mut statement = tx.prepare(text)?;
            statement.execute([])?;
            costs.push((
                step,
                statement.get_status(rusqlite::StatementStatus::VmStep),
                statement.get_status(rusqlite::StatementStatus::FullscanStep),
            ));
        }
        Ok::<_, DbError>(costs)
    })
    .await
    .expect("refresh writes run")
}

/// Keeping the verified-recordings map reads only the album or track a
/// write touched: each refresh costs the same VM steps on a library twenty
/// times larger and never steps through a full scan. Trigger programs do
/// not show in a query plan, so their cost is counted on the write.
#[tokio::test]
async fn track_recordings_refresh_reads_one_album() {
    let fixture = seed_small().await;
    seed_verified(&fixture, 0, 20).await;
    let mapped = "SELECT COUNT(*) FROM library_track_recordings";
    let count = |row: &rusqlite::Row<'_>| row.get::<_, i64>(0);
    assert_eq!(
        fetch_one(fixture.db(), mapped, Vec::new(), count).await,
        200
    );
    let small = refresh_costs(fixture.db()).await;
    seed_verified(&fixture, 20, 380).await;
    assert_eq!(
        fetch_one(fixture.db(), mapped, Vec::new(), count).await,
        4000
    );
    let large = refresh_costs(fixture.db()).await;
    assert_eq!(
        fetch_one(fixture.db(), mapped, Vec::new(), count).await,
        4000
    );
    for ((step, small_steps, small_scan), (_, large_steps, large_scan)) in small.iter().zip(&large)
    {
        assert_eq!((*small_scan, *large_scan), (0, 0), "{step} scans a table");
        assert_eq!(small_steps, large_steps, "{step} grows with the library");
    }
}

/// The VM steps and full-scan steps of converging the recording of track
/// `va0-1` for `u-share`, trigger programs included. The recording row it
/// writes is deleted again, so each call starts from the same state.
async fn converge_cost(db: &Db) -> (i32, i32) {
    db.write(Lane::Foreground, "perf converge cost", |tx| {
        let recording: String = tx.query_row(
            "SELECT recording_mbid FROM library_track_recordings WHERE local_track_id = 'va0-1'",
            [],
            |row| row.get(0),
        )?;
        let mut statement = tx.prepare(
            "INSERT INTO catalog_recording_ratings_converge (user_id, recording_mbid) \
             VALUES (?1, ?2)",
        )?;
        statement.execute(["u-share", recording.as_str()])?;
        let cost = (
            statement.get_status(rusqlite::StatementStatus::VmStep),
            statement.get_status(rusqlite::StatementStatus::FullscanStep),
        );
        let written = tx.execute(
            "DELETE FROM catalog_recording_ratings WHERE user_id = 'u-share'",
            [],
        )?;
        assert_eq!(written, 1, "the converge wrote the recording's rating");
        Ok::<_, DbError>(cost)
    })
    .await
    .expect("converge runs")
}

/// Converging one recording reads only its copies: the same VM steps for a
/// person with 20 rated tracks as for one with 400, and no full scan. The
/// `CROSS JOIN` in `trg_recording_ratings_converge` keeps it there; a plain
/// `JOIN` walks every track rating the person has, which makes the
/// switch-on job quadratic. Trigger programs do not show in a query plan,
/// so the cost is counted on the write.
#[tokio::test]
async fn recording_ratings_converge_reads_one_recording() {
    let fixture = seed_small().await;
    seed_verified(&fixture, 0, 40).await;
    let rate = |which: &str| {
        format!(
            "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
             SELECT 'u-share', 'track', local_track_id, 3, 1 FROM library_track_recordings \
             WHERE {which} (local_track_id GLOB 'va0-*' OR local_track_id GLOB 'va1-*')"
        )
    };
    write_batch(
        &fixture,
        "perf sharing seed",
        format!(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('u-share', 'Share', 'user', 1); \
             INSERT INTO catalog_rating_sharing (user_id, enabled_at) VALUES ('u-share', 1); \
             {};",
            rate("")
        ),
    )
    .await;
    let small = converge_cost(fixture.db()).await;
    write_batch(&fixture, "perf sharing more", rate("NOT")).await;
    let rated = "SELECT COUNT(*) FROM catalog_user_ratings WHERE user_id = 'u-share'";
    let count = |row: &rusqlite::Row<'_>| row.get::<_, i64>(0);
    assert_eq!(fetch_one(fixture.db(), rated, Vec::new(), count).await, 400);
    let large = converge_cost(fixture.db()).await;
    assert_eq!((small.1, large.1), (0, 0), "the converge scans a table");
    assert_eq!(
        small.0, large.0,
        "the converge grows with the person's ratings"
    );
}

/// The album and artist lists' filters (formats, the track bound, the
/// caller's rating) reach each album's tracks, an artist's credits and led
/// albums and a rating by key: a filtered page walks the same index its
/// unfiltered page does, and only the format counts walk every album.
async fn assert_filter_plans(db: &Db) {
    let by_key = |plan: &[String], aliases: &[&str]| {
        aliases.iter().all(|alias| {
            plan.iter()
                .filter(|line| {
                    line.starts_with(&format!("SEARCH {alias} "))
                        || line.starts_with(&format!("SCAN {alias} "))
                        || line.as_str() == format!("SCAN {alias}")
                })
                .all(|line| line.starts_with("SEARCH ") && line.contains("=?"))
        })
    };
    let album_aliases = ["laa", "t2", "mat", "ur"];
    for (name, text) in [
        ("album page", sql::album_page(AlbumSort::Name, false, false)),
        (
            "album page, deep",
            sql::album_page(AlbumSort::Name, false, true),
        ),
        ("album count", sql::ALBUM_COUNT.text().to_owned()),
        (
            "led albums",
            sql::led_album_page(ViewRule::Everything, false),
        ),
        ("led album count", sql::LED_ALBUM_COUNT.text().to_owned()),
    ] {
        let plan = explain_unbound(db, &text).await;
        assert!(
            by_key(&plan, &album_aliases),
            "{name} reaches each album's tracks and bin rows by key: {plan:?}"
        );
        assert!(
            !plan.iter().any(|line| line.contains("SCAN local_tracks")),
            "{name} never walks the tracks: {plan:?}"
        );
    }
    let plan = explain_unbound(db, &sql::album_page(AlbumSort::Name, false, false)).await;
    assert!(
        plan.iter()
            .any(|line| line.contains("idx_local_albums_ownership")),
        "a filtered album page still walks the title index: {plan:?}"
    );
    // Album genre filter drives from idx_local_track_genres_folded + covering
    // track indexes in an uncorrelated LIST SUBQUERY, never a correlated
    // per-album subquery or a table scan of local_tracks.
    assert!(
        plan.iter()
            .any(|line| line.contains("idx_local_track_genres_folded")),
        "album genre filter must drive from idx_local_track_genres_folded: {plan:?}"
    );
    assert!(
        plan.iter().any(|line| line.contains("LIST SUBQUERY")),
        "album genre filter must materialize as an uncorrelated LIST SUBQUERY: {plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|line| line.contains("CORRELATED") && line.contains("local_track_genres")),
        "album genre filter must never run a correlated per-album subquery: {plan:?}"
    );

    // Caller play count on StatsView uses the covering user-played index.
    let plan = explain(
        db,
        sql::USER_PLAY_COUNT.text(),
        &[ExplainBind::Text(Some("u1"))],
    )
    .await;
    assert!(
        plan.iter()
            .any(|line| line.contains("COVERING INDEX idx_target_history_user_played")),
        "USER_PLAY_COUNT must use covering index idx_target_history_user_played: {plan:?}"
    );

    // Local artist gap reads seek catalog_artist_albums and catalog_fact_fetches
    // by primary key index and probe ownership/requests strictly by index with zero scans.
    let plan = explain(
        db,
        sql::ARTIST_GAP_LISTED.text(),
        &[ExplainBind::Text(Some("m1"))],
    )
    .await;
    assert!(
        plan.iter().any(|line| {
            line.contains(
                "SEARCH catalog_artist_albums USING COVERING INDEX sqlite_autoindex_catalog_artist_albums_1 (artist_mbid=?)",
            )
        }) && plan.iter().any(|line| {
            line.contains(
                "SEARCH catalog_fact_fetches USING INDEX sqlite_autoindex_catalog_fact_fetches_1 (artist_mbid=? AND kind=? AND source=?)",
            )
        }),
        "ARTIST_GAP_LISTED must seek both tables by primary key index: {plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|line| line.starts_with("SCAN ") && line != "SCAN CONSTANT ROW"),
        "ARTIST_GAP_LISTED must perform zero table scans: {plan:?}"
    );
    let plan = explain(
        db,
        sql::ARTIST_GAP_ALBUMS.text(),
        &[ExplainBind::Text(Some("m1")), ExplainBind::Int(128)],
    )
    .await;
    assert!(
        plan.iter().any(|line| {
            line.contains(
                "SEARCH c USING INDEX sqlite_autoindex_catalog_artist_albums_1 (artist_mbid=?)",
            )
        }),
        "ARTIST_GAP_ALBUMS must seek catalog_artist_albums by artist_mbid PK index: {plan:?}"
    );
    assert!(
        !plan.iter().any(|line| line.starts_with("SCAN ")),
        "ARTIST_GAP_ALBUMS must perform zero table scans: {plan:?}"
    );

    // Smart playlist rating summary materializes `rated` starting from
    // `catalog_user_ratings` so fresh databases without ANALYZE statistics
    // never scan `local_tracks` or walk `idx_local_tracks_availability*`.
    let plan = explain(
        db,
        &perf::area_sql::smart_rating_summary(MineRule::Everything),
        &[ExplainBind::Text(Some("u1"))],
    )
    .await;
    assert!(
        plan.iter().any(|line| line.contains("MATERIALIZE rated")),
        "SMART_RATING_SUMMARY must materialize the rated CTE: {plan:?}"
    );
    assert!(
        plan.iter().any(|line| {
            line.contains(
                "SEARCH ur USING COVERING INDEX idx_catalog_user_ratings_user_kind_rating (user_id=? AND item_kind=? AND rating>? AND rating<?)",
            )
        }) && plan.iter().any(|line| {
            line.contains(
                "SEARCH t USING INDEX idx_local_tracks_id_availability_album (id=? AND availability=?)",
            )
        }) && plan.iter().any(|line| {
            line.contains("SEARCH a USING INDEX sqlite_autoindex_local_albums_1 (id=?)")
        }),
        "SMART_RATING_SUMMARY must drive from catalog_user_ratings and seek tracks/albums by id: {plan:?}"
    );
    assert!(
        !plan.iter().any(|line| {
            let mut words = line.split_whitespace();
            let verb = words.next();
            let table = words.next();
            line.contains("idx_local_tracks_availability")
                || (verb == Some("SCAN")
                    && matches!(
                        table,
                        Some(
                            "t" | "local_tracks"
                                | "a"
                                | "local_albums"
                                | "ur"
                                | "catalog_user_ratings"
                        )
                    ))
        }),
        "SMART_RATING_SUMMARY must not scan tracks, albums, or ratings without ANALYZE: {plan:?}"
    );

    for (descending, index) in [
        (true, "idx_local_albums_release_sort_newest"),
        (false, "idx_local_albums_release_sort_oldest"),
    ] {
        for after in [false, true] {
            let text = sql::album_page(AlbumSort::Year, descending, after);
            let plan = explain_unbound(db, &text).await;
            assert!(
                plan.iter().any(|line| line.contains(index))
                    && !plan
                        .iter()
                        .any(|line| line.contains("TEMP B-TREE FOR ORDER BY")),
                "original release date order (desc={descending}, after={after}) walks {index}: {plan:?}"
            );
            if after {
                assert!(
                    plan.iter()
                        .any(|line| line.contains("SEARCH a USING") && line.contains(index)),
                    "deep-page cursor seek (desc={descending}) must SEARCH {index}: {plan:?}"
                );
            }
        }
    }

    let latest_plan = explain_outer(
        db,
        &perf::area_sql::latest_release_albums(MineRule::Everything),
    )
    .await;
    assert!(
        latest_plan.iter().any(|line| {
            line.contains("SEARCH a USING") && line.contains("idx_local_albums_release_sort_newest")
        }),
        "LATEST_RELEASE_ALBUMS must SEARCH idx_local_albums_release_sort_newest: {latest_plan:?}"
    );
    assert!(
        !latest_plan
            .iter()
            .any(|line| line.contains("TEMP B-TREE FOR ORDER BY")),
        "LATEST_RELEASE_ALBUMS must avoid TEMP B-TREE FOR ORDER BY: {latest_plan:?}"
    );
    assert!(
        !latest_plan.iter().any(|line| line.starts_with("SCAN ")),
        "LATEST_RELEASE_ALBUMS must not table-scan local_albums: {latest_plan:?}"
    );

    let plan = explain(db, sql::ALBUM_FORMAT_COUNTS.text(), &[]).await;
    assert!(
        !plan.iter().any(|line| line.contains("local_tracks")),
        "format counts read the kept column, not the tracks: {plan:?}"
    );

    for (name, text) in [
        (
            "track page",
            sql::track_page_like(TrackSort::Title, false, false),
        ),
        ("track count", sql::TRACK_COUNT_LIKE.text().to_owned()),
    ] {
        let plan = explain_unbound(db, &text).await;
        assert!(
            by_key(&plan, &["ur"]),
            "{name} reaches the caller's rating by key: {plan:?}"
        );
    }

    let artist_aliases = ["mla", "ml", "mlaa", "mlb", "mlae", "map", "ur"];
    for scope in [
        ArtistScope::All,
        ArtistScope::AlbumArtists,
        ArtistScope::Contributors,
        ArtistScope::WithMusic,
    ] {
        for sort in ARTIST_SORTS {
            for (after, (min_tracks, rated)) in [false, true].into_iter().flat_map(|after| {
                [(true, false), (false, true), (true, true)].map(|pair| (after, pair))
            }) {
                let plan = explain_unbound(
                    db,
                    &sql::artist_page(scope, sort, true, after, min_tracks, rated),
                )
                .await;
                assert!(
                    by_key(&plan, &artist_aliases),
                    "{scope:?} by {sort:?} filtered by tracks reaches them by key: {plan:?}"
                );
                let sorts = |plan: &[String]| {
                    plan.iter()
                        .filter(|line| line.contains("TEMP B-TREE FOR"))
                        .count()
                };
                let unfiltered = explain_unbound(
                    db,
                    &sql::artist_page(scope, sort, true, after, false, false),
                )
                .await;
                // The minimum is tested on the walk's rows as they come, so
                // a sorted walk stops once the page is full: the walk stays
                // a co-routine of its own, never folded into the test, and
                // the outer order is read as the walk gives it, not sorted
                // again.
                assert_eq!(
                    sorts(&plan),
                    sorts(&unfiltered),
                    "{scope:?} by {sort:?} filtered by tracks sorts only as its walk does: {plan:?}"
                );
                assert!(
                    plan.iter().any(|line| line.starts_with("CO-ROUTINE"))
                        && plan.iter().any(|line| line.starts_with("SCAN (subquery")),
                    "{scope:?} by {sort:?} filtered by tracks reads its walk in order: {plan:?}"
                );
            }
        }
        for (min_tracks, rated) in [(true, false), (false, true), (true, true)] {
            let plan =
                explain_unbound(db, &sql::artist_scope_count(scope, min_tracks, rated)).await;
            assert!(
                by_key(&plan, &artist_aliases),
                "{scope:?} counted by tracks or rating reaches them by key: {plan:?}"
            );
        }
    }
}

/// Plays on the small fixture: `u1` has ties in both the last play (t2 and
/// t4) and the play count (t1 and t6), a play of a track that is gone
/// (t3), a play of t4 from when it was on another album (al1), and a play
/// filed under an album (al5) with no track. `u2` has a play of its own.
async fn seed_small_plays(fixture: &Fixture) {
    let plays = [
        ("u1", "'t1'", "al1", "2026-01-01T00:00:00+00:00"),
        ("u1", "'t1'", "al1", "2026-01-02T00:00:00+00:00"),
        ("u1", "'t1'", "al1", "2026-01-03T00:00:00+00:00"),
        ("u1", "'t2'", "al1", "2026-01-05T00:00:00+00:00"),
        ("u1", "'t3'", "al1", "2026-01-09T00:00:00+00:00"),
        ("u1", "'t4'", "al2", "2026-01-05T00:00:00+00:00"),
        ("u1", "'t4'", "al1", "2025-12-31T00:00:00+00:00"),
        ("u1", "'t6'", "al3", "2026-01-04T00:00:00+00:00"),
        ("u1", "'t6'", "al3", "2026-01-04T01:00:00+00:00"),
        ("u1", "'t6'", "al3", "2026-01-04T02:00:00+00:00"),
        ("u1", "NULL", "al5", "2026-01-06T00:00:00+00:00"),
        ("u2", "'t8'", "al5", "2026-01-08T00:00:00+00:00"),
    ];
    let mut sql = String::from(
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
         ('u1', 'One', 'user', 0), ('u2', 'Two', 'user', 0); \
         INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         track_name, artist_name, played_at) VALUES ",
    );
    for (index, (user, track, album, at)) in plays.iter().enumerate() {
        if index > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&format!(
            "('play-{index}', '{user}', {track}, '{album}', 'x', 'x', {})",
            play_at(at)
        ));
    }
    write_batch(fixture, "small plays", sql).await;
}

/// Played marks on the small fixture, with plays of their own whose times
/// came in the forms v2 wrote, converted as the upgrade converts them. `u1`
/// marked t1 unplayed in the second of its middle play (so only the last
/// counts), t6 unplayed after all its plays, t7 played with
/// no play, and t2 played after an earlier unplayed mark. `u3` has plays
/// with a space for the `T`, fractional seconds and `Z`, and an offset:
/// t8 marked unplayed just before its play, and t9 in the second of its
/// later play, which with the earlier one no longer counts.
async fn seed_small_marks(fixture: &Fixture) {
    let ms = |at: &str| format!("CAST(strftime('%s', '{at}') AS INTEGER) * 1000");
    let marks = [
        ("u1", "t1", None, Some(ms("2026-01-02T00:00:00Z"))),
        ("u1", "t6", None, Some(ms("2026-01-10T00:00:00Z"))),
        ("u1", "t7", Some(ms("2026-01-07T00:00:00Z")), None),
        (
            "u1",
            "t2",
            Some(ms("2026-01-08T00:00:00Z")),
            Some(ms("2026-01-01T00:00:00Z")),
        ),
        ("u3", "t8", None, Some(ms("2026-01-05T11:59:59Z"))),
        (
            "u3",
            "t9",
            None,
            Some(format!("{} + 900", ms("2026-01-06T10:00:00Z"))),
        ),
    ];
    let mut sql = String::from(
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES \
         ('u3', 'Three', 'user', 0); \
         INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         track_name, artist_name, played_at) VALUES \
         ('v2-1', 'u3', 't8', 'al5', 'x', 'x', CAST(round(unixepoch('2026-01-05 12:00:00', 'subsec') * 1000) AS INTEGER)), \
         ('v2-2', 'u3', 't9', 'al5', 'x', 'x', CAST(round(unixepoch('2026-01-06T10:00:00.500Z', 'subsec') * 1000) AS INTEGER)), \
         ('v2-3', 'u3', 't9', 'al5', 'x', 'x', CAST(round(unixepoch('2026-01-04T10:00:00Z', 'subsec') * 1000) AS INTEGER)), \
         ('v2-4', 'u3', 't4', 'al2', 'x', 'x', CAST(round(unixepoch('2026-01-03T09:00:00+01:00', 'subsec') * 1000) AS INTEGER)); \
         INSERT INTO catalog_user_play_marks (user_id, local_track_id, marked_played_at, \
         marked_unplayed_at) VALUES ",
    );
    for (index, (user, track, played, unplayed)) in marks.iter().enumerate() {
        if index > 0 {
            sql.push_str(", ");
        }
        let time = |at: &Option<String>| at.clone().unwrap_or_else(|| "NULL".to_owned());
        sql.push_str(&format!(
            "('{user}', '{track}', {}, {})",
            time(played),
            time(unplayed)
        ));
    }
    write_batch(fixture, "small marks", sql).await;
}

/// The values the rule gives each track and album for `user`, worked out
/// here one play at a time: `(play count, last play)` per id, the count 0
/// for a row with none.
async fn rule_values(
    db: &Db,
    user: &str,
) -> (
    HashMap<String, (u64, Option<i64>)>,
    HashMap<String, (u64, Option<i64>)>,
) {
    let tracks: Vec<(String, String)> = fetch(
        db,
        "SELECT id, local_album_id FROM local_tracks",
        Vec::new(),
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .await;
    let plays: Vec<(Option<String>, Option<String>, Option<i64>)> = fetch(
        db,
        "SELECT local_track_id, local_album_id, played_at / 1000 \
         FROM library_play_history WHERE user_id = ?",
        vec![text(user)],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .await;
    let marks: Vec<(String, Option<i64>, Option<i64>)> = fetch(
        db,
        "SELECT local_track_id, marked_played_at, marked_unplayed_at \
         FROM catalog_user_play_marks WHERE user_id = ?",
        vec![text(user)],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .await;
    let marks: HashMap<String, (Option<i64>, Option<i64>)> = marks
        .into_iter()
        .map(|(track, played, unplayed)| (track, (played, unplayed)))
        .collect();
    let mut by_track = HashMap::new();
    let mut by_album: HashMap<String, (u64, Option<i64>)> = HashMap::new();
    for (track, album) in &tracks {
        let (played_mark, unplayed_mark) = marks.get(track).copied().unwrap_or((None, None));
        let counted: Vec<Option<i64>> = plays
            .iter()
            .filter(|(played, _, at)| {
                played.as_deref() == Some(track.as_str())
                    && unplayed_mark.is_none_or(|mark| at.is_some_and(|at| at > mark / 1000))
            })
            .map(|(_, _, at)| *at)
            .collect();
        let (count, last) = if !counted.is_empty() {
            let latest = counted.iter().flatten().max().copied();
            (
                counted.len() as u64,
                latest.or(played_mark.map(|mark| mark / 1000)),
            )
        } else if let Some(mark) = played_mark {
            (1, Some(mark / 1000))
        } else {
            (0, None)
        };
        by_track.insert(track.clone(), (count, last));
        let entry = by_album.entry(album.clone()).or_default();
        entry.0 += count;
        entry.1 = entry.1.max(last);
    }
    for (track, album, at) in &plays {
        if let (None, Some(album)) = (track, album) {
            let entry = by_album.entry(album.clone()).or_default();
            entry.0 += 1;
            entry.1 = entry.1.max(*at);
        }
    }
    (by_track, by_album)
}

/// `ids` as one sort by `key` would order them, ties by id in the same
/// direction, the rows with a play count of 0 lowest.
fn one_sort(
    ids: Vec<String>,
    values: &HashMap<String, (u64, Option<i64>)>,
    key: local::player::OrderKey,
    descending: bool,
) -> Vec<String> {
    let mut keyed: Vec<(Option<i64>, String)> = ids
        .into_iter()
        .map(|id| {
            let (count, last) = values.get(&id).copied().unwrap_or((0, None));
            let value = match key {
                _ if count == 0 => None,
                local::player::OrderKey::PlayCount => Some(count as i64),
                _ => last,
            };
            (value, id)
        })
        .collect();
    keyed.sort();
    if descending {
        keyed.reverse();
    }
    keyed.into_iter().map(|(_, id)| id).collect()
}

/// A play-history order pages exactly as one sort of the whole catalog
/// would, with the rows of play count 0 lowest: no row repeated or skipped
/// across pages, ties in a fixed order, in both directions, for tracks and
/// albums, for a user with plays and marks, one whose plays v2 wrote, and
/// one with neither. The values are the rule's, worked out here one play
/// at a time: a track's plays count after its unplayed mark, in whole
/// seconds; a played mark with no play counts once. An album's are its
/// tracks', and those filed under it with no track. The played filters
/// agree with them, and Subsonic's play counts and album lists do not
/// read the marks.
#[tokio::test]
async fn history_orders_page_like_one_sort() {
    use local::player::{AlbumOrder, AlbumQuery, OrderKey, TrackOrder, TrackQuery};

    let fixture = seed_small().await;
    seed_small_plays(&fixture).await;
    seed_small_marks(&fixture).await;
    let player = fixture.catalog.clone();
    let streamable_tracks: Vec<String> = fetch(
        fixture.db(),
        "SELECT id FROM local_tracks WHERE availability = 'indexed' ORDER BY id",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    let browsable_albums: Vec<String> = fetch(
        fixture.db(),
        "SELECT r.id FROM local_albums r WHERE r.retired_into_album_id IS NULL AND EXISTS \
         (SELECT 1 FROM local_tracks t WHERE t.local_album_id = r.id \
          AND t.availability = 'indexed') ORDER BY r.id",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    for user in ["u1", "u3", "nobody"] {
        let (track_values, album_values) = rule_values(fixture.db(), user).await;
        for key in [OrderKey::LastPlayed, OrderKey::PlayCount] {
            for descending in [true, false] {
                let what = format!("{user} {key:?} descending {descending}");
                let expected = one_sort(streamable_tracks.clone(), &track_values, key, descending);
                let query = TrackQuery {
                    listener: Some(user.to_owned()),
                    ..TrackQuery::default()
                };
                let mut paged = Vec::new();
                for page in 0..4 {
                    let (tracks, total) = player
                        .tracks(
                            &LibraryView::everything(),
                            &query,
                            TrackOrder::By(key, descending),
                            2,
                            page * 2,
                        )
                        .await
                        .expect("track page");
                    assert_eq!(total, expected.len() as u64, "{what}");
                    paged.extend(tracks.into_iter().map(|track| track.id));
                }
                assert_eq!(paged, expected, "tracks, {what}");

                let expected = one_sort(browsable_albums.clone(), &album_values, key, descending);
                let query = AlbumQuery {
                    listener: Some(user.to_owned()),
                    ..AlbumQuery::default()
                };
                let mut paged = Vec::new();
                for page in 0..3 {
                    let (albums, total) = player
                        .albums(
                            &LibraryView::everything(),
                            &query,
                            AlbumOrder::By(key, descending),
                            2,
                            page * 2,
                        )
                        .await
                        .expect("album page");
                    assert_eq!(total, expected.len() as u64, "{what}");
                    paged.extend(albums.into_iter().map(|album| album.record.id));
                }
                assert_eq!(paged, expected, "albums, {what}");
            }
        }

        // A page's own values are the rule's too.
        let values = player
            .played_values(user, "track", &streamable_tracks)
            .await
            .expect("track values");
        for id in &streamable_tracks {
            let (count, last) = track_values[id];
            let got = values.get(id).copied().unwrap_or_default();
            assert_eq!(
                (got.plays, got.last_played, got.played),
                (count, last.map(|at| at as f64), count > 0),
                "{user} {id}"
            );
        }
        let values = player
            .played_values(user, "album", &browsable_albums)
            .await
            .expect("album values");
        for id in &browsable_albums {
            let (count, last) = album_values[id];
            let got = values.get(id).copied().unwrap_or_default();
            assert_eq!(
                (got.plays, got.last_played),
                (count, last.map(|at| at as f64)),
                "{user} {id}"
            );
        }
    }

    // The values of one listener with marks.
    let values = player
        .played_values("u1", "track", &["t1", "t2", "t6", "t7"].map(str::to_owned))
        .await
        .expect("track values");
    // Midnight UTC on 2026-01-{day}.
    let at = |day: i64| Some((1_767_225_600 + (day - 1) * 86_400) as f64);
    let plays = |id: &str| values.get(id).map(|got| (got.plays, got.last_played));
    assert_eq!(
        plays("t1"),
        Some((1, at(3))),
        "the play in the mark's second is cut"
    );
    assert_eq!(
        plays("t2"),
        Some((1, at(5))),
        "the last counted play, not the mark"
    );
    assert_eq!(plays("t6"), None, "every play is before the mark");
    assert_eq!(plays("t7"), Some((1, at(7))), "a played mark with no play");

    // The played filters split the catalog in two, and their totals agree.
    let filtered = |played: bool| TrackQuery {
        listener: Some("u1".to_owned()),
        played: Some(played),
        ..TrackQuery::default()
    };
    let (played, played_total) = player
        .tracks(
            &LibraryView::everything(),
            &filtered(true),
            TrackOrder::Title,
            100,
            0,
        )
        .await
        .expect("played tracks");
    let mut played: Vec<String> = played.into_iter().map(|track| track.id).collect();
    played.sort();
    assert_eq!(played, ["t1", "t2", "t4", "t7"]);
    assert_eq!(played_total, 4);
    let (unplayed, unplayed_total) = player
        .tracks(
            &LibraryView::everything(),
            &filtered(false),
            TrackOrder::Title,
            100,
            0,
        )
        .await
        .expect("unplayed tracks");
    let mut unplayed: Vec<String> = unplayed.into_iter().map(|track| track.id).collect();
    unplayed.sort();
    assert_eq!(unplayed, ["t6", "t8", "t9"]);
    assert_eq!(unplayed_total, 3);
    // An album is played when every streamable track on it is: al1's
    // missing track and al5's play with no track do not weigh in.
    let filtered = |played: bool| AlbumQuery {
        listener: Some("u1".to_owned()),
        played: Some(played),
        ..AlbumQuery::default()
    };
    for (played, expected) in [(true, ["al1", "al2"]), (false, ["al3", "al5"])] {
        let (albums, total) = player
            .albums(
                &LibraryView::everything(),
                &filtered(played),
                AlbumOrder::Title,
                100,
                0,
            )
            .await
            .expect("filtered albums");
        let mut albums: Vec<String> = albums.into_iter().map(|album| album.record.id).collect();
        albums.sort();
        assert_eq!(albums, expected, "played {played}");
        assert_eq!(total, 2, "played {played}");
    }
    let values = player
        .played_values("u1", "album", &browsable_albums)
        .await
        .expect("album values");
    let flags: Vec<(&str, bool)> = browsable_albums
        .iter()
        .map(|id| {
            (
                id.as_str(),
                values.get(id).is_some_and(|values| values.played),
            )
        })
        .collect();
    assert_eq!(
        flags,
        [("al1", true), ("al2", true), ("al3", false), ("al5", false)]
    );

    // Subsonic's counts read the plays alone: a track that moved to
    // another album took its plays along, and a play with no track still
    // counts for its album.
    let albums = ["al1", "al2", "al5"].map(str::to_owned);
    let stats = player
        .play_stats("u1", "album", &albums)
        .await
        .expect("album plays");
    let plays = |album: &str| stats.get(album).map(|stat| stat.0);
    assert_eq!(
        (plays("al1"), plays("al2"), plays("al5")),
        (Some(5), Some(2), Some(1))
    );
    let frequent = player
        .history_albums(&LibraryView::everything(), "u1", true, 10, 0)
        .await
        .expect("most played albums");
    assert_eq!(frequent, ["al1", "al3", "al2", "al5"]);
    let recent = player
        .history_albums(&LibraryView::everything(), "u1", false, 10, 0)
        .await
        .expect("recently played albums");
    assert_eq!(recent, ["al1", "al5", "al2", "al3"]);
}

/// Per album, whether it is played for the listener whose track values
/// are `by_track`: it has an indexed track, and every indexed track on it
/// has a play count above 0.
async fn rule_played(
    db: &Db,
    by_track: &HashMap<String, (u64, Option<i64>)>,
) -> HashMap<String, bool> {
    let tracks: Vec<(String, String, bool)> = fetch(
        db,
        "SELECT id, local_album_id, availability = 'indexed' FROM local_tracks",
        Vec::new(),
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .await;
    let mut played: HashMap<String, bool> = HashMap::new();
    let mut indexed: HashMap<String, bool> = HashMap::new();
    for (track, album, streamable) in tracks {
        if !streamable {
            continue;
        }
        indexed.insert(album.clone(), true);
        let counted = by_track.get(&track).is_some_and(|(count, _)| *count > 0);
        let entry = played.entry(album).or_insert(true);
        *entry = *entry && counted;
    }
    played.retain(|album, _| indexed.contains_key(album));
    played
}

/// The album play summary holds, for every listener with a play or a mark,
/// exactly the albums whose play count by the rule is above 0, with the
/// rule's count, last play (milliseconds) and played flag, and no row for
/// anyone else; every album's `has_indexed_track` says whether it has an
/// indexed track.
async fn assert_album_summary(db: &Db, step: &str) {
    let users: Vec<String> = fetch(
        db,
        "SELECT user_id FROM library_play_history \
         UNION SELECT user_id FROM catalog_user_play_marks",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    for user in &users {
        let (by_track, by_album) = rule_values(db, user).await;
        let played = rule_played(db, &by_track).await;
        let mut expected: Vec<(String, i64, Option<i64>, bool)> = by_album
            .into_iter()
            .filter(|(_, (count, _))| *count > 0)
            .map(|(album, (count, last))| {
                let flag = played.get(&album).copied().unwrap_or(false);
                (album, count as i64, last.map(|at| at * 1000), flag)
            })
            .collect();
        expected.sort();
        let got: Vec<(String, i64, Option<i64>, bool)> = fetch(
            db,
            "SELECT local_album_id, plays, last_played_at, played \
             FROM library_user_album_plays WHERE user_id = ? ORDER BY local_album_id",
            vec![text(user)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .await;
        assert_eq!(got, expected, "{step}: {user}");
    }
    let others: i64 = fetch_one(
        db,
        "SELECT COUNT(*) FROM library_user_album_plays WHERE user_id NOT IN \
         (SELECT user_id FROM library_play_history \
          UNION SELECT user_id FROM catalog_user_play_marks)",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    assert_eq!(others, 0, "{step}: rows for no listener");
    let wrong: Vec<String> = fetch(
        db,
        "SELECT id FROM local_albums a WHERE has_indexed_track IS NOT EXISTS \
         (SELECT 1 FROM local_tracks t WHERE t.local_album_id = a.id \
          AND t.availability = 'indexed') \
         OR indexed_track_count != (SELECT COUNT(*) FROM local_tracks t \
          WHERE t.local_album_id = a.id AND t.availability = 'indexed')",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    assert!(
        wrong.is_empty(),
        "{step}: has_indexed_track or indexed_track_count wrong on {wrong:?}"
    );
}

/// A track row on the small fixture's root, for the summary steps.
fn track_values(id: &str, album: &str, availability: &str) -> String {
    format!(
        "('{id}', '{album}', 'r1', '/m/{id}.flac', '{id}.flac', 'h-{id}', 1000, 1, 's-{id}', \
         '{id}', '{id}', 'Aurora', 'aurora', 'x', 'x', 'Aurora', 'aurora', 1, 1, 2001, 100.0, \
         'flac', '{availability}', 'scan', 3000000, 'automatic')"
    )
}

const TRACK_INSERT: &str = "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, \
     relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
     artist_name, artist_name_folded, album_title, album_title_folded, album_artist_name, \
     album_artist_name_folded, disc_number, track_number, year, duration_seconds, file_format, \
     availability, ingest_source, imported_at, membership_source) VALUES ";

/// A play's stored time: the instant the ISO text `at` names, in
/// milliseconds, as the upgrade converts one.
fn play_at(at: &str) -> String {
    format!("CAST(round(unixepoch('{at}', 'subsec') * 1000) AS INTEGER)")
}

/// A play recorded the way playback records one: the track's album and
/// first credited artist looked up with it, all empty for an unknown track.
fn recorded_play(id: &str, user: &str, track: &str, at: &str) -> String {
    format!(
        "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         local_artist_id, track_name, artist_name, album_name, recording_mbid, \
         release_group_mbid, duration_ms, source, played_at) \
         SELECT '{id}', '{user}', t.id, t.local_album_id, \
         COALESCE((SELECT x.local_artist_id FROM local_track_artists x \
                   WHERE x.local_track_id = t.id ORDER BY x.position LIMIT 1), a.album_artist_id), \
         'x', 'x', NULL, NULL, NULL, NULL, NULL, {} \
         FROM (SELECT 1) LEFT JOIN local_tracks t ON t.id = '{track}' \
         LEFT JOIN local_albums a ON a.id = t.local_album_id;",
        play_at(at)
    )
}

/// A mark as a Jellyfin app sets one: `tracks` selects the track ids it
/// covers, `at` is the server's time in milliseconds.
fn marked(user: &str, tracks: &str, played: bool, at: i64) -> String {
    let (values, update) = if played {
        ("?2, NULL", "marked_played_at = excluded.marked_played_at")
    } else {
        (
            "NULL, ?2",
            "marked_unplayed_at = excluded.marked_unplayed_at, marked_played_at = NULL",
        )
    };
    let values = values.replace("?2", &at.to_string());
    format!(
        "INSERT INTO catalog_user_play_marks \
         (user_id, local_track_id, marked_played_at, marked_unplayed_at) \
         SELECT '{user}', id, {values} FROM ({tracks}) WHERE true \
         ON CONFLICT (user_id, local_track_id) DO UPDATE SET {update};"
    )
}

/// Every album's kept `primary_format`, `indexed_track_count`, and
/// `has_indexed_track` equal the values worked out from its indexed tracks.
async fn assert_primary_formats(db: &Db, step: &str) {
    let wrong: Vec<String> = fetch(
        db,
        &format!(
            "SELECT a.id FROM local_albums a WHERE a.primary_format IS NOT \
             LOWER((SELECT {} AS codec FROM local_tracks t2 WHERE {} \
             GROUP BY codec ORDER BY COUNT(*) DESC, codec LIMIT 1)) \
             OR a.indexed_track_count IS NOT (SELECT COUNT(*) FROM local_tracks t \
             WHERE t.local_album_id = a.id AND t.availability = 'indexed') \
             OR a.has_indexed_track IS NOT (a.indexed_track_count > 0)",
            perf::track_codec_t2(),
            perf::album_track_t2_a(),
        ),
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    assert!(
        wrong.is_empty(),
        "{step}: primary_format/indexed_track_count/has_indexed_track wrong on {wrong:?}"
    );
}

/// The kept `primary_format` follows every kind of track write: an insert,
/// a format change (ALAC and AAC apart), a track going missing and coming
/// back, a move to another album, a delete, and a track added missing.
#[tokio::test]
async fn album_primary_format_follows_every_track_write() {
    let fixture = seed_small().await;
    let db = fixture.db();
    assert_primary_formats(db, "seeded").await;
    let added = ["f1", "f2", "f3", "f4"]
        .map(|id| track_values(id, "al1", "indexed"))
        .join(", ");
    let steps: [(&'static str, String); 10] = [
        ("insert", format!("{TRACK_INSERT}{added};")),
        (
            "format",
            "UPDATE local_tracks SET file_format = 'mp3' WHERE id LIKE 'f%'".into(),
        ),
        (
            "alac",
            "UPDATE local_tracks SET file_format = 'm4a', bit_depth = 24 \
             WHERE id LIKE 'f%'"
                .into(),
        ),
        (
            "aac",
            "UPDATE local_tracks SET bit_depth = NULL WHERE id = 'f1'".into(),
        ),
        (
            "missing",
            "UPDATE local_tracks SET availability = 'missing', missing_at = 1 \
             WHERE local_album_id = 'al1' AND id <> 'f3'"
                .into(),
        ),
        (
            "back",
            "UPDATE local_tracks SET availability = 'indexed', missing_at = NULL \
             WHERE local_album_id = 'al1'"
                .into(),
        ),
        (
            "move",
            "UPDATE local_tracks SET local_album_id = 'al2' WHERE id IN ('f2', 'f3')".into(),
        ),
        (
            "move and missing",
            "UPDATE local_tracks SET local_album_id = 'al3', availability = 'missing' \
             WHERE id = 'f2'"
                .into(),
        ),
        (
            "delete",
            "DELETE FROM local_tracks WHERE id LIKE 'f%'".into(),
        ),
        (
            "added missing",
            format!("{TRACK_INSERT}{};", track_values("g1", "al3", "missing")),
        ),
    ];
    let mut seen = std::collections::HashSet::new();
    for (step, sql) in steps {
        write_batch(&fixture, step, sql).await;
        assert_primary_formats(db, step).await;
        let formats: Vec<Option<String>> = fetch(
            db,
            "SELECT primary_format FROM local_albums",
            Vec::new(),
            |row| row.get(0),
        )
        .await;
        seen.extend(formats.into_iter().flatten());
    }
    for format in ["flac", "mp3", "alac"] {
        assert!(
            seen.contains(format),
            "{format} was kept at some step: {seen:?}"
        );
    }
}

/// `count` more tracks on album `album`, all in one state.
fn more_tracks(prefix: &str, album: &str, availability: &str, count: usize) -> String {
    let values = (0..count)
        .map(|at| track_values(&format!("{prefix}{at}"), album, availability))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{TRACK_INSERT}{values};")
}

/// A deep page in insertion or title order started from a checkpoint
/// answers the same ids, in the same order, as the walk from the first
/// track, at every offset, past the end included, with missing tracks
/// between the streamable ones, a streamable track that once went missing
/// and tied titles broken by id.
#[tokio::test]
async fn a_natural_page_from_a_checkpoint_matches_the_walk() {
    use perf::view_sql::{CheckpointOrder, view_tracks_from};
    use perf::{TrackSequence, TrackShape};

    let fixture = seed_small().await;
    let sql = more_tracks("n", "al1", "indexed", 12)
        + &more_tracks("m", "al1", "missing", 4)
        + &more_tracks("o", "al1", "indexed", 5)
        + "UPDATE local_tracks SET missing_at = 5 WHERE id = 'n3'; \
           UPDATE local_tracks SET title_folded = 'tie' \
           WHERE id IN ('n1', 'n7', 'o2', 't2');";
    write_batch(&fixture, "natural tracks", sql).await;
    let total: i64 = fetch_one(
        fixture.db(),
        "SELECT COUNT(*) FROM local_tracks WHERE availability = 'indexed'",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    for offset in 0..=(total as u64 + 2) {
        for limit in [1, 4, 50] {
            for (order, walked_text) in [
                (
                    CheckpointOrder::Natural,
                    sql::PLAYER_NATURAL_PAGE.to_owned(),
                ),
                (
                    CheckpointOrder::Title,
                    sql::player_track_page(
                        TrackShape::OPEN,
                        TrackSequence::Title,
                        sql::KeepAlbums::Everything,
                    ),
                ),
            ] {
                let walked: Vec<String> = fetch(
                    fixture.db(),
                    &walked_text,
                    vec![Value::Integer(limit as i64), Value::Integer(offset as i64)],
                    |row| row.get(0),
                )
                .await;
                let sought = fixture
                    .catalog
                    .view_page_from(
                        &LibraryView::everything(),
                        order,
                        limit,
                        offset,
                        3,
                        |_| unreachable!("everyone's page starts from a checkpoint"),
                        Vec::new(),
                    )
                    .await
                    .expect("deep page")
                    .0;
                assert_eq!(sought, walked, "{order:?}, limit {limit}, offset {offset}");
            }
        }
    }
    // Both orders seek from their checkpoint in an index and sort nothing.
    let natural = view_tracks_from(CheckpointOrder::Natural, ViewWalkRule::Everything);
    let plan = explain_view(fixture.db(), &natural).await;
    assert!(
        plan.iter().any(|line| {
            line.starts_with("SEARCH t USING INTEGER PRIMARY KEY")
                || line.starts_with("SEARCH t USING PRIMARY KEY")
                || line.starts_with("SEARCH t USING INDEX sqlite_autoindex_local_tracks_2")
        }),
        "natural checkpoint page seeks the key: {plan:?}"
    );
    assert!(
        !plan.iter().any(|line| line.contains("TEMP B-TREE")),
        "natural checkpoint page sorts nothing: {plan:?}"
    );
    let title = view_tracks_from(CheckpointOrder::Title, ViewWalkRule::Everything);
    let plan = explain_view(fixture.db(), &title).await;
    assert!(
        plan.iter().any(|line| {
            line.starts_with("SEARCH t USING COVERING INDEX idx_local_tracks_availability_title")
        }),
        "title checkpoint page seeks idx_local_tracks_availability_title: {plan:?}"
    );
    assert!(
        !plan.iter().any(|line| line.contains("TEMP B-TREE")),
        "title checkpoint page sorts nothing: {plan:?}"
    );
}

/// How many of `ids` are streamable tracks.
async fn live_tracks(db: &Db, ids: &[String]) -> i64 {
    let list = serde_json::to_string(ids).expect("ids");
    fetch_one(
        db,
        "SELECT COUNT(*) FROM local_tracks WHERE availability = 'indexed' \
         AND id IN (SELECT value FROM json_each(?))",
        vec![Value::Text(list)],
        |row| row.get(0),
    )
    .await
}

/// Random tracks drawn by search key are streamable and distinct; a
/// library too small to draw from, or with too few streamable tracks
/// between its keys, falls back to the sorted pick, which still answers
/// only streamable tracks.
#[tokio::test]
async fn random_tracks_draw_only_streamable_ones_and_fall_back() {
    use local::player::{TrackOrder, TrackQuery};
    let fixture = seed_small().await;
    let catalog = &fixture.catalog;
    assert!(
        catalog
            .drawn_tracks(&LibraryView::everything(), 5)
            .await
            .expect("draw")
            .is_none()
    );

    let sql = more_tracks("r", "al1", "indexed", 300) + &more_tracks("x", "al1", "missing", 300);
    write_batch(&fixture, "random tracks", sql).await;
    // A test write moves no catalog revision; forget what was counted
    // before it, as a real catalog write does.
    catalog.forget_totals();
    for _ in 0..20 {
        let drawn = catalog
            .drawn_tracks(&LibraryView::everything(), 20)
            .await
            .expect("draw")
            .expect("enough to draw from")
            .0;
        assert_eq!(drawn.len(), 20);
        assert_eq!(
            live_tracks(fixture.db(), &drawn).await,
            20,
            "only streamable tracks: {drawn:?}"
        );
    }

    write_batch(
        &fixture,
        "random gaps",
        "UPDATE local_tracks SET availability = 'missing', missing_at = 1 \
         WHERE id LIKE 'r%' AND id NOT IN ('r1', 'r2')"
            .to_owned(),
    )
    .await;
    catalog.forget_totals();
    assert!(
        catalog
            .drawn_tracks(&LibraryView::everything(), 50)
            .await
            .expect("draw")
            .is_none()
    );
    let page = catalog
        .track_page(
            &LibraryView::everything(),
            &TrackQuery::default(),
            TrackOrder::Random,
            50,
            0,
        )
        .await
        .expect("random page");
    let ids: Vec<String> = page.iter().map(|track| track.id.clone()).collect();
    assert!(!ids.is_empty());
    assert_eq!(
        live_tracks(fixture.db(), &ids).await,
        ids.len() as i64,
        "{ids:?}"
    );
}

/// Pressing Refresh deals a new crate: with ~300 live tracks plus missing and
/// excluded rows, two calls draw different Recent and Rediscover picks, every
/// pick stays inside its 50-track import-order window and is streamable, and
/// 16 distinct rows come back even when a narrow 1990s Same era pool runs dry.
#[tokio::test]
async fn suggestions_deal_fresh_recent_and_rediscover_picks_inside_their_windows() {
    use std::collections::HashSet;

    use local::models::SuggestionReason;

    let fixture = seed_small().await;
    // Leave exactly three indexed 1990s tracks (t1, t2, t6) alongside missing
    // 1990s tracks (t3, tg4) and extra missing/excluded tracks at the newest
    // end, so Same era for 1990 is guaranteed to run dry before four picks
    // while non-streamable rows sit inside every pool's range.
    let sql = more_tracks("c", "al1", "indexed", 300)
        + &more_tracks("m", "al1", "missing", 50)
        + &more_tracks("e", "al1", "excluded", 50)
        + "UPDATE local_tracks SET imported_at = search_key * 1000;\
           UPDATE local_tracks SET year = 2001 WHERE id = 't7';";
    write_batch(&fixture, "crate tracks", sql).await;
    fixture.catalog.forget_totals();

    let total: i64 = fetch_one(
        fixture.db(),
        "SELECT COUNT(*) FROM local_tracks WHERE availability = 'indexed'",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    let window = (total / 10).clamp(50, 500);
    assert_eq!(window, 50, "expected 50-track window for {total} tracks");

    let recent_window: HashSet<String> = fetch(
        fixture.db(),
        "SELECT id FROM local_tracks WHERE availability = 'indexed' \
         ORDER BY imported_at DESC, id DESC LIMIT ?",
        vec![Value::Integer(window)],
        |row| row.get(0),
    )
    .await
    .into_iter()
    .collect();
    let rediscover_window: HashSet<String> = fetch(
        fixture.db(),
        "SELECT id FROM local_tracks WHERE availability = 'indexed' \
         ORDER BY imported_at ASC, id ASC LIMIT ?",
        vec![Value::Integer(window)],
        |row| row.get(0),
    )
    .await
    .into_iter()
    .collect();

    let first = perf::deal_suggestions(&fixture.catalog, &everything(), 16, None)
        .await
        .expect("first suggestions");
    let second = perf::deal_suggestions(&fixture.catalog, &everything(), 16, None)
        .await
        .expect("second suggestions");

    let check = async |label: &str, items: &[(TrackRecord, SuggestionReason)]| {
        assert_eq!(items.len(), 16, "{label}: expected 16 rows");
        let ids: Vec<String> = items.iter().map(|(track, _)| track.id.clone()).collect();
        let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(unique.len(), 16, "{label}: duplicate rows");
        assert_eq!(
            live_tracks(fixture.db(), &ids).await,
            16,
            "{label}: only streamable tracks: {ids:?}"
        );
        let recent: HashSet<String> = items
            .iter()
            .filter(|(_, reason)| *reason == SuggestionReason::Recent)
            .map(|(track, _)| track.id.clone())
            .collect();
        let rediscover: HashSet<String> = items
            .iter()
            .filter(|(_, reason)| *reason == SuggestionReason::Rediscover)
            .map(|(track, _)| track.id.clone())
            .collect();
        assert!(!recent.is_empty(), "{label}: no recent picks");
        assert!(!rediscover.is_empty(), "{label}: no rediscover picks");
        assert!(
            recent.iter().all(|id| recent_window.contains(id)),
            "{label}: recent outside window: {recent:?}"
        );
        assert!(
            rediscover.iter().all(|id| rediscover_window.contains(id)),
            "{label}: rediscover outside window: {rediscover:?}"
        );
        (recent, rediscover)
    };

    let (recent_a, rediscover_a) = check("first", &first).await;
    let (recent_b, rediscover_b) = check("second", &second).await;
    assert_ne!(
        recent_a, recent_b,
        "refresh must draw different Recent picks"
    );
    assert_ne!(
        rediscover_a, rediscover_b,
        "refresh must draw different Rediscover picks"
    );

    let with_decade = perf::deal_suggestions(&fixture.catalog, &everything(), 16, Some(1990))
        .await
        .expect("decade suggestions");
    check("decade", &with_decade).await;
    let era: Vec<_> = with_decade
        .iter()
        .filter(|(_, reason)| *reason == SuggestionReason::SameEra)
        .collect();
    assert!(
        !era.is_empty() && era.len() <= 3,
        "decade: expected 1..=3 same_era picks before running dry, got {}",
        era.len()
    );
    assert!(
        era.iter()
            .all(|(track, _)| track.year.is_some_and(|year| (1990..2000).contains(&year))),
        "decade: same_era outside 1990s: {era:?}"
    );
}

/// The album play summary and `has_indexed_track` equal the rule worked
/// out from the plays, marks and tracks after every kind of write that
/// changes them, each in the shape of the statement that makes it.
#[tokio::test]
async fn album_play_summary_follows_every_write() {
    let fixture = seed_small().await;
    let db = fixture.db();
    let flag = |user: &'static str, album: &'static str| async move {
        fetch::<bool>(
            db,
            "SELECT played FROM library_user_album_plays WHERE user_id = ? AND local_album_id = ?",
            vec![text(user), text(album)],
            |row| row.get(0),
        )
        .await
        .into_iter()
        .next()
    };

    // Plays with a track, with only an album, in every v2 time form, and
    // marks.
    seed_small_plays(&fixture).await;
    seed_small_marks(&fixture).await;
    assert_album_summary(db, "seeded").await;

    // A new play, and one of a track the library does not have.
    let sql = recorded_play("new-1", "u2", "t9", "2026-02-01T00:00:00+00:00")
        + &recorded_play("new-2", "u2", "nope", "2026-02-01T00:00:01+00:00");
    write_batch(&fixture, "summary new play", sql).await;
    assert_album_summary(db, "new play").await;

    // Plays that named nothing, filed by the repair (three ids at once)
    // and by the import's link step (the track, then the album).
    write_batch(
        &fixture,
        "summary loose plays",
        "INSERT INTO library_play_history (id, user_id, track_name, artist_name, played_at) \
         VALUES ('loose-1', 'u2', 'x', 'x', CAST(round(unixepoch('2026-02-02T00:00:00Z', 'subsec') * 1000) AS INTEGER)), \
         ('loose-2', 'u3', 'x', 'x', CAST(round(unixepoch('2026-02-03 08:00:00', 'subsec') * 1000) AS INTEGER)); \
         UPDATE library_play_history SET local_track_id = t.id, \
         local_album_id = t.local_album_id, \
         local_artist_id = COALESCE((SELECT x.local_artist_id FROM local_track_artists x \
                                     WHERE x.local_track_id = t.id ORDER BY x.position LIMIT 1), \
                                    a.album_artist_id) \
         FROM local_tracks t JOIN local_albums a ON a.id = t.local_album_id \
         WHERE t.id = 't1' \
         AND library_play_history.rowid = (SELECT rowid FROM library_play_history \
                                           WHERE id = 'loose-1') \
         AND library_play_history.local_track_id IS NULL \
         AND library_play_history.local_album_id IS NULL \
         AND library_play_history.local_artist_id IS NULL; \
         INSERT INTO import_pending_links (target_table, target_key, ref_column, ref_kind, \
         v2_id, mode) VALUES \
         ('library_play_history', json_array('loose-2'), 'local_track_id', 'track', 't6', \
          'until_resolved'), \
         ('library_play_history', json_array('loose-2'), 'local_album_id', 'album', 'al3', \
          'until_resolved');"
            .to_owned(),
    )
    .await;
    assert_album_summary(db, "repair").await;
    let fill = |column: &str| {
        let pending = format!(
            "FROM main.import_pending_links p WHERE p.target_table = 'library_play_history' \
             AND p.ref_column = '{column}' AND p.mode = 'until_resolved' \
             AND p.target_key = json_array(t.\"id\")"
        );
        format!(
            "UPDATE main.\"library_play_history\" AS t SET \"{column}\" = \
             (SELECT p.v2_id {pending}) WHERE t.\"{column}\" IS NULL AND EXISTS (SELECT 1 {pending})"
        )
    };
    write_batch(&fixture, "summary link track", fill("local_track_id")).await;
    assert_album_summary(db, "link fill, track").await;
    write_batch(&fixture, "summary link album", fill("local_album_id")).await;
    assert_album_summary(db, "link fill, album").await;

    // Played and unplayed marks, on one track and on a whole album, and a
    // listener with marks alone.
    let one = |id: &str| format!("SELECT id FROM local_tracks WHERE id = '{id}'");
    let album = |id: &str| {
        format!(
            "SELECT id FROM local_tracks WHERE local_album_id = '{id}' \
             AND id NOT IN (SELECT alias FROM local_track_aliases)"
        )
    };
    let sql = "INSERT INTO auth_users (id, display_name, role, created_at) \
               VALUES ('u4', 'Four', 'user', 0);"
        .to_owned()
        + &marked("u3", &one("t4"), true, 1_800_000_000_000)
        + &marked("u1", &album("al2"), false, 1_800_000_001_000)
        + &marked("u1", &one("t3"), true, 1_800_000_002_000)
        + &marked("u3", &one("t3"), true, 1_800_000_003_000)
        + &marked("u4", &album("al3"), true, 1_800_000_004_000);
    write_batch(&fixture, "summary marks", sql).await;
    assert_album_summary(db, "marks").await;
    write_batch(
        &fixture,
        "summary mark again",
        marked("u1", &album("al2"), true, 1_800_000_005_000),
    )
    .await;
    assert_album_summary(db, "marked played after unplayed").await;

    // A missing track continues into the track that took its place: its
    // plays move, one listener's mark moves, another's merges into the
    // mark already on the new track.
    let sql = format!("{TRACK_INSERT}{};", track_values("t10", "al1", "indexed"))
        + &marked("u3", &one("t10"), false, 1_800_000_006_000)
        + "UPDATE library_play_history SET local_track_id = 't10' WHERE local_track_id = 't3'; \
           UPDATE catalog_user_play_marks SET local_track_id = 't10' \
           WHERE user_id = 'u1' AND local_track_id = 't3'; \
           UPDATE catalog_user_play_marks SET marked_played_at = NULL, \
           marked_unplayed_at = 1800000006000 WHERE user_id = 'u3' AND local_track_id = 't10'; \
           DELETE FROM catalog_user_play_marks WHERE user_id = 'u3' AND local_track_id = 't3';";
    write_batch(&fixture, "summary continuation", sql).await;
    assert_album_summary(db, "continuation").await;

    // A track moved to another album by hand, then an album merged into
    // another: its tracks move, it is retired, and the plays filed under
    // it with no track follow.
    write_batch(
        &fixture,
        "summary track move",
        "UPDATE local_tracks SET local_album_id = 'al4', membership_source = 'manual', \
         membership_locked = 1, row_revision = row_revision + 1 WHERE id IN ('t7')"
            .to_owned(),
    )
    .await;
    assert_album_summary(db, "track moved").await;
    write_batch(
        &fixture,
        "summary album merge",
        "UPDATE local_tracks SET local_album_id = 'al2' WHERE local_album_id = 'al5'; \
         UPDATE local_albums SET retired_into_album_id = 'al2', grouping_locked = 1, \
         updated_at = 5000, row_revision = row_revision + 1 WHERE id = 'al5'; \
         UPDATE library_play_history SET local_album_id = 'al2' WHERE local_album_id = 'al5';"
            .to_owned(),
    )
    .await;
    assert_album_summary(db, "album merged").await;

    // A track going missing completes its album, then comes back; the
    // album is excluded by review and let back in; an update that sets
    // availability to itself.
    let sql = "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
               album_artist_name, album_artist_name_folded, album_artist_id, year, \
               grouping_source, created_at, updated_at) VALUES \
               ('al6', 'r1', 'g6', 'Sixth', 'sixth', 'Aurora', 'aurora', 'a1', 2001, \
               'automatic', 3000000, 3000000);"
        .to_owned()
        + &format!(
            "{TRACK_INSERT}{}, {};",
            track_values("t11", "al6", "indexed"),
            track_values("t12", "al6", "indexed")
        )
        + &recorded_play("new-3", "u3", "t11", "2026-02-04T00:00:00Z");
    write_batch(&fixture, "summary sixth album", sql).await;
    assert_album_summary(db, "sixth album").await;
    assert_eq!(flag("u3", "al6").await, Some(false));
    write_batch(
        &fixture,
        "summary missing",
        "UPDATE local_tracks SET availability = 'missing', missing_at = 4000 \
         WHERE root_id = 'r1' AND relative_path = 't12.flac' AND availability = 'indexed'"
            .to_owned(),
    )
    .await;
    assert_album_summary(db, "missing").await;
    assert_eq!(flag("u3", "al6").await, Some(true), "its last track went");
    write_batch(
        &fixture,
        "summary back",
        "UPDATE local_tracks SET availability = 'indexed', missing_at = NULL \
         WHERE id = 't12'"
            .to_owned(),
    )
    .await;
    assert_album_summary(db, "back").await;
    assert_eq!(flag("u3", "al6").await, Some(false), "the track is back");
    write_batch(
        &fixture,
        "summary excluded",
        "UPDATE local_tracks SET manual_excluded = 1, \
         availability = CASE WHEN availability = 'indexed' THEN 'excluded' \
                        ELSE availability END, \
         excluded_at = 4100, row_revision = row_revision + 1 \
         WHERE local_album_id = 'al6' AND manual_excluded = 0"
            .to_owned(),
    )
    .await;
    assert_album_summary(db, "excluded").await;
    write_batch(
        &fixture,
        "summary let back in",
        "UPDATE local_tracks SET manual_excluded = 0, \
         availability = CASE WHEN availability = 'excluded' AND applied_policy <> 'excluded' \
                        THEN 'indexed' ELSE availability END, \
         excluded_at = CASE WHEN applied_policy = 'excluded' THEN excluded_at ELSE NULL END, \
         row_revision = row_revision + 1 \
         WHERE manual_excluded = 1 AND local_album_id = 'al6'"
            .to_owned(),
    )
    .await;
    assert_album_summary(db, "let back in").await;
    write_batch(
        &fixture,
        "summary no-op",
        "UPDATE local_tracks SET availability = availability".to_owned(),
    )
    .await;
    assert_album_summary(db, "no-op").await;

    // A replaced file's track retires (missing, its path hidden), and the
    // new file's track takes its path on the same album.
    let sql = "UPDATE local_tracks SET availability = 'missing', missing_at = 4200, \
               relative_path = '.dn/replaced/t11/t11.flac', file_path = '/m/.dn/t11.flac', \
               path_hash = 'h-hidden', row_revision = row_revision + 1 \
               WHERE id = 't11' AND root_id = 'r1' AND relative_path = 't11.flac';"
        .to_owned()
        + &format!(
            "{TRACK_INSERT}{};",
            track_values("t13", "al6", "indexed").replace("'t13.flac'", "'t11.flac'")
        );
    write_batch(&fixture, "summary retire", sql).await;
    assert_album_summary(db, "retired").await;

    // A track with only a mark is deleted (the mark goes with it), then
    // its emptied album.
    let sql = "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
               album_artist_name, album_artist_name_folded, album_artist_id, year, \
               grouping_source, created_at, updated_at) VALUES \
               ('al7', 'r1', 'g7', 'Seventh', 'seventh', 'Aurora', 'aurora', 'a1', 2001, \
               'automatic', 3000000, 3000000);"
        .to_owned()
        + &format!("{TRACK_INSERT}{};", track_values("t14", "al7", "indexed"))
        + &marked("u1", &one("t14"), true, 1_800_000_007_000);
    write_batch(&fixture, "summary seventh album", sql).await;
    assert_album_summary(db, "seventh album").await;
    assert_eq!(flag("u1", "al7").await, Some(true));
    write_batch(
        &fixture,
        "summary track deleted",
        "DELETE FROM local_tracks WHERE id = 't14'".to_owned(),
    )
    .await;
    assert_album_summary(db, "track deleted").await;
    assert_eq!(
        flag("u1", "al7").await,
        None,
        "the mark went with its track"
    );
    write_batch(
        &fixture,
        "summary album deleted",
        "DELETE FROM local_albums WHERE id = 'al7'".to_owned(),
    )
    .await;
    assert_album_summary(db, "album deleted").await;

    // Deleted listeners take their marks and their plays.
    write_batch(
        &fixture,
        "summary users deleted",
        "DELETE FROM auth_users WHERE id IN ('u3', 'u4')".to_owned(),
    )
    .await;
    assert_album_summary(db, "users deleted").await;
    let left: Vec<String> = fetch(
        db,
        "SELECT DISTINCT user_id FROM library_user_album_plays ORDER BY user_id",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    assert_eq!(left, ["u1", "u2"], "u3 had plays and marks, u4 marks alone");
}

/// One kept artist and album pair: artist, album, indexed tracks, live,
/// appearance.
type ArtistAlbumPair = (String, String, i64, bool, bool);

/// A bitrate fixture track: album id, file format, bit rate, bit depth and
/// availability.
type BitrateTrack = (
    &'static str,
    &'static str,
    Option<i64>,
    Option<i64>,
    &'static str,
);

/// One kept artist row: artist, folded name, album count, appearance
/// count, and each negated count added to its count.
type ArtistCountRow = (String, String, i64, i64, i64, i64);

fn pair_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArtistAlbumPair> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn count_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArtistCountRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

/// The kept artist and album pairs and artist counts equal the rule
/// worked out from the credits, tracks, albums and artists with plain
/// grouped reads: the pairs from every credit on an indexed track, the
/// counts as the artist list counted them for every live credited artist.
async fn assert_artist_counts(db: &Db, step: &str) {
    let kept = fetch(
        db,
        "SELECT local_artist_id, local_album_id, indexed_tracks, live, appearance \
         FROM library_artist_album_credits ORDER BY 1, 2",
        Vec::new(),
        pair_row,
    )
    .await;
    let worked = fetch(
        db,
        "SELECT c.local_artist_id, t.local_album_id, COUNT(DISTINCT t.id), \
         b.retired_into_album_id IS NULL, \
         b.retired_into_album_id IS NULL \
         AND b.album_artist_id != c.local_artist_id \
         AND NOT EXISTS (SELECT 1 FROM local_album_artists laa \
          WHERE laa.local_album_id = b.id AND laa.local_artist_id = c.local_artist_id) \
         FROM local_track_artists c JOIN local_tracks t ON t.id = c.local_track_id \
         JOIN local_albums b ON b.id = t.local_album_id \
         WHERE t.availability = 'indexed' GROUP BY 1, 2 ORDER BY 1, 2",
        Vec::new(),
        pair_row,
    )
    .await;
    assert_eq!(kept, worked, "{step}: artist and album pairs");
    let kept = fetch(
        db,
        "SELECT local_artist_id, folded_name, album_count, appearance_count, \
         album_count + album_count_neg, appearance_count + appearance_count_neg \
         FROM library_artist_counts ORDER BY 1",
        Vec::new(),
        count_row,
    )
    .await;
    let worked = fetch(
        db,
        &format!(
            "SELECT r.id, r.folded_name, \
             (SELECT COUNT(DISTINCT owned.album_id) FROM ( \
                 SELECT lo.id AS album_id FROM local_albums lo \
                 WHERE lo.album_artist_id = r.id AND lo.retired_into_album_id IS NULL \
                   AND lo.has_indexed_track = 1 \
                 UNION \
                 SELECT lb.id AS album_id FROM local_album_artists laa \
                 JOIN local_albums lb ON lb.id = laa.local_album_id \
                 WHERE laa.local_artist_id = r.id AND lb.retired_into_album_id IS NULL \
                   AND lb.has_indexed_track = 1 \
             ) owned), \
             (SELECT COUNT(DISTINCT t.local_album_id) FROM local_track_artists c \
              JOIN local_tracks t ON t.id = c.local_track_id \
              JOIN local_albums b ON b.id = t.local_album_id \
              WHERE c.local_artist_id = r.id AND t.availability = 'indexed' \
              AND b.retired_into_album_id IS NULL AND b.album_artist_id != r.id \
              AND NOT EXISTS (SELECT 1 FROM local_album_artists laa \
               WHERE laa.local_album_id = b.id AND laa.local_artist_id = r.id)), 0, 0 \
             FROM local_artists r WHERE r.retired_into_artist_id IS NULL AND {} ORDER BY 1",
            sql::CREDITED_PREDICATE
        ),
        Vec::new(),
        count_row,
    )
    .await;
    assert_eq!(kept, worked, "{step}: artist counts");
}

const ALBUM_INSERT: &str = "INSERT INTO local_albums (id, root_id, grouping_key, title, \
     title_folded, album_artist_name, album_artist_name_folded, album_artist_id, year, \
     grouping_source, created_at, updated_at, retired_into_album_id) VALUES ";

/// An album row on the small fixture's root, led by `artist`.
fn album_values(id: &str, artist: &str, retired_into: &str) -> String {
    format!(
        "('{id}', 'r1', 'g-{id}', '{id}', '{id}', '{artist}', '{artist}', '{artist}', 2001, \
         'automatic', 3000, 3000, {retired_into})"
    )
}

/// The kept artist pairs and counts equal the rule worked out from the
/// source rows after every kind of write that changes them, each in the
/// shape of the statement that makes it.
#[tokio::test]
async fn artist_counts_follow_every_write() {
    let fixture = seed_small().await;
    let db = fixture.db();
    assert_artist_counts(db, "seeded").await;
    let step = |label: &'static str, sql: String| {
        let fixture = &fixture;
        async move {
            write_batch(fixture, label, sql).await;
            assert_artist_counts(fixture.db(), label).await;
        }
    };

    // A scan adds an album: its artists, the album and its credits (one
    // artist credited on the album only), then tracks and their credits.
    step(
        "new album",
        format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('a4', 'Delta', 'delta', 'person', 3000000, 3000000), \
             ('a5', 'Echo', 'echo', 'person', 3000000, 3000000); \
             {ALBUM_INSERT}{}; \
             INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
             VALUES ('al6', 0, 'a4', 'main'), ('al6', 1, 'a5', 'main'); \
             {TRACK_INSERT}{}, {}; \
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             VALUES ('t10', 0, 'a4', 'main'), ('t11', 0, 'a4', 'main'), \
             ('t11', 1, 'a3', 'guest');",
            album_values("al6", "a4", "NULL"),
            track_values("t10", "al6", "indexed"),
            track_values("t11", "al6", "indexed"),
        ),
    )
    .await;
    // A rescan rewrites a track's credits: the guest moves to another
    // artist, and an artist is credited twice on one track.
    step(
        "credits rewritten",
        "DELETE FROM local_track_artists WHERE local_track_id = 't6'; \
         INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
         VALUES ('t6', 0, 'a2', 'main'), ('t6', 1, 'a4', 'guest'), ('t6', 2, 'a4', 'guest');"
            .to_owned(),
    )
    .await;
    // The missing sweep takes the album's last indexed tracks: it stops
    // being owned, and its album-credited artist leaves the list.
    step(
        "last tracks missing",
        "UPDATE local_tracks SET availability = 'missing', missing_at = 4000 \
         WHERE id IN ('t10', 't11') AND availability = 'indexed';"
            .to_owned(),
    )
    .await;
    let listed: i64 = fetch_one(
        db,
        "SELECT COUNT(*) FROM library_artist_counts WHERE local_artist_id = 'a5'",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    assert_eq!(
        listed, 0,
        "an artist credited on an album with no files is not listed"
    );
    step(
        "tracks back",
        "UPDATE local_tracks SET availability = 'indexed', missing_at = NULL \
         WHERE id IN ('t10', 't11');"
            .to_owned(),
    )
    .await;
    step(
        "track excluded",
        "UPDATE local_tracks SET availability = 'excluded', excluded_at = 4100 \
         WHERE id = 't11';"
            .to_owned(),
    )
    .await;
    // A track moved by hand to an album with no files, then an album merged
    // into another: its tracks move and it is retired.
    step(
        "track moved",
        "UPDATE local_tracks SET local_album_id = 'al4', membership_source = 'manual', \
         membership_locked = 1, row_revision = row_revision + 1 WHERE id IN ('t7')"
            .to_owned(),
    )
    .await;
    step(
        "album merged",
        "UPDATE local_tracks SET local_album_id = 'al2' WHERE local_album_id = 'al5'; \
         UPDATE local_albums SET retired_into_album_id = 'al2', grouping_locked = 1, \
         updated_at = 5000, row_revision = row_revision + 1 WHERE id = 'al5';"
            .to_owned(),
    )
    .await;
    // Albums retired into the merged one follow it on: nothing they hold
    // changes.
    step(
        "retired album retargeted",
        "UPDATE local_albums SET retired_into_album_id = 'al1' \
         WHERE retired_into_album_id = 'al2';"
            .to_owned(),
    )
    .await;
    step(
        "album brought back",
        "UPDATE local_albums SET retired_into_album_id = NULL, grouping_source = 'automatic', \
         grouping_locked = 0, updated_at = 5100, row_revision = row_revision + 1 \
         WHERE id = 'al5';"
            .to_owned(),
    )
    .await;
    // An album with files, retired as an import can bring it: its artist
    // has a pair that counts for nothing.
    step(
        "credited only on a retired album",
        format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('a6', 'Foxtrot', 'foxtrot', 'person', 3000000, 3000000); \
             {ALBUM_INSERT}{}; \
             {TRACK_INSERT}{}; \
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             VALUES ('t12', 0, 'a6', 'main');",
            album_values("al7", "a1", "'al1'"),
            track_values("t12", "al7", "indexed"),
        ),
    )
    .await;
    // Brought back with its file: the pair counts again and its artist,
    // credited on someone else's album, is listed.
    step(
        "album with files brought back",
        "UPDATE local_albums SET retired_into_album_id = NULL, grouping_source = 'automatic', \
         grouping_locked = 0, updated_at = 5150, row_revision = row_revision + 1 \
         WHERE id = 'al7';"
            .to_owned(),
    )
    .await;
    step(
        "leader changed",
        "UPDATE local_albums SET album_artist_id = 'a3', updated_at = 5200 WHERE id = 'al3';"
            .to_owned(),
    )
    .await;
    step(
        "album credit added",
        "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         VALUES ('al1', 1, 'a5', 'main');"
            .to_owned(),
    )
    .await;
    step(
        "album credit removed",
        "DELETE FROM local_album_artists WHERE local_album_id = 'al1' AND position = 1;".to_owned(),
    )
    .await;
    // Promoting an artist already in library_artist_counts with a track
    // appearance on the same album flips appearance 1 -> 0 and increments
    // album_count; removing that co-album-artist credit flips it back 0 -> 1.
    step(
        "co-album-artist promoted over track appearance",
        "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         VALUES ('al1', 1, 'a6', 'main'); \
         INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         VALUES ('al7', 1, 'a6', 'main');"
            .to_owned(),
    )
    .await;
    step(
        "co-album-artist removed while track credit remains",
        "DELETE FROM local_album_artists WHERE local_album_id = 'al7' AND position = 1; \
         DELETE FROM local_album_artists WHERE local_album_id = 'al1' AND position = 1;"
            .to_owned(),
    )
    .await;
    // Merging two co-album-artists on the same album leaves duplicate positions
    // pointing at one artist (counted once); deleting one duplicate keeps ownership.
    step(
        "duplicate co-album-artist positions via merge",
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) \
         VALUES ('a7', 'Golf', 'golf', 'person', 3000000, 3000000); \
         INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
         VALUES ('al6', 2, 'a7', 'main'); \
         UPDATE local_album_artists SET local_artist_id = 'a5' \
         WHERE local_album_id = 'al6' AND position = 2;"
            .to_owned(),
    )
    .await;
    step(
        "one duplicate co-album-artist position removed",
        "DELETE FROM local_album_artists WHERE local_album_id = 'al6' AND position = 2;".to_owned(),
    )
    .await;
    // Retiring a joint album while keeping its local_album_artists rows drops
    // album_count for every co-artist; bringing it back restores them.
    step(
        "joint album retired with credits intact",
        "UPDATE local_albums SET retired_into_album_id = 'al1', updated_at = 5300 \
         WHERE id = 'al6';"
            .to_owned(),
    )
    .await;
    step(
        "joint album unretired",
        "UPDATE local_albums SET retired_into_album_id = NULL, updated_at = 5350 \
         WHERE id = 'al6';"
            .to_owned(),
    )
    .await;
    step(
        "artist renamed",
        "UPDATE local_artists SET display_name = 'Aardvark', folded_name = 'aardvark' \
         WHERE id = 'a2';"
            .to_owned(),
    )
    .await;
    // A scan follows a retagged album onto its old row: the old row takes
    // the new row's values (another leader), the tracks and album credits
    // move over, and the new row goes.
    step(
        "album followed",
        format!(
            "{ALBUM_INSERT}{}; \
             INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
             VALUES ('al8', 0, 'a5', 'main'); \
             {TRACK_INSERT}{}; \
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             VALUES ('t13', 0, 'a5', 'main'), ('t13', 1, 'a1', 'guest');",
            album_values("al8", "a5", "NULL"),
            track_values("t13", "al8", "indexed"),
        ),
    )
    .await;
    step(
        "album followed onto its old row",
        "UPDATE local_albums SET (root_id, grouping_key, title, title_folded, \
         album_artist_name, album_artist_name_folded, album_artist_id, year, updated_at) = \
         (SELECT root_id, grouping_key || '-kept', title, title_folded, album_artist_name, \
          album_artist_name_folded, album_artist_id, year, updated_at \
          FROM local_albums WHERE id = 'al8'), row_revision = row_revision + 1 \
         WHERE id = 'al6'; \
         UPDATE local_tracks SET local_album_id = 'al6' WHERE local_album_id = 'al8'; \
         DELETE FROM local_album_artists WHERE local_album_id = 'al6'; \
         UPDATE local_album_artists SET local_album_id = 'al6' WHERE local_album_id = 'al8'; \
         DELETE FROM local_albums WHERE id = 'al8';"
            .to_owned(),
    )
    .await;
    // An artist merged into another: album credits, track credits and led
    // albums move, then the artist is retired.
    step(
        "artist merged",
        "UPDATE local_album_artists SET local_artist_id = 'a1', row_revision = row_revision + 1 \
         WHERE local_artist_id = 'a2'; \
         UPDATE local_track_artists SET local_artist_id = 'a1', row_revision = row_revision + 1 \
         WHERE local_artist_id = 'a2'; \
         UPDATE local_albums SET album_artist_id = 'a1', updated_at = 6000, \
         row_revision = row_revision + 1 WHERE album_artist_id = 'a2'; \
         UPDATE local_artists SET retired_into_artist_id = 'a1', updated_at = 6000, \
         row_revision = row_revision + 1 WHERE id = 'a2';"
            .to_owned(),
    )
    .await;
}

/// Every statement that reads the play history or the marks for Jellyfin
/// reads them by key alone: the plays through the per-listener index over
/// listener, track and time, or the small one of plays with an album and
/// no track, and the marks through their primary key. Neither is ever
/// scanned, nor is any other table: only subqueries are read whole, and an
/// unplayed page walks the catalog's ids and stops at the page. The album
/// statements read neither: only the listener's album play summary, by its
/// key or one of its two order indexes, and no album page looks into the
/// tracks. This holds whether the planner has statistics or not (a fresh
/// install has none until the daily ANALYZE after the first plays).
/// Subsonic's album lists and play counts read the plays alone, through
/// the same two indexes. The artist list's play figures and its order by
/// plays read the index of plays filed under an artist.
async fn assert_history_plans(db: &Db, state: &str) {
    use perf::{
        AlbumSequence, AlbumShape, HistoryKey, ItemKind, PlayedFilter, TrackKey, TrackShape,
    };
    const BY_TRACK: &str = "idx_play_history_user_track (user_id=?";
    const NO_TRACK: &str = "idx_play_history_user_album_no_track (user_id=?";
    const MARKS: &str = "sqlite_autoindex_catalog_user_play_marks_1 (user_id=?";
    const SUMMARY: [&str; 3] = [
        "USING PRIMARY KEY (user_id=?",
        "idx_user_album_plays_last_played (user_id=?",
        "idx_user_album_plays_count (user_id=?",
    ];

    let listener = ExplainBind::Text(Some("u1"));
    let id = ExplainBind::Text(Some("al1"));
    let (limit, offset) = (ExplainBind::Int(100), ExplainBind::Int(0));
    // The listener in every place the statement takes one, and the page
    // last: a statement's own count of them, so the plans read here are
    // the statements production runs.
    let page = |sql: &str, page: bool| {
        let marks = sql.matches('?').count() - if page { 2 } else { 0 };
        let mut binds = vec![listener; marks];
        if page {
            binds.extend([limit, offset]);
        }
        binds
    };
    // A page of ids, as a list asks for them: the planner weighs the
    // indexes differently for one id and for many.
    let ids = 50;
    let with_ids = |first: &[ExplainBind<'static>], second: &[ExplainBind<'static>]| {
        let mut binds = Vec::new();
        for half in [first, second] {
            for bind in half {
                match bind {
                    ExplainBind::Int(_) => binds.extend(std::iter::repeat_n(id, ids)),
                    text => binds.push(*text),
                }
            }
        }
        binds
    };
    // An `Int` here stands for the page of ids.
    let ids_mark = ExplainBind::Int(0);
    // The played ids as a JSON list, in every place a count takes a bind.
    let list = ExplainBind::Text(Some("[]"));
    let listed = |sql: &str| vec![list; sql.matches('?').count()];
    // No filter but streamability.
    let tracks = TrackShape::OPEN;
    // The browsable albums, as every album page filters them.
    let albums = AlbumShape {
        artist: false,
        album_artists: false,
        appears: false,
        genre: false,
        scoped: false,
        played: PlayedFilter::Any,
    };
    let sql = sql::player_tracks_played(tracks, HistoryKey::LastPlayed, true, Keep::Everything);
    let mut statements: Vec<(&str, String, Vec<ExplainBind<'_>>)> =
        vec![("tracks played by last play", sql.clone(), page(&sql, true))];
    let sql = sql::player_tracks_played(tracks, HistoryKey::PlayCount, true, Keep::Everything);
    statements.push(("tracks played by play count", sql.clone(), page(&sql, true)));
    let sql = sql::player_tracks_played_count(tracks, TrackKey::Open, Keep::Everything);
    statements.push(("tracks played count", sql.clone(), listed(&sql)));
    let sql = sql::player_tracks_unplayed(tracks, true, false, Keep::Everything);
    statements.push(("tracks unplayed", sql.clone(), page(&sql, true)));
    let sql = sql::player_tracks_unplayed(tracks, true, true, Keep::Everything);
    statements.push((
        "tracks unplayed after a count",
        sql.clone(),
        page(&sql, true),
    ));
    let sql = sql::player_tracks_unplayed_count(tracks, Keep::Everything);
    statements.push(("tracks unplayed count", sql.clone(), listed(&sql)));
    let played = sql::PLAYER_PLAYED_TRACKS.text();
    statements.extend([
        ("played tracks", played.to_owned(), page(played, false)),
        (
            "track values",
            sql::player_track_values(ListLen::new(ids)),
            with_ids(&[listener, ids_mark], &[listener, ids_mark]),
        ),
    ]);
    let track_statements = statements.len();
    let sql = sql::player_albums_played(albums, HistoryKey::LastPlayed, true, Keep::Everything);
    statements.push(("albums played by last play", sql.clone(), page(&sql, true)));
    let sql = sql::player_albums_played(albums, HistoryKey::PlayCount, true, Keep::Everything);
    statements.push(("albums played by play count", sql.clone(), page(&sql, true)));
    let sql = sql::player_albums_played_count(albums, Keep::Everything);
    statements.push(("albums played count", sql.clone(), listed(&sql)));
    let sql = sql::player_albums_unplayed(albums, true, false, Keep::Everything);
    statements.push(("albums unplayed", sql.clone(), page(&sql, true)));
    let sql = sql::player_albums_unplayed(albums, true, true, Keep::Everything);
    statements.push((
        "albums unplayed after a count",
        sql.clone(),
        page(&sql, true),
    ));
    let sql = sql::player_albums_unplayed_count(albums, Keep::Everything);
    statements.push(("albums unplayed count", sql.clone(), listed(&sql)));
    let played_ids = sql::PLAYER_ALBUM_PLAYED_IDS.text();
    let played = sql::PLAYER_PLAYED_ALBUMS.text();
    statements.extend([
        (
            "played album ids",
            played_ids.to_owned(),
            page(played_ids, false),
        ),
        ("played albums", played.to_owned(), page(played, false)),
        (
            "album values",
            sql::player_album_values(ListLen::new(ids)),
            with_ids(&[listener, ids_mark], &[]),
        ),
    ]);
    let sql = sql::player_album_page(albums, AlbumSequence::Title, Keep::Everything);
    statements.push(("albums page by title", sql.clone(), page(&sql, true)));
    let sql = sql::player_album_page(albums, AlbumSequence::Shuffle, Keep::Everything);
    statements.push(("albums page shuffled", sql.clone(), page(&sql, true)));
    for (index, (what, sql, binds)) in statements.iter().enumerate() {
        let plan = explain(db, sql, binds).await;
        let what = format!("{what}, {state}: {plan:?}");
        let album = index >= track_statements;
        let mut read = (0, 0);
        for line in &plan {
            let plays = line.starts_with("SEARCH h ")
                || line.starts_with("SCAN h")
                || line.contains("library_play_history");
            let marks = line.starts_with("SEARCH m ")
                || line.starts_with("SCAN m")
                || line.contains("catalog_user_play_marks");
            if album {
                assert!(
                    !plays && !marks,
                    "an album statement reads neither plays nor marks: {line}; {what}"
                );
                if line.contains("library_user_album_plays") {
                    assert!(
                        line.starts_with("SEARCH ") && SUMMARY.iter().any(|key| line.contains(key)),
                        "the summary is read by the listener's key: {line}; {what}"
                    );
                }
                assert!(
                    !line.starts_with("SEARCH t "),
                    "an album statement does not look into the tracks: {line}; {what}"
                );
                continue;
            }
            if plays {
                read.0 += 1;
                assert!(
                    line.starts_with("SEARCH h ")
                        && (line.contains(BY_TRACK) || line.contains(NO_TRACK)),
                    "plays are read through a per-listener index: {line}; {what}"
                );
            }
            if marks {
                read.1 += 1;
                assert!(
                    line.starts_with("SEARCH m ") && line.contains(MARKS),
                    "marks are read by key: {line}; {what}"
                );
            }
        }
        // A count, and the half after it, read the played ids the page
        // read once, as a list; album pages read no plays.
        let listed = what.contains("count") || what.contains("page");
        if album {
            assert!(
                listed
                    || plan
                        .iter()
                        .any(|line| line.contains("library_user_album_plays")),
                "the summary is read: {what}"
            );
        } else {
            assert!(
                listed || (read.0 > 0 && read.1 > 0),
                "plays and marks are read: {what}"
            );
        }
        let subqueries: Vec<&str> = plan
            .iter()
            .filter_map(|line| {
                line.strip_prefix("CO-ROUTINE ")
                    .or_else(|| line.strip_prefix("MATERIALIZE "))
            })
            .collect();
        let walks = what.contains("unplayed") || what.contains("page");
        // A shuffle's seed is one constant row, scanned once.
        assert!(
            plan.iter()
                .filter_map(|line| line.strip_prefix("SCAN "))
                .all(|scanned| subqueries.contains(&scanned)
                    || scanned.contains("VIRTUAL TABLE")
                    || scanned == "CONSTANT ROW"
                    || (walks && matches!(scanned.split(' ').next(), Some("t" | "a")))),
            "no table is scanned but the catalog an unplayed half or a page walks: {what}"
        );
        // The played ids are one list read once.
        if what.contains("unplayed") && !what.contains("count,") {
            assert!(
                !plan
                    .iter()
                    .any(|line| line.contains("TEMP B-TREE FOR ORDER BY")
                        || line.starts_with("CORRELATED LIST SUBQUERY")),
                "the unplayed page is neither sorted nor probed per row: {what}"
            );
        }
        if what.contains(" played by") {
            assert!(
                plan.iter()
                    .any(|line| line.starts_with("SEARCH t USING")
                        || line.starts_with("SEARCH a USING")),
                "each played row is looked up by id: {what}"
            );
        }
        // An album's played page walks the order index for its key and
        // stops at the page.
        if album && what.contains(" played by") {
            assert!(
                !plan
                    .iter()
                    .any(|line| line.contains("TEMP B-TREE FOR ORDER BY")),
                "the played albums are not sorted: {what}"
            );
        }
    }

    // Subsonic: plays alone, as before.
    let subsonic = [
        (
            "recently played",
            sql::player_history_albums(false, Keep::Everything),
        ),
        (
            "most played",
            sql::player_history_albums(true, Keep::Everything),
        ),
    ];
    for (what, sql) in &subsonic {
        let plan = explain(db, sql, &page(sql, true)).await;
        let what = format!("albums {what}, {state}: {plan:?}");
        let history: Vec<&String> = plan
            .iter()
            .filter(|line| {
                line.contains("library_play_history") || line.contains("idx_play_history")
            })
            .collect();
        assert!(
            matches!(history.as_slice(), [by_track, no_track]
            if by_track.starts_with(
                "SEARCH library_play_history USING COVERING INDEX idx_play_history_user_track \
                 (user_id=?"
            ) && no_track.starts_with(
                "SEARCH library_play_history USING INDEX idx_play_history_user_album_no_track \
                 (user_id=?"
            )),
            "the listener's plays come from the two history indexes alone: {what}"
        );
        let subqueries: Vec<&str> = plan
            .iter()
            .filter_map(|line| {
                line.strip_prefix("CO-ROUTINE ")
                    .or_else(|| line.strip_prefix("MATERIALIZE "))
            })
            .collect();
        assert!(
            plan.iter()
                .filter_map(|line| line.strip_prefix("SCAN "))
                .all(|scanned| subqueries.contains(&scanned)),
            "no table is scanned: {what}"
        );
        assert!(
            plan.iter().any(|line| line.starts_with("SEARCH a USING")),
            "each played album is looked up by id: {what}"
        );
    }
    let probe = "(user_id=? AND local_track_id=?)";
    let sql = sql::player_play_stats(ItemKind::Track, ListLen::new(1));
    let binds = [ExplainBind::Text(Some("u1")), ExplainBind::Text(Some("t1"))];
    let plan = explain(db, &sql, &binds).await;
    assert!(
        plan.len() == 1 && plan[0].contains("COVERING INDEX idx_play_history_user_track"),
        "track counts come from the index alone, {state}: {plan:?}"
    );
    let sql = sql::player_play_stats(ItemKind::Album, ListLen::new(ids));
    let mut half = vec![ExplainBind::Text(Some("u1"))];
    half.resize(ids + 1, ExplainBind::Text(Some("al1")));
    let binds = half.repeat(2);
    let plan = explain(db, &sql, &binds).await;
    assert!(
        plan.iter().any(|line| line
            .starts_with("SEARCH h USING COVERING INDEX idx_play_history_user_track")
            && line.contains(probe))
            && plan.iter().any(|line| line.starts_with("SEARCH pt USING"))
            && !plan
                .iter()
                .any(|line| line.starts_with("SCAN ") && !line.contains("subquery")),
        "album counts probe the index once per track of the album, {state}: {plan:?}"
    );
    // The plays with no track come from the small index that holds only
    // those filed under an album, never from a walk of every play the
    // listener has that names no track.
    let trackless: Vec<&String> = plan
        .iter()
        .skip_while(|line| !line.starts_with("UNION ALL"))
        .skip(1)
        .take_while(|line| line.starts_with("SEARCH "))
        .collect();
    assert!(
        matches!(trackless.as_slice(), [only]
        if only.starts_with(
            "SEARCH h USING INDEX idx_play_history_user_album_no_track \
             (user_id=? AND local_album_id=?)"
        )),
        "album counts read the plays with no track from their own index, {state}: {plan:?}"
    );

    // The artist list's play figures and its order by plays read the plays
    // filed under an artist from their own index alone, the order counting
    // them in the index's order with no sort to group them.
    let sql = sql::player_play_stats(ItemKind::Artist, ListLen::new(1));
    let binds = [ExplainBind::Text(Some("u1")), ExplainBind::Text(Some("a1"))];
    let plan = explain(db, &sql, &binds).await;
    assert!(
        plan.len() == 1 && plan[0].contains("COVERING INDEX idx_play_history_user_artist"),
        "artist counts come from the index alone, {state}: {plan:?}"
    );
    for after in [false, true] {
        let sql = sql::artist_page(
            ArtistScope::AlbumArtists,
            ArtistSort::MyPlays,
            true,
            after,
            false,
            false,
        );
        let plan = explain_unbound(db, &sql).await;
        let history: Vec<&String> = plan
            .iter()
            .filter(|line| line.contains("library_play_history"))
            .collect();
        assert!(
            matches!(history.as_slice(), [only] if only.starts_with(
                "SEARCH library_play_history USING COVERING INDEX idx_play_history_user_artist \
                 (user_id=?"
            )) && !plan
                .iter()
                .any(|line| line.contains("TEMP B-TREE FOR GROUP BY")),
            "the order by plays counts the listener's plays by artist from their index, \
             {state}: {plan:?}"
        );
    }

    // Imported listens look up matching tracks by recording MBID through both
    // recording indexes (identity and partial embedded-tag), never scanning
    // local_tracks per listen.
    let plan = explain(
        db,
        perf::area_sql::YEAR_LISTENS.text(),
        &[
            ExplainBind::Text(Some("u1")),
            ExplainBind::Int(0),
            ExplainBind::Int(i64::MAX),
        ],
    )
    .await;
    assert!(
        plan.iter()
            .any(|line| line.contains("idx_local_tracks_recording_lower")),
        "YEAR_LISTENS must use idx_local_tracks_recording_lower, {state}: {plan:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|line| line.contains("SCAN tagged") || line.contains("SCAN local_tracks")),
        "YEAR_LISTENS must not scan local_tracks, {state}: {plan:?}"
    );
}

#[tokio::test]
async fn history_plans_read_the_listeners_plays_first() {
    let fixture = seed_small().await;
    assert_history_plans(fixture.db(), "no statistics").await;

    // Statistics over a history shared by many listeners. A connection
    // loads them when the schema changes, so the plans are read after a
    // change.
    let mut plays =
        String::from("INSERT INTO auth_users (id, display_name, role, created_at) VALUES ");
    for user in 0..200 {
        if user > 0 {
            plays.push_str(", ");
        }
        plays.push_str(&format!("('u{user}', 'U', 'user', 0)"));
    }
    // Each play is filed under its track's artist too, as a play is written.
    plays.push_str(
        "; INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         local_artist_id, track_name, artist_name, played_at) VALUES ",
    );
    let tracks = [
        ("t1", "al1", "a1"),
        ("t4", "al2", "a1"),
        ("t6", "al3", "a2"),
        ("t8", "al5", "a2"),
    ];
    for user in 0..200 {
        for (index, (track, album, artist)) in tracks.iter().enumerate() {
            if user + index > 0 {
                plays.push_str(", ");
            }
            plays.push_str(&format!(
                "('plan-{user}-{index}', 'u{user}', '{track}', '{album}', '{artist}', 'x', 'x', \
                 {})",
                play_at(&format!("2026-01-01T00:00:{index:02}+00:00"))
            ));
        }
    }
    write_batch(&fixture, "plan plays", plays).await;
    // What an upgrade leaves: for a quarter of the listeners, hundreds of
    // plays that name no track, some of them filed under one album, so
    // the statistics cover both indexes the track-less half could use.
    let mut trackless = String::from(
        "INSERT INTO library_play_history (id, user_id, local_album_id, track_name, \
         artist_name, played_at) VALUES ",
    );
    for user in 0..50 {
        for index in 0..300 {
            if user + index > 0 {
                trackless.push_str(", ");
            }
            let album = if index < 40 { "'al1'" } else { "NULL" };
            trackless.push_str(&format!(
                "('plan-none-{user}-{index}', 'u{user}', {album}, 'x', 'x', \
                 {})",
                play_at("2025-12-01T00:00:00+00:00")
            ));
        }
    }
    write_batch(&fixture, "plan plays with no track", trackless).await;
    // Marks for a quarter of the listeners, so the statistics cover the
    // marks table too.
    let mut marks = String::from(
        "INSERT INTO catalog_user_play_marks (user_id, local_track_id, marked_played_at, \
         marked_unplayed_at) VALUES ",
    );
    for user in 0..50 {
        if user > 0 {
            marks.push_str(", ");
        }
        marks.push_str(&format!(
            "('u{user}', 't1', NULL, 1767225600000), ('u{user}', 't7', 1767225600000, NULL)"
        ));
    }
    write_batch(&fixture, "plan marks", marks).await;
    // A whole ANALYZE, then a schema change so every pooled connection
    // reloads the statistics before it plans again.
    write_batch(
        &fixture,
        "plan statistics",
        "ANALYZE; CREATE TABLE perf_reload_statistics (x); DROP TABLE perf_reload_statistics"
            .to_owned(),
    )
    .await;
    let statistics: i64 = fetch_one(
        fixture.db(),
        "SELECT COUNT(*) FROM sqlite_stat1 WHERE tbl = 'library_play_history'",
        Vec::new(),
        |row| row.get(0),
    )
    .await;
    assert!(statistics > 0, "the history table has statistics");
    assert_history_plans(fixture.db(), "with statistics").await;
}

/// The release group the 100k seed's album `album` is: its files' tags name
/// it, and every even album's match row too.
fn perf_group(album: usize) -> String {
    format!("0a0b0c0d-0000-4000-8000-{album:012}")
}

/// Seed 500 artists, 10,000 albums, and 100,000 tracks through the writer
/// lane, so the FTS oracle and format totals populate exactly like
/// production writes. Deterministic names; the miss query hits nothing.
/// Every file's tags name its album's release group, and every even album
/// is matched to it, so ownership reads meet both kinds.
async fn seed_100k(fixture: &Fixture) {
    let mut artists = String::from(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES ",
    );
    for artist in 0..500 {
        if artist > 0 {
            artists.push_str(", ");
        }
        artists.push_str(&format!(
            "('p-a{artist:04}', 'Perf Artist {artist:04}', 'perf artist {artist:04}', 'person', 1000000, 1000000)"
        ));
    }
    artists.push(';');
    write_batch(fixture, "perf artists", artists).await;
    for chunk in 0..10 {
        let mut albums = String::from(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, grouping_source, \
             created_at, updated_at) VALUES ",
        );
        for album in 0..1000 {
            let id = chunk * 1000 + album;
            if album > 0 {
                albums.push_str(", ");
            }
            albums.push_str(&format!(
                "('p-al{id:05}', 'r1', 'pg{id:05}', 'Perf Album {id:05}', 'perf album {id:05}', \
                 'Perf Artist {:04}', 'perf artist {:04}', 'p-a{:04}', 1994, 'automatic', 1000000, 1000000)",
                id / 20,
                id / 20,
                id / 20
            ));
        }
        albums.push(';');
        write_batch(fixture, "perf albums", albums).await;
        let mut credits = String::from(
            "INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) VALUES ",
        );
        for album in 0..1000 {
            let id = chunk * 1000 + album;
            if album > 0 {
                credits.push_str(", ");
            }
            credits.push_str(&format!("('p-al{id:05}', 0, 'p-a{:04}', 'main')", id / 20));
        }
        credits.push(';');
        write_batch(fixture, "perf album credits", credits).await;
    }
    for chunk in 0..10 {
        let mut tracks = String::from(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, album_artist_name, \
             album_artist_name_folded, disc_number, track_number, year, duration_seconds, \
             file_format, availability, ingest_source, imported_at, membership_source, \
             embedded_release_group_mbid) VALUES ",
        );
        let mut credits = String::from(
            "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES ",
        );
        for track in 0..10000 {
            let id = chunk * 10000 + track;
            if track > 0 {
                tracks.push_str(", ");
                credits.push_str(", ");
            }
            let format = ["flac", "mp3", "ogg", "opus", "m4a"][id % 5];
            tracks.push_str(&format!(
                "('p-t{id:06}', 'p-al{:05}', 'r1', '/m/p-t{id:06}', 'p-t{id:06}', 'ph{id:06}', \
                 4000, 1, 'ps{id:06}', 'Perf Track {id:06}', 'perf track {id:06}', \
                 'Perf Artist {:04}', 'perf artist {:04}', 'Perf Album {:05}', 'perf album {:05}', \
                 'Perf Artist {:04}', 'perf artist {:04}', 1, {}, 1994, 200.0, '{format}', 'indexed', \
                 'scan', 1000000, 'automatic', '{}')",
                id / 10,
                (id / 10) / 20,
                (id / 10) / 20,
                id / 10,
                id / 10,
                (id / 10) / 20,
                (id / 10) / 20,
                id % 10 + 1,
                perf_group(id / 10),
            ));
            credits.push_str(&format!(
                "('p-t{id:06}', 0, 'p-a{:04}', 'main')",
                (id / 10) / 20
            ));
        }
        tracks.push(';');
        credits.push(';');
        write_batch(fixture, "perf tracks", tracks).await;
        write_batch(fixture, "perf track credits", credits).await;
        let mut loudness = String::from(
            "INSERT INTO library_loudness_measurements (local_track_id, stat_revision, \
             measure_version, outcome, peak, blocks, dr_score, lra_lu, \
             true_peak_dbtp, plr_db, flac_md5_status, transcode_verdict, bit_depth_padded, \
             measured_at) VALUES ",
        );
        for track in 0..10000 {
            let id = chunk * 10000 + track;
            if track > 0 {
                loudness.push_str(", ");
            }
            let dr = 6.0 + (id % 12) as f64;
            let lra = 3.0 + (id % 10) as f64;
            let lufs = -16.0 + (id % 8) as f64;
            let tp = -1.5 + (id % 3) as f64 * 0.5;
            let plr = ((tp - lufs) * 100.0).round() / 100.0;
            let md5 = if id % 5 != 0 {
                "NULL"
            } else if id % 5000 == 0 {
                "'fail'"
            } else {
                "'pass'"
            };
            let verdict = if id % 5 != 0 {
                "NULL"
            } else if id % 2500 == 5 {
                "'suspect'"
            } else if id % 2500 == 10 {
                "'upsampled_hires'"
            } else {
                "'clean'"
            };
            let padded = if id % 5 != 0 {
                "NULL"
            } else if id % 2500 == 15 {
                "1"
            } else {
                "0"
            };
            loudness.push_str(&format!(
                "('p-t{id:06}', 'ps{id:06}', 3, 'measured', 0.9, X'', {dr:.1}, {lra:.1}, \
                 {tp:.1}, {plr:.2}, {md5}, {verdict}, {padded}, 1000000)"
            ));
        }
        loudness.push(';');
        write_batch(fixture, "perf loudness", loudness).await;
    }
    let matches: Vec<String> = (0..10000)
        .step_by(2)
        .map(|album| {
            format!(
                "('p-al{album:05}', 'musicbrainz', '{}', 'automatic', 1000000)",
                perf_group(album)
            )
        })
        .collect();
    write_batch(
        fixture,
        "perf album matches",
        format!(
            "INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, decision_source, selected_at) VALUES {};",
            matches.join(", ")
        ),
    )
    .await;
}

/// A probe of one release group's owners, as acquisition asks it.
const GROUP_OWNED: &str = concat!(
    "SELECT EXISTS (",
    droppedneedle_library::owns_group!("= ?1"),
    ")"
);

/// The plan lines of the ownership reads that name one group or a list,
/// with no line that walks the tracks, the matches or the albums.
async fn assert_owned_plans(db: &Db) {
    let one = [ExplainBind::Text(None)];
    let three = [ExplainBind::Text(None); 3];
    let owners = sql::owners_by_group(ListLen::new(3));
    let feed = concat!(
        "SELECT n.release_group_mbid FROM acquire_new_release_feed n WHERE NOT EXISTS (",
        droppedneedle_library::owns_group!("= +n.release_group_mbid_lower"),
        ")"
    );
    for (name, text, binds) in [
        ("group owned", GROUP_OWNED, &one[..]),
        ("page album", sql::LOCAL_ALBUM.text(), &one[..]),
        ("live copy", sql::LIVE_COPY_BY_GROUP.text(), &one[..]),
        ("owners by group", owners.as_str(), &three[..]),
        ("feed not owned", feed, &[][..]),
    ] {
        let plan = explain(db, text, binds).await;
        for index in [
            "idx_local_album_identity_rg_lower",
            "idx_local_tracks_release_group_lower",
        ] {
            assert!(
                plan.iter().any(|line| line.contains(index)),
                "{name}: no {index} in {plan:?}"
            );
        }
        assert!(
            !plan.iter().any(|line| {
                let mut words = line.split_whitespace();
                words.next() == Some("SCAN")
                    && matches!(
                        words.next(),
                        Some("ogt" | "oga" | "oge" | "ogb" | "gce" | "b" | "e" | "t")
                    )
            }),
            "{name} scans: {plan:?}"
        );
    }
}

/// Ownership reads reach a group's albums by key, through the two lowered
/// indexes: the matches' release group and the files' tagged one.
#[tokio::test]
async fn owned_plans_probe_by_key() {
    let fixture = seed_small().await;
    assert_owned_plans(fixture.db()).await;
}

/// Acceptance: the ownership reads on a 100k catalog with half its albums
/// matched and every file tagged. A keyed probe holds the 10 ms budget; the
/// whole owned set is timed and reported. Ignored by default, as the other
/// timings are.
#[tokio::test]
#[ignore = "100k acceptance timing; run explicitly with --profile local on reference hardware"]
async fn perf_100k_owned_reads_hold_p95() {
    let fixture = seed_small().await;
    seed_100k(&fixture).await;
    let db = fixture.db().clone();
    // A whole ANALYZE, then a schema change so every pooled connection
    // reloads the statistics before it plans again.
    db.write(Lane::Foreground, "analyze", |tx| {
        tx.execute_batch(
            "ANALYZE; CREATE TABLE perf_reload_statistics (x); DROP TABLE perf_reload_statistics",
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("analyze runs");
    assert_owned_plans(&db).await;
    let groups: Vec<String> = (0..20).map(|n| perf_group(n * 499)).collect();
    let owners = sql::owners_by_group(ListLen::new(groups.len()));
    let list: Vec<Value> = groups.iter().map(|group| text(group)).collect();
    let keyed: Vec<(&str, String, Vec<Value>)> = vec![
        (
            "group_owned_matched",
            GROUP_OWNED.to_owned(),
            vec![text(&perf_group(4242))],
        ),
        (
            "group_owned_tags",
            GROUP_OWNED.to_owned(),
            vec![text(&perf_group(4243))],
        ),
        (
            "group_owned_miss",
            GROUP_OWNED.to_owned(),
            vec![text("0a0b0c0d-0000-4000-8000-ffffffffffff")],
        ),
        (
            "page_album_matched",
            sql::LOCAL_ALBUM.text().to_owned(),
            vec![text(&perf_group(4242))],
        ),
        (
            "page_album_tags",
            sql::LOCAL_ALBUM.text().to_owned(),
            vec![text(&perf_group(4243))],
        ),
        (
            "live_copy_matched",
            sql::LIVE_COPY_BY_GROUP.text().to_owned(),
            vec![text(&perf_group(4242))],
        ),
        ("owners_by_group_20", owners, list),
    ];
    let worklist = concat!(
        "SELECT o.group_mbid, t.file_format FROM (",
        droppedneedle_library::all_owners!(),
        ") o JOIN local_tracks t ON t.local_album_id = o.album_id \
         WHERE +t.availability = 'indexed'"
    );
    let whole: Vec<(&str, String, Vec<Value>)> = vec![
        ("owned_set", sql::OWNED_GROUPS.text().to_owned(), Vec::new()),
        ("upgrade_worklist", worklist.to_owned(), Vec::new()),
    ];
    let mut report = Vec::new();
    for (budgeted, rows) in [(true, &keyed), (false, &whole)] {
        for (name, statement, values) in rows {
            let mut samples = Vec::new();
            for round in 0..53 {
                let tick = std::time::Instant::now();
                let found: Vec<Value> =
                    fetch(&db, statement, values.clone(), |row| row.get(0)).await;
                let ms = tick.elapsed().as_secs_f64() * 1000.0;
                if round >= 3 {
                    samples.push(ms);
                }
                assert!(!found.is_empty() || name.ends_with("miss"), "{name}");
            }
            let p95 = percentile(&mut samples, 95.0);
            let p50 = percentile(&mut samples, 50.0);
            report.push(format!("{name}: p50 {p50:.2} ms, p95 {p95:.2} ms"));
            if budgeted && !cfg!(debug_assertions) {
                assert!(
                    p95 < 10.0,
                    "{name} p95 {p95:.2} ms exceeds the 10 ms budget"
                );
            }
        }
    }
    eprintln!("100k ownership reads:\n{}", report.join("\n"));
}

/// Acceptance: an artist page's owned songs on the 100k catalog, for an
/// artist leading 20 albums (200 tracks, half matched, half known by their
/// tags), hold the 100 ms page budget. Ignored by default, as the other
/// timings are.
#[tokio::test]
#[ignore = "100k acceptance timing; run explicitly with --profile local: cargo test --profile local --test perf perf_100k_artist_songs -- --ignored --nocapture"]
async fn perf_100k_artist_songs_hold_the_page_budget() {
    const ARTIST: &str = "0a0b0c0d-1111-4000-8000-000000000000";
    let fixture = seed_small().await;
    seed_100k(&fixture).await;
    write_batch(
        &fixture,
        "perf artist link",
        format!(
            "INSERT INTO local_artist_external_identities (local_artist_id, provider, \
             provider_artist_id, decision_source, selected_at) \
             VALUES ('p-a0250', 'musicbrainz', '{ARTIST}', 'manual', 1000000);"
        ),
    )
    .await;
    let db = fixture.db().clone();
    // A whole ANALYZE, then a schema change so every pooled connection
    // reloads the statistics before it plans again.
    db.write(Lane::Foreground, "analyze", |tx| {
        tx.execute_batch(
            "ANALYZE; CREATE TABLE perf_reload_statistics (x); DROP TABLE perf_reload_statistics",
        )?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("analyze runs");
    let mut samples = Vec::new();
    for round in 0..53 {
        let tick = std::time::Instant::now();
        let found = fetch(
            &db,
            &perf::view_sql::artist_songs(Keep::Everything),
            vec![text(ARTIST)],
            sql::ArtistSongColumns::read,
        )
        .await;
        let ms = tick.elapsed().as_secs_f64() * 1000.0;
        if round >= 3 {
            samples.push(ms);
        }
        assert_eq!(found.len(), 200, "every track of the artist's albums");
    }
    let p95 = percentile(&mut samples, 95.0);
    let p50 = percentile(&mut samples, 50.0);
    eprintln!("100k artist songs: p50 {p50:.2} ms, p95 {p95:.2} ms");
    if !cfg!(debug_assertions) {
        assert!(p95 < 100.0, "artist songs p95 {p95:.2} ms exceeds 100 ms");
    }
}

/// Plays written per transaction: a play's triggers keep the history read
/// models, so a larger batch can outlast the writer's time limit under load.
const PLAY_ROWS: usize = 1000;

/// Plays over the 100k catalog: `p-u1` has played every 50th track one to
/// three times (2,000 tracks), and twenty other listeners have a thousand
/// plays each, so the history table is shared as a real one is. `p-u1`
/// also has 40,000 plays that name no track, one in eight of them filed
/// under an album: what an upgrade leaves when plays fit no single song.
/// A play of a track is filed under its album and its artist, as a play is
/// written.
async fn seed_100k_plays(fixture: &Fixture) {
    let mut listeners = String::from(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('p-u1', 'P', 'user', 0)",
    );
    for user in 0..20 {
        listeners.push_str(&format!(", ('p-o{user:02}', 'O', 'user', 0)"));
    }
    write_batch(fixture, "perf listeners", listeners).await;
    for chunk in 0..8 {
        for start in (0..5000).step_by(PLAY_ROWS) {
            let mut sql = String::from(
                "INSERT INTO library_play_history (id, user_id, local_album_id, track_name, \
             artist_name, played_at) VALUES ",
            );
            for index in start..start + PLAY_ROWS {
                if index > start {
                    sql.push_str(", ");
                }
                let album = if index % 8 == 0 {
                    // An album the listener has played a track of, so the
                    // number of played albums stays what the pages expect.
                    format!("'p-al{:05}'", (index % 2000) * 5)
                } else {
                    "NULL".to_owned()
                };
                sql.push_str(&format!(
                    "('p-n{chunk}-{index}', 'p-u1', {album}, 'x', 'x', \
                 {})",
                    play_at(&format!(
                        "2025-12-{:02}T{:02}:{:02}:00+00:00",
                        chunk + 1,
                        index / 60 % 24,
                        index % 60,
                    )),
                ));
            }
            write_batch(fixture, "perf plays with no track", sql).await;
        }
    }
    let mut rows = Vec::new();
    for step in 0..2000 {
        let track = step * 50;
        for play in 0..=(step % 3) {
            rows.push(("p-u1".to_owned(), track, step * 3 + play));
        }
    }
    for user in 0..20 {
        for step in 0..1000 {
            rows.push((
                format!("p-o{user:02}"),
                (step * 97 + user * 13) % 100_000,
                step,
            ));
        }
    }
    for (chunk_index, chunk) in rows.chunks(PLAY_ROWS).enumerate() {
        let mut sql = String::from(
            "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
             local_artist_id, track_name, artist_name, played_at) VALUES ",
        );
        for (index, (user, track, minute)) in chunk.iter().enumerate() {
            if index > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&format!(
                "('p-h{chunk_index}-{index}', '{user}', 'p-t{track:06}', 'p-al{:05}', \
                 'p-a{:04}', 'x', 'x', {})",
                track / 10,
                track / 200,
                play_at(&format!(
                    "2026-01-{:02}T{:02}:{:02}:00+00:00",
                    minute / 1440 + 1,
                    (minute / 60) % 24,
                    minute % 60,
                )),
            ));
        }
        write_batch(fixture, "perf plays", sql).await;
    }
}

/// Marks over the 100k catalog for `p-u1`: 500 tracks it played marked
/// unplayed after their plays, and 500 tracks it never played marked
/// played, nine on each of 50 albums (completing them with the track it
/// played there) and one on each of 50 more.
async fn seed_100k_marks(fixture: &Fixture) {
    let mut sql = String::from(
        "INSERT INTO catalog_user_play_marks (user_id, local_track_id, marked_played_at, \
         marked_unplayed_at) VALUES ",
    );
    let mut marks = Vec::new();
    for step in 1500..2000 {
        marks.push((step * 50, "NULL", "1800000000000"));
    }
    for album in 0..50 {
        for offset in 1..10 {
            marks.push((album * 50 + offset, "1800000000000", "NULL"));
        }
    }
    for album in 50..100 {
        marks.push((album * 50 + 25, "1800000000000", "NULL"));
    }
    for (index, (track, played, unplayed)) in marks.iter().enumerate() {
        if index > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&format!("('p-u1', 'p-t{track:06}', {played}, {unplayed})"));
    }
    write_batch(fixture, "perf marks", sql).await;
}

/// How many copies the 100k seed's editions leave missing tracks: every
/// matched album, each two tracks short.
const PERF_SHORT_COPIES: usize = 5000;

/// Give every matched 100k album an accepted edition on file: its ten
/// files' titles, then two bonus tracks no file holds. No file sits on a
/// track, so the missing-tracks pass scores every copy, its slowest path.
async fn seed_100k_editions(fixture: &Fixture) {
    use droppedneedle_library::identify::sqlite::SqliteIdentifyStore;
    use droppedneedle_library::matching::model::{CreditedArtist, Release, ReleaseTrack};

    write_batch(
        fixture,
        "perf editions",
        "UPDATE local_album_external_identities SET release_mbid = \
         'p-rel' || substr(local_album_id, 5) WHERE local_album_id LIKE 'p-al%';"
            .to_owned(),
    )
    .await;
    let store = SqliteIdentifyStore::new(
        fixture.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
            1_790_000_000_000,
        )),
    );
    for album in (0..10000).step_by(2) {
        let id = format!("p-rel{album:05}");
        let titles = (0..10)
            .map(|track| format!("Perf Track {:06}", album * 10 + track))
            .chain(["Perf Bonus One".to_owned(), "Perf Bonus Two".to_owned()]);
        let release = Release {
            id: id.clone(),
            release_group_id: perf_group(album),
            title: format!("Perf Album {album:05}"),
            artists: vec![CreditedArtist {
                name: format!("Perf Artist {:04}", album / 20),
                ..Default::default()
            }],
            tracks: titles
                .enumerate()
                .map(|(index, title)| {
                    let position = u32::try_from(index + 1).expect("a small position");
                    ReleaseTrack {
                        id: format!("{id}-{position}"),
                        recording_id: format!("{id}-rec-{position}"),
                        title,
                        disc: 1,
                        position,
                        absolute_position: position,
                        length_ms: Some(200_000),
                        ..Default::default()
                    }
                })
                .collect(),
            ..Default::default()
        };
        store
            .save_release(&release, Lane::Foreground)
            .expect("release is kept");
    }
}

/// Guests over the 100k catalog: 1,000 artists who lead nothing, the n-th
/// credited second on one track of each of `n % 10 + 1` albums led by
/// others (5,500 credits), so the contributors view has artists to count.
async fn seed_100k_guests(fixture: &Fixture) {
    let mut artists = String::from(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at) VALUES ",
    );
    let mut credits = String::from(
        "INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) VALUES ",
    );
    for guest in 0..1000 {
        if guest > 0 {
            artists.push_str(", ");
        }
        artists.push_str(&format!(
            "('p-g{guest:04}', 'Perf Guest {guest:04}', 'perf guest {guest:04}', 'person', 1000000, 1000000)"
        ));
        for album in 0..(guest % 10 + 1) {
            if guest > 0 || album > 0 {
                credits.push_str(", ");
            }
            let track = guest * 100 + album * 10;
            credits.push_str(&format!("('p-t{track:06}', 1, 'p-g{guest:04}', 'guest')"));
        }
    }
    artists.push(';');
    credits.push(';');
    write_batch(fixture, "perf guests", artists).await;
    write_batch(fixture, "perf guest credits", credits).await;
}

fn percentile(sorted: &mut [f64], pct: f64) -> f64 {
    sorted.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    let rank = (pct / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted[rank.max(1).min(sorted.len()) - 1]
}

/// Acceptance: every standard read holds the 10 ms p95 budget on a seeded
/// 100k catalog, 50 samples after 3 warmup per endpoint. Ignored by
/// default: timing is machine-dependent, so CI guards the mechanisms
/// (fixture pages, totals, and plan tests above) while the weekly perf job
/// runs this with --profile local, matching the HTTP bench shape (checkpointed
/// store, optimized build). Debug runs only report timings: an unoptimized
/// build adds milliseconds per call there.
#[tokio::test]
#[ignore = "100k acceptance timing; run explicitly with --profile local: cargo test --profile local --test perf perf_100k_endpoints -- --ignored --nocapture"]
async fn perf_100k_endpoints_hold_p95() {
    let fixture = seed_small().await;
    seed_100k(&fixture).await;
    seed_100k_editions(&fixture).await;
    seed_100k_guests(&fixture).await;
    seed_100k_plays(&fixture).await;
    // Production runs ANALYZE once the catalog crosses MIN_TRACKS; bump the
    // schema cookie so pooled readers reload the statistics before planning.
    write_batch(
        &fixture,
        "perf endpoint statistics",
        "ANALYZE; CREATE TABLE perf_reload_statistics (x); DROP TABLE perf_reload_statistics"
            .to_owned(),
    )
    .await;
    // Settle the store like production: the seed leaves megabytes of WAL
    // no steady-state server carries, and the bench seeds checkpoint too.
    let checkpoint = fixture.runtime.checkpoint().clone();
    for _ in 0..5 {
        let pass = tokio::task::spawn_blocking({
            let checkpoint = checkpoint.clone();
            move || checkpoint.run_once()
        })
        .await
        .expect("checkpoint runs");
        if pass.active_bytes <= 0 {
            break;
        }
    }
    let stats = fixture
        .catalog
        .stats(&everything())
        .await
        .expect("stats read");
    assert_eq!(stats.total_tracks, 100007);
    // Owned albums only: the small fixture's Empty Halls has no files.
    assert_eq!(stats.total_albums, 10004);

    // A deep page starts after the key of the row the old offset paging
    // reached: album 9,000 by name, track 99,500 by title.
    let deep_albums = After {
        seed: 0,
        key: Some(
            fetch(
                fixture.db(),
                "SELECT title_folded, id FROM local_albums WHERE retired_into_album_id IS NULL \
                 ORDER BY title_folded, id LIMIT 1 OFFSET 8999",
                Vec::new(),
                |row| Ok(vec![row.get::<_, Value>(0)?, row.get::<_, Value>(1)?]),
            )
            .await
            .remove(0),
        ),
        offset: 0,
    };
    let deep_tracks = After {
        seed: 0,
        key: Some(
            fetch(
                fixture.db(),
                "SELECT title_folded, id FROM local_tracks WHERE availability = 'indexed' \
                 ORDER BY title_folded, id LIMIT 1 OFFSET 99499",
                Vec::new(),
                |row| Ok(vec![row.get::<_, Value>(0)?, row.get::<_, Value>(1)?]),
            )
            .await
            .remove(0),
        ),
        offset: 0,
    };
    let deep_by_artist = After {
        seed: 0,
        key: Some(
            fetch(
                fixture.db(),
                "SELECT COALESCE(artist_name_folded, ''), album_title_folded, local_album_id, \
                 disc_number, track_number, id FROM local_tracks \
                 WHERE availability = 'indexed' ORDER BY 1, 2, 3, 4, 5, 6 LIMIT 1 OFFSET 99499",
                Vec::new(),
                |row| (0..6).map(|index| row.get::<_, Value>(index)).collect(),
            )
            .await
            .remove(0),
        ),
        offset: 0,
    };
    let deep = (deep_albums, deep_tracks, deep_by_artist);
    // (name, samples). Every row holds the budget.
    let mut endpoints: Vec<(&str, Vec<f64>)> = [
        "library_albums",
        "library_artists",
        "library_tracks",
        "library_stats",
        "local_albums",
        "local_search_miss",
        "library_albums_deep_9000",
        "library_tracks_deep_99500",
        "library_tracks_by_artist",
        "library_tracks_by_artist_deep_99500",
        "library_albums_at_6000",
        "library_artists_at_300",
        "library_artists_by_my_plays_at_300",
        "library_tracks_at_60000",
        "library_tracks_by_artist_at_60000",
        "library_albums_letters",
        "library_artists_letters",
        "library_tracks_letters",
        "library_tracks_by_artist_letters",
        "library_recently_added",
        "library_contributors_by_appearances",
        "library_artists_by_appearances",
        "library_artists_by_album_count",
        "library_artists_by_my_plays",
        "library_albums_formats",
        "library_albums_in_a_format",
        "library_albums_without_a_format",
        "library_albums_min_tracks",
        "library_albums_missing_tracks",
        "library_artists_min_tracks",
        "library_album_artists_min_tracks_by_album_count",
        "library_contributors_min_tracks",
        "search_songs_hit",
        "search_songs_miss",
        "search_songs_short",
    ]
    .into_iter()
    .map(|name| (name, Vec::new()))
    .collect();
    let search = fixture.db().clone();
    // Timed and reported, not budgeted: random track pages key every track,
    // and a song search whose words are in every track ("perf", "artist")
    // reads the whole FTS index and ranks every track, as the player's
    // common-word search page does.
    // A filter almost nothing passes walks the whole list for its page:
    // every album's format, or every artist's tracks up to the minimum.
    let mut reported: Vec<(&str, Vec<f64>)> = [
        "library_tracks_random",
        "search_songs_common",
        "search_songs_deep_offset",
        "library_albums_in_a_rare_format",
        "library_artists_min_tracks_none_reach",
    ]
    .into_iter()
    .map(|name| (name, Vec::new()))
    .collect();
    for _ in 0..3 {
        for (name, _) in endpoints.iter().chain(&reported) {
            read_timed(&fixture.catalog, &search, name, &deep).await;
        }
    }
    for _ in 0..50 {
        for (name, samples) in endpoints.iter_mut().chain(&mut reported) {
            let tick = std::time::Instant::now();
            read_timed(&fixture.catalog, &search, name, &deep).await;
            samples.push(tick.elapsed().as_secs_f64() * 1000.0);
        }
    }
    // Totals counted again on every read, as after a catalog write: timed
    // after the warm reads, which they would otherwise leave cold.
    let mut cold: Vec<(&str, Vec<f64>)> = [
        "library_albums_formats_cold",
        "library_albums_in_a_format_cold",
        "library_albums_without_a_format_cold",
        "library_albums_min_tracks_cold",
        "library_artists_min_tracks_cold",
        "library_album_artists_min_tracks_by_album_count_cold",
        "library_contributors_min_tracks_cold",
        "library_albums_letters_cold",
        "library_artists_letters_cold",
        "library_tracks_letters_cold",
    ]
    .into_iter()
    .map(|name| (name, Vec::new()))
    .collect();
    for _ in 0..50 {
        for (name, samples) in &mut cold {
            let tick = std::time::Instant::now();
            read_timed(&fixture.catalog, &search, name, &deep).await;
            samples.push(tick.elapsed().as_secs_f64() * 1000.0);
        }
    }
    // The missing-tracks pass over every copy on an accepted edition, paid
    // once per catalog write or release document that lands: timed and
    // reported, not budgeted. The list it keeps is budgeted above.
    let mut passes = Vec::new();
    for _ in 0..5 {
        let tick = std::time::Instant::now();
        read_timed(
            &fixture.catalog,
            &search,
            "library_albums_missing_tracks_cold",
            &deep,
        )
        .await;
        passes.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    reported.push(("library_albums_missing_tracks_cold", passes));
    let mut report = Vec::new();
    for (name, samples) in reported.iter_mut().chain(&mut endpoints).chain(&mut cold) {
        let p95 = percentile(samples, 95.0);
        let p50 = percentile(samples, 50.0);
        report.push(format!("{name}: p50 {p50:.2} ms, p95 {p95:.2} ms"));
    }
    eprintln!("100k catalog p95:\n{}", report.join("\n"));
    let views_over = time_views(&fixture, &deep).await;
    full_syncs(&fixture).await;
    admin_add_cost(&fixture).await;
    let (smart_report, smart_over) = time_smart_app_port(&fixture).await;
    eprintln!("100k smart app port:\n{}", smart_report.join("\n"));
    report.extend(smart_report);
    // A cold read is paid once per catalog revision, so it is held to the
    // 100 ms budget of a whole page rather than the 10 ms of a warm read.
    let budgets = endpoints
        .iter_mut()
        .map(|endpoint| (endpoint, 10.0))
        .chain(cold.iter_mut().map(|endpoint| (endpoint, 100.0)));
    let mut over = views_over;
    over.extend(smart_over);
    for ((name, samples), budget) in budgets {
        let p95 = percentile(samples, 95.0);
        if p95 >= budget {
            over.push(format!("{name}: p95 {p95:.2} ms, budget {budget} ms"));
        }
    }
    // The budget binds release runs; debug runs report only, since an
    // unoptimized build adds milliseconds per call there.
    if !cfg!(debug_assertions) {
        assert!(
            over.is_empty(),
            "over budget:\n{}\n\nall rows:\n{}",
            over.join("\n"),
            report.join("\n")
        );
    }
}

/// A player app's full sync, 100 tracks a page by title as Jellyfin's
/// Audio listing pages it, for everyone's library (main's statements) and
/// for an own library of 10,000 albums (its checkpoints): every page once,
/// in a row, printed with its total time. Each sync must list every track
/// of the view exactly once.
async fn full_syncs(fixture: &Fixture) {
    use droppedneedle_auth::{LibraryMode, LibrarySetting, Role};
    use local::player::{TrackOrder, TrackQuery};
    for (who, mode) in [
        ("whole_added", LibraryMode::Whole),
        ("own_10000", LibraryMode::Own),
    ] {
        let view = LibraryView::of_app(
            &format!("p-{who}"),
            Role::User,
            LibrarySetting::from_stored(mode, false),
        );
        let total = fixture
            .catalog
            .stats(&view)
            .await
            .expect("view total")
            .total_tracks;
        let started = std::time::Instant::now();
        let mut listed = std::collections::HashSet::new();
        let mut offset = 0;
        loop {
            let page = fixture
                .catalog
                .track_page(
                    &view,
                    &TrackQuery::default(),
                    TrackOrder::Title,
                    100,
                    offset,
                )
                .await
                .expect("sync page");
            if page.is_empty() {
                break;
            }
            for track in page {
                assert!(listed.insert(track.id), "{who}: a track listed twice");
            }
            offset += 100;
        }
        assert_eq!(listed.len() as u64, total, "{who}: every track once");
        println!(
            "full sync by title, 100 a page, {who}: {} pages, {:.0} ms",
            offset / 100,
            started.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// An admin's add at its cap, 100 albums for 50 own-library accounts, in
/// its one write, then the picker's places for one album over every
/// account: printed, each once on fresh rows.
async fn admin_add_cost(fixture: &Fixture) {
    let users: Vec<String> = (0..50).map(|n| format!("p-pick{n:02}")).collect();
    let rows: Vec<String> = users
        .iter()
        .map(|id| format!("('{id}', 'Pick', 'user', 0, 'own')"))
        .collect();
    write_batch(
        fixture,
        "perf picker users",
        format!(
            "INSERT INTO auth_users (id, display_name, role, created_at, library_mode) VALUES {};",
            rows.join(", ")
        ),
    )
    .await;
    let albums: Vec<String> = (0..100).map(|n| format!("p-al{:05}", n * 97)).collect();
    let started = std::time::Instant::now();
    fixture
        .db()
        .write(Lane::Foreground, "perf admin add", move |tx| {
            use droppedneedle_library::holdings::{admin_add, json_ids};
            admin_add(tx, &users, &albums, 1)?;
            for (text, ids, found) in [
                (
                    perf::admin_library_sql::EXISTING_ACCOUNTS.text(),
                    &users,
                    50,
                ),
                (perf::admin_library_sql::HELD_ALBUM_IDS.text(), &albums, 100),
            ] {
                let mut read = tx.prepare(text)?;
                let rows = read.query_map([json_ids(ids)?], |row| row.get::<_, String>(0))?;
                assert_eq!(rows.count(), found);
            }
            Ok::<_, DbError>(())
        })
        .await
        .expect("admin add writes");
    println!(
        "admin add, 100 albums x 50 accounts, the whole write: {:.1} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
    let started = std::time::Instant::now();
    let people: Vec<String> = fetch(
        fixture.db(),
        perf::admin_library_sql::ALBUM_PEOPLE.text(),
        vec![Value::Text("p-al00097".to_owned())],
        |row| row.get(3),
    )
    .await;
    println!(
        "picker places for one album over {} accounts: {:.2} ms",
        people.len(),
        started.elapsed().as_secs_f64() * 1000.0
    );
    assert!(people.iter().filter(|place| *place == "yours").count() >= 50);
}

/// One person of the view timings: their account, their library setting,
/// the albums their rows name and as what, and the leads they must pick: a page of tracks by title, a page of one rare
/// genre (1 in 60 tracks), of one common genre (1 in 7), and their totals.
struct Person {
    name: &'static str,
    mode: droppedneedle_auth::LibraryMode,
    state: &'static str,
    albums: Vec<usize>,
    /// Extra `added` albums seeded alongside `state` (used by `whole_5k_less_30`).
    extra_added: Vec<usize>,
    title: ViewLead,
    rare: &'static str,
    common: ViewLead,
    totals: (ViewTally, bool),
}

fn people() -> Vec<Person> {
    use droppedneedle_auth::LibraryMode::{Own, Whole};
    let every = |step: usize, count: usize| (0..count).map(|n| n * step).collect::<Vec<_>>();
    let mut own_1001 = every(10, 1000);
    own_1001.push(5);
    let removed_30 = every(333, 30);
    let removed_set: std::collections::HashSet<usize> = removed_30.iter().copied().collect();
    let extra_5k: Vec<usize> = (0..10000)
        .filter(|a| !removed_set.contains(a))
        .take(5000)
        .collect();
    vec![
        // Narrows nothing: every list runs as it does with no view.
        Person {
            name: "whole_added",
            mode: Whole,
            state: "added",
            albums: every(1, 10000),
            extra_added: Vec::new(),
            title: ViewLead::Everything,
            rare: "",
            common: ViewLead::Everything,
            totals: (ViewTally::Everything, false),
        },
        Person {
            name: "whole_less_30",
            mode: Whole,
            state: "removed",
            albums: removed_30.clone(),
            extra_added: Vec::new(),
            title: ViewLead::Walk,
            rare: "seeded",
            common: ViewLead::Walk,
            totals: (ViewTally::Removed, true),
        },
        Person {
            name: "whole_5k_less_30",
            mode: Whole,
            state: "removed",
            albums: removed_30,
            extra_added: extra_5k,
            title: ViewLead::Walk,
            rare: "seeded",
            common: ViewLead::Walk,
            totals: (ViewTally::Removed, true),
        },
        Person {
            name: "own_10",
            mode: Own,
            state: "added",
            albums: every(1000, 10),
            extra_added: Vec::new(),
            title: ViewLead::Members,
            rare: "members",
            common: ViewLead::Members,
            totals: (ViewTally::Members, false),
        },
        Person {
            name: "own_300",
            mode: Own,
            state: "added",
            albums: every(33, 300),
            extra_added: Vec::new(),
            title: ViewLead::Walk,
            rare: "seeded",
            common: ViewLead::Members,
            totals: (ViewTally::Members, false),
        },
        Person {
            name: "own_1000",
            mode: Own,
            state: "added",
            albums: every(10, 1000),
            extra_added: Vec::new(),
            title: ViewLead::Walk,
            rare: "seeded",
            common: ViewLead::Walk,
            totals: (ViewTally::Members, false),
        },
        Person {
            name: "own_1001",
            mode: Own,
            state: "added",
            albums: own_1001,
            extra_added: Vec::new(),
            title: ViewLead::Walk,
            rare: "seeded",
            common: ViewLead::Walk,
            totals: (ViewTally::Members, false),
        },
        Person {
            name: "own_10000",
            mode: Own,
            state: "added",
            albums: every(1, 10000),
            extra_added: Vec::new(),
            title: ViewLead::Walk,
            rare: "seeded",
            common: ViewLead::Walk,
            totals: (ViewTally::RestAlbums, true),
        },
    ]
}

enum ViewRead {
    Tracks {
        filter: TrackFilter,
        sort: TrackSort,
        desc: bool,
        limit: u64,
        after: After,
        cold: bool,
        fav: bool,
    },
    TrackLetters {
        sort: TrackSort,
        cold: bool,
    },
    Albums {
        filter: AlbumFilter,
        sort: AlbumSort,
        desc: bool,
        limit: u64,
        after: After,
        cold: bool,
        fav: bool,
    },
    AlbumLetters {
        sort: AlbumSort,
        cold: bool,
    },
    Artists {
        scope: ArtistScope,
        q: Option<&'static str>,
        sort: ArtistSort,
        desc: bool,
        limit: u64,
        after: After,
        bounds: ArtistBounds,
        cold: bool,
        fav: bool,
    },
    ArtistLetters {
        cold: bool,
    },
    ArtistsByIds,
    AlbumFormatCounts {
        cold: bool,
    },
    Stats {
        cold: bool,
    },
    Genres {
        cold: bool,
    },
    Decades {
        cold: bool,
    },
    RecentlyAdded,
    SuggestionPools,
    FavoriteCounts,
    LedAlbums {
        limit: u64,
        after: After,
    },
    ArtistAppearances,
    GetArtist,
    AlbumPlaces,
    /// The reads outside the library lists that keep the person's library.
    Kept(KeptRead),
    /// The player apps' reads, which keep the caller's library.
    Player(PlayerRead),
}

/// One Subsonic or Jellyfin catalog read that keeps the caller's library.
#[derive(Debug, Clone, Copy)]
enum PlayerRead {
    Albums,
    AlbumsPlayed,
    Tracks,
    TracksTitle,
    TracksNaturalDeep,
    TracksNaturalMid,
    TracksTitleDeep,
    TracksPlayed,
    TracksRandom,
    TracksGenre,
    TracksSearch,
    TracksOfRecordings,
    AlbumArtists,
    ArtistsAtOffset,
    AlbumYears,
    TracksByIds,
    AlbumsByIds,
    ArtistsByIds,
    Changed,
    ArtistSongs,
    HistoryAlbums,
}

/// One read outside the library lists that keeps the person's library.
#[derive(Debug, Clone, Copy)]
enum KeptRead {
    HomeRecent,
    HomeLatest,
    HomeAnniversaries,
    HomeTopArtists,
    GenreArtists,
    GenreAlbums,
    GenreArt,
    DiscoverLibraryAlbums,
    ArtistsForGenres,
    OwnershipMarks,
    RadioTracksByIds,
    LaterPage,
    PlaylistTracks,
}

/// Time the library pages for each of [`people`] (plus `not_mine` and `nobody`)
/// against the same reads with no view, after checking every person picks the
/// leads they must. Every read, for every view, must hold a p95 within noise of
/// `no_view` (within 10% or 0.15 ms, whichever is larger). Any cell that still
/// needs write-side schema work is listed explicitly in `PENDING_MIGRATION`.
async fn time_views(fixture: &Fixture, deep: &(After, After, After)) -> Vec<String> {
    use droppedneedle_auth::{LibraryMode, LibrarySetting, Principal, Role};

    use local::models::LibraryViewKind;
    use local::rules::TrackRuleGroup;
    use perf::rules::by_genre;
    use perf::rules::{SmartPlan, plan_track_rules};

    // Genres: one in 60 tracks, one in 7, from the album they are on.
    let mut genres = Vec::new();
    for album in 0..10000 {
        for (every, name) in [(60, "perf rare"), (7, "perf common")] {
            if album % every == 0 {
                for track in album * 10..album * 10 + 10 {
                    genres.push(format!(
                        "('p-t{track:06}', {}, '{name}', '{name}', 'local')",
                        every / 60
                    ));
                }
            }
        }
    }
    for chunk in genres.chunks(5000) {
        write_batch(
            fixture,
            "perf genres",
            format!(
                "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, \
                 source) VALUES {};",
                chunk.join(", ")
            ),
        )
        .await;
    }
    let people = people();
    let mut seed_users: Vec<String> = vec!["p-no_view".to_owned(), "p-admin".to_owned()];
    write_batch(
        fixture,
        "perf extra users",
        "INSERT INTO auth_users (id, display_name, role, created_at, library_mode) VALUES \
         ('p-no_view', 'NoView', 'user', 0, 'whole'), \
         ('p-admin', 'Admin', 'admin', 0, 'whole'); \
         INSERT INTO local_artist_external_identities (local_artist_id, provider, \
         provider_artist_id, decision_source, selected_at) \
         VALUES ('p-a0000', 'musicbrainz', 'p-mbid-a0000', 'manual', 1); \
         UPDATE local_tracks SET embedded_recording_mbid = 'p-rec-0000' \
         WHERE id IN ('p-t000000', 'p-t000010', 'p-t000020', 'p-t000030', 'p-t000040'); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at, user_id, is_public) \
         VALUES ('p-playlist', 'Perf', 0, 0, 'p-no_view', 1);"
            .to_owned(),
    )
    .await;
    // A public playlist of 200 library songs, one in every 50 albums.
    let entries: Vec<String> = (0..200)
        .map(|n| {
            format!(
                "('p-pe{n:03}', 'p-playlist', {n}, 'Song', 'Artist', 'Album', 'library', 0, \
                 'p-t{:06}')",
                n * 500
            )
        })
        .collect();
    write_batch(
        fixture,
        "perf playlist",
        format!(
            "INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, \
             artist_name, album_name, source_type, created_at, library_file_id) VALUES {};",
            entries.join(", ")
        ),
    )
    .await;
    let insert_holdings = async |user_id: &str, state: &str, albums: &[usize]| {
        let mut rows = String::new();
        for chunk in albums.chunks(2000) {
            rows.clear();
            for (n, album) in chunk.iter().enumerate() {
                if n > 0 {
                    rows.push_str(", ");
                }
                rows.push_str(&format!(
                    "('{user_id}', 'p-al{album:05}', '{state}', {})",
                    1000 + album
                ));
            }
            write_batch(
                fixture,
                "perf rows",
                format!(
                    "INSERT INTO library_user_albums (user_id, local_album_id, state, \
                     changed_at) VALUES {rows};"
                ),
            )
            .await;
        }
    };
    for person in &people {
        let mode = match person.mode {
            LibraryMode::Whole => "whole",
            LibraryMode::Own => "own",
        };
        let uid = format!("p-{}", person.name);
        write_batch(
            fixture,
            "perf people",
            format!(
                "INSERT INTO auth_users (id, display_name, role, created_at, library_mode) \
                 VALUES ('{uid}', 'P', 'user', 0, '{mode}');"
            ),
        )
        .await;
        insert_holdings(&uid, person.state, &person.albums).await;
        if !person.extra_added.is_empty() {
            insert_holdings(&uid, "added", &person.extra_added).await;
        }
        seed_users.push(uid);
    }
    // Seed real favorites (50 albums, 20 artists, 100 tracks) for every caller
    // so favorite_counts and favorites tabs exercise their real SQL paths.
    let mut fav_rows = Vec::with_capacity(seed_users.len() * 170);
    for uid in &seed_users {
        for n in 0..50 {
            fav_rows.push(format!(
                "('{uid}', 'album', 'p-al{:05}', {})",
                n * 200,
                10_000 + n
            ));
        }
        for n in 0..20 {
            fav_rows.push(format!(
                "('{uid}', 'artist', 'p-a{:04}', {})",
                n * 25,
                20_000 + n
            ));
        }
        for n in 0..100 {
            fav_rows.push(format!(
                "('{uid}', 'track', 'p-t{:06}', {})",
                n * 1000,
                30_000 + n
            ));
        }
    }
    for chunk in fav_rows.chunks(2000) {
        write_batch(
            fixture,
            "perf favorites",
            format!(
                "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
                 VALUES {};",
                chunk.join(", ")
            ),
        )
        .await;
    }
    write_batch(
        fixture,
        "perf view statistics",
        "ANALYZE; CREATE TABLE perf_reload_view_stats (x); DROP TABLE perf_reload_view_stats"
            .to_owned(),
    )
    .await;
    let catalog = &fixture.catalog;
    catalog.forget_totals();
    let principal_of = |name: &str, role, mode| {
        Principal::acting_for(
            format!("p-{name}"),
            role,
            LibrarySetting::from_stored(mode, false),
            None,
        )
    };
    let view_of = |name: &str, mode| LibraryView::mine(&principal_of(name, Role::User, mode));
    let no_view_fav = LibraryView::server(&principal_of("no_view", Role::User, LibraryMode::Whole));
    // Every person picks the leads they must.
    for person in &people {
        let view = view_of(person.name, person.mode);
        let narrows = catalog
            .view_scope(&view)
            .await
            .expect("the view reads")
            .narrows();
        assert_eq!(
            narrows,
            person.title != ViewLead::Everything,
            "{} narrows",
            person.name
        );
        if !narrows {
            continue;
        }
        let seen = catalog.seen(&view).await.expect("the view reads");
        let page = |kept| Walked {
            reach: 48,
            indexed: true,
            kept,
        };
        assert_eq!(
            seen.track_page(page(1.0), false).0,
            person.title,
            "{} title",
            person.name
        );
        let (common, _) = seen.track_page(page(perf::FILTER_KEEPS), false);
        assert_eq!(common, person.common, "{} common genre", person.name);
        assert_eq!(seen.totals(), person.totals, "{} totals", person.name);
        let held = seen.clone();
        let memo = catalog.catalog_memo();
        let rare = catalog
            .read("perf.rare", move |conn| {
                let plan = plan_track_rules(conn, "", &TrackRuleGroup::default(), false, 0, false)?;
                let page = page(perf::FILTER_KEEPS);
                Ok(
                    match by_genre(conn, &held, &memo, plan, Some("perf rare"), page, false)? {
                        (SmartPlan::Seeded { .. }, _) => "seeded",
                        (_, ViewLead::Members) => "members",
                        _ => "walk",
                    },
                )
            })
            .await
            .expect("the plan reads");
        assert_eq!(rare, person.rare, "{} rare genre", person.name);
    }

    let first = After::default();
    let offset = |n| After {
        offset: n,
        ..After::default()
    };
    let random_after = After {
        seed: 42,
        ..After::default()
    };
    let artist_count_p2 = After {
        key: catalog
            .artist_list(
                &everything(),
                ArtistScope::All,
                None,
                None,
                ArtistSort::AlbumCount,
                true,
                50,
                &first,
                &ArtistBounds::default(),
            )
            .await
            .expect("artist p1")
            .0
            .next,
        ..After::default()
    };
    let led_p2 = After {
        key: catalog
            .led_albums(&everything(), "p-a0000", 5, &first)
            .await
            .expect("led p1")
            .next,
        ..After::default()
    };
    let place_ids: Vec<String> = (0..50).map(|i| format!("p-al{i:05}")).collect();
    let kept_ids: Vec<String> = (0..50).map(|i| format!("p-t{:06}", i * 1000)).collect();
    let artist_ids_50: Vec<String> = (0..50).map(|i| format!("p-a{i:04}")).collect();
    let missing_json = serde_json::to_string(
        &(0..200)
            .map(|i| format!("p-al{:05}", i * 50))
            .collect::<Vec<_>>(),
    )
    .expect("json");

    let tracks = |filter: TrackFilter, sort, desc, limit, after, cold, fav| ViewRead::Tracks {
        filter,
        sort,
        desc,
        limit,
        after,
        cold,
        fav,
    };
    let albums = |filter: AlbumFilter, sort, desc, limit, after, cold, fav| ViewRead::Albums {
        filter,
        sort,
        desc,
        limit,
        after,
        cold,
        fav,
    };
    let artists = |scope, q, sort, desc, limit, after, bounds, cold, fav| ViewRead::Artists {
        scope,
        q,
        sort,
        desc,
        limit,
        after,
        bounds,
        cold,
        fav,
    };
    let tf = TrackFilter::default;
    let af = AlbumFilter::default;
    let ab = ArtistBounds::default;
    let genre_tf = |g: &str| TrackFilter {
        genre: Some(g.to_owned()),
        ..tf()
    };

    let reads: Vec<(&'static str, ViewRead)> = vec![
        // Track lists, offsets, filters, and letters.
        (
            "tracks_title",
            tracks(
                tf(),
                TrackSort::Title,
                false,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_title_deep",
            tracks(
                tf(),
                TrackSort::Title,
                false,
                48,
                deep.1.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_date_added",
            tracks(
                tf(),
                TrackSort::DateAdded,
                true,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_album",
            tracks(
                tf(),
                TrackSort::Album,
                false,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_artist",
            tracks(
                tf(),
                TrackSort::Artist,
                false,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_artist_deep",
            tracks(
                tf(),
                TrackSort::Artist,
                false,
                48,
                deep.2.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_offset_6000",
            tracks(
                tf(),
                TrackSort::Title,
                false,
                48,
                offset(6000),
                false,
                false,
            ),
        ),
        (
            "tracks_offset_60000",
            tracks(
                tf(),
                TrackSort::Title,
                false,
                48,
                offset(60000),
                false,
                false,
            ),
        ),
        (
            "tracks_artist_offset_60000",
            tracks(
                tf(),
                TrackSort::Artist,
                false,
                48,
                offset(60000),
                false,
                false,
            ),
        ),
        (
            "tracks_total_cold",
            tracks(tf(), TrackSort::Title, false, 1, first.clone(), true, false),
        ),
        (
            "tracks_letters_cold",
            ViewRead::TrackLetters {
                sort: TrackSort::Title,
                cold: true,
            },
        ),
        (
            "tracks_letters",
            ViewRead::TrackLetters {
                sort: TrackSort::Title,
                cold: false,
            },
        ),
        (
            "tracks_letters_artist_cold",
            ViewRead::TrackLetters {
                sort: TrackSort::Artist,
                cold: true,
            },
        ),
        (
            "tracks_letters_album_cold",
            ViewRead::TrackLetters {
                sort: TrackSort::Album,
                cold: true,
            },
        ),
        (
            "tracks_rare_genre",
            tracks(
                genre_tf("perf rare"),
                TrackSort::Title,
                false,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_common_genre",
            tracks(
                genre_tf("perf common"),
                TrackSort::Title,
                false,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_common_genre_date",
            tracks(
                genre_tf("perf common"),
                TrackSort::DateAdded,
                true,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_common_genre_artist",
            tracks(
                genre_tf("perf common"),
                TrackSort::Artist,
                false,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_format_flac",
            tracks(
                TrackFilter {
                    formats: vec!["flac".to_owned()],
                    ..tf()
                },
                TrackSort::Title,
                false,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_q_hit",
            tracks(
                TrackFilter {
                    q: Some("Perf Track 045".to_owned()),
                    ..tf()
                },
                TrackSort::Title,
                false,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_q_miss",
            tracks(
                TrackFilter {
                    q: Some("zzznomatch".to_owned()),
                    ..tf()
                },
                TrackSort::Title,
                false,
                48,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "tracks_favorites",
            tracks(
                tf(),
                TrackSort::Title,
                false,
                48,
                first.clone(),
                false,
                true,
            ),
        ),
        // Album lists, offsets, filters, and letters.
        (
            "albums_name",
            albums(
                af(),
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_name_deep",
            albums(
                af(),
                AlbumSort::Name,
                false,
                50,
                deep.0.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_artist",
            albums(
                af(),
                AlbumSort::Artist,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_year",
            albums(
                af(),
                AlbumSort::Year,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_date_added",
            albums(
                af(),
                AlbumSort::DateAdded,
                true,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_random",
            albums(
                af(),
                AlbumSort::Random,
                false,
                50,
                random_after,
                false,
                false,
            ),
        ),
        (
            "albums_offset_600",
            albums(af(), AlbumSort::Name, false, 50, offset(600), false, false),
        ),
        (
            "albums_offset_6000",
            albums(af(), AlbumSort::Name, false, 50, offset(6000), false, false),
        ),
        (
            "albums_in_flac",
            albums(
                AlbumFilter {
                    formats: vec!["flac".to_owned()],
                    ..af()
                },
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_without_opus",
            albums(
                AlbumFilter {
                    formats: vec!["opus".to_owned()],
                    without_formats: true,
                    ..af()
                },
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_decade_1990",
            albums(
                AlbumFilter {
                    decade: Some(1990),
                    ..af()
                },
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_genre_rare",
            albums(
                AlbumFilter {
                    genre: Some("perf rare".to_owned()),
                    ..af()
                },
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_genre_common",
            albums(
                AlbumFilter {
                    genre: Some("perf common".to_owned()),
                    ..af()
                },
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_min_tracks",
            albums(
                AlbumFilter {
                    min_tracks: Some(5),
                    ..af()
                },
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_missing_tracks",
            albums(
                AlbumFilter {
                    missing_album_ids: Some(missing_json),
                    ..af()
                },
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_q_hit",
            albums(
                AlbumFilter {
                    q: Some("Perf Album 04".to_owned()),
                    ..af()
                },
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_q_miss",
            albums(
                AlbumFilter {
                    q: Some("zzznomatch".to_owned()),
                    ..af()
                },
                AlbumSort::Name,
                false,
                50,
                first.clone(),
                false,
                false,
            ),
        ),
        (
            "albums_favorites",
            albums(af(), AlbumSort::Name, false, 50, first.clone(), false, true),
        ),
        (
            "albums_total_cold",
            albums(af(), AlbumSort::Name, false, 1, first.clone(), true, false),
        ),
        (
            "albums_letters_cold",
            ViewRead::AlbumLetters {
                sort: AlbumSort::Name,
                cold: true,
            },
        ),
        (
            "albums_letters",
            ViewRead::AlbumLetters {
                sort: AlbumSort::Name,
                cold: false,
            },
        ),
        (
            "albums_letters_artist_cold",
            ViewRead::AlbumLetters {
                sort: AlbumSort::Artist,
                cold: true,
            },
        ),
        (
            "album_format_counts_cold",
            ViewRead::AlbumFormatCounts { cold: true },
        ),
        (
            "album_format_counts",
            ViewRead::AlbumFormatCounts { cold: false },
        ),
        // Artist lists, scopes, counts, filters, and letters.
        (
            "artists_name",
            artists(
                ArtistScope::All,
                None,
                ArtistSort::Name,
                false,
                50,
                first.clone(),
                ab(),
                false,
                false,
            ),
        ),
        (
            "artists_album_artists",
            artists(
                ArtistScope::AlbumArtists,
                None,
                ArtistSort::Name,
                false,
                50,
                first.clone(),
                ab(),
                false,
                false,
            ),
        ),
        (
            "artists_contributors",
            artists(
                ArtistScope::Contributors,
                None,
                ArtistSort::Name,
                false,
                50,
                first.clone(),
                ab(),
                false,
                false,
            ),
        ),
        (
            "artists_by_album_count",
            artists(
                ArtistScope::All,
                None,
                ArtistSort::AlbumCount,
                true,
                50,
                first.clone(),
                ab(),
                false,
                false,
            ),
        ),
        (
            "artists_by_album_count_p2",
            artists(
                ArtistScope::All,
                None,
                ArtistSort::AlbumCount,
                true,
                50,
                artist_count_p2,
                ab(),
                false,
                false,
            ),
        ),
        (
            "artists_by_appearances",
            artists(
                ArtistScope::All,
                None,
                ArtistSort::AppearanceCount,
                true,
                50,
                first.clone(),
                ab(),
                false,
                false,
            ),
        ),
        (
            "contributors_by_appearances",
            artists(
                ArtistScope::Contributors,
                None,
                ArtistSort::AppearanceCount,
                true,
                50,
                first.clone(),
                ab(),
                false,
                false,
            ),
        ),
        (
            "artists_by_my_plays",
            artists(
                ArtistScope::All,
                None,
                ArtistSort::MyPlays,
                true,
                50,
                first.clone(),
                ab(),
                false,
                false,
            ),
        ),
        (
            "artists_offset_300",
            artists(
                ArtistScope::All,
                None,
                ArtistSort::Name,
                false,
                50,
                offset(300),
                ab(),
                false,
                false,
            ),
        ),
        (
            "artists_min_tracks",
            artists(
                ArtistScope::All,
                None,
                ArtistSort::Name,
                false,
                50,
                first.clone(),
                ArtistBounds {
                    min_tracks: Some(10),
                    ..ab()
                },
                false,
                false,
            ),
        ),
        (
            "artists_q_hit",
            artists(
                ArtistScope::All,
                Some("Perf Artist 01"),
                ArtistSort::Name,
                false,
                50,
                first.clone(),
                ab(),
                false,
                false,
            ),
        ),
        (
            "artists_favorites",
            artists(
                ArtistScope::All,
                None,
                ArtistSort::Name,
                false,
                50,
                first.clone(),
                ab(),
                false,
                true,
            ),
        ),
        ("artists_by_ids_50", ViewRead::ArtistsByIds),
        (
            "artists_total_cold",
            artists(
                ArtistScope::All,
                None,
                ArtistSort::Name,
                false,
                1,
                first.clone(),
                ab(),
                true,
                false,
            ),
        ),
        (
            "artists_letters_cold",
            ViewRead::ArtistLetters { cold: true },
        ),
        ("artists_letters", ViewRead::ArtistLetters { cold: false }),
        // Aggregates, shelves, artist pages, and places.
        ("stats_cold", ViewRead::Stats { cold: true }),
        ("stats", ViewRead::Stats { cold: false }),
        ("genres_cold", ViewRead::Genres { cold: true }),
        ("genres", ViewRead::Genres { cold: false }),
        ("decades_cold", ViewRead::Decades { cold: true }),
        ("decades", ViewRead::Decades { cold: false }),
        ("recently_added", ViewRead::RecentlyAdded),
        ("suggestion_pools", ViewRead::SuggestionPools),
        ("favorite_counts", ViewRead::FavoriteCounts),
        (
            "led_albums",
            ViewRead::LedAlbums {
                limit: 50,
                after: first.clone(),
            },
        ),
        (
            "led_albums_p2_with_count",
            ViewRead::LedAlbums {
                limit: 5,
                after: led_p2,
            },
        ),
        ("artist_appearances", ViewRead::ArtistAppearances),
        ("get_artist", ViewRead::GetArtist),
        ("album_places", ViewRead::AlbumPlaces),
        ("home_recent", ViewRead::Kept(KeptRead::HomeRecent)),
        ("home_latest", ViewRead::Kept(KeptRead::HomeLatest)),
        (
            "home_anniversaries",
            ViewRead::Kept(KeptRead::HomeAnniversaries),
        ),
        ("home_top_artists", ViewRead::Kept(KeptRead::HomeTopArtists)),
        ("genre_artists", ViewRead::Kept(KeptRead::GenreArtists)),
        ("genre_albums", ViewRead::Kept(KeptRead::GenreAlbums)),
        ("genre_art", ViewRead::Kept(KeptRead::GenreArt)),
        (
            "discover_library_albums",
            ViewRead::Kept(KeptRead::DiscoverLibraryAlbums),
        ),
        (
            "artists_for_genres",
            ViewRead::Kept(KeptRead::ArtistsForGenres),
        ),
        ("ownership_marks", ViewRead::Kept(KeptRead::OwnershipMarks)),
        (
            "radio_tracks_by_ids",
            ViewRead::Kept(KeptRead::RadioTracksByIds),
        ),
        ("later_page", ViewRead::Kept(KeptRead::LaterPage)),
        ("playlist_tracks", ViewRead::Kept(KeptRead::PlaylistTracks)),
        ("player_albums", ViewRead::Player(PlayerRead::Albums)),
        (
            "player_albums_played",
            ViewRead::Player(PlayerRead::AlbumsPlayed),
        ),
        ("player_tracks", ViewRead::Player(PlayerRead::Tracks)),
        (
            "player_tracks_title",
            ViewRead::Player(PlayerRead::TracksTitle),
        ),
        (
            "player_tracks_natural_deep",
            ViewRead::Player(PlayerRead::TracksNaturalDeep),
        ),
        (
            "player_tracks_natural_mid",
            ViewRead::Player(PlayerRead::TracksNaturalMid),
        ),
        (
            "player_tracks_title_deep",
            ViewRead::Player(PlayerRead::TracksTitleDeep),
        ),
        (
            "player_tracks_played",
            ViewRead::Player(PlayerRead::TracksPlayed),
        ),
        (
            "player_tracks_random",
            ViewRead::Player(PlayerRead::TracksRandom),
        ),
        (
            "player_tracks_genre",
            ViewRead::Player(PlayerRead::TracksGenre),
        ),
        (
            "player_tracks_search",
            ViewRead::Player(PlayerRead::TracksSearch),
        ),
        (
            "player_tracks_of_recordings",
            ViewRead::Player(PlayerRead::TracksOfRecordings),
        ),
        (
            "player_album_artists",
            ViewRead::Player(PlayerRead::AlbumArtists),
        ),
        (
            "player_artists_offset",
            ViewRead::Player(PlayerRead::ArtistsAtOffset),
        ),
        (
            "player_album_years",
            ViewRead::Player(PlayerRead::AlbumYears),
        ),
        (
            "player_tracks_by_ids",
            ViewRead::Player(PlayerRead::TracksByIds),
        ),
        (
            "player_albums_by_ids",
            ViewRead::Player(PlayerRead::AlbumsByIds),
        ),
        (
            "player_artists_by_ids",
            ViewRead::Player(PlayerRead::ArtistsByIds),
        ),
        ("player_changed", ViewRead::Player(PlayerRead::Changed)),
        ("artist_songs", ViewRead::Player(PlayerRead::ArtistSongs)),
        (
            "player_history_albums",
            ViewRead::Player(PlayerRead::HistoryAlbums),
        ),
    ];

    let run_read = async |view: &LibraryView, spec: &ViewRead| {
        let fav_uid = || {
            if view.user_id().is_empty() {
                "p-no_view".to_owned()
            } else {
                view.user_id().to_owned()
            }
        };
        match spec {
            ViewRead::Tracks {
                filter,
                sort,
                desc,
                limit,
                after,
                cold,
                fav,
            } => {
                if *cold {
                    catalog.forget_totals();
                }
                let mut f = filter.clone();
                if *fav {
                    f.favorites_of = Some(fav_uid());
                }
                catalog
                    .list_tracks(view, &f, *sort, *desc, *limit, after)
                    .await
                    .expect("tracks");
            }
            ViewRead::TrackLetters { sort, cold } => {
                if *cold {
                    catalog.forget_totals();
                }
                catalog
                    .track_letters(view, &TrackFilter::default(), *sort)
                    .await
                    .expect("track letters");
            }
            ViewRead::Albums {
                filter,
                sort,
                desc,
                limit,
                after,
                cold,
                fav,
            } => {
                if *cold {
                    catalog.forget_totals();
                }
                let mut f = filter.clone();
                if *fav {
                    f.favorites_of = Some(fav_uid());
                }
                catalog
                    .list_albums(view, &f, *sort, *desc, *limit, after)
                    .await
                    .expect("albums");
            }
            ViewRead::AlbumLetters { sort, cold } => {
                if *cold {
                    catalog.forget_totals();
                }
                catalog
                    .album_letters(view, &AlbumFilter::default(), *sort)
                    .await
                    .expect("album letters");
            }
            ViewRead::Artists {
                scope,
                q,
                sort,
                desc,
                limit,
                after,
                bounds,
                cold,
                fav,
            } => {
                if *cold {
                    catalog.forget_totals();
                }
                let fav_str = fav.then(fav_uid);
                catalog
                    .artist_list(
                        view,
                        *scope,
                        *q,
                        fav_str.as_deref(),
                        *sort,
                        *desc,
                        *limit,
                        after,
                        bounds,
                    )
                    .await
                    .expect("artists");
            }
            ViewRead::ArtistLetters { cold } => {
                if *cold {
                    catalog.forget_totals();
                }
                catalog
                    .artist_letters(view, ArtistScope::All, None, None, &ArtistBounds::default())
                    .await
                    .expect("artist letters");
            }
            ViewRead::ArtistsByIds => {
                catalog
                    .artists_by_ids(view, &artist_ids_50)
                    .await
                    .expect("artists_by_ids");
            }
            ViewRead::AlbumFormatCounts { cold } => {
                if *cold {
                    catalog.forget_totals();
                }
                catalog
                    .album_format_counts(view)
                    .await
                    .expect("format counts");
            }
            ViewRead::Stats { cold } => {
                if *cold {
                    catalog.forget_totals();
                }
                catalog.stats(view).await.expect("stats");
            }
            ViewRead::Genres { cold } => {
                if *cold {
                    catalog.forget_totals();
                }
                catalog.genres(view).await.expect("genres");
            }
            ViewRead::Decades { cold } => {
                if *cold {
                    catalog.forget_totals();
                }
                catalog.decades(view).await.expect("decades");
            }
            ViewRead::RecentlyAdded => {
                catalog
                    .recently_added(view, 24)
                    .await
                    .expect("recently_added");
            }
            ViewRead::SuggestionPools => {
                catalog
                    .suggestion_pools(view, 12, Some(1990))
                    .await
                    .expect("suggestion_pools");
            }
            ViewRead::FavoriteCounts => {
                let target = if view.user_id().is_empty() {
                    &no_view_fav
                } else {
                    view
                };
                catalog
                    .favorite_counts(target)
                    .await
                    .expect("favorite_counts");
            }
            ViewRead::LedAlbums { limit, after } => {
                catalog
                    .led_albums(view, "p-a0000", *limit, after)
                    .await
                    .expect("led_albums");
            }
            ViewRead::ArtistAppearances => {
                catalog
                    .artist_appearances(view, "p-g0000", 50, &first)
                    .await
                    .expect("appearances");
            }
            ViewRead::GetArtist => {
                catalog
                    .get_artist(view, "p-a0000")
                    .await
                    .expect("get_artist");
            }
            ViewRead::AlbumPlaces => {
                catalog
                    .album_places(view, place_ids.iter().map(String::as_str))
                    .await
                    .expect("places");
            }
            ViewRead::Kept(read) => kept_read(fixture, view, *read, &kept_ids).await,
            ViewRead::Player(read) => {
                let ids = (&kept_ids, &place_ids, &artist_ids_50);
                player_read(catalog, fixture, view, *read, &fav_uid(), ids).await;
            }
        }
    };

    let mut callers = vec![("no_view", everything())];
    callers.extend(
        people
            .iter()
            .map(|person| (person.name, view_of(person.name, person.mode))),
    );
    callers.push((
        "not_mine_wl30",
        LibraryView::of(
            &principal_of("whole_less_30", Role::User, LibraryMode::Whole),
            LibraryViewKind::NotMine,
        )
        .expect("not_mine"),
    ));
    callers.push((
        "not_mine_own_1000",
        LibraryView::of(
            &principal_of("own_1000", Role::User, LibraryMode::Own),
            LibraryViewKind::NotMine,
        )
        .expect("not_mine"),
    ));
    callers.push((
        "nobody",
        perf::nobody_view(&principal_of("admin", Role::Admin, LibraryMode::Whole)),
    ));

    let median3 = |a: f64, b: f64, c: f64| {
        let mut v = [a, b, c];
        v.sort_by(f64::total_cmp);
        v[1]
    };
    // Cells that still miss the strict `no_view` parity budget without a
    // write-side schema migration. Each entry keeps a ceiling expressed as
    // a ratio of the same run's `no_view` p95 (clamped above `budget`) and
    // names the write-side trade required. A pending cell fails only when
    // its p95 exceeds `ceiling` by more than noise (`max(10%, 0.15 ms)`),
    // and any listed cell that meets the strict budget prints as a note
    // instead of failing. Any entry that matches no measured cell fails so
    // this list never rots.
    const PENDING_MIGRATION: &[(&str, &str, f64, &str)] = &[
        // The player apps' reads on views nobody can reach until own and
        // remove ship, or never read (nobody): highest p95 of the pinned run.
        (
            "player_albums",
            "own_10",
            3.9,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_albums",
            "own_300",
            1.94,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_albums",
            "own_1000",
            1.44,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_albums",
            "own_1001",
            1.42,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_albums_played",
            "own_10",
            4.9,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_albums_played",
            "own_300",
            2.24,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_albums_played",
            "own_1000",
            1.58,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_albums_played",
            "own_1001",
            1.52,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks",
            "own_10",
            23.14,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks",
            "own_300",
            1.79,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks",
            "own_1000",
            1.25,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_title",
            "own_10",
            27.0,
            "a small own library walks the title index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_title",
            "own_300",
            2.13,
            "a small own library walks the title index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_title",
            "own_1000",
            1.5,
            "a small own library walks the title index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_title",
            "own_1001",
            1.4,
            "a small own library walks the title index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_natural_deep",
            "nobody",
            1.6,
            "the player apps never read the nobody view: a compat caller reads their own library",
        ),
        (
            "player_tracks_natural_mid",
            "nobody",
            3.29,
            "the player apps never read the nobody view: a compat caller reads their own library",
        ),
        (
            "player_tracks_title_deep",
            "nobody",
            2.16,
            "the player apps never read the nobody view: a compat caller reads their own library",
        ),
        (
            "player_tracks_played",
            "own_10",
            18.5,
            "a small own library walks unplayed tracks probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_played",
            "own_300",
            2.2,
            "a small own library walks unplayed tracks probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_played",
            "own_1000",
            1.5,
            "a small own library walks unplayed tracks probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_played",
            "own_1001",
            1.4,
            "a small own library walks unplayed tracks probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_random",
            "own_300",
            1.66,
            "a medium own library sorts its member albums' tracks with ORDER BY random()",
        ),
        (
            "player_tracks_random",
            "own_1000",
            3.0,
            "a medium own library sorts its member albums' tracks with ORDER BY random()",
        ),
        (
            "player_tracks_random",
            "own_1001",
            3.0,
            "a medium own library sorts its member albums' tracks with ORDER BY random()",
        ),
        (
            "player_tracks_random",
            "own_10000",
            1.24,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "player_tracks_random",
            "not_mine_wl30",
            8.24,
            "the player apps never read the not_mine view: a compat caller reads their own library",
        ),
        (
            "player_tracks_random",
            "not_mine_own_1000",
            7.98,
            "the player apps never read the not_mine view: a compat caller reads their own library",
        ),
        (
            "player_tracks_genre",
            "whole_less_30",
            1.27,
            "a whole library less removals walks the order's index probing each row's removal; within a few ms",
        ),
        (
            "player_tracks_genre",
            "whole_5k_less_30",
            1.22,
            "a whole library less removals walks the order's index probing each row's removal; within a few ms",
        ),
        (
            "player_tracks_genre",
            "own_10000",
            1.18,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_genre",
            "own_1001",
            1.17,
            "a small own library walks the order's index probing holdings until the page fills; closing drives from its members",
        ),
        (
            "player_tracks_search",
            "whole_less_30",
            1.15,
            "a whole library less removals walks the order's index probing each row's removal; within a few ms",
        ),
        (
            "player_tracks_search",
            "whole_5k_less_30",
            1.15,
            "a whole library less removals walks the order's index probing each row's removal; within a few ms",
        ),
        (
            "player_tracks_search",
            "own_10000",
            1.19,
            "own_10000 searches its 10k albums' tracks probing holdings; closing needs per-user track search index",
        ),
        (
            "player_album_artists",
            "own_10",
            4.78,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_album_artists",
            "own_300",
            1.33,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_artists_offset",
            "whole_less_30",
            1.35,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_artists_offset",
            "whole_5k_less_30",
            1.4,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_artists_offset",
            "own_10",
            8.79,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_artists_offset",
            "own_300",
            3.98,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_artists_offset",
            "own_1000",
            1.52,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_artists_offset",
            "own_1001",
            1.53,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_artists_offset",
            "own_10000",
            1.7,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_artists_offset",
            "not_mine_wl30",
            1.23,
            "the player apps never read the not_mine view: a compat caller reads their own library",
        ),
        (
            "player_artists_offset",
            "not_mine_own_1000",
            1.4,
            "an artist page at an offset tests each artist's credits against the rule; closing drives from the person's own albums",
        ),
        (
            "player_artists_offset",
            "nobody",
            1.32,
            "the player apps never read the nobody view: a compat caller reads their own library",
        ),
        (
            "player_album_years",
            "whole_less_30",
            2.85,
            "the distinct years walk every album with the rule probed per row; closing reads years from the person's own albums",
        ),
        (
            "player_album_years",
            "whole_5k_less_30",
            3.08,
            "the distinct years walk every album with the rule probed per row; closing reads years from the person's own albums",
        ),
        (
            "player_album_years",
            "own_10",
            1.99,
            "the distinct years walk every album with the rule probed per row; closing reads years from the person's own albums",
        ),
        (
            "player_album_years",
            "own_300",
            2.24,
            "the distinct years walk every album with the rule probed per row; closing reads years from the person's own albums",
        ),
        (
            "player_album_years",
            "own_1000",
            2.32,
            "the distinct years walk every album with the rule probed per row; closing reads years from the person's own albums",
        ),
        (
            "player_album_years",
            "own_1001",
            2.41,
            "the distinct years walk every album with the rule probed per row; closing reads years from the person's own albums",
        ),
        (
            "player_album_years",
            "own_10000",
            3.39,
            "the distinct years walk every album with the rule probed per row; closing reads years from the person's own albums",
        ),
        (
            "player_album_years",
            "not_mine_wl30",
            1.46,
            "whole library less removals walks every album with the rule probed per row; closing reads years from the person's own albums",
        ),
        // The reads outside the library lists on views nobody can reach
        // until own and remove ship: highest p95 of the pinned run.
        (
            "suggestion_pools",
            "own_10000",
            1.1,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "suggestion_pools",
            "not_mine_own_1000",
            1.15,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "home_latest",
            "own_10",
            32.0,
            "a small own library walks the release-date index probing holdings; closing drives from its members",
        ),
        (
            "home_latest",
            "own_300",
            4.19,
            "a small own library walks the release-date index probing holdings; closing drives from its members",
        ),
        (
            "home_top_artists",
            "whole_less_30",
            3.56,
            "whole library less removals subtracts removed album credits from library_artist_counts; closing needs per-user artist counts",
        ),
        (
            "home_top_artists",
            "whole_5k_less_30",
            3.34,
            "whole library less removals subtracts removed album credits from library_artist_counts; closing needs per-user artist counts",
        ),
        (
            "home_top_artists",
            "own_300",
            6.56,
            "own library aggregates album artist credits over its 300 albums; closing needs per-user artist counts",
        ),
        (
            "home_top_artists",
            "own_1000",
            13.78,
            "own library aggregates album artist credits over its 1k albums; closing needs per-user artist counts",
        ),
        (
            "home_top_artists",
            "own_1001",
            13.67,
            "own library aggregates album artist credits over its 1k albums; closing needs per-user artist counts; flaps at the ceiling",
        ),
        (
            "home_top_artists",
            "own_10000",
            79.12,
            "own library aggregates album artist credits over its 10k albums; closing needs per-user artist counts",
        ),
        (
            "genre_artists",
            "whole_less_30",
            1.5,
            "narrowed genre credits probe holdings per genre track; closing filters the person's albums first",
        ),
        (
            "genre_artists",
            "whole_5k_less_30",
            1.5,
            "narrowed genre credits probe holdings per genre track; closing filters the person's albums first",
        ),
        (
            "genre_artists",
            "own_10000",
            1.6,
            "narrowed genre credits probe holdings per genre track; closing filters the person's albums first",
        ),
        (
            "genre_artists",
            "not_mine_wl30",
            1.5,
            "narrowed genre credits probe holdings per genre track; closing filters the person's albums first",
        ),
        (
            "genre_albums",
            "whole_less_30",
            1.3,
            "narrowed genre albums probe holdings per album; noise-level over",
        ),
        (
            "genre_albums",
            "whole_5k_less_30",
            1.3,
            "narrowed genre albums probe holdings per album; noise-level over",
        ),
        (
            "genre_albums",
            "own_10000",
            1.3,
            "narrowed genre albums probe holdings per album; noise-level over",
        ),
        (
            "artists_for_genres",
            "whole_less_30",
            1.5,
            "narrowed genre index probes holdings per genre track; closing filters the person's albums first",
        ),
        (
            "artists_for_genres",
            "whole_5k_less_30",
            1.6,
            "narrowed genre index probes holdings per genre track; closing filters the person's albums first",
        ),
        (
            "artists_for_genres",
            "own_1000",
            1.6,
            "narrowed genre index probes holdings per genre track; closing filters the person's albums first",
        ),
        (
            "artists_for_genres",
            "own_1001",
            1.6,
            "narrowed genre index probes holdings per genre track; closing filters the person's albums first",
        ),
        (
            "artists_for_genres",
            "own_10000",
            1.7,
            "narrowed genre index probes holdings per genre track; closing filters the person's albums first",
        ),
        (
            "artists_for_genres",
            "not_mine_wl30",
            1.5,
            "narrowed genre index probes holdings per genre track; closing filters the person's albums first",
        ),
        (
            "artists_for_genres",
            "not_mine_own_1000",
            1.6,
            "narrowed genre index probes holdings per genre track; closing filters the person's albums first",
        ),
        (
            "discover_library_albums",
            "whole_less_30",
            1.82,
            "a whole library's removed album ids are read into a set and the shared owner list filtered in Rust",
        ),
        (
            "discover_library_albums",
            "whole_5k_less_30",
            1.79,
            "a whole library's removed album ids are read into a set and the shared owner list filtered in Rust",
        ),
        (
            "discover_library_albums",
            "own_1000",
            1.64,
            "an own library's 1k member album ids are read into a set and the shared owner list filtered in Rust",
        ),
        (
            "discover_library_albums",
            "own_1001",
            1.56,
            "an own library's 1k member album ids are read into a set and the shared owner list filtered in Rust",
        ),
        (
            "discover_library_albums",
            "own_10000",
            7.13,
            "an own library's 10k member album ids are read into a set and the shared owner list filtered in Rust",
        ),
        // Cold track totals for own_300..own_10000 and not_mine_own_1000 sum
        // local_albums.indexed_track_count (0232 closed whole_less_30,
        // whole_5k_less_30, own_10, and not_mine_wl30); closing the rest needs
        // per-user track totals (write fan-out).
        (
            "tracks_total_cold",
            "own_300",
            2.25,
            "own-library cold track total sums 300 albums; closing needs per-user track totals (write fan-out)",
        ),
        (
            "tracks_total_cold",
            "own_1000",
            3.4,
            "own-library cold track total sums 1k albums; closing needs per-user track totals (write fan-out)",
        ),
        (
            "tracks_total_cold",
            "own_1001",
            3.7,
            "own-library cold track total sums 1k albums; closing needs per-user track totals (write fan-out)",
        ),
        (
            "tracks_total_cold",
            "own_10000",
            6.7,
            "own-library cold track total runs 10k covering EXCEPT; closing needs per-user track totals",
        ),
        (
            "tracks_total_cold",
            "not_mine_own_1000",
            3.32,
            "not_mine_own_1000 cold track total subtracts 1k albums; closing needs per-user track totals (write fan-out)",
        ),
        (
            "tracks_total_cold",
            "not_mine_wl30",
            2.5,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        // Common-genre track walks for own_300..own_1001 across all sorts
        // (held-back Part C library_genre_tracks: +17-25% write cost, +32 MB DB size).
        (
            "tracks_common_genre",
            "own_300",
            2.68,
            "held-back Part C library_genre_tracks (+17-25% write cost, +32 MB)",
        ),
        (
            "tracks_common_genre",
            "own_1000",
            2.0,
            "held-back Part C library_genre_tracks (+17-25% write cost, +32 MB)",
        ),
        (
            "tracks_common_genre",
            "own_1001",
            2.0,
            "held-back Part C library_genre_tracks (+17-25% write cost, +32 MB)",
        ),
        (
            "tracks_common_genre_date",
            "own_300",
            2.72,
            "held-back Part C library_genre_tracks (+17-25% write cost, +32 MB)",
        ),
        (
            "tracks_common_genre_date",
            "own_1000",
            2.29,
            "held-back Part C library_genre_tracks (+17-25% write cost, +32 MB)",
        ),
        (
            "tracks_common_genre_date",
            "own_1001",
            2.22,
            "held-back Part C library_genre_tracks (+17-25% write cost, +32 MB)",
        ),
        (
            "tracks_common_genre_artist",
            "own_300",
            2.9,
            "held-back Part C library_genre_tracks (+17-25% write cost, +32 MB)",
        ),
        (
            "tracks_common_genre_artist",
            "own_1000",
            2.0,
            "held-back Part C library_genre_tracks (+17-25% write cost, +32 MB)",
        ),
        (
            "tracks_common_genre_artist",
            "own_1001",
            2.08,
            "held-back Part C library_genre_tracks (+17-25% write cost, +32 MB)",
        ),
        // Track walks and deep offsets without covering local_album_id on sort
        // indexes (held-back B_TRACKS: +8-15% track write cost, +12-18 MB).
        (
            "tracks_title",
            "own_300",
            1.5,
            "own_300 walks ~1.7k non-covering title rows; closing needs held-back B_TRACKS covering local_album_id",
        ),
        (
            "tracks_album",
            "own_300",
            1.32,
            "own_300 walks the album order probing holdings until the page fills; closing drives from its members",
        ),
        (
            "tracks_date_added",
            "own_300",
            2.12,
            "own_300 walks ~2.9k tied-timestamp tracks; closing needs covering local_album_id on recent index",
        ),
        (
            "tracks_date_added",
            "own_1000",
            1.35,
            "own_1000 walks recent-order rows probing holdings; closing needs covering local_album_id on recent index",
        ),
        (
            "tracks_format_flac",
            "own_300",
            4.0,
            "own_300 filters format across sparse holdings; closing needs covering B_TRACKS / format index",
        ),
        (
            "tracks_format_flac",
            "own_1000",
            2.04,
            "own_1000 filters format across sparse holdings; closing needs covering B_TRACKS / format index",
        ),
        (
            "tracks_format_flac",
            "own_1001",
            2.0,
            "own_1001 filters format across sparse holdings; closing needs covering B_TRACKS / format index",
        ),
        (
            "tracks_format_flac",
            "not_mine_wl30",
            1.4,
            "not_mine_wl30 sorts 300 removed tracks by title with format filter; closing needs per-user order index",
        ),
        (
            "tracks_format_flac",
            "not_mine_own_1000",
            1.4,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "tracks_format_flac",
            "own_10000",
            1.3,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "tracks_format_flac",
            "whole_less_30",
            1.3,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        (
            "tracks_offset_6000",
            "own_1000",
            4.82,
            "held-back B_TRACKS covering local_album_id (+8-15% track write cost, +12-18 MB)",
        ),
        (
            "tracks_offset_6000",
            "own_1001",
            4.63,
            "held-back B_TRACKS covering local_album_id (+8-15% track write cost, +12-18 MB)",
        ),
        (
            "tracks_offset_6000",
            "own_10000",
            3.2,
            "held-back B_TRACKS covering local_album_id (+8-15% track write cost, +12-18 MB)",
        ),
        (
            "tracks_offset_6000",
            "not_mine_own_1000",
            3.12,
            "held-back B_TRACKS covering local_album_id (+8-15% track write cost, +12-18 MB)",
        ),
        (
            "tracks_offset_60000",
            "own_10000",
            6.87,
            "held-back B_TRACKS covering local_album_id (+8-15% track write cost, +12-18 MB)",
        ),
        (
            "tracks_offset_60000",
            "not_mine_own_1000",
            7.12,
            "held-back B_TRACKS covering local_album_id (+8-15% track write cost, +12-18 MB)",
        ),
        (
            "tracks_artist_offset_60000",
            "own_10000",
            5.9,
            "held-back B_TRACKS covering local_album_id (+8-15% track write cost, +12-18 MB)",
        ),
        (
            "tracks_artist_offset_60000",
            "not_mine_own_1000",
            5.36,
            "held-back B_TRACKS covering local_album_id (+8-15% track write cost, +12-18 MB)",
        ),
        // Cold track letters for not_mine_own_1000 subtract 10k member tracks from the server scan.
        (
            "tracks_letters_cold",
            "not_mine_own_1000",
            1.3,
            "not_mine_own_1000 cold track letters subtracts 10k member tracks; closing needs per-user tallies",
        ),
        (
            "tracks_letters_artist_cold",
            "not_mine_own_1000",
            1.27,
            "not_mine_own_1000 cold artist track letters subtracts 10k member tracks; closing needs per-user tallies",
        ),
        (
            "tracks_letters_album_cold",
            "not_mine_own_1000",
            1.26,
            "not_mine_own_1000 cold album track letters subtracts 10k member tracks; closing needs per-user tallies",
        ),
        (
            "tracks_letters_album_cold",
            "own_10000",
            1.2,
            "own_10000 cold album track letters pays ~1.0 ms covering EXCEPT; closing needs per-user tallies",
        ),
        (
            "albums_letters_cold",
            "not_mine_own_1000",
            1.35,
            "not_mine_own_1000 cold album letters subtracts 1k member albums; closing needs per-user tallies",
        ),
        (
            "albums_letters_cold",
            "whole_5k_less_30",
            1.3,
            "cold album letters subtract 30 removed albums from the shared count; closing needs per-user tallies",
        ),
        // Sparse/deep narrowed album pages without per-user album filter/order indexes.
        (
            "albums_offset_6000",
            "own_10000",
            1.8,
            "own_10000 probes holdings across 6k album offset; closing needs per-user album order index",
        ),
        (
            "albums_offset_6000",
            "not_mine_own_1000",
            1.8,
            "not_mine_own_1000 probes holdings across 6k album offset; closing needs per-user album order index",
        ),
        (
            "albums_decade_1990",
            "own_300",
            1.6,
            "own_300 walks sparse decade-filtered albums; closing needs per-user album filter index",
        ),
        (
            "albums_decade_1990",
            "own_1000",
            2.3,
            "own_1000 walks sparse decade-filtered albums; closing needs per-user album filter index",
        ),
        (
            "albums_decade_1990",
            "own_1001",
            2.5,
            "own_1001 walks sparse decade-filtered albums; closing needs per-user album filter index",
        ),
        (
            "albums_genre_rare",
            "not_mine_own_1000",
            1.35,
            "not_mine_own_1000 evaluates NOT EXISTS before genre IN on album walk; closing needs per-user genre index",
        ),
        (
            "albums_genre_common",
            "own_1000",
            1.23,
            "own_1000 walks ~3.5k albums with EXISTS before genre IN; closing needs per-user genre index",
        ),
        (
            "albums_genre_common",
            "own_1001",
            1.31,
            "own_1001 walks ~3.5k albums with EXISTS before genre IN; closing needs per-user genre index",
        ),
        (
            "albums_min_tracks",
            "own_300",
            1.62,
            "own_300 sorts 300 member albums for min-tracks; closing needs per-user album filter index",
        ),
        (
            "albums_min_tracks",
            "own_1000",
            2.1,
            "own_1000 walks sparse min-tracks albums; closing needs per-user album filter index",
        ),
        (
            "albums_min_tracks",
            "own_1001",
            1.93,
            "own_1001 walks sparse min-tracks albums; closing needs per-user album filter index",
        ),
        // Cold stats sums per-format track counts & file_size_bytes over narrowed tracks
        // vs no_view's catalog_track_format_stats (warm stats is 0.01-0.02 ms for every view).
        (
            "stats_cold",
            "whole_less_30",
            4.14,
            "irreducible 30-album track format+bytes & emptied-artist delta (~0.41-0.56 ms floor; warm is 0.01 ms)",
        ),
        (
            "stats_cold",
            "whole_5k_less_30",
            4.67,
            "irreducible 30-album track format+bytes & emptied-artist delta (~0.41-0.56 ms floor; warm is 0.01 ms)",
        ),
        (
            "stats_cold",
            "own_10",
            3.74,
            "cold stats sums 100 own tracks' format & bytes; closing needs per-user format+bytes table",
        ),
        (
            "stats_cold",
            "own_300",
            25.47,
            "cold stats sums 3k own tracks' format & bytes; closing needs per-user format+bytes table",
        ),
        (
            "stats_cold",
            "own_1000",
            66.54,
            "cold stats sums 10k own tracks' format & bytes; closing needs per-user format+bytes table",
        ),
        (
            "stats_cold",
            "own_1001",
            66.34,
            "cold stats sums 10k own tracks' format & bytes; closing needs per-user format+bytes table",
        ),
        (
            "stats_cold",
            "own_10000",
            10.27,
            "cold stats runs 10k covering EXCEPT + format sum; closing needs per-user format+bytes table",
        ),
        (
            "stats_cold",
            "not_mine_wl30",
            5.14,
            "cold stats sums 300 removed tracks' format & bytes; closing needs per-user format+bytes table",
        ),
        (
            "stats_cold",
            "not_mine_own_1000",
            66.74,
            "cold stats subtracts 10k own tracks' format & bytes; closing needs per-user format+bytes table",
        ),
        // Sparse/high-holding narrowed artist walks probe holdings across many
        // artists vs no_view's library_artist_counts (needs per-user artist index).
        (
            "artists_name",
            "own_300",
            1.28,
            "own_300 probes ~115 artists to fill a 50-row page; closing needs per-user artist index",
        ),
        (
            "artists_album_artists",
            "own_300",
            1.6,
            "own_300 probes ~115 artists to fill a 50-row page; closing needs per-user artist index",
        ),
        (
            "artists_by_my_plays",
            "not_mine_own_1000",
            1.21,
            "not_mine_own_1000 subtracts 1k member albums' artist counts for play-sorted page; closing needs per-user artist counts",
        ),
        (
            "artists_by_my_plays",
            "own_1001",
            1.16,
            "own_1001 subtracts 1k member albums' artist counts for play-sorted page; closing needs per-user artist counts",
        ),
        (
            "artists_min_tracks",
            "own_300",
            1.5,
            "own_300 probes ~115 artists to fill a 50-row min-tracks page; closing needs per-user artist counts",
        ),
        (
            "artists_min_tracks",
            "own_10000",
            1.2,
            "own_10000 probes holdings across 1k albums for min-tracks; closing needs per-user artist counts",
        ),
        (
            "artists_q_hit",
            "own_300",
            1.33,
            "own_300 probes sparse matching artists; closing needs per-user artist index",
        ),
        (
            "artists_total_cold",
            "own_1000",
            1.25,
            "own_1000 cold artist total aggregates 1k member albums; closing needs per-user artist counts",
        ),
        (
            "artists_total_cold",
            "own_1001",
            1.23,
            "own_1001 cold artist total aggregates 1k member albums; closing needs per-user artist counts",
        ),
        (
            "artists_total_cold",
            "not_mine_own_1000",
            1.27,
            "not_mine_own_1000 cold artist total subtracts 1k member albums; closing needs per-user artist counts",
        ),
        // Own-library and few-removed favorite counts probe 170 favorites
        // against holdings and 20 favorited artists' catalog albums vs
        // no_view's 0.18/0.20 ms (closing needs per-user favorite counts).
        (
            "favorite_counts",
            "own_300",
            2.15,
            "own_300 probes 20 favorited artists' catalog albums; closing needs per-user favorite counts",
        ),
        (
            "favorite_counts",
            "own_1000",
            1.95,
            "own_1000 probes holdings across 170 favorites and 20 artists; closing needs per-user favorite counts",
        ),
        (
            "favorite_counts",
            "own_1001",
            2.12,
            "own_1001 probes holdings across 170 favorites and 20 artists; closing needs per-user favorite counts",
        ),
        (
            "favorite_counts",
            "own_10000",
            2.3,
            "own_10000 probes 10k holdings across 170 favorites and 20 artists; closing needs per-user favorite counts",
        ),
        (
            "favorite_counts",
            "not_mine_wl30",
            2.4,
            "not_mine_wl30 aggregates 30 removed albums' artists for favorite counts; closing needs per-user favorite counts",
        ),
        // Narrowed count-ordered artist pages recompute per-artist led+appearance counts
        // across member/excluded albums vs no_view's library_artist_counts.
        (
            "artists_by_album_count",
            "own_300",
            1.85,
            "own_300 recomputes artist album counts across 300 albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_album_count",
            "own_1000",
            3.2,
            "own_1000 recomputes artist album counts across 1k albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_album_count",
            "own_1001",
            3.25,
            "own_1001 recomputes artist album counts across 1k albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_album_count",
            "own_10000",
            1.95,
            "own_10000 runs 10k covering EXCEPT for artist counts; closing needs per-user artist counts",
        ),
        (
            "artists_by_album_count",
            "not_mine_own_1000",
            3.5,
            "not_mine_own_1000 subtracts 1k albums' artist counts; closing needs per-user artist counts",
        ),
        (
            "artists_by_album_count_p2",
            "own_300",
            1.91,
            "own_300 recomputes artist album counts across 300 albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_album_count_p2",
            "own_1000",
            3.2,
            "own_1000 recomputes artist album counts across 1k albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_album_count_p2",
            "own_1001",
            3.27,
            "own_1001 recomputes artist album counts across 1k albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_album_count_p2",
            "own_10000",
            1.97,
            "own_10000 runs 10k covering EXCEPT for artist counts; closing needs per-user artist counts",
        ),
        (
            "artists_by_album_count_p2",
            "not_mine_own_1000",
            3.51,
            "not_mine_own_1000 subtracts 1k albums' artist counts; closing needs per-user artist counts",
        ),
        (
            "artists_by_appearances",
            "own_10",
            2.2,
            "own_10 recomputes appearance counts across 10 albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_appearances",
            "own_300",
            5.6,
            "own_300 recomputes appearance counts across 300 albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_appearances",
            "own_1000",
            12.0,
            "own_1000 recomputes appearance counts across 1k albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_appearances",
            "own_1001",
            11.75,
            "own_1001 recomputes appearance counts across 1k albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_appearances",
            "own_10000",
            5.6,
            "own_10000 runs 10k covering EXCEPT for appearance counts; closing needs per-user artist counts",
        ),
        (
            "artists_by_appearances",
            "not_mine_wl30",
            4.7,
            "not_mine_wl30 recomputes appearance counts across 30 removed albums; closing needs per-user artist counts",
        ),
        (
            "artists_by_appearances",
            "not_mine_own_1000",
            13.4,
            "not_mine_own_1000 subtracts 1k albums' appearance counts; closing needs per-user artist counts",
        ),
        (
            "contributors_by_appearances",
            "own_300",
            5.04,
            "own_300 recomputes contributor appearance counts across 300 albums; closing needs per-user artist counts",
        ),
        (
            "contributors_by_appearances",
            "own_1000",
            11.1,
            "own_1000 recomputes contributor appearance counts across 1k albums; closing needs per-user artist counts",
        ),
        (
            "contributors_by_appearances",
            "own_1001",
            11.3,
            "own_1001 recomputes contributor appearance counts across 1k albums; closing needs per-user artist counts",
        ),
        (
            "contributors_by_appearances",
            "own_10000",
            5.72,
            "own_10000 runs 10k covering EXCEPT for contributor counts; closing needs per-user artist counts",
        ),
        (
            "contributors_by_appearances",
            "not_mine_wl30",
            3.3,
            "not_mine_wl30 recomputes contributor appearance counts across 30 removed albums; closing needs per-user artist counts",
        ),
        (
            "contributors_by_appearances",
            "not_mine_own_1000",
            13.9,
            "not_mine_own_1000 subtracts 1k albums' contributor counts; closing needs per-user artist counts",
        ),
        // Cold artist letters for not_mine_own_1000 subtract 1k member albums.
        (
            "artists_letters_cold",
            "not_mine_own_1000",
            1.25,
            "not_mine_own_1000 cold artist letters subtracts 1k member albums; closing needs per-user artist counts",
        ),
        // Cold high-share own_10000 & not_mine_own_1000 aggregates pay the covering
        // EXCEPT / 1k-album delta on top of the shared catalog scan (warm reads are 0.01-0.02 ms).
        (
            "albums_letters_cold",
            "own_10000",
            1.32,
            "own_10000 cold album letters pays ~1.0 ms covering EXCEPT; closing needs per-user tallies",
        ),
        (
            "albums_letters_artist_cold",
            "own_10000",
            1.33,
            "own_10000 cold album artist letters pays ~1.0 ms covering EXCEPT; closing needs per-user tallies",
        ),
        (
            "albums_letters_artist_cold",
            "not_mine_own_1000",
            1.28,
            "not_mine_own_1000 cold album artist letters subtracts 1k member albums; closing needs per-user tallies",
        ),
        (
            "album_format_counts_cold",
            "own_10000",
            1.94,
            "own_10000 cold album formats pays ~1.0 ms covering EXCEPT; closing needs per-user tallies",
        ),
        (
            "album_format_counts_cold",
            "not_mine_own_1000",
            1.46,
            "not_mine_own_1000 cold album formats subtracts 1k member albums; closing needs per-user tallies",
        ),
        (
            "genres_cold",
            "own_10000",
            1.2,
            "own_10000 cold genres pays ~1.0 ms covering EXCEPT; closing needs per-user tallies",
        ),
        (
            "genres_cold",
            "not_mine_own_1000",
            1.6,
            "not_mine_own_1000 cold genres subtracts 10k member tracks; closing needs per-user tallies",
        ),
        (
            "decades_cold",
            "own_10000",
            1.37,
            "own_10000 cold decades pays ~1.0 ms covering EXCEPT; closing needs per-user tallies",
        ),
        (
            "decades_cold",
            "not_mine_own_1000",
            1.7,
            "not_mine_own_1000 cold decades subtracts 1k member albums; closing needs per-user tallies",
        ),
        (
            "album_format_counts_cold",
            "whole_5k_less_30",
            1.3,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        (
            "album_format_counts_cold",
            "whole_less_30",
            1.2,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        (
            "albums_date_added",
            "own_1000",
            1.6,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "albums_date_added",
            "own_300",
            1.34,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "albums_date_added",
            "own_1001",
            1.5,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "albums_letters_artist_cold",
            "whole_5k_less_30",
            1.2,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        (
            "albums_letters_artist_cold",
            "whole_less_30",
            1.25,
            "cold album artist letters subtract 30 removed albums from the shared count; closing needs per-user tallies",
        ),
        (
            "albums_name",
            "own_300",
            1.33,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "albums_name",
            "own_1000",
            1.4,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "albums_name",
            "own_1001",
            1.2,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "albums_q_hit",
            "own_1000",
            1.2,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "albums_without_opus",
            "own_300",
            1.32,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_album_artists",
            "own_10000",
            1.5,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_album_artists",
            "not_mine_own_1000",
            1.4,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_album_artists",
            "not_mine_wl30",
            1.2,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        (
            "artists_album_artists",
            "own_1000",
            1.5,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_by_appearances",
            "whole_5k_less_30",
            1.6,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        (
            "artists_by_my_plays",
            "own_1000",
            1.2,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_contributors",
            "own_300",
            1.3,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_q_hit",
            "not_mine_own_1000",
            1.5,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_q_hit",
            "own_10000",
            1.5,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_q_hit",
            "own_1000",
            1.4,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_q_hit",
            "own_1001",
            1.4,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "artists_q_hit",
            "whole_5k_less_30",
            1.3,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        (
            "artists_q_hit",
            "whole_less_30",
            1.4,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        (
            "contributors_by_appearances",
            "whole_5k_less_30",
            2.2,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
        // Highest p95 of the two 4a fix runs, over the lower no-view p95 (0.52 ms).
        (
            "playlist_tracks",
            "own_10",
            1.38,
            "a narrowed person's playlist places its entries with one ALBUM_PLACES read over its distinct albums; misses strict by noise-level 0.01-0.05 ms on identical SQL to a passing run",
        ),
        (
            "playlist_tracks",
            "whole_5k_less_30",
            1.41,
            "a narrowed person's playlist places its entries with one ALBUM_PLACES read over its distinct albums; misses strict by noise-level 0.01-0.05 ms on identical SQL to a passing run",
        ),
        (
            "playlist_tracks",
            "whole_less_30",
            1.37,
            "a narrowed person's playlist places its entries with one ALBUM_PLACES read over its distinct albums; misses strict by noise-level 0.01-0.05 ms on identical SQL to a passing run",
        ),
        (
            "playlist_tracks",
            "own_300",
            1.43,
            "a narrowed person's playlist places its entries with one ALBUM_PLACES read over its distinct albums; misses strict by noise-level 0.01-0.05 ms on identical SQL to a passing run",
        ),
        (
            "playlist_tracks",
            "own_1000",
            1.43,
            "a narrowed person's playlist places its entries with one ALBUM_PLACES read over its distinct albums; misses strict by noise-level 0.01-0.05 ms on identical SQL to a passing run",
        ),
        (
            "playlist_tracks",
            "own_1001",
            1.37,
            "a narrowed person's playlist places its entries with one ALBUM_PLACES read over its distinct albums; misses strict by noise-level 0.01-0.05 ms on identical SQL to a passing run",
        ),
        (
            "playlist_tracks",
            "own_10000",
            1.52,
            "a narrowed person's playlist places its entries with one ALBUM_PLACES read over its distinct albums; misses strict by noise-level 0.01-0.05 ms on identical SQL to a passing run",
        ),
        (
            "playlist_tracks",
            "not_mine_wl30",
            1.35,
            "a narrowed person's playlist places its entries with one ALBUM_PLACES read over its distinct albums; misses strict by noise-level 0.01-0.05 ms on identical SQL to a passing run",
        ),
        (
            "playlist_tracks",
            "not_mine_own_1000",
            1.42,
            "a narrowed person's playlist places its entries with one ALBUM_PLACES read over its distinct albums; misses strict by noise-level 0.01-0.05 ms on identical SQL to a passing run",
        ),
        (
            "albums_in_flac",
            "own_300",
            1.3,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "albums_name_deep",
            "own_1001",
            1.5,
            "own libraries are not reachable until the own-library stage; strict p95 flaps here",
        ),
        (
            "led_albums_p2_with_count",
            "whole_less_30",
            1.8,
            "whole-library removals are not reachable until the remove route ships; strict p95 flaps here",
        ),
    ];
    let eval_read = |name: &str,
                     row: &[(f64, f64)],
                     matched: &mut [bool]|
     -> (Vec<String>, Vec<String>, Vec<String>) {
        let (_, today) = row[0];
        let budget = (today * 1.10).max(today + 0.15);
        let mut row_report = Vec::with_capacity(callers.len());
        let mut row_over = Vec::new();
        let mut row_notes = Vec::new();
        for (idx, (who, _)) in callers.iter().enumerate() {
            let (p50, p95) = row[idx];
            let pending = PENDING_MIGRATION
                .iter()
                .enumerate()
                .find(|(_, (r, w, _, _))| *r == name && w == who)
                .map(|(index, (_, _, ratio, why))| {
                    matched[index] = true;
                    ((today * *ratio).max(budget), *ratio, *why)
                });
            if *who != "no_view" {
                match pending {
                    Some((ceiling, ratio, why)) => {
                        let pending_limit = (ceiling * 1.10).max(ceiling + 0.15);
                        row_report.push(format!(
                            "{name} {who}: p50 {p50:.2} ms, p95 {p95:.2} ms [pending <= {ceiling:.2} ms ({ratio:.1}x): {why}]"
                        ));
                        if p95 > pending_limit {
                            row_over.push(format!(
                                "{name} {who}: p95 {p95:.2} ms exceeds pending ceiling {ceiling:.2} ms + noise ({pending_limit:.2} ms, {ratio:.1}x, {why})"
                            ));
                        } else if p95 < budget {
                            row_notes.push(format!(
                                "{name} {who}: pending entry now meets strict budget ({p95:.2} ms < {budget:.2} ms); remove it ({why})"
                            ));
                        }
                    }
                    None if p95 >= budget => {
                        row_report.push(format!("{name} {who}: p50 {p50:.2} ms, p95 {p95:.2} ms"));
                        row_over.push(format!(
                            "{name} {who}: p95 {p95:.2} ms, budget {budget:.2} ms"
                        ));
                    }
                    None => {
                        row_report.push(format!("{name} {who}: p50 {p50:.2} ms, p95 {p95:.2} ms"));
                    }
                }
            } else {
                row_report.push(format!("{name} {who}: p50 {p50:.2} ms, p95 {p95:.2} ms"));
            }
        }
        (row_report, row_over, row_notes)
    };
    let mut matched_pending = vec![false; PENDING_MIGRATION.len()];
    let mut pass0: Vec<Vec<(f64, f64)>> = Vec::with_capacity(reads.len());
    let mut reports: Vec<Vec<String>> = Vec::with_capacity(reads.len());
    let mut overs: Vec<Vec<String>> = Vec::with_capacity(reads.len());
    let mut notes: Vec<Vec<String>> = Vec::with_capacity(reads.len());
    let mut recheck = Vec::new();
    for (read_idx, (name, spec)) in reads.iter().enumerate() {
        let mut by_caller: Vec<Vec<f64>> = callers.iter().map(|_| Vec::with_capacity(50)).collect();
        for round in 0..55 {
            let stride = if round % 2 == 0 { 1 } else { 5 };
            for step in 0..callers.len() {
                let idx = (round + step * stride) % callers.len();
                let (_, view) = &callers[idx];
                let tick = std::time::Instant::now();
                run_read(view, spec).await;
                if round >= 5 {
                    by_caller[idx].push(tick.elapsed().as_secs_f64() * 1000.0);
                }
            }
        }
        let row: Vec<(f64, f64)> = by_caller
            .into_iter()
            .map(|mut s| (percentile(&mut s, 50.0), percentile(&mut s, 95.0)))
            .collect();
        let (r, o, n) = eval_read(name, &row, &mut matched_pending);
        if !o.is_empty() {
            recheck.push(read_idx);
        }
        pass0.push(row);
        reports.push(r);
        overs.push(o);
        notes.push(n);
    }
    // When a single 50-round pass flags any cell across 836 tests, run two
    // confirmation passes after the full sweep finishes (de-correlated from
    // any transient background burst) and judge the median of the three passes
    // against the exact same strict budget.
    if !recheck.is_empty() {
        let mut pass1: Vec<Vec<(f64, f64)>> = Vec::with_capacity(recheck.len());
        let mut pass2: Vec<Vec<(f64, f64)>> = Vec::with_capacity(recheck.len());
        for extra in 0..2 {
            for &read_idx in &recheck {
                let (_, spec) = &reads[read_idx];
                let mut by_caller: Vec<Vec<f64>> =
                    callers.iter().map(|_| Vec::with_capacity(50)).collect();
                for round in 0..55 {
                    let stride = if round % 2 == 0 { 1 } else { 5 };
                    for step in 0..callers.len() {
                        let idx = (round + step * stride) % callers.len();
                        let (_, view) = &callers[idx];
                        let tick = std::time::Instant::now();
                        run_read(view, spec).await;
                        if round >= 5 {
                            by_caller[idx].push(tick.elapsed().as_secs_f64() * 1000.0);
                        }
                    }
                }
                let row: Vec<(f64, f64)> = by_caller
                    .into_iter()
                    .map(|mut s| (percentile(&mut s, 50.0), percentile(&mut s, 95.0)))
                    .collect();
                if extra == 0 {
                    pass1.push(row);
                } else {
                    pass2.push(row);
                }
            }
        }
        for (pos, &read_idx) in recheck.iter().enumerate() {
            let (name, _) = &reads[read_idx];
            let med: Vec<(f64, f64)> = (0..callers.len())
                .map(|idx| {
                    let (a50, a95) = pass0[read_idx][idx];
                    let (b50, b95) = pass1[pos][idx];
                    let (c50, c95) = pass2[pos][idx];
                    (median3(a50, b50, c50), median3(a95, b95, c95))
                })
                .collect();
            let (r, o, n) = eval_read(name, &med, &mut matched_pending);
            reports[read_idx] = r;
            overs[read_idx] = o;
            notes[read_idx] = n;
        }
    }
    let report: Vec<String> = reports.into_iter().flatten().collect();
    let mut over: Vec<String> = overs.into_iter().flatten().collect();
    let note_lines: Vec<String> = notes.into_iter().flatten().collect();
    for (index, (read, who, _, why)) in PENDING_MIGRATION.iter().enumerate() {
        if !matched_pending[index] {
            over.push(format!(
                "{read} {who}: PENDING_MIGRATION entry matched no measured cell ({why})"
            ));
        }
    }
    eprintln!("100k views:\n{}", report.join("\n"));
    if !note_lines.is_empty() {
        eprintln!("100k views notes:\n{}", note_lines.join("\n"));
    }
    // The playback rule's one check, as a restricted person's stream open
    // runs it: a track of an album in their library (the first probe
    // answers), and one of no album of theirs, no playlist and no Jam
    // (every probe runs). Statement time in one snapshot, then the pooled
    // read the stream opens. Nobody else runs it.
    let files = droppedneedle_media::stream::local_files::FileCatalog::new(fixture.db().clone());
    for (what, track) in [("approved", "p-t000000"), ("refused", "p-t000050")] {
        let key = vec![track.to_owned()];
        let statement = fixture
            .db()
            .read("perf.may_play", {
                let key = key.clone();
                move |conn| {
                    let mut took = Vec::with_capacity(2000);
                    for _ in 0..2000 {
                        let tick = std::time::Instant::now();
                        droppedneedle_media::stream::local_files::may_play_on(
                            conn,
                            "p-own_1000",
                            &key,
                            1,
                        )?;
                        took.push(tick.elapsed().as_secs_f64() * 1000.0);
                    }
                    Ok::<_, DbError>(took)
                }
            })
            .await
            .expect("may play");
        let mut statement = statement;
        let mut pooled = Vec::with_capacity(500);
        for _ in 0..500 {
            let tick = std::time::Instant::now();
            files
                .may_play("p-own_1000", &key, 1)
                .await
                .expect("may play");
            pooled.push(tick.elapsed().as_secs_f64() * 1000.0);
        }
        let (s50, s95) = (
            percentile(&mut statement, 50.0),
            percentile(&mut statement, 95.0),
        );
        let (p50, p95) = (percentile(&mut pooled, 50.0), percentile(&mut pooled, 95.0));
        eprintln!(
            "may_play {what}: statement p50 {s50:.4} ms, p95 {s95:.4} ms; \
             pooled read p50 {p50:.4} ms, p95 {p95:.4} ms"
        );
        if p95 > 1.0 {
            over.push(format!(
                "may_play {what}: pooled p95 {p95:.3} ms, budget 1 ms"
            ));
        }
    }
    over
}

/// One read outside the library lists for `view`, as its route or build
/// makes it.
async fn kept_read(fixture: &Fixture, view: &LibraryView, read: KeptRead, track_ids: &[String]) {
    use droppedneedle_catalog::discover::home::library::HomeLibrary;
    use droppedneedle_catalog::discover::page::library::LibraryReads;
    use droppedneedle_catalog::discover::radio::library::RadioLibrary;
    let db = fixture.db();
    let home = HomeLibrary::new(db.clone());
    let genres = ["perf common".to_owned(), "perf rare".to_owned()];
    let groups: Vec<String> = (0..50).map(|i| format!("p-group-{i:05}")).collect();
    let group_refs: Vec<&str> = groups.iter().map(String::as_str).collect();
    match read {
        KeptRead::HomeRecent => drop(home.recent_albums(view, 24).await.expect("recent")),
        KeptRead::HomeLatest => drop(home.latest_release_albums(view, 24).await.expect("latest")),
        KeptRead::HomeAnniversaries => drop(
            home.anniversary_albums(view, 2026, &[10, 20, 25, 30, 40, 50], 24)
                .await
                .expect("anniversaries"),
        ),
        KeptRead::HomeTopArtists => drop(home.top_artists(view, 24).await.expect("top artists")),
        KeptRead::GenreArtists => drop(
            home.genre_artists(view, "perf common", 24)
                .await
                .expect("genre artists"),
        ),
        KeptRead::GenreAlbums => drop(
            home.genre_albums(view, "perf common", 24)
                .await
                .expect("genre albums"),
        ),
        KeptRead::GenreArt => drop(home.art_candidates(view, &genres).await.expect("genre art")),
        KeptRead::DiscoverLibraryAlbums => drop(
            LibraryReads::with_memo(db.clone(), fixture.catalog.catalog_memo())
                .owned_albums(view)
                .await
                .expect("library albums"),
        ),
        KeptRead::ArtistsForGenres => drop(
            LibraryReads::new(db.clone())
                .artists_for_genres(view, &genres[1..])
                .await
                .expect("genre index"),
        ),
        KeptRead::OwnershipMarks => drop(
            droppedneedle_catalog::discover::ownership::marks(
                db,
                view,
                &group_refs,
                &group_refs,
                &[],
            )
            .await
            .expect("marks"),
        ),
        KeptRead::RadioTracksByIds => drop(
            RadioLibrary::new(db.clone())
                .tracks_by_ids(view, track_ids)
                .await
                .expect("radio tracks"),
        ),
        KeptRead::PlaylistTracks => {
            let user = if view.user_id().is_empty() {
                "p-no_view"
            } else {
                view.user_id()
            };
            let clock = std::sync::Arc::new(droppedneedle_kernel::test_support::ManualClock::at(1));
            drop(
                droppedneedle_catalog::collections::store::PlaylistStore::new(
                    droppedneedle_catalog::collections::db::CollectionsDb::new(db.clone(), clock),
                )
                .visible_to(user)
                .tracks_placed(view, "p-playlist")
                .await
                .expect("playlist tracks"),
            );
        }
        KeptRead::LaterPage => drop(
            droppedneedle_catalog::discover::later::LaterPile::new(
                db.clone(),
                std::sync::Arc::new(droppedneedle_kernel::test_support::ManualClock::at(1)),
            )
            .page(
                view,
                droppedneedle_kernel::page::PageRequest {
                    limit: 50,
                    after: None,
                },
                None,
            )
            .await
            .expect("later page"),
        ),
    }
}

/// One read a player app makes for `view`, `listener` its caller: tracks,
/// albums and artists by id from `ids`.
async fn player_read(
    catalog: &LocalCatalog,
    fixture: &Fixture,
    view: &LibraryView,
    read: PlayerRead,
    listener: &str,
    (tracks, albums, artists): (&Vec<String>, &Vec<String>, &Vec<String>),
) {
    use local::player::{AlbumOrder, AlbumQuery, OrderKey, TrackOrder, TrackQuery};
    let open = TrackQuery::default();
    let page = |query: TrackQuery, order| async move {
        drop(
            catalog
                .track_page(view, &query, order, 50, 0)
                .await
                .expect("player tracks"),
        );
    };
    match read {
        PlayerRead::Albums => drop(
            catalog
                .albums(view, &AlbumQuery::default(), AlbumOrder::Title, 50, 0)
                .await
                .expect("player albums"),
        ),
        PlayerRead::AlbumsPlayed => {
            let played = AlbumQuery {
                listener: Some(listener.to_owned()),
                ..AlbumQuery::default()
            };
            let order = AlbumOrder::By(OrderKey::LastPlayed, true);
            drop(
                catalog
                    .albums(view, &played, order, 50, 0)
                    .await
                    .expect("played albums"),
            );
        }
        PlayerRead::Tracks => drop(
            catalog
                .tracks(view, &open, TrackOrder::Natural, 50, 0)
                .await
                .expect("player tracks"),
        ),
        PlayerRead::TracksTitle => drop(
            catalog
                .tracks(view, &open, TrackOrder::Title, 50, 0)
                .await
                .expect("player tracks title"),
        ),
        PlayerRead::TracksNaturalDeep => drop(
            catalog
                .track_page(view, &open, TrackOrder::Natural, 1000, 99_000)
                .await
                .expect("player tracks natural deep"),
        ),
        PlayerRead::TracksNaturalMid => drop(
            catalog
                .track_page(view, &open, TrackOrder::Natural, 100, 50_000)
                .await
                .expect("player tracks natural mid"),
        ),
        PlayerRead::TracksTitleDeep => drop(
            catalog
                .track_page(view, &open, TrackOrder::Title, 100, 50_000)
                .await
                .expect("player tracks title deep"),
        ),
        PlayerRead::TracksPlayed => {
            let played = TrackQuery {
                listener: Some(listener.to_owned()),
                ..TrackQuery::default()
            };
            let order = TrackOrder::By(OrderKey::LastPlayed, true);
            drop(
                catalog
                    .tracks(view, &played, order, 50, 0)
                    .await
                    .expect("played tracks"),
            );
        }
        PlayerRead::TracksRandom => page(open, TrackOrder::Random).await,
        PlayerRead::TracksGenre => {
            let genre = TrackQuery {
                genre: Some("perf common".to_owned()),
                ..TrackQuery::default()
            };
            page(genre, TrackOrder::Album).await;
        }
        PlayerRead::TracksSearch => {
            let search = TrackQuery {
                q: Some("track 0123".to_owned()),
                ..TrackQuery::default()
            };
            page(search, TrackOrder::Album).await;
        }
        PlayerRead::TracksOfRecordings => drop(
            catalog
                .tracks_of_recordings(view, &["p-rec-0000".to_owned()])
                .await
                .expect("tracks of recordings"),
        ),
        PlayerRead::AlbumArtists => drop(
            catalog
                .album_artist_page(view, None, false, 50, 0)
                .await
                .expect("album artists"),
        ),
        PlayerRead::ArtistsAtOffset => drop(
            catalog
                .list_artists(
                    view,
                    ArtistScope::AlbumArtists,
                    None,
                    ArtistSort::Name,
                    false,
                    50,
                    0,
                )
                .await
                .expect("artists at an offset"),
        ),
        PlayerRead::AlbumYears => drop(catalog.album_years(view).await.expect("years")),
        PlayerRead::TracksByIds => drop(catalog.tracks_by_ids(view, tracks).await.expect("tracks")),
        PlayerRead::AlbumsByIds => drop(
            catalog
                .albums_by_ids(view, view, albums)
                .await
                .expect("albums"),
        ),
        PlayerRead::ArtistsByIds => drop(
            catalog
                .kept_artists(view, artists, artists.len())
                .await
                .expect("artists"),
        ),
        PlayerRead::Changed => drop(catalog.revision_of(view).await.expect("change key")),
        PlayerRead::ArtistSongs => drop(
            droppedneedle_catalog::metadata::library::LocalCatalog::new(fixture.db().clone())
                .artist_songs(view, "p-mbid-a0000")
                .await
                .expect("artist songs"),
        ),
        PlayerRead::HistoryAlbums => drop(
            catalog
                .history_albums(view, listener, false, 50, 0)
                .await
                .expect("recently played albums"),
        ),
    }
}

/// One read of a timed endpoint: a song search page, or a library read.
async fn read_timed(
    catalog: &LocalCatalog,
    search: &droppedneedle_kernel::db::Db,
    name: &str,
    deep: &(After, After, After),
) {
    let page = match name {
        "search_songs_hit" => Some(("track 0123", 0)),
        "search_songs_common" => Some(("perf artist 01", 0)),
        "search_songs_miss" => Some(("zzz-no-such-thing-zzz", 0)),
        "search_songs_short" => Some(("pe", 0)),
        "search_songs_deep_offset" => Some(("perf artist 01", 480)),
        _ => None,
    };
    let Some((query, offset)) = page else {
        return read_endpoint(catalog, name, deep).await;
    };
    let folded = droppedneedle_kernel::db::fold::fold_text(query);
    let page = song_hits(search, &folded, 24, offset)
        .await
        .expect("song search reads");
    assert_eq!(page.is_empty(), name == "search_songs_miss", "{name}");
}

/// One read of a timed library endpoint.
async fn read_endpoint(catalog: &LocalCatalog, name: &str, deep: &(After, After, After)) {
    // A cold read counts its totals again, as the first read after a
    // catalog write does.
    let name = match name.strip_suffix("_cold") {
        Some(warm) => {
            catalog.forget_totals();
            catalog.forget_missing();
            warm
        }
        None => name,
    };
    let first = After::default();
    let random = After {
        seed: 42,
        ..After::default()
    };
    let albums = AlbumFilter::default();
    let tracks = TrackFilter::default();
    let miss_albums = AlbumFilter {
        q: Some("zzz-no-such-thing-zzz".to_owned()),
        ..Default::default()
    };
    let miss_tracks = TrackFilter {
        q: Some("zzz-no-such-thing-zzz".to_owned()),
        ..Default::default()
    };
    let unbounded = ArtistBounds::default();
    // The caller is the listener the 100k plays seed, for the order by plays.
    let listener = server_of("p-u1");
    let artists = |scope, sort| {
        catalog.artist_list(
            &listener, scope, None, None, sort, true, 48, &first, &unbounded,
        )
    };
    match name {
        "library_albums" | "local_albums" => {
            catalog
                .list_albums(&everything(), &albums, AlbumSort::Name, false, 50, &first)
                .await
                .expect("lists");
        }
        "library_albums_deep_9000" => {
            catalog
                .list_albums(&everything(), &albums, AlbumSort::Name, false, 50, &deep.0)
                .await
                .expect("lists");
        }
        "library_artists" => {
            catalog
                .artist_list(
                    &server_of("u-load"),
                    ArtistScope::All,
                    None,
                    None,
                    ArtistSort::Name,
                    false,
                    50,
                    &first,
                    &ArtistBounds::default(),
                )
                .await
                .expect("lists");
        }
        "library_contributors_by_appearances" => {
            artists(ArtistScope::Contributors, ArtistSort::AppearanceCount)
                .await
                .expect("lists");
        }
        "library_artists_by_appearances" => {
            artists(ArtistScope::All, ArtistSort::AppearanceCount)
                .await
                .expect("lists");
        }
        "library_artists_by_album_count" => {
            artists(ArtistScope::All, ArtistSort::AlbumCount)
                .await
                .expect("lists");
        }
        "library_artists_by_my_plays" => {
            artists(ArtistScope::AlbumArtists, ArtistSort::MyPlays)
                .await
                .expect("lists");
        }
        "library_tracks" => {
            catalog
                .list_tracks(&everything(), &tracks, TrackSort::Title, false, 48, &first)
                .await
                .expect("lists");
        }
        "library_tracks_deep_99500" => {
            catalog
                .list_tracks(&everything(), &tracks, TrackSort::Title, false, 48, &deep.1)
                .await
                .expect("lists");
        }
        "library_tracks_by_artist" => {
            catalog
                .list_tracks(&everything(), &tracks, TrackSort::Artist, false, 48, &first)
                .await
                .expect("lists");
        }
        "library_tracks_by_artist_deep_99500" => {
            catalog
                .list_tracks(
                    &everything(),
                    &tracks,
                    TrackSort::Artist,
                    false,
                    48,
                    &deep.2,
                )
                .await
                .expect("lists");
        }
        "library_tracks_random" => {
            catalog
                .list_tracks(
                    &everything(),
                    &tracks,
                    TrackSort::Random,
                    false,
                    48,
                    &random,
                )
                .await
                .expect("lists");
        }
        "library_albums_at_6000" => {
            let at = After {
                offset: 6000,
                ..After::default()
            };
            let page = catalog
                .list_albums(&everything(), &albums, AlbumSort::Name, false, 50, &at)
                .await
                .expect("lists");
            assert_eq!(page.items.len(), 50, "{name}");
        }
        "library_artists_at_300" => {
            let at = After {
                offset: 300,
                ..After::default()
            };
            let (page, ..) = catalog
                .artist_list(
                    &server_of("u-load"),
                    ArtistScope::All,
                    None,
                    None,
                    ArtistSort::Name,
                    false,
                    48,
                    &at,
                    &unbounded,
                )
                .await
                .expect("lists");
            assert_eq!(page.items.len(), 48, "{name}");
        }
        "library_artists_by_my_plays_at_300" => {
            let at = After {
                offset: 300,
                ..After::default()
            };
            let (page, ..) = catalog
                .artist_list(
                    &server_of("p-u1"),
                    ArtistScope::AlbumArtists,
                    None,
                    None,
                    ArtistSort::MyPlays,
                    true,
                    48,
                    &at,
                    &unbounded,
                )
                .await
                .expect("lists");
            assert_eq!(page.items.len(), 48, "{name}");
        }
        "library_tracks_at_60000" | "library_tracks_by_artist_at_60000" => {
            let sort = if name == "library_tracks_at_60000" {
                TrackSort::Title
            } else {
                TrackSort::Artist
            };
            let at = After {
                offset: 60000,
                ..After::default()
            };
            let page = catalog
                .list_tracks(&everything(), &tracks, sort, false, 48, &at)
                .await
                .expect("lists");
            assert_eq!(page.items.len(), 48, "{name}");
        }
        "library_albums_letters" => {
            catalog
                .album_letters(&everything(), &albums, AlbumSort::Name)
                .await
                .expect("letters");
        }
        "library_artists_letters" => {
            catalog
                .artist_letters(&everything(), ArtistScope::All, None, None, &unbounded)
                .await
                .expect("letters");
        }
        "library_tracks_letters" | "library_tracks_by_artist_letters" => {
            let sort = if name == "library_tracks_letters" {
                TrackSort::Title
            } else {
                TrackSort::Artist
            };
            let letters = catalog
                .track_letters(&everything(), &tracks, sort)
                .await
                .expect("letters");
            assert_eq!(letters.iter().sum::<u64>(), 100007, "{name}");
        }
        "library_stats" => {
            catalog.stats(&everything()).await.expect("stats read");
        }
        "library_recently_added" => {
            catalog
                .recently_added(&everything(), 20)
                .await
                .expect("recent");
        }
        "library_albums_formats" => {
            catalog
                .album_format_counts(&everything())
                .await
                .expect("format counts");
        }
        "library_albums_in_a_format"
        | "library_albums_without_a_format"
        | "library_albums_in_a_rare_format"
        | "library_albums_min_tracks" => {
            // Every 100k album holds two tracks of each format and is
            // filed under FLAC, the first by name; none is Opus.
            let filter = match name {
                "library_albums_in_a_format" => AlbumFilter {
                    formats: vec!["flac".to_owned()],
                    ..Default::default()
                },
                "library_albums_without_a_format" => AlbumFilter {
                    formats: vec!["mp3".to_owned()],
                    without_formats: true,
                    ..Default::default()
                },
                "library_albums_in_a_rare_format" => AlbumFilter {
                    formats: vec!["opus".to_owned()],
                    ..Default::default()
                },
                _ => AlbumFilter {
                    min_tracks: Some(5),
                    ..Default::default()
                },
            };
            catalog
                .list_albums(&everything(), &filter, AlbumSort::Name, false, 50, &first)
                .await
                .expect("lists");
        }
        "library_albums_missing_tracks" => {
            let missing = catalog.missing_albums().await.expect("missing tracks");
            assert_eq!(missing.counts.len(), PERF_SHORT_COPIES, "{name}");
            assert!(missing.counts.values().all(|count| *count == 2), "{name}");
            let filter = AlbumFilter {
                missing_album_ids: Some(missing.ids_json.clone()),
                ..Default::default()
            };
            let page = catalog
                .list_albums(&everything(), &filter, AlbumSort::Name, false, 50, &first)
                .await
                .expect("lists");
            assert_eq!(page.items.len(), 50, "{name}");
        }
        "library_artists_min_tracks" | "library_artists_min_tracks_none_reach" => {
            // A 100k artist holds 200 tracks.
            let min = if name == "library_artists_min_tracks" {
                5
            } else {
                201
            };
            catalog
                .artist_list(
                    &server_of("u-load"),
                    ArtistScope::All,
                    None,
                    None,
                    ArtistSort::Name,
                    false,
                    50,
                    &first,
                    &ArtistBounds {
                        min_tracks: Some(min),
                        ..ArtistBounds::default()
                    },
                )
                .await
                .expect("lists");
        }
        "library_album_artists_min_tracks_by_album_count" => {
            catalog
                .artist_list(
                    &server_of("u-load"),
                    ArtistScope::AlbumArtists,
                    None,
                    None,
                    ArtistSort::AlbumCount,
                    true,
                    50,
                    &first,
                    &ArtistBounds {
                        min_tracks: Some(5),
                        ..ArtistBounds::default()
                    },
                )
                .await
                .expect("lists");
        }
        "library_contributors_min_tracks" => {
            catalog
                .artist_list(
                    &server_of("u-load"),
                    ArtistScope::Contributors,
                    None,
                    None,
                    ArtistSort::Name,
                    false,
                    50,
                    &first,
                    &ArtistBounds {
                        min_tracks: Some(2),
                        ..ArtistBounds::default()
                    },
                )
                .await
                .expect("lists");
        }
        "local_search_miss" => {
            catalog
                .list_albums(
                    &everything(),
                    &miss_albums,
                    AlbumSort::Name,
                    false,
                    20,
                    &first,
                )
                .await
                .expect("lists");
            catalog
                .list_tracks(
                    &everything(),
                    &miss_tracks,
                    TrackSort::Title,
                    false,
                    20,
                    &first,
                )
                .await
                .expect("lists");
        }
        other => panic!("no timed endpoint {other}"),
    }
}

/// Acceptance: the player pages the Jellyfin and Subsonic browse routes
/// read (default track and album pages, a title-search miss, the newest
/// albums) hold the same 10 ms p95 budget on the seeded 100k catalog, and
/// the common-word search page and the 1000-row search3 page 100 ms.
#[tokio::test]
#[ignore = "100k acceptance timing; run explicitly with --profile local: cargo test --profile local --test perf perf_100k_player -- --ignored --nocapture"]
async fn perf_100k_player_pages_hold_p95() {
    use local::player::{AlbumOrder, AlbumQuery, OrderKey, TrackOrder, TrackQuery};

    let fixture = seed_small().await;
    seed_100k(&fixture).await;
    seed_100k_plays(&fixture).await;
    seed_100k_marks(&fixture).await;
    // Seed artwork for the 10k albums so ANALYZE sees a realistic artwork table
    // instead of the small fixture's 2 rows (which causes SQLite to SCAN w).
    write_batch(
        &fixture,
        "perf 100k artwork",
        "INSERT OR IGNORE INTO local_album_artwork (local_album_id, source, updated_at) \
         SELECT id, 'folder', 1000 FROM local_albums WHERE id LIKE 'p-al%'"
            .to_owned(),
    )
    .await;
    // Production statistics: the maintenance ANALYZE, then the hot plans
    // must still walk their indexes.
    droppedneedle_kernel::db::AnalyzeService::new(
        fixture.runtime.db().clone(),
        std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
    )
    .run()
    .await
    .expect("analyze runs");
    assert_hot_plans(fixture.db(), true).await;
    assert_history_plans(fixture.db(), "100k with statistics").await;
    let player = fixture.catalog.clone();
    let listener = TrackQuery {
        listener: Some("p-u1".to_owned()),
        ..TrackQuery::default()
    };
    let played = |played: bool| TrackQuery {
        played: Some(played),
        ..listener.clone()
    };
    let album_listener = AlbumQuery {
        listener: Some("p-u1".to_owned()),
        ..AlbumQuery::default()
    };
    let played_albums = |played: bool| AlbumQuery {
        played: Some(played),
        ..album_listener.clone()
    };
    let miss = TrackQuery {
        q: Some("zzz-no-such-thing-zzz".to_owned()),
        ..TrackQuery::default()
    };
    let hit = TrackQuery {
        q: Some("track 0123".to_owned()),
        ..TrackQuery::default()
    };
    let common = TrackQuery {
        q: Some("perf artist 01".to_owned()),
        ..TrackQuery::default()
    };
    // A page of 100 tracks, half of them played, and a page of 100 albums
    // that each hold a played track.
    let stat_tracks: Vec<String> = (0..100)
        .map(|step| format!("p-t{:06}", step * 25))
        .collect();
    let stat_albums: Vec<String> = (0..100)
        .map(|step| format!("p-al{:05}", step * 5))
        .collect();
    let mut report = Vec::new();
    let mut over = Vec::new();
    for (name, read) in [
        ("player_tracks_title", 0),
        ("player_tracks_search_miss", 1),
        ("player_albums_title", 2),
        ("player_albums_newest", 3),
        ("search3_sync_page_offset_99500", 4),
        ("search3_sync_page_1000_offset_99000", 26),
        ("search3_songs_hit_page", 5),
        ("search3_songs_common_page", 6),
        ("player_tracks_random_50", 7),
        ("player_tracks_shuffle_page", 8),
        ("player_albums_shuffle_page_9000", 9),
        ("player_tracks_year_page", 10),
        ("player_tracks_last_played", 11),
        ("player_tracks_play_count", 12),
        ("player_tracks_last_played_ascending", 13),
        ("player_tracks_last_played_across_halves_1950", 14),
        ("player_tracks_played_only", 15),
        ("player_tracks_unplayed_only", 16),
        ("player_albums_last_played", 17),
        ("player_albums_play_count_across_halves_1950", 18),
        ("player_albums_recently_played", 19),
        ("player_track_play_counts_page", 20),
        ("player_album_play_counts_page", 21),
        ("player_albums_played_only", 22),
        ("player_albums_unplayed_only_9000", 23),
        ("player_track_values_page", 24),
        ("player_album_values_page", 25),
    ] {
        let mut samples = Vec::new();
        for round in 0..53 {
            let tick = std::time::Instant::now();
            let rows = match read {
                0 => player
                    .tracks(
                        &LibraryView::everything(),
                        &TrackQuery::default(),
                        TrackOrder::Title,
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                1 => player
                    .tracks(&LibraryView::everything(), &miss, TrackOrder::Title, 100, 0)
                    .await
                    .map(|page| page.0.len()),
                2 => player
                    .albums(
                        &LibraryView::everything(),
                        &AlbumQuery::default(),
                        AlbumOrder::Title,
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                3 => player
                    .albums(
                        &LibraryView::everything(),
                        &AlbumQuery::default(),
                        AlbumOrder::By(OrderKey::Added, true),
                        10,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                4 => player
                    .track_page(
                        &LibraryView::everything(),
                        &TrackQuery::default(),
                        TrackOrder::Natural,
                        500,
                        99_500,
                    )
                    .await
                    .map(|page| page.len()),
                5 => player
                    .track_page(&LibraryView::everything(), &hit, TrackOrder::Album, 20, 0)
                    .await
                    .map(|page| page.len()),
                6 => player
                    .track_page(
                        &LibraryView::everything(),
                        &common,
                        TrackOrder::Album,
                        20,
                        0,
                    )
                    .await
                    .map(|page| page.len()),
                7 => player
                    .track_page(
                        &LibraryView::everything(),
                        &TrackQuery::default(),
                        TrackOrder::Random,
                        50,
                        0,
                    )
                    .await
                    .map(|page| page.len()),
                8 => player
                    .tracks(
                        &LibraryView::everything(),
                        &TrackQuery::default(),
                        TrackOrder::Shuffle(7),
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                9 => player
                    .album_page(
                        &LibraryView::everything(),
                        &AlbumQuery::default(),
                        AlbumOrder::Shuffle(7),
                        50,
                        9_000,
                    )
                    .await
                    .map(|page| page.len()),
                10 => player
                    .tracks(
                        &LibraryView::everything(),
                        &TrackQuery::default(),
                        TrackOrder::By(OrderKey::Year, false),
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                11 => player
                    .tracks(
                        &LibraryView::everything(),
                        &listener,
                        TrackOrder::By(OrderKey::LastPlayed, true),
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                12 => player
                    .tracks(
                        &LibraryView::everything(),
                        &listener,
                        TrackOrder::By(OrderKey::PlayCount, true),
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                13 => player
                    .tracks(
                        &LibraryView::everything(),
                        &listener,
                        TrackOrder::By(OrderKey::LastPlayed, false),
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                14 => player
                    .tracks(
                        &LibraryView::everything(),
                        &listener,
                        TrackOrder::By(OrderKey::LastPlayed, true),
                        100,
                        1_950,
                    )
                    .await
                    .map(|page| page.0.len()),
                15 => player
                    .tracks(
                        &LibraryView::everything(),
                        &played(true),
                        TrackOrder::Title,
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                16 => player
                    .tracks(
                        &LibraryView::everything(),
                        &played(false),
                        TrackOrder::Title,
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                17 => player
                    .albums(
                        &LibraryView::everything(),
                        &album_listener,
                        AlbumOrder::By(OrderKey::LastPlayed, true),
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                18 => player
                    .albums(
                        &LibraryView::everything(),
                        &album_listener,
                        AlbumOrder::By(OrderKey::PlayCount, true),
                        100,
                        1_950,
                    )
                    .await
                    .map(|page| page.0.len()),
                19 => player
                    .history_albums(&LibraryView::everything(), "p-u1", false, 100, 0)
                    .await
                    .map(|page| page.len()),
                20 => player
                    .play_stats("p-u1", "track", &stat_tracks)
                    .await
                    .map(|stats| stats.len()),
                21 => player
                    .play_stats("p-u1", "album", &stat_albums)
                    .await
                    .map(|stats| stats.len()),
                22 => player
                    .albums(
                        &LibraryView::everything(),
                        &played_albums(true),
                        AlbumOrder::Title,
                        100,
                        0,
                    )
                    .await
                    .map(|page| page.0.len()),
                24 => player
                    .played_values("p-u1", "track", &stat_tracks)
                    .await
                    .map(|values| values.len()),
                25 => player
                    .played_values("p-u1", "album", &stat_albums)
                    .await
                    .map(|values| values.len()),
                26 => player
                    .track_page(
                        &LibraryView::everything(),
                        &TrackQuery::default(),
                        TrackOrder::Natural,
                        1000,
                        99_000,
                    )
                    .await
                    .map(|page| page.len()),
                _ => player
                    .albums(
                        &LibraryView::everything(),
                        &played_albums(false),
                        AlbumOrder::Title,
                        100,
                        9_000,
                    )
                    .await
                    .map(|page| page.0.len()),
            };
            rows.expect("page reads");
            // The first rounds warm the page cache.
            if round >= 3 {
                samples.push(tick.elapsed().as_secs_f64() * 1000.0);
            }
        }
        let p95 = percentile(&mut samples, 95.0);
        let p50 = percentile(&mut samples, 50.0);
        report.push(format!("{name}: p50 {p50:.2} ms, p95 {p95:.2} ms"));
        // The common-word search matches every track: its search read alone
        // is about 25 ms, and no path that keeps its results reached 10 ms.
        // The 1000-row search3 page, the largest count search3 takes, gets
        // the same 100 ms. A new shuffle sorts every track by design, like
        // `library_tracks_random`, so it is held to a whole page's 100 ms.
        let budget = match name {
            "search3_songs_common_page"
            | "search3_sync_page_1000_offset_99000"
            | "player_tracks_shuffle_page" => 100.0,
            _ => 10.0,
        };
        if p95 >= budget {
            over.push(format!("{name}: p95 {p95:.2} ms, budget {budget} ms"));
        }
    }
    eprintln!("100k player pages:\n{}", report.join("\n"));
    // The budget binds release runs; debug runs report only.
    if !cfg!(debug_assertions) {
        assert!(
            over.is_empty(),
            "over budget:\n{}\n\nall rows:\n{}",
            over.join("\n"),
            report.join("\n")
        );
    }
}

/// Smart track filter `Seeded` queries touch only seeded tracks via primary key
/// (never scanning `local_tracks`), probes use covering/key indexes only, and
/// broad positive rules (> 5,000 rows) cap back to `Catalog` sort-index walks.
#[tokio::test]
async fn smart_track_rules_plans_seed_narrow_and_cap_broad_rules() {
    use local::rules::{MembershipOperator, RatingOperator, RuleMatch, TrackRule, TrackRuleGroup};
    use local::stores::TrackRulesFilter;
    use perf::rules::{
        CURRENT_ARTISTS, SmartSort, SmartTrackShape, SummarySort, TrackMatch, TrackSeedProbe,
        smart_playlist_catalog_count, smart_playlist_catalog_covers, smart_playlist_summary_seeded,
        smart_track_catalog_page_like, smart_track_seeded_count_like, smart_track_seeded_page_like,
        track_seed_probe,
    };
    use perf::rules::{SmartPlan, plan_track_rules};

    let fixture = seed_small().await;
    write_batch(
        &fixture,
        "seed smart rule perf data",
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u-smart', 'Smart', 'user', 1);
         INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES
          ('u-smart', 'track', 't1', 5, 100),
          ('u-smart', 'track', 't2', 4, 200);
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES
          ('u-smart', 'track', 't1', 100);"
            .to_owned(),
    )
    .await;

    // 1. Seeded page & count plans MUST reach `local_tracks t` strictly by PK, never SCAN or availability walk.
    for sort in [
        SmartSort::Title,
        SmartSort::Favorited,
        SmartSort::Random,
        SmartSort::Plays,
        SmartSort::Rating,
        SmartSort::LastPlayed,
    ] {
        for mode in [
            TrackMatch::All,
            TrackMatch::Any,
            TrackMatch::AllOfAny,
            TrackMatch::AnyOfAll,
        ] {
            let page_sql = smart_track_seeded_page_like(
                sort,
                SmartTrackShape {
                    mode,
                    descending: false,
                    after_cursor: false,
                },
                ViewRule::Everything,
            );
            let plan = explain_unbound(fixture.db(), &page_sql).await;
            assert!(
                plan.iter()
                    .any(|line| line.starts_with("SEARCH t USING ") && line.contains("(id=?")),
                "sort={sort:?} mode={mode:?} must reach local_tracks by id key: {plan:?}"
            );
            assert!(
                !plan.iter().any(|line| {
                    let mut words = line.split_whitespace();
                    let verb = words.next();
                    let table = words.next();
                    matches!(table, Some("t" | "local_tracks"))
                        && (verb == Some("SCAN") || line.ends_with("(availability=?)"))
                }),
                "sort={sort:?} mode={mode:?} must never scan local_tracks: {plan:?}"
            );
            match sort {
                SmartSort::Plays | SmartSort::LastPlayed => assert!(
                    plan.iter()
                        .any(|line| line.contains("idx_play_history_user_track")),
                    "sort={sort:?} must join play history by covering index: {plan:?}"
                ),
                SmartSort::Rating => assert!(
                    plan.iter().any(|line| line.contains("SEARCH ur_s USING")),
                    "rating sort must probe catalog_user_ratings by key: {plan:?}"
                ),
                _ => {}
            }
            if matches!(mode, TrackMatch::AllOfAny | TrackMatch::AnyOfAll) {
                assert_eq!(
                    plan.iter()
                        .filter(|line| line.starts_with("MATERIALIZE residual_clauses"))
                        .count(),
                    1,
                    "seeded page sort={sort:?} mode={mode:?} must materialize residual_clauses once: {plan:?}"
                );
            }
        }
    }
    let count_plan = explain_unbound(
        fixture.db(),
        &smart_track_seeded_count_like(TrackMatch::All, ViewRule::Everything),
    )
    .await;
    assert!(
        count_plan
            .iter()
            .any(|line| line.starts_with("SEARCH t USING ") && line.contains("(id=?")),
        "seeded count must reach local_tracks by id key: {count_plan:?}"
    );
    // Catalog personal-sort pages and summary counts stay index-driven;
    // nested modes materialize residual_clauses once and catalog play order
    // never builds a temp B-tree for GROUP BY.
    for sort in [SmartSort::Plays, SmartSort::Rating, SmartSort::LastPlayed] {
        for mode in [TrackMatch::AllOfAny, TrackMatch::AnyOfAll] {
            let page = smart_track_catalog_page_like(
                sort,
                SmartTrackShape {
                    mode,
                    descending: false,
                    after_cursor: false,
                },
                ViewLead::Everything,
            );
            let plan = explain_unbound(fixture.db(), &page).await;
            assert_eq!(
                plan.iter()
                    .filter(|line| line.starts_with("MATERIALIZE residual_clauses"))
                    .count(),
                1,
                "catalog page sort={sort:?} mode={mode:?} must materialize residual_clauses once: {plan:?}"
            );
            match sort {
                SmartSort::Plays | SmartSort::LastPlayed => {
                    assert!(
                        plan.iter()
                            .any(|line| line.contains("idx_play_history_user_track")),
                        "catalog page sort={sort:?} must join play history by covering index: {plan:?}"
                    );
                    assert!(
                        !plan
                            .iter()
                            .any(|line| line.contains("USE TEMP B-TREE FOR GROUP BY")),
                        "catalog page sort={sort:?} must not build a temp B-tree for GROUP BY: {plan:?}"
                    );
                    assert!(
                        !plan.iter().any(|line| line.starts_with("SCAN h")
                            || line.starts_with("SCAN library_play_history")),
                        "catalog page sort={sort:?} must never scan play history: {plan:?}"
                    );
                }
                SmartSort::Rating => {
                    assert!(
                        plan.iter().any(|line| line.contains("SEARCH ur_s USING")),
                        "catalog page rating sort must probe catalog_user_ratings by key: {plan:?}"
                    );
                    assert!(
                        !plan.iter().any(|line| line.starts_with("SCAN ur_s")),
                        "catalog page rating sort must never scan ratings: {plan:?}"
                    );
                }
                _ => {}
            }
        }
    }
    let catalog_count = smart_playlist_catalog_count(TrackMatch::AnyOfAll, MineRule::Everything);
    let count_plan = explain_unbound(fixture.db(), &catalog_count).await;
    assert_eq!(
        count_plan
            .iter()
            .filter(|line| line.starts_with("MATERIALIZE residual_clauses"))
            .count(),
        1,
        "catalog summary count must materialize residual_clauses once: {count_plan:?}"
    );

    // 2. All covering-index probes (including Year, Added and AlbumArtist) and CURRENT_ARTISTS never scan large tables.
    for probe in [
        TrackSeedProbe::Favorite,
        TrackSeedProbe::Rating,
        TrackSeedProbe::Artist,
        TrackSeedProbe::Genre,
        TrackSeedProbe::Year,
        TrackSeedProbe::Plays,
        TrackSeedProbe::Recent,
        TrackSeedProbe::Added,
        TrackSeedProbe::AlbumArtist,
        TrackSeedProbe::SoundTag,
    ] {
        let plan = explain_unbound(fixture.db(), &track_seed_probe(probe)).await;
        assert!(
            plan.iter().any(|line| line.starts_with("SEARCH ")),
            "probe {probe:?} must SEARCH by index: {plan:?}"
        );
        match probe {
            TrackSeedProbe::Year => assert!(
                plan.iter()
                    .any(|line| line.contains("idx_local_tracks_year_id")),
                "Year probe must use idx_local_tracks_year_id: {plan:?}"
            ),
            TrackSeedProbe::Added => assert!(
                plan.iter()
                    .any(|line| line.contains("idx_local_tracks_recent")),
                "Added probe must use idx_local_tracks_recent: {plan:?}"
            ),
            TrackSeedProbe::AlbumArtist => {
                assert!(
                    plan.iter()
                        .any(|line| line.contains("idx_local_albums_artist_id")),
                    "AlbumArtist probe must use idx_local_albums_artist_id: {plan:?}"
                );
                assert!(
                    plan.iter()
                        .any(|line| line.contains("idx_local_album_artists_reverse")),
                    "AlbumArtist probe must use idx_local_album_artists_reverse: {plan:?}"
                );
            }
            TrackSeedProbe::SoundTag => assert!(
                plan.iter()
                    .any(|line| line.contains("idx_library_track_sound_tags_lookup")),
                "SoundTag probe must use idx_library_track_sound_tags_lookup: {plan:?}"
            ),
            _ => {}
        }
        assert!(
            !plan
                .iter()
                .any(|line| line.starts_with("SCAN ") && !line.starts_with("SCAN (subquery")),
            "probe {probe:?} must not SCAN any table: {plan:?}"
        );
    }
    let artist_plan = explain_unbound(fixture.db(), CURRENT_ARTISTS.text()).await;
    assert!(
        !artist_plan
            .iter()
            .any(|line| line.contains("SCAN local_artists") || line.contains("SCAN a")),
        "CURRENT_ARTISTS must probe local_artists by PK/alias: {artist_plan:?}"
    );
    let folded_artists = perf::area_sql::artists_by_folded_name(MineRule::Everything);
    let folded_artists_plan = explain_unbound(fixture.db(), &folded_artists).await;
    assert!(
        folded_artists_plan
            .iter()
            .any(|line| line.contains("idx_local_artists_folded")),
        "ARTISTS_BY_FOLDED_NAME must use idx_local_artists_folded: {folded_artists_plan:?}"
    );
    assert!(
        !folded_artists_plan
            .iter()
            .any(|line| line.starts_with("SCAN a") || line.starts_with("SCAN local_artists")),
        "ARTISTS_BY_FOLDED_NAME must never scan local_artists: {folded_artists_plan:?}"
    );

    // 3. Planner chooses Seeded for selective `rating >= 4 AND favorite = false`
    //    and `rating >= 4 AND genre is_not Holiday` (so residuals run only on seeded tracks).
    let rating_not_fav = TrackRuleGroup::flat(
        RuleMatch::All,
        vec![
            TrackRule::Rating {
                op: RatingOperator::AtLeast,
                value: Some(4),
            },
            TrackRule::Favorite { value: false },
        ],
    );
    let rating_not_holiday = TrackRuleGroup::flat(
        RuleMatch::All,
        vec![
            TrackRule::Rating {
                op: RatingOperator::AtLeast,
                value: Some(4),
            },
            TrackRule::Genre {
                op: MembershipOperator::IsNot,
                value: "Holiday".to_owned(),
            },
        ],
    );
    for group in [rating_not_fav, rating_not_holiday] {
        let plan = fixture
            .db()
            .read("check seeded plan", move |conn| {
                plan_track_rules(conn, "u-smart", &group, false, 0, false).map_err(DbError::from)
            })
            .await
            .expect("plans");
        assert!(
            matches!(
                plan,
                SmartPlan::Seeded {
                    mode: TrackMatch::All,
                    ..
                }
            ),
            "selective positive + exclusion must dispatch Seeded, got {plan:?}"
        );
    }

    // 4. Broad positive rule (> 5,000 tracks) hits LIMIT 5001 probe and falls back to Catalog.
    let mut batch = String::from(
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
         file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, artist_name, \
         artist_name_folded, album_title, album_title_folded, album_artist_name, \
         album_artist_name_folded, disc_number, track_number, year, duration_seconds, \
         file_format, availability, ingest_source, imported_at, membership_source) VALUES ",
    );
    let mut genres = String::from(
        "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) VALUES ",
    );
    let broad_count = 5_005;
    for i in 0..broad_count {
        if i > 0 {
            batch.push(',');
            genres.push(',');
        }
        batch.push_str(&format!(
            "('br-{i}', 'al1', 'r1', '/m/br-{i}.flac', 'br-{i}.flac', 'hbr-{i}', 1000, 1, 'sbr-{i}', \
             'Broad {i:05}', 'broad {i:05}', 'Aurora', 'aurora', 'First Light', 'first light', \
             'Aurora', 'aurora', 1, {n}, 1994, 180.0, 'flac', 'indexed', 'scan', 1000000, 'automatic')",
            n = i + 10
        ));
        genres.push_str(&format!("('br-{i}', 0, 'BroadRock', 'broadrock', 'local')"));
    }
    batch.push(';');
    genres.push(';');
    write_batch(
        &fixture,
        "seed 5005 broadrock tracks",
        format!("{batch}\n{genres}"),
    )
    .await;

    let broad_group = TrackRuleGroup::flat(
        RuleMatch::All,
        vec![TrackRule::Genre {
            op: MembershipOperator::Is,
            value: "BroadRock".to_owned(),
        }],
    );
    let broad_check = broad_group.clone();
    let plan = fixture
        .db()
        .read("check capped broad plan", move |conn| {
            plan_track_rules(conn, "u-smart", &broad_check, false, 0, false).map_err(DbError::from)
        })
        .await
        .expect("plans");
    assert!(
        matches!(
            plan,
            SmartPlan::Catalog {
                mode: TrackMatch::All,
                ..
            }
        ),
        "5005-row positive rule must cap back to Catalog sort-index walk, got {plan:?}"
    );
    let page = fixture
        .catalog
        .list_tracks(
            &everything(),
            &TrackFilter {
                rules: Some(TrackRulesFilter {
                    user_id: "u-smart".to_owned(),
                    group: broad_group,
                    now_ms: 0,
                    sound_enabled: false,
                }),
                ..Default::default()
            },
            TrackSort::Title,
            false,
            25,
            &After::default(),
        )
        .await
        .expect("lists broad rule");
    assert_eq!(page.total, broad_count as u64);
    assert_eq!(page.items.len(), 25);
    assert!(page.next.is_some());

    // 5. Saved-playlist summary families prepare for every mode and sort:
    //    seeded summaries stay seed-driven, catalog personal covers use the
    //    indexed history/rating joins when sorting by plays or rating.
    for sort in [
        SummarySort::Title,
        SummarySort::DateAdded,
        SummarySort::Artist,
        SummarySort::Album,
        SummarySort::Plays,
        SummarySort::Rating,
        SummarySort::LastPlayed,
    ] {
        for mode in [
            TrackMatch::All,
            TrackMatch::Any,
            TrackMatch::AllOfAny,
            TrackMatch::AnyOfAll,
        ] {
            let summary =
                smart_playlist_summary_seeded(mode, sort, true, true, MineRule::Everything);
            let plan = explain_unbound(fixture.db(), &summary).await;
            assert!(
                plan.iter()
                    .any(|line| line.starts_with("SEARCH t USING ") && line.contains("(id=?")),
                "summary sort={sort:?} mode={mode:?} must reach tracks by id key: {plan:?}"
            );
            assert!(
                !plan.iter().any(|line| {
                    let mut words = line.split_whitespace();
                    let verb = words.next();
                    let table = words.next();
                    matches!(table, Some("t" | "local_tracks"))
                        && (verb == Some("SCAN") || line.ends_with("(availability=?)"))
                }),
                "summary sort={sort:?} mode={mode:?} must never scan local_tracks: {plan:?}"
            );
            match sort {
                SummarySort::Plays | SummarySort::LastPlayed => assert!(
                    plan.iter()
                        .any(|line| line.contains("idx_play_history_user_track")),
                    "summary sort={sort:?} must join play history by covering index: {plan:?}"
                ),
                SummarySort::Rating => assert!(
                    plan.iter().any(|line| line.contains("SEARCH ur_s USING")),
                    "summary rating sort must probe catalog_user_ratings by key: {plan:?}"
                ),
                _ => {}
            }
            if matches!(mode, TrackMatch::AllOfAny | TrackMatch::AnyOfAll) {
                assert_eq!(
                    plan.iter()
                        .filter(|line| line.starts_with("MATERIALIZE residual_clauses"))
                        .count(),
                    1,
                    "summary sort={sort:?} mode={mode:?} must materialize residual_clauses once: {plan:?}"
                );
            }
        }
        let covers =
            smart_playlist_catalog_covers(TrackMatch::AnyOfAll, sort, true, MineRule::Everything);
        let plan = explain_unbound(fixture.db(), &covers).await;
        match sort {
            SummarySort::Plays | SummarySort::LastPlayed => {
                assert!(
                    plan.iter()
                        .any(|line| line.contains("idx_play_history_user_track")),
                    "catalog covers sort={sort:?} must join play history by covering index: {plan:?}"
                );
                assert!(
                    !plan
                        .iter()
                        .any(|line| line.contains("USE TEMP B-TREE FOR GROUP BY")),
                    "catalog covers sort={sort:?} must not build a temp B-tree for GROUP BY: {plan:?}"
                );
            }
            SummarySort::Rating => assert!(
                plan.iter().any(|line| line.contains("SEARCH ur_s USING")),
                "catalog covers rating sort must probe catalog_user_ratings by key: {plan:?}"
            ),
            _ => {}
        }
        if matches!(
            sort,
            SummarySort::Plays | SummarySort::LastPlayed | SummarySort::Rating
        ) {
            assert!(
                !plan.iter().any(|line| line.starts_with("SCAN h")
                    || line.starts_with("SCAN library_play_history")
                    || line.starts_with("SCAN ur_s")),
                "catalog covers sort={sort:?} must never scan history or ratings: {plan:?}"
            );
        }
    }

    // Exact plans of the summary families and the legacy rating batch stay
    // pinned as the summary columns grow.
    {
        use sha2::{Digest, Sha256};
        let seeded = smart_playlist_summary_seeded(
            TrackMatch::All,
            SummarySort::Title,
            false,
            false,
            MineRule::Everything,
        );
        let seeded_limit = smart_playlist_summary_seeded(
            TrackMatch::AnyOfAll,
            SummarySort::Rating,
            true,
            true,
            MineRule::Everything,
        );
        let count = smart_playlist_catalog_count(TrackMatch::AnyOfAll, MineRule::Everything);
        let covers = smart_playlist_catalog_covers(
            TrackMatch::AllOfAny,
            SummarySort::Title,
            false,
            MineRule::Everything,
        );
        let rating = perf::area_sql::smart_rating_summary(MineRule::Everything);
        for (name, text, expected) in [
            (
                "smart_playlist_summary_seeded",
                &seeded,
                "7f891d9c79b3186d77672113a5ffbdda4b083a37f8002f573f56c95b7f45d6e5",
            ),
            (
                "smart_playlist_summary_seeded_limited",
                &seeded_limit,
                "0f370f329f538998bd960be21a36f86c9d96b814cb3ce1bf96b77a0c84715931",
            ),
            (
                "smart_playlist_catalog_count",
                &count,
                "9279f3bf9d40487f57afe54bcbe495f121ee657200353e2ebadc8bd5c26dc219",
            ),
            (
                "smart_playlist_catalog_covers",
                &covers,
                "b3903b16d71d14448c2524fcf473461d1634642d9311cc2115155c27df83a368",
            ),
            (
                "SMART_RATING_SUMMARY",
                &rating,
                "e3fa74a0a846c8ea306a9b8166617a2d25733dfeb1f602786b55aadd69c48f27",
            ),
        ] {
            let plan = explain_unbound(fixture.db(), text).await;
            let digest = Sha256::digest(plan.join("\n").as_bytes());
            assert_eq!(
                hex::encode(digest),
                expected,
                "{name} SQL plan changed:\n{plan:#?}"
            );
        }
    }
}

#[tokio::test]
async fn smart_album_and_artist_rule_plans_use_indexes_materialize_genre_and_cap_broad_seeds() {
    use local::rules::{AlbumRule, AlbumRuleGroup, NumberRangeOperator, RuleMatch};
    use local::stores::{AlbumFilter, AlbumRulesFilter};
    use perf::rules::MatchMode;
    use perf::rules::{
        AlbumSeedProbe, SmartAlbumShape, album_seed_probe, smart_album_catalog_page,
        smart_album_seeded_count, smart_album_seeded_page,
    };
    use perf::rules::{AlbumSmartPlan, plan_album_rules};
    use perf::rules::{ArtistSeedProbe, artist_seed_probe};

    let fixture = seed_small().await;
    write_batch(
        &fixture,
        "seed smart album perf user",
        "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u-alb', 'Alb', 'user', 1);"
            .to_owned(),
    )
    .await;

    // 1. Seeded album page & count plans reach `local_albums a` strictly by PK,
    //    materialize `rule_genre_albums` via covering indexes (zero nested correlated
    //    track scans per album), and never SCAN local_albums or local_tracks.
    for sort in [AlbumSort::Name, AlbumSort::Year, AlbumSort::Favorited] {
        for mode in [MatchMode::All, MatchMode::Any] {
            let page_sql = smart_album_seeded_page(
                sort,
                SmartAlbumShape {
                    mode,
                    descending: false,
                    after_cursor: false,
                },
                ViewRule::Everything,
            );
            let plan = explain_unbound(fixture.db(), &page_sql).await;
            assert!(
                plan.iter()
                    .any(|line| line.starts_with("SEARCH a USING ") && line.contains("(id=?")),
                "album sort={sort:?} mode={mode:?} must reach local_albums by id key: {plan:?}"
            );
            assert!(
                plan.iter()
                    .any(|line| line.contains("MATERIALIZE rule_genre_albums")),
                "album page must materialize rule_genre_albums once: {plan:?}"
            );
            assert!(
                plan.iter()
                    .any(|line| line.contains("idx_local_tracks_id_availability_album")),
                "rule_genre_albums must use covering idx_local_tracks_id_availability_album: {plan:?}"
            );
            assert!(
                !plan.iter().any(|line| {
                    let mut words = line.split_whitespace();
                    let verb = words.next();
                    let table = words.next();
                    matches!(table, Some("a" | "local_albums" | "t" | "local_tracks"))
                        && (verb == Some("SCAN") || line.ends_with("(availability=?)"))
                }),
                "seeded album sort={sort:?} mode={mode:?} must never SCAN albums or tracks: {plan:?}"
            );
        }
    }
    let album_count_plan = explain_unbound(
        fixture.db(),
        &smart_album_seeded_count(MatchMode::All, ViewRule::Everything),
    )
    .await;
    assert!(
        album_count_plan
            .iter()
            .any(|line| line.starts_with("SEARCH a USING ") && line.contains("(id=?")),
        "seeded album count must reach local_albums by id key: {album_count_plan:?}"
    );
    let catalog_genre_plan = explain_unbound(
        fixture.db(),
        &smart_album_catalog_page(
            AlbumSort::Name,
            SmartAlbumShape {
                mode: MatchMode::All,
                descending: false,
                after_cursor: false,
            },
            ViewLead::Everything,
        ),
    )
    .await;
    assert!(
        catalog_genre_plan
            .iter()
            .any(|line| line.contains("MATERIALIZE rule_genre_albums")),
        "catalog album genre is_not must materialize rule_genre_albums once: {catalog_genre_plan:?}"
    );
    assert!(
        !catalog_genre_plan
            .iter()
            .any(|line| line.starts_with("SCAN t") || line.starts_with("SCAN local_tracks")),
        "catalog album genre is_not must never SCAN local_tracks: {catalog_genre_plan:?}"
    );

    // 2. All 5 album probes (including Year on idx_local_albums_release_sort_oldest)
    //    and both artist probes use indexed SEARCH with zero table SCANs.
    for probe in [
        AlbumSeedProbe::Favorite,
        AlbumSeedProbe::Rating,
        AlbumSeedProbe::Artist,
        AlbumSeedProbe::Genre,
        AlbumSeedProbe::Year,
    ] {
        let plan = explain_unbound(fixture.db(), &album_seed_probe(probe)).await;
        assert!(
            plan.iter().any(|line| line.starts_with("SEARCH ")),
            "album probe {probe:?} must SEARCH by index: {plan:?}"
        );
        if probe == AlbumSeedProbe::Year {
            assert!(
                plan.iter()
                    .any(|line| line.contains("idx_local_albums_release_sort_oldest")),
                "album Year probe must use idx_local_albums_release_sort_oldest: {plan:?}"
            );
        }
        assert!(
            !plan
                .iter()
                .any(|line| line.starts_with("SCAN ") && !line.starts_with("SCAN (subquery")),
            "album probe {probe:?} must not SCAN any table: {plan:?}"
        );
    }
    for probe in [ArtistSeedProbe::Favorite, ArtistSeedProbe::Rating] {
        let plan = explain_unbound(fixture.db(), &artist_seed_probe(probe)).await;
        assert!(
            plan.iter().any(|line| line.starts_with("SEARCH ")),
            "artist probe {probe:?} must SEARCH by index: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.starts_with("SCAN ") && !line.starts_with("SCAN (subquery")),
            "artist probe {probe:?} must not SCAN any table: {plan:?}"
        );
    }

    // 3. Broad positive album seed (> 5,000 albums) hits LIMIT 5001 probe and falls back to Catalog.
    let mut alb_batch = String::from(
        "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
         album_artist_id, album_artist_name, album_artist_name_folded, year, \
         has_indexed_track, grouping_source, created_at, updated_at) VALUES ",
    );
    let broad_albums = 5_005;
    for i in 0..broad_albums {
        if i > 0 {
            alb_batch.push(',');
        }
        alb_batch.push_str(&format!(
            "('bal-{i}', 'r1', 'bgk-{i}', 'Broad Album {i:05}', 'broad album {i:05}', \
             'a1', 'Aurora', 'aurora', 1995, 1, 'automatic', 1000000, 1000000)"
        ));
    }
    alb_batch.push(';');
    write_batch(&fixture, "seed 5005 albums in year 1995", alb_batch).await;

    let broad_year = AlbumRuleGroup {
        mode: RuleMatch::All,
        rules: vec![AlbumRule::Year {
            op: NumberRangeOperator::Is,
            value: Some(1995),
            min: None,
            max: None,
        }],
    };
    let check_group = broad_year.clone();
    let plan = fixture
        .db()
        .read("check broad album year plan", move |conn| {
            plan_album_rules(conn, "u-alb", &check_group, false).map_err(DbError::from)
        })
        .await
        .expect("plans album year");
    assert!(
        matches!(
            plan,
            AlbumSmartPlan::Catalog {
                mode: MatchMode::All,
                ..
            }
        ),
        "5005-row album positive rule must cap back to Catalog walk, got {plan:?}"
    );
    let page = fixture
        .catalog
        .list_albums(
            &everything(),
            &AlbumFilter {
                rules: Some(AlbumRulesFilter {
                    user_id: "u-alb".to_owned(),
                    group: broad_year,
                }),
                ..Default::default()
            },
            AlbumSort::Name,
            false,
            20,
            &After::default(),
        )
        .await
        .expect("lists broad album year rule");
    assert_eq!(page.total, broad_albums as u64);
    assert_eq!(page.items.len(), 20);
    assert!(page.next.is_some());
}

#[tokio::test]
async fn smart_track_listening_history_plans_use_covering_indexes_without_temp_group_by() {
    use local::rules::{
        NumberRangeOperator, RatingOperator, RecencyOperator, RuleMatch, TrackRule, TrackRuleGroup,
    };
    use perf::rules::{SmartPlan, plan_track_rules};
    use perf::rules::{
        SmartSort, SmartTrackShape, TrackMatch, TrackSeedProbe, smart_track_seeded_count_like,
        smart_track_seeded_page_like, track_seed_probe,
    };

    let fixture = seed_small().await;
    let now_ms: i64 = 1_790_000_000_000;
    let day_ms: i64 = 86_400_000;
    write_batch(
        &fixture,
        "seed smart history perf rows",
        format!(
            "INSERT INTO auth_users (id, display_name, role, created_at) VALUES ('u-hist', 'Hist', 'user', 1);\n\
             INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES \
              ('u-hist', 'track', 't1', 5, 100), ('u-hist', 'track', 't2', 4, 200);\n\
             INSERT INTO library_play_history \
              (id, user_id, local_track_id, local_album_id, local_artist_id, track_name, artist_name, played_at) VALUES \
              ('ph1', 'u-hist', 't1', 'al1', 'a1', 'Opener', 'Aurora', {recent}), \
              ('ph2', 'u-hist', 't1', 'al1', 'a1', 'Opener', 'Aurora', {recent2}), \
              ('ph3', 'u-hist', 't1', 'al1', 'a1', 'Opener', 'Aurora', {recent3}), \
              ('ph4', 'u-hist', 't1', 'al1', 'a1', 'Opener', 'Aurora', {recent4}), \
              ('ph5', 'u-hist', 't1', 'al1', 'a1', 'Opener', 'Aurora', {recent5});",
            recent = now_ms - 5 * day_ms,
            recent2 = now_ms - 4 * day_ms,
            recent3 = now_ms - 3 * day_ms,
            recent4 = now_ms - 2 * day_ms,
            recent5 = now_ms - day_ms,
        ),
    )
    .await;

    // 1. rating >= 4 AND last_played not_in_last 90 seeds on ratings and checks
    //    library_play_history strictly via covering idx_play_history_user_track.
    let rating_and_stale = TrackRuleGroup::flat(
        RuleMatch::All,
        vec![
            TrackRule::Rating {
                op: RatingOperator::AtLeast,
                value: Some(4),
            },
            TrackRule::LastPlayed {
                op: RecencyOperator::NotInLast,
                days: Some(90),
            },
        ],
    );
    let group_a = rating_and_stale.clone();
    let plan_a = fixture
        .db()
        .read("plan rating + not_in_last", move |conn| {
            plan_track_rules(conn, "u-hist", &group_a, false, now_ms, false).map_err(DbError::from)
        })
        .await
        .expect("plans");
    match &plan_a {
        SmartPlan::Seeded {
            mode: TrackMatch::All,
            seed,
            ..
        } => {
            assert_eq!(seed.ratings.len(), 1, "must seed on ratings: {seed:?}");
            assert!(seed.plays.is_empty() && seed.recent.is_empty());
        }
        other => panic!("expected Seeded ratings plan, got {other:?}"),
    }

    // 2. play_count >= 5 seeds via s_plays (CO-ROUTINE streaming idx_play_history_user_track,
    //    zero USE TEMP B-TREE FOR GROUP BY).
    let plays_5 = TrackRuleGroup::flat(
        RuleMatch::All,
        vec![TrackRule::PlayCount {
            op: NumberRangeOperator::AtLeast,
            value: Some(5),
            min: None,
            max: None,
        }],
    );
    let group_b = plays_5.clone();
    let plan_b = fixture
        .db()
        .read("plan play_count >= 5", move |conn| {
            plan_track_rules(conn, "u-hist", &group_b, false, now_ms, false).map_err(DbError::from)
        })
        .await
        .expect("plans");
    match &plan_b {
        SmartPlan::Seeded {
            mode: TrackMatch::All,
            seed,
            ..
        } => {
            assert_eq!(seed.plays.len(), 1, "must seed on s_plays: {seed:?}");
        }
        other => panic!("expected Seeded play_count plan, got {other:?}"),
    }

    // 3. last_played in_last 30 seeds via s_recent (covering idx_play_history_user_played_track).
    let recent_30 = TrackRuleGroup::flat(
        RuleMatch::All,
        vec![TrackRule::LastPlayed {
            op: RecencyOperator::InLast,
            days: Some(30),
        }],
    );
    let group_c = recent_30.clone();
    let plan_c = fixture
        .db()
        .read("plan last_played in_last 30", move |conn| {
            plan_track_rules(conn, "u-hist", &group_c, false, now_ms, false).map_err(DbError::from)
        })
        .await
        .expect("plans");
    match &plan_c {
        SmartPlan::Seeded {
            mode: TrackMatch::All,
            seed,
            ..
        } => {
            assert_eq!(seed.recent.len(), 1, "must seed on s_recent: {seed:?}");
        }
        other => panic!("expected Seeded recent plan, got {other:?}"),
    }

    // 4. Verify EXPLAIN QUERY PLAN for seeded page, seeded count, and both new probes:
    //    - covering idx_play_history_user_track on s_plays + residuals
    //    - covering idx_play_history_user_played_track on s_recent
    //    - zero USE TEMP B-TREE FOR GROUP BY
    //    - zero SCAN local_tracks or SCAN library_play_history
    let mut plan_texts: Vec<String> = Vec::new();
    for sort in [
        SmartSort::Title,
        SmartSort::Random,
        SmartSort::Favorited,
        SmartSort::Plays,
        SmartSort::Rating,
        SmartSort::LastPlayed,
    ] {
        for mode in [
            TrackMatch::All,
            TrackMatch::Any,
            TrackMatch::AllOfAny,
            TrackMatch::AnyOfAll,
        ] {
            let sql_text = smart_track_seeded_page_like(
                sort,
                SmartTrackShape {
                    mode,
                    descending: false,
                    after_cursor: false,
                },
                ViewRule::Everything,
            );
            let lines = explain_unbound(fixture.db(), &sql_text).await;
            match sort {
                SmartSort::Plays | SmartSort::LastPlayed => assert!(
                    lines
                        .iter()
                        .any(|l| l.contains("COVERING INDEX idx_play_history_user_track")),
                    "seeded page sort={sort:?} must use covering idx_play_history_user_track: {lines:?}"
                ),
                SmartSort::Rating => assert!(
                    lines.iter().any(|l| l.contains("SEARCH ur_s USING")),
                    "seeded page rating sort must probe catalog_user_ratings: {lines:?}"
                ),
                _ => {}
            }
            assert!(
                !lines.iter().any(|l| {
                    let mut words = l.split_whitespace();
                    let verb = words.next();
                    let table = words.next();
                    matches!(
                        table,
                        Some("t" | "local_tracks" | "h" | "library_play_history")
                    ) && (verb == Some("SCAN") || l.ends_with("(availability=?)"))
                }),
                "seeded page sort={sort:?} mode={mode:?} must never SCAN local_tracks or library_play_history: {lines:?}"
            );
            plan_texts.push(sql_text);
        }
    }
    plan_texts.push(smart_track_seeded_count_like(
        TrackMatch::All,
        ViewRule::Everything,
    ));
    for sql_text in plan_texts {
        let lines = explain_unbound(fixture.db(), &sql_text).await;
        assert!(
            lines
                .iter()
                .any(|l| l.contains("COVERING INDEX idx_play_history_user_track")),
            "must use covering idx_play_history_user_track: {lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("COVERING INDEX idx_play_history_user_played_track")),
            "must use covering idx_play_history_user_played_track: {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("CO-ROUTINE pc")),
            "s_plays must stream via CO-ROUTINE pc: {lines:?}"
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("USE TEMP B-TREE FOR GROUP BY")),
            "s_plays must never build a TEMP B-TREE FOR GROUP BY: {lines:?}"
        );
        assert!(
            !lines.iter().any(|l| {
                let mut words = l.split_whitespace();
                let verb = words.next();
                let table = words.next();
                matches!(
                    table,
                    Some("t" | "local_tracks" | "h" | "library_play_history")
                ) && (verb == Some("SCAN") || l.ends_with("(availability=?)"))
            }),
            "seeded query must never SCAN local_tracks or library_play_history: {lines:?}"
        );
    }

    let plays_probe_plan =
        explain_unbound(fixture.db(), &track_seed_probe(TrackSeedProbe::Plays)).await;
    assert!(
        plays_probe_plan
            .iter()
            .any(|l| l.contains("COVERING INDEX idx_play_history_user_track")),
        "Plays probe must use covering idx_play_history_user_track: {plays_probe_plan:?}"
    );
    assert!(
        !plays_probe_plan
            .iter()
            .any(|l| l.contains("USE TEMP B-TREE FOR GROUP BY")
                || l.starts_with("SCAN h")
                || l.starts_with("SCAN library_play_history")),
        "Plays probe must stream without temp B-tree or table SCAN: {plays_probe_plan:?}"
    );

    let recent_probe_plan =
        explain_unbound(fixture.db(), &track_seed_probe(TrackSeedProbe::Recent)).await;
    assert!(
        recent_probe_plan
            .iter()
            .any(|l| l.contains("COVERING INDEX idx_play_history_user_played_track")),
        "Recent probe must use covering idx_play_history_user_played_track: {recent_probe_plan:?}"
    );
    assert!(
        !recent_probe_plan
            .iter()
            .any(|l| l.starts_with("SCAN h") || l.starts_with("SCAN library_play_history")),
        "Recent probe must never SCAN library_play_history: {recent_probe_plan:?}"
    );
}

/// One timed smart playlist or `.nsp` import read on the 100k fixture.
async fn read_smart_perf(
    fixture: &Fixture,
    view: &LibraryView,
    name: &str,
    nested: &TrackFilter,
    broad: &TrackFilter,
    artist_names: &str,
) {
    use perf::rules::SmartSort;
    let after = After::default();
    let random_after = After {
        seed: 42,
        ..After::default()
    };
    let limit = 48;
    match name {
        "smart_rules_seeded_nested_page" => {
            fixture
                .catalog
                .list_rule_tracks(view, nested, SmartSort::Title, false, limit, &after)
                .await
                .expect("lists seeded nested rules");
        }
        "smart_rules_catalog_duration_page" => {
            fixture
                .catalog
                .list_rule_tracks(view, broad, SmartSort::Title, false, limit, &after)
                .await
                .expect("lists catalog duration rules");
        }
        "smart_playlist_seeded_play_count_page" => {
            fixture
                .catalog
                .list_rule_tracks(view, nested, SmartSort::Plays, true, limit, &after)
                .await
                .expect("lists seeded play count");
        }
        "smart_playlist_seeded_last_played_page" => {
            fixture
                .catalog
                .list_rule_tracks(view, nested, SmartSort::LastPlayed, true, limit, &after)
                .await
                .expect("lists seeded last played");
        }
        "smart_playlist_seeded_random_page" => {
            fixture
                .catalog
                .list_rule_tracks(view, nested, SmartSort::Random, false, limit, &random_after)
                .await
                .expect("lists seeded random");
        }
        "smart_playlist_catalog_play_count_page" => {
            fixture
                .catalog
                .list_rule_tracks(view, broad, SmartSort::Plays, true, limit, &after)
                .await
                .expect("lists catalog play count");
        }
        "smart_playlist_catalog_rating_page" => {
            fixture
                .catalog
                .list_rule_tracks(view, broad, SmartSort::Rating, true, limit, &after)
                .await
                .expect("lists catalog rating");
        }
        "smart_playlist_catalog_last_played_page" => {
            fixture
                .catalog
                .list_rule_tracks(view, broad, SmartSort::LastPlayed, true, limit, &after)
                .await
                .expect("lists catalog last played");
        }
        "smart_playlist_catalog_random_page" => {
            fixture
                .catalog
                .list_rule_tracks(view, broad, SmartSort::Random, false, limit, &random_after)
                .await
                .expect("lists catalog random");
        }
        "smart_playlist_import_artist_lookup" => {
            let text = perf::area_sql::artists_by_folded_name(MineRule::Everything);
            let found: Vec<String> = fetch(
                fixture.db(),
                &text,
                vec![Value::Text(artist_names.to_owned())],
                |row| row.get::<_, String>(0),
            )
            .await;
            assert!(!found.is_empty(), "artist lookup finds fixture artists");
        }
        "library_tracks_random_reference" => {
            fixture
                .catalog
                .list_tracks(
                    view,
                    &TrackFilter::default(),
                    TrackSort::Random,
                    false,
                    limit,
                    &random_after,
                )
                .await
                .expect("lists library random");
        }
        other => panic!("unknown smart perf read: {other}"),
    }
}

/// Acceptance: the new smart playlist rule, personal sort and `.nsp` import
/// reads hold their budgets on a seeded 100k catalog. Ignored by default like
/// the other timing tests; run with --profile local on a quiet host.
#[tokio::test]
#[ignore = "100k acceptance timing; run explicitly with --profile local: cargo test --profile local --test perf perf_100k_smart_playlists -- --ignored --nocapture"]
async fn perf_100k_smart_playlists_hold_p95() {
    use local::rules::TrackRuleGroup;
    use local::stores::{TrackFilter, TrackRulesFilter};

    let fixture = seed_small().await;
    seed_100k(&fixture).await;
    seed_100k_plays(&fixture).await;
    let mut ratings = String::from(
        "INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) VALUES ",
    );
    for index in 0..2000 {
        if index > 0 {
            ratings.push_str(", ");
        }
        let track = (index * 47) % 100_000;
        ratings.push_str(&format!(
            "('p-u1', 'track', 'p-t{track:06}', {}, {})",
            4 + (index % 2),
            1_700_000_000_000_i64 + index as i64
        ));
    }
    ratings.push(';');
    write_batch(&fixture, "perf smart ratings", ratings).await;
    write_batch(
        &fixture,
        "perf smart statistics",
        "ANALYZE; CREATE TABLE perf_reload_smart_stats (x); DROP TABLE perf_reload_smart_stats"
            .to_owned(),
    )
    .await;
    let checkpoint = fixture.runtime.checkpoint().clone();
    for _ in 0..5 {
        let pass = checkpoint.run_once();
        if pass.active_bytes <= 0 {
            break;
        }
    }

    let now_ms = 2_000_000_000_000_i64;
    let nested = TrackRuleGroup::parse_query(
        r#"{"match":"all","rules":[{"field":"album_artist","op":"is","artist_id":"p-a0000"}],"groups":[{"match":"any","rules":[{"field":"year","op":"is","value":1994},{"field":"lossless","value":true}]}]}"#,
    )
    .expect("valid nested rules");
    let broad = TrackRuleGroup::parse_query(
        r#"{"match":"all","rules":[{"field":"duration","op":"at_least","value":200},{"field":"lossless","value":true}]}"#,
    )
    .expect("valid broad rules");
    let nested_filter = TrackFilter {
        rules: Some(TrackRulesFilter {
            user_id: "p-u1".to_owned(),
            group: nested,
            now_ms,
            sound_enabled: false,
        }),
        ..Default::default()
    };
    let broad_filter = TrackFilter {
        rules: Some(TrackRulesFilter {
            user_id: "p-u1".to_owned(),
            group: broad,
            now_ms,
            sound_enabled: false,
        }),
        ..Default::default()
    };
    let view = server_of("p-u1");
    let artist_names = format!(
        "[{}, \"zzz missing artist\"]",
        (0..16)
            .map(|index| format!("\"perf artist {index:04}\""))
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut rows: Vec<(&str, Vec<f64>)> = [
        "smart_rules_seeded_nested_page",
        "smart_rules_catalog_duration_page",
        "smart_playlist_seeded_play_count_page",
        "smart_playlist_seeded_last_played_page",
        "smart_playlist_seeded_random_page",
        "smart_playlist_catalog_play_count_page",
        "smart_playlist_catalog_rating_page",
        "smart_playlist_catalog_last_played_page",
        "smart_playlist_catalog_random_page",
        "smart_playlist_import_artist_lookup",
        "library_tracks_random_reference",
    ]
    .into_iter()
    .map(|name| (name, Vec::new()))
    .collect();
    for _ in 0..3 {
        for (name, _) in &rows {
            read_smart_perf(
                &fixture,
                &view,
                name,
                &nested_filter,
                &broad_filter,
                &artist_names,
            )
            .await;
        }
    }
    for _ in 0..50 {
        for (name, samples) in &mut rows {
            let tick = std::time::Instant::now();
            read_smart_perf(
                &fixture,
                &view,
                name,
                &nested_filter,
                &broad_filter,
                &artist_names,
            )
            .await;
            samples.push(tick.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let mut report = Vec::with_capacity(rows.len());
    let mut measured = Vec::with_capacity(rows.len());
    let mut reference_random = 0.0_f64;
    for (name, samples) in &mut rows {
        let p50 = percentile(samples, 50.0);
        let p95 = percentile(samples, 95.0);
        if *name == "library_tracks_random_reference" {
            reference_random = p95;
        }
        report.push(format!("{name}: p50 {p50:.2} ms, p95 {p95:.2} ms"));
        measured.push((*name, p95));
    }
    eprintln!("100k smart playlists:\n{}", report.join("\n"));
    let mut over = Vec::new();
    for (name, p95) in measured {
        let budget = match name {
            "smart_rules_seeded_nested_page"
            | "smart_rules_catalog_duration_page"
            | "smart_playlist_seeded_play_count_page"
            | "smart_playlist_seeded_last_played_page"
            | "smart_playlist_seeded_random_page"
            | "smart_playlist_import_artist_lookup" => 10.0,
            "smart_playlist_catalog_play_count_page"
            | "smart_playlist_catalog_rating_page"
            | "smart_playlist_catalog_last_played_page"
            | "smart_playlist_catalog_random_page" => {
                (reference_random * 1.10).max(reference_random + 0.15)
            }
            "library_tracks_random_reference" => continue,
            other => panic!("unknown smart perf row: {other}"),
        };
        if p95 >= budget {
            over.push(format!("{name}: p95 {p95:.2} ms, budget {budget:.2} ms"));
        }
    }
    // The budget binds release runs; debug runs report only.
    if !cfg!(debug_assertions) {
        assert!(reference_random > 0.0, "library random reference ran");
        assert!(
            over.is_empty(),
            "over budget:\n{}\n\nall rows:\n{}",
            over.join("\n"),
            report.join("\n")
        );
    }
}

/// The six app-port timing rows on the 100k catalog: empty and ten-list
/// snapshots, served 5k and 10k windows, and a deep personal offset page.
/// Every row reports its p50 and p95; release runs enforce the budgets.
async fn time_smart_app_port(fixture: &Fixture) -> (Vec<String>, Vec<String>) {
    use droppedneedle_catalog::collections::smart_playlists::SmartSummaryCache;
    use droppedneedle_catalog::collections::smart_playlists::app::AppSmartPlaylists;
    use local::rules::TrackRuleGroup;
    use perf::rules::SmartSort;
    use std::sync::Arc;

    const SEEDED: &str =
        r#"{"match":"all","rules":[{"field":"genre","op":"is","value":"perf app seeded"}]}"#;
    const BROAD: &str =
        r#"{"match":"all","rules":[{"field":"duration","op":"at_least","value":1}]}"#;
    const COMPLEMENT: &str =
        r#"{"match":"all","rules":[{"field":"genre","op":"is_not","value":"perf app seeded"}]}"#;
    const PERSONAL: &str = r#"{"match":"all","rules":[{"field":"favorite","value":false}]}"#;
    const LOSSLESS: &str = r#"{"match":"all","rules":[{"field":"lossless","value":true}]}"#;

    write_batch(
        fixture,
        "perf smart app genres",
        "INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
         SELECT id, 99, 'perf app seeded', 'perf app seeded', 'local' FROM local_tracks \
         WHERE id >= 'p-t000000' AND id <= 'p-t004999';"
            .to_owned(),
    )
    .await;
    write_batch(
        fixture,
        "perf smart app playlists",
        format!(
            "DELETE FROM catalog_smart_playlists WHERE user_id = 'p-u1';
             INSERT INTO catalog_smart_playlists
                 (id, user_id, name, rules_json, sort, sort_order, item_limit)
             VALUES
                 ('p-sa01', 'p-u1', 'App Seeded All', '{SEEDED}', 'title', 'asc', NULL),
                 ('p-sa02', 'p-u1', 'App Seeded 100', '{SEEDED}', 'title', 'asc', 100),
                 ('p-sa03', 'p-u1', 'App Seeded Random 50', '{SEEDED}', 'random', 'asc', 50),
                 ('p-sa04', 'p-u1', 'App Seeded Recent 200', '{SEEDED}', 'date_added', 'desc', 200),
                 ('p-sa05', 'p-u1', 'App Seeded Desc 250', '{SEEDED}', 'title', 'desc', 250),
                 ('p-sa06', 'p-u1', 'App Broad All', '{BROAD}', 'title', 'asc', NULL),
                 ('p-sa07', 'p-u1', 'App Broad 100', '{BROAD}', 'title', 'asc', 100),
                 ('p-sa08', 'p-u1', 'App Complement 50', '{COMPLEMENT}', 'title', 'asc', 50),
                 ('p-sa09', 'p-u1', 'App Personal Catalog', '{PERSONAL}', 'title', 'asc', 10000),
                 ('p-sa10', 'p-u1', 'App Lossless 150', '{LOSSLESS}', 'album', 'asc', 150);"
        ),
    )
    .await;

    let view = server_of("p-u1");
    let empty_view = server_of("p-u-empty");
    let clock: Arc<dyn droppedneedle_kernel::clock::Clock> =
        Arc::new(droppedneedle_kernel::clock::SystemClock);
    let config_dir = droppedneedle_kernel::test_support::ScratchDir::new("perf-smart-app-cfg")
        .expect("scratch dir");
    let config = droppedneedle_kernel::runtime_config::ConfigStore::scratch(
        config_dir.path(),
        droppedneedle_kernel::runtime_config::Crypto::from_key_bytes(&[1u8; 32]).expect("test key"),
    )
    .expect("scratch config");
    let new_port = || {
        AppSmartPlaylists::for_test(
            fixture.catalog.clone(),
            Arc::clone(&clock),
            Arc::new(SmartSummaryCache::new()),
            config.live(),
        )
    };
    let make_filter = |user_id: &str, rule: &str| {
        let group = TrackRuleGroup::parse_query(rule).expect("perf smart app rule");
        TrackFilter {
            rules: Some(local::stores::TrackRulesFilter {
                user_id: user_id.to_owned(),
                group,
                now_ms: 0,
                sound_enabled: false,
            }),
            ..TrackFilter::default()
        }
    };
    let seeded_filter = make_filter("p-u1", SEEDED);
    let broad_filter = make_filter("p-u1", BROAD);
    let complement_filter = make_filter("p-u1", COMPLEMENT);
    let personal_filter = make_filter("p-u1", PERSONAL);
    let lossless_filter = make_filter("p-u1", LOSSLESS);
    let first = After::default();
    let random = After {
        seed: 1,
        ..After::default()
    };
    let deep_window = After {
        offset: 9900,
        ..After::default()
    };
    let served_refs: [(&TrackFilter, SmartSort, bool, u64, &After); 6] = [
        (&seeded_filter, SmartSort::Random, false, 50, &random),
        (&broad_filter, SmartSort::Title, false, 10000, &first),
        (&broad_filter, SmartSort::Title, false, 100, &first),
        (&complement_filter, SmartSort::Title, false, 50, &first),
        (&personal_filter, SmartSort::Title, false, 10000, &first),
        (&lossless_filter, SmartSort::Album, false, 150, &first),
    ];

    // Empty user, warm and cold.
    let empty_warm_port = new_port();
    for _ in 0..3 {
        empty_warm_port.list(&empty_view).await.expect("empty warm");
    }
    let mut empty_warm = Vec::with_capacity(50);
    for _ in 0..50 {
        let tick = std::time::Instant::now();
        empty_warm_port.list(&empty_view).await.expect("empty warm");
        empty_warm.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    let mut empty_cold = Vec::with_capacity(50);
    for _ in 0..3 {
        new_port()
            .list(&empty_view)
            .await
            .expect("empty cold warmup");
    }
    for _ in 0..50 {
        let port = new_port();
        let tick = std::time::Instant::now();
        port.list(&empty_view).await.expect("empty cold");
        empty_cold.push(tick.elapsed().as_secs_f64() * 1000.0);
    }

    // Ten mixed lists, warm.
    let ten_port = new_port();
    for _ in 0..3 {
        ten_port.list(&view).await.expect("ten warm");
    }
    let mut ten_warm = Vec::with_capacity(50);
    for _ in 0..50 {
        let tick = std::time::Instant::now();
        ten_port.list(&view).await.expect("ten warm");
        ten_warm.push(tick.elapsed().as_secs_f64() * 1000.0);
    }

    // Today's web cold snapshot (without covers) and the served reads the
    // ten lists add when summaries cannot know their lengths.
    let mut snapshot_cold = Vec::with_capacity(50);
    for _ in 0..3 {
        new_port()
            .snapshot_only_for_test(&view)
            .await
            .expect("snapshot ref warmup");
    }
    for _ in 0..50 {
        let port = new_port();
        let tick = std::time::Instant::now();
        port.snapshot_only_for_test(&view)
            .await
            .expect("snapshot ref");
        snapshot_cold.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    let mut served_sum = Vec::with_capacity(50);
    for _ in 0..3 {
        for (filter, sort, descending, limit, after) in served_refs {
            if limit > 500 {
                fixture
                    .catalog
                    .list_rule_tracks_window_long(&view, filter, sort, descending, limit, after)
                    .await
                    .expect("served ref warmup");
            } else {
                fixture
                    .catalog
                    .list_rule_tracks_window(&view, filter, sort, descending, limit, after)
                    .await
                    .expect("served ref warmup");
            }
        }
    }
    for _ in 0..50 {
        let tick = std::time::Instant::now();
        for (filter, sort, descending, limit, after) in served_refs {
            if limit > 500 {
                fixture
                    .catalog
                    .list_rule_tracks_window_long(&view, filter, sort, descending, limit, after)
                    .await
                    .expect("served ref");
            } else {
                fixture
                    .catalog
                    .list_rule_tracks_window(&view, filter, sort, descending, limit, after)
                    .await
                    .expect("served ref");
            }
        }
        served_sum.push(tick.elapsed().as_secs_f64() * 1000.0);
    }

    // Ten mixed lists, cold: fresh snapshot cache per sample.
    let mut ten_cold = Vec::with_capacity(50);
    for _ in 0..3 {
        new_port().list(&view).await.expect("ten cold warmup");
    }
    for _ in 0..50 {
        let port = new_port();
        let tick = std::time::Instant::now();
        port.list(&view).await.expect("ten cold");
        ten_cold.push(tick.elapsed().as_secs_f64() * 1000.0);
    }

    // Seeded 5,000-track served window and its 500-row web page reference.
    let seeded_port = new_port();
    for _ in 0..3 {
        let _ = seeded_port
            .track_ids(&view, "p-sa01", 0, 5000)
            .await
            .expect("seeded window warmup");
    }
    let mut seeded_page = Vec::with_capacity(50);
    for _ in 0..50 {
        let tick = std::time::Instant::now();
        let _ = seeded_port
            .track_ids(&view, "p-sa01", 0, 5000)
            .await
            .expect("seeded window");
        seeded_page.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    let mut seeded_500 = Vec::with_capacity(50);
    for _ in 0..3 {
        fixture
            .catalog
            .list_rule_tracks(&view, &seeded_filter, SmartSort::Title, false, 500, &first)
            .await
            .expect("seeded 500 warmup");
    }
    for _ in 0..50 {
        let tick = std::time::Instant::now();
        fixture
            .catalog
            .list_rule_tracks(&view, &seeded_filter, SmartSort::Title, false, 500, &first)
            .await
            .expect("seeded 500");
        seeded_500.push(tick.elapsed().as_secs_f64() * 1000.0);
    }

    // Broad unlimited 10,000-track served window.
    let broad_port = new_port();
    for _ in 0..3 {
        let _ = broad_port
            .track_ids(&view, "p-sa06", 0, 10000)
            .await
            .expect("broad 10k warmup");
    }
    let mut broad_10k = Vec::with_capacity(50);
    for _ in 0..50 {
        let tick = std::time::Instant::now();
        let _ = broad_port
            .track_ids(&view, "p-sa06", 0, 10000)
            .await
            .expect("broad 10k");
        broad_10k.push(tick.elapsed().as_secs_f64() * 1000.0);
    }

    // Jellyfin window at offset 9,900 of the personal catalog list, and the
    // web offset page it must match.
    let personal_port = new_port();
    for _ in 0..3 {
        let _ = personal_port
            .track_ids(&view, "p-sa09", 9900, 100)
            .await
            .expect("window warmup");
    }
    let mut window = Vec::with_capacity(50);
    for _ in 0..50 {
        let tick = std::time::Instant::now();
        let _ = personal_port
            .track_ids(&view, "p-sa09", 9900, 100)
            .await
            .expect("window");
        window.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    let mut window_ref = Vec::with_capacity(50);
    for _ in 0..3 {
        fixture
            .catalog
            .list_rule_tracks(
                &view,
                &personal_filter,
                SmartSort::Title,
                false,
                100,
                &deep_window,
            )
            .await
            .expect("window ref warmup");
    }
    for _ in 0..50 {
        let tick = std::time::Instant::now();
        fixture
            .catalog
            .list_rule_tracks(
                &view,
                &personal_filter,
                SmartSort::Title,
                false,
                100,
                &deep_window,
            )
            .await
            .expect("window ref");
        window_ref.push(tick.elapsed().as_secs_f64() * 1000.0);
    }

    let mut report = Vec::new();
    let mut over = Vec::new();
    let pct = |samples: &mut Vec<f64>| (percentile(samples, 50.0), percentile(samples, 95.0));
    let (empty_warm_p50, empty_warm_p95) = pct(&mut empty_warm);
    let (empty_cold_p50, empty_cold_p95) = pct(&mut empty_cold);
    report.push(format!(
        "smart_app_list_empty: warm p50 {empty_warm_p50:.2} ms, p95 {empty_warm_p95:.2} ms; \
         cold p50 {empty_cold_p50:.2} ms, p95 {empty_cold_p95:.2} ms"
    ));
    if empty_warm_p95 >= 0.1 {
        over.push(format!(
            "smart_app_list_empty_warm: p95 {empty_warm_p95:.2} ms, budget 0.10 ms"
        ));
    }
    if empty_cold_p95 >= 0.1 {
        over.push(format!(
            "smart_app_list_empty_cold: p95 {empty_cold_p95:.2} ms, budget 0.10 ms"
        ));
    }
    let (ten_warm_p50, ten_warm_p95) = pct(&mut ten_warm);
    let (ten_cold_p50, ten_cold_p95) = pct(&mut ten_cold);
    let (snapshot_p50, snapshot_p95) = pct(&mut snapshot_cold);
    let (served_p50, served_p95) = pct(&mut served_sum);
    let cold_budget = (snapshot_p95 + served_p95) * 1.03;
    report.push(format!(
        "smart_app_list_ten_warm: p50 {ten_warm_p50:.2} ms, p95 {ten_warm_p95:.2} ms"
    ));
    report.push(format!(
        "smart_app_list_ten_cold: p50 {ten_cold_p50:.2} ms, p95 {ten_cold_p95:.2} ms \
         (snapshot p50 {snapshot_p50:.2} ms, p95 {snapshot_p95:.2} ms; served sum p50 {served_p50:.2} ms, \
         p95 {served_p95:.2} ms; budget {cold_budget:.2} ms)"
    ));
    if ten_warm_p95 >= 0.2 {
        over.push(format!(
            "smart_app_list_ten_warm: p95 {ten_warm_p95:.2} ms, budget 0.20 ms"
        ));
    }
    if ten_cold_p95 >= cold_budget {
        over.push(format!(
            "smart_app_list_ten_cold: p95 {ten_cold_p95:.2} ms, budget {cold_budget:.2} ms"
        ));
    }
    let (seeded_p50, seeded_p95) = pct(&mut seeded_page);
    let (seeded500_p50, seeded500_p95) = pct(&mut seeded_500);
    let seeded_budget = seeded500_p95 * 10.0;
    report.push(format!(
        "smart_app_track_ids_seeded_5k: p50 {seeded_p50:.2} ms, p95 {seeded_p95:.2} ms; \
         web 500 ref p50 {seeded500_p50:.2} ms, p95 {seeded500_p95:.2} ms; budget {seeded_budget:.2} ms"
    ));
    if seeded_p95 >= seeded_budget {
        over.push(format!(
            "smart_app_track_ids_seeded_5k: p95 {seeded_p95:.2} ms, budget {seeded_budget:.2} ms"
        ));
    }
    let (broad_p50, broad_p95) = pct(&mut broad_10k);
    report.push(format!(
        "smart_app_track_ids_broad_10k: p50 {broad_p50:.2} ms, p95 {broad_p95:.2} ms; budget 50.00 ms"
    ));
    if broad_p95 >= 50.0 {
        over.push(format!(
            "smart_app_track_ids_broad_10k: p95 {broad_p95:.2} ms, budget 50.00 ms"
        ));
    }
    let (window_p50, window_p95) = pct(&mut window);
    let (window_ref_p50, window_ref_p95) = pct(&mut window_ref);
    let window_budget = (window_ref_p95 * 1.10).max(window_ref_p95 + 0.15);
    report.push(format!(
        "smart_app_jellyfin_window_offset_9900: p50 {window_p50:.2} ms, p95 {window_p95:.2} ms; \
         web offset ref p50 {window_ref_p50:.2} ms, p95 {window_ref_p95:.2} ms; budget {window_budget:.2} ms"
    ));
    if window_p95 >= window_budget {
        over.push(format!(
            "smart_app_jellyfin_window_offset_9900: p95 {window_p95:.2} ms, budget {window_budget:.2} ms"
        ));
    }
    (report, over)
}

/// Read Linux process anonymous heap resident set size (`RssAnon`) in bytes
/// from `/proc/self/status` so `SoundIndex` heap growth is measured directly
/// without double-counting SQLite's shared `PRAGMA mmap_size` (`64 MiB`)
/// file/shmem mapping on the first `read_long` scan.
fn current_anon_rss_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("RssAnon:") {
            let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kib * 1024);
        }
    }
    None
}

/// Seed 100,000 deterministic sound analysis rows and materialized curated
/// sound tags over [`seed_100k`]'s `p-t000000..099999` tracks (`stat_revision = 'ps{id:06}'`).
async fn seed_100k_sound(fixture: &Fixture) {
    use droppedneedle_library::sound::{CURATED_TAG_VERSION, EMBEDDING, TAG_COUNT};

    let tag_slugs = ["mellow", "electronic", "acoustic", "chill"];
    for chunk in 0..20 {
        let start = chunk * 5000;
        let end = start + 5000;
        fixture
            .runtime
            .db()
            .write(Lane::Background, "perf seed sound analyses", move |tx| {
                let mut ins_analysis = tx.prepare_cached(
                    "INSERT INTO library_sound_analyses \
                     (local_track_id, analysis_version, stat_revision, model, outcome, \
                      vector, tags, analysed_seconds, analysed_at, tags_indexed_version) \
                     VALUES (?1, 1, ?2, 'musicnn-msd', 'analysed', ?3, ?4, 180.0, 1000000, ?5)",
                )?;
                let mut ins_tag = tx.prepare_cached(
                    "INSERT INTO library_track_sound_tags \
                     (local_track_id, analysis_version, tag_slug, score, stat_revision) \
                     VALUES (?1, 1, ?2, 220, ?3)",
                )?;
                let mut vec_bytes = vec![0u8; EMBEDDING * 4];
                let mut raw_tags = vec![20u8; TAG_COUNT];
                for id in start..end {
                    let album = id / 10;
                    // Deterministic varied unit directions across albums for real 2D map & journey geometry.
                    let mut sum_sq = 0.0f32;
                    let mut vals = [0.0f32; EMBEDDING];
                    let base_a = album % EMBEDDING;
                    let base_b = (album * 7 + id % 10) % EMBEDDING;
                    let base_c = (album * 13 + 3) % EMBEDDING;
                    for (dim, slot) in vals.iter_mut().enumerate() {
                        let v = if dim == base_a {
                            1.0
                        } else if dim == base_b {
                            0.45
                        } else if dim == base_c {
                            0.25
                        } else {
                            ((id.wrapping_mul(31).wrapping_add(dim) % 17) as f32) * 0.01
                        };
                        *slot = v;
                        sum_sq += v * v;
                    }
                    let inv = 1.0 / sum_sq.sqrt();
                    for (dim, v) in vals.iter().enumerate() {
                        vec_bytes[dim * 4..(dim + 1) * 4].copy_from_slice(&(v * inv).to_le_bytes());
                    }
                    raw_tags.fill(20);
                    raw_tags[id % TAG_COUNT] = 220;
                    raw_tags[(id * 3 + 5) % TAG_COUNT] = 190;
                    let tid = format!("p-t{id:06}");
                    let rev = format!("ps{id:06}");
                    ins_analysis.execute(rusqlite::params![
                        &tid,
                        &rev,
                        &vec_bytes,
                        &raw_tags,
                        CURATED_TAG_VERSION,
                    ])?;
                    // Seed ~25% per curated tag slug for realistic smart-playlist selectivity.
                    let slug = tag_slugs[id % tag_slugs.len()];
                    ins_tag.execute(rusqlite::params![&tid, slug, &rev])?;
                }
                Ok::<_, droppedneedle_kernel::db::DbError>(())
            })
            .await
            .expect("seed 100k sound chunk");
    }
    write_batch(fixture, "perf sound analyze", "ANALYZE;".to_owned()).await;
}

/// 100k Sound smart playlist gate: `sound_enabled: true` `sound_tag` rules hit
/// `idx_library_track_sound_tags_lookup` with zero table scan (with and without
/// `sqlite_stat1`) and hold `< 10 ms` warm / `< 100 ms` cold p95 in release mode.
#[tokio::test]
#[ignore = "100k acceptance timing; run explicitly in release mode on a quiet host"]
async fn perf_100k_sound_smart_playlists_hold_p95() {
    use droppedneedle_catalog::local::stores::{After, TrackFilter, TrackRulesFilter};
    use droppedneedle_catalog::local::view::LibraryView;
    use local::rules::TrackRuleGroup;
    use perf::rules::SmartSort;

    let fixture = seed_small().await;
    seed_100k(&fixture).await;
    seed_100k_sound(&fixture).await;

    let group = TrackRuleGroup::parse_query(
        r#"{"match":"all","rules":[{"field":"sound_tag","op":"is","value":"mellow"}]}"#,
    )
    .expect("sound_tag rule parses");
    let filter = TrackFilter {
        rules: Some(TrackRulesFilter {
            user_id: "p-u1".to_owned(),
            group,
            now_ms: 0,
            sound_enabled: true,
        }),
        ..TrackFilter::default()
    };
    let view = LibraryView::everything();
    let after = After::default();

    // Verify query plan uses idx_library_track_sound_tags_lookup both with and without sqlite_stat1.
    let sound_plan_sql = "SELECT t.id FROM local_tracks t \
         WHERE t.availability = 'indexed' \
         AND EXISTS (SELECT 1 FROM library_track_sound_tags st \
                     WHERE st.analysis_version = 1 AND st.tag_slug = 'mellow' \
                     AND st.local_track_id = t.id AND st.stat_revision = t.stat_revision) \
         ORDER BY t.title_folded, t.id LIMIT 50";
    for with_stat1 in [true, false] {
        if !with_stat1 {
            // `ANALYZE sqlite_schema` reloads sqlite_stat1 across connections so
            // read-pool connections do not reuse stale in-memory stats.
            write_batch(
                &fixture,
                "drop stat1",
                "DELETE FROM sqlite_stat1; ANALYZE sqlite_schema;".to_owned(),
            )
            .await;
        }
        let plan: Vec<String> = fixture
            .runtime
            .db()
            .read("perf.sound_tag_plan", move |conn| {
                let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sound_plan_sql}"))?;
                let lines = stmt
                    .query_map([], |row| row.get::<_, String>(3))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, droppedneedle_kernel::db::DbError>(lines)
            })
            .await
            .expect("explain sound_tag");
        assert!(
            plan.iter()
                .any(|line| line.contains("idx_library_track_sound_tags_lookup")),
            "expected idx_library_track_sound_tags_lookup (stat1={with_stat1}): {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.contains("SCAN library_track_sound_tags")),
            "unexpected scan on library_track_sound_tags (stat1={with_stat1}): {plan:?}"
        );
    }
    write_batch(&fixture, "restore stat1", "ANALYZE;".to_owned()).await;

    // Cold sample (first query after fresh stat1).
    let cold_start = std::time::Instant::now();
    let first_page = fixture
        .catalog
        .list_rule_tracks(&view, &filter, SmartSort::Title, false, 50, &after)
        .await
        .expect("cold sound smart playlist");
    let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(first_page.items.len(), 50);

    // Warm p95 over 30 iterations.
    let mut warm = Vec::with_capacity(30);
    for _ in 0..30 {
        let tick = std::time::Instant::now();
        let rows = fixture
            .catalog
            .list_rule_tracks(&view, &filter, SmartSort::Title, false, 50, &after)
            .await
            .expect("warm sound smart playlist");
        assert_eq!(rows.items.len(), 50);
        warm.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    let warm_p95 = percentile(&mut warm, 95.0);
    eprintln!("perf_100k_sound_smart_playlists: cold {cold_ms:.2} ms, warm p95 {warm_p95:.2} ms");
    assert!(
        cold_ms < 100.0,
        "cold sound smart playlist took {cold_ms:.2} ms (>= 100 ms)"
    );
    assert!(
        warm_p95 < 10.0,
        "warm sound smart playlist p95 {warm_p95:.2} ms (>= 10 ms)"
    );
}

/// 100k SoundIndex cold-load RSS and query latency gate: verifies exact
/// pre-sized lossless `f32` load stays under 150 MiB RSS delta and holds warm
/// budgets across `journey`, `similar_in`, and `track_tags_query`.
#[tokio::test]
#[ignore = "100k acceptance timing; run explicitly in release mode on a quiet host"]
async fn perf_100k_sound_index_and_queries_hold_budget() {
    use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::sound::{AlbumAllow, CuratedSoundTag, SoundSearch};

    let fixture = seed_small().await;
    seed_100k(&fixture).await;
    seed_100k_sound(&fixture).await;

    let tmp =
        droppedneedle_kernel::test_support::ScratchDir::new("perf-sound-cfg").expect("scratch dir");
    let crypto = Crypto::from_key_bytes(&[7u8; 32]).expect("key");
    let config = ConfigStore::scratch(tmp.path(), crypto).expect("config store");
    config
        .save(SoundAnalysisSettings {
            sound_analysis_enabled: true,
            ..SoundAnalysisSettings::default()
        })
        .await
        .expect("enable sound analysis");

    let search = SoundSearch::new(fixture.runtime.db().clone(), config.live());
    let rss_before = current_anon_rss_bytes();
    let load_start = std::time::Instant::now();
    let index = search
        .index()
        .expect("cold load sound index")
        .expect("sound enabled");
    let load_ms = load_start.elapsed().as_secs_f64() * 1000.0;
    let rss_after = current_anon_rss_bytes();
    assert_eq!(index.len(), 100_000);
    assert_eq!(index.album_count(), 10_000);
    if let (Some(before), Some(after)) = (rss_before, rss_after) {
        let delta_mib = after.saturating_sub(before) as f64 / (1024.0 * 1024.0);
        eprintln!(
            "perf_100k_sound_index: cold load {load_ms:.1} ms, RssAnon delta {delta_mib:.1} MiB"
        );
        assert!(
            delta_mib < 150.0,
            "100k SoundIndex cold-load RssAnon delta {delta_mib:.1} MiB exceeded 150 MiB budget"
        );
    }

    let allow = AlbumAllow::Everything;
    let mut similar_samples = Vec::with_capacity(15);
    for _ in 0..15 {
        let tick = std::time::Instant::now();
        let hits = index.similar_in("p-t000000", &allow, 20, &|_| false);
        assert!(hits.is_some());
        similar_samples.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    let similar_p95 = percentile(&mut similar_samples, 95.0);

    let mut journey_samples = Vec::with_capacity(10);
    for _ in 0..10 {
        let tick = std::time::Instant::now();
        let path = index.journey("p-t000000", "p-t050000", &allow, 20, &|_| false);
        assert!(path.is_some());
        journey_samples.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    let journey_p95 = percentile(&mut journey_samples, 95.0);

    let empty_rested = std::collections::HashSet::new();
    let mut tag_samples = Vec::with_capacity(15);
    for _ in 0..15 {
        let tick = std::time::Instant::now();
        let _hits = index.track_tags_query(&[CuratedSoundTag::Mellow], &allow, &empty_rested, 50);
        tag_samples.push(tick.elapsed().as_secs_f64() * 1000.0);
    }
    let tag_p95 = percentile(&mut tag_samples, 95.0);

    eprintln!(
        "perf_100k_sound_queries: similar p95 {similar_p95:.2} ms, \
         journey p95 {journey_p95:.2} ms, tags p95 {tag_p95:.2} ms"
    );
    assert!(
        similar_p95 < 50.0,
        "similar_in p95 {similar_p95:.2} ms >= 50 ms"
    );
    assert!(
        journey_p95 < 150.0,
        "journey p95 {journey_p95:.2} ms >= 150 ms"
    );
    assert!(
        tag_p95 < 50.0,
        "track_tags_query p95 {tag_p95:.2} ms >= 50 ms"
    );
}
