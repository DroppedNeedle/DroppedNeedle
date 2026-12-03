//! Playlist import: extended M3U and CSV into entries, and the match
//! against the library's live tracks. No fuzzy matching: a path, or the
//! folded title and artist, or nothing.

use std::collections::HashMap;

use droppedneedle_kernel::db::fold_text;
use droppedneedle_kernel::playlist_files::{FORMULA_GUARD, starts_formula};

use super::models::{ImportFormat, ImportUnmatched, ImportUnmatchedReason};
use crate::local::sql::ImportTrack;

/// Largest playlist file one import accepts, bytes.
pub(crate) const MAX_IMPORT_BYTES: usize = 2 * 1024 * 1024;
/// Most entries one import reads; the rest are only counted.
pub(crate) const MAX_IMPORT_ENTRIES: usize = 10_000;
/// The export's own column order, read when a CSV names no known column:
/// title, artist, album, album artist, duration, path.
const EXPORT_COLUMNS: Columns = Columns {
    title: Some(0),
    artist: Some(1),
    album: Some(2),
    path: Some(5),
    track_number: None,
    disc_number: None,
    isrc: None,
};
/// Header names each column is read from, lowercased. The header test and
/// the column lookup both read these, so they cannot drift apart.
const TITLE_NAMES: &[&str] = &["title", "track name", "track", "name", "song"];
const ARTIST_NAMES: &[&str] = &["artist", "artist name", "artist name(s)", "artists"];
const ALBUM_NAMES: &[&str] = &["album", "album name"];
const PATH_NAMES: &[&str] = &["path"];
/// Track and disc numbers, read when the export writes them.
const TRACK_NUMBER_NAMES: &[&str] = &["track number", "track no"];
const DISC_NUMBER_NAMES: &[&str] = &["disc number", "disc no", "disc", "disk number"];
/// The song's ISRC, which Exportify and others write.
const ISRC_NAMES: &[&str] = &["isrc"];
/// Other columns the common exports write. They mark a header row but are
/// not read.
const OTHER_NAMES: &[&str] = &["album artist", "duration"];

/// One entry read from a playlist file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedEntry {
    /// Track title, empty when the file names none.
    pub title: String,
    /// Artist, empty when the file names none.
    pub artist: String,
    /// Album, empty when the file names none.
    pub album: String,
    /// The file the entry names, as the file spells it; empty when it
    /// names none.
    pub path: String,
    /// Track number the file gives, when it gives one.
    pub track_number: Option<i32>,
    /// Disc number the file gives, when it gives one.
    pub disc_number: Option<i32>,
    /// The ISRC the file gives, uppercased, when it gives a well-formed one.
    pub isrc: Option<String>,
}

/// What a file holds: its first [`MAX_IMPORT_ENTRIES`] entries in file
/// order, and how many more it has.
#[derive(Debug, Default)]
pub(crate) struct Parsed {
    /// The entries read.
    pub entries: Vec<ParsedEntry>,
    /// Entries past the limit, counted but not read.
    pub over_limit: usize,
}

impl Parsed {
    /// Keep the entry `read` makes while under the limit, else count it.
    fn take(&mut self, read: impl FnOnce() -> ParsedEntry) {
        if self.entries.len() < MAX_IMPORT_ENTRIES {
            self.entries.push(read());
        } else {
            self.over_limit += 1;
        }
    }
}

/// The entries a file holds, up to the limit. A byte-order mark that starts
/// the file is not content.
pub(crate) fn parse(format: ImportFormat, content: &str) -> Parsed {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    match format {
        ImportFormat::M3u8 => parse_m3u(content),
        ImportFormat::Csv => parse_csv(content),
    }
}

/// The report row for one entry that did not become a track.
pub(crate) fn unmatched(entry: &ParsedEntry, reason: ImportUnmatchedReason) -> ImportUnmatched {
    let title = entry.title.trim();
    ImportUnmatched {
        title: if title.is_empty() {
            path_title(&entry.path)
        } else {
            title.to_owned()
        },
        artist: entry.artist.trim().to_owned(),
        reason,
    }
}

