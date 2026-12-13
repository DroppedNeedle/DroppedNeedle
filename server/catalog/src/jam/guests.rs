//! Guest access to a Jam: opening and closing the guest door, knocking with
//! a code, letting waiting guests in, reading the guest view, and
//! library-only song search.
//!
//! Guests never become principals and never bypass [`JamService`]: adding
//! and removing songs go through [`JamService::add`] and
//! [`JamService::remove`] with [`Who::Guest`]. `GuestDoor` and `Door` omit
//! `Debug` so the door number cannot be printed or logged, and neither the
//! number nor any cookie hash ever enters `JamChanged` or `GET /api/v3/jam`.

use std::collections::HashSet;

use rusqlite::{OptionalExtension as _, params};
use serde::Serialize;

use droppedneedle_kernel::events::{JamChanged, JamPerson, JamPersonState, PlayQueueTrack};

use super::change::{Change, jam_of, people_of, songs_of};
use super::service::{JamError, JamService, Result, Who};
use super::sql::{self, DoorRow, HostDoorRow, KnockJamRow, SongRow};
use super::{
    MAX_ALL_GUEST_SONGS, MAX_DOOR, MAX_GUEST_MISSES, MAX_GUEST_SEARCH, MAX_GUEST_SONGS, MAX_GUESTS,
};

const GUEST_SONGS_FULL: &str = "You have 5 songs still to play.";
const ALL_GUEST_SONGS_FULL: &str = "Guests already have 100 songs in the Jam";
const WRONG_CODE: &str = "That code didn't work. Check it with the host.";
const GUESTS_FULL: &str = "This Jam has all the guests it takes.";
const DOOR_FULL: &str = "Too many guests are waiting at the door";
const NOT_WAITING: &str = "They aren't waiting at the door";

const GUEST_UP_NEXT: usize = 30;
const MAX_QUERY_BYTES: usize = 1024;
const MIN_QUERY_CHARS: usize = 2;

/// The host's guest-door state. Omits `Debug` so `door` cannot be logged.
#[derive(Clone, PartialEq, Eq)]
pub struct GuestDoor {
    pub jam_id: String,
    pub door: Option<String>,
    pub guests_wait: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoorGuest {
    pub id: i64,
    pub state: JamPersonState,
}

/// One-read gate data for a live Jam with its guest link on. Omits `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Door {
    pub door: String,
    pub misses: i64,
    pub revision: i64,
    pub host_role: String,
    pub host_name: String,
    pub guest: Option<DoorGuest>,
}

/// Outcome of a guest knock that succeeded with the right code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Knocked {
    pub person_id: i64,
    pub state: JamPersonState,
}

/// One song as a guest's page shows it (never names who asked, only `mine`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GuestSong {
    pub id: i64,
    pub title: String,
    pub artist: String,
    pub mine: bool,
}

/// The Jam as a joined guest sees it: no accounts, other guests, host device,
/// artwork, or audio paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GuestView {
    pub revision: i64,
    pub jam_name: String,
    pub name: String,
    pub is_playing: bool,
    pub playing: Option<GuestSong>,
    pub up_next: Vec<GuestSong>,
    pub up_next_total: usize,
    pub waiting: Vec<GuestSong>,
    pub used: usize,
    pub limit: usize,
}

/// One library song hit for guest search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GuestTrackHit {
    pub id: String,
    pub title: String,
    pub artist: String,
}

fn guests_in(people: &[JamPerson], state: JamPersonState) -> usize {
    people
        .iter()
        .filter(|p| p.user_id.is_none() && p.state == state)
        .count()
}

/// Enforce the 5-per-guest and 100-for-all-guests caps on songs still to
/// come or waiting (called by [`JamService::add`] when `jam.row.guest`).
pub(super) fn check_guest_song_caps(
    rows: &[SongRow],
    playing_song_id: i64,
    people: &[JamPerson],
    me: i64,
    adding: usize,
) -> Result<()> {
    let guests: HashSet<i64> = people
        .iter()
        .filter(|person| person.user_id.is_none())
        .map(|person| person.id)
        .collect();
    let after = rows
        .iter()
        .position(|song| !song.waits && song.id == playing_song_id)
        .map_or(rows.len(), |at| at + 1);
    let (mut mine, mut all) = (0usize, 0usize);
    for song in rows.iter().filter(|song| song.waits).chain(&rows[after..]) {
        if let Some(by) = song.added_by {
            mine += usize::from(by == me);
            all += usize::from(guests.contains(&by));
        }
    }
    if mine + adding > MAX_GUEST_SONGS {
        return Err(JamError::Conflict(GUEST_SONGS_FULL));
    }
    if all + adding > MAX_ALL_GUEST_SONGS {
        return Err(JamError::Conflict(ALL_GUEST_SONGS_FULL));
    }
    Ok(())
}

