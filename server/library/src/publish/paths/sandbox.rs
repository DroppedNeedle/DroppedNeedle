//! Sandbox roots, symlink confinement, and root resolution for the publisher.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::publish::PublishError;
use crate::publish::place::{self, PlacementMode};
use crate::scan::fs::RECYCLE_BIN_DIRECTORY_NAME;

use super::backup::{hidden_path, make_below, probe_held_dir, sync_made};

/// What a sandbox root holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootKind {
    /// A library folder: audio is read and written here.
    Library,
    /// A recycle bin: files leaving the library go here, each into a fresh
    /// entry folder. `serves` names the one library root whose `.recycle`
    /// this is; `None` is the configured bin, which serves every root.
    Bin { serves: Option<String> },
    /// A library folder whose policy keeps DroppedNeedle's writes out of
    /// it, though files in its included subfolders are in the catalog. A
    /// person can still remove those files and put them back: only a
    /// removal's and its put-back's own steps resolve paths here, and every
    /// other write is refused.
    RemoveOnly,
}

/// A sandbox root: a stable id, its absolute directory and what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// Stable identifier used in journals and collision evidence.
    pub id: String,
    /// Absolute directory the root owns.
    pub dir: PathBuf,
    /// Library folder or recycle bin.
    pub kind: RootKind,
}

impl Root {
    /// A library root.
    pub fn library(id: impl Into<String>, dir: impl Into<PathBuf>) -> Self {
        Self {
            id: id.into(),
            dir: dir.into(),
            kind: RootKind::Library,
        }
    }

    /// A library folder only removals and their put-backs may touch.
    pub fn remove_only(id: impl Into<String>, dir: impl Into<PathBuf>) -> Self {
        Self {
            id: id.into(),
            dir: dir.into(),
            kind: RootKind::RemoveOnly,
        }
    }

    /// The configured recycle bin, serving every library root. `dir` is
    /// the bin's resolved folder.
    pub fn bin(id: impl Into<String>, dir: impl Into<PathBuf>) -> Self {
        Self {
            id: id.into(),
            dir: dir.into(),
            kind: RootKind::Bin { serves: None },
        }
    }

    /// The `.recycle` folder at the top of library root `root_id`.
    pub fn recycle_of(root_id: &str, root_dir: &Path) -> Self {
        Self {
            id: format!("{RECYCLE_BIN_DIRECTORY_NAME}:{root_id}"),
            dir: root_dir.join(RECYCLE_BIN_DIRECTORY_NAME),
            kind: RootKind::Bin {
                serves: Some(root_id.to_owned()),
            },
        }
    }

    fn is_bin(&self) -> bool {
        matches!(self.kind, RootKind::Bin { .. })
    }
}

/// The writable world for one publisher run: the library roots and the
/// recycle bins. The journal, snapshots, and baselines live in the
/// application database; the only things written under a root are the
/// files themselves and the hidden staging and backup temps beside them,
/// and under a bin only the entries files leave the library into.
///
/// Each root and bin also carries how files can be placed under it
/// ([`PlacementMode`]), found by a probe the first time something is
/// placed there. It is held in memory only and shared by every clone, so
/// a rebuilt sandbox starts every root at `Unknown` again.
#[derive(Debug, Clone)]
pub struct Sandbox {
    roots: Vec<Root>,
    /// Library folders only removals and their put-backs may touch.
    remove_only: Vec<Root>,
    /// `Err` with the cause while the bins are unknown (a setting they
    /// come from cannot be read): nothing then moves into a bin, and no
    /// other bin stands in.
    bins: Result<Vec<Root>, crate::publish::bin::BinsUnknown>,
    /// Keyed by (is a bin, id), so a bin id never shadows a root id.
    modes: Arc<Mutex<BTreeMap<(bool, String), PlacementMode>>>,
}

impl Sandbox {
    /// Build a sandbox over library roots, remove-only roots and bins,
    /// rejecting roots that are not absolute. It needs at least one library
    /// or remove-only root.
    pub fn new(roots: Vec<Root>) -> Result<Self, PublishError> {
        for root in &roots {
            if !root.dir.is_absolute() {
                return Err(PublishError::UnsafePath(
                    format!("root {} is not absolute", root.id).into(),
                ));
            }
        }
        let (bins, roots): (Vec<Root>, Vec<Root>) = roots.into_iter().partition(Root::is_bin);
        let (remove_only, roots): (Vec<Root>, Vec<Root>) = roots
            .into_iter()
            .partition(|root| root.kind == RootKind::RemoveOnly);
        if roots.is_empty() && remove_only.is_empty() {
            return Err(PublishError::UnsafePath(
                "sandbox needs at least one root".into(),
            ));
        }
        Ok(Self {
            roots,
            remove_only,
            bins: Ok(bins),
            modes: Arc::default(),
        })
    }

