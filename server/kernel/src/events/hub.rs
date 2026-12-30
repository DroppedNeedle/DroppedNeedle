//! The in-process event hub.
//!
//! Producers call [`EventHub::publish`] (or [`EventHub::notify`] for one
//! user); every open stream holds a [`Subscription`]. One bounded
//! broadcast channel carries every frame and each subscription keeps only
//! the frames meant for its user, so per-user filtering costs one string
//! compare per frame and a slow stream never holds up a producer.
//!
//! The hub also keeps the latest frame of each event per audience and
//! replays it to a new stream, the way v2's `SSEPublisher` did: a fresh
//! tab sees current presence and library revisions at once, and a tab
//! that was hidden when a notice fired still hears about it. Unlike v2,
//! one-off notices replay only for [`NOTICE_REPLAY_WINDOW`], so opening a
//! new tab no longer re-toasts a download from last week.
//!
//! A stream that falls more than [`CAPACITY`] frames behind skips ahead
//! and gets the retained frames again, so it converges on current state
//! (v2 drained the queue and kept the newest message for the same reason).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

use super::model::{
    ApprovalsChanged, Audience, Event, Frame, ProfileDisplayNameChanged, Replay, StreamHello,
    UserNotice, new_event_id,
};
use crate::db::Db;

/// Frames buffered per stream before it starts skipping (v2 queue size
/// was 200).
pub const CAPACITY: usize = 256;

/// How long a one-off notice keeps replaying to new streams.
pub const NOTICE_REPLAY_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Retained frames, keyed by audience and event name.
type Retained = HashMap<(Audience, &'static str), Arc<Frame>>;

struct HubState {
    retained: Retained,
    seq: u64,
}

/// The hub. Cheap to clone; clones share everything.
#[derive(Clone)]
pub struct EventHub {
    inner: Arc<Inner>,
}

struct Inner {
    epoch: String,
    sender: broadcast::Sender<Arc<Frame>>,
    display_names: broadcast::Sender<ProfileDisplayNameChanged>,
    user_deleted: broadcast::Sender<String>,
    state: Mutex<HubState>,
    closed: CancellationToken,
    arrivals: watch::Sender<u64>,
}

impl std::fmt::Debug for EventHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventHub")
            .field("streams", &self.inner.sender.receiver_count())
            .finish()
    }
}

