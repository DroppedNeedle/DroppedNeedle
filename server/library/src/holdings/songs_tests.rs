//! Random lives of a few libraries against a plain model of the rules in
//! [`super`]. The model knows songs and wishes, not rows: which albums a
//! person has whole, which songs they see and which they took out when.

use std::collections::{BTreeMap, BTreeSet};

use droppedneedle_kernel::db::{Db, DbError, Lane};
use rusqlite::{Connection, params};

use super::super::{
    Holder, Wants, account, add, bind_view, decide, follow_album, follow_moved_albums, land,
    remove, seed_on_switch,
};
use super::*;

const ALBUMS: [&str; 3] = ["album-a", "album-b", "album-c"];
/// Two own libraries and a whole one.
const PEOPLE: [&str; 3] = ["own-1", "own-2", "whole"];

/// A small generator, so a failure names its seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }
    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        let at = self.roll(of.len());
        &of[at]
    }
}

/// One own library as the rules have it.
#[derive(Debug, Clone, Default)]
struct Wishes {
    whole: BTreeSet<String>,
    seen: BTreeSet<String>,
    /// Songs taken out, when, and whether with the album.
    out: BTreeMap<String, (i64, bool)>,
    /// Albums taken out, when.
    album_out: BTreeMap<String, i64>,
    /// Albums that got songs of one they have whole, which still has some:
    /// the last of them brings the whole along, unless they act on it first.
    coming: BTreeMap<String, String>,
}

/// The songs there are: each row's album, live or gone.
#[derive(Debug, Clone, Default)]
struct Shelf {
    album: BTreeMap<String, String>,
    gone: BTreeSet<String>,
    made: usize,
}

impl Shelf {
    fn on(&self, album: &str) -> Vec<String> {
        self.album
            .iter()
            .filter(|(id, on)| *on == album && !self.gone.contains(*id))
            .map(|(id, _)| id.clone())
            .collect()
    }
}

fn new_song(tx: &Connection, shelf: &mut Shelf, album: &str) -> rusqlite::Result<String> {
    shelf.made += 1;
    let id = format!("song-{:04}", shelf.made);
    tx.execute(
        "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
         path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
         album_title, album_title_folded, file_format, ingest_source, imported_at, \
         membership_source, availability) VALUES (?1, ?2, 'music', ?1, ?1, ?1, 0, 0, '0:0', \
         ?1, ?1, 'x', 'x', 'flac', 'scan', 0, 'automatic', 'indexed')",
        params![id, album],
    )?;
    shelf.album.insert(id.clone(), album.to_owned());
    Ok(id)
}

/// The rows a failure is read from.
fn rows(conn: &Connection, user: &str) -> rusqlite::Result<String> {
    let mut statement = conn.prepare(
        "SELECT 'album ' || local_album_id || ' ' || state || ' ' || changed_at \
         FROM library_user_albums WHERE user_id = ?1 \
         UNION ALL SELECT 'part ' || local_album_id || ' out ' || removed_at || ' from ' \
         || COALESCE(moved_from, '-') FROM library_user_partial_albums WHERE user_id = ?1 \
         UNION ALL SELECT 'mark ' || m.local_track_id || ' on ' || t.local_album_id || ' ' \
         || m.state || ' ' || m.changed_at FROM library_user_track_marks m \
         JOIN local_tracks t ON t.id = m.local_track_id WHERE m.user_id = ?1",
    )?;
    let found = statement
        .query_map([user], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    Ok(found.join("\n"))
}

/// Whether the head says so whenever a song is hidden on a shown album.
fn head_knows_marks(conn: &Connection, user: &str) -> rusqlite::Result<bool> {
    let person = account(conn, user)?.expect("the account");
    let mut hidden = conn.prepare(concat!(
        "SELECT EXISTS (SELECT 1 FROM local_tracks t WHERE ",
        crate::view_sees_album!("t", "local_album_id"),
        " AND ",
        crate::view_hides_track!("t"),
        ")"
    ))?;
    bind_view(&mut hidden, &person)?;
    let hidden: bool = hidden.raw_query().next()?.expect("one row").get(0)?;
    Ok(!hidden || super::super::keep(conn, &person)? == sql::Keep::MineSongs)
}

fn sees(conn: &Connection, user: &str) -> rusqlite::Result<BTreeSet<String>> {
    let person = account(conn, user)?.expect("the account");
    let mut statement = conn.prepare(concat!(
        "SELECT t.id FROM local_tracks t WHERE t.availability = 'indexed' AND ",
        crate::view_sees_track!("t")
    ))?;
    bind_view(&mut statement, &person)?;
    let mut rows = statement.raw_query();
    let mut seen = BTreeSet::new();
    while let Some(row) = rows.next()? {
        seen.insert(row.get(0)?);
    }
    Ok(seen)
}

impl Wishes {
    fn holds(&self, album: &str, shelf: &Shelf) -> bool {
        self.whole.contains(album)
            || self
                .seen
                .iter()
                .any(|song| shelf.album.get(song).is_some_and(|on| on == album))
    }

    /// The album is theirs whole: its songs show, but those they took out
    /// after `pressed`.
    fn have_whole(&mut self, album: &str, shelf: &Shelf, pressed: i64) {
        self.whole.insert(album.to_owned());
        self.album_out.remove(album);
        self.coming.remove(album);
        for song in shelf
            .album
            .iter()
            .filter(|(_, on)| *on == album)
            .map(|(id, _)| id)
        {
            match self.out.get(song) {
                Some((at, _)) if *at > pressed => {}
                _ => {
                    self.out.remove(song);
                    self.seen.insert(song.clone());
                }
            }
        }
    }

    /// Songs of an album they have whole that they never took out show.
    fn fill(&mut self, album: &str, shelf: &Shelf) {
        self.have_whole(album, shelf, i64::MIN);
    }
}

/// `Added` lands for an own library with no approval rule; the asks of a
/// restricted one are tested on their own below.
#[test]
fn random_lives_match_the_rules() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("song-lives").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    db.write_blocking(Lane::Foreground, "test.seed", |tx| {
        for album in ALBUMS {
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_id, grouping_source, created_at, updated_at) VALUES \
                 (?1, 'music', ?1, ?1, ?1, '00000000-0000-4000-8000-000000000002', \
                 'automatic', 0, 0)",
                [album],
            )?;
        }
        for user in PEOPLE {
            let mode = if user == "whole" { "whole" } else { "own" };
            tx.execute(
                "INSERT INTO auth_users (id, display_name, created_at, library_mode) \
                 VALUES (?1, ?1, 0, ?2)",
                [user, mode],
            )?;
        }
        Ok::<_, DbError>(())
    })
    .unwrap();
    for seed in 1..=150 {
        db.write_blocking(Lane::Foreground, "test.life", move |tx| {
            life(tx, seed).map_err(DbError::from)
        })
        .unwrap();
    }
}

