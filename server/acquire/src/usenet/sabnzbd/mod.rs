//! SABnzbd download client: enqueue NZBs, track jobs, locate output.
//!
//! [`SabnzbdClient`] is the raw API wrapper (no business logic),
//! verified against SABnzbd 5.0.4: every call appends `output=json` + `apikey`
//! as suffix query params (never headers; Lidarr `SabnzbdProxy`), adds go
//! through `mode=addfile` (multipart POST of fetched + validated NZB bytes),
//! and `mode=addurl` is the enqueue fallback only. [`SabnzbdQueue`] is the
//! download-client layer: pre-enqueue `job_name` correlation, queue→history
//! status walk, storage remap onto the DroppedNeedle downloads mount, and
//! folder-based import source.

mod client;
mod error;
mod mount;
mod queue;
#[cfg(test)]
mod tests;

pub use super::sabnzbd_models::{
    AddResponse, Category, Config, History, HistorySlot, Misc, Queue, QueueSlot,
};
pub use droppedneedle_providers::newznab::MAX_NZB_BYTES;

pub use client::SabnzbdClient;
pub(super) use client::fetch_nzb;
pub use error::{
    HOSTNAME_REFUSED, MAX_SABNZBD_BODY_BYTES, NzbFetchError, NzbGrab, SabnzbdError,
    redact_query_secrets,
};
pub(super) use mount::{
    diagnose_mount, is_absolute_dir, mount_healthy, non_empty, resolve_exact_local_storage,
};
pub(super) use queue::grab_nzb;
pub use queue::{Health, Materialization, MountDiagnosis, SabnzbdQueue, TaskHandle, TaskStatus};