impl JamService {
    /// Read the host's current guest-door state. Host only.
    pub async fn guest_door(&self, host: &str) -> Result<GuestDoor> {
        let (host_id, now) = (host.to_owned(), self.clock().now_ms());
        self.db()
            .read("jam.guest_door", move |conn| {
                let row = conn
                    .prepare_cached(sql::HOST_DOOR.text())?
                    .query_row(params![host_id, now], HostDoorRow::read)
                    .optional()?
                    .ok_or(JamError::NotFound)?;
                if !row.is_host {
                    return Err(JamError::NotAllowed("Only the host can do that"));
                }
                Ok(GuestDoor {
                    jam_id: row.jam_id,
                    door: row.door,
                    guests_wait: row.misses >= MAX_GUEST_MISSES,
                })
            })
            .await
    }

    /// Pick a new random guest door number (Make link or New code), reset
    /// misses to 0, and clear anyone waiting at the door in the same write.
    pub async fn open_guest_door(&self, host: &str) -> Result<GuestDoor> {
        let (jams, who, door) = (
            self.clone(),
            Who::Account(host.to_owned()),
            self.ids().new_id(),
        );
        let saved_door = door.clone();
        let jam_id = self
            .write("jam.open_guest_door", move |conn, now| {
                let mut jam = Change::of(conn, &who, now)?;
                jam.host_only()?;
                let jam_id = jam.row.id.clone();
                jam.rotate_door(Some(&door))?;
                if jam.people_moved {
                    jam.save(&jams)?;
                }
                Ok(jam_id)
            })
            .await?;
        Ok(GuestDoor {
            jam_id,
            door: Some(saved_door),
            guests_wait: false,
        })
    }

    /// Turn the guest link off: clear the door number and remove all guests
    /// (joined and waiting) along with their waiting songs in one write.
    pub async fn close_guest_door(&self, host: &str) -> Result<JamChanged> {
        self.change(
            Who::Account(host.to_owned()),
            "jam.close_guest_door",
            move |jam| {
                jam.host_only()?;
                jam.rotate_door(None)
            },
        )
        .await
    }

    /// Single-query gate read for a public guest request.
    pub async fn at_door(&self, jam_id: &str, token_hash: Option<&str>) -> Result<Option<Door>> {
        let (id, token, now) = (
            jam_id.to_owned(),
            token_hash.map(str::to_owned),
            self.clock().now_ms(),
        );
        self.db()
            .read("jam.at_door", move |conn| {
                let row = conn
                    .prepare_cached(sql::DOOR.text())?
                    .query_row(params![id, now, token], DoorRow::read)
                    .optional()?;
                Ok(row.map(|row| Door {
                    door: row.door,
                    misses: row.misses,
                    revision: row.revision,
                    host_role: row.host_role,
                    host_name: row.host_name,
                    guest: row
                        .guest_id
                        .zip(row.guest_state)
                        .map(|(id, state)| DoorGuest { id, state }),
                }))
            })
            .await
    }

    /// One guest join attempt in one write. Checks `seen_door` still matches
    /// (stale door = wrong code, not counted), caps wrong tries at 100, joins
    /// up to 50 while below 100 or queues up to 10 at the door from 100 on,
    /// and never extends `expires_at`.
    pub async fn knock(
        &self,
        jam_id: &str,
        seen_door: &str,
        code_ok: bool,
        name: &str,
        token_hash: &str,
    ) -> Result<Knocked> {
        let (jams, id, seen, name, token) = (
            self.clone(),
            jam_id.to_owned(),
            seen_door.to_owned(),
            name.to_owned(),
            token_hash.to_owned(),
        );
        self.write("jam.knock", move |conn, now| {
            let row = conn
                .prepare_cached(sql::KNOCK_JAM.text())?
                .query_row(params![id, now], KnockJamRow::read)
                .optional()?
                .ok_or(JamError::NotFound)?;
            if row.door != seen {
                return Ok(None);
            }
            if !code_ok {
                if row.misses < MAX_GUEST_MISSES {
                    conn.prepare_cached(sql::MISS_GUEST.text())?
                        .execute(params![id, MAX_GUEST_MISSES])?;
                }
                // Return Ok(None) so the write commits the incremented miss count.
                return Ok(None);
            }
            let mut jam = Change::of(conn, &Who::Account(row.host_user_id), now)?;
            jam.row.guest = true;
            let people = people_of(conn, &jam.row)?;
            let state = if row.misses < MAX_GUEST_MISSES {
                if guests_in(&people, JamPersonState::Joined) >= MAX_GUESTS {
                    return Err(JamError::Conflict(GUESTS_FULL));
                }
                JamPersonState::Joined
            } else {
                if guests_in(&people, JamPersonState::Waiting) >= MAX_DOOR {
                    return Err(JamError::Conflict(DOOR_FULL));
                }
                JamPersonState::Waiting
            };
            conn.prepare_cached(sql::ADD_GUEST.text())?
                .execute(params![jam.row.id, state, name, token])?;
            let person_id = conn.last_insert_rowid();
            jam.people_moved = true;
            jam.save(&jams)?;
            Ok(Some(Knocked { person_id, state }))
        })
        .await?
        .ok_or(JamError::Conflict(WRONG_CODE))
    }

