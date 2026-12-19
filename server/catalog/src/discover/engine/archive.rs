//! Past weeks: each person's weekly sets read back as they were shown,
//! newest first, with what became of every pick, and the albums they kept
//! from them.
//!
//! Reads only. A set and its reasons are a record from the day they were
//! built ([`weekly_store`](super::weekly_store) is their one writer); a
//! pick's state is worked out from the request, library, Later and
//! feedback rows on each read, by the rule the week itself reads, and its
//! arrival from the pick record.

use std::sync::Arc;

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_kernel::page::{Page, PageRequest};
use rusqlite::params;

use super::sources::sql as sources_sql;
use super::weekly::{album_row, week_number};
use crate::discover::feedback::FeedbackTarget;
use crate::discover::models::{
    AnswerCounts, FoundOnDiscover, FoundPick, PastPick, PastWeek, PastWeeksPage, PickAnswer,
    PickEvidence, PickReason, PickReasonKind, WeeksRecord,
};
use crate::local::view::LibraryView;
use crate::local::view::kept::{mine_rows, values};

/// Weeks a page holds unless asked for fewer.
pub const PAGE_DEFAULT: usize = 8;
/// The most weeks a page holds.
pub const PAGE_MAX: usize = 20;
/// How long after its arrival a kept pick can be "still played": plays
/// past it, within the pick record's 90 days, count.
const MONTH_MS: i64 = 30 * 86_400_000;

/// What narrows the picks of past weeks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WeeksFilter {
    /// Only picks with this answer.
    pub answer: Option<PickAnswer>,
    /// Only picks whose title or artist holds this, lowercased.
    pub text: Option<String>,
}

/// The JSON list of the states counted as `answer`.
fn states_json(answer: PickAnswer) -> String {
    let states: Vec<&str> = answer
        .states()
        .into_iter()
        .map(|state| state.as_str())
        .collect();
    serde_json::to_string(&states).unwrap_or_else(|_| "[]".to_owned())
}

/// A pick's reason as it was shown: from its stored evidence, else its
/// stored line, which a set holds only for picks through the person's
/// artists.
fn shown_reason(evidence: &str, line: &str) -> PickReason {
    match serde_json::from_str::<PickEvidence>(evidence) {
        Ok(evidence) => evidence.reason,
        Err(error) => {
            tracing::warn!(%error, "a kept pick's evidence does not read; its line stands");
            PickReason {
                kind: PickReasonKind::YourArtists,
                line: line.to_owned(),
                artists: Vec::new(),
            }
        }
    }
}

/// Each person's past weeks and what they kept from them.
#[derive(Clone)]
pub struct PastWeeks {
    db: Db,
    clock: Arc<dyn Clock>,
}

impl PastWeeks {
    /// The past weeks over `db`, their states read at `clock`'s time.
    pub fn new(db: Db, clock: Arc<dyn Clock>) -> Self {
        Self { db, clock }
    }

    /// One page of `user_id`'s sets, newest first, each with its picks
    /// that match `filter`, in order; a set none of whose picks match is
    /// left out. The first page also carries the record of every set.
    ///
    /// # Errors
    ///
    /// A read's failure.
    pub async fn page(
        &self,
        view: &LibraryView,
        paging: PageRequest<i64>,
        filter: WeeksFilter,
    ) -> Result<PastWeeksPage, DbError> {
        let now_ms = self.clock.now_ms();
        // The record is a read of its own: it counts every set, and a
        // page read a moment apart need not agree with it.
        let record = match paging.after {
            None => Some(self.record(view, now_ms).await?),
            Some(_) => None,
        };
        let before = paging.after.unwrap_or(i64::MAX);
        let limit = paging.limit;
        let view = view.clone();
        let states = filter.answer.map(states_json);
        let rows = self
            .db
            .read("discover.weeks.page", move |conn| {
                let user = view.user_id();
                mine_rows(
                    conn,
                    &view,
                    sources_sql::past_weeks_page,
                    &values(params![
                        user,
                        Millis(before),
                        Millis(now_ms),
                        FeedbackTarget::Album,
                        FeedbackTarget::Artist,
                        i64::try_from(limit + 1).unwrap_or(i64::MAX),
                        states,
                        filter.text,
                    ])?,
                    sources_sql::PastWeekPickRow::read,
                )
                .map_err(DbError::from)
            })
            .await?;
        let mut weeks: Vec<PastWeek> = Vec::new();
        for row in rows {
            let week_start_at = row.week_start_at.0;
            if weeks
                .last()
                .is_none_or(|week| week.week_start_at != week_start_at)
            {
                weeks.push(PastWeek {
                    week_start_at,
                    week_number: week_number(week_start_at),
                    tally: AnswerCounts::default(),
                    picks: Vec::new(),
                });
            }
            let Some(week) = weeks.last_mut() else {
                continue;
            };
            let answer = PickAnswer::of(row.state);
            week.tally.add(answer, 1);
            if !row.matches {
                continue;
            }
            let kept = answer == PickAnswer::Kept;
            week.picks.push(PastPick {
                pick_no: row.pick_no,
                album: album_row(
                    &row.release_group_mbid,
                    &row.title,
                    &row.artist_name,
                    &row.artist_mbid,
                    row.primary_type.as_deref(),
                    row.first_release_date.as_deref(),
                ),
                reason: shown_reason(&row.evidence, &row.reason_line),
                state: row.state,
                arrived_at: row.arrived_at.filter(|_| kept).map(|at| at.0),
                plays: row.plays.filter(|plays| kept && *plays > 0),
            });
        }
        Ok(PastWeeksPage {
            page: Page::cut(weeks, limit, |week| week.week_start_at),
            record,
        })
    }

