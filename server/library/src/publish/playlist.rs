//! Pure in-memory `.m3u` / `.m3u8` companion playlist rewriter.
//!
//! Zero filesystem I/O lives here: the planner passes raw playlist bytes
//! and the album bundle's audio move table, and stages any rewritten bytes
//! through `BlobStore` and the publisher's `prepare_sidecar`.

use std::collections::HashMap;

use super::paths::{CollisionKey, collision_key};

/// Maximum playlist size parsed for rewriting (2 MiB). Larger files are
/// moved verbatim with a warning.
pub const MAX_PLAYLIST_BYTES: usize = 2 * 1024 * 1024;

/// One moved audio track inside an album bundle.
#[derive(Debug, Clone)]
pub struct AudioMove {
    pub source_root: String,
    pub source_rel: String,
    pub dest_root: String,
    pub dest_rel: String,
}

/// Outcome of attempting to rewrite a companion `.m3u` / `.m3u8` playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistRewrite {
    /// At least one relative entry was rewritten; carries the exact new bytes.
    Rewritten(Vec<u8>),
    /// Valid UTF-8 playlist under the cap, but no entry needed updating.
    Unchanged,
    /// Exceeded `MAX_PLAYLIST_BYTES`; move verbatim with a warning.
    TooLarge,
    /// Contained non-UTF-8 bytes; leave untouched with a warning.
    NonUtf8,
}

/// True when `rel` has a `.m3u` or `.m3u8` extension (ASCII case-insensitive).
pub fn is_playlist_path(rel: &str) -> bool {
    let Some((_, ext)) = rel.rsplit_once('.') else {
        return false;
    };
    ext.eq_ignore_ascii_case("m3u") || ext.eq_ignore_ascii_case("m3u8")
}

/// Rewrite relative track references inside `bytes` for a playlist moving from
/// `(source_root, source_playlist_dir)` to `(dest_root, dest_playlist_dir)`.
pub fn rewrite_playlist(
    bytes: &[u8],
    source_root: &str,
    source_playlist_dir: &str,
    dest_root: &str,
    dest_playlist_dir: &str,
    moves: &[AudioMove],
) -> PlaylistRewrite {
    if bytes.len() > MAX_PLAYLIST_BYTES {
        return PlaylistRewrite::TooLarge;
    }
    let (has_bom, body_bytes) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (true, rest)
    } else {
        (false, bytes)
    };
    let Ok(text) = std::str::from_utf8(body_bytes) else {
        return PlaylistRewrite::NonUtf8;
    };

    let mut exact_map: HashMap<(&str, &str), &AudioMove> = HashMap::with_capacity(moves.len());
    let mut folded_map: HashMap<CollisionKey, Option<&AudioMove>> =
        HashMap::with_capacity(moves.len());
    for mv in moves {
        exact_map.insert((mv.source_root.as_str(), mv.source_rel.as_str()), mv);
        let key = collision_key(&mv.source_root, &mv.source_rel);
        folded_map
            .entry(key)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(mv));
    }

    let mut out = String::with_capacity(text.len() + 32);
    let mut changed = false;

    for raw_line in split_lines_preserving_endings(text) {
        let (line, ending) = split_ending(raw_line);
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            out.push_str(line);
            out.push_str(ending);
            continue;
        }
        if let Some(rewritten) = rewrite_entry(
            line,
            source_root,
            source_playlist_dir,
            dest_root,
            dest_playlist_dir,
            &exact_map,
            &folded_map,
        ) && rewritten != line
        {
            out.push_str(&rewritten);
            out.push_str(ending);
            changed = true;
            continue;
        }
        out.push_str(line);
        out.push_str(ending);
    }

    if !changed {
        return PlaylistRewrite::Unchanged;
    }

    let mut result = Vec::with_capacity(out.len() + if has_bom { 3 } else { 0 });
    if has_bom {
        result.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    result.extend_from_slice(out.as_bytes());
    PlaylistRewrite::Rewritten(result)
}

fn rewrite_entry(
    entry: &str,
    source_root: &str,
    source_playlist_dir: &str,
    dest_root: &str,
    dest_playlist_dir: &str,
    exact_map: &HashMap<(&str, &str), &AudioMove>,
    folded_map: &HashMap<CollisionKey, Option<&AudioMove>>,
) -> Option<String> {
    if is_untouchable_entry(entry) {
        return None;
    }
    let use_backslash = entry.contains('\\') && !entry.contains('/');
    let resolved_rel = resolve_relative_within_root(source_playlist_dir, entry)?;
    let matched = exact_map
        .get(&(source_root, resolved_rel.as_str()))
        .copied()
        .or_else(|| {
            folded_map
                .get(&collision_key(source_root, &resolved_rel))
                .and_then(|slot| *slot)
        })?;
    if matched.dest_root != dest_root {
        return None;
    }
    let rel = relative_path(dest_playlist_dir, &matched.dest_rel);
    if use_backslash {
        Some(rel.replace('/', "\\"))
    } else {
        Some(rel)
    }
}