    /// Let a guest waiting at the door into the Jam. Host only; 409 if not
    /// waiting at the door or 50 guests are already in.
    pub async fn let_in(&self, host: &str, person: i64) -> Result<JamChanged> {
        self.change(Who::Account(host.to_owned()), "jam.let_in", move |jam| {
            jam.host_only()?;
            let people = people_of(jam.conn, &jam.row)?;
            let waiting = people.iter().any(|p| {
                p.id == person && p.user_id.is_none() && p.state == JamPersonState::Waiting
            });
            if !waiting {
                return Err(JamError::Conflict(NOT_WAITING));
            }
            if guests_in(&people, JamPersonState::Joined) >= MAX_GUESTS {
                return Err(JamError::Conflict(GUESTS_FULL));
            }
            jam.conn
                .prepare_cached(sql::JOIN.text())?
                .execute([person])?;
            jam.people_moved = true;
            Ok(())
        })
        .await
    }

    /// Guest view for a joined guest; reuses [`songs_of`] and [`Self::tracks`].
    pub async fn guest_view(&self, person_id: i64) -> Result<GuestView> {
        let now = self.clock().now_ms();
        // One snapshot: the songs and playing line must match the Jam's revision.
        let (jam, songs) = self
            .db()
            .read("jam.guest_view", move |conn| {
                let jam = jam_of(conn, &Who::Guest(person_id), now)?.ok_or(JamError::NotFound)?;
                let songs = songs_of(conn, &jam)?;
                Ok::<_, JamError>((jam, songs))
            })
            .await?;

        let (waiting_rows, queue_rows): (Vec<_>, Vec<_>) =
            songs.into_iter().partition(|song| song.waits);
        let line_at = queue_rows
            .iter()
            .position(|song| song.id == jam.playing.song_id);
        let playing_row = line_at.map(|at| &queue_rows[at]);
        let after = line_at.map_or(&queue_rows[..0], |at| &queue_rows[at + 1..]);
        let mine = |song: &&SongRow| song.added_by == Some(person_id);
        let my_waiting: Vec<_> = waiting_rows.iter().filter(mine).collect();
        let used = my_waiting.len() + after.iter().filter(mine).count();
        let up_next_rows: Vec<_> = after
            .iter()
            .enumerate()
            .filter(|(idx, song)| *idx < GUEST_UP_NEXT || song.added_by == Some(person_id))
            .map(|(_, song)| song)
            .collect();

        let wanted_ids: Vec<String> = playing_row
            .into_iter()
            .chain(up_next_rows.iter().copied())
            .chain(my_waiting.iter().copied())
            .map(|row| row.track_id.clone())
            .collect();
        let mut resolved = self.tracks(&wanted_ids).await?.into_iter();
        let to_song = |row: &SongRow, track: Option<PlayQueueTrack>| {
            let track = track?;
            Some(GuestSong {
                id: row.id,
                title: track.title,
                artist: track.artist_name,
                mine: row.added_by == Some(person_id),
            })
        };

        Ok(GuestView {
            revision: jam.revision,
            jam_name: jam.name,
            name: jam.guest_name.unwrap_or_default(),
            is_playing: jam.playing.is_playing,
            playing: playing_row.and_then(|row| to_song(row, resolved.next().flatten())),
            up_next: up_next_rows
                .into_iter()
                .filter_map(|row| to_song(row, resolved.next().flatten()))
                .collect(),
            up_next_total: after.len(),
            waiting: my_waiting
                .into_iter()
                .filter_map(|row| to_song(row, resolved.next().flatten()))
                .collect(),
            used,
            limit: MAX_GUEST_SONGS,
        })
    }

    /// Library-only song search for guests (never dials any outside service).
    pub async fn find(&self, query: &str) -> Result<Vec<GuestTrackHit>> {
        if query.len() > MAX_QUERY_BYTES {
            return Ok(Vec::new());
        }
        let folded = droppedneedle_kernel::db::fold_text(query);
        if folded.chars().count() < MIN_QUERY_CHARS {
            return Ok(Vec::new());
        }
        let hits =
            crate::search::service::song_hits(self.db(), &folded, MAX_GUEST_SEARCH as u32, 0)
                .await?;
        Ok(hits
            .into_iter()
            .filter_map(|hit| {
                Some(GuestTrackHit {
                    id: hit.id?,
                    title: hit.title,
                    artist: hit.artist.unwrap_or_default(),
                })
            })
            .collect())
    }
}
