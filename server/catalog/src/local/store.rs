//! [`LocalCatalog`]: the one store over the local catalog, the `local_*`
//! tables with their artwork and identity rows, the caller's favorites and
//! open requests. Reads only, through the database's request pool, one
//! pooled read per statement; a read that walks the whole library uses the
//! long pool.
//!
//! Its methods sit beside what they serve: the library pages and favorites
//! in `sqlite.rs`, the identity lookups in `lookups.rs`, the catalog pages'
//! library reads in `metadata::library`. Every statement is in
//! `sql.rs`, and each entity is read through its one projection and the row
//! mapper here.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use droppedneedle_kernel::db::{CancelFlag, Db, DbError, topics};
use droppedneedle_library::edition::coverage;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension as _, Row};
use tokio::sync::watch;

use super::sql;
use super::stores::{AlbumRecord, ArtistRecord, StoreError, TrackRecord, WindowTrack};

/// The local catalog. `Clone` is cheap; clones share the database and the
/// remembered totals.
#[derive(Clone, Debug)]
pub struct LocalCatalog {
    db: Db,
    pub(crate) totals: Arc<Mutex<Totals>>,
    sound_topic: watch::Receiver<u64>,
    pub(crate) missing: Arc<watch::Sender<MissingState>>,
}

pub(crate) mod internals {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use tokio::sync::watch;

    use super::{MissingKey, StoreError, Totals};

    /// The copies the missing-tracks filter keeps, by album id, with how many
    /// tracks each is missing, and the key they were worked out at.
    #[derive(Clone, Debug)]
    pub struct MissingAlbums {
        pub counts: Arc<HashMap<String, usize>>,
        /// The album ids as a JSON array, the list filter's bind.
        pub ids_json: String,
        pub(super) key: MissingKey,
    }

    impl MissingAlbums {
        pub(super) fn of(
            key: MissingKey,
            counts: HashMap<String, usize>,
        ) -> Result<Self, StoreError> {
            let mut ids: Vec<_> = counts.keys().collect();
            ids.sort_unstable();
            let ids_json = serde_json::to_string(&ids)
                .map_err(|error| StoreError::Internal(error.to_string()))?;
            Ok(Self {
                counts: Arc::new(counts),
                ids_json,
                key,
            })
        }
    }

    /// The missing-tracks list as the store keeps it: the last one worked out,
    /// whether a pass is working out a newer one, how many passes have started
    /// and how the last one failed, if it did.
    #[derive(Debug, Default)]
    pub struct MissingState {
        pub last: Option<MissingAlbums>,
        pub running: bool,
        pub passes: u64,
        pub(super) failed: Option<StoreError>,
    }

    /// Shared handle to the per-revision memo, passed into read closures so a
    /// single WAL snapshot can recall or populate cached counts without an extra
    /// pooled read.
    #[derive(Clone, Debug, Default)]
    pub struct CatalogMemo {
        pub(crate) totals: Arc<Mutex<Totals>>,
        pub(super) sound_topic: Option<watch::Receiver<u64>>,
    }
}

pub(crate) use internals::{CatalogMemo, MissingAlbums, MissingState};

/// The read the missing-tracks pass is logged under.
const MISSING_PASS: &str = "library.albums.missing_tracks";

/// The end of one missing-tracks pass. Dropped when the pass's thread is
/// done, whether it worked the list out, failed, or never ran, so the
/// store never waits on a pass that is gone.
struct PassEnd {
    missing: Arc<watch::Sender<MissingState>>,
    result: Option<Result<MissingAlbums, StoreError>>,
}

impl Drop for PassEnd {
    fn drop(&mut self) {
        let result = self.result.take().unwrap_or_else(|| {
            Err(StoreError::Internal(
                "the missing-tracks pass stopped".to_owned(),
            ))
        });
        if let Err(error) = &result {
            tracing::warn!(%error, "the albums missing tracks could not be worked out");
        }
        self.missing.send_modify(|state| {
            state.running = false;
            match result {
                Ok(found) => {
                    state.last = Some(found);
                    state.failed = None;
                }
                Err(error) => state.failed = Some(error),
            }
        });
    }
}

