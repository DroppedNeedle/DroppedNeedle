//! Follow new-release poll loop: observes due followed artists and enqueues new releases.

use std::collections::HashSet;
use std::sync::Arc;

use super::{FOLLOW_ARTIST_REPOLL, FOLLOW_ARTIST_RETRY, FOLLOW_MAX_ARTISTS_PER_TICK, epoch};
use crate::dispatch::{DispatchOrigin, DispatchRequest, DispatchTarget, DownloadDispatch};
use crate::flows::seams::{FlowEvent, ObservedRelease, TickSink};
use crate::flows::stores::LibraryPresence;
use crate::follows::cursors::{FeedRelease, FollowCursor, Follower, PendingRelease};
use crate::follows::{Follows, PLACEHOLDER_ARTIST};
use crate::requests::service::{
    FollowIntake, FollowRelease, RequestsService, normalize_future_release_date,
};
use crate::search::MusicBrainzReleasePoll;
use droppedneedle_catalog::metadata::mapping::{should_include_release, type_set};
use droppedneedle_kernel::events::{AutoDownloadEnqueued, UserNotice};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::UserPreferences;

/// What one follow poll accomplished.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FollowSummary {
    /// Artists polled this tick.
    pub artists_polled: usize,
    /// Artists baselined (first poll records, never emits).
    pub baselined: usize,
    /// New releases added to the feed.
    pub new_releases: usize,
    /// Downloads started: new releases, and follow requests that waited
    /// for quota room.
    pub enqueued: usize,
    /// Artists that errored (each isolated).
    pub errors: usize,
}

/// Follow-poll dependencies.
pub struct FollowDeps {
    /// Cursors, auto-download followers and the feed.
    pub follows: Follows,
    /// Release-page provider.
    pub poll: Arc<MusicBrainzReleasePoll>,
    /// Download dispatch.
    pub downloads: Arc<DownloadDispatch>,
    /// Request intake: a follow download is a request of the follower's.
    pub requests: Arc<RequestsService>,
    /// Library presence: owned albums never enter the feed or download.
    pub library: Arc<LibraryPresence>,
    /// Durable ticks.
    pub ticks: Arc<dyn TickSink>,
    /// Release-type preferences, read once per tick.
    pub preferences: Live<UserPreferences>,
    /// Today provider (`YYYY-MM-DD`, UTC), so tests pin the cursor date.
    pub today: Arc<dyn Fn() -> String + Send + Sync>,
}

