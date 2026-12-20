//! Read-only sidecar and lyric discovery & planning for Library Management.
//!
//! Plans track-stem `.lrc`/`.ttml` renames, folder-level sidecar moves, and
//! `.m3u`/`.m3u8` playlist rewrites without mutating the filesystem. Every
//! filesystem call here is strictly read-only (`std::fs::read_dir`,
//! `std::fs::symlink_metadata`, and `open_file_beneath`).

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use droppedneedle_kernel::beneath::{RootLinks, open_file_beneath};

use super::models::{Eligibility, PlannedItem, SidecarMove};
use super::planner::{
    PlanContext, drop_generated_outputs, folder_shared, keep_bytes, parent_folder,
};
use super::reasons::{self, SidecarUnreadableKind};
use super::selection::CatalogTrack;
use crate::publish::planner::{FileFingerprint, PlanKind};
use crate::publish::{Capability, OutputKind, PublishError, collision_key};
use crate::scan::models::EffectivePolicy;
use crate::tags::{self, TrackFile};

/// Most sidecar files one album may carry, and most directory entries
/// looked at to find them.
const MAX_SIDECARS: usize = 1_000;
const MAX_SIDECAR_ENTRIES: usize = 10_000;

/// Why scanning a folder for sidecar candidates stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SidecarScanError {
    /// A matching sidecar entry was a symbolic link (path relative to album folder).
    Symlink(String),
    /// The directory walk examined more than [`MAX_SIDECAR_ENTRIES`] entries.
    TooManyEntries,
    /// More than [`MAX_SIDECARS`] matching sidecars were found.
    TooManySidecars,
}

/// Shell-style match with `*` and `?`, on already NFC + case-folded text.
/// Iterative two-pointer matching avoids exponential backtracking on patterns
/// with many `*` wildcards (O(N*M) worst case, O(1) extra space).
pub(crate) fn glob(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star_p: Option<usize> = None;
    let mut star_t: usize = 0;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star_p = Some(p);
            star_t = t;
            p += 1;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// Case-insensitive shell-style glob match where `text_lower` is already
/// lowercased.
pub(crate) fn glob_ci(pattern: &str, text_lower: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text_lower.chars().collect();
    glob(&p, &t)
}

/// True when a sidecar pattern matches `relative` (folded). Patterns with
/// a slash match the path below the album folder; others match files in
/// the album folder itself.
pub(crate) fn sidecar_match(patterns: &[Vec<char>], relative: &str) -> bool {
    let text: Vec<char> = relative.chars().collect();
    patterns
        .iter()
        .any(|pattern| (pattern.contains(&'/') || !relative.contains('/')) && glob(pattern, &text))
}

/// True when `path` has a `.lrc` or `.ttml` extension (case-insensitive).
fn is_lyric_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lrc") || e.eq_ignore_ascii_case("ttml"))
}

/// Files below `dir` relative to it, sorted, skipping symlinked folders.
/// `None` when the folder is too large to walk or a matching file is a
/// symbolic link.
pub(crate) fn sidecar_candidates(
    dir: &Path,
    deep: bool,
    patterns: &[Vec<char>],
) -> Option<Vec<String>> {
    sidecar_candidates_detailed(dir, deep, patterns, false).ok()
}

/// Detailed sidecar candidate walk returning the specific reason a folder
/// could not be walked safely. When `only_playlists` is true (in-place
/// renames where `source_dir == dest_dir`), non-playlist entries are ignored
/// before symlink checks and the [`MAX_SIDECARS`] cap.
fn sidecar_candidates_detailed(
    dir: &Path,
    deep: bool,
    patterns: &[Vec<char>],
    only_playlists: bool,
) -> Result<Vec<String>, SidecarScanError> {
    let mut found = Vec::new();
    let mut pending = vec![String::new()];
    let mut examined = 0;
    while let Some(prefix) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(dir.join(&prefix)) else {
            continue;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            examined += 1;
            if examined > MAX_SIDECAR_ENTRIES {
                return Err(SidecarScanError::TooManyEntries);
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let folded = crate::publish::paths::fold_component(&relative);
            if kind.is_dir() {
                if deep {
                    pending.push(relative);
                }
                continue;
            }
            if only_playlists && !crate::publish::playlist::is_playlist_path(&relative) {
                continue;
            }
            if !sidecar_match(patterns, &folded) {
                continue;
            }
            if kind.is_symlink() {
                return Err(SidecarScanError::Symlink(relative));
            }
            if kind.is_file() && tags::format_for_path(Path::new(&relative)).is_err() {
                found.push(relative);
            }
        }
    }
    if found.len() > MAX_SIDECARS {
        return Err(SidecarScanError::TooManySidecars);
    }
    found.sort();
    Ok(found)
}

