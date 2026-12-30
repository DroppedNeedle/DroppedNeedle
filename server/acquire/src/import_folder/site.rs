//! Where the import folder is, and whether it may be used now.
//!
//! The setting is only an absolute path. Each use resolves it to its real
//! path and checks it there, the way the recycle bin is checked on use: a
//! library or download folder can be added inside it at any time. A
//! folder that is missing, not writable (removing what went in is part of
//! the job), or is, holds or sits inside a library folder, the recycle bin,
//! a download folder or one of the app's own folders, is not used, and
//! nothing in it is read or removed. Blocking: callers run it off the
//! async runtime.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
use droppedneedle_kernel::runtime_config::sections::{ImportFolder, LibraryManagement};
use droppedneedle_library::publish::bin::DownloadTrees;
use serde::Serialize;
use utoipa::ToSchema;

use crate::folder_overlap::folder_clear;
use crate::landing::ports::LandingLibrary;

/// Which kind of folder the import folder overlaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImportFolderOverlap {
    /// A library folder.
    Library,
    /// The recycle bin.
    RecycleBin,
    /// A download client's folder, or the download staging folder.
    Downloads,
    /// One of the app's own folders (data, cache, config).
    App,
}

impl ImportFolderOverlap {
    /// Plain description completing "That folder is, holds or sits inside a ...".
    pub fn label(self) -> &'static str {
        match self {
            Self::Library => "library folder",
            Self::RecycleBin => "recycle bin",
            Self::Downloads => "download folder",
            Self::App => "folder DroppedNeedle keeps its data in",
        }
    }
}

/// Why the import folder is not used now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    /// No folder is set.
    Off,
    /// A setting it is checked against does not read.
    SettingsUnreadable,
    /// The folder is not there, is not a folder, or does not resolve.
    Unreachable,
    /// The server cannot write in it.
    ReadOnly,
    /// It is, holds or sits inside another folder: which kind, and that
    /// folder's real path.
    Overlaps(ImportFolderOverlap, PathBuf),
}

/// The import folder's setting and every folder it must stay clear of.
pub struct ImportSite {
    section: Live<ImportFolder>,
    library: Arc<dyn LandingLibrary>,
    downloads: DownloadTrees,
    management: Live<LibraryManagement>,
    app: Vec<PathBuf>,
}

impl ImportSite {
    /// The site over the setting, the library folders `library` lists, the
    /// download folders `downloads` answers, the recycle bin in
    /// `management`, and the app's own folders `app`.
    pub fn new(
        section: Live<ImportFolder>,
        library: Arc<dyn LandingLibrary>,
        downloads: DownloadTrees,
        management: Live<LibraryManagement>,
        app: Vec<PathBuf>,
    ) -> Self {
        Self {
            section,
            library,
            downloads,
            management,
            app,
        }
    }

    /// The import folder's real path, when it may be used now.
    pub fn check(&self) -> Result<PathBuf, Unusable> {
        let section = self.section.read().ok_or(Unusable::SettingsUnreadable)?;
        let configured = section.path.trim();
        if configured.is_empty() {
            return Err(Unusable::Off);
        }
        let real = usable_dir(Path::new(configured))?;
        self.neighbours()?.clear(&real)?;
        Ok(real)
    }

    /// The folder the setting names, trimmed. `None` while it is not set
    /// or does not read.
    pub fn configured(&self) -> Option<PathBuf> {
        let section = self.section.read()?;
        Some(section.path.trim())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    }

    /// Every folder the import folder must stay clear of, read now.
    pub fn neighbours(&self) -> Result<Neighbours, Unusable> {
        let management = self.management.read().ok_or(Unusable::SettingsUnreadable)?;
        let downloads = (self.downloads)().ok_or(Unusable::SettingsUnreadable)?;
        let recycle_bin: Vec<PathBuf> = Some(management.recycle_bin_path.trim())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .into_iter()
            .collect();
        Ok(Neighbours {
            library: self.library.library_dirs(),
            recycle_bin,
            downloads,
            app: self.app.clone(),
        })
    }

