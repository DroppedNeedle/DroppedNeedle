//! Live presence: the in-memory registry, the native and session-driven
//! presence writes, and the one sender of the now-playing list.
//!
//! Every write goes through [`PresenceRegistry::edit`], which compares what
//! others see before and after it. A heartbeat that says the song played on
//! changes nothing, so it sends nothing.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::{sync::watch, time::Instant};

use super::{
    PlaybackDeps,
    models::NowPlayingHeartbeat,
    ports::{
        ProviderFailure, TrackInfo, VISIBILITY_FULL, VISIBILITY_OFFLINE, VISIBILITY_TRACK_HIDDEN,
    },
    rules::presence_cover_url,
    sessions::SessionStore,
};
use droppedneedle_kernel::{
    clock::Clock,
    entry_cover::entry_cover,
    events::{Event, EventHub, NowPlayingEntry, NowPlayingSnapshot, StreamHello},
    jobs::{CancellationToken, presence::PresenceSession},
};

/// Name of the run that sends the list ([`PresenceRegistry::run`]).
pub const JOB_NAME: &str = "now-playing-list";

/// Presence time-to-live in seconds: how long an entry outlives its last
/// report unless the report holds it longer
/// ([`PresenceRegistry::update`]).
pub const PRESENCE_TTL_SECS: i64 = 45;

/// How long changes gather before the list goes out, so twenty people
/// changing song together are one list.
const GATHER: Duration = Duration::from_secs(1);

/// The longest the list stays unsent while something plays: a page stops a
/// song's bar 12 s after the last list.
const REFRESH: Duration = Duration::from_secs(8);

/// How far a report may be from where its song had got to before the
/// position counts as jumped. A media server is polled every 4 to 5 s, so
/// its positions can be off by that much.
const JUMP_MS: u64 = 5_000;

/// One live presence entry.
struct PresenceEntry {
    /// The session as reported, with nothing hidden.
    session: NowPlayingEntry,
    /// `None` for an upstream session: its listener has no account here.
    user_id: Option<String>,
    track_file_id: Option<String>,
    /// When the position was reported (unix milliseconds). A playing song
    /// has moved on by the time since.
    at_ms: i64,
    /// The sweep drops the entry once this unix millisecond has passed.
    expires_at_ms: i64,
}

impl PresenceEntry {
    /// What others see of the session at `now_ms`. Upstream sessions have no
    /// owner setting and always show full; uncached owners redact
    /// fail-closed; offline owners vanish; hidden owners keep identity and
    /// progress with the song stripped.
    fn seen(&self, visibility: &HashMap<String, String>, now_ms: i64) -> Option<NowPlayingEntry> {
        let setting = self.user_id.as_ref().map_or(VISIBILITY_FULL, |user_id| {
            visibility
                .get(user_id)
                .map_or(VISIBILITY_TRACK_HIDDEN, String::as_str)
        });
        if setting == VISIBILITY_OFFLINE {
            return None;
        }
        let mut session = self.session.clone();
        if let Some(progress) = session.progress_ms.as_mut().filter(|_| !session.is_paused) {
            let length = session.duration_ms.filter(|length| *length > 0);
            *progress = progress
                .saturating_add((now_ms - self.at_ms).max(0))
                .min(length.unwrap_or(i64::MAX));
        }
        if setting == VISIBILITY_TRACK_HIDDEN {
            session.track_name.clear();
            session.artist_name.clear();
            session.album_name = None;
            session.cover_url.clear();
            session.redacted = true;
        }
        Some(session)
    }
}

/// The live sessions and, per user, the visibility they chose.
#[derive(Default)]
struct Live {
    entries: BTreeMap<String, PresenceEntry>,
    visibility: HashMap<String, String>,
}

impl Live {
    /// The list as others see it at `now_ms`.
    fn list(&self, now_ms: i64) -> Vec<NowPlayingEntry> {
        self.entries
            .values()
            .filter_map(|entry| entry.seen(&self.visibility, now_ms))
            .collect()
    }
}

/// Whether two lists of the same moment look the same to others. A playing
/// song may be up to [`JUMP_MS`] from where it was expected; a paused one has
/// not moved, so any difference is a seek.
fn look_alike(mut before: Vec<NowPlayingEntry>, after: &[NowPlayingEntry]) -> bool {
    for (was, is) in before.iter_mut().zip(after) {
        if !is.is_paused
            && let (Some(expected), Some(reported)) = (was.progress_ms, is.progress_ms)
            && expected.abs_diff(reported) <= JUMP_MS
        {
            was.progress_ms = is.progress_ms;
        }
    }
    before == after
}

