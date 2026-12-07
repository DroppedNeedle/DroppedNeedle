//! The Jam service: the rules, over the database, and the notices.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::{Connection, OptionalExtension, Transaction, params};

mod app;
mod guests;

use super::merge::Item;
use super::sql::{self, HostedRow, ItemRow, JamRow, MemberRow, OrderRow};
use super::{
    IDLE_MS, JamApproval, JamInvite, JamMember, JamPerson, JamSong, JamSongState, JamView,
    MAX_PEOPLE, MAX_SONGS, MyJams,
};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::events::{
    EventHub, JamAction, JamChanged, JamControl, JamInvited, JamTimeline, UserNotice, new_event_id,
};
use droppedneedle_kernel::ids::IdGenerator;

/// Positions closer than this are renumbered before another goes between.
const MIN_GAP: f64 = 1e-6;
/// Longest Jam name, in characters.
const MAX_NAME: usize = 80;
/// How far a report may stray from where the last timeline puts the song
/// before the people in the Jam hear the new one, in milliseconds.
const DRIFT_MS: i64 = 1_000;

/// Why a Jam call did not go through.
#[derive(Debug, thiserror::Error)]
pub enum JamError {
    /// No live Jam of that id has the caller in it.
    #[error("no such Jam")]
    NotFound,
    /// Only the host may do this, or a member may only touch their own song.
    #[error("{0}")]
    NotAllowed(&'static str),
    /// The caller's state does not allow it (already in a Jam, not invited).
    #[error("{0}")]
    Conflict(&'static str),
    /// The request names something that does not fit.
    #[error("{0}")]
    Invalid(String),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for JamError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(DbError::from(error))
    }
}

/// Who may make a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Need {
    /// The host only.
    Host,
    /// The host or a member who joined.
    Member,
}

/// What a change did besides bumping the revision.
#[derive(Debug, Default)]
struct Done {
    /// People invited by it, to be told.
    invited: Vec<String>,
    /// People it took out (left, removed, or everyone when it ended).
    departed: Vec<String>,
    /// It ended the Jam.
    ended: bool,
    /// The Jam's name and its host's, for the people invited.
    invite_names: Option<(String, String)>,
}

/// The caller's place in a Jam, read inside a change.
struct Ctx<'a> {
    jam: JamRow,
    user_id: &'a str,
    is_host: bool,
    now: i64,
}

/// A Jam, by id, and the songs its host's app holds of it.
type Seen = (String, Vec<Item>);

/// Jams over one database.
#[derive(Clone)]
pub struct JamService {
    db: Db,
    events: EventHub,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    /// Each Jam's timeline, by Jam: kept in memory, as presence is, and
    /// rebuilt by the host device's next report after a restart.
    timelines: Arc<Mutex<HashMap<String, JamTimeline>>>,
    /// The songs each host's app holds of their Jam, by host and app, from
    /// the app's last read or save of the play queue. Kept in memory: after
    /// a restart an app's saves leave the Jam alone until it reads the
    /// queue again, and an app that never read it never changes it.
    seen: Arc<Mutex<HashMap<(String, String), Seen>>>,
}

impl JamService {
    /// Jams on `db`, telling people through `events`.
    pub fn new(db: Db, events: EventHub, clock: Arc<dyn Clock>, ids: Arc<dyn IdGenerator>) -> Self {
        Self {
            db,
            events,
            clock,
            ids,
            timelines: Arc::default(),
            seen: Arc::default(),
        }
    }

    /// The server's clock, in milliseconds, for a device lining up with a
    /// Jam's timeline.
    pub fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    /// A report from one of `user_id`'s devices: it plays `track_id` at
    /// `position_ms`, or has it paused. When they host a Jam whose song
    /// playing is that track, the Jam's timeline moves to it.
    ///
    /// # Errors
    ///
    /// `Db` when the Jam can't be read.
    pub async fn report(
        &self,
        user_id: &str,
        track_id: &str,
        position_ms: i64,
        playing: bool,
    ) -> Result<(), JamError> {
        let host = user_id.to_owned();
        let now = self.clock.now_ms();
        let hosted = self
            .db
            .read("jam.report", move |conn| hosted(conn, &host, now))
            .await?;
        let Some(hosted) = hosted else {
            return Ok(());
        };
        let (Some(item_id), Some(track)) = (hosted.playing_item_id, hosted.track_id) else {
            return Ok(());
        };
        if track != track_id {
            return Ok(());
        }
        self.move_timeline(JamTimeline {
            jam_id: hosted.id,
            item_id,
            position_ms: position_ms.max(0),
            at_ms: now,
            playing,
        })
        .await
    }

