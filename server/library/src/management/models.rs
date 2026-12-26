//! Management job types: what a preview selects, what it plans for each
//! file, and what a job looks like to the pages that watch it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::reasons::ItemReason;
use crate::jobs::OperationJob;
use crate::jobs::{ManagementPhase, WorkState};
use crate::publish::planner::PlanItem;
use droppedneedle_kernel::runtime_config::sections::{
    LibraryManagementProfile, LibraryManagementRootOverrides, NamingScript, TaggingScript,
};

/// Most ids one selection may name.
pub const MAX_SELECTION_IDS: usize = 5_000;

/// What a preview covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = ManagementSelectionKind)]
pub enum SelectionKind {
    Roots,
    Artists,
    Albums,
    Tracks,
    Filter,
}

/// Catalog filter for a `filter` selection; empty matches everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = ManagementCatalogFilterBody)]
pub struct CatalogFilter {
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub genre: Option<String>,
    #[serde(default)]
    pub from_year: Option<i64>,
    #[serde(default)]
    pub to_year: Option<i64>,
    #[serde(default)]
    pub artist_ids: Vec<String>,
    #[serde(default)]
    pub album_artist_only: bool,
}

/// A preview's scope: library folders, artists, albums, files, or a
/// catalog filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = ManagementSelectionBody)]
pub struct Selection {
    pub kind: SelectionKind,
    #[serde(default)]
    pub ids: Vec<String>,
    #[serde(default)]
    pub catalog_filter: Option<CatalogFilter>,
}

/// What a job does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobMode {
    /// Plan from a profile; applying turns it into `apply`.
    Preview,
    Apply,
    /// A preview made by automatic management, applied without asking.
    AutomaticApply,
    /// Put an earlier apply back.
    Undo,
    /// Put files back the way they were before they were first managed.
    BaselineRestore,
    /// Retired read-only historical variant (formerly standalone duplicate
    /// resolution). Kept for schema CHECK parity and historical snapshot
    /// decoding; never executed.
    DuplicateResolution,
}

droppedneedle_kernel::spelled!(JobMode {
    Preview => "preview",
    Apply => "apply",
    AutomaticApply => "automatic_apply",
    Undo => "undo",
    BaselineRestore => "baseline_restore",
    DuplicateResolution => "duplicate_resolution",
});

impl JobMode {
    /// Jobs that put files back rather than plan them from a profile.
    /// Their apply skips the profile and match checks: the publish seal
    /// already pins every file.
    pub fn restores(self) -> bool {
        matches!(self, Self::Undo | Self::BaselineRestore)
    }
}

/// Who asked for a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Manual,
    /// Automatic management after a download was imported.
    Acquisition,
    /// Automatic management after a dropped folder was imported.
    DropImport,
    /// Automatic management after a scan found and identified an album.
    ScanDiscovered,
}

droppedneedle_kernel::spelled!(Origin {
    Manual => "manual",
    Acquisition => "acquisition",
    DropImport => "drop_import",
    ScanDiscovered => "scan_discovered",
});

/// How a tag edit is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = ManagementTagEditMode)]
pub enum TagEditMode {
    /// Write the value and keep it as an override, so later runs keep it.
    SaveOverride,
    /// Write the value once; a later run may change it again.
    WriteOnce,
    /// Drop the saved override and write the value the edition gives.
    ResetCanonical,
}

/// Where a tag applies.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
#[schema(as = ManagementTagScope)]
pub enum TagScope {
    /// Every file of the album.
    Album,
    /// One file.
    Track,
}

droppedneedle_kernel::spelled!(TagScope {
    Album => "album",
    Track => "track",
});

/// The shape of a tag's value in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = ManagementTagCardinality)]
pub enum TagCardinality {
    String,
    Integer,
    Boolean,
    OrderedStrings,
}

/// What a saved override does to its tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = ManagementOverrideMode)]
pub enum OverrideMode {
    Replace,
    Preserve,
    Clear,
}

droppedneedle_kernel::spelled!(OverrideMode {
    Replace => "replace",
    Preserve => "preserve",
    Clear => "clear",
});

/// One edited field, with the override it replaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagEditField {
    pub field_name: String,
    /// Album fields apply to every file of the album.
    pub subject_kind: TagScope,
    /// The new values; empty clears the field.
    pub values: Vec<String>,
    pub override_id: Option<String>,
    pub expected_override_row_revision: Option<i64>,
    /// The kept value this edit replaces, as (value JSON, mode), so its
    /// undo can put it back.
    #[serde(default)]
    pub previous: Option<(String, String)>,
}

/// One saved override row captured before an album tag edit overwrites or
/// clears it, so per-album Undo can restore the exact row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedOverrideSnapshot {
    pub id: String,
    pub subject_kind: TagScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_track_id: Option<String>,
    pub field_name: String,
    pub mode: String,
    pub value_json: String,
}

/// Per-album override snapshot captured before applying an album or artist-wide
/// tag edit, so per-album Undo restores only that album's previous album
/// override and any cleared track-level overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumTagEditSnapshot {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub previous_album_overrides: BTreeMap<String, SavedOverrideSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cleared_track_overrides: Vec<SavedOverrideSnapshot>,
}