/// One live presence entry servable over compat (`getNowPlaying`), carrying
/// the owning account id when it belongs to a local user, its catalog track
/// id, and the unix second of its last report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatNowPlaying {
    /// Privacy-projected presence entry (`redacted` is always `false`).
    pub entry: NowPlayingEntry,
    /// Owning local user id, or `None` for an upstream polled session.
    pub user_id: Option<String>,
    /// Catalog track id.
    pub file_id: String,
    /// Unix second of the last report.
    pub updated_at: i64,
}

/// In-memory live presence registry.
///
/// Presence is transient and process-local: it is intentionally lost on
/// restart. Privacy is enforced here,
/// server-side, keyed on the owner's visibility setting, so a hidden track
/// is never serialized to other clients. [`Self::run`] sends the projected
/// list as the `snapshot` event on the event hub.
#[derive(Clone)]
pub struct PresenceRegistry {
    live: Arc<Mutex<Live>>,
    changed: watch::Sender<()>,
    events: EventHub,
    clock: Arc<dyn Clock>,
}

impl PresenceRegistry {
    /// An empty registry that broadcasts on `events` and reads `clock`.
    pub fn new(events: EventHub, clock: Arc<dyn Clock>) -> Self {
        Self {
            live: Arc::default(),
            changed: watch::Sender::new(()),
            events,
            clock,
        }
    }

    /// Whether any SSE client is currently subscribed to live events.
    pub fn has_watchers(&self) -> bool {
        self.events.subscriber_count() > 0
    }

    /// Moves whenever a new SSE client connects.
    pub fn watcher_arrivals(&self) -> watch::Receiver<u64> {
        self.events.subscriber_arrivals()
    }

