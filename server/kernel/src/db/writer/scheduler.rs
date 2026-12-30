//! Writer lane turn scheduler: shared queue state, turn grants, shutdown
//! draining, watch timeouts, and WAL-hold relief ticks.

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, atomic::Ordering, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use tokio::sync::watch;

use super::{
    connection::WriterConnection,
    policy::{
        Budget, CancelFlag, Class, Failure, Granted, Grantee, HOLDER_LOG_EVERY, Holder, Lane,
        LaneHealth, LaneIdle, LaneLimits, Outcome, Refused, ReliefPass, WaitTimes, Waiter, WalHold,
        WriteOp, decide_lane, refuse_all,
    },
};
use crate::db::{
    error::DbError,
    scope::{self, LaneId},
};

pub(in crate::db) struct Shared {
    pub(super) id: LaneId,
    pub(super) db_path: PathBuf,
    pub(super) limits: LaneLimits,
    pub(in crate::db) state: Mutex<State>,
    /// Signalled when no turn is out and nobody waits, and when a contending
    /// write enters the queue behind a live holder.
    pub(in crate::db) drained: Condvar,
    pub(in crate::db) idle: Arc<LaneIdle>,
    pub(super) hold: Arc<WalHold>,
    /// Moves after each commit that changed a row. Taken when the lane
    /// closes, so every receiver sees the end. Kept apart from `state`:
    /// announcing a commit never touches the turn-taking.
    pub(super) commits: Mutex<Option<watch::Sender<u64>>>,
    /// Shared per-topic wakeup senders fired after a write commits.
    pub(super) topics: Arc<Mutex<HashMap<String, watch::Sender<u64>>>>,
    /// Shared per-job-kind wakeup senders so separate `JobQueue` handles over
    /// the same database wake each other's runners.
    pub(super) job_wakes: Arc<Mutex<HashMap<&'static str, watch::Sender<u64>>>>,
}

/// The lane's bookkeeping. Locked briefly, never while a closure runs.
pub(in crate::db) struct State {
    foreground: VecDeque<Waiter>,
    /// Background and bulk writes in one queue, in arrival order, so
    /// neither starves the other.
    background: VecDeque<Waiter>,
    /// Waiters per [`Class`], across both queues.
    waiting: [usize; Class::COUNT],
    /// The write connection while no turn is out. Gone after shutdown.
    connection: Option<WriterConnection>,
    /// The write a turn is out to.
    holder: Option<Holder>,
    grants: u32,
    bg_was_pending: bool,
    closed: bool,
    /// Shutdown returned while a turn was still out: the connection is
    /// closed when that turn ends, not kept.
    gave_up: bool,
    /// The way to the thread that runs async writes.
    runner: Option<mpsc::Sender<Granted>>,
    runner_thread: Option<JoinHandle<()>>,
    waits: WaitTimes,
    /// When a full queue was last logged. A producer that is not awaiting
    /// its writes is refused at its own rate, which is no rate to log at.
    full_logged_at: Option<Instant>,
    /// When the bulk writes held by the WAL were last named in the log.
    held_logged_at: Option<Instant>,
}

impl State {
    /// Take the next waiter in fairness order. While `bulk_held`, a bulk
    /// write is stepped over where it stands: it keeps its place, and it
    /// does not count as pending, or the background side could be picked
    /// with nothing in it that may run. A job write or a durable write
    /// behind it is reached all the same.
    fn next_waiter(&mut self, bulk_held: bool) -> Option<Waiter> {
        let fg_pending = !self.foreground.is_empty();
        let bg_at = self
            .background
            .iter()
            .position(|waiter| !(bulk_held && waiter.class() == Class::Bulk));
        let bg_pending = bg_at.is_some();
        let (choice, grants) = decide_lane(
            fg_pending,
            bg_pending,
            self.grants,
            bg_pending && !self.bg_was_pending,
        );
        self.bg_was_pending = bg_pending;
        self.grants = grants;
        let waiter = match choice? {
            Lane::Foreground => self.foreground.pop_front(),
            Lane::Background | Lane::Bulk => self.background.remove(bg_at?),
        }?;
        self.waiting[waiter.class() as usize] -= 1;
        Some(waiter)
    }
}