/// A manual tag edit a preview carries to apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagEditIntent {
    pub local_track_id: String,
    pub local_album_id: String,
    pub mode: TagEditMode,
    pub fields: Vec<TagEditField>,
    /// Per-album override snapshots keyed by `local_album_id` (empty on legacy
    /// single-album tag edits, which fall back to `TagEditField.previous`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub album_snapshots: BTreeMap<String, AlbumTagEditSnapshot>,
}

impl TagEditIntent {
    /// True when two tag-edit intents carry the exact same caller-supplied
    /// parameters (excluding mutable DB snapshot fields such as `override_id`,
    /// `expected_override_row_revision`, and `previous`).
    pub(crate) fn same_caller_edit(&self, other: &Self) -> bool {
        self.local_track_id == other.local_track_id
            && self.local_album_id == other.local_album_id
            && self.mode == other.mode
            && self.fields.len() == other.fields.len()
            && self.fields.iter().zip(&other.fields).all(|(a, b)| {
                let scope_matches = a.subject_kind == b.subject_kind
                    || (self.mode == TagEditMode::ResetCanonical && a.field_name == "genre");
                a.field_name == b.field_name && scope_matches && a.values == b.values
            })
    }
}

/// What to do with a file whose destination is taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = ManagementDuplicateAction)]
pub enum DuplicateAction {
    /// Leave both files where they are.
    KeepExisting,
    /// Put the incoming file at another path next to the existing one.
    KeepIncomingAlternate,
    /// Move the existing file to the recycle bin and put the incoming one
    /// in its place.
    RecycleExistingKeepIncoming,
    /// Move the incoming file to the recycle bin and keep the existing one.
    RecycleIncomingKeepExisting,
}

/// Which albums of a ready preview to apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ApplySelection {
    /// Apply every writable bundle except those listed in `exclude_bundle_ordinals`.
    AllWritable {
        #[serde(default)]
        exclude_bundle_ordinals: Vec<i64>,
    },
    /// Apply only the exact listed writable `bundle_ordinals`.
    SelectedBundles { bundle_ordinals: Vec<i64> },
}

impl Default for ApplySelection {
    fn default() -> Self {
        Self::AllWritable {
            exclude_bundle_ordinals: Vec::new(),
        }
    }
}

impl ApplySelection {
    /// Sort, deduplicate, and enforce [`MAX_SELECTION_IDS`] and non-empty
    /// constraints.
    pub fn normalize(self) -> Result<Self, ManagementError> {
        match self {
            Self::AllWritable {
                mut exclude_bundle_ordinals,
            } => {
                exclude_bundle_ordinals.sort_unstable();
                exclude_bundle_ordinals.dedup();
                if exclude_bundle_ordinals.len() > MAX_SELECTION_IDS {
                    return Err(ManagementError::Invalid(format!(
                        "At most {MAX_SELECTION_IDS} albums can be excluded in one apply."
                    )));
                }
                Ok(Self::AllWritable {
                    exclude_bundle_ordinals,
                })
            }
            Self::SelectedBundles {
                mut bundle_ordinals,
            } => {
                bundle_ordinals.sort_unstable();
                bundle_ordinals.dedup();
                if bundle_ordinals.is_empty() {
                    return Err(ManagementError::Invalid(
                        "Pick at least one album to apply.".to_owned(),
                    ));
                }
                if bundle_ordinals.len() > MAX_SELECTION_IDS {
                    return Err(ManagementError::Invalid(format!(
                        "At most {MAX_SELECTION_IDS} albums can be selected explicitly; use all_writable with exclusions instead."
                    )));
                }
                Ok(Self::SelectedBundles { bundle_ordinals })
            }
        }
    }
}

/// Bucket classification for an album bundle in a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlbumBucket {
    Ready,
    NeedsCall,
    Organized,
}

impl AlbumBucket {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NeedsCall => "needs_call",
            Self::Organized => "organized",
        }
    }
}

/// Risk classification for an album bundle in a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AlbumRiskTier {
    WorthALook,
    Routine,
}

impl AlbumRiskTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorthALook => "worth_a_look",
            Self::Routine => "routine",
        }
    }
}

/// Inline single-album replan action on a ready preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReplanAction {
    /// Re-read live DB identity and files and replan with the pinned profile.
    ReplanCurrentIdentity,
    /// Replan using the album's local file tags (`local:<album_id>`).
    UseLocalTags,
    /// Replan this single bundle allowing overwrite of external edits (emits warning).
    OverrideExternalEdit,
    /// Enable tag-only structural normalization without moving or renaming files.
    NormalizeTags,
    /// Resolve destination path collisions inline on this bundle.
    CollisionResolution {
        action: DuplicateAction,
        #[serde(default)]
        alternate_relative_path: Option<String>,
    },
    /// Exclude this album from apply without marking it blocked.
    SkipAlbum,
}