    /// Send the list [`GATHER`] after it changes, and every [`REFRESH`]
    /// while something plays and someone is connected, until `stop`. Also
    /// listens for `profile.display_name_changed` to refresh live presence
    /// entries and cached playback sessions immediately.
    pub async fn run(self, sessions: SessionStore, stop: CancellationToken) {
        let sending = async {
            let mut changes = self.changed.subscribe();
            let mut display_names = self.events.subscribe_display_names();
            loop {
                let sent = Instant::now();
                tokio::select! {
                    _ = changes.changed() => {
                        tokio::time::sleep(GATHER).await;
                        // Seen before the list is built, so a change after it is not missed.
                        changes.mark_unchanged();
                        self.publish();
                    }
                    () = self.refresh_due(sent) => {
                        changes.mark_unchanged();
                        self.publish();
                    }
                    received = display_names.recv() => match received {
                        Ok(changed) => {
                            sessions.update_display_name(&changed.user_id, &changed.display_name);
                            self.update_display_name(&changed.user_id, &changed.display_name);
                            changes.mark_unchanged();
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    },
                }
            }
        };
        stop.run_until_cancelled(sending).await;
    }

    /// Ready when the list is due again although nothing changed: a while
    /// after it was `sent`, or once someone connects after that. Never
    /// while nothing plays.
    async fn refresh_due(&self, sent: Instant) {
        if self.snapshot().iter().all(|session| session.is_paused) {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep_until(sent + REFRESH).await;
        let _ = self
            .watcher_arrivals()
            .wait_for(|_| self.has_watchers())
            .await;
    }

    /// Send the list as it is now. It is built and sent under the lock, so
    /// none leaves after a privacy choice it was built without.
    fn publish(&self) {
        let live = self.lock();
        let sessions = live.list(self.clock.now_ms());
        self.events
            .publish(Event::NowPlaying(NowPlayingSnapshot { sessions }));
    }

    /// Change the live state, and have the list sent when others now see
    /// anything but the songs playing on. Returns true when the visible list changed.
    fn edit(&self, change: impl FnOnce(&mut Live, i64)) -> bool {
        let now_ms = self.clock.now_ms();
        let mut live = self.lock();
        let before = live.list(now_ms);
        change(&mut live, now_ms);
        let changed = !look_alike(before, &live.list(now_ms));
        if changed {
            self.changed.send_replace(());
        }
        changed
    }

    fn lock(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Upsert a user's session, keyed by its id, kept for `hold_secs`: a
    /// reporter that sends no heartbeat holds its entry for the rest of the
    /// track. `load_visibility` resolves the owner's setting on
    /// first sight; a failed load leaves the user uncached so the next
    /// report retries and the entry redacts fail-closed meanwhile. A
    /// fail-open default is never cached, and presence never fails a play
    /// report.
    pub fn update(
        &self,
        user_id: &str,
        mut session: NowPlayingEntry,
        track_file_id: Option<String>,
        hold_secs: i64,
        load_visibility: impl FnOnce(&str) -> Result<String, ProviderFailure>,
    ) {
        let known = self.lock().visibility.contains_key(user_id);
        let loaded = (!known).then(|| load_visibility(user_id).ok()).flatten();
        session.cover_url = entry_cover(&session.cover_url).unwrap_or_default();
        self.edit(|live, now_ms| {
            if let Some(visibility) = loaded {
                live.visibility
                    .entry(user_id.to_owned())
                    .or_insert(visibility);
            }
            live.entries.insert(
                session.id.clone(),
                PresenceEntry {
                    session,
                    user_id: Some(user_id.to_owned()),
                    track_file_id,
                    at_ms: now_ms,
                    expires_at_ms: now_ms + hold_secs * 1_000,
                },
            );
        });
    }

    /// Drop one session.
    pub fn remove(&self, key: &str) {
        self.edit(|live, _| {
            live.entries.remove(key);
        });
    }

    /// Replace every polled-upstream entry for `source` with the fresh poll
    /// result. A media server repeats a session until its player reports
    /// again, so a repeat keeps counting from when it was first seen.
    pub fn reconcile_source(&self, source: &str, sessions: Vec<PresenceSession>) {
        self.edit(|live, now_ms| {
            let fresh: Vec<PresenceEntry> = sessions
                .into_iter()
                .map(|session| {
                    let session = NowPlayingEntry {
                        id: session.key,
                        user_name: session.user_name,
                        track_name: session.track_name,
                        artist_name: session.artist_name,
                        album_name: session.album_name,
                        cover_url: entry_cover(&session.cover_url).unwrap_or_default(),
                        device_name: session.device_name,
                        is_paused: session.is_paused,
                        source: source.to_owned(),
                        progress_ms: Some(session.progress_ms),
                        duration_ms: Some(session.duration_ms),
                        redacted: false,
                    };
                    let repeated = live
                        .entries
                        .get(&session.id)
                        .filter(|last| last.session == session);
                    PresenceEntry {
                        at_ms: repeated.map_or(now_ms, |last| last.at_ms),
                        session,
                        user_id: None,
                        track_file_id: None,
                        expires_at_ms: now_ms + PRESENCE_TTL_SECS * 1_000,
                    }
                })
                .collect();
            live.entries
                .retain(|_, entry| entry.user_id.is_some() || entry.session.source != source);
            live.entries.extend(
                fresh
                    .into_iter()
                    .map(|entry| (entry.session.id.clone(), entry)),
            );
        });
    }

    /// Drop sessions past their expiry (no report within
    /// [`PRESENCE_TTL_SECS`], or past the time a report held them for).
    pub fn sweep(&self) {
        self.edit(|live, now_ms| {
            live.entries
                .retain(|_, entry| entry.expires_at_ms >= now_ms)
        });
    }

    /// Apply a user's privacy choice (unknown values normalize to full) and
    /// send the list at once, never after [`GATHER`].
    pub fn set_visibility(&self, user_id: &str, visibility: &str) {
        let normalized = match visibility {
            VISIBILITY_TRACK_HIDDEN | VISIBILITY_OFFLINE => visibility,
            _ => VISIBILITY_FULL,
        };
        self.edit(|live, _| {
            live.visibility
                .insert(user_id.to_owned(), normalized.to_owned());
        });
        self.publish();
    }

    /// Refresh `user_name` on every live entry owned by `user_id` via
    /// [`Self::edit`] and broadcast an updated snapshot immediately when any
    /// visible entry changed.
    pub fn update_display_name(&self, user_id: &str, display_name: &str) {
        let changed = self.edit(|live, _| {
            for entry in live.entries.values_mut() {
                if entry.user_id.as_deref() == Some(user_id) {
                    entry.session.user_name = display_name.to_owned();
                }
            }
        });
        if changed {
            self.publish();
        }
    }

    /// Privacy-projected live sessions. No sweep here: the sweeper loop owns
    /// TTLs.
    pub fn snapshot(&self) -> Vec<NowPlayingEntry> {
        self.lock().list(self.clock.now_ms())
    }

    /// Sessions a Subsonic `getNowPlaying` can serve, each with its owning
    /// local user id (when present), catalog track id, and unix second of its
    /// last report: the track is known and the owner's visibility is full.
    /// Redacted projections carry no track, so they are skipped, not leaked.
    pub fn compat_now_playing(&self) -> Vec<CompatNowPlaying> {
        let now_ms = self.clock.now_ms();
        let live = self.lock();
        live.entries
            .values()
            .filter_map(|entry| {
                let file_id = entry.track_file_id.clone()?;
                let session = entry.seen(&live.visibility, now_ms)?;
                (!session.redacted).then(|| CompatNowPlaying {
                    entry: session,
                    user_id: entry.user_id.clone(),
                    file_id,
                    updated_at: entry.at_ms.div_euclid(1_000),
                })
            })
            .collect()
    }
}

/// Native presence key: `{user_id}:{device}`.
pub fn presence_key(user_id: &str, device: &str) -> String {
    format!("{user_id}:{device}")
}

/// Device label for presence. The default `web` slug reads as `Web`; other
/// slugs pass through so a phone does not show as a browser.
pub fn device_label(device: &str) -> String {
    if device == "web" {
        "Web".to_owned()
    } else {
        device.to_owned()
    }
}

/// Record a native heartbeat, answered with the newest event meant for its
/// sender.
pub fn heartbeat(deps: &PlaybackDeps, user_id: &str, request: &NowPlayingHeartbeat) -> StreamHello {
    heartbeat_for(deps, user_id, false, request)
}

/// Record a native heartbeat for `user_id` (with admin status `is_admin`),
/// answered with the newest event meant for them.
pub fn heartbeat_for(
    deps: &PlaybackDeps,
    user_id: &str,
    is_admin: bool,
    request: &NowPlayingHeartbeat,
) -> StreamHello {
    write_heartbeat(deps, user_id, request, None, PRESENCE_TTL_SECS);
    deps.presence.events.newest_for_role(user_id, is_admin)
}

/// Record a compat now-playing report for a catalog track, kept for
/// `hold_secs` (at least [`PRESENCE_TTL_SECS`]). The track id is kept so
/// `getNowPlaying` can list the entry.
pub fn compat_heartbeat(
    deps: &PlaybackDeps,
    user_id: &str,
    request: &NowPlayingHeartbeat,
    track_file_id: &str,
    hold_secs: i64,
) {
    write_heartbeat(
        deps,
        user_id,
        request,
        Some(track_file_id.to_owned()),
        hold_secs.max(PRESENCE_TTL_SECS),
    );
}

fn write_heartbeat(
    deps: &PlaybackDeps,
    user_id: &str,
    request: &NowPlayingHeartbeat,
    track_file_id: Option<String>,
    hold_secs: i64,
) {
    deps.presence.update(
        user_id,
        NowPlayingEntry {
            id: presence_key(user_id, &request.device),
            user_name: deps.store.display_name(user_id),
            track_name: request.track_name.clone(),
            artist_name: request.artist_name.clone(),
            album_name: request.album_name.clone(),
            cover_url: request.cover_url.clone(),
            device_name: device_label(&request.device),
            is_paused: request.is_paused,
            source: request.source.clone(),
            progress_ms: request.progress_ms,
            duration_ms: request.duration_ms,
            redacted: false,
        },
        track_file_id,
        hold_secs,
        |owner| deps.store.visibility(owner),
    );
}

/// Clear one native device's presence.
pub fn clear_presence(deps: &PlaybackDeps, user_id: &str, device: &str) {
    deps.presence.remove(&presence_key(user_id, device));
}

/// Privacy-projected live snapshot.
pub fn snapshot(deps: &PlaybackDeps) -> NowPlayingSnapshot {
    NowPlayingSnapshot {
        sessions: deps.presence.snapshot(),
    }
}

/// Session-driven presence write: starts arrive unpaused with no position;
/// progress carries both; failures never fail the report.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_session_presence(
    deps: &PlaybackDeps,
    user_id: &str,
    user_name: &str,
    device: &str,
    track: &TrackInfo,
    source: Option<&str>,
    is_paused: bool,
    progress_ms: Option<i64>,
) {
    deps.presence.update(
        user_id,
        NowPlayingEntry {
            id: presence_key(user_id, device),
            user_name: user_name.to_owned(),
            track_name: track.title.clone(),
            artist_name: track.artist_name.clone(),
            album_name: Some(track.album_title.clone()).filter(|name| !name.is_empty()),
            cover_url: presence_cover_url(track),
            device_name: device_label(device),
            is_paused,
            source: source.unwrap_or("local").to_owned(),
            progress_ms,
            duration_ms: Some(track.duration_ms).filter(|duration| *duration > 0),
            redacted: false,
        },
        Some(track.track_id.clone()),
        PRESENCE_TTL_SECS,
        |owner| deps.store.visibility(owner),
    );
}
