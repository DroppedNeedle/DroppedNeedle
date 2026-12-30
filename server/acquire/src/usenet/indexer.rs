//! The one seam every Usenet search goes through.
//!
//! [`Indexer`] is implemented by the native Newznab list, by Prowlarr and
//! by plugin indexers that feed Usenet. The Usenet source holds the
//! indexers the settings choose (the native list or Prowlarr, then any
//! plugin indexers) and searches them all the same way; only the wiring
//! reads the backend setting. Every search names its priority: a person's
//! search is user priority, the download worker's background.

use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::newznab::{IndexerResult, UsenetRelease};
use crate::downloads::source_tag::SourceTag;
use crate::target::SearchTarget;
use droppedneedle_plugins::host::PluginHost;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::newznab::NewznabClient;

/// What one Usenet search asks for.
pub enum IndexerQuery<'a> {
    /// The target's album.
    Album(&'a SearchTarget),
    /// A single track on its own (the last resort).
    Track {
        /// Credited artist.
        artist: &'a str,
        /// Track title.
        title: &'a str,
        /// Known track duration in seconds, when available.
        duration_seconds: Option<f64>,
    },
}

/// What one indexer search came back with: the releases found, and whether
/// every enabled indexer under this seam answered.
#[derive(Debug, Clone)]
pub struct IndexerSearch {
    /// Releases found, best first.
    pub hits: Vec<IndexerResult>,
    /// False when any enabled indexer under this seam did not answer (error,
    /// timeout, auth refusal, rate limit or grab cap). True when every
    /// enabled indexer answered, including when none is turned on.
    pub complete: bool,
}

impl IndexerSearch {
    /// Wrap releases returned by a Newznab or Prowlarr indexer.
    pub fn from_usenet(releases: Vec<UsenetRelease>, complete: bool) -> Self {
        Self {
            hits: releases
                .into_iter()
                .map(|usenet| IndexerResult {
                    source: SourceTag::Usenet,
                    usenet,
                })
                .collect(),
            complete,
        }
    }
}

/// One place Usenet releases are found. An indexer that refuses, limits or
/// answers garbage contributes no releases and marks [`IndexerSearch::complete`]
/// false, so one bad indexer never sinks the others while callers still know
/// not every enabled indexer answered.
pub trait Indexer: Send + Sync {
    /// Releases for `query`, best first, asked at `priority`, and whether
    /// every enabled indexer answered.
    fn search<'a>(
        &'a self,
        query: &'a IndexerQuery<'a>,
        priority: RequestPriority,
    ) -> BoxFuture<'a, IndexerSearch>;

    /// The client an NZB from indexer `indexer_id` is fetched through, when
    /// this seam calls that indexer itself. `None` leaves the fetch direct:
    /// Prowlarr is a service the user runs, and a plugin paces its own.
    fn grab_client(&self, _indexer_id: &str) -> Option<NewznabClient> {
        None
    }

    /// How long this seam's grabs are paced for, when an indexer under it
    /// is at its cap or resting. Read-only: asking calls nothing.
    fn grab_wait(&self) -> Option<std::time::Duration> {
        None
    }
}

/// Every enabled plugin indexer whose target is Usenet.
pub struct PluginIndexers {
    host: Arc<PluginHost>,
}

impl PluginIndexers {
    /// The Usenet-feeding indexers among `host`'s plugins.
    pub fn new(host: Arc<PluginHost>) -> Self {
        Self { host }
    }
}

impl Indexer for PluginIndexers {
    /// Results without an http(s) NZB URL cannot go to SABnzbd and are
    /// skipped. A plugin paces its own calls, so the priority is not
    /// passed on.
    fn search<'a>(
        &'a self,
        query: &'a IndexerQuery<'a>,
        _priority: RequestPriority,
    ) -> BoxFuture<'a, IndexerSearch> {
        Box::pin(async move {
            // Plugin indexers name the source they feed by its stored text.
            let usenet = SourceTag::Usenet.to_string();
            let found = match query {
                IndexerQuery::Track {
                    artist,
                    title,
                    duration_seconds,
                } => {
                    self.host
                        .search_track(&usenet, artist, title, None, *duration_seconds)
                        .await
                }
                IndexerQuery::Album(target) => {
                    self.host
                        .search_album(
                            &usenet,
                            &target.artist,
                            &target.album_title,
                            target.year.map(i64::from),
                            i64::try_from(target.tracklist.len())
                                .ok()
                                .filter(|count| *count > 0),
                            (!target.release_group_mbid.is_empty())
                                .then_some(target.release_group_mbid.as_str()),
                        )
                        .await
                }
            };
            let hits = found
                .value
                .into_iter()
                .filter(|hit| {
                    hit.nzb_url.starts_with("https://") || hit.nzb_url.starts_with("http://")
                })
                .map(|hit| IndexerResult {
                    source: SourceTag::Usenet,
                    usenet: UsenetRelease {
                        indexer_id: "plugin".to_owned(),
                        indexer_name: "plugin".to_owned(),
                        guid: hit.payload,
                        title: hit.title,
                        nzb_url: hit.nzb_url,
                        size_bytes: hit.size_bytes.max(0) as u64,
                        category_ids: Vec::new(),
                        grabs: None,
                        files: None,
                        usenet_date: hit.usenet_date,
                        password: 0,
                    },
                })
                .collect();
            IndexerSearch {
                hits,
                complete: found.complete,
            }
        })
    }
}
