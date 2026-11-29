//! Small domain text predicates and normalisers shared across crates.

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
