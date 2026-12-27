//! Path-derived names for the catalog: the album grouper and
//! filename parser: the grouping directory an album keys on (disc folders
//! fold into their parent) and the best-effort artist, album, title, and
//! track number for files whose tags leave them out. Also the keys artist
//! rows are found by, which the v2 export uses to key carried artists.

use std::path::Path;

use sha2::{Digest as _, Sha256};

/// The catalog's "Various Artists" sentinel (seeded by the baseline).
pub const VARIOUS_ARTISTS_ID: &str = "00000000-0000-4000-8000-000000000001";
/// The catalog's "Unknown Artist" sentinel (seeded by the baseline).
pub const UNKNOWN_ARTIST_ID: &str = "00000000-0000-4000-8000-000000000002";
/// The name a credit with no artist gets, keyed to the sentinel.
pub const UNKNOWN_ARTIST: &str = "Unknown Artist";
/// The album artist of a compilation whose files name none.
pub const VARIOUS_ARTISTS: &str = "Various Artists";

/// The album artist of a file with no album artist tag: "Various Artists"
/// when it is flagged as a compilation, else its artist without a featured
/// part. Empty when the file names no artist either, so path naming applies.
#[must_use]
pub fn untagged_album_artist(compilation: bool, artist: &str) -> &str {
    let artist = artist.trim();
    if artist.is_empty() {
        ""
    } else if compilation {
        VARIOUS_ARTISTS
    } else {
        without_featured(artist)
    }
}

/// A credit without its featured part: "A feat. B", "A ft. B",
/// "A featuring B", "A (feat. B)" and "A [ft. B]" are "A", whatever the case.
/// "&", ",", " x ", "with", "vs" and a bare unbracketed "feat" never cut.
#[must_use]
pub fn without_featured(credit: &str) -> &str {
    crate::matching::strings::strip_featuring_boundary(credit)
}

