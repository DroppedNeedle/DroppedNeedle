//! Writer lane fairness policy, queue bounds, budgets, and internal
//! transaction-erasure vocabulary.

use std::{
    any::Any,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use rusqlite::Transaction;

use super::scheduler::Turn;
use crate::db::{error::DbError, read_pool::OldestRead};

/// Foreground admissions granted before one background admission while both
/// lanes are busy. The v2 `foreground_burst=8` value, unchanged.
pub const FOREGROUND_BURST: u32 = 8;
/// Foreground writes that may wait at once. Past this, a write fails fast
/// with `Busy` (HTTP 503 with `Retry-After` at the handler layer): a request
/// is better told to retry than parked behind 128 others.
pub const FOREGROUND_QUEUE_CAPACITY: usize = 128;
/// Writes that may wait at once in each class that waits for its turn: job
/// writes, bulk writes and durable writes, each counted on its own. A
/// producer that awaits its writes has one outstanding, so this is only
/// reached by one that spawns writes without awaiting them; it then fails
/// loudly instead of growing memory without bound. Counting per class means
/// a backlog of held bulk writes cannot get a job's state write or a journal
/// write refused.
pub const BACKGROUND_QUEUE_CAPACITY: usize = 4_096;
/// Foreground transactions slower than this log a warning with their name.
/// A request-path write is a handful of rows; a quarter of a second means
/// something is wrong with it.
pub const FOREGROUND_SOFT_BUDGET: Duration = Duration::from_millis(250);
/// Hard abort for a foreground transaction, enforced by the SQLite progress
/// handler. Well under the 5 s busy horizon, so one runaway request cannot
/// push the requests waiting behind it past their own limit.
pub const FOREGROUND_HARD_BUDGET: Duration = Duration::from_secs(2);
/// Background transactions slower than this log a warning with their name.
/// Job writes carry more rows than a request does; past a second they hold
/// requests up for long enough to notice.
pub const BACKGROUND_SOFT_BUDGET: Duration = Duration::from_secs(1);
/// Hard abort for a background transaction. The busy horizon: a request
/// never waits behind one job write for longer than it could wait on a lock.
/// A write that cannot fit is chunked.
pub const BACKGROUND_HARD_BUDGET: Duration = Duration::from_secs(5);
/// How long a foreground write waits for its turn before it is answered
/// `Busy`. The busy horizon again: what a request already gets when another
/// connection holds the file lock that long.
pub const FOREGROUND_WAIT_LIMIT: Duration = Duration::from_secs(5);
/// How often the watch thread wakes. A second keeps the `Busy` answer within
/// a second of the limit and costs nothing while the lane is idle.
pub const WATCH_TICK: Duration = Duration::from_secs(1);
/// How often a write that still holds the lane is named in the log again.
pub const HOLDER_LOG_EVERY: Duration = Duration::from_secs(30);
/// A write holding the lane this long is stuck, and the health check fails.
/// Writes abort within seconds and bulk work is chunked, so only a commit
/// on a disk that stopped answering holds the lane this long.
pub const STUCK_AFTER: Duration = Duration::from_secs(120);
/// Progress-handler granularity: the abort check runs every 10k VM ops.
pub(super) const PROGRESS_OPS: std::os::raw::c_int = 10_000;
/// Largest chunk a bulk write commits at once.
pub const BACKGROUND_CHUNK_ROWS: usize = 500;
/// Upper bounds, in milliseconds, of the buckets [`WaitTimes`] counts into.
/// 250 ms is the wait the architecture's trip condition is stated against.
pub const WAIT_BUCKET_BOUNDS_MS: [u64; 7] = [1, 5, 25, 100, 250, 1_000, 5_000];

/// The class of a write: which queue it waits in and what may hold it back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// Request path. Never held by the WAL, never starved by jobs.
    Foreground,
    /// Job state: lease heartbeats, transitions, outbox rows, the download
    /// journal. Yields to foreground bursts and is never held by the WAL.
    Background,
    /// Many rows at once: the chunked writes. Shares the background side of
    /// the fairness rule and the background budget, and is the one class
    /// that waits while the WAL is too large or stalled.
    Bulk,
}

/// The class of a durable write. A durable write is never held by the WAL,
/// so it has no bulk class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurableLane {
    /// Request path.
    Foreground,
    /// Job state.
    Background,
}

