//! Loose import-folder song pre-filtering, title/artist corroboration,
//! AcoustID top-band filtering, owned-album priority, and studio release
//! ranking with strict tie holds.

use std::collections::{HashMap, HashSet};

use droppedneedle_library::matching::Release;
use droppedneedle_library::matching::model::credit_text;
use droppedneedle_library::matching::score::{NAME_GATE, SAME_MASTER_SECS};
use droppedneedle_library::matching::strings::{artist_dist, artist_subset, basic_dist, fold};
use droppedneedle_providers::acoustid::{BatchMatch, BatchMatchedRecording};
use droppedneedle_providers::musicbrainz::recording_release_group_rank;

use super::super::store::ItemRecord;
use crate::edition::EditionBasis;
use crate::folded_words;
use crate::landing::matching::is_various;
use crate::landing::probe::{LandedFile, Landing};
use crate::landing::specs::{has_unwanted_tribute_marker, words_within};
use crate::reason::Reason;
use crate::target::lookup::{CreditedName, RecordingLookupFull};

/// Maximum loose songs resolved in one chunk. Matches AcoustID's 20-print batch
/// limit so one chunk takes at most one AcoustID POST.
pub(crate) const LOOSE_CHUNK_SIZE: usize = 20;

/// Minimum top AcoustID match score accepted for loose-song proof.
const MIN_ACOUSTID_SCORE: f64 = 0.75;

/// Score band below the top AcoustID match considered competitive.
const TOP_SCORE_BAND: f64 = 0.05;

/// Strict normalized Levenshtein ceiling (`basic_dist`, never `string_dist`)
/// for comparing loose-song titles after benign mastering strip.
pub(crate) const LOOSE_TITLE_MAX_DIST: f64 = 0.15;

/// Single-word tokens that indicate a version change when present inside
/// brackets `(...)`/`[...]`/`{...}`, a trailing `-`/`/`/`:` suffix, or a
/// MusicBrainz recording disambiguation.
const VERSION_WORDS: &[&str] = &[
    "live",
    "remix",
    "rmx",
    "rework",
    "bootleg",
    "mashup",
    "acoustic",
    "unplugged",
    "demo",
    "instrumental",
    "karaoke",
    "acappella",
    "cover",
    "tribute",
    "rehearsal",
    "outtake",
    "outtakes",
    "session",
    "sessions",
    "alternate",
    "alt",
    "stripped",
    "orchestral",
    "symphonic",
    "slowed",
    "nightcore",
    "8d",
    "commentary",
    "interview",
    "medley",
    "parody",
];

/// Multi-word version-changing phrases checked as consecutive folded words.
const VERSION_PHRASES: &[&[&str]] = &[
    &["club", "mix"],
    &["dub", "mix"],
    &["radio", "mix"],
    &["extended", "mix"],
    &["extended", "version"],
    &["dance", "mix"],
    &["vip", "mix"],
    &["radio", "edit"],
    &["single", "edit"],
    &["a", "cappella"],
    &["piano", "version"],
    &["sped", "up"],
];

/// Words allowed inside a benign mastering/packaging qualifier stripped before
/// strict `basic_dist` title comparison.
const BENIGN_MASTERING_WORDS: &[&str] = &[
    "remaster",
    "remastered",
    "mono",
    "stereo",
    "explicit",
    "clean",
    "album",
    "version",
    "original",
    "mix",
    "hd",
    "hi",
    "res",
    "bit",
    "khz",
    "digital",
    "master",
    "edition",
    "bonus",
    "track",
];

/// Indicator words requiring at least one match for a bracketed or trailing
/// mastering qualifier to be stripped (so subtitles like `(Slight Return)` stay).
const BENIGN_MASTERING_INDICATORS: &[&str] = &[
    "remaster",
    "remastered",
    "mono",
    "stereo",
    "explicit",
    "clean",
    "hd",
    "khz",
    "album",
    "original",
    "master",
];

/// One loose file that passed pre-filtering before AcoustID/MB lookups.
#[derive(Debug, Clone)]
pub(crate) struct EligibleFile {
    pub(crate) index: usize,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) measured_secs: f64,
}

/// A partial MusicBrainz release date (`YYYY`, `YYYY-MM`, or `YYYY-MM-DD`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PartialDate {
    pub(crate) year: u16,
    pub(crate) month: Option<u8>,
    pub(crate) day: Option<u8>,
}

impl PartialDate {
    /// Parse `YYYY`, `YYYY-MM`, or `YYYY-MM-DD`. Returns `None` for blank or
    /// malformed strings.
    pub(crate) fn parse(raw: Option<&str>) -> Option<Self> {
        let text = raw?.trim();
        if text.is_empty() {
            return None;
        }
        let mut parts = text.split('-');
        let year: u16 = parts.next()?.parse().ok()?;
        if !(1000..=2999).contains(&year) {
            return None;
        }
        let month = match parts.next() {
            Some(part) if !part.is_empty() => {
                let m: u8 = part.parse().ok()?;
                (1..=12).contains(&m).then_some(m)
            }
            _ => None,
        };
        let day = match (month, parts.next()) {
            (Some(_), Some(part)) if !part.is_empty() => {
                let d: u8 = part.parse().ok()?;
                (1..=31).contains(&d).then_some(d)
            }
            _ => None,
        };
        Some(Self { year, month, day })
    }

