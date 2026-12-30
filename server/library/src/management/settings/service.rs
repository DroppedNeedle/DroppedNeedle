//! The Library Management service behind `/settings/library-management/*`.
//!
//! Settings reads and CAS
//! saves, impact previews, profile create/copy/update/delete, preset
//! diffs, activation health, and profile sharing. Every write goes
//! through [`LibraryManagementService::save_settings`], which normalizes,
//! re-validates presets and root assignments, and refuses an automatic
//! change without a current confirmed dry run.
//!
//! Settings are read from the store on every call, never cached. The
//! first read seeds the presets (exactly once, from the naming
//! template configured before Library Management existed) and later
//! reads persist preset-catalog migrations.
//!
//! A change is built and checked against the settings as read, outside
//! any write: the root checks probe the library folders. The write then
//! stores it only if the stored settings still have the revision it was
//! built from (compare-and-swap), and answers a stale revision otherwise.
//! Methods wait for the settings write and touch the library roots
//! synchronously, so handlers run them on the blocking pool.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use uuid::Uuid;

use super::activation::{
    ActivationHealth, activation_health, activation_is_current_for_root,
    drop_gone_root_assignments, validate_root_assignments,
};
use super::bundle::{
    PROFILE_BUNDLE_MIME_TYPE, PortableScript, export_profile_bundle, materialize_profile_bundle,
    parse_profile_bundle, preview_materialized_profile, profile_aspects, profile_bundle_filename,
    profile_import_warnings, resolve_import_names,
};
use super::impact::{ChangeImpact, DriftKind, active_automatic, classify, classify_roots_drift};
use super::invalid;
use super::normalize::{
    is_field_name, migration_carry_with_roots, normalize_changes, normalize_stored,
    validate_preset_provenance,
};
use super::presets::{
    MANAGED_FIELDS, PresetDiff, builtin_preset_catalog, initial_settings, migrate_presets,
    preset_diff,
};
use super::retired::carry_removed_options;
use super::revision::settings_revision;
use crate::settings_models::{
    LibraryManagementDriftResponse, LibraryManagementProfileExportResponse,
    LibraryManagementProfileImportPreviewResponse, LibraryManagementProfileImportResponse,
    LibraryManagementProfileMutationResponse, LibraryManagementSettingsResponse, ManagedFieldInfo,
};
use droppedneedle_kernel::db::DurableLane;
use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
use droppedneedle_kernel::runtime_config::sections::{
    FieldMode, LibraryManagement, LibraryManagementProfile,
};
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
use droppedneedle_kernel::runtime_config::{ConfigStore, UpdateError};

/// What a confirmed dry run pins on its library folder.
#[derive(Debug, Clone)]
pub struct ActivationProofPins {
    pub root_id: String,
    pub profile_revision: String,
    pub naming_revision: String,
    pub policy_revision: String,
    pub preview_token: String,
    pub preview_hash: String,
    pub confirmed_at: f64,
    pub confirmed_by: Option<String>,
}

const STALE_SETTINGS: &str =
    "Library Management settings changed. Refresh this page and try again.";

/// Library Management operations over the config store.
pub struct LibraryManagementService {
    store: Arc<ConfigStore>,
    db: droppedneedle_kernel::db::Db,
    clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
}

impl LibraryManagementService {
    /// Build over the shared store, using the store's own database and clock.
    pub fn new(store: Arc<ConfigStore>) -> Self {
        let db = store.db().clone();
        let clock = store.clock().clone();
        Self { store, db, clock }
    }

    /// Build over `store`, targeting `db` and `clock` for automatic-management
    /// wakeups after settings saves.
    pub fn with_library(
        store: Arc<ConfigStore>,
        db: droppedneedle_kernel::db::Db,
        clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    ) -> Self {
        Self { store, db, clock }
    }

    fn config(&self, error: droppedneedle_kernel::runtime_config::ConfigError) -> SettingsError {
        SettingsError::from_config(error)
    }

