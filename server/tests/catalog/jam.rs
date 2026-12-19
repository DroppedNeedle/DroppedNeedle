//! Jams: a host shares a queue with the people they invite. Everyone's
//! rights, where songs go, and what each change tells whom. Every message
//! is held against the answer its sender got, and a page that follows the
//! messages alone against what a fresh read gives.

use std::time::Duration;

use droppedneedle_auth::users::roles::Role;
use droppedneedle_catalog::jam::{
    AppReport, IDLE_MS, JamError, JamService, JamWord, KEPT_PLAYED, LOCK_MS, MAX_HELD, MAX_PEOPLE,
    OBEY_MS, Who,
};
use droppedneedle_catalog::local::store::LocalCatalog;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::events::{
    EventHub, JamSteerAction, PlayQueueChanged, Subscription, UserNotice, new_event_id,
};
use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::common::auth::AuthRig;
use crate::common::{Login, TestApp};

/// 600 library songs, `t1` to `t600`, titled by their number.
pub(super) const LIBRARY: &str = "INSERT INTO local_artists (id, display_name, folded_name, kind, \
     created_at, updated_at) VALUES ('ar', 'Someone', 'someone', 'person', 0, 0); \
     INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, \
     grouping_source, created_at, updated_at) VALUES ('al', 'r', 'g', 'Something', 'something', \
     'ar', 'manual', 0, 0); \
     WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 600) \
     INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, \
     file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, \
     album_title_folded, file_format, ingest_source, imported_at, membership_source, availability) \
     SELECT 't' || i, 'al', 'r', '/m/' || i, i, 'h' || i, 1, 0, 's', i, i, \
     'Something', 'something', 'flac', 'scan', 0, 'automatic', 'indexed' FROM n;";

pub(super) const GONE: (u16, &str) = (409, "That song isn't there any more");
pub(super) const CROWD: (u16, &str) = (409, "A Jam takes 20 people");
pub(super) const PLAYING: (u16, &str) = (409, "That song is playing now");
pub(super) const HOST_ONLY: (u16, &str) = (403, "Only the host can do that");
pub(super) const NOT_THEIRS: (u16, &str) = (403, "You can only take out songs you added");

/// A request below `/api/v3/jam`.
pub(super) type Call = (&'static str, String, Value);

pub(super) fn to(method: &'static str, path: &str, body: Value) -> Call {
    (method, path.to_owned(), body)
}

pub(super) fn starts(tracks: &[String], people: &[&Login]) -> Call {
    let people: Vec<&str> = people.iter().map(|who| who.user_id.as_str()).collect();
    let body = json!({
        "track_ids": tracks, "player": "desk", "position_ms": 1500, "is_playing": true,
        "user_ids": people,
    });
    to("POST", "", body)
}

pub(super) fn asks(people: &[&Login]) -> Call {
    let people: Vec<&str> = people.iter().map(|who| who.user_id.as_str()).collect();
    to("POST", "/invites", json!({"user_ids": people}))
}

pub(super) fn adds(tracks: &[&str]) -> Call {
    to("POST", "/songs", json!({"track_ids": tracks}))
}

pub(super) fn places(songs: &[&Value], after: Option<&Value>) -> Call {
    let body = json!({"song_ids": songs, "after": after});
    to("POST", "/songs/place", body)
}

pub(super) fn takes(songs: &[&Value]) -> Call {
    to("DELETE", "/songs", json!({"song_ids": songs}))
}

/// The host's page `desk` plays `song`.
pub(super) fn plays(song: &Value) -> Call {
    let body = json!({"player": "desk", "song_id": song, "position_ms": 0, "is_playing": true});
    to("PUT", "/playing", body)
}

/// Ask the host's playing device to skip or seek on `song`.
pub(super) fn steers(does: &str, song: &Value, position_ms: Option<i64>) -> Call {
    let mut body = json!({"does": does, "song_id": song});
    if let Some(ms) = position_ms {
        body["position_ms"] = json!(ms);
    }
    to("POST", "/playing/ask", body)
}

/// `call` with `field` of its body set to `value`.
pub(super) fn with(mut call: Call, field: &str, value: Value) -> Call {
    call.2[field] = value;
    call
}

pub(super) fn puts_out(person: &Value) -> Call {
    to("DELETE", &format!("/people/{person}"), Value::Null)
}

pub(super) fn invite_of(jam: &Value) -> String {
    format!("/invites/{}", jam["id"].as_str().expect("id"))
}

pub(super) fn tracks(range: std::ops::RangeInclusive<u32>) -> Vec<String> {
    range.map(|n| format!("t{n}")).collect()
}

/// One request as `who`. The limiter is emptied first: a journey makes far
/// more calls than a person would.
pub(super) async fn ask(app: &TestApp, who: &Login, (method, path, body): Call) -> (u16, Value) {
    app.state().auth.limits.reset();
    let auth = [("authorization", who.authorization.as_str())];
    let body = (!body.is_null()).then_some(body);
    let uri = format!("/api/v3/jam{path}");
    let (status, answer) = app.call(method, &uri, &auth, body).await;
    (status.as_u16(), answer)
}

/// A call that goes through, and its answer.
pub(super) async fn done(app: &TestApp, who: &Login, call: Call) -> Value {
    let said = format!("{call:?}");
    let (status, answer) = ask(app, who, call).await;
    assert!((200..300).contains(&status), "{said}: {status} {answer}");
    answer
}

/// A call that is refused: its status and message.
pub(super) async fn no(app: &TestApp, who: &Login, call: Call) -> (u16, String) {
    let (status, answer) = ask(app, who, call).await;
    let message = answer["error"]["message"].as_str().unwrap_or("");
    (status, message.to_owned())
}

/// What `who` reads.
pub(super) async fn mine(app: &TestApp, who: &Login) -> Value {
    done(app, who, to("GET", "", Value::Null)).await
}

/// An account whose person chose the display name `name`. A new one has
/// not.
pub(super) async fn person(app: &TestApp, name: &str) -> Login {
    let login = app.login_user(&name.to_lowercase()).await;
    app.seed_with(
        "UPDATE auth_users SET display_name = ?2, display_name_chosen = 1 WHERE id = ?1",
        [login.user_id.as_str(), name],
    )
    .await;
    login
}

pub(super) fn ids(jam: &Value, list: &str) -> Vec<Value> {
    jam[list].as_array().expect("a list").clone()
}

/// A Jam as a page shows it: its songs by number, each with whoever of the
/// people added it. A song of someone who is out is nobody's.
fn shown(mut jam: Value) -> Value {
    let people = ids(&jam, "people");
    let songs = jam["songs"].as_array_mut().expect("songs");
    for song in songs.iter_mut() {
        let added_by = song["added_by"].take();
        let there = people.iter().any(|person| person["id"] == added_by);
        song["added_by"] = if there { added_by } else { Value::Null };
    }
    songs.sort_by_key(|song| song["id"].as_i64());
    jam
}

/// One person's event stream.
pub(super) struct Ear<'a> {
    app: &'a TestApp,
    user_id: &'a str,
    stream: Subscription,
}

