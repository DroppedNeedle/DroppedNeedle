//! Wanted-watcher loop: enrols failed/partial requests and re-checks due watches.

use std::collections::HashSet;
use std::sync::Arc;

use super::follow::album_dispatch;
use super::{UNREAD_RETRY, epoch};
use crate::dispatch::{DispatchOrigin, DownloadDispatch};
use crate::downloads::worker::in_try_order;
use crate::flows::seams::{FlowEvent, TickSink};
use crate::flows::stores::LibraryPresence;
use crate::requests::error::RequestsError;
use crate::requests::ledger::{RequestStatus, WantedWatch, WatchKind, WatchOutcome, WatchState};
use crate::requests::models::RequestKind;
use crate::requests::settle::announce_fulfilled;
use crate::requests::sqlite::{RequestStore, WantedStore, WatchCheck};
use crate::search_jobs::review::{Verdict, look};
use crate::target::Targets;
use droppedneedle_kernel::events::{UserNotice, WantedNotice};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::WantedWatcher;

/// Wanted-watcher settings, re-read every sweep so flipping the toggle
/// needs no restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WantedSettings {
    /// The watcher runs at all.
    pub enabled: bool,
    /// Also enrol `incomplete` (partial-album) rows, not just `failed`.
    pub watch_partial_albums: bool,
    /// Due watches checked per sweep, at most.
    pub max_checks_per_sweep: usize,
    /// Dispatch on a copy the download would take. Off means badge-only:
    /// candidates tick `wanted.found` and wait for a hand dispatch instead,
    /// as copies DroppedNeedle is unsure of always do.
    pub auto_download_on_find: bool,
}

impl WantedSettings {
    /// The watcher settings the `wanted` section sets.
    pub fn from_section(section: &WantedWatcher) -> Self {
        Self {
            enabled: section.enabled,
            watch_partial_albums: section.watch_partial_albums,
            max_checks_per_sweep: crate::settings::clamp_usize(section.max_checks_per_sweep).max(1),
            auto_download_on_find: section.auto_download_on_find,
        }
    }
}

/// What one wanted sweep accomplished.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WantedSummary {
    /// Requests newly enrolled as watches.
    pub enrolled: usize,
    /// Due watches checked.
    pub checked: usize,
    /// Watches that auto-dispatched a download.
    pub dispatched: usize,
    /// Watches satisfied from the library.
    pub fulfilled: usize,
    /// Watches that errored (each isolated, the sweep continued).
    pub errors: usize,
}

/// Wanted-watcher dependencies.
pub struct WantedDeps {
    /// The watcher settings, read fresh every sweep.
    pub settings: Live<WantedWatcher>,
    /// Watch registry (shared with the wanted view).
    pub watches: WantedStore,
    /// Request ledger for enrolment.
    pub ledger: RequestStore,
    /// The download sources a watch searches: those turned on, plugin
    /// sources included.
    pub sources: Arc<crate::downloads::worker::WorkerSettings>,
    /// Download dispatch.
    pub downloads: Arc<DownloadDispatch>,
    /// Library presence for satisfaction checks.
    pub library: Arc<LibraryPresence>,
    /// What each watch's download would search for, and release-group dates
    /// from MusicBrainz for the recheck cadence.
    pub targets: Arc<Targets>,
    /// Durable ticks.
    pub ticks: Arc<dyn TickSink>,
}

/// Run one wanted sweep: enrol availability-dead requests, then
/// check due watches. A watch whose album has files held for its owner
/// waits without taking a check. Disabled reads as an empty pass. One bad
/// watch never kills the sweep.
pub async fn wanted_tick(now: i64, deps: &WantedDeps) -> WantedSummary {
    let Some(section) = deps.settings.read() else {
        return WantedSummary::default();
    };
    let settings = WantedSettings::from_section(&section);
    if !settings.enabled {
        return WantedSummary::default();
    }
    let mut summary = WantedSummary {
        enrolled: enrol_watches(now, &settings, deps).await,
        ..WantedSummary::default()
    };
    let held = match deps.watches.held_albums().await {
        Ok(held) => held,
        Err(error) => {
            tracing::warn!(?error, "wanted sweep could not read the held albums");
            summary.errors += 1;
            return summary;
        }
    };
    // Each held album is at most one watch, so listing that many more keeps
    // the held ones from taking a check.
    let limit = settings.max_checks_per_sweep.saturating_add(held.len());
    let due = match deps.watches.list_due(epoch(now), limit).await {
        Ok(due) => due,
        Err(error) => {
            tracing::warn!(?error, "wanted sweep could not list due watches");
            summary.errors += 1;
            return summary;
        }
    };
    for watch in due {
        if summary.checked >= settings.max_checks_per_sweep {
            break;
        }
        match check_watch(now, &settings, deps, &watch, &held, &mut summary).await {
            Ok(Checked::Held) => {}
            Ok(Checked::Yes) => summary.checked += 1,
            Err(error) => {
                tracing::warn!(key = %watch.key, ?error, "wanted check failed");
                summary.checked += 1;
                summary.errors += 1;
            }
        }
    }
    summary
}