#[allow(clippy::too_many_lines)]
fn life(tx: &Connection, seed: u64) -> rusqlite::Result<()> {
    tx.execute_batch(
        "DELETE FROM library_user_track_marks; DELETE FROM library_user_partial_albums; \
         DELETE FROM library_user_albums; DELETE FROM library_track_moves; \
         DELETE FROM local_tracks;",
    )?;
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut shelf = Shelf::default();
    let mut own: BTreeMap<&str, Wishes> = PEOPLE[..2]
        .iter()
        .map(|user| (*user, Wishes::default()))
        .collect();
    let mut story: Vec<String> = Vec::new();
    for album in ALBUMS {
        for _ in 0..3 {
            new_song(tx, &mut shelf, album)?;
        }
    }
    let mut whole_out: BTreeSet<String> = BTreeSet::new();
    for step in 0..45_i64 {
        let at = 1000 + step * 10;
        let user = *dice.pick(&PEOPLE);
        let person = account(tx, user)?.expect("the account");
        let album = *dice.pick(&ALBUMS);
        let songs = shelf.on(album);
        let before_whole = sees(tx, "whole")?;
        let mut explicit = false;
        match dice.roll(12) {
            0 => {
                story.push(format!("{at} {user} adds {album}"));
                if songs.is_empty() {
                    continue;
                }
                add(tx, &person, &[album.to_owned()], false, at)?;
                if let Some(wishes) = own.get_mut(user) {
                    wishes.out.retain(|song, _| shelf.album[song] != album);
                    wishes.fill(album, &shelf);
                } else {
                    whole_out.retain(|song| shelf.album[song] != album);
                }
            }
            1 => {
                story.push(format!("{at} {user} removes {album}"));
                if songs.is_empty() {
                    continue;
                }
                remove(tx, &person, &[album.to_owned()], at)?;
                explicit = user == "whole";
                if let Some(wishes) = own.get_mut(user) {
                    if wishes.holds(album, &shelf) {
                        for song in shelf.album.iter().filter(|(_, on)| *on == album) {
                            if wishes.seen.remove(song.0) {
                                wishes.out.insert(song.0.clone(), (at, true));
                            }
                        }
                        wishes.whole.remove(album);
                        wishes.coming.remove(album);
                        wishes.album_out.insert(album.to_owned(), at);
                    }
                } else {
                    whole_out.extend(
                        before_whole
                            .iter()
                            .filter(|s| shelf.album[*s] == album)
                            .cloned(),
                    );
                }
            }
            2 | 3 if !songs.is_empty() => {
                let song = dice.pick(&songs).clone();
                story.push(format!("{at} {user} adds {song} of {album}"));
                add_songs(tx, &person, std::slice::from_ref(&song), false, at)?;
                if let Some(wishes) = own.get_mut(user) {
                    wishes.coming.remove(album);
                    wishes.out.remove(&song);
                    wishes.seen.insert(song);
                } else {
                    whole_out.remove(&song);
                }
            }
            4 | 5 if !songs.is_empty() => {
                let song = dice.pick(&songs).clone();
                story.push(format!("{at} {user} removes {song} of {album}"));
                remove_songs(tx, &person, std::slice::from_ref(&song), at)?;
                explicit = user == "whole";
                if let Some(wishes) = own.get_mut(user) {
                    if wishes.holds(album, &shelf) {
                        // An act on the album, seen song or not.
                        wishes.coming.remove(album);
                    }
                    if wishes.seen.remove(&song) {
                        wishes.out.insert(song, (at, false));
                        if wishes.whole.contains(album)
                            && !shelf.on(album).iter().any(|s| wishes.seen.contains(s))
                        {
                            wishes.whole.remove(album);
                            wishes.coming.remove(album);
                            wishes.album_out.insert(album.to_owned(), at);
                        }
                    }
                } else if before_whole.contains(&song) {
                    whole_out.insert(song);
                }
            }
            6 | 7 => {
                // Something asked for lands, for the asker or for nobody.
                let asked_at = at - 1 - (dice.roll(20) as i64) * 10;
                let song = new_song(tx, &mut shelf, album)?;
                let wants = if dice.roll(2) == 0 {
                    Wants::Album
                } else {
                    Wants::Songs
                };
                let nobody = dice.roll(3) == 0;
                story.push(format!(
                    "{at} {song} lands on {album} for {} ({wants:?} of {asked_at})",
                    if nobody { "nobody" } else { user }
                ));
                for wishes in own.values_mut() {
                    if wishes.whole.contains(album) {
                        wishes.seen.insert(song.clone());
                    }
                }
                arrived(tx, &song)?;
                if nobody {
                    // The whole library shows it unless the album is hidden.
                } else {
                    let holder = Holder {
                        user_id: user.to_owned(),
                        approval: false,
                        asked_at,
                        wants,
                        pressed_at: None,
                    };
                    land(
                        tx,
                        &[Placed {
                            album: album.to_owned(),
                            tracks: vec![song.clone()],
                        }],
                        &[holder],
                        at,
                    )?;
                    if let Some(wishes) = own.get_mut(user) {
                        let beaten = wishes
                            .album_out
                            .get(album)
                            .is_some_and(|out| *out > asked_at);
                        if !beaten {
                            if wants == Wants::Album {
                                wishes.have_whole(album, &shelf, asked_at);
                            } else {
                                wishes.coming.remove(album);
                                wishes.seen.insert(song);
                            }
                        }
                    } else {
                        whole_out.retain(|s| shelf.album[s] != album);
                    }
                }
            }
            8 if !songs.is_empty() => {
                let old = dice.pick(&songs).clone();
                let new = new_song(tx, &mut shelf, album)?;
                story.push(format!("{at} {new} replaces {old} on {album}"));
                tx.execute(
                    "UPDATE local_tracks SET availability = 'missing' WHERE id = ?1",
                    [&old],
                )?;
                shelf.gone.insert(old.clone());
                // At the commit, and again at the end of the next scan.
                follow_track(tx, &old, &new, false)?;
                follow_track(tx, &old, &new, false)?;
                for wishes in own.values_mut() {
                    if wishes.seen.remove(&old) {
                        wishes.seen.insert(new.clone());
                    } else if let Some(out) = wishes.out.remove(&old) {
                        wishes.out.insert(new.clone(), out);
                    }
                }
                if whole_out.remove(&old) {
                    whole_out.insert(new.clone());
                }
                if dice.roll(3) == 0 && user != "whole" {
                    // What they do next stands when the scan follows again.
                    story.push(format!("{at} {user} takes {new} out before the scan"));
                    remove_songs(tx, &person, std::slice::from_ref(&new), at + 1)?;
                    follow_track(tx, &old, &new, false)?;
                    let wishes = own.get_mut(user).expect("an own library");
                    if wishes.holds(album, &shelf) {
                        wishes.coming.remove(album);
                    }
                    if wishes.seen.remove(&new) {
                        wishes.out.insert(new, (at + 1, false));
                        if wishes.whole.contains(album)
                            && !shelf.on(album).iter().any(|s| wishes.seen.contains(s))
                        {
                            wishes.whole.remove(album);
                            wishes.coming.remove(album);
                            wishes.album_out.insert(album.to_owned(), at + 1);
                        }
                    }
                }
            }
            9 | 10 if !songs.is_empty() => {
                let to = *dice.pick(&ALBUMS);
                if to == album {
                    continue;
                }
                let moved: Vec<String> = if dice.roll(3) == 0 {
                    songs.clone()
                } else {
                    vec![dice.pick(&songs).clone()]
                };
                story.push(format!("{at} {moved:?} move {album} -> {to}"));
                let held: BTreeMap<&str, bool> = own
                    .iter()
                    .map(|(user, wishes)| (*user, wishes.holds(to, &shelf)))
                    .collect();
                for song in &moved {
                    tx.execute(
                        "UPDATE local_tracks SET local_album_id = ?2 WHERE id = ?1",
                        params![song, to],
                    )?;
                    shelf.album.insert(song.clone(), to.to_owned());
                }
                follow_moved_albums(tx)?;
                let emptied = shelf.on(album).is_empty();
                for (user, wishes) in &mut own {
                    if !held[user] {
                        // Every song of their part has left it again.
                        wishes.coming.remove(to);
                    }
                    let coming = wishes.coming.get(to).is_some_and(|from| from == album);
                    let brings = moved.iter().any(|song| wishes.seen.contains(song));
                    if wishes.whole.contains(album) && (!held[user] || coming) {
                        if emptied {
                            wishes.whole.insert(to.to_owned());
                        } else if brings {
                            wishes.coming.insert(to.to_owned(), album.to_owned());
                        }
                    }
                    if wishes.whole.contains(to) {
                        wishes.fill(to, &shelf);
                    }
                }
            }
            11 => {
                let to = *dice.pick(&ALBUMS);
                if to == album || songs.is_empty() {
                    continue;
                }
                story.push(format!("{at} {album} merges into {to}"));
                for (song, on) in &mut shelf.album {
                    if on == album {
                        tx.execute(
                            "UPDATE local_tracks SET local_album_id = ?2 WHERE id = ?1",
                            params![song, to],
                        )?;
                        *on = to.to_owned();
                    }
                }
                follow_album(tx, album, to)?;
                for wishes in own.values_mut() {
                    if wishes.whole.contains(album) || wishes.whole.contains(to) {
                        wishes.whole.insert(to.to_owned());
                        wishes.fill(to, &shelf);
                    } else if let Some(out) = wishes.album_out.get(album).copied() {
                        let there = wishes.album_out.get(to).copied().unwrap_or(0);
                        wishes.album_out.insert(to.to_owned(), out.max(there));
                    }
                    // The retired row is not used again by the app; here the
                    // album lives on, so both start it afresh.
                    wishes.whole.remove(album);
                    wishes.album_out.remove(album);
                    wishes.coming.remove(album);
                }
                for table in ["library_user_albums", "library_user_partial_albums"] {
                    tx.execute(
                        &format!("DELETE FROM {table} WHERE local_album_id = ?1"),
                        [album],
                    )?;
                }
            }
            _ => continue,
        }
        for (user, wishes) in &own {
            let expected: BTreeSet<String> = wishes
                .seen
                .iter()
                .filter(|song| !shelf.gone.contains(*song))
                .cloned()
                .collect();
            assert_eq!(
                sees(tx, user)?,
                expected,
                "seed {seed}: {user} after\n{}\n{}",
                story.join("\n"),
                rows(tx, user)?
            );
        }
        for user in PEOPLE {
            assert!(
                head_knows_marks(tx, user)?,
                "seed {seed}: {user}'s head after\n{}\n{}",
                story.join("\n"),
                rows(tx, user)?
            );
        }
        // The whole library: nothing they saw goes without their own act,
        // and nothing they took out comes back.
        let now = sees(tx, "whole")?;
        if !explicit {
            for song in before_whole.difference(&now) {
                assert!(
                    shelf.gone.contains(song),
                    "seed {seed}: the whole library lost {song} after\n{}",
                    story.join("\n")
                );
            }
        }
        for song in &whole_out {
            assert!(
                !now.contains(song),
                "seed {seed}: the whole library got {song} back after\n{}",
                story.join("\n")
            );
        }
    }
    Ok(())
}