impl<'a> Ear<'a> {
    pub(super) fn of(app: &'a TestApp, who: &'a Login) -> Self {
        Self {
            app,
            user_id: &who.user_id,
            stream: app.state().events.subscribe(&who.user_id),
        }
    }

    /// What Jams have sent since the last time, oldest first: all there is
    /// before a mark sent here. A change is sent before it is answered, so
    /// there is nothing to wait for.
    pub(super) async fn heard(&mut self) -> Vec<(&'static str, Value)> {
        let mark = new_event_id();
        let notice = UserNotice::PlayQueueChanged(PlayQueueChanged {
            changed_at: 0,
            changed_by: mark.clone(),
        });
        self.app.state().events.notify(self.user_id, notice);
        let mut heard = Vec::new();
        loop {
            let frame = self.stream.next().await.expect("the stream stays open");
            let data: Value = serde_json::from_str(frame.data()).expect("json");
            if data["changed_by"] == mark.as_str() {
                return heard;
            }
            if frame.name().starts_with("jam_") {
                heard.push((frame.name(), data));
            }
        }
    }

    /// The kinds of the notices heard, when that is all there was.
    async fn notices(&mut self) -> Vec<String> {
        let kind = |(name, data): (&str, Value)| {
            assert_eq!(name, "jam_notice", "{data}");
            data["kind"].as_str().expect("a kind").to_owned()
        };
        self.heard().await.into_iter().map(kind).collect()
    }
}

/// A page that reads the Jam once and from then on follows its messages.
pub(super) struct Page<'a> {
    pub(super) who: &'a Login,
    pub(super) ear: Ear<'a>,
    pub(super) held: Value,
}

impl<'a> Page<'a> {
    pub(super) async fn open(app: &'a TestApp, who: &'a Login) -> Self {
        let mut ear = Ear::of(app, who);
        ear.heard().await;
        let held = shown(mine(app, who).await["jam"].take());
        Self { who, ear, held }
    }

    /// The one message since the last is the change that was answered with
    /// `answer`, and taking it as the API says leaves what a read gives.
    pub(super) async fn follows(&mut self, answer: &Value) {
        let heard = self.ear.heard().await;
        assert_eq!(heard, [("jam_changed", answer.clone())]);
        self.takes(answer).await;
    }

    pub(super) async fn takes(&mut self, message: &Value) {
        let before = self.held.clone();
        let revision = before["revision"].as_i64().expect("revision");
        assert_eq!(message["revision"], json!(revision + 1), "no gap");
        for (field, value) in message.as_object().expect("an object") {
            assert!(!value.is_null(), "{field} is absent, never null");
            self.held[field] = value.clone();
        }
        // What was sent has moved. That nothing else did, the read shows.
        let sent = |field: &str| message.get(field).is_some();
        let moved = |field: &str| self.held[field] != before[field];
        let lists = moved("queue") || moved("waiting");
        let song = self.held["playing"]["song_id"] != before["playing"]["song_id"];
        assert_eq!(sent("people"), moved("people") || song, "{message}");
        assert_eq!(
            (sent("queue"), sent("waiting")),
            (lists, lists),
            "{message}"
        );

        let fresh = mine(self.ear.app, self.who).await["jam"].take();
        let (known, added) = (ids(&before, "songs"), ids(message, "songs"));
        let lists = |jam: &Value| [ids(jam, "queue"), ids(jam, "waiting")].concat();
        let (was, listed) = (lists(&before), lists(&self.held));
        let new = listed.iter().filter(|id| !was.contains(id)).count();
        let mut songs = if new > 50 {
            assert!(added.is_empty(), "{new} songs are read, not sent");
            ids(&fresh, "songs")
        } else {
            assert_eq!(added.len(), new, "{message}");
            [known, added].concat()
        };
        songs.retain(|song| listed.contains(&song["id"]));
        self.held["songs"] = Value::Array(songs);
        self.held = shown(self.held.take());
        self.is_right(fresh);
    }

    /// The page holds what a read gives now.
    fn is_right(&self, mut fresh: Value) {
        fresh["now_ms"] = self.held["now_ms"].clone();
        assert_eq!(self.held, shown(fresh));
    }
}

/// The host's page and a member's, both following every change.
pub(super) struct Pages<'a> {
    pub(super) host: Page<'a>,
    pub(super) sam: Page<'a>,
}

impl Pages<'_> {
    /// A change that goes through. Both pages hear exactly its answer.
    pub(super) async fn change(&mut self, who: &Login, call: Call) -> Value {
        let answer = done(self.host.ear.app, who, call).await;
        self.host.follows(&answer).await;
        self.sam.follows(&answer).await;
        answer
    }

    /// A call that is refused, changes nothing and tells nobody.
    pub(super) async fn refuse(&mut self, who: &Login, call: Call, (status, message): (u16, &str)) {
        let said = format!("{call:?}");
        let app = self.host.ear.app;
        let answer = no(app, who, call).await;
        assert_eq!(answer, (status, message.to_owned()), "{said}");
        assert_eq!(self.host.ear.heard().await, [], "{said}");
        self.host
            .is_right(mine(app, self.host.who).await["jam"].take());
    }

    /// The titles in play order, or of those waiting.
    pub(super) fn titles(&self, list: &str) -> Vec<String> {
        let songs = ids(&self.host.held, "songs");
        let title = |id: &Value| {
            let song = songs.iter().find(|song| song["id"] == *id);
            let title = song.and_then(|song| song["track"]["title"].as_str());
            title.unwrap_or("gone").to_owned()
        };
        ids(&self.host.held, list).iter().map(title).collect()
    }

    /// The number of the newest song titled `title`.
    fn song(&self, title: &str) -> Value {
        let songs = ids(&self.host.held, "songs");
        let mut songs = songs.iter().rev();
        let song = songs.find(|song| song["track"]["title"] == title);
        song.unwrap_or_else(|| panic!("no song {title}"))["id"].clone()
    }
}