/// The albums missing tracks at the key read in the same snapshot.
fn work_out_missing(conn: &Connection) -> rusqlite::Result<(MissingKey, HashMap<String, usize>)> {
    // One snapshot: the key kept with the counts must be the one they were
    // worked out at, or a write between the two reads would be missed
    // until the next one.
    let key = conn
        .prepare_cached(sql::MISSING_TRACKS_INPUTS.text())?
        .query_row([], sql::MissingTracksInputs::read)
        .map(MissingKey::of)?;
    let copies = rows(conn, sql::ALBUMS_WITH_EDITIONS.text(), &[], |row| {
        let row = sql::AlbumWithEdition::read(row)?;
        Ok(coverage::CopyOnEdition {
            album_id: row.album_id,
            release_mbid: row.release_mbid,
            indexed_count: usize::try_from(row.indexed_count).unwrap_or_default(),
        })
    })?;
    Ok((key, coverage::unowned_by_copy(conn, copies)?))
}

/// Run `work` on a blocking thread. It runs to its end whether or not
/// anyone awaits the handle.
fn on_blocking_thread<T, F>(work: F) -> tokio::task::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
}

/// What the missing-tracks counts read: the catalog revision moves with
/// every catalog write, and the newest release document's row and fetch
/// time move when a document lands.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MissingKey {
    catalog_revision: i64,
    snapshot: Option<(i64, i64)>,
}

impl MissingKey {
    fn of(row: sql::MissingTracksInputs) -> Self {
        Self {
            catalog_revision: row.catalog_revision,
            snapshot: row
                .snapshot_row
                .zip(row.snapshot_fetched_at.map(|fetched| fetched.0)),
        }
    }

    /// A list worked out at this key answers for `other`: no catalog write
    /// and no release document landed between them. A document written
    /// again keeps its row with a later fetch time, so the pair orders.
    fn covers(&self, other: &Self) -> bool {
        self.catalog_revision >= other.catalog_revision && self.snapshot >= other.snapshot
    }
}

/// How long a request whose key is newer than the kept list waits for the
/// pass that catches up, before it answers the kept list.
const WAIT_FOR_NEWER: std::time::Duration = std::time::Duration::from_secs(2);

/// What is remembered at one catalog revision, by list, filter and view.
/// Every catalog write moves the revision, which drops it all.
#[derive(Debug, Default)]
pub(crate) struct Totals {
    revision: i64,
    pub(crate) counted: HashMap<String, Vec<u64>>,
    tallies: HashMap<String, Vec<Tally>>,
    genre_probes: HashMap<String, u64>,
    owned_albums: Option<Arc<[(String, String)]>>,
}

impl Totals {
    /// Move the memo to `revision` if it is newer; `false` when `revision`
    /// is older than what is kept.
    fn advance(&mut self, revision: i64) -> bool {
        if revision < self.revision {
            return false;
        }
        if self.revision != revision {
            *self = Self {
                revision,
                ..Self::default()
            };
        }
        true
    }

    /// What `slot` remembers under `key` at `revision`.
    fn recall<T: Clone>(
        &mut self,
        revision: i64,
        slot: fn(&mut Self) -> &mut HashMap<String, T>,
        key: &str,
    ) -> Option<T> {
        if self.revision != revision {
            return None;
        }
        slot(self).get(key).cloned()
    }

    /// Remember `value` under `key` at `revision`, unless a later revision
    /// is already kept. A person's key (`u:<user>:<generation> ...`) drops
    /// that person's keys of other generations, which nothing reads again.
    /// At `cap` the personal keys go first; everyone's stay until the
    /// revision moves, unless they alone fill the slot.
    fn keep<T>(
        &mut self,
        revision: i64,
        slot: fn(&mut Self) -> &mut HashMap<String, T>,
        cap: usize,
        key: String,
        value: T,
    ) {
        if !self.advance(revision) {
            return;
        }
        let kept = slot(self);
        if let Some((person, generation)) = personal(&key) {
            kept.retain(|other, _| {
                personal(other).is_none_or(|(of, at)| of != person || at == generation)
            });
        }
        if kept.len() >= cap {
            kept.retain(|other, _| personal(other).is_none());
            if kept.len() >= cap {
                kept.clear();
            }
        }
        kept.insert(key, value);
    }
}