/// Whether a due watch took one of the sweep's checks.
enum Checked {
    /// It was checked, whatever came of it.
    Yes,
    /// Its album has files held for its owner: it waits for their decision.
    Held,
}

/// Check one due watch: satisfied from the library, dispatched on a copy
/// the download would take, badged on one it is unsure of (or on any when
/// auto-download is off), or rescheduled quietly. A watch whose album has
/// files in `held` for its owner is only rescheduled, and so is one whose
/// tracklist no download kept while MusicBrainz is down.
async fn check_watch(
    now: i64,
    settings: &WantedSettings,
    deps: &WantedDeps,
    watch: &WantedWatch,
    held: &HashSet<(String, String)>,
    summary: &mut WantedSummary,
) -> Result<Checked, RequestsError> {
    let at = epoch(now);
    let satisfied = match watch.kind {
        WatchKind::Missing => deps.library.contains(&watch.key).await,
        WatchKind::Partial => deps.library.is_complete(&watch.key).await,
    };
    if satisfied {
        let fulfilled = deps
            .ledger
            .settle_in_library(&watch.key, WatchOutcome::InLibrary, at)
            .await?;
        announce_fulfilled(deps.ticks.as_ref(), fulfilled, now);
        notify_wanted(deps, watch, UserNotice::WantedFulfilled, |_| {});
        summary.fulfilled += 1;
        return Ok(Checked::Yes);
    }
    // Another copy would only be held beside the one waiting for a
    // person: no search, and the watch keeps its streak.
    if held.contains(&(watch.user_id.clone(), watch.key.to_lowercase())) {
        let date = watch_date(
            &deps.targets,
            &watch.key,
            watch.first_release_date.as_deref(),
            watch.year,
        )
        .await;
        let wait = interval_seconds(date.schedule.as_deref(), watch.quiet_streak, now);
        let next = at + u64::try_from(wait).unwrap_or(0);
        tracing::debug!(key = %watch.key, next, "wanted check waits on held files");
        deps.watches.postpone(&watch.key, next, date.found).await?;
        return Ok(Checked::Held);
    }
    let sources = deps.sources.sources();
    let Some(config) = deps.sources.config().filter(|_| !sources.is_empty()) else {
        // No source is on, or the download settings do not read: the watch
        // stays due, unrecorded, and is checked once that changes.
        tracing::debug!(key = %watch.key, "wanted check waits for a download source");
        return Ok(Checked::Yes);
    };
    let request = deps.ledger.get(RequestKind::Album, &watch.key).await?;
    let (target, plan) = deps.targets.watched(watch, request.as_ref()).await;
    if target.tracklist_unread {
        // No copy could be judged, so none is searched for. Record the error
        // outcome and postpone without inflating check_count or quiet_streak.
        tracing::warn!(
            key = %watch.key,
            "wanted check could not read MusicBrainz tracklist; postponing"
        );
        let next = at + UNREAD_RETRY.as_secs();
        deps.watches.postpone_error(&watch.key, next, at).await?;
        summary.errors += 1;
        return Ok(Checked::Yes);
    }
    let ordered: Vec<_> = in_try_order(&sources, &config.source_order)
        .into_iter()
        .cloned()
        .collect();
    let found = look(
        &deps.targets,
        &ordered,
        &target,
        &watch.key,
        Some(&plan),
        config.review,
        &watch.key,
    )
    .await;
    let date = watch_date(
        &deps.targets,
        &watch.key,
        watch.first_release_date.as_deref(),
        watch.year,
    )
    .await;
    let next = |streak: u32| {
        at + u64::try_from(interval_seconds(date.schedule.as_deref(), streak, now)).unwrap_or(0)
    };
    let first_release_date = date.found;
    let check = |quiet_streak: u32, outcome: WatchOutcome| WatchCheck {
        quiet_streak,
        next_check_at: next(quiet_streak),
        now: at,
        outcome,
        first_release_date: first_release_date.clone(),
        seen: Vec::new(),
        new_candidates: None,
    };
    let take = matches!(found.verdict, Verdict::Take(_)) && settings.auto_download_on_find;
    // What the owner may be told of, the same files from two peers once.
    let mut seen: Vec<(String, String)> = found
        .candidates
        .iter()
        .filter(|candidate| candidate.is_copy() && candidate.holds_half())
        .map(|candidate| (candidate.view.source.clone(), candidate.seen_identity()))
        .collect();
    seen.sort();
    seen.dedup();
    match found.verdict {
        Verdict::Take(_) | Verdict::Park if take || !seen.is_empty() => {
            // A stop, a cancel or a re-ask waiting for approval may have
            // arrived while the sources were searched: a person decides
            // first. A stopped watch stays stopped; a waiting one is listed
            // again once the request is decided.
            let still_watching = deps
                .watches
                .get(&watch.key)
                .await?
                .is_some_and(|current| current.state == WatchState::Watching);
            if !still_watching {
                return Ok(Checked::Yes);
            }
            let row = deps.ledger.get(RequestKind::Album, &watch.key).await?;
            if row.as_ref().is_some_and(|row| {
                matches!(
                    row.status,
                    RequestStatus::AwaitingApproval | RequestStatus::Cancelling
                )
            }) {
                return Ok(Checked::Yes);
            }
            if !take {
                // Only copies the watch has not seen before badge it and
                // tell the owner.
                let known = deps.watches.seen(&watch.key).await?;
                let fresh = seen.iter().filter(|pair| !known.contains(*pair)).count();
                if fresh == 0 {
                    let streak = watch.quiet_streak.saturating_add(1);
                    deps.watches
                        .record_check(
                            &watch.key,
                            WatchCheck {
                                seen,
                                ..check(streak, WatchOutcome::Seen)
                            },
                        )
                        .await?;
                    return Ok(Checked::Yes);
                }
                let fresh = u32::try_from(fresh).unwrap_or(u32::MAX);
                // With no tracklist any folder by the artist may be listed:
                // that is no reason to look again sooner.
                let streak = if found.verdict == Verdict::Park && target.tracklist.is_empty() {
                    watch.quiet_streak.saturating_add(1)
                } else {
                    0
                };
                deps.watches
                    .record_check(
                        &watch.key,
                        WatchCheck {
                            seen,
                            new_candidates: Some(fresh),
                            ..check(streak, WatchOutcome::Found)
                        },
                    )
                    .await?;
                deps.ticks.emit(
                    "wanted.found",
                    &format!(
                        "wanted {} has {fresh} new candidate(s) (badge-only)",
                        watch.key
                    ),
                    now,
                );
                notify_wanted(deps, watch, UserNotice::WantedNewCandidates, |notice| {
                    notice.new_candidates = Some(fresh);
                });
                return Ok(Checked::Yes);
            }
            // A cancel between this read and the link fails the link.
            let generation = row.as_ref().map(|row| row.generation);
            let mut dispatch = album_dispatch(
                &watch.user_id,
                &watch.key,
                &watch.artist_name,
                &watch.album_title,
                DispatchOrigin::Wanted,
                // One dispatch per check slot: a crash between the dispatch
                // and the reschedule answers the same task next time.
                Some(format!("wanted:{}:{}", watch.key, watch.check_count)),
            );
            dispatch.release_mbid = row.and_then(|row| row.release_mbid);
            match deps.downloads.dispatch(&dispatch).await {
                Ok(outcome) => {
                    let task_id = outcome.task_id().to_owned();
                    let linked = deps
                        .ledger
                        .link_task(RequestKind::Album, &watch.key, &task_id, generation)
                        .await?
                        .is_some();
                    if !linked && outcome.started() && cancelled_meanwhile(deps, watch).await? {
                        // The request was cancelled or rejected after the check above:
                        // the download it never asked for stops too.
                        if let Err(cause) = deps.downloads.cancel(&task_id).await {
                            tracing::warn!(%task_id, %cause, "wanted dispatch cancel failed");
                        }
                        return Ok(Checked::Yes);
                    }
                    deps.watches
                        .record_check(
                            &watch.key,
                            WatchCheck {
                                seen,
                                ..check(0, WatchOutcome::Dispatched)
                            },
                        )
                        .await?;
                    if !outcome.started() {
                        // Another download of the album is already working.
                        return Ok(Checked::Yes);
                    }
                    deps.ticks.emit(
                        "wanted.dispatched",
                        &format!("wanted {} auto-dispatched as {task_id}", watch.key),
                        now,
                    );
                    notify_wanted(deps, watch, UserNotice::WantedAutoDispatched, |notice| {
                        notice.task_id = Some(task_id.clone());
                    });
                    summary.dispatched += 1;
                }
                Err(cause) => {
                    tracing::warn!(key = %watch.key, %cause, "wanted dispatch failed");
                    deps.watches
                        .record_check(&watch.key, check(0, WatchOutcome::Error))
                        .await?;
                    summary.errors += 1;
                }
            }
        }
        _ if found.candidates.is_empty() && found.failed == sources.len() => {
            // A per-want failure reschedules normally with a reset streak:
            // one bad want never kills the sweep.
            tracing::warn!(key = %watch.key, "wanted search failed: every download source failed");
            deps.watches
                .record_check(&watch.key, check(0, WatchOutcome::Error))
                .await?;
            summary.errors += 1;
        }
        _ => {
            let streak = watch.quiet_streak.saturating_add(1);
            // A refused folder of another album is no copy of this one.
            let refused = found
                .candidates
                .iter()
                .any(|candidate| candidate.is_refused() && candidate.holds_half());
            let outcome = if refused {
                WatchOutcome::OutsideSettings
            } else {
                WatchOutcome::Quiet
            };
            deps.watches
                .record_check(&watch.key, check(streak, outcome))
                .await?;
        }
    }
    Ok(Checked::Yes)
}