/// What a job carries besides its selection and profile, stored as the
/// snapshot's `intent_json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobIntent {
    /// Hash of the manual overrides the preview was asked with.
    pub overrides_revision: String,
    pub tag_edit: Option<TagEditIntent>,
    /// For an activation dry run: the library folder it proves.
    pub activation_root_id: Option<String>,
    /// For an edition's tag write: the edition the person saw.
    pub edition: Option<EditionPin>,
    /// A preview of more than one album leaves out the albums already
    /// organized under its pins (see [`super::organized`]).
    pub skip_organized: bool,
    /// True when the preview was asked to fetch uncached online enrichments live.
    pub fetch_online: bool,
    /// Plan only albums previously organized under older rules (excluding
    /// excluded and taken-over albums).
    #[serde(default)]
    pub stale_rules_only: bool,
    /// Per-root policy revisions (`root_id -> policy::root_revision`) for only
    /// the source and destination roots touched by this job.
    pub touched_root_policy_revisions: BTreeMap<String, String>,
    /// Content revision of the pinned tagging scripts in execution order.
    pub tagging_revision: String,
    /// Normalized apply selection recorded when apply began (for idempotency replay).
    pub applied_selection: Option<ApplySelection>,
    /// True for a Direct Organize job that transitions clean bundles directly into apply.
    pub direct_apply: bool,
    /// Optional cap on candidate albums for Direct Organize.
    pub album_limit: Option<usize>,
    /// Optional subset of bundle ordinals requested for an undo job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_bundle_ordinals: Option<Vec<i64>>,
    /// True when the job was created with `profile_id: None` so each folder uses
    /// its own assigned rule set and folder overrides (even when all touched roots
    /// resolved to the same effective profile at creation time).
    #[serde(default)]
    pub use_root_assignments: bool,
    /// Request-level overrides supplied alongside `profile_id: None`, kept so
    /// staleness checks and re-plans re-derive each root's effective profile accurately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_overrides: Option<LibraryManagementRootOverrides>,
    /// True when the original request targeted library folders (`SelectionKind::Roots`),
    /// even after `direct_organize` narrows `selection_json` to `SelectionKind::Albums`,
    /// so post-queue `enabled: false` checks still apply during planning and staleness checks.
    #[serde(default)]
    pub enforce_enabled_roots: bool,
    /// Subset kind (`"failed"` or `"blocked"`) recorded by `replan_subset` so
    /// replaying the same idempotency key across the two endpoints is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replan_subset_kind: Option<String>,
}

/// Mode for undoing an applied management operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UndoMode {
    /// Plan synchronously and start undo immediately when every requested
    /// bundle is clean; otherwise return a needs-review breakdown without
    /// creating a job or consuming the idempotency key.
    #[default]
    Direct,
    /// Create a standard undo preview job awaiting manual confirmation.
    Preview,
}

/// Request to undo an applied management operation.
#[derive(Debug, Clone)]
pub struct UndoRequest {
    pub expected_row_revision: i64,
    pub idempotency_key: String,
    pub mode: UndoMode,
    pub bundle_ordinals: Option<Vec<i64>>,
}

/// One clean album bundle that can be undone directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoCleanBundle {
    pub bundle_ordinal: i64,
    pub local_album_id: String,
    pub album_title: String,
    pub artist_name: Option<String>,
}

/// One blocked album bundle that prevented a clean direct undo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoBlockedBundle {
    pub bundle_ordinal: i64,
    pub local_album_id: String,
    pub album_title: String,
    pub artist_name: Option<String>,
    pub reason_code: String,
    pub reason_detail: String,
}

/// Outcome of an undo request.
#[derive(Debug, Clone)]
pub enum UndoOutcome {
    /// Direct undo was queued and is ready for the management worker.
    Queued {
        job_id: String,
        operation_row_revision: i64,
        bundle_count: usize,
        existing: bool,
    },
    /// Standard undo preview job was created.
    Preview {
        handle: PreviewHandle,
        operation_row_revision: i64,
        bundle_count: usize,
    },
    /// At least one requested bundle is blocked; no job was created and
    /// `idempotency_key` was not consumed.
    NeedsReview {
        clean_bundles: Vec<UndoCleanBundle>,
        blocked_bundles: Vec<UndoBlockedBundle>,
    },
}

/// The edition a tag write was asked for, with the identity revision the
/// person saw. Planning writes nothing to an album whose identity moved
/// on, since a re-made identity starts its revision again at 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditionPin {
    pub local_album_id: String,
    pub release_mbid: String,
    pub identity_revision: i64,
}

/// Whether a planned file will be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Eligibility {
    Eligible,
    /// Will be written, with something worth knowing (a field the format
    /// cannot hold, an unsupported option that is skipped).
    Warning,
    Blocked,
    Stale,
}

droppedneedle_kernel::spelled!(Eligibility {
    Eligible => "eligible",
    Warning => "warning",
    Blocked => "blocked",
    Stale => "stale",
});

impl Eligibility {
    pub fn writes(self) -> bool {
        matches!(self, Self::Eligible | Self::Warning)
    }
}