/// The transaction of a durable write: its commit is synced to disk before
/// [`super::WriteLane::write_durable`] returns. Only the lane makes one, so
/// code that takes `&Durable` runs only inside a durable write, and a row such
/// code writes cannot be written by an ordinary one. It derefs to the
/// transaction for everything else.
pub struct Durable<'a> {
    tx: &'a Transaction<'a>,
}

impl<'a> Durable<'a> {
    pub(super) fn new(tx: &'a Transaction<'a>) -> Self {
        Self { tx }
    }
}

impl<'a> std::ops::Deref for Durable<'a> {
    type Target = Transaction<'a>;

    fn deref(&self) -> &Transaction<'a> {
        self.tx
    }
}

impl From<DurableLane> for Lane {
    fn from(lane: DurableLane) -> Self {
        match lane {
            DurableLane::Foreground => Self::Foreground,
            DurableLane::Background => Self::Background,
        }
    }
}

impl Lane {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Foreground => "foreground",
            Self::Background => "background",
            Self::Bulk => "bulk",
        }
    }
}

/// Whether bulk writes are held back because the WAL cannot shrink. The
/// checkpoint service sets it after every pass that did not fail; the lane
/// reads it each time it picks the next write.
#[derive(Debug, Default)]
pub struct WalHold {
    on: AtomicBool,
}

impl WalHold {
    /// True while bulk writes must wait.
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    pub(crate) fn set(&self, on: bool) {
        self.on.store(on, Ordering::Release);
    }
}

/// What one relief pass tells the lane, for its line about held writes.
#[derive(Debug, Default)]
pub struct ReliefPass {
    /// The checkpoint's error, if the pass failed.
    pub error: Option<String>,
    /// The pooled read that has been open longest: an open read is what
    /// keeps the WAL from shrinking.
    pub oldest_read: Option<OldestRead>,
}

/// What a waiting write counts as against the queue bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Class {
    /// An ordinary foreground write: the only class refused at 128.
    Request,
    /// An ordinary background write.
    Job,
    /// A bulk write.
    Bulk,
    /// A durable write, in either queue.
    Durable,
}

impl Class {
    pub(super) const COUNT: usize = 4;

    pub(super) fn of(lane: Lane, durable: bool) -> Self {
        match lane {
            _ if durable => Self::Durable,
            Lane::Foreground => Self::Request,
            Lane::Background => Self::Job,
            Lane::Bulk => Self::Bulk,
        }
    }

    pub(super) fn capacity(self) -> usize {
        match self {
            Self::Request => FOREGROUND_QUEUE_CAPACITY,
            Self::Job | Self::Bulk | Self::Durable => BACKGROUND_QUEUE_CAPACITY,
        }
    }
}

/// The time one class of write may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// A transaction slower than this is logged.
    pub warn: Duration,
    /// A transaction still running SQL at this point is aborted.
    pub abort: Duration,
}

/// The lane's time limits. Production runs on the defaults, which are the
/// constants above; these are not settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneLimits {
    /// Budget of a foreground transaction.
    pub foreground: Budget,
    /// Budget of a background transaction.
    pub background: Budget,
    /// How long a foreground write waits for its turn before `Busy`.
    pub foreground_wait: Duration,
    /// How often the watch thread wakes.
    pub watch_tick: Duration,
    /// How long one write may hold the lane before the health check fails.
    pub stuck_after: Duration,
}

impl Default for LaneLimits {
    fn default() -> Self {
        Self {
            foreground: Budget {
                warn: FOREGROUND_SOFT_BUDGET,
                abort: FOREGROUND_HARD_BUDGET,
            },
            background: Budget {
                warn: BACKGROUND_SOFT_BUDGET,
                abort: BACKGROUND_HARD_BUDGET,
            },
            foreground_wait: FOREGROUND_WAIT_LIMIT,
            watch_tick: WATCH_TICK,
            stuck_after: STUCK_AFTER,
        }
    }
}

impl LaneLimits {
    pub(super) fn budget(&self, lane: Lane) -> Budget {
        match lane {
            Lane::Foreground => self.foreground,
            Lane::Background | Lane::Bulk => self.background,
        }
    }
}

