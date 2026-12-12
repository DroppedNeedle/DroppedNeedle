//! A Jam played from its host's Subsonic app: the app's play queue is the
//! Jam, the app's saves change it as the merge says, and its reports move
//! it on to the song the app plays.

use std::sync::PoisonError;

use rusqlite::{OptionalExtension, params};

use super::{Done, JamService, check_tracks, hosted, insert_item, order, people, touch};
use crate::playback::jam::merge::{Entry, Item, Slot, merge};
use crate::playback::jam::sql::{self, OrderRow};
use crate::playback::jam::{AppQueue, IDLE_MS, JamError, JamSongState, MAX_SONGS};
use droppedneedle_kernel::db::Lane;
use droppedneedle_kernel::events::JamTimeline;

impl JamService {
    /// A report from `host`'s app: it plays `track_id` at `position_ms`, or
    /// has it paused. An app moves on to the next song by itself and says
    /// so only in its reports, so when that track is queued in their Jam
    /// after the song playing, the Jam moves to it first.
    ///
    /// # Errors
    ///
    /// `Db` when the Jam can't be read or written.
    pub async fn app_report(
        &self,
        host: &str,
        track_id: &str,
        position_ms: i64,
        playing: bool,
    ) -> Result<(), JamError> {
        let user = host.to_owned();
        let track = track_id.to_owned();
        let now = self.clock.now_ms();
        let next = self
            .db
            .read("jam.app_report", move |conn| {
                Ok::<_, JamError>(
                    conn.prepare_cached(sql::NEXT_OF_TRACK.text())?
                        .query_row(params![user, now, track], sql::NextRow::read)
                        .optional()?,
                )
            })
            .await?;
        if let Some(next) = next {
            self.set_playing(host, &next.id, Some(next.item_id)).await?;
        }
        self.report(host, track_id, position_ms, playing).await
    }

    /// The Jam `host` hosts as their app's (`client`) play queue: its
    /// queued songs, the one playing and where it is. Remembers what the
    /// app was given, so that its next save changes only those songs.
    /// `None` when they host no Jam.
    ///
    /// # Errors
    ///
    /// `Db` when the Jam can't be read.
    pub async fn app_queue(&self, host: &str, client: &str) -> Result<Option<AppQueue>, JamError> {
        let user = host.to_owned();
        let now = self.clock.now_ms();
        // One snapshot: the song playing must be one of the songs read.
        let found = self
            .db
            .read("jam.app_queue", move |conn| {
                let Some(jam) = hosted(conn, &user, now)? else {
                    return Ok(None);
                };
                let songs = order(conn, &jam.id)?;
                Ok::<_, JamError>(Some((jam, songs)))
            })
            .await?;
        let Some((jam, songs)) = found else {
            return Ok(None);
        };
        let queued: Vec<OrderRow> = songs
            .into_iter()
            .filter(|song| song.state == JamSongState::Queued)
            .collect();
        let current = queued
            .iter()
            .position(|song| Some(song.item_id) == jam.playing_item_id);
        let position_ms = match self.timeline(&jam.id) {
            Some(timeline)
                if current.is_some() && Some(timeline.item_id) == jam.playing_item_id =>
            {
                let ran = if timeline.playing {
                    now - timeline.at_ms
                } else {
                    0
                };
                (timeline.position_ms + ran).max(0)
            }
            _ => 0,
        };
        let seen = queued
            .iter()
            .map(|song| Item {
                item_id: song.item_id,
                track_id: song.track_id.clone(),
            })
            .collect();
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((host.to_owned(), client.to_owned()), (jam.id, seen));
        Ok(Some(AppQueue {
            track_ids: queued.into_iter().map(|song| song.track_id).collect(),
            current,
            position_ms,
            changed_ms: jam.expires_at - IDLE_MS,
        }))
    }