/// Whether the watch's request reads cancelled, mid-cancel or rejected now.
async fn cancelled_meanwhile(
    deps: &WantedDeps,
    watch: &WantedWatch,
) -> Result<bool, RequestsError> {
    Ok(deps
        .ledger
        .get(RequestKind::Album, &watch.key)
        .await?
        .is_some_and(|row| {
            matches!(
                row.status,
                RequestStatus::Cancelled | RequestStatus::Cancelling | RequestStatus::Rejected
            )
        }))
}

/// Tell the watch's owner what the watcher did.
fn notify_wanted(
    deps: &WantedDeps,
    watch: &WantedWatch,
    kind: fn(WantedNotice) -> UserNotice,
    extra: impl FnOnce(&mut WantedNotice),
) {
    let mut notice = WantedNotice::new(&watch.key, &watch.artist_name, &watch.album_title);
    extra(&mut notice);
    deps.ticks.announce(FlowEvent::Notify {
        user_id: watch.user_id.clone(),
        notice: kind(notice),
    });
}

/// Enrol availability-dead album requests as watches: `failed` rows, plus
/// `incomplete` rows when the partial toggle is on. Never auto-revives a
/// stopped or removed watch, skips rows with no requester, and skips rows whose
/// linked task is still active or waits on a held file.
async fn enrol_watches(now: i64, settings: &WantedSettings, deps: &WantedDeps) -> usize {
    let mut statuses = vec![(RequestStatus::Failed, WatchKind::Missing)];
    if settings.watch_partial_albums {
        statuses.push((RequestStatus::Incomplete, WatchKind::Partial));
    }
    let mut enrolled = 0;
    for (status, kind) in statuses {
        let rows = match deps.ledger.to_watch(status).await {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(%status, ?error, "wanted enrolment could not read requests");
                continue;
            }
        };
        if rows.is_empty() {
            continue;
        }
        let keys: Vec<String> = rows.iter().map(|row| row.key.clone()).collect();
        let task_ids: Vec<String> = rows.iter().filter_map(|row| row.task_id.clone()).collect();
        let tasks = match deps.downloads.tasks_by_ids(&task_ids).await {
            Ok(tasks) => Some(tasks),
            Err(cause) => {
                tracing::warn!(%cause, "wanted enrolment task batch read failed");
                None
            }
        };
        let watches = match deps.watches.get_many(&keys).await {
            Ok(watches) => watches,
            Err(error) => {
                tracing::warn!(%status, ?error, "wanted enrolment watch batch read failed");
                continue;
            }
        };
        let mut candidates = Vec::new();
        for row in rows {
            let Some(user_id) = row.user_id.clone().filter(|user| !user.is_empty()) else {
                continue;
            };
            if let Some(task_id) = row.task_id.as_deref() {
                let Some(tasks) = tasks.as_ref() else {
                    continue;
                };
                if let Some(task) = tasks.get(task_id)
                    && (!task.status.is_terminal() || task.held_for_review)
                {
                    continue;
                }
            }
            let stored = match watches.get(&row.key.to_lowercase()) {
                // Enrolment never touches a live or stopped watch.
                Some(watch) if watch.state != WatchState::Fulfilled => continue,
                existing => existing.and_then(|watch| watch.first_release_date.clone()),
            };
            candidates.push((row, user_id, stored));
        }
        if candidates.is_empty() {
            continue;
        }
        let candidate_keys: Vec<String> = candidates
            .iter()
            .map(|(row, _, _)| row.key.clone())
            .collect();
        let satisfied = match kind {
            WatchKind::Missing => deps.library.owned_set(&candidate_keys).await,
            WatchKind::Partial => deps.library.complete_set(&candidate_keys).await,
        };
        for (row, user_id, stored) in candidates {
            if satisfied.contains(&row.key) {
                continue;
            }
            let date = watch_date(&deps.targets, &row.key, stored.as_deref(), row.year).await;
            let watch = WantedWatch {
                key: row.key.clone(),
                user_id,
                user_name: None,
                artist_name: row.artist_name.clone(),
                album_title: row.album_title.clone(),
                artist_mbid: row.artist_mbid.clone(),
                year: row.year,
                cover_url: None,
                kind,
                state: WatchState::Watching,
                created_at: epoch(now),
                first_release_date: date.found,
                check_count: 0,
                quiet_streak: 0,
                next_check_at: epoch(now + interval_seconds(date.schedule.as_deref(), 0, now)),
                new_candidate_count: 0,
                last_outcome: None,
            };
            match deps.watches.enrol(watch).await {
                Ok(true) => {
                    deps.ticks.emit(
                        "wanted.enrolled",
                        &format!("wanted {} enrolled from {status} request", row.key),
                        now,
                    );
                    enrolled += 1;
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(key = %row.key, ?error, "wanted enrolment write failed");
                }
            }
        }
    }
    enrolled
}

