//! One change of a live Jam, inside the write that makes it.
//!
//! A call changes the row and the list in memory. [`Change::save`] then
//! makes the stored rows what was left, tells from that same comparison
//! which songs moved, and sends it. So no call says by itself what moved in
//! the list, and a message cannot leave it out.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::Value;

use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::events::{
    JamChanged, JamNotice, JamNoticeKind, JamPerson, JamPersonState, JamPlaying, JamSong,
    PlayQueueTrack, UserNotice, new_event_id,
};

use super::rules::{List, Song};
use super::service::{CROWD, GONE, JamError, JamService, Result, Who};
use super::sql::{self, JamRow, PersonRow, SongRow};
use super::{IDLE_MS, MAX_PEOPLE, MAX_SENT, OBEY_MS};

/// A live Jam as a change leaves it, and what there is to tell besides.
pub(super) struct Change<'a> {
    pub(super) conn: &'a Connection,
    pub(super) now: i64,
    pub row: JamRow,
    /// Its songs, once something has asked for them.
    songs: Option<Songs>,
    /// The songs added.
    added: Vec<JamSong>,
    /// Whether the people go along: anyone came, went or changed state, or
    /// another song plays.
    pub people_moved: bool,
    /// Who hears more than the change itself.
    notices: Vec<(String, JamNoticeKind)>,
}

impl<'a> Change<'a> {
    /// The live Jam `who` is in, not changed yet.
    pub(super) fn of(conn: &'a Connection, who: &Who, now: i64) -> Result<Self> {
        Ok(Self {
            conn,
            now,
            row: jam_of(conn, who, now)?.ok_or(JamError::NotFound)?,
            songs: None,
            added: Vec::new(),
            people_moved: false,
            notices: Vec::new(),
        })
    }

    /// Whether the caller hosts it.
    pub(super) fn is_host(&self) -> bool {
        self.row.me == self.row.host
    }

    /// The one right there is, besides a person's to their own songs.
    pub(super) fn host_only(&self) -> Result<()> {
        if self.is_host() {
            Ok(())
        } else {
            Err(JamError::NotAllowed("Only the host can do that"))
        }
    }

    /// Skipping, seeking and moving songs: the host's, and everyone's with an
    /// account once the host lets them.
    pub(super) fn steers(&self) -> Result<()> {
        if self.is_host() || (self.row.members_steer && !self.row.guest) {
            Ok(())
        } else {
            Err(JamError::NotAllowed("Only the host can do that"))
        }
    }

    /// The songs, read when first asked for.
    pub(super) fn songs(&mut self) -> Result<&mut Songs> {
        let songs = match self.songs.take() {
            Some(songs) => songs,
            None => Songs::of(songs_of(self.conn, &self.row)?, &self.row),
        };
        Ok(self.songs.insert(songs))
    }

    /// Store new songs of the caller's. The caller puts them in the list.
    pub(super) fn insert(&mut self, tracks: Vec<PlayQueueTrack>) -> Result<Vec<Song>> {
        // Read first, or the new ones would count as there before.
        self.songs()?;
        let (jam, me, asked) = (&self.row.id, self.row.me, !self.is_host());
        let mut insert = self.conn.prepare_cached(sql::ADD_SONG.text())?;
        let mut songs = Vec::with_capacity(tracks.len());
        for track in tracks {
            insert.execute(params![jam, track.id, me])?;
            let id = self.conn.last_insert_rowid();
            songs.push(Song {
                id,
                asked,
                played: false,
            });
            self.added.push(JamSong {
                id,
                added_by: Some(me),
                track,
            });
        }
        Ok(songs)
    }