/// The person and the generation a personal memo key is kept under.
fn personal(key: &str) -> Option<(&str, &str)> {
    let generation = key.strip_prefix("u:")?.split(' ').next()?;
    let (person, _) = generation.split_once(':')?;
    Some((person, generation))
}

/// Most totals remembered at one revision; past this they are dropped.
const TOTALS_CAP: usize = 256;

/// Most tallies (genres, formats) remembered at one revision, each a few
/// hundred names at most: three for each of some twenty people.
const TALLIES_CAP: usize = 64;

/// Most per-genre track probes remembered at one revision, isolated from the
/// shared totals slot so genre filters never evict everyone's totals.
const GENRE_PROBES_CAP: usize = 64;

/// One named group of a grouped count: a genre's tracks and albums, a
/// format's albums, a file format's tracks and bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tally {
    /// What the group is told apart by.
    pub(crate) key: String,
    /// The name it shows.
    pub(crate) name: String,
    pub(crate) first: u64,
    pub(crate) second: u64,
}

impl CatalogMemo {
    /// Current `topics::SOUND` commit counter, or `None` for a standalone memo
    /// without a database handle.
    pub(crate) fn sound_revision(&self) -> Option<u64> {
        self.sound_topic.as_ref().map(|rx| *rx.borrow())
    }

    /// Remembered owned library albums `(album_id, group_mbid)` at `revision`.
    pub(crate) fn recall_owned_albums(&self, revision: i64) -> Option<Arc<[(String, String)]>> {
        let memo = lock(&self.totals);
        if memo.revision != revision {
            return None;
        }
        memo.owned_albums.clone()
    }

    /// Remember `owners` at `revision`, unless a later revision is already kept.
    pub(crate) fn keep_owned_albums(&self, revision: i64, owners: Arc<[(String, String)]>) {
        let mut memo = lock(&self.totals);
        if !memo.advance(revision) {
            return;
        }
        memo.owned_albums = Some(owners);
    }

    /// Remembered counted vector under `key` at `revision`.
    pub(crate) fn recall_counted(&self, revision: i64, key: &str) -> Option<Vec<u64>> {
        lock(&self.totals).recall(revision, |memo| &mut memo.counted, key)
    }

    /// Remember `value` under `key` at `revision`.
    pub(crate) fn keep_counted(&self, revision: i64, key: String, value: Vec<u64>) {
        lock(&self.totals).keep(revision, |memo| &mut memo.counted, TOTALS_CAP, key, value);
    }

    /// Remember `value` under `key` at `revision`, skipping storage when
    /// `expected_sound` is set and `topics::SOUND` has moved since the caller
    /// captured it before opening its WAL snapshot.
    pub(crate) fn keep_counted_if_sound(
        &self,
        revision: i64,
        key: String,
        value: Vec<u64>,
        expected_sound: Option<u64>,
    ) {
        if let Some(expected) = expected_sound
            && self.sound_revision() != Some(expected)
        {
            return;
        }
        self.keep_counted(revision, key, value);
    }

    /// Remembered tallies under `key` at `revision`.
    pub(crate) fn recall_tallies(&self, revision: i64, key: &str) -> Option<Vec<Tally>> {
        lock(&self.totals).recall(revision, |memo| &mut memo.tallies, key)
    }

    /// Remember `value` tallies under `key` at `revision`.
    pub(crate) fn keep_tallies(&self, revision: i64, key: String, value: Vec<Tally>) {
        lock(&self.totals).keep(revision, |memo| &mut memo.tallies, TALLIES_CAP, key, value);
    }

    /// Live track count of `folded_genre` at `revision`, from the warm genres
    /// tally if remembered, else from a previous per-genre probe at `revision`.
    pub(crate) fn genre_tracks(&self, revision: i64, folded_genre: &str) -> Option<u64> {
        let memo = lock(&self.totals);
        if memo.revision != revision {
            return None;
        }
        if let Some(genres) = memo.tallies.get("library.genres") {
            return Some(
                genres
                    .iter()
                    .find(|tally| tally.key == folded_genre)
                    .map_or(0, |tally| tally.first),
            );
        }
        memo.genre_probes.get(folded_genre).copied()
    }

