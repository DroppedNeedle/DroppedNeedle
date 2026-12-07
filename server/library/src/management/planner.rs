//! Plan one album: decide, file by file, what its tags and path should
//! be, and give every file that is left alone one reason.
//!
//! Planning only reads. It pins what apply needs (source bytes, identity,
//! the exact tags to write, the destination) so apply can refuse anything
//! that moved underneath. An album is all or nothing: when one file is
//! blocked, the others wait with a reason saying so.

use crate::identity::ReleaseIdentity;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use droppedneedle_kernel::beneath::{RootLinks, open_file_beneath};
use rusqlite::{Connection, OptionalExtension as _, params};

use super::models::{
    ArtworkChoice, DesiredDocument, DesiredField, EditionPin, Eligibility, FieldMutation, ItemDiff,
    ItemFacts, ManagementError, PinnedProfile, PlannedItem, SidecarMove, TagEditField,
    TagEditIntent, TagEditMode, TagScope,
};
use super::profile::{self, CompiledScripts, NamingFacts};
use super::reasons::{self, ItemReason};
use super::script;
use super::selection::{AlbumScope, CatalogTrack};
use super::service::ManagementParts;
use super::{automatic, takeover};
use crate::matching::model::{Release, ReleaseTrack};
use crate::publish::planner::{
    Capability, CollisionGate, DiskPreflight, FileFingerprint, OutputKind, PlanBundle, PlanItem,
    PlanKind, STAGED_HEADROOM_BYTES,
};
use crate::publish::snapshots::sha256_hex;
use crate::publish::{MAX_PLAN_SUBJECTS, PublishError, Sandbox, collision_key};
use crate::scan::models::EffectivePolicy;
use crate::scan::roots::RootRegistry;
use crate::scan::sqlite_store::holds_new_files;
use crate::tags::{self, TagField, TrackFile};
use droppedneedle_kernel::db::Lane;

/// Why an album's match keeps its files from being managed, if it does.
/// Only "no row" means confirmed; a read failure refuses, so an unsure
/// album's files are never changed by accident.
pub(crate) fn match_gate(
    conn: &Connection,
    album_id: &str,
    manage_unconfirmed: bool,
) -> rusqlite::Result<Option<ItemReason>> {
    if manage_unconfirmed {
        return Ok(None);
    }
    let state = conn
        .query_row(
            crate::management::sql::MATCH_GATE.text(),
            params![album_id],
            crate::management::sql::MatchGate::read,
        )
        .optional()?
        .map(|row| (row.state, row.reason_code));
    Ok(match state {
        Some((_, code)) if code.starts_with("CHOSEN_") => {
            Some(crate::reasons::match_reason(&code).into())
        }
        Some((state, _)) if state == "unconfirmed" => Some(reasons::unconfirmed_match()),
        Some((state, _)) if state == "unmatched" => Some(reasons::unmatched_album()),
        _ => None,
    })
}

/// Whether the album's chosen edition is still being placed. Its queue row
/// stays until the files are placed or the album goes back to automatic
/// choice, and its files are about to move, so nothing may be prepared for
/// them yet.
pub(crate) fn remap_gate(
    conn: &Connection,
    album_id: &str,
) -> rusqlite::Result<Option<ItemReason>> {
    let attempts: Option<i64> = conn
        .query_row(
            crate::management::sql::EDITION_REMAP_ATTEMPTS.text(),
            params![album_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(attempts.map(reasons::edition_remap_pending))
}

/// Whether the file sits where its folder keeps its own tags (the Local
/// metadata policy, from the folder or a path rule). Management never plans
/// its profile's tags or names for an album with such a file, whatever
/// asked for it; a person's own tag edit is the one exception.
pub(crate) fn keeps_own_tags(registry: &RootRegistry, root_id: &str, relative_path: &str) -> bool {
    registry.resolve(root_id).is_some_and(|root| {
        root.policy_for(&root.path.join(relative_path)) == EffectivePolicy::LocalMetadata
    })
}

fn album_keeps_own_tags(ctx: &PlanContext<'_>, tracks: &[CatalogTrack]) -> bool {
    tracks
        .iter()
        .any(|track| keeps_own_tags(ctx.registry, &track.root_id, &track.relative_path))
}

/// Whether management may touch unconfirmed matches, read per call.
pub(crate) fn manage_unconfirmed(parts: &ManagementParts) -> bool {
    parts.settings.editions.manage_unconfirmed()
}

/// Per-file tag overrides an administrator saved (album-wide and for the
/// file), and their revision. A changed override makes apply refuse.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub fields: Vec<(TagField, String, Vec<String>)>,
    pub revision: u64,
}

fn override_values(json: &str) -> Vec<String> {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(serde_json::Value::Array(values)) => values
            .into_iter()
            .map(|value| match value {
                serde_json::Value::String(text) => text,
                other => other.to_string(),
            })
            .collect(),
        Ok(serde_json::Value::Null) | Err(_) => Vec::new(),
        Ok(serde_json::Value::String(text)) => vec![text],
        Ok(other) => vec![other.to_string()],
    }
}

/// Saved overrides for one file.
pub fn overrides(conn: &Connection, album_id: &str, track_id: &str) -> rusqlite::Result<Overrides> {
    let mut statement = conn.prepare_cached(crate::management::sql::OVERRIDES.text())?;
    let rows = statement.query_map(
        params![album_id, track_id],
        crate::management::sql::OverrideRow::read,
    )?;
    let mut fields = Vec::new();
    let mut fingerprint = String::new();
    for row in rows {
        let row = row?;
        fingerprint.push_str(&format!("{}:{};", row.id, row.row_revision));
        if let Some(field) = profile::tag_field(&row.field_name) {
            fields.push((field, row.mode, override_values(&row.value_json)));
        }
    }
    Ok(Overrides {
        fields,
        revision: if fingerprint.is_empty() {
            0
        } else {
            profile::seal_revision(&fingerprint)
        },
    })
}

/// Everything planning needs that is the same for every album.
pub struct PlanContext<'a> {
    pub(crate) parts: &'a ManagementParts,
    pub pinned: &'a PinnedProfile,
    pub scripts: &'a CompiledScripts,
    pub sandbox: &'a Sandbox,
    pub registry: &'a RootRegistry,
    pub target_root: Option<&'a str>,
    pub manage_unconfirmed: bool,
    /// A manual tag edit the preview carries.
    pub tag_edit: Option<&'a TagEditIntent>,
    /// The job planning, which owns the generated files it stores.
    pub job_id: &'a str,
    /// When loudness measuring stops for the whole run (see
    /// [`RUN_ANALYSIS_BUDGET`]).
    pub analysis_until: std::time::Instant,
    /// The preview covers more than one album. Such a preview never
    /// rewrites an album the app stepped back from: a folder, an artist
    /// or a "select all" in a list did not name that album.
    pub wide: bool,
    /// True for an activation dry run previewing proposed automatic folder
    /// settings: obeys `profile.identity.unmatched_albums` instead of treating
    /// the preview as an explicit manual local-tags run.
    pub activation_dry_run: bool,
    /// Whether planning uses local caches only or fetches uncached enrichments live.
    pub enrichment_mode: super::enrich::PlanEnrichmentMode,
    /// When `false`, planning performs zero DB or blob writes (skips
    /// `link_album_artists`, `blobs.keep`, and `graft_extras`).
    pub persist_side_effects: bool,
    /// When `false` (stateless `activation_preflight` and `preview_sample`),
    /// skips full-file SHA-256 hashing of source audio and sidecar files while
    /// still proving regular symlink-free files and reading their byte sizes.
    pub hash_source_files: bool,
    /// When `true` alongside `hash_source_files`, reuses cached `written_sha256`
    /// for unchanged managed tracks and pins exact [`FileStat`] instead of
    /// reading audio bytes for never-managed tracks (deferring full hashing to
    /// apply, no-change recording, or collision checks).
    pub defer_unmanaged_hash: bool,
    /// When `true`, plan directly from the album's local tags (`local:<album_id>`)
    /// even if a match or match flag exists (used by inline `UseLocalTags` replan).
    pub force_local_tags: bool,
    /// Blob SHAs already persisted and ref-counted for `job_id`, so identical
    /// cover blobs across tracks/albums open at most one write transaction per job.
    pub persisted_blobs: std::sync::Mutex<HashSet<String>>,
}

/// Per-album cache holding one header-only [`tags::save::InspectedFile`] and
/// its parsed [`crate::publish::TagDocument`] per track so ReplayGain,
/// AcoustID, tag planning, `tags_kept`, and `check_file_writable` never read
/// a track more than once.
#[derive(Default)]
pub(crate) struct TrackInspectionCache {
    entries: HashMap<String, CachedTrack>,
}

struct CachedTrack {
    inspected: Result<tags::save::InspectedFile, String>,
    document: Option<Result<crate::publish::TagDocument, String>>,
}

impl TrackInspectionCache {
    fn ensure(
        &mut self,
        track_id: &str,
        file: TrackFile<'_>,
        check_healing: bool,
    ) -> &mut CachedTrack {
        self.entries
            .entry(track_id.to_owned())
            .or_insert_with(|| CachedTrack {
                inspected: tags::save::inspect_file(file, check_healing)
                    .map_err(|error| error.to_string()),
                document: None,
            })
    }

    fn inspected(
        &mut self,
        track_id: &str,
        file: TrackFile<'_>,
        check_healing: bool,
    ) -> Result<&tags::save::InspectedFile, &str> {
        self.ensure(track_id, file, check_healing)
            .inspected
            .as_ref()
            .map_err(String::as_str)
    }

    fn document(
        &mut self,
        track_id: &str,
        file: TrackFile<'_>,
        check_healing: bool,
    ) -> Result<&crate::publish::TagDocument, &str> {
        let entry = self.ensure(track_id, file, check_healing);
        let inspected = &entry.inspected;
        entry
            .document
            .get_or_insert_with(|| match inspected {
                Ok(inspected) => inspected
                    .field_document()
                    .map(crate::publish::staging::document_from_fields)
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error.clone()),
            })
            .as_ref()
            .map_err(String::as_str)
    }
}

/// Embedded front cover rendered once per album so every track shares the
/// resized image bytes and SHA-256 instead of re-encoding per track.
pub(crate) enum PreparedCover {
    None,
    Unreadable,
    Ready {
        rendered: super::enrich::RenderedCover,
        sha256: String,
    },
}

pub(crate) fn prepare_embedded_cover_for(
    art: &droppedneedle_kernel::runtime_config::sections::ArtworkManagementSettings,
    cover: Option<&super::enrich::Cover>,
) -> PreparedCover {
    if !art.embedded_enabled {
        return PreparedCover::None;
    }
    let Some(cover) = cover else {
        return PreparedCover::None;
    };
    match super::enrich::render_cover(&cover.bytes, art.embedded_maximum_size, art.embedded_format)
    {
        Some(rendered) => {
            let sha256 = sha256_hex(&rendered.bytes);
            PreparedCover::Ready { rendered, sha256 }
        }
        None => PreparedCover::Unreadable,
    }
}

fn prepare_embedded_cover(
    ctx: &PlanContext<'_>,
    extras: &super::enrich::AlbumExtras,
) -> PreparedCover {
    prepare_embedded_cover_for(&ctx.pinned.profile.artwork, extras.cover.as_ref())
}

/// Most time one run spends measuring loudness, over all its albums.
/// Albums past it keep their ReplayGain and say so.
pub const RUN_ANALYSIS_BUDGET: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// A file's overrides with a pending tag edit on top: a reset drops the
/// saved override so the edition's value comes back, and a written value
/// counts as an override for this run. The revision stays the saved one,
/// so apply still refuses when someone changed the overrides meanwhile.
pub fn with_tag_edit(saved: Overrides, edit: &TagEditIntent, track_id: &str) -> Overrides {
    let active: Vec<&TagEditField> = edit
        .fields
        .iter()
        .filter(|field| field.subject_kind == TagScope::Album || edit.local_track_id == track_id)
        .collect();
    if active.is_empty() {
        return saved;
    }
    let names: HashSet<&str> = active
        .iter()
        .map(|field| field.field_name.as_str())
        .collect();
    let mut fields: Vec<(TagField, String, Vec<String>)> = saved
        .fields
        .into_iter()
        .filter(|(field, _, _)| !names.contains(field.name()))
        .collect();
    if edit.mode != TagEditMode::ResetCanonical {
        for field in active {
            if let Some(tag) = profile::tag_field(&field.field_name) {
                let mode = if field.values.is_empty() {
                    "clear"
                } else {
                    "replace"
                };
                fields.push((tag, mode.to_owned(), field.values.clone()));
            }
        }
    }
    Overrides {
        fields,
        revision: saved.revision,
    }
}

/// What an album's own state says before any file is read.
enum AlbumState {
    Blocked(ItemReason),
    Ready {
        release: Box<Release>,
        release_mbid: String,
        release_group_mbid: String,
        album_identity_revision: u64,
        /// An accepted exact release nobody marked as looking wrong, with
        /// a profile that uses the edition's archive cover.
        exact: bool,
    },
}

/// Whether the album's match is an accepted exact release the archive's
/// cover for that edition may stand in for: no unconfirmed or unmatched
/// row and no chosen-but-unplaced reason, whatever "manage unconfirmed"
/// allows, and nobody marked it as looking wrong.
pub(crate) fn edition_gate(conn: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    if match_gate(conn, album_id, false)?.is_some() {
        return Ok(false);
    }
    let looks_wrong: bool = conn.query_row(
        crate::management::sql::LOOKS_WRONG.text(),
        params![album_id],
        |row| row.get(0),
    )?;
    Ok(!looks_wrong)
}

/// Whether the profile replaces covers with the edition's archive cover:
/// whenever embedded or external artwork is on and the profile opts in.
pub(crate) fn uses_edition_cover(
    profile: &droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) -> bool {
    (profile.artwork.embedded_enabled || profile.artwork.external_enabled)
        && profile.artwork.use_edition_cover
}

/// Why an edition's tag write leaves the album alone: its identity is no
/// longer the edition the person asked for.
fn edition_changed() -> ItemReason {
    ItemReason {
        code: "EDITION_CHANGED".to_owned(),
        message: "This album's edition changed after these tags were asked for.".to_owned(),
        action: "Open the album's edition again and preview its tags.".to_owned(),
    }
}

/// Why an edition's tag write leaves the album alone: someone, or the app,
/// stepped back from it after the write was asked for.
fn edition_held() -> ItemReason {
    ItemReason {
        code: "EDITION_TAGS_HELD".to_owned(),
        message: "This album is left unmanaged, so its files keep their tags.".to_owned(),
        action: "Choose \"Manage it again\" on the album page first.".to_owned(),
    }
}