    /// Keeps `next` as its Jam's timeline, and tells the people in it when
    /// it says something the last one did not.
    async fn move_timeline(&self, next: JamTimeline) -> Result<(), JamError> {
        let tell = {
            let mut timelines = self
                .timelines
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let tell = worth_telling(timelines.get(&next.jam_id), &next);
            timelines.insert(next.jam_id.clone(), next.clone());
            tell
        };
        if !tell {
            return Ok(());
        }
        let jam = next.jam_id.clone();
        let everyone = self
            .db
            .read("jam.people", move |conn| people(conn, &jam))
            .await?;
        for user_id in everyone {
            self.events
                .notify(&user_id, UserNotice::JamTimeline(next.clone()));
        }
        Ok(())
    }

    fn timeline(&self, jam_id: &str) -> Option<JamTimeline> {
        self.timelines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(jam_id)
            .cloned()
    }

    fn forget_timeline(&self, jam_id: &str) {
        self.timelines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(jam_id);
    }

    /// Start a Jam hosted by `host` from their queue: `track_ids` in order,
    /// `playing` the index of the one playing, `name` or "<host>'s Jam".
    ///
    /// # Errors
    ///
    /// `Conflict` when the host is already in a Jam, `Invalid` for too many
    /// songs, a song not in the library, a bad index or name.
    pub async fn start(
        &self,
        host: &str,
        name: Option<String>,
        track_ids: Vec<String>,
        playing: Option<usize>,
    ) -> Result<JamView, JamError> {
        if track_ids.len() > MAX_SONGS {
            return Err(JamError::Invalid(format!(
                "A Jam holds at most {MAX_SONGS} songs"
            )));
        }
        if playing.is_some_and(|index| index >= track_ids.len()) {
            return Err(JamError::Invalid(
                "The playing song is not in the queue".to_owned(),
            ));
        }
        let name = name.map(|name| valid_name(&name)).transpose()?;
        let now = self.clock.now_ms();
        let id = self.ids.new_id();
        let host_id = host.to_owned();
        let jam_id = id.clone();
        self.db
            .write(Lane::Foreground, "jam.start", move |tx| {
                tx.execute(sql::DROP_EXPIRED.text(), [now])?;
                if jam_of(tx, &host_id, now)?.is_some() {
                    return Err(JamError::Conflict("You're already in a Jam"));
                }
                check_tracks(tx, &track_ids)?;
                let name = match name {
                    Some(name) => name,
                    None => format!("{}'s Jam", name_of(tx, &host_id)?),
                };
                tx.execute(
                    sql::INSERT_JAM.text(),
                    params![jam_id, host_id, name, now, now + IDLE_MS],
                )?;
                let mut playing_item = None;
                for (index, track_id) in track_ids.iter().enumerate() {
                    let item_id = insert_item(
                        tx,
                        &jam_id,
                        track_id,
                        (index + 1) as f64,
                        &host_id,
                        JamSongState::Queued,
                        now,
                    )?;
                    if playing == Some(index) {
                        playing_item = Some(item_id);
                    }
                }
                tx.execute(sql::SET_PLAYING.text(), params![jam_id, playing_item])?;
                Ok::<_, JamError>(())
            })
            .await?;
        self.get(host, &id).await
    }

