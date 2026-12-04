//! ListenBrainz counts for the recordings on an album's displayed tracklist.
//! The web UI works out which tracks get a flame from them.

use droppedneedle_providers::RequestPriority;

use super::models::{AlbumTrackPopularityResponse, RecordingPopularity};
use super::{Catalog, CatalogError, clean_recording};

/// Most recordings one request takes: a local bound well above any
/// tracklist. The reads to ListenBrainz go out in recorded batch sizes.
const MAX_RECORDINGS: usize = 1_000;

impl Catalog {
    pub(super) async fn popular_album_recordings(
        &self,
        recording_mbids: &[String],
    ) -> Result<AlbumTrackPopularityResponse, CatalogError> {
        if recording_mbids.len() > MAX_RECORDINGS {
            return Err(CatalogError::Invalid(format!(
                "At most {MAX_RECORDINGS} recordings can be ranked"
            )));
        }
        let mut ids = recording_mbids
            .iter()
            .map(|id| {
                clean_recording(id)
                    .ok_or_else(|| CatalogError::Invalid("Invalid recording MBID".to_owned()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        ids.sort_unstable();
        ids.dedup();

        let Some(client) = self.upstream().listenbrainz().filter(|_| !ids.is_empty()) else {
            return Ok(AlbumTrackPopularityResponse::default());
        };
        let counts = client
            .cached_recording_popularity(
                self.upstream().cache(),
                &ids,
                RequestPriority::UserInitiated,
            )
            .await
            .map_err(CatalogError::Unavailable)?;
        Ok(AlbumTrackPopularityResponse {
            recordings: counts
                .into_iter()
                .map(|(id, row)| {
                    (
                        id,
                        RecordingPopularity {
                            listens: row.listens,
                            listeners: row.listeners,
                        },
                    )
                })
                .collect(),
        })
    }
}