    /// True when `left` is strictly earlier than `right` without guessing
    /// missing month/day components (`"1997"` and `"1997-05-21"` are
    /// incomparable and tie; a dated release beats an undated release).
    pub(crate) fn strictly_earlier(left: Option<Self>, right: Option<Self>) -> bool {
        match (left, right) {
            (Some(_), None) => true,
            (None, _) => false,
            (Some(a), Some(b)) => {
                if a.year != b.year {
                    return a.year < b.year;
                }
                match (a.month, b.month) {
                    (Some(am), Some(bm)) if am != bm => am < bm,
                    (Some(am), Some(bm)) if am == bm => match (a.day, b.day) {
                        (Some(ad), Some(bd)) => ad < bd,
                        _ => false,
                    },
                    _ => false,
                }
            }
        }
    }
}

/// True when `name` is blank, junk punctuation, or a placeholder artist name.
pub(crate) fn is_placeholder_artist(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return true;
    }
    let folded = fold(trimmed);
    if folded.is_empty() {
        return trimmed.chars().all(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '?' | '-' | '\u{2013}' | '\u{2014}' | '_' | '.' | '\u{2026}' | '*' | '/' | '\\'
                )
        });
    }
    matches!(
        folded.as_str(),
        "unknown" | "unknownartist" | "variousartists" | "various" | "va" | "none" | "na"
    )
}

/// True when `title` is blank, junk punctuation, or a placeholder track title.
pub(crate) fn is_placeholder_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return true;
    }
    let folded = fold(trimmed);
    if folded.is_empty() {
        return trimmed.chars().all(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '?' | '-' | '\u{2013}' | '\u{2014}' | '_' | '.' | '\u{2026}' | '*' | '/' | '\\'
                )
        });
    }
    matches!(
        folded.as_str(),
        "unknown" | "unknowntitle" | "unknowntrack" | "audiotrack" | "none" | "na"
    )
}

/// True when a bracketed segment, trailing suffix, or disambiguation text
/// carries a version-changing marker (`live`, `remix`, `acoustic`, `demo`, ...).
pub(crate) fn segment_has_version_marker(segment: &str) -> bool {
    let words = folded_words(segment);
    if words.is_empty() {
        return false;
    }
    if words
        .iter()
        .any(|word| VERSION_WORDS.contains(&word.as_str()))
    {
        return true;
    }
    VERSION_PHRASES.iter().any(|phrase| {
        words
            .windows(phrase.len())
            .any(|win| win.iter().zip(*phrase).all(|(have, want)| have == want))
    })
}

/// True when `title` carries a version-changing qualifier inside brackets
/// `(...)`, `[...]`, `{...}` or in a trailing separator suffix (`" - Live"`,
/// `" / Acoustic"`, `": Radio Edit"`). Legitimate song titles like
/// `"Live Forever"` or `"Cover Me"` return `false`.
pub(crate) fn has_version_qualifier(title: &str) -> bool {
    let mut rest = title;
    while let Some(open) = rest.find(['(', '[', '{']) {
        let close = match rest.as_bytes()[open] {
            b'(' => ')',
            b'[' => ']',
            _ => '}',
        };
        let after = &rest[open + 1..];
        let Some(end) = after.find(close) else {
            if segment_has_version_marker(after) {
                return true;
            }
            break;
        };
        if segment_has_version_marker(&after[..end]) {
            return true;
        }
        rest = &after[end + 1..];
    }
    for sep in [" - ", " \u{2013} ", " \u{2014} ", " / ", ": "] {
        let mut parts = title.split(sep);
        let Some(head) = parts.next() else {
            continue;
        };
        if head.trim().is_empty() {
            continue;
        }
        for tail in parts {
            if segment_has_version_marker(tail) {
                return true;
            }
        }
    }
    false
}

/// True when a bracket or trailing segment consists solely of benign mastering
/// or packaging tokens (and carries at least one mastering indicator word).
fn is_benign_mastering_segment(segment: &str) -> bool {
    let words = folded_words(segment);
    if words.is_empty() || segment_has_version_marker(segment) {
        return false;
    }
    let has_indicator = words
        .iter()
        .any(|word| BENIGN_MASTERING_INDICATORS.contains(&word.as_str()));
    if !has_indicator {
        return false;
    }
    words.iter().all(|word| {
        BENIGN_MASTERING_WORDS.contains(&word.as_str())
            || word.chars().all(|ch| ch.is_ascii_digit())
    })
}