impl Shared {
    pub(super) fn new(
        id: LaneId,
        db_path: PathBuf,
        limits: LaneLimits,
        connection: WriterConnection,
        runner: mpsc::Sender<Granted>,
        runner_thread: JoinHandle<()>,
    ) -> Self {
        Self {
            id,
            db_path,
            limits,
            state: Mutex::new(State {
                foreground: VecDeque::new(),
                background: VecDeque::new(),
                waiting: [0; Class::COUNT],
                connection: Some(connection),
                holder: None,
                grants: 0,
                bg_was_pending: false,
                closed: false,
                gave_up: false,
                runner: Some(runner),
                runner_thread: Some(runner_thread),
                waits: WaitTimes::default(),
                full_logged_at: None,
                held_logged_at: None,
            }),
            drained: Condvar::new(),
            idle: Arc::new(LaneIdle::default()),
            hold: Arc::new(WalHold::default()),
            commits: Mutex::new(Some(watch::channel(0).0)),
            topics: Arc::new(Mutex::new(HashMap::new())),
            job_wakes: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(super) fn health(&self) -> LaneHealth {
        let state = self.state();
        LaneHealth {
            closed: state.closed
                || state
                    .runner_thread
                    .as_ref()
                    .is_some_and(JoinHandle::is_finished),
            holder: state
                .holder
                .as_ref()
                .map(|holder| (holder.name, holder.since.elapsed())),
            stuck_after: self.limits.stuck_after,
        }
    }

    #[cfg(test)]
    pub(super) fn wait_times(&self) -> WaitTimes {
        self.state().waits
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn commits(&self) -> MutexGuard<'_, Option<watch::Sender<u64>>> {
        self.commits.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Tell every listener a commit changed rows. Nothing to tell once the
    /// lane has closed.
    fn announce_commit(&self) {
        if let Some(commits) = self.commits().as_ref() {
            commits.send_modify(|count| *count = count.wrapping_add(1));
        }
    }

    /// Fire post-commit topic wakeups requested inside the committed write.
    fn notify_topics(&self, topics: &[&'static str]) {
        if topics.is_empty() {
            return;
        }
        let mut map = self.topics.lock().unwrap_or_else(PoisonError::into_inner);
        for &topic in topics {
            map.entry(topic.to_owned())
                .or_insert_with(|| watch::channel(0).0)
                .send_modify(|revision| *revision = revision.wrapping_add(1));
        }
    }

    /// Queue a waiter and, if the lane is free, grant it at once.
    pub(super) fn enqueue(
        self: &Arc<Self>,
        lane: Lane,
        name: &'static str,
        durable: bool,
        cancel: Option<CancelFlag>,
        grantee: Grantee,
    ) -> Result<(), DbError> {
        // A write issued inside a closure on this lane would wait behind
        // that closure's turn, which cannot end until the write returns.
        if scope::inside_write_on(self.id) {
            return Err(DbError::NestedWrite {
                operation: name.to_owned(),
            });
        }
        // A write issued inside a read closure would wait for its turn
        // while that closure pins the WAL.
        if scope::inside_read_on(self.id) {
            return Err(DbError::InsideRead {
                operation: name.to_owned(),
            });
        }
        // A refused closure is dropped by the caller, after the lock.
        let mut state = self.state();
        if state.closed {
            drop(state);
            return Err(DbError::LaneClosed);
        }
        // Each class is counted on its own. A durable write is not a
        // request to turn away at 128, and writes of one class, held bulk
        // writes above all, cannot fill the bound of another.
        let class = Class::of(lane, durable);
        let capacity = class.capacity();
        if state.waiting[class as usize] >= capacity {
            let log = class != Class::Request
                && state
                    .full_logged_at
                    .is_none_or(|at| at.elapsed() >= HOLDER_LOG_EVERY);
            if log {
                state.full_logged_at = Some(Instant::now());
            }
            drop(state);
            if log {
                tracing::error!(
                    operation = name,
                    lane = lane.label(),
                    durable,
                    waiting = capacity,
                    "write queue is full; a producer is not awaiting its writes"
                );
            }
            return Err(DbError::Busy {
                operation: name.to_owned(),
            });
        }
        state.waiting[class as usize] += 1;
        let queue = match lane {
            Lane::Foreground => &mut state.foreground,
            Lane::Background | Lane::Bulk => &mut state.background,
        };
        queue.push_back(Waiter {
            name,
            lane,
            queued_at: Instant::now(),
            durable,
            cancel,
            grantee,
        });
        self.idle.queued.fetch_add(1, Ordering::AcqRel);
        let contended = state.holder.is_some();
        drop(state);
        if contended {
            self.drained.notify_all();
        }
        self.grant_next();
        Ok(())
    }

    /// Hand the turn to the next waiter, if the lane is free and anyone
    /// waits. A waiter that cannot take its turn gives the connection back
    /// here and the loop moves on, so passing a turn never recurses.
    fn grant_next(self: &Arc<Self>) {
        loop {
            let (waiter, connection, runner, waited) = {
                let mut state = self.state();
                if state.holder.is_some() {
                    return;
                }
                let Some(connection) = state.connection.take() else {
                    return;
                };
                // A closed lane holds nothing back: shutdown lifts the hold.
                let bulk_held = !state.closed && self.hold.is_on();
                let Some(waiter) = state.next_waiter(bulk_held) else {
                    state.connection = Some(connection);
                    self.idle.active.store(false, Ordering::Release);
                    self.drained.notify_all();
                    return;
                };
                state.holder = Some(Holder {
                    name: waiter.name,
                    lane: waiter.lane,
                    since: Instant::now(),
                    logged_at: None,
                });
                self.idle.active.store(true, Ordering::Release);
                self.idle.queued.fetch_sub(1, Ordering::AcqRel);
                let waited = waiter.queued_at.elapsed();
                state.waits.record(waited);
                (waiter, connection, state.runner.clone(), waited)
            };
            tracing::debug!(
                operation = waiter.name,
                waited_ms = waited.as_millis() as u64,
                "writer turn granted"
            );
            let turn = Turn {
                shared: Arc::clone(self),
                connection: Some(connection),
            };
            let refused = match waiter.grantee {
                Grantee::Blocking(parked) => {
                    parked.send(Ok(turn)).err().and_then(|unsent| unsent.0.ok())
                }
                Grantee::Async(write) => match runner {
                    Some(runner) => runner
                        .send(Granted { write, turn })
                        .err()
                        .map(|unsent| unsent.0.turn),
                    None => Some(turn),
                },
            };
            let Some(mut turn) = refused else {
                return;
            };
            tracing::error!(
                operation = waiter.name,
                "writer turn could not be delivered; passing it on"
            );
            if let Some(connection) = turn.connection.take() {
                self.take_back(connection);
            }
        }
    }

    /// Put the connection back at the end of a turn. After a shutdown that
    /// gave up on this turn there is nobody to keep it for, so it is closed
    /// and the lane is marked idle here: no later grant will do it.
    fn take_back(&self, connection: WriterConnection) {
        let mut state = self.state();
        state.holder = None;
        if state.gave_up {
            self.idle.active.store(false, Ordering::Release);
            self.drained.notify_all();
            drop(state);
            drop(connection);
        } else {
            state.connection = Some(connection);
        }
    }

    /// Refuse new writes, let queued ones finish for up to `grace`, close
    /// the connection and stop the lane's thread. Past `grace` the writes
    /// still queued are answered `LaneClosed` and the write holding the turn
    /// is left to end by itself. False if the lane's thread did not stop
    /// cleanly.
    pub(super) fn close(self: &Arc<Self>, grace: Duration) -> bool {
        // A grace too long to add to the clock is no bound at all.
        let deadline = Instant::now().checked_add(grace);
        {
            let mut state = self.state();
            // An earlier close that gave up already answered every waiter;
            // the write it gave up on ends by itself.
            if state.gave_up {
                return true;
            }
            state.closed = true;
        }
        // Closing lifted the WAL hold. A bulk write it held on an idle lane
        // is started here, before the wait below, which would otherwise sit
        // out the whole grace for it.
        self.grant_next();
        let (connection, runner, runner_thread, unserved, stuck) = {
            let mut state = self.state();
            while state.holder.is_some()
                || !state.foreground.is_empty()
                || !state.background.is_empty()
            {
                let Some(deadline) = deadline else {
                    state = self
                        .drained
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                    continue;
                };
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                state = self
                    .drained
                    .wait_timeout(state, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            let mut unserved: Vec<Waiter> = state.foreground.drain(..).collect();
            unserved.extend(state.background.drain(..));
            state.waiting = [0; Class::COUNT];
            self.idle.queued.fetch_sub(unserved.len(), Ordering::AcqRel);
            let stuck = state
                .holder
                .as_ref()
                .map(|holder| (holder.name, holder.since.elapsed()));
            state.gave_up = stuck.is_some();
            (
                state.connection.take(),
                state.runner.take(),
                state.runner_thread.take(),
                unserved,
                stuck,
            )
        };
        drop(connection);
        drop(runner);
        drop(self.commits().take());
        let refused = unserved.len();
        refuse_all(unserved, Refused::Closed);
        match stuck {
            // The lane's thread may be the one that is stuck. It ends by
            // itself once its write returns, so it is not waited for.
            Some((operation, held)) => {
                tracing::error!(
                    operation,
                    held_ms = held.as_millis() as u64,
                    refused,
                    "shutdown gave up on a write that still holds the lane"
                );
                true
            }
            None => runner_thread.is_none_or(|thread| thread.join().is_ok()),
        }
    }

    /// One pass of the watch thread: answer the foreground writes that have
    /// waited past their limit, and name a write that has held the turn past
    /// twice its budget.
    pub(super) fn watch_tick(&self) {
        let (overdue, stuck) = {
            let mut state = self.state();
            let mut overdue = Vec::new();
            // Arrival order is age order, so the overdue ones are in front,
            // with the durable writes among them left where they are.
            let mut at = 0;
            while let Some(waiter) = state.foreground.get(at) {
                let waited = waiter.queued_at.elapsed();
                if waiter.durable {
                    at += 1;
                } else if waited >= self.limits.foreground_wait {
                    state.waits.record_refused(waited);
                    overdue.extend(state.foreground.remove(at));
                } else {
                    break;
                }
            }
            self.idle.queued.fetch_sub(overdue.len(), Ordering::AcqRel);
            state.waiting[Class::Request as usize] -= overdue.len();
            let waiting = (state.foreground.len(), state.background.len());
            let stuck = state.holder.as_mut().and_then(|holder| {
                let held = holder.since.elapsed();
                let due = held > self.limits.budget(holder.lane).abort.saturating_mul(2)
                    && holder
                        .logged_at
                        .is_none_or(|at| at.elapsed() >= HOLDER_LOG_EVERY);
                due.then(|| {
                    holder.logged_at = Some(Instant::now());
                    (holder.name, holder.lane, held)
                })
            });
            (overdue, stuck.map(|stuck| (stuck, waiting)))
        };
        // Logged before the refusals, which run the callers' code: a panic
        // there must not cost the line that names the holder.
        if let Some(((operation, lane, held), (foreground, background))) = stuck {
            tracing::error!(
                operation,
                lane = lane.label(),
                held_ms = held.as_millis() as u64,
                foreground_waiting = foreground,
                background_waiting = background,
                "a write has held the lane well past its budget"
            );
        }
        if let Some(oldest) = overdue.first() {
            tracing::warn!(
                refused = overdue.len(),
                oldest = oldest.name,
                waited_ms = oldest.queued_at.elapsed().as_millis() as u64,
                "foreground writes waited past their limit; answering busy"
            );
        }
        refuse_all(overdue, Refused::Busy);
    }

    /// One pass of the relief thread, which has work only while a bulk write
    /// waits. Chunks whose chunked write was cancelled are taken out of the
    /// queue and answered, so a cancelled write never waits out a hold. Then,
    /// while the WAL hold is on, run a checkpoint pass, which is what can
    /// end it; once the hold is off, whoever ended it, start the writes it
    /// kept waiting. The pass needs nothing from the lane: it has its own
    /// connection, and a held write is waiting for a turn, not inside a
    /// transaction.
    pub(super) fn relief_tick(self: &Arc<Self>, checkpoint: &dyn Fn() -> ReliefPass) {
        let (stopped, waiting) = {
            let mut state = self.state();
            if state.closed || state.waiting[Class::Bulk as usize] == 0 {
                return;
            }
            let mut stopped = Vec::new();
            let mut at = 0;
            while let Some(waiter) = state.background.get(at) {
                if waiter.cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                    stopped.extend(state.background.remove(at));
                } else {
                    at += 1;
                }
            }
            for waiter in &stopped {
                state.waiting[waiter.class() as usize] -= 1;
            }
            self.idle.queued.fetch_sub(stopped.len(), Ordering::AcqRel);
            (stopped, state.waiting[Class::Bulk as usize] > 0)
        };
        // Answered after the lock: refusing a write drops its closure.
        refuse_all(stopped, Refused::Cancelled);
        if !waiting {
            return;
        }
        let pass = if self.hold.is_on() {
            checkpoint()
        } else {
            ReliefPass::default()
        };
        if !self.hold.is_on() {
            self.grant_next();
            return;
        }
        // A long hold is not silent: a reader that never ends, or a pass
        // that keeps failing, parks bulk writes until shutdown.
        let held = {
            let mut state = self.state();
            let oldest = state
                .background
                .iter()
                .find(|waiter| waiter.class() == Class::Bulk)
                .map(|waiter| waiter.queued_at.elapsed())
                .filter(|waited| *waited >= HOLDER_LOG_EVERY);
            let due = state
                .held_logged_at
                .is_none_or(|at| at.elapsed() >= HOLDER_LOG_EVERY);
            oldest.filter(|_| due).map(|oldest| {
                state.held_logged_at = Some(Instant::now());
                (state.waiting[Class::Bulk as usize], oldest)
            })
        };
        if let Some((held, oldest)) = held {
            tracing::warn!(
                held,
                oldest_waited_ms = oldest.as_millis() as u64,
                last_pass_error = pass.error.as_deref().unwrap_or("none"),
                oldest_read = pass.oldest_read.map_or("none", |read| read.name),
                oldest_read_pool = pass.oldest_read.map_or("none", |read| read.pool),
                oldest_read_ms = pass
                    .oldest_read
                    .map_or(0, |read| read.age.as_millis() as u64),
                "bulk writes are still held: the WAL cannot shrink"
            );
        }
    }
}

/// One turn on the write connection. Dropping it, for any reason, puts the
/// connection back and passes the turn on, so a turn cannot be lost.
pub(super) struct Turn {
    shared: Arc<Shared>,
    connection: Option<WriterConnection>,
}

impl Turn {
    /// Run the turn's transaction and log what its caller may no longer be
    /// there to hear: a queued write runs even when its future was dropped,
    /// so these lines are written here, on the thread that ran it.
    pub(super) fn transact(
        &mut self,
        lane: Lane,
        budget: Budget,
        name: &'static str,
        durable: bool,
        op: &mut dyn WriteOp,
    ) -> Outcome {
        let Some(connection) = self.connection.as_mut() else {
            return Outcome {
                value: Err(Failure::Connection(DbError::WriteFailed {
                    operation: name.to_owned(),
                    cause: "the turn holds no connection".to_owned(),
                })),
                changes: 0,
                elapsed: Duration::ZERO,
                topics: Vec::new(),
            };
        };
        let outcome = connection.transact(budget, name, durable, op);
        // `Ok` only once the lane's commit went through: a rollback, an
        // abort or a panic never gets here with one.
        if outcome.value.is_ok() {
            if outcome.changes > 0 {
                self.shared.announce_commit();
            }
            self.shared.notify_topics(&outcome.topics);
        }
        // `elapsed` runs from before `BEGIN`, so it includes the wait for
        // the file lock, which the abort budget does not count, and for a
        // durable write the sync at commit.
        if outcome.elapsed > budget.warn {
            tracing::warn!(
                operation = name,
                lane = lane.label(),
                durable,
                elapsed_ms = outcome.elapsed.as_millis() as u64,
                changes = outcome.changes,
                "write exceeded its soft budget"
            );
        }
        if let Err(Failure::Ended(cause)) = &outcome.value {
            tracing::error!(
                operation = name,
                cause = cause.as_deref().unwrap_or("the closure returned no error"),
                "write transaction was rolled back inside its closure"
            );
        }
        outcome
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            self.shared.take_back(connection);
            self.shared.grant_next();
        }
    }
}