/// Folded filename stem of a relative path (empty if none).
pub(super) fn folded_file_stem(rel: &str) -> String {
    Path::new(rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(crate::publish::paths::fold_component)
        .unwrap_or_default()
}

/// Folded stems of audio files staying in `(root, dir)` (audio files on disk
/// inside `dir` that are NOT moving out as part of this album bundle).
pub(super) fn staying_audio_stems(
    ctx: &PlanContext<'_>,
    root: &str,
    dir: &str,
    moving_audio_sources: &HashSet<crate::publish::CollisionKey>,
) -> HashSet<String> {
    let mut stems = HashSet::new();
    let Ok(dir_abs) = ctx
        .sandbox
        .resolve_no_symlink(root, if dir.is_empty() { "." } else { dir })
    else {
        return stems;
    };
    let Ok(entries) = std::fs::read_dir(&dir_abs) else {
        return stems;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with(crate::publish::HIDDEN_PREFIX) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !(meta.file_type().is_file() || meta.file_type().is_symlink()) {
            continue;
        }
        if tags::format_for_path(Path::new(&name)).is_err() {
            continue;
        }
        let rel = if dir.is_empty() {
            name.clone()
        } else {
            format!("{dir}/{name}")
        };
        if !moving_audio_sources.contains(&collision_key(root, &rel)) {
            let stem = folded_file_stem(&name);
            if !stem.is_empty() {
                stems.insert(stem);
            }
        }
    }
    stems
}

/// True when `source_dir` holds audio from another catalog album OR any
/// untracked/excluded audio file on disk outside this album's moving audio
/// items.
fn folder_is_shared_on_disk_or_catalog(
    ctx: &PlanContext<'_>,
    source_root: &str,
    source_dir: &str,
    album_id: &str,
    bundle_audio_sources: &HashSet<crate::publish::CollisionKey>,
) -> bool {
    if folder_shared(ctx, source_root, source_dir, album_id, source_dir) {
        return true;
    }
    !staying_audio_stems(ctx, source_root, source_dir, bundle_audio_sources).is_empty()
}

/// Find an existing sibling in `path`'s parent directory whose name folds to
/// the same Unicode NFC + case-folded name as `path` (matching
/// [`CollisionGate`](crate::publish::planner::CollisionGate)), ignoring
/// `own_source` and any path in `freed`.
pub(super) fn find_folded_sibling(
    path: &Path,
    freed: &HashSet<PathBuf>,
    own_source: Option<&Path>,
) -> Option<PathBuf> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return None;
    };
    let wanted = crate::publish::paths::fold_component(name);
    let entries = std::fs::read_dir(parent).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let entry_path = entry.path();
        if freed
            .iter()
            .any(|f| f == &entry_path || crate::publish::paths::same_file(f, &entry_path))
            || own_source.is_some_and(|src| {
                src == entry_path || crate::publish::paths::same_file(src, &entry_path)
            })
        {
            continue;
        }
        if entry.file_name().to_str().is_some_and(|other| {
            other != name && crate::publish::paths::fold_component(other) == wanted
        }) {
            return Some(entry_path);
        }
    }
    None
}

/// True when another name in the folder folds to the same name under
/// Unicode NFC + case-folding, ignoring `own_source` and any path in `freed`.
pub(super) fn folded_sibling_exists(
    path: &Path,
    freed: &HashSet<PathBuf>,
    own_source: Option<&Path>,
) -> bool {
    find_folded_sibling(path, freed, own_source).is_some()
}