/// The profile a job runs with, frozen when the preview is made.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinnedProfile {
    pub profile: LibraryManagementProfile,
    pub naming_script: NamingScript,
    pub multi_disc_naming_script: Option<NamingScript>,
    pub tagging_scripts: Vec<TaggingScript>,
    /// The manual overrides the preview was asked with.
    #[serde(default)]
    pub overrides: Option<LibraryManagementRootOverrides>,
    /// Per-root effective pinned profiles when a multi-root run resolves to
    /// different rule sets or folder overrides across roots. Empty when one
    /// effective profile governs the entire run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub root_profiles: BTreeMap<String, PinnedProfile>,
}

impl PinnedProfile {
    /// The effective pinned profile for `root_id`, falling back to `self`
    /// when one profile governs the whole run or `root_id` is not separately mapped.
    pub fn for_root(&self, root_id: &str) -> &Self {
        self.root_profiles.get(root_id).unwrap_or(self)
    }

    /// True when this snapshot carries per-root effective profiles.
    pub fn has_root_profiles(&self) -> bool {
        !self.root_profiles.is_empty()
    }

    /// Every effective pinned profile represented by this snapshot.
    pub fn all_effective(&self) -> Vec<&Self> {
        if self.root_profiles.is_empty() {
            vec![self]
        } else {
            self.root_profiles.values().collect()
        }
    }

    /// True when two single-root pinned profiles resolve to the same effective
    /// profile, naming scripts, tagging scripts, and overrides.
    pub fn same_effective(&self, other: &Self) -> bool {
        self.profile.id == other.profile.id
            && self.profile.revision == other.profile.revision
            && self.naming_script.id == other.naming_script.id
            && self.naming_script.revision == other.naming_script.revision
            && self
                .multi_disc_naming_script
                .as_ref()
                .map(|script| (&script.id, &script.revision))
                == other
                    .multi_disc_naming_script
                    .as_ref()
                    .map(|script| (&script.id, &script.revision))
            && self.tagging_scripts.len() == other.tagging_scripts.len()
            && self
                .tagging_scripts
                .iter()
                .zip(&other.tagging_scripts)
                .all(|(a, b)| a.id == b.id && a.revision == b.revision)
            && self.overrides == other.overrides
    }
}

/// Revisions a preview is pinned to; apply refuses when any moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revisions {
    pub profile: String,
    pub settings: String,
    pub naming: String,
    pub policy: String,
    /// Hash of the manual overrides, so a changed override never applies.
    pub overrides: String,
}

/// One tag field change. Values are JSON so v2 history reads as stored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FieldMutation {
    pub name: String,
    /// `set` or `clear`.
    pub operation: String,
    pub before: serde_json::Value,
    pub after: serde_json::Value,
}

/// One sidecar travelling with its album.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidecarMove {
    pub source_relative_path: String,
    pub destination_relative_path: String,
}

/// What a file's plan changes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemDiff {
    pub field_mutations: Vec<FieldMutation>,
    pub tags_changed: bool,
    pub path_changed: bool,
    pub sidecars: Vec<SidecarMove>,
    /// Files written next to the audio from no source file.
    pub generated: Vec<GeneratedFile>,
    /// Generated files removed by an undo or baseline restore.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_generated: Vec<GeneratedFile>,
    /// The embedded pictures change.
    pub artwork_changed: bool,
    /// Native tags outside the managed fields a scrub removes.
    pub scrubbed_raw_tags: Vec<ScrubbedTag>,
    /// Outside sources this plan has no answer from: a genre source
    /// (`listenbrainz`), `lrclib`, `cover`, `replaygain`, `musicbrainz` or
    /// `acoustid`. One that was asked and did not answer also gives the file a
    /// warning; one a cache-only plan did not ask does not.
    pub deferred_sources: Vec<String>,
}

/// One native tag a scrub removes, with what it held.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrubbedTag {
    pub key: String,
    /// `text`, or `binary` for an ID3 comment, link, private or object
    /// frame (its values then give each frame's size).
    pub value_kind: String,
    pub values: Vec<String>,
    pub value_count: usize,
    pub truncated: bool,
}

/// A file the plan writes from no source (a cover, a lyrics file).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneratedFile {
    /// `artwork` or `lyrics`.
    pub kind: String,
    pub destination_relative_path: String,
}

impl ItemDiff {
    pub fn changes_anything(&self) -> bool {
        self.tags_changed
            || self.path_changed
            || !self.sidecars.is_empty()
            || !self.generated.is_empty()
            || !self.removed_generated.is_empty()
            || self.artwork_changed
    }
}

/// Per-item change counts shared by [`Summary`] and activation preflight.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DiffChangeCounts {
    pub tags_changed: bool,
    pub path_changed: bool,
    pub sidecar_files: usize,
    pub artwork_changed: bool,
    pub lyrics_files: usize,
}

/// Count per-item diff categories across generated and removed outputs.
pub(crate) fn diff_change_counts(diff: &ItemDiff) -> DiffChangeCounts {
    let has_kind = |kind: &str| {
        diff.generated.iter().any(|f| f.kind == kind)
            || diff.removed_generated.iter().any(|f| f.kind == kind)
    };
    let count_kind = |kind: &str| {
        diff.generated.iter().filter(|f| f.kind == kind).count()
            + diff
                .removed_generated
                .iter()
                .filter(|f| f.kind == kind)
                .count()
    };
    DiffChangeCounts {
        tags_changed: diff.tags_changed,
        path_changed: diff.path_changed,
        sidecar_files: diff.sidecars.len(),
        artwork_changed: diff.artwork_changed || has_kind("artwork"),
        lyrics_files: count_kind("lyrics"),
    }
}

