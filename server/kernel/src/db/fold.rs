//! Text folding for accent- and case-insensitive matching, so a keyboard
//! that cannot type an accent still finds the artist. Searches fold in Rust
//! with [`fold_text`]; no SQL statement folds.

use unicode_normalization::UnicodeNormalization;

/// Single-pass ASCII lowercase and whitespace collapse matching
/// `str::split_whitespace()` for all 128 ASCII bytes (including `0x0B`
/// vertical tab, which `u8::is_ascii_whitespace()` omits).
#[must_use]
pub fn fold_ascii_collapse(value: &str) -> String {
    debug_assert!(value.is_ascii());
    let mut out = String::with_capacity(value.len());
    let mut pending_space = false;
    for &byte in value.as_bytes() {
        if matches!(byte, b' ' | b'\t' | b'\n' | 0x0B | 0x0C | b'\r') {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(byte.to_ascii_lowercase() as char);
        }
    }
    out
}

/// Fold text for forgiving search: NFKD, strip combining marks, Unicode
/// default casefold, collapse whitespace. Empty stays empty.
///
/// Matches v2's `_fold_text`, same order of steps, so the shapes agree:
/// `Straße` folds to `strasse`, final sigma `ς` to `σ`, and dotted capital
/// `İ` (decomposed, dot stripped, then folded) to `i`.
pub fn fold_text(value: &str) -> String {
    if value.is_ascii() {
        return fold_ascii_collapse(value);
    }
    let stripped: String = value
        .nfkd()
        .filter(|character| !unicode_normalization::char::is_combining_mark(*character))
        .collect();
    let folded = caseless::default_case_fold_str(&stripped);
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Folding keys names in matching and the v2 artist keys, so it must
    /// agree with v2 step for step.
    #[test]
    fn fold_matches_v2_casefold() {
        for (input, folded) in [
            ("Beyoncé", "beyonce"),
            ("  Sigur   Rós  ", "sigur ros"),
            ("Æther", "æther"),
            ("ﬁsh", "fish"),
            ("", ""),
            ("Straße", "strasse"),
            ("ς", "σ"),
            ("Σ", "σ"),
            ("Οδυσσέας", "οδυσσεασ"),
            ("İ", "i"),
            ("ﬁŒß", "fiœss"),
        ] {
            assert_eq!(fold_text(input), folded, "{input:?}");
        }
    }

    #[test]
    fn fold_ascii_collapse_matches_unicode_path_for_all_128_ascii_bytes() {
        fn unicode_slow(value: &str) -> String {
            let stripped: String = value
                .nfkd()
                .filter(|character| !unicode_normalization::char::is_combining_mark(*character))
                .collect();
            let folded = caseless::default_case_fold_str(&stripped);
            folded.split_whitespace().collect::<Vec<_>>().join(" ")
        }

        for byte in 0u8..=127 {
            let ch = byte as char;
            let sample = format!("  A{ch}{ch}B{ch}  ");
            assert_eq!(
                fold_text(&sample),
                unicode_slow(&sample),
                "byte 0x{byte:02X}"
            );
            let single = ch.to_string();
            assert_eq!(
                fold_text(&single),
                unicode_slow(&single),
                "single byte 0x{byte:02X}"
            );
        }
        assert_eq!(fold_text("\x0B  Foo\x0BBar\t\nBaz \x0C\r"), "foo bar baz");
    }
}
