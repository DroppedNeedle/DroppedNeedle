//! Read bounded pages without hydrating the rest of the saved queue.
use super::{
    CHUNK_SIZE, Position, QueueRepeat, SavedQueueTrack, chunks, queue_id, resolve, stored,
};
use crate::collections::{CollectionsState, error::CollectionsError};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

// Leave room for the header, JSON array delimiters and transport wrappers.
const MAX_ENTRY_BYTES: usize = 512 * 1024;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct QueuePageQuery {
    /// The snapshot revision in the list entry for this queue.
    expected_revision: i64,
    /// Zero-based playback offset. Defaults to the first occurrence.
    offset: Option<usize>,
    /// Maximum occurrences to return, from 1 through 100. Defaults to 100.
    limit: Option<usize>,
}
#[derive(Serialize, ToSchema)]
pub(crate) struct QueuePage {
    revision: i64,
    total: usize,
    offset: usize,
    next: Option<usize>,
    /// Original occurrence index of the saved playhead.
    cursor: usize,
    position_ms: u64,
    repeat: QueueRepeat,
    shuffled: bool,
    entries: Vec<QueueEntry>,
}
#[derive(Serialize, ToSchema)]
pub(crate) struct QueueEntry {
    /// Original occurrence index. Pages themselves follow playback order.
    index: usize,
    saved_id: String,
    /// Current playable file, or null when the saved file is unavailable.
    track: Option<SavedQueueTrack>,
}

pub(super) async fn read(
    state: &CollectionsState,
    user: String,
    id: String,
    query: QueuePageQuery,
) -> Result<QueuePage, CollectionsError> {
    let id = queue_id(&id)?;
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(CHUNK_SIZE);
    if !(1..=CHUNK_SIZE).contains(&limit) {
        return Err(invalid_page());
    }
    let (revision, total, position, occurrences) = state
        .db
        .read("saved_queues.page", move |conn| {
            let Some(row) = stored(conn, &user, &id)? else {
                return Ok(Err(CollectionsError::NotFound));
            };
            if query.expected_revision != row.revision {
                return Ok(Err(super::stale()));
            }
            if offset >= row.track_count {
                return Ok(Err(invalid_page()));
            }
            let end = (offset + limit).min(row.track_count);
            let occurrences = chunks(
                conn,
                &user,
                &id,
                offset / CHUNK_SIZE,
                (end - 1) / CHUNK_SIZE,
            )?
            .into_iter()
            .skip(offset % CHUNK_SIZE)
            .take(end - offset)
            .collect::<Vec<_>>();
            let position: Position = serde_json::from_str(&row.position)?;
            Ok(Ok((row.revision, row.track_count, position, occurrences)))
        })
        .await??;
    let tracks = resolve(
        state,
        occurrences
            .iter()
            .map(|entry| entry.saved_id.clone())
            .collect(),
    )
    .await?;
    let mut entries = Vec::with_capacity(occurrences.len());
    let mut bytes = 0;
    for entry in occurrences {
        let super::Occurrence { index, saved_id } = entry;
        let track = tracks.get(&saved_id).cloned();
        let entry = QueueEntry {
            index,
            saved_id,
            track,
        };
        bytes += serde_json::to_vec(&entry)
            .map_err(|e| CollectionsError::internal(&e))?
            .len();
        if bytes > MAX_ENTRY_BYTES {
            if entries.is_empty() {
                return Err(CollectionsError::invalid(
                    "Track metadata exceeds the queue page limit.",
                ));
            }
            break;
        }
        entries.push(entry);
    }
    let end = offset + entries.len();
    Ok(QueuePage {
        revision,
        total,
        offset,
        next: (end < total).then_some(end),
        cursor: position.cursor,
        position_ms: position.position_ms,
        repeat: position.repeat,
        shuffled: position.shuffled,
        entries,
    })
}

fn invalid_page() -> CollectionsError {
    CollectionsError::invalid("Choose a valid queue offset and a page size between 1 and 100.")
}