    /// The same sandbox while its bins are unknown because `cause`: no
    /// entry is checked or written until a session that knows them opens.
    #[must_use]
    pub fn with_bins_unknown(mut self, cause: crate::publish::bin::BinsUnknown) -> Self {
        self.bins = Err(cause);
        self
    }

    /// How files are placed under a library root. `Unknown` until a bundle
    /// has targeted it.
    pub fn placement_mode(&self, root_id: &str) -> PlacementMode {
        self.mode(false, root_id)
    }

    /// How files go into a bin. `Unknown` until a file has gone into it
    /// this session.
    pub fn bin_placement_mode(&self, bin_id: &str) -> PlacementMode {
        self.mode(true, bin_id)
    }

    fn mode(&self, bin: bool, id: &str) -> PlacementMode {
        self.modes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(bin, id.to_owned()))
            .copied()
            .unwrap_or(PlacementMode::Unknown)
    }

    /// Probe a root whose placement mode is still `Unknown`, because a
    /// bundle is about to place files under it. Apart from an
    /// administrator's check, this is the only time the probe writes to a
    /// library. A root that answers `Unknown` again is probed again for
    /// the next bundle.
    pub fn probe_placement(&self, root_id: &str) -> Result<PlacementMode, PublishError> {
        let known = self.placement_mode(root_id);
        if known != PlacementMode::Unknown {
            return Ok(known);
        }
        let dir = self.root_dir(root_id)?;
        let mode = place::probe(dir);
        warn_check_root(dir, mode);
        self.store_placement_mode(false, root_id, mode);
        Ok(mode)
    }

    /// Probe a bin whose placement mode is still `Unknown`, because a file
    /// is about to go into it. A library folder's plain `.recycle` is made
    /// first when it is missing; any other bin's folder must already be
    /// there, since the app never makes a configured bin (a share that is
    /// not mounted would fill the local disk instead). On a disk with
    /// neither safe step files go in by check-then-rename, which is safe
    /// here: every entry is a fresh, uniquely named folder.
    pub fn probe_bin_placement(&self, bin: &Root) -> PlacementMode {
        let known = self.bin_placement_mode(&bin.id);
        if known != PlacementMode::Unknown {
            return known;
        }
        if let Err(error) = self.ensure_bin_dir(bin) {
            tracing::warn!(bin = bin.id, %error, "recycle bin folder refused");
            return PlacementMode::Unknown;
        }
        match make_below(self.bin_base(bin), &bin.dir) {
            Ok(made) => {
                if let Err(error) = sync_made(&made) {
                    tracing::warn!(bin = bin.id, %error, "recycle bin folder sync failed");
                }
            }
            Err(error) => {
                tracing::warn!(bin = bin.id, %error, "recycle bin folder can't be used");
                return PlacementMode::Unknown;
            }
        }
        let mode = match probe_held_dir(&bin.dir) {
            Ok(mode) => mode,
            Err(error) => {
                tracing::warn!(bin = bin.id, %error, "recycle bin folder refused");
                return PlacementMode::Unknown;
            }
        };
        if mode == PlacementMode::Check {
            tracing::info!(
                bin = bin.id,
                "the recycle bin's disk has neither a no-replace rename nor hard links; \
                 files go in by check-then-rename, each into a new entry folder"
            );
        }
        self.store_placement_mode(true, &bin.id, mode);
        mode
    }

    /// Probe a root again whatever is known about it, because an
    /// administrator asked, and return the probe's answer. A probe that
    /// could not tell (`Unknown`) leaves what was known in place: a full
    /// disk must not clear a standing `Check`.
    pub fn recheck_placement(&self, root_id: &str) -> Result<PlacementMode, PublishError> {
        let dir = self.root_dir(root_id)?;
        let mode = place::probe(dir);
        warn_check_root(dir, mode);
        if mode != PlacementMode::Unknown {
            self.store_placement_mode(false, root_id, mode);
        }
        Ok(mode)
    }

    pub(crate) fn store_placement_mode(&self, bin: bool, id: &str, mode: PlacementMode) {
        self.modes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((bin, id.to_owned()), mode);
    }

    /// Look up a library root directory by stable id.
    pub fn root_dir(&self, id: &str) -> Result<&Path, PublishError> {
        self.roots
            .iter()
            .find(|root| root.id == id)
            .map(|root| root.dir.as_path())
            .ok_or_else(|| PublishError::UnsafePath(format!("unknown root {id}").into()))
    }

    /// Resolve a root-relative path to an absolute path, rejecting
    /// traversal, absolute inputs, NUL bytes, and anything inside a
    /// recycle bin. The result is guaranteed to stay under the library
    /// root directory.
    pub fn resolve(&self, root_id: &str, relative: &str) -> Result<PathBuf, PublishError> {
        let root_dir = self.root_dir(root_id)?.to_path_buf();
        self.resolve_under(&root_dir, relative)
    }

    fn resolve_under(&self, root_dir: &Path, relative: &str) -> Result<PathBuf, PublishError> {
        if relative.is_empty() {
            return Err(PublishError::UnsafePath("empty relative path".into()));
        }
        if relative.contains('\0') {
            return Err(PublishError::UnsafePath("NUL byte in path".into()));
        }
        let mut clean = PathBuf::new();
        for component in Path::new(relative).components() {
            match component {
                Component::Normal(part) => clean.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(PublishError::UnsafePath(
                        format!("path escapes root: {relative}").into(),
                    ));
                }
            }
        }
        if clean.as_os_str().is_empty() {
            return Err(PublishError::UnsafePath(
                "empty path after normalization".into(),
            ));
        }
        let path = root_dir.join(clean);
        if self.in_a_bin(&path) {
            return Err(PublishError::UnsafePath(
                format!("path is inside the recycle bin: {relative}").into(),
            ));
        }
        Ok(path)
    }

    /// True when `path` is inside a recycle bin: a library root's
    /// `.recycle` folder, or one of the session's bins.
    pub(crate) fn in_a_bin(&self, path: &Path) -> bool {
        self.roots
            .iter()
            .chain(&self.remove_only)
            .any(|root| path.starts_with(root.dir.join(RECYCLE_BIN_DIRECTORY_NAME)))
            || self
                .bins
                .iter()
                .flatten()
                .any(|bin| path.starts_with(&bin.dir))
    }

    /// Resolve and additionally prove that the library folder is there and
    /// that no existing component below it (the final one included) is a
    /// symlink. Missing trailing components are fine. The folder itself,
    /// and the path above it, are the admin's and may go through links.
    pub fn resolve_no_symlink(
        &self,
        root_id: &str,
        relative: &str,
    ) -> Result<PathBuf, PublishError> {
        let path = self.resolve(root_id, relative)?;
        ensure_no_symlink_below(self.root_dir(root_id)?, &path)?;
        Ok(path)
    }

    /// The folder of a root a removal may take files from and its put-back
    /// return them to: a library root or a remove-only one. Only a
    /// removal's and a put-back's own steps call this.
    pub fn removal_root_dir(&self, id: &str) -> Result<&Path, PublishError> {
        self.roots
            .iter()
            .chain(&self.remove_only)
            .find(|root| root.id == id)
            .map(|root| root.dir.as_path())
            .ok_or_else(|| PublishError::UnsafePath(format!("unknown root {id}").into()))
    }

    /// [`Self::resolve_no_symlink`] for a file a removal takes away or its
    /// put-back returns, which may also sit under a remove-only root. Only
    /// a removal's and a put-back's own steps call this; every other write
    /// resolves through the library roots.
    pub fn resolve_removal(&self, root_id: &str, relative: &str) -> Result<PathBuf, PublishError> {
        let root_dir = self.removal_root_dir(root_id)?.to_path_buf();
        let path = self.resolve_under(&root_dir, relative)?;
        ensure_no_symlink_below(&root_dir, &path)?;
        Ok(path)
    }

    /// [`Self::ensure_under_roots`] for a removal's or a put-back's own
    /// paths, which may also sit under a remove-only root.
    pub fn ensure_under_removal_roots(&self, path: &Path) -> Result<(), PublishError> {
        if self.in_a_bin(path) {
            return Err(PublishError::UnsafePath(
                "path is inside the recycle bin".to_owned().into(),
            ));
        }
        if self
            .roots
            .iter()
            .chain(&self.remove_only)
            .any(|root| path.starts_with(&root.dir))
        {
            return Ok(());
        }
        Err(PublishError::UnsafePath(
            "path escapes all sandbox roots".to_owned().into(),
        ))
    }

    /// [`Self::probe_placement`] for a root a removal sets a file aside
    /// under or a put-back places one under, which may be a remove-only
    /// root.
    pub fn probe_removal_placement(&self, root_id: &str) -> Result<PlacementMode, PublishError> {
        let known = self.placement_mode(root_id);
        if known != PlacementMode::Unknown {
            return Ok(known);
        }
        let dir = self.removal_root_dir(root_id)?;
        let mode = place::probe(dir);
        warn_check_root(dir, mode);
        self.store_placement_mode(false, root_id, mode);
        Ok(mode)
    }

    /// Why the session's bins are unknown, while they are.
    pub fn bins_unknown(&self) -> Option<crate::publish::bin::BinsUnknown> {
        self.bins.as_ref().err().copied()
    }

    /// The session's bins, or a refusal while they are unknown.
    pub fn bins(&self) -> Result<&[Root], PublishError> {
        self.bins.as_deref().map_err(|cause| {
            PublishError::Cleanup(format!("no recycle bin is known while {cause}").into())
        })
    }

    /// The bin a file from library root `root_id` goes to now: the
    /// configured bin, else the root's own `.recycle`. A root whose
    /// `.recycle` failed its checks has none, and its files wait.
    pub fn bin_for(&self, root_id: &str) -> Result<&Root, PublishError> {
        crate::publish::bin::serving(self.bins()?, root_id).ok_or_else(|| {
            PublishError::Cleanup(
                format!("library root {root_id} has no usable recycle bin").into(),
            )
        })
    }

    /// Refuse a bin whose own folder is now a symlink. A root's plain
    /// `.recycle` (a library or remove-only root's) is checked itself, as
    /// its root may be reached through a link; a resolved folder (the
    /// configured bin, or the target of a `.recycle` link) is checked all
    /// the way down, since it held no link when the session opened.
    pub(crate) fn ensure_bin_dir(&self, bin: &Root) -> Result<(), PublishError> {
        if !self.plain_recycle(bin) {
            return ensure_no_symlink(&bin.dir);
        }
        match std::fs::symlink_metadata(&bin.dir) {
            Ok(meta) if meta.file_type().is_symlink() => Err(PublishError::UnsafePath(
                "the recycle bin folder is a symlink".into(),
            )),
            Ok(_) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(PublishError::Io(error.to_string().into())),
        }
    }

    /// Whether `bin` is a library or remove-only root's own `.recycle`,
    /// not the configured bin or the target of a `.recycle` link.
    fn plain_recycle(&self, bin: &Root) -> bool {
        match &bin.kind {
            RootKind::Bin { serves: Some(root) } => self
                .removal_root_dir(root)
                .is_ok_and(|dir| dir.join(RECYCLE_BIN_DIRECTORY_NAME) == bin.dir),
            _ => false,
        }
    }

    /// The folder that must already be there for a file to go into `bin`:
    /// the library folder for its plain `.recycle`, which the app makes,
    /// and the bin's own folder for any other bin, which it never makes.
    pub fn bin_base<'b>(&self, bin: &'b Root) -> &'b Path {
        match bin.dir.parent() {
            Some(parent) if self.plain_recycle(bin) => parent,
            _ => &bin.dir,
        }
    }

    /// The bin `path` names an entry of, by name only: nothing on disk is
    /// checked.
    pub fn bin_holding(&self, path: &Path) -> Option<&Root> {
        self.bins
            .iter()
            .flatten()
            .find(|bin| path != bin.dir && path.starts_with(&bin.dir))
    }

    /// Prove that an absolute bin entry path sits under one of the
    /// session's bins, with no `.` or `..` part, a bin folder that has not
    /// turned into a symlink, and no symlink below it. Returns the bin.
    /// Checked before an entry is planned and again before a file moves
    /// into it.
    pub fn ensure_under_bin(&self, path: &Path) -> Result<&Root, PublishError> {
        self.bins()?;
        if !path.is_absolute()
            || path
                .components()
                .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        {
            return Err(PublishError::UnsafePath(
                "recycle bin entry is not a plain absolute path".into(),
            ));
        }
        let bin = self.bin_holding(path).ok_or_else(|| {
            PublishError::UnsafePath("recycle bin entry is outside every recycle bin".into())
        })?;
        self.ensure_bin_dir(bin)?;
        let below = path
            .strip_prefix(&bin.dir)
            .map_err(|_| PublishError::UnsafePath("recycle bin entry escapes its bin".into()))?;
        let mut cursor = bin.dir.clone();
        for component in below.components() {
            cursor.push(component.as_os_str());
            match std::fs::symlink_metadata(&cursor) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(PublishError::UnsafePath(
                        format!(
                            "refusing to follow symlink in the recycle bin: {}",
                            message_name(&cursor)
                        )
                        .into(),
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(PublishError::Io(error.to_string().into())),
            }
        }
        Ok(bin)
    }

    /// Hidden staging temp for a destination. It lives in the
    /// destination directory, so the publish rename never crosses
    /// filesystems, and carries the reserved prefix so scan
    /// discovery prunes it.
    pub fn temp_path_for(&self, dest: &Path, journal_id: &str) -> Result<PathBuf, PublishError> {
        hidden_path(dest, journal_id, "tmp")
    }

    /// [`Self::temp_path_for`] for a temp the tag writer saves in: it ends
    /// in the container's own extension, which names the format.
    pub fn audio_temp_path_for(
        &self,
        dest: &Path,
        journal_id: &str,
        extension: &str,
    ) -> Result<PathBuf, PublishError> {
        hidden_path(dest, journal_id, &format!("tmp.{extension}"))
    }

    /// Hidden same-directory backup for a same-path write. The original
    /// is retained here across the publish/catalog window and restored
    /// from it on compensation.
    pub fn backup_path_for(&self, dest: &Path, journal_id: &str) -> Result<PathBuf, PublishError> {
        hidden_path(dest, journal_id, "bak")
    }

    /// Hidden same-directory backup beside `source` when another sibling in
    /// the same bundle targets `source` (swaps and shift chains).
    pub fn swap_backup_path_for(
        &self,
        source: &Path,
        journal_id: &str,
    ) -> Result<PathBuf, PublishError> {
        hidden_path(source, journal_id, "swap-bak")
    }

    /// Hidden sibling directory name for a two-hop case-only directory rename.
    pub fn dir_case_temp_path_for(
        &self,
        dir: &Path,
        journal_id: &str,
    ) -> Result<PathBuf, PublishError> {
        hidden_path(dir, journal_id, "dircase")
    }

    /// Prove that an absolute path is under one of the library roots and
    /// not inside a recycle bin. Used as a final guard before any write
    /// lands.
    pub fn ensure_under_roots(&self, path: &Path) -> Result<(), PublishError> {
        if self.in_a_bin(path) {
            return Err(PublishError::UnsafePath(
                "path is inside the recycle bin".to_owned().into(),
            ));
        }
        for root in &self.roots {
            if path.starts_with(&root.dir) {
                return Ok(());
            }
        }
        // 4xx-safe: the absolute server path never leaves the server.
        Err(PublishError::UnsafePath(
            "path escapes all sandbox roots".to_owned().into(),
        ))
    }
}

