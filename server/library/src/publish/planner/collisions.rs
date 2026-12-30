//! Destination collision detection and Unicode/case-fold conflict checks.

use std::collections::HashSet;

use crate::publish::paths::{CollisionKey, Sandbox, collision_key};
use crate::publish::{FolderCase, PublishError};

use super::{PlanBundle, PlanItem, PlanKind, Removal, Replacement, SidecarPlan};

/// Collision evidence for one blocked destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollisionEvidence {
    /// What collided: audio, sidecar, or artwork.
    pub subject: String,
    /// Root and relative path of the occupied destination.
    pub root_id: String,
    pub rel_path: String,
    /// Whether the occupier holds identical bytes. Evidence and label
    /// only: identical occupancy is still never overwritten.
    pub identical_bytes: bool,
    /// For a folded ancestor folder clash, both conflicting relative prefixes.
    pub folder: Option<FolderCase>,
}

/// Collision gate: no occupied destination is ever overwritten, even
/// when the bytes look identical. The gate reports exact, folded,
/// and in-bundle collisions as explicit evidence.
pub struct CollisionGate;

/// Live filesystem paths freed by moving/removing files in a bundle.
pub struct FreedSet {
    pub paths: HashSet<std::path::PathBuf>,
}

impl FreedSet {
    /// True when `path` is itself in `paths` or aliases the same inode on a
    /// case-insensitive filesystem, without masking a distinct file that only
    /// shares a case-folded name on a case-sensitive filesystem.
    fn contains_path(&self, path: &std::path::Path) -> bool {
        self.paths.contains(path)
            || self
                .paths
                .iter()
                .any(|freed| crate::publish::paths::same_file(freed, path))
    }
}

impl CollisionGate {
    /// Collect all live paths freed by removals, moving audio items, moving
    /// sidecars, and generated-file deletions across `items` and an optional
    /// `removal`.
    pub fn collect_freed(
        sandbox: &Sandbox,
        items: &[PlanItem],
        removal: Option<&Removal>,
    ) -> FreedSet {
        let mut paths = HashSet::new();
        if let Some(removal) = removal {
            for item in removal.items.iter().filter(|item| item.file.is_some()) {
                if let Ok(path) =
                    sandbox.resolve_removal(&item.seal.root_id, &item.seal.relative_path)
                {
                    paths.insert(path);
                }
            }
            for sidecar in &removal.sidecars {
                if let Ok(path) = sandbox.resolve_removal(&sidecar.root_id, &sidecar.relative_path)
                {
                    paths.insert(path);
                }
            }
        }
        for item in items {
            if item.kind == PlanKind::Move
                && (item.source_root != item.dest_root || item.source_rel != item.dest_rel)
                && let Ok(path) = sandbox.resolve_no_symlink(&item.source_root, &item.source_rel)
            {
                paths.insert(path);
            }
            for sidecar in &item.sidecars {
                if (sidecar.source_root != sidecar.dest_root
                    || sidecar.source_rel != sidecar.dest_rel)
                    && let Ok(path) =
                        sandbox.resolve_no_symlink(&sidecar.source_root, &sidecar.source_rel)
                {
                    paths.insert(path);
                }
            }
            for rem in &item.removals {
                if let Ok(path) = sandbox.resolve_no_symlink(&rem.dest_root, &rem.dest_rel) {
                    paths.insert(path);
                }
            }
        }
        FreedSet { paths }
    }

    /// Check one item against the live filesystem view given a bundle-wide
    /// `freed` set (for per-item attribution in management planning).
    pub fn check_item_with_freed(
        sandbox: &Sandbox,
        item: &PlanItem,
        freed: &FreedSet,
    ) -> Result<(), PublishError> {
        let mut seen: HashSet<CollisionKey> = HashSet::new();
        let mut blockers: Vec<CollisionEvidence> = Vec::new();
        Self::check_item(sandbox, freed, &mut seen, &mut blockers, item)?;
        Self::finish(blockers)
    }