/// Extended M3U: an `#EXTINF` line names the next path's artist and title,
/// and an `#EXTALB:` line its album; a path-only file names neither. Other
/// directives are skipped. Most players write `<artist> - <title>`, some
/// `<title> - <artist>`; which one a file uses is decided once for the
/// whole file ([`title_first`]).
fn parse_m3u(content: &str) -> Parsed {
    let mut read: Vec<(Option<&str>, &str, &str)> = Vec::new();
    let mut pending: Option<&str> = None;
    let mut album: Option<&str> = None;
    let mut over_limit = 0usize;
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            pending = Some(rest);
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTALB:") {
            album = Some(rest.trim());
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if read.len() < MAX_IMPORT_ENTRIES {
            read.push((pending.take(), album.take().unwrap_or_default(), line));
        } else {
            pending.take();
            album.take();
            over_limit += 1;
        }
    }
    let swapped = title_first(&read);
    let entries = read
        .into_iter()
        .map(|(extinf, album, path)| {
            let (artist, title) = match extinf {
                Some(rest) => extinf_names(rest, swapped),
                None => (String::new(), path_title(path)),
            };
            ParsedEntry {
                title,
                artist,
                album: album.to_owned(),
                path: path.to_owned(),
                track_number: None,
                disc_number: None,
                isrc: None,
            }
        })
        .collect();
    Parsed {
        entries,
        over_limit,
    }
}

/// Whether a file's `#EXTINF` labels read `<title> - <artist>`. Each entry
/// whose file name holds one side of its label and not the other votes for
/// that side being the title; the file is title first only when such
/// votes are at least three, outnumber entries matching both sides, and
/// outnumber the others two to one, so an ordinary file, or one that can't
/// tell, reads artist first.
fn title_first(read: &[(Option<&str>, &str, &str)]) -> bool {
    let (mut title_first, mut artist_first, mut both) = (0usize, 0usize, 0usize);
    for (extinf, _, path) in read {
        if is_http_url(path) {
            continue;
        }
        let Some((left, right)) = extinf.map(|rest| extinf_names(rest, false)) else {
            continue;
        };
        let (left, right) = (vote_text(&left), vote_text(&right));
        if left.is_empty() || right.is_empty() {
            continue;
        }
        let name = vote_text(&path_title(path));
        match (contains_term(&name, &left), contains_term(&name, &right)) {
            (true, false) => title_first += 1,
            (false, true) => artist_first += 1,
            (true, true) => both += 1,
            (false, false) => {}
        }
    }
    title_first >= 3 && title_first > both && title_first >= artist_first.saturating_mul(2)
}

/// Whether `path` is an HTTP or HTTPS URL, which carries no local file name
/// to vote on `#EXTINF` label order.
fn is_http_url(path: &str) -> bool {
    let path = path.trim();
    path.get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
        || path
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
}

