//! Small domain text predicates and normalisers shared across crates.

/// MusicBrainz's "Various Artists" special-purpose artist UUID.
pub const VARIOUS_ARTISTS_MBID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

/// MusicBrainz's 7 special-purpose artists, which stand for no one artist.
/// Each was verified on MusicBrainz (`/ws/2/artist/<id>`): Various Artists,
/// `[unknown]`, `[anonymous]`, `[traditional]`, `[no artist]`, `[data]`, and
/// `[dialogue]`.
///
/// `/v/` (`41ece0f7-91f6-4c87-982c-3a39c5a02586`), which catalog search hides,
/// is a real group and is intentionally excluded from this list.
pub const PLACEHOLDER_ARTIST_MBIDS: [&str; 7] = [
    VARIOUS_ARTISTS_MBID,
    "125ec42a-7229-4250-afc5-e057484327fe",
    "f731ccc4-e22a-43af-a747-64213329e088",
    "9be7f096-97ec-4615-8957-8d40b5dcbc41",
    "eec63d3c-3b81-4ad4-b1e4-7c147d4d2b61",
    "33cf029c-63b0-41a0-9855-be2a3665fb3b",
    "314e1c25-dde7-4e4d-b2f4-0a7b9f7c56dc",
];

/// True for the `8-4-4-4-12` ASCII hex MusicBrainz UUID shape (case-insensitive,
/// ignoring surrounding whitespace). Sentinel ids such as `unknown_*` are not
/// this shape, so they return `false`.
#[must_use]
pub fn is_mbid(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.len() != 36 {
        return false;
    }
    for (index, byte) in trimmed.bytes().enumerate() {
        let is_dash_slot = matches!(index, 8 | 13 | 18 | 23);
        if is_dash_slot != (byte == b'-') {
            return false;
        }
        if !is_dash_slot && !byte.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Trim, validate via [`is_mbid`], and lowercase a MusicBrainz UUID.
#[must_use]
pub fn normalize_mbid(value: &str) -> Option<String> {
    let trimmed = value.trim();
    is_mbid(trimmed).then(|| trimmed.to_ascii_lowercase())
}

/// True when `mbid` is one of MusicBrainz's 7 special-purpose placeholder
/// artist UUIDs (case-insensitive, ignoring surrounding whitespace).
#[must_use]
pub fn is_placeholder_artist_mbid(mbid: &str) -> bool {
    let trimmed = mbid.trim();
    PLACEHOLDER_ARTIST_MBIDS
        .iter()
        .any(|placeholder| trimmed.eq_ignore_ascii_case(placeholder))
}

/// True for a 12-character ISRC (`CCXXXYYNNNNN`: 2 uppercase letters, 3
/// uppercase alphanumeric characters, 7 digits).
#[must_use]
pub fn is_isrc(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 12
        && bytes[..2].iter().all(u8::is_ascii_uppercase)
        && bytes[2..5]
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        && bytes[5..].iter().all(u8::is_ascii_digit)
}

/// Trim, strip hyphens and spaces, ASCII-uppercase, and validate via
/// [`is_isrc`]. Returns `None` when the cleaned string is not a valid ISRC.
#[must_use]
pub fn clean_isrc(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| *ch != '-' && *ch != ' ')
        .map(|ch| ch.to_ascii_uppercase())
        .collect();
    is_isrc(&cleaned).then_some(cleaned)
}

/// A letter of the Latin script, by its Unicode blocks.
#[must_use]
pub fn is_latin_letter(ch: char) -> bool {
    ch.is_alphabetic()
        && matches!(
            ch,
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
                | '\u{ff41}'..='\u{ff5a}'
        )
}

/// Decompose `text` to NFD, drop combining diacritical marks (`U+0300..=U+036F`)
/// that follow a Latin letter, and recompose to NFC. Marks on non-Latin
/// scripts (Cyrillic `Й`/`И`, Japanese kana dakuten, CJK) are preserved.
#[must_use]
pub fn strip_latin_combining_marks(text: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;

    let mut kept = String::with_capacity(text.len());
    let mut after_latin = false;
    for ch in text.nfd() {
        if ('\u{300}'..='\u{36f}').contains(&ch) {
            if !after_latin {
                kept.push(ch);
            }
            continue;
        }
        after_latin = is_latin_letter(ch);
        kept.push(ch);
    }
    kept.nfc().collect()
}

/// Replace MusicBrainz typographic quotes and hyphens/dashes with ASCII.
#[must_use]
pub fn normalize_typography(value: &str) -> String {
    value
        .chars()
        .map(|ch| match ch {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{2010}' | '\u{2011}' | '\u{2013}' | '\u{2014}' => '-',
            other => other,
        })
        .collect()
}

/// Fold an artist name for strict matching: typographic quotes and dashes
/// become ASCII, Latin combining marks drop, case folds, and whitespace
/// collapses. Non-Latin marks (`Й`, `ガ`) and symbols (`$`, `+`, `!`, `†`)
/// stay distinct.
#[must_use]
pub fn fold_artist_text(value: &str) -> String {
    let typographic = normalize_typography(value);
    let stripped = strip_latin_combining_marks(&typographic);
    let folded = caseless::default_case_fold_str(&stripped);
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// First artist from a comma- or semicolon-delimited credit string, trimmed.
#[must_use]
pub fn first_artist(artist: &str) -> String {
    artist
        .split([',', ';'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_mbid_validates_exact_dash_positions() {
        assert!(is_mbid("5b11f4ce-a62d-471e-81fc-a69a8278c7da"));
        assert!(is_mbid("  5B11F4CE-A62D-471E-81FC-A69A8278C7DA \n"));
        // Mispositioned dashes, extra dashes, missing dashes, non-hex, wrong length
        assert!(!is_mbid("123456789-123-1234-1234-123456789012"));
        assert!(!is_mbid("------------------------------------"));
        assert!(!is_mbid("5b11f4cea62d471e81fca69a8278c7da"));
        assert!(!is_mbid("5b11f4ce-a62d-471e-81fc-a69a8278c7dg"));
        assert!(!is_mbid("unknown_artist"));
        assert!(!is_mbid(""));
    }

    #[test]
    fn normalize_mbid_trims_validates_and_lowercases() {
        assert_eq!(
            normalize_mbid("  5B11F4CE-A62D-471E-81FC-A69A8278C7DA "),
            Some("5b11f4ce-a62d-471e-81fc-a69a8278c7da".to_owned())
        );
        assert_eq!(normalize_mbid("123456789-123-1234-1234-123456789012"), None);
        assert_eq!(normalize_mbid("   "), None);
    }

    #[test]
    fn clean_isrc_strips_separators_uppercases_and_validates() {
        assert_eq!(
            clean_isrc(" us-rc1-76-07839 "),
            Some("USRC17607839".to_owned())
        );
        assert_eq!(
            clean_isrc("gb aht 01 00123"),
            Some("GBAHT0100123".to_owned())
        );
        assert_eq!(clean_isrc("USRC17607839"), Some("USRC17607839".to_owned()));
        assert_eq!(clean_isrc("12RC17607839"), None);
        assert_eq!(clean_isrc("USRC1760783X"), None);
        assert_eq!(clean_isrc("short"), None);
    }

    #[test]
    fn placeholder_artist_mbids_match_seven_specials_and_exclude_slash_v() {
        for mbid in PLACEHOLDER_ARTIST_MBIDS {
            assert!(is_placeholder_artist_mbid(mbid));
            assert!(is_placeholder_artist_mbid(&mbid.to_ascii_uppercase()));
        }
        assert!(is_placeholder_artist_mbid(VARIOUS_ARTISTS_MBID));
        // /v/ is a real artist hidden in catalog search only, never a placeholder MBID.
        assert!(!is_placeholder_artist_mbid(
            "41ece0f7-91f6-4c87-982c-3a39c5a02586"
        ));
        assert!(!is_placeholder_artist_mbid(
            "5b11f4ce-a62d-471e-81fc-a69a8278c7da"
        ));
    }

    #[test]
    fn fold_artist_text_folds_latin_and_keeps_scripts_and_symbols() {
        assert_eq!(fold_artist_text("Björk"), "bjork");
        assert_eq!(fold_artist_text("  Sigur   Rós  "), "sigur ros");
        assert_eq!(fold_artist_text("Straße"), "strasse");
        assert_eq!(fold_artist_text("JAY‐Z"), "jay-z");
        assert_eq!(fold_artist_text("Jay–Z"), "jay-z");
        assert_eq!(fold_artist_text("Beyoncé’s"), "beyonce's");
        assert_eq!(fold_artist_text("Rock ‘n’ Roll"), "rock 'n' roll");
        // Non-Latin scripts keep their letters and combining marks distinct.
        assert_eq!(fold_artist_text("宇多田ヒカル"), "宇多田ヒカル");
        assert_eq!(fold_artist_text("Кино"), "кино");
        assert_ne!(fold_artist_text("Йода"), fold_artist_text("Иода"));
        assert_ne!(fold_artist_text("ガゼット"), fold_artist_text("カセット"));
        // Symbols survive and keep names apart.
        assert_eq!(fold_artist_text("!!!"), "!!!");
        assert_eq!(fold_artist_text("†††"), "†††");
        assert_eq!(fold_artist_text("$NOT"), "$not");
        assert_ne!(fold_artist_text("$NOT"), fold_artist_text("Not"));
        assert_eq!(fold_artist_text("+44"), "+44");
        assert_ne!(fold_artist_text("+44"), fold_artist_text("44"));
    }

    #[test]
    fn strip_latin_combining_marks_strips_latin_only() {
        assert_eq!(strip_latin_combining_marks("Björk"), "Bjork");
        assert_eq!(strip_latin_combining_marks("Sigur Rós"), "Sigur Ros");
        assert_eq!(strip_latin_combining_marks("Mötley Crüe"), "Motley Crue");
        // Non-Latin scripts keep their combining marks intact.
        assert_eq!(strip_latin_combining_marks("Йода"), "Йода");
        assert_ne!(
            strip_latin_combining_marks("Йода"),
            strip_latin_combining_marks("Иода")
        );
        assert_eq!(strip_latin_combining_marks("ガゼット"), "ガゼット");
        assert_ne!(
            strip_latin_combining_marks("ガゼット"),
            strip_latin_combining_marks("カセット")
        );
    }
}