/// Strip ONLY benign mastering/packaging suffixes (such as `(2009 Remaster)`,
/// `[Remastered]`, `- Explicit`) from `title`, leaving all other subtitles and
/// version markers intact.
pub(crate) fn strip_benign_mastering(title: &str) -> String {
    let mut kept = String::with_capacity(title.len());
    let mut rest = title;
    while let Some(open) = rest.find(['(', '[', '{']) {
        let close = match rest.as_bytes()[open] {
            b'(' => ')',
            b'[' => ']',
            _ => '}',
        };
        let after = &rest[open + 1..];
        let Some(end) = after.find(close) else {
            break;
        };
        let inner = &after[..end];
        kept.push_str(&rest[..open]);
        if !is_benign_mastering_segment(inner) {
            kept.push_str(&rest[open..open + 1 + end + 1]);
        }
        rest = &after[end + 1..];
    }
    kept.push_str(rest);
    let mut out = kept.trim().to_owned();
    for sep in [" - ", " \u{2013} ", " \u{2014} "] {
        while let Some((head, tail)) = out.rsplit_once(sep) {
            if !head.trim().is_empty() && is_benign_mastering_segment(tail) {
                out = head.trim().to_owned();
            } else {
                break;
            }
        }
    }
    if out.trim().is_empty() {
        title.trim().to_owned()
    } else {
        out
    }
}

/// Compare loose-song title strictly using `basic_dist <= 0.15` (never
/// `string_dist`), after rejecting version qualifiers and stripping only benign
/// mastering suffixes.
pub(crate) fn loose_title_agrees(file_title: &str, candidate_title: &str) -> bool {
    if has_version_qualifier(file_title) || has_version_qualifier(candidate_title) {
        return false;
    }
    let left = strip_benign_mastering(file_title);
    let right = strip_benign_mastering(candidate_title);
    basic_dist(&left, &right) <= LOOSE_TITLE_MAX_DIST
}

/// Strict artist agreement for loose songs: rejects tribute/cover/karaoke
/// markers and accepts within `NAME_GATE`, `artist_subset`, or `words_within`.
pub(crate) fn loose_artist_agrees(file_artist: &str, candidate_artist: &str) -> bool {
    let left = file_artist.trim();
    let right = candidate_artist.trim();
    if left.is_empty() || right.is_empty() || is_various(right) {
        return false;
    }
    let left_words = folded_words(left);
    let right_words = folded_words(right);
    if has_unwanted_tribute_marker(left, &right_words)
        || has_unwanted_tribute_marker(right, &left_words)
    {
        return false;
    }
    artist_dist(left, right) <= NAME_GATE || artist_subset(left, right) || words_within(left, right)
}

/// Pre-filter one loose audio file before any Chromaprint decode or network
/// call.
pub(crate) fn prefilter_file(
    index: usize,
    file: &LandedFile,
) -> Result<EligibleFile, (Reason, String)> {
    let title = file.tag.title.trim();
    if is_placeholder_title(title) {
        return Err((
            Reason::NoAlbumMatch,
            "Loose song has no usable title tag.".to_owned(),
        ));
    }
    let artist = file.tag.artist.trim();
    if is_placeholder_artist(artist) {
        return Err((
            Reason::NoAlbumMatch,
            "Loose song has no usable artist tag.".to_owned(),
        ));
    }
    if has_unwanted_tribute_marker(artist, &[])
        || file
            .tag
            .album_artist
            .as_deref()
            .is_some_and(|aa| has_unwanted_tribute_marker(aa, &[]))
    {
        return Err((
            Reason::NoAlbumMatch,
            "Artist tag looks like a tribute, cover, or karaoke release.".to_owned(),
        ));
    }
    if has_version_qualifier(title) {
        return Err((
            Reason::NoAlbumMatch,
            "Title names a live, remix, acoustic, or alternate version.".to_owned(),
        ));
    }
    let Some(measured_secs) = file.header.measured_duration_seconds() else {
        return Err((
            Reason::NoAlbumMatch,
            "Measured track length is unavailable (such as a headerless VBR MP3).".to_owned(),
        ));
    };
    Ok(EligibleFile {
        index,
        title: title.to_owned(),
        artist: artist.to_owned(),
        measured_secs,
    })
}

