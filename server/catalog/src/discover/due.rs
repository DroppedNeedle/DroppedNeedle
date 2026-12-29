//! The one place Discover's background work is queued from.
//!
//! Three calls, and every kind of work Discover runs in the background is
//! queued through them, never by a loop of its own:
//!
//! - [`Due::clock_pass`], from the 90-second demand tick: the kept facts'
//!   refresh whenever it has work and room in the day, the fresh releases'
//!   daily read when it is due ([`FreshFeedReads::due`]), a taste or pool
//!   build for each person seen in seven days who is due one, a weekly set
//!   for each person seen in thirty days whose week is due one, the
//!   ListenBrainz history work media decides is due
//!   ([`HistoryStore::tick`]), each person seen in seven days whose Daily
//!   Mixes are due, and once per UTC day each person's daily work. Nothing
//!   while the warm cycle is switched off (`DISCOVER_WARMER_ENABLED`).
//! - [`Due::visit`], where the page records a person's activity: the kept
//!   facts' refresh when it has work, the fresh releases' read when it is
//!   due, their ListenBrainz history
//!   ([`HistoryStore::visit`]), their taste or pool build or weekly set
//!   when one is due, their Daily Mixes when due, and that person's own
//!   work, whether the warm cycle runs or not.
//! - [`Due::queue_now`], inside another write: one kind for one key (a
//!   person's id, or the install's one key), due now. Saving a person's
//!   section switches queues their app playlists this way.
//!
//! Today the daily work is the pick record's outcomes job and the app
//! playlists' refresh ([`app_lists`]), for each person with rows in the
//! pick record; a visit queues the refresh for anyone. A person's jobs are
//! queued at most once a UTC day; after a restart they may run once more,
//! which a job may always do.
//!
//! A person with a taste build is due their Daily Mixes ([`mixes::KIND`])
//! once a UTC day, and once more the day their first pool build lands, so
//! a new account's mixes take in its pool the day it is built.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError, writer::Lane};
use droppedneedle_kernel::jobs::queue::{JobError, JobKind, JobQueue};
use droppedneedle_media::history::HistoryStore;
use rusqlite::Transaction;

use crate::discover::engine::app_lists;
use crate::discover::engine::schedule::TasteDue;
use crate::discover::facts::job::{self as facts, FactsDue};
use crate::discover::facts::plan::SEEN_WINDOW_MS;
use crate::discover::listening::fresh::{self, FreshFeedReads};
use crate::discover::mixes;
use crate::discover::record::outcomes;
use crate::discover::sql;

/// A day, ms.
const DAY_MS: i64 = 86_400_000;
/// Minimum interval between read-triggered Listening Clock rebuild nudges per user (10 min).
const CLOCK_NUDGE_COOLDOWN_MS: i64 = 10 * 60 * 1_000;
/// Maximum entries kept in the per-user clock nudge cooldown map.
const MAX_CLOCK_NUDGE_ENTRIES: usize = 4096;
/// The day the clock has passed before its first pass: none.
const NOT_YET: i64 = i64::MIN;