    /// Remember a per-genre track probe at `revision` in its own bounded slot,
    /// skipping storage when the full `library.genres` tally is already warm.
    pub(crate) fn keep_genre_tracks(&self, revision: i64, folded_genre: &str, tracks: u64) {
        let mut memo = lock(&self.totals);
        if !memo.advance(revision) {
            return;
        }
        if memo.tallies.contains_key("library.genres") {
            return;
        }
        if memo.genre_probes.len() >= GENRE_PROBES_CAP {
            memo.genre_probes.clear();
        }
        memo.genre_probes.insert(folded_genre.to_owned(), tracks);
    }
}

impl LocalCatalog {
    /// Reads over `db`.
    pub fn new(db: Db) -> Self {
        let sound_topic = db.topic(topics::SOUND);
        Self {
            db,
            totals: Arc::default(),
            sound_topic,
            missing: Arc::new(watch::channel(MissingState::default()).0),
        }
    }

    /// The copies whose accepted edition has audio tracks no file holds in
    /// any version, with how many, worked out from the release documents on
    /// file without asking MusicBrainz. A pass works the list out again
    /// once the catalog revision moves or another release document lands,
    /// one pass at a time; it runs to its end and keeps its own result, so
    /// a caller that stops waiting neither throws it away nor starts
    /// another. A caller that reads a newer key than the kept list waits
    /// up to [`WAIT_FOR_NEWER`] for a list at that key, so the refetch a
    /// change sets off sees it; past that, or when the pass fails, it gets
    /// the kept list. Only the first caller after a start waits as long as
    /// the pass takes.
    pub(crate) async fn missing_albums(&self) -> Result<MissingAlbums, StoreError> {
        let key = self
            .read("library.albums.missing_tracks.inputs", |conn| {
                conn.prepare_cached(sql::MISSING_TRACKS_INPUTS.text())?
                    .query_row([], sql::MissingTracksInputs::read)
                    .map(MissingKey::of)
            })
            .await?;
        let current = |state: &MissingState| {
            state
                .last
                .as_ref()
                .is_some_and(|last| last.key.covers(&key))
        };
        let gone = |error: watch::error::RecvError| {
            StoreError::Internal(format!("{MISSING_PASS}: {error}"))
        };
        let deadline = tokio::time::Instant::now() + WAIT_FOR_NEWER;
        let mut seen = self.missing.subscribe();
        loop {
            let mut start = false;
            self.missing.send_if_modified(|state| {
                if state.running || current(state) {
                    return false;
                }
                state.running = true;
                state.passes += 1;
                start = true;
                true
            });
            if start {
                self.start_missing_pass();
            }
            let kept = seen.borrow().last.is_some();
            let (last, failed, running) = if kept {
                let waited = match tokio::time::timeout_at(
                    deadline,
                    seen.wait_for(|state| current(state) || !state.running),
                )
                .await
                {
                    Ok(Ok(state)) => {
                        Some((state.last.clone(), state.failed.clone(), state.running))
                    }
                    Ok(Err(error)) => return Err(gone(error)),
                    Err(_) => None,
                };
                // A pass that takes longer leaves its list to the next
                // caller; this one gets the kept list.
                let Some(waited) = waited else {
                    return seen.borrow().last.clone().ok_or_else(|| {
                        StoreError::Internal(format!("{MISSING_PASS} dropped its list"))
                    });
                };
                waited
            } else {
                let state = seen
                    .wait_for(|state| state.last.is_some() || !state.running)
                    .await
                    .map_err(gone)?;
                (state.last.clone(), state.failed.clone(), state.running)
            };
            match (last, failed) {
                // A list at this key, a pass that failed, or no time left:
                // the kept list answers.
                (Some(last), failed)
                    if last.key.covers(&key)
                        || running
                        || failed.is_some()
                        || tokio::time::Instant::now() >= deadline =>
                {
                    return Ok(last);
                }
                // An older pass ended: start the one for this key.
                (Some(_), _) => {}
                (None, Some(error)) => return Err(error),
                (None, None) => {
                    return Err(StoreError::Internal(format!(
                        "{MISSING_PASS} ended with no list"
                    )));
                }
            }
        }
    }

