//! Where a Jam's songs go, worked out on the list in memory.
//!
//! The line names the song that plays, and only a word from the host's
//! player moves it. Two rules keep anyone's request from being lost:
//! nothing is ever given a place at or before the line's song, and a song
//! counts as played only once a word has named it. So when the line jumps
//! past requests nobody has heard, they go to right after the new song.

use std::collections::{HashMap, HashSet};

use super::{KEPT_PLAYED, MAX_SONGS};

/// A song with a place, or one that waits for it, as the rules see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Song {
    pub id: i64,
    /// Somebody other than the host asked for it.
    pub asked: bool,
    /// A word has named it.
    pub played: bool,
}

/// Where songs are given a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Spot {
    /// Right after the line's song.
    Next,
    /// At the end.
    End,
    /// After the last request still to come.
    Turn,
    /// After this song, but never before the line's.
    After(i64),
}

/// A Jam's songs in play order, those waiting for the host's OK, and the
/// song the line names, which always has a place.
#[derive(Debug, Clone)]
pub(super) struct List {
    pub songs: Vec<Song>,
    pub waiting: Vec<Song>,
    pub line: i64,
}

impl List {
    /// Give new songs places at `spot`, in their order.
    pub(super) fn put(&mut self, songs: Vec<Song>, spot: Spot) {
        // The first place a song may take: nothing goes before the line.
        let open = (self.line_at() + 1).min(self.songs.len());
        let at = match spot {
            Spot::Next => open,
            Spot::End => self.songs.len(),
            Spot::Turn => self
                .songs
                .iter()
                .rposition(|song| song.asked && !song.played)
                .map_or(open, |last| last + 1),
            Spot::After(id) => self.place_of(id).map_or(open, |at| at + 1),
        };
        let at = at.max(open);
        self.songs.splice(at..at, songs);
    }

    /// Move `ids` to `spot` in the order given, from their places or from
    /// among those waiting, which lets them in. The line's song stays.
    pub(super) fn place(&mut self, ids: &[i64], spot: Spot) {
        let songs = self.take(ids);
        self.put(songs, spot);
    }

    /// Take `ids` out, but never the line's song. Answers the songs that
    /// went, in the order given.
    pub(super) fn take(&mut self, ids: &[i64]) -> Vec<Song> {
        let wanted: HashSet<i64> = ids.iter().copied().collect();
        let line = self.line;
        let mut gone = HashMap::new();
        for list in [&mut self.songs, &mut self.waiting] {
            let goes = |song: &mut Song| song.id != line && wanted.contains(&song.id);
            gone.extend(list.extract_if(.., goes).map(|song| (song.id, song)));
        }
        ids.iter().filter_map(|id| gone.remove(id)).collect()
    }

    /// A word names `id`, which has a place: it is played, the line moves
    /// to it, and the requests passed that nobody has heard come next.
    pub(super) fn name(&mut self, id: i64) {
        let Some(at) = self.place_of(id) else { return };
        self.songs[at].played = true;
        let passed = self
            .songs
            .extract_if(..at, |song| song.asked && !song.played)
            .collect();
        self.line = id;
        self.put(passed, Spot::Next);
    }

    /// Drop the songs before the line past the last [`KEPT_PLAYED`].
    pub(super) fn drop_old(&mut self) {
        let old = self.line_at().saturating_sub(KEPT_PLAYED);
        self.songs.drain(..old);
    }

    /// How many more songs fit. Those before the line do not count.
    pub(super) fn room(&self) -> usize {
        let held = self.songs.len() - self.line_at() + self.waiting.len();
        MAX_SONGS.saturating_sub(held)
    }

    /// Where `id` is in play order, if it has a place.
    pub(super) fn place_of(&self, id: i64) -> Option<usize> {
        self.songs.iter().position(|song| song.id == id)
    }