/// Filter AcoustID's matched recordings to the unambiguous top band
/// (`top_score >= 0.75`, within `0.05`), dropping version-marked/tribute
/// candidates and rejecting ambiguous multi-song bands before any MB call.
pub(crate) fn filter_acoustid_band<'a>(
    file: &EligibleFile,
    matched: &'a BatchMatch,
) -> Result<Vec<&'a BatchMatchedRecording>, String> {
    if matched.recordings.is_empty() {
        return Err("AcoustID did not recognize this recording.".to_owned());
    }
    let top_score = matched
        .recordings
        .iter()
        .map(|rec| rec.score)
        .fold(0.0_f64, f64::max);
    if top_score < MIN_ACOUSTID_SCORE {
        return Err("AcoustID match confidence was too low.".to_owned());
    }
    let floor = MIN_ACOUSTID_SCORE.max(top_score - TOP_SCORE_BAND);
    let band: Vec<&BatchMatchedRecording> = matched
        .recordings
        .iter()
        .filter(|rec| rec.score >= floor)
        .collect();

    let file_artist_words = folded_words(&file.artist);
    let clean: Vec<&BatchMatchedRecording> = band
        .into_iter()
        .filter(|rec| {
            let version_bad = rec.title.as_deref().is_some_and(has_version_qualifier);
            let tribute_bad = rec
                .artists
                .iter()
                .any(|artist| has_unwanted_tribute_marker(artist, &file_artist_words));
            !version_bad && !tribute_bad
        })
        .collect();
    if clean.is_empty() {
        return Err("AcoustID matched a live, remix, tribute, or alternate version.".to_owned());
    }

    let with_meta: Vec<&BatchMatchedRecording> = clean
        .iter()
        .copied()
        .filter(|rec| rec.title.is_some() || !rec.artists.is_empty())
        .collect();
    if let Some((first, rest)) = with_meta.split_first() {
        for other in rest {
            if let (Some(t1), Some(t2)) = (first.title.as_deref(), other.title.as_deref()) {
                let s1 = strip_benign_mastering(t1);
                let s2 = strip_benign_mastering(t2);
                if basic_dist(&s1, &s2) > LOOSE_TITLE_MAX_DIST {
                    return Err("AcoustID matched more than one song.".to_owned());
                }
            }
            if !first.artists.is_empty() && !other.artists.is_empty() {
                let a1 = first.artists.join(", ");
                let a2 = other.artists.join(", ");
                let artist_match = first
                    .artists
                    .iter()
                    .any(|x| other.artists.iter().any(|y| loose_artist_agrees(x, y)))
                    || loose_artist_agrees(&a1, &a2);
                if !artist_match {
                    return Err("AcoustID matched recordings by different artists.".to_owned());
                }
            }
        }
    }

    let corroborated: Vec<&BatchMatchedRecording> = clean
        .into_iter()
        .filter(|rec| {
            let title_ok = rec
                .title
                .as_deref()
                .is_none_or(|title| loose_title_agrees(&file.title, title));
            let artist_ok = rec.artists.is_empty()
                || rec
                    .artists
                    .iter()
                    .any(|artist| loose_artist_agrees(&file.artist, artist))
                || loose_artist_agrees(&file.artist, &rec.artists.join(", "));
            let duration_ok = rec
                .duration
                .is_none_or(|secs| (file.measured_secs - secs).abs() <= SAME_MASTER_SECS);
            title_ok && artist_ok && duration_ok
        })
        .collect();
    if corroborated.is_empty() {
        return Err("AcoustID match did not agree with the file's tags and length.".to_owned());
    }
    Ok(corroborated)
}

/// Corroborate `file` against a track on `release` matching `recording_id`.
/// Requires non-version title (`basic_dist <= 0.15`), artist agreement without
/// tribute markers, and BOTH measured file length and MB track length present
/// within `<= 3.0s`.
pub(crate) fn corroborate_release_track(
    file: &EligibleFile,
    release: &Release,
    recording_id: &str,
) -> Option<usize> {
    let release_artist = release.artist_text();
    let release_artist_words = folded_words(&release_artist);
    for (idx, track) in release.audio_tracks() {
        if !track.recording_id.eq_ignore_ascii_case(recording_id) {
            continue;
        }
        if has_version_qualifier(&track.title) || !loose_title_agrees(&file.title, &track.title) {
            continue;
        }
        let track_artist = credit_text(&track.artists);
        let cand_artist = if !track_artist.is_empty() {
            track_artist.as_str()
        } else {
            release_artist.as_str()
        };
        if has_unwanted_tribute_marker(cand_artist, &release_artist_words)
            || !loose_artist_agrees(&file.artist, cand_artist)
        {
            continue;
        }
        let Some(length_ms) = track.length_ms.filter(|&ms| ms > 0) else {
            continue;
        };
        let mb_secs = length_ms as f64 / 1000.0;
        if (file.measured_secs - mb_secs).abs() > SAME_MASTER_SECS {
            continue;
        }
        return Some(idx);
    }
    None
}

/// Corroborate a full MusicBrainz recording document before considering its
/// releases (rejecting videos, version-marked titles/disambiguations, tributes,
/// and length/tag mismatches).
pub(crate) fn corroborate_mb_recording(file: &EligibleFile, rec: &RecordingLookupFull) -> bool {
    if rec.video == Some(true) {
        return false;
    }
    if rec
        .disambiguation
        .as_deref()
        .is_some_and(segment_has_version_marker)
    {
        return false;
    }
    if let Some(title) = rec.title.as_deref()
        && !loose_title_agrees(&file.title, title)
    {
        return false;
    }
    if !rec.artist_credit.is_empty() {
        let display = CreditedName::display_text(&rec.artist_credit);
        let agrees = loose_artist_agrees(&file.artist, &display)
            || rec
                .artist_credit
                .iter()
                .any(|credit| loose_artist_agrees(&file.artist, &credit.name));
        if !agrees {
            return false;
        }
    }
    if let Some(length_ms) = rec.length_ms.filter(|&ms| ms > 0)
        && (file.measured_secs - (length_ms as f64 / 1000.0)).abs() > SAME_MASTER_SECS
    {
        return false;
    }
    true
}