    /// Start a missing-tracks pass on the long pool, detached: the thread
    /// keeps its result, or logs why there is none, through [`PassEnd`].
    fn start_missing_pass(&self) {
        let db = self.db.clone();
        let end = PassEnd {
            missing: Arc::clone(&self.missing),
            result: None,
        };
        drop(on_blocking_thread(move || {
            // The whole guard moves to the thread, so it ends with the pass.
            let mut end = end;
            let worked_out = db
                .read_long(MISSING_PASS, &CancelFlag::never(), |conn| {
                    work_out_missing(conn).map_err(DbError::from)
                })
                .map_err(|error| StoreError::db(MISSING_PASS, error));
            end.result = Some(worked_out.and_then(|(key, counts)| MissingAlbums::of(key, counts)));
        }));
    }

    /// The database, for a person's Discover answers the catalog pages
    /// filter by.
    pub(crate) fn db(&self) -> &Db {
        &self.db
    }

    /// Shared handle to the per-revision memo.
    pub(crate) fn catalog_memo(&self) -> CatalogMemo {
        CatalogMemo {
            totals: Arc::clone(&self.totals),
            sound_topic: Some(self.sound_topic.clone()),
        }
    }

    /// The totals `key` names at the catalog revision now: remembered from
    /// an earlier page, else counted by `count` in a read named `name`.
    pub(crate) async fn totals<F>(
        &self,
        key: String,
        name: &'static str,
        count: F,
    ) -> Result<Vec<u64>, StoreError>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<Vec<u64>> + Send + 'static,
    {
        self.totals_at(None, key, name, count).await
    }

    /// [`LocalCatalog::totals`], reusing `revision` when the caller already
    /// read `catalog_revision` in this request.
    pub(crate) async fn totals_at<F>(
        &self,
        revision: Option<i64>,
        key: String,
        name: &'static str,
        count: F,
    ) -> Result<Vec<u64>, StoreError>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<Vec<u64>> + Send + 'static,
    {
        self.memoised_at(
            revision,
            key,
            name,
            |memo| &mut memo.counted,
            TOTALS_CAP,
            count,
        )
        .await
    }

    /// One slot of the memo at `revision` (or the catalog revision now when
    /// absent), `cap` keys wide.
    async fn memoised_at<T, F>(
        &self,
        revision: Option<i64>,
        key: String,
        name: &'static str,
        slot: fn(&mut Totals) -> &mut HashMap<String, T>,
        cap: usize,
        count: F,
    ) -> Result<T, StoreError>
    where
        T: Clone + Send + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        let revision = match revision {
            Some(revision) => revision,
            None => {
                self.read("library.catalog.revision", |conn| {
                    scalar(conn, sql::CATALOG_REVISION.text(), &[])
                })
                .await?
            }
        };
        if let Some(counted) = self.memo().recall(revision, slot, &key) {
            return Ok(counted);
        }
        let counted = self.read(name, count).await?;
        self.memo().keep(revision, slot, cap, key, counted.clone());
        Ok(counted)
    }

    pub(crate) fn memo(&self) -> std::sync::MutexGuard<'_, Totals> {
        lock(&self.totals)
    }

    /// One pooled read named `name`. A busy database answers
    /// [`StoreError::Busy`], any other failure [`StoreError::Internal`].
    pub(crate) async fn read<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        self.db
            .read(name, move |conn| op(conn).map_err(DbError::from))
            .await
            .map_err(|error| StoreError::db(name, error))
    }

    /// One read named `name` on the long pool, for a read that walks the
    /// whole library. Errors as [`LocalCatalog::read`].
    pub(crate) async fn read_long<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let db = self.db.clone();
        on_blocking_thread(move || {
            db.read_long(name, &CancelFlag::never(), move |conn| {
                op(conn).map_err(DbError::from)
            })
        })
        .await
        .map_err(|error| StoreError::Internal(format!("{name} task failed: {error}")))?
        .map_err(|error| StoreError::db(name, error))
    }
}