    /// Ask accounts to the Jam, passing over those in it or asked already.
    pub(super) fn invite(&mut self, user_ids: Vec<String>) -> Result<()> {
        let people = people_of(self.conn, &self.row)?;
        let mut seen: HashSet<String> = people.iter().filter_map(|p| p.user_id.clone()).collect();
        let accounts = seen.len();
        let mut new = user_ids;
        new.retain(|id| seen.insert(id.clone()));
        if accounts + new.len() > MAX_PEOPLE {
            return Err(JamError::Conflict(CROWD));
        }
        if listed(self.conn, &new)? != new.len() {
            return Err(JamError::Invalid(
                "You can only invite people who chose a display name",
            ));
        }
        for user_id in new {
            add_person(self.conn, &self.row.id, &user_id, JamPersonState::Invited)?;
            self.people_moved = true;
            self.notices.push((user_id, JamNoticeKind::Invited));
        }
        Ok(())
    }

    /// Take out every person matching `take`, and the waiting songs of those
    /// who were in the Jam. Songs that already have a place stay.
    pub(super) fn take_out_matching(
        &mut self,
        mut take: impl FnMut(&JamPerson) -> bool,
    ) -> Result<Vec<JamPerson>> {
        let gone: Vec<JamPerson> = people_of(self.conn, &self.row)?
            .into_iter()
            .filter(|person| take(person))
            .collect();
        if gone.is_empty() {
            return Ok(gone);
        }
        let joined: HashSet<i64> = gone
            .iter()
            .filter(|person| person.state == JamPersonState::Joined)
            .map(|person| person.id)
            .collect();
        if !joined.is_empty() {
            let songs = self.songs()?;
            let theirs: Vec<i64> = songs
                .rows
                .iter()
                .filter(|song| song.waits && song.added_by.is_some_and(|by| joined.contains(&by)))
                .map(|song| song.id)
                .collect();
            songs.list.take(&theirs);
        }
        let mut drop_person = self.conn.prepare_cached(sql::DROP_PERSON.text())?;
        for person in &gone {
            if let Some(user_id) = &person.user_id {
                self.notices.push((user_id.clone(), JamNoticeKind::Out));
            }
            drop_person.execute([person.id])?;
        }
        self.people_moved = true;
        Ok(gone)
    }

    /// Person `id` is out, and their waiting songs with them. Those that
    /// have a place stay. Answers the person removed.
    pub(super) fn take_out(&mut self, id: i64) -> Result<JamPerson> {
        self.take_out_matching(|person| person.id == id)?
            .pop()
            .ok_or(JamError::Conflict("They aren't in the Jam any more"))
    }

    /// Set a new guest door number (clearing anyone waiting at the door) or
    /// clear the number (`None`, taking out all guests and their waiting
    /// songs). Always resets the wrong-code counter to 0.
    pub(super) fn rotate_door(&mut self, door: Option<&str>) -> Result<()> {
        self.conn
            .prepare_cached(sql::SET_DOOR.text())?
            .execute(params![self.row.id, door])?;
        if door.is_some() {
            self.take_out_matching(|person| {
                person.user_id.is_none() && person.state == JamPersonState::Waiting
            })?;
        } else {
            self.take_out_matching(|person| person.user_id.is_none())?;
        }
        Ok(())
    }

    /// Apply a host word to the line: a new song must have a place, is marked
    /// played (pulling passed requests right after it), and sends people along.
    pub(super) fn word(
        &mut self,
        mut playing: JamPlaying,
        answered_at_ms: Option<i64>,
    ) -> Result<()> {
        let same_song = self.row.playing.song_id == playing.song_id;
        // The same song, paused or at another spot, moves nothing.
        if !same_song {
            let list = &mut self.songs()?.list;
            if list.place_of(playing.song_id).is_none() {
                return Err(JamError::Conflict(GONE));
            }
            list.name(playing.song_id);
            // A name saved meanwhile goes out with each new song: nothing
            // tells a Jam of one.
            self.people_moved = true;
        }
        let same_player = self.row.playing.player == playing.player;
        playing.asked = self.row.playing.asked.take().filter(|asked| {
            same_song
                && same_player
                && playing.is_playing
                && answered_at_ms != Some(asked.at_ms)
                && self.now - asked.at_ms < OBEY_MS
        });
        self.row.playing = playing;
        Ok(())
    }