#[tokio::test]
async fn a_jam_is_shared_with_the_people_invited_and_tells_each_change() {
    let app = TestApp::start("jam").await;
    app.seed(LIBRARY).await;
    let (ada, sam) = (person(&app, "Ada").await, person(&app, "Sam").await);
    let (alex, kim) = (person(&app, "Alex").await, person(&app, "Kim").await);
    let nameless = app.login_user("nameless").await;
    let admin = Login {
        user_id: String::new(),
        authorization: app.login_admin().await,
    };
    let mut ada_ear = Ear::of(&app, &ada);
    let mut sam_ear = Ear::of(&app, &sam);
    let mut alex_ear = Ear::of(&app, &alex);

    // What cannot start one leaves nothing behind.
    let one = || starts(&tracks(1..=1), &[]);
    let no_song = (400, "Play a song from your library first");
    let no_name = (400, "You can only invite people who chose a display name");
    for (field, value, refusal) in [
        ("track_ids", json!(["nope", "t1"]), no_song),
        ("track_ids", json!([]), no_song),
        (
            "track_ids",
            json!(vec!["t1"; 501]),
            (409, "The Jam is full (500 songs)"),
        ),
        ("user_ids", json!([nameless.user_id]), no_name),
        ("user_ids", json!(["nobody"]), no_name),
        ("user_ids", json!(vec![&sam.user_id; MAX_PEOPLE + 1]), CROWD),
    ] {
        let answer = no(&app, &ada, with(one(), field, value)).await;
        assert_eq!(answer, (refusal.0, refusal.1.to_owned()));
    }
    let nothing = json!({"jam": null, "invites": []});
    assert_eq!(mine(&app, &ada).await, nothing);

    // The first song plays. One that is not in the library stays out.
    let queue = ["t1", "t2", "nope", "t3", "t4"].map(str::to_owned);
    let jam = done(&app, &ada, starts(&queue, &[&sam, &alex])).await;
    let in_one = (409, "Leave your Jam first".to_owned());
    assert_eq!(no(&app, &ada, one()).await, in_one);
    let queue = ids(&jam, "queue");
    assert_eq!((queue.len(), ids(&jam, "songs").len()), (4, 4));
    let people = ids(&jam, "people");
    let person = |at: usize, who: &Login, name: &str, state: &str| {
        json!({
            "id": people[at]["id"], "user_id": who.user_id, "name": name, "state": state,
            "host": at == 0,
        })
    };
    let expected = json!({
        "id": jam["id"], "revision": 1, "now_ms": jam["now_ms"], "expires_at": jam["expires_at"],
        "name": "Ada's Jam", "songs_wait": true, "members_steer": false,
        "playing": {
            "player": "desk", "song_id": queue[0], "position_ms": 1500,
            "at_ms": jam["playing"]["at_ms"], "is_playing": true,
        },
        "people": [
            person(0, &ada, "Ada", "joined"),
            person(1, &sam, "Sam", "invited"),
            person(2, &alex, "Alex", "invited"),
        ],
        "queue": queue, "waiting": [], "songs": jam["songs"],
    });
    assert_eq!(jam, expected);
    // The host's other pages hear all of it, the people asked of the invite.
    let heard = ada_ear.heard().await;
    assert_eq!(heard.len(), 1, "{heard:?}");
    let mut whole = heard[0].1.clone();
    whole["now_ms"] = jam["now_ms"].clone();
    assert_eq!(whole, jam);
    let invite = json!({"jam_id": jam["id"], "name": "Ada's Jam", "host_name": "Ada"});
    for ear in [&mut sam_ear, &mut alex_ear] {
        let heard = ear.heard().await;
        let mut told = invite.clone();
        told["event_id"] = heard[0].1["event_id"].clone();
        told["kind"] = json!("invited");
        assert_eq!(heard, [("jam_notice", told)]);
    }

    // Someone asked sees the name and whose it is. A stranger and an admin
    // see nothing. None of them can do anything else.
    let everything = |song: &Value, person: &Value| {
        [
            to("PATCH", "", json!({"name": "Mine"})),
            asks(&[&kim]),
            puts_out(person),
            places(&[song], None),
            plays(song),
            steers("next", song, None),
            with(adds(&["t9"]), "next", json!(true)),
            takes(&[song]),
            adds(&["t9"]),
            to("DELETE", "", Value::Null),
        ]
    };
    for (who, invites) in [
        (&sam, json!([invite])),
        (&kim, json!([])),
        (&admin, json!([])),
    ] {
        assert_eq!(
            mine(&app, who).await,
            json!({"jam": null, "invites": invites})
        );
        for call in everything(&queue[1], &people[2]["id"]) {
            let said = format!("{call:?}");
            assert_eq!(no(&app, who, call).await.0, 404, "{said}");
        }
    }
    let joins = |jam: &Value| to("POST", &invite_of(jam), Value::Null);
    let declines = |jam: &Value| to("DELETE", &invite_of(jam), Value::Null);
    assert_eq!(no(&app, &kim, joins(&jam)).await.0, 404, "not invited");
    assert_eq!(no(&app, &kim, declines(&jam)).await.0, 404, "not invited");

    // Joining answers the whole Jam, and nobody is in two.
    let mut host = Page::open(&app, &ada).await;
    assert_eq!(host.held["revision"], json!(1), "no refusal changed it");
    // Someone whose library is restricted starts one only with songs they
    // may play.
    let restrict = "UPDATE auth_users SET library_mode = ?2, adds_need_approval = 1 WHERE id = ?1";
    let unplayable = (400, "Only songs you can play can go in a Jam");
    app.seed_with(restrict, [kim.user_id.as_str(), "own"]).await;
    let refused = no(&app, &kim, starts(&tracks(1..=3), &[&sam])).await;
    assert_eq!(refused, (unplayable.0, unplayable.1.to_owned()));
    app.seed_with(restrict, [kim.user_id.as_str(), "whole"])
        .await;
    let other = done(&app, &kim, starts(&tracks(1..=3), &[&sam])).await;
    sam_ear.heard().await;
    let joined = done(&app, &sam, joins(&jam)).await;
    let heard = host.ear.heard().await;
    assert_eq!(sam_ear.heard().await, heard, "nothing from before");
    assert_eq!(heard.len(), 1, "{heard:?}");
    host.takes(&heard[0].1).await;
    host.is_right(joined);
    assert_eq!(no(&app, &sam, joins(&other)).await, in_one);
    assert_eq!(no(&app, &sam, joins(&jam)).await.0, 404, "used once");
    done(&app, &alex, declines(&jam)).await;
    let heard = host.ear.heard().await;
    host.takes(&heard[0].1).await;
    assert_eq!(ids(&host.held, "people").len(), 2);
    assert_eq!(alex_ear.notices().await, ["out"], "their other pages");
    assert_eq!(mine(&app, &alex).await, nothing);
    let sam_page = Page::open(&app, &sam).await;
    let mut pages = Pages {
        host,
        sam: sam_page,
    };

    // Someone who joined reads all of it, adds, takes out their own and
    // leaves. The rest is the host's.
    for call in everything(&queue[1], &people[0]["id"]).into_iter().take(7) {
        pages.refuse(&sam, call, HOST_ONLY).await;
    }
    pages.refuse(&sam, takes(&[&queue[1]]), NOT_THEIRS).await;

    // A Jam takes 20 people, those only asked included.
    app.seed(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 19) \
         INSERT INTO auth_users (id, display_name, display_name_chosen, created_at) \
         SELECT 'p' || i, 'P' || i, 1, 1 FROM n",
    )
    .await;
    let crowd: Vec<String> = (1..=19).map(|n| format!("p{n}")).collect();
    let crowd = with(asks(&[]), "user_ids", json!(crowd));
    pages.refuse(&ada, crowd, CROWD).await;
    // Nor is a list gone through that is longer than any a Jam can need,
    // also when it names the same one over and over.
    let long = with(
        asks(&[]),
        "user_ids",
        json!(vec![&sam.user_id; MAX_PEOPLE + 1]),
    );
    pages.refuse(&ada, long, CROWD).await;
    let long = vec![&queue[1]; MAX_HELD + 1];
    for call in [places(&long, None), takes(&long)] {
        let too_long = (400, "A Jam holds 520 songs at most");
        pages.refuse(&ada, call, too_long).await;
    }

    // Only what plays goes in: no excluded song and none nobody has. A
    // replaced one goes in as the one that took its place, ALAC by its
    // codec.
    app.seed(
        "UPDATE local_tracks SET availability = 'excluded' WHERE id = 't590'; \
         UPDATE local_tracks SET availability = 'missing' WHERE id = 't591'; \
         INSERT INTO local_track_aliases (alias, local_track_id, created_at) \
         VALUES ('t591', 't592', 1); \
         UPDATE local_tracks SET file_format = 'm4a', bit_depth = 16 WHERE id = 't592';",
    )
    .await;
    let not_ours = (400, "Only songs in your library can go in a Jam");
    pages.refuse(&sam, adds(&["t590", "nope"]), not_ours).await;
    // Someone whose library is restricted adds only what they may play: a
    // song queued already, or one of an album approved into their library.
    app.seed_with(restrict, [sam.user_id.as_str(), "own"]).await;
    pages.refuse(&sam, adds(&["t5"]), unplayable).await;
    let approve = "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES (?1, 'al', 'added', 1)";
    app.seed_with(approve, [sam.user_id.as_str()]).await;
    let asked = pages.change(&sam, adds(&["t591", "t590", "t5"])).await;
    let track = &asked["songs"][0]["track"];
    assert_eq!(
        (&track["id"], &track["format"]),
        (&json!("t592"), &json!("alac"))
    );

    // Songs from anyone but the host wait, then take their turn.
    assert_eq!(pages.titles("waiting"), ["592", "5"]);
    let five = pages.song("5");
    pages.change(&ada, places(&[&five], None)).await;
    assert_eq!(pages.titles("queue"), ["1", "5", "2", "3", "4"]);
    assert_eq!(pages.titles("waiting"), ["592"]);

    // The line. The same song moves nothing and is kept as it was sent.
    let pause = with(plays(&queue[0]), "position_ms", json!(9000));
    let mut pause = with(pause, "is_playing", json!(false));
    let paused = pages.change(&ada, pause.clone()).await;
    let at_ms = |jam: &Value| jam["playing"]["at_ms"].as_i64().expect("a time");
    assert!((at_ms(&jam)..=paused["now_ms"].as_i64().expect("a time")).contains(&at_ms(&paused)));
    pause.2["at_ms"] = json!(at_ms(&paused));
    assert_eq!(paused["playing"], pause.2);
    // A page that says when it was so is believed, unless its clock is far
    // off. Its crossfade goes along, and is gone with the next word.
    let fade = json!({"seconds": 6, "smart": true, "inside_albums": false});
    let stamp = |at_ms: i64| with(plays(&queue[0]), "at_ms", json!(at_ms));
    let said_at = at_ms(&paused) - 400;
    let stamped = with(stamp(said_at), "fade", fade.clone());
    let stamped = pages.change(&ada, stamped).await;
    assert_eq!(at_ms(&stamped), said_at);
    assert_eq!(stamped["playing"]["fade"], fade);
    let far_off = pages.change(&ada, stamp(said_at - 3_600_000)).await;
    assert!(at_ms(&far_off) > said_at, "{far_off}");
    assert_eq!(far_off["playing"].get("fade"), None);
    for seconds in [-1, 13] {
        let fade = json!({"seconds": seconds, "smart": true, "inside_albums": false});
        let no_fade = (400, "A crossfade is 0 to 12 seconds");
        let call = with(plays(&queue[0]), "fade", fade);
        pages.refuse(&ada, call, no_fade).await;
    }
    // Another page has to take it, and is the one that plays from then on.
    let phone = |take: bool| {
        let call = with(plays(&queue[0]), "player", json!("phone"));
        with(call, "take", json!(take))
    };
    let elsewhere = (409, "Playing on another device or tab now");
    pages.refuse(&ada, phone(false), elsewhere).await;
    let (_, refusal) = ask(&app, &ada, phone(false)).await;
    assert_eq!(refusal["error"]["code"], json!("JAM_PLAYS_ELSEWHERE"));
    pages.change(&ada, phone(true)).await;
    pages.refuse(&ada, plays(&queue[0]), elsewhere).await;
    pages
        .change(&ada, with(plays(&queue[0]), "take", json!(true)))
        .await;
    // Only a song with a place in this Jam can play.
    for song in [&pages.song("592"), &json!(999_999), &other["queue"][0]] {
        pages.refuse(&ada, plays(song), GONE).await;
    }
    let no_spot = (400, "A spot in a song is 0 to a week in");
    let no_player = (
        400,
        "A player's id is 1 to 64 letters, digits, dashes or underscores",
    );
    for (field, value, refusal) in [
        ("position_ms", json!(-1), no_spot),
        ("position_ms", json!(7 * 24 * 3600 * 1000 + 1), no_spot),
        ("player", json!(""), no_player),
        ("player", json!("a b"), no_player),
        ("player", json!("x".repeat(65)), no_player),
    ] {
        pages
            .refuse(&ada, with(plays(&queue[0]), field, value), refusal)
            .await;
    }

    // The host goes past Sam's song, and it comes next. Back and on again,
    // it was heard and stays where it is. Everyone also hears of the name
    // Sam has saved meanwhile.
    let auth = [("authorization", sam.authorization.as_str())];
    let name = Some(json!({"display_name": "Samuel"}));
    let (status, answer) = app.call("PATCH", "/api/v3/me", &auth, name).await;
    assert_eq!(status.as_u16(), 200, "{answer}");
    pages.change(&ada, plays(&queue[1])).await;
    assert_eq!(pages.host.held["people"][1]["name"], json!("Samuel"));
    assert_eq!(pages.titles("queue"), ["1", "2", "5", "3", "4"]);
    for song in [&five, &queue[0], &queue[2]] {
        pages.change(&ada, plays(song)).await;
        assert_eq!(pages.titles("queue"), ["1", "2", "5", "3", "4"]);
    }

    // The host moves a song, which lets it in, and adds: last, or next.
    let (late, four) = (pages.song("592"), pages.song("4"));
    pages.change(&ada, places(&[&late], Some(&four))).await;
    pages.change(&ada, adds(&["t6", "t6"])).await;
    pages
        .change(&ada, with(adds(&["t7"]), "next", json!(true)))
        .await;
    let order = ["1", "2", "5", "3", "7", "4", "592", "6", "6"];
    assert_eq!(pages.titles("queue"), order);
    let nobody = json!(999_999);
    for (call, refusal) in [
        (places(&[&queue[2]], None), PLAYING),
        (places(&[&four, &nobody], None), GONE),
        (places(&[&four], Some(&nobody)), GONE),
        (
            places(&[&four], Some(&four)),
            (400, "A song can't go after itself"),
        ),
        (places(&[], None), (400, "Name at least one song")),
    ] {
        pages.refuse(&ada, call, refusal).await;
    }

    // Member steering: off at first (host's other device can still ask), then
    // on: members move upcoming songs (never waiting or already-played) and
    // write wishes that survive in-flight words until answered or moot.
    let line_song = queue[2].clone();
    let host_ask = pages.change(&ada, steers("next", &line_song, None)).await;
    let host_asked_at = host_ask["playing"]["asked"]["at_ms"]
        .as_i64()
        .expect("asked at_ms");
    let cleared = pages
        .change(
            &ada,
            with(plays(&line_song), "answered_at_ms", json!(host_asked_at)),
        )
        .await;
    assert_eq!(cleared["playing"].get("asked"), None);

    // Waiting song of Sam's, while songs_wait is still on.
    pages.change(&sam, adds(&["t15"])).await;
    let waiting_15 = pages.song("15");
    let seven = pages.song("7");
    let settings = |body: Value| to("PATCH", "", body);
    pages
        .change(&ada, settings(json!({"members_steer": true})))
        .await;
    assert_eq!(pages.host.held["members_steer"], json!(true));

    // Member can reorder upcoming songs, but never let in waiting songs
    // (alone or mixed) or pull already-played songs before the line.
    pages.change(&sam, places(&[&four], Some(&line_song))).await;
    assert_eq!(
        pages.titles("queue"),
        ["1", "2", "5", "3", "4", "7", "592", "6", "6"]
    );
    pages
        .change(&sam, places(&[&seven], Some(&line_song)))
        .await;
    assert_eq!(pages.titles("queue"), order);
    for call in [
        places(&[&waiting_15], None),
        places(&[&four, &waiting_15], Some(&line_song)),
        places(&[&queue[0]], Some(&line_song)),
    ] {
        pages.refuse(&sam, call, HOST_ONLY).await;
    }

    // Bad positions are refused before writing.
    let no_spot = (400, "A spot in a song is 0 to a week in");
    let seek_only = (400, "Only seek takes a position");
    for (call, refusal) in [
        (steers("seek", &line_song, None), no_spot),
        (steers("seek", &line_song, Some(-1)), no_spot),
        (
            steers("seek", &line_song, Some(7 * 24 * 3600 * 1000 + 1)),
            no_spot,
        ),
        (steers("next", &line_song, Some(0)), seek_only),
        (steers("previous", &line_song, Some(1000)), seek_only),
    ] {
        pages.refuse(&sam, call, refusal).await;
    }

    // Wish survives an in-flight word without matching answered_at_ms, and
    // clears on matching answered_at_ms, song change, pause, take, or switch-off.
    let sought = pages
        .change(&sam, steers("seek", &line_song, Some(12_000)))
        .await;
    let asked_at = sought["playing"]["asked"]["at_ms"].as_i64().expect("at_ms");
    assert_eq!(
        sought["playing"]["asked"],
        json!({"does": "seek", "song_id": line_song, "position_ms": 12_000, "at_ms": asked_at})
    );
    let inflight = pages
        .change(&ada, with(plays(&line_song), "position_ms", json!(5000)))
        .await;
    assert_eq!(
        inflight["playing"]["asked"], sought["playing"]["asked"],
        "in-flight word without answered_at_ms must keep wish"
    );
    let answered = pages
        .change(
            &ada,
            with(
                with(plays(&line_song), "position_ms", json!(12_000)),
                "answered_at_ms",
                json!(asked_at),
            ),
        )
        .await;
    assert_eq!(answered["playing"].get("asked"), None);

    // Song change clears a wish without needing answered_at_ms.
    pages.change(&sam, steers("next", &line_song, None)).await;
    let moved = pages.change(&ada, plays(&seven)).await;
    assert_eq!(moved["playing"].get("asked"), None);
    pages.change(&ada, plays(&line_song)).await;

    // Pause clears a wish, and asking while paused is 409.
    pages
        .change(&sam, steers("previous", &line_song, None))
        .await;
    let paused_line = pages
        .change(&ada, with(plays(&line_song), "is_playing", json!(false)))
        .await;
    assert_eq!(paused_line["playing"].get("asked"), None);
    pages
        .refuse(
            &sam,
            steers("next", &line_song, None),
            (409, "The Jam is paused"),
        )
        .await;
    pages.change(&ada, plays(&line_song)).await;

    // Taking over on another device clears a wish.
    pages.change(&sam, steers("next", &line_song, None)).await;
    let taken = pages
        .change(
            &ada,
            with(
                with(plays(&line_song), "player", json!("phone")),
                "take",
                json!(true),
            ),
        )
        .await;
    assert_eq!(taken["playing"].get("asked"), None);
    pages
        .change(&ada, with(plays(&line_song), "take", json!(true)))
        .await;

    // Turning members_steer off clears any waiting wish and revokes steering.
    pages.change(&sam, steers("next", &line_song, None)).await;
    let off = pages
        .change(&ada, settings(json!({"members_steer": false})))
        .await;
    assert_eq!(off["members_steer"], json!(false));
    assert_eq!(off["playing"].get("asked"), None);
    pages
        .refuse(&sam, steers("next", &line_song, None), HOST_ONLY)
        .await;
    pages
        .refuse(&sam, places(&[&four], Some(&line_song)), HOST_ONLY)
        .await;
    pages.change(&sam, takes(&[&waiting_15])).await;

    // Taking out: Sam his own, nobody the one playing.
    pages.refuse(&sam, takes(&[&late, &four]), NOT_THEIRS).await;
    pages.change(&sam, takes(&[&late, &nobody])).await;
    pages.refuse(&ada, takes(&[&queue[2]]), PLAYING).await;
    pages.refuse(&ada, takes(&[&nobody]), GONE).await;

    // Settings. Songs waiting already go on waiting, new ones do not.
    pages.change(&sam, adds(&["t8"])).await;
    let open = json!({"name": "  Road trip ", "songs_wait": false});
    pages.change(&ada, settings(open)).await;
    let held = &pages.host.held;
    assert_eq!(
        (&held["name"], &held["songs_wait"]),
        (&json!("Road trip"), &json!(false))
    );
    for name in [" ".to_owned(), "x".repeat(81)] {
        let bad = (400, "A Jam's name is 1 to 80 letters");
        pages
            .refuse(&ada, settings(json!({"name": name})), bad)
            .await;
    }
    pages.change(&sam, adds(&["t9", "t10"])).await;
    assert_eq!(pages.titles("waiting"), ["8"]);

    // The host takes out any. The one playing is named with them and stays.
    let clear = ["7", "4", "6", "9", "10"].map(|title| pages.song(title));
    let clear: Vec<&Value> = clear.iter().chain([&queue[2]]).collect();
    pages.change(&ada, takes(&clear)).await;

    // The song playing loses its file. It keeps its place with no details,
    // and requests still come right after it. One that was replaced is
    // shown as the one that took its place.
    app.seed(
        "UPDATE local_tracks SET availability = 'missing' WHERE id IN ('t2', 't3'); \
         INSERT INTO local_track_aliases (alias, local_track_id, created_at) \
         VALUES ('t2', 't593', 1);",
    )
    .await;
    pages.host = Page::open(&app, &ada).await;
    pages.sam = Page::open(&app, &sam).await;
    pages.change(&sam, adds(&["t11"])).await;
    assert_eq!(pages.titles("queue"), ["1", "593", "5", "gone", "11", "6"]);

    // Past 50 new songs the message only names them.
    for (range, sent) in [(20..=70, 0), (71..=120, 50)] {
        let range = tracks(range);
        let range: Vec<&str> = range.iter().map(String::as_str).collect();
        let big = pages.change(&ada, adds(&range)).await;
        assert_eq!(ids(&big, "songs").len(), sent);
    }

    // Out: what waits goes along, what has a place stays with no name and
    // keeps its turn, and the notice is the last thing Sam hears.
    let end = (409, "End the Jam instead");
    pages.refuse(&ada, puts_out(&people[0]["id"]), end).await;
    let gone = (409, "They aren't in the Jam any more");
    pages.refuse(&ada, puts_out(&people[2]["id"]), gone).await;
    let out = done(&app, &ada, puts_out(&people[1]["id"])).await;
    pages.host.follows(&out).await;
    assert_eq!(pages.titles("waiting"), [""; 0]);
    let songs = mine(&app, &ada).await["jam"]["songs"].take();
    let songs = songs.as_array().expect("songs");
    let eleven = songs.iter().find(|song| song["track"]["title"] == "11");
    assert_eq!(eleven.expect("song 11").get("added_by"), None);
    let asked = done(&app, &ada, asks(&[&alex, &sam, &ada])).await;
    pages.host.follows(&asked).await;
    assert_eq!(pages.sam.ear.notices().await, ["out", "invited"]);
    assert_eq!(mine(&app, &sam).await["jam"], Value::Null);
    assert_eq!(no(&app, &sam, adds(&["t1"])).await.0, 404);
    done(&app, &alex, joins(&jam)).await;
    let heard = pages.host.ear.heard().await;
    pages.host.takes(&heard[0].1).await;
    let added = done(&app, &alex, adds(&["t12"])).await;
    pages.host.follows(&added).await;
    assert_eq!(
        pages.titles("queue")[..6],
        ["1", "593", "5", "gone", "11", "12"]
    );

    // An invite taken back is told to whom it was for, and leaves the other one.
    let people = ids(&pages.host.held, "people");
    let asked = people.iter().find(|person| person["state"] == "invited");
    let out = done(&app, &ada, puts_out(&asked.expect("Sam")["id"])).await;
    pages.host.follows(&out).await;
    assert_eq!(pages.sam.ear.notices().await, ["out"]);
    let left = mine(&app, &sam).await["invites"].take();
    assert_eq!(
        left,
        json!([{"jam_id": other["id"], "name": "Kim's Jam", "host_name": "Kim"}])
    );

    // Alex leaves. A host who leaves ends it, for everyone in it or asked to it.
    let leaves = || to("DELETE", "", Value::Null);
    alex_ear.heard().await;
    done(&app, &alex, leaves()).await;
    assert_eq!(alex_ear.notices().await, ["out"]);
    let heard = pages.host.ear.heard().await;
    pages.host.takes(&heard[0].1).await;
    done(&app, &sam, joins(&other)).await;
    pages.sam.ear.heard().await;
    done(&app, &kim, asks(&[&alex])).await;
    pages.sam.ear.heard().await;
    done(&app, &kim, leaves()).await;
    assert_eq!(pages.sam.ear.notices().await, ["ended"]);
    assert_eq!(alex_ear.notices().await, ["invited", "ended"]);
    done(&app, &ada, leaves()).await;
    assert_eq!(pages.host.ear.notices().await, ["ended"], "the other pages");
    assert_eq!(mine(&app, &ada).await, nothing);

    // A host who chose no name: nobody is shown the one they sign in with.
    let quiet = done(&app, &nameless, starts(&tracks(4..=503), &[])).await;
    let shown_name = &quiet["people"][0]["name"];
    assert_eq!(
        (&quiet["name"], shown_name),
        (&json!("Jam"), &json!("No display name"))
    );

    // 500 to play is full, and what was played does not count. Once another
    // song is added, the last 20 of those stay.
    let full = (409, "The Jam is full (500 songs)".to_owned());
    assert_eq!(no(&app, &nameless, adds(&["t504"])).await, full);
    let queue = ids(&quiet, "queue");
    done(&app, &nameless, plays(&queue[60])).await;
    let added = done(&app, &nameless, adds(&["t504"])).await;
    let left = ids(&added, "queue");
    assert_eq!(left[..left.len() - 1], queue[60 - KEPT_PLAYED..]);
    done(&app, &nameless, leaves()).await;
    let count = "SELECT (SELECT COUNT(*) FROM catalog_jams) + (SELECT COUNT(*) FROM \
                 catalog_jam_songs) + (SELECT COUNT(*) FROM catalog_jam_people)";
    let rows = app.db().query_row(count, [], |row| row.get::<_, i64>(0));
    assert_eq!(rows.expect("count"), 0, "a Jam that ended leaves nothing");
    app.stop().await;
}