/// Pure fairness step, mirroring `PriorityWriteLock.acquire`.
///
/// `bg_fresh` is true when the background lane went from empty to busy since
/// the last decision; like v2, a newly arrived background waiter resets the
/// burst counter instead of cutting the line. Returns the lane to admit, if
/// any, and the updated burst counter.
pub fn decide_lane(
    fg_pending: bool,
    bg_pending: bool,
    grants: u32,
    bg_fresh: bool,
) -> (Option<Lane>, u32) {
    let grants = if bg_fresh { 0 } else { grants };
    if fg_pending && (!bg_pending || grants < FOREGROUND_BURST) {
        (Some(Lane::Foreground), grants.saturating_add(1))
    } else if bg_pending && (!fg_pending || grants >= FOREGROUND_BURST) {
        (Some(Lane::Background), 0)
    } else {
        (None, grants)
    }
}

/// Shared liveness counters the checkpoint gate reads without taking the
/// lane's mutex.
#[derive(Debug, Default)]
pub struct LaneIdle {
    pub(super) queued: AtomicUsize,
    pub(super) active: AtomicBool,
}

impl LaneIdle {
    /// True when no admission is queued or running.
    pub fn is_idle(&self) -> bool {
        self.queued.load(Ordering::Acquire) == 0 && !self.active.load(Ordering::Acquire)
    }

    /// Writes waiting for a turn.
    pub fn queued(&self) -> usize {
        self.queued.load(Ordering::Acquire)
    }
}

/// How long writes waited for their turn since the lane opened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WaitTimes {
    /// Turns granted.
    pub admissions: u64,
    /// Foreground writes answered `Busy` after waiting past their limit.
    pub refused: u64,
    /// The longest any write waited, granted or refused.
    pub longest: Duration,
    /// Admissions per bucket of [`WAIT_BUCKET_BOUNDS_MS`]; the last entry
    /// counts waits past the largest bound.
    pub buckets: [u64; WAIT_BUCKET_BOUNDS_MS.len() + 1],
}

impl WaitTimes {
    pub(super) fn record(&mut self, waited: Duration) {
        self.admissions += 1;
        self.longest = self.longest.max(waited);
        let bucket = WAIT_BUCKET_BOUNDS_MS
            .iter()
            .position(|bound| waited <= Duration::from_millis(*bound))
            .unwrap_or(WAIT_BUCKET_BOUNDS_MS.len());
        self.buckets[bucket] += 1;
    }

    /// A write that waited `waited` and was answered `Busy`: counted apart
    /// from the turns, and in the longest wait.
    pub(super) fn record_refused(&mut self, waited: Duration) {
        self.refused += 1;
        self.longest = self.longest.max(waited);
    }
}

/// What one transaction did, before its failure is mapped for the caller.
/// The closure's own value or error stays in its [`WriteOp`].
pub(super) struct Outcome {
    pub(super) value: Result<(), Failure>,
    pub(super) changes: u64,
    pub(super) elapsed: Duration,
    pub(super) topics: Vec<&'static str>,
}

/// Why a transaction committed nothing.
pub(super) enum Failure {
    /// The closure returned its own error, which its [`WriteOp`] holds.
    Op,
    /// `BEGIN`, the lane's commit or the durable pragma failed.
    Sql(rusqlite::Error),
    /// The abort fired while the closure ran.
    TimedOut,
    /// The transaction ended inside the closure. Carries the closure's own
    /// error, if it returned one.
    Ended(Option<String>),
    /// The connection could not be made ready for the turn.
    Connection(DbError),
}

/// Why a queued write was answered without a turn.
#[derive(Debug, Clone, Copy)]
pub(super) enum Refused {
    /// A foreground write waited past its limit.
    Busy,
    /// Shutdown gave up before the write's turn came.
    Closed,
    /// A chunk's flag tripped while the chunk waited.
    Cancelled,
}

impl Refused {
    pub(super) fn into_error(self, name: &'static str) -> DbError {
        match self {
            Self::Busy => DbError::Busy {
                operation: name.to_owned(),
            },
            Self::Closed => DbError::LaneClosed,
            // The chunked write that hears this answers with the rows it
            // committed.
            Self::Cancelled => DbError::Cancelled {
                operation: name.to_owned(),
                chunks: 0,
            },
        }
    }
}

/// Why a write failed, kept typed inside the lane so a chunked write can
/// tell a cancelled chunk from a failed one. Callers get `E`.
pub(super) enum TxError<E> {
    /// The lane's own failure.
    Lane(DbError),
    /// The closure's own error.
    Op(E),
}

