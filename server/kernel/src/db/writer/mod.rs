//! The writer lane: every write in the process takes a turn on one connection.
//!
//! SQLite serializes writers regardless, so this module makes the
//! serialization explicit and fair. Request-path writes wait in the
//! foreground queue, job writes in the background queue; while both are busy
//! the lane grants eight foreground turns, then one background turn, then
//! repeats. That is the v2 `PriorityWriteLock(foreground_burst=8)` rule; the
//! decision itself is the pure [`decide_lane`] function so the fairness test
//! pins it without threads.
//!
//! The lane owns the single write connection. A turn is a [`Turn`]: it holds
//! the connection for one `IMMEDIATE` transaction and, when dropped for any
//! reason, puts the connection back and hands the turn to the next waiter.
//! A blocking caller ([`WriteLane::write_blocking`]) receives its turn over
//! a channel and runs its closure on its own thread, so the closure may
//! borrow. An async caller's closure ([`WriteLane::write`]) is queued and
//! runs on the lane's own thread; the waiting future only receives the
//! answer. A turn therefore never depends on a runtime polling anything, and
//! the lane holds no runtime handle.
//!
//! The lane's mutex guards bookkeeping only and is never held while a
//! closure runs. A closure that panics rolls back and its turn passes on.
//! The lane's thread is not restarted: if it ever died, blocking writes
//! would carry on and every async write would answer `LaneClosed`.
//! Closures are synchronous (`FnOnce`, never `async`), so awaiting inside a
//! write transaction is unrepresentable: there is no async API on the write
//! path to await with.
//!
//! Nothing commits but the lane's own commit. A closure holds the
//! connection, so a raw `COMMIT` is within its reach, and when the abort
//! interrupts a writing statement SQLite rolls the whole transaction back
//! and returns to autocommit, where each later statement would commit alone.
//! A commit hook refuses every commit except the one the lane issues after
//! the closure returns, and a write whose transaction ended inside its
//! closure commits nothing, whatever the closure returned.
//!
//! Who waits and who is refused. A foreground write is refused with `Busy`
//! when 128 are already waiting, and again once it has waited 5 s for its
//! turn: a request does not wait for ever behind a stuck write. A background
//! write waits for its turn however long that takes; it is refused only past
//! 4,096 waiting, which means a producer is not awaiting its writes.
//!
//! A bulk write ([`Lane::Bulk`]) is a background write for fairness and
//! budget, and the one class the WAL can hold: while the checkpoint service
//! says the WAL is too large or stalled ([`WalHold`]), no bulk turn is
//! granted. Requests, job writes and durable writes carry on. The hold ends
//! by itself: while a bulk write is held, a relief thread runs a checkpoint
//! pass every second, and the pass that clears the state starts the held
//! writes. Shutdown lifts the hold.
//!
//! A durable write ([`WriteLane::write_durable`]) is a blocking write whose
//! commit is synced to disk before it returns. It keeps its place in the
//! queue it names but waits like a background write: neither the 128 bound
//! nor the 5 s limit applies to it.
//!
//! Each class has a time budget, enforced through the SQLite progress
//! handler: a foreground transaction is logged past 250 ms and aborted at
//! 2 s, a background one logged past 1 s and aborted at 5 s. The abort only
//! fires inside SQLite. For a closure stuck anywhere else there is the
//! [`LaneWatch`] thread, which the database runtime starts: once a second it
//! answers the foreground writes that have waited too long and names in the
//! log a write that has held the lane past twice its budget. Chunked bulk
//! work commits at most 500 rows at a time, each chunk its own turn, with a
//! cancellation check between chunks.

mod connection;
mod policy;
mod scheduler;

use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use rusqlite::Transaction;
use tokio::sync::{oneshot, watch};

use connection::{WriterConnection, map_write_error};
use policy::{
    Answer, AsyncWrite, AsyncWriteOp, Failure, Granted, Grantee, Outcome, SlotOp, TxError, WriteOp,
};
use scheduler::Shared;
#[allow(unused_imports)]
use scheduler::Turn;

use super::{
    error::{ChunkedError, DbError},
    scope::LaneId,
};