/// Fold and normalize text for label-order voting, turning punctuation and
/// underscores into spaces so filename sanitization does not hide a title.
fn vote_text(value: &str) -> String {
    let folded = fold_text(value);
    let cleaned: String = folded
        .chars()
        .map(|ch| if ch.is_alphanumeric() { ch } else { ' ' })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `haystack` contains `needle` with no immediately adjacent ASCII
/// letter, so short names do not match inside unrelated words.
fn contains_term(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut offset = 0;
    while let Some(rel) = haystack[offset..].find(needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let before = haystack[..start].chars().next_back();
        let after = haystack[end..].chars().next();
        if !before.is_some_and(|ch| ch.is_ascii_alphabetic())
            && !after.is_some_and(|ch| ch.is_ascii_alphabetic())
        {
            return true;
        }
        let Some(ch) = haystack[start..].chars().next() else {
            break;
        };
        offset = start + ch.len_utf8();
    }
    false
}

/// Artist and title from an `#EXTINF` tail, `<seconds>,<left> - <right>`.
/// When `swapped` is true, the label is `<title> - <artist>`, split on the
/// last ` - ` so a title with its own ` - ` stays intact. A label with no
/// ` - ` is a title alone, with the artist empty.
fn extinf_names(rest: &str, swapped: bool) -> (String, String) {
    let label = rest.split_once(',').map_or(rest, |(_, label)| label).trim();
    let split = if swapped {
        label
            .rsplit_once(" - ")
            .map(|(title, artist)| (artist, title))
    } else {
        label.split_once(" - ")
    };
    match split {
        Some((artist, title)) => (artist.trim().to_owned(), title.trim().to_owned()),
        None => (String::new(), label.to_owned()),
    }
}

/// Where a CSV keeps each name, by column.
#[derive(Debug, Clone, Copy)]
struct Columns {
    title: Option<usize>,
    artist: Option<usize>,
    album: Option<usize>,
    path: Option<usize>,
    track_number: Option<usize>,
    disc_number: Option<usize>,
    isrc: Option<usize>,
}

impl Columns {
    /// The columns a header row names, or `None` when the row names no
    /// known column and so is not a header.
    fn of_header(row: &[String]) -> Option<Self> {
        let header: Vec<String> = row.iter().map(|cell| cell.trim().to_lowercase()).collect();
        // The first listed name that some cell holds wins, so a track-number
        // column ahead of the title is not taken for the title.
        let column = |aliases: &[&str]| {
            aliases
                .iter()
                .find_map(|alias| header.iter().position(|cell| cell == alias))
        };
        let names = [
            TITLE_NAMES,
            ARTIST_NAMES,
            ALBUM_NAMES,
            PATH_NAMES,
            TRACK_NUMBER_NAMES,
            DISC_NUMBER_NAMES,
            ISRC_NAMES,
            OTHER_NAMES,
        ];
        let is_header = header
            .iter()
            .any(|cell| names.iter().any(|aliases| aliases.contains(&cell.as_str())));
        if !is_header {
            return None;
        }
        Some(Self {
            title: column(TITLE_NAMES),
            artist: column(ARTIST_NAMES),
            album: column(ALBUM_NAMES),
            path: column(PATH_NAMES),
            track_number: column(TRACK_NUMBER_NAMES),
            disc_number: column(DISC_NUMBER_NAMES),
            isrc: column(ISRC_NAMES),
        })
    }
}

/// CSV with a header row when the first row names a known column, else
/// the export's own column order. Columns are matched case-insensitively
/// and may be reordered; other columns are ignored.
fn parse_csv(content: &str) -> Parsed {
    let mut parsed = Parsed::default();
    let mut columns: Option<Columns> = None;
    for_each_csv_row(content, |row| {
        let columns = match columns {
            Some(columns) => columns,
            None => match Columns::of_header(&row) {
                Some(header) => {
                    columns = Some(header);
                    return;
                }
                None => *columns.insert(EXPORT_COLUMNS),
            },
        };
        parsed.take(|| csv_entry(&row, columns));
    });
    parsed
}

fn csv_entry(row: &[String], columns: Columns) -> ParsedEntry {
    let cell = |at: Option<usize>| {
        at.and_then(|at| row.get(at))
            .map(|cell| unguarded(cell).trim().to_owned())
            .unwrap_or_default()
    };
    ParsedEntry {
        title: cell(columns.title),
        artist: cell(columns.artist),
        album: cell(columns.album),
        path: cell(columns.path),
        track_number: number(row, columns.track_number),
        disc_number: number(row, columns.disc_number),
        isrc: isrc(&cell(columns.isrc)),
    }
}

/// An ISRC cell as stored: uppercased, without the hyphens some exports
/// write, and only when it is well formed.
fn isrc(cell: &str) -> Option<String> {
    let isrc: String = cell
        .chars()
        .filter(|character| *character != '-')
        .collect::<String>()
        .trim()
        .to_ascii_uppercase();
    is_isrc(&isrc).then_some(isrc)
}

/// `CC XXX YY NNNNN`: two letters, three letters or digits, then seven
/// digits.
use droppedneedle_kernel::text::is_isrc;

/// A number cell, also read as `1/12` when an export writes the pair.
fn number(row: &[String], at: Option<usize>) -> Option<i32> {
    let cell = row.get(at?)?.trim();
    let first = cell.split('/').next()?.trim();
    first.parse().ok()
}

/// A CSV field without the quote an export puts before a field a
/// spreadsheet would run as a formula.
fn unguarded(cell: &str) -> &str {
    match cell.strip_prefix(FORMULA_GUARD) {
        Some(rest) if starts_formula(rest) => rest,
        _ => cell,
    }
}

/// Each CSV row in order, RFC 4180: quoted fields carry commas and line
/// breaks, and a doubled quote inside one is a quote. Rows of only blank
/// cells are skipped.
fn for_each_csv_row(content: &str, mut each: impl FnMut(Vec<String>)) {
    let mut emit = |row: Vec<String>| {
        if row.iter().any(|cell| !cell.trim().is_empty()) {
            each(row);
        }
    };
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = content.chars().peekable();
    while let Some(ch) = chars.next() {
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        match ch {
            '"' if field.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' | '\n' => {
                if ch == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                row.push(std::mem::take(&mut field));
                emit(std::mem::take(&mut row));
            }
            _ => field.push(ch),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        emit(row);
    }
}

/// A file name read as a title, for an entry that names none.
fn path_title(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
        _ => name.to_owned(),
    }
}

/// The library side of matching, built once per import. Paths win over
/// names; equal matches keep the first track read.
pub(crate) struct ImportIndex {
    by_path: HashMap<String, String>,
    by_names: HashMap<(String, String), String>,
    by_names_album: HashMap<(String, String, String), String>,
    /// The longest stored path, bytes: no longer path can match one.
    max_path_len: usize,
}

