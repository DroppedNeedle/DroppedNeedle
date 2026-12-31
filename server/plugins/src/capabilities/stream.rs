//! `streaming_source`: plugins serve audio for recordings the library
//! does not have.
//!
//! Local files always win; a plugin is asked only after the library
//! misses, so it can never shadow a track you own. Plugins are asked in
//! name order under a 5 second budget each and the first answer wins. A
//! plugin gets the recording MBID and the signed-in user's id, never a
//! token.
//!
//! An answer is a `path` or a `url`, never both, and the host checks it
//! before a byte moves:
//! - A path (relative paths stay inside the plugin folder) is classified
//!   with strict precedence `Library` > `Downloads` > `PluginOwned` (an
//!   offline/unreadable library root fails closed), refuses `.recycle` and
//!   `.droppedneedle-management-*` under library roots, and is opened once
//!   via `open_file_beneath(..., RootLinks::Refuse)` so no symlink below any
//!   root, FIFO, device, or check-then-open swap can be followed.
//! - A URL must be `http(s)` without credentials, must not name a non-public
//!   IP literal, `localhost`, or an official MetaBrainz host, and is opened
//!   through `HttpClientFactory::public_direct_no_redirect()` (public-only DNS
//!   at connect time, no proxy, no cookies). Every hop shares one
//!   `PROXY_TIMEOUT` budget, checks `remote_addr()` fail-closed, and follows
//!   at most 3 redirects (`301`, `302`, `303`, `307`, `308`) without
//!   `https -> http` downgrade.

use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use droppedneedle_kernel::beneath::{RootLinks, met_a_link, open_file_beneath};
use droppedneedle_kernel::http_client::{
    check_web_url, is_metabrainz_host, is_public_ip, is_public_lookup_error, transport_error,
    url_is_non_public_literal, web_hop,
};
use droppedneedle_library::scan::fs::{
    MANAGEMENT_ARTIFACT_PREFIX, RECYCLE_BIN_DIRECTORY_NAME, is_management_artifact,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::super::host::{LoadedPlugin, PluginHost};
use super::super::manifest::Capability;
use super::super::protocol::methods;
use super::{call, decode};

/// Budget per plugin.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
/// Redirects the proxy follows, each re-checked.
pub const MAX_REDIRECTS: usize = 3;
/// Shared connect-and-headers budget across all hops of a proxied stream.
pub const PROXY_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for the next chunk of a proxied stream.
pub const PROXY_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Largest proxied stream (500 MiB).
pub const PROXY_MAX_BYTES: u64 = 500 * 1024 * 1024;

/// A plugin's answer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginStreamRef {
    /// Local file the host may serve or transcode.
    pub path: String,
    /// Remote `http(s)` URL the host proxies.
    pub url: String,
    /// Content type hint; the host decides when empty.
    pub content_type: String,
    /// Track length, when the plugin knows it.
    pub duration_seconds: Option<f64>,
}

/// Which allowed folder class a plugin's local file path belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginFileScope {
    /// Inside any configured library root (highest precedence).
    Library,
    /// Inside the plugin's `downloads_dir` setting (outside library roots).
    Downloads,
    /// Inside `plugin_dir` or `data_dir` (outside library and downloads roots).
    PluginOwned,
}

/// Allowed root folders for a plugin's local file answer, grouped by trust
/// class (`library` > `downloads` > `plugin_owned`).
#[derive(Debug, Clone, Default)]
pub struct PluginFileRoots {
    /// Configured music library roots (highest precedence).
    pub library: Vec<PathBuf>,
    /// Plugin `downloads_dir` roots (outside library roots).
    pub downloads: Vec<PathBuf>,
    /// Plugin directory and plugin data directory (lowest precedence).
    pub plugin_owned: Vec<PathBuf>,
}

/// A plugin local file verified beneath one allowed root and opened once
/// without following any symlink below that root.
#[derive(Debug)]
pub struct CheckedPluginFile {
    /// Canonical root folder the file was opened beneath.
    pub root: PathBuf,
    /// Canonical path of the file beneath `root`.
    pub path: PathBuf,
    /// Trust class of `root`.
    pub scope: PluginFileScope,
    /// Regular-file handle opened once via `open_file_beneath(..., RootLinks::Refuse)`.
    pub file: std::fs::File,
    /// `fstat` metadata from `file`.
    pub metadata: std::fs::Metadata,
}

/// A checked plugin stream.
#[derive(Debug)]
pub enum PluginStream {
    /// A regular file inside an allowed root, opened once with `O_NOFOLLOW`.
    File {
        /// Plugin that answered.
        plugin: String,
        /// Canonical path beneath `root`.
        path: PathBuf,
        /// Canonical root folder the file was opened beneath.
        root: PathBuf,
        /// Trust class of `root`.
        scope: PluginFileScope,
        /// Already-opened regular-file handle verified with `O_NOFOLLOW`.
        file: std::fs::File,
        /// `fstat` metadata from `file`.
        metadata: std::fs::Metadata,
        /// Content type hint.
        content_type: String,
        /// Track length, when known.
        duration_seconds: Option<f64>,
    },
    /// A policy-checked public `http(s)` URL.
    Remote {
        /// Plugin that answered.
        plugin: String,
        /// The URL.
        url: reqwest::Url,
        /// Content type hint.
        content_type: String,
        /// Track length, when known.
        duration_seconds: Option<f64>,
    },
}

/// Why opening a plugin stream URL failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenUrlError {
    /// Refused by SSRF, redirect, or URL policy. Callers must not fall back
    /// from `HEAD` to `GET` on a policy refusal.
    Refused(String),
    /// Network, timeout, or upstream transport fault (URL already redacted).
    Transport(String),
}