impl<E: From<DbError>> TxError<E> {
    pub(super) fn into_caller(self) -> E {
        match self {
            Self::Lane(error) => E::from(error),
            Self::Op(error) => error,
        }
    }
}

impl<E> From<DbError> for TxError<E> {
    fn from(error: DbError) -> Self {
        Self::Lane(error)
    }
}

/// A write closure and the slot its result goes in, seen without their
/// types. [`SlotOp`] is the one implementation: the trait is there so the
/// queue and the transaction code compile once for every caller instead of
/// once per closure.
pub(super) trait WriteOp {
    /// Run the closure on `tx` and keep what it returned. True if it
    /// returned `Ok`. A second call runs nothing and answers false.
    fn run(&mut self, tx: &Transaction) -> bool;

    /// The closure's own error as text, if it returned one. Formatted only
    /// when asked, for the log line of a transaction that ended inside it.
    fn error_text(&self) -> Option<String>;
}

/// A [`WriteOp`] that can be queued for the lane's thread and handed back
/// to its caller. [`SlotOp`] is the one implementation: the trait gives
/// the boxed write back as `Any`, so the caller can take its result out.
pub(super) trait AsyncWriteOp: WriteOp + Send {
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send>;
}

/// One write closure and, once it has run, what it returned.
pub(super) struct SlotOp<R, E, F> {
    op: Option<F>,
    result: Option<Result<R, E>>,
}

impl<R, E, F> SlotOp<R, E, F> {
    pub(super) fn new(op: F) -> Self {
        Self {
            op: Some(op),
            result: None,
        }
    }

    /// What the closure returned, once [`super::finish`] has said it stands: a
    /// value that committed, or its own error, which rolled back.
    pub(super) fn answer(self, name: &'static str) -> Result<R, TxError<E>> {
        match self.result {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(TxError::Op(error)),
            None => Err(TxError::Lane(lost_result(name))),
        }
    }
}

impl<R: 'static, E: 'static, F: 'static> SlotOp<R, E, F> {
    /// The slot back out of the box the lane's thread returned.
    pub(super) fn unbox(done: Box<dyn AsyncWriteOp>, name: &'static str) -> Result<Self, DbError> {
        done.into_any()
            .downcast::<Self>()
            .map(|slot| *slot)
            .map_err(|_| lost_result(name))
    }
}

impl<R, E, F> WriteOp for SlotOp<R, E, F>
where
    E: std::fmt::Display,
    F: FnOnce(&Transaction) -> Result<R, E>,
{
    fn run(&mut self, tx: &Transaction) -> bool {
        let Some(op) = self.op.take() else {
            return false;
        };
        let result = op(tx);
        let ok = result.is_ok();
        self.result = Some(result);
        ok
    }

    fn error_text(&self) -> Option<String> {
        match &self.result {
            Some(Err(error)) => Some(error.to_string()),
            _ => None,
        }
    }
}

impl<R, E, F> AsyncWriteOp for SlotOp<R, E, F>
where
    R: Send + 'static,
    E: std::fmt::Display + Send + 'static,
    F: FnOnce(&Transaction) -> Result<R, E> + Send + 'static,
{
    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }
}

/// A write whose closure ran but whose result did not come back. Only a
/// [`SlotOp`] is ever queued and it is always run, so this does not happen.
fn lost_result(name: &'static str) -> DbError {
    tracing::error!(operation = name, "write closure left no result");
    DbError::WriteFailed {
        operation: name.to_owned(),
        cause: "the write closure left no result".to_owned(),
    }
}

/// What a queued async write tells its caller. A write that ran hands its
/// closure back with the result in it.
pub(super) enum Answer {
    Ran(Outcome, Box<dyn AsyncWriteOp>),
    Panicked,
    Refused(Refused),
}

/// A queued async write: given a turn it runs its transaction, and either
/// way it answers its caller.
pub(super) type AsyncWrite = Box<dyn FnOnce(Result<Turn, Refused>) + Send>;

/// Who a turn goes to.
pub(super) enum Grantee {
    /// A caller parked in `write_blocking`, which runs its own closure.
    Blocking(mpsc::Sender<Result<Turn, Refused>>),
    /// A boxed async write, which the lane's thread runs.
    Async(AsyncWrite),
}