    /// Every song's id, those with a place and those waiting.
    pub(super) fn ids(&self) -> impl Iterator<Item = i64> {
        let songs = self.songs.iter().chain(&self.waiting);
        songs.map(|song| song.id)
    }

    pub(super) fn line_at(&self) -> usize {
        self.place_of(self.line).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `h` is the host's own song and `s` a request, `*` played, `[x]` the
    /// line's song (played too), and the songs after `|` wait.
    #[rustfmt::skip]
    const TABLE: &[(&str, &str, &str, &str)] = &[
        ("a request, none to come", "h1* [h2] h3 h4", "s1 Turn", "h1* [h2] s1 h3 h4"),
        ("after the last to come", "h1* [h2] s1 h3 h4", "s2 Turn", "h1* [h2] s1 s2 h3 h4"),
        ("a request already heard is not to come", "h1* s1* [h2] h3", "s2 Turn", "h1* s1* [h2] s2 h3"),
        ("nor is the one playing", "h1* [s1] h2", "s2 Turn", "h1* [s1] s2 h2"),
        ("the host went back: heard ones after the line", "[h1] s1* s2* h2* h3", "s3 Turn", "[h1] s3 s1* s2* h2* h3"),
        ("a request the host dragged far down", "[h1] h2 h3 s1 h4", "s2 Turn", "[h1] h2 h3 s1 s2 h4"),
        ("an album of requests stays together", "[h1] s1 h2", "s2 s3 s4 Turn", "[h1] s1 s2 s3 s4 h2"),
        ("the host adds", "h1* [h2] s1 h3", "h4 End", "h1* [h2] s1 h3 h4"),
        ("the host plays next", "h1* [h2] s1 h3", "h4 h5 Next", "h1* [h2] h4 h5 s1 h3"),
        ("a Jam of one song", "[h1]", "s1 Turn", "[h1] s1"),
        ("a song that waits has no place", "[h1] h2", "s1 waits", "[h1] h2 | s1"),
        ("let in", "[h1] s1 h2 | s2 s3", "s2 Turn", "[h1] s1 s2 h2 | s3"),
        ("let all in, order kept", "[h1] h2 | s1 s2 s3", "s1 s2 s3 Turn", "[h1] s1 s2 s3 h2"),
        ("let in late, its time has passed", "h1* h2* h3* [h4] h5 | s1", "s1 Turn", "h1* h2* h3* [h4] s1 h5"),
        ("let in at a row", "[h1] h2 h3 | s1", "s1 After h2", "[h1] h2 s1 h3"),
        ("drag", "[h1] h2 h3 h4", "h4 After h2", "[h1] h2 h4 h3"),
        ("drag after a heard song", "h1* h2* [h3] h4 h5", "h5 After h1", "h1* h2* [h3] h5 h4"),
        ("drag to the top", "h1* [h2] h3 h4", "h4 After h2", "h1* [h2] h4 h3"),
        ("drag a heard one up again", "s1* [h2] h3 h4", "s1 After h3", "[h2] h3 s1* h4"),
        ("the next song", "[h1] s1 h2", "word s1", "h1* [s1] h2"),
        ("the host jumps over requests", "[h1] s1 s2 h2 h3", "word h3", "h1* h2 [h3] s1 s2"),
        ("those passed go before those after", "[h1] s1 h2 s2 h3", "word h2", "h1* [h2] s1 s2 h3"),
        ("from request to request", "[h1] s1 s2 s3 h2", "word s3", "h1* [s3] s1 s2 h2"),
        ("back to an earlier song", "h1* s1* s2* [h2] h3", "word h1", "[h1] s1* s2* h2* h3"),
        ("and on again: heard ones stay", "[h1] s1* s2* h2* h3", "word h3", "h1* s1* s2* h2* [h3]"),
        ("and on again, one unheard among them", "[h1] s1* s2 h2* h3", "word h3", "h1* s1* h2* [h3] s2"),
        ("the same song again", "h1* [h2] s1", "word h2", "h1* [h2] s1"),
        ("take out", "[h1] s1 h2 | s2", "s1 s2 out", "[h1] h2"),
        ("a Clear that names the line too", "h1* [h2] s1 h3", "h2 s1 h3 out", "h1* [h2]"),
    ];

    /// `h3` is song 3 and `s3` song 103.
    fn song(text: &str) -> Song {
        let name = text.trim_matches(['[', ']', '*']);
        let number: i64 = name[1..].parse().unwrap();
        let asked = name.starts_with('s');
        Song {
            id: if asked { 100 + number } else { number },
            asked,
            played: name != text,
        }
    }

    fn read(text: &str) -> List {
        let (songs, waiting) = text.split_once('|').unwrap_or((text, ""));
        let line = songs.split(' ').find(|song| song.starts_with('['));
        List {
            line: song(line.unwrap()).id,
            songs: songs.split_whitespace().map(song).collect(),
            waiting: waiting.split_whitespace().map(song).collect(),
        }
    }

    fn write(list: &List) -> String {
        let name = |song: &Song| match (song.asked, song.id) {
            (true, id) => format!("s{}", id - 100),
            (false, id) => format!("h{id}"),
        };
        let mut out: Vec<String> = Vec::new();
        for song in &list.songs {
            out.push(match (song.id == list.line, song.played) {
                (true, true) => format!("[{}]", name(song)),
                (true, false) => format!("[{} not marked]", name(song)),
                (false, true) => format!("{}*", name(song)),
                (false, false) => name(song),
            });
        }
        if !list.waiting.is_empty() {
            out.push("|".to_owned());
            out.extend(list.waiting.iter().map(name));
        }
        out.join(" ")
    }

    fn run(list: &mut List, does: &str) {
        if let Some(named) = does.strip_prefix("word ") {
            return list.name(song(named).id);
        }
        let (does, spot) = match does.split_once(" After ") {
            Some((songs, after)) => (songs, Some(Spot::After(song(after).id))),
            None => {
                let (songs, last) = does.rsplit_once(' ').unwrap();
                let spot = match last {
                    "Next" => Some(Spot::Next),
                    "End" => Some(Spot::End),
                    "Turn" => Some(Spot::Turn),
                    "waits" | "out" => None,
                    other => panic!("{other}"),
                };
                (songs, spot)
            }
        };
        let songs: Vec<Song> = does.split(' ').map(song).collect();
        let ids: Vec<i64> = songs.iter().map(|song| song.id).collect();
        let held = |id| {
            [&list.songs, &list.waiting]
                .iter()
                .any(|l| l.iter().any(|s| s.id == id))
        };
        match (held(ids[0]), spot) {
            (true, Some(spot)) => list.place(&ids, spot),
            (true, None) => drop(list.take(&ids)),
            (false, Some(spot)) => list.put(songs, spot),
            (false, None) => list.waiting.extend(songs),
        }
    }

    #[test]
    fn every_song_goes_where_the_table_says() {
        let mut wrong = Vec::new();
        for (row, (case, before, does, after)) in TABLE.iter().enumerate() {
            let mut list = read(before);
            assert_eq!(write(&list), *before, "the row reads back");
            run(&mut list, does);
            let got = write(&list);
            if got != *after {
                wrong.push(format!("{}. {case}: {got}, not {after}", row + 1));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    struct Random(u64);

    impl Random {
        /// A number below `limit` (xorshift64).
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % limit as u64) as usize
        }

        fn one_of(&mut self, songs: &[Song]) -> Option<i64> {
            (!songs.is_empty()).then(|| songs[self.below(songs.len())].id)
        }
    }

    /// Parties nobody planned. Whatever the host and the others do, the
    /// line's song keeps its place and no request is passed unheard, so
    /// playing on to the end names every request nobody took out.
    #[test]
    fn no_request_is_lost_in_random_parties() {
        let mut random = Random(0x9E37_79B9_7F4A_7C15);
        for party in 0..2_000 {
            let mut next_id = 0;
            let mut new = |count: usize, asked: bool| -> Vec<Song> {
                (0..count)
                    .map(|_| {
                        next_id += 1;
                        Song {
                            id: next_id,
                            asked,
                            played: false,
                        }
                    })
                    .collect()
            };
            let mut songs = new(1 + random.below(8), false);
            songs[0].played = true;
            let mut list = List {
                line: songs[0].id,
                songs,
                waiting: Vec::new(),
            };
            // What the host's player holds, which may be an old copy.
            let mut held = list.songs.clone();
            let mut named = HashSet::from([list.line]);
            let mut asked = HashSet::new();
            let mut out = HashSet::new();
            for _ in 0..5 + random.below(60) {
                match random.below(12) {
                    0..=2 => {
                        let songs = new(1 + random.below(3), true);
                        asked.extend(songs.iter().map(|song| song.id));
                        if random.below(2) == 0 {
                            list.waiting.extend(songs);
                        } else {
                            list.put(songs, Spot::Turn);
                        }
                        list.drop_old();
                    }
                    3 => {
                        let spot = [Spot::Next, Spot::End][random.below(2)];
                        list.put(new(1 + random.below(3), false), spot);
                        list.drop_old();
                    }
                    4 => {
                        if let Some(id) = random.one_of(&list.waiting) {
                            let spot = random.one_of(&list.songs).map_or(Spot::Turn, Spot::After);
                            let spot = [Spot::Turn, spot][random.below(2)];
                            list.place(&[id], spot);
                        }
                    }
                    5 => {
                        let moved = random.one_of(&list.songs);
                        let after = random.one_of(&list.songs);
                        if let (Some(moved), Some(after)) = (moved, after)
                            && moved != after
                        {
                            list.place(&[moved], Spot::After(after));
                        }
                    }
                    6 => {
                        let picked = [&list.songs, &list.waiting][random.below(2)];
                        if let Some(id) = random.one_of(picked) {
                            out.extend(list.take(&[id]).iter().map(|song| song.id));
                        }
                    }
                    // A jump to any song, ahead or back.
                    7 => {
                        if let Some(id) = random.one_of(&list.songs) {
                            list.name(id);
                            named.insert(id);
                        }
                    }
                    8 => held.clone_from(&list.songs),
                    // The player goes on to the next song of what it holds.
                    // One that is gone is refused, and it goes past it.
                    _ => {
                        let at = held.iter().position(|song| song.id == list.line);
                        let next = held[at.map_or(0, |at| at + 1)..]
                            .iter()
                            .find(|song| list.place_of(song.id).is_some());
                        match next {
                            Some(song) => {
                                list.name(song.id);
                                named.insert(song.id);
                            }
                            None => held.clone_from(&list.songs),
                        }
                    }
                }
                let line = list.place_of(list.line);
                let line = line.unwrap_or_else(|| panic!("party {party}: no line: {list:?}"));
                let passed = list.songs[..line].iter().find(|s| s.asked && !s.played);
                assert_eq!(passed, None, "party {party}: {list:?}");
            }
            let waiting: Vec<i64> = list.waiting.iter().map(|song| song.id).collect();
            list.place(&waiting, Spot::Turn);
            // No song that was heard comes again, so this many words do.
            for _ in list.line_at() + 1..list.songs.len() {
                let id = list.songs[list.line_at() + 1].id;
                list.name(id);
                named.insert(id);
            }
            let left = list.songs.len() - 1 - list.line_at();
            assert_eq!(left, 0, "party {party} plays songs again: {list:?}");
            let lost: Vec<_> = asked
                .iter()
                .filter(|id| !named.contains(id) && !out.contains(id))
                .collect();
            assert!(lost.is_empty(), "party {party} lost {lost:?}: {list:?}");
        }
    }
}