/// The memo, kept usable after a panic elsewhere: it holds only counts.
fn lock(memo: &Mutex<Totals>) -> std::sync::MutexGuard<'_, Totals> {
    memo.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Every row of `text` over `values`, mapped.
pub(crate) fn rows<T>(
    conn: &Connection,
    text: &str,
    values: &[Value],
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut statement = conn.prepare_cached(text)?;
    statement
        .query_map(rusqlite::params_from_iter(values), map)?
        .collect()
}

/// The first row of `text` over `values`, mapped, or `None`.
pub(crate) fn first<T>(
    conn: &Connection,
    text: &str,
    values: &[Value],
    map: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Option<T>> {
    let mut statement = conn.prepare_cached(text)?;
    statement
        .query_row(rusqlite::params_from_iter(values), map)
        .optional()
}

/// The first column of the one row `text` answers over `values`.
pub(crate) fn scalar<T: rusqlite::types::FromSql>(
    conn: &Connection,
    text: &str,
    values: &[Value],
) -> rusqlite::Result<T> {
    let mut statement = conn.prepare_cached(text)?;
    statement.query_row(rusqlite::params_from_iter(values), |row| row.get(0))
}

/// A text value, NULL when absent.
pub(crate) fn text(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |value| Value::Text(value.to_owned()))
}

/// An integer value, NULL when absent.
pub(crate) fn int(value: Option<i64>) -> Value {
    value.map_or(Value::Null, Value::Integer)
}

/// A count or page bound as an integer.
pub(crate) fn count(value: u64) -> Value {
    Value::Integer(i64::try_from(value).unwrap_or(i64::MAX))
}

/// Text values for a list of ids.
pub(crate) fn texts<'a>(ids: impl IntoIterator<Item = &'a String>) -> Vec<Value> {
    ids.into_iter().map(|id| Value::Text(id.clone())).collect()
}

/// A count column as `u64`, negatives as zero.
pub(crate) fn unsigned(value: i64) -> u64 {
    value.max(0) as u64
}

/// The album projection's row.
pub(crate) fn album_row(row: &Row<'_>) -> rusqlite::Result<AlbumRecord> {
    Ok(AlbumRecord {
        id: row.get("id")?,
        title: row.get("title")?,
        artist_name: row.get("artist_name")?,
        artist_id: row.get("artist_id")?,
        release_group_mbid: row.get("release_group_mbid")?,
        release_mbid: row.get("release_mbid")?,
        artist_mbid: row.get("artist_mbid")?,
        linked: row.get("linked")?,
        guess_contradicted: row.get("guess_contradicted")?,
        track_count: unsigned(row.get("track_count")?),
        total_duration_seconds: row.get("total_duration_seconds")?,
        total_size_bytes: row.get("total_size_bytes")?,
        format: row.get("format")?,
        bit_rate: row.get("bit_rate")?,
        year: row.get("year")?,
        is_compilation: row.get("is_compilation")?,
        cover_available: row.get("cover_available")?,
        art_version: row.get("art_version")?,
        date_added: row.get("date_added")?,
        contribution_id: row.get("contribution_id")?,
        contribution_state: row.get("contribution_state")?,
        dr_score: row
            .get::<_, Option<f64>>("dr_score")?
            .map(|v| (v * 100.0).round() / 100.0),
        dr_min: row
            .get::<_, Option<f64>>("dr_min")?
            .map(|v| (v * 100.0).round() / 100.0),
        dr_max: row
            .get::<_, Option<f64>>("dr_max")?
            .map(|v| (v * 100.0).round() / 100.0),
        integrity_status: row.get("integrity_status")?,
    })
}