/// One Tier-1 owned library candidate (`Manual` > `BestFit`, studio > comp).
#[derive(Debug, Clone)]
pub(crate) struct OwnedCandidate {
    pub(crate) release: Release,
    pub(crate) track_idx: usize,
    pub(crate) basis: EditionBasis,
}

impl OwnedCandidate {
    fn is_studio(&self) -> bool {
        !self.release.is_various_artists() && self.release.secondary_types.is_empty()
    }

    fn rank_key(&self) -> (u8, u8) {
        (
            u8::from(self.basis != EditionBasis::Manual),
            u8::from(!self.is_studio()),
        )
    }
}

/// Pick the unique Tier-1 winner from `candidates`, or return `Err` if 2+
/// distinct owned albums tie at the winning rank.
pub(crate) fn pick_owned_winner(
    mut candidates: Vec<OwnedCandidate>,
) -> Result<Option<OwnedCandidate>, String> {
    if candidates.is_empty() {
        return Ok(None);
    }
    let mut by_group: HashMap<String, OwnedCandidate> = HashMap::new();
    for cand in candidates.drain(..) {
        let key = cand.release.release_group_id.to_ascii_lowercase();
        match by_group.get(&key) {
            Some(existing) if existing.rank_key() <= cand.rank_key() => {}
            _ => {
                by_group.insert(key, cand);
            }
        }
    }
    let grouped: Vec<OwnedCandidate> = by_group.into_values().collect();
    let best_rank = grouped
        .iter()
        .map(OwnedCandidate::rank_key)
        .min()
        .unwrap_or((1, 1));
    let winners: Vec<OwnedCandidate> = grouped
        .into_iter()
        .filter(|cand| cand.rank_key() == best_rank)
        .collect();
    if winners.len() > 1 {
        return Err("Song appears on more than one album already in your library.".to_owned());
    }
    Ok(winners.into_iter().next())
}

/// One deduplicated release-group candidate for Tier-2 artist studio selection.
#[derive(Debug, Clone)]
pub(crate) struct StudioGroupCandidate {
    pub(crate) release_id: String,
    pub(crate) recording_id: String,
    pub(crate) primary_rank: u8,
    pub(crate) first_date: Option<PartialDate>,
    pub(crate) is_album: bool,
}

/// Collect eligible Tier-2 studio release groups from corroborated MB recording
/// lookups: `Official`, `secondary_types.is_empty()`, `Album`/`EP`/`Single`,
/// not Various Artists, release artist matching recording/file artist,
/// deduplicated by `release_group_mbid`.
pub(crate) fn collect_studio_groups(
    file: &EligibleFile,
    recordings: &[&RecordingLookupFull],
) -> Vec<StudioGroupCandidate> {
    let mut by_group: HashMap<String, (StudioGroupCandidate, String)> = HashMap::new();
    for rec in recordings {
        let rec_artist_ids: HashSet<&str> = rec
            .artist_credit
            .iter()
            .map(|credit| credit.artist_id.as_str())
            .filter(|id| !id.is_empty())
            .collect();
        let rec_artist_text = CreditedName::display_text(&rec.artist_credit);
        for cand in &rec.releases {
            if !cand
                .status
                .as_deref()
                .is_some_and(|status| status.eq_ignore_ascii_case("official"))
            {
                continue;
            }
            if !cand.secondary_types.is_empty() {
                continue;
            }
            if CreditedName::is_various_artists(&cand.artist_credit) {
                continue;
            }
            let (_, _, primary_rank, _, _, _) = recording_release_group_rank(
                cand.status.as_deref(),
                &cand.secondary_types,
                cand.primary_type.as_deref(),
                cand.first_release_date.as_deref().or(cand.date.as_deref()),
                &cand.release_group_mbid,
            );
            if primary_rank > 2 {
                continue;
            }
            let release_artist = CreditedName::display_text(&cand.artist_credit);
            if release_artist.is_empty() {
                continue;
            }
            let shares_artist_id = !rec_artist_ids.is_empty()
                && cand
                    .artist_credit
                    .iter()
                    .any(|credit| rec_artist_ids.contains(credit.artist_id.as_str()));
            let artist_matches_rec = shares_artist_id
                || (!rec_artist_text.is_empty()
                    && loose_artist_agrees(&rec_artist_text, &release_artist));
            let artist_matches_file = loose_artist_agrees(&file.artist, &release_artist)
                || cand
                    .artist_credit
                    .iter()
                    .any(|credit| loose_artist_agrees(&file.artist, &credit.name));
            if !(artist_matches_rec && artist_matches_file) {
                continue;
            }
            let first_date = PartialDate::parse(
                cand.first_release_date
                    .as_deref()
                    .filter(|d| !d.trim().is_empty())
                    .or(cand.date.as_deref()),
            );
            let rel_date_sort = cand
                .date
                .as_deref()
                .filter(|d| !d.trim().is_empty())
                .unwrap_or("9999-99-99")
                .to_owned();
            let entry = StudioGroupCandidate {
                release_id: cand.id.clone(),
                recording_id: rec.id.clone(),
                primary_rank,
                first_date,
                is_album: primary_rank == 0,
            };
            let key = cand.release_group_mbid.clone();
            match by_group.get(&key) {
                Some((existing, existing_date))
                    if (existing_date.as_str(), existing.release_id.as_str())
                        <= (rel_date_sort.as_str(), entry.release_id.as_str()) => {}
                _ => {
                    by_group.insert(key, (entry, rel_date_sort));
                }
            }
        }
    }
    by_group.into_values().map(|(cand, _)| cand).collect()
}