/// Removing the last remaining indexed track of a whole album removes the
/// album row too so no ghost "0 of N" album remains, and advances the user's
/// holding revision.
#[test]
fn removing_last_song_of_whole_album_removes_album_with_no_ghost() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("song-last-whole").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    db.write_blocking(Lane::Foreground, "test.last_song", |tx| {
        tx.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('a', 'music', 'a', 'a', 'a', '00000000-0000-4000-8000-000000000002', \
             'automatic', 0, 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO auth_users (id, display_name, created_at, library_mode) \
             VALUES ('whole', 'whole', 0, 'whole')",
            [],
        )?;
        let mut shelf = Shelf::default();
        let s1 = new_song(tx, &mut shelf, "a")?;
        let s2 = new_song(tx, &mut shelf, "a")?;
        let person = account(tx, "whole")?.expect("whole user");

        // Remove first song: album stays visible with s2 remaining.
        remove_songs(tx, &person, &[s1], 1000)?;
        let state_mid: Option<String> = tx
            .query_row(
                "SELECT state FROM library_user_albums WHERE user_id = 'whole' AND local_album_id = 'a'",
                [],
                |row| row.get(0),
            )
            .ok();
        assert_eq!(state_mid, None, "album stays visible while s2 remains");
        let rev_mid: i64 = tx.query_row(
            "SELECT revision FROM library_user_stats WHERE user_id = 'whole'",
            [],
            |row| row.get(0),
        )?;

        // Remove last remaining song: album is marked removed (no ghost 0-track album)
        // and revision bumps.
        remove_songs(tx, &person, &[s2], 2000)?;
        let state_after: String = tx.query_row(
            "SELECT state FROM library_user_albums WHERE user_id = 'whole' AND local_album_id = 'a'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(state_after, "removed", "removing last song removes whole album");
        let rev_after: i64 = tx.query_row(
            "SELECT revision FROM library_user_stats WHERE user_id = 'whole'",
            [],
            |row| row.get(0),
        )?;
        assert!(rev_after > rev_mid, "revision must advance on last-song removal");
        assert!(sees(tx, "whole")?.is_empty(), "whole user sees zero songs");
        Ok::<_, DbError>(())
    })
    .unwrap();
}

