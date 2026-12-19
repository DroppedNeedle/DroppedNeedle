//! The Jam service: what each call may do and does. Every way into a Jam
//! comes through here, which holds every right, and every change ends in
//! [`Change::save`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension as _, params};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::events::{
    EventHub, JamAsk, JamChanged, JamPersonState, JamPlaying, JamSong, JamSteerAction,
    PlayQueueTrack, UserNotice,
};
use droppedneedle_kernel::ids::IdGenerator;
use droppedneedle_kernel::platform::Platform;

use super::app::{HostApps, is_app_player, player_id};
use super::change::{Change, Lists, add_person, jam_of, message, people_of, songs_of};
use super::guests::check_guest_song_caps;
use super::rules::Spot;
use super::sql::{self, InviteRow, InvitedRow, PlaylistRow};
use super::{
    IDLE_MS, JamInvite, JamPlaylist, JamWord, LOCK_MS, MAX_HELD, MAX_PEOPLE, MAX_SONGS, MyJam,
};
use crate::local::store::LocalCatalog;
use crate::local::stores::StoreError;
use crate::local::view::LibraryView;
use crate::local::view::playable::refuses_tracks;

/// Who is acting on a Jam: a signed-in account or a joined guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Who {
    /// A signed-in user, by `auth_users.id`.
    Account(String),
    /// A joined guest, by `catalog_jam_people.id`.
    Guest(i64),
}

/// Longest Jam name, in characters.
const MAX_NAME: usize = 80;
/// Longest id a page makes up for itself.
const MAX_PLAYER: usize = 64;
/// How far from the server's time a page's own is still believed. Past it
/// the page's clock is wrong, and what it says would put everybody who plays
/// along that far off.
const MAX_OFF_MS: i64 = 10_000;
/// Longest crossfade the web player has, seconds.
const MAX_FADE_S: i64 = 12;
/// The furthest spot in a song, a week in milliseconds, as a saved play
/// queue's is.
pub(super) const MAX_POSITION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub(super) const CROWD: &str = "A Jam takes 20 people";
const FULL: &str = "The Jam is full (500 songs)";
pub(super) const GONE: &str = "That song isn't there any more";
const IN_ONE: &str = "Leave your Jam first";
const PLAYING: &str = "That song is playing now";
/// A restricted person added a song the playback rule does not let them play.
const UNPLAYABLE: &str = "Only songs you can play can go in a Jam";