pub(crate) use connection::Ticker;
pub use connection::{LaneWatch, apply_connection_pragmas, open_connection};
pub(in crate::db) use policy::LaneHealth;
pub use policy::{
    BACKGROUND_CHUNK_ROWS, BACKGROUND_HARD_BUDGET, BACKGROUND_QUEUE_CAPACITY,
    BACKGROUND_SOFT_BUDGET, Budget, CancelFlag, Durable, DurableLane, FOREGROUND_BURST,
    FOREGROUND_HARD_BUDGET, FOREGROUND_QUEUE_CAPACITY, FOREGROUND_SOFT_BUDGET,
    FOREGROUND_WAIT_LIMIT, HOLDER_LOG_EVERY, Lane, LaneIdle, LaneLimits, ReliefPass, STUCK_AFTER,
    WAIT_BUCKET_BOUNDS_MS, WATCH_TICK, WaitTimes, WalHold, decide_lane,
};

/// The single writer. A cloneable handle over shared state; every write in
/// the process takes its turn through it. Only [`super::Db`] holds one, so
/// nothing outside this module reaches it.
#[derive(Clone)]
pub(in crate::db) struct WriteLane {
    pub(in crate::db) shared: Arc<Shared>,
}

impl std::fmt::Debug for WriteLane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteLane")
            .field("db_path", &self.shared.db_path)
            .finish_non_exhaustive()
    }
}

impl WriteLane {
    /// Open the writer on an existing database file with `limits`: the
    /// write connection with its pragmas set, and the thread that runs
    /// async writes. Needs no runtime.
    ///
    /// A lane opened here has no watch thread: until [`WriteLane::watch`] is
    /// started, a foreground write waits for its turn without limit and a
    /// stuck holder is not logged. The database runtime starts one for its
    /// lane, which is the only lane production opens. Nothing sets the WAL
    /// hold on a lane without a checkpoint service either.
    #[cfg(test)]
    pub fn open_with(db_path: &Path, limits: LaneLimits) -> Result<Self, DbError> {
        Self::open_limited(db_path, limits)
    }

    /// The writer with `limits`, as the runtime and the test handles open it.
    pub(crate) fn open_limited(db_path: &Path, limits: LaneLimits) -> Result<Self, DbError> {
        let id = LaneId::next();
        let connection = WriterConnection::open(db_path, id)?;
        let (runner, granted) = mpsc::channel();
        let runner_thread = std::thread::Builder::new()
            .name("droppedneedle-writer".to_owned())
            .spawn(move || run_async_writes(granted))
            .map_err(DbError::Io)?;
        Ok(Self {
            shared: Arc::new(Shared::new(
                id,
                db_path.to_owned(),
                limits,
                connection,
                runner,
                runner_thread,
            )),
        })
    }

    /// Database file this lane writes to.
    pub fn db_path(&self) -> &Path {
        &self.shared.db_path
    }

    /// Shared idle counters for the checkpoint TRUNCATE gate.
    pub fn idle_state(&self) -> Arc<LaneIdle> {
        Arc::clone(&self.shared.idle)
    }

    /// The hold on this lane's bulk writes, for the checkpoint service to
    /// set.
    pub fn wal_hold(&self) -> Arc<WalHold> {
        Arc::clone(&self.shared.hold)
    }

    /// Whether the lane is closed and which write holds the turn, read
    /// under the lane's lock for an instant.
    pub(in crate::db) fn health(&self) -> LaneHealth {
        self.shared.health()
    }

    /// Moves after each write that committed a changed row; closed once
    /// the lane has shut down.
    pub(crate) fn commits(&self) -> watch::Receiver<u64> {
        match self.shared.commits().as_ref() {
            Some(commits) => commits.subscribe(),
            None => watch::channel(0).1,
        }
    }

    /// The database this lane writes, as the per-thread record of open
    /// closures knows it.
    pub(crate) fn database(&self) -> LaneId {
        self.shared.id
    }

    /// Shared post-commit topic wakeup channels for this database.
    pub(crate) fn topic_wakeups(&self) -> Arc<Mutex<HashMap<String, watch::Sender<u64>>>> {
        Arc::clone(&self.shared.topics)
    }

