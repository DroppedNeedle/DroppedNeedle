//! Plugin file admission through the publisher boundary.
//!
//! Adds a plugin's file under the first usable library root as a single
//! publisher bundle, respecting library-off switches, exclusion rules,
//! deadlines, cancellation, and lookalike collision gates.

use std::path::PathBuf;

use super::{PINNED_REVISION, PublishCell, policy_revision_u64, seal_pinned, switched_off};
use crate::publish::PublishError;
use crate::publish::planner::PlanBundle;
use crate::publish::snapshots::sha256_hex;
use crate::scan::models::EffectivePolicy;
use crate::scan::roots::RootRegistry;
use crate::wiring::ApplyPrepared;

/// A file a plugin added: where it is, and the bundle that added it.
#[derive(Debug, Clone)]
pub struct AddedPluginFile {
    pub path: PathBuf,
    pub bundle_id: String,
}

/// Why a plugin's file was not added.
#[derive(Debug)]
pub enum PluginFileRefusal {
    /// The library stayed busy until the deadline. Nothing was added.
    Busy,
    /// Whoever asked stopped waiting. Nothing was added.
    Cancelled,
    /// No library folder is set up.
    NoFolder,
    /// The first library folder takes no plugin files; the sentence says
    /// why.
    FolderUnusable(&'static str),
    /// Another file has the name.
    Taken,
    /// Another file's name differs from it only in letter case or Unicode
    /// form (the gate compares NFC with full case folding).
    Lookalike,
    /// The caller's admit read refused it before anything waited. A caller
    /// also names a refusal from its own record hook this way: that
    /// commit rolled back, so nothing was written.
    NotAdmitted,
    /// The write stopped partway; it finishes or is undone by itself.
    Pending,
    /// The publish refused or failed. Nothing was added.
    Publish(PublishError),
}

/// A read a plugin write runs before it waits for the publish lock, with
/// the time in unix milliseconds: `false` refuses the write at once.
pub type AdmitPluginFile<'a> = &'a dyn Fn(&rusqlite::Connection, i64) -> Result<bool, PublishError>;

/// How long a plugin write pauses between tries for a busy library.
const PLUGIN_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);

impl crate::wiring::LibraryCore {
    /// Whether the library-wide switch is off, so nothing may be written
    /// to a library folder. Blocking: it reads the folders.
    pub fn switched_off(&self) -> bool {
        switched_off(&self.live_registry())
    }

    /// Add `bytes` as the new file `relative_path` under the first library
    /// folder for plugin `plugin`, as one publisher bundle with one add
    /// row. It waits for the publish lock and then the folder until
    /// `deadline`, never waiting on a folder while it holds the lock, and
    /// stops once `cancelled` is set; nothing is recorded until both are
    /// held and the write is still wanted, and the file is never placed
    /// past the deadline or once `cancelled` is set. `admit` runs first,
    /// on a read, so a write it refuses never waits for the lock;
    /// `on_record` runs in the transaction that records the change.
    /// Blocking.
    #[allow(clippy::too_many_arguments)]
    pub fn add_plugin_file(
        &self,
        plugin: &str,
        relative_path: &str,
        bytes: Vec<u8>,
        deadline: std::time::Instant,
        cancelled: &std::sync::Arc<std::sync::atomic::AtomicBool>,
        admit: AdmitPluginFile<'_>,
        on_record: crate::publish::publisher::OnRecord<'_>,
    ) -> Result<AddedPluginFile, PluginFileRefusal> {
        use std::sync::atomic::Ordering;
        let now_ms = self.clock.now_ms();
        match self
            .held_bundles
            .db
            .read_blocking("publish.plugin_admit", |conn| admit(conn, now_ms))
        {
            Ok(true) => {}
            Ok(false) => return Err(PluginFileRefusal::NotAdmitted),
            // The record's own check still runs in its transaction.
            Err(error) => {
                tracing::warn!(%error, plugin, "a plugin write's first check could not read");
            }
        }
        let library = self
            .library
            .get()
            .map_err(|_| PluginFileRefusal::FolderUnusable("the library settings can't be read"))?;
        let first = library
            .library_roots
            .iter()
            .find(|root| !root.id.is_empty() && !root.path.trim().is_empty())
            .map(|root| root.id.clone())
            .ok_or(PluginFileRefusal::NoFolder)?;
        let mut bytes = Some(bytes);
        loop {
            if cancelled.load(Ordering::SeqCst) {
                return Err(PluginFileRefusal::Cancelled);
            }
            let terms = || crate::publish::publisher::AddTerms {
                deadline,
                cancelled: cancelled.clone(),
                on_record,
            };
            if let Some(done) =
                self.try_add_plugin_file(plugin, relative_path, &first, &mut bytes, terms)
            {
                return done;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(PluginFileRefusal::Busy);
            }
            std::thread::sleep(PLUGIN_RETRY_PAUSE.min(deadline - now));
        }
    }