/// Facts about a file the pages show next to its plan, and its reason.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemFacts {
    pub audio_format: String,
    pub warnings: Vec<String>,
    pub blockers: Vec<String>,
    pub catalog_track_title: Option<String>,
    pub catalog_artist_name: Option<String>,
    pub catalog_album_title: Option<String>,
    pub catalog_track_number: Option<i64>,
    pub catalog_disc_number: Option<i64>,
    pub reason: Option<ItemReason>,
    /// Actual library-relative path that collided (for example a sidecar path
    /// rather than the audio file's destination).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collision_relative_path: Option<String>,
}

/// One desired field value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesiredField {
    pub name: String,
    pub value: serde_json::Value,
}

/// The tags a file should end up with, plus the publish plan apply runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DesiredDocument {
    pub fields: Vec<DesiredField>,
    /// What apply publishes; `None` when the file is blocked or has
    /// nothing to change.
    pub plan: Option<PlanItem>,
    /// A file to move to the recycle bin just before this one is
    /// published (a duplicate resolution that keeps the new file).
    pub recycle_first: Option<RecycleFirst>,
    /// True when applying this item moves the incoming file itself to the
    /// recycle bin through a publisher removal bundle.
    #[serde(default)]
    pub recycle_incoming: bool,
    /// The cover art the plan embeds or writes, as the pages show it.
    pub artwork: Vec<ArtworkChoice>,
}

/// One piece of cover art a plan writes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtworkChoice {
    /// `embedded_art` or `external_art`.
    pub output_kind: String,
    /// `front`.
    pub image_type: String,
    /// Where it came from (`cover_art_archive`).
    pub source: String,
    pub mime_type: String,
    /// The bytes, in the blob store.
    pub blob_sha256: String,
    pub width: u32,
    pub height: u32,
    pub format: String,
    /// For a cover file: where it goes.
    pub destination_relative_path: Option<String>,
}

/// The file in the way of a duplicate resolution, as the preview saw it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecycleFirst {
    pub root_id: String,
    pub relative_path: String,
    pub sha256: String,
    /// The library track it is, when the catalog lists it.
    pub local_track_id: Option<String>,
}

/// One planned file.
#[derive(Debug, Clone)]
pub struct PlannedItem {
    pub ordinal: i64,
    pub bundle_ordinal: i64,
    pub album_id: String,
    pub artist_id: Option<String>,
    pub album_revision: i64,
    pub track_id: Option<String>,
    pub source_root: String,
    pub source_rel: String,
    pub dest_root: Option<String>,
    pub dest_rel: Option<String>,
    pub eligibility: Eligibility,
    pub estimated_bytes: u64,
    pub fingerprint: String,
    pub desired: DesiredDocument,
    pub diff: ItemDiff,
    pub facts: ItemFacts,
}

impl PlannedItem {
    pub fn reason(&self) -> Option<&ItemReason> {
        self.facts.reason.as_ref()
    }

    pub fn block(&mut self, reason: ItemReason) {
        self.eligibility = Eligibility::Blocked;
        self.facts.blockers.push(reason.message.clone());
        self.facts.reason = Some(reason);
        self.desired.plan = None;
    }
}

/// What a preview counted.
#[derive(Debug, Clone, Default, Serialize, Deserialize, utoipa::ToSchema)]
#[schema(as = ManagementSummaryView)]
pub struct Summary {
    #[serde(default)]
    pub selected_item_count: Option<i64>,
    #[schema(required = true)]
    #[serde(default)]
    pub item_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub bundle_count: i64,
    /// Unfiltered album bundles ready to apply (no blocked/stale items, at least one change).
    #[schema(required = true)]
    #[serde(default)]
    pub ready_bundle_count: i64,
    /// Unfiltered album bundles with at least one blocked or stale item.
    #[schema(required = true)]
    #[serde(default)]
    pub needs_call_bundle_count: i64,
    /// Unfiltered album bundles in the plan that already match rules (no changes).
    #[schema(required = true)]
    #[serde(default)]
    pub organized_bundle_count: i64,
    /// Unfiltered album bundles without blockers that had at least one deferred enrichment source.
    #[schema(required = true)]
    #[serde(default)]
    pub deferred_bundle_count: i64,
    /// Unfiltered album bundles with no changes that had at least one deferred enrichment source.
    #[schema(required = true)]
    #[serde(default)]
    pub deferred_no_change_bundle_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub eligible_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub warning_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub blocked_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub stale_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub no_change_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub tag_change_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub artwork_change_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub path_change_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub sidecar_change_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub lyrics_files_count: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub estimated_temporary_bytes: i64,
    #[schema(required = true)]
    #[serde(default)]
    pub expanded_track_count: i64,
    /// Albums left out because they are already organized.
    #[schema(required = true)]
    #[serde(default)]
    pub organized_album_count: i64,
    /// Files of the albums left out as already organized.
    #[schema(required = true)]
    #[serde(default)]
    pub organized_file_count: i64,
    /// Files per reason code.
    #[schema(required = true)]
    #[serde(default)]
    pub reasons: BTreeMap<String, i64>,
    /// Files per library folder.
    #[schema(required = true)]
    #[serde(default)]
    pub roots: BTreeMap<String, i64>,
    /// Files per audio format.
    #[schema(required = true)]
    #[serde(default)]
    pub formats: BTreeMap<String, i64>,
    #[schema(required = true)]
    #[serde(default)]
    pub deferred_sources: BTreeMap<String, i64>,
    #[schema(required = true)]
    #[serde(default)]
    pub metadata_snapshot_ids: Vec<String>,
}

