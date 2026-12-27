//! Dedicated SQLite write connection, pragma setup, commit/rollback/update
//! hooks, progress-handler abort clock, and watch-thread tickers.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use rusqlite::{Connection, TransactionBehavior};

use super::policy::{Budget, Failure, Outcome, PROGRESS_OPS, WriteOp};
use crate::db::{
    error::{DbError, rusqlite_is_busy},
    scope::{self, LaneId},
    topics,
};

/// The handle of a lane's watch and relief threads. Stopping or dropping it
/// ends them.
#[derive(Debug)]
pub struct LaneWatch {
    tickers: Vec<Ticker>,
}

impl LaneWatch {
    pub(super) fn new(tickers: Vec<Ticker>) -> Self {
        Self { tickers }
    }

    /// Another thread that starts and stops with the watch.
    pub(crate) fn add(&mut self, ticker: Ticker) {
        self.tickers.push(ticker);
    }

    /// Stop the threads and wait for them. The watch thread is at most one
    /// pass of bookkeeping away from noticing, the relief thread at most one
    /// checkpoint pass, so call this from a thread that may block. That
    /// wait has no bound of its own: a pass stuck on a disk that does not
    /// answer holds it. The runtime's shutdown reclaims the WAL straight
    /// after and would be stuck on the same disk, so nothing waits here
    /// that would not wait there, and the process's own exit bound covers
    /// both.
    pub fn stop(self) {
        let (stops, threads): (Vec<_>, Vec<_>) = self
            .tickers
            .into_iter()
            .map(|ticker| (ticker.stop, ticker.thread))
            .unzip();
        drop(stops);
        for thread in threads {
            if thread.join().is_err() {
                tracing::error!("database watch thread did not stop cleanly");
            }
        }
    }
}

/// A thread that runs one pass over some shared state every tick, for as
/// long as that state is alive.
#[derive(Debug)]
pub(crate) struct Ticker {
    /// Never sent on: the thread ends when this is dropped.
    stop: mpsc::Sender<()>,
    thread: JoinHandle<()>,
}

impl Ticker {
    pub(crate) fn start<S: Send + Sync + 'static>(
        name: &'static str,
        tick: Duration,
        shared: &Arc<S>,
        pass: impl Fn(&Arc<S>) + Send + 'static,
    ) -> Result<Self, DbError> {
        let shared = Arc::downgrade(shared);
        let (stop, stopped) = mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(tick) {
                    let Some(shared) = shared.upgrade() else {
                        return;
                    };
                    // A pass can run a caller's code: it drops the closures
                    // of the writes it refuses. One that panics must not end
                    // the thread.
                    if catch_unwind(AssertUnwindSafe(|| pass(&shared))).is_err() {
                        tracing::error!(
                            thread = name,
                            "database watch pass panicked; it carries on"
                        );
                    }
                }
            })
            .map_err(DbError::Io)?;
        Ok(Self { stop, thread })
    }
}

/// Open a dedicated rusqlite connection with the canonical pragma set: WAL,
/// `synchronous=NORMAL`, foreign keys on, the 5 s busy timeout, and the
/// mmap, temp-store, cache and autocheckpoint sizes the read pools share
/// where a read uses them. Every read-write handle in the process goes
/// through here so none of them drifts from the factory's settings.
pub fn open_connection(path: &Path) -> Result<Connection, DbError> {
    let connection = Connection::open(path)?;
    apply_connection_pragmas(&connection)?;
    Ok(connection)
}