    /// The import folder's real path for files a job read from `job_dir`:
    /// only while that is still the import folder and it may be used.
    pub fn folder_of(&self, job_dir: &str) -> Result<PathBuf, Unusable> {
        let real = self.check()?;
        if real.as_os_str() == job_dir {
            Ok(real)
        } else {
            Err(Unusable::Off)
        }
    }
}

/// The folders the import folder stays clear of, by kind.
#[derive(Debug, Clone, Default)]
pub struct Neighbours {
    /// The library folders.
    pub library: Vec<PathBuf>,
    /// The recycle bin, when one is set.
    pub recycle_bin: Vec<PathBuf>,
    /// The download folders and the download staging folder.
    pub downloads: Vec<PathBuf>,
    /// The app's own folders.
    pub app: Vec<PathBuf>,
}

impl Neighbours {
    /// Whether `real`, a folder's real path, is clear of every one of them.
    pub fn clear(&self, real: &Path) -> Result<(), Unusable> {
        let others = [
            (ImportFolderOverlap::Library, self.library.clone()),
            (ImportFolderOverlap::RecycleBin, self.recycle_bin.clone()),
            (ImportFolderOverlap::Downloads, self.downloads.clone()),
            (ImportFolderOverlap::App, self.app.clone()),
        ];
        folder_clear(real, others).map_err(|(kind, other)| Unusable::Overlaps(kind, other))
    }

    /// What [`ImportSite::check`] would answer for `candidate` as the
    /// import folder, with the folders in `proposed_library` counted as
    /// library folders beside these. Blocking.
    pub fn import_candidate(
        &self,
        candidate: &Path,
        proposed_library: &[PathBuf],
    ) -> Result<PathBuf, Unusable> {
        let real = usable_dir(candidate)?;
        let mut with_proposed = self.clone();
        with_proposed
            .library
            .extend(proposed_library.iter().cloned());
        with_proposed.clear(&real)?;
        Ok(real)
    }
}

/// The real path of `path`, when it is a folder the server can write in.
fn usable_dir(path: &Path) -> Result<PathBuf, Unusable> {
    let real = std::fs::canonicalize(path).map_err(|_| Unusable::Unreachable)?;
    if !real.is_dir() {
        return Err(Unusable::Unreachable);
    }
    if !crate::library_ready::writable(&real) {
        return Err(Unusable::ReadOnly);
    }
    Ok(real)
}

/// Save-time overlap check for the import folder setting, shared with the
/// settings HTTP handler without requiring an active `LandingLibrary`.
#[derive(Clone)]
pub struct ImportFolderCheck {
    library: Live<TypedLibrary>,
    management: Live<LibraryManagement>,
    downloads: DownloadTrees,
    app: Vec<PathBuf>,
}

impl ImportFolderCheck {
    pub fn new(
        library: Live<TypedLibrary>,
        management: Live<LibraryManagement>,
        downloads: DownloadTrees,
        app: Vec<PathBuf>,
    ) -> Self {
        Self {
            library,
            management,
            downloads,
            app,
        }
    }

    /// Check whether a candidate import folder path overlaps a library
    /// folder, recycle bin, download folder, or app data folder, resolving
    /// through existing ancestor symlinks even when trailing folders do not
    /// exist yet. Blocking.
    pub fn check_save(&self, configured: &str) -> Result<(), Unusable> {
        let real = crate::landing::resolve_existing(Path::new(configured));
        let library = self
            .library
            .read()
            .ok_or(Unusable::SettingsUnreadable)?
            .library_roots
            .iter()
            .map(|root| PathBuf::from(&root.path))
            .collect();
        let management = self.management.read().ok_or(Unusable::SettingsUnreadable)?;
        let downloads = (self.downloads)().ok_or(Unusable::SettingsUnreadable)?;
        let recycle_bin: Vec<PathBuf> = Some(management.recycle_bin_path.trim())
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .into_iter()
            .collect();
        let neighbours = Neighbours {
            library,
            recycle_bin,
            downloads,
            app: self.app.clone(),
        };
        neighbours.clear(&real)
    }
}
