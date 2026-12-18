//! Acquisition events for `subscriber` plugins, the live event stream and
//! people's notices.
//!
//! The download worker reports `download_started`, `download_completed`
//! and `download_failed`; request intake reports `request_created`; the
//! flow ticks report `request_fulfilled` and `import_finished`. Each goes
//! to the plugin host in the background: a slow
//! plugin never delays the flow that raised the event. Flow notices for a
//! user (`wanted_*`, `auto_download_enqueued`, `request_imported`) go to
//! the event hub. The notices about settled requests are queued on the
//! jobs table in the settling write ([`crate::notifications`]).

use std::sync::Arc;

use rusqlite::Transaction;

use super::flows::seams::{FlowEvent, TickSink};
use super::requests::settle::Fulfilled;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::jobs::queue::JobQueue;
use droppedneedle_plugins::host::PluginHost;
use droppedneedle_plugins::runtime::{
    DownloadTaskEvent, EventKind, EventPayload, ImportEvent, PluginEvent, RequestEvent,
};

/// Send one event to the plugin host.
pub fn announce(plugins: &Arc<PluginHost>, kind: EventKind, payload: EventPayload) {
    plugins.dispatch_event(PluginEvent {
        kind,
        payload,
        causation_id: String::new(),
    });
}

/// A download lifecycle event.
pub fn download_event(
    plugins: &Arc<PluginHost>,
    kind: EventKind,
    task: &super::downloads::store::TaskRow,
    source: &str,
    outcome: &str,
) {
    announce(
        plugins,
        kind,
        EventPayload::Download(DownloadTaskEvent {
            task_id: task.id.clone(),
            user_id: task.user_id.clone(),
            release_group_mbid: task.release_group_mbid.clone(),
            source: source.to_owned(),
            outcome: outcome.to_owned(),
        }),
    );
}

/// Flow ticks: logged as before, the outcomes plugins care about go to
/// them, user notices go to the live event stream, and the notices about
/// settled requests are queued on the jobs table.
pub struct FlowTicks {
    plugins: Arc<PluginHost>,
    events: droppedneedle_kernel::events::EventHub,
    jobs: JobQueue,
}

impl FlowTicks {
    /// Tick sink over the plugin host, the event hub and the jobs table.
    pub fn new(
        plugins: Arc<PluginHost>,
        events: droppedneedle_kernel::events::EventHub,
        jobs: JobQueue,
    ) -> Self {
        Self {
            plugins,
            events,
            jobs,
        }
    }
}

impl TickSink for FlowTicks {
    fn emit(&self, kind: &str, detail: &str, at: i64) {
        tracing::debug!(kind, detail, at, "flow tick");
    }

    fn queue_notices(
        &self,
        tx: &Transaction<'_>,
        fulfilled: &[Fulfilled],
        failed: &[String],
    ) -> Result<(), DbError> {
        crate::notifications::queue_settled(&self.jobs, tx, fulfilled, failed)
    }

    fn announce(&self, event: FlowEvent) {
        match event {
            FlowEvent::Notify { user_id, notice } => self.events.notify(&user_id, notice),
            FlowEvent::RequestFulfilled {
                request_id,
                user_id,
                release_group_mbid,
            } => announce(
                &self.plugins,
                EventKind::RequestFulfilled,
                EventPayload::Request(RequestEvent {
                    request_id,
                    user_id,
                    release_group_mbid,
                    status: "imported".to_owned(),
                }),
            ),
            FlowEvent::ImportFinished {
                release_group_mbid,
                track_count,
                source,
            } => announce(
                &self.plugins,
                EventKind::ImportFinished,
                EventPayload::Import(ImportEvent {
                    release_group_mbid,
                    track_count,
                    source,
                }),
            ),
        }
    }
}