/// The canonical pragma set and busy timeout on one rusqlite connection,
/// for the rare handle not opened from a path (an in-memory test store).
pub fn apply_connection_pragmas(connection: &Connection) -> Result<(), DbError> {
    connection.busy_timeout(crate::db::BUSY_TIMEOUT)?;
    // Cache 2 MiB, matching the read pools. A 16 MiB writer cache stayed
    // resident after every 100k scan; 2 MiB keeps scan throughput identical.
    connection.execute_batch(&format!(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA foreign_keys=ON;
         PRAGMA mmap_size={mmap};
         PRAGMA temp_store=MEMORY;
         PRAGMA cache_size={cache};
         PRAGMA wal_autocheckpoint={checkpoint};
         PRAGMA journal_size_limit=67108864;",
        mmap = crate::db::MMAP_SIZE,
        cache = crate::db::CACHE_SIZE_KIB,
        checkpoint = crate::db::WAL_AUTOCHECKPOINT,
    ))?;
    Ok(())
}

/// Prepared statements the write connection keeps. A scan window runs a few
/// dozen distinct statements per file; rusqlite's default of 16 would
/// prepare most of them again for every file.
const STATEMENT_CACHE: usize = 128;

/// The write connection, the abort clock its progress handler reads and
/// the watch its commit and rollback hooks report to.
pub(super) struct WriterConnection {
    lane: LaneId,
    path: PathBuf,
    connection: Connection,
    clock: Arc<AbortClock>,
    watch: Arc<TxWatch>,
}

impl WriterConnection {
    pub(super) fn open(path: &Path, lane: LaneId) -> Result<Self, DbError> {
        let mut connection = open_connection(path)?;
        connection.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        let clock = Arc::new(AbortClock::new());
        let handler_clock = Arc::clone(&clock);
        connection.progress_handler(PROGRESS_OPS, Some(move || handler_clock.check()))?;
        // Verified against SQLite 3.46.0 (libsqlite3-sys 0.30.1, rusqlite
        // 0.32.1): a commit hook that refuses rolls back an autocommit
        // statement and a raw `COMMIT`, and a refused `RELEASE` at depth
        // zero leaves the connection out of autocommit, so the rollback
        // flag decides whether the transaction ended, not `is_autocommit()`
        // alone.
        let watch = Arc::new(TxWatch::default());
        let commit_watch = Arc::clone(&watch);
        connection.commit_hook(Some(move || commit_watch.refuses_commit()))?;
        let rollback_watch = Arc::clone(&watch);
        connection.rollback_hook(Some(move || rollback_watch.note_rollback()))?;
        connection.update_hook(Some(
            |_action: rusqlite::hooks::Action, db: &str, table: &str, _rowid: i64| {
                if db == "main"
                    && matches!(
                        table,
                        "catalog_playlists" | "catalog_playlist_tracks" | "catalog_smart_playlists"
                    )
                {
                    scope::notify_on_commit(topics::PLAYLISTS);
                }
            },
        ))?;
        Ok(Self {
            lane,
            path: path.to_owned(),
            connection,
            clock,
            watch,
        })
    }

    /// One turn, one transaction. The abort clock is armed for exactly the
    /// transaction; commit follows `Ok`, rollback follows anything else,
    /// a panic included.
    pub(super) fn transact(
        &mut self,
        budget: Budget,
        name: &'static str,
        durable: bool,
        op: &mut dyn WriteOp,
    ) -> Outcome {
        let started = Instant::now();
        if let Err(error) = self.start_in_autocommit() {
            return Outcome {
                value: Err(Failure::Connection(error)),
                changes: 0,
                elapsed: started.elapsed(),
                topics: Vec::new(),
            };
        }
        let before = self.connection.total_changes();
        let (clock, watch, lane) = (&self.clock, &self.watch, self.lane);
        let ran = if durable {
            // The guard is dropped when this arm ends or unwinds, after the
            // transaction inside it has committed or rolled back.
            match FullSync::set(&mut self.connection, name) {
                Ok(full) => {
                    run_transaction(&mut *full.connection, clock, budget.abort, watch, lane, op)
                }
                Err(error) => Err(Failure::Sql(error)),
            }
        } else {
            run_transaction(&mut self.connection, clock, budget.abort, watch, lane, op)
        };
        let (value, topics) = match ran {
            Ok(topics) => (Ok(()), topics),
            Err(error) => (Err(error), Vec::new()),
        };
        Outcome {
            value,
            changes: self.connection.total_changes().saturating_sub(before),
            elapsed: started.elapsed(),
            topics,
        }
    }