/// When a watch's album first came out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchDate {
    /// A date MusicBrainz gave on this lookup, for the watch to keep.
    pub found: Option<String>,
    /// The date the recheck cadence reads: the stored or found date, else
    /// the request's year. The year alone is never stored.
    pub schedule: Option<String>,
}

/// A watch's release date: the one it holds, else the release group's
/// first release date from MusicBrainz (one lookup), else the request's
/// year, else none. A failed lookup finds nothing, so the next check
/// tries again.
pub async fn watch_date(
    targets: &Targets,
    release_group_mbid: &str,
    stored: Option<&str>,
    year: Option<i32>,
) -> WatchDate {
    if let Some(date) = stored {
        return WatchDate {
            found: None,
            schedule: Some(date.to_owned()),
        };
    }
    let found = targets.first_release_date(release_group_mbid).await;
    let schedule = found
        .clone()
        .or_else(|| year.map(|year| format!("{year:04}")));
    WatchDate { found, schedule }
}

/// Quiet streak at which old releases back off from 14 to 28 days.
pub const QUIET_DOUBLING_STREAK: u32 = 10;

/// Age-based recheck cadence in seconds:
/// under 30 days old → 2 days; under 90 → 4; under a year → 7; older or
/// unknown → 14, or 28 past the quiet-doubling streak. Unknown release
/// date reads as old. Day granularity (the table bands are days wide).
pub fn interval_seconds(first_release_date: Option<&str>, quiet_streak: u32, now: i64) -> i64 {
    const DAY: i64 = 86_400;
    let age_days = first_release_date
        .and_then(partial_date_day)
        .map(|day| now.div_euclid(DAY) - day)
        .map(|age| age.max(0));
    let days: i64 = match age_days {
        Some(age) if age < 30 => 2,
        Some(age) if age < 90 => 4,
        Some(age) if age < 365 => 7,
        _ if quiet_streak >= QUIET_DOUBLING_STREAK => 28,
        _ => 14,
    };
    days * DAY
}

/// The day a partial MusicBrainz date (`YYYY`, `YYYY-MM`, or
/// `YYYY-MM-DD`) starts on, in days from the unix epoch. `None` for a date
/// that does not exist.
fn partial_date_day(value: &str) -> Option<i64> {
    let mut parts = value.split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let mut field = || parts.next().map_or(Some(1), |part| part.parse::<u8>().ok());
    let month = time::Month::try_from(field()?).ok()?;
    let day = field()?;
    if parts.next().is_some() {
        return None;
    }
    let date = time::Date::from_calendar_date(year, month, day).ok()?;
    Some(
        date.midnight()
            .assume_utc()
            .unix_timestamp()
            .div_euclid(86_400),
    )
}