/// Queues each person's Discover background work.
pub struct Due {
    db: Db,
    queue: JobQueue,
    clock: Arc<dyn Clock>,
    enabled: bool,
    facts: FactsDue,
    /// When the fresh releases' read is due.
    fresh: FreshFeedReads,
    /// When each person's taste build was last queued.
    taste: TasteDue,
    history: Arc<HistoryStore>,
    /// The UTC day the clock last passed; [`NOT_YET`] before the first.
    passed: Mutex<i64>,
    /// The UTC day each person's outcomes job was last queued.
    queued: Mutex<HashMap<String, i64>>,
    /// The UTC day each person's app playlists' refresh was last queued.
    lists_queued: Mutex<HashMap<String, i64>>,
    /// The UTC day each person's mixes were last queued, and whether they
    /// had a pool build then.
    mixes: Mutex<HashMap<String, (i64, bool)>>,
    /// Unix ms when a read-side clock view last nudged `discover.mixes` per user.
    clock_nudges: Mutex<HashMap<String, i64>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The maps stay whole whatever panicked while the lock was held.
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Due {
    /// Work queued on `queue`, written through `db`, dated by `clock`.
    /// `enabled` is the warm cycle's switch; `facts` says when the kept
    /// facts' refresh has work; `history` queues the people's ListenBrainz
    /// history work; `fresh` says when the fresh releases are due a read.
    pub fn new(
        db: Db,
        queue: JobQueue,
        clock: Arc<dyn Clock>,
        enabled: bool,
        (facts, history, fresh): (FactsDue, Arc<HistoryStore>, FreshFeedReads),
    ) -> Self {
        Self {
            db,
            queue,
            clock,
            enabled,
            facts,
            fresh,
            taste: TasteDue::default(),
            history,
            passed: Mutex::new(NOT_YET),
            queued: Mutex::new(HashMap::new()),
            lists_queued: Mutex::new(HashMap::new()),
            mixes: Mutex::new(HashMap::new()),
            clock_nudges: Mutex::new(HashMap::new()),
        }
    }

    fn today(&self) -> i64 {
        self.clock.now_ms().div_euclid(DAY_MS)
    }

    /// Queue `kind` for `key` (a person's id, or an install-wide job's one
    /// key), due now, on the caller's transaction: work a write makes due.
    /// A queued job of that key is joined, not doubled. Runs whether the
    /// warm cycle is on or not.
    ///
    /// # Errors
    ///
    /// The enqueue's failure, which fails the caller's write.
    pub fn queue_now(&self, tx: &Transaction, kind: JobKind, key: &str) -> Result<(), JobError> {
        self.queue.enqueue(tx, kind, key, &())?;
        Ok(())
    }

    /// Ask `discover.mixes` to rebuild for `user_id` immediately (for example
    /// after their stored timezone changed). Clears today's in-memory dedupe
    /// stamp and read-nudge cooldown, then enqueues the job on the background
    /// lane. Failures are logged and retried on the next pass.
    pub async fn nudge_mixes(&self, user_id: &str) {
        lock(&self.mixes).remove(user_id);
        lock(&self.clock_nudges).remove(user_id);
        self.enqueue_mixes_nudge(user_id).await;
    }

    /// Cooled-down variant of [`Self::nudge_mixes`] used when `GET /api/v3/sound/clock`
    /// detects stale stored mixes. Enforces a per-user 10-minute cooldown so
    /// repeated GET requests never storm SQLite with background writes.
    pub async fn nudge_mixes_from_read(&self, user_id: &str) {
        let now_ms = self.clock.now_ms();
        {
            let mut nudges = lock(&self.clock_nudges);
            if let Some(&last_ms) = nudges.get(user_id)
                && now_ms.saturating_sub(last_ms) < CLOCK_NUDGE_COOLDOWN_MS
            {
                return;
            }
            if nudges.len() >= MAX_CLOCK_NUDGE_ENTRIES {
                nudges.retain(|_, ts| now_ms.saturating_sub(*ts) < CLOCK_NUDGE_COOLDOWN_MS);
            }
            nudges.insert(user_id.to_owned(), now_ms);
        }
        lock(&self.mixes).remove(user_id);
        self.enqueue_mixes_nudge(user_id).await;
    }

    async fn enqueue_mixes_nudge(&self, user_id: &str) {
        let queue = self.queue.clone();
        let user = user_id.to_owned();
        let queued = self
            .db
            .write(Lane::Background, "discover.due.nudge_mixes", move |tx| {
                queue.enqueue(tx, mixes::KIND, &user, &())?;
                Ok::<_, JobError>(())
            })
            .await;
        if let Err(error) = queued {
            tracing::warn!(%error, "mixes rebuild nudge not queued; trying next pass");
        }
    }

    /// Ask `discover.app_lists` to refresh for every user holding Time-of-Day
    /// mixes or published time-mix app playlists (e.g. when an admin toggles
    /// sound analysis off or back on so Subsonic/Jellyfin lists sync at once).
    pub async fn nudge_app_lists_for_sound_change(&self) {
        let users: Result<Vec<String>, DbError> = self
            .db
            .read("discover.due.time_mix_users", |conn| {
                conn.prepare_cached(sql::TIME_MIX_APP_LIST_USERS.text())?
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(DbError::from)
            })
            .await;
        let users = match users {
            Ok(users) => users,
            Err(error) => {
                tracing::warn!(%error, "time-mix app-list users unreadable; trying next pass");
                return;
            }
        };
        if users.is_empty() {
            return;
        }
        {
            let mut lists = lock(&self.lists_queued);
            for user in &users {
                lists.remove(user);
            }
        }
        let queue = self.queue.clone();
        let queued = self
            .db
            .write(
                Lane::Background,
                "discover.due.sound_app_lists",
                move |tx| {
                    for user in &users {
                        queue.enqueue(tx, app_lists::KIND, user, &())?;
                    }
                    Ok::<_, JobError>(())
                },
            )
            .await;
        if let Err(error) = queued {
            tracing::warn!(%error, "sound app-lists refresh nudge not queued; trying next pass");
        }
    }

    /// The kept facts' refresh, when it has a fact to read and room in the
    /// day. A failed write is logged and the next tick tries again.
    async fn facts_pass(&self) {
        if !self.facts.waiting().await {
            return;
        }
        let queue = self.queue.clone();
        let queued = self
            .db
            .write(Lane::Background, "discover.due.facts", move |tx| {
                queue.enqueue(tx, facts::KIND, facts::KEY, &())?;
                Ok::<_, JobError>(())
            })
            .await;
        if let Err(error) = queued {
            tracing::warn!(%error, "the kept facts' refresh not queued; trying next pass");
        }
    }

    /// The fresh releases' read, when it is due. A failed write is logged
    /// and the next tick tries again.
    async fn fresh_pass(&self) {
        if !self.fresh.due().await {
            return;
        }
        let queue = self.queue.clone();
        let queued = self
            .db
            .write(Lane::Background, "discover.due.fresh", move |tx| {
                queue.enqueue(tx, fresh::KIND, fresh::KEY, &())?;
                Ok::<_, JobError>(())
            })
            .await;
        if let Err(error) = queued {
            tracing::warn!(%error, "the fresh releases' read not queued; trying next pass");
        }
    }

    /// The Daily Mixes due among `people`: each with a taste build whose
    /// mixes were not queued here today, or were queued today before their
    /// first pool build. One write queues them all; a failure is logged and
    /// the next pass or visit tries again.
    async fn mixes_pass(&self, people: Vec<String>) {
        if people.is_empty() {
            return;
        }
        let asked = match serde_json::to_string(&people) {
            Ok(asked) => asked,
            Err(error) => {
                tracing::warn!(%error, "who to ask about is unwritable; no mixes queued");
                return;
            }
        };
        let rows: Result<Vec<sql::MixDue>, DbError> = self
            .db
            .read("discover.mixes.due", move |conn| {
                conn.prepare_cached(sql::MIXES_DUE.text())?
                    .query_map([asked], sql::MixDue::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(DbError::from)
            })
            .await;
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%error, "who is due their mixes is unreadable");
                return;
            }
        };
        let today = self.today();
        let due: Vec<(String, bool)> = {
            let marks = lock(&self.mixes);
            rows.into_iter()
                .filter(|row| {
                    marks
                        .get(&row.user_id)
                        .is_none_or(|(day, had_pool)| *day != today || (!had_pool && row.has_pool))
                })
                .map(|row| (row.user_id, row.has_pool))
                .collect()
        };
        if due.is_empty() {
            return;
        }
        let queue = self.queue.clone();
        let users: Vec<String> = due.iter().map(|(user, _)| user.clone()).collect();
        let queued = self
            .db
            .write(Lane::Background, "discover.due.mixes", move |tx| {
                for user in &users {
                    queue.enqueue(tx, mixes::KIND, user, &())?;
                }
                Ok::<_, JobError>(())
            })
            .await;
        match queued {
            Ok(()) => {
                let mut marks = lock(&self.mixes);
                marks.retain(|_, (day, _)| *day == today);
                for (user, has_pool) in due {
                    marks.insert(user, (today, has_pool));
                }
            }
            Err(error) => tracing::warn!(%error, "mixes not queued; trying next pass"),
        }
    }

    /// The clock's pass: the kept facts' refresh when it has work, the
    /// fresh releases' read when it is due, the taste builds due, the
    /// history work that is due, the mixes due, then, on the first pass of
    /// each UTC day, every person with rows in the pick record whose job was
    /// not queued today gets one, in one write. Nothing while the warm cycle is off.
    /// A failed write is logged and the next pass tries again.
    pub async fn clock_pass(&self) {
        if !self.enabled {
            return;
        }
        self.facts_pass().await;
        self.fresh_pass().await;
        self.taste
            .pass(&self.db, &self.queue, self.clock.now_ms())
            .await;
        self.history.tick().await;
        match droppedneedle_auth::sqlite::seen_since(&self.db, self.clock.now_ms() - SEEN_WINDOW_MS)
            .await
        {
            Ok(seen) => self.mixes_pass(seen).await,
            Err(error) => tracing::warn!(%error, "who was seen is unreadable; no mixes this pass"),
        }
        let today = self.today();
        if *lock(&self.passed) == today {
            return;
        }
        let done: Vec<String> = lock(&self.queued)
            .iter()
            .filter(|(_, day)| **day == today)
            .map(|(user, _)| user.clone())
            .collect();
        let queue = self.queue.clone();
        let queued = self
            .db
            .write(Lane::Background, "discover.due.clock", move |tx| {
                let users = tx
                    .prepare_cached(sql::PICK_USERS.text())?
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut queued = Vec::new();
                for user in users.into_iter().filter(|user| !done.contains(user)) {
                    queue.enqueue(tx, outcomes::KIND, &user, &())?;
                    queue.enqueue(tx, app_lists::KIND, &user, &())?;
                    queued.push(user);
                }
                Ok::<_, JobError>(queued)
            })
            .await;
        match queued {
            Ok(users) => {
                let mut lists = lock(&self.lists_queued);
                lists.retain(|_, day| *day == today);
                let mut marks = lock(&self.queued);
                marks.retain(|_, day| *day == today);
                for user in users {
                    lists.insert(user.clone(), today);
                    marks.insert(user, today);
                }
                *lock(&self.passed) = today;
            }
            Err(error) => {
                tracing::warn!(%error, "discover's daily work not queued; trying next pass");
            }
        }
    }

    /// A person's visit: the kept facts' refresh when it has work, the
    /// fresh releases' read when it is due, their ListenBrainz history,
    /// their taste or pool build or weekly set when one is due (a person
    /// with no picks yet included), their mixes when due, and, when not
    /// queued today, their app playlists' refresh and their outcomes job,
    /// the second only when they have rows in the pick record. Runs whether
    /// the warm cycle is on or not. A failed write is logged; the next
    /// visit or pass tries again.
    pub async fn visit(&self, user_id: &str) {
        self.facts_pass().await;
        self.fresh_pass().await;
        // The history first: a first visit starts the import, which the
        // person's first set then waits on.
        self.history.visit(user_id).await;
        self.taste
            .visit(&self.db, &self.queue, user_id, self.clock.now_ms())
            .await;
        self.mixes_pass(vec![user_id.to_owned()]).await;
        let today = self.today();
        let outcomes_due = lock(&self.queued).get(user_id) != Some(&today);
        let lists_due = lock(&self.lists_queued).get(user_id) != Some(&today);
        if !outcomes_due && !lists_due {
            return;
        }
        let has_rows = if outcomes_due {
            let user = user_id.to_owned();
            let has_rows: Result<bool, DbError> = self
                .db
                .read("discover.due.has_picks", move |conn| {
                    conn.query_row(sql::USER_HAS_PICKS.text(), [&user], |row| row.get(0))
                        .map_err(DbError::from)
                })
                .await;
            match has_rows {
                Ok(has_rows) => has_rows,
                Err(error) => {
                    tracing::warn!(%error, "a visitor's picks unreadable; their work not queued");
                    return;
                }
            }
        } else {
            false
        };
        if !has_rows && !lists_due {
            return;
        }
        let (queue, user) = (self.queue.clone(), user_id.to_owned());
        let queued = self
            .db
            .write(Lane::Background, "discover.due.visit", move |tx| {
                if has_rows {
                    queue.enqueue(tx, outcomes::KIND, &user, &())?;
                }
                if lists_due {
                    queue.enqueue(tx, app_lists::KIND, &user, &())?;
                }
                Ok::<_, JobError>(())
            })
            .await;
        match queued {
            Ok(()) => {
                if has_rows {
                    lock(&self.queued).insert(user_id.to_owned(), today);
                }
                if lists_due {
                    lock(&self.lists_queued).insert(user_id.to_owned(), today);
                }
            }
            Err(error) => tracing::warn!(%error, "a visitor's discover work not queued"),
        }
    }
}
