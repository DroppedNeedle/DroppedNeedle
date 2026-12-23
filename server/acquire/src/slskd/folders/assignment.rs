use super::{ExpectedTrack, FileFacts, HashMap, TitleFit, fold_title, pair_strength, title_fit};

/// Pair files with tracks one to one, strongest pairs first. Answers
/// track index to file index.
pub(super) fn assign(
    files: &[FileFacts<'_>],
    tracklist: &[ExpectedTrack],
    artist_name: &str,
    album_title: &str,
    album_request: bool,
) -> HashMap<usize, usize> {
    let multi_disc = tracklist.iter().any(|track| track.disc_number > 1);
    // A single has no neighbouring tracks to corroborate a number or length.
    // A mix name is part of its identity even when repeated by the album.
    let single = match tracklist {
        [track] if album_request => track
            .title
            .as_deref()
            .filter(|title| fold_title(title) == fold_title(album_title)),
        _ => None,
    };
    let mix_key = single
        .filter(|title| {
            title
                .split(|ch: char| !ch.is_alphanumeric())
                .any(|word| word.eq_ignore_ascii_case("mix") || word.eq_ignore_ascii_case("remix"))
        })
        .map(fold_title);
    let mut pairs: Vec<(u8, usize, usize)> = Vec::new();
    for (track_index, track) in tracklist.iter().enumerate() {
        for (file_index, file) in files.iter().enumerate() {
            if let Some(title) = single
                && (title_fit(file, Some(title), artist_name, album_title) != TitleFit::Strong
                    || mix_key
                        .as_ref()
                        .is_some_and(|key| !file.signal.ends_with(key))
                    || !crate::deemix::pick::versions_agree(title, "", &file.raw))
            {
                continue;
            }
            let strength = pair_strength(
                file,
                track,
                track_index + 1,
                multi_disc,
                artist_name,
                album_title,
            );
            if strength > 0 {
                pairs.push((strength, track_index, file_index));
            }
        }
    }
    pairs.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut by_track = HashMap::new();
    let mut used = vec![false; files.len()];
    for (_, track, file) in pairs {
        if by_track.contains_key(&track) || used[file] {
            continue;
        }
        used[file] = true;
        by_track.insert(track, file);
    }
    by_track
}
