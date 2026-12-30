//! Single-album publish execution, apply-time gates, and override lookup.

use droppedneedle_kernel::db::Lane;

use super::super::models::{JobMode, ManagementError, PinnedProfile, PlannedItem};
use super::super::planner;
use super::super::profile;
use super::super::reasons::{self, ItemReason};
use super::super::store::{self, Snapshot};
use super::{Management, Refused, profile_run};
use crate::jobs;
use crate::publish::session::SealPins;

impl Management {
    /// The override revision a write compares for each file of an album,
    /// preloaded in one database snapshot for `track_ids` so the returned
    /// closure performs O(1) map lookup with zero per-track DB round trips.
    /// For an undo of a tag edit, the overrides the edit itself saved do
    /// not count as a change: the file's revision then reads as it was
    /// before the edit, so the edit can be undone.
    fn override_lookup<'a>(
        &'a self,
        album_id: &'a str,
        track_ids: &[String],
        undoes: Option<(&str, i64)>,
    ) -> Result<impl Fn(&str) -> u64 + 'a, ManagementError> {
        let (saved, overrides) =
            self.parts
                .db
                .read_blocking("management.override_lookup", |conn| {
                    let saved = match undoes {
                        Some((job, ordinal)) => store::edit_override_revisions(conn, job, ordinal)?,
                        None => Default::default(),
                    };
                    let overrides =
                        store::load_overrides_for_albums(conn, &[album_id.to_owned()], track_ids)?;
                    Ok::<_, ManagementError>((saved, overrides))
                })?;
        Ok(move |track_id: &str| {
            let live = overrides.revision_for(album_id, track_id);
            match saved.get(track_id) {
                Some((after, before)) if *after == live => *before,
                _ => live,
            }
        })
    }

    /// Whether the publisher committed `bundle_id`. An unreadable journal
    /// counts as not committed, and says so in the log.
    fn committed(&self, bundle_id: &str) -> bool {
        self.parts
            .held_bundles
            .committed(bundle_id)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, bundle_id, "publish journal unreadable");
                false
            })
    }

    /// Apply one album: its outcome, its bundle id and the result to
    /// record, or `None` when an earlier attempt's publish is still
    /// unsettled. The bundle id is recorded on the work row before
    /// anything is written, so an album the publisher committed is never
    /// lost to a crash or a late error: recovery runs first, and a
    /// committed album counts as written and can be undone. A saved bundle
    /// id is never replaced while its journals are unsettled.
    pub(super) fn apply_album(
        &self,
        snapshot: &Snapshot,
        ordinal: i64,
        undo: bool,
    ) -> Result<Option<(Option<ItemReason>, String, serde_json::Value)>, ManagementError> {
        let job_id = snapshot.job.id.as_str();
        if let Some(earlier) = self
            .parts
            .db
            .read_blocking("management.work_bundle", |conn| {
                Ok::<_, ManagementError>(jobs::work_bundle(conn, job_id, ordinal)?)
            })?
        {
            if let Err(error) = self.parts.publishing.settle_publishes() {
                tracing::warn!(%error, bundle_id = earlier, "publish recovery did not finish");
            }
            if self.committed(&earlier) {
                let items = self
                    .parts
                    .db
                    .read_blocking("management.committed_bundle_items", |conn| {
                        Ok::<_, ManagementError>(store::bundle_items(conn, job_id, ordinal)?)
                    })
                    .unwrap_or_default();
                return Ok(Some((
                    None,
                    earlier,
                    result_with_warnings("committed", &items),
                )));
            }
            let unsettled = self
                .parts
                .held_bundles
                .unsettled(&earlier)
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, bundle_id = earlier, "publish journal unreadable");
                    true
                });
            if unsettled {
                tracing::info!(
                    bundle_id = earlier,
                    "earlier publish still unsettled; album waits"
                );
                return Ok(None);
            }
        }
        let bundle_id = self.parts.ids.new_id();
        self.parts
            .db
            .write_blocking(Lane::Background, "management.set_work_bundle", |conn| {
                Ok::<_, ManagementError>(jobs::set_work_bundle(conn, job_id, ordinal, &bundle_id)?)
            })?;
        let items = self
            .parts
            .db
            .read_blocking("management.apply_album_bundle_items", |conn| {
                Ok::<_, ManagementError>(store::bundle_items(conn, job_id, ordinal)?)
            })?;
        Ok(Some(
            match self.publish_album(snapshot, &items, undo, &bundle_id) {
                Ok(applied) => (
                    None,
                    applied.bundle_id,
                    result_with_warnings(applied.outcome.as_str(), &items),
                ),
                // The database was busy: the job goes back to the queue. The
                // next pass finds this bundle empty and starts afresh, or
                // finds the publish it stopped and waits for recovery.
                Err(Refused::Busy(error)) => return Err(error),
                Err(_) if self.committed(&bundle_id) => {
                    (None, bundle_id, result_with_warnings("committed", &items))
                }
                // A publish that stopped part way (the journal still holds
                // it) is settled by recovery, which finishes or unwinds it;
                // the album waits for that instead of failing now.
                Err(_)
                    if self
                        .parts
                        .held_bundles
                        .unsettled(&bundle_id)
                        .unwrap_or(true) =>
                {
                    tracing::warn!(
                        bundle_id,
                        "publish stopped part way; album waits for recovery"
                    );
                    return Ok(None);
                }
                Err(Refused::Reason(reason)) => {
                    let result = serde_json::json!({ "reason": reason });
                    (Some(reason), bundle_id, result)
                }
            },
        ))
    }

    /// Why an album may no longer be written as planned: settings, its
    /// match, or its files moved since the preview.
    fn album_gate(
        &self,
        snapshot: &Snapshot,
        items: &[PlannedItem],
        organizes: bool,
    ) -> Result<(), Refused> {
        if !self.stale_reasons(snapshot).is_empty() {
            return Err(Refused::Reason(ItemReason {
                code: "PROFILE_CHANGED".to_owned(),
                message: "Library Management settings or the library folders changed while this run was applying."
                    .to_owned(),
                action: "Make a new preview for the albums that were not written yet.".to_owned(),
            }));
        }
        let Some(first) = items.first() else {
            return Err(reasons::not_scheduled().into());
        };
        let manage_unconfirmed = planner::manage_unconfirmed(&self.parts);
        let state = self
            .parts
            .db
            .read_blocking("management.album_gate", |conn| {
                Ok::<_, ManagementError>((
                    planner::match_gate(conn, &first.album_id, manage_unconfirmed)?,
                    store::album_state(conn, &first.album_id)?,
                ))
            });
        let (gate, (revision, tracks)) =
            state.map_err(|error| Refused::unread(error, &first.album_id, "album state"))?;
        let mut planned_items = items
            .iter()
            .filter_map(|item| item.desired.plan.as_ref())
            .peekable();
        let is_local_bundle = planned_items.peek().is_some()
            && planned_items.all(|plan| {
                plan.identity
                    .release_mbid
                    .starts_with(super::super::custom::LOCAL_PREFIX)
            });
        if let Some(reason) = gate {
            let allowed =
                snapshot.intent().tag_edit.as_ref().is_some_and(|edit| {
                    edit.mode != super::super::models::TagEditMode::ResetCanonical
                }) || is_local_bundle;
            if !allowed {
                return Err(reason.into());
            }
        }
        let planned: std::collections::BTreeSet<&str> = items
            .iter()
            .filter_map(|item| item.track_id.as_deref())
            .collect();
        let current: std::collections::BTreeSet<&str> = tracks.iter().map(String::as_str).collect();
        let membership_holds = if organizes {
            planned == current
        } else {
            planned.is_subset(&current)
        };
        if revision != Some(first.album_revision) || !membership_holds {
            return Err(reasons::album_changed().into());
        }
        Ok(())
    }

    /// A run that replaces a cover with the edition's archive cover checks
    /// again, at apply, that the album's match still allows it: accepted,
    /// exact, and not marked as looking wrong.
    fn edition_cover_gate(
        &self,
        plans: &[crate::publish::PlanItem],
        items: &[PlannedItem],
    ) -> Result<(), Refused> {
        let replaces = plans
            .iter()
            .flat_map(|plan| &plan.outputs)
            .any(|output| output.replaces.is_some());
        let Some(first) = items.first().filter(|_| replaces) else {
            return Ok(());
        };
        let allowed = self
            .parts
            .db
            .read_blocking("management.edition_cover_gate", |conn| {
                Ok::<_, ManagementError>(planner::edition_gate(conn, &first.album_id)?)
            })
            .map_err(|error| Refused::unread(error, &first.album_id, "match state"))?;
        if allowed {
            Ok(())
        } else {
            Err(reasons::edition_cover_withdrawn().into())
        }
    }

    /// Publish one album; the error is the reason every file in it shares.
    fn publish_album(
        &self,
        snapshot: &Snapshot,
        items: &[PlannedItem],
        undo: bool,
        bundle_id: &str,
    ) -> Result<crate::publish::session::AppliedBundle, Refused> {
        let pinned = Self::pinned(snapshot).ok();
        let album_root = items.first().map(|item| item.source_root.as_str());
        let root_pinned = pinned
            .as_ref()
            .map(|p| album_root.map_or(p, |root| p.for_root(root)));
        // Whether this album's root profile moves or renames files: then the
        // album must still be exactly the files that were planned.
        let organizes = snapshot.target_root_id.is_some()
            || root_pinned.is_some_and(|p| {
                p.profile.organization.rename_enabled || p.profile.organization.move_enabled
            });
        if !undo {
            self.album_gate(snapshot, items, organizes)?;
        }
        if !undo && items.iter().any(|item| item.desired.recycle_incoming) {
            return self.apply_recycle_incoming(snapshot, items, bundle_id);
        }
        let mut plans = planner::bundle_plans(items);
        if plans.is_empty() {
            return Err(reasons::not_scheduled().into());
        }
        if !undo {
            self.plan_replacements(items, &mut plans)?;
            self.edition_cover_gate(&plans, items)?;
        }
        self.plan_output_bins(&mut plans)?;
        let album_id = items
            .first()
            .map(|item| item.album_id.clone())
            .unwrap_or_default();
        let undoes = match (snapshot.job_mode(), &snapshot.linked_job_id, items.first()) {
            (Some(JobMode::Undo), Some(source), Some(first)) => {
                Some((source.as_str(), first.bundle_ordinal))
            }
            _ => None,
        };
        let track_ids: Vec<String> = items
            .iter()
            .filter_map(|item| item.track_id.clone())
            .collect();
        let override_of = self
            .override_lookup(&album_id, &track_ids, undoes)
            .map_err(|error| Refused::unread(error, &album_id, "tag edit override record"))?;
        let (profile_rev, naming_rev) = match root_pinned {
            Some(p)
                if pinned
                    .as_ref()
                    .is_some_and(PinnedProfile::has_root_profiles) =>
            {
                (
                    p.profile.revision.as_str(),
                    crate::management::settings::naming_policy_revision(
                        &p.naming_script,
                        p.multi_disc_naming_script.as_ref(),
                    ),
                )
            }
            _ => (
                snapshot.profile_revision.as_str(),
                snapshot.naming_revision.clone(),
            ),
        };
        let pins = SealPins {
            profile: profile::seal_revision(profile_rev),
            naming: profile::seal_revision(&naming_rev),
            settings: profile::seal_revision(&snapshot.settings_revision),
        };
        self.parts
            .publishing
            .publish_plans(
                bundle_id,
                plans,
                pins,
                &override_of,
                profile_run(snapshot),
                snapshot.job_mode(),
            )
            .map_err(|error| {
                // The database refused a call, or no recycle bin is known:
                // the publish stopped where it was, and the job goes back
                // to the queue. The error says which.
                if let crate::publish::PublishError::Interrupted(cause) = &error {
                    tracing::warn!(%error, job_id = snapshot.job.id, "management publish waits");
                    return Refused::Busy(ManagementError::Busy(cause.clone()));
                }
                if let crate::publish::PublishError::BinsUnknown(cause) = error {
                    return Refused::Busy(ManagementError::BinsUnknown(
                        crate::removal::bins_unknown(cause, crate::removal::BinUse::Run),
                    ));
                }
                let reason = reasons::from_publish(&error);
                let detail = error.detail();
                let track_id = detail.and_then(|detail| detail.track_id.as_deref());
                let path = detail
                    .and_then(|detail| detail.file.as_ref())
                    .map(|file| format!("{}:{}", file.root_id, file.rel));
                if reason.code == "WRITE_FAILED"
                    || reason.code == "BASELINE_UNAVAILABLE"
                    || reason.code == "TAG_VERIFY_MISMATCH"
                {
                    tracing::error!(
                        %error,
                        job_id = snapshot.job.id,
                        album_id = %album_id,
                        track_id,
                        path,
                        "management publish failed"
                    );
                } else {
                    tracing::info!(
                        %error,
                        job_id = snapshot.job.id,
                        album_id = %album_id,
                        track_id,
                        path,
                        "management publish refused"
                    );
                }
                Refused::Reason(reason)
            })
    }
}

/// Build an applied album's work result JSON, attaching warning counts and
/// distinct item warnings (such as ReplayGain or shared-folder sidecar notes)
/// when any written file in the bundle carried warnings.
fn result_with_warnings(outcome: &str, items: &[PlannedItem]) -> serde_json::Value {
    let mut warning_count: usize = 0;
    let mut warnings: Vec<String> = Vec::new();
    for item in items.iter().filter(|item| item.eligibility.writes()) {
        warning_count += item.facts.warnings.len();
        for warning in &item.facts.warnings {
            if !warnings.contains(warning) {
                warnings.push(warning.clone());
            }
        }
    }
    if warning_count == 0 {
        serde_json::json!({ "outcome": outcome })
    } else {
        serde_json::json!({
            "outcome": outcome,
            "warning_count": warning_count,
            "warnings": warnings,
        })
    }
}