    /// A turn starts on a connection with no transaction open. One left
    /// open (a rollback that failed at the end of the last turn) is rolled
    /// back here, and if that fails too the connection is replaced.
    fn start_in_autocommit(&mut self) -> Result<(), DbError> {
        if self.connection.is_autocommit() {
            return Ok(());
        }
        let Err(error) = self.connection.execute_batch("ROLLBACK") else {
            tracing::warn!("write connection held an open transaction; rolled it back");
            // A durable turn whose rollback failed could not leave full sync
            // either. A durable turn sets it again right after this.
            if let Err(error) = self.connection.execute_batch("PRAGMA synchronous=NORMAL") {
                tracing::error!(
                    cause = short_cause(&error),
                    "write connection could not leave full sync; every commit syncs until it does"
                );
            }
            return Ok(());
        };
        tracing::error!(
            cause = short_cause(&error),
            "write connection could not roll back; opening a new one"
        );
        *self = Self::open(&self.path, self.lane)?;
        Ok(())
    }
}

/// The write connection at `synchronous=FULL` for one durable transaction.
/// Dropping it puts `NORMAL` back. SQLite refuses to change the level
/// inside a transaction (verified against SQLite 3.46.0), so both changes
/// happen outside the lane's `BEGIN` and commit.
struct FullSync<'a> {
    connection: &'a mut Connection,
    operation: &'static str,
}

impl<'a> FullSync<'a> {
    fn set(connection: &'a mut Connection, operation: &'static str) -> rusqlite::Result<Self> {
        connection.execute_batch("PRAGMA synchronous=FULL")?;
        Ok(Self {
            connection,
            operation,
        })
    }
}

impl Drop for FullSync<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.connection.execute_batch("PRAGMA synchronous=NORMAL") {
            tracing::error!(
                operation = self.operation,
                cause = short_cause(&error),
                "write connection could not leave full sync; every commit syncs until it does"
            );
        }
    }
}

/// Run the closure between the lane's `BEGIN IMMEDIATE` and the lane's
/// commit. The abort and the transaction's own fate are judged first:
/// either one discards what the closure returned.
fn run_transaction(
    connection: &mut Connection,
    clock: &AbortClock,
    abort_after: Duration,
    watch: &TxWatch,
    lane: LaneId,
    op: &mut dyn WriteOp,
) -> Result<Vec<&'static str>, Failure> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(Failure::Sql)?;
    // Armed after `BEGIN`: the budget counts the work, not the wait for the
    // file lock.
    let armed = clock.arm(abort_after);
    watch.begin();
    let (ok, hooks, topics) = {
        let mut inside = scope::enter_write(lane);
        let ok = op.run(&transaction);
        let (hooks, topics) = inside.take_commit_actions();
        (ok, hooks, topics)
    };
    if armed.fired() {
        return Err(Failure::TimedOut);
    }
    if watch.rolled_back() || transaction.is_autocommit() {
        return Err(Failure::Ended(op.error_text()));
    }
    if !ok {
        return Err(Failure::Op);
    }
    let _allowed = watch.allow_commit();
    transaction.commit().map_err(Failure::Sql)?;
    for hook in hooks {
        hook();
    }
    Ok(topics)
}

/// What the commit and rollback hooks on the write connection share with
/// the lane. The hooks run on whichever thread executes the statement.
#[derive(Default)]
struct TxWatch {
    /// True only while the lane issues its own commit.
    commit_allowed: AtomicBool,
    /// Set by any whole rollback since the lane's `BEGIN`. A rollback to a
    /// savepoint does not count.
    rolled_back: AtomicBool,
}

