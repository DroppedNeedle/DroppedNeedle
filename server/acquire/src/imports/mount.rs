//! The slskd downloads mount probe: is the folder DroppedNeedle reads
//! slskd's finished downloads from usable, can imports move files out of
//! it in one step, and can slskd's finished downloads actually be found
//! there.
//!
//! The filesystem checks block, so callers run them off the async workers.

use std::path::{Path, PathBuf};

use crate::slskd::MountDiagnosis;

/// Why the mount is or is not usable, and whether moves stay on one
/// filesystem.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MountReason {
    /// Usable; a move into a library root is a rename (or no root exists
    /// yet to compare against).
    Ok,
    /// `SLSKD_DOWNLOADS_PATH` is empty.
    NotSet,
    /// The folder does not exist inside the container.
    Missing,
    /// The folder exists but DroppedNeedle cannot write to it.
    NotWritable,
    /// Usable, but every library root sits on another mount: imports copy
    /// and then delete instead of renaming.
    DifferentMount,
    /// Usable, but every library root sits on another filesystem.
    DifferentFilesystem,
    /// Usable, but the filesystem could not be compared.
    StatError,
}

/// The verdict on the downloads folder itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountCheck {
    /// The folder exists and is writable.
    pub ok: bool,
    /// Imports can rename into at least one library root.
    pub move_supported: bool,
    pub reason: MountReason,
    pub path: String,
}

/// Everything the slskd status shows about the downloads mount.
#[derive(Debug, Clone, PartialEq)]
pub struct SlskdMountReport {
    pub mount: MountCheck,
    /// One plain sentence about a mount that looks fine but cannot see
    /// slskd's finished downloads, with what to change.
    pub advisory: Option<String>,
    /// slskd's own downloads folder, in slskd's container.
    pub client_downloads_dir: Option<String>,
    /// The folder DroppedNeedle actually reads: the mount plus the
    /// downloads subfolder from settings.
    pub effective_path: String,
}

/// Check the downloads folder against the library roots. Blocking.
pub fn check_downloads_mount(path: &Path, library_roots: &[PathBuf]) -> MountCheck {
    let shown = path.display().to_string();
    let verdict = |ok, move_supported, reason| MountCheck {
        ok,
        move_supported,
        reason,
        path: shown.clone(),
    };
    if path.as_os_str().is_empty() {
        return verdict(false, false, MountReason::NotSet);
    }
    if !path.exists() {
        return verdict(false, false, MountReason::Missing);
    }
    if !crate::library_ready::writable(path) {
        return verdict(false, false, MountReason::NotWritable);
    }
    let roots: Vec<&PathBuf> = library_roots.iter().filter(|root| root.exists()).collect();
    if roots.is_empty() {
        return verdict(true, false, MountReason::Ok);
    }
    let mounts = read_mounts();
    let boundaries: Vec<MountReason> = roots
        .iter()
        .map(|root| move_boundary(path, root, &mounts))
        .collect();
    if boundaries.contains(&MountReason::Ok) {
        return verdict(true, true, MountReason::Ok);
    }
    // The most specific reason wins.
    let reason = [
        MountReason::DifferentMount,
        MountReason::DifferentFilesystem,
        MountReason::StatError,
    ]
    .into_iter()
    .find(|reason| boundaries.contains(reason))
    .unwrap_or(MountReason::StatError);
    verdict(true, false, reason)
}

/// One row of `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountRow {
    /// The mount id.
    pub id: i64,
    /// Where it is mounted, in this container.
    pub point: PathBuf,
    /// The filesystem type (`ext4`, `nfs4`, `tmpfs`).
    pub fs_type: String,
}

/// This process's mount table. Empty when it cannot be read. Blocking.
pub fn read_mounts() -> Vec<MountRow> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|content| parse_mountinfo(&content))
        .unwrap_or_default()
}