    /// The typed library settings (roots and the legacy naming template).
    /// Only non-secret fields are used, so the masked read is enough.
    fn library(&self) -> Result<TypedLibrary, SettingsError> {
        self.store
            .get_masked::<TypedLibrary>()
            .map(droppedneedle_kernel::runtime_config::Masked::into_inner)
            .map_err(|error| self.config(error))
    }

    /// Current settings: seeded on first read, preset-migrated and
    /// normalized on every read, persisted when either changed anything.
    fn load(&self) -> Result<LibraryManagement, SettingsError> {
        let stored: LibraryManagement = self.store.get().map_err(|error| self.config(error))?;
        let settings = migrated(&stored)?;
        if settings != stored {
            match self.commit(&settings_revision(&settings), settings.clone()) {
                Ok(()) => {}
                // Another change landed first; read what it stored.
                Err(SettingsError::StaleRevision { .. }) => {
                    let stored: LibraryManagement =
                        self.store.get().map_err(|error| self.config(error))?;
                    return migrated(&stored);
                }
                Err(other) => return Err(other),
            }
        }
        Ok(settings)
    }

    /// Store `candidate` if the stored settings, migrated as [`Self::load`]
    /// migrates them, still have revision `base`; otherwise answer a stale
    /// revision. The check and the write are one transaction, and the
    /// check touches no file.
    fn commit(&self, base: &str, candidate: LibraryManagement) -> Result<(), SettingsError> {
        self.store
            .update_blocking::<LibraryManagement, SettingsError, _>(
                DurableLane::Foreground,
                |stored| {
                    if settings_revision(&migrated(&stored)?) != base {
                        return Err(SettingsError::StaleRevision {
                            message: STALE_SETTINGS.to_owned(),
                        });
                    }
                    Ok(candidate)
                },
            )
            .map(|_| ())
            .map_err(|error| match error {
                UpdateError::Rejected(error) => error,
                UpdateError::Config(error) => self.config(error),
            })
    }

    fn require_current(
        &self,
        settings: &LibraryManagement,
        expected: &str,
    ) -> Result<String, SettingsError> {
        let current = settings_revision(settings);
        if current != expected {
            return Err(SettingsError::StaleRevision {
                message: STALE_SETTINGS.to_owned(),
            });
        }
        Ok(current)
    }

    fn response(settings: LibraryManagement) -> LibraryManagementSettingsResponse {
        LibraryManagementSettingsResponse {
            settings_revision: settings_revision(&settings),
            settings,
            managed_fields: managed_field_catalog(),
            recycle_bin_warning: None,
            settings_unreadable: false,
            organize_job_id: None,
            presets: builtin_preset_catalog(),
        }
    }

    /// True when the stored row does not decode. Removals, upgrades and
    /// automatic work wait on it, so the page serves [`Self::seeded`]
    /// instead of refusing and a save replaces the row.
    fn unreadable(&self) -> Result<bool, SettingsError> {
        match self.store.get::<LibraryManagement>() {
            Ok(_) => Ok(false),
            Err(droppedneedle_kernel::runtime_config::ConfigError::SectionDecode {
                reason,
                ..
            }) => {
                tracing::warn!(%reason, "the stored Library Management settings cannot be read");
                Ok(true)
            }
            Err(other) => Err(self.config(other)),
        }
    }

    /// What a first read would seed, stored nowhere: the base of the repair
    /// view and of the save that replaces an unreadable row. A retention
    /// the row still holds in range stays, so that save cannot shorten it
    /// and delete bin copies early.
    fn seeded(&self) -> Result<LibraryManagement, SettingsError> {
        let defaults = LibraryManagement::default();
        let recycle_retention_days = self
            .store
            .stored_field("library_management", "recycle_retention_days")
            .and_then(|days| days.as_i64())
            .filter(|days| (1..=3650).contains(days))
            .unwrap_or(defaults.recycle_retention_days);
        migrated(&LibraryManagement {
            recycle_retention_days,
            ..defaults
        })
    }

