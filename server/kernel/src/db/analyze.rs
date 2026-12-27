//! Planner statistics: `ANALYZE` when the catalog has changed and once a day.
//!
//! Without `sqlite_stat1` the planner guesses, and it guesses badly on the
//! low-cardinality indexes the catalog has (`availability`, `kind`): it walks
//! them for full-table filters, which made text-search counts three times
//! slower. SQLite is built without `SQLITE_ENABLE_STAT4` (`.cargo/config.toml`)
//! so `ANALYZE` populates `sqlite_stat1` only and never forces `prepare_cached`
//! statements to re-prepare on every bind. This follows Navidrome: `ANALYZE`
//! in small steps on the
//! background writer lane so other writes interleave (with a bounded
//! `analysis_limit` sample, skipping the FTS shadow tables), never
//! `PRAGMA optimize`.
//!
//! `ANALYZE` reads every page of each index it measures, whatever
//! `analysis_limit` says: the limit caps only the sampling that follows an
//! exact count, and that count is one VM step the lane's abort cannot stop.
//! So each step is one b-tree, a warmed unit: one step per index, and one
//! whole-table step (which also counts the table) for a table with no full
//! index or a `WITHOUT ROWID` table, whose index steps would each add a
//! duplicate row under the table's name. Before each step a read on the long
//! pool walks the same pages, so the write finds them in the OS cache. The
//! warm read lets go of its snapshot every [`WARM_SLICE`] and starts again
//! past what it has read, so it never pins the WAL for long; a unit the cache
//! drops faster than a slice can re-read is not stepped at all.
//!
//! A step that runs out of time or fails is tried once more at the end of
//! the pass, then skipped: its index keeps its previous statistics (or none,
//! and the planner guesses for it). The pass still records the run, so a step
//! too big for the lane costs one try a day, never one every ten minutes. A
//! pass that meets the WAL hold, or its loop's stop, pauses between steps,
//! and the next check carries on from the same step instead of starting
//! again; a restart starts a fresh pass.
//!
//! A pass starts when statistics are missing (first boot, and after a boot
//! that migrated a database holding data, which forgets the last run: a
//! migration may add indexes or rebuild tables, and SQLite holds no
//! statistics for those), when the streamable track count moved by a tenth
//! since the last run (a scan landed), or when the last run is a day old.
//! It never starts while the catalog holds fewer than [`MIN_TRACKS`]: stats
//! taken from a nearly empty catalog would steer a whole first scan onto
//! plans chosen for empty tables, until the next check ten minutes later.
//! The `planner-statistics` loop asks [`AnalyzeService::run_if_due`] every
//! [`CHECK_INTERVAL`].
//!
//! Reader connections load statistics with the schema and do not notice a
//! re-run on their own, so recording the run bumps the schema cookie (a
//! marker table created and dropped), which makes every connection reload.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::OptionalExtension;
use tokio::sync::Mutex;

use crate::clock::Clock;

use super::error::DbError;
use super::handle::Db;
use super::sql;
use super::statement::quoted_identifier;
use super::time::Millis;
use super::writer::Lane;

/// Statistics older than this are refreshed.
pub const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// How often the loop checks whether a pass is due, or goes on with one.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Longest one warm read holds its snapshot. A scan writing fast fills the
/// WAL's 64 MiB in about a minute while a read pins it.
pub const WARM_SLICE: Duration = Duration::from_secs(5);
/// Share of the track count that must change to call the stats stale.
const CHURN_SHARE: f64 = 0.1;
/// Rows sampled per index by each ANALYZE step (`PRAGMA analysis_limit`).
const ANALYSIS_LIMIT: u32 = 1000;
/// Fewest streamable tracks before statistics are worth taking.
const MIN_TRACKS: i64 = 100;
/// Fewest changed tracks that count as churn (small libraries move a lot
/// in relative terms without the plans changing).
const CHURN_MIN_TRACKS: i64 = 100;

/// Runs `ANALYZE` on the writer lane when the statistics are stale.
#[derive(Clone)]
pub struct AnalyzeService {
    db: Db,
    clock: Arc<dyn Clock>,
    /// The pass under way, kept between checks so a paused pass goes on
    /// where it stopped.
    pass: Arc<Mutex<Option<Pass>>>,
}

impl std::fmt::Debug for AnalyzeService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnalyzeService")
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

/// What the last run recorded.
#[derive(Debug, Clone, Copy)]
struct LastRun {
    at_ms: i64,
    indexed_tracks: i64,
}