/// Changes that land together are told one by one in the order they landed,
/// and one that lands after whoever asked has hung up is told too.
#[tokio::test]
async fn changes_at_once_are_told_in_order_also_when_a_phone_hangs_up() {
    let app = TestApp::start("jam-at-once").await;
    app.seed(LIBRARY).await;
    let (ada, sam) = (person(&app, "Ada").await, person(&app, "Sam").await);
    let alex = person(&app, "Alex").await;

    // Two starts by one host: one Jam.
    let start = || ask(&app, &ada, starts(&tracks(1..=2), &[&sam, &alex]));
    let (one, two) = tokio::join!(start(), start());
    let mut statuses = [one.0, two.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409], "{one:?} {two:?}");
    let jam = mine(&app, &ada).await["jam"].take();
    for who in [&sam, &alex] {
        done(&app, who, to("POST", &invite_of(&jam), Value::Null)).await;
    }
    done(&app, &ada, to("PATCH", "", json!({"songs_wait": false}))).await;

    let mut page = Page::open(&app, &alex).await;
    let ten = |who, from: u32| {
        let app = &app;
        let add = move |n: u32| async move { done(app, who, adds(&[&format!("t{n}")])).await };
        join_all((from..from + 10).map(add))
    };
    tokio::join!(ten(&ada, 10), ten(&sam, 30));
    let heard = page.ear.heard().await;
    let revisions: Vec<i64> = heard
        .iter()
        .filter_map(|(_, m)| m["revision"].as_i64())
        .collect();
    let first = page.held["revision"].as_i64().expect("revision") + 1;
    assert_eq!(revisions, (first..first + 20).collect::<Vec<_>>());
    let last = &heard[19].1;
    let fresh = mine(&app, &alex).await["jam"].take();
    assert_eq!(ids(&fresh, "queue").len(), 22);
    for field in ["revision", "queue", "waiting", "playing"] {
        assert_eq!(last[field], fresh[field], "the last message is the Jam");
    }

    // Sam adds a song, and his phone hangs up while the write waits for its
    // turn. On a busy host it may not have got that far, so it tries again
    // with more time.
    page.held = shown(fresh);
    for patience in [200, 2_000, 20_000] {
        let (entered, inside) = tokio::sync::oneshot::channel();
        let (let_go, release) = std::sync::mpsc::channel::<()>();
        let db = app.state().library.db.clone();
        let holder = tokio::spawn(async move {
            db.write(Lane::Background, "brief-hold", move |_| {
                let _ = entered.send(());
                let _ = release.recv();
                Ok::<_, DbError>(())
            })
            .await
        });
        inside.await.expect("the lane is held");
        let add = ask(&app, &sam, adds(&["t50"]));
        let hung_up = tokio::time::timeout(Duration::from_millis(patience), add).await;
        assert!(hung_up.is_err(), "the write waits behind the held lane");
        drop(let_go);
        holder.await.expect("held").expect("the hold commits");
        // A write of our own has its turn after whatever waited.
        app.seed("SELECT 1").await;
        let revision = mine(&app, &alex).await["jam"]["revision"].take();
        if revision != page.held["revision"] {
            break;
        }
    }
    let heard = page.ear.heard().await;
    assert_eq!(
        heard.len(),
        1,
        "the song landed, and that is told: {heard:?}"
    );
    assert_eq!(heard[0].1["songs"][0]["track"]["id"], json!("t50"));
    page.takes(&heard[0].1).await;
    app.stop().await;
}