    /// `host`'s app (`client`) saved its play queue: `track_ids` in order,
    /// `current` the index of the song playing, at `position_ms`. When they
    /// host the Jam that app last read, the save changes it as the merge
    /// says: the app's changes apply to the songs it holds, and everyone
    /// else's stay. Answers whether it went to a Jam.
    ///
    /// # Errors
    ///
    /// `Invalid` for a song not in the library or a Jam that would hold too
    /// many; `Db` when the Jam can't be read or written.
    pub async fn app_save(
        &self,
        host: &str,
        client: &str,
        track_ids: Vec<String>,
        current: Option<usize>,
        position_ms: i64,
    ) -> Result<bool, JamError> {
        let app = (host.to_owned(), client.to_owned());
        let held = self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&app)
            .cloned();
        let Some((jam_id, seen)) = held else {
            return Ok(false);
        };
        let user = host.to_owned();
        let jam = jam_id.clone();
        let now = self.clock.now_ms();
        let saved = self
            .db
            .write(Lane::Foreground, "jam.app_save", move |tx| {
                let Some(row) = hosted(tx, &user, now)?.filter(|row| row.id == jam) else {
                    return Ok(None);
                };
                let songs: Vec<Item> = order(tx, &jam)?
                    .into_iter()
                    .map(|song| Item {
                        item_id: song.item_id,
                        track_id: song.track_id,
                    })
                    .collect();
                let merged = merge(&songs, &seen, &track_ids);
                let playing_at = current
                    .and_then(|index| merged.entries.get(index))
                    .and_then(|entry| match entry {
                        Entry::At(at) => Some(*at),
                        Entry::Gone(_) => None,
                    });
                let playing_of = |ids: &[i64]| {
                    playing_at.map(|at| ids[at]).or(row
                        .playing_item_id
                        .filter(|id| !merged.removed.contains(id)))
                };
                let seen_of = |ids: &[i64]| -> Vec<Item> {
                    merged
                        .entries
                        .iter()
                        .zip(&track_ids)
                        .map(|(entry, track_id)| match entry {
                            Entry::At(at) => Item {
                                item_id: ids[*at],
                                track_id: track_id.clone(),
                            },
                            Entry::Gone(item) => item.clone(),
                        })
                        .collect()
                };
                let kept: Option<Vec<i64>> = merged
                    .order
                    .iter()
                    .map(|slot| match slot {
                        Slot::Kept(id) => Some(*id),
                        Slot::New(_) => None,
                    })
                    .collect();
                let before: Vec<i64> = songs.iter().map(|song| song.item_id).collect();
                if let Some(ids) =
                    kept.filter(|ids| *ids == before && playing_of(ids) == row.playing_item_id)
                {
                    return Ok(Some((None, seen_of(&ids), row.playing_item_id)));
                }
                if merged.order.len() > MAX_SONGS {
                    return Err(JamError::Invalid(format!(
                        "A Jam holds at most {MAX_SONGS} songs"
                    )));
                }
                let added: Vec<String> = merged
                    .order
                    .iter()
                    .filter_map(|slot| match slot {
                        Slot::New(track_id) => Some(track_id.clone()),
                        Slot::Kept(_) => None,
                    })
                    .collect();
                check_tracks(tx, &added)?;
                for item_id in &merged.removed {
                    tx.execute(sql::DELETE_ITEM.text(), params![jam, item_id])?;
                }
                let mut ids = Vec::with_capacity(merged.order.len());
                for (index, slot) in merged.order.iter().enumerate() {
                    let position = (index + 1) as f64;
                    ids.push(match slot {
                        Slot::Kept(item_id) => {
                            tx.execute(sql::MOVE_ITEM.text(), params![jam, item_id, position])?;
                            *item_id
                        }
                        Slot::New(track_id) => insert_item(
                            tx,
                            &jam,
                            track_id,
                            position,
                            &user,
                            JamSongState::Queued,
                            now,
                        )?,
                    });
                }
                let playing = playing_of(&ids);
                tx.execute(sql::SET_PLAYING.text(), params![jam, playing])?;
                let revision = touch(tx, &jam, now)?;
                Ok::<_, JamError>(Some((
                    Some((revision, people(tx, &jam)?)),
                    seen_of(&ids),
                    playing,
                )))
            })
            .await?;
        let Some((told, seen, playing)) = saved else {
            return Ok(false);
        };
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(app, (jam_id.clone(), seen));
        if let Some((revision, people)) = told {
            self.tell(&jam_id, revision, &people, &Done::default());
        }
        if let Some(item_id) = playing {
            // A save says where the song is, not whether it plays.
            let playing = self
                .timeline(&jam_id)
                .filter(|timeline| timeline.item_id == item_id)
                .is_none_or(|timeline| timeline.playing);
            self.move_timeline(JamTimeline {
                jam_id,
                item_id,
                position_ms: position_ms.max(0),
                at_ms: now,
                playing,
            })
            .await?;
        }
        Ok(true)
    }
}