/// `others_have` refuses deletion whenever another user holds or has a pending
/// ask on any named track across whole-mode `absent`/`asked` marks, own-mode
/// partial albums, own-mode `asked` albums/tracks, and `whole_asked = 1`.
#[test]
fn others_have_covers_marks_partial_and_open_asks() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("song-others-have").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    db.write_blocking(Lane::Foreground, "test.others_have", |tx| {
        tx.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('a', 'music', 'a', 'a', 'a', '00000000-0000-4000-8000-000000000002', \
             'automatic', 0, 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO auth_users (id, display_name, role, created_at, library_mode, adds_need_approval) VALUES \
             ('admin', 'admin', 'admin', 0, 'whole', 0), \
             ('untouched', 'untouched', 'user', 0, 'whole', 0), \
             ('whole_u', 'whole_u', 'user', 0, 'whole', 0), \
             ('own_part', 'own_part', 'user', 0, 'own', 0), \
             ('own_ask', 'own_ask', 'user', 0, 'own', 1)",
            [],
        )?;
        let mut shelf = Shelf::default();
        let s1 = new_song(tx, &mut shelf, "a")?;
        let s2 = new_song(tx, &mut shelf, "a")?;
        let s3 = new_song(tx, &mut shelf, "a")?;
        let all = vec![s1.clone(), s2.clone(), s3.clone()];

        // Untouched whole-mode user alone does not block removal.
        assert!(!others_have(tx, "admin", &all)?);

        // (a) Whole-mode user with `added` album + `absent` on s1, `asked` on s2, `removed` on s3.
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES ('whole_u', 'a', 'added', 10)",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES \
             ('whole_u', ?1, 'absent', 10), ('whole_u', ?2, 'asked', 10), ('whole_u', ?3, 'removed', 10)",
            params![&s1, &s2, &s3],
        )?;
        assert!(
            others_have(tx, "admin", std::slice::from_ref(&s1))?,
            "whole-mode user still sees absent-marked track"
        );
        assert!(
            others_have(tx, "admin", std::slice::from_ref(&s2))?,
            "whole-mode user with asked mark holds track"
        );
        assert!(
            !others_have(tx, "admin", std::slice::from_ref(&s3))?,
            "explicitly removed track is not held"
        );
        // Clean whole_u rows before next case.
        tx.execute("DELETE FROM library_user_track_marks WHERE user_id = 'whole_u'", [])?;
        tx.execute("DELETE FROM library_user_albums WHERE user_id = 'whole_u'", [])?;

        // (b) Own-mode user with partial album (only s1 owned, s2/s3 absent) even with standalone partial row.
        tx.execute(
            "INSERT INTO library_user_partial_albums (user_id, local_album_id, whole_asked) \
             VALUES ('own_part', 'a', 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) VALUES \
             ('own_part', ?1, 'absent', 10), ('own_part', ?2, 'absent', 10)",
            params![&s2, &s3],
        )?;
        assert!(
            others_have(tx, "admin", std::slice::from_ref(&s1))?,
            "partial-album holder owns unmarked s1"
        );
        assert!(
            !others_have(tx, "admin", std::slice::from_ref(&s2))?,
            "partial-album holder does not hold absent s2 when whole_asked = 0"
        );
        assert!(
            others_have(tx, "admin", &all)?,
            "album removal refused while partial holder owns s1"
        );
        // Flipping whole_asked = 1 protects absent s2 as well.
        tx.execute(
            "UPDATE library_user_partial_albums SET whole_asked = 1 WHERE user_id = 'own_part'",
            [],
        )?;
        assert!(
            others_have(tx, "admin", std::slice::from_ref(&s2))?,
            "partial holder with whole_asked = 1 protects absent tracks"
        );
        tx.execute("DELETE FROM library_user_track_marks WHERE user_id = 'own_part'", [])?;
        tx.execute("DELETE FROM library_user_partial_albums WHERE user_id = 'own_part'", [])?;

        // (c) Own-mode user with open `asked` album row or open `asked` track mark.
        tx.execute(
            "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
             VALUES ('own_ask', 'a', 'asked', 10)",
            [],
        )?;
        assert!(
            others_have(tx, "admin", std::slice::from_ref(&s1))?,
            "open album ask blocks deletion"
        );
        tx.execute("DELETE FROM library_user_albums WHERE user_id = 'own_ask'", [])?;
        tx.execute(
            "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
             VALUES ('own_ask', ?1, 'asked', 10)",
            params![&s3],
        )?;
        assert!(
            others_have(tx, "admin", std::slice::from_ref(&s3))?,
            "open single-track ask blocks deletion"
        );
        assert!(!others_have(tx, "own_ask", std::slice::from_ref(&s3))?);
        Ok::<_, DbError>(())
    })
    .unwrap();
}