/// A stable UUID-shaped id from a namespaced key.
pub(crate) fn stable_id(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// The artist row a credit's trimmed name and sort name key to. The sort
/// name is the file's only when its side lists a single artist.
#[must_use]
pub fn artist_key(name: &str, sort_name: Option<&str>) -> String {
    if name == UNKNOWN_ARTIST {
        return UNKNOWN_ARTIST_ID.to_owned();
    }
    stable_id(&format!("artist:{name}:{}", sort_name.unwrap_or("")))
}

/// What two artist names share when they are one name: capitals, spacing
/// and the accents of Latin letters aside. Decomposed, the marks
/// (U+0300 to U+036F) that follow a Latin letter are dropped, then the
/// name is composed again, case-folded and its spacing collapsed. Marks in
/// any other script are kept, since there they make another name
/// ("Йода" and "Иода", "ガゼット" and "カセット").
#[must_use]
pub fn artist_name_key(name: &str) -> String {
    if name.is_ascii() {
        return droppedneedle_kernel::db::fold::fold_ascii_collapse(name);
    }
    use unicode_normalization::UnicodeNormalization as _;
    let mut kept = String::with_capacity(name.len());
    let mut after_latin = false;
    for ch in name.nfd() {
        if ('\u{300}'..='\u{36f}').contains(&ch) {
            if !after_latin {
                kept.push(ch);
            }
            continue;
        }
        after_latin = is_latin_letter(ch);
        kept.push(ch);
    }
    let composed: String = kept.nfc().collect();
    caseless::default_case_fold_str(&composed)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A letter of the Latin script, by its Unicode blocks.
#[must_use]
pub fn is_latin_letter(ch: char) -> bool {
    ch.is_alphabetic()
        && matches!(ch,
            'A'..='Z'
            | 'a'..='z'
            | '\u{aa}'
            | '\u{ba}'
            | '\u{c0}'..='\u{24f}'
            | '\u{250}'..='\u{2af}'
            | '\u{1d00}'..='\u{1dbf}'
            | '\u{1e00}'..='\u{1eff}'
            | '\u{2c60}'..='\u{2c7f}'
            | '\u{a720}'..='\u{a7ff}'
            | '\u{ab30}'..='\u{ab6f}'
            | '\u{ff21}'..='\u{ff3a}'
            | '\u{ff41}'..='\u{ff5a}')
}

/// The artist row for a credit with the lowercased MusicBrainz id `mbid`
/// whose name row is proven to be another artist.
#[must_use]
pub fn artist_mbid_key(mbid: &str) -> String {
    stable_id(&format!("artist-mbid:{mbid}"))
}

/// True for a disc folder name like `CD1`, `Disc 02`, `(Vol. 3)`, matched
/// case-insensitively with balanced parentheses, or a medium format and
/// its number like `12" Vinyl 01`, the folders the multi-disc naming preset
/// writes.
pub fn is_disc_directory(segment: &str) -> bool {
    is_numbered_disc(segment) || is_numbered_medium(segment)
}

/// MusicBrainz medium formats, as [`folded_words`] leaves them. The
/// multi-disc naming preset names a disc folder
/// `{medium_format} {medium_number:02d}`, and path cleaning may replace the
/// `"` of `12" Vinyl` or the spaces, so names are compared as words. Checked
/// 2026-11-03 against <https://musicbrainz.org/doc/Release/Format> and the
/// database's own names as Picard generates them
/// (`picard/const/attributes.py`). "Other" is left out: too plain a word to
/// take a folder for a disc.
const MEDIUM_FORMATS: &[&str] = &[
    "cd",
    "dvd",
    "sacd",
    "dualdisc",
    "laserdisc",
    "minidisc",
    "vinyl",
    "cassette",
    "cartridge",
    "reel to reel",
    "dat",
    "digital media",
    "wax cylinder",
    "piano roll",
    "dcc",
    "hd dvd",
    "dvd audio",
    "dvd video",
    "blu ray",
    "vhs",
    "vcd",
    "svcd",
    "betamax",
    "hdcd",
    "usb flash drive",
    "slotmusic",
    "umd",
    "7 vinyl",
    "10 vinyl",
    "12 vinyl",
    "cd r",
    "8cm cd",
    "blu spec cd",
    "shm cd",
    "hqcd",
    "hybrid sacd",
    "cd g",
    "8cm cd g",
    "cdv",
    "enhanced cd",
    "data cd",
    "dts cd",
    "playbutton",
    "download card",
    "dvdplus",
    "vinyldisc",
    "3 5 floppy disk",
    "edison diamond disc",
    "flexi disc",
    "7 flexi disc",
    "shellac",
    "10 shellac",
    "12 shellac",
    "7 shellac",
    "shm sacd",
    "pathé disc",
    "vhd",
    "ced",
    "copy control cd",
    "sd card",
    "hybrid sacd cd layer",
    "hybrid sacd sacd layer",
    "dualdisc dvd audio side",
    "dualdisc dvd video side",
    "dualdisc cd side",
    "dvdplus dvd audio side",
    "dvdplus dvd video side",
    "dvdplus cd side",
    "8 laserdisc",
    "12 laserdisc",
    "phonograph record",
    "playtape",
    "hipac",
    "floppy disk",
    "zip disk",
    "8 track cartridge",
    "blu ray r",
    "vinyldisc dvd side",
    "vinyldisc vinyl side",
    "vinyldisc cd side",
    "microcassette",
    "sacd 2 channels",
    "sacd multichannel",
    "hybrid sacd sacd layer multichannel",
    "hybrid sacd sacd layer 2 channels",
    "shm sacd multichannel",
    "shm sacd 2 channels",
    "tefifon",
    "5 25 floppy disk",
    "dvd r video",
    "data dvd r",
    "data dvd",
    "kit album",
    "dataplay",
    "mixed mode cd",
    "dualdisc dvd side",
    "betacam sp",
    "microsd",
    "minimax cd",
    "minidvd",
    "minimax dvd",
    "minidvd audio",
    "minidvd video",
    "minimax dvd audio",
    "minimax dvd video",
    "acetate",
    "7 acetate",
    "10 acetate",
    "12 acetate",
    "3 vinyl",
    "rom cartridge",
    "cd i",
    "8cm cd r",
    "ultra hd blu ray",
];

/// Lowercase words: every run of characters that are not letters or
/// digits becomes one space.
fn folded_words(text: &str) -> String {
    text.to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A medium format followed by a disc number, like `Copy Control CD 02`.
fn parse_numbered_medium(segment: &str) -> Option<u32> {
    let words = folded_words(segment);
    let (format, number) = words.rsplit_once(' ')?;
    if !MEDIUM_FORMATS.contains(&format) || !number.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    number.parse::<u32>().ok().filter(|n| *n >= 1)
}

fn is_numbered_medium(segment: &str) -> bool {
    parse_numbered_medium(segment).is_some()
}

fn parse_numbered_disc(segment: &str) -> Option<u32> {
    let mut depth = 0i32;
    for ch in segment.chars() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let lower = segment.to_lowercase();
    let mut rest = lower.as_str();
    rest = rest.strip_prefix('(').unwrap_or(rest);
    let after_word = ["volume", "disc", "disk", "media", "vol", "cd"]
        .iter()
        .find_map(|word| rest.strip_prefix(word))?;
    rest = after_word.strip_prefix(')').unwrap_or(after_word);
    rest = rest.trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '.' | '_' | '-'));
    rest = rest.strip_prefix('(').unwrap_or(rest);
    let digits = rest.len()
        - rest
            .trim_start_matches(|ch: char| ch.is_ascii_digit())
            .len();
    if digits == 0 {
        return None;
    }
    let num = rest[..digits].parse::<u32>().ok().filter(|n| *n >= 1)?;
    rest = &rest[digits..];
    rest = rest.strip_prefix(')').unwrap_or(rest);
    rest.is_empty().then_some(num)
}

fn is_numbered_disc(segment: &str) -> bool {
    parse_numbered_disc(segment).is_some()
}

/// Number words a disc folder may spell out.
const DISC_NUMBER_WORDS: [&str; 10] = [
    "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
];

/// Parse the disc number from a folder named disc, disk, media or cd and a
/// number, written in digits or as a word up to ten, with optionally ` of N`,
/// a separator and a subtitle, or a bracketed suffix after it: `CD2`,
/// `Disc 1 - The Early Years`, `CD 1 of 2`, `Disc One`,
/// `Disc 1 (Remastered)`, `CD2_Live`. Volumes are left out:
/// `Vol. 1 - Greatest Hits` is often an album of its own.
fn parse_disc_folder_titled(segment: &str) -> Option<u32> {
    let lower = segment.trim().to_lowercase();
    let after_word = ["disc", "disk", "media", "cd"]
        .iter()
        .find_map(|word| lower.strip_prefix(word))?;
    let rest = after_word
        .trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '.' | '_' | '-'));
    let separated = rest.len() < after_word.len();
    let digits = rest.len()
        - rest
            .trim_start_matches(|ch: char| ch.is_ascii_digit())
            .len();
    let (num, tail) = if digits > 0 {
        let num = rest[..digits].parse::<u32>().ok().filter(|n| *n >= 1)?;
        (num, &rest[digits..])
    } else if separated
        && let Some((index, tail)) = DISC_NUMBER_WORDS
            .iter()
            .enumerate()
            .find_map(|(i, word)| rest.strip_prefix(word).map(|tail| (i, tail)))
    {
        (u32::try_from(index + 1).ok()?, tail)
    } else {
        return None;
    };
    disc_folder_tail(tail).then_some(num)
}