    /// What every set of `view`'s person came to at `now_ms`.
    async fn record(&self, view: &LibraryView, now_ms: i64) -> Result<WeeksRecord, DbError> {
        let view = view.clone();
        let rows = self
            .db
            .read("discover.weeks.record", move |conn| {
                let user = view.user_id();
                mine_rows(
                    conn,
                    &view,
                    sources_sql::past_weeks_record,
                    &values(params![
                        user,
                        Millis(i64::MAX),
                        Millis(now_ms),
                        FeedbackTarget::Album,
                        FeedbackTarget::Artist,
                        Millis(now_ms - MONTH_MS),
                    ])?,
                    sources_sql::PastWeeksTally::read,
                )
                .map_err(DbError::from)
            })
            .await?;
        let mut answers = AnswerCounts::default();
        let mut first_arrival: Option<i64> = None;
        let (mut month_on, mut still_played) = (0, 0);
        for row in &rows {
            let answer = PickAnswer::of(row.state);
            answers.add(answer, row.picks);
            if answer == PickAnswer::Kept {
                month_on += row.month_on;
                still_played += row.still_played;
                if let Some(at) = row.arrived_at {
                    first_arrival = Some(first_arrival.map_or(at.0, |first| first.min(at.0)));
                }
            }
        }
        // Unknown until a kept pick is a month past its arrival: never a
        // zero standing for "not yet".
        let month_on = Some(month_on).filter(|kept| *kept > 0);
        Ok(WeeksRecord {
            picked: rows.iter().map(|row| row.picks).sum(),
            sampled: rows.iter().map(|row| row.sampled).sum(),
            answers,
            counted_from_at: first_arrival.map(|at| at + MONTH_MS),
            month_on,
            still_played: month_on.map(|_| still_played),
        })
    }

    /// The albums `user_id` kept from their sets, each with the first week
    /// it was picked, newest week first.
    ///
    /// # Errors
    ///
    /// The read's failure.
    pub async fn found(&self, view: &LibraryView) -> Result<FoundOnDiscover, DbError> {
        let now_ms = self.clock.now_ms();
        let view = view.clone();
        let kept = states_json(PickAnswer::Kept);
        let rows = self
            .db
            .read("discover.weeks.found", move |conn| {
                let user = view.user_id();
                mine_rows(
                    conn,
                    &view,
                    sources_sql::past_weeks_found,
                    &values(params![
                        user,
                        Millis(i64::MAX),
                        Millis(now_ms),
                        FeedbackTarget::Album,
                        FeedbackTarget::Artist,
                        kept,
                    ])?,
                    sources_sql::FoundPickRow::read,
                )
                .map_err(DbError::from)
            })
            .await?;
        Ok(FoundOnDiscover {
            items: rows
                .into_iter()
                .map(|row| FoundPick {
                    release_group_mbid: row.release_group_mbid,
                    week_start_at: row.week_start_at.0,
                    week_number: week_number(row.week_start_at.0),
                })
                .collect(),
        })
    }
}
