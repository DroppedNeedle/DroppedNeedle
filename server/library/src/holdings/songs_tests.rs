//! Random lives of a few libraries against a plain model of the rules in
//! [`super`]. The model knows songs and wishes, not rows: which albums a
//! person has whole, which songs they see and which they took out when.

use std::collections::{BTreeMap, BTreeSet};

use droppedneedle_kernel::db::{Db, DbError, Lane};
use rusqlite::{Connection, params};

use super::super::{
    Holder, Wants, account, add, bind_view, follow_album, follow_moved_albums, land, remove,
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