/// A library root with the real folder its configured path resolves to
/// now (`None` while it does not resolve).
#[derive(Debug, Clone)]
pub struct ResolvedRoot {
    pub id: String,
    pub configured: PathBuf,
    pub real: Option<PathBuf>,
}

impl ResolvedRoot {
    /// Resolve root `id` at `configured`. Blocking: it reads the disk.
    pub fn of(id: &str, configured: &Path) -> Self {
        Self {
            id: id.to_owned(),
            configured: configured.to_path_buf(),
            real: std::fs::canonicalize(configured).ok(),
        }
    }

    /// The real folder, or the configured path while it does not resolve.
    pub fn folder(&self) -> &Path {
        self.real.as_deref().unwrap_or(&self.configured)
    }
}

/// Every saved root of `registry` with the real folder it resolves to now.
/// Blocking: it reads the disk.
pub(crate) fn resolve_roots(registry: &crate::scan::roots::RootRegistry) -> Vec<ResolvedRoot> {
    resolve_roots_skipping(registry, &|_| false)
}

/// Every saved root of `registry` with the real folder it resolves to now,
/// skipping `std::fs::canonicalize` for any root path where `skip(path)` is
/// true (returning `real: None` without touching a wedged mount).
pub(crate) fn resolve_roots_skipping(
    registry: &crate::scan::roots::RootRegistry,
    skip: &dyn Fn(&Path) -> bool,
) -> Vec<ResolvedRoot> {
    resolve_library_roots(registry.roots(), skip)
}