    /// The Jam `user_id` hosts or has joined, and their invites.
    ///
    /// # Errors
    ///
    /// The database failed.
    pub async fn mine(&self, user_id: &str) -> Result<MyJams, JamError> {
        let user = user_id.to_owned();
        let now = self.clock.now_ms();
        let (jam, invites) = self
            .db
            .read("jam.mine", move |conn| {
                let jam = jam_of(conn, &user, now)?;
                let mut stmt = conn.prepare_cached(sql::INVITES.text())?;
                let invites = stmt
                    .query_map(params![user, now], sql::InviteRow::read)?
                    .map(|row| {
                        row.map(|row| JamInvite {
                            jam_id: row.id,
                            name: row.name,
                            host_name: row.host_name,
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, JamError>((jam.map(|jam| jam.id), invites))
            })
            .await?;
        let jam = match jam {
            Some(id) => Some(self.get(user_id, &id).await?),
            None => None,
        };
        Ok(MyJams { jam, invites })
    }

    /// Jam `jam_id` as `user_id` sees it: host, member or invitee.
    ///
    /// # Errors
    ///
    /// `NotFound` when they are not in it or it is gone.
    pub async fn get(&self, user_id: &str, jam_id: &str) -> Result<JamView, JamError> {
        let user = user_id.to_owned();
        let jam = jam_id.to_owned();
        let now = self.clock.now_ms();
        // One snapshot: the people and songs must agree with the revision.
        self.db
            .read("jam.get", move |conn| {
                if role(conn, &user, &jam, now)?.is_none() {
                    return Err(JamError::NotFound);
                }
                view(conn, &user, &jam, now)
            })
            .await
            .map(|view| JamView {
                timeline: self.timeline(&view.id),
                ..view
            })
    }

    /// Invite `user_ids` to the host's Jam.
    ///
    /// # Errors
    ///
    /// `NotAllowed` for anyone but the host, `Invalid` for an unknown
    /// account, the host, or too many people.
    pub async fn invite(
        &self,
        host: &str,
        jam_id: &str,
        user_ids: Vec<String>,
    ) -> Result<JamView, JamError> {
        let wanted: BTreeSet<String> = user_ids.into_iter().collect();
        self.change(host, jam_id, "jam.invite", Need::Host, move |tx, ctx| {
            let mut done = Done::default();
            let present = people(tx, &ctx.jam.id)?;
            if present.len() - 1 + wanted.iter().filter(|id| !present.contains(*id)).count()
                > MAX_PEOPLE
            {
                return Err(JamError::Invalid(format!(
                    "A Jam takes at most {MAX_PEOPLE} people besides the host"
                )));
            }
            for user_id in &wanted {
                if *user_id == ctx.jam.host_user_id {
                    return Err(JamError::Invalid("You host this Jam".to_owned()));
                }
                let exists: bool =
                    tx.query_row(sql::USER_EXISTS.text(), [user_id], |row| row.get(0))?;
                if !exists {
                    return Err(JamError::Invalid("No such account".to_owned()));
                }
                if tx.execute(sql::INVITE.text(), params![ctx.jam.id, user_id, ctx.now])? > 0 {
                    done.invited.push(user_id.clone());
                }
            }
            done.invite_names = Some((ctx.jam.name.clone(), name_of(tx, &ctx.jam.host_user_id)?));
            Ok(done)
        })
        .await
    }

    /// `user_id` joins a Jam they were invited to.
    ///
    /// # Errors
    ///
    /// `NotFound` when not invited, `Conflict` when already in another Jam.
    pub async fn join(&self, user_id: &str, jam_id: &str) -> Result<JamView, JamError> {
        let user = user_id.to_owned();
        let jam = jam_id.to_owned();
        let now = self.clock.now_ms();
        let people = self
            .db
            .write(Lane::Foreground, "jam.join", move |tx| {
                if role(tx, &user, &jam, now)?.as_deref() != Some("invited") {
                    return Err(JamError::NotFound);
                }
                if jam_of(tx, &user, now)?.is_some() {
                    return Err(JamError::Conflict("You're already in a Jam"));
                }
                tx.execute(sql::JOIN.text(), params![jam, user, now])?;
                let revision = touch(tx, &jam, now)?;
                Ok::<_, JamError>((revision, people(tx, &jam)?))
            })
            .await?;
        self.tell(jam_id, people.0, &people.1, &Done::default());
        self.get(user_id, jam_id).await
    }

    /// `user_id` leaves a Jam, or turns its invite down. The host ends it
    /// instead.
    ///
    /// # Errors
    ///
    /// `NotFound` when not in it, `Conflict` for the host.
    pub async fn leave(&self, user_id: &str, jam_id: &str) -> Result<(), JamError> {
        let user = user_id.to_owned();
        let jam = jam_id.to_owned();
        let now = self.clock.now_ms();
        let (revision, people) = self
            .db
            .write(Lane::Foreground, "jam.leave", move |tx| {
                match role(tx, &user, &jam, now)?.as_deref() {
                    None => return Err(JamError::NotFound),
                    Some("host") => {
                        return Err(JamError::Conflict("The host ends the Jam instead"));
                    }
                    Some(_) => {}
                }
                tx.execute(sql::LEAVE.text(), params![jam, user])?;
                let revision = touch(tx, &jam, now)?;
                Ok::<_, JamError>((revision, people(tx, &jam)?))
            })
            .await?;
        let done = Done {
            departed: vec![user_id.to_owned()],
            ..Done::default()
        };
        self.tell(jam_id, revision, &people, &done);
        Ok(())
    }

    /// The host takes `member` out of their Jam, or withdraws their invite.
    ///
    /// # Errors
    ///
    /// `NotAllowed` for anyone but the host, `NotFound` when `member` is
    /// not in it.
    pub async fn remove_member(
        &self,
        host: &str,
        jam_id: &str,
        member: &str,
    ) -> Result<JamView, JamError> {
        let member = member.to_owned();
        self.change(
            host,
            jam_id,
            "jam.remove_member",
            Need::Host,
            move |tx, ctx| {
                if member == ctx.jam.host_user_id
                    || tx.execute(sql::LEAVE.text(), params![ctx.jam.id, member])? == 0
                {
                    return Err(JamError::NotFound);
                }
                Ok(Done {
                    departed: vec![member.clone()],
                    ..Done::default()
                })
            },
        )
        .await
    }

    /// The host ends their Jam; everyone in it hears it ended.
    ///
    /// # Errors
    ///
    /// `NotAllowed` for anyone but the host.
    pub async fn end(&self, host: &str, jam_id: &str) -> Result<(), JamError> {
        self.apply(host, jam_id, "jam.end", Need::Host, |tx, ctx| {
            let everyone = people(tx, &ctx.jam.id)?;
            tx.execute(sql::DELETE_JAM.text(), [&ctx.jam.id])?;
            Ok(Done {
                departed: everyone,
                ended: true,
                ..Done::default()
            })
        })
        .await?;
        self.forget_timeline(jam_id);
        Ok(())
    }

    /// Add `track_ids` to the Jam: at the end, or right after the song
    /// playing when `next`. A member's songs wait for the host's OK while
    /// the host approves songs.
    ///
    /// # Errors
    ///
    /// `NotFound` unless the caller hosts or joined it, `Invalid` for a song
    /// not in the library or a Jam that would hold too many.
    pub async fn add(
        &self,
        user_id: &str,
        jam_id: &str,
        track_ids: Vec<String>,
        next: bool,
    ) -> Result<JamView, JamError> {
        self.change(user_id, jam_id, "jam.add", Need::Member, move |tx, ctx| {
            if track_ids.is_empty() {
                return Err(JamError::Invalid("Name at least one song".to_owned()));
            }
            check_tracks(tx, &track_ids)?;
            let held: i64 =
                tx.query_row(sql::ITEM_COUNT.text(), [&ctx.jam.id], |row| row.get(0))?;
            if held as usize + track_ids.len() > MAX_SONGS {
                return Err(JamError::Invalid(format!(
                    "A Jam holds at most {MAX_SONGS} songs"
                )));
            }
            let state = if ctx.is_host || ctx.jam.approval == JamApproval::Direct {
                JamSongState::Queued
            } else {
                JamSongState::Suggested
            };
            let mut after = if next {
                Some(playing_position(tx, &ctx.jam)?.unwrap_or(f64::MIN))
            } else {
                None
            };
            for track_id in &track_ids {
                let position = match after {
                    Some(anchor) => {
                        let position = between(tx, &ctx.jam.id, anchor)?;
                        after = Some(position);
                        position
                    }
                    None => last_position(tx, &ctx.jam.id)?.unwrap_or(0.0) + 1.0,
                };
                insert_item(
                    tx,
                    &ctx.jam.id,
                    track_id,
                    position,
                    ctx.user_id,
                    state,
                    ctx.now,
                )?;
            }
            Ok(Done::default())
        })
        .await
    }

    /// Take a song out: the host any, a member only their own.
    ///
    /// # Errors
    ///
    /// `NotFound` for an unknown song, `NotAllowed` for someone else's.
    pub async fn remove_song(
        &self,
        user_id: &str,
        jam_id: &str,
        item_id: i64,
    ) -> Result<JamView, JamError> {
        self.change(
            user_id,
            jam_id,
            "jam.remove_song",
            Need::Member,
            move |tx, ctx| {
                let song = song(tx, &ctx.jam.id, item_id)?;
                if !ctx.is_host && song.added_by.as_deref() != Some(ctx.user_id) {
                    return Err(JamError::NotAllowed("You can remove only songs you added"));
                }
                tx.execute(sql::DELETE_ITEM.text(), params![ctx.jam.id, item_id])?;
                if ctx.jam.playing_item_id == Some(item_id) {
                    tx.execute(sql::SET_PLAYING.text(), params![ctx.jam.id, None::<i64>])?;
                }
                Ok(Done::default())
            },
        )
        .await
    }

    /// The host, or a member while the host lets members control the Jam,
    /// moves a song right after `after` (an item id), or to the top of what
    /// is next when none.
    ///
    /// # Errors
    ///
    /// `NotAllowed` for a member while members don't control the Jam,
    /// `NotFound` for an unknown song.
    pub async fn move_song(
        &self,
        user_id: &str,
        jam_id: &str,
        item_id: i64,
        after: Option<i64>,
    ) -> Result<JamView, JamError> {
        self.change(
            user_id,
            jam_id,
            "jam.move_song",
            Need::Member,
            move |tx, ctx| {
                if !ctx.is_host && !ctx.jam.members_control {
                    return Err(JamError::NotAllowed("Only the host moves songs"));
                }
                song(tx, &ctx.jam.id, item_id)?;
                if after == Some(item_id) {
                    return Err(JamError::Invalid("A song can't follow itself".to_owned()));
                }
                let anchor = match after {
                    Some(after) => song(tx, &ctx.jam.id, after)?.position,
                    None => playing_position(tx, &ctx.jam)?.unwrap_or(f64::MIN),
                };
                let position = between(tx, &ctx.jam.id, anchor)?;
                tx.execute(
                    sql::MOVE_ITEM.text(),
                    params![ctx.jam.id, item_id, position],
                )?;
                Ok(Done::default())
            },
        )
        .await
    }

    /// The host lets a suggested song into the queue, where it was added.
    ///
    /// # Errors
    ///
    /// `NotAllowed` for anyone but the host, `NotFound` unless the song
    /// waits.
    pub async fn approve(
        &self,
        host: &str,
        jam_id: &str,
        item_id: i64,
    ) -> Result<JamView, JamError> {
        self.change(host, jam_id, "jam.approve", Need::Host, move |tx, ctx| {
            if tx.execute(sql::APPROVE_ITEM.text(), params![ctx.jam.id, item_id])? == 0 {
                return Err(JamError::NotFound);
            }
            Ok(Done::default())
        })
        .await
    }

    /// The host's device says which song plays now, or none.
    ///
    /// # Errors
    ///
    /// `NotAllowed` for anyone but the host, `Invalid` for a song not
    /// queued in it.
    pub async fn set_playing(
        &self,
        host: &str,
        jam_id: &str,
        item_id: Option<i64>,
    ) -> Result<JamView, JamError> {
        let view = self
            .change(
                host,
                jam_id,
                "jam.set_playing",
                Need::Host,
                move |tx, ctx| {
                    if let Some(item_id) = item_id {
                        let queued = song(tx, &ctx.jam.id, item_id)
                            .ok()
                            .is_some_and(|song| song.state == JamSongState::Queued);
                        if !queued {
                            return Err(JamError::Invalid(
                                "That song is not queued in this Jam".to_owned(),
                            ));
                        }
                    }
                    tx.execute(sql::SET_PLAYING.text(), params![ctx.jam.id, item_id])?;
                    Ok(Done::default())
                },
            )
            .await?;
        // A new song starts where the host's device starts it; its reports
        // place it from there.
        match item_id {
            Some(item_id) => {
                self.move_timeline(JamTimeline {
                    jam_id: view.id.clone(),
                    item_id,
                    position_ms: 0,
                    at_ms: self.clock.now_ms(),
                    playing: true,
                })
                .await?;
            }
            None => self.forget_timeline(&view.id),
        }
        Ok(JamView {
            timeline: self.timeline(&view.id),
            ..view
        })
    }

    /// The host renames the Jam, sets whether songs wait for their OK and
    /// whether members skip and move songs.
    ///
    /// # Errors
    ///
    /// `NotAllowed` for anyone but the host, `Invalid` for a bad name.
    pub async fn settings(
        &self,
        host: &str,
        jam_id: &str,
        name: &str,
        approval: JamApproval,
        members_control: bool,
    ) -> Result<JamView, JamError> {
        let name = name.to_owned();
        self.change(host, jam_id, "jam.settings", Need::Host, move |tx, ctx| {
            let name = valid_name(&name)?;
            tx.execute(
                sql::SET_SETTINGS.text(),
                params![ctx.jam.id, name, approval, members_control],
            )?;
            Ok(Done::default())
        })
        .await
    }

    /// The host, or a member while the host lets members control the Jam,
    /// asks the host's devices to skip or seek. Nothing is written: the
    /// device playing the Jam acts on it and says what plays, as ever.
    ///
    /// # Errors
    ///
    /// `NotFound` unless the caller hosts or joined it, `NotAllowed` for a
    /// member while members don't control it, `Invalid` for a seek with no
    /// place.
    pub async fn control(
        &self,
        user_id: &str,
        jam_id: &str,
        action: JamAction,
        position_ms: Option<i64>,
    ) -> Result<(), JamError> {
        if action == JamAction::Seek && position_ms.is_none_or(|at| at < 0) {
            return Err(JamError::Invalid("A seek needs a place".to_owned()));
        }
        let (user, jam) = (user_id.to_owned(), jam_id.to_owned());
        let now = self.clock.now_ms();
        // One snapshot: the role must agree with the switch it is held to.
        let host = self
            .db
            .read("jam.control", move |conn| {
                let is_host = match role(conn, &user, &jam, now)?.as_deref() {
                    Some("host") => true,
                    Some("joined") => false,
                    _ => return Err(JamError::NotFound),
                };
                let row = jam_row(conn, &jam, now)?.ok_or(JamError::NotFound)?;
                if !is_host && !row.members_control {
                    return Err(JamError::NotAllowed("Only the host controls this Jam"));
                }
                Ok(row.host_user_id)
            })
            .await?;
        self.events.notify(
            &host,
            UserNotice::JamControl(JamControl {
                jam_id: jam_id.to_owned(),
                action,
                position_ms: position_ms.filter(|_| action == JamAction::Seek),
            }),
        );
        Ok(())
    }

    /// The host empties what is next: every song after the one playing.
    ///
    /// # Errors
    ///
    /// `NotAllowed` for anyone but the host.
    pub async fn clear(&self, host: &str, jam_id: &str) -> Result<JamView, JamError> {
        self.change(host, jam_id, "jam.clear", Need::Host, |tx, ctx| {
            let anchor = playing_position(tx, &ctx.jam)?.unwrap_or(f64::MIN);
            tx.execute(sql::CLEAR_AFTER.text(), params![ctx.jam.id, anchor])?;
            Ok(Done::default())
        })
        .await
    }

    /// One change by `user_id` to Jam `jam_id` that keeps it going;
    /// answers the Jam after it.
    async fn change<F>(
        &self,
        user_id: &str,
        jam_id: &str,
        name: &'static str,
        need: Need,
        op: F,
    ) -> Result<JamView, JamError>
    where
        F: FnOnce(&Transaction, &Ctx<'_>) -> Result<Done, JamError> + Send + 'static,
    {
        self.apply(user_id, jam_id, name, need, op).await?;
        self.get(user_id, jam_id).await
    }

    /// The rights check, `op`, the revision bump (unless `op` ended the
    /// Jam) in one write, then the notices.
    async fn apply<F>(
        &self,
        user_id: &str,
        jam_id: &str,
        name: &'static str,
        need: Need,
        op: F,
    ) -> Result<(), JamError>
    where
        F: FnOnce(&Transaction, &Ctx<'_>) -> Result<Done, JamError> + Send + 'static,
    {
        let user = user_id.to_owned();
        let jam = jam_id.to_owned();
        let now = self.clock.now_ms();
        let (revision, people, done) = self
            .db
            .write(Lane::Foreground, name, move |tx| {
                let is_host = match role(tx, &user, &jam, now)?.as_deref() {
                    Some("host") => true,
                    Some("joined") if need == Need::Member => false,
                    Some("joined") => {
                        return Err(JamError::NotAllowed("Only the host can do that"));
                    }
                    _ => return Err(JamError::NotFound),
                };
                let row = jam_row(tx, &jam, now)?.ok_or(JamError::NotFound)?;
                let before = people(tx, &jam)?;
                let ctx = Ctx {
                    jam: row,
                    user_id: &user,
                    is_host,
                    now,
                };
                let done = op(tx, &ctx)?;
                if done.ended {
                    return Ok((0, before, done));
                }
                let revision = touch(tx, &jam, now)?;
                Ok::<_, JamError>((revision, people(tx, &jam)?, done))
            })
            .await?;
        self.tell(jam_id, revision, &people, &done);
        Ok(())
    }

    /// Tell everyone in Jam `jam_id` it changed, those who left that it
    /// ended for them, and new invitees that they are invited.
    fn tell(&self, jam_id: &str, revision: i64, people: &[String], done: &Done) {
        let stayed = people
            .iter()
            .filter(|user_id| !done.departed.contains(user_id));
        for user_id in stayed.chain(&done.departed) {
            let ended = done.ended || done.departed.contains(user_id);
            self.events.notify(
                user_id,
                UserNotice::JamChanged(JamChanged {
                    jam_id: jam_id.to_owned(),
                    revision,
                    ended,
                }),
            );
        }
        let Some((name, host_name)) = &done.invite_names else {
            return;
        };
        for user_id in &done.invited {
            self.events.notify(
                user_id,
                UserNotice::JamInvited(JamInvited {
                    event_id: new_event_id(),
                    jam_id: jam_id.to_owned(),
                    name: name.clone(),
                    host_name: host_name.clone(),
                }),
            );
        }
    }
}

/// Whether `next` tells the people in a Jam something `last` did not: another
/// song, play or pause, or a place further from where `last` puts the song
/// by `next`'s time than [`DRIFT_MS`].
fn worth_telling(last: Option<&JamTimeline>, next: &JamTimeline) -> bool {
    let Some(last) = last else {
        return true;
    };
    if last.item_id != next.item_id || last.playing != next.playing {
        return true;
    }
    let ran = if last.playing {
        next.at_ms - last.at_ms
    } else {
        0
    };
    (next.position_ms - (last.position_ms + ran)).abs() > DRIFT_MS
}

/// A name trimmed and checked.
fn valid_name(name: &str) -> Result<String, JamError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME {
        return Err(JamError::Invalid(format!(
            "A Jam's name is 1 to {MAX_NAME} characters"
        )));
    }
    Ok(name.to_owned())
}

/// `user_id`'s role in live Jam `jam_id`: `host`, `joined` or `invited`.
fn role(
    conn: &Connection,
    user_id: &str,
    jam_id: &str,
    now: i64,
) -> Result<Option<String>, JamError> {
    Ok(conn
        .prepare_cached(sql::ROLE.text())?
        .query_row(params![user_id, jam_id, now], |row| row.get(0))
        .optional()?)
}

/// Live Jam `jam_id` (any Jam of that id when `now` is `i64::MIN`).
fn jam_row(conn: &Connection, jam_id: &str, now: i64) -> Result<Option<JamRow>, JamError> {
    Ok(conn
        .prepare_cached(sql::JAM.text())?
        .query_row(params![jam_id, now], JamRow::read)
        .optional()?)
}

/// The live Jam `user_id` hosts, with the track of its song playing.
fn hosted(conn: &Connection, user_id: &str, now: i64) -> Result<Option<HostedRow>, JamError> {
    Ok(conn
        .prepare_cached(sql::HOSTED.text())?
        .query_row(params![user_id, now], HostedRow::read)
        .optional()?)
}

/// Every song of Jam `jam_id` in play order, waiting ones too.
fn order(conn: &Connection, jam_id: &str) -> Result<Vec<OrderRow>, JamError> {
    let mut stmt = conn.prepare_cached(sql::ORDER.text())?;
    let rows = stmt.query_map([jam_id], OrderRow::read)?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// The live Jam `user_id` hosts or has joined.
fn jam_of(conn: &Connection, user_id: &str, now: i64) -> Result<Option<JamRow>, JamError> {
    Ok(conn
        .prepare_cached(sql::JAM_OF.text())?
        .query_row(params![user_id, now], JamRow::read)
        .optional()?)
}

/// Everyone in Jam `jam_id`: host, members and invitees.
fn people(conn: &Connection, jam_id: &str) -> Result<Vec<String>, JamError> {
    let mut stmt = conn.prepare_cached(sql::PEOPLE.text())?;
    let rows = stmt.query_map([jam_id], |row| row.get(0))?;
    Ok(rows.collect::<Result<Vec<String>, _>>()?)
}

/// `user_id`'s display name, else their username, else the id.
fn name_of(conn: &Connection, user_id: &str) -> Result<String, JamError> {
    Ok(conn
        .prepare_cached(sql::NAME.text())?
        .query_row([user_id], |row| row.get(0))
        .optional()?
        .unwrap_or_else(|| user_id.to_owned()))
}

/// Every track must be in the library.
fn check_tracks(conn: &Connection, track_ids: &[String]) -> Result<(), JamError> {
    let mut stmt = conn.prepare_cached(sql::TRACK_EXISTS.text())?;
    for track_id in track_ids {
        let exists: bool = stmt.query_row([track_id], |row| row.get(0))?;
        if !exists {
            return Err(JamError::Invalid(
                "Only songs in the library can join a Jam".to_owned(),
            ));
        }
    }
    Ok(())
}

/// One song of Jam `jam_id`.
fn song(conn: &Connection, jam_id: &str, item_id: i64) -> Result<sql::OneItemRow, JamError> {
    conn.prepare_cached(sql::ITEM.text())?
        .query_row(params![jam_id, item_id], sql::OneItemRow::read)
        .optional()?
        .ok_or(JamError::NotFound)
}

/// Where the song playing sits, when one plays and is still there.
fn playing_position(conn: &Connection, jam: &JamRow) -> Result<Option<f64>, JamError> {
    match jam.playing_item_id {
        Some(item_id) => match song(conn, &jam.id, item_id) {
            Ok(song) => Ok(Some(song.position)),
            Err(JamError::NotFound) => Ok(None),
            Err(error) => Err(error),
        },
        None => Ok(None),
    }
}

/// The last position in Jam `jam_id`.
fn last_position(conn: &Connection, jam_id: &str) -> Result<Option<f64>, JamError> {
    Ok(conn
        .prepare_cached(sql::LAST_POSITION.text())?
        .query_row([jam_id], |row| row.get(0))?)
}

/// A position right after `anchor` and before the song that follows it,
/// renumbering first when the two are too close.
fn between(tx: &Transaction, jam_id: &str, anchor: f64) -> Result<f64, JamError> {
    let next: Option<f64> = tx
        .prepare_cached(sql::NEXT_POSITION.text())?
        .query_row(params![jam_id, anchor], |row| row.get(0))?;
    let Some(next) = next else {
        return Ok(if anchor == f64::MIN {
            1.0
        } else {
            anchor + 1.0
        });
    };
    if anchor == f64::MIN {
        return Ok(next - 1.0);
    }
    if next - anchor > MIN_GAP {
        return Ok(anchor + (next - anchor) / 2.0);
    }
    // Renumbering moves every song to its rank, the anchor's included.
    let rank = tx.query_row(sql::RANK.text(), params![jam_id, anchor], |row| {
        row.get::<_, i64>(0)
    })? as f64;
    tx.execute(sql::RENUMBER.text(), [jam_id])?;
    Ok(rank + 0.5)
}

/// Add one song; answers its item id.
fn insert_item(
    tx: &Transaction,
    jam_id: &str,
    track_id: &str,
    position: f64,
    added_by: &str,
    state: JamSongState,
    now: i64,
) -> Result<i64, JamError> {
    Ok(tx.query_row(
        sql::INSERT_ITEM.text(),
        params![jam_id, track_id, position, added_by, state, now],
        |row| row.get(0),
    )?)
}

/// Bump Jam `jam_id`'s revision and push its expiry out.
fn touch(tx: &Transaction, jam_id: &str, now: i64) -> Result<i64, JamError> {
    Ok(
        tx.query_row(sql::TOUCH.text(), params![jam_id, now + IDLE_MS], |row| {
            row.get(0)
        })?,
    )
}

/// The whole Jam as `user_id` sees it.
fn view(conn: &Connection, user_id: &str, jam_id: &str, now: i64) -> Result<JamView, JamError> {
    let jam = jam_row(conn, jam_id, now)?.ok_or(JamError::NotFound)?;
    let members = conn
        .prepare_cached(sql::MEMBERS.text())?
        .query_map([jam_id], MemberRow::read)?
        .map(|row| {
            row.map(|row| JamMember {
                user_id: row.user_id,
                display_name: row.display_name,
                state: row.state,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let songs = conn
        .prepare_cached(sql::ITEMS.text())?
        .query_map([jam_id], ItemRow::read)?
        .map(|row| {
            row.map(|row| JamSong {
                item_id: row.item_id,
                track_id: row.track_id,
                title: row.title,
                artist: row.artist_name,
                album: row.album_title,
                duration_seconds: row.duration_seconds,
                added_by: row.added_by,
                guest_name: row.guest_name,
                state: row.state,
                art_missing: !row.own_art
                    && row
                        .release_group_mbid
                        .as_deref()
                        .is_none_or(|mbid| mbid.trim().is_empty()),
                album_id: row.album_id,
                artist_id: row.artist_id,
                disc_number: row.disc_number,
                track_number: row.track_number,
                format: row.format,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(JamView {
        timeline: None,
        host: JamPerson {
            display_name: name_of(conn, &jam.host_user_id)?,
            user_id: jam.host_user_id.clone(),
        },
        you_host: jam.host_user_id == user_id,
        id: jam.id,
        name: jam.name,
        approval: jam.approval,
        members_control: jam.members_control,
        playing_item_id: jam.playing_item_id,
        revision: jam.revision,
        created_at: jam.created_at,
        changed_at: jam.expires_at - IDLE_MS,
        members,
        songs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(item_id: i64, position_ms: i64, at_ms: i64, playing: bool) -> JamTimeline {
        JamTimeline {
            jam_id: "j".to_owned(),
            item_id,
            position_ms,
            at_ms,
            playing,
        }
    }

    #[test]
    fn members_hear_a_new_song_play_or_pause_or_a_jump_not_the_clock_ticking() {
        let playing = at(1, 10_000, 100_000, true);
        assert!(worth_telling(None, &playing), "the first timeline");
        assert!(
            !worth_telling(Some(&playing), &at(1, 15_300, 105_000, true)),
            "five seconds on, where the clock says"
        );
        assert!(
            worth_telling(Some(&playing), &at(1, 40_000, 105_000, true)),
            "a seek"
        );
        assert!(
            worth_telling(Some(&playing), &at(1, 15_000, 105_000, false)),
            "a pause"
        );
        assert!(
            worth_telling(Some(&playing), &at(2, 0, 105_000, true)),
            "another song"
        );
        let paused = at(1, 15_000, 105_000, false);
        assert!(
            !worth_telling(Some(&paused), &at(1, 15_000, 120_000, false)),
            "a paused song stays where it was"
        );
    }
}