/// Whether a `.ttml` holding synced lyrics will sit beside the file once
/// it is placed: one already named like its destination, or its own
/// track-stem `.ttml` travelling (and renaming) with the album's
/// sidecars. Lyrics are read from the `.ttml` first, so an `.lrc` beside
/// it would never be read. When `plan_sidecars` is `false` (a file planned
/// by itself, whose sidecars are not planned) only one already at the
/// destination counts.
pub(super) fn ttml_at_destination(
    ctx: &PlanContext<'_>,
    track: &CatalogTrack,
    dest_root: &str,
    dest_rel: &str,
    plan_sidecars: bool,
    moving_audio_sources: &HashSet<crate::publish::CollisionKey>,
) -> bool {
    let usable = |root: &str, rel: &str| -> Option<String> {
        let root_dir = ctx.sandbox.root_dir(root).ok()?;
        let audio = ctx.sandbox.resolve_no_symlink(root, rel).ok()?;
        let folder = audio.parent()?;
        if !folder.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return None;
        }
        let listed = tags::lyrics::Sidecars::list(folder);
        let ttml = listed.for_track(&audio).ttml?.to_path_buf();
        tags::lyrics::read_ttml_file(TrackFile::new(root_dir, &ttml))
            .filter(|lyrics| lyrics.main.synced())
            .and_then(|_| {
                ttml.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
    };
    if usable(dest_root, dest_rel).is_some() {
        return true;
    }
    if !plan_sidecars {
        return false;
    }
    let organization = &ctx.pinned.profile.organization;
    let source_dir = parent_folder(&track.relative_path);
    if !organization.move_sidecars || source_dir.is_empty() {
        return false;
    }
    let src_stem = folded_file_stem(&track.relative_path);
    if src_stem.is_empty()
        || staying_audio_stems(ctx, &track.root_id, &source_dir, moving_audio_sources)
            .contains(&src_stem)
    {
        return false;
    }
    let patterns: Vec<Vec<char>> = organization
        .sidecar_patterns
        .iter()
        .map(|pattern| {
            crate::publish::paths::fold_component(pattern)
                .chars()
                .collect()
        })
        .collect();
    usable(&track.root_id, &track.relative_path)
        .is_some_and(|name| sidecar_match(&patterns, &crate::publish::paths::fold_component(&name)))
}

/// True when a track-stem `.lrc` in `source_dir` will travel and rename to
/// `dest_rel`'s stem alongside this track (so LRCLIB must not generate a
/// duplicate `.lrc` at destination).
pub(super) fn lrc_travels_to_destination(
    ctx: &PlanContext<'_>,
    track: &CatalogTrack,
    plan_sidecars: bool,
    moving_audio_sources: &HashSet<crate::publish::CollisionKey>,
) -> bool {
    if !plan_sidecars {
        return false;
    }
    let organization = &ctx.pinned.profile.organization;
    let source_dir = parent_folder(&track.relative_path);
    if !organization.move_sidecars || source_dir.is_empty() {
        return false;
    }
    let src_stem = folded_file_stem(&track.relative_path);
    if src_stem.is_empty()
        || staying_audio_stems(ctx, &track.root_id, &source_dir, moving_audio_sources)
            .contains(&src_stem)
    {
        return false;
    }
    let patterns: Vec<Vec<char>> = organization
        .sidecar_patterns
        .iter()
        .map(|pattern| {
            crate::publish::paths::fold_component(pattern)
                .chars()
                .collect()
        })
        .collect();
    let Ok(dir_abs) = ctx.sandbox.resolve_no_symlink(&track.root_id, &source_dir) else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(&dir_abs) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Ok(ft) = entry.file_type() else {
            return false;
        };
        if !ft.is_file() {
            return false;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return false;
        };
        let ext_is_lrc = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lrc"));
        ext_is_lrc
            && folded_file_stem(&name) == src_stem
            && sidecar_match(&patterns, &crate::publish::paths::fold_component(&name))
    })
}

/// Sidecars (track-stem `.lrc`/`.ttml`, cover art, cue sheets, logs, `.m3u`/`.m3u8`)
/// travel with the album. Track-stem lyrics rename alongside their track even
/// in-place (`source_dir == dest_dir`), shared folders keep folder-level
/// sidecars in place with a warning, and `.m3u`/`.m3u8` playlists rewrite
/// relative entries for moved tracks.
pub(super) fn plan_sidecars(
    ctx: &PlanContext<'_>,
    album_id: &str,
    items: &mut [PlannedItem],
    album_root: Option<&(String, String)>,
) {
    let organization = &ctx.pinned.profile.organization;
    if !organization.move_sidecars || organization.sidecar_patterns.is_empty() {
        return;
    }
    let patterns: Vec<Vec<char>> = organization
        .sidecar_patterns
        .iter()
        .map(|pattern| {
            crate::publish::paths::fold_component(pattern)
                .chars()
                .collect()
        })
        .collect();
    let audio_dests: HashSet<_> = items
        .iter()
        .filter_map(|item| item.desired.plan.as_ref())
        .map(|plan| collision_key(&plan.dest_root, &plan.dest_rel))
        .collect();
    let bundle_audio_sources: HashSet<_> = items
        .iter()
        .map(|item| collision_key(&item.source_root, &item.source_rel))
        .collect();
    let moving_audio_sources: HashSet<_> = items
        .iter()
        .filter_map(|item| item.desired.plan.as_ref())
        .filter(|plan| plan.kind == PlanKind::Move)
        .map(|plan| collision_key(&plan.source_root, &plan.source_rel))
        .collect();
    // Strictly paths vacated by `PlanKind::Move` audio items, later unioned
    // with moving sidecar sources so destination checks ignore vacated slots.
    let mut freed_paths: HashSet<PathBuf> = items
        .iter()
        .filter_map(|item| item.desired.plan.as_ref())
        .filter(|plan| plan.kind == PlanKind::Move)
        .filter_map(|plan| {
            ctx.sandbox
                .resolve_no_symlink(&plan.source_root, &plan.source_rel)
                .ok()
        })
        .collect();
    let audio_moves: Vec<crate::publish::playlist::AudioMove> = items
        .iter()
        .filter_map(|item| item.desired.plan.as_ref())
        .filter(|plan| plan.kind == PlanKind::Move)
        .map(|plan| crate::publish::playlist::AudioMove {
            source_root: plan.source_root.clone(),
            source_rel: plan.source_rel.clone(),
            dest_root: plan.dest_root.clone(),
            dest_rel: plan.dest_rel.clone(),
        })
        .collect();

    let mut seen: HashSet<crate::publish::CollisionKey> = HashSet::new();
    let mut consumed_sources: HashSet<crate::publish::CollisionKey> = HashSet::new();

    // Part A: Track-stem `.lrc`/`.ttml` rename for EVERY moving track,
    // including in-place renames (`source_dir == dest_dir`).
    plan_track_stem_sidecars(
        ctx,
        items,
        &patterns,
        &audio_dests,
        &moving_audio_sources,
        &mut freed_paths,
        &mut seen,
        &mut consumed_sources,
    );

    // Part B: Folder-level sidecars (exclusive source folders only) and
    // companion `.m3u`/`.m3u8` rewriting (both moved and in-place).
    let mut source_folders: HashSet<(String, String)> = HashSet::new();
    let firsts: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let plan = item.desired.plan.as_ref()?;
            let folder = parent_folder(&plan.source_rel);
            (plan.kind == PlanKind::Move
                && source_folders.insert((plan.source_root.clone(), folder)))
            .then_some(index)
        })
        .collect();
    let single_source_folder = source_folders.len() == 1;
    for index in firsts {
        plan_folder_sidecars(
            ctx,
            album_id,
            items,
            index,
            &patterns,
            &audio_dests,
            &bundle_audio_sources,
            &moving_audio_sources,
            &audio_moves,
            single_source_folder.then_some(album_root).flatten(),
            &consumed_sources,
            &freed_paths,
            &mut seen,
        );
    }
}

