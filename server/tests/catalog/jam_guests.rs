//! Guests in a Jam: the same add/remove rules as members, the caps of 5,
//! 100 and 50 (with 20 accounts alongside 50 guests), messages that match a
//! fresh read, Turn off and removals, idle expiry, and the 100-miss counter
//! and waiting door.

use droppedneedle_auth::users::roles::Role;
use droppedneedle_catalog::jam::{
    JamError, JamService, JamWord, MAX_DOOR, MAX_GUEST_MISSES, MAX_GUEST_SONGS, MAX_GUESTS, Who,
};
use droppedneedle_catalog::local::store::LocalCatalog;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::events::JamPersonState;
use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::common::TestApp;
use crate::common::auth::AuthRig;
use crate::jam::{
    CROWD, HOST_ONLY, LIBRARY, Page, Pages, asks, done, ids, invite_of, mine, no, person, places,
    plays, puts_out, starts, to, tracks,
};

fn let_in_call(person_id: i64) -> crate::jam::Call {
    to("POST", &format!("/people/{person_id}"), Value::Null)
}

async fn follow_event(pages: &mut Pages<'_>) -> Value {
    let heard = pages.host.ear.heard().await;
    assert_eq!(heard.len(), 1, "expected one jam_changed: {heard:?}");
    assert_eq!(heard[0].0, "jam_changed");
    let message = heard[0].1.clone();
    pages.host.takes(&message).await;
    pages.sam.follows(&message).await;
    message
}