/// The rows of a `/proc/self/mountinfo` text.
pub fn parse_mountinfo(content: &str) -> Vec<MountRow> {
    content
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let dash = fields.iter().position(|field| *field == "-")?;
            if dash < 6 {
                return None;
            }
            Some(MountRow {
                id: fields[0].parse().ok()?,
                point: PathBuf::from(unescape_mount_path(fields[4])),
                fs_type: (*fields.get(dash + 1)?).to_owned(),
            })
        })
        .collect()
}

fn unescape_mount_path(value: &str) -> String {
    value
        .replace(r"\040", " ")
        .replace(r"\011", "\t")
        .replace(r"\012", "\n")
        .replace(r"\134", "\\")
}

/// The innermost mount holding `path`.
pub(crate) fn containing_mount(path: &Path, mounts: &[MountRow]) -> Option<i64> {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    mounts
        .iter()
        .filter(|mount| resolved.starts_with(&mount.point))
        .max_by_key(|mount| mount.point.components().count())
        .map(|mount| mount.id)
}

/// Whether a rename from `source` to `destination` stays on one mount.
/// Mount ids decide when mountinfo is readable; the device id is the
/// fallback.
fn move_boundary(source: &Path, destination: &Path, mounts: &[MountRow]) -> MountReason {
    if let (Some(from), Some(to)) = (
        containing_mount(source, mounts),
        containing_mount(destination, mounts),
    ) {
        return if from == to {
            MountReason::Ok
        } else {
            MountReason::DifferentMount
        };
    }
    use std::os::unix::fs::MetadataExt as _;
    match (std::fs::metadata(source), std::fs::metadata(destination)) {
        (Ok(a), Ok(b)) if a.dev() == b.dev() => MountReason::Ok,
        (Ok(_), Ok(_)) => MountReason::DifferentFilesystem,
        _ => MountReason::StatError,
    }
}

/// The folder DroppedNeedle reads: the mount plus the confined subfolder.
pub fn effective_path(mount: &Path, subpath: &str) -> PathBuf {
    crate::landing::DownloadsFolder::with_subpath(mount.to_path_buf(), subpath).path()
}

/// The advisory for a mount that passes the basic checks but cannot see
/// slskd's finished downloads: unreadable subfolder, empty, or full of
/// other files. None when nothing looks wrong or nothing can be told yet.
pub fn advisory(
    mount: &MountCheck,
    diagnosis: &MountDiagnosis,
    subpath: &str,
    effective: &str,
) -> Option<String> {
    if !mount.ok || !diagnosis.supported {
        return None;
    }
    let saves_to = diagnosis
        .client_downloads_dir
        .as_deref()
        .map(|dir| format!(" slskd saves to {dir}."))
        .unwrap_or_default();
    if !diagnosis.mount_readable {
        return Some(format!(
            "The downloads subfolder at {effective} doesn't exist or can't be read.{saves_to} If \
             the mount already points at slskd's folder, clear the subfolder box and save again."
        ));
    }
    if diagnosis.completed_downloads == 0 {
        return None;
    }
    if diagnosis.resolvable_downloads > 0 || diagnosis.ambiguous_downloads > 0 {
        return None;
    }
    let count = diagnosis.completed_downloads;
    if !diagnosis.mount_has_files {
        let has_subpath = !subpath.trim().is_empty();
        return Some(if has_subpath {
            format!(
                "slskd has {count} finished download(s), but nothing is visible in {effective}. \
                 That path is your mount plus the downloads subfolder below.{saves_to} If the \
                 mount already points at slskd's folder, clear the subfolder box and save again."
            )
        } else {
            format!(
                "slskd has {count} finished download(s), but the downloads folder at {} looks \
                 empty.{saves_to} Make sure it points to slskd's downloads directory and that \
                 the container can read it (check the PUID/GID).",
                mount.path
            )
        });
    }
    if diagnosis.sampled_downloads > 0 {
        return Some(format!(
            "None of slskd's {count} finished download(s) are visible under {}.{saves_to} The \
             downloads mount usually covers a parent folder (for example your whole media \
             share) instead of slskd's completed-downloads folder. Type the rest of the path in \
             the downloads subfolder below.",
            mount.path
        ));
    }
    None
}