impl std::fmt::Display for OpenUrlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) | Self::Transport(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for OpenUrlError {}

impl PluginHost {
    /// Ask `streaming_source` plugins for one recording. `library_roots`
    /// are the music roots a path answer may also point into.
    pub async fn resolve_stream(
        &self,
        recording_mbid: &str,
        user_id: &str,
        library_roots: &[PathBuf],
    ) -> Option<PluginStream> {
        if recording_mbid.is_empty() || user_id.is_empty() {
            return None;
        }
        for plugin in self.serving(Capability::StreamingSource) {
            let params = json!({ "recording_mbid": recording_mbid, "user_id": user_id });
            let Ok(value) = call(&plugin, methods::RESOLVE_STREAM, params, RESOLVE_TIMEOUT).await
            else {
                continue;
            };
            let Ok(Some(answer)) =
                decode::<Option<PluginStreamRef>>(&plugin, methods::RESOLVE_STREAM, value)
            else {
                continue;
            };
            match self.check_ref(&plugin, answer, library_roots).await {
                Ok(stream) => return Some(stream),
                Err(reason) => {
                    tracing::warn!(
                        plugin = %plugin.manifest.name,
                        %reason,
                        "plugin stream refused"
                    );
                }
            }
        }
        None
    }

    async fn check_ref(
        &self,
        plugin: &LoadedPlugin,
        answer: PluginStreamRef,
        library_roots: &[PathBuf],
    ) -> Result<PluginStream, String> {
        let name = plugin.manifest.name.clone();
        match (answer.path.trim(), answer.url.trim()) {
            (path, "") if !path.is_empty() => {
                let mut roots = PluginFileRoots {
                    library: library_roots.to_vec(),
                    downloads: Vec::new(),
                    plugin_owned: vec![PathBuf::from(&plugin.directory), self.data_dir(&name)],
                };
                if plugin
                    .manifest
                    .settings
                    .iter()
                    .any(|field| field.key == "downloads_dir")
                    && let Some(dir) = self
                        .running_setting(&name, "downloads_dir")
                        .filter(|dir| !dir.trim().is_empty())
                {
                    roots.downloads.push(PathBuf::from(dir.trim()));
                }
                let base = PathBuf::from(&plugin.directory);
                let wanted = PathBuf::from(path);
                let candidate = if wanted.is_absolute() {
                    wanted
                } else {
                    resolve_relative_inside(&base, &wanted)?
                };
                let checked = tokio::task::spawn_blocking(move || {
                    contained_file_classified(&candidate, &roots)
                })
                .await
                .map_err(|error| error.to_string())??;
                Ok(PluginStream::File {
                    plugin: name,
                    path: checked.path,
                    root: checked.root,
                    scope: checked.scope,
                    file: checked.file,
                    metadata: checked.metadata,
                    content_type: answer.content_type,
                    duration_seconds: answer.duration_seconds,
                })
            }
            ("", url) if !url.is_empty() => {
                let url = check_url_policy(url)?;
                Ok(PluginStream::Remote {
                    plugin: name,
                    url,
                    content_type: answer.content_type,
                    duration_seconds: answer.duration_seconds,
                })
            }
            _ => Err("the answer must set exactly one of path or url".to_owned()),
        }
    }
}

/// Resolve a relative plugin path against `base`, refusing any `..` traversal
/// that would escape `base`.
fn resolve_relative_inside(base: &Path, relative: &Path) -> Result<PathBuf, String> {
    let base_abs = if base.is_absolute() {
        base.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| "plugin folder path is not absolute".to_owned())?
            .join(base)
    };
    let mut base_lex =
        lexical_absolute(&base_abs).ok_or_else(|| "plugin folder path is invalid".to_owned())?;
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return Err("relative path escapes the plugin folder".to_owned());
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err("relative path is not relative".to_owned());
            }
        }
    }
    if parts.is_empty() {
        return Err("the path is not a file".to_owned());
    }
    for part in parts {
        base_lex.push(part);
    }
    Ok(base_lex)
}

/// Normalize an absolute path lexically (resolving `.` and `..` without
/// touching the filesystem or following symlinks). Rejects relative paths and
/// any `..` escaping `/`.
fn lexical_absolute(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    let mut depth = 0usize;
    for component in path.components() {
        match component {
            Component::RootDir => {
                out.push(Component::RootDir.as_os_str());
                depth = 0;
            }
            Component::CurDir => {}
            Component::Normal(part) => {
                out.push(part);
                depth += 1;
            }
            Component::ParentDir => {
                if depth == 0 {
                    return None;
                }
                out.pop();
                depth -= 1;
            }
            Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// If an offline library root sits under a symlinked existing ancestor (e.g.
/// `/alias/offline-music` where `/alias -> /mnt`), derive its canonical-prefix
/// sentinel `/mnt/offline-music` too so neither spelling can fall through to a
/// lower-precedence root.
fn partial_canonical_sentinel(lexical: &Path) -> Option<PathBuf> {
    let mut tail = Vec::new();
    let mut cursor = lexical;
    while let Some(name) = cursor.file_name() {
        tail.push(name.to_os_string());
        cursor = cursor.parent()?;
        if let Ok(real_ancestor) = cursor.canonicalize() {
            let mut out = real_ancestor;
            for part in tail.into_iter().rev() {
                out.push(part);
            }
            return (out != lexical).then_some(out);
        }
    }
    None
}

fn root_lexical(raw: &Path) -> Option<PathBuf> {
    if raw.is_absolute() {
        lexical_absolute(raw)
    } else {
        std::env::current_dir()
            .ok()
            .and_then(|cwd| lexical_absolute(&cwd.join(raw)))
    }
}

struct ResolvedRoot {
    lexical: PathBuf,
    canonical: PathBuf,
    depth: usize,
    #[cfg(unix)]
    identity: Option<(u64, u64)>,
}

#[cfg(unix)]
fn dir_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.is_dir().then_some((meta.dev(), meta.ino()))
}

fn resolved_root(raw: &Path, canonical: PathBuf) -> ResolvedRoot {
    let lexical = root_lexical(raw).unwrap_or_else(|| canonical.clone());
    let depth = canonical.components().count();
    #[cfg(unix)]
    let identity = dir_identity(&canonical);
    ResolvedRoot {
        lexical,
        canonical,
        depth,
        #[cfg(unix)]
        identity,
    }
}

fn resolve_roots(raw_roots: &[PathBuf]) -> Vec<ResolvedRoot> {
    let mut out: Vec<ResolvedRoot> = raw_roots
        .iter()
        .filter_map(|raw| Some(resolved_root(raw, raw.canonicalize().ok()?)))
        .collect();
    out.sort_by_key(|root| std::cmp::Reverse(root.depth));
    out
}

fn is_strictly_plain_below(below: &Path) -> bool {
    let mut count = 0usize;
    for component in below.components() {
        match component {
            Component::Normal(_) => count += 1,
            _ => return false,
        }
    }
    count > 0
}

fn match_in_roots<'a>(
    group: &'a [ResolvedRoot],
    path: &Path,
) -> Option<(&'a ResolvedRoot, PathBuf)> {
    for root in group {
        let below = path
            .strip_prefix(&root.canonical)
            .ok()
            .or_else(|| path.strip_prefix(&root.lexical).ok());
        if let Some(below) = below
            && is_strictly_plain_below(below)
        {
            return Some((root, below.to_path_buf()));
        }
    }
    None
}

/// Match `path` strictly against each root's canonical path (never its lexical
/// alias), for post-resolution canonical-space scope upgrades.
fn match_in_canonical_roots<'a>(
    group: &'a [ResolvedRoot],
    path: &Path,
) -> Option<(&'a ResolvedRoot, PathBuf)> {
    for root in group {
        if let Ok(below) = path.strip_prefix(&root.canonical)
            && is_strictly_plain_below(below)
        {
            return Some((root, below.to_path_buf()));
        }
    }
    None
}

/// Case-insensitive check for `.recycle` and `.droppedneedle-management-*`
/// components under library roots so case-insensitive filesystems cannot
/// bypass artifact exclusion via mixed-case spellings.
fn is_library_management_artifact(path: &Path) -> bool {
    if is_management_artifact(path) {
        return true;
    }
    path.components().any(|component| {
        let lower = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        lower == RECYCLE_BIN_DIRECTORY_NAME || lower.starts_with(MANAGEMENT_ARTIFACT_PREFIX)
    })
}

