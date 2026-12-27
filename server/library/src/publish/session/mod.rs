//! The publisher session and the service calls over it.
//!
//! One publish cell holds the open publisher; placement, removals, the
//! management stack and plugin files publish through it. Beside it sit
//! sealed previews and their apply, bundle undo and baseline restore:
//! `POST /library/manage/undo` (a plugin file's take-back) uses the undo,
//! and the tests drive single-file publishes through the rest.

mod baseline;
mod cell;
mod mutations;
mod plugin_files;
mod preview;
mod undo;

pub(crate) use baseline::BaselineSkip;
pub use cell::{HeldBundles, LeftoverFiles, PlacementCheck, PublishCell, RootPlacement};
pub(crate) use cell::{OpenPublish, SessionRoots, left_out_now, switched_off};
pub(crate) use mutations::{RemovalDone, RemovalEntry};
pub use plugin_files::{AddedPluginFile, AdmitPluginFile, PluginFileRefusal};
pub(crate) use preview::SealPins;
pub use preview::{
    AppliedBundle, AppliedFile, PreviewEntry, PreviewFile, PreviewItemInput, PreviewSealed,
    Publishing,
};
pub(crate) use undo::{UndoFile, UndoSkip};

use std::collections::BTreeMap;

use crate::publish::PublishError;
use crate::publish::journal::JournalStore;
use crate::publish::planner::{PlanBundle, SealRecheck, SealedPreview};
use crate::publish::publisher::PublishOutcome;
use crate::publish::snapshots::sha256_hex;
use crate::scan::roots::RootRegistry;
use crate::service::ServiceError;
use droppedneedle_kernel::db::Db;

/// Preview seals live until the next unix day.
pub(super) const PREVIEW_TTL_DAYS: i64 = 1;

/// Profile/naming/settings revisions while those settings have no store.
/// All pinned at 1 so seal rechecks compare against constants.
pub(super) const PINNED_REVISION: u64 = 1;

/// Override revision while overrides have no store.
pub(super) const PINNED_OVERRIDE: u64 = 0;

/// Policy revision as the seal's u64: the registry fingerprint is
/// 16 hex chars by construction.
pub(crate) fn policy_revision_u64(registry: &RootRegistry) -> u64 {
    u64::from_str_radix(registry.fingerprint(), 16).unwrap_or(0)
}

/// True when a committed publish bundle may have changed album art, lyrics
/// marks, file paths (which can leave folder art or sidecar lyrics stale),
/// or track presence/audio, so the album sweep / loudness / scan loops should
/// wake. Same-path text-only tag edits refresh `local_tracks` inline and carry
/// forward cached analyses, so they need no sweep wakeup when cleanup
/// completed cleanly.
pub(super) fn bundle_needs_sweep(bundle: &PlanBundle, outcome: &PublishOutcome) -> bool {
    if *outcome == PublishOutcome::CleanupPending
        || bundle.removal.is_some()
        || bundle.put_back.is_some()
        || bundle.added.is_some()
    {
        return true;
    }
    bundle.items.iter().any(|item| {
        item.adopt.is_some()
            || item.replaces.is_some()
            || item.source_root != item.dest_root
            || item.source_rel != item.dest_rel
            || !item.outputs.is_empty()
            || !item.removals.is_empty()
            || !item.sidecars.is_empty()
            || item.managed_updates.iter().any(|update| {
                matches!(
                    update,
                    crate::publish::tags_seam::TagUpdate::Pictures(_)
                        | crate::publish::tags_seam::TagUpdate::Field {
                            field: crate::tags::TagField::Lyrics,
                            ..
                        }
                        | crate::publish::tags_seam::TagUpdate::Spelling {
                            field: crate::tags::TagField::Lyrics,
                            ..
                        }
                )
            })
    })
}