/// Drop generated `.lrc` outputs that are already covered by a traveling
/// track-stem `.lrc` or synced `.ttml` sidecar scheduled in `plan_sidecars`,
/// without emitting a spurious warning.
pub(super) fn drop_traveling_lyric_outputs(ctx: &PlanContext<'_>, items: &mut [PlannedItem]) {
    let mut moving_lrc_keys: HashSet<crate::publish::CollisionKey> = HashSet::new();
    let mut moving_ttml_stems: HashSet<(String, String, String)> = HashSet::new();

    for item in items.iter() {
        let Some(plan) = item.desired.plan.as_ref() else {
            continue;
        };
        for sidecar in &plan.sidecars {
            let Some(ext) = Path::new(&sidecar.dest_rel)
                .extension()
                .and_then(|e| e.to_str())
            else {
                continue;
            };
            if ext.eq_ignore_ascii_case("lrc") {
                moving_lrc_keys.insert(collision_key(&sidecar.dest_root, &sidecar.dest_rel));
            } else if ext.eq_ignore_ascii_case("ttml") {
                let synced = ctx
                    .sandbox
                    .root_dir(&sidecar.source_root)
                    .ok()
                    .zip(
                        ctx.sandbox
                            .resolve_no_symlink(&sidecar.source_root, &sidecar.source_rel)
                            .ok(),
                    )
                    .and_then(|(root_dir, path)| {
                        tags::lyrics::read_ttml_file(TrackFile::new(root_dir, &path))
                    })
                    .is_some_and(|lyrics| lyrics.main.synced());
                if synced {
                    let folder =
                        crate::publish::paths::fold_component(&parent_folder(&sidecar.dest_rel));
                    let stem = folded_file_stem(&sidecar.dest_rel);
                    if !stem.is_empty() {
                        moving_ttml_stems.insert((sidecar.dest_root.clone(), folder, stem));
                    }
                }
            }
        }
    }

    if moving_lrc_keys.is_empty() && moving_ttml_stems.is_empty() {
        return;
    }

    for item in items.iter_mut() {
        drop_generated_outputs(item, |output| {
            if output.kind != OutputKind::Lyrics {
                return None;
            }
            let covered_by_lrc =
                moving_lrc_keys.contains(&collision_key(&output.dest_root, &output.dest_rel));
            let covered_by_ttml = {
                let folder =
                    crate::publish::paths::fold_component(&parent_folder(&output.dest_rel));
                let stem = folded_file_stem(&output.dest_rel);
                moving_ttml_stems.contains(&(output.dest_root.clone(), folder, stem))
            };
            (covered_by_lrc || covered_by_ttml).then(String::new)
        });
    }
}

fn resolve_dest_error_kind(error: &PublishError) -> SidecarUnreadableKind {
    match error {
        PublishError::UnsafePath(_) => SidecarUnreadableKind::Symlink,
        _ => SidecarUnreadableKind::Unresolvable,
    }
}