    /// Check every audio and sidecar destination in a bundle against
    /// the live filesystem view plus the bundle itself.
    pub fn check_bundle(sandbox: &Sandbox, bundle: &PlanBundle) -> Result<(), PublishError> {
        let mut seen: HashSet<CollisionKey> = HashSet::new();
        let mut blockers: Vec<CollisionEvidence> = Vec::new();
        // Files the bundle takes away or moves away are set aside before
        // conflicting destinations are placed, so their old paths are free
        // by then. Duplicate destinations still fail via `seen` first.
        let freed = Self::collect_freed(sandbox, &bundle.items, bundle.removal.as_ref());
        for item in bundle.items.iter() {
            Self::check_item(sandbox, &freed, &mut seen, &mut blockers, item)?;
        }
        if let Some(added) = bundle.added.as_ref().filter(|added| added.undoes.is_none()) {
            Self::check_output(
                sandbox,
                &freed,
                &mut seen,
                &mut blockers,
                "added",
                &added.file.root_id,
                &added.file.relative_path,
                SamePathSelf::absent(),
            )?;
        }
        Self::finish(blockers)
    }

    fn check_item(
        sandbox: &Sandbox,
        freed: &FreedSet,
        seen: &mut HashSet<CollisionKey>,
        blockers: &mut Vec<CollisionEvidence>,
        item: &PlanItem,
    ) -> Result<(), PublishError> {
        Self::check_output(
            sandbox,
            freed,
            seen,
            blockers,
            "audio",
            &item.dest_root,
            &item.dest_rel,
            SamePathSelf::new(item),
        )?;
        for sidecar in item.sidecars.iter() {
            Self::check_output(
                sandbox,
                freed,
                seen,
                blockers,
                "sidecar",
                &sidecar.dest_root,
                &sidecar.dest_rel,
                SamePathSelf::for_sidecar(sidecar),
            )?;
        }
        for output in item.outputs.iter() {
            Self::check_output(
                sandbox,
                freed,
                seen,
                blockers,
                output.kind.as_str(),
                &output.dest_root,
                &output.dest_rel,
                SamePathSelf::replacing(output.replaces.as_ref()),
            )?;
        }
        Ok(())
    }