    /// Shared per-job-kind wakeup channels for this database.
    pub(crate) fn job_wakes(&self) -> Arc<Mutex<HashMap<&'static str, watch::Sender<u64>>>> {
        Arc::clone(&self.shared.job_wakes)
    }

    /// How long admissions have waited for their turn so far.
    #[cfg(test)]
    pub fn wait_times(&self) -> WaitTimes {
        self.shared.wait_times()
    }

    /// One pass of the watch thread, on the calling thread.
    #[cfg(test)]
    pub(in crate::db) fn watch_pass(&self) {
        self.shared.watch_tick();
    }

    /// Start the watch for this lane: two threads that wake on real time,
    /// not a runtime's clock, so paused time in a test neither trips nor
    /// stalls them. They stop when the returned handle is stopped or
    /// dropped, or when the lane is gone.
    ///
    /// The watch thread answers the foreground writes that have waited too
    /// long and names a stuck holder. The relief thread calls `checkpoint`,
    /// one blocking checkpoint pass that returns its error if it failed and
    /// the oldest pooled read, once a tick while a bulk write is held by the
    /// WAL, and starts the held writes when the hold is off. Writes held for
    /// 30 s or more are counted in the log, at most every 30 s, with that
    /// error and that read. A pass takes as long as the checkpoint takes,
    /// which is why it has a thread of its own: it never delays the watch
    /// thread's answers.
    pub fn watch(
        &self,
        checkpoint: impl Fn() -> ReliefPass + Send + 'static,
    ) -> Result<LaneWatch, DbError> {
        let tick = self.shared.limits.watch_tick;
        let watch = Ticker::start("droppedneedle-db-watch", tick, &self.shared, |shared| {
            shared.watch_tick();
        })?;
        let relief = Ticker::start(
            "droppedneedle-db-relief",
            tick,
            &self.shared,
            move |shared| {
                shared.relief_tick(&checkpoint);
            },
        )?;
        Ok(LaneWatch::new(vec![watch, relief]))
    }

    /// Run one synchronous closure inside one `IMMEDIATE` transaction.
    ///
    /// The closure receives the transaction and returns a value; commit
    /// follows a returned `Ok` if the transaction is still the lane's,
    /// rollback follows `Err`, an abort or a panic.
    /// The closure is plain `FnOnce`: holding the lock across an await is
    /// impossible because there is nothing to await with. It is queued on
    /// the first poll and runs on the lane's thread when its turn comes,
    /// whether or not this future is still polled.
    ///
    /// A background write waits for its turn. A foreground write is answered
    /// `Busy` when the foreground queue is full, or when it has waited past
    /// the limit, in which case it never runs.
    ///
    /// The closure returns the caller's own error type `E`, which rolls the
    /// transaction back. The lane's own failures (`Busy`, `TxTimeout`,
    /// `TransactionEnded`, `NestedWrite`, `LaneClosed`, a panic) reach the
    /// caller through `E::from`. After `TxTimeout` or `TransactionEnded`
    /// whatever the closure returned is discarded.
    pub async fn write<R, E, F>(&self, lane: Lane, name: &'static str, op: F) -> Result<R, E>
    where
        F: FnOnce(&Transaction) -> Result<R, E> + Send + 'static,
        R: Send + 'static,
        E: From<DbError> + std::fmt::Display + Send + 'static,
    {
        self.write_queued(lane, name, None, op)
            .await
            .map_err(TxError::into_caller)
    }

    /// [`WriteLane::write`], for a chunk too: `cancel` is the flag of the
    /// chunked write it belongs to.
    async fn write_queued<R, E, F>(
        &self,
        lane: Lane,
        name: &'static str,
        cancel: Option<CancelFlag>,
        op: F,
    ) -> Result<R, TxError<E>>
    where
        F: FnOnce(&Transaction) -> Result<R, E> + Send + 'static,
        R: Send + 'static,
        E: std::fmt::Display + Send + 'static,
    {
        let done = self
            .write_queued_erased(lane, name, cancel, Box::new(SlotOp::new(op)))
            .await?;
        SlotOp::<R, E, F>::unbox(done, name)?.answer(name)
    }

    /// The queued write itself, compiled once for every closure. A write
    /// that ran and whose result stands hands its closure back.
    async fn write_queued_erased(
        &self,
        lane: Lane,
        name: &'static str,
        cancel: Option<CancelFlag>,
        op: Box<dyn AsyncWriteOp>,
    ) -> Result<Box<dyn AsyncWriteOp>, DbError> {
        let budget = self.shared.limits.budget(lane);
        let (reply, answer) = oneshot::channel::<Answer>();
        let write: AsyncWrite = Box::new(move |granted| {
            let answer = match granted {
                Ok(mut turn) => {
                    // The closure is moved in, so a panic drops it inside
                    // the catch; the turn stays out here.
                    let ran = catch_unwind(AssertUnwindSafe(|| {
                        let mut op = op;
                        let outcome = turn.transact(lane, budget, name, false, &mut *op);
                        (outcome, op)
                    }));
                    // The turn goes back before the caller hears, so a
                    // caller that was just answered finds the lane idle.
                    drop(turn);
                    match ran {
                        Ok((outcome, op)) => Answer::Ran(outcome, op),
                        Err(_) => {
                            tracing::error!(
                                operation = name,
                                "write closure panicked; rolled back"
                            );
                            Answer::Panicked
                        }
                    }
                }
                Err(refused) => Answer::Refused(refused),
            };
            if let Err(unheard) = reply.send(answer)
                && catch_unwind(AssertUnwindSafe(move || drop(unheard))).is_err()
            {
                tracing::error!(
                    operation = name,
                    "dropping an unheard write result panicked"
                );
            }
        });
        self.shared
            .enqueue(lane, name, false, cancel, Grantee::Async(write))?;
        match answer.await {
            Ok(Answer::Ran(outcome, op)) => finish(name, outcome).map(|()| op),
            Ok(Answer::Panicked) => Err(DbError::WriteFailed {
                operation: name.to_owned(),
                cause: "the write closure panicked".to_owned(),
            }),
            Ok(Answer::Refused(refused)) => Err(refused.into_error(name)),
            Err(_) => Err(DbError::LaneClosed),
        }
    }

    /// [`WriteLane::write`] for synchronous code: wait for the turn on the
    /// calling thread and run the closure there, so it may borrow from the
    /// caller. A panic in the closure rolls back, passes the turn on and
    /// continues up the caller's thread.
    ///
    /// This parks the calling thread until its turn. Call it from a blocking
    /// thread, not from async code. Inside a write closure on this lane it
    /// is refused with `NestedWrite`; a closure that hands the write to
    /// another thread and waits for it is not seen, and hangs the lane.
    pub fn write_blocking<R, E, F>(&self, lane: Lane, name: &'static str, op: F) -> Result<R, E>
    where
        F: FnOnce(&Transaction) -> Result<R, E>,
        E: From<DbError> + std::fmt::Display,
    {
        self.write_parked(lane, name, false, None, op)
            .map_err(TxError::into_caller)
    }

    /// [`WriteLane::write_blocking`] whose commit is on disk before it
    /// returns. The connection runs at `synchronous=FULL` for this one
    /// transaction and goes back to `NORMAL` before the turn passes on, also
    /// when the closure fails or panics.
    ///
    /// The guarantee: when this returns `Ok` after changing at least one
    /// row, that commit and every commit before it have been synced to the
    /// WAL. It has two edges. A call that changes nothing writes no frame
    /// and syncs nothing, so it is not a barrier for earlier commits. And if
    /// the connection cannot be put back to `NORMAL`, it stays at `FULL`,
    /// which is the safe side, and the failure is logged.
    ///
    /// Each call costs one sync while the lane is held, so this is for rows
    /// that must outlive a power cut (a journal row before the file move it
    /// describes) and nothing else. The closure receives the transaction as
    /// a [`Durable`], which code that must only write durably asks for.
    ///
    /// A durable write is never answered `Busy` for waiting too long: it
    /// waits for its turn like a background write, in the queue `lane`
    /// names. The turn is never refused, but the write can still hear
    /// `Busy`: from the file lock at `BEGIN` while another connection
    /// writes, and past 4,096 durable writes waiting. Once shutdown starts,
    /// every new durable call is refused `LaneClosed` at once, and one
    /// still parked when shutdown gives up hears the same; a caller between
    /// two journal steps treats either as "stop here and recover at the
    /// next start".
    ///
    /// A durable write is never held by the WAL, so its lane has no bulk
    /// class.
    ///
    /// The time budget covers less of this write than of an ordinary one.
    /// Setting the pragma and `BEGIN` run before the abort clock starts. The
    /// sync at `COMMIT` runs inside it but cannot be interrupted, so a write
    /// stuck on a disk that does not answer is not aborted: it shows only in
    /// the log line that names a write holding the lane past twice its
    /// budget.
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
        self.write_parked(lane.into(), name, true, None, |tx| op(&Durable::new(tx)))
            .map_err(TxError::into_caller)
    }

    /// Wait for the turn on the calling thread and run the closure there.
    /// The closure and its result stay on this stack.
    fn write_parked<R, E, F>(
        &self,
        lane: Lane,
        name: &'static str,
        durable: bool,
        cancel: Option<CancelFlag>,
        op: F,
    ) -> Result<R, TxError<E>>
    where
        F: FnOnce(&Transaction) -> Result<R, E>,
        E: std::fmt::Display,
    {
        let mut slot = SlotOp::new(op);
        self.write_parked_erased(lane, name, durable, cancel, &mut slot)?;
        slot.answer(name)
    }

    /// The parked write itself, compiled once for every closure. `Ok` when
    /// the closure's own result stands.
    fn write_parked_erased(
        &self,
        lane: Lane,
        name: &'static str,
        durable: bool,
        cancel: Option<CancelFlag>,
        op: &mut dyn WriteOp,
    ) -> Result<(), DbError> {
        let budget = self.shared.limits.budget(lane);
        let (parked, granted) = mpsc::channel();
        self.shared
            .enqueue(lane, name, durable, cancel, Grantee::Blocking(parked))?;
        let mut turn = match granted.recv() {
            Ok(Ok(turn)) => turn,
            Ok(Err(refused)) => return Err(refused.into_error(name)),
            Err(_) => return Err(DbError::LaneClosed),
        };
        let outcome = turn.transact(lane, budget, name, durable, op);
        drop(turn);
        finish(name, outcome)
    }

    /// Commit `items` in chunks of at most 500 rows. Each chunk is one bulk
    /// turn, so requests and job writes get in between, and while the WAL
    /// hold is on the next chunk waits: a long bulk job stops at a chunk
    /// boundary, never inside a transaction. Returns the rows committed.
    ///
    /// Each chunk commits on its own and the lane never undoes one, so any
    /// prefix of the chunks may be all that lands. A write that stops short
    /// answers [`ChunkedError`] with the rows that committed: `Failed` when
    /// a chunk failed and rolled back, `Cancelled` when the flag stopped it.
    ///
    /// A tripped flag lets the chunk that is running commit and stops the
    /// write there with `Cancelled`. The flag is read before each chunk is
    /// queued and again when its turn comes. A chunk that is waiting, behind
    /// the WAL hold or behind other writes, is not left to wait it out: on a
    /// lane with a watch, which the database runtime's lane has, the relief
    /// thread takes a cancelled chunk out of the queue within a tick (a
    /// second) and the write returns `Cancelled` without that chunk having
    /// run.
    ///
    /// Dropping the future instead of tripping the flag gets no answer: the
    /// chunk in flight still runs to commit or rollback and no later chunk
    /// starts. A caller that needs the count trips the flag and awaits.
    pub async fn write_chunked<T, E, F>(
        &self,
        name: &'static str,
        mut items: Vec<T>,
        chunk_rows: usize,
        cancel: &CancelFlag,
        chunk: F,
    ) -> Result<usize, ChunkedError<E>>
    where
        T: Send + 'static,
        E: From<DbError> + std::fmt::Display + Send + 'static,
        F: Fn(&[T], &Transaction) -> Result<(), E> + Send + Sync + 'static,
    {
        let chunk = Arc::new(chunk);
        let width = chunk_rows.clamp(1, BACKGROUND_CHUNK_ROWS);
        let mut committed = 0;
        while !items.is_empty() {
            if cancel.is_cancelled() {
                return Err(ChunkedError::Cancelled { rows: committed });
            }
            let take = width.min(items.len());
            let owned: Vec<T> = items.drain(..take).collect();
            let total = owned.len();
            let writer = Arc::clone(&chunk);
            let stop = cancel.clone();
            let ran = self
                .write_queued(Lane::Bulk, name, Some(cancel.clone()), move |tx| {
                    if stop.is_cancelled() {
                        return Ok(false);
                    }
                    writer(&owned, tx)?;
                    Ok(true)
                })
                .await;
            chunk_answer(ran, committed)?;
            committed += total;
        }
        Ok(committed)
    }

    /// [`WriteLane::write_chunked`] for synchronous code: each chunk waits
    /// for its turn on the calling thread and runs there, so `items` and the
    /// closure may borrow from the caller. Call it from a blocking thread.
    pub fn write_chunked_blocking<T, E, F>(
        &self,
        name: &'static str,
        items: &[T],
        chunk_rows: usize,
        cancel: &CancelFlag,
        mut chunk: F,
    ) -> Result<usize, ChunkedError<E>>
    where
        E: From<DbError> + std::fmt::Display,
        F: FnMut(&[T], &Transaction) -> Result<(), E>,
    {
        let width = chunk_rows.clamp(1, BACKGROUND_CHUNK_ROWS);
        let mut committed = 0;
        for rows in items.chunks(width) {
            if cancel.is_cancelled() {
                return Err(ChunkedError::Cancelled { rows: committed });
            }
            let ran = self.write_parked(Lane::Bulk, name, false, Some(cancel.clone()), |tx| {
                if cancel.is_cancelled() {
                    return Ok(false);
                }
                chunk(rows, tx)?;
                Ok(true)
            });
            chunk_answer(ran, committed)?;
            committed += rows.len();
        }
        Ok(committed)
    }

    /// Drain and stop: refuse new writes, let queued ones finish for up to
    /// `grace`, then close the connection and join the lane's thread. A
    /// write that still holds the lane at the bound is named in the log and
    /// left to end by itself; the writes queued behind it are answered
    /// `LaneClosed`. A later call returns at once when an earlier one gave
    /// up on a write that is still running; otherwise it drains again,
    /// waiting with the first while that one is still draining.
    pub async fn shutdown(&self, grace: Duration) {
        let shared = Arc::clone(&self.shared);
        let closed = tokio::task::spawn_blocking(move || shared.close(grace)).await;
        if !matches!(closed, Ok(true)) {
            tracing::error!("writer thread did not stop cleanly");
        }
    }
}