    /// One try of [`Self::add_plugin_file`]: `None` while the lock is
    /// taken.
    fn try_add_plugin_file<'a>(
        &self,
        plugin: &str,
        relative_path: &str,
        first: &str,
        bytes: &mut Option<Vec<u8>>,
        terms: impl FnOnce() -> crate::publish::publisher::AddTerms<'a>,
    ) -> Option<Result<AddedPluginFile, PluginFileRefusal>> {
        use std::sync::atomic::Ordering;
        let _root_guard = self.root_activity.enter_publish([first.to_owned()]);
        // Fast contention pre-check before lock-free session preparation.
        match self.publish.try_write() {
            Ok(cell) => drop(cell),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => drop(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        }
        let terms = terms();
        loop {
            if terms.cancelled.load(Ordering::SeqCst) {
                return Some(Err(PluginFileRefusal::Cancelled));
            }
            let lib_rev = self.library.revision();
            let registry = self.refresh_registry();
            // The registry leaves out a root it cannot use; the plugin's file
            // never goes to the one after it instead.
            match registry.roots().first() {
                Some(root) if root.id == first => {
                    if root.policy == EffectivePolicy::Excluded {
                        return Some(Err(PluginFileRefusal::FolderUnusable(
                            "the first library folder is excluded from the library",
                        )));
                    }
                    if root.policy_for(&root.path.join(relative_path)) == EffectivePolicy::Excluded
                    {
                        return Some(Err(PluginFileRefusal::FolderUnusable(
                            "that path is excluded from the library by a path rule",
                        )));
                    }
                }
                _ => {
                    return Some(Err(PluginFileRefusal::FolderUnusable(
                        "the first library folder isn't usable; check it in the library settings",
                    )));
                }
            }
            if switched_off(&registry) {
                return Some(Err(PluginFileRefusal::FolderUnusable(
                    "the library is switched off; try again once it is on",
                )));
            }
            let prep = self.prepare_session(&registry);
            let mut cell = match self.publish.try_write() {
                Ok(cell) => cell,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return None,
            };
            if self.library.revision() != lib_rev || self.bins.management_revision() != prep.revs.1
            {
                drop(cell);
                if std::time::Instant::now() >= terms.deadline {
                    return Some(Err(PluginFileRefusal::Busy));
                }
                continue;
            }
            match self.apply_prepared_session(&mut cell, &prep) {
                Ok(ApplyPrepared::Matched | ApplyPrepared::Installed { .. }) => {}
                Ok(ApplyPrepared::Stale) => {
                    drop(cell);
                    if std::time::Instant::now() >= terms.deadline {
                        return Some(Err(PluginFileRefusal::Busy));
                    }
                    continue;
                }
                Err(error) => return Some(Err(PluginFileRefusal::Publish(error))),
            }
            if terms.cancelled.load(Ordering::SeqCst) {
                return Some(Err(PluginFileRefusal::Cancelled));
            }
            let bytes = bytes.take()?;
            return Some(self.publish_plugin_file(
                &mut cell,
                &registry,
                (plugin, relative_path, first),
                bytes,
                terms,
            ));
        }
    }

    /// Publish the plugin's file under the cell the caller holds. `file` is the plugin, the path and the root id.
    fn publish_plugin_file(
        &self,
        cell: &mut PublishCell,
        registry: &RootRegistry,
        (plugin, relative_path, first): (&str, &str, &str),
        bytes: Vec<u8>,
        terms: crate::publish::publisher::AddTerms<'_>,
    ) -> Result<AddedPluginFile, PluginFileRefusal> {
        use crate::publish::add::{Added, AddedFile, Origin};
        let unusable = PluginFileRefusal::FolderUnusable(
            "the library folder is reached through a link into another library folder",
        );
        let Ok(open) = cell.open() else {
            return Err(unusable);
        };
        if open.sandbox.root_dir(first).is_err() {
            return Err(unusable);
        }
        let path = open
            .sandbox
            .resolve(first, relative_path)
            .map_err(PluginFileRefusal::Publish)?;
        let policy_revision = policy_revision_u64(registry);
        let bundle = PlanBundle {
            id: self.ids.new_id(),
            items: Vec::new(),
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision,
            removal: None,
            put_back: None,
            added: Some(Added {
                origin: Origin::Plugin(plugin.to_owned()),
                file: AddedFile {
                    root_id: first.to_owned(),
                    relative_path: relative_path.to_owned(),
                    sha256: sha256_hex(&bytes),
                    size: bytes.len() as u64,
                },
                undoes: None,
            }),
            from_match: false,
            commit_as_undone: false,
        };
        let (sealed, live) = seal_pinned(
            bundle,
            &self.ids.new_id(),
            policy_revision,
            self.clock.today_day(),
        );
        let bundle_id = sealed.bundle.id.clone();
        let (deadline, cancelled) = (terms.deadline, terms.cancelled.clone());
        let Err(error) = open
            .publisher
            .publish_add_within(&sealed, &live, bytes, terms)
        else {
            self.rescan(first);
            return Ok(AddedPluginFile { path, bundle_id });
        };
        let committed = self
            .held_bundles
            .committed(&bundle_id)
            .unwrap_or_else(|read| {
                tracing::warn!(%read, bundle_id, "could not tell whether a failed plugin write committed");
                false
            });
        if committed {
            tracing::warn!(%error, bundle_id, "plugin write committed; recovery finishes the rest");
            self.rescan(first);
            return Ok(AddedPluginFile { path, bundle_id });
        }
        let unsettled = self.held_bundles.unsettled(&bundle_id).unwrap_or(true);
        let out_of_time = matches!(error, PublishError::TimedOut(_));
        Err(if unsettled {
            tracing::warn!(%error, bundle_id, "plugin write stopped partway; recovery settles it");
            PluginFileRefusal::Pending
        } else if out_of_time && cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            PluginFileRefusal::Cancelled
        } else if out_of_time && std::time::Instant::now() >= deadline {
            PluginFileRefusal::Busy
        } else if matches!(error, PublishError::Collision(_)) {
            // The name itself is free when the other file is a lookalike.
            if path.symlink_metadata().is_ok() {
                PluginFileRefusal::Taken
            } else if path.parent().is_some_and(std::path::Path::is_dir) {
                PluginFileRefusal::Lookalike
            } else {
                PluginFileRefusal::Publish(error)
            }
        } else {
            PluginFileRefusal::Publish(error)
        })
    }

    /// Have the scan walk library folder `root_id` again soon, so a file
    /// added or taken away there shows in the library.
    pub(super) fn rescan(&self, root_id: &str) {
        self.dirty.mark(root_id);
        self.wakeups.notify("scan");
    }
}