/// Approving or declining a whole-album ask on a partial album leaves zero
/// 0-track ghosts: removing the last visible track while `whole_asked = 1`
/// converts immediately to a plain `asked` album row, declining drops the ask
/// cleanly, and approving shows all tracks with zero stale `removed` marks.
#[test]
fn approving_whole_ask_clears_removed_marks_with_no_ghost() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("song-whole-approve").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    db.write_blocking(Lane::Foreground, "test.whole_approve", |tx| {
        tx.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('a1', 'music', 'a1', 'a1', 'a1', '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0), \
             ('a2', 'music', 'a2', 'a2', 'a2', '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0), \
             ('a3', 'music', 'a3', 'a3', 'a3', '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0), \
             ('a4', 'music', 'a4', 'a4', 'a4', '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO auth_users (id, display_name, created_at, library_mode, adds_need_approval) \
             VALUES ('ada', 'ada', 0, 'own', 1)",
            [],
        )?;
        let mut shelf = Shelf::default();
        let a1_t1 = new_song(tx, &mut shelf, "a1")?;
        let a1_t2 = new_song(tx, &mut shelf, "a1")?;
        let a2_t1 = new_song(tx, &mut shelf, "a2")?;
        let a2_t2 = new_song(tx, &mut shelf, "a2")?;
        let a2_t3 = new_song(tx, &mut shelf, "a2")?;
        let a3_t1 = new_song(tx, &mut shelf, "a3")?;
        let _a3_t2 = new_song(tx, &mut shelf, "a3")?;
        let a4_t1 = new_song(tx, &mut shelf, "a4")?;
        let a4_t2 = new_song(tx, &mut shelf, "a4")?;
        let ada = account(tx, "ada")?.expect("ada");

        // Case 1: Ada owns a1_t1 (approved), asks for whole a1 (`whole_asked = 1`),
        // then removes her last visible track a1_t1. Pre-approval, a1 must immediately
        // be a plain `asked` album row with zero partial row and zero 0-track ghost!
        add_songs(tx, &ada, std::slice::from_ref(&a1_t1), true, 100)?;
        add(tx, &ada, &["a1".to_owned()], false, 200)?;
        remove_songs(tx, &ada, std::slice::from_ref(&a1_t1), 300)?;
        let a1_state: String = tx.query_row(
            "SELECT state FROM library_user_albums WHERE user_id = 'ada' AND local_album_id = 'a1'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(a1_state, "asked", "a1 must convert immediately to asked (no 0-track added ghost)");
        let a1_partials: i64 = tx.query_row(
            "SELECT COUNT(*) FROM library_user_partial_albums WHERE user_id = 'ada' AND local_album_id = 'a1'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(a1_partials, 0, "a1 partial row must be dropped immediately");
        let a1_marks: i64 = tx.query_row(
            "SELECT COUNT(*) FROM library_user_track_marks WHERE user_id = 'ada' \
             AND local_track_id IN (?1, ?2)",
            params![&a1_t1, &a1_t2],
            |row| row.get(0),
        )?;
        assert_eq!(a1_marks, 0, "a1 marks cleared when converting to plain whole ask");
        assert!(sees(tx, "ada")?.is_empty(), "pre-approval ada sees zero tracks of a1");

        // Approving a1 shows all tracks.
        let (approved, _) = decide(tx, "ada", &["a1".to_owned()], &[], 400)?;
        assert_eq!(approved, 1, "whole ask on a1 must approve");
        let seen_a1 = sees(tx, "ada")?;
        assert!(
            seen_a1.contains(&a1_t1) && seen_a1.contains(&a1_t2),
            "approving whole ask after removing last track must show all tracks: {seen_a1:?}"
        );

        // Case 2: Ada owns a2_t1 & a2_t2, asks for whole a2 (`whole_asked = 1`),
        // removes a2_t1 while a2_t2 remains visible, then admin approves a2.
        add_songs(tx, &ada, &[a2_t1.clone(), a2_t2.clone()], true, 500)?;
        add(tx, &ada, &["a2".to_owned()], false, 600)?;
        remove_songs(tx, &ada, std::slice::from_ref(&a2_t1), 700)?;
        let (approved, _) = decide(tx, "ada", &["a2".to_owned()], &[], 800)?;
        assert_eq!(approved, 1, "whole ask on a2 must approve");
        let seen_all = sees(tx, "ada")?;
        assert!(
            seen_all.contains(&a2_t1) && seen_all.contains(&a2_t2) && seen_all.contains(&a2_t3),
            "approving whole ask must clear removed marks on a2: {seen_all:?}"
        );

        // Case 3 (decline path): Ada owns a3_t1, asks for whole a3 (`whole_asked = 1`),
        // removes a3_t1, then admin declines a3 -> zero ghost rows remain.
        add_songs(tx, &ada, std::slice::from_ref(&a3_t1), true, 900)?;
        add(tx, &ada, &["a3".to_owned()], false, 1000)?;
        remove_songs(tx, &ada, std::slice::from_ref(&a3_t1), 1100)?;
        let (approved, declined) = decide(tx, "ada", &[], &["a3".to_owned()], 1200)?;
        assert_eq!(approved, 0);
        assert_eq!(declined, vec!["a3".to_owned()]);
        let a3_rows: i64 = tx.query_row(
            "SELECT COUNT(*) FROM library_user_albums WHERE user_id = 'ada' AND local_album_id = 'a3'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(a3_rows, 0, "declining whole ask must leave zero album rows for a3");

        // Case 4 (decide_songs decline leaving 0 visible tracks): Ada owns a4_t1,
        // asks for a4_t2 (single-song ask beside partial), then a4_t1 leaves disk
        // (marked missing) and admin declines a4 -> zero ghost album/partial/ask rows.
        add_songs(tx, &ada, std::slice::from_ref(&a4_t1), true, 1300)?;
        add_songs(tx, &ada, std::slice::from_ref(&a4_t2), false, 1400)?;
        tx.execute(
            "UPDATE local_tracks SET availability = 'missing' WHERE id = ?1",
            params![&a4_t1],
        )?;
        let (approved, declined) = decide(tx, "ada", &[], &["a4".to_owned()], 1500)?;
        assert_eq!(approved, 0);
        assert_eq!(declined, vec!["a4".to_owned()]);
        let a4_rows: i64 = tx.query_row(
            "SELECT COUNT(*) FROM library_user_albums WHERE user_id = 'ada' AND local_album_id = 'a4'",
            [],
            |row| row.get(0),
        )?;
        let a4_partials: i64 = tx.query_row(
            "SELECT COUNT(*) FROM library_user_partial_albums WHERE user_id = 'ada' AND local_album_id = 'a4'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            (a4_rows, a4_partials),
            (0, 0),
            "declining when zero visible tracks remain must leave zero ghost rows"
        );
        let remaining_marks: i64 = tx.query_row(
            "SELECT COUNT(*) FROM library_user_track_marks WHERE user_id = 'ada' AND state = 'asked'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(remaining_marks, 0, "no stale asked marks left");
        Ok::<_, DbError>(())
    })
    .unwrap();
}

/// Whole-mode user removes `t1` of `[t1, t2]` and `t2` later leaves disk:
/// `drop_emptied` marks the album `removed` for the whole-mode user so no
/// empty `"0 of 1"` ghost album lingers.
#[test]
fn whole_mode_single_removal_emptied_when_sibling_leaves() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("song-whole-empty").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    db.write_blocking(Lane::Foreground, "test.whole_empty", |tx| {
        tx.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('a1', 'music', 'a1', 'a1', 'a1', '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO auth_users (id, display_name, created_at, library_mode) \
             VALUES ('whole', 'whole', 0, 'whole')",
            [],
        )?;
        let mut shelf = Shelf::default();
        let t1 = new_song(tx, &mut shelf, "a1")?;
        let t2 = new_song(tx, &mut shelf, "a1")?;
        let whole = account(tx, "whole")?.expect("whole");
        remove_songs(tx, &whole, std::slice::from_ref(&t1), 100)?;
        // Sibling t2 leaves the server (marked missing) and drop_emptied runs.
        tx.execute(
            "UPDATE local_tracks SET availability = 'missing' WHERE id = ?1",
            params![&t2],
        )?;
        drop_emptied(tx, "a1")?;
        let state: Option<String> = tx
            .query_row(
                "SELECT state FROM library_user_albums WHERE user_id = 'whole' AND local_album_id = 'a1'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        assert_eq!(
            state.as_deref(),
            Some("removed"),
            "whole-mode album left with 0 visible indexed tracks must be marked removed"
        );
        Ok::<_, DbError>(())
    })
    .unwrap();
}

/// Updating only `by_album` on `library_user_track_marks` advances
/// `library_user_stats.revision` (`trg_library_user_track_marks_update`).
#[test]
fn track_mark_by_album_update_bumps_revision() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("song-by-album-rev").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    db.write_blocking(Lane::Foreground, "test.by_album_rev", |tx| {
        tx.execute(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_id, grouping_source, created_at, updated_at) VALUES \
             ('a', 'music', 'a', 'a', 'a', '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0)",
            [],
        )?;
        tx.execute(
            "INSERT INTO auth_users (id, display_name, created_at, library_mode) \
             VALUES ('u', 'u', 0, 'whole')",
            [],
        )?;
        let mut shelf = Shelf::default();
        let s1 = new_song(tx, &mut shelf, "a")?;
        tx.execute(
            "INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at, by_album) \
             VALUES ('u', ?1, 'removed', 100, 1)",
            params![&s1],
        )?;
        let rev_before: i64 = tx.query_row(
            "SELECT revision FROM library_user_stats WHERE user_id = 'u'",
            [],
            |row| row.get(0),
        )?;
        tx.execute(
            "UPDATE library_user_track_marks SET by_album = 0 WHERE user_id = 'u' AND local_track_id = ?1",
            params![&s1],
        )?;
        let rev_after: i64 = tx.query_row(
            "SELECT revision FROM library_user_stats WHERE user_id = 'u'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            rev_after,
            rev_before + 1,
            "by_album-only update must bump library_user_stats.revision"
        );
        // No-op update must NOT bump revision.
        tx.execute(
            "UPDATE library_user_track_marks SET by_album = 0 WHERE user_id = 'u' AND local_track_id = ?1",
            params![&s1],
        )?;
        let rev_noop: i64 = tx.query_row(
            "SELECT revision FROM library_user_stats WHERE user_id = 'u'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(rev_noop, rev_after, "no-op update must not bump revision");
        Ok::<_, DbError>(())
    })
    .unwrap();
}

/// Chunked `seed_on_switch` handles > 500 albums and > 500 song seeds cleanly
/// across bounded writer-lane turns without losing holdings.
#[test]
fn seed_on_switch_chunks_over_500_albums_and_songs() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("song-seed-chunk").unwrap();
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
    let db = Db::open_for_tests(&path).unwrap();
    let mut album_seeds = Vec::new();
    let mut song_seeds = Vec::new();
    db.write_blocking(Lane::Foreground, "test.seed_setup", |tx| {
        tx.execute(
            "INSERT INTO auth_users (id, display_name, created_at, library_mode) \
             VALUES ('u', 'u', 0, 'own')",
            [],
        )?;
        let mut shelf = Shelf::default();
        for i in 0..520usize {
            let aid = format!("al-{i}");
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_id, grouping_source, created_at, updated_at) VALUES \
                 (?1, 'music', ?1, ?1, ?1, '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0)",
                params![&aid],
            )?;
            let _ = new_song(tx, &mut shelf, &aid)?;
            album_seeds.push((aid, true));
        }
        for i in 0..260usize {
            let aid = format!("ps-{i}");
            tx.execute(
                "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
                 album_artist_id, grouping_source, created_at, updated_at) VALUES \
                 (?1, 'music', ?1, ?1, ?1, '00000000-0000-4000-8000-000000000002', 'automatic', 0, 0)",
                params![&aid],
            )?;
            let keep1 = new_song(tx, &mut shelf, &aid)?;
            let keep2 = new_song(tx, &mut shelf, &aid)?;
            let _unowned = new_song(tx, &mut shelf, &aid)?;
            song_seeds.push((keep1, true));
            song_seeds.push((keep2, true));
        }
        Ok::<_, DbError>(())
    })
    .unwrap();
    let person = db
        .read_blocking("test.seed_account", |conn| {
            Ok::<_, DbError>(account(conn, "u")?.expect("user"))
        })
        .unwrap();
    for chunk in album_seeds.chunks(500) {
        let p = person.clone();
        db.write_blocking(Lane::Foreground, "test.seed_albums", |tx| {
            seed_on_switch(tx, &p, chunk, &[], 1000)?;
            Ok::<_, DbError>(())
        })
        .unwrap();
    }
    // Chunk songs by album groups (keeping <= 500 estimated written rows per turn).
    for chunk in song_seeds.chunks(100) {
        let p = person.clone();
        db.write_blocking(Lane::Foreground, "test.seed_songs", |tx| {
            seed_on_switch(tx, &p, &[], chunk, 1000)?;
            Ok::<_, DbError>(())
        })
        .unwrap();
    }
    let seen_count = db
        .read_blocking("test.seed_verify", |conn| {
            Ok::<_, DbError>(sees(conn, "u")?.len())
        })
        .unwrap();
    assert_eq!(
        seen_count,
        520 + 520,
        "chunked seed_on_switch must preserve all 520 album songs + 520 partial songs and exclude 260 unowned tracks"
    );
}