/// Rename track-stem `.lrc` / `.ttml` sidecars for every `PlanKind::Move`
/// track (including `source_dir == dest_dir`), unless another staying audio
/// file in `source_dir` shares the same stem.
#[allow(clippy::too_many_arguments)]
fn plan_track_stem_sidecars(
    ctx: &PlanContext<'_>,
    items: &mut [PlannedItem],
    patterns: &[Vec<char>],
    audio_dests: &HashSet<crate::publish::CollisionKey>,
    moving_audio_sources: &HashSet<crate::publish::CollisionKey>,
    freed_paths: &mut HashSet<PathBuf>,
    seen: &mut HashSet<crate::publish::CollisionKey>,
    consumed_sources: &mut HashSet<crate::publish::CollisionKey>,
) {
    // Cache direct `.lrc`/`.ttml` entries and staying audio stems per source folder.
    type LyricEntries = Vec<(String, String, String)>;
    let mut dir_lyrics: HashMap<(String, String), LyricEntries> = HashMap::new();
    let mut dir_staying: HashMap<(String, String), HashSet<String>> = HashMap::new();

    // First pass: identify all moving track-stem sidecars so swaps
    // (`01.lrc <-> 02.lrc`) see each other's source as freed.
    struct StemCandidate {
        item_index: usize,
        source_root: String,
        source_rel: String,
        dest_root: String,
        dest_rel: String,
    }
    let mut candidates: Vec<StemCandidate> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some(plan) = item.desired.plan.as_ref() else {
            continue;
        };
        if plan.kind != PlanKind::Move {
            continue;
        }
        let source_dir = parent_folder(&plan.source_rel);
        if source_dir.is_empty() {
            continue;
        }
        let src_stem = folded_file_stem(&plan.source_rel);
        let Some(dst_stem_raw) = Path::new(&plan.dest_rel)
            .file_stem()
            .and_then(|s| s.to_str())
        else {
            continue;
        };
        if src_stem.is_empty() || dst_stem_raw.is_empty() {
            continue;
        }
        let dir_key = (plan.source_root.clone(), source_dir.clone());
        let staying = dir_staying.entry(dir_key.clone()).or_insert_with(|| {
            staying_audio_stems(ctx, &plan.source_root, &source_dir, moving_audio_sources)
        });
        if staying.contains(&src_stem) {
            continue;
        }
        let entries = dir_lyrics.entry(dir_key).or_insert_with(|| {
            let Ok(dir_abs) = ctx
                .sandbox
                .resolve_no_symlink(&plan.source_root, &source_dir)
            else {
                return Vec::new();
            };
            let Ok(read) = std::fs::read_dir(&dir_abs) else {
                return Vec::new();
            };
            let mut found: Vec<(String, String, String)> = Vec::new();
            for entry in read.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let Some(ext) = Path::new(&name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_owned)
                else {
                    continue;
                };
                if !(ext.eq_ignore_ascii_case("lrc") || ext.eq_ignore_ascii_case("ttml")) {
                    continue;
                }
                if !sidecar_match(patterns, &crate::publish::paths::fold_component(&name)) {
                    continue;
                }
                let stem = folded_file_stem(&name);
                if !stem.is_empty() {
                    found.push((name, stem, ext));
                }
            }
            found.sort();
            found
        });
        let dest_dir = parent_folder(&plan.dest_rel);
        for (name, stem, ext) in entries.iter() {
            if *stem != src_stem {
                continue;
            }
            let source_rel = format!("{source_dir}/{name}");
            let dest_rel = if dest_dir.is_empty() {
                format!("{dst_stem_raw}.{ext}")
            } else {
                format!("{dest_dir}/{dst_stem_raw}.{ext}")
            };
            let src_key = collision_key(&plan.source_root, &source_rel);
            // Claim a shared stem sidecar (for example dual-format `01.flac` +
            // `01.mp3` sharing `01.lrc`) at most once so it never self-collides.
            if !consumed_sources.insert(src_key) {
                continue;
            }
            if plan.source_root == plan.dest_root && source_rel == dest_rel {
                continue;
            }
            candidates.push(StemCandidate {
                item_index: index,
                source_root: plan.source_root.clone(),
                source_rel,
                dest_root: plan.dest_root.clone(),
                dest_rel,
            });
        }
    }

    for cand in &candidates {
        if let Ok(path) = ctx
            .sandbox
            .resolve_no_symlink(&cand.source_root, &cand.source_rel)
        {
            freed_paths.insert(path);
        }
    }

    for cand in candidates {
        let excluded = ctx.registry.resolve(&cand.dest_root).is_none_or(|root| {
            root.policy_for(&root.path.join(&cand.dest_rel)) == EffectivePolicy::Excluded
        });
        if excluded {
            items[cand.item_index].block(reasons::root_read_only());
            continue;
        }
        let key = collision_key(&cand.dest_root, &cand.dest_rel);
        let src_abs = ctx
            .sandbox
            .resolve_no_symlink(&cand.source_root, &cand.source_rel)
            .ok();
        let dest_abs = match ctx
            .sandbox
            .resolve_no_symlink(&cand.dest_root, &cand.dest_rel)
        {
            Ok(path) => path,
            Err(error) => {
                items[cand.item_index].block(reasons::sidecar_unreadable_path(
                    Some(&cand.dest_rel),
                    resolve_dest_error_kind(&error),
                ));
                continue;
            }
        };
        let occupied_on_disk = dest_abs.symlink_metadata().is_ok()
            && !src_abs.as_ref().is_some_and(|src| {
                src == &dest_abs || crate::publish::paths::same_file(src, &dest_abs)
            })
            && !freed_paths
                .iter()
                .any(|f| f == &dest_abs || crate::publish::paths::same_file(f, &dest_abs));
        let disk_occupied =
            occupied_on_disk || folded_sibling_exists(&dest_abs, freed_paths, src_abs.as_deref());
        let occupied = audio_dests.contains(&key) || !seen.insert(key) || disk_occupied;
        if occupied {
            items[cand.item_index].facts.collision_relative_path = Some(cand.dest_rel.clone());
            items[cand.item_index].block(reasons::sidecar_collision(Some(&cand.dest_rel)));
            continue;
        }
        let fingerprint = ctx
            .sandbox
            .resolve_no_symlink(&cand.source_root, &cand.source_rel)
            .and_then(|path| {
                if ctx.hash_source_files {
                    crate::publish::paths::hash_regular_file(&path).map(|hashed| FileFingerprint {
                        size: hashed.size,
                        sha256: hashed.sha256,
                        stat: Some(hashed.stat),
                    })
                } else {
                    crate::publish::paths::stat_regular_file(&path).map(|size| FileFingerprint {
                        size,
                        sha256: String::new(),
                        stat: None,
                    })
                }
            });
        let fingerprint = match fingerprint {
            Ok(fp) => fp,
            Err(PublishError::UnsafePath(_)) => {
                items[cand.item_index].block(reasons::sidecar_unreadable_path(
                    Some(&cand.source_rel),
                    SidecarUnreadableKind::Symlink,
                ));
                continue;
            }
            Err(_) => {
                items[cand.item_index].block(reasons::sidecar_unreadable_path(
                    Some(&cand.source_rel),
                    SidecarUnreadableKind::Unreadable,
                ));
                continue;
            }
        };
        let sidecar = crate::publish::planner::SidecarPlan {
            source_root: cand.source_root,
            source_rel: cand.source_rel.clone(),
            dest_root: cand.dest_root,
            dest_rel: cand.dest_rel.clone(),
            fingerprint,
            rewritten: None,
        };
        let item = &mut items[cand.item_index];
        item.diff.sidecars.push(SidecarMove {
            source_relative_path: cand.source_rel,
            destination_relative_path: cand.dest_rel,
        });
        if let Some(plan) = item.desired.plan.as_mut() {
            plan.staged_bytes_estimate += sidecar.fingerprint.size;
            item.estimated_bytes += sidecar.fingerprint.size;
            if !plan.capabilities.contains(&Capability::Sidecars) {
                plan.capabilities.push(Capability::Sidecars);
            }
            plan.sidecars.push(sidecar);
        }
    }
}