/// Whether the album is left unmanaged, by a person or by the app.
fn left_unmanaged(conn: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    let excluded = conn
        .query_row(
            crate::management::sql::AUTOMATIC_GATE.text(),
            params![album_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    Ok(excluded || takeover::is_marked(conn, album_id)?)
}

fn album_state(
    ctx: &PlanContext<'_>,
    album_id: &str,
    person: bool,
    edition: Option<&EditionPin>,
) -> Result<AlbumState, ManagementError> {
    let store = &ctx.parts.identify_store;
    let db = &ctx.parts.db;
    if person
        && let Some(reason) = db
            .read_blocking("management.remap_gate", |conn| {
                Ok::<_, ManagementError>(remap_gate(conn, album_id)?)
            })
            .map_err(|error| {
                tracing::error!(%error, album = album_id, "edition remap state unreadable; management refused");
                error
            })?
    {
        return Ok(AlbumState::Blocked(reason));
    }
    if ctx.wide
        && db.read_blocking("management.is_marked", |conn| {
            Ok::<_, ManagementError>(takeover::is_marked(conn, album_id)?)
        })?
    {
        return Ok(AlbumState::Blocked(reasons::taken_over()));
    }
    if ctx.wide
        && db.read_blocking("management.holds_new_files", |conn| {
            Ok::<_, ManagementError>(holds_new_files(conn, album_id)?)
        })?
    {
        return Ok(AlbumState::Blocked(automatic::skip_reason(
            automatic::SCAN_HELD_BACK,
        )));
    }
    let is_reset_canonical = ctx
        .tag_edit
        .is_some_and(|edit| edit.mode == TagEditMode::ResetCanonical);
    let allow_local_tag_edit = ctx.tag_edit.is_some() && !is_reset_canonical;
    let allow_local = !is_reset_canonical
        && edition.is_none()
        && (allow_local_tag_edit
            || (person && !ctx.activation_dry_run)
            || ctx.pinned.profile.identity.unmatched_albums
                == droppedneedle_kernel::runtime_config::sections::UnmatchedAlbumsPolicy::LocalTags);
    let local_state =
        |identity_rev: u64, fallback_reason: ItemReason| -> Result<AlbumState, ManagementError> {
            if !allow_local && !ctx.force_local_tags {
                return Ok(AlbumState::Blocked(fallback_reason));
            }
            let release = db.read_blocking("management.local_release", |conn| {
                Ok::<_, ManagementError>(super::custom::local_release(conn, album_id)?)
            })?;
            Ok(match release {
                Some(release) => AlbumState::Ready {
                    release_mbid: release.id.clone(),
                    release: Box::new(release),
                    release_group_mbid: String::new(),
                    album_identity_revision: identity_rev,
                    exact: false,
                },
                None => AlbumState::Blocked(fallback_reason),
            })
        };
    if ctx.force_local_tags {
        let rev = store
            .album_identity(album_id)?
            .map_or(0, |id| id.row_revision);
        return local_state(rev, reasons::identity_not_accepted());
    }
    let Some(identity) = store.album_identity(album_id)? else {
        return local_state(0, reasons::identity_not_accepted());
    };
    if let Some(pin) = edition
        && (pin.local_album_id != album_id
            || identity.release_mbid.as_deref() != Some(pin.release_mbid.as_str())
            || i64::try_from(identity.row_revision).ok() != Some(pin.identity_revision))
    {
        return Ok(AlbumState::Blocked(edition_changed()));
    }
    if edition.is_some()
        && db.read_blocking("management.edition_held", |conn| {
            Ok::<_, ManagementError>(left_unmanaged(conn, album_id)?)
        })?
    {
        return Ok(AlbumState::Blocked(edition_held()));
    }
    let gate = db
        .read_blocking("management.match_gate", |conn| {
            Ok::<_, ManagementError>(match_gate(conn, album_id, ctx.manage_unconfirmed)?)
        })
        .map_err(|error| {
            tracing::error!(%error, album = album_id, "match state unreadable; management refused");
            error
        })?;
    if let Some(reason) = gate {
        if reason.code == "UNMATCHED_ALBUM" && allow_local {
            return local_state(identity.row_revision, reason);
        }
        if !allow_local_tag_edit {
            return Ok(AlbumState::Blocked(reason));
        }
    }
    if identity.release_mbid.is_none()
        && let Some(release_group_mbid) = identity.release_group_mbid.clone()
    {
        // A custom edition plans from its sealed manifest.
        let custom = db.read_blocking("management.custom_edition", |conn| {
            Ok::<_, ManagementError>(super::custom::active(conn, album_id)?)
        })?;
        return match custom {
            Some(release) => Ok(AlbumState::Ready {
                release_mbid: release.id.clone(),
                release: Box::new(release),
                release_group_mbid,
                album_identity_revision: identity.row_revision,
                exact: false,
            }),
            None if allow_local_tag_edit => {
                local_state(identity.row_revision, reasons::release_not_selected())
            }
            None => Ok(AlbumState::Blocked(reasons::release_not_selected())),
        };
    }
    let (Some(release_mbid), Some(release_group_mbid)) = (
        identity.release_mbid.clone(),
        identity.release_group_mbid.clone(),
    ) else {
        return local_state(identity.row_revision, reasons::release_not_selected());
    };
    let Some(release) = store.release(&release_mbid, None)? else {
        if allow_local_tag_edit {
            // Use the synthetic `local:` Release for tag/naming data while
            // keeping the album's real MBIDs so `plan_file` emits the exact
            // `ReleaseIdentity` that `resolve_identity_or_local` expects.
            let local = db.read_blocking("management.local_release", |conn| {
                Ok::<_, ManagementError>(super::custom::local_release(conn, album_id)?)
            })?;
            if let Some(release) = local {
                return Ok(AlbumState::Ready {
                    release: Box::new(release),
                    release_mbid,
                    release_group_mbid,
                    album_identity_revision: identity.row_revision,
                    exact: false,
                });
            }
        }
        return Ok(AlbumState::Blocked(reasons::release_unavailable()));
    };
    let exact = uses_edition_cover(&ctx.pinned.profile)
        && db
            .read_blocking("management.edition_gate", |conn| {
                Ok::<_, ManagementError>(edition_gate(conn, album_id)?)
            })
            .unwrap_or_else(|error| {
                tracing::warn!(%error, album = album_id, "match state unreadable; the album keeps its cover");
                false
            });
    Ok(AlbumState::Ready {
        release: Box::new(release),
        release_mbid,
        release_group_mbid,
        album_identity_revision: identity.row_revision,
        exact,
    })
}

/// Why a file is left out when its match could not be read.
fn match_unreadable(track_id: &str, error: &crate::identify::stores::StoreError) -> ItemReason {
    tracing::warn!(%error, track_id, "the file's match could not be read; the file is left out");
    reasons::match_unreadable()
}

fn base_item(
    track: &CatalogTrack,
    scope: &AlbumScope,
    ordinal: i64,
    bundle_ordinal: i64,
) -> PlannedItem {
    PlannedItem {
        ordinal,
        bundle_ordinal,
        album_id: scope.album_id.clone(),
        artist_id: None,
        album_revision: scope.album_revision,
        track_id: Some(track.id.clone()),
        source_root: track.root_id.clone(),
        source_rel: track.relative_path.clone(),
        dest_root: None,
        dest_rel: None,
        eligibility: Eligibility::Eligible,
        estimated_bytes: 0,
        fingerprint: String::new(),
        desired: DesiredDocument::default(),
        diff: ItemDiff::default(),
        facts: ItemFacts {
            audio_format: track.file_format.to_lowercase(),
            catalog_track_title: Some(track.title.clone()),
            catalog_artist_name: track.artist_name.clone(),
            catalog_album_title: Some(track.album_title.clone()),
            catalog_track_number: Some(track.track_number),
            catalog_disc_number: Some(track.disc_number),
            ..ItemFacts::default()
        },
    }
}

/// The reason a path problem gives.
fn path_reason(error: &PublishError) -> ItemReason {
    match error {
        PublishError::UnsafePath(_) => reasons::symlink_unsupported(),
        PublishError::FolderMissing => reasons::root_unavailable(),
        _ => reasons::file_unreadable(),
    }
}

/// Absolute paths of this album's tracks (plus any moving non-symlink sidecars)
/// so ancestor canonicalization can detect when a bundle completely vacates a
/// case-differing folder and preserve deliberate single-album case-only renames.
fn collect_album_freed(ctx: &PlanContext<'_>, tracks: &[CatalogTrack]) -> HashSet<PathBuf> {
    let mut freed = HashSet::new();
    let mut source_folders = HashSet::new();
    for track in tracks {
        if let Ok(path) = ctx
            .sandbox
            .resolve_no_symlink(&track.root_id, &track.relative_path)
        {
            freed.insert(path);
        }
        let dir = parent_folder(&track.relative_path);
        if !dir.is_empty() {
            source_folders.insert((track.root_id.clone(), dir));
        }
    }
    if ctx.pinned.profile.organization.move_sidecars {
        let patterns: Vec<Vec<char>> = ctx
            .pinned
            .profile
            .organization
            .sidecar_patterns
            .iter()
            .map(|pattern| {
                crate::publish::paths::fold_component(pattern)
                    .chars()
                    .collect()
            })
            .collect();
        let deep = patterns.iter().any(|pattern| pattern.contains(&'/'));
        for (root_id, source_dir) in source_folders {
            let Ok(dir_path) = ctx.sandbox.resolve_no_symlink(&root_id, &source_dir) else {
                continue;
            };
            let Some(found) = sidecar_candidates(&dir_path, deep, &patterns) else {
                continue;
            };
            for relative in found {
                let rel = format!("{source_dir}/{relative}");
                if let Ok(path) = ctx.sandbox.resolve_no_symlink(&root_id, &rel) {
                    freed.insert(path);
                }
            }
        }
    }
    freed
}

/// Inputs for rendering a destination relative path from a pinned management
/// profile's compiled naming script, multi-disc script, and path rules.
pub(crate) struct RenderedPathInput<'a> {
    pub(crate) pinned: &'a PinnedProfile,
    pub(crate) scripts: &'a CompiledScripts,
    pub(crate) release: &'a Release,
    pub(crate) release_track: &'a ReleaseTrack,
    pub(crate) disc: u32,
    pub(crate) root_path: &'a Path,
    pub(crate) fallback_rel: &'a str,
    pub(crate) extension: &'a str,
    pub(crate) codec: &'a str,
    pub(crate) bit_rate: Option<i64>,
    pub(crate) sample_rate: Option<i64>,
    pub(crate) bit_depth: Option<i64>,
    pub(crate) fields: &'a BTreeMap<String, Vec<String>>,
    pub(crate) use_rendered_parent: bool,
}

/// Render a destination relative path from a pinned profile's compiled naming
/// scripts and path rules. Shared by management planning and single-pass import.
pub(crate) fn render_profile_path(input: &RenderedPathInput<'_>) -> Result<String, ItemReason> {
    let organization = &input.pinned.profile.organization;
    let naming = match &input.pinned.multi_disc_naming_script {
        Some(multi) if input.release.media.len() > 1 => multi,
        _ => &input.pinned.naming_script,
    };
    let medium = input
        .release
        .media
        .iter()
        .find(|medium| medium.position == input.disc);
    let (album_artist_disambiguation, artist_disambiguation) =
        profile::artist_disambiguations(input.release, input.release_track);
    // A path that reads the main artist would be planned under the whole
    // credit, and moved back once the name can be read.
    let primary_album_artist = match profile::primary_album_artist(
        input.release,
        &profile::main_artist_naming(&input.pinned.profile, input.release),
    ) {
        Some(name) => name,
        None if super::enrich::naming_scripts_read(input.pinned, &["primary_album_artist"]) => {
            return Err(reasons::primary_album_artist_unavailable());
        }
        None => String::new(),
    };
    let facts = NamingFacts {
        extension: &script::cased_extension(
            input.extension,
            organization.compatibility.extension_case,
        ),
        codec: input.codec,
        bit_rate: input.bit_rate,
        sample_rate: input.sample_rate,
        bit_depth: input.bit_depth,
        medium_format: medium.and_then(|m| m.format.clone()).unwrap_or_default(),
        medium_number: i64::from(input.disc),
        album_disambiguation: input.release.disambiguation.clone().unwrap_or_default(),
        album_artist_disambiguation,
        artist_disambiguation,
        primary_album_artist,
    };
    let variables = profile::naming_variables(input.fields, &facts);
    let mut matched_rule: Option<(&str, &Result<Vec<script::Segment>, script::ScriptFault>)> = None;
    for rule in &input.scripts.path_rules {
        let expr = rule
            .condition
            .as_ref()
            .map_err(|fault| reasons::script_failed(&rule.name, &fault.to_string()))?;
        let truthy = script::evaluate(expr, &variables, &mut script::Budget::default())
            .map_err(|fault| reasons::script_failed(&rule.name, &fault.to_string()))?
            .truthy();
        if truthy {
            matched_rule = Some((rule.name.as_str(), &rule.template));
            break;
        }
    }
    let default_compiled = match &input.scripts.multi_disc_naming {
        Some(multi) if input.release.media.len() > 1 => multi,
        _ => &input.scripts.naming,
    };
    let (template_name, compiled_template) =
        matched_rule.unwrap_or((naming.name.as_str(), default_compiled));
    let segments = compiled_template
        .as_ref()
        .map_err(|fault| reasons::script_failed(template_name, &fault.to_string()))?;
    let rendered = script::render_compiled_path(
        segments,
        &variables,
        &organization.compatibility,
        &input.root_path.to_string_lossy(),
    )
    .map_err(|fault| {
        if fault.path_too_long {
            reasons::path_too_long()
        } else {
            reasons::script_failed(template_name, &fault.to_string())
        }
    })?;
    let rendered = Path::new(&rendered);
    let fallback = Path::new(input.fallback_rel);
    let parent = if input.use_rendered_parent {
        rendered.parent()
    } else {
        fallback.parent()
    };
    let name = if organization.rename_enabled {
        rendered.file_name()
    } else {
        fallback.file_name()
    };
    let Some(name) = name else {
        return Err(reasons::script_failed(
            template_name,
            "it made an empty file name",
        ));
    };
    let dest = match parent {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => Path::new(name).to_path_buf(),
    };
    Ok(dest.to_string_lossy().into_owned())
}

/// Where a file goes, from the naming script and the rename and move
/// switches. `None` keeps its path.
#[allow(clippy::too_many_arguments)]
fn destination(
    ctx: &PlanContext<'_>,
    release: &Release,
    track: &CatalogTrack,
    release_track: &ReleaseTrack,
    fields: &BTreeMap<String, Vec<String>>,
    album_freed: &HashSet<PathBuf>,
    dir_cache: &mut crate::publish::paths::AncestorDirCache,
) -> Result<Option<(String, String)>, ItemReason> {
    let organization = &ctx.pinned.profile.organization;
    let dest_root = ctx.target_root.unwrap_or(&track.root_id).to_owned();
    if !organization.rename_enabled && !organization.move_enabled && ctx.target_root.is_none() {
        return Ok(None);
    }
    let root = ctx
        .registry
        .resolve(&dest_root)
        .filter(|root| root.policy != EffectivePolicy::Excluded)
        .ok_or_else(reasons::root_read_only)?;
    let extension = Path::new(&track.relative_path)
        .extension()
        .map(|ext| ext.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dest_rel = render_profile_path(&RenderedPathInput {
        pinned: ctx.pinned,
        scripts: ctx.scripts,
        release,
        release_track,
        disc: release_track.disc,
        root_path: &root.path,
        fallback_rel: &track.relative_path,
        extension: &extension,
        codec: &track.file_format,
        bit_rate: track.bit_rate,
        sample_rate: track.sample_rate,
        bit_depth: track.bit_depth,
        fields,
        use_rendered_parent: organization.move_enabled || ctx.target_root.is_some(),
    })?;
    let dest_rel = if organization.move_enabled || ctx.target_root.is_some() {
        crate::publish::paths::canonicalize_existing_ancestors(
            &root.path,
            &dest_rel,
            album_freed,
            dir_cache,
        )
    } else {
        dest_rel
    };
    script::check_path_limits(
        &dest_rel,
        &organization.compatibility,
        &root.path.to_string_lossy(),
    )
    .map_err(|_| reasons::path_too_long())?;
    Ok(Some((dest_root, dest_rel)))
}

/// The folder part of a relative path, as sidecar planning names it.
fn parent_folder(rel: &str) -> String {
    Path::new(rel)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether a `.ttml` holding synced lyrics will sit beside the file once
/// it is placed: one already named like its destination, or its own
/// track-stem `.ttml` travelling (and renaming) with the album's
/// sidecars. Lyrics are read from the `.ttml` first, so an `.lrc` beside
/// it would never be read. When `plan_sidecars` is `false` (a file planned
/// by itself, whose sidecars are not planned) only one already at the
/// destination counts.
fn ttml_at_destination(
    ctx: &PlanContext<'_>,
    track: &CatalogTrack,
    dest_root: &str,
    dest_rel: &str,
    plan_sidecars: bool,
) -> bool {
    // The `.ttml` named like the file at `rel` (its extension in any
    // case, as lyrics are read), when it holds synced lyrics: its name.
    let usable = |root: &str, rel: &str| -> Option<String> {
        let root_dir = ctx.sandbox.root_dir(root).ok()?;
        let audio = ctx.sandbox.resolve_no_symlink(root, rel).ok()?;
        let folder = audio.parent()?;
        if !folder.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return None;
        }
        let listed = tags::lyrics::Sidecars::list(folder);
        let ttml = listed.for_track(&audio).ttml?.to_path_buf();
        tags::lyrics::read_ttml_file(TrackFile::new(root_dir, &ttml))
            .filter(|lyrics| lyrics.main.synced())
            .and_then(|_| {
                ttml.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
    };
    if usable(dest_root, dest_rel).is_some() {
        return true;
    }
    if !plan_sidecars {
        return false;
    }
    let organization = &ctx.pinned.profile.organization;
    let source_dir = parent_folder(&track.relative_path);
    if !organization.move_sidecars || source_dir.is_empty() {
        return false;
    }
    // Track-stem `.ttml` renames with its track (even in-place when
    // `source_dir == dest_dir`), unless another audio file in `source_dir`
    // shares the same stem.
    let src_stem = folded_file_stem(&track.relative_path);
    let self_source: HashSet<_> = [collision_key(&track.root_id, &track.relative_path)]
        .into_iter()
        .collect();
    if src_stem.is_empty()
        || staying_audio_stems(ctx, &track.root_id, &source_dir, &self_source).contains(&src_stem)
    {
        return false;
    }
    let patterns: Vec<Vec<char>> = organization
        .sidecar_patterns
        .iter()
        .map(|pattern| {
            crate::publish::paths::fold_component(pattern)
                .chars()
                .collect()
        })
        .collect();
    usable(&track.root_id, &track.relative_path)
        .is_some_and(|name| sidecar_match(&patterns, &crate::publish::paths::fold_component(&name)))
}

/// True when a track-stem `.lrc` in `source_dir` will travel and rename to
/// `dest_rel`'s stem alongside this track (so LRCLIB must not generate a
/// duplicate `.lrc` at destination).
fn lrc_travels_to_destination(
    ctx: &PlanContext<'_>,
    track: &CatalogTrack,
    plan_sidecars: bool,
) -> bool {
    if !plan_sidecars {
        return false;
    }
    let organization = &ctx.pinned.profile.organization;
    let source_dir = parent_folder(&track.relative_path);
    if !organization.move_sidecars || source_dir.is_empty() {
        return false;
    }
    let src_stem = folded_file_stem(&track.relative_path);
    let self_source: HashSet<_> = [collision_key(&track.root_id, &track.relative_path)]
        .into_iter()
        .collect();
    if src_stem.is_empty()
        || staying_audio_stems(ctx, &track.root_id, &source_dir, &self_source).contains(&src_stem)
    {
        return false;
    }
    let patterns: Vec<Vec<char>> = organization
        .sidecar_patterns
        .iter()
        .map(|pattern| {
            crate::publish::paths::fold_component(pattern)
                .chars()
                .collect()
        })
        .collect();
    let Ok(dir_abs) = ctx.sandbox.resolve_no_symlink(&track.root_id, &source_dir) else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(&dir_abs) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Ok(ft) = entry.file_type() else {
            return false;
        };
        if !ft.is_file() {
            return false;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return false;
        };
        let ext_is_lrc = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lrc"));
        ext_is_lrc
            && folded_file_stem(&name) == src_stem
            && sidecar_match(&patterns, &crate::publish::paths::fold_component(&name))
    })
}

/// Plan one file. Errors are the file's reason to be left alone.
#[allow(clippy::too_many_arguments)]
fn plan_file(
    ctx: &PlanContext<'_>,
    item: &mut PlannedItem,
    track: &CatalogTrack,
    release: &Release,
    release_mbid: &str,
    release_group_mbid: &str,
    album_identity_revision: u64,
    overrides: &Overrides,
    extras: &super::enrich::AlbumExtras,
    prepared_cover: &PreparedCover,
    inspections: &mut TrackInspectionCache,
    album_freed: &HashSet<PathBuf>,
    dir_cache: &mut crate::publish::paths::AncestorDirCache,
    plan_sidecars: bool,
    defer_cover: bool,
) -> Result<(), ItemReason> {
    let store = &ctx.parts.identify_store;
    let mut local_fallback_release: Option<Release> = None;
    let (
        eff_release_mbid,
        eff_release_group_mbid,
        recording_mbid,
        release_track_mbid,
        mapping_revision,
        effective_release,
        release_track,
    ) = if super::custom::is_local(release) {
        let mapping = store
            .track_identity(&track.id)
            .map_err(|error| match_unreadable(&track.id, &error))?;
        let mapping_revision = mapping.as_ref().map_or(0, |mapping| mapping.row_revision);
        let release_track = release
            .tracks
            .iter()
            .find(|candidate| candidate.id == track.id)
            .ok_or_else(reasons::track_not_mapped)?;
        // When both album and track identities exist (for example a tag edit on
        // a matched album whose cached release row is absent), `resolve_identity`
        // succeeds with the real MBIDs; otherwise `resolve_identity_or_local`
        // uses the synthetic `local:<album_id>` identity.
        if !release_mbid.starts_with(super::custom::LOCAL_PREFIX)
            && !release_group_mbid.is_empty()
            && let Some(mapping) = mapping
            && let (Some(rec), Some(rt)) = (mapping.recording_mbid, mapping.release_track_mbid)
        {
            (
                release_mbid.to_owned(),
                release_group_mbid.to_owned(),
                rec,
                rt,
                mapping_revision,
                release,
                release_track,
            )
        } else {
            (
                format!("{}{}", super::custom::LOCAL_PREFIX, item.album_id),
                String::new(),
                String::new(),
                String::new(),
                mapping_revision,
                release,
                release_track,
            )
        }
    } else if super::custom::is_custom(release) {
        // A custom edition's tracks are the album's own files.
        let mapping = store
            .track_identity(&track.id)
            .map_err(|error| match_unreadable(&track.id, &error))?;
        let release_track = release
            .tracks
            .iter()
            .find(|candidate| candidate.id == track.id)
            .ok_or_else(reasons::track_not_mapped)?;
        (
            release_mbid.to_owned(),
            release_group_mbid.to_owned(),
            mapping
                .as_ref()
                .and_then(|mapping| mapping.recording_mbid.clone())
                .unwrap_or_default(),
            String::new(),
            mapping.map_or(0, |mapping| mapping.row_revision),
            release,
            release_track,
        )
    } else {
        let mapping = store
            .track_identity(&track.id)
            .map_err(|error| match_unreadable(&track.id, &error))?;
        let matched = mapping.as_ref().and_then(|mapping| {
            let rec = mapping.recording_mbid.as_ref()?;
            let rt = mapping.release_track_mbid.as_ref()?;
            let release_track = release
                .tracks
                .iter()
                .find(|candidate| candidate.id.eq_ignore_ascii_case(rt))?;
            Some((rec.clone(), rt.clone(), mapping.row_revision, release_track))
        });
        if let Some((rec, rt, rev, release_track)) = matched {
            (
                release_mbid.to_owned(),
                release_group_mbid.to_owned(),
                rec,
                rt,
                rev,
                release,
                release_track,
            )
        } else if ctx
            .tag_edit
            .is_some_and(|edit| edit.mode != TagEditMode::ResetCanonical)
        {
            // An unmapped track on a matched album can still be edited via its
            // local tags while keeping `ReleaseIdentity` aligned with
            // `resolve_identity_or_local`.
            let local = ctx
                .parts
                .db
                .read_blocking("management.local_release", |conn| {
                    Ok::<_, ManagementError>(super::custom::local_release(conn, &item.album_id)?)
                })
                .map_err(|_| reasons::track_not_mapped())?
                .ok_or_else(reasons::track_not_mapped)?;
            let local_ref: &Release = local_fallback_release.insert(local);
            let release_track = local_ref
                .tracks
                .iter()
                .find(|candidate| candidate.id == track.id)
                .ok_or_else(reasons::track_not_mapped)?;
            let mapping_revision = mapping.as_ref().map_or(0, |m| m.row_revision);
            if let Some(mapping) = mapping
                && let (Some(rec), Some(rt)) = (mapping.recording_mbid, mapping.release_track_mbid)
            {
                (
                    release_mbid.to_owned(),
                    release_group_mbid.to_owned(),
                    rec,
                    rt,
                    mapping_revision,
                    local_ref,
                    release_track,
                )
            } else {
                (
                    format!("{}{}", super::custom::LOCAL_PREFIX, item.album_id),
                    String::new(),
                    String::new(),
                    String::new(),
                    mapping_revision,
                    local_ref,
                    release_track,
                )
            }
        } else {
            return Err(reasons::track_not_mapped());
        }
    };
    let format = tags::format_for_path(Path::new(&track.relative_path))
        .map_err(|_| reasons::format_unsupported(&track.file_format))?;
    let format_name = format.as_str().to_owned();
    item.facts.audio_format = format_name.clone();
    if ctx.registry.resolve(&track.root_id).is_none_or(|root| {
        root.policy == EffectivePolicy::Excluded
            || root.policy_for(&root.path.join(&track.relative_path)) == EffectivePolicy::Excluded
    }) {
        return Err(reasons::root_unavailable());
    }
    let unreadable = |error: PublishError| {
        tracing::info!(%error, track = track.id, "file unreadable at preview");
        path_reason(&error)
    };
    let path = ctx
        .sandbox
        .resolve_no_symlink(&track.root_id, &track.relative_path)
        .map_err(unreadable)?;
    let file = TrackFile::new(
        ctx.sandbox.root_dir(&track.root_id).map_err(unreadable)?,
        &path,
    );
    let fingerprint = if !ctx.hash_source_files {
        let size = crate::publish::paths::stat_regular_file(&path).map_err(unreadable)?;
        FileFingerprint {
            size,
            sha256: String::new(),
            stat: None,
        }
    } else if ctx.defer_unmanaged_hash {
        let (_, stat) = crate::publish::paths::open_regular(&path).map_err(unreadable)?;
        let hint = match ctx
            .parts
            .db
            .read_blocking("management.track_hash_hint", |conn| {
                Ok::<_, droppedneedle_kernel::db::DbError>(crate::publish::record::hash_hint(
                    conn, &track.id,
                )?)
            }) {
            Ok(hint) => Some(hint),
            Err(error) => {
                tracing::warn!(
                    %error,
                    track = track.id,
                    "hash hint read failed; hashing source file"
                );
                None
            }
        };
        if let Some(hint) = hint {
            let live_stat_rev = crate::scan::exact_stat_revision(stat.size, stat.mtime_ns);
            let stat_matches = stat.mtime_ns >= 0
                && hint.managed_path_revision.as_deref().is_some_and(|stored| {
                    stored
                        == super::automatic::path_revision_from_stat(
                            &track.root_id,
                            &track.relative_path,
                            stat,
                        )
                })
                && hint
                    .written_stat_revision
                    .as_deref()
                    .is_none_or(|ws| ws == live_stat_rev);
            if let Some(sha) = hint.written_sha256.as_deref().filter(|sha| {
                !sha.is_empty()
                    && stat_matches
                    && hint
                        .applied_projection_hash
                        .as_deref()
                        .is_none_or(|applied| applied == *sha)
            }) {
                // Layer 1: already-managed track whose on-disk stat matches our
                // recorded state; reuse stored hash without reading audio bytes.
                FileFingerprint {
                    size: stat.size,
                    sha256: sha.to_owned(),
                    stat: Some(stat),
                }
            } else if hint.written_sha256.is_some() || hint.has_v2_record || hint.stands_in {
                // Existing record whose stat no longer matches, v2 record, or
                // missing-sibling stand-in: hash now for takeover detection.
                let hashed = crate::publish::paths::hash_regular_file(&path).map_err(unreadable)?;
                FileFingerprint {
                    size: hashed.size,
                    sha256: hashed.sha256,
                    stat: Some(hashed.stat),
                }
            } else {
                // Layer 2: never-managed track; pin exact FileStat and defer
                // SHA-256 hashing until apply, no-change recording, or collision.
                FileFingerprint {
                    size: stat.size,
                    sha256: String::new(),
                    stat: Some(stat),
                }
            }
        } else {
            let hashed = crate::publish::paths::hash_regular_file(&path).map_err(unreadable)?;
            FileFingerprint {
                size: hashed.size,
                sha256: hashed.sha256,
                stat: Some(hashed.stat),
            }
        }
    } else {
        let hashed = crate::publish::paths::hash_regular_file(&path).map_err(unreadable)?;
        FileFingerprint {
            size: hashed.size,
            sha256: hashed.sha256,
            stat: Some(hashed.stat),
        }
    };
    let writable = tags::save::writable(format);
    let check_healing = writable
        && ctx.pinned.profile.metadata.enabled
        && ctx.pinned.profile.metadata.normalize_tags;
    let inspected_ok = inspections
        .inspected(&track.id, file, check_healing)
        .is_ok();
    let normalize_file = check_healing
        && inspections
            .inspected(&track.id, file, check_healing)
            .is_ok_and(tags::save::InspectedFile::needs_structural_healing);
    let doc = match inspections.document(&track.id, file, check_healing) {
        Ok(doc) => doc.clone(),
        Err(_) if normalize_file => crate::publish::TagDocument::empty(),
        Err(error) => {
            tracing::info!(%error, track = track.id, "tags unreadable at preview");
            return Err(reasons::file_unreadable());
        }
    };
    let id3v23 = if !inspected_ok {
        if normalize_file {
            false
        } else {
            return Err(reasons::file_unreadable());
        }
    } else if normalize_file {
        inspections
            .inspected(&track.id, file, check_healing)
            .ok()
            .and_then(|inspected| inspected.id3_lands_as_v23().ok())
            .unwrap_or(false)
    } else {
        match inspections.inspected(&track.id, file, check_healing) {
            Ok(inspected) => inspected.id3_lands_as_v23().map_err(|error| {
                tracing::info!(%error, track = track.id, "tags unreadable at preview");
                reasons::file_unreadable()
            })?,
            Err(error) => {
                tracing::info!(%error, track = track.id, "tags unreadable at preview");
                return Err(reasons::file_unreadable());
            }
        }
    };
    let lyrics = super::enrich::lyrics(
        &*ctx.parts.enrichment,
        &ctx.pinned.profile.enrichment.lyrics,
        effective_release,
        release_track,
        extras.automatic,
        ctx.enrichment_mode,
    );
    let tag_plan = profile::plan_tags(
        ctx.pinned,
        ctx.scripts,
        &profile::FileInput {
            release: effective_release,
            track: release_track,
            doc: &doc,
            format: &format_name,
            id3v23,
            writable,
            overrides,
            extras,
            track_id: &track.id,
            lyrics: &lyrics,
        },
    )?;
    let mut tag_plan = tag_plan;
    if writable {
        plan_pictures(ctx, item, extras, prepared_cover, &doc, &mut tag_plan)?;
    }
    item.facts
        .warnings
        .extend(tag_plan.warnings.iter().cloned());
    item.desired.fields = tag_plan
        .desired
        .iter()
        .map(|(name, value)| DesiredField {
            name: name.clone(),
            value: profile::json_value(value),
        })
        .collect();
    // A path that reads the disambiguation would be planned without it.
    let organization = &ctx.pinned.profile.organization;
    let names_path =
        organization.rename_enabled || organization.move_enabled || ctx.target_root.is_some();
    if names_path
        && extras.names == super::enrich::Credits::Unavailable
        && super::enrich::script_names_wanted(ctx.pinned)
    {
        return Err(reasons::disambiguation_unavailable());
    }
    let destination = destination(
        ctx,
        release,
        track,
        release_track,
        &tag_plan.desired,
        album_freed,
        dir_cache,
    )?;
    let (dest_root, dest_rel) =
        destination.unwrap_or_else(|| (track.root_id.clone(), track.relative_path.clone()));
    let moves = dest_root != track.root_id || dest_rel != track.relative_path;
    item.dest_root = Some(dest_root.clone());
    item.dest_rel = Some(dest_rel.clone());
    item.fingerprint = fingerprint.sha256.clone();
    item.diff.scrubbed_raw_tags = tag_plan
        .scrubbed
        .iter()
        .map(|(key, values)| {
            // ID3 comment, link, private and object frames are listed as
            // raw payloads: the preview shows their size, not the bytes.
            let binary = key
                .strip_prefix("id3:")
                .is_some_and(|id| !id.starts_with('T'));
            super::models::ScrubbedTag {
                key: key.clone(),
                value_kind: if binary { "binary" } else { "text" }.to_owned(),
                value_count: values.len(),
                values: if binary {
                    values
                        .iter()
                        .map(|value| {
                            let padding = value.bytes().rev().take_while(|b| *b == b'=').count();
                            format!("{} bytes", (value.len() / 4 * 3).saturating_sub(padding))
                        })
                        .collect()
                } else {
                    values.clone()
                },
                truncated: false,
            }
        })
        .collect();
    // The outside sources this file's plan could not read now. A file
    // that names one is not counted as organized, so it is planned again.
    item.diff.deferred_sources = tag_plan.deferred.clone();
    if ctx.pinned.profile.enrichment.lyrics.enabled
        && lyrics == super::enrich::LyricsAnswer::Deferred
    {
        item.diff.deferred_sources.push("lrclib".to_owned());
    }
    if extras.cover_deferred {
        item.diff.deferred_sources.push("cover".to_owned());
    }
    if extras.acoustid_waiting.contains(&track.id)
        || extras.acoustid_deferred.contains(&track.id)
        || extras
            .acoustid_notes
            .iter()
            .any(|(id, note)| id == &track.id && note == ACOUSTID_OUT_OF_TIME)
    {
        item.diff.deferred_sources.push("acoustid".to_owned());
    }
    if extras.replaygain_deferred.contains(&track.id) {
        item.diff.deferred_sources.push("replaygain".to_owned());
    }
    if ctx.enrichment_mode == super::enrich::PlanEnrichmentMode::LocalCacheOnly
        && (extras.credits == super::enrich::Credits::Unavailable
            || extras.names == super::enrich::Credits::Unavailable)
    {
        item.diff.deferred_sources.push("musicbrainz".to_owned());
    }
    item.diff.deferred_sources.sort();
    item.diff.deferred_sources.dedup();
    item.diff.field_mutations = tag_plan.mutations;
    item.diff.tags_changed = !tag_plan.updates.is_empty() || normalize_file;
    let has_tag_edits = !tag_plan.updates.is_empty();
    let normalize_preserves_v23 = normalize_file
        && inspections
            .inspected(&track.id, file, check_healing)
            .is_ok_and(|inspected| {
                inspected.id3_v23_header_intact()
                    && (has_tag_edits || inspected.id3_v23_has_v24_frames())
            });
    if ((item.diff.tags_changed || item.diff.artwork_changed) && !normalize_file)
        || normalize_preserves_v23
    {
        let pictures = if tag_plan.updates.pictures().is_some() {
            tags::save::PicturesPlan::Written
        } else {
            tags::save::PicturesPlan::Untouched
        };
        let inspected = inspections
            .inspected(&track.id, file, check_healing)
            .map_err(|error| {
                tracing::info!(%error, track = track.id, "tags unreadable at preview");
                reasons::file_unreadable()
            })?;
        let edits = crate::publish::staging::tag_edits(&tag_plan.updates);
        let kept = inspected
            .tags_kept_for_edits(pictures, &edits)
            .map_err(|error| {
                tracing::info!(%error, track = track.id, "tags unreadable at preview");
                reasons::file_unreadable()
            })?;
        if let Some(message) = kept.refusal {
            return Err(reasons::tags_not_kept(&message));
        }
        let check_pictures = tag_plan.updates.pictures().map(|_| &[][..]);
        if let Err(error) = inspected.check_writable(&edits, check_pictures) {
            return Err(match error {
                crate::tags::TagsError::SaveRefused {
                    refusal: crate::tags::Refusal::ReadOnlyFormat { .. },
                    ..
                } => reasons::format_unsupported(&format_name),
                crate::tags::TagsError::SaveRefused { refusal, .. } => {
                    reasons::tags_not_kept(&refusal.to_string())
                }
                other => {
                    tracing::info!(%other, track = track.id, "file not writable at preview");
                    reasons::file_unreadable()
                }
            });
        }
        // A tag write that also changes the file's ID3 version says so.
        item.facts.warnings.extend(kept.upgrade_notes);
        // A scrub leaves these alone; the preview says so, for the ones
        // it would otherwise have removed.
        let metadata = &ctx.pinned.profile.metadata;
        if metadata.enabled && metadata.scrub_unmanaged_tags {
            let preserved = profile::scrub_preserved(&ctx.pinned.profile);
            let spared: Vec<_> = kept
                .left_alone
                .into_iter()
                .filter(|(key, _)| profile::scrub_removes(&preserved, key))
                .collect();
            item.facts.warnings.extend(left_alone_note(&spared));
        }
    }
    item.diff.path_changed = moves;
    let mut outputs = Vec::new();
    let mut wrote_lyrics = false;
    let lyrics_settings = &ctx.pinned.profile.enrichment.lyrics;
    let lrc_rel = std::path::Path::new(&dest_rel)
        .with_extension("lrc")
        .to_string_lossy()
        .replace('\\', "/");
    let lrc_at_dest = ctx
        .sandbox
        .resolve_no_symlink(&dest_root, &lrc_rel)
        .is_ok_and(|path| path.symlink_metadata().is_ok());
    let lrc_travels = moves && lrc_travels_to_destination(ctx, track, plan_sidecars);
    let lrc_there = lrc_at_dest || lrc_travels;
    let found_synced = match &lyrics {
        super::enrich::LyricsAnswer::Found(found) => found.synced.as_ref(),
        _ => None,
    };
    let ttml_there = lyrics_settings.enabled
        && ((lyrics_settings.write_synced && found_synced.is_some()) || lyrics_settings.required)
        && ttml_at_destination(ctx, track, &dest_root, &dest_rel, plan_sidecars);
    if lyrics_settings.enabled
        && lyrics_settings.write_synced
        && !ttml_there
        && let Some(synced) = found_synced
    {
        if lrc_at_dest && !lrc_travels {
            let same = ctx
                .sandbox
                .resolve_no_symlink(&dest_root, &lrc_rel)
                .is_ok_and(|path| {
                    crate::publish::paths::holds(&path, &sha256_hex(synced.as_bytes()))
                });
            if !same {
                item.facts
                    .warnings
                    .push(format!("{lrc_rel} already exists, so its lyrics are kept."));
            }
        } else if !lrc_at_dest && !lrc_travels {
            let output = generated_output(
                ctx,
                &dest_root,
                &lrc_rel,
                OutputKind::Lyrics,
                synced.as_bytes(),
            )?;
            outputs.push(output);
            wrote_lyrics = true;
        }
    }
    if !defer_cover
        && extras.cover_owner.as_deref() == Some(track.id.as_str())
        && let Some(output) = cover_file(ctx, item, extras, &dest_root, &dest_rel, track, None)?
    {
        outputs.push(output);
    }
    if lyrics_settings.enabled && lyrics_settings.required {
        let embedded = tag_plan
            .desired
            .get(TagField::Lyrics.name())
            .is_some_and(|values| values.iter().any(|value| !value.trim().is_empty()));
        if !embedded && !wrote_lyrics && !lrc_there && !ttml_there {
            return Err(reasons::metadata_unavailable("lyrics"));
        }
    }
    if lyrics_settings.enabled && lyrics == super::enrich::LyricsAnswer::Deferred {
        item.facts
            .warnings
            .push("LRCLIB could not be reached, so no lyrics were looked up.".to_owned());
    }
    item.diff.generated = outputs
        .iter()
        .map(|output| super::models::GeneratedFile {
            kind: output.kind.as_str().to_owned(),
            destination_relative_path: output.dest_rel.clone(),
        })
        .collect();
    if !item.facts.warnings.is_empty() {
        item.eligibility = Eligibility::Warning;
    }
    let may_receive_album_cover = defer_cover
        && extras.cover_owner.as_deref() == Some(track.id.as_str())
        && ctx.pinned.profile.artwork.external_enabled
        && !extras.local_cover
        && extras.cover.is_some();
    if !item.diff.changes_anything() && !may_receive_album_cover {
        return Ok(());
    }
    let mut capabilities = Vec::new();
    if item.diff.tags_changed {
        capabilities.push(Capability::Metadata);
    }
    if item.diff.artwork_changed {
        capabilities.push(Capability::Artwork);
    }
    if moves {
        capabilities.push(if dest_root == track.root_id {
            Capability::SameRootMove
        } else {
            Capability::CrossRootMove
        });
    }
    item.estimated_bytes = fingerprint.size
        + STAGED_HEADROOM_BYTES
        + outputs.iter().map(|output| output.size).sum::<u64>();
    item.desired.plan = Some(PlanItem {
        track_id: track.id.clone(),
        source_root: track.root_id.clone(),
        source_rel: track.relative_path.clone(),
        dest_root,
        dest_rel,
        kind: if moves {
            PlanKind::Move
        } else {
            PlanKind::SamePath
        },
        fingerprint,
        identity: ReleaseIdentity {
            release_mbid: eff_release_mbid,
            release_group_mbid: eff_release_group_mbid,
            recording_mbid,
            release_track_mbid,
            album_identity_revision,
            mapping_revision,
        },
        override_revision: overrides.revision,
        capabilities,
        format,
        managed_updates: tag_plan.updates,
        sidecars: Vec::new(),
        staged_bytes_estimate: item.estimated_bytes,
        adopt: None,
        replaces: None,
        outputs,
        removals: Vec::new(),
        sealed: None,
        normalize_tags: normalize_file,
        raw_header_restore: None,
    });
    Ok(())
}

/// Keep a generated file's bytes for apply and describe where it goes.
/// The bytes wait in the blob store under the job until it is done.
fn generated_output(
    ctx: &PlanContext<'_>,
    root: &str,
    rel: &str,
    kind: OutputKind,
    bytes: &[u8],
) -> Result<crate::publish::GeneratedOutput, ItemReason> {
    let sha256 = keep_bytes(ctx, "management.generated_output", bytes).map_err(|error| {
        tracing::error!(%error, "generated file not stored");
        reasons::write_failed()
    })?;
    Ok(crate::publish::GeneratedOutput {
        dest_root: root.to_owned(),
        dest_rel: rel.to_owned(),
        sha256,
        size: bytes.len() as u64,
        kind,
        replaces: None,
        put_back: false,
    })
}

/// Keep bytes in the blob store under the planning job, reusing `known_sha`
/// when already computed so identical cover blobs across tracks do not re-hash
/// or open redundant SQLite write transactions.
fn keep_blob_with_sha(
    ctx: &PlanContext<'_>,
    bytes: &[u8],
    known_sha: Option<&str>,
) -> Result<String, ItemReason> {
    keep_bytes_with_sha(ctx, "management.keep_blob", bytes, known_sha).map_err(|error| {
        tracing::error!(%error, "planned artwork not stored");
        reasons::write_failed()
    })
}

/// Store `bytes` in the blob store with a reference held by the planning
/// job: the file first, then the reference. When `persist_side_effects` is
/// false (stateless draft preview), computes the hash in memory without
/// writing to disk or SQLite. Deduplicates already-persisted SHAs per job.
fn keep_bytes(
    ctx: &PlanContext<'_>,
    name: &'static str,
    bytes: &[u8],
) -> Result<String, ManagementError> {
    keep_bytes_with_sha(ctx, name, bytes, None)
}

fn keep_bytes_with_sha(
    ctx: &PlanContext<'_>,
    name: &'static str,
    bytes: &[u8],
    known_sha: Option<&str>,
) -> Result<String, ManagementError> {
    let sha = match known_sha {
        Some(existing) => existing.to_owned(),
        None => sha256_hex(bytes),
    };
    if !ctx.persist_side_effects {
        return Ok(sha);
    }
    if ctx
        .persisted_blobs
        .lock()
        .is_ok_and(|seen| seen.contains(&sha))
    {
        return Ok(sha);
    }
    use crate::publish::snapshots::{BlobOwner, SnapshotStore};
    let stored = ctx
        .parts
        .core
        .blobs
        .keep(
            &ctx.parts.db,
            Lane::Background,
            name,
            &[bytes],
            |tx, shas| {
                let sha = shas[0].clone();
                SnapshotStore::new(tx).add_ref(&sha, BlobOwner::Preview, ctx.job_id)?;
                Ok(sha)
            },
        )
        .map_err(|error| ManagementError::Store(error.to_string()))?;
    if let Ok(mut seen) = ctx.persisted_blobs.lock() {
        seen.insert(stored.clone());
    }
    Ok(stored)
}

fn image_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let format = image::guess_format(bytes).ok()?;
    image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
        .into_dimensions()
        .ok()
}

fn format_word(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "jpeg",
    }
}