/// The track projection's row.
pub(crate) fn track_row(row: &Row<'_>) -> rusqlite::Result<TrackRecord> {
    let round2 = |v: f64| (v * 100.0).round() / 100.0;
    Ok(TrackRecord {
        id: row.get("id")?,
        title: row.get("title")?,
        album_id: row.get("album_id")?,
        album_title: row.get("album_title")?,
        artist_name: row.get("artist_name")?,
        artist_id: row.get("artist_id")?,
        album_artist_name: row.get("album_artist_name")?,
        album_artist_id: row.get("album_artist_id")?,
        recording_mbid: row.get("recording_mbid")?,
        release_group_mbid: row.get("release_group_mbid")?,
        artist_mbid: row.get("artist_mbid")?,
        album_artist_mbid: row.get("album_artist_mbid")?,
        disc_number: row.get("disc_number")?,
        track_number: row.get("track_number")?,
        year: row.get("year")?,
        genre: row.get("genre")?,
        duration_seconds: row.get("duration_seconds")?,
        format: row.get("format")?,
        bit_rate: row.get("bit_rate")?,
        sample_rate: row.get("sample_rate")?,
        bit_depth: row.get("bit_depth")?,
        channels: row.get("channels")?,
        file_size_bytes: row.get("file_size_bytes")?,
        date_added: row.get("date_added")?,
        cover_available: row.get("cover_available")?,
        row_revision: row.get("row_revision")?,
        relative_path: row.get("relative_path")?,
        dr_score: row.get::<_, Option<f64>>("dr_score")?.map(round2),
        lra_lu: row.get::<_, Option<f64>>("lra_lu")?.map(round2),
        true_peak_dbtp: row.get::<_, Option<f64>>("true_peak_dbtp")?.map(round2),
        plr_db: row.get::<_, Option<f64>>("plr_db")?.map(round2),
        effective_bit_depth: row
            .get::<_, Option<i64>>("effective_bit_depth")?
            .and_then(|v| u8::try_from(v).ok()),
        flac_md5_status: row.get("flac_md5_status")?,
        transcode_verdict: row.get("transcode_verdict")?,
        spectral_cutoff_hz: row.get("spectral_cutoff_hz")?,
        bit_depth_padded: row.get("bit_depth_padded")?,
    })
}

/// The two columns a served app window reads from a track projection row.
pub(crate) fn window_row(row: &Row<'_>) -> rusqlite::Result<WindowTrack> {
    Ok(WindowTrack {
        id: row.get("id")?,
        duration_seconds: row.get("duration_seconds")?,
    })
}

/// An artist's indexed credited tracks, appearance albums and appearance
/// tracks.
pub(crate) type Credits = (u64, u64, u64);

/// The artist projection's row. Its counts come from the grouped passes
/// and start at zero here.
pub(crate) fn artist_row(row: &Row<'_>) -> rusqlite::Result<ArtistRecord> {
    Ok(ArtistRecord {
        id: row.get("id")?,
        name: row.get("name")?,
        artist_mbid: row.get("artist_mbid")?,
        linked: row.get("linked")?,
        album_count: 0,
        track_count: 0,
        led_track_count: 0,
        appearance_album_count: 0,
        appearance_track_count: 0,
        date_added: row.get("date_added")?,
        disambiguation: row.get("disambiguation")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// People changing their libraries never push everyone's totals out:
    /// a person keeps one generation, and the cap drops personal keys
    /// first.
    #[test]
    fn personal_keys_never_clear_everyones() {
        let slot: fn(&mut Totals) -> &mut HashMap<String, Vec<u64>> = |memo| &mut memo.counted;
        let mut memo = Totals::default();
        memo.keep(1, slot, TOTALS_CAP, "genres".to_owned(), vec![7]);
        for stamp in 0..TOTALS_CAP * 2 {
            let key = format!("u:ann:{stamp}:true:true Mine genres");
            memo.keep(1, slot, TOTALS_CAP, key, vec![1]);
            assert_eq!(memo.counted.len(), 2, "ann keeps one generation");
        }
        for person in 0..TOTALS_CAP * 2 {
            let key = format!("u:p{person}:1:false:true Mine genres");
            memo.keep(1, slot, TOTALS_CAP, key, vec![1]);
        }
        assert_eq!(memo.recall(1, slot, "genres"), Some(vec![7]));
        assert_eq!(memo.recall(2, slot, "genres"), None, "a write drops it");
    }
}