/// One step of a pass: `ANALYZE` of one index, or of a whole table.
#[derive(Debug)]
struct Unit {
    table: String,
    /// The index the step measures; `None` measures the whole table.
    index: Option<String>,
    /// The b-trees the step reads, warmed before it.
    btrees: Vec<String>,
}

/// A step still to run, and whether it already failed once.
#[derive(Debug)]
struct Step {
    unit: Unit,
    again: bool,
}

/// A pass under way.
#[derive(Debug)]
struct Pass {
    steps: VecDeque<Step>,
    units: usize,
    pages: u64,
    skipped: usize,
    /// The largest skipped unit and the pages its warm read reached.
    largest_skipped: Option<(String, u64)>,
    started: Instant,
}

/// Why a step did not land.
enum Missed {
    /// The warm read could not keep the unit's pages in the cache.
    Cold(u64),
    /// The step ran out of time on the lane.
    TimedOut(u64),
    /// Anything else.
    Failed(DbError),
}

impl Missed {
    fn pages(&self) -> u64 {
        match self {
            Self::Cold(pages) | Self::TimedOut(pages) => *pages,
            Self::Failed(_) => 0,
        }
    }

    fn reason(&self) -> &'static str {
        match self {
            Self::Cold(_) => "pages left the cache",
            Self::TimedOut(_) => "out of time",
            Self::Failed(_) => "failed",
        }
    }
}

/// Whether statistics recorded at `last` are stale now.
fn stale(last: Option<LastRun>, stats_present: bool, indexed_tracks: i64, now_ms: i64) -> bool {
    if indexed_tracks < MIN_TRACKS {
        return false;
    }
    let Some(last) = last else {
        return true;
    };
    if !stats_present {
        return true;
    }
    if now_ms.saturating_sub(last.at_ms) >= MAX_AGE.as_millis() as i64 {
        return true;
    }
    let moved = (indexed_tracks - last.indexed_tracks).abs();
    moved >= CHURN_MIN_TRACKS && moved as f64 >= last.indexed_tracks.max(1) as f64 * CHURN_SHARE
}

/// The steps of a pass from the rows of `ANALYZE_UNITS`, which come
/// ordered by table. A table with a full (non-partial) index gets one step
/// per index; any other table, and every `WITHOUT ROWID` table, one
/// whole-table step that warms all its b-trees.
fn plan(rows: Vec<sql::AnalyzeUnit>) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut rows = rows.into_iter().peekable();
    while let Some(first) = rows.next() {
        let (table, without_rowid) = (first.table_name.clone(), first.without_rowid);
        let mut group = vec![first];
        group.extend(std::iter::from_fn(|| {
            rows.next_if(|row| row.table_name == table)
        }));
        let by_index = !without_rowid
            && group
                .iter()
                .any(|row| row.index_name.is_some() && !row.partial);
        if by_index {
            units.extend(
                group
                    .into_iter()
                    .filter_map(|row| row.index_name)
                    .map(|index| Unit {
                        table: table.clone(),
                        btrees: vec![index.clone()],
                        index: Some(index),
                    }),
            );
        } else {
            // A `WITHOUT ROWID` table's primary key is the table's own b-tree.
            let mut btrees = vec![table.clone()];
            btrees.extend(
                group
                    .into_iter()
                    .filter(|row| !(without_rowid && row.origin == "pk"))
                    .filter_map(|row| row.index_name),
            );
            units.push(Unit {
                table,
                index: None,
                btrees,
            });
        }
    }
    units
}