/// The preview note for tags a write leaves as they are: how many, and
/// why by kind with their names. `None` when there are none.
fn left_alone_note(left_alone: &[(String, tags::save::LeftAlone)]) -> Option<String> {
    use tags::save::LeftAlone;
    if left_alone.is_empty() {
        return None;
    }
    let groups: Vec<String> = [
        (LeftAlone::NotText, "not text"),
        (LeftAlone::Empty, "empty"),
        (LeftAlone::HeldTwice, "held twice"),
        (LeftAlone::OverSizeLimit, "over 1 MB"),
    ]
    .into_iter()
    .filter_map(|(kind, words)| {
        let mut names: Vec<&str> = left_alone
            .iter()
            .filter(|(_, why)| *why == kind)
            .map(|(key, _)| key.split_once(':').map_or(key.as_str(), |(_, name)| name))
            .collect();
        names.sort_unstable();
        names.dedup();
        (!names.is_empty()).then(|| format!("{} ({words})", names.join(", ")))
    })
    .collect();
    let (noun, as_it_is, it) = if left_alone.len() == 1 {
        ("tag", "as it is", "it")
    } else {
        ("tags", "as they are", "them")
    };
    Some(format!(
        "{} {noun} kept {as_it_is}, since undo could not restore {it} exactly: {}.",
        left_alone.len(),
        groups.join("; ")
    ))
}