    /// Normalize a candidate against the current settings: recompute
    /// revisions, carry, auto-repin (on Harmless/Narrowing drift), or clear
    /// activation pins (never trusted from the client), then validate.
    fn normalized_candidate(
        &self,
        current: &LibraryManagement,
        proposed: LibraryManagement,
    ) -> Result<LibraryManagement, SettingsError> {
        let mut candidate = proposed;
        candidate.preset_catalog_version = current.preset_catalog_version;
        let normalized_lib = self
            .library()
            .ok()
            .and_then(|lib| crate::policy::normalize(&lib).ok());
        let root_policy_revisions: Option<BTreeMap<String, String>> =
            normalized_lib.as_ref().map(|normalized| {
                normalized
                    .library_roots
                    .iter()
                    .map(|root| (root.id.clone(), crate::policy::root_revision(root)))
                    .collect()
            });
        let global_policy_revision: Option<String> =
            normalized_lib.as_ref().map(crate::policy::revision);
        migration_carry_with_roots(
            current,
            &mut candidate,
            &current.default_profile_id,
            root_policy_revisions.as_ref(),
            global_policy_revision.as_deref(),
        )?;
        normalize_changes(&mut candidate, current)?;
        validate_preset_provenance(current, &candidate)?;
        Ok(candidate)
    }

    /// The settings plus their revision.
    pub fn get_settings(&self) -> Result<LibraryManagementSettingsResponse, SettingsError> {
        if self.unreadable()? {
            return Ok(LibraryManagementSettingsResponse {
                settings_unreadable: true,
                ..Self::response(self.seeded()?)
            });
        }
        self.load().map(Self::response)
    }

    /// Classify a candidate without saving. `stale` reports whether the
    /// caller's revision is behind; the verdict is computed either way.
    pub fn preview_impact(
        &self,
        proposed: LibraryManagement,
        expected_settings_revision: Option<&str>,
    ) -> Result<ChangeImpact, SettingsError> {
        let current = self.load()?;
        let mut candidate = self.normalized_candidate(&current, proposed)?;
        let library = self.library()?;
        validate_root_assignments(&candidate, &current, &library)?;
        // Judged as a save would be: the assignments of removed folders
        // are left out of both sides, so they never ask for a dry run.
        // Nothing is stored; the stored revision stays the one reported.
        let mut stored = current.clone();
        drop_gone_root_assignments(&mut stored, &current, &library);
        drop_gone_root_assignments(&mut candidate, &current, &library);
        let mut impact = classify(&stored, &candidate, None);
        impact.current_settings_revision = settings_revision(&current);
        impact.stale = expected_settings_revision
            .is_some_and(|expected| expected != impact.current_settings_revision);
        Ok(impact)
    }

    /// Classify per-root automatic write-scope drift for an unsaved candidate
    /// without probing library folders on disk or saving anything.
    pub fn classify_drift(
        &self,
        proposed: LibraryManagement,
        expected_settings_revision: Option<&str>,
    ) -> Result<LibraryManagementDriftResponse, SettingsError> {
        let current = if self.unreadable()? {
            self.seeded()?
        } else {
            self.load()?
        };
        let mut candidate = self.normalized_candidate(&current, proposed)?;
        let library = self.library()?;
        let mut stored = current.clone();
        drop_gone_root_assignments(&mut stored, &current, &library);
        drop_gone_root_assignments(&mut candidate, &current, &library);
        let roots = classify_roots_drift(&stored, &candidate);
        let widened_root_ids = roots
            .iter()
            .filter(|entry| {
                entry.drift == DriftKind::Widening
                    && active_automatic(
                        candidate
                            .root_assignments
                            .iter()
                            .find(|assignment| assignment.root_id == entry.root_id),
                    )
            })
            .map(|entry| entry.root_id.clone())
            .collect();
        let current_settings_revision = settings_revision(&current);
        let stale = expected_settings_revision
            .is_some_and(|expected| expected != current_settings_revision);
        Ok(LibraryManagementDriftResponse {
            current_settings_revision,
            stale,
            widened_root_ids,
            roots,
        })
    }