fn is_disc_folder_titled(segment: &str) -> bool {
    parse_disc_folder_titled(segment).is_some()
}

/// Extract a 1-based disc number from a disc folder name (`Disc 2`, `CD 02`,
/// `Media 3`, `Disk Two`, `Disc 1 - Live`, `12" Vinyl 02`).
#[must_use]
pub fn parse_disc_number(segment: &str) -> Option<u32> {
    let trimmed = segment.trim();
    if trimmed.is_empty() {
        return None;
    }
    parse_numbered_disc(trimmed)
        .or_else(|| parse_disc_folder_titled(trimmed))
        .or_else(|| parse_numbered_medium(trimmed))
}

/// Extract a 1-based disc number from a relative file path's immediate
/// parent folder, when that folder names a disc.
#[must_use]
pub fn disc_number_from_path(relative_path: &str) -> Option<u32> {
    let parent = relative_path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("");
    let segment = parent.rsplit('/').next().unwrap_or(parent);
    parse_disc_number(segment)
}

/// What may follow a disc folder's number: nothing, ` of N`, a separator
/// and a subtitle, or a bracketed suffix.
fn disc_folder_tail(tail: &str) -> bool {
    if tail.is_empty() {
        return true;
    }
    let trimmed = tail.trim_start();
    if tail.starts_with(char::is_whitespace)
        && let Some(total) = trimmed.strip_prefix("of ")
    {
        let total = total.trim_start();
        let digits = total.len()
            - total
                .trim_start_matches(|ch: char| ch.is_ascii_digit())
                .len();
        return digits > 0 && disc_folder_tail(&total[digits..]);
    }
    if trimmed.starts_with(['-', '_', ':', '.']) {
        return true;
    }
    (trimmed.starts_with('(') && trimmed.ends_with(')'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
}

/// The folder a tag- or release-id-named file's album sits in: its
/// [`grouping_directory`], with a disc folder that carries a subtitle
/// (`Disc 1 - The Early Years`, `CD 1 of 2`) also folded into its parent. Path-named
/// files keep the strict [`grouping_directory`], which their keys carry.
pub fn album_folder(relative_path: &str) -> String {
    let directory = grouping_directory(relative_path);
    let parent = relative_path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("");
    if parent.is_empty() || directory != parent {
        return directory;
    }
    let (grand, name) = parent.rsplit_once('/').unwrap_or(("", parent));
    if !is_disc_folder_titled(name) {
        return directory;
    }
    if grand.is_empty() {
        ".".to_owned()
    } else {
        grand.to_owned()
    }
}

/// Separator inside name-based album keys; never part of a folded name.
pub const KEY_SEPARATOR: char = '\u{1f}';

/// The key an album is found by wherever its files sit: the release MBID
/// when the file carries one (`mbid:<lowercased>`), else the folded album
/// artist and title when both came from tags. Names parsed from the path
/// (or placeholders) only mean something next to that path, so those keys
/// keep the grouping directory. The scan files tracks by this key, and the
/// v2 export writes it for carried albums.
#[must_use]
pub fn album_grouping_key(
    release_mbid: Option<&str>,
    from_tags: bool,
    directory: &str,
    title_folded: &str,
    artist_folded: &str,
) -> String {
    match release_mbid {
        Some(mbid) => format!("mbid:{}", mbid.to_lowercase()),
        None => album_name_key(from_tags, directory, title_folded, artist_folded),
    }
}

/// The name part of [`album_grouping_key`], without the release MBID.
#[must_use]
pub fn album_name_key(
    from_tags: bool,
    directory: &str,
    title_folded: &str,
    artist_folded: &str,
) -> String {
    if from_tags {
        format!("tag:{artist_folded}{KEY_SEPARATOR}{title_folded}")
    } else {
        format!("{directory}\0{title_folded}\0{artist_folded}")
    }
}

/// Directory an album groups under: the file's parent, with a disc folder
/// folded into its own parent (a root-level disc folder folds to `.`).
pub fn grouping_directory(relative_path: &str) -> String {
    let parent = relative_path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("");
    let (grand, name) = match parent.rsplit_once('/') {
        Some((grand, name)) => (grand, name),
        None => ("", parent),
    };
    if !name.is_empty() && is_disc_directory(name) {
        return if grand.is_empty() {
            ".".to_owned()
        } else {
            grand.to_owned()
        };
    }
    if parent.is_empty() {
        ".".to_owned()
    } else {
        parent.to_owned()
    }
}

/// Names parsed from a path when tags are missing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedNames {
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<i32>,
}

/// Parse a catalog row's path as if its disc folder were transparent, so
/// `Artist/Album/CD1/01 - Title.flac` parses like its `Artist/Album`
/// siblings, while preserving the disc number extracted from the folder.
pub fn parse_names_for_row(relative_path: &str) -> ParsedNames {
    let disc_number = disc_number_from_path(relative_path);
    let folded = grouping_directory(relative_path);
    let parent = relative_path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("");
    let name = relative_path.rsplit('/').next().unwrap_or(relative_path);
    let mut parsed = if folded != "." && folded != parent {
        parse_names_from_path(&format!("{folded}/{name}"))
    } else {
        parse_names_from_path(relative_path)
    };
    parsed.disc_number = disc_number;
    parsed
}

const SPLIT: &str = " - ";

fn norm(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect()
}

fn same(a: &str, b: &str) -> bool {
    let left = norm(a);
    !left.is_empty() && left == norm(b)
}

/// A `(1999)` or `[1999]` year inside a folder name: the year plus the
/// byte range it spans.
fn year_span(folder: &str) -> Option<(i32, usize, usize)> {
    let bytes = folder.as_bytes();
    for (start, &open) in bytes.iter().enumerate() {
        if open != b'(' && open != b'[' {
            continue;
        }
        let mut index = start + 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let digits_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index - digits_start != 4 {
            continue;
        }
        let year = folder[digits_start..index].parse().ok()?;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index < bytes.len() && (bytes[index] == b')' || bytes[index] == b']') {
            return Some((year, start, index + 1));
        }
    }
    None
}

fn clean_album_folder(folder: &str) -> (Option<String>, Option<i32>) {
    let mut album = folder.to_owned();
    let mut year = None;
    while let Some((found, start, end)) = year_span(&album) {
        year.get_or_insert(found);
        album.replace_range(start..end, " ");
    }
    let collapsed = album.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|ch| matches!(ch, ' ' | '-' | '_'));
    ((!trimmed.is_empty()).then(|| trimmed.to_owned()), year)
}