/// Plan the file's embedded pictures (embedded artwork and the picture
/// scrub) as one list:
/// - the front cover: with embedding on, the album's cover, unless the
///   file's front already holds these bytes or, under "never replace with
///   smaller", a larger image (then the file's own front stays);
/// - the other pictures: kept, or removed by a scrub that does not
///   preserve embedded art (which also drops the front when embedding is
///   off).
///
/// A list equal to the file's own plans nothing, so a second run is
/// "unchanged". Undo puts the old pictures back from the before-state.
/// Result of resolving embedded picture updates for one file.
pub(crate) struct PlannedPictures<'a> {
    pub(crate) existing: Vec<crate::publish::PictureRef>,
    pub(crate) pictures: Vec<crate::publish::PictureRef>,
    pub(crate) new_cover: Option<(crate::publish::PictureRef, &'a super::enrich::RenderedCover)>,
}

/// Compute embedded picture updates for one file according to `profile`,
/// `prepared_cover`, and the file's existing `doc`. Returns `Ok(None)` when
/// pictures are unchanged or a kept picture lacks bytes, and `Err(())` when
/// any involved picture is not recordable by undo.
pub(crate) fn resolve_pictures<'a>(
    profile: &droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
    prepared_cover: &'a PreparedCover,
    doc: &crate::publish::TagDocument,
) -> Result<Option<PlannedPictures<'a>>, ()> {
    use crate::publish::PictureRef;

    let art = &profile.artwork;
    let metadata = &profile.metadata;
    let scrub = metadata.enabled
        && metadata.scrub_unmanaged_tags
        && !metadata.preserve_embedded_art_during_scrub;
    if !art.embedded_enabled && !scrub {
        return Ok(None);
    }
    let Some(existing) = doc.pictures.clone() else {
        return Ok(None);
    };
    let current_front = existing.iter().find(|picture| picture.kind == 3);
    let mut new_cover: Option<(PictureRef, &'a super::enrich::RenderedCover)> = None;
    if art.embedded_enabled
        && let PreparedCover::Ready { rendered, sha256 } = prepared_cover
    {
        let holds_it = current_front.is_some_and(|front| front.sha256 == *sha256);
        let larger = art.never_replace_with_smaller
            && current_front
                .and_then(|front| doc.picture_bytes.get(&front.sha256))
                .and_then(|bytes| image_size(bytes))
                .is_some_and(|(width, height)| {
                    u64::from(width) * u64::from(height)
                        > u64::from(rendered.width) * u64::from(rendered.height)
                });
        if !holds_it && !larger {
            new_cover = Some((
                PictureRef::new(3, rendered.mime.clone(), "", sha256.clone(), None),
                rendered,
            ));
        }
    }
    let mut pictures: Vec<PictureRef> = Vec::new();
    match &new_cover {
        Some((picture, _)) => pictures.push(picture.clone()),
        // Without a new cover the file's front stays, unless a scrub
        // with embedding off removes all art.
        None if art.embedded_enabled || !scrub => pictures.extend(current_front.cloned()),
        None => {}
    }
    if !scrub {
        // Every other picture stays, extra front covers included.
        let front_at = existing.iter().position(|picture| picture.kind == 3);
        pictures.extend(
            existing
                .iter()
                .enumerate()
                .filter(|(index, _)| Some(*index) != front_at)
                .map(|(_, picture)| picture.clone()),
        );
    }
    let unchanged = pictures.len() == existing.len()
        && pictures
            .iter()
            .zip(&existing)
            .all(|(planned, held)| planned.same_picture(held));
    if unchanged {
        return Ok(None);
    }
    // Undo puts the file's pictures back from their stored records, so a
    // picture none can hold is never replaced.
    if !existing.iter().chain(&pictures).all(PictureRef::recordable) {
        return Err(());
    }
    let missing_kept = pictures.iter().any(|picture| {
        let is_new = new_cover
            .as_ref()
            .is_some_and(|(cover, _)| cover.sha256 == picture.sha256);
        !is_new && !doc.picture_bytes.contains_key(&picture.sha256)
    });
    if missing_kept {
        return Ok(None);
    }
    Ok(Some(PlannedPictures {
        existing,
        pictures,
        new_cover,
    }))
}

fn plan_pictures(
    ctx: &PlanContext<'_>,
    item: &mut PlannedItem,
    extras: &super::enrich::AlbumExtras,
    prepared_cover: &PreparedCover,
    doc: &crate::publish::TagDocument,
    tag_plan: &mut profile::TagPlan,
) -> Result<(), ItemReason> {
    use crate::publish::PictureRef;

    if ctx.pinned.profile.artwork.embedded_enabled && doc.pictures.is_some() {
        match prepared_cover {
            PreparedCover::None if extras.cover_deferred => item.facts.warnings.push(
                "The cover could not be fetched right now, so the embedded art is left as it is."
                    .to_owned(),
            ),
            PreparedCover::Unreadable => item
                .facts
                .warnings
                .push("The cover image could not be read, so no art is embedded.".to_owned()),
            PreparedCover::None | PreparedCover::Ready { .. } => {}
        }
    }
    let planned = resolve_pictures(&ctx.pinned.profile, prepared_cover, doc).map_err(|()| {
        reasons::tags_not_kept("An embedded picture has a MIME type undo could not restore.")
    })?;
    let Some(PlannedPictures {
        existing,
        pictures,
        new_cover,
    }) = planned
    else {
        return Ok(());
    };
    for picture in &pictures {
        match &new_cover {
            Some((cover, rendered)) if cover.sha256 == picture.sha256 => {
                keep_blob_with_sha(ctx, &rendered.bytes, Some(&cover.sha256))?;
            }
            _ => {
                if let Some(bytes) = doc.picture_bytes.get(&picture.sha256) {
                    keep_blob_with_sha(ctx, bytes, Some(&picture.sha256))?;
                }
            }
        }
    }
    let describe = |list: &[PictureRef]| {
        serde_json::Value::from(
            list.iter()
                .map(|picture| format!("{} ({})", picture.mime, &picture.sha256[..12]))
                .collect::<Vec<_>>(),
        )
    };
    tag_plan.mutations.push(FieldMutation {
        name: "pictures".to_owned(),
        operation: if pictures.is_empty() { "clear" } else { "set" }.to_owned(),
        before: describe(&existing),
        after: describe(&pictures),
    });
    tag_plan.updates.set_pictures(pictures);
    item.diff.artwork_changed = true;
    if let Some((picture, rendered)) = new_cover {
        item.desired.artwork.push(ArtworkChoice {
            output_kind: "embedded_art".to_owned(),
            image_type: "front".to_owned(),
            source: if extras.local_cover {
                "local_files"
            } else {
                "cover_art_archive"
            }
            .to_owned(),
            mime_type: rendered.mime.clone(),
            blob_sha256: picture.sha256,
            width: rendered.width,
            height: rendered.height,
            format: format_word(&rendered.mime).to_owned(),
            destination_relative_path: None,
        });
    }
    Ok(())
}

/// The folder part of `rel`, normalized with forward slashes and no trailing
/// slash, so folder keys match across separators.
fn normalized_parent(rel: &str) -> String {
    Path::new(rel)
        .parent()
        .map(|parent| {
            parent
                .to_string_lossy()
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_owned()
        })
        .unwrap_or_default()
}

fn folder_collision_key(root: &str, rel: &str) -> crate::publish::CollisionKey {
    collision_key(root, &normalized_parent(rel))
}

/// Whether another live indexed album already has a track directly in `folder`
/// under `root`. Fails closed (`true`) when the catalog cannot be read.
fn folder_shared(
    ctx: &PlanContext<'_>,
    root: &str,
    folder: &str,
    album_id: &str,
    rel: &str,
) -> bool {
    let prefix = if folder.is_empty() {
        String::new()
    } else {
        format!("{folder}/")
    };
    ctx.parts
        .db
        .read_blocking("management.cover_folder_shared", |conn| {
            conn.query_row(
                crate::management::sql::FOLDER_SHARED.text(),
                params![root, prefix, album_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(ManagementError::from)
        })
        .unwrap_or_else(|error| {
            tracing::warn!(%error, folder = rel, "folder's albums unreadable; its cover is kept");
            true
        })
}

/// Whether another live or missing album has a track anywhere below `folder`
/// under `root`. Fails closed (`true`) when the catalog cannot be read.
fn folder_subtree_shared(ctx: &PlanContext<'_>, root: &str, folder: &str, album_id: &str) -> bool {
    if folder.is_empty() {
        return true;
    }
    let start = format!("{folder}/");
    let end = format!("{folder}0");
    ctx.parts
        .db
        .read_blocking("management.folder_subtree_shared", |conn| {
            conn.query_row(
                crate::management::sql::FOLDER_SUBTREE_SHARED.text(),
                params![root, start, end, album_id],
                |row| row.get::<_, bool>(0),
            )
            .map_err(ManagementError::from)
        })
        .unwrap_or(true)
}

/// The album's cover file next to its tracks (external artwork):
/// written only where no cover file the profile recognises already sits,
/// in `target_folder` (for multi-disc album roots) or the track's folder.
/// With the archive's cover for the album's exact edition in hand, an album
/// that stays in its folder has that folder's one `cover.*` replaced instead
/// (see [`replace_cover`]).
fn cover_file(
    ctx: &PlanContext<'_>,
    item: &mut PlannedItem,
    extras: &super::enrich::AlbumExtras,
    dest_root: &str,
    dest_rel: &str,
    track: &CatalogTrack,
    target_folder: Option<(&str, &str)>,
) -> Result<Option<crate::publish::GeneratedOutput>, ItemReason> {
    let art = &ctx.pinned.profile.artwork;
    if !art.external_enabled || extras.local_cover {
        return Ok(None);
    }
    let Some(cover) = &extras.cover else {
        return Ok(None);
    };
    let (cover_root, dest_folder) = match target_folder {
        Some((root, folder)) => (root, folder.to_owned()),
        None => (dest_root, normalized_parent(dest_rel)),
    };
    let source_folder = normalized_parent(&track.relative_path);
    let stays = cover_root == track.root_id && dest_folder == source_folder;
    let covers = if extras.edition_cover && stays {
        cover_names(ctx, cover_root, &dest_folder)
    } else {
        Vec::new()
    };
    if let [name] = covers.as_slice()
        && let Some(format) = cover_format(name)
    {
        return replace_cover(ctx, item, cover, cover_root, &dest_folder, name, format);
    }
    let Some(rendered) =
        super::enrich::render_cover(&cover.bytes, art.external_maximum_size, art.external_format)
    else {
        return Ok(None);
    };
    let patterns: Vec<Vec<char>> = art
        .local_file_patterns
        .iter()
        .map(|pattern| pattern.to_lowercase().chars().collect())
        .collect();
    let has_cover = |root: &str, folder: &str| {
        ctx.sandbox
            .resolve_no_symlink(root, if folder.is_empty() { "." } else { folder })
            .ok()
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .is_some_and(|entries| {
                entries.flatten().any(|entry| {
                    let name: Vec<char> = entry
                        .file_name()
                        .to_string_lossy()
                        .to_lowercase()
                        .chars()
                        .collect();
                    // A `cover.*` file counts even when the profile lists
                    // no patterns: it is where this one would go.
                    name.starts_with(&['c', 'o', 'v', 'e', 'r', '.'])
                        || patterns.iter().any(|pattern| glob(pattern, &name))
                })
            })
    };
    if has_cover(cover_root, &dest_folder) || has_cover(&track.root_id, &source_folder) {
        return Ok(None);
    }
    let extension = cover_extension(&rendered.mime);
    let rel = if dest_folder.is_empty() {
        format!("cover.{extension}")
    } else {
        format!("{dest_folder}/cover.{extension}")
    };
    if folder_shared(ctx, cover_root, &dest_folder, &item.album_id, &rel) {
        item.facts.warnings.push(format!(
            "{rel} sits in a folder shared with another album, so no cover is written."
        ));
        return Ok(None);
    }
    let output = generated_output(ctx, cover_root, &rel, OutputKind::Artwork, &rendered.bytes)?;
    item.desired.artwork.push(ArtworkChoice {
        output_kind: "external_art".to_owned(),
        image_type: "front".to_owned(),
        source: "cover_art_archive".to_owned(),
        mime_type: rendered.mime.clone(),
        blob_sha256: output.sha256.clone(),
        width: rendered.width,
        height: rendered.height,
        format: format_word(&rendered.mime).to_owned(),
        destination_relative_path: Some(rel),
    });
    Ok(Some(output))
}

/// The regular files named `cover.*` (any case) directly in `folder`.
fn cover_names(ctx: &PlanContext<'_>, root: &str, folder: &str) -> Vec<String> {
    ctx.sandbox
        .resolve_no_symlink(root, if folder.is_empty() { "." } else { folder })
        .ok()
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.to_lowercase().starts_with("cover."))
                .collect()
        })
        .unwrap_or_default()
}

/// The image format a cover file's name says, for the ones a cover is
/// written in.
fn cover_format(
    name: &str,
) -> Option<droppedneedle_kernel::runtime_config::sections::ArtworkOutputFormat> {
    use droppedneedle_kernel::runtime_config::sections::ArtworkOutputFormat;
    match Path::new(name)
        .extension()
        .map(|extension| extension.to_string_lossy().to_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => Some(ArtworkOutputFormat::Jpeg),
        Some("png") => Some(ArtworkOutputFormat::Png),
        Some("webp") => Some(ArtworkOutputFormat::Webp),
        _ => None,
    }
}

/// Replace the folder's one cover file `name` with the archive's cover for
/// the album's exact edition, in the file's own name and format, so one
/// cover file stays. Left alone when it already holds that cover, when it
/// is larger and the profile never replaces with smaller, when another
/// album's tracks share the folder, or when it cannot be read. The
/// publisher sends the old one to the recycle bin and keeps its bytes for
/// undo.
fn replace_cover(
    ctx: &PlanContext<'_>,
    item: &mut PlannedItem,
    cover: &super::enrich::Cover,
    root: &str,
    folder: &str,
    name: &str,
    format: droppedneedle_kernel::runtime_config::sections::ArtworkOutputFormat,
) -> Result<Option<crate::publish::GeneratedOutput>, ItemReason> {
    let art = &ctx.pinned.profile.artwork;
    let rel = if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    };
    if folder_shared(ctx, root, folder, &item.album_id, &rel) {
        item.facts.warnings.push(format!(
            "{rel} sits in a folder shared with another album, so it is kept."
        ));
        return Ok(None);
    }
    let cap = crate::publish::REPLACED_COVER_MAX_BYTES;
    let held = ctx
        .sandbox
        .root_dir(root)
        .ok()
        .zip(ctx.sandbox.resolve_no_symlink(root, &rel).ok())
        .and_then(|(dir, path)| open_file_beneath(dir, &path, RootLinks::Follow).ok())
        .and_then(|file| {
            let mut bytes = Vec::new();
            file.take(cap + 1).read_to_end(&mut bytes).ok()?;
            (bytes.len() as u64 <= cap).then_some(bytes)
        });
    let Some(held) = held else {
        item.facts
            .warnings
            .push(format!("{rel} could not be read, so it is kept."));
        return Ok(None);
    };
    // The profile's own encoding when it gives the file's format, so a
    // cover written before reads as the same; else the file's format.
    let Some(rendered) =
        super::enrich::render_cover(&cover.bytes, art.external_maximum_size, art.external_format)
            .filter(|rendered| {
                cover_format(&format!("x.{}", cover_extension(&rendered.mime))) == Some(format)
            })
            .or_else(|| {
                super::enrich::render_cover(&cover.bytes, art.external_maximum_size, format)
            })
    else {
        return Ok(None);
    };
    let held_sha = sha256_hex(&held);
    if sha256_hex(&rendered.bytes) == held_sha {
        return Ok(None);
    }
    let larger = art.never_replace_with_smaller
        && image_size(&held).is_some_and(|(width, height)| {
            u64::from(width) * u64::from(height)
                > u64::from(rendered.width) * u64::from(rendered.height)
        });
    if larger {
        item.facts.warnings.push(format!(
            "{rel} is larger than the archive's cover, so it is kept."
        ));
        return Ok(None);
    }
    let mut output = generated_output(ctx, root, &rel, OutputKind::Artwork, &rendered.bytes)?;
    output.replaces = Some(crate::publish::Replacement {
        sha256: held_sha,
        track_id: None,
        recycle_to: String::new(),
    });
    item.desired.artwork.push(ArtworkChoice {
        output_kind: "external_art".to_owned(),
        image_type: "front".to_owned(),
        source: "cover_art_archive".to_owned(),
        mime_type: rendered.mime.clone(),
        blob_sha256: output.sha256.clone(),
        width: rendered.width,
        height: rendered.height,
        format: format_word(&rendered.mime).to_owned(),
        destination_relative_path: Some(rel),
    });
    Ok(Some(output))
}

/// The file extension a cover in `mime` is written with.
pub(crate) fn cover_extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "jpg",
    }
}

/// Drop generated outputs from `item` for which `reason` returns `Some(warning)`,
/// keeping byte estimates, diff, external artwork choices, warnings, eligibility,
/// and `desired.plan` consistent.
fn drop_generated_outputs(
    item: &mut PlannedItem,
    mut reason: impl FnMut(&crate::publish::GeneratedOutput) -> Option<String>,
) {
    let Some(plan) = item.desired.plan.as_mut() else {
        return;
    };
    let mut dropped = Vec::new();
    let mut kept = Vec::with_capacity(plan.outputs.len());
    for output in std::mem::take(&mut plan.outputs) {
        if let Some(warning) = reason(&output) {
            dropped.push((output, warning));
        } else {
            kept.push(output);
        }
    }
    plan.outputs = kept;
    if dropped.is_empty() {
        return;
    }
    for (output, warning) in dropped {
        plan.staged_bytes_estimate = plan.staged_bytes_estimate.saturating_sub(output.size);
        item.estimated_bytes = item.estimated_bytes.saturating_sub(output.size);
        let kind = output.kind.as_str();
        item.diff.generated.retain(|file| {
            !(file.kind == kind && file.destination_relative_path == output.dest_rel)
        });
        if output.kind == OutputKind::Artwork {
            item.desired.artwork.retain(|art| {
                !(art.output_kind == "external_art"
                    && art.destination_relative_path.as_deref() == Some(output.dest_rel.as_str()))
            });
        }
        if !warning.is_empty() && !item.facts.warnings.contains(&warning) {
            item.facts.warnings.push(warning);
        }
    }
    if item.eligibility == Eligibility::Eligible {
        item.eligibility = Eligibility::Warning;
    }
    if !item.diff.changes_anything() {
        item.desired.plan = None;
        item.estimated_bytes = 0;
    }
}

/// Drop generated files that would land where a sidecar moving with the
/// album lands: the album's own file wins.
fn drop_shadowed_outputs(items: &mut [PlannedItem]) {
    let taken: HashSet<crate::publish::CollisionKey> = items
        .iter()
        .filter_map(|item| item.desired.plan.as_ref())
        .flat_map(|plan| plan.sidecars.iter())
        .map(|sidecar| collision_key(&sidecar.dest_root, &sidecar.dest_rel))
        .collect();
    for item in items.iter_mut() {
        drop_generated_outputs(item, |output| {
            taken
                .contains(&collision_key(&output.dest_root, &output.dest_rel))
                .then(|| {
                    "The album's own file moves to where a generated file would go, so it is kept."
                        .to_owned()
                })
        });
    }
}