/// Resolve each configured root in `roots`, skipping paths where `skip(path)`
/// returns true.
pub(crate) fn resolve_library_roots(
    roots: &[crate::scan::roots::LibraryRoot],
    skip: &dyn Fn(&Path) -> bool,
) -> Vec<ResolvedRoot> {
    roots
        .iter()
        .map(|root| {
            if skip(&root.path) {
                ResolvedRoot {
                    id: root.id.clone(),
                    configured: root.path.clone(),
                    real: None,
                }
            } else {
                ResolvedRoot::of(&root.id, &root.path)
            }
        })
        .collect()
}

/// The roots that take no managed writes: each one reached through a link
/// (its real folder is not its configured path) whose real folder is,
/// holds or sits inside another root's. Through both ids, two catalogs
/// would manage one set of files: automatic management could move them
/// to and fro, a collision between the two would be caught only by the
/// operating system's placement call, and a removal that takes the lock at
/// once guards only its own root, so a scan of the other one runs beside
/// it. A root whose path is its real folder is never left out, so nothing
/// that took file changes before linked folders did loses them.
///
/// Library folders against download and staging folders stay as the
/// settings check them, by name: the publisher writes only under a root,
/// a landed file already inside a library folder is refused on resolved
/// paths, and the download side deletes only folders it named itself.
pub fn left_out(roots: &[ResolvedRoot]) -> Vec<String> {
    roots
        .iter()
        .filter(|root| {
            root.real
                .as_ref()
                .is_some_and(|real| *real != root.configured)
        })
        .filter(|root| {
            let mine = root.folder();
            roots.iter().any(|other| {
                other.id != root.id && {
                    let theirs = other.folder();
                    mine.starts_with(theirs) || theirs.starts_with(mine)
                }
            })
        })
        .map(|root| root.id.clone())
        .collect()
}

