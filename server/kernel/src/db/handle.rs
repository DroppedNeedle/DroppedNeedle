//! `Db`: the one handle an area needs to read and write the database.
//!
//! It carries the writer lane and the two read pools. The factory builds it
//! once; clones are cheap and share everything. Areas hold a `Db` and no
//! other database handle.
//!
//! The runtime that opened a `Db` outlives it: past its runtime a handle
//! has no `Busy` answer for a waiting read or write. So whoever opens a
//! [`super::DbRuntime`] calls its `shutdown` after the last use of its
//! handles, or exits.

use std::{path::Path, sync::Arc, time::Duration};

use rusqlite::{Connection, Transaction};

use super::{
    error::{ChunkedError, DbError},
    read_pool::{ReadPools, boxed_read, unboxed_read},
    sql,
    writer::{CancelFlag, Durable, DurableLane, Lane, WriteLane},
};

/// How long the health check's read waits for a request connection before
/// it counts as busy, which is healthy.
pub const HEALTH_WAIT: Duration = Duration::from_secs(1);

/// A fault the health check found inside the process, one a restart can
/// clear. The text is for the log, never for a response.
#[derive(Debug, thiserror::Error)]
pub enum HealthFault {
    /// The writer lane takes no more writes.
    #[error("the writer lane is closed")]
    LaneClosed,
    /// One write has held the lane past [`super::LaneLimits::stuck_after`].
    #[error("write {operation} has held the lane for {} s", held.as_secs())]
    Stuck {
        /// The write's operation name.
        operation: &'static str,
        /// How long it has held the lane.
        held: Duration,
    },
    /// The health read failed with something other than busy.
    #[error("the health read failed: {0}")]
    Unreadable(DbError),
}

/// The database, for reads and writes. Cloneable; every clone shares the one
/// writer lane and the same read pools.
#[derive(Clone)]
pub struct Db {
    lane: WriteLane,
    reads: Arc<ReadPools>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db")
            .field("lane", &self.lane)
            .finish_non_exhaustive()
    }
}

impl Db {
    pub(in crate::db) fn new(lane: WriteLane, reads: Arc<ReadPools>) -> Self {
        Self { lane, reads }
    }

    pub(in crate::db) fn lane(&self) -> &WriteLane {
        &self.lane
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        self.lane.db_path()
    }

    pub(crate) fn reads(&self) -> &Arc<ReadPools> {
        &self.reads
    }