    fn finish(blockers: Vec<CollisionEvidence>) -> Result<(), PublishError> {
        if blockers.is_empty() {
            return Ok(());
        }
        if let Some((blocker, folder)) = blockers
            .iter()
            .find_map(|blocker| blocker.folder.as_ref().map(|folder| (blocker, folder)))
        {
            return Err(
                crate::publish::folder_case(&folder.wanted, &folder.existing)
                    .file(&blocker.root_id, &blocker.rel_path),
            );
        }
        let summary = blockers
            .iter()
            .map(|blocker| {
                format!(
                    "{}:{}:{}",
                    blocker.subject, blocker.root_id, blocker.rel_path
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut err = PublishError::Collision(
            format!("{} occupied destination(s): {summary}", blockers.len()).into(),
        );
        if let Some(first) = blockers.first() {
            err = err.file(&first.root_id, &first.rel_path);
        }
        Err(err)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_output(
        sandbox: &Sandbox,
        freed: &FreedSet,
        seen: &mut HashSet<CollisionKey>,
        blockers: &mut Vec<CollisionEvidence>,
        subject: &str,
        dest_root: &str,
        dest_rel: &str,
        same_path_self: SamePathSelf,
    ) -> Result<(), PublishError> {
        let key = collision_key(dest_root, dest_rel);
        if !seen.insert(key.clone()) {
            blockers.push(CollisionEvidence {
                subject: subject.to_string(),
                root_id: dest_root.to_string(),
                rel_path: dest_rel.to_string(),
                identical_bytes: false,
                folder: None,
            });
            return Ok(());
        }
        let dest = sandbox.resolve_no_symlink(dest_root, dest_rel)?;
        match std::fs::symlink_metadata(&dest) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(PublishError::UnsafePath(
                        format!("destination is a symlink: {dest_root}:{dest_rel}").into(),
                    )
                    .file(dest_root, dest_rel));
                }
                if (meta.file_type().is_file() && freed.contains_path(&dest))
                    || same_path_self.is_self_destination(dest_root, dest_rel)
                    || same_path_self.is_own_source(sandbox, dest_root, dest_rel, &dest)
                    || same_path_self.is_replaced(&dest)
                {
                    return Ok(());
                }
                if same_path_self.stale_if_changed {
                    return Err(PublishError::Validation(
                        format!("the file at {dest_root}:{dest_rel} changed after planning").into(),
                    )
                    .file(dest_root, dest_rel));
                }
                let identical = same_path_self.bytes_match_if_regular(&dest);
                blockers.push(CollisionEvidence {
                    subject: subject.to_string(),
                    root_id: dest_root.to_string(),
                    rel_path: dest_rel.to_string(),
                    identical_bytes: identical,
                    folder: None,
                });
                Ok(())
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Self::check_fold_siblings(
                    sandbox,
                    freed,
                    blockers,
                    subject,
                    dest_root,
                    dest_rel,
                    &same_path_self,
                )?;
                Ok(())
            }
            Err(err) => Err(PublishError::Io(err.to_string().into())),
        }
    }

    /// Reject a destination whose ancestor folder or leaf filename folds
    /// together with an existing sibling that is not being completely
    /// vacated by this bundle, so case/Unicode lookalikes can never publish
    /// side by side on any filesystem.
    fn check_fold_siblings(
        sandbox: &Sandbox,
        freed: &FreedSet,
        blockers: &mut Vec<CollisionEvidence>,
        subject: &str,
        dest_root: &str,
        dest_rel: &str,
        same_path_self: &SamePathSelf,
    ) -> Result<(), PublishError> {
        let dest = sandbox.resolve_no_symlink(dest_root, dest_rel)?;
        if Self::check_ancestor_fold_siblings(
            sandbox,
            freed,
            blockers,
            subject,
            dest_root,
            dest_rel,
            same_path_self,
        )? {
            return Ok(());
        }
        let parent = dest.parent().map(std::path::Path::to_path_buf);
        let Some(parent) = parent else {
            return Ok(());
        };
        if std::fs::symlink_metadata(&parent).is_err() {
            return Ok(());
        }
        let wanted = dest
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let wanted_folded = crate::publish::paths::fold_component(&wanted);
        let entries = std::fs::read_dir(&parent).map_err(PublishError::from)?;
        for entry in entries {
            let entry = entry.map_err(PublishError::from)?;
            let name = entry.file_name();
            let Some(text) = name.to_str() else {
                continue;
            };
            let sibling = parent.join(text);
            let sibling_is_regular =
                std::fs::symlink_metadata(&sibling).is_ok_and(|meta| meta.file_type().is_file());
            // A case-only rename folds onto its own source, and a swap/shift
            // may fold onto a sibling's moving source: neither is a collision.
            if text == wanted
                || (sibling_is_regular && freed.contains_path(&sibling))
                || same_path_self.is_own_source(sandbox, dest_root, dest_rel, &sibling)
            {
                continue;
            }
            if crate::publish::paths::fold_component(text) == wanted_folded {
                blockers.push(CollisionEvidence {
                    subject: subject.to_string(),
                    root_id: dest_root.to_string(),
                    rel_path: dest_rel.to_string(),
                    identical_bytes: false,
                    folder: None,
                });
                return Ok(());
            }
        }
        Ok(())
    }

    /// Walk every ancestor directory from `root_dir` down to `dest.parent()`.
    /// Returns `Ok(true)` when a collision blocker was recorded.
    fn check_ancestor_fold_siblings(
        sandbox: &Sandbox,
        freed: &FreedSet,
        blockers: &mut Vec<CollisionEvidence>,
        subject: &str,
        dest_root: &str,
        dest_rel: &str,
        same_path_self: &SamePathSelf,
    ) -> Result<bool, PublishError> {
        let root_dir = sandbox.root_dir(dest_root)?;
        let Some(parent_rel) = std::path::Path::new(dest_rel).parent() else {
            return Ok(false);
        };
        let _ = same_path_self;
        let mut current = root_dir.to_path_buf();
        let mut prefix = String::new();
        for component in parent_rel.components() {
            let std::path::Component::Normal(os_name) = component else {
                continue;
            };
            let Some(wanted) = os_name.to_str() else {
                break;
            };
            let rel_prefix = if prefix.is_empty() {
                wanted.to_owned()
            } else {
                format!("{prefix}/{wanted}")
            };
            let next = current.join(wanted);
            match std::fs::symlink_metadata(&next) {
                Ok(_) => {
                    prefix = rel_prefix;
                    current = next;
                    continue;
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(PublishError::from(err)),
            }
            if std::fs::symlink_metadata(&current).is_err() {
                break;
            }
            let wanted_folded = crate::publish::paths::fold_component(wanted);
            let entries = std::fs::read_dir(&current).map_err(PublishError::from)?;
            for entry in entries {
                let entry = entry.map_err(PublishError::from)?;
                let name = entry.file_name();
                let Some(other) = name.to_str() else {
                    continue;
                };
                if other == wanted || crate::publish::paths::fold_component(other) != wanted_folded
                {
                    continue;
                }
                let existing = current.join(other);
                let is_dir = std::fs::symlink_metadata(&existing)
                    .is_ok_and(|meta| meta.file_type().is_dir());
                // Refuse any folded ancestor sibling that is not a directory
                // completely vacated by this bundle, regardless of where the
                // incoming item originated.
                if !is_dir || !crate::publish::paths::dir_emptied_by_freed(&existing, &freed.paths)
                {
                    let existing_prefix = if prefix.is_empty() {
                        other.to_owned()
                    } else {
                        format!("{prefix}/{other}")
                    };
                    blockers.push(CollisionEvidence {
                        subject: subject.to_string(),
                        root_id: dest_root.to_string(),
                        rel_path: dest_rel.to_string(),
                        identical_bytes: false,
                        folder: Some(FolderCase {
                            wanted: rel_prefix,
                            existing: existing_prefix,
                        }),
                    });
                    return Ok(true);
                }
            }
            break;
        }
        Ok(false)
    }
}

/// Same-path writes legitimately target their own source path; the
/// gate exempts exactly that destination and nothing else.
struct SamePathSelf {
    root: Option<String>,
    rel: Option<String>,
    sha256: Option<String>,
    /// A move's own source: a destination that is this file (a case-only
    /// rename) is not occupied by anyone else.
    move_source: Option<(String, String)>,
    /// The bytes of a file this item replaces at its destination.
    replaces_sha256: Option<String>,
    /// A generated file's replaced file that no longer holds those bytes
    /// was changed since planning, not taken by another file.
    stale_if_changed: bool,
}

impl SamePathSelf {
    fn new(item: &PlanItem) -> Self {
        if item.kind == PlanKind::SamePath {
            Self {
                root: Some(item.source_root.clone()),
                rel: Some(item.source_rel.clone()),
                sha256: Some(item.fingerprint.sha256.clone()),
                move_source: None,
                replaces_sha256: None,
                stale_if_changed: false,
            }
        } else {
            Self {
                move_source: Some((item.source_root.clone(), item.source_rel.clone())),
                replaces_sha256: item
                    .replaces
                    .as_ref()
                    .map(|replaced| replaced.sha256.clone()),
                ..Self::absent()
            }
        }
    }

    fn absent() -> Self {
        Self {
            root: None,
            rel: None,
            sha256: None,
            move_source: None,
            replaces_sha256: None,
            stale_if_changed: false,
        }
    }

    fn for_sidecar(sidecar: &SidecarPlan) -> Self {
        if sidecar.source_root == sidecar.dest_root && sidecar.source_rel == sidecar.dest_rel {
            Self {
                root: Some(sidecar.source_root.clone()),
                rel: Some(sidecar.source_rel.clone()),
                sha256: Some(sidecar.fingerprint.sha256.clone()),
                move_source: None,
                replaces_sha256: None,
                stale_if_changed: false,
            }
        } else {
            Self {
                move_source: Some((sidecar.source_root.clone(), sidecar.source_rel.clone())),
                ..Self::absent()
            }
        }
    }

    /// A generated file's view: its destination is free, or holds the one
    /// file it replaces, still with the bytes the plan saw.
    fn replacing(replaced: Option<&Replacement>) -> Self {
        Self {
            replaces_sha256: replaced.map(|replaced| replaced.sha256.clone()),
            stale_if_changed: replaced.is_some(),
            ..Self::absent()
        }
    }

    /// True when the occupant is the file this item replaces, still
    /// holding the bytes the plan saw.
    fn is_replaced(&self, dest: &std::path::Path) -> bool {
        let Some(wanted) = self.replaces_sha256.as_deref() else {
            return false;
        };
        crate::publish::paths::holds(dest, wanted)
    }

    /// True when `path`, found at or folding onto `dest_root:dest_rel`, is
    /// the moving file itself: the names fold together (a case-only
    /// rename) and it is the same file. A hard link elsewhere is not.
    fn is_own_source(
        &self,
        sandbox: &Sandbox,
        dest_root: &str,
        dest_rel: &str,
        path: &std::path::Path,
    ) -> bool {
        let Some((root, rel)) = &self.move_source else {
            return false;
        };
        collision_key(root, rel) == collision_key(dest_root, dest_rel)
            && sandbox.resolve_no_symlink(root, rel).is_ok_and(|source| {
                source == path || crate::publish::paths::same_file(&source, path)
            })
    }

    fn is_self_destination(&self, root: &str, rel: &str) -> bool {
        self.root.as_deref() == Some(root) && self.rel.as_deref() == Some(rel)
    }

    fn bytes_match_if_regular(&self, dest: &std::path::Path) -> bool {
        let Some(wanted) = self.sha256.as_deref() else {
            return false;
        };
        crate::publish::paths::holds(dest, wanted)
    }
}