/// Warn about a library root whose disk has neither safe placement step.
fn warn_check_root(root: &Path, mode: PlacementMode) {
    if mode == PlacementMode::Check {
        tracing::warn!(
            root = %root.display(),
            "this library's disk has neither a no-replace rename nor hard links; \
             files are placed by check-then-rename, which another program can race"
        );
    }
}

/// File name for a 4xx message. Absolute server paths never leave the
/// server; callers with a (root id, rel path) pair name that instead.
pub(super) fn message_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_owned()
}

/// Fail closed unless library folder `root` is a folder now. It is
/// followed through any link: the folder an admin set is trusted as set.
/// A folder that is gone, or a link to nothing, answers
/// [`PublishError::FolderMissing`].
pub(crate) fn ensure_library_dir(root: &Path) -> Result<(), PublishError> {
    match std::fs::metadata(root) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(PublishError::FolderMissing),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(PublishError::FolderMissing)
        }
        Err(error) => Err(PublishError::Io(error.to_string().into())),
    }
}

/// The part of `path` below `root`, when it is made only of plain names.
/// `None` for a path outside `root`, or one with a `.` or `..` in it.
pub(crate) fn below_root<'p>(root: &Path, path: &'p Path) -> Option<&'p Path> {
    path.strip_prefix(root).ok().filter(|below| {
        below
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    })
}