    /// One checkout of a request connection: the closure runs inside one
    /// read transaction and sees one snapshot. The connection is held for
    /// the whole closure, so on the request path a closure runs one
    /// statement; put statements in one closure only when they must agree.
    ///
    /// The read waits for a connection as a future, in arrival order with
    /// every other request read, and is answered `Busy` after 5 s. That
    /// answer comes from a thread the database runtime owns: on a handle
    /// that has outlived its runtime without a shutdown, a waiting read
    /// waits for a connection with no limit. Dropped while it waits, the
    /// read loses its place; dropped after the closure started, the closure
    /// finishes and its result is discarded. A closure that panics answers
    /// `ReadPanicked`.
    ///
    /// The closure runs on the tokio runtime's blocking pool. So a runtime
    /// that is being dropped waits for a read closure that has started, as
    /// for any `spawn_blocking`, and one that never returns holds that drop
    /// until it does. Reads still queued, or granted a connection and not
    /// yet started, go down with the runtime and their connections pass on.
    ///
    /// Inside the closure, call nothing on `Db` and wait on nothing: a
    /// write, another read and [`super::block_on`] are each refused with
    /// `InsideRead`. `name` is for the log and the errors, never SQL text
    /// or a path.
    pub async fn read<R, E, F>(&self, name: &'static str, op: F) -> Result<R, E>
    where
        F: FnOnce(&Connection) -> Result<R, E> + Send + 'static,
        R: Send + 'static,
        E: From<DbError> + Send + 'static,
    {
        self.reads.read(name, op).await
    }

    /// [`Db::read`] for synchronous code on a blocking thread. The closure
    /// runs on the calling thread and may borrow. Same pool and same queue
    /// as `read`; the calling thread is parked while it waits. A panic in
    /// the closure gives the connection back and continues up the caller's
    /// thread.
    pub fn read_blocking<R, E, F>(&self, name: &'static str, op: F) -> Result<R, E>
    where
        F: FnOnce(&Connection) -> Result<R, E>,
        E: From<DbError>,
    {
        self.reads.read_blocking(name, op)
    }

    /// A read that may run long (a scan window, an export), on the long
    /// pool. Waits for a connection for as long as it takes, checking
    /// `cancel`, and answers `ReadCancelled` once the flag trips. A read
    /// that is handed a connection in the instant its flag trips still runs
    /// once, so the closure checks the flag itself if that matters. The
    /// closure collects what it needs and returns: an open read keeps the
    /// WAL from shrinking, so it never waits on anything a writer feeds.
    pub fn read_long<R, E, F>(&self, name: &'static str, cancel: &CancelFlag, op: F) -> Result<R, E>
    where
        F: FnOnce(&Connection) -> Result<R, E>,
        E: From<DbError>,
    {
        self.reads.read_long(name, cancel, op)
    }

    /// One write transaction from async code: the closure runs on the
    /// writer lane's own thread when its turn comes. Who waits, who is
    /// answered `Busy` and the time budgets are in [`super::writer`].
    pub async fn write<R, E, F>(&self, lane: Lane, name: &'static str, op: F) -> Result<R, E>
    where
        F: FnOnce(&Transaction) -> Result<R, E> + Send + 'static,
        R: Send + 'static,
        E: From<DbError> + std::fmt::Display + Send + 'static,
    {
        self.lane.write(lane, name, op).await
    }

    /// [`Db::write`] for synchronous code on a blocking thread: the closure
    /// runs on the calling thread, so it may borrow.
    pub fn write_blocking<R, E, F>(&self, lane: Lane, name: &'static str, op: F) -> Result<R, E>
    where
        F: FnOnce(&Transaction) -> Result<R, E>,
        E: From<DbError> + std::fmt::Display,
    {
        self.lane.write_blocking(lane, name, op)
    }

    /// [`Db::write_blocking`] whose commit is on disk before it returns. It
    /// is never held by the WAL, so its lane has no bulk class. The closure
    /// gets the transaction as a [`Durable`].
    pub fn write_durable<R, E, F>(
        &self,
        lane: DurableLane,
        name: &'static str,
        op: F,
    ) -> Result<R, E>
    where
        F: FnOnce(&Durable<'_>) -> Result<R, E>,
        E: From<DbError> + std::fmt::Display,
    {
        self.lane.write_durable(lane, name, op)
    }

    /// Commit `items` in chunks, one bulk transaction each, so other writes
    /// get in between and a full WAL holds the next chunk back. Any prefix
    /// of the chunks may be all that lands; [`ChunkedError`] carries the
    /// rows that committed.
    pub async fn write_chunked<T, E, F>(
        &self,
        name: &'static str,
        items: Vec<T>,
        chunk_rows: usize,
        cancel: &CancelFlag,
        chunk: F,
    ) -> Result<usize, ChunkedError<E>>
    where
        T: Send + 'static,
        E: From<DbError> + std::fmt::Display + Send + 'static,
        F: Fn(&[T], &Transaction) -> Result<(), E> + Send + Sync + 'static,
    {
        self.lane
            .write_chunked(name, items, chunk_rows, cancel, chunk)
            .await
    }

    /// [`Db::write_chunked`] for synchronous code on a blocking thread.
    pub fn write_chunked_blocking<T, E, F>(
        &self,
        name: &'static str,
        items: &[T],
        chunk_rows: usize,
        cancel: &CancelFlag,
        chunk: F,
    ) -> Result<usize, ChunkedError<E>>
    where
        E: From<DbError> + std::fmt::Display,
        F: FnMut(&[T], &Transaction) -> Result<(), E>,
    {
        self.lane
            .write_chunked_blocking(name, items, chunk_rows, cancel, chunk)
    }

    /// Whether the database still answers: the writer lane is open, no
    /// write has held it past its `stuck_after`, and one read through a
    /// request connection works. The read waits at most [`HEALTH_WAIT`] for
    /// a connection, so a busy server answers well inside a health check's
    /// own limit; a busy read is not a fault. Writes nothing.
    pub async fn health(&self) -> Result<(), HealthFault> {
        let lane = self.lane.health();
        if lane.closed {
            return Err(HealthFault::LaneClosed);
        }
        if let Some((operation, held)) = lane.holder
            && held >= lane.stuck_after
        {
            return Err(HealthFault::Stuck { operation, held });
        }
        let probe = self
            .reads
            .read_within("db.health", HEALTH_WAIT, |connection| {
                connection
                    .query_row(sql::HEALTH_PROBE.text(), [], |row| row.get::<_, bool>(0))
                    .map_err(DbError::from)
            })
            .await;
        match probe {
            Ok(_) | Err(DbError::Busy { .. }) => Ok(()),
            Err(error) => Err(HealthFault::Unreadable(error)),
        }
    }

    /// Run a long-running read closure on the long read pool from async code,
    /// offloading to a blocking thread so async workers stay free.
    pub async fn read_long_async<R, E, F>(&self, name: &'static str, op: F) -> Result<R, E>
    where
        F: FnOnce(&Connection) -> Result<R, E> + Send + 'static,
        R: Send + 'static,
        E: From<DbError> + Send + 'static,
    {
        let answer = self.reads.read_long_erased(name, boxed_read(op)).await?;
        unboxed_read(name, answer)
    }

    /// Moves after each write that committed a changed row, so a listener
    /// can wait for the database to change instead of polling it. Closed
    /// once the lane has shut down.
    pub fn commits(&self) -> tokio::sync::watch::Receiver<u64> {
        self.lane.commits()
    }

    pub(crate) fn lane_id(&self) -> super::scope::LaneId {
        self.lane.database()
    }

    /// Register a callback to run on the writer thread right after the current
    /// write transaction commits and before the next write starts. Used to
    /// keep in-memory state in sync with committed rows; never runs when the
    /// write fails, rolls back, times out or panics, and is a no-op outside a
    /// write closure on this database.
    pub fn on_commit(&self, hook: impl FnOnce() + 'static) {
        super::scope::on_commit(self.lane_id(), hook);
    }

    /// Subscribe to post-commit wakeup notifications for `name` (emitted via
    /// [`super::notify_on_commit`]).
    pub fn topic(&self, name: &str) -> tokio::sync::watch::Receiver<u64> {
        let topics = self.lane.topic_wakeups();
        let mut map = topics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.entry(name.to_owned())
            .or_insert_with(|| tokio::sync::watch::channel(0).0)
            .subscribe()
    }

    /// Shared post-commit topic wakeup channels for this database.
    pub fn topic_wakeups(
        &self,
    ) -> Arc<std::sync::Mutex<std::collections::HashMap<String, tokio::sync::watch::Sender<u64>>>>
    {
        self.lane.topic_wakeups()
    }

    /// Shared per-job-kind wakeup channels for this database.
    pub(crate) fn job_wakes(
        &self,
    ) -> Arc<
        std::sync::Mutex<std::collections::HashMap<&'static str, tokio::sync::watch::Sender<u64>>>,
    > {
        self.lane.job_wakes()
    }
}