pub(super) struct Waiter {
    pub(super) name: &'static str,
    pub(super) lane: Lane,
    pub(super) queued_at: Instant,
    /// A durable write. It is never answered `Busy` for waiting too long:
    /// its caller may be between two steps of a publish.
    pub(super) durable: bool,
    /// The flag of the chunked write this is a chunk of. Once it trips the
    /// relief thread answers the waiter instead of leaving it to wait out a
    /// hold that may last as long as a reader does.
    pub(super) cancel: Option<CancelFlag>,
    pub(super) grantee: Grantee,
}

impl Waiter {
    pub(super) fn class(&self) -> Class {
        Class::of(self.lane, self.durable)
    }

    /// Answer the caller without a turn. Runs the caller's own code (it
    /// drops the write closure), so never call it with the lane's mutex held.
    fn refuse(self, why: Refused) {
        match self.grantee {
            Grantee::Blocking(parked) => {
                let _ = parked.send(Err(why));
            }
            Grantee::Async(write) => write(Err(why)),
        }
    }
}

/// Answer each waiter without a turn. Refusing one drops its closure, which
/// runs the caller's code; one that panics is logged and the rest are still
/// answered, each with `why`.
pub(super) fn refuse_all(waiters: impl IntoIterator<Item = Waiter>, why: Refused) {
    for waiter in waiters {
        let operation = waiter.name;
        if catch_unwind(AssertUnwindSafe(|| waiter.refuse(why))).is_err() {
            tracing::error!(
                operation,
                "refusing a queued write panicked; the others are still answered"
            );
        }
    }
}

/// The write that holds the turn.
pub(super) struct Holder {
    pub(super) name: &'static str,
    pub(super) lane: Lane,
    pub(super) since: Instant,
    /// When the watch thread last named it in the log.
    pub(super) logged_at: Option<Instant>,
}

/// The lane as the health check reads it.
#[derive(Debug, Clone, Copy)]
pub(in crate::db) struct LaneHealth {
    /// The lane takes no more writes: it shut down, or the thread that runs
    /// async writes has ended.
    pub closed: bool,
    /// The write holding the turn and how long it has held it.
    pub holder: Option<(&'static str, Duration)>,
    /// How long a write may hold the turn before it counts as stuck.
    pub stuck_after: Duration,
}

/// An async write and the turn it was granted, on its way to the lane's
/// thread.
pub(super) struct Granted {
    pub(super) write: AsyncWrite,
    pub(super) turn: Turn,
}

/// Cooperative stop flag for chunked bulk writes and backups.
/// Cloneable so a flag can cross into blocking tasks; clones share one trip.
#[derive(Debug, Default, Clone)]
pub struct CancelFlag {
    stop: Arc<AtomicBool>,
}

impl CancelFlag {
    /// A flag that never trips, for tests and one-shot jobs.
    pub fn never() -> Self {
        Self::default()
    }

    /// Trip the flag; the running chunk commits, then the write stops.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With both lanes busy the foreground gets eight grants, then the
    /// background one; a lone lane drains; a fresh background waiter
    /// resets the burst as v1 did.
    #[test]
    fn decide_lane_cases() {
        for (label, fg, bg, grants, fresh, expected) in [
            (
                "lone foreground",
                true,
                false,
                40,
                false,
                (Some(Lane::Foreground), 41),
            ),
            (
                "lone background",
                false,
                true,
                40,
                false,
                (Some(Lane::Background), 0),
            ),
            ("nobody waiting", false, false, 7, false, (None, 7)),
            (
                "fresh background waiter",
                true,
                true,
                8,
                true,
                (Some(Lane::Foreground), 1),
            ),
            (
                "burst spent",
                true,
                true,
                8,
                false,
                (Some(Lane::Background), 0),
            ),
        ] {
            assert_eq!(decide_lane(fg, bg, grants, fresh), expected, "{label}");
        }

        let mut grants = 0;
        let mut seen = Vec::new();
        for _ in 0..18 {
            let (lane, next) = decide_lane(true, true, grants, false);
            grants = next;
            seen.push(lane);
        }
        let foreground = Lane::Foreground;
        let background = Lane::Background;
        assert_eq!(
            seen,
            vec![
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(background),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(foreground),
                Some(background),
            ],
            "burst of eight then one"
        );
    }
}