/// Destination paths and cover folders already claimed by earlier writable
/// albums in a multi-album preview, keyed with [`collision_key`] to match
/// [`CollisionGate`]'s NFC and case-fold rules.
#[derive(Debug, Default)]
pub(super) struct ClaimedDestinations {
    paths: HashSet<crate::publish::CollisionKey>,
    cover_folders: HashSet<crate::publish::CollisionKey>,
    claimed_album_roots: HashMap<crate::publish::CollisionKey, String>,
}

impl ClaimedDestinations {
    /// Seed claimed destinations from already-planned writable bundles
    /// (for example, every other bundle in a preview during inline single-album replan).
    pub(super) fn seed_bundle(&mut self, local_file_patterns: &[String], items: &[PlannedItem]) {
        if items.iter().any(|item| !item.eligibility.writes()) {
            return;
        }
        let cover_patterns: Vec<Vec<char>> = local_file_patterns
            .iter()
            .map(|pattern| {
                crate::publish::paths::fold_component(pattern)
                    .chars()
                    .collect()
            })
            .collect();
        commit_claimed_bundle(self, &cover_patterns, items);
    }
}

/// True when a sidecar filename is a cover file (`cover.*` or matching one of
/// the profile's `local_file_patterns`).
fn sidecar_is_cover(dest_rel: &str, cover_patterns: &[Vec<char>]) -> bool {
    let filename = Path::new(dest_rel)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let folded: Vec<char> = crate::publish::paths::fold_component(filename)
        .chars()
        .collect();
    folded.starts_with(&['c', 'o', 'v', 'e', 'r', '.'])
        || cover_patterns.iter().any(|pattern| glob(pattern, &folded))
}

/// Reconcile one album's planned items against destinations already claimed by
/// earlier writable albums in the same preview, and catch intra-album duplicate
/// generated outputs.
pub(super) fn resolve_preview_collisions(
    claimed: &mut ClaimedDestinations,
    local_file_patterns: &[String],
    items: &mut [PlannedItem],
) {
    if items.iter().any(|item| !item.eligibility.writes()) {
        return;
    }
    let cover_patterns: Vec<Vec<char>> = local_file_patterns
        .iter()
        .map(|pattern| {
            crate::publish::paths::fold_component(pattern)
                .chars()
                .collect()
        })
        .collect();
    let album_id = items
        .first()
        .map(|item| item.album_id.clone())
        .unwrap_or_default();
    // Check audio and moved sidecars against already-claimed paths and
    // already-claimed cover / album-root folders first.
    let mut blocked = false;
    for item in items.iter_mut() {
        let Some(plan) = item.desired.plan.as_ref() else {
            continue;
        };
        if claimed
            .paths
            .contains(&collision_key(&plan.dest_root, &plan.dest_rel))
        {
            item.block(reasons::position_collision());
            blocked = true;
            continue;
        }
        if plan.sidecars.iter().any(|sidecar| {
            claimed
                .paths
                .contains(&collision_key(&sidecar.dest_root, &sidecar.dest_rel))
                || (sidecar_is_cover(&sidecar.dest_rel, &cover_patterns) && {
                    let folder_key = folder_collision_key(&sidecar.dest_root, &sidecar.dest_rel);
                    claimed.cover_folders.contains(&folder_key)
                        || claimed
                            .claimed_album_roots
                            .get(&folder_key)
                            .is_some_and(|owner| *owner != album_id)
                })
        }) {
            item.block(reasons::sidecar_collision());
            blocked = true;
        }
    }
    if blocked {
        for item in items
            .iter_mut()
            .filter(|item| item.eligibility.writes() && item.diff.changes_anything())
        {
            item.block(reasons::bundle_blocked());
        }
        return;
    }

    // Drop cross-album and intra-album duplicate generated outputs.
    let mut bundle_output_paths = HashSet::new();
    let mut bundle_cover_folders: HashSet<crate::publish::CollisionKey> = items
        .iter()
        .filter_map(|item| item.desired.plan.as_ref())
        .flat_map(|plan| plan.sidecars.iter())
        .filter(|sidecar| sidecar_is_cover(&sidecar.dest_rel, &cover_patterns))
        .map(|sidecar| folder_collision_key(&sidecar.dest_root, &sidecar.dest_rel))
        .collect();
    for item in items.iter_mut() {
        drop_generated_outputs(item, |output| {
            let path_key = collision_key(&output.dest_root, &output.dest_rel);
            let folder_key = (output.kind == OutputKind::Artwork)
                .then(|| folder_collision_key(&output.dest_root, &output.dest_rel));
            let path_taken =
                claimed.paths.contains(&path_key) || bundle_output_paths.contains(&path_key);
            let cover_folder_taken = folder_key.as_ref().is_some_and(|key| {
                claimed.cover_folders.contains(key)
                    || bundle_cover_folders.contains(key)
                    || claimed
                        .claimed_album_roots
                        .get(key)
                        .is_some_and(|owner| *owner != album_id)
            });
            if path_taken || cover_folder_taken {
                let warning = match output.kind {
                    OutputKind::Artwork => format!(
                        "{} is already provided by another album in this preview, so this duplicate cover is skipped.",
                        output.dest_rel
                    ),
                    OutputKind::Lyrics => format!(
                        "{} is already planned by another file in this preview, so this duplicate lyrics file is skipped.",
                        output.dest_rel
                    ),
                };
                return Some(warning);
            }
            bundle_output_paths.insert(path_key);
            if let Some(key) = folder_key {
                bundle_cover_folders.insert(key);
            }
            None
        });
    }

    commit_claimed_bundle(claimed, &cover_patterns, items);
}

fn commit_claimed_bundle(
    claimed: &mut ClaimedDestinations,
    cover_patterns: &[Vec<char>],
    items: &[PlannedItem],
) {
    let album_id = items
        .first()
        .map(|item| item.album_id.clone())
        .unwrap_or_default();
    // Commit surviving claims so later albums in this preview see them,
    // including every writable album's destination track folders and common
    // multi-disc parent folder regardless of whether it writes a cover.
    let mut album_dest_root: Option<String> = None;
    let mut album_dest_folders: Vec<String> = Vec::new();
    let mut same_dest_root = true;
    for item in items.iter() {
        let Some(plan) = item.desired.plan.as_ref() else {
            continue;
        };
        claimed
            .paths
            .insert(collision_key(&plan.dest_root, &plan.dest_rel));
        let folder = parent_folder(&plan.dest_rel);
        if !folder.is_empty() && !album_id.is_empty() {
            claimed
                .claimed_album_roots
                .entry(collision_key(&plan.dest_root, &folder))
                .or_insert_with(|| album_id.clone());
            match album_dest_root.as_deref() {
                None => {
                    album_dest_root = Some(plan.dest_root.clone());
                    album_dest_folders.push(folder);
                }
                Some(root) if root == plan.dest_root => album_dest_folders.push(folder),
                Some(_) => same_dest_root = false,
            }
        }
        for sidecar in &plan.sidecars {
            claimed
                .paths
                .insert(collision_key(&sidecar.dest_root, &sidecar.dest_rel));
            if sidecar_is_cover(&sidecar.dest_rel, cover_patterns) {
                let key = folder_collision_key(&sidecar.dest_root, &sidecar.dest_rel);
                claimed.cover_folders.insert(key.clone());
                if !item.album_id.is_empty() {
                    claimed
                        .claimed_album_roots
                        .entry(key)
                        .or_insert_with(|| item.album_id.clone());
                }
            }
        }
        for output in &plan.outputs {
            claimed
                .paths
                .insert(collision_key(&output.dest_root, &output.dest_rel));
            if output.kind == OutputKind::Artwork {
                let key = folder_collision_key(&output.dest_root, &output.dest_rel);
                claimed.cover_folders.insert(key.clone());
                if !item.album_id.is_empty() {
                    claimed
                        .claimed_album_roots
                        .entry(key)
                        .or_insert_with(|| item.album_id.clone());
                }
            }
        }
    }
    if same_dest_root
        && !album_id.is_empty()
        && let Some(root) = album_dest_root.as_deref()
        && !album_dest_folders.is_empty()
        && album_dest_folders.iter().all(|f| {
            Path::new(f)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_disc_folder_name)
        })
    {
        let common_parent = parent_folder(&album_dest_folders[0]);
        if !common_parent.is_empty()
            && album_dest_folders
                .iter()
                .all(|f| parent_folder(f) == common_parent)
        {
            claimed
                .claimed_album_roots
                .entry(collision_key(root, &common_parent))
                .or_insert_with(|| album_id.clone());
        }
    }
}

/// Most files one album's ReplayGain analysis covers.
const MAX_REPLAYGAIN_TRACKS: usize = 500;

/// Measure the album's ReplayGain when the profile writes it and some file
/// needs it. Files are decoded one at a time within a time budget; an
/// album whose analysis cannot finish is left as it is, with a note.
/// Album values come only from the whole album (`whole_album`): a run on
/// single files measures their track values and leaves album values as
/// they are.
fn measure_replaygain(
    ctx: &PlanContext<'_>,
    album_id: &str,
    tracks: &[CatalogTrack],
    whole_album: bool,
    extras: &mut super::enrich::AlbumExtras,
    inspections: &mut TrackInspectionCache,
) {
    use crate::tags::loudness::{self, Unanalysed};
    use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;

    let settings = &ctx.pinned.profile.enrichment.replaygain;
    if !settings.enabled || settings.mode == ReplayGainMode::Preserve || tracks.is_empty() {
        return;
    }
    let paths: Vec<(&str, Option<(&std::path::Path, std::path::PathBuf)>)> = tracks
        .iter()
        .map(|track| {
            (
                track.id.as_str(),
                ctx.sandbox.root_dir(&track.root_id).ok().zip(
                    ctx.sandbox
                        .resolve_no_symlink(&track.root_id, &track.relative_path)
                        .ok(),
                ),
            )
        })
        .collect();
    if settings.mode == ReplayGainMode::FillMissing {
        let mut needed = vec![TagField::ReplayGainTrackGain, TagField::ReplayGainTrackPeak];
        if settings.album_aware && whole_album {
            needed.extend([TagField::ReplayGainAlbumGain, TagField::ReplayGainAlbumPeak]);
        }
        let check_healing =
            ctx.pinned.profile.metadata.enabled && ctx.pinned.profile.metadata.normalize_tags;
        let complete = paths.iter().all(|(track_id, path)| {
            path.as_ref()
                .and_then(|(root, path)| {
                    inspections
                        .document(track_id, TrackFile::new(root, path), check_healing)
                        .ok()
                })
                .is_some_and(|doc| {
                    needed
                        .iter()
                        .all(|field| doc.managed.field(*field).is_some())
                })
        });
        if complete {
            return;
        }
    }
    if ctx.enrichment_mode == super::enrich::PlanEnrichmentMode::LocalCacheOnly {
        // Local-only preview never decodes audio: use stored loudness rows from
        // SQLite if every track already has one for its current stat revision,
        // otherwise mark ReplayGain as deferred for apply.
        let stored: HashMap<String, (f64, loudness::BlockSummary)> = ctx
            .parts
            .db
            .read_blocking("management.stored_loudness", |conn| {
                let mut stmt =
                    conn.prepare_cached(crate::management::sql::ALBUM_STORED_LOUDNESS.text())?;
                let rows = stmt.query_map(
                    params![album_id],
                    crate::management::sql::StoredLoudnessRow::read,
                )?;
                let mut out = HashMap::new();
                for row in rows {
                    let row = row?;
                    if let Ok(summary) = loudness::BlockSummary::decode(&row.blocks) {
                        out.insert(row.id, (row.peak, summary));
                    }
                }
                Ok::<_, ManagementError>(out)
            })
            .unwrap_or_default();
        let album_mode = settings.album_aware && whole_album;
        if album_mode {
            if tracks.iter().all(|track| stored.contains_key(&track.id)) {
                let mut merged = loudness::BlockSummary::default();
                let mut peak = 0.0f64;
                for track in tracks {
                    if let Some((track_peak, summary)) = stored.get(&track.id) {
                        merged.merge(summary);
                        peak = peak.max(*track_peak);
                    }
                }
                let album = merged
                    .loudness()
                    .map(|value| (loudness::gain_text(value), loudness::peak_text(peak)));
                for track in tracks {
                    if let Some((peak, summary)) = stored.get(&track.id)
                        && let Some(value) = summary.loudness()
                    {
                        extras.files.entry(track.id.clone()).or_default().replaygain =
                            Some(super::enrich::ReplayGainValues {
                                track_gain: loudness::gain_text(value),
                                track_peak: loudness::peak_text(*peak),
                                album_gain: album.as_ref().map(|(gain, _)| gain.clone()),
                                album_peak: album.as_ref().map(|(_, peak)| peak.clone()),
                            });
                    }
                }
                return;
            }
            for track in tracks {
                extras.replaygain_deferred.insert(track.id.clone());
            }
            return;
        }
        for track in tracks {
            if let Some((peak, summary)) = stored.get(&track.id)
                && let Some(value) = summary.loudness()
            {
                extras.files.entry(track.id.clone()).or_default().replaygain =
                    Some(super::enrich::ReplayGainValues {
                        track_gain: loudness::gain_text(value),
                        track_peak: loudness::peak_text(*peak),
                        album_gain: None,
                        album_peak: None,
                    });
            } else {
                extras.replaygain_deferred.insert(track.id.clone());
            }
        }
        return;
    }
    if tracks.len() > MAX_REPLAYGAIN_TRACKS {
        extras.replaygain_note = Some(format!(
            "The album has more than {MAX_REPLAYGAIN_TRACKS} files, too many to measure."
        ));
        return;
    }
    let now = std::time::Instant::now();
    if now >= ctx.analysis_until {
        for track in tracks {
            extras.replaygain_deferred.insert(track.id.clone());
        }
        extras.replaygain_note = Some(
            "This run's time for measuring loudness ran out, so the next run measures it."
                .to_owned(),
        );
        return;
    }
    let deadline = (now + loudness::ALBUM_BUDGET).min(ctx.analysis_until);
    let mut measured = Vec::new();
    let mut whole = true;
    for (track_id, path) in &paths {
        let result = match path {
            Some((root, path)) => loudness::analyse_cached(TrackFile::new(root, path), deadline),
            None => Err(Unanalysed::Undecodable),
        };
        match result {
            Ok(found) => measured.push((*track_id, found)),
            Err(Unanalysed::OutOfTime | Unanalysed::Stopped) => {
                for track in tracks {
                    extras.replaygain_deferred.insert(track.id.clone());
                }
                extras.replaygain_note =
                    Some("Measuring the album took too long, so it was stopped.".to_owned());
                return;
            }
            Err(Unanalysed::Undecodable | Unanalysed::Unreadable) => {
                whole = false;
                extras.replaygain_track_notes.insert(
                    (*track_id).to_owned(),
                    "Track could not be decoded for ReplayGain.".to_owned(),
                );
            }
        }
    }
    let album = (settings.album_aware && whole && whole_album)
        .then(|| {
            let all: Vec<&loudness::TrackLoudness> =
                measured.iter().map(|(_, found)| found).collect();
            loudness::album_loudness(&all).map(|value| {
                let peak = all.iter().map(|found| found.peak).fold(0.0, f64::max);
                (loudness::gain_text(value), loudness::peak_text(peak))
            })
        })
        .flatten();
    if !whole {
        if settings.album_aware {
            extras.replaygain_note = Some(
                "Not every file of the album could be decoded, so no album gain was written."
                    .to_owned(),
            );
        }
    } else if measured.iter().all(|(_, found)| found.loudness().is_none()) {
        extras.replaygain_note =
            Some("The album is silent, so there is no loudness to measure.".to_owned());
    } else if settings.album_aware && !whole_album {
        extras.replaygain_note = Some(
            "Album gain is measured over the whole album, so pick the album to write it."
                .to_owned(),
        );
    }
    for (track_id, found) in measured {
        let Some(value) = found.loudness() else {
            continue;
        };
        extras
            .files
            .entry(track_id.to_owned())
            .or_default()
            .replaygain = Some(super::enrich::ReplayGainValues {
            track_gain: loudness::gain_text(value),
            track_peak: loudness::peak_text(found.peak),
            album_gain: album.as_ref().map(|(gain, _)| gain.clone()),
            album_peak: album.as_ref().map(|(_, peak)| peak.clone()),
        });
    }
}

/// One file the AcoustID step looks at.
pub(crate) struct AcoustIdSubject<'a> {
    pub track_id: &'a str,
    pub root_id: &'a str,
    pub relative_path: &'a str,
    pub overrides: &'a Overrides,
}

/// An automatic run's file whose AcoustID id could not be looked up: it
/// is written once AcoustID answers.
fn acoustid_unavailable() -> ItemReason {
    ItemReason {
        code: "METADATA_UNAVAILABLE".to_owned(),
        message: "AcoustID could not be asked for this file's ID, so it was not written."
            .to_owned(),
        action: "Automatic management looks again by itself.".to_owned(),
    }
}

/// The note on the file whose AcoustID values a run's time for analysing
/// audio ran out before; its plan counts AcoustID as a source not read.
const ACOUSTID_OUT_OF_TIME: &str = "AcoustID values were not worked out: this run's time for \
     analysing audio ran out, so the next run does them.";

/// How an album's AcoustID lookup went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcoustIdLookup {
    /// No file needed one, or no outside sources are attached.
    NotAsked,
    /// No key, or AcoustID refused it: the work goes ahead without ids.
    NoKey,
    Answered,
    /// AcoustID could not be reached for at least one request.
    Unavailable,
}

/// Whether the profile writes an AcoustID field into a file that holds
/// `held`: managed and not preserved, no override for it, and replace or
/// a file without a value.
fn acoustid_wanted(
    profile: &droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
    overrides: &Overrides,
    field: TagField,
    held: bool,
) -> bool {
    use droppedneedle_kernel::runtime_config::sections::FieldMode;
    let metadata = &profile.metadata;
    let Some(managed) = metadata
        .fields
        .iter()
        .find(|managed| managed.field == field.name())
    else {
        return false;
    };
    metadata.enabled
        && !metadata
            .preserve_fields
            .iter()
            .any(|name| name == field.name())
        && !overrides.fields.iter().any(|(each, _, _)| *each == field)
        && match managed.mode {
            FieldMode::Disabled | FieldMode::Preserve => false,
            FieldMode::Replace => true,
            FieldMode::FillMissing | FieldMode::Merge => !held,
        }
}

/// The AcoustID id to write for a file of `recording`: among the results
/// above the batch threshold that list the recording, the best score's
/// (the first on a tie), when it is a UUID.
fn acoustid_id_for(
    results: &[droppedneedle_providers::acoustid::BatchResult],
    recording: &str,
) -> Option<String> {
    use droppedneedle_providers::acoustid::BATCH_MIN_SCORE;
    let mut best: Option<&droppedneedle_providers::acoustid::BatchResult> = None;
    for result in results {
        let names = result
            .recordings()
            .iter()
            .any(|each| each.id.trim().eq_ignore_ascii_case(recording));
        if names
            && result.score() > BATCH_MIN_SCORE
            && best.is_none_or(|best| result.score() > best.score())
        {
            best = Some(result);
        }
    }
    let id = uuid::Uuid::try_parse(best?.id.trim()).ok()?;
    Some(id.hyphenated().to_string())
}

