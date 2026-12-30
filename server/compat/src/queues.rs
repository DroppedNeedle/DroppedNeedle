//! Saved play queues and bookmarks over `compat_play_queues`,
//! `compat_play_queue_items` and `compat_bookmarks`.
//!
//! Both protocols and the web player share these rows per user, so a
//! queue saved from one client resumes in another, and both survive a
//! restart. Every queue save tells the person's open tabs
//! (`play_queue_changed`).

use std::collections::HashMap;

use rusqlite::{OptionalExtension as _, params};

use crate::sql;
use crate::subsonic::records::{BookmarkRecord, QueueState};
use droppedneedle_catalog::collections::db::{CollectionsDb, StoreError};
use droppedneedle_kernel::events::{EventHub, PlayQueueChanged, UserNotice};

/// Durable per-user play queues and bookmarks.
#[derive(Debug, Clone)]
pub struct CompatQueues {
    db: CollectionsDb,
    events: EventHub,
}

/// The saved queue as it plays now: the queued songs `found` holds, in
/// order, the current song's index among them and how far into it. A
/// save stores ids as sent, so every reader (Subsonic and the web player)
/// leaves out songs the library can't play through this one rule; when
/// the stored current song is left out, the next kept song (else the
/// last) becomes current from its start.
pub(crate) fn kept<'a, T>(
    queue: &QueueState,
    found: &'a HashMap<String, T>,
) -> (Vec<&'a T>, Option<usize>, i64) {
    let mut tracks = Vec::new();
    let mut retained = Vec::new();
    for (index, file_id) in queue.file_ids.iter().enumerate() {
        if let Some(track) = found.get(file_id) {
            tracks.push(track);
            retained.push(index);
        }
    }
    let stored = queue.current_index.unwrap_or(0);
    let next = retained.partition_point(|index| *index < stored);
    let current = (!retained.is_empty()).then(|| next.min(retained.len() - 1));
    let position = if retained.get(next) == Some(&stored) {
        queue.position_ms
    } else {
        0
    };
    (tracks, current, position)
}

impl CompatQueues {
    /// Queues over one database, telling `events` of each queue save.
    pub fn new(db: CollectionsDb, events: EventHub) -> Self {
        Self { db, events }
    }

    /// Share links over the same database.
    pub fn shares(&self) -> crate::shares::CompatShares {
        crate::shares::CompatShares::new(self.db.clone())
    }

    /// Saved queue for a user (empty when never saved). The head and its
    /// items are one answer, so they share one read.
    pub async fn get_queue(&self, user_id: &str) -> Result<QueueState, StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .read("compat.queue", move |conn| {
                let head = conn
                    .query_row(sql::QUEUE_HEAD.text(), [&user_id], sql::QueueHead::read)
                    .optional()?;
                let Some(head) = head else {
                    return Ok(QueueState::default());
                };
                let file_ids = conn
                    .prepare_cached(sql::QUEUE_ITEMS.text())?
                    .query_map([&user_id], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                Ok(QueueState {
                    file_ids,
                    current_index: head
                        .current_index
                        .and_then(|index| usize::try_from(index).ok()),
                    position_ms: head.position_ms,
                    updated_at: head.updated_at as f64 / 1000.0,
                    changed_by_client: head.changed_by_client,
                })
            })
            .await
    }

    /// Replace a user's saved queue in one transaction (the items only
    /// when they changed), then tell their open tabs.
    pub async fn replace_queue(
        &self,
        user_id: &str,
        file_ids: &[String],
        current_index: Option<usize>,
        position_ms: i64,
        changed_by_client: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        let (owner, file_ids, client) = (
            user_id.to_owned(),
            file_ids.to_vec(),
            changed_by_client.to_owned(),
        );
        self.db
            .write("compat.queue.replace", move |tx| {
                tx.execute(
                    sql::PUT_QUEUE.text(),
                    params![
                        owner,
                        current_index.map(|index| index as i64),
                        position_ms,
                        now_ms,
                        client
                    ],
                )?;
                // A save that only moves on (pause, a later spot) keeps
                // the item rows rather than rewriting up to 500 of them.
                let stored = tx
                    .prepare_cached(sql::QUEUE_ITEMS.text())?
                    .query_map([&owner], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                if stored == file_ids {
                    return Ok(());
                }
                tx.execute(sql::CLEAR_QUEUE_ITEMS.text(), params![owner])?;
                let mut insert = tx.prepare_cached(sql::ADD_QUEUE_ITEM.text())?;
                for (index, file_id) in file_ids.iter().enumerate() {
                    insert.execute(params![owner, index as i64, file_id])?;
                }
                Ok(())
            })
            .await?;
        self.events.notify(
            user_id,
            UserNotice::PlayQueueChanged(PlayQueueChanged {
                changed_at: now_ms,
                changed_by: changed_by_client.to_owned(),
            }),
        );
        Ok(())
    }

    /// Bookmarks for a user, most recently changed first.
    pub async fn list_bookmarks(&self, user_id: &str) -> Result<Vec<BookmarkRecord>, StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .read("compat.bookmarks", move |conn| {
                let rows = conn
                    .prepare_cached(sql::BOOKMARKS.text())?
                    .query_map([&user_id], |row| {
                        let row = sql::BookmarkColumns::read(row)?;
                        Ok(BookmarkRecord {
                            file_id: row.file_id,
                            position_ms: row.position_ms,
                            comment: row.comment,
                            created_at: row.created_at / 1000,
                            changed_at: row.changed_at / 1000,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await
    }

    /// Create or update a bookmark.
    pub async fn upsert_bookmark(
        &self,
        user_id: &str,
        file_id: &str,
        position_ms: i64,
        comment: &str,
        now_ms: i64,
    ) -> Result<(), StoreError> {
        let (user_id, file_id, comment) =
            (user_id.to_owned(), file_id.to_owned(), comment.to_owned());
        self.db
            .write("compat.bookmark.upsert", move |tx| {
                tx.execute(
                    sql::PUT_BOOKMARK.text(),
                    params![user_id, file_id, position_ms, comment, now_ms],
                )?;
                Ok(())
            })
            .await
    }

    /// Delete a bookmark.
    pub async fn delete_bookmark(&self, user_id: &str, file_id: &str) -> Result<(), StoreError> {
        let (user_id, file_id) = (user_id.to_owned(), file_id.to_owned());
        self.db
            .write("compat.bookmark.delete", move |tx| {
                tx.execute(sql::DELETE_BOOKMARK.text(), params![user_id, file_id])?;
                Ok(())
            })
            .await
    }
}