#[tokio::test]
async fn guests_keep_the_jams_rules() {
    let app = TestApp::start("jam-guests-rules").await;
    app.seed(LIBRARY).await;
    let ada = person(&app, "Ada").await;
    let sam = person(&app, "Sam").await;

    let jam = done(&app, &ada, starts(&tracks(1..=35), &[&sam])).await;
    let jam_id = jam["id"].as_str().expect("jam id").to_owned();
    done(&app, &sam, to("POST", &invite_of(&jam), Value::Null)).await;

    let mut pages = Pages {
        host: Page::open(&app, &ada).await,
        sam: Page::open(&app, &sam).await,
    };
    let jams = app.state().catalog.jams.clone();

    // Link is off initially; at_door returns None and member cannot read door.
    assert!(jams.at_door(&jam_id, None).await.expect("door").is_none());
    assert!(matches!(
        jams.guest_door(&sam.user_id).await,
        Err(JamError::NotAllowed(_))
    ));
    let initial_door = jams.guest_door(&ada.user_id).await.expect("host door");
    assert_eq!(initial_door.door, None);
    assert!(!initial_door.guests_wait);

    // Host opens the guest link. Neither door nor token ever reaches
    // jam_changed or GET /api/v3/jam.
    let opened = jams.open_guest_door(&ada.user_id).await.expect("open door");
    let door_num = opened.door.clone().expect("door number");
    assert!(pages.host.ear.heard().await.is_empty());

    let door = jams
        .at_door(&jam_id, None)
        .await
        .expect("door")
        .expect("open");
    assert_eq!(door.guest, None);

    // Guest Kim joins with the right code; accounts receive jam_changed matching
    // a fresh read, and neither door nor token leaks into it.
    let kim = jams
        .knock(&jam_id, &door_num, true, "Kim", "tok-kim")
        .await
        .expect("kim joins");
    assert_eq!(kim.state, JamPersonState::Joined);
    let msg = follow_event(&mut pages).await;
    let serialized = msg.to_string();
    assert!(!serialized.contains(&door_num), "door leaked: {serialized}");
    assert!(
        !serialized.contains("tok-kim"),
        "token leaked: {serialized}"
    );
    let fresh_text = mine(&app, &ada).await.to_string();
    assert!(!fresh_text.contains(&door_num));
    assert!(!fresh_text.contains("tok-kim"));

    // Same add/remove path as members: songs_wait is on, so Kim's song waits;
    // next = true is refused; removing host's song is refused.
    assert!(matches!(
        jams.add(Who::Guest(kim.person_id), &["t50".to_owned()], true)
            .await,
        Err(JamError::NotAllowed(_))
    ));
    let added = jams
        .add(Who::Guest(kim.person_id), &["t50".to_owned()], false)
        .await
        .expect("kim adds waiting song");
    let kim_wait_id = added.waiting.as_ref().expect("waiting")[0];
    follow_event(&mut pages).await;
    assert_eq!(pages.titles("waiting"), ["50"]);

    let playing_id = pages.host.held["playing"]["song_id"].as_i64().unwrap();
    assert!(matches!(
        jams.remove(Who::Guest(kim.person_id), vec![playing_id])
            .await,
        Err(JamError::NotAllowed(_))
    ));

    // Host approves Kim's song; Kim adds a second song that stays waiting.
    pages
        .change(&ada, places(&[&json!(kim_wait_id)], None))
        .await;
    assert_eq!(pages.titles("waiting"), Vec::<String>::new());
    let added2 = jams
        .add(Who::Guest(kim.person_id), &["t51".to_owned()], false)
        .await
        .expect("kim adds second waiting song");
    let kim_wait2 = added2.waiting.as_ref().expect("waiting")[0];
    follow_event(&mut pages).await;

    // Guest view shows playing, next 30 (out of 35 up next), own waiting song,
    // and used == 2 of 5, with no accounts or other people.
    let view = jams.guest_view(kim.person_id).await.expect("guest view");
    assert_eq!(view.name, "Kim");
    assert_eq!(view.playing.as_ref().expect("playing").title, "1");
    assert_eq!(view.up_next_total, 35);
    assert_eq!(view.up_next.len(), 30);
    assert_eq!(view.waiting.len(), 1);
    assert_eq!(view.waiting[0].id, kim_wait2);
    assert!(view.waiting[0].mine);
    assert_eq!((view.used, view.limit), (2, MAX_GUEST_SONGS));

    // Library-only search: short and oversized queries return empty; valid finds tracks.
    assert!(jams.find("1").await.expect("short").is_empty());
    assert!(jams.find(&"a".repeat(1025)).await.expect("long").is_empty());
    let hits = jams.find("something").await.expect("search");
    assert_eq!(hits.len(), 20);

    // Kim can remove their own waiting song, then hits the 5-song cap.
    jams.remove(Who::Guest(kim.person_id), vec![kim_wait2])
        .await
        .expect("kim removes own song");
    follow_event(&mut pages).await;
    for n in 52..=55 {
        jams.add(Who::Guest(kim.person_id), &[format!("t{n}")], false)
            .await
            .expect("fits in 5");
        follow_event(&mut pages).await;
    }
    assert!(matches!(
        jams.add(Who::Guest(kim.person_id), &["t56".to_owned()], false)
            .await,
        Err(JamError::Conflict(_))
    ));
    // Once Kim's approved song starts playing, it no longer counts toward the 5,
    // and Kim cannot remove it while it plays.
    pages.change(&ada, plays(&json!(kim_wait_id))).await;
    assert!(matches!(
        jams.remove(Who::Guest(kim.person_id), vec![kim_wait_id])
            .await,
        Err(JamError::Conflict(_))
    ));
    let fifth = jams
        .add(Who::Guest(kim.person_id), &["t56".to_owned()], false)
        .await
        .expect("slot freed when song plays");
    let fifth_id = *fifth.waiting.as_ref().expect("waiting").last().unwrap();
    follow_event(&mut pages).await;

    // Removing a joined guest rotates the door, clears waiting guests, drops
    // their waiting songs, and keeps other joined guests and their songs.
    let pat = jams
        .knock(&jam_id, &door_num, true, "Pat", "tok-pat")
        .await
        .expect("pat joins");
    follow_event(&mut pages).await;
    let pat_wait = jams
        .add(Who::Guest(pat.person_id), &["t57".to_owned()], false)
        .await
        .expect("pat adds waiting song");
    let pat_wait_id = *pat_wait.waiting.as_ref().expect("waiting").last().unwrap();
    follow_event(&mut pages).await;

    // Put the door at 100 misses so two guests wait, then remove one waiting
    // guest: the other waiting guest and the door stay untouched.
    app.seed_with(
        "UPDATE catalog_jams SET guest_misses = ?1 WHERE id = ?2",
        rusqlite::params![MAX_GUEST_MISSES, &jam_id],
    )
    .await;
    let w1 = jams
        .knock(&jam_id, &door_num, true, "Wait1", "tok-w1")
        .await
        .expect("w1 waits");
    assert_eq!(w1.state, JamPersonState::Waiting);
    follow_event(&mut pages).await;
    let w2 = jams
        .knock(&jam_id, &door_num, true, "Wait2", "tok-w2")
        .await
        .expect("w2 waits");
    assert_eq!(w2.state, JamPersonState::Waiting);
    follow_event(&mut pages).await;

    pages.change(&ada, puts_out(&json!(w1.person_id))).await;
    let door_after_w1 = jams
        .at_door(&jam_id, Some("tok-w2"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(door_after_w1.door, door_num);
    assert_eq!(door_after_w1.misses, MAX_GUEST_MISSES);
    assert!(door_after_w1.guest.is_some(), "other waiting guest stays");

    // Now remove joined guest Kim: Kim's waiting songs go, door rotates,
    // misses reset to 0, Wait2 at the door is cleared, Pat and Pat's waiting song stay.
    pages.change(&ada, puts_out(&json!(kim.person_id))).await;
    let door_after_kim = jams
        .at_door(&jam_id, Some("tok-pat"))
        .await
        .unwrap()
        .unwrap();
    assert_ne!(door_after_kim.door, door_num, "door rotated");
    assert_eq!(door_after_kim.misses, 0, "misses reset");
    assert!(door_after_kim.guest.is_some(), "Pat stays in");
    assert!(
        jams.at_door(&jam_id, Some("tok-w2"))
            .await
            .unwrap()
            .unwrap()
            .guest
            .is_none(),
        "waiting guest cleared"
    );
    let waiting_now = ids(&pages.host.held, "waiting");
    assert!(!waiting_now.contains(&json!(fifth_id)));
    assert!(waiting_now.contains(&json!(pat_wait_id)));
    let door_num = door_after_kim.door;

    // Switch songs_wait off and fill to 100 guest songs across 20 guests (Pat + 19 more),
    // then 30 more guests (50 total). 21st guest cannot add song 101; 51st guest cannot join.
    pages
        .change(&ada, to("PATCH", "", json!({"songs_wait": false})))
        .await;
    let mut track_n = 100usize;
    for _ in 0..4 {
        track_n += 1;
        jams.add(Who::Guest(pat.person_id), &[format!("t{track_n}")], false)
            .await
            .expect("pat fills 5");
        follow_event(&mut pages).await;
    }
    let mut extra_guests = Vec::new();
    for g in 2..=MAX_GUESTS {
        let joined = jams
            .knock(
                &jam_id,
                &door_num,
                true,
                &format!("G{g}"),
                &format!("tok-g{g}"),
            )
            .await
            .expect("guest joins within 50");
        assert_eq!(joined.state, JamPersonState::Joined);
        follow_event(&mut pages).await;
        extra_guests.push(joined.person_id);
        if g <= 20 {
            for _ in 0..MAX_GUEST_SONGS {
                track_n += 1;
                jams.add(
                    Who::Guest(joined.person_id),
                    &[format!("t{track_n}")],
                    false,
                )
                .await
                .expect("fits in 100 guest songs");
                follow_event(&mut pages).await;
            }
        }
    }
    // 101st guest song refused (all guests cap of 100).
    let g21 = extra_guests[19];
    assert!(matches!(
        jams.add(Who::Guest(g21), &["t300".to_owned()], false).await,
        Err(JamError::Conflict(_))
    ));
    // 51st guest refused on direct knock, and Let in refuses a waiting guest past 50.
    assert!(matches!(
        jams.knock(&jam_id, &door_num, true, "G51", "tok-g51").await,
        Err(JamError::Conflict(_))
    ));
    app.seed_with(
        "UPDATE catalog_jams SET guest_misses = ?1 WHERE id = ?2",
        rusqlite::params![MAX_GUEST_MISSES, &jam_id],
    )
    .await;
    let over = jams
        .knock(&jam_id, &door_num, true, "G51Wait", "tok-g51-w")
        .await
        .expect("51st waits at door");
    assert_eq!(over.state, JamPersonState::Waiting);
    follow_event(&mut pages).await;
    assert_eq!(
        no(&app, &ada, let_in_call(over.person_id)).await.0,
        409,
        "cannot Let in past 50 guests"
    );

    // 20 accounts fit alongside the 50 joined guests (Ada + Sam + 18 invites);
    // the 21st account is refused with CROWD.
    let mut extras = Vec::new();
    for i in 1..=19 {
        app.state().auth.limits.reset();
        extras.push(person(&app, &format!("Acct{i}")).await);
    }
    let refs18: Vec<_> = extras[..18].iter().collect();
    pages.change(&ada, asks(&refs18)).await;
    pages.refuse(&ada, asks(&[&extras[18]]), CROWD).await;

    // Turn off: clears door, removes all guests and their waiting songs
    // (pat_wait_id), while keeping approved queued songs.
    let turned_off =
        serde_json::to_value(jams.close_guest_door(&ada.user_id).await.expect("turn off"))
            .expect("json");
    pages.host.follows(&turned_off).await;
    pages.sam.follows(&turned_off).await;
    assert!(jams.at_door(&jam_id, None).await.unwrap().is_none());
    assert!(
        !ids(&pages.host.held, "waiting").contains(&json!(pat_wait_id)),
        "waiting guest song gone after Turn off"
    );
    assert!(
        ids(&pages.host.held, "people")
            .iter()
            .all(|p| p.get("user_id").is_some()),
        "all guests removed on Turn off"
    );
    assert!(
        ids(&pages.host.held, "queue").len() > 100,
        "approved guest songs stay after Turn off"
    );
    app.stop().await;

    // A guest's join, song add, song remove, and knock never move `expires_at`.
    let rig = AuthRig::new("jam-guest-expiry").await;
    let db = rig.platform.db.clone();
    rig.seed_user("ada", Role::Admin).await;
    db.write(Lane::Foreground, "test.seed", |tx| {
        tx.execute_batch(LIBRARY)?;
        tx.execute_batch("UPDATE auth_users SET display_name_chosen = 1")?;
        Ok::<_, DbError>(())
    })
    .await
    .expect("seed");
    let jams = JamService::new(&rig.platform, LocalCatalog::new(db.clone()));
    let word = JamWord {
        player: "desk".to_owned(),
        position_ms: 0,
        is_playing: true,
        at_ms: None,
        fade: None,
        answered_at_ms: None,
    };
    let started = jams
        .start("user-ada", &tracks(1..=2), word, Vec::new())
        .await
        .expect("start");
    let expires = started.expires_at;
    let door = jams
        .open_guest_door("user-ada")
        .await
        .expect("open")
        .door
        .expect("door");

    rig.clock().advance(60_000);
    let g = jams
        .knock(&started.id, &door, true, "Kim", "tok-exp")
        .await
        .expect("join");
    assert_eq!(
        jams.mine("user-ada").await.unwrap().jam.unwrap().expires_at,
        expires,
        "guest join must not move expires_at"
    );

    rig.clock().advance(60_000);
    let added = jams
        .add(Who::Guest(g.person_id), &["t3".to_owned()], false)
        .await
        .expect("add");
    assert_eq!(
        added.expires_at, expires,
        "guest add must not move expires_at"
    );

    rig.clock().advance(60_000);
    let song_id = added.waiting.as_ref().unwrap()[0];
    let removed = jams
        .remove(Who::Guest(g.person_id), vec![song_id])
        .await
        .expect("remove");
    assert_eq!(
        removed.expires_at, expires,
        "guest remove must not move expires_at"
    );
}

#[tokio::test]
async fn the_guest_code_counter_and_door() {
    let app = TestApp::start("jam-guests-code").await;
    app.seed(LIBRARY).await;
    let ada = person(&app, "Ada").await;
    let sam = person(&app, "Sam").await;
    let bob = person(&app, "Bob").await;

    let jam = done(&app, &ada, starts(&tracks(1..=3), &[&sam])).await;
    let jam_id = jam["id"].as_str().expect("jam id").to_owned();
    done(&app, &sam, to("POST", &invite_of(&jam), Value::Null)).await;

    let jams = app.state().catalog.jams.clone();
    let door1 = jams
        .open_guest_door(&ada.user_id)
        .await
        .expect("open")
        .door
        .expect("door1");

    // 120 wrong codes at once never count past 100, and the 101st right code
    // waits at the door instead of walking straight in.
    let wrong = join_all((0..120).map(|i| {
        let (jams, jam_id, door1) = (jams.clone(), jam_id.clone(), door1.clone());
        async move {
            jams.knock(&jam_id, &door1, false, "Guess", &format!("miss-{i}"))
                .await
        }
    }))
    .await;
    assert!(
        wrong
            .iter()
            .all(|res| matches!(res, Err(JamError::Conflict(_))))
    );

    let at = jams.at_door(&jam_id, None).await.unwrap().unwrap();
    assert_eq!(at.misses, MAX_GUEST_MISSES, "misses capped at 100");
    assert!(
        jams.guest_door(&ada.user_id).await.unwrap().guests_wait,
        "guests_wait set at 100"
    );

    // 10 right codes wait at the door; the 11th is refused.
    let mut waiting_ids = Vec::new();
    for i in 0..MAX_DOOR {
        let knocked = jams
            .knock(
                &jam_id,
                &door1,
                true,
                &format!("W{i}"),
                &format!("tok-w-{i}"),
            )
            .await
            .expect("waits at door");
        assert_eq!(knocked.state, JamPersonState::Waiting);
        waiting_ids.push(knocked.person_id);
    }
    assert!(matches!(
        jams.knock(&jam_id, &door1, true, "W11", "tok-w-11").await,
        Err(JamError::Conflict(_))
    ));

    // Member and outsider cannot call Let in; host cannot Let in someone not waiting.
    assert_eq!(
        no(&app, &sam, let_in_call(waiting_ids[0])).await,
        (HOST_ONLY.0, HOST_ONLY.1.to_owned())
    );
    assert_eq!(no(&app, &bob, let_in_call(waiting_ids[0])).await.0, 404);
    assert_eq!(no(&app, &ada, let_in_call(999_999)).await.0, 409);

    // Host lets one waiting guest in via HTTP route; second call for same guest is 409.
    done(&app, &ada, let_in_call(waiting_ids[0])).await;
    assert_eq!(no(&app, &ada, let_in_call(waiting_ids[0])).await.0, 409);

    // New code resets misses to 0, clears the remaining 9 waiting guests, keeps
    // the joined guest, and rejects codes from the old door without counting them.
    let door2 = jams
        .open_guest_door(&ada.user_id)
        .await
        .expect("new code")
        .door
        .expect("door2");
    assert_ne!(door2, door1);
    let at2 = jams
        .at_door(&jam_id, Some("tok-w-0"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(at2.misses, 0);
    assert_eq!(
        at2.guest.expect("joined guest stays").state,
        JamPersonState::Joined
    );
    assert!(
        jams.at_door(&jam_id, Some("tok-w-1"))
            .await
            .unwrap()
            .unwrap()
            .guest
            .is_none(),
        "door cleared by New code"
    );

    // Old door: right code refused, wrong code refused AND not counted.
    assert!(matches!(
        jams.knock(&jam_id, &door1, true, "OldOk", "tok-old-ok")
            .await,
        Err(JamError::Conflict(_))
    ));
    assert!(matches!(
        jams.knock(&jam_id, &door1, false, "OldBad", "tok-old-bad")
            .await,
        Err(JamError::Conflict(_))
    ));
    assert_eq!(
        jams.at_door(&jam_id, None).await.unwrap().unwrap().misses,
        0,
        "stale door misses are not counted"
    );

    app.stop().await;
}