/// Why a Jam call did not go through.
#[derive(Debug, thiserror::Error)]
pub enum JamError {
    /// The caller is in no Jam, or not invited to this one. A Jam that is
    /// over reads the same.
    #[error("no such Jam")]
    NotFound,
    /// Only the host may do this, or the song is someone else's.
    #[error("{0}")]
    NotAllowed(&'static str),
    /// Another page of the host's plays the Jam.
    #[error("another page plays the Jam")]
    PlaysElsewhere,
    /// The Jam, or the caller, is in no state for it.
    #[error("{0}")]
    Conflict(&'static str),
    /// The request itself is wrong.
    #[error("{0}")]
    Invalid(&'static str),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
    /// The library could not be read.
    #[error(transparent)]
    Library(#[from] StoreError),
}

impl From<rusqlite::Error> for JamError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.into())
    }
}

pub(super) type Result<T> = std::result::Result<T, JamError>;

impl JamWord {
    /// The line this word makes about `song_id`, heard at `now`.
    fn about(self, song_id: i64, now: i64) -> Result<JamPlaying> {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
        if !(1..=MAX_PLAYER).contains(&self.player.len()) || !self.player.bytes().all(plain) {
            return Err(JamError::Invalid(
                "A player's id is 1 to 64 letters, digits, dashes or underscores",
            ));
        }
        if !(0..=MAX_POSITION_MS).contains(&self.position_ms) {
            return Err(JamError::Invalid("A spot in a song is 0 to a week in"));
        }
        let fade = self.fade.as_ref();
        if fade.is_some_and(|fade| !(0..=MAX_FADE_S).contains(&fade.seconds)) {
            return Err(JamError::Invalid("A crossfade is 0 to 12 seconds"));
        }
        let near = (now - MAX_OFF_MS)..=(now + MAX_OFF_MS);
        Ok(JamPlaying {
            player: self.player,
            song_id,
            position_ms: self.position_ms,
            at_ms: self
                .at_ms
                .filter(|at_ms| near.contains(at_ms))
                .unwrap_or(now),
            is_playing: self.is_playing,
            fade: self.fade,
            asked: None,
        })
    }
}

/// Jams over one database.
#[derive(Clone)]
pub struct JamService {
    db: Db,
    events: EventHub,
    catalog: LocalCatalog,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    apps: Arc<Mutex<HashMap<String, HostApps>>>,
}

impl JamService {
    /// Jams in the platform's database, told through its events, with songs
    /// from `catalog`.
    pub fn new(platform: &Platform, catalog: LocalCatalog) -> Self {
        Self {
            db: platform.db.clone(),
            events: platform.events.clone(),
            catalog,
            clock: Arc::clone(&platform.clock),
            ids: Arc::clone(&platform.ids),
            apps: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The Jam `user_id` is in, whole, and the ones that invite them.
    pub async fn mine(&self, user_id: &str) -> Result<MyJam> {
        let (user, now) = (user_id.to_owned(), self.clock.now_ms());
        // One snapshot for all four statements: the people and the songs
        // must be those of the revision.
        let (found, invites) = self
            .db
            .read("jam.mine", move |conn| {
                let mut invites = conn.prepare_cached(sql::INVITES.text())?;
                let invites = invites.query_map(params![user, now], |row| {
                    let invite = InviteRow::read(row)?;
                    Ok(JamInvite {
                        jam_id: invite.jam_id,
                        name: invite.name,
                        host_name: invite.host_name,
                    })
                })?;
                let invites = invites.collect::<rusqlite::Result<_>>()?;
                let found = match jam_of(conn, &Who::Account(user), now)? {
                    Some(jam) => Some((people_of(conn, &jam)?, songs_of(conn, &jam)?, jam)),
                    None => None,
                };
                Ok::<_, JamError>((found, invites))
            })
            .await?;
        let Some((people, songs, jam)) = found else {
            return Ok(MyJam { jam: None, invites });
        };
        let ids: Vec<String> = songs.iter().map(|song| song.track_id.clone()).collect();
        let tracks = self.tracks(&ids).await?;
        let lists = Lists::stored(&songs);
        let songs = songs.into_iter().zip(tracks).filter_map(|(song, track)| {
            Some(JamSong {
                id: song.id,
                added_by: song.added_by,
                track: track?,
            })
        });
        let jam = JamChanged {
            people: Some(people),
            queue: Some(lists.queue),
            waiting: Some(lists.waiting),
            songs: songs.collect(),
            ..message(jam, self.clock.now_ms())
        };
        Ok(MyJam {
            jam: Some(jam),
            invites,
        })
    }

    /// The Jam `user_id` is in, as their music apps list it. Apps ask over
    /// and over, so its songs are counted, not read, and someone in no Jam
    /// costs one look at an index.
    pub async fn as_playlist(&self, user_id: &str) -> Result<Option<JamPlaylist>> {
        let (user, now) = (user_id.to_owned(), self.clock.now_ms());
        self.db
            .read("jam.as_playlist", move |conn| {
                // One snapshot: the song that plays is where the list starts.
                let Some(jam) = jam_of(conn, &Who::Account(user), now)? else {
                    return Ok(None);
                };
                let list = conn
                    .prepare_cached(sql::AS_PLAYLIST.text())?
                    .query_row(params![jam.id, jam.playing.song_id], PlaylistRow::read)?;
                Ok(Some(JamPlaylist {
                    id: jam.id,
                    name: jam.name,
                    host_name: (jam.me != jam.host).then_some(list.host_name),
                    created_at: list.created_at.0,
                    changed_at: jam.expires_at.0 - IDLE_MS,
                    songs: list.songs,
                    seconds: list.seconds,
                }))
            })
            .await
    }

    /// The tracks of the songs [`Self::as_playlist`] counts, in order.
    /// When the host reads the playlist from `app`, that app is marked open
    /// so its playback reports can run the Jam.
    pub async fn to_come(&self, user_id: &str, app: &str) -> Result<Vec<String>> {
        let (user, now) = (user_id.to_owned(), self.clock.now_ms());
        let (jam_id, is_host, tracks) = self
            .db
            .read("jam.to_come", move |conn| {
                // One snapshot, as above.
                let jam = jam_of(conn, &Who::Account(user), now)?.ok_or(JamError::NotFound)?;
                let mut tracks = conn.prepare_cached(sql::TO_COME_TRACKS.text())?;
                let tracks =
                    tracks.query_map(params![jam.id, jam.playing.song_id], |row| row.get(0))?;
                Ok::<_, JamError>((
                    jam.id,
                    jam.me == jam.host,
                    tracks.collect::<rusqlite::Result<_>>()?,
                ))
            })
            .await?;
        if is_host {
            self.open_app(user_id, &jam_id, &player_id(app));
        }
        Ok(tracks)
    }

    /// Start a Jam with `track_ids`, the first of which plays as `word`
    /// says, and ask `people` to it. Songs the library cannot play stay out.
    pub async fn start(
        &self,
        host: &str,
        track_ids: &[String],
        word: JamWord,
        people: Vec<String>,
    ) -> Result<JamChanged> {
        few_people(&people)?;
        // The song gets its number in the write.
        let mut playing = word.about(0, self.clock.now_ms())?;
        let tracks = self.asked(track_ids).await?;
        if !matches!(tracks.first(), Some(Some(_))) {
            return Err(JamError::Invalid("Play a song from your library first"));
        }
        let tracks: Vec<_> = tracks.into_iter().flatten().collect();
        let (jams, user) = (self.clone(), host.to_owned());
        self.write("jam.start", move |conn, now| {
            conn.execute(sql::DROP_EXPIRED.text(), [now])?;
            let who = Who::Account(user.clone());
            if jam_of(conn, &who, now)?.is_some() {
                return Err(JamError::Conflict(IN_ONE));
            }
            if refuses_tracks(
                conn,
                &user,
                tracks.iter().map(|track| track.id.as_str()),
                now,
            )? {
                return Err(JamError::Invalid(UNPLAYABLE));
            }
            let chosen: Option<String> = conn
                .query_row(sql::CHOSEN_NAME.text(), [&user], |row| row.get(0))
                .optional()?;
            let name = chosen.map_or("Jam".to_owned(), |name| format!("{name}'s Jam"));
            let (id, made, gone) = (jams.ids.new_id(), Millis(now), Millis(now + IDLE_MS));
            conn.execute(
                sql::ADD_JAM.text(),
                params![id, user, name, playing, made, gone],
            )?;
            add_person(conn, &id, &user, JamPersonState::Joined)?;
            let mut jam = Change::of(conn, &who, now)?;
            jam.people_moved = true;
            let songs = jam.insert(tracks)?;
            playing.song_id = songs.first().map_or(0, |song| song.id);
            let list = &mut jam.songs()?.list;
            list.put(songs, Spot::End);
            list.name(playing.song_id);
            jam.row.playing = playing;
            jam.invite(people)?;
            jam.save(&jams)
        })
        .await?;
        self.whole(host).await
    }

    /// Rename the host's Jam, and say whether songs wait for an OK or members
    /// may skip, seek and move songs. Songs already waiting go on waiting;
    /// turning `members_steer` off clears any waiting wish.
    pub async fn settings(
        &self,
        host: &str,
        name: Option<&str>,
        songs_wait: Option<bool>,
        members_steer: Option<bool>,
    ) -> Result<JamChanged> {
        let name = name.map(|name| name.trim().to_owned());
        if name
            .as_ref()
            .is_some_and(|name| !(1..=MAX_NAME).contains(&name.chars().count()))
        {
            return Err(JamError::Invalid("A Jam's name is 1 to 80 letters"));
        }
        self.change(Who::Account(host.to_owned()), "jam.settings", move |jam| {
            jam.host_only()?;
            if let Some(name) = name {
                jam.row.name = name;
            }
            if let Some(songs_wait) = songs_wait {
                jam.row.songs_wait = songs_wait;
            }
            if let Some(members_steer) = members_steer {
                jam.row.members_steer = members_steer;
                if !members_steer {
                    jam.row.playing.asked = None;
                }
            }
            Ok(())
        })
        .await
    }

    /// Leave the Jam. The host ends it, for everyone.
    pub async fn leave(&self, user_id: &str) -> Result<()> {
        let (jams, user) = (self.clone(), user_id.to_owned());
        self.write("jam.leave", move |conn, now| {
            let mut jam = Change::of(conn, &Who::Account(user), now)?;
            if jam.is_host() {
                return jam.end(&jams);
            }
            jam.take_out(jam.row.me)?;
            jam.save(&jams).map(drop)
        })
        .await
    }

    /// Ask accounts to the host's Jam. Those already in it, or asked, are
    /// passed over.
    pub async fn invite(&self, host: &str, people: Vec<String>) -> Result<JamChanged> {
        few_people(&people)?;
        self.change(Who::Account(host.to_owned()), "jam.invite", move |jam| {
            jam.host_only()?;
            jam.invite(people)
        })
        .await
    }

    /// Join the Jam `jam_id`, which invited `user_id`.
    pub async fn join(&self, user_id: &str, jam_id: &str) -> Result<JamChanged> {
        let (jams, user, id) = (self.clone(), user_id.to_owned(), jam_id.to_owned());
        self.write("jam.join", move |conn, now| {
            // One that is over would still hold its people.
            conn.execute(sql::DROP_EXPIRED.text(), [now])?;
            let invite = invited(conn, &id, &user, now)?;
            let who = Who::Account(user);
            if jam_of(conn, &who, now)?.is_some() {
                return Err(JamError::Conflict(IN_ONE));
            }
            conn.execute(sql::JOIN.text(), [invite.person])?;
            let mut jam = Change::of(conn, &who, now)?;
            jam.people_moved = true;
            jam.save(&jams)
        })
        .await?;
        self.whole(user_id).await
    }

    /// Turn down the Jam `jam_id`, which invited `user_id`.
    pub async fn decline(&self, user_id: &str, jam_id: &str) -> Result<()> {
        let (jams, user, id) = (self.clone(), user_id.to_owned(), jam_id.to_owned());
        self.write("jam.decline", move |conn, now| {
            let invite = invited(conn, &id, &user, now)?;
            let mut jam = Change::of(conn, &Who::Account(invite.host_user_id), now)?;
            jam.take_out(invite.person)?;
            jam.save(&jams).map(drop)
        })
        .await
    }

    /// Take a person out of the host's Jam, or take their invite back.
    /// Removing a joined guest also rotates the guest code and clears the
    /// door in the same write.
    pub async fn remove_person(&self, host: &str, person: i64) -> Result<JamChanged> {
        let ids = Arc::clone(&self.ids);
        self.change(
            Who::Account(host.to_owned()),
            "jam.remove_person",
            move |jam| {
                jam.host_only()?;
                if person == jam.row.host {
                    return Err(JamError::Conflict("End the Jam instead"));
                }
                let gone = jam.take_out(person)?;
                if gone.user_id.is_none() && gone.state == JamPersonState::Joined {
                    let next = ids.new_id();
                    jam.rotate_door(Some(&next))?;
                }
                Ok(())
            },
        )
        .await
    }

    /// Add songs: the host's at the end, or right after the one playing
    /// when `next`; anyone else's in their turn, or waiting for an OK.
    /// Guests share this path under the guest song caps.
    pub async fn add(&self, who: Who, track_ids: &[String], next: bool) -> Result<JamChanged> {
        let tracks: Vec<_> = self.asked(track_ids).await?.into_iter().flatten().collect();
        if tracks.is_empty() {
            return Err(JamError::Invalid(
                "Only songs in your library can go in a Jam",
            ));
        }
        let adder = match &who {
            Who::Account(user_id) => Some(user_id.clone()),
            Who::Guest(_) => None,
        };
        self.change(who, "jam.add", move |jam| {
            if next {
                jam.host_only()?;
            }
            if let Some(user_id) = &adder
                && refuses_tracks(
                    jam.conn,
                    user_id,
                    tracks.iter().map(|track| track.id.as_str()),
                    jam.now,
                )?
            {
                return Err(JamError::Invalid(UNPLAYABLE));
            }
            if jam.row.guest {
                let people = people_of(jam.conn, &jam.row)?;
                let (me, playing_id) = (jam.row.me, jam.row.playing.song_id);
                let songs = jam.songs()?;
                check_guest_song_caps(&songs.rows, playing_id, &people, me, tracks.len())?;
            }
            if jam.songs()?.list.room() < tracks.len() {
                return Err(JamError::Conflict(FULL));
            }
            let (host, songs_wait) = (jam.is_host(), jam.row.songs_wait);
            let songs = jam.insert(tracks)?;
            let list = &mut jam.songs()?.list;
            match (host, next) {
                (true, true) => list.put(songs, Spot::Next),
                (true, false) => list.put(songs, Spot::End),
                (false, _) if songs_wait => list.waiting.extend(songs),
                (false, _) => list.put(songs, Spot::Turn),
            }
            list.drop_old();
            Ok(())
        })
        .await
    }

    /// Take songs out: the host any, anyone else their own. The one playing
    /// stays, and one that is gone already is passed over.
    pub async fn remove(&self, who: Who, song_ids: Vec<i64>) -> Result<JamChanged> {
        few_songs(&song_ids)?;
        self.change(who, "jam.remove", move |jam| {
            let (host, me) = (jam.is_host(), jam.row.me);
            let songs = jam.songs()?;
            let wanted: HashSet<i64> = song_ids.iter().copied().collect();
            let mut named = songs.rows.iter().filter(|song| wanted.contains(&song.id));
            if !host && named.any(|song| song.added_by != Some(me)) {
                return Err(JamError::NotAllowed(
                    "You can only take out songs you added",
                ));
            }
            if !songs.list.take(&song_ids).is_empty() {
                return Ok(());
            }
            let playing = wanted.contains(&songs.list.line);
            Err(JamError::Conflict(if playing { PLAYING } else { GONE }))
        })
        .await
    }

    /// Give songs a place after the song `after`, or their turn without
    /// one. It moves songs, and (for the host) lets in those that wait.
    pub async fn place(
        &self,
        who: Who,
        song_ids: Vec<i64>,
        after: Option<i64>,
    ) -> Result<JamChanged> {
        few_songs(&song_ids)?;
        if song_ids.is_empty() {
            return Err(JamError::Invalid("Name at least one song"));
        }
        if after.is_some_and(|after| song_ids.contains(&after)) {
            return Err(JamError::Invalid("A song can't go after itself"));
        }
        self.change(who, "jam.place", move |jam| {
            jam.steers()?;
            let host = jam.is_host();
            let list = &mut jam.songs()?.list;
            if song_ids.contains(&list.line) {
                return Err(JamError::Conflict(PLAYING));
            }
            let held: HashSet<i64> = list.ids().collect();
            if !song_ids.iter().all(|id| held.contains(id))
                || after.is_some_and(|after| list.place_of(after).is_none())
            {
                return Err(JamError::Conflict(GONE));
            }
            if !host {
                let line_at = list.line_at();
                if !song_ids
                    .iter()
                    .all(|id| list.place_of(*id).is_some_and(|at| at > line_at))
                {
                    return Err(JamError::NotAllowed("Only the host can do that"));
                }
            }
            list.place(&song_ids, after.map_or(Spot::Turn, Spot::After));
            Ok(())
        })
        .await
    }

    /// Write a wish beside the line for the host's playing device to carry out.
    /// Does nothing (same revision, no message) if another song is on the line
    /// or a wish under [`LOCK_MS`] old is already waiting.
    pub async fn ask(
        &self,
        who: Who,
        does: JamSteerAction,
        song_id: i64,
        position_ms: Option<i64>,
    ) -> Result<JamChanged> {
        match (does, position_ms) {
            (JamSteerAction::Seek, Some(ms)) if (0..=MAX_POSITION_MS).contains(&ms) => {}
            (JamSteerAction::Seek, _) => {
                return Err(JamError::Invalid("A spot in a song is 0 to a week in"));
            }
            (JamSteerAction::Next | JamSteerAction::Previous, None) => {}
            (JamSteerAction::Next | JamSteerAction::Previous, Some(_)) => {
                return Err(JamError::Invalid("Only seek takes a position"));
            }
        }
        let jams = self.clone();
        self.write("jam.ask", move |conn, now| {
            let mut jam = Change::of(conn, &who, now)?;
            jam.steers()?;
            if !jam.row.playing.is_playing {
                return Err(JamError::Conflict("The Jam is paused"));
            }
            if is_app_player(&jam.row.playing.player) {
                return Err(JamError::Conflict("The host is playing from an app"));
            }
            let busy = jam
                .row
                .playing
                .asked
                .as_ref()
                .is_some_and(|asked| now - asked.at_ms < LOCK_MS);
            if jam.row.playing.song_id != song_id || busy {
                return Ok(message(jam.row, now));
            }
            jam.row.playing.asked = Some(JamAsk {
                does,
                song_id,
                position_ms,
                at_ms: now,
            });
            jam.save(&jams)
        })
        .await
    }

    /// The host's word: `song_id` plays as `word` says. Only the page that
    /// plays gives it, unless another takes over with `take`.
    pub async fn playing(
        &self,
        host: &str,
        song_id: i64,
        word: JamWord,
        take: bool,
    ) -> Result<JamChanged> {
        let answered = word.answered_at_ms;
        // Held against the time it arrives, not the one its write gets a turn.
        let playing = word.about(song_id, self.clock.now_ms())?;
        let (jams, user) = (self.clone(), host.to_owned());
        self.change(Who::Account(host.to_owned()), "jam.playing", move |jam| {
            jam.host_only()?;
            if !take && jam.row.playing.player != playing.player {
                return Err(JamError::PlaysElsewhere);
            }
            let shut_apps = take || (!jam.row.playing.is_playing && playing.is_playing);
            jam.word(playing, answered)?;
            if shut_apps {
                let db = jams.db().clone();
                db.on_commit(move || jams.shut_all_apps(&user));
            }
            Ok(())
        })
        .await
    }

    /// One change by `who` to the live Jam they are in: `op` changes it
    /// in memory, then it is stored and sent. Answers the message.
    pub(super) async fn change<F>(&self, who: Who, name: &'static str, op: F) -> Result<JamChanged>
    where
        F: FnOnce(&mut Change<'_>) -> Result<()> + Send + 'static,
    {
        let jams = self.clone();
        self.write(name, move |conn, now| {
            let mut jam = Change::of(conn, &who, now)?;
            op(&mut jam)?;
            jam.save(&jams)
        })
        .await
    }

    /// One write. `op` gets the time its turn came, so times rise with the
    /// revision.
    pub(super) async fn write<R, F>(&self, name: &'static str, op: F) -> Result<R>
    where
        F: FnOnce(&Connection, i64) -> Result<R> + Send + 'static,
        R: Send + 'static,
    {
        let clock = Arc::clone(&self.clock);
        self.db
            .write(Lane::Foreground, name, move |tx| op(tx, clock.now_ms()))
            .await
    }

    pub(super) fn db(&self) -> &Db {
        &self.db
    }

    pub(super) fn clock(&self) -> &dyn Clock {
        self.clock.as_ref()
    }

    pub(super) fn ids(&self) -> &dyn IdGenerator {
        self.ids.as_ref()
    }

    pub(super) fn apps(&self) -> MutexGuard<'_, HashMap<String, HostApps>> {
        self.apps.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Tell one person, once the write this is called in has committed.
    pub(super) fn tell(&self, user_id: &str, notice: UserNotice) {
        self.events.notify_on_commit(&self.db, user_id, notice);
    }

    /// The Jam `user_id` has just started or joined.
    async fn whole(&self, user_id: &str) -> Result<JamChanged> {
        self.mine(user_id).await?.jam.ok_or(JamError::NotFound)
    }

    /// [`Self::tracks`] for songs someone wants in, no more than a Jam takes.
    async fn asked(&self, ids: &[String]) -> Result<Vec<Option<PlayQueueTrack>>> {
        if ids.len() > MAX_SONGS {
            return Err(JamError::Conflict(FULL));
        }
        self.tracks(ids).await
    }

    /// Each of `ids` as the library plays it now, in their order: an id
    /// that was replaced answers the track that took its place, and one the
    /// library cannot play answers none.
    pub(super) async fn tracks(&self, ids: &[String]) -> Result<Vec<Option<PlayQueueTrack>>> {
        let mut tracks = self.by_id(ids).await?;
        let missing = ids.iter().filter(|id| !tracks.contains_key(*id));
        let missing: Vec<String> = missing.cloned().collect();
        if !missing.is_empty() {
            let current = self.catalog.current_ids("track", &missing).await?;
            let wanted: Vec<String> = current.values().cloned().collect();
            let replaced = self.by_id(&wanted).await?;
            let found = current
                .into_iter()
                .filter_map(|(asked, id)| Some((asked, replaced.get(&id)?.clone())));
            tracks.extend(found);
        }
        Ok(ids.iter().map(|id| tracks.get(id).cloned()).collect())
    }

    /// The tracks with one of `ids` that the library can play.
    async fn by_id(&self, ids: &[String]) -> Result<HashMap<String, PlayQueueTrack>> {
        let tracks = self
            .catalog
            .tracks_by_ids(&LibraryView::everything(), ids)
            .await?;
        let tracks = tracks.into_iter().map(PlayQueueTrack::from);
        Ok(tracks.map(|track| (track.id.clone(), track)).collect())
    }
}

/// No more people are named than a Jam takes. A longer list is refused before
/// the write, which would go through it while everybody else's writes wait.
fn few_people(user_ids: &[String]) -> Result<()> {
    if user_ids.len() > MAX_PEOPLE {
        return Err(JamError::Conflict(CROWD));
    }
    Ok(())
}

/// [`few_people`], for the songs a Jam ever holds.
fn few_songs(song_ids: &[i64]) -> Result<()> {
    if song_ids.len() > MAX_HELD {
        return Err(JamError::Invalid("A Jam holds 520 songs at most"));
    }
    Ok(())
}

/// The invite of `user_id` to the live Jam `jam_id`.
fn invited(conn: &Connection, jam_id: &str, user_id: &str, now: i64) -> Result<InvitedRow> {
    conn.prepare_cached(sql::INVITED.text())?
        .query_row(params![jam_id, user_id, now], InvitedRow::read)
        .optional()?
        .ok_or(JamError::NotFound)
}