    /// Save a full candidate under CAS. A change that gives an automatic
    /// root new write scope needs a current confirmed dry run for that
    /// root, or the save is refused.
    pub fn save_settings(
        &self,
        proposed: LibraryManagement,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagementSettingsResponse, SettingsError> {
        if self.unreadable()? {
            return self.replace_unreadable(proposed, expected_settings_revision);
        }
        self.save_locked(proposed, expected_settings_revision)
    }

    /// Replace a row that does not decode with `proposed`, checked against
    /// the seeded view the page showed. The compare-and-swap decodes the
    /// stored row, so this write goes straight to the store.
    fn replace_unreadable(
        &self,
        proposed: LibraryManagement,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagementSettingsResponse, SettingsError> {
        let seeded = self.seeded()?;
        let revision = self.require_current(&seeded, expected_settings_revision)?;
        let candidate = self.normalized_candidate(&seeded, proposed)?;
        self.check_candidate(&seeded, &revision, &candidate, &self.library()?)?;
        self.store
            .save_blocking(candidate.clone())
            .map_err(|error| self.config(error))?;
        self.wake_blocked_previews();
        tracing::info!("the unreadable Library Management settings were replaced by a save");
        Ok(Self::response(candidate))
    }

    fn save_locked(
        &self,
        proposed: LibraryManagement,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagementSettingsResponse, SettingsError> {
        let current = self.load()?;
        let current_revision = self.require_current(&current, expected_settings_revision)?;
        let candidate = self.normalized_candidate(&current, proposed)?;
        self.save_candidate(&current, &current_revision, candidate)
    }

    /// Normalize proposed settings for an activation dry run of one
    /// library folder, without saving them: the folder must be enabled
    /// with at least one automatic trigger.
    pub fn prepare_activation(
        &self,
        proposed: LibraryManagement,
        root_id: &str,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagement, SettingsError> {
        let current = self.load()?;
        self.require_current(&current, expected_settings_revision)?;
        let candidate = self.normalized_candidate(&current, proposed)?;
        let library = self.library()?;
        validate_root_assignments(&candidate, &current, &library)?;
        if !crate::policy::normalize(&library)?
            .library_roots
            .iter()
            .any(|root| root.id == root_id)
        {
            return Err(invalid(
                "A Library Management assignment references an unknown root.",
            ));
        }
        let assignment = candidate
            .root_assignments
            .iter()
            .find(|assignment| assignment.root_id == root_id);
        if !active_automatic(assignment) {
            return Err(invalid(
                "A dry run needs the library folder turned on with at least one automatic trigger.",
            ));
        }
        Ok(candidate)
    }

    /// Save proposed settings with the dry runs that confirm them: each
    /// proof's pins land on its folder, so the save's activation check
    /// passes for exactly those folders.
    pub fn confirm_activation(
        &self,
        proposed: LibraryManagement,
        expected_settings_revision: &str,
        proofs: &[ActivationProofPins],
    ) -> Result<LibraryManagementSettingsResponse, SettingsError> {
        let current = self.load()?;
        let current_revision = self.require_current(&current, expected_settings_revision)?;
        let mut candidate = self.normalized_candidate(&current, proposed)?;
        for proof in proofs {
            let assignment = candidate
                .root_assignments
                .iter_mut()
                .find(|assignment| assignment.root_id == proof.root_id)
                .ok_or_else(|| {
                    invalid("A dry run names a library folder these settings do not have.")
                })?;
            assignment.activation_profile_revision = Some(proof.profile_revision.clone());
            assignment.activation_naming_policy_revision = Some(proof.naming_revision.clone());
            assignment.activation_policy_revision = Some(proof.policy_revision.clone());
            assignment.activation_settings_revision = Some(current_revision.clone());
            assignment.activation_preview_token = Some(proof.preview_token.clone());
            assignment.activation_preview_hash = Some(proof.preview_hash.clone());
            assignment.activation_confirmed_at = Some(proof.confirmed_at);
            assignment.activation_confirmed_by = proof.confirmed_by.clone();
        }
        self.save_candidate(&current, &current_revision, candidate)
    }

    /// Drop the assignments of removed folders, validate a normalized
    /// candidate, refuse new automatic write scope without a current
    /// confirmed dry run, and save it.
    fn save_candidate(
        &self,
        current: &LibraryManagement,
        current_revision: &str,
        mut candidate: LibraryManagement,
    ) -> Result<LibraryManagementSettingsResponse, SettingsError> {
        let library = self.library()?;
        drop_gone_root_assignments(&mut candidate, current, &library);
        self.check_candidate(current, current_revision, &candidate, &library)?;
        self.commit(current_revision, candidate.clone())?;
        self.wake_blocked_previews();
        Ok(Self::response(candidate))
    }

    /// Wake any automatic albums parked on `PREVIEW_BLOCKED` after a settings
    /// save commits so fixed profile or folder settings take effect promptly.
    fn wake_blocked_previews(&self) {
        let now = self.clock.now_secs();
        let woken = self.db.write_blocking(
            droppedneedle_kernel::db::Lane::Foreground,
            "management.wake_blocked_previews",
            |tx| {
                Ok::<_, droppedneedle_kernel::db::DbError>(crate::management::automatic::wake(
                    tx,
                    Some("PREVIEW_BLOCKED"),
                    now,
                )?)
            },
        );
        match woken {
            Ok(count) if count > 0 => {
                crate::jobs::wake(
                    &crate::scan::watcher::WorkWakeups::from_shared(self.db.topic_wakeups()),
                    crate::jobs::OperationKind::LibraryManagement,
                );
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "blocked automatic previews not woken after settings save");
            }
        }
    }

    /// Refuse a candidate whose folders do not validate, or that gives an
    /// automatic folder new write scope without a current confirmed dry run.
    fn check_candidate(
        &self,
        current: &LibraryManagement,
        current_revision: &str,
        candidate: &LibraryManagement,
        library: &TypedLibrary,
    ) -> Result<(), SettingsError> {
        let policy_revision = validate_root_assignments(candidate, current, library)?;
        let root_revisions: BTreeMap<String, String> = crate::policy::normalize(library)
            .map(|normalized| {
                normalized
                    .library_roots
                    .iter()
                    .map(|root| (root.id.clone(), crate::policy::root_revision(root)))
                    .collect()
            })
            .unwrap_or_default();
        let impact = classify(current, candidate, Some(current_revision));
        if impact.preview_required {
            for root_id in &impact.affected_root_ids {
                let Some(assignment) = candidate
                    .root_assignments
                    .iter()
                    .find(|assignment| &assignment.root_id == root_id)
                else {
                    continue;
                };
                if !active_automatic(Some(assignment)) {
                    continue;
                }
                let root_rev = root_revisions.get(&assignment.root_id).map(String::as_str);
                let confirmed = activation_is_current_for_root(
                    candidate,
                    assignment,
                    root_rev,
                    &policy_revision,
                ) && assignment.activation_settings_revision.as_deref()
                    == Some(current_revision);
                if !confirmed {
                    return Err(SettingsError::ActivationConfirmationRequired {
                        message:
                            "A current Library Management dry run must be confirmed before this \
                                  automatic change can be enabled."
                                .to_owned(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Copy one profile under a new name.
    pub fn copy_profile(
        &self,
        profile_id: &str,
        name: &str,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagementProfileMutationResponse, SettingsError> {
        let settings = self.load()?;
        let source = find_profile(&settings, profile_id)?.clone();
        let description = source.description.clone();
        self.copy_locked(
            settings,
            source,
            name,
            &description,
            expected_settings_revision,
        )
    }

    fn copy_locked(
        &self,
        mut settings: LibraryManagement,
        source: LibraryManagementProfile,
        name: &str,
        description: &str,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagementProfileMutationResponse, SettingsError> {
        let mut copied = source;
        copied.id = Uuid::new_v4().to_string();
        copied.name = name.to_owned();
        copied.description = description.to_owned();
        copied.preset_origin = None;
        copied.preset_version = None;
        copied.revision = String::new();
        let copied_id = copied.id.clone();
        settings.profiles.push(copied);
        let saved = self.save_locked(settings, expected_settings_revision)?;
        mutation_response(saved, &copied_id)
    }

    /// Delete one custom profile that is neither the default nor assigned
    /// to a root. Scripts only it used go with it; preset scripts stay.
    pub fn delete_profile(
        &self,
        profile_id: &str,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagementSettingsResponse, SettingsError> {
        let mut settings = self.load()?;
        let deleted = find_profile(&settings, profile_id)?.clone();
        if deleted.preset_origin.is_some() {
            return Err(invalid(
                "Built-in Library Management presets cannot be deleted.",
            ));
        }
        if settings.default_profile_id == profile_id {
            return Err(invalid("The default profile cannot be deleted."));
        }
        let library = self.library()?;
        let stored = settings.clone();
        drop_gone_root_assignments(&mut settings, &stored, &library);
        if settings
            .root_assignments
            .iter()
            .any(|assignment| assignment.profile_id.as_deref() == Some(profile_id))
        {
            return Err(invalid(
                "A profile assigned to a library root cannot be deleted.",
            ));
        }
        settings.profiles.retain(|profile| profile.id != profile_id);
        prune_orphaned_scripts(&mut settings, &deleted);
        self.save_locked(settings, expected_settings_revision)
    }

    /// Which groups of a preset-tracking profile differ from the preset.
    pub fn preset_diff(&self, profile_id: &str) -> Result<PresetDiff, SettingsError> {
        Ok(preset_diff(find_profile(&self.load()?, profile_id)?))
    }

    /// Dry-run activation health for the active automatic roots.
    pub fn activation_health(&self) -> Result<ActivationHealth, SettingsError> {
        let settings = self.load()?;
        Ok(activation_health(&settings, &self.library()?))
    }

    /// Export one profile as a share bundle (document plus share code).
    pub fn export_profile(
        &self,
        profile_id: &str,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagementProfileExportResponse, SettingsError> {
        let settings = self.load()?;
        let settings_revision = self.require_current(&settings, expected_settings_revision)?;
        let profile = find_profile(&settings, profile_id)?;
        let bundle =
            export_profile_bundle(profile, &settings.naming_scripts, &settings.tagging_scripts)?;
        Ok(LibraryManagementProfileExportResponse {
            filename: profile_bundle_filename(&profile.name),
            mime_type: PROFILE_BUNDLE_MIME_TYPE.to_owned(),
            document: bundle.document,
            share_code: bundle.share_code,
            bundle_hash: bundle.bundle_hash,
            settings_revision,
        })
    }

    /// Parse a shared profile and show what importing it would add,
    /// without saving. Ids are deterministic so the preview is stable.
    pub fn preview_profile_import(
        &self,
        content: &str,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagementProfileImportPreviewResponse, SettingsError> {
        let settings = self.load()?;
        let settings_revision = self.require_current(&settings, expected_settings_revision)?;
        let parsed = parse_profile_bundle(content)?;
        let preview = preview_materialized_profile(&parsed)?;
        let resolved = resolve_import_names(&preview, &settings)?;
        Ok(LibraryManagementProfileImportPreviewResponse {
            aspects: profile_aspects(&resolved.profile),
            warnings: profile_import_warnings(&resolved.profile),
            profile: resolved.profile,
            bundle_hash: parsed.bundle_hash,
            settings_revision,
            naming_scripts: resolved.naming_scripts,
            tagging_scripts: resolved.tagging_scripts,
        })
    }

    /// Import a shared profile the admin reviewed. The bundle must still
    /// hash to the reviewed hash; names that collide get a suffix and the
    /// profile takes the confirmed name.
    pub fn import_profile(
        &self,
        content: &str,
        reviewed_bundle_hash: &str,
        name: &str,
        expected_settings_revision: &str,
    ) -> Result<LibraryManagementProfileImportResponse, SettingsError> {
        let mut settings = self.load()?;
        self.require_current(&settings, expected_settings_revision)?;
        let parsed = parse_profile_bundle(content)?;
        if parsed.bundle_hash != reviewed_bundle_hash {
            return Err(SettingsError::StaleRevision {
                message: "The shared profile changed after it was reviewed. Review it again."
                    .to_owned(),
            });
        }
        let fresh_ids = |scripts: &[PortableScript]| -> BTreeMap<String, String> {
            scripts
                .iter()
                .map(|script| (script.key.clone(), Uuid::new_v4().to_string()))
                .collect()
        };
        let naming_ids = fresh_ids(&parsed.payload.naming_scripts);
        let tagging_ids = fresh_ids(&parsed.payload.tagging_scripts);
        let profile_id = Uuid::new_v4().to_string();
        let materialized =
            materialize_profile_bundle(&parsed, &profile_id, &naming_ids, &tagging_ids)?;
        let mut resolved = resolve_import_names(&materialized, &settings)?;
        resolved.profile.name = name.to_owned();
        let naming_added: BTreeSet<String> = resolved
            .naming_scripts
            .iter()
            .map(|script| script.id.clone())
            .collect();
        let tagging_added: BTreeSet<String> = resolved
            .tagging_scripts
            .iter()
            .map(|script| script.id.clone())
            .collect();
        settings.profiles.push(resolved.profile);
        settings.naming_scripts.extend(resolved.naming_scripts);
        settings.tagging_scripts.extend(resolved.tagging_scripts);
        let saved = self.save_locked(settings, expected_settings_revision)?;
        Ok(LibraryManagementProfileImportResponse {
            profile: find_profile(&saved.settings, &profile_id)?.clone(),
            settings_revision: saved.settings_revision,
            naming_scripts: saved
                .settings
                .naming_scripts
                .iter()
                .filter(|script| naming_added.contains(&script.id))
                .cloned()
                .collect(),
            tagging_scripts: saved
                .settings
                .tagging_scripts
                .iter()
                .filter(|script| tagging_added.contains(&script.id))
                .cloned()
                .collect(),
        })
    }
}

const MISSING_PROFILE: &str = "The Library Management profile does not exist.";

/// The stored settings as every read sees them: the presets seeded when
/// there are none, else preset-migrated, then normalized. Touches no file.
fn migrated(stored: &LibraryManagement) -> Result<LibraryManagement, SettingsError> {
    let mut settings = if stored.profiles.is_empty() {
        // Seeding keeps a recycle bin and retention moved in before the
        // first read.
        LibraryManagement {
            recycle_bin_path: stored.recycle_bin_path.clone(),
            recycle_retention_days: stored.recycle_retention_days,
            ..initial_settings()
        }
    } else {
        let mut migrated = stored.clone();
        let carried = carry_removed_options(&mut migrated);
        for root_id in carried.repinned {
            tracing::info!(
                root_id = %root_id,
                "kept a folder's Library Management activation across removed options"
            );
        }
        for (root_id, reason) in carried.kept_stale {
            tracing::warn!(
                root_id = %root_id,
                reason,
                "a folder's Library Management activation needs a new dry run: {reason}"
            );
        }
        migrate_presets(&mut migrated);
        drop_unknown_fields(&mut migrated);
        migrated
    };
    normalize_stored(&mut settings).map_err(|error| {
        tracing::error!(?error, "stored library management settings are invalid");
        SettingsError::InvalidInput {
            message: "Library Management settings are invalid.".to_owned(),
        }
    })?;
    Ok(settings)
}

/// Drop field entries no version of DroppedNeedle has named instead of
/// refusing the whole section. The caller saves the result, so this warns
/// once.
fn drop_unknown_fields(settings: &mut LibraryManagement) {
    let mut dropped = Vec::new();
    for profile in &mut settings.profiles {
        profile.metadata.fields.retain(|field| {
            let known = is_field_name(&field.field);
            if !known {
                dropped.push(format!("{}: {}", profile.name, field.field));
            }
            known
        });
    }
    if !dropped.is_empty() {
        tracing::warn!(
            fields = ?dropped,
            "dropped Library Management field entries with unknown names"
        );
    }
}

fn find_profile<'a>(
    settings: &'a LibraryManagement,
    profile_id: &str,
) -> Result<&'a LibraryManagementProfile, SettingsError> {
    settings
        .profiles
        .iter()
        .find(|profile| profile.id == profile_id)
        .ok_or_else(|| invalid(MISSING_PROFILE))
}

/// The field table the profile editor shows: every managed field, then
/// the genre row, which edits the Genres section.
fn managed_field_catalog() -> Vec<ManagedFieldInfo> {
    let row = |name: &str, label: &str, source: Option<&str>, mergeable: bool, clearable: bool| {
        let mut modes = vec![
            FieldMode::Disabled,
            FieldMode::Replace,
            FieldMode::FillMissing,
        ];
        if mergeable {
            modes.push(FieldMode::Merge);
        }
        ManagedFieldInfo {
            name: name.to_owned(),
            label: label.to_owned(),
            source: source.map(str::to_owned),
            mergeable,
            clearable,
            modes,
        }
    };
    MANAGED_FIELDS
        .iter()
        .map(|field| {
            row(
                field.name,
                field.label,
                field.source,
                field.mergeable,
                field.clearable,
            )
        })
        .chain([row(
            "genre",
            "Genre",
            Some("The Genres section"),
            true,
            false,
        )])
        .collect()
}

fn mutation_response(
    saved: LibraryManagementSettingsResponse,
    profile_id: &str,
) -> Result<LibraryManagementProfileMutationResponse, SettingsError> {
    Ok(LibraryManagementProfileMutationResponse {
        profile: find_profile(&saved.settings, profile_id)?.clone(),
        settings_revision: saved.settings_revision,
    })
}

/// Drop the naming and tagging scripts that only the deleted profile
/// used. Scripts still referenced by another profile or a root override,
/// and preset scripts, stay.
fn prune_orphaned_scripts(settings: &mut LibraryManagement, deleted: &LibraryManagementProfile) {
    let naming_refs = |profile: &LibraryManagementProfile| {
        [
            Some(profile.organization.naming_script_id.clone()),
            profile.organization.multi_disc_naming_script_id.clone(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<String>>()
    };
    let candidate_naming: BTreeSet<String> = naming_refs(deleted).into_iter().collect();
    let mut used_naming: BTreeSet<String> =
        settings.profiles.iter().flat_map(naming_refs).collect();
    used_naming.extend(
        settings
            .root_assignments
            .iter()
            .filter_map(|assignment| assignment.overrides.as_ref())
            .flat_map(|overrides| {
                [
                    overrides.naming_script_id.clone(),
                    overrides.multi_disc_naming_script_id.clone(),
                ]
            })
            .flatten(),
    );
    let candidate_tagging: BTreeSet<String> = deleted
        .metadata
        .tagging_script_ids
        .iter()
        .cloned()
        .collect();
    let used_tagging: BTreeSet<String> = settings
        .profiles
        .iter()
        .flat_map(|profile| profile.metadata.tagging_script_ids.iter().cloned())
        .collect();
    settings.naming_scripts.retain(|script| {
        !candidate_naming.contains(&script.id)
            || used_naming.contains(&script.id)
            || script.preset_origin.is_some()
    });
    settings.tagging_scripts.retain(|script| {
        !candidate_tagging.contains(&script.id)
            || used_tagging.contains(&script.id)
            || script.preset_origin.is_some()
    });
}