fn is_untouchable_entry(entry: &str) -> bool {
    if entry.contains('\0') {
        return true;
    }
    if entry.starts_with('/') || entry.starts_with('\\') {
        return true;
    }
    let bytes = entry.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    if has_url_scheme(entry) {
        return true;
    }
    false
}

fn has_url_scheme(entry: &str) -> bool {
    let Some((scheme, _)) = entry.split_once("://") else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn resolve_relative_within_root(base_dir: &str, entry: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base_dir.is_empty() {
        Vec::new()
    } else {
        base_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    for seg in entry.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            normal => parts.push(normal),
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn relative_path(from_dir: &str, to_rel: &str) -> String {
    let from_parts: Vec<&str> = if from_dir.is_empty() {
        Vec::new()
    } else {
        from_dir.split('/').filter(|s| !s.is_empty()).collect()
    };
    let to_parts: Vec<&str> = to_rel.split('/').filter(|s| !s.is_empty()).collect();
    let common = from_parts
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = Vec::with_capacity((from_parts.len() - common) + (to_parts.len() - common));
    out.extend(std::iter::repeat_n("..", from_parts.len() - common));
    out.extend_from_slice(&to_parts[common..]);
    out.join("/")
}

fn split_lines_preserving_endings(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            lines.push(&text[start..=i]);
            start = i + 1;
        }
        i += 1;
    }
    if start < bytes.len() {
        lines.push(&text[start..]);
    }
    lines
}

fn split_ending(raw: &str) -> (&str, &str) {
    if let Some(stripped) = raw.strip_suffix("\r\n") {
        (stripped, "\r\n")
    } else if let Some(stripped) = raw.strip_suffix('\n') {
        (stripped, "\n")
    } else {
        (raw, "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mv(src: &str, dst: &str) -> AudioMove {
        AudioMove {
            source_root: "music".to_owned(),
            source_rel: src.to_owned(),
            dest_root: "music".to_owned(),
            dest_rel: dst.to_owned(),
        }
    }

    #[test]
    fn preserves_bom_crlf_directives_and_rewrites_relative_entries() {
        let input = "\u{FEFF}#EXTM3U\r\n#EXTINF:123,Artist - Song\r\n01 Old.flac\r\nhttps://example.com/stream.mp3\r\n/abs/path.flac\r\nC:\\Music\\track.flac\r\n\\\\server\\share\\track.flac\r\n../../escape.flac\r\n";
        let moves = vec![mv("Artist/Album/01 Old.flac", "Artist/Album/01 New.flac")];
        let rewritten = rewrite_playlist(
            input.as_bytes(),
            "music",
            "Artist/Album",
            "music",
            "Artist/Album",
            &moves,
        );
        let expected = "\u{FEFF}#EXTM3U\r\n#EXTINF:123,Artist - Song\r\n01 New.flac\r\nhttps://example.com/stream.mp3\r\n/abs/path.flac\r\nC:\\Music\\track.flac\r\n\\\\server\\share\\track.flac\r\n../../escape.flac\r\n";
        assert_eq!(
            rewritten,
            PlaylistRewrite::Rewritten(expected.as_bytes().to_vec())
        );
    }

    #[test]
    fn rewrites_flat_to_multidisc_subfolders() {
        let input = "1-01.flac\n2-01.flac";
        let moves = vec![
            mv("Album/1-01.flac", "Artist/Album/Disc 1/01 One.flac"),
            mv("Album/2-01.flac", "Artist/Album/Disc 2/01 Two.flac"),
        ];
        let rewritten = rewrite_playlist(
            input.as_bytes(),
            "music",
            "Album",
            "music",
            "Artist/Album",
            &moves,
        );
        assert_eq!(
            rewritten,
            PlaylistRewrite::Rewritten(b"Disc 1/01 One.flac\nDisc 2/01 Two.flac".to_vec())
        );
    }

    #[test]
    fn leaves_non_utf8_and_oversized_untouched() {
        assert_eq!(
            rewrite_playlist(&[0xFF, 0xFE, b'\n'], "music", "a", "music", "b", &[]),
            PlaylistRewrite::NonUtf8
        );
        let big = vec![b'a'; MAX_PLAYLIST_BYTES + 1];
        assert_eq!(
            rewrite_playlist(&big, "music", "a", "music", "b", &[]),
            PlaylistRewrite::TooLarge
        );
    }

    #[test]
    fn leaves_leading_backslash_and_ambiguous_folded_moves_untouched() {
        let moves = vec![
            mv("raw/a.flac", "org/a.flac"),
            mv("raw/Track.flac", "org/01.flac"),
            mv("raw/track.flac", "org/02.flac"),
        ];
        // Single leading backslash (`\raw\a.flac`) is Windows drive-relative root
        // and must stay untouched; `TRACK.flac` matches both `Track.flac` and
        // `track.flac` case-insensitively (ambiguous) and must stay untouched.
        let input = "\\a.flac\nTRACK.flac\n";
        assert_eq!(
            rewrite_playlist(input.as_bytes(), "music", "raw", "music", "org", &moves),
            PlaylistRewrite::Unchanged
        );
    }
}