/// Re-classify `path` in canonical root space against offline library
/// sentinels, canonical `library_resolved`, and canonical `downloads_resolved`.
fn upgrade_scope_in_canonical_space(
    path: &Path,
    offline_library_sentinels: &[PathBuf],
    library_resolved: &[ResolvedRoot],
    downloads_resolved: &[ResolvedRoot],
    scope: &mut PluginFileScope,
    root_real: &mut PathBuf,
    below: &mut PathBuf,
) -> Result<(), String> {
    if *scope != PluginFileScope::Library {
        if offline_library_sentinels
            .iter()
            .any(|sentinel| path.starts_with(sentinel))
        {
            return Err("the library folder is unavailable".to_owned());
        }
        if let Some((lib, lib_below)) = match_in_canonical_roots(library_resolved, path) {
            *scope = PluginFileScope::Library;
            *root_real = lib.canonical.clone();
            *below = lib_below;
        }
    }
    if *scope == PluginFileScope::PluginOwned
        && let Some((dl, dl_below)) = match_in_canonical_roots(downloads_resolved, path)
    {
        *scope = PluginFileScope::Downloads;
        *root_real = dl.canonical.clone();
        *below = dl_below;
    }
    Ok(())
}

#[cfg(unix)]
fn find_ancestor_match<'a>(
    path: &Path,
    roots: &'a [ResolvedRoot],
) -> Result<Option<(&'a ResolvedRoot, PathBuf)>, String> {
    use std::os::unix::fs::MetadataExt as _;

    let mut cursor = path.parent();
    while let Some(ancestor) = cursor {
        let meta = std::fs::symlink_metadata(ancestor)
            .map_err(|_| "could not verify folder identity for the plugin file".to_owned())?;
        if !meta.is_dir() {
            return Err(
                "symlinks inside the plugin, downloads, or library folders are not allowed"
                    .to_owned(),
            );
        }
        let id = (meta.dev(), meta.ino());
        if let Some(matched) = roots.iter().find(|r| r.identity == Some(id))
            && let Ok(tail) = path.strip_prefix(ancestor)
            && is_strictly_plain_below(tail)
        {
            return Ok(Some((matched, tail.to_path_buf())));
        }
        cursor = ancestor.parent();
    }
    Ok(None)
}

/// On Unix (including Linux CIFS/SMB case-folding mounts and bind mounts),
/// compare `(dev, ino)` of every ancestor directory of `display_path` up to `/`
/// against resolved `library` and `downloads` roots so nested lower-precedence
/// roots, case-folded paths, or bind mounts can never downgrade scope.
#[cfg(unix)]
fn upgrade_scope_by_ancestor_identity(
    mut display_path: PathBuf,
    library_resolved: &[ResolvedRoot],
    downloads_resolved: &[ResolvedRoot],
    scope: &mut PluginFileScope,
    root_real: &mut PathBuf,
    below: &mut PathBuf,
) -> Result<PathBuf, String> {
    if *scope != PluginFileScope::Library
        && let Some((lib, tail)) = find_ancestor_match(&display_path, library_resolved)?
    {
        *scope = PluginFileScope::Library;
        *root_real = lib.canonical.clone();
        display_path = lib.canonical.join(&tail);
        *below = tail;
    }
    if *scope == PluginFileScope::PluginOwned
        && let Some((dl, tail)) = find_ancestor_match(&display_path, downloads_resolved)?
    {
        *scope = PluginFileScope::Downloads;
        *root_real = dl.canonical.clone();
        display_path = dl.canonical.join(&tail);
        *below = tail;
    }
    Ok(display_path)
}

fn check_library_artifacts(
    scope: PluginFileScope,
    below: &Path,
    target: &Path,
    display_path: Option<&Path>,
    library_resolved: &[ResolvedRoot],
) -> Result<(), String> {
    if scope != PluginFileScope::Library {
        return Ok(());
    }
    let path_has_artifact = |candidate: &Path| {
        library_resolved.iter().any(|lib| {
            candidate
                .strip_prefix(&lib.canonical)
                .is_ok_and(is_library_management_artifact)
        })
    };
    if is_library_management_artifact(below)
        || path_has_artifact(target)
        || display_path.is_some_and(path_has_artifact)
    {
        return Err("library recycle and management files cannot be streamed".to_owned());
    }
    Ok(())
}

/// On case-insensitive filesystems (macOS/SMB), `canonicalize()` may adjust
/// letter casing without traversing any symlink. Confirm the re-cased path
/// opens symlink-free and points to the exact same inode as `metadata` so a
/// concurrent symlink swap cannot spoof the lookup key.
fn verified_display_path(root_real: &Path, target: &Path, metadata: &std::fs::Metadata) -> PathBuf {
    let Ok(resolved) = target.canonicalize() else {
        return target.to_path_buf();
    };
    if resolved == target || !resolved.starts_with(root_real) {
        return target.to_path_buf();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let same_inode = open_file_beneath(root_real, &resolved, RootLinks::Refuse)
            .and_then(|reopened| reopened.metadata())
            .is_ok_and(|other| other.dev() == metadata.dev() && other.ino() == metadata.ino());
        if same_inode {
            resolved
        } else {
            target.to_path_buf()
        }
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        resolved
    }
}

/// Classify `candidate` against `roots` with strict precedence
/// `Library` > `Downloads` > `PluginOwned`, reject `.recycle` and
/// `.droppedneedle-management-*` under library roots, and open the regular file
/// once via [`open_file_beneath`] with [`RootLinks::Refuse`] so no symlink
/// below any root, FIFO, device, or TOCTOU swap can succeed.
pub fn contained_file_classified(
    candidate: &Path,
    roots: &PluginFileRoots,
) -> Result<CheckedPluginFile, String> {
    let named = lexical_absolute(candidate)
        .ok_or_else(|| "the path must be an absolute path without escaping root".to_owned())?;

    let mut library_resolved = Vec::new();
    let mut offline_library_sentinels = Vec::new();
    for raw in &roots.library {
        let lex = root_lexical(raw);
        match raw.canonicalize() {
            Ok(canonical) => {
                let resolved = resolved_root(raw, canonical);
                #[cfg(unix)]
                if resolved.identity.is_none() {
                    if let Some(lex) = lex {
                        if let Some(partial) = partial_canonical_sentinel(&lex) {
                            offline_library_sentinels.push(partial);
                        }
                        offline_library_sentinels.push(lex);
                    }
                    offline_library_sentinels.push(resolved.canonical);
                    continue;
                }
                library_resolved.push(resolved);
            }
            Err(_) => {
                if let Some(lex) = lex {
                    if let Some(partial) = partial_canonical_sentinel(&lex) {
                        offline_library_sentinels.push(partial);
                    }
                    offline_library_sentinels.push(lex);
                }
            }
        }
    }
    library_resolved.sort_by_key(|root| std::cmp::Reverse(root.depth));

    if offline_library_sentinels
        .iter()
        .any(|sentinel| named.starts_with(sentinel))
    {
        return Err("the library folder is unavailable".to_owned());
    }

    let downloads_resolved = resolve_roots(&roots.downloads);
    let plugin_owned_resolved = resolve_roots(&roots.plugin_owned);

    let (mut scope, mut root_real, mut below) =
        if let Some((root, below)) = match_in_roots(&library_resolved, &named) {
            (PluginFileScope::Library, root.canonical.clone(), below)
        } else if let Some((root, below)) = match_in_roots(&downloads_resolved, &named) {
            (PluginFileScope::Downloads, root.canonical.clone(), below)
        } else if let Some((root, below)) = match_in_roots(&plugin_owned_resolved, &named) {
            (PluginFileScope::PluginOwned, root.canonical.clone(), below)
        } else {
            return Err(
                "the file is outside the plugin folder, its downloads folder and the library"
                    .to_owned(),
            );
        };

    let target = root_real.join(&below);

    // Re-check `target` in canonical root space (canonical prefixes only) so a
    // symlinked `downloads_dir` or `plugin_owned` root pointing inside a
    // library (or downloads) root can never downgrade the file's scope.
    upgrade_scope_in_canonical_space(
        &target,
        &offline_library_sentinels,
        &library_resolved,
        &downloads_resolved,
        &mut scope,
        &mut root_real,
        &mut below,
    )?;

    check_library_artifacts(scope, &below, &target, None, &library_resolved)?;

    let file = open_file_beneath(&root_real, &target, RootLinks::Refuse).map_err(|error| {
        if met_a_link(&error) {
            "symlinks inside the plugin, downloads, or library folders are not allowed".to_owned()
        } else if error.kind() == std::io::ErrorKind::NotFound {
            "the file does not exist".to_owned()
        } else if error.kind() == std::io::ErrorKind::InvalidInput {
            "the path is not a file".to_owned()
        } else {
            error.to_string()
        }
    })?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("the path is not a file".to_owned());
    }
    let display_path = verified_display_path(&root_real, &target, &metadata);

    // On case-insensitive mounts (macOS APFS, Linux CIFS/SMB) and bind mounts,
    // re-run canonical-space scope upgrades on `display_path` and compare
    // ancestor directory `(dev, ino)` identities so wrong-case spellings or
    // bind mounts can never downgrade `Library`/`Downloads` scope.
    upgrade_scope_in_canonical_space(
        &display_path,
        &offline_library_sentinels,
        &library_resolved,
        &downloads_resolved,
        &mut scope,
        &mut root_real,
        &mut below,
    )?;
    #[cfg(unix)]
    let display_path = upgrade_scope_by_ancestor_identity(
        display_path,
        &library_resolved,
        &downloads_resolved,
        &mut scope,
        &mut root_real,
        &mut below,
    )?;

    // Re-check library artifacts after final scope and canonical display path
    // are known (dropping `file` immediately on refusal).
    if let Err(reason) = check_library_artifacts(
        scope,
        &below,
        &target,
        Some(&display_path),
        &library_resolved,
    ) {
        drop(file);
        return Err(reason);
    }

    Ok(CheckedPluginFile {
        root: root_real,
        path: display_path,
        scope,
        file,
        metadata,
    })
}

