//! What a Jam's guests do: people with its guest link and code, who have
//! no account. They read the Jam without anyone's account id, suggest songs
//! and take out their own, and their songs waiting for the host's OK go
//! when they do.

use rusqlite::{Transaction, params};

use super::{Done, JamService, check_tracks, jam_row, last_position, people, touch};
use crate::playback::jam::sql::{self, ItemRow, JamRow};
use crate::playback::jam::{
    GuestJam, GuestSong, JamApproval, JamError, JamSongState, MAX_GUEST_SONGS, MAX_SONGS,
};
use droppedneedle_kernel::db::Lane;

impl JamService {
    /// Jam `jam_id` as its guests see it.
    ///
    /// # Errors
    ///
    /// `NotFound` when it is gone.
    pub async fn guest_view(&self, jam_id: &str) -> Result<GuestJam, JamError> {
        let jam = jam_id.to_owned();
        let now = self.clock.now_ms();
        // One snapshot: the songs must agree with the song playing.
        self.db
            .read("jam.guest_view", move |conn| {
                let row = jam_row(conn, &jam, now)?.ok_or(JamError::NotFound)?;
                let songs = conn
                    .prepare_cached(sql::ITEMS.text())?
                    .query_map([&jam], ItemRow::read)?
                    .map(|row| {
                        row.map(|row| GuestSong {
                            item_id: row.item_id,
                            track_id: row.track_id,
                            title: row.title,
                            artist: row.artist_name,
                            state: row.state,
                            guest_id: row.guest_id,
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(GuestJam {
                    name: row.name,
                    approval: row.approval,
                    playing_item_id: row.playing_item_id,
                    songs,
                })
            })
            .await
    }

    /// Guest `guest_id`, who gave the name `guest_name`, adds `track_id` at
    /// the end of Jam `jam_id`. It waits for the host's OK while the host
    /// approves songs, as a member's does. A guest has at most
    /// [`MAX_GUEST_SONGS`] songs not played yet, so no one guest fills it.
    ///
    /// # Errors
    ///
    /// `NotFound` when the Jam is gone, `Invalid` for a song not in the
    /// library or a Jam that holds too many, `NotAllowed` for a guest with
    /// too many songs still to play.
    pub async fn guest_add(
        &self,
        jam_id: &str,
        guest_id: i64,
        guest_name: &str,
        track_id: &str,
    ) -> Result<(), JamError> {
        let (jam, name, track) = (
            jam_id.to_owned(),
            guest_name.to_owned(),
            track_id.to_owned(),
        );
        self.guest_change(jam_id, "jam.guest_add", move |tx, row, now| {
            check_tracks(tx, std::slice::from_ref(&track))?;
            let held: i64 = tx.query_row(sql::ITEM_COUNT.text(), [&jam], |row| row.get(0))?;
            if held as usize >= MAX_SONGS {
                return Err(JamError::Invalid(format!(
                    "A Jam holds at most {MAX_SONGS} songs"
                )));
            }
            let theirs: i64 =
                tx.query_row(sql::GUEST_UNPLAYED.text(), params![jam, guest_id], |row| {
                    row.get(0)
                })?;
            if theirs as usize >= MAX_GUEST_SONGS {
                return Err(JamError::NotAllowed(
                    "A guest has at most 10 songs still to play",
                ));
            }
            let state = match row.approval {
                JamApproval::Direct => JamSongState::Queued,
                JamApproval::HostApproves => JamSongState::Suggested,
            };
            let position = last_position(tx, &jam)?.unwrap_or(0.0) + 1.0;
            tx.execute(
                sql::INSERT_GUEST_ITEM.text(),
                params![jam, track, position, guest_id, name, state, now],
            )?;
            Ok(())
        })
        .await
    }

    /// Guest `guest_id` takes their own song `item_id` out of Jam `jam_id`.
    ///
    /// # Errors
    ///
    /// `NotFound` when the Jam is gone or the song is not theirs.
    pub async fn guest_remove(
        &self,
        jam_id: &str,
        guest_id: i64,
        item_id: i64,
    ) -> Result<(), JamError> {
        let jam = jam_id.to_owned();
        self.guest_change(jam_id, "jam.guest_remove", move |tx, row, _| {
            if tx.execute(
                sql::DELETE_GUEST_ITEM.text(),
                params![jam, item_id, guest_id],
            )? == 0
            {
                return Err(JamError::NotFound);
            }
            if row.playing_item_id == Some(item_id) {
                tx.execute(sql::SET_PLAYING.text(), params![jam, None::<i64>])?;
            }
            Ok(())
        })
        .await
    }

    /// Guests `guest_ids` are gone from Jam `jam_id`: their songs still
    /// waiting for the host's OK go too. Songs the host let in stay. A Jam
    /// that is gone has nothing to take out.
    ///
    /// # Errors
    ///
    /// `Db` when the Jam can't be written.
    pub async fn guests_gone(&self, jam_id: &str, guest_ids: Vec<i64>) -> Result<(), JamError> {
        if guest_ids.is_empty() {
            return Ok(());
        }
        let jam = jam_id.to_owned();
        let done = self
            .guest_change(jam_id, "jam.guests_gone", move |tx, _, _| {
                let mut gone = tx.prepare_cached(sql::DELETE_GUEST_WAITING.text())?;
                for guest_id in guest_ids {
                    gone.execute(params![jam, guest_id])?;
                }
                Ok(())
            })
            .await;
        match done {
            Err(JamError::NotFound) => Ok(()),
            other => other,
        }
    }

    /// One change a guest makes to live Jam `jam_id`, the revision bump in
    /// the same write, then the notices.
    async fn guest_change<F>(&self, jam_id: &str, name: &'static str, op: F) -> Result<(), JamError>
    where
        F: FnOnce(&Transaction, &JamRow, i64) -> Result<(), JamError> + Send + 'static,
    {
        let jam = jam_id.to_owned();
        let now = self.clock.now_ms();
        let (revision, people) = self
            .db
            .write(Lane::Foreground, name, move |tx| {
                let row = jam_row(tx, &jam, now)?.ok_or(JamError::NotFound)?;
                op(tx, &row, now)?;
                let revision = touch(tx, &jam, now)?;
                Ok::<_, JamError>((revision, people(tx, &jam)?))
            })
            .await?;
        self.tell(jam_id, revision, &people, &Done::default());
        Ok(())
    }
}
