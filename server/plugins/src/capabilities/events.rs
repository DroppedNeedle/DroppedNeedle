//! `scrobbler`, `subscriber` and `publisher`: events out to plugins, and
//! hints from plugins back in.
//!
//! Delivery is fire-and-forget: each plugin's delivery is its own task,
//! with a 5 second budget per event, so a slow plugin never delays the
//! flow that raised the event. Each plugin has at most one delivery in
//! flight; an event that arrives while it is busy is skipped and counted.
//! Events raised together (a play's `scrobble` and `playback_started`) go
//! to each plugin as one delivery, in order, so the second never finds the
//! plugin busy with the first.
//!
//! Loop guards for publishing: a plugin may publish while handling an
//! engine event, and the resulting notice reaches the other subscribers
//! once. A plugin handling such a notice cannot publish again (409). Every
//! delivery is remembered by `(causation, subscriber)` for ten minutes, so
//! the same causation never reaches the same plugin twice.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::super::host::{LoadedPlugin, PluginHost};
use super::super::manifest::Capability;
use super::super::protocol::methods;
use super::super::runtime::{
    EventKind, EventPayload, NoticeEvent, PluginEvent, PluginPublishResult, PublishPayload,
    ScrobbleEvent, publish_fields,
};
use super::call;

/// Per-plugin event budget.
const EVENT_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-plugin scrobble budget.
const SCROBBLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Publishes allowed per plugin and principal per minute.
const PUBLISH_RATE_LIMIT: usize = 30;
/// Publish rate window.
const PUBLISH_RATE_WINDOW: Duration = Duration::from_secs(60);
/// Cap on tracked rate buckets.
const PUBLISH_RATE_CAP: usize = 10_000;
/// Cap on remembered deliveries.
const CAUSATION_CAP: usize = 10_000;
/// How long a delivery is remembered.
const CAUSATION_TTL: Duration = Duration::from_secs(10 * 60);
/// Largest `download_note` note (1 KiB).
const NOTE_MAX_BYTES: usize = 1024;
/// Maximum accepted caller-supplied causation_id length (host UUIDs are 32 bytes).
const CAUSATION_ID_MAX_BYTES: usize = 128;
/// Hints kept for the admin view and tests.
const RECENT_PUBLISHED: usize = 100;

/// One accepted publish, as the host recorded it.
#[derive(Debug, Clone, PartialEq)]
pub struct PublishedRecord {
    /// Publishing plugin, stamped by the host (a plugin cannot spoof it).
    pub source_plugin: String,
    /// Publish kind.
    pub kind: String,
    /// Validated fields.
    pub payload: HashMap<String, String>,
    /// Causation shared with the event that led to it.
    pub causation_id: String,
    /// 1 for a publish outside event handling or while handling an engine
    /// event.
    pub depth: u32,
}

#[derive(Default)]
pub(crate) struct InflightState {
    /// Subscribers currently running a `notify_one` delivery task (at most 1 per plugin).
    pub(crate) busy: HashSet<String>,
    /// Active `(plugin_name, causation_id) -> depth` currently executing `subscriber.on_event`.
    pub(crate) active: HashMap<(String, String), u32>,
}

#[derive(Clone, Copy)]
struct SeenDelivery {
    at: Instant,
    depth: u32,
}

/// RAII guard releasing both `busy` and `active` when a delivery finishes,
/// panics, or is aborted.
struct InflightGuard {
    inflight: Arc<Mutex<InflightState>>,
    plugin: String,
    causation: String,
}

impl InflightGuard {
    fn claim(
        inflight: &Arc<Mutex<InflightState>>,
        name: &str,
        causation: &str,
        depth: u32,
    ) -> Option<Self> {
        let mut state = inflight.lock().ok()?;
        if state.busy.contains(name) {
            return None;
        }
        state.busy.insert(name.to_owned());
        state
            .active
            .insert((name.to_owned(), causation.to_owned()), depth);
        Some(Self {
            inflight: Arc::clone(inflight),
            plugin: name.to_owned(),
            causation: causation.to_owned(),
        })
    }