/// Work out the AcoustID print and id of every file the profile writes
/// them into, into `extras`. A print comes from the store when one was
/// kept for the file as it is on disk now, else from its audio, within
/// the run's analysis budget (`until`). Ids come from one AcoustID lookup
/// per album, in requests of at most twenty prints; a print of zero
/// seconds is never looked up (AcoustID answers it with nothing, which
/// would read as "no match"). A print taken from the audio is kept before
/// it is looked up, so a lookup that waits does not decode it again. With
/// `ids_only` only the files that would get an id are looked at, and no
/// print is put in `extras`. `background` looks up at background priority.
#[allow(clippy::too_many_arguments)]
pub(crate) fn acoustid_values(
    parts: &ManagementParts,
    sandbox: &Sandbox,
    profile: &droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
    subjects: &[AcoustIdSubject<'_>],
    until: std::time::Instant,
    ids_only: bool,
    background: bool,
    mode: super::enrich::PlanEnrichmentMode,
    extras: &mut super::enrich::AlbumExtras,
) -> AcoustIdLookup {
    acoustid_values_cached(
        parts, sandbox, profile, subjects, until, ids_only, background, mode, extras, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn acoustid_values_cached(
    parts: &ManagementParts,
    sandbox: &Sandbox,
    profile: &droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
    subjects: &[AcoustIdSubject<'_>],
    until: std::time::Instant,
    ids_only: bool,
    background: bool,
    mode: super::enrich::PlanEnrichmentMode,
    extras: &mut super::enrich::AlbumExtras,
    mut inspections: Option<&mut TrackInspectionCache>,
) -> AcoustIdLookup {
    use super::enrich::{AcoustIdAnswer, AcoustIdPrint, PlanEnrichmentMode};
    use droppedneedle_providers::acoustid::{MAX_BATCH, Unanswered};

    let check_healing = profile.metadata.enabled && profile.metadata.normalize_tags;
    let port = &*parts.enrichment;
    // Without a key no id is looked up, so a file that wants only an id
    // is not decoded.
    let mut keyed: Option<bool> = None;
    let mut outcome = AcoustIdLookup::NotAsked;
    let mut out_of_time: Option<&str> = None;
    // The file whose plan says why ids were left out.
    let mut first_wanting_id: Option<&str> = None;
    // (track, stat revision, print, recording)
    let mut lookups: Vec<(&str, String, AcoustIdPrint, String)> = Vec::new();
    for subject in subjects {
        // A file the profile writes neither field into is not read.
        let may_print = !ids_only
            && acoustid_wanted(
                profile,
                subject.overrides,
                TagField::AcoustIdFingerprint,
                false,
            );
        let may_id = acoustid_wanted(profile, subject.overrides, TagField::AcoustIdId, false);
        if !may_print && !may_id {
            continue;
        }
        let Ok(path) = sandbox.resolve_no_symlink(subject.root_id, subject.relative_path) else {
            continue;
        };
        let Ok(root) = sandbox.root_dir(subject.root_id) else {
            continue;
        };
        let file = TrackFile::new(root, &path);
        if !tags::format_for_path(&path).is_ok_and(tags::save::writable) {
            continue;
        }
        let doc_owned;
        let doc = if let Some(cache) = inspections.as_deref_mut() {
            let Ok(doc) = cache.document(subject.track_id, file, check_healing) else {
                continue;
            };
            doc
        } else {
            let Ok(doc) = crate::publish::staging::document_from_file(file) else {
                continue;
            };
            doc_owned = doc;
            &doc_owned
        };
        let held = |field: TagField| {
            doc.managed
                .field(field)
                .is_some_and(|values| !values.is_empty())
        };
        let want_print = !ids_only
            && acoustid_wanted(
                profile,
                subject.overrides,
                TagField::AcoustIdFingerprint,
                held(TagField::AcoustIdFingerprint),
            );
        let recording = match parts.identify_store.track_identity(subject.track_id) {
            Ok(mapping) => mapping
                .and_then(|mapping| mapping.recording_mbid)
                .filter(|recording| !recording.trim().is_empty()),
            Err(error) => {
                tracing::warn!(
                    %error,
                    track = subject.track_id,
                    "the file's match could not be read; no AcoustID values for it this run"
                );
                continue;
            }
        };
        let mut want_id = recording.is_some()
            && acoustid_wanted(
                profile,
                subject.overrides,
                TagField::AcoustIdId,
                held(TagField::AcoustIdId),
            );
        if want_id {
            first_wanting_id.get_or_insert(subject.track_id);
            let has_key = *keyed.get_or_insert_with(|| {
                super::enrich::wait(Box::pin(async {
                    Ok::<_, String>(port.acoustid_lookup(&[], background).await)
                })) != Some(AcoustIdAnswer::NoKey)
            });
            if !has_key {
                outcome = AcoustIdLookup::NoKey;
                want_id = false;
            }
        }
        if !want_print && !want_id {
            continue;
        }
        if mode == PlanEnrichmentMode::LocalCacheOnly {
            let stored = path.symlink_metadata().ok().and_then(|meta| {
                let revision = crate::scan::exact_stat_revision(
                    meta.len(),
                    crate::scan::mtime_ns_from_metadata(&meta),
                );
                parts
                    .identify_store
                    .fingerprint(subject.track_id, &revision)
                    .ok()
                    .flatten()
            });
            if want_print {
                if let Some((print, _)) = &stored {
                    extras
                        .files
                        .entry(subject.track_id.to_owned())
                        .or_default()
                        .acoustid_print = Some(print.clone());
                } else {
                    extras.acoustid_deferred.insert(subject.track_id.to_owned());
                }
            }
            if want_id {
                extras.acoustid_deferred.insert(subject.track_id.to_owned());
            }
            continue;
        }
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        let revision = crate::scan::exact_stat_revision(
            meta.len(),
            crate::scan::mtime_ns_from_metadata(&meta),
        );
        // A stored print that cannot be read is logged and taken from the
        // audio again: that gives the same print.
        let stored = parts
            .identify_store
            .fingerprint(subject.track_id, &revision)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, track = subject.track_id, "stored fingerprint unreadable");
                None
            });
        let print = match stored {
            Some((print, duration_seconds)) => AcoustIdPrint {
                print,
                duration_seconds,
            },
            None if std::time::Instant::now() >= until => {
                out_of_time.get_or_insert(subject.track_id);
                continue;
            }
            None => match tags::generate_fingerprint(file) {
                Ok(found) if !found.fingerprint.is_empty() => {
                    if let Err(error) = parts.identify_store.keep_fingerprint(
                        subject.track_id,
                        &revision,
                        &found.fingerprint,
                        found.duration_seconds,
                    ) {
                        tracing::warn!(%error, track = subject.track_id, "fingerprint not kept");
                    }
                    AcoustIdPrint {
                        print: found.fingerprint,
                        duration_seconds: found.duration_seconds,
                    }
                }
                Ok(_) => continue,
                Err(error) => {
                    tracing::info!(%error, track = subject.track_id, "AcoustID print failed");
                    continue;
                }
            },
        };
        if want_print {
            extras
                .files
                .entry(subject.track_id.to_owned())
                .or_default()
                .acoustid_print = Some(print.print.clone());
        }
        if want_id
            && print.duration_seconds > 0
            && let Some(recording) = recording
        {
            lookups.push((subject.track_id, revision, print, recording));
        }
    }
    if let Some(track) = out_of_time {
        extras
            .acoustid_notes
            .push((track.to_owned(), ACOUSTID_OUT_OF_TIME.to_owned()));
    }
    let mut unanswered: Option<Unanswered> = None;
    let mut refused = false;
    let mut settings_unreadable = false;
    for (index, chunk) in lookups.chunks(MAX_BATCH).enumerate() {
        let prints: Vec<AcoustIdPrint> =
            chunk.iter().map(|(_, _, print, _)| print.clone()).collect();
        let answer = super::enrich::wait(Box::pin(async {
            Ok::<_, String>(port.acoustid_lookup(&prints, background).await)
        }))
        .unwrap_or(AcoustIdAnswer::Unavailable(Unanswered::Failed));
        let results = match answer {
            AcoustIdAnswer::Answered(results) => results,
            AcoustIdAnswer::NoKey => {
                outcome = AcoustIdLookup::NoKey;
                break;
            }
            AcoustIdAnswer::KeyRefused => {
                refused = true;
                outcome = AcoustIdLookup::NoKey;
                break;
            }
            answer @ (AcoustIdAnswer::Unavailable(_) | AcoustIdAnswer::SettingsUnreadable) => {
                match answer {
                    AcoustIdAnswer::Unavailable(why) => unanswered = Some(why),
                    _ => settings_unreadable = true,
                }
                outcome = AcoustIdLookup::Unavailable;
                // The files whose ids wait, this chunk's and every
                // later one's.
                extras.acoustid_waiting.extend(
                    lookups[index * MAX_BATCH..]
                        .iter()
                        .map(|(track, ..)| (*track).to_owned()),
                );
                break;
            }
        };
        outcome = AcoustIdLookup::Answered;
        for ((track, revision, print, recording), results) in chunk.iter().zip(&results) {
            let matched = results.iter().any(|result| {
                result.score() > droppedneedle_providers::acoustid::BATCH_MIN_SCORE
                    && !result.recordings().is_empty()
            });
            if let Err(error) = parts.identify_store.save_fingerprint(
                track,
                revision,
                &print.print,
                print.duration_seconds,
                matched,
            ) {
                tracing::warn!(%error, track, "fingerprint not kept");
            }
            if let Some(id) = acoustid_id_for(results, recording) {
                extras
                    .files
                    .entry((*track).to_owned())
                    .or_default()
                    .acoustid_id = Some(id);
            }
        }
    }
    let note = match (outcome, unanswered) {
        (AcoustIdLookup::Unavailable, _) if settings_unreadable => Some(
            "The library settings could not be read; the files keep their AcoustID IDs.".to_owned(),
        ),
        (AcoustIdLookup::NoKey, _) if refused => Some(
            "AcoustID refused the key in Settings > Library; the files keep their AcoustID IDs."
                .to_owned(),
        ),
        (AcoustIdLookup::NoKey, _) => Some(
            "AcoustID IDs need an AcoustID key in Settings > Library; the files keep theirs."
                .to_owned(),
        ),
        (AcoustIdLookup::Unavailable, Some(Unanswered::Paused)) => {
            Some("AcoustID asked for a pause; the files keep their AcoustID IDs.".to_owned())
        }
        (AcoustIdLookup::Unavailable, Some(Unanswered::Code(code))) => Some(format!(
            "AcoustID answered with error {code}; the files keep their AcoustID IDs."
        )),
        (AcoustIdLookup::Unavailable, _) => {
            Some("AcoustID could not be reached; the files keep their AcoustID IDs.".to_owned())
        }
        _ => None,
    };
    if let (Some(note), Some(track)) = (note, first_wanting_id) {
        extras.acoustid_notes.push((track.to_owned(), note));
    }
    outcome
}

/// Most sidecar files one album may carry, and most directory entries
/// looked at to find them.
const MAX_SIDECARS: usize = 1_000;
const MAX_SIDECAR_ENTRIES: usize = 10_000;

/// Shell-style match with `*` and `?`, on already NFC + case-folded text.
/// Iterative two-pointer matching avoids exponential backtracking on patterns
/// with many `*` wildcards (O(N*M) worst case, O(1) extra space).
pub(crate) fn glob(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star_p: Option<usize> = None;
    let mut star_t: usize = 0;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star_p = Some(p);
            star_t = t;
            p += 1;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// Case-insensitive shell-style glob match where `text_lower` is already
/// lowercased.
pub(crate) fn glob_ci(pattern: &str, text_lower: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text_lower.chars().collect();
    glob(&p, &t)
}

/// True when a sidecar pattern matches `relative` (folded). Patterns with
/// a slash match the path below the album folder; others match files in
/// the album folder itself.
pub(crate) fn sidecar_match(patterns: &[Vec<char>], relative: &str) -> bool {
    let text: Vec<char> = relative.chars().collect();
    patterns
        .iter()
        .any(|pattern| (pattern.contains(&'/') || !relative.contains('/')) && glob(pattern, &text))
}

/// Files below `dir` relative to it, sorted, skipping symlinked folders.
/// `None` when the folder is too large to walk or a matching file is a
/// symbolic link.
pub(crate) fn sidecar_candidates(
    dir: &Path,
    deep: bool,
    patterns: &[Vec<char>],
) -> Option<Vec<String>> {
    let mut found = Vec::new();
    let mut pending = vec![String::new()];
    let mut examined = 0;
    while let Some(prefix) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(dir.join(&prefix)) else {
            continue;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            examined += 1;
            if examined > MAX_SIDECAR_ENTRIES {
                return None;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let folded = crate::publish::paths::fold_component(&relative);
            if kind.is_dir() {
                if deep {
                    pending.push(relative);
                }
                continue;
            }
            if !sidecar_match(patterns, &folded) {
                continue;
            }
            if kind.is_symlink() {
                return None;
            }
            if kind.is_file() && tags::format_for_path(Path::new(&relative)).is_err() {
                found.push(relative);
            }
        }
    }
    if found.len() > MAX_SIDECARS {
        return None;
    }
    found.sort();
    Some(found)
}

/// Folded filename stem of a relative path (empty if none).
fn folded_file_stem(rel: &str) -> String {
    Path::new(rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(crate::publish::paths::fold_component)
        .unwrap_or_default()
}

/// Folded stems of audio files staying in `(root, dir)` (audio files on disk
/// inside `dir` that are NOT moving out as part of this album bundle).
fn staying_audio_stems(
    ctx: &PlanContext<'_>,
    root: &str,
    dir: &str,
    moving_audio_sources: &HashSet<crate::publish::CollisionKey>,
) -> HashSet<String> {
    let mut stems = HashSet::new();
    let Ok(dir_abs) = ctx
        .sandbox
        .resolve_no_symlink(root, if dir.is_empty() { "." } else { dir })
    else {
        return stems;
    };
    let Ok(entries) = std::fs::read_dir(&dir_abs) else {
        return stems;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with(crate::publish::HIDDEN_PREFIX) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !(meta.file_type().is_file() || meta.file_type().is_symlink()) {
            continue;
        }
        if tags::format_for_path(Path::new(&name)).is_err() {
            continue;
        }
        let rel = if dir.is_empty() {
            name.clone()
        } else {
            format!("{dir}/{name}")
        };
        if !moving_audio_sources.contains(&collision_key(root, &rel)) {
            let stem = folded_file_stem(&name);
            if !stem.is_empty() {
                stems.insert(stem);
            }
        }
    }
    stems
}

/// True when `source_dir` holds audio from another catalog album OR any
/// untracked/excluded audio file on disk outside this album's moving audio
/// items.
fn folder_is_shared_on_disk_or_catalog(
    ctx: &PlanContext<'_>,
    source_root: &str,
    source_dir: &str,
    album_id: &str,
    bundle_audio_sources: &HashSet<crate::publish::CollisionKey>,
) -> bool {
    if folder_shared(ctx, source_root, source_dir, album_id, source_dir) {
        return true;
    }
    !staying_audio_stems(ctx, source_root, source_dir, bundle_audio_sources).is_empty()
}

/// True when `segment` looks like a disc/medium subfolder (e.g. `Disc 1`,
/// `CD2`, `Disk 01`, `Medium 1`, `Side A`, `Vinyl 1`), never an album folder
/// like `Album (Disc 1)`.
fn is_disc_folder_name(segment: &str) -> bool {
    let lower = segment.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower.chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    for prefix in [
        "disc", "disk", "cd", "medium", "media", "side", "vol", "volume", "part", "vinyl", "lp",
        "tape", "cassette", "sacd", "dvd", "bluray", "blu-ray",
    ] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && (rest.is_empty()
                || rest.starts_with(|c: char| {
                    c.is_ascii_whitespace() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')
                }))
        {
            return true;
        }
    }
    false
}

/// Compute the multi-disc album root directory `(dest_root, common_dir)` if
/// the album's planned track folders share a safe album-root ancestor.
/// Returns `None` when the album spans roots or fails any safety guard
/// (never climbs into the library root or an artist folder like
/// `Artist/Album (Disc 1)` + `Artist/Album (Disc 2)`).
fn compute_album_root(
    ctx: &PlanContext<'_>,
    album_id: &str,
    tracks: &[CatalogTrack],
    items: &[PlannedItem],
) -> Option<(String, String)> {
    let mut dest_roots: HashSet<&str> = HashSet::new();
    let mut dest_folders: Vec<String> = Vec::new();
    let mut seen_folders: HashSet<String> = HashSet::new();
    for item in items {
        let root = item.dest_root.as_deref().unwrap_or(&item.source_root);
        let rel = item.dest_rel.as_deref().unwrap_or(&item.source_rel);
        dest_roots.insert(root);
        let folder = parent_folder(rel);
        if seen_folders.insert(folder.clone()) {
            dest_folders.push(folder);
        }
    }
    if dest_roots.len() != 1 || dest_folders.is_empty() {
        return None;
    }
    let dest_root = (*dest_roots.iter().next()?).to_owned();
    if dest_folders.len() == 1 {
        return Some((dest_root, dest_folders.into_iter().next()?));
    }
    // Longest common path-component prefix of all destination folders.
    let split: Vec<Vec<&str>> = dest_folders
        .iter()
        .map(|f| {
            if f.is_empty() {
                Vec::new()
            } else {
                f.split('/').collect()
            }
        })
        .collect();
    let min_len = split.iter().map(Vec::len).min().unwrap_or(0);
    let mut common_parts: Vec<&str> = Vec::new();
    for i in 0..min_len {
        let candidate = split[0][i];
        if split.iter().all(|parts| parts[i] == candidate) {
            common_parts.push(candidate);
        } else {
            break;
        }
    }
    // Guard 1: never the library root "".
    if common_parts.is_empty() {
        return None;
    }
    let common_dir = common_parts.join("/");
    let prefix = format!("{common_dir}/");
    // Guard 2: depth / disc-parent guard. Every destination folder must be
    // a direct disc/medium child of `common_dir`, OR `common_dir` is the
    // album's sole existing source folder (flat `Album/` -> `Album/Disc 1/`).
    let source_dirs: HashSet<(&str, String)> = tracks
        .iter()
        .map(|t| (t.root_id.as_str(), parent_folder(&t.relative_path)))
        .collect();
    let sole_source =
        source_dirs.len() == 1 && source_dirs.contains(&(dest_root.as_str(), common_dir.clone()));
    let all_disc_children = dest_folders.iter().all(|f| {
        f.strip_prefix(&prefix)
            .is_some_and(|rest| !rest.contains('/') && is_disc_folder_name(rest))
    });
    if !all_disc_children && !sole_source {
        return None;
    }
    // Guard 3: catalog subtree guard (no other album anywhere under common_dir/).
    if folder_subtree_shared(ctx, &dest_root, &common_dir, album_id) {
        return None;
    }
    // Guard 4: disk sibling guard (if common_dir exists on disk, no untracked
    // audio or unrelated subdirectories live directly inside common_dir).
    if let Ok(common_abs) = ctx.sandbox.resolve_no_symlink(&dest_root, &common_dir)
        && common_abs.symlink_metadata().is_ok_and(|m| m.is_dir())
    {
        let bundle_audio: HashSet<_> = tracks
            .iter()
            .map(|t| collision_key(&t.root_id, &t.relative_path))
            .collect();
        if !staying_audio_stems(ctx, &dest_root, &common_dir, &bundle_audio).is_empty() {
            return None;
        }
        let mut allowed_child_dirs: HashSet<String> = HashSet::new();
        for f in &dest_folders {
            if let Some(child) = f.strip_prefix(&prefix).and_then(|r| r.split('/').next()) {
                allowed_child_dirs.insert(crate::publish::paths::fold_component(child));
            }
        }
        for (src_root, src_dir) in &source_dirs {
            if src_root != &dest_root {
                continue;
            }
            if let Some(child) = src_dir
                .strip_prefix(&prefix)
                .and_then(|r| r.split('/').next())
            {
                allowed_child_dirs.insert(crate::publish::paths::fold_component(child));
            }
        }
        let Ok(entries) = std::fs::read_dir(&common_abs) else {
            return None;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return None;
            };
            let Ok(ft) = entry.file_type() else {
                return None;
            };
            if ft.is_symlink() {
                return None;
            }
            let name = entry.file_name().to_str().map(str::to_owned)?;
            if !ft.is_dir() {
                continue;
            }
            if name.starts_with(crate::publish::HIDDEN_PREFIX) {
                continue;
            }
            let folded = crate::publish::paths::fold_component(&name);
            if !allowed_child_dirs.contains(&folded) {
                return None;
            }
        }
    }
    Some((dest_root, common_dir))
}

/// Place the album's generated external cover after all track destinations
/// are known, using `album_root` for multi-disc albums so `cover.jpg` lands
/// at `Artist/Album/cover.jpg` rather than `Artist/Album/Disc 1/cover.jpg`.
fn plan_album_cover(
    ctx: &PlanContext<'_>,
    extras: &super::enrich::AlbumExtras,
    tracks: &[CatalogTrack],
    items: &mut [PlannedItem],
    album_root: Option<&(String, String)>,
) {
    let Some(owner_id) = extras.cover_owner.as_deref() else {
        return;
    };
    let Some((index, track)) = tracks
        .iter()
        .enumerate()
        .find(|(_, track)| track.id == owner_id)
    else {
        return;
    };
    let item = &mut items[index];
    if !item.eligibility.writes() {
        return;
    }
    let dest_root = item
        .dest_root
        .clone()
        .unwrap_or_else(|| track.root_id.clone());
    let dest_rel = item
        .dest_rel
        .clone()
        .unwrap_or_else(|| track.relative_path.clone());
    let target = album_root.map(|(r, d)| (r.as_str(), d.as_str()));
    match cover_file(ctx, item, extras, &dest_root, &dest_rel, track, target) {
        Ok(Some(output)) => {
            item.diff.generated.push(super::models::GeneratedFile {
                kind: output.kind.as_str().to_owned(),
                destination_relative_path: output.dest_rel.clone(),
            });
            item.estimated_bytes += output.size;
            if let Some(plan) = item.desired.plan.as_mut() {
                plan.staged_bytes_estimate += output.size;
                plan.outputs.push(output);
            }
        }
        Ok(None) => {
            if !item.diff.changes_anything() {
                item.desired.plan = None;
                item.estimated_bytes = 0;
            }
        }
        Err(reason) => item.block(reason),
    }
    if !item.facts.warnings.is_empty() && item.eligibility == Eligibility::Eligible {
        item.eligibility = Eligibility::Warning;
    }
}

/// Sidecars (track-stem `.lrc`/`.ttml`, cover art, cue sheets, logs, `.m3u`/`.m3u8`)
/// travel with the album. Track-stem lyrics rename alongside their track even
/// in-place (`source_dir == dest_dir`), shared folders keep folder-level
/// sidecars in place with a warning, and `.m3u`/`.m3u8` playlists rewrite
/// relative entries for moved tracks.
fn plan_sidecars(
    ctx: &PlanContext<'_>,
    album_id: &str,
    items: &mut [PlannedItem],
    album_root: Option<&(String, String)>,
) {
    let organization = &ctx.pinned.profile.organization;
    if !organization.move_sidecars || organization.sidecar_patterns.is_empty() {
        return;
    }
    let patterns: Vec<Vec<char>> = organization
        .sidecar_patterns
        .iter()
        .map(|pattern| {
            crate::publish::paths::fold_component(pattern)
                .chars()
                .collect()
        })
        .collect();
    let audio_dests: HashSet<_> = items
        .iter()
        .filter_map(|item| item.desired.plan.as_ref())
        .map(|plan| collision_key(&plan.dest_root, &plan.dest_rel))
        .collect();
    let bundle_audio_sources: HashSet<_> = items
        .iter()
        .map(|item| collision_key(&item.source_root, &item.source_rel))
        .collect();
    let moving_audio_sources: HashSet<_> = items
        .iter()
        .filter_map(|item| item.desired.plan.as_ref())
        .filter(|plan| plan.kind == PlanKind::Move)
        .map(|plan| collision_key(&plan.source_root, &plan.source_rel))
        .collect();
    let audio_moves: Vec<crate::publish::playlist::AudioMove> = items
        .iter()
        .filter_map(|item| item.desired.plan.as_ref())
        .filter(|plan| plan.kind == PlanKind::Move)
        .map(|plan| crate::publish::playlist::AudioMove {
            source_root: plan.source_root.clone(),
            source_rel: plan.source_rel.clone(),
            dest_root: plan.dest_root.clone(),
            dest_rel: plan.dest_rel.clone(),
        })
        .collect();

    let mut seen: HashSet<crate::publish::CollisionKey> = HashSet::new();
    let mut consumed_sources: HashSet<crate::publish::CollisionKey> = HashSet::new();

    // Part A: Track-stem `.lrc`/`.ttml` rename for EVERY moving track,
    // including in-place renames (`source_dir == dest_dir`).
    plan_track_stem_sidecars(
        ctx,
        items,
        &patterns,
        &audio_dests,
        &moving_audio_sources,
        &mut seen,
        &mut consumed_sources,
    );

    // Part B: Folder-level sidecars (exclusive source folders only) and
    // companion `.m3u`/`.m3u8` rewriting (both moved and in-place).
    let mut source_folders: HashSet<(String, String)> = HashSet::new();
    let firsts: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| {
            let plan = item.desired.plan.as_ref()?;
            let folder = parent_folder(&plan.source_rel);
            (plan.kind == PlanKind::Move
                && source_folders.insert((plan.source_root.clone(), folder)))
            .then_some(index)
        })
        .collect();
    let single_source_folder = source_folders.len() == 1;
    for index in firsts {
        plan_folder_sidecars(
            ctx,
            album_id,
            items,
            index,
            &patterns,
            &audio_dests,
            &bundle_audio_sources,
            &audio_moves,
            single_source_folder.then_some(album_root).flatten(),
            &consumed_sources,
            &mut seen,
        );
    }
}