/// Run one follow poll: poll at most
/// [`FOLLOW_MAX_ARTISTS_PER_TICK`] due artists, each at most once a day
/// ([`FOLLOW_ARTIST_REPOLL`]), an hour after a failure. A first poll
/// records every release group as a baseline and emits nothing. Later
/// polls add to the feed the releases that are new to the artist, match
/// the release-type preferences, are not in the library and carry a
/// complete date on or after the prior poll. When an auto-download
/// follower exists, those releases are queued for download once their
/// date arrives.
pub async fn follow_tick(now: i64, deps: &FollowDeps) -> FollowSummary {
    let mut summary = FollowSummary::default();
    let today = (deps.today)();
    // Released today (or in the week the server was off): told once,
    // whoever visits, so it runs before the activity check.
    if let Err(error) = deps.follows.announce_released(&today).await {
        tracing::warn!(?error, "follow releases not announced");
        summary.errors += 1;
    }
    // Unreadable release-type preferences skip the pass: cursors stay due,
    // no release is recorded or marked known, and waiting rows keep
    // waiting until the preferences read again.
    let Some(preferences) = deps.preferences.read() else {
        return summary;
    };
    let types = ReleaseTypes::from_preferences(&preferences);
    summary.enqueued += start_waiting(deps, now).await;
    // Pause background follow polling when nobody has visited in 30 days.
    const FOLLOW_INACTIVE_MS: i64 = 30 * 86_400_000;
    let now_ms = now.saturating_mul(1_000);
    let auth_db = deps.follows.db().db();
    match droppedneedle_auth::sqlite::seen_since(auth_db, now_ms.saturating_sub(FOLLOW_INACTIVE_MS))
        .await
    {
        Ok(recent) if recent.is_empty() => return summary,
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(%error, "follow poll could not read recent user activity");
            return summary;
        }
    }
    let due = match deps
        .follows
        .list_due(now, FOLLOW_MAX_ARTISTS_PER_TICK)
        .await
    {
        Ok(due) => due,
        Err(error) => {
            tracing::warn!(?error, "follow poll could not list due artists");
            summary.errors += 1;
            return summary;
        }
    };
    for mut cursor in due {
        summary.artists_polled += 1;
        let mut feed = Vec::new();
        let mut polled_name = None;
        match deps.poll.poll_releases(&cursor.artist_mbid).await {
            Ok(polled) => {
                let from_cache = polled.from_cache;
                let releases = polled.releases;
                polled_name = polled.artist_name;
                // A follow still named the placeholder takes MusicBrainz's
                // name, so this poll's feed rows and downloads carry it.
                if cursor.artist_name == PLACEHOLDER_ARTIST
                    && let Some(name) = &polled_name
                {
                    cursor.artist_name = name.clone();
                }
                if cursor.baselined {
                    let observed =
                        observe_artist(deps, &mut cursor, &releases, &today, &types, now).await;
                    summary.new_releases += observed.feed.len();
                    summary.enqueued += observed.enqueued;
                    feed = observed.feed;
                } else {
                    cursor.baselined = true;
                    summary.baselined += 1;
                    // Baseline polls never auto-download existing inventory, but
                    // seed strictly future releases into the feed so Upcoming
                    // Radar shows already-announced albums immediately.
                    for row in &releases {
                        if types.includes(row)
                            && normalize_future_release_date(
                                row.first_release_date.as_deref(),
                                &today,
                            )
                            .is_some()
                            && !deps.library.contains(&row.rg_mbid).await
                        {
                            feed.push(feed_row(row));
                        }
                    }
                }
                cursor
                    .known
                    .extend(releases.iter().map(|row| row.rg_mbid.to_lowercase()));
                if !from_cache || cursor.cursor_date.is_none() {
                    cursor.cursor_date = Some(today.clone());
                }
                cursor.next_poll_at = now + FOLLOW_ARTIST_REPOLL.as_secs() as i64;
            }
            Err(cause) => {
                tracing::warn!(artist = %cursor.artist_mbid, %cause, "follow poll failed");
                summary.errors += 1;
                cursor.next_poll_at = now + FOLLOW_ARTIST_RETRY.as_secs() as i64;
            }
        }
        if let Err(error) = deps
            .follows
            .record_poll(&cursor, &feed, polled_name.as_deref())
            .await
        {
            tracing::warn!(artist = %cursor.artist_mbid, ?error, "follow cursor write failed");
            summary.errors += 1;
        }
    }
    summary
}

/// The release-type filter of the user preferences, normalised once.
struct ReleaseTypes {
    primary: HashSet<String>,
    secondary: HashSet<String>,
}

impl ReleaseTypes {
    fn from_preferences(preferences: &UserPreferences) -> Self {
        Self {
            primary: type_set(&preferences.primary_types),
            secondary: type_set(&preferences.secondary_types),
        }
    }

    fn includes(&self, row: &ObservedRelease) -> bool {
        should_include_release(
            row.primary_type.as_deref(),
            &row.secondary_types,
            Some(&self.primary),
            Some(&self.secondary),
            true,
        )
    }
}

/// What one baselined artist's poll found.
struct Observed {
    /// New releases for the feed.
    feed: Vec<FeedRelease>,
    /// Downloads queued.
    enqueued: usize,
}