/// True when `a` strictly outranks `b` in Tier 2 (`Album > EP > Single`, then
/// strictly earlier normalized partial date).
fn strictly_outranks(a: &StudioGroupCandidate, b: &StudioGroupCandidate) -> bool {
    if a.primary_rank != b.primary_rank {
        return a.primary_rank < b.primary_rank;
    }
    PartialDate::strictly_earlier(a.first_date, b.first_date)
}

/// Return all minimal (unbeaten) candidates from `remaining`. When `len() > 1`,
/// those release groups tie at the current winning rank and must be held rather
/// than broken by MBID.
pub(crate) fn minimal_tier(remaining: &[StudioGroupCandidate]) -> Vec<usize> {
    let mut best = Vec::new();
    for (idx, candidate) in remaining.iter().enumerate() {
        let beaten = remaining
            .iter()
            .enumerate()
            .any(|(other_idx, other)| other_idx != idx && strictly_outranks(other, candidate));
        if !beaten {
            best.push(idx);
        }
    }
    best
}

/// True when a `DropImports` import-folder item should be handled by the loose
/// song pipeline instead of album identification / `local_only`.
pub(crate) fn is_loose_folder_item(
    landing: &Landing,
    item: &ItemRecord,
    name: &str,
    shared_folder: bool,
) -> bool {
    if landing.audio.is_empty() {
        return false;
    }
    let all_albumless = landing
        .audio
        .iter()
        .all(|file| crate::landing::matching::album_tag(file).is_empty());
    if !all_albumless {
        return false;
    }
    if shared_folder || item.folder_name.is_empty() {
        return true;
    }
    if landing.audio.len() <= super::super::MAX_FILES_PER_UNIT
        && super::super::identify::local_only(landing, name).is_ok()
    {
        return false;
    }
    true
}