    /// Advance a multi-event batch (e.g. `scrobble` -> `playback_started`) to the
    /// next event's causation while keeping `plugin` continuously marked `busy`.
    fn advance(&mut self, next_causation: &str, depth: u32) {
        if let Ok(mut state) = self.inflight.lock() {
            state
                .active
                .remove(&(self.plugin.clone(), self.causation.clone()));
            state
                .active
                .insert((self.plugin.clone(), next_causation.to_owned()), depth);
        }
        self.causation = next_causation.to_owned();
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.inflight.lock() {
            state
                .active
                .remove(&(self.plugin.clone(), self.causation.clone()));
            state.busy.remove(&self.plugin);
        }
    }
}

/// Fan-out bookkeeping, owned by the host.
#[derive(Default)]
pub struct EventState {
    pub(crate) inflight: Arc<Mutex<InflightState>>,
    dropped: Mutex<HashMap<String, u64>>,
    seen: Mutex<HashMap<(String, String), SeenDelivery>>,
    publish_rate: Mutex<HashMap<(String, String), Vec<Instant>>>,
    recent: Mutex<VecDeque<PublishedRecord>>,
    published: AtomicU64,
}

impl PluginHost {
    /// Events skipped per plugin because the previous one was still running.
    pub fn dropped_event_counts(&self) -> HashMap<String, u64> {
        self.events
            .dropped
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// The most recent accepted publishes, oldest first.
    pub fn recent_published(&self) -> Vec<PublishedRecord> {
        self.events
            .recent
            .lock()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Send one accepted play to every `scrobbler` plugin, in the
    /// background. A failing plugin is logged, never propagated.
    pub fn dispatch_scrobble(self: &Arc<Self>, event: &ScrobbleEvent) {
        let plugins = self.serving(Capability::Scrobbler);
        if plugins.is_empty() {
            return;
        }
        let Ok(params) = serde_json::to_value(event) else {
            return;
        };
        for plugin in plugins {
            let params = params.clone();
            tokio::spawn(async move {
                let _ = call(&plugin, methods::SCROBBLE, params, SCROBBLE_TIMEOUT).await;
            });
        }
    }

    /// Fan one engine event out to every subscriber without waiting on
    /// any of them. `scrobble` events also reach `scrobbler` plugins.
    pub fn dispatch_event(self: &Arc<Self>, event: PluginEvent) {
        self.dispatch_events(vec![event]);
    }

    /// Fan events raised together out to every subscriber, each plugin
    /// getting them as one delivery in the order given. `scrobble` events
    /// also reach `scrobbler` plugins.
    pub fn dispatch_events(self: &Arc<Self>, events: Vec<PluginEvent>) {
        for event in &events {
            if event.kind == EventKind::Scrobble
                && let EventPayload::Scrobble(scrobble) = &event.payload
            {
                self.dispatch_scrobble(scrobble);
            }
        }
        self.deliver(events, 0);
    }

    fn deliver(self: &Arc<Self>, mut events: Vec<PluginEvent>, depth: u32) {
        self.sweep_seen();
        for event in &mut events {
            if event.causation_id.is_empty() {
                event.causation_id = uuid::Uuid::new_v4().simple().to_string();
            }
        }
        for plugin in self.serving(Capability::Subscriber) {
            let name = plugin.manifest.name.clone();
            let fresh: Vec<PluginEvent> = events
                .iter()
                .filter(|event| !self.seen_before(&event.causation_id, &name))
                .cloned()
                .collect();
            let Some(first) = fresh.first() else {
                continue;
            };
            let Some(guard) = self.claim_inflight(&name, &first.causation_id, depth) else {
                for event in &fresh {
                    tracing::warn!(plugin = %name, kind = event.kind.as_str(), "plugin event skipped: previous one still running");
                }
                if let Ok(mut dropped) = self.events.dropped.lock() {
                    *dropped.entry(name).or_insert(0) += fresh.len() as u64;
                }
                continue;
            };
            for event in &fresh {
                self.remember(&event.causation_id, &name, depth);
            }
            let host = Arc::clone(self);
            tokio::spawn(async move { host.notify_one(&plugin, &fresh, depth, guard).await });
        }
    }

    /// Send one delivery to one plugin, an event at a time, then mark it
    /// free. While each event runs, the plugin is marked as handling that
    /// event's causation, which the publish loop guard reads.
    async fn notify_one(
        &self,
        plugin: &LoadedPlugin,
        events: &[PluginEvent],
        depth: u32,
        mut guard: InflightGuard,
    ) {
        let name = &plugin.manifest.name;
        for (index, event) in events.iter().enumerate() {
            if index > 0 {
                guard.advance(&event.causation_id, depth);
            }
            let started = Instant::now();
            if let Ok(params) = serde_json::to_value(event)
                && call(plugin, methods::EVENT, params, EVENT_TIMEOUT)
                    .await
                    .is_ok()
            {
                tracing::debug!(
                    plugin = %name,
                    kind = event.kind.as_str(),
                    duration_ms = started.elapsed().as_millis() as u64,
                    "plugin event delivered"
                );
            }
        }
    }

    /// Claim the single-delivery slot for `name` and record its active causation.
    fn claim_inflight(&self, name: &str, causation: &str, depth: u32) -> Option<InflightGuard> {
        InflightGuard::claim(&self.events.inflight, name, causation, depth)
    }

    fn seen_before(&self, causation: &str, subscriber: &str) -> bool {
        let now = Instant::now();
        self.events
            .seen
            .lock()
            .map(|seen| {
                seen.get(&(causation.to_owned(), subscriber.to_owned()))
                    .is_some_and(|entry| now.duration_since(entry.at) < CAUSATION_TTL)
            })
            .unwrap_or(false)
    }

    fn remember(&self, causation: &str, subscriber: &str, depth: u32) {
        if let Ok(mut seen) = self.events.seen.lock() {
            seen.insert(
                (causation.to_owned(), subscriber.to_owned()),
                SeenDelivery {
                    at: Instant::now(),
                    depth,
                },
            );
        }
    }

    fn sweep_seen(&self) {
        let now = Instant::now();
        if let Ok(mut seen) = self.events.seen.lock() {
            if seen.len() < CAUSATION_CAP / 2 {
                return;
            }
            seen.retain(|_, entry| now.duration_since(entry.at) < CAUSATION_TTL);
            while seen.len() >= CAUSATION_CAP {
                let Some(oldest) = seen
                    .iter()
                    .min_by_key(|(_, entry)| entry.at)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                seen.remove(&oldest);
            }
        }
    }

    /// Validate and act on one plugin publish. Unknown kinds are an error
    /// (the plugin's bug); disabled, invalid, too deep and rate-limited
    /// publishes come back as a result with the matching status. The host
    /// stamps the source plugin; `principal` keys the rate limit.
    pub fn publish_from_plugin(
        self: &Arc<Self>,
        plugin_name: &str,
        kind: &str,
        payload: &PublishPayload,
        principal: &str,
        causation_id: Option<&str>,
    ) -> Result<PluginPublishResult, String> {
        let refused = |status: u16, error: &str, retry_after: u64| PluginPublishResult {
            ok: false,
            status,
            retry_after,
            error: Some(error.to_owned()),
        };
        if !self
            .get(plugin_name)
            .is_some_and(|plugin| plugin.serves(Capability::Publisher))
        {
            tracing::warn!(plugin = %plugin_name, %kind, "publish refused: unknown or disabled publisher");
            return Ok(refused(404, "unknown or disabled publisher", 0));
        }
        if publish_fields(kind).is_none() {
            return Err(format!("unknown publish kind '{kind}'"));
        }
        let incoming_causation = causation_id.filter(|id| !id.is_empty());
        if incoming_causation.is_some_and(|id| id.len() > CAUSATION_ID_MAX_BYTES) {
            return Err("causation_id exceeds 128 bytes".to_owned());
        }
        let fields = match validate_payload(kind, payload) {
            Ok(fields) => fields,
            Err(reason) => {
                tracing::warn!(plugin = %plugin_name, %kind, %reason, "publish refused");
                return Ok(refused(422, &reason, 0));
            }
        };
        let causation = if let Some(cid) = incoming_causation {
            let active_depth = self.events.inflight.lock().ok().and_then(|state| {
                state
                    .active
                    .get(&(plugin_name.to_owned(), cid.to_owned()))
                    .copied()
            });
            let now = Instant::now();
            let seen_depth = self.events.seen.lock().ok().and_then(|seen| {
                seen.get(&(cid.to_owned(), plugin_name.to_owned()))
                    .filter(|entry| now.duration_since(entry.at) < CAUSATION_TTL)
                    .map(|entry| entry.depth)
            });
            let parent_depth = active_depth.max(seen_depth);
            if parent_depth.is_some_and(|depth| depth >= 1) {
                tracing::warn!(plugin = %plugin_name, %kind, "publish dropped: it would answer a plugin notice");
                return Ok(refused(409, "max publish depth exceeded", 0));
            }
            cid.to_owned()
        } else {
            uuid::Uuid::new_v4().simple().to_string()
        };
        if let Some(retry_after) = self.publish_rate_hit(plugin_name, principal) {
            tracing::warn!(plugin = %plugin_name, %kind, retry_after, "publish rate limited");
            return Ok(refused(429, "rate_limited", retry_after));
        }
        let record = PublishedRecord {
            source_plugin: plugin_name.to_owned(),
            kind: kind.to_owned(),
            payload: fields,
            causation_id: causation,
            depth: 1,
        };
        self.act_on(&record);
        if let Ok(mut recent) = self.events.recent.lock() {
            if recent.len() >= RECENT_PUBLISHED {
                recent.pop_front();
            }
            recent.push_back(record);
        }
        self.events.published.fetch_add(1, Ordering::Relaxed);
        Ok(PluginPublishResult {
            ok: true,
            status: 200,
            retry_after: 0,
            error: None,
        })
    }

    /// What each publish kind does. Notices reach the other subscribers;
    /// notes and invalidation hints are hints only and go to the log,
    /// tagged with the plugin, for the admin to read.
    fn act_on(self: &Arc<Self>, record: &PublishedRecord) {
        let field = |key: &str| record.payload.get(key).cloned().unwrap_or_default();
        match record.kind.as_str() {
            "plugin_notice" => {
                let event = PluginEvent {
                    kind: EventKind::PluginNotice,
                    payload: EventPayload::Notice(NoticeEvent {
                        source_plugin: record.source_plugin.clone(),
                        title: field("title"),
                        body: field("body"),
                    }),
                    causation_id: record.causation_id.clone(),
                };
                tracing::info!(plugin = %record.source_plugin, title = %field("title"), "plugin notice");
                self.deliver(vec![event], record.depth);
            }
            "download_note" => {
                tracing::info!(
                    plugin = %record.source_plugin,
                    task_id = %field("task_id"),
                    note = %field("note"),
                    "plugin note on a download"
                );
            }
            "indexer_invalidate" => {
                tracing::info!(
                    plugin = %record.source_plugin,
                    target_source = %field("target_source"),
                    "plugin asked for a fresh search; the next search for that source asks it again"
                );
            }
            _ => {}
        }
    }

    /// Record a publish; `None` when allowed, else Retry-After seconds.
    fn publish_rate_hit(&self, plugin_name: &str, principal: &str) -> Option<u64> {
        let now = Instant::now();
        let mut guard = self.events.publish_rate.lock().ok()?;
        let key = (plugin_name.to_owned(), principal.to_owned());
        if !guard.contains_key(&key) && guard.len() >= PUBLISH_RATE_CAP {
            guard.retain(|_, hits| {
                hits.iter()
                    .any(|hit| now.duration_since(*hit) < PUBLISH_RATE_WINDOW)
            });
            if guard.len() >= PUBLISH_RATE_CAP {
                return Some(PUBLISH_RATE_WINDOW.as_secs());
            }
        }
        let hits = guard.entry(key).or_default();
        hits.retain(|hit| now.duration_since(*hit) < PUBLISH_RATE_WINDOW);
        if hits.len() >= PUBLISH_RATE_LIMIT {
            let retry_after = hits
                .first()
                .and_then(|oldest| oldest.checked_add(PUBLISH_RATE_WINDOW))
                .and_then(|reset| reset.checked_duration_since(now))
                .map(|wait| wait.as_secs() + 1)
                .unwrap_or(1)
                .max(1);
            return Some(retry_after);
        }
        hits.push(now);
        None
    }
}

/// Validate one publish payload into its stored field map: no unknown
/// fields, references non-empty, `note` and `body` default to empty.
fn validate_payload(
    kind: &str,
    payload: &PublishPayload,
) -> Result<HashMap<String, String>, String> {
    let Some(allowed) = publish_fields(kind) else {
        return Err(format!("unknown publish kind '{kind}'"));
    };
    let data = match payload {
        PublishPayload::Empty => HashMap::new(),
        PublishPayload::Fields(fields) => fields.clone(),
    };
    let mut unknown: Vec<&str> = data
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .map(String::as_str)
        .collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return Err(format!(
            "unknown fields for kind '{kind}': [{}]",
            unknown.join(", ")
        ));
    }
    let mut stored = HashMap::new();
    for field in allowed {
        let value = data.get(*field).cloned().unwrap_or_default();
        let optional = matches!(*field, "note" | "body");
        if !optional && value.trim().is_empty() {
            return Err(format!("missing fields for kind '{kind}': ['{field}']"));
        }
        stored.insert((*field).to_owned(), value);
    }
    if kind == "download_note"
        && stored
            .get("note")
            .is_some_and(|note| note.len() > NOTE_MAX_BYTES)
    {
        return Err("note exceeds 1 KiB".to_owned());
    }
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> PublishPayload {
        PublishPayload::Fields(
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        )
    }

    #[test]
    fn payloads_refuse_unknown_and_missing_fields() {
        assert!(validate_payload("download_note", &fields(&[("task_id", "t")])).is_ok());
        let unknown = validate_payload("plugin_notice", &fields(&[("title", "t"), ("url", "x")]));
        assert_eq!(
            unknown.unwrap_err(),
            "unknown fields for kind 'plugin_notice': [url]"
        );
        assert!(validate_payload("indexer_invalidate", &PublishPayload::Empty).is_err());
        let long = "x".repeat(NOTE_MAX_BYTES + 1);
        assert!(
            validate_payload(
                "download_note",
                &fields(&[("task_id", "t"), ("note", &long)])
            )
            .is_err()
        );
    }

    #[test]
    fn inflight_guard_cleans_up_on_advance_drop_and_panic() {
        let inflight = Arc::new(Mutex::new(InflightState::default()));
        {
            let mut guard = InflightGuard::claim(&inflight, "toy", "c1", 0).unwrap();
            assert!(InflightGuard::claim(&inflight, "toy", "c2", 0).is_none());
            {
                let state = inflight.lock().unwrap();
                assert!(state.busy.contains("toy"));
                assert_eq!(
                    state.active.get(&("toy".to_owned(), "c1".to_owned())),
                    Some(&0)
                );
            }
            guard.advance("c2", 0);
            {
                let state = inflight.lock().unwrap();
                assert!(
                    !state
                        .active
                        .contains_key(&("toy".to_owned(), "c1".to_owned()))
                );
                assert_eq!(
                    state.active.get(&("toy".to_owned(), "c2".to_owned())),
                    Some(&0)
                );
            }
        }
        {
            let state = inflight.lock().unwrap();
            assert!(state.busy.is_empty());
            assert!(state.active.is_empty());
        }

        let inflight_panic = Arc::clone(&inflight);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = InflightGuard::claim(&inflight_panic, "toy", "c3", 1).unwrap();
            panic!("simulated task panic");
        }));
        assert!(caught.is_err());
        let state = inflight.lock().unwrap();
        assert!(state.busy.is_empty());
        assert!(state.active.is_empty());
    }
}
