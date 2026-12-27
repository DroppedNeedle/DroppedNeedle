//! slskd/Soulseek acquisition.
//!
//! The client surface is [`SlskdRepository`]: album and track acquisition
//! search over the query ladders, download enqueue/status keyed by
//! `(username, filenames)`, and the mount diagnosis. The quality band, the
//! saved recipe and the search timings come from [`DownloadPolicy`]. The
//! in-repo [`MockSlskd`] server is the executable record of the
//! live-verified quirks; the `acquire_slskd` contract tests run against it
//! on loopback and never touch a live slskd instance.

pub mod client;
pub mod diagnosis;
pub mod folders;
pub mod http;
pub mod locate;
pub mod models;
pub mod policy;
pub mod query;
pub mod repository;

pub use client::SlskdClient;
pub use diagnosis::MountDiagnosis;
pub use http::{HttpFault, HttpReply, ReqwestSlskdHttp, SlskdHttp};
pub use locate::Locator;
pub use models::{
    SlskdEnqueueResponse, SlskdFile, SlskdOptions, SlskdSearchResponse, SlskdTransfer,
    SlskdUserSearchResponse,
};
pub use policy::DownloadPolicy;
pub use query::{
    LadderStage, QueryRung, album_query_ladder, album_query_rungs, artist_before_ampersand,
    artist_only_queries, fold_latin_diacritics, sanitize_query, stripped_album_title,
    track_query_ladder,
};
pub use repository::{
    EnqueueFile, SearchResult, ServiceStatus, SlskdRepository, TaskHandle, TaskStatus,
    aggregate_status, extension_from_filename, match_transfers, state_flags,
};

/// NFC-normalised filename for comparing Soulseek transfer names against disk entries.
pub(super) fn normalised_filename(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    value.nfc().collect()
}