impl Summary {
    pub fn count(&mut self, item: &PlannedItem) {
        self.apply_delta(item, 1);
    }

    pub fn uncount(&mut self, item: &PlannedItem) {
        self.apply_delta(item, -1);
    }

    fn apply_delta(&mut self, item: &PlannedItem, delta: i64) {
        self.item_count = (self.item_count + delta).max(0);
        match item.eligibility {
            Eligibility::Eligible => self.eligible_count = (self.eligible_count + delta).max(0),
            Eligibility::Warning => self.warning_count = (self.warning_count + delta).max(0),
            Eligibility::Blocked => self.blocked_count = (self.blocked_count + delta).max(0),
            Eligibility::Stale => self.stale_count = (self.stale_count + delta).max(0),
        }
        if item.eligibility.writes() {
            if !item.diff.changes_anything() {
                self.no_change_count = (self.no_change_count + delta).max(0);
            }
            let counts = diff_change_counts(&item.diff);
            if counts.tags_changed {
                self.tag_change_count = (self.tag_change_count + delta).max(0);
            }
            if counts.path_changed {
                self.path_change_count = (self.path_change_count + delta).max(0);
            }
            if counts.sidecar_files > 0 {
                self.sidecar_change_count = (self.sidecar_change_count + delta).max(0);
            }
            if counts.artwork_changed {
                self.artwork_change_count = (self.artwork_change_count + delta).max(0);
            }
            let lyrics = i64::try_from(counts.lyrics_files).unwrap_or(0);
            self.lyrics_files_count = (self.lyrics_files_count + lyrics * delta).max(0);
            let bytes = i64::try_from(item.estimated_bytes).unwrap_or(0);
            self.estimated_temporary_bytes =
                (self.estimated_temporary_bytes + bytes * delta).max(0);
        }
        if let Some(reason) = item.reason() {
            adjust_map_count(&mut self.reasons, &reason.code, delta);
        }
        adjust_map_count(&mut self.roots, &item.source_root, delta);
        adjust_map_count(&mut self.formats, &item.facts.audio_format, delta);
        for source in &item.diff.deferred_sources {
            adjust_map_count(&mut self.deferred_sources, source, delta);
        }
    }
}

fn adjust_map_count(map: &mut BTreeMap<String, i64>, key: &str, delta: i64) {
    let next = map.get(key).copied().unwrap_or(0) + delta;
    if next <= 0 {
        map.remove(key);
    } else {
        map.insert(key.to_owned(), next);
    }
}

/// A management job as the pages read it.
#[derive(Debug, Clone)]
pub struct JobDetail {
    pub job: OperationJob,
    pub mode: String,
    pub origin: String,
    pub phase: ManagementPhase,
    pub profile_id: String,
    pub profile_name: String,
    pub profile_revision: String,
    pub settings_revision: String,
    pub catalog_revision: i64,
    pub target_root_id: Option<String>,
    pub linked_job_id: Option<String>,
    pub selection: serde_json::Value,
    pub summary: Summary,
    /// A preview never applied whose plan items were cleared a day after
    /// it expired; its summary still counts them.
    pub plan_cleared: bool,
    pub preview_created_at: Option<f64>,
    pub expires_at: Option<f64>,
    pub expired: bool,
    pub stale_reasons: Vec<String>,
    pub stale_input_count: i64,
    pub stale_sample_relative_paths: Vec<String>,
    pub ready_for_confirmation: bool,
    pub lease_expires_at: Option<f64>,
    pub heartbeat_at: Option<f64>,
    pub worker_stalled: bool,
    pub undo_available_count: i64,
    /// Files whose undo period has passed.
    pub undo_expired_count: i64,
    /// When the first remaining undo runs out.
    pub undo_expires_at: Option<f64>,
    /// Files of this job with a saved original to restore.
    pub baseline_available_count: i64,
    /// For an activation dry run: the settings revision it proves.
    pub proposed_settings_revision: Option<String>,
    /// True for a manual cache-only preview whose uncached sources Apply looks up.
    pub fills_in_on_apply: bool,
    /// The rescans the apply queued, by media server: their jobs-table
    /// rows.
    pub refresh_jobs: Vec<(super::after_apply::RefreshTarget, i64)>,
}