/// True when a committed publish bundle still needs a follow-up scan: cleanup
/// stayed pending, a file was added, or any non-adopted audio row was left
/// unsynced (so `commit_bundle` did not advance `stat_revision` and
/// `sync_watcher_after_cleanup` skipped `WatcherSync`). Fails closed on
/// unreadable operation or journal state.
pub(super) fn bundle_needs_rescan(db: &Db, bundle: &PlanBundle, outcome: &PublishOutcome) -> bool {
    if *outcome == PublishOutcome::CleanupPending || bundle.added.is_some() {
        return true;
    }
    if !bundle.items.iter().any(|item| item.adopt.is_none()) {
        return false;
    }
    match db.read_blocking("publish.bundle_needs_rescan", |conn| {
        let rows = JournalStore::new(conn).bundle(&bundle.id)?;
        Ok::<_, PublishError>(crate::publish::planner::recorded_bundle_has_unsynced_audio(
            conn, &bundle.id, &rows,
        ))
    }) {
        Ok(unsynced) => unsynced,
        Err(error) => {
            tracing::warn!(
                bundle_id = bundle.id,
                %error,
                "recorded publish state unreadable; scheduling scan"
            );
            true
        }
    }
}

/// A bundle sealed with the pinned revisions, for a publish no person
/// previewed, with the recheck that matches it.
pub(super) fn seal_pinned(
    bundle: PlanBundle,
    token: &str,
    policy_revision: u64,
    today_day: i64,
) -> (SealedPreview, SealRecheck) {
    let token_hash = sha256_hex(token.as_bytes());
    let sealed = SealedPreview::seal(
        bundle,
        token_hash.clone(),
        PINNED_REVISION,
        today_day + PREVIEW_TTL_DAYS,
    );
    let live = SealRecheck {
        fingerprints: BTreeMap::new(),
        identities: BTreeMap::new(),
        overrides: BTreeMap::new(),
        profile_revision: PINNED_REVISION,
        naming_revision: PINNED_REVISION,
        policy_revision,
        settings_revision: PINNED_REVISION,
        today_day,
        token_hash,
    };
    (sealed, live)
}

/// Map a publisher failure onto HTTP. Collisions, stale state, and
/// capability blocks are 409s (valid input against the wrong
/// state); unsafe paths are 400s; store and I/O faults are 5xx.
pub fn publish_error(error: PublishError) -> ServiceError {
    match error {
        PublishError::Collision(detail)
        | PublishError::Validation(detail)
        | PublishError::JoinChanged(detail)
        | PublishError::Snapshot(detail)
        | PublishError::Journal(detail)
        | PublishError::Catalog(detail)
        | PublishError::Capability(detail)
        | PublishError::TagRefused(detail)
        | PublishError::NoSafePlacement(detail)
        | PublishError::NotLinkable(detail)
        | PublishError::Cleanup(detail) => ServiceError::Conflict {
            message: detail.message,
        },
        PublishError::VerifyMismatch(detail) => {
            tracing::warn!(%detail, "publish blocked by tag write verification mismatch");
            ServiceError::Conflict {
                message: "The file was left untouched because post-write verification detected an unexpected change outside the planned tags.".to_owned(),
            }
        }
        PublishError::Space {
            root_id,
            needed,
            free,
        } => {
            tracing::warn!(%root_id, needed, free, "publish blocked by insufficient disk space");
            ServiceError::Conflict {
                message: "There is not enough free disk space in the library folder to finish this change.".to_owned(),
            }
        }
        PublishError::UnsafePath(detail) | PublishError::Archive(detail) => {
            ServiceError::InvalidInput {
                message: detail.message,
            }
        }
        PublishError::FolderMissing => ServiceError::Conflict {
            message: "The library folder isn't there. Check that its drive or share is mounted."
                .to_owned(),
        },
        PublishError::Interrupted(cause) => ServiceError::Busy { cause },
        PublishError::BinsUnknown(cause) => ServiceError::Conflict {
            message: crate::removal::bins_unknown(cause, crate::removal::BinUse::Change)
                .message
                .to_owned(),
        },
        PublishError::Store(message) | PublishError::TimedOut(message) => {
            ServiceError::internal(&message)
        }
        PublishError::Io(detail) => ServiceError::internal(&detail.message),
        PublishError::InjectedCrash(point) => ServiceError::internal(&point),
    }
}