/// Sort key for chunking album-less files by artist so sibling songs of the
/// same artist land in the same 20-file chunk.
pub(crate) fn loose_artist_sort_key(tag: &droppedneedle_library::tags::AudioTag) -> String {
    let raw = if !tag.artist.trim().is_empty() {
        tag.artist.trim()
    } else {
        tag.album_artist.as_deref().map(str::trim).unwrap_or("")
    };
    droppedneedle_kernel::db::fold_text(raw)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use droppedneedle_library::matching::{CreditedArtist, ReleaseMedium, ReleaseTrack};
    use droppedneedle_library::tags::read::HeaderInfo;
    use droppedneedle_library::tags::{AudioFormat, AudioTag};

    fn landed(title: &str, artist: &str, duration: Option<f64>, measured: bool) -> LandedFile {
        LandedFile {
            path: PathBuf::from("/import/loose/song.flac"),
            format: AudioFormat::Flac,
            tag: AudioTag {
                title: title.to_owned(),
                artist: artist.to_owned(),
                ..AudioTag::default()
            },
            header: HeaderInfo {
                duration_seconds: duration,
                duration_measured: measured,
                ..HeaderInfo::default()
            },
            size_bytes: 1024,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_release(
        id: &str,
        group: &str,
        artist: &str,
        title: &str,
        track_title: &str,
        rec_id: &str,
        length_ms: Option<u64>,
        secondary_types: &[&str],
    ) -> Release {
        Release {
            id: id.to_owned(),
            release_group_id: group.to_owned(),
            title: title.to_owned(),
            artists: vec![CreditedArtist {
                id: "11111111-1111-4111-8111-111111111111".to_owned(),
                name: artist.to_owned(),
                sort_name: None,
                join: String::new(),
                disambiguation: None,
            }],
            status: Some("Official".to_owned()),
            secondary_types: secondary_types.iter().map(|s| (*s).to_owned()).collect(),
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: 1,
            }],
            tracks: vec![ReleaseTrack {
                id: format!("rt-{id}"),
                recording_id: rec_id.to_owned(),
                title: track_title.to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms,
                isrcs: Vec::new(),
                genres: Vec::new(),
            }],
            ..Release::default()
        }
    }

    #[test]
    fn version_qualifier_vetoes_variants_while_preserving_legitimate_titles() {
        for rejected in [
            "Dreams (Live)",
            "Dreams (Live at Wembley 1980)",
            "Dreams (DJ Tiesto Remix)",
            "Dreams [Acoustic]",
            "Dreams (Unplugged)",
            "Dreams - Radio Edit",
            "Dreams - Single Edit",
            "Dreams (Club Mix)",
            "Dreams (Extended Mix)",
            "Dreams (Demo)",
            "Dreams (Instrumental)",
            "Dreams (Karaoke)",
            "Dreams (A Cappella)",
            "Dreams (Piano Version)",
            "Dreams (Slowed + Reverb)",
            "Dreams (Sped Up)",
            "Dreams (Nightcore)",
            "Dreams (8D Audio)",
            "Dreams (Alt Take)",
            "Dreams (Studio Session)",
            "Dreams - Acoustic",
            "Dreams / Live",
        ] {
            assert!(
                has_version_qualifier(rejected),
                "must reject version-marked title: {rejected}"
            );
        }
        for allowed in [
            "Live Forever",
            "Cover Me",
            "Acoustic Hearts",
            "Dreams",
            "Dreams (2004 Remaster)",
            "Dreams [Remastered]",
            "Dreams (Explicit)",
            "Voodoo Child (Slight Return)",
            "Dreams - 2018 Remaster",
        ] {
            assert!(
                !has_version_qualifier(allowed),
                "must allow legitimate title: {allowed}"
            );
        }
    }

    #[test]
    fn prefilter_enforces_tags_tribute_and_measured_duration() {
        assert!(prefilter_file(0, &landed("Dreams", "Fleetwood Mac", Some(254.0), true)).is_ok());
        assert!(prefilter_file(0, &landed("", "Fleetwood Mac", Some(254.0), true)).is_err());
        assert!(
            prefilter_file(
                0,
                &landed("Unknown Title", "Fleetwood Mac", Some(254.0), true)
            )
            .is_err()
        );
        assert!(prefilter_file(0, &landed("Dreams", "", Some(254.0), true)).is_err());
        let mut only_album_artist = landed("Dreams", "", Some(254.0), true);
        only_album_artist.tag.album_artist = Some("Fleetwood Mac".to_owned());
        assert!(
            prefilter_file(0, &only_album_artist).is_err(),
            "empty track artist must not fall back to album_artist"
        );
        assert!(prefilter_file(0, &landed("Dreams", "Unknown Artist", Some(254.0), true)).is_err());
        assert!(
            prefilter_file(
                0,
                &landed("Dreams", "Fleetwood Mac Tribute Band", Some(254.0), true)
            )
            .is_err(),
            "file-side tribute marker must hold"
        );
        assert!(
            prefilter_file(
                0,
                &landed("Dreams (Live)", "Fleetwood Mac", Some(254.0), true)
            )
            .is_err(),
            "version-marked title must hold"
        );
        assert!(
            prefilter_file(0, &landed("Dreams", "Fleetwood Mac", Some(254.0), false)).is_err(),
            "unmeasured headerless VBR MP3 duration must hold"
        );
        assert!(
            prefilter_file(0, &landed("Dreams", "Fleetwood Mac", None, true)).is_err(),
            "missing duration must hold"
        );
    }

    #[test]
    fn loose_title_uses_strict_basic_dist_not_string_dist() {
        assert!(loose_title_agrees("Dreams", "Dreams (2004 Remaster)"));
        assert!(loose_title_agrees("Don't Stop", "Dont Stop"));
        assert!(
            !loose_title_agrees("Dreams", "Dreams (Slight Return)"),
            "non-mastering parenthetical must not be discounted away as string_dist would"
        );
        assert!(!loose_title_agrees("Dreams", "Dreams (Live)"));
        assert!(!loose_title_agrees("Dreams", "Chains"));
    }

    #[test]
    fn corroborate_release_track_rejects_missing_mb_duration_and_wrong_length_and_tribute() {
        let file =
            prefilter_file(0, &landed("Dreams", "Fleetwood Mac", Some(254.0), true)).unwrap();
        let good = make_release(
            "rel-1",
            "rg-1",
            "Fleetwood Mac",
            "Rumours",
            "Dreams",
            "rec-1",
            Some(255_500),
            &[],
        );
        assert_eq!(corroborate_release_track(&file, &good, "rec-1"), Some(0));

        let no_len = make_release(
            "rel-2",
            "rg-1",
            "Fleetwood Mac",
            "Rumours",
            "Dreams",
            "rec-1",
            None,
            &[],
        );
        assert_eq!(
            corroborate_release_track(&file, &no_len, "rec-1"),
            None,
            "missing MB track length must never bypass the 3s guard"
        );

        let wrong_len = make_release(
            "rel-3",
            "rg-1",
            "Fleetwood Mac",
            "Rumours",
            "Dreams",
            "rec-1",
            Some(260_000),
            &[],
        );
        assert_eq!(
            corroborate_release_track(&file, &wrong_len, "rec-1"),
            None,
            "length > 3.0s off must be rejected"
        );

        let tribute = make_release(
            "rel-4",
            "rg-2",
            "Fleetwood Mac Tribute",
            "Tribute",
            "Dreams",
            "rec-1",
            Some(254_000),
            &[],
        );
        assert_eq!(
            corroborate_release_track(&file, &tribute, "rec-1"),
            None,
            "candidate-side tribute marker must be rejected"
        );
    }

    #[test]
    fn owned_priority_prefers_manual_over_bestfit_studio_over_comp_and_holds_ties() {
        let r1 = make_release(
            "r1",
            "g1",
            "Band",
            "Album 1",
            "Song",
            "rec-1",
            Some(200_000),
            &[],
        );
        let r2 = make_release(
            "r2",
            "g2",
            "Band",
            "Album 2",
            "Song",
            "rec-1",
            Some(200_000),
            &[],
        );
        let comp = make_release(
            "rc",
            "gc",
            "Band",
            "Greatest Hits",
            "Song",
            "rec-1",
            Some(200_000),
            &["Compilation"],
        );

        let winner = pick_owned_winner(vec![
            OwnedCandidate {
                release: r1.clone(),
                track_idx: 0,
                basis: EditionBasis::BestFit,
            },
            OwnedCandidate {
                release: r2.clone(),
                track_idx: 0,
                basis: EditionBasis::Manual,
            },
        ])
        .unwrap()
        .unwrap();
        assert_eq!(winner.release.id, "r2");

        let winner = pick_owned_winner(vec![
            OwnedCandidate {
                release: comp,
                track_idx: 0,
                basis: EditionBasis::BestFit,
            },
            OwnedCandidate {
                release: r1.clone(),
                track_idx: 0,
                basis: EditionBasis::BestFit,
            },
        ])
        .unwrap()
        .unwrap();
        assert_eq!(winner.release.id, "r1");

        assert!(
            pick_owned_winner(vec![
                OwnedCandidate {
                    release: r1,
                    track_idx: 0,
                    basis: EditionBasis::Manual,
                },
                OwnedCandidate {
                    release: r2,
                    track_idx: 0,
                    basis: EditionBasis::Manual,
                },
            ])
            .is_err()
        );
    }

    #[test]
    fn studio_ranking_prefers_album_ep_single_handles_partial_dates_and_holds_rank1_and_rank2_ties()
    {
        let cand = |rg: &str, primary: u8, date: Option<&str>| StudioGroupCandidate {
            release_id: format!("rel-{rg}"),
            recording_id: "rec-1".to_owned(),
            primary_rank: primary,
            first_date: PartialDate::parse(date),
            is_album: primary == 0,
        };

        let mix = vec![
            cand("single", 2, Some("1995-01-01")),
            cand("ep", 1, Some("1996-01-01")),
            cand("album", 0, Some("1997-01-01")),
        ];
        assert_eq!(minimal_tier(&mix), vec![2]);

        let partial_tie = vec![
            cand("year-only", 0, Some("1997")),
            cand("full-date", 0, Some("1997-05-21")),
        ];
        assert_eq!(minimal_tier(&partial_tie).len(), 2);

        let strict_year = vec![
            cand("earlier", 0, Some("1996")),
            cand("later", 0, Some("1997-05-21")),
        ];
        assert_eq!(minimal_tier(&strict_year), vec![0]);

        let mut rank2_case = vec![
            cand("rank1-bad", 0, Some("1995-01-01")),
            cand("rank2-a", 0, Some("1998-06-01")),
            cand("rank2-b", 0, Some("1998-06-01")),
        ];
        let tier1 = minimal_tier(&rank2_case);
        assert_eq!(tier1, vec![0]);
        rank2_case.remove(tier1[0]);
        let tier2 = minimal_tier(&rank2_case);
        assert_eq!(tier2.len(), 2, "rank-2 tie must be detected and held");
    }

    #[test]
    fn acoustid_band_rejects_low_score_ambiguous_band_and_allows_metadata_absent_fallback() {
        let file =
            prefilter_file(0, &landed("Dreams", "Fleetwood Mac", Some(254.0), true)).unwrap();

        let low = BatchMatch {
            recordings: vec![BatchMatchedRecording {
                id: "rec-1".to_owned(),
                score: 0.74,
                title: Some("Dreams".to_owned()),
                artists: vec!["Fleetwood Mac".to_owned()],
                duration: Some(254.0),
                release_ids: vec![],
            }],
            ..BatchMatch::default()
        };
        assert!(filter_acoustid_band(&file, &low).is_err());

        let ambiguous = BatchMatch {
            recordings: vec![
                BatchMatchedRecording {
                    id: "rec-1".to_owned(),
                    score: 0.94,
                    title: Some("Dreams".to_owned()),
                    artists: vec!["Fleetwood Mac".to_owned()],
                    duration: Some(254.0),
                    release_ids: vec![],
                },
                BatchMatchedRecording {
                    id: "rec-2".to_owned(),
                    score: 0.91,
                    title: Some("Another Song".to_owned()),
                    artists: vec!["Fleetwood Mac".to_owned()],
                    duration: Some(254.0),
                    release_ids: vec![],
                },
            ],
            ..BatchMatch::default()
        };
        assert!(filter_acoustid_band(&file, &ambiguous).is_err());

        let sparse = BatchMatch {
            recordings: vec![BatchMatchedRecording {
                id: "rec-1".to_owned(),
                score: 0.92,
                title: None,
                artists: vec![],
                duration: None,
                release_ids: vec!["rel-1".to_owned()],
            }],
            ..BatchMatch::default()
        };
        let passed = filter_acoustid_band(&file, &sparse).unwrap();
        assert_eq!(passed.len(), 1);
        assert_eq!(passed[0].id, "rec-1");
    }
}