    /// Store the Jam as the change left it, as its next revision, and tell
    /// everyone in it what moved. Answers what they are told.
    pub(super) fn save(mut self, jams: &JamService) -> Result<JamChanged> {
        let lists = match &self.songs {
            Some(songs) => songs.store(self.conn)?,
            None => None,
        };
        let row = &mut self.row;
        if !row.guest {
            row.expires_at = Millis(self.now + IDLE_MS);
        }
        row.revision = self.conn.prepare_cached(sql::SAVE.text())?.query_row(
            params![
                row.id,
                row.name,
                row.songs_wait,
                row.members_steer,
                row.playing,
                row.expires_at
            ],
            |saved| saved.get(0),
        )?;
        let people = people_of(self.conn, &self.row)?;
        for (user_id, kind) in &self.notices {
            jams.tell(user_id, notice(&self.row, &people, *kind));
        }
        let joined = joined(&people);
        let (queue, waiting) = lists.map(|lists| (lists.queue, lists.waiting)).unzip();
        if self.added.len() > MAX_SENT {
            self.added.clear();
        }
        let changed = JamChanged {
            people: self.people_moved.then_some(people),
            queue,
            waiting,
            songs: self.added,
            ..message(self.row, self.now)
        };
        for user_id in joined {
            jams.tell(&user_id, UserNotice::JamChanged(Box::new(changed.clone())));
        }
        Ok(changed)
    }

    /// The Jam ends, and everyone in it or asked to it hears so.
    pub(super) fn end(self, jams: &JamService) -> Result<()> {
        let people = people_of(self.conn, &self.row)?;
        self.conn.execute(sql::END.text(), [&self.row.id])?;
        for user_id in people.iter().filter_map(|person| person.user_id.as_deref()) {
            jams.tell(user_id, notice(&self.row, &people, JamNoticeKind::Ended));
        }
        Ok(())
    }
}

/// A Jam's songs: the rows as the write found them, and the list as the
/// change leaves it.
pub(super) struct Songs {
    pub rows: Vec<SongRow>,
    pub list: List,
}

impl Songs {
    fn of(rows: Vec<SongRow>, jam: &JamRow) -> Self {
        let mut list = List {
            songs: Vec::with_capacity(rows.len()),
            waiting: Vec::new(),
            line: jam.playing.song_id,
        };
        for row in &rows {
            let held = if row.waits {
                &mut list.waiting
            } else {
                &mut list.songs
            };
            held.push(Song {
                id: row.id,
                // Nobody's number is on a song whose person is out, and they
                // asked for it.
                asked: row.added_by != Some(jam.host),
                played: row.played,
            });
        }
        Self { rows, list }
    }

    /// Make the rows what the list is: the songs it no longer holds go, the
    /// ones a word has named are marked, and the order is written. Answers
    /// the lists when one of them is not what it was.
    fn store(&self, conn: &Connection) -> Result<Option<Lists>> {
        let heard = self.rows.iter().filter(|song| song.played);
        let heard: HashSet<i64> = heard.map(|song| song.id).collect();
        for song in self.list.songs.iter().filter(|song| song.played) {
            if !heard.contains(&song.id) {
                conn.prepare_cached(sql::MARK_PLAYED.text())?
                    .execute([song.id])?;
            }
        }
        let before = Lists::stored(&self.rows);
        let after = Lists {
            queue: self.list.songs.iter().map(|song| song.id).collect(),
            waiting: self.list.waiting.iter().map(|song| song.id).collect(),
        };
        if after == before {
            return Ok(None);
        }
        let held: HashSet<i64> = self.list.ids().collect();
        let gone = self.rows.iter().map(|song| song.id);
        let gone: Vec<i64> = gone.filter(|id| !held.contains(id)).collect();
        if !gone.is_empty() {
            conn.prepare_cached(sql::DROP_SONGS.text())?
                .execute([Value::from(gone).to_string()])?;
        }
        if after.queue != before.queue {
            conn.prepare_cached(sql::SET_ORDER.text())?
                .execute([Value::from(after.queue.clone()).to_string()])?;
        }
        Ok(Some(after))
    }
}