/// Fail closed unless library folder `root` is a folder now and no
/// existing component of `path` below it is a symlink. `root` and what
/// lies above it are the admin's and are not checked for links. Missing
/// trailing components are allowed so new destinations can be validated
/// before they exist. A reader opens through
/// `droppedneedle_kernel::beneath` instead, which refuses a link at the
/// open itself.
pub fn ensure_no_symlink_below(root: &Path, path: &Path) -> Result<(), PublishError> {
    ensure_library_dir(root)?;
    no_symlink_below(root, path)
}

/// The walk of [`ensure_no_symlink_below`] alone, for a caller that has
/// just checked the folder. A path not [`below_root`] refuses.
pub(crate) fn no_symlink_below(root: &Path, path: &Path) -> Result<(), PublishError> {
    let below = below_root(root, path)
        .ok_or_else(|| PublishError::UnsafePath("path is not inside its library folder".into()))?;
    let mut cursor = root.to_path_buf();
    for component in below.components() {
        cursor.push(component.as_os_str());
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(PublishError::UnsafePath(
                    format!("refusing to follow symlink: {}", message_name(&cursor)).into(),
                ));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(PublishError::Io(err.to_string().into())),
        }
    }
    Ok(())
}

/// Fail closed when any existing component of `path` is a symlink. Only
/// for a resolved bin folder, which held no link when the session opened.
fn ensure_no_symlink(path: &Path) -> Result<(), PublishError> {
    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(PublishError::UnsafePath(
                        format!("refusing to follow symlink: {}", message_name(&cursor)).into(),
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(PublishError::Io(err.to_string().into())),
        }
    }
    Ok(())
}