impl ImportIndex {
    /// An index over the live tracks, in id order so equal matches pick
    /// the same track every time.
    pub(crate) fn new(mut tracks: Vec<ImportTrack>) -> Self {
        tracks.sort_by(|left, right| left.id.cmp(&right.id));
        let mut by_path = HashMap::with_capacity(tracks.len());
        let mut by_names = HashMap::with_capacity(tracks.len());
        let mut by_names_album = HashMap::with_capacity(tracks.len());
        let mut max_path_len = 0;
        for track in tracks {
            if let Some(artist) = track.artist_name_folded {
                by_names_album
                    .entry((
                        track.title_folded.clone(),
                        artist.clone(),
                        track.album_title_folded,
                    ))
                    .or_insert_with(|| track.id.clone());
                by_names
                    .entry((track.title_folded, artist))
                    .or_insert_with(|| track.id.clone());
            }
            max_path_len = max_path_len.max(track.relative_path.len());
            by_path.entry(track.relative_path).or_insert(track.id);
        }
        Self {
            by_path,
            by_names,
            by_names_album,
            max_path_len,
        }
    }

    /// The id of the track `entry` names: the exact path, then the import
    /// path ending at a folder boundary with the stored one, then the
    /// folded title, artist and album, then the folded title and artist.
    /// A credit that names several artists is tried once more under its
    /// first one, with its album. Windows separators read as folders too.
    /// Only a path or tail no longer than the longest stored path is
    /// looked up, so a long path costs one pass over it rather than a hash
    /// of every tail.
    pub(crate) fn find(&self, entry: &ParsedEntry) -> Option<&str> {
        let path = entry.path.trim().replace('\\', "/");
        let mut rest = path.as_str();
        loop {
            if rest.len() <= self.max_path_len
                && let Some(id) = self.by_path.get(rest)
            {
                return Some(id);
            }
            match rest.split_once('/') {
                Some((_, tail)) => rest = tail,
                None => break,
            }
        }
        let title = fold_text(entry.title.trim());
        let artist = fold_text(entry.artist.trim());
        if title.is_empty() || artist.is_empty() {
            return None;
        }
        let album = fold_text(entry.album.trim());
        if let Some(id) = self.by_names(&title, &artist, &album) {
            return Some(id);
        }
        // The album must match too, so a same-title song by another artist
        // is not taken for this one.
        let first_credit = entry.artist.split([',', ';']).next().unwrap_or_default();
        let first = fold_text(first_credit.trim());
        if album.is_empty() || first.is_empty() || first == artist {
            return None;
        }
        self.by_names_album
            .get(&(title, first, album))
            .map(String::as_str)
    }