/// The ids of a Jam's songs in play order, and of those waiting.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Lists {
    pub queue: Vec<i64>,
    pub waiting: Vec<i64>,
}

impl Lists {
    /// The lists as `rows` say, which come in order.
    pub(super) fn stored(rows: &[SongRow]) -> Self {
        let (waiting, queue): (Vec<_>, Vec<_>) = rows.iter().partition(|song| song.waits);
        Self {
            queue: queue.into_iter().map(|song| song.id).collect(),
            waiting: waiting.into_iter().map(|song| song.id).collect(),
        }
    }
}

/// A Jam's message when nothing has moved.
pub(super) fn message(jam: JamRow, now_ms: i64) -> JamChanged {
    JamChanged {
        id: jam.id,
        revision: jam.revision,
        now_ms,
        expires_at: jam.expires_at.0,
        name: jam.name,
        songs_wait: jam.songs_wait,
        members_steer: jam.members_steer,
        playing: jam.playing,
        people: None,
        queue: None,
        waiting: None,
        songs: Vec::new(),
    }
}

fn notice(jam: &JamRow, people: &[JamPerson], kind: JamNoticeKind) -> UserNotice {
    UserNotice::JamNotice(JamNotice {
        event_id: new_event_id(),
        kind,
        jam_id: jam.id.clone(),
        name: jam.name.clone(),
        host_name: host_name(people).to_owned(),
    })
}

fn host_name(people: &[JamPerson]) -> &str {
    let host = people.iter().find(|person| person.host);
    host.map_or("", |host| &host.name)
}

/// The accounts in the Jam. Those only asked to it hear none of it.
fn joined(people: &[JamPerson]) -> Vec<String> {
    let joined = |person: &&JamPerson| person.state == JamPersonState::Joined;
    let people = people.iter().filter(joined);
    people.filter_map(|person| person.user_id.clone()).collect()
}

/// The live Jam `who` is in.
pub(super) fn jam_of(conn: &Connection, who: &Who, now: i64) -> Result<Option<JamRow>> {
    match who {
        Who::Account(user_id) => Ok(conn
            .prepare_cached(sql::MINE.text())?
            .query_row(params![user_id, now], JamRow::read)
            .optional()?),
        Who::Guest(person_id) => Ok(conn
            .prepare_cached(sql::MINE_GUEST.text())?
            .query_row(params![person_id, now], JamRow::read)
            .optional()?),
    }
}

/// Everyone in the Jam, asked to it, or waiting at its door.
pub(super) fn people_of(conn: &Connection, jam: &JamRow) -> Result<Vec<JamPerson>> {
    let mut people = conn.prepare_cached(sql::PEOPLE.text())?;
    let people = people.query_map([&jam.id], |row| {
        let person = PersonRow::read(row)?;
        Ok(JamPerson {
            id: person.id,
            user_id: person.user_id,
            name: person.name,
            state: person.state,
            host: person.id == jam.host,
        })
    })?;
    Ok(people.collect::<rusqlite::Result<_>>()?)
}

/// The Jam's songs, those waiting first and then in play order.
pub(super) fn songs_of(conn: &Connection, jam: &JamRow) -> Result<Vec<SongRow>> {
    let mut songs = conn.prepare_cached(sql::SONGS.text())?;
    let songs = songs.query_map([&jam.id], SongRow::read)?;
    Ok(songs.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn add_person(
    conn: &Connection,
    jam_id: &str,
    user_id: &str,
    state: JamPersonState,
) -> Result<()> {
    conn.prepare_cached(sql::ADD_PERSON.text())?
        .execute(params![jam_id, user_id, state])?;
    Ok(())
}

/// How many of the accounts `user_ids` the user directory lists.
fn listed(conn: &Connection, user_ids: &[String]) -> Result<usize> {
    let listed: i64 = conn
        .prepare_cached(sql::LISTED.text())?
        .query_row([Value::from(user_ids.to_vec()).to_string()], |row| {
            row.get(0)
        })?;
    Ok(usize::try_from(listed).unwrap_or(0))
}