/// Find the artist's new releases, hold them for auto-download when
/// someone wants that, and queue the held ones whose date has come.
async fn observe_artist(
    deps: &FollowDeps,
    cursor: &mut FollowCursor,
    releases: &[ObservedRelease],
    today: &str,
    types: &ReleaseTypes,
    now: i64,
) -> Observed {
    let mut fresh = Vec::new();
    for row in fresh_releases(cursor, releases, today, types) {
        if deps.library.contains(&row.rg_mbid).await {
            continue;
        }
        fresh.push(row);
    }
    let followers = if fresh.is_empty() && cursor.pending.is_empty() {
        Vec::new()
    } else {
        match deps.follows.auto_followers(&cursor.artist_mbid).await {
            Ok(followers) => followers,
            Err(error) => {
                tracing::warn!(artist = %cursor.artist_mbid, ?error,
                    "auto-download followers unreadable; holding downloads");
                return Observed {
                    feed: fresh.iter().map(|row| feed_row(row)).collect(),
                    enqueued: 0,
                };
            }
        }
    };
    // With no auto-download follower a release only reaches the feed; it is
    // not replayed if someone turns auto-download on later.
    if !followers.is_empty() {
        for row in &fresh {
            if !cursor
                .pending
                .iter()
                .any(|held| held.rg_mbid == row.rg_mbid)
            {
                cursor.pending.push(PendingRelease {
                    rg_mbid: row.rg_mbid.clone(),
                    title: row.title.clone(),
                    // Normalize future YYYY-MM dates to YYYY-MM-01 so held-date
                    // comparisons against `today` (YYYY-MM-DD) stay canonical.
                    date: normalize_future_release_date(row.first_release_date.as_deref(), today)
                        .unwrap_or_else(|| row.first_release_date.clone().unwrap_or_default()),
                });
            }
        }
    }
    let observed: HashSet<String> = releases
        .iter()
        .map(|row| row.rg_mbid.to_lowercase())
        .collect();
    let mut enqueued = 0;
    let mut waiting = Vec::new();
    for held in std::mem::take(&mut cursor.pending) {
        if held.date.as_str() > today {
            waiting.push(held);
            continue;
        }
        // A release MusicBrainz no longer lists is dropped, not fetched.
        if !observed.contains(&held.rg_mbid.to_lowercase()) {
            continue;
        }
        match queue_release(deps, cursor, &followers, &held, now).await {
            Queued::Enqueued => enqueued += 1,
            Queued::Settled => {}
            Queued::Retry => waiting.push(held),
        }
    }
    cursor.pending = waiting;
    Observed {
        feed: fresh.iter().map(|row| feed_row(row)).collect(),
        enqueued,
    }
}

/// Page rows worth acting on: unknown to the artist's inventory, within
/// the release-type preferences, with either a complete `YYYY-MM-DD` date on
/// or after the prior cursor, or a strictly future `YYYY-MM` / `YYYY-MM-DD`
/// release date. Malformed and non-future partial dates never emit.
fn fresh_releases<'a>(
    cursor: &FollowCursor,
    releases: &'a [ObservedRelease],
    today: &str,
    types: &ReleaseTypes,
) -> Vec<&'a ObservedRelease> {
    releases
        .iter()
        .filter(|row| !cursor.known.contains(&row.rg_mbid.to_lowercase()))
        .filter(|row| types.includes(row))
        .filter(|row| {
            row.first_release_date.as_deref().is_some_and(|date| {
                (is_complete_date(date)
                    && cursor
                        .cursor_date
                        .as_deref()
                        .is_none_or(|cursor| date >= cursor))
                    || normalize_future_release_date(Some(date), today).is_some()
            })
        })
        .collect()
}

fn feed_row(row: &ObservedRelease) -> FeedRelease {
    FeedRelease {
        rg_mbid: row.rg_mbid.clone(),
        title: row.title.clone(),
        primary_type: row.primary_type.clone(),
        secondary_types: (!row.secondary_types.is_empty()).then(|| row.secondary_types.join(",")),
        first_release_date: row.first_release_date.clone(),
    }
}

/// How queueing one held release ended.
enum Queued {
    /// A download was queued.
    Enqueued,
    /// Nothing to do any more: owned, already downloading, no follower
    /// wants it, or its request row waits for quota room.
    Settled,
    /// The request failed, or the album's row may never download; keep it
    /// held and try on the next poll.
    Retry,
}