/// Whether an address is one a plugin URL may reach: globally routable
/// only, like Python's `is_global` (v2's rule). The rule lives in the
/// HTTP client factory (`droppedneedle_kernel::http_client::is_public_ip`),
/// which the public client's lookup follows too.
pub fn public_ip(ip: IpAddr) -> bool {
    is_public_ip(ip)
}

/// Validate an initial plugin stream URL before any network connection:
/// `http(s)`, non-empty host, no credentials, no non-public IP literal or
/// `localhost` (including trailing dots), and no official MetaBrainz host.
/// Drops any `#fragment`.
pub fn check_url_policy(raw: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(raw).map_err(|_| "the URL does not parse".to_owned())?;
    let checked = check_web_url(&parsed).ok_or_else(|| {
        "only public http and https URLs without credentials are allowed".to_owned()
    })?;
    if url_is_non_public_literal(&checked) {
        return Err("local or private addresses are not allowed".to_owned());
    }
    if checked.host_str().is_some_and(is_metabrainz_host) {
        return Err("MetaBrainz hosts are not allowed".to_owned());
    }
    Ok(checked)
}

/// Validate one redirect target against `current`: resolves relative locations,
/// enforces [`check_web_url`] plus no `https -> http` downgrade ([`web_hop`]),
/// refuses non-public IP literals / `localhost`, and refuses MetaBrainz hosts.
pub fn check_redirect_hop(current: &reqwest::Url, location: &str) -> Result<reqwest::Url, String> {
    let next = current
        .join(location)
        .map_err(|_| "a redirect location does not parse".to_owned())?;
    let checked = web_hop(current, &next)
        .ok_or_else(|| "redirect target is not an allowed web URL".to_owned())?;
    if url_is_non_public_literal(&checked) {
        return Err("redirect targets a local or private address".to_owned());
    }
    if checked.host_str().is_some_and(is_metabrainz_host) {
        return Err("redirect targets a MetaBrainz host".to_owned());
    }
    Ok(checked)
}

/// Accept only single-span byte ranges (`bytes=start-end`, `bytes=start-`, or
/// `bytes=-suffix`) with ASCII digits and one hyphen.
fn valid_byte_range(range: &str) -> bool {
    let Some(spec) = range.strip_prefix("bytes=") else {
        return false;
    };
    let Some((start, end)) = spec.split_once('-') else {
        return false;
    };
    if end.contains('-') || (start.is_empty() && end.is_empty()) {
        return false;
    }
    start.bytes().all(|b| b.is_ascii_digit()) && end.bytes().all(|b| b.is_ascii_digit())
}

/// Open a plugin stream URL through a client built by
/// `HttpClientFactory::public_direct_no_redirect()` with `method` (`GET` or
/// `HEAD`).
///
/// Validates hop 0 with [`check_url_policy`], shares one [`PROXY_TIMEOUT`]
/// connect-and-headers deadline across all hops, checks `response.remote_addr()`
/// fail-closed on every hop, and follows at most [`MAX_REDIRECTS`] redirects
/// (`301`, `302`, `303`, `307`, `308`) validated by [`check_redirect_hop`].
pub async fn open_url_with_method(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: reqwest::Url,
    range: Option<&str>,
) -> Result<reqwest::Response, OpenUrlError> {
    open_url_inner(
        client,
        method,
        url,
        range,
        PROXY_TIMEOUT,
        public_ip,
        tokio::time::Instant::now,
    )
    .await
}

async fn open_url_inner(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: reqwest::Url,
    range: Option<&str>,
    budget: Duration,
    peer_allowed: fn(IpAddr) -> bool,
    now: impl Fn() -> tokio::time::Instant,
) -> Result<reqwest::Response, OpenUrlError> {
    if method != reqwest::Method::GET && method != reqwest::Method::HEAD {
        return Err(OpenUrlError::Refused(
            "only GET and HEAD are allowed".to_owned(),
        ));
    }
    let range = if method == reqwest::Method::GET {
        match range {
            Some(value) if valid_byte_range(value) => Some(value),
            Some(_) => return Err(OpenUrlError::Refused("invalid Range header".to_owned())),
            None => None,
        }
    } else {
        None
    };
    let mut current = check_url_policy(url.as_str()).map_err(OpenUrlError::Refused)?;
    let deadline = now() + budget;

    for hop in 0..=MAX_REDIRECTS {
        let mut request = client.request(method.clone(), current.clone());
        if let Some(range) = range {
            request = request.header(reqwest::header::RANGE, range);
        }
        // Only connect and headers are bounded here (shared across all hops);
        // the body is paced by [`proxy_chunks`], so a long track is never cut
        // off mid-play.
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            return Err(OpenUrlError::Transport(
                "the server did not answer in time".to_owned(),
            ));
        }
        let response = tokio::time::timeout(remaining, request.send())
            .await
            .map_err(|_| OpenUrlError::Transport("the server did not answer in time".to_owned()))?
            .map_err(|error| {
                if is_public_lookup_error(&error) {
                    OpenUrlError::Refused(
                        "the host resolves to a local or private address".to_owned(),
                    )
                } else {
                    OpenUrlError::Transport(transport_error(error))
                }
            })?;
        match response.remote_addr() {
            Some(address) if peer_allowed(address.ip()) => {}
            _ => {
                return Err(OpenUrlError::Refused(
                    "the connection went to a local or private address".to_owned(),
                ));
            }
        }
        if !response.status().is_redirection() {
            return Ok(response);
        }
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Err(OpenUrlError::Refused(format!(
                "unsupported redirect status {}",
                response.status().as_u16()
            )));
        }
        if hop == MAX_REDIRECTS {
            return Err(OpenUrlError::Refused("too many redirects".to_owned()));
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| OpenUrlError::Refused("a redirect had no location".to_owned()))?;
        current = check_redirect_hop(&current, location).map_err(OpenUrlError::Refused)?;
    }
    Err(OpenUrlError::Refused("too many redirects".to_owned()))
}