/// A Jam goes 8 hours after its last change, and from then on holds nobody.
#[tokio::test]
async fn a_jam_goes_8_hours_after_its_last_change() {
    let rig = AuthRig::new("jam").await;
    let db = rig.platform.db.clone();
    for name in ["ada", "sam", "kim"] {
        rig.seed_user(name, Role::User).await;
    }
    db.write(Lane::Foreground, "test.seed", |tx| {
        tx.execute_batch(LIBRARY)?;
        tx.execute_batch("UPDATE auth_users SET display_name_chosen = 1")?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("seeds");
    let jams = JamService::new(&rig.platform, LocalCatalog::new(db.clone()));
    let word = || JamWord {
        player: "desk".to_owned(),
        position_ms: 0,
        is_playing: true,
        at_ms: None,
        fade: None,
        answered_at_ms: None,
    };
    let start = |host: &'static str, range| {
        let (jams, tracks) = (&jams, tracks(range));
        async move {
            let people = vec!["user-sam".to_owned()];
            let jam = jams.start(host, &tracks, word(), people).await;
            jam.expect("starts")
        }
    };
    let old = start("user-ada", 1..=2).await;
    jams.join("user-sam", &old.id).await.expect("joins");

    // A change puts the end off.
    rig.clock().advance(IDLE_MS - 1);
    let next = old.queue.as_ref().expect("queue")[1];
    let said = jams.playing("user-ada", next, word(), false).await;
    let said = said.expect("a word just in time");
    rig.clock().advance(IDLE_MS - 1);
    let kept = jams.mine("user-sam").await.expect("reads").jam;
    assert_eq!(kept.expect("still there").revision, said.revision);

    // Over, it reads as gone.
    let new = start("user-kim", 3..=4).await;
    rig.clock().advance(1);
    let gone = jams.mine("user-sam").await.expect("reads");
    assert_eq!((gone.jam, gone.invites.len()), (None, 1));
    let late = jams.playing("user-ada", next, word(), false).await;
    assert!(matches!(late, Err(JamError::NotFound)), "{late:?}");

    // Its rows are there still. Sam, whom they say is in it, joins another
    // all the same, and a host whose Jam is over starts again.
    jams.join("user-sam", &new.id).await.expect("joins");
    rig.clock().advance(IDLE_MS);
    let again = start("user-kim", 5..=6).await;
    let late = jams.join("user-sam", &new.id).await;
    assert!(matches!(late, Err(JamError::NotFound)), "{late:?}");
    jams.join("user-sam", &again.id).await.expect("joins");
}

/// Steering windows (5 s lock, 8 s obey), overwritten wishes, guests never
/// steering, and app-hosted refusal.
#[tokio::test]
async fn jam_steer_windows_guests_and_apps() {
    let rig = AuthRig::new("jam-steer-clock").await;
    let db = rig.platform.db.clone();
    for name in ["ada", "sam"] {
        rig.seed_user(name, Role::Admin).await;
    }
    db.write(Lane::Foreground, "test.seed", |tx| {
        tx.execute_batch(LIBRARY)?;
        tx.execute_batch("UPDATE auth_users SET display_name_chosen = 1")?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("seeds");
    let jams = JamService::new(&rig.platform, LocalCatalog::new(db.clone()));
    let word = |answered_at_ms| JamWord {
        player: "desk".to_owned(),
        position_ms: 0,
        is_playing: true,
        at_ms: None,
        fade: None,
        answered_at_ms,
    };
    let started = jams
        .start(
            "user-ada",
            &tracks(1..=3),
            word(None),
            vec!["user-sam".to_owned()],
        )
        .await
        .expect("starts");
    jams.join("user-sam", &started.id).await.expect("joins");
    jams.settings("user-ada", None, None, Some(true))
        .await
        .expect("steer on");
    let queue = started.queue.expect("queue");
    let (s0, s1, s2) = (queue[0], queue[1], queue[2]);
    let sam = Who::Account("user-sam".to_owned());

    let mut host_stream = rig.platform.events.subscribe("user-ada");
    async fn drain(events: &EventHub, stream: &mut Subscription) -> usize {
        let mark = new_event_id();
        events.notify(
            "user-ada",
            UserNotice::PlayQueueChanged(PlayQueueChanged {
                changed_at: 0,
                changed_by: mark.clone(),
            }),
        );
        let mut count = 0;
        loop {
            let frame = stream.next().await.expect("open");
            let data: Value = serde_json::from_str(frame.data()).expect("json");
            if data["changed_by"] == mark.as_str() {
                return count;
            }
            if frame.name() == "jam_changed" {
                count += 1;
            }
        }
    }
    drain(&rig.platform.events, &mut host_stream).await;

    // Another song on the line: no-op, same revision, no message, expires_at kept.
    let before = jams.mine("user-ada").await.unwrap().jam.unwrap();
    rig.clock().advance(1_000);
    let noop = jams
        .ask(sam.clone(), JamSteerAction::Next, s1, None)
        .await
        .expect("noop");
    assert_eq!(noop.revision, before.revision);
    assert_eq!(noop.expires_at, before.expires_at);
    assert_eq!(noop.playing.asked, None);
    assert_eq!(drain(&rig.platform.events, &mut host_stream).await, 0);

    // First wish writes asked, advances revision and expires_at, sends 1 message.
    let first = jams
        .ask(sam.clone(), JamSteerAction::Next, s0, None)
        .await
        .expect("first");
    let first_at = first.playing.asked.as_ref().expect("asked").at_ms;
    assert_eq!(first.revision, before.revision + 1);
    assert!(first.expires_at > before.expires_at);
    assert_eq!(drain(&rig.platform.events, &mut host_stream).await, 1);

    // Within 5 s (LOCK_MS - 1): no-op.
    rig.clock().advance(LOCK_MS - 1);
    let locked = jams
        .ask(sam.clone(), JamSteerAction::Previous, s0, None)
        .await
        .expect("locked");
    assert_eq!(locked.revision, first.revision);
    assert_eq!(locked.expires_at, first.expires_at);
    assert_eq!(locked.playing.asked, first.playing.asked);
    assert_eq!(drain(&rig.platform.events, &mut host_stream).await, 0);

    // At 5 s (LOCK_MS): overwrites with fresh at_ms and sends 1 message.
    rig.clock().advance(1);
    let second = jams
        .ask(sam.clone(), JamSteerAction::Seek, s0, Some(30_000))
        .await
        .expect("second");
    let second_at = second.playing.asked.as_ref().expect("asked").at_ms;
    assert_eq!(second.revision, first.revision + 1);
    assert_eq!(second_at, first_at + LOCK_MS);
    assert_eq!(drain(&rig.platform.events, &mut host_stream).await, 1);

    // Late word answering the first wish (old answered_at_ms) keeps the newer wish.
    let stale_ack = jams
        .playing("user-ada", s0, word(Some(first_at)), false)
        .await
        .expect("stale ack");
    assert_eq!(stale_ack.playing.asked, second.playing.asked);

    // Under 8 s (OBEY_MS - 1) from second_at: word without ack still keeps it.
    rig.clock().advance(OBEY_MS - 1);
    let kept = jams
        .playing("user-ada", s0, word(None), false)
        .await
        .expect("kept");
    assert_eq!(kept.playing.asked, second.playing.asked);

    // At 8 s (OBEY_MS): word drops the expired wish.
    rig.clock().advance(1);
    let dropped = jams
        .playing("user-ada", s0, word(None), false)
        .await
        .expect("dropped");
    assert_eq!(dropped.playing.asked, None);

    // Guests never steer, even with members_steer on.
    let door = jams
        .open_guest_door("user-ada")
        .await
        .expect("door")
        .door
        .expect("open");
    let guest = jams
        .knock(&started.id, &door, true, "Pat", "tok-steer")
        .await
        .expect("guest joins");
    let guest_who = Who::Guest(guest.person_id);
    for err in [
        jams.ask(guest_who.clone(), JamSteerAction::Next, s0, None)
            .await
            .unwrap_err(),
        jams.place(guest_who, vec![s2], Some(s0)).await.unwrap_err(),
    ] {
        assert!(
            matches!(err, JamError::NotAllowed("Only the host can do that")),
            "{err:?}"
        );
    }

    // While an app plays the Jam, ask returns 409 Conflict.
    jams.to_come("user-ada", "Feishin").await.expect("open app");
    jams.playing(
        "user-ada",
        s0,
        JamWord {
            is_playing: false,
            ..word(None)
        },
        false,
    )
    .await
    .expect("pause web");
    jams.app_plays(
        "user-ada",
        "Feishin",
        AppReport {
            track_id: "t1".to_owned(),
            position_ms: Some(1_000),
            playing: true,
        },
    )
    .await
    .expect("app takes");
    let app_refused = jams
        .ask(sam, JamSteerAction::Next, s0, None)
        .await
        .unwrap_err();
    assert!(
        matches!(
            app_refused,
            JamError::Conflict("The host is playing from an app")
        ),
        "{app_refused:?}"
    );
}