/// Ask for one release as a request of the first auto-download follower
/// (one task per release), unless the library has it or a
/// download for it is already running. The request shows on the Requests
/// page and settles with its download.
async fn queue_release(
    deps: &FollowDeps,
    cursor: &FollowCursor,
    followers: &[Follower],
    release: &PendingRelease,
    now: i64,
) -> Queued {
    let Some(follower) = followers.first() else {
        return Queued::Settled;
    };
    let owner = &follower.user_id;
    if deps.library.contains(&release.rg_mbid).await {
        return Queued::Settled;
    }
    match deps.downloads.active_task_for_album(&release.rg_mbid).await {
        Ok(Some(_)) => return Queued::Settled,
        Ok(None) => {}
        Err(cause) => {
            tracing::warn!(rg_mbid = %release.rg_mbid, %cause,
                "follow poll could not check active downloads; retrying next poll");
            return Queued::Retry;
        }
    }
    let release = FollowRelease {
        follower: follower.clone(),
        artist_mbid: cursor.artist_mbid.clone(),
        artist_name: cursor.artist_name.clone(),
        release_group_mbid: release.rg_mbid.clone(),
        title: release.title.clone(),
    };
    match deps.requests.request_follow(&release, epoch(now)).await {
        Ok(FollowIntake::Started { task_id }) => {
            announce_follow_download(
                deps,
                owner,
                &release.artist_mbid,
                &release.artist_name,
                &release.release_group_mbid,
                &release.title,
                task_id,
                now,
            );
            Queued::Enqueued
        }
        // The request row is durable from here: the poll's start pass
        // takes it up once the follower's quota has room.
        Ok(FollowIntake::Waiting) => {
            tracing::info!(rg_mbid = %release.release_group_mbid, owner,
                "follower's quota is full; the request waits for room");
            Queued::Settled
        }
        Ok(FollowIntake::Joined) => Queued::Settled,
        Ok(FollowIntake::Held) => Queued::Retry,
        Err(error) => {
            tracing::warn!(rg_mbid = %release.release_group_mbid, owner, ?error,
                "follow request failed; retrying next poll");
            Queued::Retry
        }
    }
}

/// Start the follow requests waiting for quota room whose owners have
/// room now. Answers how many started.
async fn start_waiting(deps: &FollowDeps, now: i64) -> usize {
    let started = match deps.requests.start_waiting(epoch(now)).await {
        Ok(started) => started,
        Err(error) => {
            tracing::warn!(?error, "waiting requests unreadable; trying next poll");
            return 0;
        }
    };
    for (record, task_id) in &started {
        let owner = record.user_id.clone().unwrap_or_default();
        announce_follow_download(
            deps,
            &owner,
            record.artist_mbid.as_deref().unwrap_or_default(),
            &record.artist_name,
            &record.key,
            &record.album_title,
            task_id.clone(),
            now,
        );
    }
    started.len()
}

/// Tell the follower a new release of an artist they follow is downloading.
#[allow(clippy::too_many_arguments)]
fn announce_follow_download(
    deps: &FollowDeps,
    owner: &str,
    artist_mbid: &str,
    artist_name: &str,
    release_group_mbid: &str,
    title: &str,
    task_id: String,
    now: i64,
) {
    deps.ticks.emit(
        "follow.enqueued",
        &format!("follow {release_group_mbid} enqueued for {owner}"),
        now,
    );
    deps.ticks.announce(FlowEvent::Notify {
        user_id: owner.to_owned(),
        notice: UserNotice::AutoDownloadEnqueued(AutoDownloadEnqueued {
            artist_mbid: artist_mbid.to_owned(),
            artist_name: artist_name.to_owned(),
            release_group_mbid: release_group_mbid.to_owned(),
            title: title.to_owned(),
            task_id,
        }),
    });
}

/// One whole-album download.
pub(super) fn album_dispatch(
    user_id: &str,
    release_group_mbid: &str,
    artist: &str,
    title: &str,
    origin: DispatchOrigin,
    idempotency_key: Option<String>,
) -> DispatchRequest {
    DispatchRequest {
        user_id: user_id.to_owned(),
        target: DispatchTarget::Album {
            release_group_mbid: release_group_mbid.to_owned(),
        },
        artist_name: artist.to_owned(),
        title: title.to_owned(),
        origin,
        release_mbid: None,
        wanted: Vec::new(),
        planned_album: None,
        idempotency_key,
    }
}

/// True for complete `YYYY-MM-DD` dates.
fn is_complete_date(date: &str) -> bool {
    let bytes = date.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && date[..4].parse::<u32>().is_ok()
        && date[5..7]
            .parse::<u32>()
            .is_ok_and(|month| (1..=12).contains(&month))
        && date[8..10]
            .parse::<u32>()
            .is_ok_and(|day| (1..=31).contains(&day))
}