/// Rename track-stem `.lrc` / `.ttml` sidecars for every `PlanKind::Move`
/// track (including `source_dir == dest_dir`), unless another staying audio
/// file in `source_dir` shares the same stem.
fn plan_track_stem_sidecars(
    ctx: &PlanContext<'_>,
    items: &mut [PlannedItem],
    patterns: &[Vec<char>],
    audio_dests: &HashSet<crate::publish::CollisionKey>,
    moving_audio_sources: &HashSet<crate::publish::CollisionKey>,
    seen: &mut HashSet<crate::publish::CollisionKey>,
    consumed_sources: &mut HashSet<crate::publish::CollisionKey>,
) {
    // Cache direct `.lrc`/`.ttml` entries and staying audio stems per source folder.
    type LyricEntries = Vec<(String, String, String)>;
    let mut dir_lyrics: HashMap<(String, String), LyricEntries> = HashMap::new();
    let mut dir_staying: HashMap<(String, String), HashSet<String>> = HashMap::new();

    // First pass: identify all moving track-stem sidecars so swaps
    // (`01.lrc <-> 02.lrc`) see each other's source as freed.
    struct StemCandidate {
        item_index: usize,
        source_root: String,
        source_rel: String,
        dest_root: String,
        dest_rel: String,
    }
    let mut candidates: Vec<StemCandidate> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some(plan) = item.desired.plan.as_ref() else {
            continue;
        };
        if plan.kind != PlanKind::Move {
            continue;
        }
        let source_dir = parent_folder(&plan.source_rel);
        if source_dir.is_empty() {
            continue;
        }
        let src_stem = folded_file_stem(&plan.source_rel);
        let Some(dst_stem_raw) = Path::new(&plan.dest_rel)
            .file_stem()
            .and_then(|s| s.to_str())
        else {
            continue;
        };
        if src_stem.is_empty() || dst_stem_raw.is_empty() {
            continue;
        }
        let dir_key = (plan.source_root.clone(), source_dir.clone());
        let staying = dir_staying.entry(dir_key.clone()).or_insert_with(|| {
            staying_audio_stems(ctx, &plan.source_root, &source_dir, moving_audio_sources)
        });
        if staying.contains(&src_stem) {
            continue;
        }
        let entries = dir_lyrics.entry(dir_key).or_insert_with(|| {
            let Ok(dir_abs) = ctx
                .sandbox
                .resolve_no_symlink(&plan.source_root, &source_dir)
            else {
                return Vec::new();
            };
            let Ok(read) = std::fs::read_dir(&dir_abs) else {
                return Vec::new();
            };
            let mut found: Vec<(String, String, String)> = Vec::new();
            for entry in read.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                let Some(ext) = Path::new(&name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_owned)
                else {
                    continue;
                };
                if !(ext.eq_ignore_ascii_case("lrc") || ext.eq_ignore_ascii_case("ttml")) {
                    continue;
                }
                if !sidecar_match(patterns, &crate::publish::paths::fold_component(&name)) {
                    continue;
                }
                let stem = folded_file_stem(&name);
                if !stem.is_empty() {
                    found.push((name, stem, ext));
                }
            }
            found.sort();
            found
        });
        let dest_dir = parent_folder(&plan.dest_rel);
        for (name, stem, ext) in entries.iter() {
            if *stem != src_stem {
                continue;
            }
            let source_rel = format!("{source_dir}/{name}");
            let dest_rel = if dest_dir.is_empty() {
                format!("{dst_stem_raw}.{ext}")
            } else {
                format!("{dest_dir}/{dst_stem_raw}.{ext}")
            };
            let src_key = collision_key(&plan.source_root, &source_rel);
            consumed_sources.insert(src_key);
            if plan.source_root == plan.dest_root && source_rel == dest_rel {
                continue;
            }
            candidates.push(StemCandidate {
                item_index: index,
                source_root: plan.source_root.clone(),
                source_rel,
                dest_root: plan.dest_root.clone(),
                dest_rel,
            });
        }
    }

    let freed_paths: HashSet<_> = candidates
        .iter()
        .filter_map(|c| {
            ctx.sandbox
                .resolve_no_symlink(&c.source_root, &c.source_rel)
                .ok()
        })
        .collect();

    for cand in candidates {
        let excluded = ctx.registry.resolve(&cand.dest_root).is_none_or(|root| {
            root.policy_for(&root.path.join(&cand.dest_rel)) == EffectivePolicy::Excluded
        });
        if excluded {
            items[cand.item_index].block(reasons::root_read_only());
            continue;
        }
        let key = collision_key(&cand.dest_root, &cand.dest_rel);
        let src_abs = ctx
            .sandbox
            .resolve_no_symlink(&cand.source_root, &cand.source_rel)
            .ok();
        let disk_occupied = ctx
            .sandbox
            .resolve_no_symlink(&cand.dest_root, &cand.dest_rel)
            .map_or(true, |path| {
                let occupied_on_disk = path.symlink_metadata().is_ok()
                    && !src_abs.as_ref().is_some_and(|src| {
                        src == &path || crate::publish::paths::same_file(src, &path)
                    })
                    && !freed_paths
                        .iter()
                        .any(|f| f == &path || crate::publish::paths::same_file(f, &path));
                occupied_on_disk || folded_sibling_exists(&path, &freed_paths, src_abs.as_deref())
            });
        let occupied = audio_dests.contains(&key) || !seen.insert(key) || disk_occupied;
        if occupied {
            items[cand.item_index].block(reasons::sidecar_collision());
            continue;
        }
        let fingerprint = ctx
            .sandbox
            .resolve_no_symlink(&cand.source_root, &cand.source_rel)
            .and_then(|path| {
                if ctx.hash_source_files {
                    crate::publish::paths::hash_regular_file(&path).map(|hashed| FileFingerprint {
                        size: hashed.size,
                        sha256: hashed.sha256,
                        stat: Some(hashed.stat),
                    })
                } else {
                    crate::publish::paths::stat_regular_file(&path).map(|size| FileFingerprint {
                        size,
                        sha256: String::new(),
                        stat: None,
                    })
                }
            });
        let Ok(fingerprint) = fingerprint else {
            items[cand.item_index].block(reasons::sidecar_unreadable());
            continue;
        };
        let sidecar = crate::publish::planner::SidecarPlan {
            source_root: cand.source_root,
            source_rel: cand.source_rel.clone(),
            dest_root: cand.dest_root,
            dest_rel: cand.dest_rel.clone(),
            fingerprint,
            rewritten: None,
        };
        let item = &mut items[cand.item_index];
        item.diff.sidecars.push(SidecarMove {
            source_relative_path: cand.source_rel,
            destination_relative_path: cand.dest_rel,
        });
        if let Some(plan) = item.desired.plan.as_mut() {
            plan.staged_bytes_estimate += sidecar.fingerprint.size;
            item.estimated_bytes += sidecar.fingerprint.size;
            if !plan.capabilities.contains(&Capability::Sidecars) {
                plan.capabilities.push(Capability::Sidecars);
            }
            plan.sidecars.push(sidecar);
        }
    }
}

/// Sidecars of one moving folder, carried by the item at `index`.
#[allow(clippy::too_many_arguments)]
fn plan_folder_sidecars(
    ctx: &PlanContext<'_>,
    album_id: &str,
    items: &mut [PlannedItem],
    index: usize,
    patterns: &[Vec<char>],
    audio: &HashSet<crate::publish::CollisionKey>,
    bundle_audio_sources: &HashSet<crate::publish::CollisionKey>,
    audio_moves: &[crate::publish::playlist::AudioMove],
    album_root: Option<&(String, String)>,
    consumed_sources: &HashSet<crate::publish::CollisionKey>,
    seen: &mut HashSet<crate::publish::CollisionKey>,
) {
    let Some(plan) = items[index].desired.plan.clone() else {
        return;
    };
    let source_dir = parent_folder(&plan.source_rel);
    let (dest_root, dest_dir) = match album_root {
        Some((root, common_dir)) if root == &plan.dest_root => (root.clone(), common_dir.clone()),
        _ => (plan.dest_root.clone(), parent_folder(&plan.dest_rel)),
    };
    let in_same_dir = source_dir == dest_dir && plan.source_root == dest_root;
    if in_same_dir && audio_moves.is_empty() {
        return;
    }
    if source_dir.is_empty() {
        if !in_same_dir {
            items[index].facts.warnings.push(
                "Files that travel with albums (cover.jpg, .cue sheets) are not moved for an album at the top of a library folder."
                    .to_owned(),
            );
            if items[index].eligibility == Eligibility::Eligible {
                items[index].eligibility = Eligibility::Warning;
            }
        }
        return;
    }
    // Never steal folder-level sidecars out of a folder shared with
    // another catalog album or untracked audio on disk.
    if folder_is_shared_on_disk_or_catalog(
        ctx,
        &plan.source_root,
        &source_dir,
        album_id,
        bundle_audio_sources,
    ) {
        if !in_same_dir {
            items[index]
                .facts
                .warnings
                .push("Shared folder: album sidecars left in place.".to_owned());
            if items[index].eligibility == Eligibility::Eligible {
                items[index].eligibility = Eligibility::Warning;
            }
        }
        return;
    }
    let deep = patterns.iter().any(|pattern| pattern.contains(&'/'));
    let Ok(source_path) = ctx
        .sandbox
        .resolve_no_symlink(&plan.source_root, &source_dir)
    else {
        items[index].block(reasons::sidecar_unreadable());
        return;
    };
    let Some(found) = sidecar_candidates(&source_path, deep, patterns) else {
        items[index].block(reasons::sidecar_unreadable());
        return;
    };
    let mut sidecars = Vec::new();
    let empty_freed: HashSet<PathBuf> = HashSet::new();
    for relative in found {
        let source_rel = format!("{source_dir}/{relative}");
        if consumed_sources.contains(&collision_key(&plan.source_root, &source_rel)) {
            continue;
        }
        let is_playlist = crate::publish::playlist::is_playlist_path(&relative);
        // When `source_dir == dest_dir`, skip non-playlist sidecars (no-op);
        // `.m3u`/`.m3u8` may still need an in-place rewrite if track names changed.
        if in_same_dir && !is_playlist {
            continue;
        }
        let dest_rel = if dest_dir.is_empty() {
            relative.clone()
        } else {
            format!("{dest_dir}/{relative}")
        };
        let mut rewritten: Option<FileFingerprint> = None;
        if is_playlist && !audio_moves.is_empty() {
            let cap = crate::publish::playlist::MAX_PLAYLIST_BYTES as u64;
            let raw_bytes = ctx
                .sandbox
                .root_dir(&plan.source_root)
                .ok()
                .zip(
                    ctx.sandbox
                        .resolve_no_symlink(&plan.source_root, &source_rel)
                        .ok(),
                )
                .and_then(|(dir, path)| open_file_beneath(dir, &path, RootLinks::Follow).ok())
                .and_then(|file| {
                    let mut bytes = Vec::new();
                    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
                    Some(bytes)
                });
            let Some(raw_bytes) = raw_bytes else {
                items[index].block(reasons::sidecar_unreadable());
                return;
            };
            let playlist_src_dir = parent_folder(&source_rel);
            let playlist_dst_dir = parent_folder(&dest_rel);
            match crate::publish::playlist::rewrite_playlist(
                &raw_bytes,
                &plan.source_root,
                &playlist_src_dir,
                &dest_root,
                &playlist_dst_dir,
                audio_moves,
            ) {
                crate::publish::playlist::PlaylistRewrite::Rewritten(new_bytes) => {
                    match keep_bytes(ctx, "management.rewritten_playlist", &new_bytes) {
                        Ok(sha256) => {
                            rewritten = Some(FileFingerprint {
                                size: new_bytes.len() as u64,
                                sha256,
                                stat: None,
                            });
                        }
                        Err(error) => {
                            tracing::error!(%error, "rewritten playlist not stored");
                            items[index].block(reasons::write_failed());
                            return;
                        }
                    }
                }
                crate::publish::playlist::PlaylistRewrite::Unchanged => {
                    if in_same_dir {
                        continue;
                    }
                }
                crate::publish::playlist::PlaylistRewrite::TooLarge => {
                    items[index].facts.warnings.push(format!(
                        "{relative} is larger than 2 MiB, so its playlist entries were not rewritten."
                    ));
                    if items[index].eligibility == Eligibility::Eligible {
                        items[index].eligibility = Eligibility::Warning;
                    }
                    if in_same_dir {
                        continue;
                    }
                }
                crate::publish::playlist::PlaylistRewrite::NonUtf8 => {
                    items[index].facts.warnings.push(format!(
                        "{relative} is not UTF-8, so its playlist entries were not rewritten."
                    ));
                    if items[index].eligibility == Eligibility::Eligible {
                        items[index].eligibility = Eligibility::Warning;
                    }
                    if in_same_dir {
                        continue;
                    }
                }
            }
        }
        let key = collision_key(&dest_root, &dest_rel);
        let src_abs_opt = ctx
            .sandbox
            .resolve_no_symlink(&plan.source_root, &source_rel)
            .ok();
        let disk_occupied = ctx
            .sandbox
            .resolve_no_symlink(&dest_root, &dest_rel)
            .map_or(true, |path| {
                let occupied_on_disk = path.symlink_metadata().is_ok()
                    && !src_abs_opt.as_ref().is_some_and(|src| {
                        src == &path || crate::publish::paths::same_file(src, &path)
                    });
                occupied_on_disk
                    || folded_sibling_exists(&path, &empty_freed, src_abs_opt.as_deref())
            });
        let occupied = audio.contains(&key) || !seen.insert(key) || disk_occupied;
        if occupied {
            items[index].block(reasons::sidecar_collision());
            return;
        }
        let fingerprint = ctx
            .sandbox
            .resolve_no_symlink(&plan.source_root, &source_rel)
            .and_then(|path| {
                if ctx.hash_source_files {
                    crate::publish::paths::hash_regular_file(&path).map(|hashed| FileFingerprint {
                        size: hashed.size,
                        sha256: hashed.sha256,
                        stat: Some(hashed.stat),
                    })
                } else {
                    crate::publish::paths::stat_regular_file(&path).map(|size| FileFingerprint {
                        size,
                        sha256: String::new(),
                        stat: None,
                    })
                }
            });
        let Ok(fingerprint) = fingerprint else {
            items[index].block(reasons::sidecar_unreadable());
            return;
        };
        sidecars.push(crate::publish::planner::SidecarPlan {
            source_root: plan.source_root.clone(),
            source_rel: source_rel.clone(),
            dest_root: dest_root.clone(),
            dest_rel: dest_rel.clone(),
            fingerprint,
            rewritten,
        });
    }
    if sidecars.is_empty() {
        return;
    }
    let item = &mut items[index];
    item.diff
        .sidecars
        .extend(sidecars.iter().map(|sidecar| SidecarMove {
            source_relative_path: sidecar.source_rel.clone(),
            destination_relative_path: sidecar.dest_rel.clone(),
        }));
    if let Some(plan) = item.desired.plan.as_mut() {
        let bytes: u64 = sidecars
            .iter()
            .map(|sidecar| {
                sidecar
                    .rewritten
                    .as_ref()
                    .map_or(sidecar.fingerprint.size, |r| r.size)
            })
            .sum();
        plan.staged_bytes_estimate += bytes;
        item.estimated_bytes += bytes;
        if !plan.capabilities.contains(&Capability::Sidecars) {
            plan.capabilities.push(Capability::Sidecars);
        }
        plan.sidecars.extend(sidecars);
    }
}