/// A leading `01 - `, `1.`, `03_` track number and where the title starts.
fn leading_track(title: &str) -> Option<(u32, usize)> {
    let start = title.len() - title.trim_start().len();
    let rest = &title[start..];
    let digits = rest.len()
        - rest
            .trim_start_matches(|ch: char| ch.is_ascii_digit())
            .len();
    if !(1..=3).contains(&digits) {
        return None;
    }
    let number: u32 = rest[..digits].parse().ok()?;
    let after = &rest[digits..];
    let spaced = after.trim_start();
    let separators = spaced.len() - spaced.trim_start_matches(['.', '-', '_', ')']).len();
    if separators == 0 {
        return None;
    }
    let tail = spaced[separators..].trim_start();
    Some((number, title.len() - tail.len()))
}

/// Best-effort artist, album, title, track, and year from a path:
/// `Artist/Album (Year)/NN - Title.ext`.
pub fn parse_names_from_path(relative_path: &str) -> ParsedNames {
    let path = Path::new(relative_path);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("")
        .to_owned();
    let mut parts: Vec<&str> = relative_path.split('/').collect();
    parts.pop();
    let parent = parts.pop().unwrap_or("");
    let grandparent = parts.pop().unwrap_or("");
    let artist = (!grandparent.trim().is_empty()).then(|| grandparent.trim().to_owned());
    let (mut album, year) = clean_album_folder(parent);
    if let (Some(found), Some(artist)) = (album.clone(), artist.as_deref()) {
        let prefix = format!("{}{SPLIT}", artist.to_lowercase());
        if found.to_lowercase().starts_with(&prefix) {
            album = Some(found[prefix.len()..].trim().to_owned());
        } else if let Some((first, rest)) = found.split_once(SPLIT)
            && same(first, artist)
        {
            album = Some(rest.trim().to_owned());
        }
    }
    let mut track = None;
    let mut title = stem.clone();
    if let Some((number, start)) = leading_track(&title) {
        track = Some(number);
        title = title[start..].trim().to_owned();
    }
    if title.contains(SPLIT) {
        let pieces: Vec<String> = title
            .split(SPLIT)
            .map(|piece| piece.trim().to_owned())
            .collect();
        let mut kept = Vec::new();
        for piece in &pieces {
            if !piece.is_empty() && piece.chars().all(|ch| ch.is_ascii_digit()) {
                if track.is_none() {
                    track = piece.parse().ok();
                }
                continue;
            }
            if artist.as_deref().is_some_and(|artist| same(piece, artist))
                || album.as_deref().is_some_and(|album| same(piece, album))
            {
                continue;
            }
            kept.push(piece.clone());
        }
        title = kept.last().or(pieces.last()).cloned().unwrap_or_default();
    }
    let title = title.trim();
    ParsedNames {
        artist,
        album,
        title: (!title.is_empty()).then(|| title.to_owned()),
        track_number: track,
        disc_number: parse_disc_number(parent),
        year,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file with no album artist tag files under "Various Artists" when
    /// flagged as a compilation, else under its artist with only a spelled
    /// out featured part cut.
    #[test]
    fn untagged_album_artist_cases() {
        assert_eq!(untagged_album_artist(true, "A feat. C"), VARIOUS_ARTISTS);
        assert_eq!(untagged_album_artist(true, "  "), "");
        assert_eq!(untagged_album_artist(false, ""), "");
        for (artist, album_artist) in [
            ("A feat. C", "A"),
            ("A ft. D", "A"),
            ("A featuring C", "A"),
            ("A (feat. C)", "A"),
            ("A [feat. C]", "A"),
            ("A (ft. C)", "A"),
            ("A FEAT. C", "A"),
            ("A Ft. D", "A"),
            ("A feat. C feat. D", "A"),
            ("  A feat. C  ", "A"),
            ("A & B", "A & B"),
            ("A, B", "A, B"),
            ("A x B", "A x B"),
            ("A with B", "A with B"),
            ("A vs. B", "A vs. B"),
            ("Little Feat", "Little Feat"),
            ("Little Feat feat. C", "Little Feat"),
            ("A feat C", "A feat C"),
            ("A feat.", "A feat."),
            ("Feat. C", "Feat. C"),
        ] {
            assert_eq!(
                untagged_album_artist(false, artist),
                album_artist,
                "{artist}"
            );
        }
    }

    /// Disc folders fold into their album's folder, and a file with no
    /// tags falls back to the common Artist/Artist - Album (Year) layout.
    #[test]
    fn folder_and_file_names_parse() {
        assert!(is_disc_directory("CD1"));
        assert!(is_disc_directory("Disc 02"));
        assert!(is_disc_directory("(vol. 3)"));
        assert!(!is_disc_directory("(CD1"));
        assert!(!is_disc_directory("Discography"));
        // The multi-disc naming preset: `{medium_format} {medium_number:02d}`.
        assert!(is_disc_directory("12\" Vinyl 01"));
        assert!(is_disc_directory("12 Vinyl 01"));
        assert!(is_disc_directory("12_ Vinyl 02"));
        assert!(is_disc_directory("Copy Control CD 01"));
        assert!(is_disc_directory("Copy_Control_CD_01"));
        assert!(is_disc_directory("Digital Media 03"));
        assert!(is_disc_directory("Hybrid SACD (CD layer) 01"));
        assert!(!is_disc_directory("Vinyl"));
        assert!(!is_disc_directory("Digital Media"));
        assert!(!is_disc_directory("Vinyl Days 2"));
        assert!(!is_disc_directory("Monstercat 001"));
        assert_eq!(grouping_directory("A/Album/12_ Vinyl 02/01.mp3"), "A/Album");
        assert_eq!(grouping_directory("A/Album/CD1/01.flac"), "A/Album");
        assert_eq!(grouping_directory("CD2/01.flac"), ".");
        assert_eq!(grouping_directory("A/Album/01.flac"), "A/Album");
        assert_eq!(grouping_directory("01.flac"), ".");

        // Tag-named files also fold a disc folder that carries a subtitle;
        // the strict form above stays as it is.
        for titled in [
            "Disc 1 - The Early Years",
            "CD 1 of 2",
            "Disc One",
            "Disc 1 (Remastered)",
            "CD2_Live",
        ] {
            assert!(is_disc_folder_titled(titled), "{titled}");
            assert!(!is_disc_directory(titled), "{titled}");
            assert_eq!(
                album_folder(&format!("A/Album/{titled}/01.flac")),
                "A/Album"
            );
        }
        for other in [
            "Discography",
            "(CD1",
            "Disco 2",
            "Vol. 1 - Hits",
            "Monstercat 001",
            "Disc",
        ] {
            assert!(!is_disc_folder_titled(other), "{other}");
            assert_eq!(
                album_folder(&format!("A/{other}/01.flac")),
                format!("A/{other}")
            );
        }
        assert_eq!(album_folder("A/Album/CD1/01.flac"), "A/Album");
        assert_eq!(album_folder("Disc 2 - Later/01.flac"), ".");
        assert_eq!(album_folder("A/Album/01.flac"), "A/Album");

        let parsed = parse_names_for_row("Artist/Artist - Album (1999)/CD1/03 - Title.flac");
        assert_eq!(parsed.artist.as_deref(), Some("Artist"));
        assert_eq!(parsed.album.as_deref(), Some("Album"));
        assert_eq!(parsed.title.as_deref(), Some("Title"));
        assert_eq!(parsed.track_number, Some(3));
        assert_eq!(parsed.disc_number, Some(1));
        assert_eq!(parsed.year, Some(1999));

        for (path, expected_disc) in [
            ("Artist/Album/Disc 2/01 - Track.flac", Some(2)),
            ("Artist/Album/CD 02/01 - Track.flac", Some(2)),
            ("Artist/Album/Media 3/01 - Track.flac", Some(3)),
            ("Artist/Album/Disk Two/01 - Track.flac", Some(2)),
            ("Artist/Album/Disc 4 - Live/01 - Track.flac", Some(4)),
            ("Artist/Album/CD 2 of 3/01 - Track.flac", Some(2)),
            ("Artist/Album/12\" Vinyl 02/01 - Track.flac", Some(2)),
            ("Artist/Album/Vol. 1 - Hits/01 - Track.flac", None),
            ("Artist/Album/Discography/01 - Track.flac", None),
            ("Artist/Album/01 - Track.flac", None),
        ] {
            let parsed = parse_names_for_row(path);
            assert_eq!(parsed.disc_number, expected_disc, "{path}");
        }
    }

    /// Capitals, spacing and the accents of Latin letters make no other
    /// name; anything else does, marks in other scripts included.
    #[test]
    fn artist_names_compare_by_their_key() {
        for (a, b) in [
            ("Beyoncé", "BEYONCE"),
            ("Sigur  Rós", "sigur ros"),
            ("Straße", "STRASSE"),
            (" The  Oh", "the oh"),
        ] {
            assert_eq!(artist_name_key(a), artist_name_key(b), "{a} / {b}");
        }
        for (a, b) in [
            ("ガゼット", "カセット"),
            ("Йода", "Иода"),
            ("AC/DC", "ACDC"),
            ("The Beatles", "Beatles"),
        ] {
            assert_ne!(artist_name_key(a), artist_name_key(b), "{a} / {b}");
        }
    }

    #[test]
    fn artist_name_key_and_inventory_key_ascii_fast_paths_match_unicode() {
        use unicode_normalization::UnicodeNormalization as _;

        fn slow_artist_name_key(name: &str) -> String {
            let mut kept = String::with_capacity(name.len());
            let mut after_latin = false;
            for ch in name.nfd() {
                if ('\u{300}'..='\u{36f}').contains(&ch) {
                    if !after_latin {
                        kept.push(ch);
                    }
                    continue;
                }
                after_latin = is_latin_letter(ch);
                kept.push(ch);
            }
            let composed: String = kept.nfc().collect();
            caseless::default_case_fold_str(&composed)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        }

        for byte in 0u8..=127 {
            let ch = byte as char;
            let sample = format!("  Foo{ch}{ch}Bar{ch} ");
            assert_eq!(
                artist_name_key(&sample),
                slow_artist_name_key(&sample),
                "byte 0x{byte:02X}"
            );
        }

        let root = Path::new("/music");
        let ascii_path = Path::new("/music/Artist/Album/01 - Track.flac");
        assert_eq!(
            crate::scan::walk::inventory_key(ascii_path, root),
            "Artist/Album/01 - Track.flac"
        );
        let nfd_path = Path::new("/music/Beyonce\u{0301}/01.flac");
        let nfc_path = Path::new("/music/Beyonc\u{00e9}/01.flac");
        assert_eq!(
            crate::scan::walk::inventory_key(nfd_path, root),
            crate::scan::walk::inventory_key(nfc_path, root)
        );
    }
}