impl AnalyzeService {
    /// Wire the service over the database: the read pools for the staleness
    /// checks and the warm reads, the writer lane for the `ANALYZE` steps;
    /// `clock` dates each run.
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self {
            db,
            clock,
            pass: Arc::new(Mutex::new(None)),
        }
    }

    /// Start a pass when the statistics are stale, or go on with a paused
    /// one, and run it to its end; returns whether a pass was recorded.
    /// `keep_going` is asked before each step (the loop beats its heart
    /// there): false pauses the pass.
    ///
    /// Pauses while the WAL hold is on: a refresh is a burst of writes into
    /// a WAL that cannot shrink. The next check carries on from the same
    /// step.
    pub async fn run_if_due(
        &self,
        keep_going: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool, DbError> {
        if self.db.lane().wal_hold().is_on() {
            return Ok(false);
        }
        let mut pass = self.pass.lock().await;
        if pass.is_none() {
            if !self.due().await? {
                return Ok(false);
            }
            *pass = Some(self.start().await?);
        }
        self.drive(&mut pass, keep_going).await
    }

    /// Run a whole pass now, due or not: a fresh one in place of any paused.
    /// It still pauses at the WAL hold.
    pub async fn run(&self) -> Result<(), DbError> {
        let mut pass = self.pass.lock().await;
        *pass = Some(self.start().await?);
        self.drive(&mut pass, &|| true).await.map(|_| ())
    }

    async fn due(&self) -> Result<bool, DbError> {
        let last = self
            .db
            .read("db.analyze.last", |connection| {
                connection
                    .query_row(sql::LAST_ANALYZE.text(), [], sql::LastAnalyze::read)
                    .optional()
                    .map_err(DbError::from)
            })
            .await?;
        let stats_present = self
            .db
            .read("db.analyze.stats_present", |connection| {
                connection
                    .query_row(sql::STATS_PRESENT.text(), [], |row| row.get::<_, bool>(0))
                    .map_err(DbError::from)
            })
            .await?;
        let indexed_tracks = self.indexed_tracks().await?;
        Ok(stale(
            last.map(|last| LastRun {
                at_ms: last.analyzed_at.0,
                indexed_tracks: last.indexed_tracks,
            }),
            stats_present,
            indexed_tracks,
            self.clock.now_ms(),
        ))
    }

    async fn indexed_tracks(&self) -> Result<i64, DbError> {
        self.db
            .read("db.analyze.indexed_tracks", |connection| {
                connection
                    .query_row(sql::INDEXED_TRACKS.text(), [], |row| row.get(0))
                    .map_err(DbError::from)
            })
            .await
    }

    /// A fresh pass over every unit of the schema.
    async fn start(&self) -> Result<Pass, DbError> {
        let rows = self
            .db
            .read("db.analyze.units", |connection| {
                let mut statement = connection.prepare_cached(sql::ANALYZE_UNITS.text())?;
                let rows = statement
                    .query_map([], sql::AnalyzeUnit::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, DbError>(rows)
            })
            .await?;
        let steps: VecDeque<Step> = plan(rows)
            .into_iter()
            .map(|unit| Step { unit, again: false })
            .collect();
        Ok(Pass {
            units: steps.len(),
            steps,
            pages: 0,
            skipped: 0,
            largest_skipped: None,
            started: Instant::now(),
        })
    }

    /// Run the pass's steps in order, then record it. A failed step goes to
    /// the back of the pass for its second try. Returns false when the pass
    /// paused; it stays in `slot` either way until it is recorded.
    async fn drive(
        &self,
        slot: &mut Option<Pass>,
        keep_going: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool, DbError> {
        let Some(pass) = slot.as_mut() else {
            return Ok(false);
        };
        while let Some(step) = pass.steps.pop_front() {
            if self.db.lane().wal_hold().is_on() || !keep_going() {
                pass.steps.push_front(step);
                return Ok(false);
            }
            match self.step(&step.unit).await {
                Ok(pages) => pass.pages += pages,
                Err(missed) => {
                    if let Missed::Failed(error) = &missed {
                        tracing::warn!(
                            table = step.unit.table,
                            index = step.unit.index.as_deref().unwrap_or("none"),
                            error = %error,
                            "planner statistics step failed"
                        );
                    }
                    if step.again {
                        pass.skip(&step.unit, &missed);
                    } else {
                        pass.steps.push_back(Step {
                            unit: step.unit,
                            again: true,
                        });
                    }
                }
            }
            tokio::task::yield_now().await;
        }
        self.record(pass).await?;
        *slot = None;
        Ok(true)
    }

    /// Warm one unit's b-trees, then `ANALYZE` it on the writer lane. Gives
    /// the pages warmed.
    async fn step(&self, unit: &Unit) -> Result<u64, Missed> {
        let mut pages = 0;
        for btree in &unit.btrees {
            match self.warm(btree).await {
                Ok(Some(read)) => pages += read,
                Ok(None) => return Err(Missed::Cold(pages)),
                Err(error) => return Err(Missed::Failed(error)),
            }
        }
        // A bounded sample per index keeps the step's own work small; the
        // estimates stay good enough for plan choice.
        let statement = format!(
            "PRAGMA analysis_limit={ANALYSIS_LIMIT}; ANALYZE main.{}",
            quoted_identifier(unit.index.as_deref().unwrap_or(&unit.table))
        );
        let table = unit.index.is_some().then(|| unit.table.clone());
        let written = self
            .db
            .write(Lane::Background, "db.analyze", move |tx| {
                tx.execute_batch(&statement)?;
                // An index step replaces only its own row, so a table that
                // had a whole-table row and has since gained a full index
                // would keep it for ever. `sqlite_stat1` exists once any
                // `ANALYZE` ran, as the one above did.
                if let Some(table) = table {
                    tx.execute(
                        "DELETE FROM sqlite_stat1 WHERE tbl = ?1 AND idx IS NULL",
                        [table],
                    )?;
                }
                Ok::<_, DbError>(())
            })
            .await;
        match written {
            Ok(()) => Ok(pages),
            Err(DbError::TxTimeout { .. }) => Err(Missed::TimedOut(pages)),
            Err(error) => Err(Missed::Failed(error)),
        }
    }

    /// Walk one b-tree's pages on the long read pool so the step finds them
    /// in the OS cache. Each read lets go after [`WARM_SLICE`] and the next
    /// walks again past it; the pages already read come from the cache.
    /// Gives the pages read, or `None` once a slice could not get past the
    /// last one's end: the cache drops the pages faster than they are read.
    async fn warm(&self, btree: &str) -> Result<Option<u64>, DbError> {
        let mut reached = 0;
        loop {
            let name = btree.to_owned();
            let (read, whole) = self
                .db
                .read_long_async("db.analyze.warm", move |connection| {
                    let started = Instant::now();
                    let mut statement = connection.prepare_cached(sql::BTREE_PAGES.text())?;
                    let mut rows = statement.query([name])?;
                    let mut read = 0_u64;
                    while rows.next()?.is_some() {
                        read += 1;
                        if started.elapsed() >= WARM_SLICE {
                            return Ok::<_, DbError>((read, false));
                        }
                    }
                    Ok((read, true))
                })
                .await?;
            if whole {
                return Ok(Some(read));
            }
            if read <= reached {
                return Ok(None);
            }
            reached = read;
        }
    }

    /// Record the run and make reader connections reload the statistics.
    async fn record(&self, pass: &Pass) -> Result<(), DbError> {
        let indexed_tracks = self.indexed_tracks().await?;
        let at = Millis(self.clock.now_ms());
        self.db
            .write(Lane::Background, "db.analyze.record", move |tx| {
                tx.execute(
                    sql::RECORD_ANALYZE.text(),
                    rusqlite::params![at, indexed_tracks],
                )?;
                // Bump the schema cookie so pooled readers reload the
                // statistics with the schema on their next statement.
                tx.execute_batch(
                    "CREATE TABLE db_planner_stats_reload (x); DROP TABLE db_planner_stats_reload;",
                )?;
                Ok::<_, DbError>(())
            })
            .await?;
        tracing::info!(
            elapsed_ms = pass.started.elapsed().as_millis() as u64,
            indexed_tracks,
            units = pass.units,
            pages = pass.pages,
            skipped = pass.skipped,
            "planner statistics refreshed"
        );
        if let Some((largest, pages)) = &pass.largest_skipped {
            tracing::warn!(
                skipped = pass.skipped,
                largest_skipped = largest.as_str(),
                largest_skipped_pages = pages,
                "planner statistics skipped steps; their indexes keep their last statistics"
            );
        }
        Ok(())
    }
}

impl Pass {
    /// Give up on a unit for this pass.
    fn skip(&mut self, unit: &Unit, missed: &Missed) {
        let name = unit.index.as_deref().unwrap_or(&unit.table);
        tracing::warn!(
            table = unit.table,
            index = unit.index.as_deref().unwrap_or("none"),
            reason = missed.reason(),
            "planner statistics skipped a step; the table may have partial statistics"
        );
        self.skipped += 1;
        let pages = missed.pages();
        if self
            .largest_skipped
            .as_ref()
            .is_none_or(|(_, largest)| pages >= *largest)
        {
            self.largest_skipped = Some((name.to_owned(), pages));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staleness_rules() {
        let day = MAX_AGE.as_millis() as i64;
        let last = Some(LastRun {
            at_ms: 1_000,
            indexed_tracks: 10_000,
        });
        assert!(stale(None, true, MIN_TRACKS, 1_000), "never ran");
        assert!(stale(last, false, 10_000, 1_000), "stats table gone");
        assert!(!stale(last, true, 10_500, 1_000 + day - 1), "fresh");
        assert!(stale(last, true, 10_000, 1_000 + day), "a day old");
        assert!(stale(last, true, 11_000, 1_000), "a scan added a tenth");
        let small = Some(LastRun {
            at_ms: 1_000,
            indexed_tracks: 10,
        });
        assert!(!stale(small, true, 109, 1_000), "small moves are noise");
    }
}