/// True when another name in the folder folds to the same name under
/// Unicode NFC + case-folding (matching [`CollisionGate`]), ignoring
/// `own_source` and any path in `freed`.
fn folded_sibling_exists(path: &Path, freed: &HashSet<PathBuf>, own_source: Option<&Path>) -> bool {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return false;
    };
    let wanted = crate::publish::paths::fold_component(name);
    std::fs::read_dir(parent).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|entry| {
            let entry_path = entry.path();
            if freed
                .iter()
                .any(|f| f == &entry_path || crate::publish::paths::same_file(f, &entry_path))
                || own_source.is_some_and(|src| {
                    src == entry_path || crate::publish::paths::same_file(src, &entry_path)
                })
            {
                return false;
            }
            entry.file_name().to_str().is_some_and(|other| {
                other != name && crate::publish::paths::fold_component(other) == wanted
            })
        })
    })
}

/// Block files whose destination is taken (by another file of this run
/// or by a file on disk that is not the file itself or a sibling moving
/// out in this bundle) or excluded.
fn check_collisions(ctx: &PlanContext<'_>, items: &mut [PlannedItem]) {
    let all_plans: Vec<PlanItem> = items
        .iter()
        .filter_map(|item| item.desired.plan.clone())
        .collect();
    let freed = CollisionGate::collect_freed(ctx.sandbox, &all_plans, None);
    let mut seen = HashSet::new();
    for item in items.iter_mut() {
        let Some(plan) = item.desired.plan.clone() else {
            if let (Some(root), Some(rel)) = (&item.dest_root, &item.dest_rel) {
                seen.insert(collision_key(root, rel));
            }
            continue;
        };
        if !seen.insert(collision_key(&plan.dest_root, &plan.dest_rel)) {
            item.block(reasons::position_collision());
            continue;
        }
        if plan.kind == PlanKind::SamePath && plan.outputs.is_empty() && plan.sidecars.is_empty() {
            continue;
        }
        // Nothing is placed where a folder or path rule leaves files out.
        if plan.kind != PlanKind::SamePath {
            let excluded = ctx.registry.resolve(&plan.dest_root).is_none_or(|root| {
                root.policy_for(&root.path.join(&plan.dest_rel)) == EffectivePolicy::Excluded
            });
            if excluded {
                item.block(reasons::root_read_only());
                continue;
            }
        }
        match CollisionGate::check_item_with_freed(ctx.sandbox, &plan, &freed) {
            Ok(()) => {}
            Err(PublishError::Collision(_)) => {
                let identical = plan.kind != PlanKind::SamePath && {
                    let src_sha = if plan.fingerprint.sha256.is_empty() {
                        ctx.sandbox
                            .resolve_no_symlink(&plan.source_root, &plan.source_rel)
                            .ok()
                            .and_then(|src| crate::publish::paths::hash_regular_file(&src).ok())
                            .map(|hashed| hashed.sha256)
                    } else {
                        Some(plan.fingerprint.sha256.clone())
                    };
                    src_sha.is_some_and(|sha| {
                        ctx.sandbox
                            .resolve_no_symlink(&plan.dest_root, &plan.dest_rel)
                            .is_ok_and(|path| crate::publish::paths::holds(&path, &sha))
                    })
                };
                item.block(reasons::path_collision(identical));
            }
            Err(error) => item.block(path_reason(&error)),
        }
    }
}

/// Plan every selected file of one album, numbering items from
/// `first_ordinal`. `person` is set when a person started the job, which
/// holds back an album whose chosen edition is still being placed.
/// `edition` blocks the album unless its identity is still that edition.
pub fn plan_album(
    ctx: &PlanContext<'_>,
    scope: &AlbumScope,
    tracks: &[CatalogTrack],
    bundle_ordinal: i64,
    first_ordinal: i64,
    person: bool,
    edition: Option<&EditionPin>,
) -> Result<Vec<PlannedItem>, ManagementError> {
    let mut items = plan_album_raw(
        ctx,
        scope,
        tracks,
        bundle_ordinal,
        first_ordinal,
        person,
        edition,
    )?;
    if !items.is_empty()
        && items
            .iter()
            .all(|item| item.eligibility == Eligibility::Blocked)
    {
        return Ok(items);
    }
    check_collisions(ctx, &mut items);
    finalize_album_plan(ctx, &scope.album_id, &mut items)?;
    Ok(items)
}

/// Plan one album's files, album cover, and sidecars without running
/// collision checks, disk preflight, or bundle-wide blocking. Inline
/// collision resolution uses this so colliding items still retain their
/// planned `PlanItem` before a resolution is applied.
pub(super) fn plan_album_raw(
    ctx: &PlanContext<'_>,
    scope: &AlbumScope,
    tracks: &[CatalogTrack],
    bundle_ordinal: i64,
    first_ordinal: i64,
    person: bool,
    edition: Option<&EditionPin>,
) -> Result<Vec<PlannedItem>, ManagementError> {
    let mut items: Vec<PlannedItem> = tracks
        .iter()
        .enumerate()
        .map(|(index, track)| base_item(track, scope, first_ordinal + index as i64, bundle_ordinal))
        .collect();
    if tracks.len() > MAX_PLAN_SUBJECTS {
        for item in &mut items {
            item.block(reasons::bundle_too_large(MAX_PLAN_SUBJECTS));
        }
        return Ok(items);
    }
    // A person's tag edit writes only the fields they named, never a name
    // or a path: it edits the folder's own tags, so it goes ahead.
    if ctx.tag_edit.is_none() && album_keeps_own_tags(ctx, tracks) {
        for item in &mut items {
            item.block(reasons::keeps_own_tags());
        }
        return Ok(items);
    }
    let (mut release, release_mbid, release_group_mbid, album_identity_revision, exact) =
        match album_state(ctx, &scope.album_id, person, edition)? {
            AlbumState::Blocked(reason) => {
                for item in &mut items {
                    item.block(reason.clone());
                }
                return Ok(items);
            }
            AlbumState::Ready {
                release,
                release_mbid,
                release_group_mbid,
                album_identity_revision,
                exact,
            } => (
                release,
                release_mbid,
                release_group_mbid,
                album_identity_revision,
                exact,
            ),
        };
    // Only a person's own preview asks MusicBrainz at their priority.
    let mut extras = super::enrich::gather(
        &*ctx.parts.enrichment,
        &ctx.parts.identify_store,
        ctx.pinned,
        &mut release,
        !person,
        exact,
        ctx.enrichment_mode,
        ctx.persist_side_effects,
    );
    load_local_folder_cover(ctx, &scope.album_id, &release, tracks, &mut extras);
    // Link the album's artists from its match, with any names the lookup
    // just stored, so a run that writes their ids and new names keeps
    // them. No merge here: it would move the album's revision under the
    // plan. Skip for unmatched local-tags releases and stateless previews.
    if ctx.persist_side_effects
        && !super::custom::is_local(&release)
        && let Err(error) = ctx.parts.identify_store.link_album_artists(&scope.album_id)
    {
        tracing::warn!(
            %error,
            album_id = scope.album_id,
            "the album's artist links could not be worked out; the plan uses the links on file"
        );
    }
    extras.cover_owner = tracks.first().map(|track| track.id.clone());
    let mut inspections = TrackInspectionCache::default();
    let prepared_cover = prepare_embedded_cover(ctx, &extras);
    // A selection of single files is not the whole album.
    measure_replaygain(
        ctx,
        &scope.album_id,
        tracks,
        scope.track_ids.is_none(),
        &mut extras,
        &mut inspections,
    );
    let mut saved = ctx.parts.db.read_blocking("management.overrides", |conn| {
        let mut all = Vec::with_capacity(tracks.len());
        for track in tracks {
            all.push(overrides(conn, &scope.album_id, &track.id)?);
        }
        Ok::<_, ManagementError>(all)
    })?;
    if let Some(edit) = ctx.tag_edit {
        for (overrides, track) in saved.iter_mut().zip(tracks) {
            *overrides = with_tag_edit(std::mem::take(overrides), edit, &track.id);
        }
    }
    let subjects: Vec<AcoustIdSubject<'_>> = tracks
        .iter()
        .zip(&saved)
        .map(|(track, overrides)| AcoustIdSubject {
            track_id: &track.id,
            root_id: &track.root_id,
            relative_path: &track.relative_path,
            overrides,
        })
        .collect();
    acoustid_values_cached(
        ctx.parts,
        ctx.sandbox,
        &ctx.pinned.profile,
        &subjects,
        ctx.analysis_until,
        false,
        !person,
        ctx.enrichment_mode,
        &mut extras,
        Some(&mut inspections),
    );
    let album_freed = collect_album_freed(ctx, tracks);
    let mut dir_cache = crate::publish::paths::AncestorDirCache::default();
    for ((item, track), overrides) in items.iter_mut().zip(tracks).zip(&saved) {
        // An automatic run never writes a file without the AcoustID id it
        // would have had: it waits for AcoustID.
        if extras.automatic && extras.acoustid_waiting.contains(&track.id) {
            item.block(acoustid_unavailable());
            continue;
        }
        if let Err(reason) = plan_file(
            ctx,
            item,
            track,
            &release,
            &release_mbid,
            &release_group_mbid,
            album_identity_revision,
            overrides,
            &extras,
            &prepared_cover,
            &mut inspections,
            &album_freed,
            &mut dir_cache,
            true,
            true,
        ) {
            item.block(reason);
        }
    }
    let album_root = compute_album_root(ctx, &scope.album_id, tracks, &items);
    plan_album_cover(ctx, &extras, tracks, &mut items, album_root.as_ref());
    plan_sidecars(ctx, &scope.album_id, &mut items, album_root.as_ref());
    drop_shadowed_outputs(&mut items);
    Ok(items)
}

/// Apply takeover warnings, disk preflight, and bundle-wide blocking to a
/// planned album's items.
pub(super) fn finalize_album_plan(
    ctx: &PlanContext<'_>,
    album_id: &str,
    items: &mut [PlannedItem],
) -> Result<(), ManagementError> {
    // A person's preview of the album itself still plans, and says what
    // applying it does.
    if ctx.tag_edit.is_none()
        && ctx.parts.db.read_blocking("management.is_marked", |conn| {
            Ok::<_, ManagementError>(takeover::is_marked(conn, album_id)?)
        })?
    {
        for item in items.iter_mut() {
            item.facts
                .warnings
                .push(reasons::TAKEN_OVER_WARNING.to_owned());
            if item.eligibility == Eligibility::Eligible {
                item.eligibility = Eligibility::Warning;
            }
        }
    }
    let writes: Vec<PlanItem> = items
        .iter()
        .filter_map(|item| item.desired.plan.clone())
        .collect();
    if !writes.is_empty() {
        let bundle = PlanBundle {
            id: String::new(),
            items: writes,
            profile_revision: 0,
            naming_revision: 0,
            policy_revision: 0,
            put_back: None,
            added: None,
            removal: None,
            from_match: false,
            commit_as_undone: false,
        };
        let probe = crate::adapters::FsSpaceProbe::for_library(
            ctx.parts.root_dirs.clone(),
            ctx.parts.core.blobs.dir().path().to_path_buf(),
        );
        if DiskPreflight::check(&bundle, &probe).is_err() {
            for item in items.iter_mut().filter(|item| item.desired.plan.is_some()) {
                item.block(reasons::insufficient_space());
            }
        }
    }
    let blocked = items
        .iter()
        .any(|item| item.eligibility == Eligibility::Blocked);
    if blocked {
        for item in items
            .iter_mut()
            .filter(|item| item.eligibility.writes() && item.diff.changes_anything())
        {
            item.block(reasons::bundle_blocked());
        }
    }
    Ok(())
}

pub(super) fn path_reason_for(error: &PublishError) -> ItemReason {
    path_reason(error)
}

/// Plan one file of an album on its own, without the album-wide checks
/// (sidecars, collisions, disk space): what it would get if nothing else
/// stood in its way. Duplicate resolution starts from this.
pub fn plan_one(
    ctx: &PlanContext<'_>,
    scope: &AlbumScope,
    track: &CatalogTrack,
    ordinal: i64,
) -> Result<PlannedItem, ManagementError> {
    let mut item = base_item(track, scope, ordinal, 0);
    if album_keeps_own_tags(ctx, std::slice::from_ref(track)) {
        item.block(reasons::keeps_own_tags());
        return Ok(item);
    }
    // Duplicate resolution is not held back by an edition being placed.
    match album_state(ctx, &scope.album_id, false, None)? {
        AlbumState::Blocked(reason) => item.block(reason),
        AlbumState::Ready {
            mut release,
            release_mbid,
            release_group_mbid,
            album_identity_revision,
            exact: _,
        } => {
            let overrides = ctx.parts.db.read_blocking("management.overrides", |conn| {
                Ok::<_, ManagementError>(overrides(conn, &scope.album_id, &track.id)?)
            })?;
            let mut extras = super::enrich::gather(
                &*ctx.parts.enrichment,
                &ctx.parts.identify_store,
                ctx.pinned,
                &mut release,
                false,
                false,
                ctx.enrichment_mode,
                ctx.persist_side_effects,
            );
            load_local_folder_cover(
                ctx,
                &scope.album_id,
                &release,
                std::slice::from_ref(track),
                &mut extras,
            );
            let mut inspections = TrackInspectionCache::default();
            let prepared_cover = prepare_embedded_cover(ctx, &extras);
            measure_replaygain(
                ctx,
                &scope.album_id,
                std::slice::from_ref(track),
                false,
                &mut extras,
                &mut inspections,
            );
            acoustid_values_cached(
                ctx.parts,
                ctx.sandbox,
                &ctx.pinned.profile,
                &[AcoustIdSubject {
                    track_id: &track.id,
                    root_id: &track.root_id,
                    relative_path: &track.relative_path,
                    overrides: &overrides,
                }],
                ctx.analysis_until,
                false,
                // Duplicate resolution is a person's: their priority, as
                // the gather above.
                false,
                ctx.enrichment_mode,
                &mut extras,
                Some(&mut inspections),
            );
            let album_freed = collect_album_freed(ctx, std::slice::from_ref(track));
            let mut dir_cache = crate::publish::paths::AncestorDirCache::default();
            if let Err(reason) = plan_file(
                ctx,
                &mut item,
                track,
                &release,
                &release_mbid,
                &release_group_mbid,
                album_identity_revision,
                &overrides,
                &extras,
                &prepared_cover,
                &mut inspections,
                &album_freed,
                &mut dir_cache,
                false,
                false,
            ) {
                item.block(reason);
            }
        }
    }
    Ok(item)
}

/// Largest local folder cover read when embedding art for an unmatched album
/// (matches the scan's and artwork reader's 25 MiB cap).
const MAX_LOCAL_COVER_BYTES: u64 = 25 * 1024 * 1024;

/// Load a scanned `source = 'folder'` cover for an unmatched (`local:`) album
/// safely through `beneath.rs`, verifying it still lives inside one of the
/// album's current track folders (or their common parent for multi-disc
/// albums) and never inside a recycle bin.
fn load_local_folder_cover(
    ctx: &PlanContext<'_>,
    album_id: &str,
    release: &Release,
    tracks: &[CatalogTrack],
    extras: &mut super::enrich::AlbumExtras,
) {
    use std::path::Component;

    if ctx.tag_edit.is_some()
        || !super::custom::is_local(release)
        || !ctx.pinned.profile.artwork.embedded_enabled
        || extras.cover.is_some()
        || tracks.is_empty()
    {
        return;
    }

    let lookup = ctx
        .parts
        .db
        .read_blocking("management.local_folder_cover", |conn| {
            let Some(locator) = super::store::album_folder_artwork_file(conn, album_id)? else {
                return Ok::<_, ManagementError>(None);
            };
            let extra_paths: Vec<(String, String)> = conn
                .prepare_cached(super::sql::ALBUM_TRACK_PATHS.text())?
                .query_map(params![album_id], super::sql::TrackPath::read)?
                .filter_map(Result::ok)
                .map(|row| (row.root_id, row.relative_path))
                .collect();
            Ok(Some((locator, extra_paths)))
        });
    let Some((locator_str, extra_paths)) = (match lookup {
        Ok(found) => found,
        Err(error) => {
            tracing::debug!(%error, album_id, "local folder cover lookup failed");
            return;
        }
    }) else {
        return;
    };

    let locator = Path::new(&locator_str);
    if !locator.is_absolute()
        || locator
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return;
    }
    if ctx.sandbox.in_a_bin(locator) {
        return;
    }

    let mut root_ids: Vec<&str> = Vec::new();
    for root_id in tracks
        .iter()
        .map(|track| track.root_id.as_str())
        .chain(extra_paths.iter().map(|(root_id, _)| root_id.as_str()))
    {
        if !root_ids.contains(&root_id) {
            root_ids.push(root_id);
        }
    }
    let Some(root_dir) = root_ids
        .into_iter()
        .filter_map(|root_id| ctx.sandbox.root_dir(root_id).ok())
        .find(|dir| locator.starts_with(dir))
    else {
        return;
    };

    let Some(locator_parent) = locator.parent() else {
        return;
    };
    let mut track_dirs: Vec<PathBuf> = Vec::new();
    let mut push_track = |root_id: &str, relative_path: &str| {
        if let Ok(resolved) = ctx.sandbox.resolve(root_id, relative_path)
            && let Some(parent) = resolved.parent()
            && !track_dirs.iter().any(|dir| dir == parent)
        {
            track_dirs.push(parent.to_path_buf());
        }
    };
    for track in tracks {
        push_track(&track.root_id, &track.relative_path);
    }
    for (root_id, relative_path) in &extra_paths {
        push_track(root_id, relative_path);
    }
    if track_dirs.len() > 1 {
        let mut parents = track_dirs.iter().filter_map(|dir| dir.parent());
        if let Some(first) = parents.next()
            && parents.all(|other| other == first)
            && first.file_name().is_some()
            && first.starts_with(root_dir)
            && !track_dirs.iter().any(|dir| dir == first)
        {
            track_dirs.push(first.to_path_buf());
        }
    }
    if !track_dirs.iter().any(|dir| dir == locator_parent) {
        return;
    }

    let Ok(file) = open_file_beneath(root_dir, locator, RootLinks::Follow) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    let len = meta.len();
    if len == 0 || len > MAX_LOCAL_COVER_BYTES {
        return;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    if file
        .take(MAX_LOCAL_COVER_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return;
    }
    if bytes.is_empty() || bytes.len() as u64 > MAX_LOCAL_COVER_BYTES {
        return;
    }
    let Some(mime) = droppedneedle_providers::coverart::sniff_image_content_type(&bytes) else {
        return;
    };
    extras.cover = Some(super::enrich::Cover {
        bytes,
        mime: mime.to_owned(),
    });
    extras.local_cover = true;
}

/// Block a planned file whose destination is taken, as album planning
/// does. Used when a single file gets a new destination.
pub fn check_destination(ctx: &PlanContext<'_>, item: &mut PlannedItem) {
    check_collisions(ctx, std::slice::from_mut(item));
}

/// Group a bundle's writable plans back into what apply publishes.
pub fn bundle_plans(items: &[PlannedItem]) -> Vec<PlanItem> {
    items
        .iter()
        .filter(|item| item.eligibility.writes())
        .filter_map(|item| item.desired.plan.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_linear_time_on_pathological_pattern() {
        // Basic correctness cases first.
        let chars = |s: &str| s.chars().collect::<Vec<char>>();
        assert!(glob(&chars("*.cue"), &chars("album.cue")));
        assert!(glob(&chars("a?c*e"), &chars("abczzzze")));
        assert!(!glob(&chars("a?c*e"), &chars("abczzzzf")));
        assert!(glob(&chars("***"), &chars("")));
        assert!(glob(&chars(""), &chars("")));
        assert!(!glob(&chars(""), &chars("a")));

        // Pathological backtracking case: exponential on recursive glob,
        // sub-millisecond on iterative two-pointer glob.
        let pattern: Vec<char> = format!("{}*b", "*a".repeat(11)).chars().collect();
        let text: Vec<char> = "a".repeat(30).chars().collect();
        let start = std::time::Instant::now();
        assert!(!glob(&pattern, &text));
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(50),
            "glob took {elapsed:?} on pathological pattern"
        );
    }
}