/// Open a plugin stream URL via `GET` through a client built by
/// `HttpClientFactory::public_direct_no_redirect()`.
pub async fn open_url(
    client: &reqwest::Client,
    url: reqwest::Url,
    range: Option<&str>,
) -> Result<reqwest::Response, OpenUrlError> {
    open_url_with_method(client, reqwest::Method::GET, url, range).await
}

/// The body of a proxied response as chunks: each chunk must arrive within
/// [`PROXY_IDLE_TIMEOUT`], and the stream ends in an error past
/// [`PROXY_MAX_BYTES`].
pub fn proxy_chunks(
    response: reqwest::Response,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> + Send + 'static {
    futures_util::stream::unfold(Some((response, 0u64)), |state| async move {
        let (mut response, sent) = state?;
        match tokio::time::timeout(PROXY_IDLE_TIMEOUT, response.chunk()).await {
            Ok(Ok(Some(bytes))) => {
                let sent = sent + bytes.len() as u64;
                if sent > PROXY_MAX_BYTES {
                    return Some((
                        Err(std::io::Error::other("plugin stream is over 500 MiB")),
                        None,
                    ));
                }
                Some((Ok(bytes.to_vec()), Some((response, sent))))
            }
            Ok(Ok(None)) => None,
            Ok(Err(error)) => Some((Err(std::io::Error::other(transport_error(error))), None)),
            Err(_) => Some((Err(std::io::Error::other("plugin stream stalled")), None)),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read one complete HTTP request head from a mock connection. Reading to
    /// `\r\n\r\n` keeps request bytes out of the socket when the mock closes
    /// it, so Linux sends FIN instead of RST.
    async fn read_http_request_head(sock: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt as _;
        let mut buf = Vec::with_capacity(1024);
        let mut chunk = [0u8; 1024];
        loop {
            let n = sock.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|window| window == b"\r\n\r\n") || buf.len() >= 64 * 1024 {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// Write a one-shot mock HTTP response. The mock closes each connection
    /// after one request, so every reply declares `Connection: close`; without
    /// it reqwest/hyper pools the socket and the next request races the close
    /// with ECONNRESET.
    async fn write_http_response(sock: &mut tokio::net::TcpStream, response: &str) {
        use tokio::io::AsyncWriteExt as _;
        let (head, body) = response.split_once("\r\n\r\n").unwrap_or((response, ""));
        let reply = format!("{head}\r\nConnection: close\r\n\r\n{body}");
        let _ = sock.write_all(reply.as_bytes()).await;
    }

    #[test]
    fn only_public_addresses_pass() {
        for blocked in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "100.100.100.200",
            "::1",
            "fe80::1",
            "fd00::1",
            "fd00:ec2::254",
            "::ffff:127.0.0.1",
            "2002:7f00:1::",
            "64:ff9b::7f00:1",
            "2001::1",
            "::127.0.0.1",
            "fec0::1",
            "2001:db8::1",
        ] {
            assert!(!public_ip(blocked.parse().unwrap()), "{blocked}");
        }
        for open in ["93.184.216.34", "2606:4700::1111", "2002:5db8:d822::1"] {
            assert!(public_ip(open.parse().unwrap()), "{open}");
        }
    }

    #[test]
    fn url_policy_and_redirect_hops_block_ssrf_metabrainz_and_downgrades() {
        for bad in [
            "http://127.0.0.1/a.flac",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.100.100.200/latest/meta-data/",
            "http://[::ffff:127.0.0.1]/a.flac",
            "http://[2002:7f00:1::]/a.flac",
            "http://[fd00:ec2::254]/a.flac",
            "http://localhost:8080/a.flac",
            "http://localhost./a.flac",
            "http://sub.localhost./a.flac",
            "https://musicbrainz.org/ws/2/recording/abc",
            "https://api.listenbrainz.org./1/latest",
            "https://coverartarchive.org/release/abc/front",
            "file:///etc/passwd",
            "https://user:pw@example.com/a.flac",
        ] {
            assert!(
                check_url_policy(bad).is_err(),
                "expected URL policy refusal for {bad}"
            );
        }

        let cleaned = check_url_policy("https://cdn.example.com/track.flac#secret").unwrap();
        assert_eq!(cleaned.as_str(), "https://cdn.example.com/track.flac");
        assert!(cleaned.fragment().is_none());

        let https = reqwest::Url::parse("https://cdn.example.com/start.flac").unwrap();
        assert!(
            check_redirect_hop(&https, "http://cdn.example.com/downgrade.flac").is_err(),
            "https -> http downgrade must be refused"
        );
        assert!(check_redirect_hop(&https, "https://127.0.0.1/x.flac").is_err());
        assert!(check_redirect_hop(&https, "https://localhost./x.flac").is_err());
        assert!(check_redirect_hop(&https, "https://musicbrainz.org/x.flac").is_err());
        assert!(check_redirect_hop(&https, "file:///etc/passwd").is_err());
        let ok_hop = check_redirect_hop(&https, "/cdn/final.flac#frag").unwrap();
        assert_eq!(ok_hop.as_str(), "https://cdn.example.com/cdn/final.flac");
        let http = reqwest::Url::parse("http://cdn.example.com/start.flac").unwrap();
        let upgraded = check_redirect_hop(&http, "https://cdn2.example.com/track.flac").unwrap();
        assert_eq!(upgraded.as_str(), "https://cdn2.example.com/track.flac");
    }

    #[test]
    fn files_respect_scope_precedence_symlinks_artifacts_and_offline_roots() {
        let scratch = droppedneedle_kernel::test_support::ScratchDir::new("stream-roots-class")
            .expect("scratch");
        let base = scratch.path().canonicalize().unwrap();
        let library = base.join("library");
        let library_incoming = library.join("incoming");
        let downloads = base.join("downloads");
        let plugin_dir = base.join("plugin");
        let data_dir = base.join("data");
        let outside = base.join("outside");
        for dir in [
            &library_incoming,
            &library.join(".recycle"),
            &library.join(".droppedneedle-management-1"),
            &downloads,
            &plugin_dir,
            &data_dir,
            &outside,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(library.join("a.flac"), b"lib").unwrap();
        std::fs::write(library_incoming.join("overlap.flac"), b"overlap").unwrap();
        std::fs::write(library.join(".recycle/trash.flac"), b"trash").unwrap();
        std::fs::write(library.join(".droppedneedle-management-1/tmp.flac"), b"tmp").unwrap();
        std::fs::write(downloads.join("dl.flac"), b"dl").unwrap();
        std::fs::write(plugin_dir.join("own.flac"), b"own").unwrap();
        std::fs::write(data_dir.join("cached.flac"), b"cache").unwrap();
        std::fs::write(outside.join("secret.flac"), b"secret").unwrap();

        // Admin-symlinked library root is allowed; symlinks below any root are refused.
        let alias_library = base.join("alias-library");
        std::os::unix::fs::symlink(&library, &alias_library).unwrap();
        std::os::unix::fs::symlink(library.join("a.flac"), library.join("in-root-link.flac"))
            .unwrap();
        std::os::unix::fs::symlink(library.join("a.flac"), data_dir.join("to-lib.flac")).unwrap();
        std::os::unix::fs::symlink(library.join("a.flac"), downloads.join("to-lib.flac")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.flac"), plugin_dir.join("to-out.flac"))
            .unwrap();

        // Symlinked plugin_owned root pointing inside library still classifies as Library.
        let alias_plugin_into_lib = base.join("alias-plugin-lib");
        std::os::unix::fs::symlink(&library_incoming, &alias_plugin_into_lib).unwrap();

        let roots = PluginFileRoots {
            library: vec![alias_library.clone()],
            downloads: vec![library_incoming.clone(), downloads.clone()],
            plugin_owned: vec![
                downloads.clone(),
                plugin_dir.clone(),
                data_dir.clone(),
                alias_plugin_into_lib.clone(),
            ],
        };

        // Precedence: Library > Downloads > PluginOwned.
        let via_alias = contained_file_classified(&alias_library.join("a.flac"), &roots).unwrap();
        assert_eq!(via_alias.scope, PluginFileScope::Library);
        assert_eq!(via_alias.root, library);
        assert_eq!(via_alias.path, library.join("a.flac"));

        let overlap =
            contained_file_classified(&library_incoming.join("overlap.flac"), &roots).unwrap();
        assert_eq!(overlap.scope, PluginFileScope::Library);

        let via_symlinked_plugin_root =
            contained_file_classified(&alias_plugin_into_lib.join("overlap.flac"), &roots).unwrap();
        assert_eq!(via_symlinked_plugin_root.scope, PluginFileScope::Library);
        assert_eq!(via_symlinked_plugin_root.root, library);

        let dl = contained_file_classified(&downloads.join("dl.flac"), &roots).unwrap();
        assert_eq!(dl.scope, PluginFileScope::Downloads);

        let own = contained_file_classified(&plugin_dir.join("own.flac"), &roots).unwrap();
        assert_eq!(own.scope, PluginFileScope::PluginOwned);

        // Traversal, symlinks below roots, artifacts, and directories are all refused.
        for bad in [
            plugin_dir.join("../outside/secret.flac"),
            library.join("in-root-link.flac"),
            data_dir.join("to-lib.flac"),
            downloads.join("to-lib.flac"),
            plugin_dir.join("to-out.flac"),
            library.join(".recycle/trash.flac"),
            library.join(".droppedneedle-management-1/tmp.flac"),
            library.clone(),
        ] {
            assert!(
                contained_file_classified(&bad, &roots).is_err(),
                "must refuse {}",
                bad.display()
            );
        }

        // FIFO is refused without hanging.
        #[cfg(unix)]
        {
            let fifo = plugin_dir.join("pipe.flac");
            let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            // SAFETY: valid NUL-terminated path for test FIFO creation.
            assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
            assert!(contained_file_classified(&fifo, &roots).is_err());
        }

        // Offline/unreadable library root fails closed and never falls through to Downloads.
        let offline_lib = downloads.join("offline-music");
        let roots_with_offline = PluginFileRoots {
            library: vec![offline_lib.clone()],
            downloads: vec![downloads.clone()],
            plugin_owned: vec![plugin_dir.clone()],
        };
        assert!(
            contained_file_classified(&offline_lib.join("song.flac"), &roots_with_offline).is_err()
        );

        // Relative paths cannot escape plugin_dir.
        assert!(resolve_relative_inside(&plugin_dir, Path::new("../outside/secret.flac")).is_err());
        assert_eq!(
            resolve_relative_inside(&plugin_dir, Path::new("sub/../own.flac")).unwrap(),
            plugin_dir.join("own.flac")
        );

        // Mixed-case .recycle and .droppedneedle-management-* are refused under library roots.
        let mixed_recycle = library.join(".RECYCLE");
        let mixed_mgmt = library.join(".DroppedNeedle-Management-42");
        std::fs::create_dir_all(&mixed_recycle).unwrap();
        std::fs::create_dir_all(&mixed_mgmt).unwrap();
        std::fs::write(mixed_recycle.join("trash.flac"), b"trash").unwrap();
        std::fs::write(mixed_mgmt.join("tmp.flac"), b"tmp").unwrap();
        assert!(contained_file_classified(&mixed_recycle.join("trash.flac"), &roots).is_err());
        assert!(contained_file_classified(&mixed_mgmt.join("tmp.flac"), &roots).is_err());

        // Canonical-only scope matcher ignores root.lexical aliases.
        let lib_roots = resolve_roots(std::slice::from_ref(&alias_library));
        assert!(match_in_canonical_roots(&lib_roots, &alias_library.join("a.flac")).is_none());
        assert!(match_in_canonical_roots(&lib_roots, &library.join("a.flac")).is_some());

        // Ancestor (dev, ino) check upgrades scope when a lower-precedence path
        // shares an ancestor directory inode with a library or downloads root
        // (including when the lower-precedence root is nested inside a higher-
        // precedence root, and failing closed when an ancestor cannot be stated
        // or is a symlink).
        #[cfg(unix)]
        {
            let dl_roots = resolve_roots(std::slice::from_ref(&downloads));
            let mut scope = PluginFileScope::PluginOwned;
            let mut root_real = base.clone();
            let mut below = PathBuf::from("library/a.flac");
            let display_path = upgrade_scope_by_ancestor_identity(
                library.join("a.flac"),
                &lib_roots,
                &dl_roots,
                &mut scope,
                &mut root_real,
                &mut below,
            )
            .unwrap();
            assert_eq!(scope, PluginFileScope::Library);
            assert_eq!(root_real, library);
            assert_eq!(below, PathBuf::from("a.flac"));
            assert_eq!(display_path, library.join("a.flac"));

            // Nested lower-precedence root inside `library` (walk must not stop at `root_real`).
            let library_incoming = library.join("incoming");
            std::fs::create_dir_all(&library_incoming).unwrap();
            let overlap = library_incoming.join("overlap.flac");
            std::fs::write(&overlap, b"overlap").unwrap();
            let mut scope = PluginFileScope::PluginOwned;
            let mut root_real = library_incoming.clone();
            let mut below = PathBuf::from("overlap.flac");
            let display_path = upgrade_scope_by_ancestor_identity(
                overlap.clone(),
                &lib_roots,
                &dl_roots,
                &mut scope,
                &mut root_real,
                &mut below,
            )
            .unwrap();
            assert_eq!(scope, PluginFileScope::Library);
            assert_eq!(root_real, library);
            assert_eq!(below, PathBuf::from("incoming/overlap.flac"));
            assert_eq!(display_path, library.join("incoming/overlap.flac"));

            let mut scope = PluginFileScope::PluginOwned;
            let mut root_real = base.clone();
            let mut below = PathBuf::from("downloads/dl.flac");
            let display_path = upgrade_scope_by_ancestor_identity(
                downloads.join("dl.flac"),
                &lib_roots,
                &dl_roots,
                &mut scope,
                &mut root_real,
                &mut below,
            )
            .unwrap();
            assert_eq!(scope, PluginFileScope::Downloads);
            assert_eq!(root_real, downloads);
            assert_eq!(below, PathBuf::from("dl.flac"));
            assert_eq!(display_path, downloads.join("dl.flac"));

            // Missing or symlink ancestor fails closed instead of keeping `PluginOwned`.
            let mut scope = PluginFileScope::PluginOwned;
            let mut root_real = base.clone();
            let mut below = PathBuf::from("missing-dir/a.flac");
            assert!(
                upgrade_scope_by_ancestor_identity(
                    base.join("missing-dir/a.flac"),
                    &lib_roots,
                    &dl_roots,
                    &mut scope,
                    &mut root_real,
                    &mut below,
                )
                .is_err()
            );
            let mut scope = PluginFileScope::PluginOwned;
            let mut root_real = base.clone();
            let mut below = PathBuf::from("alias-library/a.flac");
            assert!(
                upgrade_scope_by_ancestor_identity(
                    alias_library.join("a.flac"),
                    &lib_roots,
                    &dl_roots,
                    &mut scope,
                    &mut root_real,
                    &mut below,
                )
                .is_err()
            );
        }
    }

    #[tokio::test]
    async fn open_url_blocks_loopback_before_tcp_and_validates_range_and_methods() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_bg = std::sync::Arc::clone(&hits);
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                hits_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = read_http_request_head(&mut sock).await;
                write_http_response(&mut sock, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi")
                    .await;
            }
        });
        let factory = droppedneedle_kernel::http_client::HttpClientFactory::new().unwrap();
        let client = factory.public_direct_no_redirect();

        for raw in [
            format!("http://{addr}/a.flac"),
            format!("http://localhost:{}/a.flac", addr.port()),
            format!("http://localhost.:{}/a.flac", addr.port()),
        ] {
            let url = reqwest::Url::parse(&raw).unwrap();
            let err = open_url(client, url, None).await.unwrap_err();
            assert!(
                matches!(err, OpenUrlError::Refused(_)),
                "expected policy refusal for {raw}, got {err:?}"
            );
        }
        server.abort();
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "open_url must never connect to loopback before refusing"
        );

        // Invalid Range headers and non-GET/HEAD methods are refused before connecting.
        let pub_url =
            reqwest::Url::parse("https://cdn.example.com/a.flac?token=secret123").unwrap();
        for bad_range in ["bytes=-", "bytes=0-1, 2-3", "items=0-1", "bytes=abc-1"] {
            let err = open_url(client, pub_url.clone(), Some(bad_range))
                .await
                .unwrap_err();
            assert!(matches!(err, OpenUrlError::Refused(_)), "{bad_range}");
        }
        let bad_method = open_url_with_method(client, reqwest::Method::POST, pub_url, None)
            .await
            .unwrap_err();
        assert!(matches!(bad_method, OpenUrlError::Refused(_)));
        assert!(valid_byte_range("bytes=0-10"));
        assert!(valid_byte_range("bytes=10-"));
        assert!(valid_byte_range("bytes=-10"));
    }

    #[tokio::test]
    async fn open_url_enforces_remote_addr_redirects_305_head_range_and_redacts_tokens() {
        use std::net::SocketAddr;
        use std::sync::Arc;

        struct FixedAddr(SocketAddr);
        impl reqwest::dns::Resolve for FixedAddr {
            fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
                let addr = self.0;
                Box::pin(async move { Ok(Box::new(std::iter::once(addr)) as reqwest::dns::Addrs) })
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_bg = Arc::clone(&seen);
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let seen_bg = Arc::clone(&seen_bg);
                tokio::spawn(async move {
                    let req = read_http_request_head(&mut sock).await;
                    let first_line = req.lines().next().unwrap_or_default().to_owned();
                    seen_bg.lock().unwrap().push(req);
                    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                    let reply = match path {
                        "/305" => "HTTP/1.1 305 Use Proxy\r\nLocation: http://proxy.example.test/\r\nContent-Length: 0\r\n\r\n".to_owned(),
                        "/loop/0" => "HTTP/1.1 302 Found\r\nLocation: /loop/1\r\nContent-Length: 0\r\n\r\n".to_owned(),
                        "/loop/1" => "HTTP/1.1 302 Found\r\nLocation: /loop/2\r\nContent-Length: 0\r\n\r\n".to_owned(),
                        "/loop/2" => "HTTP/1.1 302 Found\r\nLocation: /loop/3\r\nContent-Length: 0\r\n\r\n".to_owned(),
                        "/loop/3" => "HTTP/1.1 302 Found\r\nLocation: /loop/4\r\nContent-Length: 0\r\n\r\n".to_owned(),
                        "/redir-ok" => "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\n\r\n".to_owned(),
                        "/final" => {
                            if first_line.starts_with("HEAD ") {
                                "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 42\r\n\r\n".to_owned()
                            } else {
                                "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 4\r\n\r\nDATA".to_owned()
                            }
                        }
                        _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_owned(),
                    };
                    write_http_response(&mut sock, &reply).await;
                });
            }
        });

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .dns_resolver(Arc::new(FixedAddr(addr)))
            .build()
            .unwrap();
        let url_for = |path: &str| {
            reqwest::Url::parse(&format!("http://cdn.example.test:{}{path}", addr.port())).unwrap()
        };

        // Real public `open_url` (real `public_ip`) refuses a loopback peer via `remote_addr()`.
        seen.lock().unwrap().clear();
        let err = open_url(&client, url_for("/final"), None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, OpenUrlError::Refused(ref m) if m.contains("local or private")),
            "expected remote_addr() refusal, got {err:?}"
        );
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "hostname passed check_url_policy and connected via FixedAddr before remote_addr() refused"
        );

        // 305 Use Proxy is refused (never followed).
        let err = open_url_inner(
            &client,
            reqwest::Method::GET,
            url_for("/305"),
            None,
            PROXY_TIMEOUT,
            |_| true,
            tokio::time::Instant::now,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, OpenUrlError::Refused(ref m) if m.contains("305")));

        // More than MAX_REDIRECTS (3) hops is refused before reading hop 4's Location.
        let err = open_url_inner(
            &client,
            reqwest::Method::GET,
            url_for("/loop/0"),
            None,
            PROXY_TIMEOUT,
            |_| true,
            tokio::time::Instant::now,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, OpenUrlError::Refused(ref m) if m.contains("too many redirects")));

        // HEAD follows 302 and sends no Range header; GET sends validated Range.
        seen.lock().unwrap().clear();
        let head_resp = open_url_inner(
            &client,
            reqwest::Method::HEAD,
            url_for("/redir-ok"),
            Some("bytes=0-3"),
            PROXY_TIMEOUT,
            |_| true,
            tokio::time::Instant::now,
        )
        .await
        .unwrap();
        assert_eq!(head_resp.status().as_u16(), 200);
        let head_reqs = seen.lock().unwrap().clone();
        assert_eq!(head_reqs.len(), 2);
        assert!(head_reqs[0].starts_with("HEAD /redir-ok "));
        assert!(head_reqs[1].starts_with("HEAD /final "));
        assert!(!head_reqs[1].to_ascii_lowercase().contains("range:"));

        seen.lock().unwrap().clear();
        let get_resp = open_url_inner(
            &client,
            reqwest::Method::GET,
            url_for("/redir-ok"),
            Some("bytes=0-3"),
            PROXY_TIMEOUT,
            |_| true,
            tokio::time::Instant::now,
        )
        .await
        .unwrap();
        assert_eq!(
            droppedneedle_kernel::http_client::read_capped(get_resp, 1024)
                .await
                .ok()
                .as_deref(),
            Some(b"DATA".as_slice())
        );
        let get_reqs = seen.lock().unwrap().clone();
        assert!(
            get_reqs[1]
                .to_ascii_lowercase()
                .contains("range: bytes=0-3")
        );

        // Transport error redacts query tokens from pre-signed URLs.
        let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        let closed_client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .dns_resolver(Arc::new(FixedAddr(closed_addr)))
            .build()
            .unwrap();
        let signed = reqwest::Url::parse(&format!(
            "http://cdn.example.test:{}/track.flac?sig=TOPSECRET_QUERY_TOKEN",
            closed_addr.port()
        ))
        .unwrap();
        let err = open_url_inner(
            &closed_client,
            reqwest::Method::GET,
            signed,
            None,
            PROXY_TIMEOUT,
            |_| true,
            tokio::time::Instant::now,
        )
        .await
        .unwrap_err();
        let OpenUrlError::Transport(msg) = err else {
            panic!("expected transport error, got {err:?}");
        };
        assert!(
            !msg.contains("TOPSECRET_QUERY_TOKEN"),
            "query token leaked into transport error: {msg}"
        );

        server.abort();
    }

    #[tokio::test]
    async fn open_url_shared_deadline_bounds_total_time_across_redirect_hops() {
        use std::net::SocketAddr;
        use std::sync::Arc;

        struct FixedAddr(SocketAddr);
        impl reqwest::dns::Resolve for FixedAddr {
            fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
                let addr = self.0;
                Box::pin(async move { Ok(Box::new(std::iter::once(addr)) as reqwest::dns::Addrs) })
            }
        }

        let base = tokio::time::Instant::now();
        let virtual_elapsed = Arc::new(std::sync::Mutex::new(Duration::ZERO));
        let virtual_elapsed_srv = Arc::clone(&virtual_elapsed);
        let hold_hang = Arc::new(tokio::sync::Notify::new());
        let hold_hang_srv = Arc::clone(&hold_hang);
        let (hang_reached_tx, hang_reached_rx) = tokio::sync::oneshot::channel::<()>();
        let hang_reached_tx = Arc::new(std::sync::Mutex::new(Some(hang_reached_tx)));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_bg = Arc::clone(&seen);
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let seen_bg = Arc::clone(&seen_bg);
                let elapsed = Arc::clone(&virtual_elapsed_srv);
                let hold = Arc::clone(&hold_hang_srv);
                let hang_reached_tx = Arc::clone(&hang_reached_tx);
                tokio::spawn(async move {
                    let req = read_http_request_head(&mut sock).await;
                    let first_line = req.lines().next().unwrap_or_default().to_owned();
                    seen_bg.lock().unwrap().push(first_line.clone());
                    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                    match path {
                        "/slow-0" => {
                            // Hop 0 consumes 6s of the 10s shared budget and redirects to /slow-1.
                            *elapsed.lock().unwrap() += Duration::from_secs(6);
                            write_http_response(
                                &mut sock,
                                "HTTP/1.1 302 Found\r\nLocation: /slow-1\r\nContent-Length: 0\r\n\r\n",
                            )
                            .await;
                        }
                        "/slow-1" => {
                            // Hop 1 consumes another 6s (12s total > 10s budget) and redirects to /slow-2.
                            *elapsed.lock().unwrap() += Duration::from_secs(6);
                            write_http_response(
                                &mut sock,
                                "HTTP/1.1 302 Found\r\nLocation: /slow-2\r\nContent-Length: 0\r\n\r\n",
                            )
                            .await;
                        }
                        "/slow-2" => {
                            write_http_response(
                                &mut sock,
                                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
                            )
                            .await;
                        }
                        "/redir-hang" => {
                            write_http_response(
                                &mut sock,
                                "HTTP/1.1 302 Found\r\nLocation: /hang\r\nContent-Length: 0\r\n\r\n",
                            )
                            .await;
                        }
                        "/hang" => {
                            // Signal arrival and hold open without replying until cancelled.
                            if let Some(tx) = hang_reached_tx.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            hold.notified().await;
                        }
                        _ => {
                            write_http_response(
                                &mut sock,
                                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
                            )
                            .await;
                        }
                    }
                });
            }
        });

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .dns_resolver(Arc::new(FixedAddr(addr)))
            .build()
            .unwrap();
        let url_for = |path: &str| {
            reqwest::Url::parse(&format!("http://cdn.example.test:{}{path}", addr.port())).unwrap()
        };

        // 1) Shared budget: hop 0 (6s) succeeds, hop 1 (6s) succeeds on the wire,
        // and hop 2 is refused immediately because 12s >= 10s shared budget (0 ms wall wait).
        let clock = {
            let elapsed = Arc::clone(&virtual_elapsed);
            move || base + *elapsed.lock().unwrap()
        };
        let err = open_url_inner(
            &client,
            reqwest::Method::GET,
            url_for("/slow-0"),
            None,
            Duration::from_secs(10),
            |_| true,
            clock,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, OpenUrlError::Transport(ref m) if m.contains("in time")));
        let reqs = seen.lock().unwrap().clone();
        assert_eq!(
            reqs.len(),
            2,
            "hop 0 and hop 1 must run and exhaust the shared budget before hop 2; got {reqs:?}"
        );
        assert!(reqs[0].starts_with("GET /slow-0 "));
        assert!(reqs[1].starts_with("GET /slow-1 "));

        // 2) An in-flight stalled redirect hop (synchronized via oneshot + paused
        // virtual time) is cancelled cleanly by `timeout(remaining)` with zero wall wait.
        seen.lock().unwrap().clear();
        let client_bg = client.clone();
        let hang_url = url_for("/redir-hang");
        let task = tokio::spawn(async move {
            open_url_inner(
                &client_bg,
                reqwest::Method::GET,
                hang_url,
                None,
                Duration::from_secs(10),
                |_| true,
                tokio::time::Instant::now,
            )
            .await
        });
        hang_reached_rx.await.unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(11)).await;
        let err = task.await.unwrap().unwrap_err();
        hold_hang.notify_waiters();
        server.abort();
        assert!(matches!(err, OpenUrlError::Transport(ref m) if m.contains("in time")));
        let hang_reqs = seen.lock().unwrap().clone();
        assert_eq!(hang_reqs.len(), 2, "got {hang_reqs:?}");
        assert!(hang_reqs[0].starts_with("GET /redir-hang "));
        assert!(hang_reqs[1].starts_with("GET /hang "));
    }
}
