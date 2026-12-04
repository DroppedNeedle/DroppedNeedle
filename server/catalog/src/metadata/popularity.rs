//! Community popularity for the recordings on an album's displayed tracklist.

use std::collections::BTreeMap;

use droppedneedle_providers::RequestPriority;

use super::models::AlbumTrackPopularityResponse;
use super::{Catalog, CatalogError, clean_recording};

// ListenBrainz bounds POST /1/popularity/recording to this many IDs.
const MAX_RECORDINGS: usize = 1_000;
const MIN_LISTENERS: u64 = 10;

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
        let standout_limit = if ids.len() > 1 {
            ids.len().div_ceil(4).min(3)
        } else {
            0
        };
        let mut listener_counts = BTreeMap::new();
        let mut ranked = Vec::new();
        for id in ids {
            let Some(&(listens, listeners)) = counts.get(&id) else {
                continue;
            };
            if listeners > 0 {
                listener_counts.insert(id.clone(), listeners);
            }
            if listeners >= MIN_LISTENERS && listens > 0 {
                ranked.push((listens, listeners, id));
            }
        }
        ranked.sort_unstable_by(|left, right| {
            (right.0, right.1)
                .cmp(&(left.0, left.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        let album_standouts = ranked
            .into_iter()
            .take(standout_limit)
            .map(|(_, _, id)| id)
            .collect();
        Ok(AlbumTrackPopularityResponse {
            album_standouts,
            listener_counts,
        })
    }
}