/// The lane's thread: run each granted async write. The write drops its
/// turn itself, which passes the lane on.
fn run_async_writes(granted: mpsc::Receiver<Granted>) {
    for Granted { write, turn } in granted {
        write(Ok(turn));
    }
}

/// What one chunk's write means for the chunked write: carry on after a
/// chunk that committed, or stop with the rows committed before it. A chunk
/// that saw the flag commits nothing and is not counted.
fn chunk_answer<E: From<DbError>>(
    ran: Result<bool, TxError<E>>,
    rows: usize,
) -> Result<(), ChunkedError<E>> {
    match ran {
        Ok(true) => Ok(()),
        Ok(false) | Err(TxError::Lane(DbError::Cancelled { .. })) => {
            Err(ChunkedError::Cancelled { rows })
        }
        Err(error) => Err(ChunkedError::Failed {
            rows,
            error: error.into_caller(),
        }),
    }
}

/// Map one transaction's outcome for its caller: `Ok` when the closure's
/// own result stands (it committed, or the closure's error rolled it back),
/// else the lane's failure, which discards whatever the closure returned.
fn finish(name: &'static str, outcome: Outcome) -> Result<(), DbError> {
    let lane = match outcome.value {
        Ok(()) | Err(Failure::Op) => return Ok(()),
        Err(Failure::TimedOut) => DbError::TxTimeout {
            operation: name.to_owned(),
            changes: outcome.changes,
        },
        Err(Failure::Ended(_)) => DbError::TransactionEnded {
            operation: name.to_owned(),
        },
        Err(Failure::Connection(error)) => error,
        Err(Failure::Sql(error)) => map_write_error(name, outcome.changes, error),
    };
    Err(lane)
}