    /// The track with this folded title and artist, preferring one on the
    /// folded album when an album is given.
    fn by_names(&self, title: &str, artist: &str, album: &str) -> Option<&str> {
        if !album.is_empty() {
            let key = (title.to_owned(), artist.to_owned(), album.to_owned());
            if let Some(id) = self.by_names_album.get(&key) {
                return Some(id.as_str());
            }
        }
        let key = (title.to_owned(), artist.to_owned());
        self.by_names.get(&key).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;

    #[test]
    fn artist_first_filenames_with_sanitized_or_truncated_titles_stay_artist_first() {
        let m3u = "\
#EXTM3U
#EXTINF:380,The Who - Who Are You?
/music/The Who - Who Are You_.flac
#EXTINF:370,David Bowie - \"Heroes\"
/music/David Bowie - Heroes.flac
#EXTINF:810,Pink Floyd - Shine On: Part I
/music/Pink Floyd - Shine On_ Part I.flac
#EXTINF:300,Sufjan Stevens - The Black Hawk War, or, How to Demolish an Entire Civilization
/music/Sufjan Stevens - The Black Hawk War, or, How to Demolish.flac
#EXTINF:290,Fiona Apple - Every Single Night Across the Whole Wide World
/music/Fiona Apple - Every Single Night Across.flac
#EXTINF:280,Red Sparowes - Buildings Began to Stretch Wide Across the Sky
/music/Red Sparowes - Buildings Began to Stretch.flac
#EXTINF:200,Portishead - Mysterons
/music/Portishead - Mysterons.flac
";
        let parsed = parse(ImportFormat::M3u8, m3u);
        assert_eq!(parsed.entries.len(), 7);
        assert_eq!(parsed.entries[0].artist, "The Who");
        assert_eq!(parsed.entries[0].title, "Who Are You?");
        assert_eq!(parsed.entries[1].artist, "David Bowie");
        assert_eq!(parsed.entries[1].title, "\"Heroes\"");
        assert_eq!(parsed.entries[2].artist, "Pink Floyd");
        assert_eq!(parsed.entries[2].title, "Shine On: Part I");
        assert_eq!(parsed.entries[3].artist, "Sufjan Stevens");
        assert_eq!(
            parsed.entries[3].title,
            "The Black Hawk War, or, How to Demolish an Entire Civilization"
        );
        assert_eq!(parsed.entries[6].artist, "Portishead");
        assert_eq!(parsed.entries[6].title, "Mysterons");
    }

    #[test]
    fn short_artist_names_do_not_match_inside_unrelated_filename_words() {
        let m3u = "\
#EXTM3U
#EXTINF:180,A - Nothing
/music/A/track01.mp3
#EXTINF:190,A - Starbucks
/music/A/track02.mp3
#EXTINF:200,M - Pop Muzik
/music/M/01_My_Song.mp3
#EXTINF:210,M - Moonlight and Muzak
/music/M/02_More_Music.mp3
";
        let parsed = parse(ImportFormat::M3u8, m3u);
        assert_eq!(parsed.entries.len(), 4);
        assert_eq!(parsed.entries[0].artist, "A");
        assert_eq!(parsed.entries[0].title, "Nothing");
        assert_eq!(parsed.entries[2].artist, "M");
        assert_eq!(parsed.entries[2].title, "Pop Muzik");
    }

    #[test]
    fn title_first_labels_with_multiple_separators_keep_last_part_as_artist() {
        let m3u = "\
#EXTM3U
#EXTINF:355,Bohemian Rhapsody - Remastered 2011 - Queen
/music/Queen/01 Bohemian Rhapsody - Remastered 2011.flac
#EXTINF:296,Somebody to Love - Remastered 2011 - Queen
/music/Queen/02 Somebody to Love - Remastered 2011.flac
#EXTINF:210,Don't Stop Me Now - Queen
/music/Queen/03 Don't Stop Me Now.flac
";
        let parsed = parse(ImportFormat::M3u8, m3u);
        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(
            parsed.entries[0].title,
            "Bohemian Rhapsody - Remastered 2011"
        );
        assert_eq!(parsed.entries[0].artist, "Queen");
        assert_eq!(
            parsed.entries[1].title,
            "Somebody to Love - Remastered 2011"
        );
        assert_eq!(parsed.entries[1].artist, "Queen");
        assert_eq!(parsed.entries[2].title, "Don't Stop Me Now");
        assert_eq!(parsed.entries[2].artist, "Queen");
    }

    #[test]
    fn entries_past_import_limit_are_only_counted_and_do_not_vote() {
        let mut m3u = String::from("#EXTM3U\n");
        for i in 0..MAX_IMPORT_ENTRIES {
            let _ = writeln!(
                m3u,
                "#EXTINF:200,Portishead - Track {i}\n/music/01 Track {i}.flac"
            );
        }
        for i in 0..50_000 {
            let _ = writeln!(
                m3u,
                "#EXTINF:200,Other {i} - Nobody\n/music/01 Other {i}.flac"
            );
        }
        let parsed = parse(ImportFormat::M3u8, &m3u);
        assert_eq!(parsed.entries.len(), MAX_IMPORT_ENTRIES);
        assert_eq!(parsed.over_limit, 50_000);
        assert_eq!(parsed.entries[0].artist, "Portishead");
        assert_eq!(parsed.entries[0].title, "Track 0");
    }

    #[test]
    fn http_urls_do_not_vote_on_label_order() {
        let m3u = "\
#EXTM3U
#EXTINF:305,Portishead - Mysterons
https://example.com/stream?artist=Portishead&id=1
#EXTINF:254,Portishead - Sour Times
HTTP://example.com/stream?artist=Portishead&id=2
#EXTINF:200,Portishead - Roads
https://example.com/stream?artist=Portishead&id=3
";
        let parsed = parse(ImportFormat::M3u8, m3u);
        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(parsed.entries[0].artist, "Portishead");
        assert_eq!(parsed.entries[0].title, "Mysterons");
        assert_eq!(parsed.entries[1].artist, "Portishead");
        assert_eq!(parsed.entries[1].title, "Sour Times");
        assert_eq!(parsed.entries[2].artist, "Portishead");
        assert_eq!(parsed.entries[2].title, "Roads");
    }
}