/// One page of planned files.
#[derive(Debug, Clone)]
pub struct ItemPage {
    pub items: Vec<PlannedItem>,
    pub next_after_ordinal: Option<i64>,
    pub has_more: bool,
}

/// Filters for the album-grouped preview page.
#[derive(Debug, Clone, Default)]
pub struct AlbumFilter {
    pub bucket: Option<AlbumBucket>,
    pub risk: Option<AlbumRiskTier>,
    pub root_id: Option<String>,
    pub change_kind: Option<String>,
    pub search: Option<String>,
}

/// One album bundle in a preview, with display metadata and all of its planned files.
#[derive(Debug, Clone)]
pub struct PlannedAlbum {
    pub bundle_ordinal: i64,
    pub local_album_id: Option<String>,
    pub title: String,
    pub album_artist_name: Option<String>,
    pub year: Option<i64>,
    pub has_cover: bool,
    pub bucket: AlbumBucket,
    pub risk: AlbumRiskTier,
    pub will_fetch_on_apply: Vec<String>,
    pub items: Vec<PlannedItem>,
}

/// One page of album-grouped preview bundles.
#[derive(Debug, Clone)]
pub struct AlbumPage {
    pub albums: Vec<PlannedAlbum>,
    pub next_after_bundle_ordinal: Option<i64>,
    pub has_more: bool,
}

/// Classify a bundle's bucket from its planned items.
pub fn classify_album_bucket(items: &[PlannedItem]) -> AlbumBucket {
    if items
        .iter()
        .any(|item| matches!(item.eligibility, Eligibility::Blocked | Eligibility::Stale))
    {
        return AlbumBucket::NeedsCall;
    }
    let has_writing = items.iter().any(|item| {
        item.eligibility.writes() && (item.diff.changes_anything() || item.desired.recycle_incoming)
    });
    if has_writing {
        AlbumBucket::Ready
    } else {
        AlbumBucket::Organized
    }
}

/// Classify a bundle's risk tier from its planned items (mirrors `ITEM_WORTH_A_LOOK` in SQL).
pub fn classify_album_risk(items: &[PlannedItem]) -> AlbumRiskTier {
    let worth_a_look = items.iter().any(|item| {
        matches!(
            item.eligibility,
            Eligibility::Blocked | Eligibility::Stale | Eligibility::Warning
        ) || item
            .dest_root
            .as_deref()
            .is_some_and(|dest| dest != item.source_root)
            || !item.diff.scrubbed_raw_tags.is_empty()
            || item
                .desired
                .plan
                .as_ref()
                .is_some_and(|plan| plan.outputs.iter().any(|out| out.replaces.is_some()))
            || item
                .diff
                .field_mutations
                .iter()
                .any(|m| matches!(m.name.as_str(), "artist" | "album_artist" | "album"))
    });
    if worth_a_look {
        AlbumRiskTier::WorthALook
    } else {
        AlbumRiskTier::Routine
    }
}

/// Deduplicated sorted union of `deferred_sources` across all items in a bundle.
pub fn album_will_fetch_on_apply(items: &[PlannedItem]) -> Vec<String> {
    let mut sources: Vec<String> = items
        .iter()
        .flat_map(|item| item.diff.deferred_sources.iter().cloned())
        .collect();
    sources.sort();
    sources.dedup();
    sources
}

/// Filters for the planned-file page.
#[derive(Debug, Clone, Default)]
pub struct ItemFilter {
    pub eligibility: Option<Eligibility>,
    pub reason_code: Option<String>,
    pub root_id: Option<String>,
    pub album_id: Option<String>,
    /// Files on albums by or credited to this local artist.
    pub artist_id: Option<String>,
    pub audio_format: Option<String>,
    /// `tags`, `path`, `sidecars`, `artwork`, or `no_change`.
    pub change_kind: Option<String>,
    /// Only the files that change, or only the others; none lists all.
    pub scope: Option<ItemScope>,
}

/// Which planned files a list shows, by whether they change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ItemScope {
    /// Files that will be written and whose plan changes something.
    Changing,
    /// Files with nothing to change, and blocked or stale files.
    NotChanging,
}

impl ItemScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Changing => "changing",
            Self::NotChanging => "not_changing",
        }
    }
}

/// Where one planned file's write is after apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResultState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
    /// No write was planned for it.
    NotScheduled,
}

impl From<WorkState> for ResultState {
    fn from(state: WorkState) -> Self {
        match state {
            WorkState::Pending => Self::Pending,
            WorkState::Running => Self::Running,
            WorkState::Succeeded => Self::Succeeded,
            WorkState::Failed => Self::Failed,
            WorkState::Skipped => Self::Skipped,
        }
    }
}

/// One file's result after apply.
#[derive(Debug, Clone)]
pub struct ResultItem {
    pub plan: PlannedItem,
    pub work_state: ResultState,
    pub failure: Option<ItemReason>,
    pub result: serde_json::Value,
    pub journal_states: Vec<String>,
}

/// One page of results.
#[derive(Debug, Clone)]
pub struct ResultPage {
    pub items: Vec<ResultItem>,
    pub next_after_ordinal: Option<i64>,
    pub has_more: bool,
}

