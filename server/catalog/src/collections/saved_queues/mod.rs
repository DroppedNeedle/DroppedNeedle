//! Private snapshots of a local library queue. Occurrence indexes belong to
//! the immutable snapshot, so two copies of one song remain distinguishable.
mod pages;
pub(super) mod routes;
pub(crate) mod sql;

use rusqlite::{OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use utoipa::ToSchema;
use uuid::Uuid;

use super::{db::CollectionsDb, error::CollectionsError};

const MAX_TRACKS: usize = 10_000;
const MAX_QUEUES: usize = 32;
const CHUNK_SIZE: usize = 100;

#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum QueueRepeat {
    Off,
    One,
    All,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub(crate) struct QueueSnapshot {
    /// Local library file IDs, in original order, including repeated occurrences.
    track_ids: Vec<String>,
    /// Zero-based occurrence in track_ids, independent of shuffle.
    cursor: usize,
    position_ms: u64,
    /// In shuffle mode, each occurrence index appears exactly once in playback order.
    shuffle_order: Option<Vec<usize>>,
    repeat: QueueRepeat,
}

#[derive(Deserialize, Serialize, ToSchema)]
pub(crate) struct SavedQueue {
    /// A UUID chosen by the client for this snapshot. Reuse it on a retry.
    id: String,
    name: String,
    snapshot: QueueSnapshot,
}

#[derive(Deserialize, Serialize)]
struct Position {
    cursor: usize,
    position_ms: u64,
    repeat: QueueRepeat,
    shuffled: bool,
}

#[derive(Deserialize, Serialize)]
struct Occurrence {
    index: usize,
    saved_id: String,
}

#[derive(Deserialize, ToSchema)]
pub(crate) struct SaveQueueRequest {
    /// Revision read from the list before saving.
    expected_revision: i64,
    queue: SavedQueue,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SavedQueueList {
    revision: i64,
    queues: Vec<SavedQueueSummary>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SavedQueueSummary {
    id: String,
    name: String,
    track_count: usize,
    /// Revision of this immutable snapshot, for entry reads.
    revision: i64,
}

/// Current metadata for a playable saved track. The snapshot carries its sequence.
#[derive(Clone, Serialize, ToSchema)]
pub(crate) struct SavedQueueTrack {
    /// Current streamable ID, including when this saved ID has since been linked to another file.
    id: String,
    title: String,
    artist: String,
    artist_id: Option<String>,
    album: String,
    album_id: String,
    duration_seconds: Option<f64>,
    format: String,
    track_number: i64,
    disc_number: i64,
    cover_available: bool,
}

impl SavedQueue {
    fn validate(&mut self) -> Result<(), CollectionsError> {
        self.id = Uuid::parse_str(&self.id)
            .map_err(|_| CollectionsError::invalid("Choose a UUID for the saved queue."))?
            .to_string();
        self.name = self.name.trim().to_owned();
        if self.name.is_empty()
            || self.name.chars().count() > 100
            || self.name.chars().any(char::is_control)
        {
            return Err(CollectionsError::invalid(
                "Use a queue name of up to 100 characters.",
            ));
        }
        let snapshot = &self.snapshot;
        let len = snapshot.track_ids.len();
        if !(1..=MAX_TRACKS).contains(&len)
            || snapshot.cursor >= len
            || snapshot.position_ms > 604_800_000
        {
            return Err(CollectionsError::invalid(
                "Save between 1 and 10,000 tracks with a valid cursor and a position within seven days.",
            ));
        }
        if snapshot.track_ids.iter().any(|id| {
            id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        }) {
            return Err(CollectionsError::invalid(
                "Use local library track IDs in a saved queue.",
            ));
        }
        if let Some(order) = &snapshot.shuffle_order {
            let mut seen = vec![false; len];
            if order.len() != len
                || order
                    .iter()
                    .any(|&i| i >= len || std::mem::replace(&mut seen[i], true))
            {
                return Err(CollectionsError::invalid(
                    "Shuffle order must include every occurrence once.",
                ));
            }
        }
        Ok(())
    }
}

pub(super) async fn list(
    db: &CollectionsDb,
    user: String,
) -> Result<SavedQueueList, CollectionsError> {
    Ok(db
        .read("saved_queues.list", move |conn| {
            let mut stmt = conn.prepare(sql::LIST.text())?;
            let rows = stmt
                .query_map([&user], |row| {
                    let entry = sql::Summary::read(row)?;
                    Ok(SavedQueueSummary {
                        id: entry.id,
                        name: entry.name,
                        track_count: entry.track_count,
                        revision: entry.revision,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let revision = revision(conn, &user)?;
            Ok(SavedQueueList {
                revision,
                queues: rows,
            })
        })
        .await?)
}

pub(super) async fn get(
    state: &super::CollectionsState,
    user: String,
    id: String,
) -> Result<SavedQueue, CollectionsError> {
    let id = queue_id(&id)?;
    state
        .db
        .read("saved_queues.get", move |conn| {
            let Some(row) = stored(conn, &user, &id)? else {
                return Ok(Err(CollectionsError::NotFound));
            };
            let position: Position = serde_json::from_str(&row.position)?;
            let last_chunk = (row.track_count - 1) / CHUNK_SIZE;
            let entries = chunks(conn, &user, &id, 0, last_chunk)?;
            let mut track_ids = vec![String::new(); row.track_count];
            let mut order = position
                .shuffled
                .then(|| Vec::with_capacity(row.track_count));
            for entry in entries {
                track_ids[entry.index] = entry.saved_id;
                if let Some(order) = &mut order {
                    order.push(entry.index);
                }
            }
            Ok(Ok(SavedQueue {
                id,
                name: row.name,
                snapshot: QueueSnapshot {
                    track_ids,
                    cursor: position.cursor,
                    position_ms: position.position_ms,
                    shuffle_order: order,
                    repeat: position.repeat,
                },
            }))
        })
        .await?
}

fn queue_id(id: &str) -> Result<String, CollectionsError> {
    Uuid::parse_str(id)
        .map(|id| id.to_string())
        .map_err(|_| CollectionsError::NotFound)
}

fn stored(
    conn: &rusqlite::Connection,
    user: &str,
    id: &str,
) -> rusqlite::Result<Option<sql::Stored>> {
    conn.query_row(sql::ONE.text(), params![user, id], sql::Stored::read)
        .optional()
}

fn chunks(
    conn: &rusqlite::Connection,
    user: &str,
    id: &str,
    first: usize,
    last: usize,
) -> Result<Vec<Occurrence>, droppedneedle_kernel::db::DbError> {
    let mut stmt = conn.prepare_cached(sql::CHUNKS.text())?;
    let mut rows = stmt.query(params![user, id, first, last])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let json: String = row.get(0)?;
        entries.extend(serde_json::from_str::<Vec<Occurrence>>(&json)?);
    }
    Ok(entries)
}

async fn resolve(
    state: &super::CollectionsState,
    ids: BTreeSet<String>,
) -> Result<BTreeMap<String, SavedQueueTrack>, CollectionsError> {
    let resolved = state
        .db
        .read("saved_queues.track_ids", move |conn| {
            let mut statement = conn.prepare_cached(sql::TRACK_IDS.text())?;
            let rows = statement.query_map([serde_json::to_string(&ids)?], sql::TrackIds::read)?;
            let mut aliases = BTreeMap::new();
            for row in rows {
                let row = row?;
                aliases.insert(row.requested, row.current_id);
            }
            Ok(aliases)
        })
        .await?;
    let ids = resolved
        .values()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let playable: BTreeMap<_, _> = state
        .items
        .tracks_by_ids(&ids)
        .await
        .map_err(|err| match err {
            crate::local::stores::StoreError::Busy(operation) => {
                CollectionsError::Busy { operation }
            }
            other => CollectionsError::internal(&other),
        })?
        .into_iter()
        .map(|track| (track.id.clone(), track))
        .collect();
    let tracks = resolved
        .into_iter()
        .filter_map(|(saved, current)| {
            let track = playable.get(&current)?;
            Some((
                saved,
                SavedQueueTrack {
                    id: current,
                    title: track.title.clone(),
                    artist: track.artist_name.clone(),
                    artist_id: track.artist_id.clone(),
                    album: track.album_title.clone(),
                    album_id: track.album_id.clone(),
                    duration_seconds: track.duration_seconds,
                    format: track.codec().to_owned(),
                    track_number: track.track_number,
                    disc_number: track.disc_number,
                    cover_available: track.cover_available,
                },
            ))
        })
        .collect();
    Ok(tracks)
}

fn revision(conn: &rusqlite::Connection, user: &str) -> rusqlite::Result<i64> {
    conn.query_row(sql::REVISION.text(), [user], |row| row.get(0))
}

fn stale() -> CollectionsError {
    CollectionsError::Conflict {
        message: "Saved queues changed. Read the list again.".into(),
    }
}

pub(super) async fn save(
    db: &CollectionsDb,
    user: String,
    request: SaveQueueRequest,
) -> Result<(), CollectionsError> {
    let SaveQueueRequest {
        expected_revision,
        mut queue,
    } = request;
    queue.validate()?;
    let s = &queue.snapshot;
    let track_count = s.track_ids.len();
    let digest = Sha256::digest(serde_json::to_vec(s).map_err(|e| CollectionsError::internal(&e))?);
    let position = serde_json::to_string(&Position {
        cursor: s.cursor,
        position_ms: s.position_ms,
        repeat: s.repeat,
        shuffled: s.shuffle_order.is_some(),
    })
    .map_err(|e| CollectionsError::internal(&e))?;
    let occurrences: Vec<_> = (0..track_count)
        .map(|offset| {
            let index = s
                .shuffle_order
                .as_ref()
                .map_or(offset, |order| order[offset]);
            Occurrence {
                index,
                saved_id: s.track_ids[index].clone(),
            }
        })
        .collect();
    let encoded = occurrences
        .chunks(CHUNK_SIZE)
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CollectionsError::internal(&e))?;
    db.write("saved_queues.save", move |tx| {
        if let Some(old) = stored(tx, &user, &queue.id)? {
            return Ok(
                if old.name == queue.name && old.digest.as_slice() == &digest[..] {
                    Ok(())
                } else {
                    Err(CollectionsError::Conflict {
                        message: "A different queue already uses this ID.".into(),
                    })
                },
            );
        }
        if revision(tx, &user)? != expected_revision {
            return Ok(Err(stale()));
        }
        let count: usize = tx.query_row(sql::COUNT.text(), [&user], |r| r.get(0))?;
        if count >= MAX_QUEUES {
            return Ok(Err(CollectionsError::Conflict {
                message: "Delete a saved queue before saving another. The limit is 32.".into(),
            }));
        }
        tx.execute(
            sql::INSERT.text(),
            params![
                user,
                queue.id,
                queue.name,
                track_count,
                expected_revision + 1,
                position,
                &digest[..]
            ],
        )?;
        let mut insert = tx.prepare_cached(sql::ADD_CHUNK.text())?;
        for (chunk, entries) in encoded.iter().enumerate() {
            insert.execute(params![user, queue.id, chunk, entries])?;
        }
        tx.execute(sql::ADVANCE.text(), [&user])?;
        Ok(Ok(()))
    })
    .await?
}

pub(super) async fn delete(
    db: &CollectionsDb,
    user: String,
    id: String,
    expected_revision: i64,
) -> Result<(), CollectionsError> {
    let id = queue_id(&id)?;
    db.write("saved_queues.delete", move |tx| {
        let exists: bool = tx.query_row(sql::EXISTS.text(), params![user, id], |row| row.get(0))?;
        if !exists {
            return Ok(Err(CollectionsError::NotFound));
        }
        if revision(tx, &user)? != expected_revision {
            return Ok(Err(stale()));
        }
        tx.execute(sql::DELETE.text(), params![user, id])?;
        tx.execute(sql::ADVANCE.text(), [&user])?;
        Ok(Ok(()))
    })
    .await?
}