/// Sidecars of one moving folder, carried by the item at `index`.
#[allow(clippy::too_many_arguments)]
fn plan_folder_sidecars(
    ctx: &PlanContext<'_>,
    album_id: &str,
    items: &mut [PlannedItem],
    index: usize,
    patterns: &[Vec<char>],
    audio: &HashSet<crate::publish::CollisionKey>,
    bundle_audio_sources: &HashSet<crate::publish::CollisionKey>,
    moving_audio_sources: &HashSet<crate::publish::CollisionKey>,
    audio_moves: &[crate::publish::playlist::AudioMove],
    album_root: Option<&(String, String)>,
    consumed_sources: &HashSet<crate::publish::CollisionKey>,
    base_freed: &HashSet<PathBuf>,
    seen: &mut HashSet<crate::publish::CollisionKey>,
) {
    let Some(plan) = items[index].desired.plan.clone() else {
        return;
    };
    let source_dir = parent_folder(&plan.source_rel);
    let (dest_root, dest_dir) = match album_root {
        Some((root, common_dir)) if root == &plan.dest_root => (root.clone(), common_dir.clone()),
        _ => (plan.dest_root.clone(), parent_folder(&plan.dest_rel)),
    };
    let in_same_dir = source_dir == dest_dir && plan.source_root == dest_root;
    if in_same_dir && audio_moves.is_empty() {
        return;
    }
    if source_dir.is_empty() {
        if !in_same_dir {
            items[index].facts.warnings.push(
                "Files that travel with albums (cover.jpg, .cue sheets) are not moved for an album at the top of a library folder."
                    .to_owned(),
            );
            if items[index].eligibility == Eligibility::Eligible {
                items[index].eligibility = Eligibility::Warning;
            }
        }
        return;
    }
    // Never steal folder-level sidecars out of a folder shared with
    // another catalog album or untracked audio on disk.
    if folder_is_shared_on_disk_or_catalog(
        ctx,
        &plan.source_root,
        &source_dir,
        album_id,
        bundle_audio_sources,
    ) {
        if !in_same_dir {
            items[index]
                .facts
                .warnings
                .push("Shared folder: album sidecars left in place.".to_owned());
            if items[index].eligibility == Eligibility::Eligible {
                items[index].eligibility = Eligibility::Warning;
            }
        }
        return;
    }
    let deep = patterns.iter().any(|pattern| pattern.contains(&'/'));
    let source_path = match ctx
        .sandbox
        .resolve_no_symlink(&plan.source_root, &source_dir)
    {
        Ok(path) => path,
        Err(error) => {
            items[index].block(reasons::sidecar_unreadable_path(
                Some(&source_dir),
                resolve_dest_error_kind(&error),
            ));
            return;
        }
    };
    let found = match sidecar_candidates_detailed(&source_path, deep, patterns, in_same_dir) {
        Ok(found) => found,
        Err(SidecarScanError::Symlink(rel)) => {
            let full_rel = format!("{source_dir}/{rel}");
            items[index].block(reasons::sidecar_unreadable_path(
                Some(&full_rel),
                SidecarUnreadableKind::Symlink,
            ));
            return;
        }
        Err(SidecarScanError::TooManyEntries) => {
            items[index].block(reasons::sidecar_unreadable_path(
                Some(&source_dir),
                SidecarUnreadableKind::TooManyEntries,
            ));
            return;
        }
        Err(SidecarScanError::TooManySidecars) => {
            items[index].block(reasons::sidecar_unreadable_path(
                Some(&source_dir),
                SidecarUnreadableKind::TooManySidecars,
            ));
            return;
        }
    };

    // Protect direct-child `.lrc`/`.ttml` belonging to any audio file staying
    // in `source_dir` (for example an unmoved sibling track in the same bundle).
    let staying_stems = if !in_same_dir {
        staying_audio_stems(ctx, &plan.source_root, &source_dir, moving_audio_sources)
    } else {
        HashSet::new()
    };

    struct FolderCandidate {
        relative: String,
        source_rel: String,
        dest_rel: String,
        is_playlist: bool,
    }
    let mut candidates: Vec<FolderCandidate> = Vec::new();
    let mut folder_freed: HashSet<PathBuf> = base_freed.clone();

    for relative in found {
        let source_rel = format!("{source_dir}/{relative}");
        if consumed_sources.contains(&collision_key(&plan.source_root, &source_rel)) {
            continue;
        }
        if !relative.contains('/')
            && is_lyric_path(&relative)
            && staying_stems.contains(&folded_file_stem(&relative))
        {
            continue;
        }
        let is_playlist = crate::publish::playlist::is_playlist_path(&relative);
        if in_same_dir && !is_playlist {
            continue;
        }
        let dest_rel = if dest_dir.is_empty() {
            relative.clone()
        } else {
            format!("{dest_dir}/{relative}")
        };
        let dest_rel = if relative.contains('/')
            && let Some(root) = ctx.registry.resolve(&dest_root)
        {
            let mut folders = ctx
                .folders
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            crate::publish::paths::canonicalize_existing_ancestors(
                &root.path,
                &dest_rel,
                base_freed,
                &mut folders,
            )
        } else {
            dest_rel
        };
        if !(plan.source_root == dest_root && source_rel == dest_rel)
            && let Ok(src_abs) = ctx
                .sandbox
                .resolve_no_symlink(&plan.source_root, &source_rel)
        {
            folder_freed.insert(src_abs);
        }
        candidates.push(FolderCandidate {
            relative,
            source_rel,
            dest_rel,
            is_playlist,
        });
    }

    let mut sidecars = Vec::new();
    for cand in candidates {
        let mut rewritten: Option<FileFingerprint> = None;
        if cand.is_playlist && !audio_moves.is_empty() {
            let cap = crate::publish::playlist::MAX_PLAYLIST_BYTES as u64;
            let raw_bytes = ctx
                .sandbox
                .root_dir(&plan.source_root)
                .ok()
                .zip(
                    ctx.sandbox
                        .resolve_no_symlink(&plan.source_root, &cand.source_rel)
                        .ok(),
                )
                .and_then(|(dir, path)| open_file_beneath(dir, &path, RootLinks::Follow).ok())
                .and_then(|file| {
                    let mut bytes = Vec::new();
                    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
                    Some(bytes)
                });
            let Some(raw_bytes) = raw_bytes else {
                items[index].block(reasons::sidecar_unreadable_path(
                    Some(&cand.source_rel),
                    SidecarUnreadableKind::Unreadable,
                ));
                return;
            };
            let playlist_src_dir = parent_folder(&cand.source_rel);
            let playlist_dst_dir = parent_folder(&cand.dest_rel);
            match crate::publish::playlist::rewrite_playlist(
                &raw_bytes,
                &plan.source_root,
                &playlist_src_dir,
                &dest_root,
                &playlist_dst_dir,
                audio_moves,
            ) {
                crate::publish::playlist::PlaylistRewrite::Rewritten(new_bytes) => {
                    match keep_bytes(ctx, "management.rewritten_playlist", &new_bytes) {
                        Ok(sha256) => {
                            rewritten = Some(FileFingerprint {
                                size: new_bytes.len() as u64,
                                sha256,
                                stat: None,
                            });
                        }
                        Err(error) => {
                            tracing::error!(%error, "rewritten playlist not stored");
                            items[index].block(reasons::write_failed());
                            return;
                        }
                    }
                }
                crate::publish::playlist::PlaylistRewrite::Unchanged => {
                    if in_same_dir {
                        continue;
                    }
                }
                crate::publish::playlist::PlaylistRewrite::TooLarge => {
                    items[index].facts.warnings.push(format!(
                        "{} is larger than 2 MiB, so its playlist entries were not rewritten.",
                        cand.relative
                    ));
                    if items[index].eligibility == Eligibility::Eligible {
                        items[index].eligibility = Eligibility::Warning;
                    }
                    if in_same_dir {
                        continue;
                    }
                }
                crate::publish::playlist::PlaylistRewrite::NonUtf8 => {
                    items[index].facts.warnings.push(format!(
                        "{} is not UTF-8, so its playlist entries were not rewritten.",
                        cand.relative
                    ));
                    if items[index].eligibility == Eligibility::Eligible {
                        items[index].eligibility = Eligibility::Warning;
                    }
                    if in_same_dir {
                        continue;
                    }
                }
            }
        }
        let key = collision_key(&dest_root, &cand.dest_rel);
        let src_abs_opt = ctx
            .sandbox
            .resolve_no_symlink(&plan.source_root, &cand.source_rel)
            .ok();
        let dest_abs = match ctx.sandbox.resolve_no_symlink(&dest_root, &cand.dest_rel) {
            Ok(path) => path,
            Err(error) => {
                items[index].block(reasons::sidecar_unreadable_path(
                    Some(&cand.dest_rel),
                    resolve_dest_error_kind(&error),
                ));
                return;
            }
        };
        let occupied_on_disk = dest_abs.symlink_metadata().is_ok()
            && !src_abs_opt.as_ref().is_some_and(|src| {
                src == &dest_abs || crate::publish::paths::same_file(src, &dest_abs)
            })
            && !folder_freed
                .iter()
                .any(|f| f == &dest_abs || crate::publish::paths::same_file(f, &dest_abs));
        let disk_occupied = occupied_on_disk
            || folded_sibling_exists(&dest_abs, &folder_freed, src_abs_opt.as_deref());
        let occupied = audio.contains(&key) || !seen.insert(key) || disk_occupied;
        if occupied {
            items[index].facts.collision_relative_path = Some(cand.dest_rel.clone());
            items[index].block(reasons::sidecar_collision(Some(&cand.dest_rel)));
            return;
        }
        let fingerprint = ctx
            .sandbox
            .resolve_no_symlink(&plan.source_root, &cand.source_rel)
            .and_then(|path| {
                if ctx.hash_source_files {
                    crate::publish::paths::hash_regular_file(&path).map(|hashed| FileFingerprint {
                        size: hashed.size,
                        sha256: hashed.sha256,
                        stat: Some(hashed.stat),
                    })
                } else {
                    crate::publish::paths::stat_regular_file(&path).map(|size| FileFingerprint {
                        size,
                        sha256: String::new(),
                        stat: None,
                    })
                }
            });
        let fingerprint = match fingerprint {
            Ok(fp) => fp,
            Err(PublishError::UnsafePath(_)) => {
                items[index].block(reasons::sidecar_unreadable_path(
                    Some(&cand.source_rel),
                    SidecarUnreadableKind::Symlink,
                ));
                return;
            }
            Err(_) => {
                items[index].block(reasons::sidecar_unreadable_path(
                    Some(&cand.source_rel),
                    SidecarUnreadableKind::Unreadable,
                ));
                return;
            }
        };
        sidecars.push(crate::publish::planner::SidecarPlan {
            source_root: plan.source_root.clone(),
            source_rel: cand.source_rel,
            dest_root: dest_root.clone(),
            dest_rel: cand.dest_rel,
            fingerprint,
            rewritten,
        });
    }
    if sidecars.is_empty() {
        return;
    }
    let item = &mut items[index];
    item.diff
        .sidecars
        .extend(sidecars.iter().map(|sidecar| SidecarMove {
            source_relative_path: sidecar.source_rel.clone(),
            destination_relative_path: sidecar.dest_rel.clone(),
        }));
    if let Some(plan) = item.desired.plan.as_mut() {
        let bytes: u64 = sidecars
            .iter()
            .map(|sidecar| {
                sidecar
                    .rewritten
                    .as_ref()
                    .map_or(sidecar.fingerprint.size, |r| r.size)
            })
            .sum();
        plan.staged_bytes_estimate += bytes;
        item.estimated_bytes += bytes;
        if !plan.capabilities.contains(&Capability::Sidecars) {
            plan.capabilities.push(Capability::Sidecars);
        }
        plan.sidecars.extend(sidecars);
    }
}