impl EventHub {
    /// An empty hub with no streams. The server makes one, in its
    /// platform; there is no `Default`, so no producer makes its own.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(CAPACITY);
        let (display_names, _) = broadcast::channel(64);
        let (user_deleted, _) = broadcast::channel(64);
        let closed = CancellationToken::new();
        let (arrivals, _) = watch::channel(0);
        Self {
            inner: Arc::new(Inner {
                epoch: new_event_id(),
                sender,
                display_names,
                user_deleted,
                state: Mutex::new(HubState {
                    retained: HashMap::new(),
                    seq: 0,
                }),
                closed,
                arrivals,
            }),
        }
    }

    /// Send one event to every stream allowed to see it. Never blocks and
    /// never fails the caller: a payload that cannot encode is logged and
    /// dropped.
    pub fn publish(&self, event: Event) {
        let display_name = match &event {
            Event::ProfileDisplayNameChanged(payload) => Some(payload.clone()),
            _ => None,
        };
        let mut frame = match Frame::encode(event) {
            Ok(frame) => frame,
            Err(error) => {
                tracing::warn!(%error, "event payload did not encode; dropped");
                return;
            }
        };
        // Assign sequence, retain, and send under one lock, and subscribe
        // under the same lock, so a new stream sees each frame exactly once
        // and its hello cursor matches the broadcast boundary.
        let mut state = self.lock_state();
        state.seq += 1;
        frame.seq = state.seq;
        let frame = Arc::new(frame);
        state
            .retained
            .insert((frame.audience.clone(), frame.name), frame.clone());
        // An error only means no stream is open right now.
        let _ = self.inner.sender.send(frame);
        if let Some(changed) = display_name {
            let _ = self.inner.display_names.send(changed);
        }
    }

    /// Send one notice to one user's streams.
    pub fn notify(&self, user_id: &str, notice: UserNotice) {
        self.publish(Event::User {
            user_id: user_id.to_owned(),
            notice,
        });
    }

    /// [`Self::notify`], sent once the write closure this is called in has
    /// committed. Notices leave in the order the writes landed, also when
    /// whoever asked has hung up; a write that fails sends none. Outside a
    /// write closure on `db` it sends nothing.
    pub fn notify_on_commit(&self, db: &Db, user_id: &str, notice: UserNotice) {
        let (hub, user_id) = (self.clone(), user_id.to_owned());
        crate::db::scope::on_commit(db.lane_id(), move || hub.notify(&user_id, notice));
    }

    /// Tell admin streams that an approval queue changed.
    pub fn approvals_changed(&self) {
        self.publish(Event::ApprovalsChanged(ApprovalsChanged {
            event_id: new_event_id(),
        }));
    }

    /// Open a subscription for one non-admin user's stream.
    pub fn subscribe(&self, user_id: &str) -> Subscription {
        self.subscribe_for(user_id, false)
    }

    /// Open a subscription for one user's stream, receiving admin-only events
    /// when `is_admin` is true. It carries the boot epoch and current sequence
    /// at subscription time, replays the retained frames oldest first, then
    /// follows live frames.
    pub fn subscribe_for(&self, user_id: &str, is_admin: bool) -> Subscription {
        let state = self.lock_state();
        let hello = StreamHello {
            epoch: self.inner.epoch.clone(),
            seq: state.seq,
        };
        let receiver = self.inner.sender.subscribe();
        let replay = replayable(&state.retained, user_id, is_admin);
        drop(state);
        self.inner
            .arrivals
            .send_modify(|count| *count = count.wrapping_add(1));
        Subscription {
            user_id: user_id.to_owned(),
            is_admin,
            hello,
            replay,
            receiver,
            closed: self.inner.closed.clone(),
            hub: self.clone(),
        }
    }

    /// This boot and the newest event meant for one user (including admin-only
    /// events when `is_admin` is true). The latest frame of every event is
    /// retained per audience, so the newest is among them.
    pub fn newest_for_role(&self, user_id: &str, is_admin: bool) -> StreamHello {
        let state = self.lock_state();
        let visible = state
            .retained
            .values()
            .filter(|f| f.visible_to(user_id, is_admin));
        StreamHello {
            epoch: self.inner.epoch.clone(),
            seq: visible.map(|frame| frame.seq).max().unwrap_or(0),
        }
    }

    /// Number of currently open SSE subscriptions.
    pub fn subscriber_count(&self) -> usize {
        self.inner.sender.receiver_count()
    }

    /// Moves whenever a new SSE subscription opens, so presence polling can
    /// sleep while nobody is listening and wake immediately on connect.
    pub fn subscriber_arrivals(&self) -> watch::Receiver<u64> {
        self.inner.arrivals.subscribe()
    }

    /// In-process listener for `profile.display_name_changed` events that does
    /// not count toward [`Self::subscriber_count`] (so idle presence polling
    /// stays asleep when no browser stream is connected).
    pub fn subscribe_display_names(&self) -> broadcast::Receiver<ProfileDisplayNameChanged> {
        self.inner.display_names.subscribe()
    }

    /// Notify in-process listeners (such as active speaker sessions) that a
    /// user account was deleted so ephemeral sessions revoke immediately.
    pub fn publish_user_deleted(&self, user_id: &str) {
        let _ = self.inner.user_deleted.send(user_id.to_owned());
    }

    /// In-process listener for deleted user ids that does not count toward
    /// [`Self::subscriber_count`].
    pub fn subscribe_user_deleted(&self) -> broadcast::Receiver<String> {
        self.inner.user_deleted.subscribe()
    }

    /// End every open stream (server shutdown), so connection draining
    /// does not wait on them.
    pub fn close(&self) {
        self.inner.closed.cancel();
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The retained frames `user_id` should see on connect, oldest first.
fn replayable(retained: &Retained, user_id: &str, is_admin: bool) -> VecDeque<Arc<Frame>> {
    let mut frames: Vec<Arc<Frame>> = retained
        .values()
        .filter(|frame| frame.visible_to(user_id, is_admin))
        .filter(|frame| match frame.replay {
            Replay::State => true,
            Replay::Notice => frame.at.elapsed() <= NOTICE_REPLAY_WINDOW,
        })
        .cloned()
        .collect();
    frames.sort_by_key(|frame| frame.seq);
    frames.into()
}

/// One stream's view of the hub.
pub struct Subscription {
    user_id: String,
    is_admin: bool,
    hello: StreamHello,
    replay: VecDeque<Arc<Frame>>,
    receiver: broadcast::Receiver<Arc<Frame>>,
    closed: CancellationToken,
    hub: EventHub,
}

impl Subscription {
    /// The boot epoch and event sequence captured when this subscription opened.
    pub fn hello(&self) -> &StreamHello {
        &self.hello
    }

    /// The next frame for this user, or `None` once the hub closes.
    /// Cancel-safe: dropping the future loses nothing.
    pub async fn next(&mut self) -> Option<Arc<Frame>> {
        loop {
            if let Some(frame) = self.replay.pop_front() {
                return Some(frame);
            }
            if self.closed.is_cancelled() {
                return None;
            }
            tokio::select! {
                received = self.receiver.recv() => match received {
                    Ok(frame) if frame.visible_to(&self.user_id, self.is_admin) => return Some(frame),
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!(skipped, "event stream fell behind; resending current state");
                        // Drop the backlog and start again from current
                        // state, under the publish lock like `subscribe`.
                        let state = self.hub.lock_state();
                        self.receiver = self.receiver.resubscribe();
                        self.replay = replayable(&state.retained, &self.user_id, self.is_admin);
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                },
                () = self.closed.cancelled() => return None,
            }
        }
    }
}
