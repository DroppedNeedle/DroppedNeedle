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

use droppedneedle_kernel::db::{CancelFlag, Db, DbError};
use droppedneedle_library::edition::coverage;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension as _, Row};
use tokio::sync::watch;

use super::sql;
use super::stores::{AlbumRecord, ArtistRecord, GenreRecord, StoreError, TrackRecord};

/// The local catalog. `Clone` is cheap; clones share the database and the
/// remembered totals.
#[derive(Clone, Debug)]
pub struct LocalCatalog {
    db: Db,
    totals: Arc<Mutex<Totals>>,
    missing: Arc<watch::Sender<MissingState>>,
}

/// The copies the missing-tracks filter keeps, by album id, with how many
/// tracks each is missing, and the key they were worked out at.
#[derive(Clone, Debug)]
pub(crate) struct MissingAlbums {
    pub(crate) counts: Arc<HashMap<String, usize>>,
    /// The album ids as a JSON array, the list filter's bind.
    pub(crate) ids_json: String,
    key: MissingKey,
}

impl MissingAlbums {
    fn of(key: MissingKey, counts: HashMap<String, usize>) -> Result<Self, StoreError> {
        let mut ids: Vec<_> = counts.keys().collect();
        ids.sort_unstable();
        let ids_json =
            serde_json::to_string(&ids).map_err(|error| StoreError::Internal(error.to_string()))?;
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
pub(crate) struct MissingState {
    pub(crate) last: Option<MissingAlbums>,
    pub(crate) running: bool,
    pub(crate) passes: u64,
    failed: Option<StoreError>,
}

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

/// List totals counted at one catalog revision, by list and filter. Every
/// catalog write moves the revision, which drops them all.
#[derive(Debug, Default)]
struct Totals {
    revision: i64,
    counted: HashMap<String, Vec<u64>>,
    /// The album counts per primary format, once counted at the revision.
    formats: Option<Vec<(String, u64)>>,
    /// The library's genres, once counted at the revision.
    genres: Option<Vec<GenreRecord>>,
}

/// Most totals remembered at one revision; past this they are dropped.
const TOTALS_CAP: usize = 256;

impl LocalCatalog {
    /// Reads over `db`.
    pub fn new(db: Db) -> Self {
        Self {
            db,
            totals: Arc::default(),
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

    /// The missing-tracks list as the store keeps it, to watch a pass.
    #[cfg(test)]
    pub(crate) fn watch_missing(&self) -> watch::Receiver<MissingState> {
        self.missing.subscribe()
    }

    /// The database, for a person's Discover answers the catalog pages
    /// filter by.
    pub(crate) fn db(&self) -> &Db {
        &self.db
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
        let revision: i64 = self
            .read("library.catalog.revision", |conn| {
                scalar(conn, sql::CATALOG_REVISION.text(), &[])
            })
            .await?;
        {
            let memo = self
                .totals
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if memo.revision == revision
                && let Some(counted) = memo.counted.get(&key)
            {
                return Ok(counted.clone());
            }
        }
        let counted = self.read(name, count).await?;
        let mut memo = self
            .totals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if memo.revision != revision {
            *memo = Totals {
                revision,
                ..Totals::default()
            };
        } else if memo.counted.len() >= TOTALS_CAP {
            memo.counted.clear();
        }
        memo.counted.insert(key, counted.clone());
        Ok(counted)
    }

    /// Drop every remembered total, as a catalog write does: the timings
    /// read the counts cold this way.
    #[cfg(test)]
    pub(crate) fn forget_totals(&self) {
        *self
            .totals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Totals::default();
    }

    /// Drop the missing-tracks counts, as a catalog write does: the timings
    /// work them out cold this way.
    #[cfg(test)]
    pub(crate) fn forget_missing(&self) {
        self.missing.send_modify(|state| state.last = None);
    }

    /// The album counts per primary format at the catalog revision now:
    /// remembered from an earlier ask, else counted by `count`.
    pub(crate) async fn format_totals<F>(&self, count: F) -> Result<Vec<(String, u64)>, StoreError>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<Vec<(String, u64)>> + Send + 'static,
    {
        let revision: i64 = self
            .read("library.catalog.revision", |conn| {
                scalar(conn, sql::CATALOG_REVISION.text(), &[])
            })
            .await?;
        {
            let memo = self
                .totals
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if memo.revision == revision
                && let Some(formats) = &memo.formats
            {
                return Ok(formats.clone());
            }
        }
        let counted = self.read("library.albums.formats", count).await?;
        let mut memo = self
            .totals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if revision < memo.revision {
            return Ok(counted);
        }
        if memo.revision != revision {
            *memo = Totals {
                revision,
                ..Totals::default()
            };
        }
        memo.formats = Some(counted.clone());
        Ok(counted)
    }

    /// The library's genres at the catalog revision now: remembered from an
    /// earlier ask, else counted by `count`.
    pub(crate) async fn genres_cached<F>(&self, count: F) -> Result<Vec<GenreRecord>, StoreError>
    where
        F: FnOnce(&Connection) -> rusqlite::Result<Vec<GenreRecord>> + Send + 'static,
    {
        let revision: i64 = self
            .read("library.catalog.revision", |conn| {
                scalar(conn, sql::CATALOG_REVISION.text(), &[])
            })
            .await?;
        {
            let memo = self
                .totals
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if memo.revision == revision
                && let Some(genres) = &memo.genres
            {
                return Ok(genres.clone());
            }
        }
        let counted = self.read("library.genres", count).await?;
        let mut memo = self
            .totals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if revision < memo.revision {
            return Ok(counted);
        }
        if memo.revision != revision {
            *memo = Totals {
                revision,
                ..Totals::default()
            };
        }
        memo.genres = Some(counted.clone());
        Ok(counted)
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
    })
}

/// The track projection's row.
pub(crate) fn track_row(row: &Row<'_>) -> rusqlite::Result<TrackRecord> {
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