/// One history row.
#[derive(Debug, Clone)]
pub struct HistoryItem {
    pub job: OperationJob,
    pub mode: String,
    pub origin: String,
    pub phase: ManagementPhase,
    pub profile_id: String,
    pub profile_name: String,
    pub profile_revision: String,
    pub target_root_id: Option<String>,
    pub activation_preview: bool,
    pub selection: serde_json::Value,
    pub summary: Summary,
    pub expires_at: Option<f64>,
    pub undo_available_count: i64,
    pub undo_expires_at: Option<f64>,
}

/// History filters.
#[derive(Debug, Clone, Default)]
pub struct HistoryFilter {
    pub limit: i64,
    pub cursor: Option<(f64, String)>,
    pub origin: Option<String>,
    pub profile_id: Option<String>,
    pub root_id: Option<String>,
    pub state: Option<String>,
    pub mode: Option<String>,
    pub created_from: Option<f64>,
    pub created_to: Option<f64>,
}

/// A newly made (or replayed) preview and the token that applies it.
#[derive(Debug, Clone)]
pub struct PreviewHandle {
    pub job_id: String,
    pub preview_token: String,
    pub created_at: f64,
    pub expires_at: f64,
    pub existing: bool,
}

/// Why a management request was refused.
#[derive(Debug, thiserror::Error)]
pub enum ManagementError {
    #[error("{0}")]
    NotFound(&'static str),
    #[error("{0}")]
    Invalid(String),
    /// Valid request against state that moved or does not allow it.
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Forbidden(&'static str),
    /// A request that cannot be acted on as sent, with its own code (400).
    #[error("{}", .0.message)]
    Refused(crate::reasons::Reason),
    #[error("store: {0}")]
    Store(String),
    /// The database was too busy to answer, or is shutting down.
    #[error("busy: {0}")]
    Busy(String),
    /// No recycle bin is known while a setting cannot be read or the
    /// configured bin cannot be reached: the work waits, as on a busy
    /// database. The bins' source logs this once per cause, so a wait on
    /// it is not logged again. The reason says why.
    #[error("{}", .0.message)]
    BinsUnknown(crate::reasons::Reason),
}

impl From<droppedneedle_kernel::db::DbError> for ManagementError {
    fn from(error: droppedneedle_kernel::db::DbError) -> Self {
        use droppedneedle_kernel::db::DbError;
        match error {
            DbError::Busy { .. } | DbError::TxTimeout { .. } | DbError::LaneClosed => {
                Self::Busy(error.to_string())
            }
            other => Self::Store(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for ManagementError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Store(error.to_string())
    }
}

impl From<serde_json::Error> for ManagementError {
    fn from(error: serde_json::Error) -> Self {
        Self::Store(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lyrics_only_item(generated: bool) -> PlannedItem {
        let mut diff = ItemDiff::default();
        let entry = GeneratedFile {
            kind: "lyrics".to_owned(),
            destination_relative_path: "Artist/Album/01 Song.lrc".to_owned(),
        };
        if generated {
            diff.generated.push(entry);
        } else {
            diff.removed_generated.push(entry);
        }
        PlannedItem {
            ordinal: 0,
            bundle_ordinal: 0,
            album_id: "alb-1".to_owned(),
            artist_id: None,
            album_revision: 1,
            track_id: Some("trk-1".to_owned()),
            source_root: "music".to_owned(),
            source_rel: "Artist/Album/01 Song.flac".to_owned(),
            dest_root: Some("music".to_owned()),
            dest_rel: Some("Artist/Album/01 Song.flac".to_owned()),
            eligibility: Eligibility::Eligible,
            estimated_bytes: 0,
            fingerprint: "sha".to_owned(),
            desired: DesiredDocument::default(),
            diff,
            facts: ItemFacts {
                audio_format: "flac".to_owned(),
                ..ItemFacts::default()
            },
        }
    }

    #[test]
    fn summary_counts_lyrics_files_and_deserializes_legacy_json() {
        let mut summary = Summary::default();
        let gen_item = lyrics_only_item(true);
        let rem_item = lyrics_only_item(false);

        summary.count(&gen_item);
        let encoded = serde_json::to_value(&summary).expect("serialize summary");
        assert_eq!(encoded["lyrics_files_count"], serde_json::json!(1));
        assert_eq!(summary.no_change_count, 0);

        summary.count(&rem_item);
        let encoded = serde_json::to_value(&summary).expect("serialize summary");
        assert_eq!(encoded["lyrics_files_count"], serde_json::json!(2));

        summary.uncount(&gen_item);
        summary.uncount(&rem_item);
        let encoded = serde_json::to_value(&summary).expect("serialize summary");
        assert_eq!(encoded["lyrics_files_count"], serde_json::json!(0));

        // Legacy summary_json rows persisted without `lyrics_files_count` must deserialize to 0.
        let legacy: Summary =
            serde_json::from_str(r#"{"item_count":3,"tag_change_count":1}"#).expect("legacy deser");
        let legacy_json = serde_json::to_value(&legacy).expect("serialize legacy");
        assert_eq!(legacy_json["lyrics_files_count"], serde_json::json!(0));
    }
}