impl TxWatch {
    /// The commit hook's answer: true turns the commit into a rollback.
    fn refuses_commit(&self) -> bool {
        !self.commit_allowed.load(Ordering::Acquire)
    }

    fn note_rollback(&self) {
        self.rolled_back.store(true, Ordering::Release);
    }

    fn begin(&self) {
        self.rolled_back.store(false, Ordering::Release);
    }

    fn rolled_back(&self) -> bool {
        self.rolled_back.load(Ordering::Acquire)
    }

    /// Let the lane's commit through until the guard is dropped.
    fn allow_commit(&self) -> CommitAllowed<'_> {
        self.commit_allowed.store(true, Ordering::Release);
        CommitAllowed(self)
    }
}

struct CommitAllowed<'a>(&'a TxWatch);

impl Drop for CommitAllowed<'_> {
    fn drop(&mut self) {
        self.0.commit_allowed.store(false, Ordering::Release);
    }
}

/// Deadline the SQLite progress handler reads, on the monotonic clock so a
/// wall-clock step can neither abort a healthy write nor spare a stuck one.
struct AbortClock {
    epoch: Instant,
    /// Microseconds after `epoch`; `u64::MAX` while disarmed.
    deadline_micros: AtomicU64,
    /// True once the handler has aborted a statement in this transaction.
    fired: AtomicBool,
}

impl AbortClock {
    fn new() -> Self {
        Self {
            epoch: Instant::now(),
            deadline_micros: AtomicU64::new(u64::MAX),
            fired: AtomicBool::new(false),
        }
    }

    fn now_micros(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    /// Start the budget. The returned guard disarms the clock when dropped,
    /// on every way out of the transaction.
    fn arm(&self, budget: Duration) -> Armed<'_> {
        let budget = u64::try_from(budget.as_micros()).unwrap_or(u64::MAX);
        self.fired.store(false, Ordering::Release);
        self.deadline_micros
            .store(self.now_micros().saturating_add(budget), Ordering::Release);
        Armed(self)
    }

    /// The progress handler's answer: true aborts the running statement.
    fn check(&self) -> bool {
        let expired = self.now_micros() > self.deadline_micros.load(Ordering::Acquire);
        if expired {
            self.fired.store(true, Ordering::Release);
        }
        expired
    }
}

struct Armed<'a>(&'a AbortClock);

impl Armed<'_> {
    /// True if the abort has fired since the clock was armed.
    fn fired(&self) -> bool {
        self.0.fired.load(Ordering::Acquire)
    }
}

impl Drop for Armed<'_> {
    fn drop(&mut self) {
        self.0.deadline_micros.store(u64::MAX, Ordering::Release);
    }
}

/// Map a failed write to its typed error: interrupts become timeouts, lock
/// contention becomes retryable, the rest names the operation.
pub(super) fn map_write_error(name: &str, changes: u64, error: rusqlite::Error) -> DbError {
    if let rusqlite::Error::SqliteFailure(code, _) = &error
        && code.code == rusqlite::ffi::ErrorCode::OperationInterrupted
    {
        return DbError::TxTimeout {
            operation: name.to_owned(),
            changes,
        };
    }
    if rusqlite_is_busy(&error) {
        return DbError::Busy {
            operation: name.to_owned(),
        };
    }
    DbError::WriteFailed {
        operation: name.to_owned(),
        cause: short_cause(&error),
    }
}

/// One line of cause: the SQLite code plus its short message, truncated.
/// The message names schema objects (tables, constraints), never bound
/// values, and this text is logged only, never rendered to HTTP callers.
fn short_cause(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(code, message) => {
            let detail: String = message
                .as_deref()
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect();
            if detail.is_empty() {
                format!("sqlite error {code:?}")
            } else {
                format!("sqlite error {code:?}: {detail}")
            }
        }
        other => {
            let text = other.to_string();
            text.chars().take(120).collect()
        }
    }
}
