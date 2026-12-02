//! Importing files from outside the library: the publisher seam a
//! finished download comes in through.
//!
//! The landing (in acquisition) decides that a download is the requested
//! release and which file is which track. This module puts those files in
//! the library the same way every other managed write happens: as one
//! staged publisher bundle.
//!
//! 1. Each file is copied into a hidden import folder inside the library
//!    root it is going to (`.droppedneedle-management-import/<task>/`).
//!    The scan skips the hidden prefix, and the publisher's rename then
//!    never crosses a filesystem, whatever disk the download client used.
//!    A plain download, and an album taken from the import folder, goes
//!    to the first root whose policy at every file's destination is
//!    Automatic, else to the first root where no file's destination is
//!    Excluded (by the root or a path rule); joins, upgrades, drop imports
//!    and downloads for an album the library already holds always go to
//!    the latter. When no root takes them, the import fails as a naming
//!    script fault and nothing is placed. Sidecars that came with the
//!    files (covers, cue sheets, logs: the destination folder's Library
//!    Management patterns) go beside the files they came with, in the
//!    same bundle; one whose place is taken stays where it was.
//! 2. One bundle moves every copy to the path the import naming script gives
//!    and writes the release's full tag set on the way. A file whose
//!    destination is in a folder that keeps its own tags (the Local
//!    metadata policy, of the folder or a path rule) is placed as it came,
//!    its tags untouched; the match is recorded all the same.
//! 3. The publisher's catalog commit adds the tracks to the catalog in the
//!    same transaction (from the published files' own tags, exactly as a
//!    scan would index them), so no rescan is needed and nothing shows in
//!    the library before its file is in place.
//! 4. In that same transaction the album and its tracks get an automatic
//!    MusicBrainz identity from the match, unless a person decided them
//!    ([`crate::identity::adopt_import`]), and the album is queued for
//!    automatic management. A stop at any point leaves both or neither.
//!    The release document the match names is kept for later retags
//!    before anything moves, so the commit makes no outside call.
//!
//! A file that replaces library tracks (an upgrade, or another version of
//! its track) takes their files away in the same bundle: every old file is
//! set aside before any new file is placed, the commit marks the old
//! tracks missing before it adds the new ones, and only then does each old
//! file move into the recycle bin. A stop at any point leaves the old file
//! or the new one in place. A file held for any reason keeps its old
//! copies where they are.
//!
//! Files fetched for a library copy (an [`ImportJoin`]: "Get missing
//! tracks", or an upgrade of that copy's files) join that copy instead of
//! being filed by their tags, which may name another edition. Files that
//! come with no such copy and replace no track join the copy the library
//! holds on their own release, however they came
//! ([`crate::identity::copy_on_release`]: accepted or a person's, holding
//! none of their tracks); the commit refuses that join once the copy no
//! longer names the release. Under the
//! publish lock the copy is followed to the album it was merged into; the
//! files join it while it names the release they were fetched for
//! (placed on its edition) or another release of the same album (not
//! placed). Otherwise they are filed by their tags. A joined file goes into
//! the copy's own folder when its files sit in one, in whichever root
//! holds it (staged in that root too) when that root takes managed writes
//! and leaves none of the files excluded, and is locked to the album as
//! the album tools lock a moved track. A row at its destination
//! keeps its id for the new file only when it is on that album, not
//! excluded and not a track the file replaces as another version; any
//! other row there gives up its path and keeps its id and history. The
//! commit applies the same rule again, and on an album whose match is a
//! person's it places each file on its release track
//! ([`crate::edition::choice::place_imported`]); what people
//! made on a replaced track moves to the file that replaced it. The join
//! and each file's place ride in the provenance record, so a commit
//! resumed after a crash joins and places them the same way.
//!
//! An import is not an edit of library files, so it records no undo
//! snapshot and no first-management baseline: the files' first library
//! state is the one the import wrote.

pub mod naming;
pub(crate) mod sql;

use crate::identity::ReleaseIdentity;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use droppedneedle_kernel::db::{CancelFlag, Db, Lane};

use super::identify::stores::StoreError;
use super::matching::Release;
use super::publish::import_staging::{
    copy_in, remove_staging, staging_needs_attention, staging_rel, staging_settled,
};
use super::publish::paths::{ResolvedRoot, left_out};
use super::publish::planner::{
    AlbumJoin, Capability, CopySeal, JoinedTrack, PlanBundle, PlanItem, PlanKind, Removal,
    RemoveItem, SealRecheck, SealedPreview,
};
use super::publish::publisher::{JoinedAlbum, copy_folder, joined_album};
use super::publish::remove::{self, Probe, Refusal, Target};
use super::publish::snapshots::sha256_hex;
use super::publish::{PublishError, TagUpdates};
use super::removal::TargetFault;
use super::scan::models::{Availability, EffectivePolicy};
use super::scan::roots::{LibraryRoot, RootRegistry};
use super::settings::LibrarySettings;
use super::tags::read::{HeaderInfo, read_header_from};
use super::tags::{AudioFormat, TagsError};
use super::wiring::LibraryCore;

/// Revisions the seal pins while profiles and naming have no store (the
/// same constants manual management uses).
const PINNED_REVISION: u64 = 1;

/// One file to import and the release track it is.
#[derive(Debug, Clone)]
pub struct ImportSource {
    pub path: PathBuf,
    /// Index into the release's tracks.
    pub track: usize,
    /// Library tracks this file replaces (an upgrade, or another version
    /// of its track). Their files go to the recycle bin in the bundle that
    /// places this one, and only when this one is placed.
    pub replaces: Vec<String>,
    /// A song's file from another edition of the album, filed as this
    /// release: it adds the song and never seals the album's identity or
    /// clears its match flag, as a joined file does.
    pub set_aside: bool,
}

/// A file that came with an album but is none of the release's tracks (a
/// bonus track MusicBrainz lacks). It is filed with the album under its
/// own title and number, with no track identity ("extra
/// files kept alongside the album").
#[derive(Debug, Clone)]
pub struct ExtraSource {
    pub path: PathBuf,
    pub title: String,
    pub disc: u32,
    pub position: u32,
}

/// A file that came with an album and is none of its music: a cover, a cue
/// sheet, a log. `rel` is its path below the album folder it came in, which
/// the folder's sidecar patterns are matched against.
#[derive(Debug, Clone)]
pub struct SidecarSource {
    pub path: PathBuf,
    pub rel: String,
}

/// Where imported files come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImportOrigin {
    /// A finished download; `task_id` is its download task.
    #[default]
    Download,
    /// Files a person uploaded (drop import); `task_id` names the drop
    /// item and is not a download task.
    Drop,
    /// Files taken from the import folder; `task_id` names the drop item
    /// and is not a download task. They go where a plain download goes.
    Folder,
}

impl ImportOrigin {
    /// The catalog's `ingest_source` value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::Drop => "drop",
            Self::Folder => "drop_folder",
        }
    }
}

/// Verified files to put in the library.
#[derive(Debug, Clone)]
pub struct DownloadImport {
    /// Names the hidden import folder; for a download, its task id.
    pub task_id: String,
    pub origin: ImportOrigin,
    /// Staging folder name when it must differ from the task id.
    pub staging: Option<String>,
    pub release: Release,
    pub files: Vec<ImportSource>,
    /// Extra files, after `files` in request order.
    pub extras: Vec<ExtraSource>,
    /// The user the removal of replaced tracks is recorded for.
    pub actor: Option<String>,
}

/// An album placed with no release: the names its files' tags give (or
/// their `Artist - Album` folder), and the MusicBrainz ids every file's
/// tags agree on, which a duplicate is looked for by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalOnlyAlbum {
    pub title: String,
    pub album_artist: String,
    /// The year the tags give, as the naming script reads a date.
    pub date: Option<String>,
    pub tagged_group: Option<String>,
    pub tagged_release: Option<String>,
}

impl LocalOnlyAlbum {
    /// The naming-only release its files are filed by: a title, one
    /// credited artist with no id and the date, nothing else.
    fn release(&self) -> Release {
        Release {
            title: self.title.clone(),
            artists: vec![super::matching::CreditedArtist {
                name: self.album_artist.clone(),
                ..super::matching::CreditedArtist::default()
            }],
            date: self.date.clone(),
            ..Release::default()
        }
    }
}

/// The library album a download was fetched for, and its release as that
/// album's identity row named it when the fetch was planned.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImportJoin {
    pub album_id: String,
    pub release_mbid: String,
    /// `(release track, track)`: the album's track each file on that
    /// release track replaces, another version of it. That track never
    /// lends the file its id, and what people made on it moves to the
    /// file in the catalog commit.
    pub replaced: Vec<(String, String)>,
}

/// Where the files went.
#[derive(Debug, Clone)]
pub struct ImportedAlbum {
    /// Empty when every file was skipped.
    pub bundle_id: String,
    pub album_id: String,
    pub paths: Vec<PathBuf>,
    /// Files not taken, by request index, with the reason: a second file
    /// bound for the same destination, or a destination already occupied.
    pub skipped: Vec<(usize, String)>,
    /// Files not taken because a track they replace could not be taken
    /// away, by request index, with the reason. Their old copies stay.
    pub blocked: Vec<(usize, String)>,
    /// Of `paths`, the files placed in a folder that keeps its own tags:
    /// their tags are as they came.
    pub tags_kept: usize,
}

/// Why an import did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportError {
    /// The library cannot take files now: no usable root, disk space, an
    /// unfinished managed write, or an I/O failure.
    LocalFault(String),
    /// A file already sits where an imported file would go.
    Occupied(String),
    /// The album the files join, or the folder its copy sits in, is no
    /// longer as the import planned. Nothing landed; plan it again.
    LibraryChanged(String),
    /// The import naming script gave no usable path for a file.
    NamingScript(String),
    /// The library folder the files go to is not there (the folder).
    FolderMissing(String),
    /// The library-wide switch is off. The files wait until it is on.
    LibraryOff,
    /// The database was busy or shutting down, so no import finished. The
    /// files wait and the import runs again.
    Busy(String),
    /// A local-only album the library already has a live album of: its
    /// name, its release or its release group. The sentence says which.
    AlreadyInLibrary(String),
    /// The tag writer refused a downloaded file without risking data loss or
    /// corruption (corrupt/unparseable frames, verification mismatch, etc.).
    TagRefused(String),
}

/// What a source's stream headers say, read through the opener its copy uses.
/// A file that doesn't read has none: a script that names a stream value gets
/// it empty, and the copy or the tag write reports any real fault.
fn stream_header(
    path: &Path,
    open_source: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
) -> HeaderInfo {
    let header = open_source(path)
        .map_err(|source| TagsError::Io {
            path: path.display().to_string(),
            source,
        })
        .and_then(|file| read_header_from(&file, path));
    header.unwrap_or_else(|error| {
        tracing::warn!(%error, "an import could not read a file's stream headers");
        HeaderInfo::default()
    })
}

/// A database that refused the call waits as [`ImportError::Busy`]; any
/// other store failure is a local fault.
fn store_fault(error: PublishError) -> ImportError {
    match error {
        PublishError::Interrupted(cause) => ImportError::Busy(cause),
        PublishError::TagRefused(detail) => ImportError::TagRefused(detail.message),
        other => ImportError::LocalFault(other.to_string()),
    }
}

/// The join an import's files make, the album it lands on, and the folder
/// of each file's copy.
type JoinState = (
    Option<AlbumJoin>,
    Option<JoinedAlbum>,
    Vec<Option<(String, String)>>,
);

/// One planned file.
struct Placement {
    /// Index in the request.
    index: usize,
    source: PathBuf,
    /// The release track, or a stand-in for an extra file (empty ids).
    track: super::matching::ReleaseTrack,
    staged_rel: String,
    dest_rel: String,
    format: AudioFormat,
    /// What the file's stream headers say, which a naming script can read.
    header: HeaderInfo,
    tags: TagUpdates,
    /// The policy covering the final destination, set under the publish
    /// lock once a joined file's folder is known.
    policy: EffectivePolicy,
    /// The track id the plan pins, set under the publish lock.
    track_id: String,
    /// The tracks this file replaces, read before the publish lock, or
    /// why one of them cannot be taken away.
    replaces: Result<Vec<Target>, String>,
    /// The folder of the joined album's copy that the placement went by,
    /// which the commit checks again.
    copy_folder: Option<(String, String)>,
    /// See [`ImportSource::set_aside`].
    set_aside: bool,
}

/// Finished downloads brought into the library, and the MusicBrainz and
/// AcoustID lookups the landing matches them with.
#[derive(Clone)]
pub struct Imports {
    /// The application database the landing reads its choices from.
    pub db: Db,
    /// The roots and the publish cell the import opens over.
    pub core: LibraryCore,
    pub(crate) identify_store: Arc<super::identify::sqlite::SqliteIdentifyStore>,
    pub(crate) settings: LibrarySettings,
    /// MusicBrainz releases for importing finished downloads: search and
    /// release lookups, identity-critical like identification, one source
    /// for background work and one for a person waiting.
    pub releases:
        super::identify::sources::Prioritised<Arc<dyn super::identify::sources::ReleaseSource>>,
    /// AcoustID for files being imported, keyed per call and keeping
    /// nothing; off while no AcoustID key is set.
    pub fingerprints: Arc<dyn super::identify::sources::FingerprintSource>,
}

impl Imports {
    /// Import a verified download as one staged bundle, filed by its
    /// tags. Blocking: callers run it off the async runtime.
    pub fn import_download(&self, import: &DownloadImport) -> Result<ImportedAlbum, ImportError> {
        self.import_download_joined(import, None)
    }

    /// Import a verified download as one staged bundle. With `join`, the
    /// files join the library album they were fetched for (see the module
    /// doc). Each source is opened by its path. Blocking: callers run it
    /// off the async runtime.
    pub fn import_download_joined(
        &self,
        import: &DownloadImport,
        join: Option<ImportJoin>,
    ) -> Result<ImportedAlbum, ImportError> {
        self.import_download_from(import, join, &|path| std::fs::File::open(path))
    }

    /// [`Self::import_download_joined`], with every source opened by
    /// `open_source` for its copy into staging (a download's files are opened
    /// beneath its client's folder, never through a link).
    pub fn import_download_from(
        &self,
        import: &DownloadImport,
        join: Option<ImportJoin>,
        open_source: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
    ) -> Result<ImportedAlbum, ImportError> {
        self.import_with_sidecars(import, join, open_source, &[])
    }

    /// Place files no release was found for as a local-only album named
    /// `local`: every file goes in as an extra under its own title and
    /// numbers, its tags as they came, filed by the import naming script.
    /// It replaces and joins nothing, saves no release and seals no
    /// identity; the commit offers the album to identification. Under the
    /// publish lock a live album of the same name, release or release
    /// group refuses it ([`ImportError::AlreadyInLibrary`]). `import`
    /// carries no release and no matched files.
    pub fn import_local(
        &self,
        import: &DownloadImport,
        local: &LocalOnlyAlbum,
        open_source: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
        sidecars: &[SidecarSource],
    ) -> Result<ImportedAlbum, ImportError> {
        if !import.release.id.is_empty() || !import.files.is_empty() {
            return Err(ImportError::LocalFault(
                "a local-only import carries no release".to_owned(),
            ));
        }
        self.import_any(import, None, open_source, sidecars, Some(local))
    }

    /// [`Self::import_download_from`], with the files that came with the
    /// album: each one the destination folder's sidecar patterns name goes
    /// beside the files placed from its folder, in the same bundle. One
    /// whose place is taken, or that does not open, is left where it is.
    pub fn import_with_sidecars(
        &self,
        import: &DownloadImport,
        join: Option<ImportJoin>,
        open_source: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
        sidecars: &[SidecarSource],
    ) -> Result<ImportedAlbum, ImportError> {
        self.import_any(import, join, open_source, sidecars, None)
    }

    /// One import: matched files filed by `import.release`, or with
    /// `local`, a local-only album (see [`Self::import_local`]).
    fn import_any(
        &self,
        import: &DownloadImport,
        join: Option<ImportJoin>,
        open_source: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
        sidecars: &[SidecarSource],
        local: Option<&LocalOnlyAlbum>,
    ) -> Result<ImportedAlbum, ImportError> {
        let fault = |message: String| ImportError::LocalFault(message);
        if import.files.is_empty() && import.extras.is_empty() {
            return Err(fault("nothing to import".to_owned()));
        }
        let registry = self.core.live_registry();
        // Settings that do not read never mean the default layout.
        let script = self
            .settings
            .library
            .read()
            .ok_or_else(|| fault("the library settings cannot be read".to_owned()))?
            .naming_script
            .clone();
        let task_dir = staging_rel(import.staging.as_deref().unwrap_or(&import.task_id));
        let named_only = local.map(LocalOnlyAlbum::release);
        let release = named_only.as_ref().unwrap_or(&import.release);
        let (prepared, replaced_snapshot) =
            self.collect_import_sources(import, release, &registry, open_source)?;
        // A folder reached through a link into another takes no managed
        // writes.
        let left_out = left_out(
            &registry
                .roots()
                .iter()
                .map(|root| ResolvedRoot::of(&root.id, &root.path))
                .collect::<Vec<_>>(),
        );
        let ctx = ImportPlanContext {
            import,
            release,
            registry: &registry,
            script: &script,
            task_dir: &task_dir,
            local,
            left_out: &left_out,
        };
        let (join_lookup, replaced) = JoinLookup::new(join, &ctx, &prepared.sources);
        // A join's folders are judged by where its files land, beside
        // their copy; the publish lock reads the copy again and refuses a
        // plan it no longer holds.
        let (join, early_joined, early_folders) =
            join_lookup.read(&self.db, "import.join_folders")?;
        let (mut root, dests) =
            self.choose_import_root(&ctx, &prepared, join.is_some(), &early_folders)?;
        let mut placements = build_placements(&ctx, root.policy, prepared, dests)?;

        // The commit seals the match against this document and makes no
        // outside call, so it is kept first. A local-only album has none.
        if local.is_none() {
            self.identify_store
                .save_release(release, Lane::Background)
                .map_err(|error| match error {
                    StoreError::Busy(cause) => ImportError::Busy(cause),
                    StoreError::Closed => ImportError::Busy(error.to_string()),
                    StoreError::Failed(_) => {
                        fault(format!("the release document was not kept: {error}"))
                    }
                })?;
        }

        self.ensure_staging_settled(&registry, &task_dir)?;
        let mut initial_roots = vec![root.id.clone()];
        initial_roots.extend(
            replaced_snapshot
                .indexed
                .iter()
                .map(|copy| copy.root_id.clone()),
        );
        let _initial_root_guard = self.core.root_activity.enter_publish(initial_roots);

        let (resolved, sidecar_dests, staged_dir, bundle_id, result) = if let Some(local) = local {
            // Hold the exclusive write lock across the local-twin check and
            // publish so two concurrent uploads of one album never both land
            // as local-only albums.
            let mut cell = self
                .core
                .publish
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if crate::publish::session::switched_off(&self.core.live_registry()) {
                tracing::info!("a landing waits: the library is switched off");
                return Err(ImportError::LibraryOff);
            }
            cell.refresh(&registry, &self.core.root_dirs)
                .map_err(store_fault)?;
            let open = cell.open_ref().map_err(store_fault)?;
            let (lock_join, joined, folders) = join_lookup.read(&self.db, "import.join_state")?;
            if lock_join != join || joined != early_joined || folders != early_folders {
                tracing::info!(
                    task_dir,
                    "a landing is planned again: the album it joins changed"
                );
                return Err(ImportError::LibraryChanged(
                    "the album these files join changed".to_owned(),
                ));
            }
            self.ensure_no_local_twin(&task_dir, local)?;
            let staged_dir = finalize_root_and_policies(
                &ctx,
                &open.sandbox,
                &folders,
                &mut root,
                &mut placements,
            )?;
            let _final_root_guard = self.core.root_activity.enter_publish([root.id.clone()]);
            let bundle_id = self.core.ids.new_id();
            let resolve_ctx = ResolveContext {
                import,
                root: &root,
                bundle_id: &bundle_id,
                replaced_snapshot: &replaced_snapshot,
                join: join.as_ref(),
                joined: joined.as_ref(),
                replaced: &replaced,
            };
            let mut resolved =
                self.resolve_placements_and_removals(&resolve_ctx, &open.sandbox, placements)?;
            if resolved.placements.is_empty() {
                return Ok(ImportedAlbum {
                    bundle_id: String::new(),
                    album_id: String::new(),
                    paths: Vec::new(),
                    skipped: resolved.skipped,
                    blocked: resolved.blocked,
                    tags_kept: 0,
                });
            }
            let sidecar_dests = self.sidecar_dests(
                &root,
                &open.sandbox,
                &resolved.placements,
                sidecars,
                &mut resolved.claimed,
            );
            let result = self.stage_and_publish_bundle(
                open,
                PublishInput {
                    ctx: &ctx,
                    root: &root,
                    bundle_id: &bundle_id,
                    staged_dir: &staged_dir,
                    join: &join,
                    replaced: &replaced,
                    placements: &resolved.placements,
                    removals: resolved.removals.clone(),
                    sidecars,
                    sidecar_dests: &sidecar_dests,
                    open_source,
                },
            );
            (resolved, sidecar_dests, staged_dir, bundle_id, result)
        } else {
            let (resolved, sidecar_dests, staged_dir, bundle_id) = {
                let cell = self
                    .core
                    .read_open_publish(&registry)
                    .map_err(store_fault)?;
                if crate::publish::session::switched_off(&self.core.live_registry()) {
                    tracing::info!("a landing waits: the library is switched off");
                    return Err(ImportError::LibraryOff);
                }
                let open = cell.open_ref().map_err(store_fault)?;
                let (lock_join, joined, folders) =
                    join_lookup.read(&self.db, "import.join_state")?;
                if lock_join != join || joined != early_joined || folders != early_folders {
                    tracing::info!(
                        task_dir,
                        "a landing is planned again: the album it joins changed"
                    );
                    return Err(ImportError::LibraryChanged(
                        "the album these files join changed".to_owned(),
                    ));
                }
                let staged_dir = finalize_root_and_policies(
                    &ctx,
                    &open.sandbox,
                    &folders,
                    &mut root,
                    &mut placements,
                )?;
                let bundle_id = self.core.ids.new_id();
                let resolve_ctx = ResolveContext {
                    import,
                    root: &root,
                    bundle_id: &bundle_id,
                    replaced_snapshot: &replaced_snapshot,
                    join: join.as_ref(),
                    joined: joined.as_ref(),
                    replaced: &replaced,
                };
                let mut resolved =
                    self.resolve_placements_and_removals(&resolve_ctx, &open.sandbox, placements)?;
                if resolved.placements.is_empty() {
                    return Ok(ImportedAlbum {
                        bundle_id: String::new(),
                        album_id: String::new(),
                        paths: Vec::new(),
                        skipped: resolved.skipped,
                        blocked: resolved.blocked,
                        tags_kept: 0,
                    });
                }
                let sidecar_dests = self.sidecar_dests(
                    &root,
                    &open.sandbox,
                    &resolved.placements,
                    sidecars,
                    &mut resolved.claimed,
                );
                (resolved, sidecar_dests, staged_dir, bundle_id)
            };
            let _final_root_guard = self.core.root_activity.enter_publish([root.id.clone()]);
            let claimed_tracks: Vec<String> = resolved
                .placements
                .iter()
                .map(|placement| placement.track_id.clone())
                .chain(
                    resolved
                        .removals
                        .iter()
                        .map(|removal| removal.track_id.clone()),
                )
                .collect();
            let claimed_dests: Vec<super::publish::CollisionKey> = resolved
                .placements
                .iter()
                .map(|placement| {
                    super::publish::paths::collision_key(&root.id, &placement.dest_rel)
                })
                .chain(
                    sidecar_dests
                        .iter()
                        .map(|(_, _, dest)| super::publish::paths::collision_key(&root.id, dest)),
                )
                .chain(resolved.removals.iter().map(|removal| {
                    super::publish::paths::collision_key(
                        &removal.seal.root_id,
                        &removal.seal.relative_path,
                    )
                }))
                .collect();
            let _in_flight = self
                .core
                .in_flight
                .try_claim(claimed_tracks, [], claimed_dests)
                .map_err(|error| ImportError::Occupied(error.to_string()))?;
            let cell = self
                .core
                .read_open_publish(&registry)
                .map_err(store_fault)?;
            if crate::publish::session::switched_off(&self.core.live_registry()) {
                tracing::info!("a landing waits: the library is switched off");
                return Err(ImportError::LibraryOff);
            }
            let open = cell.open_ref().map_err(store_fault)?;
            let result = self.stage_and_publish_bundle(
                open,
                PublishInput {
                    ctx: &ctx,
                    root: &root,
                    bundle_id: &bundle_id,
                    staged_dir: &staged_dir,
                    join: &join,
                    replaced: &replaced,
                    placements: &resolved.placements,
                    removals: resolved.removals.clone(),
                    sidecars,
                    sidecar_dests: &sidecar_dests,
                    open_source,
                },
            );
            (resolved, sidecar_dests, staged_dir, bundle_id, result)
        };
        let _ = (&sidecar_dests, &bundle_id);
        // A publish that did not settle waits for recovery, which reads the
        // provenance record: the folder stays until the leftover sweep.
        match self.db.read_blocking("import.staging_settled", |conn| {
            Ok::<_, PublishError>(staging_settled(conn, &task_dir)?)
        }) {
            Ok(true) => remove_staging(&staged_dir),
            Ok(false) => tracing::warn!(
                dir = %staged_dir.display(),
                "import staging folder kept: its publish waits for recovery"
            ),
            Err(error) => tracing::warn!(
                dir = %staged_dir.display(),
                %error,
                "import staging folder kept: the publish journal is unreadable"
            ),
        }
        let bundle = result?;
        self.core.sweep_soon();

        // The commit sealed the match on this album and queued it for
        // automatic management.
        let tracks: Vec<&str> = bundle
            .items
            .iter()
            .map(|item| item.track_id.as_str())
            .collect();
        let album_id = self
            .db
            .read_long("import.album", &CancelFlag::never(), |conn| {
                Ok::<_, PublishError>(crate::identity::import_album(conn, &tracks)?)
            })
            .map_err(|error| fault(format!("the catalog could not be read: {error}")))?
            .ok_or_else(|| fault("imported track is not in the catalog".to_owned()))?;
        // The commit sealed the match; its artist proofs and links follow
        // in their own write, so they can never fail the publish.
        if local.is_none() {
            self.identify_store.link_after_command(&album_id);
        }
        let paths = bundle
            .items
            .iter()
            .map(|item| root.path.join(&item.dest_rel))
            .collect();
        let tags_kept = resolved
            .placements
            .iter()
            .filter(|placement| placement.policy == EffectivePolicy::LocalMetadata)
            .count();
        Ok(ImportedAlbum {
            bundle_id: bundle.id.clone(),
            album_id,
            paths,
            skipped: resolved.skipped,
            blocked: resolved.blocked,
            tags_kept,
        })
    }

    /// Resolve import files and extras into source entries, probe their audio
    /// formats and stream headers, and snapshot any replaced catalog rows.
    fn collect_import_sources<'a>(
        &self,
        import: &'a DownloadImport,
        release: &Release,
        registry: &RootRegistry,
        open_source: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
    ) -> Result<(PreparedSources<'a>, ReplacedSnapshot), ImportError> {
        let fault = |message: String| ImportError::LocalFault(message);
        let mut sources = Vec::with_capacity(import.files.len() + import.extras.len());
        for file in &import.files {
            let track = release.tracks.get(file.track).ok_or_else(|| {
                fault("a file names a track the release does not have".to_owned())
            })?;
            sources.push((&file.path, track.clone(), file.replaces.as_slice()));
        }
        for extra in &import.extras {
            sources.push((
                &extra.path,
                super::matching::ReleaseTrack {
                    title: extra.title.clone(),
                    disc: extra.disc.max(1),
                    position: extra.position,
                    ..super::matching::ReleaseTrack::default()
                },
                &[],
            ));
        }
        let replaced_ids: Vec<String> = sources
            .iter()
            .flat_map(|(_, _, replaces)| replaces.iter().cloned())
            .collect();
        let indexed = self.indexed_copies("import.replaced_rows", &replaced_ids)?;
        let old_copies: Vec<Result<Vec<Target>, String>> = sources
            .iter()
            .map(|(_, _, replaces)| old_copies(registry, &indexed, replaces))
            .collect();
        let mut formats = Vec::with_capacity(sources.len());
        for (path, _, _) in &sources {
            formats.push(
                super::tags::format_for_path(path)
                    .map_err(|error| fault(format!("unsupported file: {error}")))?,
            );
        }
        let headers: Vec<HeaderInfo> = sources
            .iter()
            .map(|(path, _, _)| stream_header(path, open_source))
            .collect();
        Ok((
            PreparedSources {
                sources,
                old_copies,
                formats,
                headers,
            },
            ReplacedSnapshot {
                ids: replaced_ids,
                indexed,
            },
        ))
    }

    /// Pick the initial library root and rendered relative destinations for an
    /// import.
    ///
    /// Joins, upgrades, drop imports and downloads for an album the library
    /// already holds take the first folder where no file's destination is
    /// excluded. A plain download takes the first folder whose policy is
    /// automatic tags at every file's destination, else that same folder,
    /// where it keeps the tags it came with.
    fn choose_import_root(
        &self,
        ctx: &ImportPlanContext<'_>,
        prepared: &PreparedSources<'_>,
        has_join: bool,
        early_folders: &[Option<(String, String)>],
    ) -> Result<(LibraryRoot, Vec<String>), ImportError> {
        let fault = |message: String| ImportError::LocalFault(message);
        let render_logged = |root: &LibraryRoot| {
            prepared
                .sources
                .iter()
                .zip(prepared.formats.iter().zip(&prepared.headers))
                .map(|((_, track, _), (format, header))| {
                    render_dest_name(ctx.script, ctx.release, root, track, *format, header)
                })
                .collect::<Result<Vec<String>, ImportError>>()
                .inspect_err(|error| {
                    tracing::info!(
                        root = root.id,
                        ?error,
                        "an import skips a folder the naming script gives no path in"
                    );
                })
        };
        let usable: Vec<&LibraryRoot> = ctx
            .registry
            .roots()
            .iter()
            .filter(|root| root.policy != EffectivePolicy::Excluded)
            .collect();
        if usable.is_empty() {
            return Err(fault("no library root takes imports".to_owned()));
        }
        let plain = !has_join
            && matches!(
                ctx.import.origin,
                ImportOrigin::Download | ImportOrigin::Folder
            )
            && ctx.import.files.iter().all(|file| file.replaces.is_empty())
            && !self
                .db
                .read_blocking("import.group_held", |conn| {
                    Ok::<_, PublishError>(crate::identity::reads::group_owned(
                        conn,
                        &ctx.release.release_group_id,
                    )?)
                })
                .map_err(store_fault)?;
        let tagged = plain
            .then(|| {
                usable
                    .iter()
                    .filter(|root| !ctx.left_out.contains(&root.id))
                    .find_map(|root| {
                        let dests = render_logged(root).ok()?;
                        dests
                            .iter()
                            .all(|dest| {
                                root.policy_for(&root.path.join(dest)) == EffectivePolicy::Automatic
                            })
                            .then_some((*root, dests))
                    })
            })
            .flatten();
        let (root, dests) = match tagged {
            Some(chosen) => chosen,
            None => {
                // The first refusal says why when no folder takes the
                // files: the script's own fault, or an excluded path.
                let mut refused = None;
                let chosen = usable.iter().find_map(|root| {
                    let dests = render_logged(root)
                        .inspect_err(|error| {
                            refused.get_or_insert_with(|| error.clone());
                        })
                        .ok()?;
                    let landed: Vec<String> = dests
                        .iter()
                        .zip(early_folders)
                        .map(|(dest, folder)| landing_dest(root, dest, folder))
                        .collect();
                    match excluded_dest(root, &landed) {
                        Some(dest) => {
                            refused.get_or_insert_with(|| excluded_refusal(root, dest));
                            None
                        }
                        None => Some((*root, dests)),
                    }
                });
                chosen.ok_or_else(|| {
                    refused.unwrap_or_else(|| fault("no library root takes imports".to_owned()))
                })?
            }
        };
        Ok((root.clone(), dests))
    }

    /// Ensure no unfinished publish still owns this download's staging folder.
    ///
    /// An earlier publish from this folder that a busy database stopped gets
    /// its recovery now, not at the next maintenance tick. This pass waits
    /// even when that settles it: recovery may have finished it forward, so
    /// the next pass plans afresh and finds the files owned.
    fn ensure_staging_settled(
        &self,
        registry: &RootRegistry,
        task_dir: &str,
    ) -> Result<(), ImportError> {
        let settled = self
            .db
            .read_blocking("import.staging_settled", |conn| {
                Ok::<_, PublishError>(staging_settled(conn, task_dir)?)
            })
            .map_err(store_fault)?;
        if settled {
            return Ok(());
        }
        {
            let mut cell = self
                .core
                .publish
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            cell.refresh(registry, &self.core.root_dirs)
                .map_err(store_fault)?;
            cell.retry_held().map_err(store_fault)?;
        }
        let attention = self
            .db
            .read_blocking("import.staging_needs_attention", |conn| {
                Ok::<_, PublishError>(staging_needs_attention(conn, task_dir)?)
            })
            .map_err(store_fault)?;
        if attention {
            return Err(ImportError::LocalFault(
                "an earlier import of this download needs attention".to_owned(),
            ));
        }
        tracing::warn!(
            task_dir,
            "a landing waits: an earlier import of this download was unfinished"
        );
        Err(ImportError::Busy(
            "an earlier import of this download was unfinished".to_owned(),
        ))
    }

    /// Refuse a local-only upload when the library already holds a matching album.
    fn ensure_no_local_twin(
        &self,
        task_dir: &str,
        local: &LocalOnlyAlbum,
    ) -> Result<(), ImportError> {
        let twin = self
            .db
            .read_blocking("import.local_twin", |conn| {
                Ok::<_, PublishError>(crate::identity::reads::local_twin(
                    conn,
                    &droppedneedle_kernel::db::fold_text(&local.title),
                    &droppedneedle_kernel::db::fold_text(&local.album_artist),
                    local.tagged_group.as_deref(),
                    local.tagged_release.as_deref(),
                )?)
            })
            .map_err(store_fault)?;
        if let Some((title, artist)) = twin {
            tracing::info!(task_dir, "a local-only album is held: the library has it");
            return Err(ImportError::AlreadyInLibrary(if artist.is_empty() {
                format!("Your library already has {title}.")
            } else {
                format!("Your library already has {title} by {artist}.")
            }));
        }
        Ok(())
    }

    /// Allocate track ids, filter occupied or blocked placements, and plan
    /// removals for replaced copies.
    fn resolve_placements_and_removals(
        &self,
        ctx: &ResolveContext<'_>,
        sandbox: &super::publish::Sandbox,
        placements: Vec<Placement>,
    ) -> Result<ResolvedPlacements, ImportError> {
        // A replaced track that left the catalog since it was read has no
        // file to take away. One indexed again since then has a file the
        // plan did not read, which would stay beside the new one: the
        // import is planned again.
        let still_indexed =
            self.indexed_copies("import.replaced_indexed", &ctx.replaced_snapshot.ids)?;
        let read_before: std::collections::HashSet<&str> = ctx
            .replaced_snapshot
            .indexed
            .iter()
            .map(|copy| copy.id.as_str())
            .collect();
        if let Some(back) = still_indexed
            .iter()
            .find(|copy| !read_before.contains(copy.id.as_str()))
        {
            tracing::info!(
                track_id = back.id,
                "an import is planned again: a track it replaces is back in the library"
            );
            return Err(ImportError::LibraryChanged(
                "a track this import replaces is back in the library".to_owned(),
            ));
        }
        let still_indexed: std::collections::HashSet<&str> =
            still_indexed.iter().map(|copy| copy.id.as_str()).collect();
        // Files bound for a taken destination are held on their own (the
        // first of two files bound for one path keeps it); the rest import.
        // A file whose replaced tracks cannot be taken away is held too,
        // and its old copies stay where they are.
        // Resolve planned track ids for all non-blocked placements in a single
        // read transaction instead of checking out a reader per file.
        let planned_ids: Vec<Option<Result<String, String>>> = {
            let candidates: Vec<(usize, String, Vec<String>)> = placements
                .iter()
                .enumerate()
                .filter_map(|(idx, placement)| {
                    let targets = placement.replaces.as_ref().ok()?;
                    let freed: Vec<String> = targets
                        .iter()
                        .filter(|target| still_indexed.contains(target.track_id.as_str()))
                        .map(|target| target.track_id.clone())
                        .collect();
                    Some((idx, placement.dest_rel.clone(), freed))
                })
                .collect();
            let mut results: Vec<Option<Result<String, String>>> = vec![None; placements.len()];
            if !candidates.is_empty() {
                let resolved = self
                    .db
                    .read_blocking("import.planned_track_ids", |conn| {
                        let mut out = Vec::with_capacity(candidates.len());
                        for (idx, dest_rel, freed) in &candidates {
                            out.push((
                                *idx,
                                self.planned_track_id(
                                    conn,
                                    &ctx.root.id,
                                    dest_rel,
                                    ctx.join.is_some(),
                                    ctx.joined,
                                    ctx.replaced,
                                    freed,
                                )?,
                            ));
                        }
                        Ok::<_, PublishError>(out)
                    })
                    .map_err(store_fault)?;
                for (idx, outcome) in resolved {
                    results[idx] = Some(outcome);
                }
            }
            results
        };
        let mut skipped = Vec::new();
        let mut blocked = Vec::new();
        let mut removals: Vec<RemoveItem> = Vec::new();
        let mut claimed = std::collections::HashSet::new();
        let mut claimed_tracks = std::collections::HashSet::new();
        let mut kept = Vec::with_capacity(placements.len());
        for (mut placement, planned_id) in placements.into_iter().zip(planned_ids) {
            let targets: Vec<Target> = match &placement.replaces {
                Ok(targets) => targets
                    .iter()
                    .filter(|target| still_indexed.contains(target.track_id.as_str()))
                    .cloned()
                    .collect(),
                Err(reason) => {
                    blocked.push((placement.index, reason.clone()));
                    continue;
                }
            };
            let key = super::publish::collision_key(&ctx.root.id, &placement.dest_rel);
            // The file's own old copies leave first, so the paths they hold
            // are not taken. Anything else at the destination, or under a
            // name that folds to it, is.
            let leaving: Vec<&Path> = targets
                .iter()
                .filter_map(|target| match &target.probe {
                    Probe::File { path, .. } => Some(path.as_path()),
                    Probe::Gone => None,
                })
                .collect();
            let occupied = sandbox
                .resolve_no_symlink(&ctx.root.id, &placement.dest_rel)
                .map(|dest| taken(&ctx.root.id, &dest, &leaving))
                .unwrap_or(true);
            let reason = if !claimed.insert(key.clone()) {
                Some(format!(
                    "another file of this download goes to {}",
                    placement.dest_rel
                ))
            } else if occupied {
                Some(format!("a file already sits at {}", placement.dest_rel))
            } else {
                match planned_id
                    .unwrap_or_else(|| Err("no free track id for an imported file".to_owned()))
                {
                    Ok(track_id) => {
                        placement.track_id = track_id;
                        None
                    }
                    Err(reason) => Some(reason),
                }
            };
            if let Some(reason) = reason {
                skipped.push((placement.index, reason));
                continue;
            }
            // Only a file that imports takes its old copies away.
            let targets: Vec<Target> = targets
                .into_iter()
                .filter(|target| !claimed_tracks.contains(&target.track_id))
                .collect();
            if !targets.is_empty() {
                match remove::plan(
                    &self.db,
                    sandbox,
                    ctx.bundle_id,
                    &targets,
                    &[],
                    "FILE_RECYCLED",
                    ctx.import.actor.as_deref(),
                    None,
                    self.core.clock.now_system(),
                ) {
                    Ok(removal) => {
                        claimed_tracks.extend(targets.iter().map(|target| target.track_id.clone()));
                        removals.extend(removal.items);
                    }
                    Err(Refusal::Publish {
                        error:
                            error @ (PublishError::Store(_)
                            | PublishError::Interrupted(_)
                            | PublishError::BinsUnknown(_)
                            | PublishError::TimedOut(_)),
                        ..
                    }) => return Err(store_fault(error)),
                    Err(refusal) => {
                        claimed.remove(&key);
                        blocked.push((placement.index, blocked_reason(&refusal)));
                        continue;
                    }
                }
            }
            kept.push(placement);
        }
        Ok(ResolvedPlacements {
            placements: kept,
            skipped,
            blocked,
            removals,
            claimed,
        })
    }

    /// Copy audio files and sidecars into staging, write provenance, seal the
    /// bundle and publish it atomically.
    fn stage_and_publish_bundle(
        &self,
        open: &crate::publish::session::OpenPublish,
        input: PublishInput<'_>,
    ) -> Result<PlanBundle, ImportError> {
        let fault = |message: String| ImportError::LocalFault(message);
        let PublishInput {
            ctx,
            root,
            bundle_id,
            staged_dir,
            join,
            replaced,
            placements,
            removals,
            sidecars,
            sidecar_dests,
            open_source,
        } = input;
        // Where a file sits on the join's release, when the import matched
        // that release (an extra file has no place).
        let joined_track = |track: &super::matching::ReleaseTrack| {
            join.as_ref()
                .filter(|join| !track.id.is_empty() && ctx.release.answers_to(&join.release_mbid))
                .map(|_| JoinedTrack {
                    recording_mbid: track.recording_id.clone(),
                    release_track_mbid: track.id.clone(),
                    disc: track.disc.max(1),
                    position: track.position,
                    replaced: replaced
                        .iter()
                        .find(|(on, _)| on.eq_ignore_ascii_case(&track.id))
                        .map(|(_, old)| old.clone()),
                })
        };
        let dest_policy = |policy: EffectivePolicy| super::publish::planner::Adoption {
            policy,
            policy_revision: ctx.registry.fingerprint().to_owned(),
            download_task_id: (ctx.import.origin == ImportOrigin::Download)
                .then(|| ctx.import.task_id.clone()),
            source_path: None,
            ingest_source: ctx.import.origin.as_str().to_owned(),
            join: join.clone(),
            track: None,
            set_aside: false,
            copy_seal: None,
        };
        let mut items = Vec::with_capacity(placements.len());
        let mut next_sidecar = 0usize;
        for placement in placements {
            let staged = open
                .sandbox
                .resolve_no_symlink(&root.id, &placement.staged_rel)
                .map_err(|error| fault(error.to_string()))?;
            let source = open_source(&placement.source)
                .map_err(|error| fault(format!("copy into the library failed: {error}")))?;
            let fingerprint = copy_in(source, &staged)
                .map_err(|error| fault(format!("copy into the library failed: {error}")))?;
            let track = &placement.track;
            let mut carried = Vec::new();
            for (sidecar, dest_rel) in sidecar_dests
                .iter()
                .filter(|dest| dest.0 == placement.index)
                .map(|dest| (&sidecars[dest.1], &dest.2))
            {
                let staged_rel = format!("{}/sidecar-{next_sidecar:03}", ctx.task_dir);
                next_sidecar += 1;
                let copied = open
                    .sandbox
                    .resolve_no_symlink(&root.id, &staged_rel)
                    .map_err(|error| std::io::Error::other(error.to_string()))
                    .and_then(|staged| copy_in(open_source(&sidecar.path)?, &staged));
                match copied {
                    Ok(fingerprint) => carried.push(super::publish::planner::SidecarPlan {
                        source_root: root.id.clone(),
                        source_rel: staged_rel,
                        dest_root: root.id.clone(),
                        dest_rel: dest_rel.clone(),
                        fingerprint,
                        rewritten: None,
                    }),
                    Err(error) => tracing::info!(
                        %error,
                        "an import leaves a sidecar it could not copy where it was"
                    ),
                }
            }
            items.push(PlanItem {
                track_id: placement.track_id.clone(),
                source_root: root.id.clone(),
                source_rel: placement.staged_rel.clone(),
                dest_root: root.id.clone(),
                dest_rel: placement.dest_rel.clone(),
                kind: PlanKind::Move,
                staged_bytes_estimate: fingerprint.size + 65_536,
                fingerprint,
                identity: ReleaseIdentity {
                    release_mbid: ctx.release.id.clone(),
                    release_group_mbid: ctx.release.release_group_id.clone(),
                    recording_mbid: track.recording_id.clone(),
                    release_track_mbid: track.id.clone(),
                    album_identity_revision: 0,
                    mapping_revision: 0,
                },
                override_revision: 0,
                capabilities: if placement.tags.is_empty() {
                    vec![Capability::SameRootMove]
                } else {
                    vec![Capability::Metadata, Capability::SameRootMove]
                },
                format: placement.format,
                managed_updates: placement.tags.clone(),
                sidecars: carried,
                adopt: Some(super::publish::planner::Adoption {
                    source_path: Some(placement.source.to_string_lossy().into_owned()),
                    track: joined_track(track),
                    copy_seal: join.is_some().then(|| CopySeal {
                        disc: track.disc,
                        folder: placement.copy_folder.clone(),
                    }),
                    set_aside: placement.set_aside,
                    ..dest_policy(placement.policy)
                }),
                replaces: None,
                outputs: Vec::new(),
                removals: Vec::new(),
                sealed: None,
                normalize_tags: false,
                raw_header_restore: None,
            });
        }
        write_provenance(staged_dir, ctx.import, bundle_id, &items)
            .map_err(|error| fault(format!("import provenance not written: {error}")))?;
        let bundle = PlanBundle {
            id: bundle_id.to_owned(),
            items,
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision: crate::publish::session::policy_revision_u64(ctx.registry),
            put_back: None,
            added: None,
            removal: (!removals.is_empty()).then(|| Removal {
                reason_code: "FILE_RECYCLED".to_owned(),
                actor: ctx.import.actor.clone(),
                items: removals,
                sidecars: Vec::new(),
                undo: None,
                album_removed: None,
                guard: None,
            }),
            from_match: false,
            commit_as_undone: false,
        };
        let token_hash = sha256_hex(bundle.id.as_bytes());
        let live = SealRecheck {
            fingerprints: bundle
                .items
                .iter()
                .map(|item| (item.track_id.clone(), item.fingerprint.clone()))
                .collect(),
            identities: bundle
                .items
                .iter()
                .map(|item| (item.track_id.clone(), item.identity.clone()))
                .collect(),
            overrides: bundle
                .items
                .iter()
                .map(|item| (item.track_id.clone(), item.override_revision))
                .collect(),
            profile_revision: PINNED_REVISION,
            naming_revision: PINNED_REVISION,
            policy_revision: bundle.policy_revision,
            settings_revision: PINNED_REVISION,
            today_day: self.core.clock.today_day(),
            token_hash: token_hash.clone(),
        };
        let sealed = SealedPreview::seal(
            bundle,
            token_hash,
            PINNED_REVISION,
            self.core.clock.today_day() + 1,
        );
        open.publisher
            .publish(&sealed, &live, &BTreeMap::new())
            .map_err(|error| match error {
                PublishError::Collision(detail) => ImportError::Occupied(detail.message),
                PublishError::JoinChanged(detail) => ImportError::LibraryChanged(detail.message),
                other => store_fault(other),
            })?;
        Ok(sealed.bundle)
    }

    /// Where each sidecar the destination folder's patterns name goes:
    /// `(placement index, sidecar index, destination)`. It goes beside the
    /// files placed from the nearest folder at or above its own (never
    /// above the album folder it came in) that holds any: into the folder
    /// their destinations share, with its path below that folder kept. One
    /// whose destination is taken, excluded, claimed by another file of the
    /// bundle, or would sit directly in the library folder, is left out.
    fn sidecar_dests(
        &self,
        root: &LibraryRoot,
        sandbox: &super::publish::Sandbox,
        placements: &[Placement],
        sidecars: &[SidecarSource],
        claimed: &mut std::collections::HashSet<super::publish::CollisionKey>,
    ) -> Vec<(usize, usize, String)> {
        if sidecars.is_empty() {
            return Vec::new();
        }
        let patterns =
            super::management::profile::sidecar_patterns(&self.settings.management, &root.id);
        let mut dests = Vec::new();
        for (ordinal, sidecar) in sidecars.iter().enumerate() {
            let folded = crate::publish::paths::fold_component(&sidecar.rel);
            if !super::management::planner::sidecar_match(&patterns, &folded) {
                continue;
            }
            let depth = Path::new(&sidecar.rel).components().count();
            let Some(album_dir) = sidecar.path.ancestors().nth(depth) else {
                continue;
            };
            let mut found = None;
            for dir in sidecar.path.ancestors().skip(1) {
                if !dir.starts_with(album_dir) {
                    break;
                }
                let below: Vec<&Placement> = placements
                    .iter()
                    .filter(|placement| placement.source.starts_with(dir))
                    .collect();
                if !below.is_empty() {
                    found = Some((dir, below));
                    break;
                }
            }
            let Some((dir, below)) = found else {
                continue;
            };
            let Some(folder) =
                shared_folder(below.iter().map(|placement| placement.dest_rel.as_str()))
            else {
                continue;
            };
            let Ok(rest) = sidecar.path.strip_prefix(dir) else {
                continue;
            };
            let dest_rel = format!("{folder}/{}", rest.to_string_lossy());
            let excluded = root.policy_for(&root.path.join(&dest_rel)) == EffectivePolicy::Excluded;
            let occupied = sandbox
                .resolve_no_symlink(&root.id, &dest_rel)
                .map(|dest| taken(&root.id, &dest, &[]))
                .unwrap_or(true);
            if excluded
                || occupied
                || !claimed.insert(super::publish::collision_key(&root.id, &dest_rel))
            {
                tracing::info!(
                    dest_rel,
                    "an import leaves a sidecar whose place is taken where it was"
                );
                continue;
            }
            dests.push((below[0].index, ordinal, dest_rel));
        }
        dests
    }

    /// The track id a file bound for `dest_rel` takes, or why it is held.
    /// Without a join, as a scan would: the row at the path (a track whose
    /// file is gone), else the stable id. With one, the row at the path is
    /// taken only when it is on the joined album and not excluded; any
    /// other row there keeps its id and gives up the path in the commit,
    /// unless the catalog still lists its file, which holds this one as an
    /// occupied destination. A row the file replaces as another version
    /// (`replaced`) is never taken: it keeps what describes its own
    /// recording. The file then takes the stable id, or a new one when
    /// that is taken. A track the file replaces (`freed`) leaves the
    /// catalog in the same commit, so it never counts as still listed.
    #[allow(clippy::too_many_arguments)]
    fn planned_track_id(
        &self,
        conn: &rusqlite::Connection,
        root_id: &str,
        dest_rel: &str,
        join: bool,
        joined: Option<&JoinedAlbum>,
        replaced: &[(String, String)],
        freed: &[String],
    ) -> rusqlite::Result<Result<String, String>> {
        use rusqlite::OptionalExtension as _;
        if !join {
            return Ok(super::scan::sqlite_store::adoptable_track_id(
                conn, root_id, dest_rel, true,
            )?
            .ok_or_else(|| "no free track id for an imported file".to_owned()));
        }
        let at_path: Option<(String, String, Availability)> = conn
            .query_row(
                crate::import::sql::PLANNED_TRACK_ID.text(),
                rusqlite::params![root_id, dest_rel],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((id, album, availability)) = at_path {
            if availability != Availability::Excluded
                && joined.is_some_and(|joined| joined.album_id == album)
                && !replaced.iter().any(|(_, old)| *old == id)
            {
                return Ok(Ok(id));
            }
            if availability == Availability::Indexed && !freed.contains(&id) {
                return Ok(Err(format!(
                    "a track of another album is still listed at {dest_rel}"
                )));
            }
        }
        Ok(Ok(super::scan::sqlite_store::adoptable_track_id(
            conn, root_id, dest_rel, false,
        )?
        .unwrap_or_else(|| self.core.ids.new_id())))
    }

    /// The indexed tracks among `ids`, with their files, in one read.
    fn indexed_copies(
        &self,
        name: &'static str,
        ids: &[String],
    ) -> Result<Vec<sql::IndexedCopy>, ImportError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids = serde_json::to_string(ids)
            .map_err(|error| ImportError::LocalFault(error.to_string()))?;
        self.db
            .read_blocking(name, |conn| {
                let mut statement = conn.prepare_cached(sql::INDEXED_COPIES.text())?;
                let rows = statement
                    .query_map([&ids], sql::IndexedCopy::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, PublishError>(rows)
            })
            .map_err(store_fault)
    }
}

type ImportSourceEntry<'a> = (&'a PathBuf, super::matching::ReleaseTrack, &'a [String]);

struct ImportPlanContext<'a> {
    import: &'a DownloadImport,
    release: &'a Release,
    registry: &'a RootRegistry,
    script: &'a str,
    task_dir: &'a str,
    local: Option<&'a LocalOnlyAlbum>,
    left_out: &'a [String],
}

struct PreparedSources<'a> {
    sources: Vec<ImportSourceEntry<'a>>,
    old_copies: Vec<Result<Vec<Target>, String>>,
    formats: Vec<AudioFormat>,
    headers: Vec<HeaderInfo>,
}

struct ReplacedSnapshot {
    ids: Vec<String>,
    indexed: Vec<sql::IndexedCopy>,
}

struct JoinLookup<'a> {
    given: Option<AlbumJoin>,
    keyed: bool,
    release: &'a Release,
    wanted: Vec<(String, String)>,
    discs: Vec<u32>,
}

impl<'a> JoinLookup<'a> {
    /// Files fetched for a library copy join it. Files with no such copy that
    /// replace no track join the copy on their own release, when the library
    /// holds one ([`crate::identity::copy_on_release`]).
    fn new(
        join: Option<ImportJoin>,
        ctx: &ImportPlanContext<'a>,
        sources: &[ImportSourceEntry<'_>],
    ) -> (Self, Vec<(String, String)>) {
        let replaced = join
            .as_ref()
            .map(|join| join.replaced.clone())
            .unwrap_or_default();
        let given = join.map(|join| AlbumJoin {
            album_id: join.album_id,
            release_mbid: join.release_mbid,
            release_group_mbid: ctx.release.release_group_id.clone(),
            exact: false,
        });
        // A local-only album joins nothing.
        let keyed = given.is_none()
            && ctx.local.is_none()
            && ctx.import.files.iter().all(|file| file.replaces.is_empty());
        let wanted: Vec<(String, String)> = ctx
            .import
            .files
            .iter()
            .filter_map(|file| ctx.release.tracks.get(file.track))
            .map(|track| (track.id.clone(), track.recording_id.clone()))
            .collect();
        let discs: Vec<u32> = sources.iter().map(|(_, track, _)| track.disc).collect();
        (
            Self {
                given,
                keyed,
                release: ctx.release,
                wanted,
                discs,
            },
            replaced,
        )
    }

    fn read(&self, db: &Db, name: &'static str) -> Result<JoinState, ImportError> {
        if self.given.is_none() && !self.keyed {
            return Ok((None, None, vec![None; self.discs.len()]));
        }
        db.read_blocking(name, |conn| {
            // The join, the album it lands on and the folder of each file's
            // copy must agree, so the statements share this closure.
            let join = match &self.given {
                Some(given) => Some(given.clone()),
                None if self.keyed => {
                    crate::identity::copy_on_release(conn, &self.release.id, &self.wanted)?.map(
                        |copy| AlbumJoin {
                            album_id: copy.album_id,
                            release_mbid: copy.release_mbid,
                            release_group_mbid: self.release.release_group_id.clone(),
                            exact: true,
                        },
                    )
                }
                None => None,
            };
            let joined = match &join {
                Some(join) => joined_album(conn, join)?,
                None => None,
            };
            let mut folders = Vec::with_capacity(self.discs.len());
            for disc in &self.discs {
                folders.push(match &joined {
                    Some(joined) => copy_folder(conn, &joined.album_id, *disc)?,
                    None => None,
                });
            }
            Ok::<_, PublishError>((join, joined, folders))
        })
        .map_err(store_fault)
    }
}

struct ResolveContext<'a> {
    import: &'a DownloadImport,
    root: &'a LibraryRoot,
    bundle_id: &'a str,
    replaced_snapshot: &'a ReplacedSnapshot,
    join: Option<&'a AlbumJoin>,
    joined: Option<&'a JoinedAlbum>,
    replaced: &'a [(String, String)],
}

struct ResolvedPlacements {
    placements: Vec<Placement>,
    skipped: Vec<(usize, String)>,
    blocked: Vec<(usize, String)>,
    removals: Vec<RemoveItem>,
    claimed: std::collections::HashSet<super::publish::CollisionKey>,
}

struct PublishInput<'a> {
    ctx: &'a ImportPlanContext<'a>,
    root: &'a LibraryRoot,
    bundle_id: &'a str,
    staged_dir: &'a Path,
    join: &'a Option<AlbumJoin>,
    replaced: &'a [(String, String)],
    placements: &'a [Placement],
    removals: Vec<RemoveItem>,
    sidecars: &'a [SidecarSource],
    sidecar_dests: &'a [(usize, usize, String)],
    open_source: &'a dyn Fn(&Path) -> std::io::Result<std::fs::File>,
}

fn render_dest_name(
    script: &str,
    release: &Release,
    root: &LibraryRoot,
    track: &super::matching::ReleaseTrack,
    format: AudioFormat,
    header: &HeaderInfo,
) -> Result<String, ImportError> {
    let named = super::matching::ReleaseTrack {
        disc: track.disc.max(1),
        ..track.clone()
    };
    naming::render(
        script,
        &naming::variables(release, &named, format.as_str(), header),
        &root.path.to_string_lossy(),
    )
    .map_err(|error| ImportError::NamingScript(error.to_string()))
}

/// A joined file goes beside its copy's files, named as the script names it.
fn beside_copy(
    root: &LibraryRoot,
    dest: &str,
    folder: &Option<(String, String)>,
) -> Option<String> {
    let (copy_root, folder) = folder.as_ref()?;
    let file = Path::new(dest).file_name()?;
    (*copy_root == root.id).then(|| format!("{folder}/{}", file.to_string_lossy()))
}

/// Where a file the script names `dest` lands in `root`: beside its copy when
/// that is there and not excluded, else at `dest`.
fn landing_dest(root: &LibraryRoot, dest: &str, folder: &Option<(String, String)>) -> String {
    beside_copy(root, dest, folder)
        .filter(|at| root.policy_for(&root.path.join(at)) != EffectivePolicy::Excluded)
        .unwrap_or_else(|| dest.to_owned())
}

/// Build the initial `Placement` list with filtered Picard release tags.
fn build_placements(
    ctx: &ImportPlanContext<'_>,
    root_policy: EffectivePolicy,
    prepared: PreparedSources<'_>,
    dests: Vec<String>,
) -> Result<Vec<Placement>, ImportError> {
    let fault = |message: String| ImportError::LocalFault(message);
    let mut placements = Vec::with_capacity(prepared.sources.len());
    for (ordinal, ((((path, track, _), replaces), (format, header)), dest_rel)) in prepared
        .sources
        .into_iter()
        .zip(prepared.old_copies)
        .zip(prepared.formats.into_iter().zip(prepared.headers))
        .zip(dests)
        .enumerate()
    {
        let mut tags = super::tags::picard::release_tags(ctx.release, &track);
        tags.retain(|name, values| {
            super::tags::TagField::from_name(name).is_some_and(|field| {
                super::tags::save::accepts(&super::tags::TagEdit::new(field, values.clone()))
            })
        });
        // A local-only album keeps its tags as they came.
        if ctx.local.is_some() || !super::tags::save::writable(format) {
            tags.clear();
        }
        let tags = TagUpdates::from_fields(tags)
            .map_err(|error| fault(format!("release tags: {error}")))?;
        placements.push(Placement {
            index: ordinal,
            source: path.clone(),
            track,
            staged_rel: format!("{}/{ordinal:03}.{}", ctx.task_dir, format.as_str()),
            dest_rel,
            format,
            header,
            tags,
            policy: root_policy,
            track_id: String::new(),
            replaces,
            copy_folder: None,
            set_aside: ctx
                .import
                .files
                .get(ordinal)
                .is_some_and(|file| file.set_aside),
        });
    }
    Ok(placements)
}

/// Relocate joined files to their existing copy root when eligible, resolve
/// the staging directory, and lock in per-destination policies.
fn finalize_root_and_policies(
    ctx: &ImportPlanContext<'_>,
    sandbox: &super::publish::Sandbox,
    folders: &[Option<(String, String)>],
    root: &mut LibraryRoot,
    placements: &mut [Placement],
) -> Result<PathBuf, ImportError> {
    let fault = |message: String| ImportError::LocalFault(message);
    for (placement, folder) in placements.iter_mut().zip(folders) {
        placement.copy_folder.clone_from(folder);
    }
    // When the copy sits in another library folder, the files go there, staged
    // there too, if that folder is there, takes managed writes and leaves none
    // of them excluded; else they stay in the folder chosen above.
    let copy_roots: std::collections::BTreeSet<&str> = folders
        .iter()
        .flatten()
        .map(|(copy_root, _)| copy_root.as_str())
        .collect();
    let moved = match copy_roots.into_iter().collect::<Vec<_>>()[..] {
        [copy_root] if copy_root != root.id => ctx
            .registry
            .resolve(copy_root)
            .filter(|other| !ctx.left_out.contains(&other.id))
            .and_then(|other| {
                let dests = placements
                    .iter()
                    .zip(folders)
                    .map(|(placement, folder)| {
                        let rendered = render_dest_name(
                            ctx.script,
                            ctx.release,
                            other,
                            &placement.track,
                            placement.format,
                            &placement.header,
                        )
                        .ok()?;
                        Some(beside_copy(other, &rendered, folder).unwrap_or(rendered))
                    })
                    .collect::<Option<Vec<String>>>()?;
                if excluded_dest(other, &dests).is_some() {
                    return None;
                }
                let staged = sandbox.resolve_no_symlink(&other.id, ctx.task_dir).ok()?;
                Some((other.clone(), dests, staged))
            }),
        _ => None,
    };
    let staged_dir = match moved {
        Some((other, dests, staged)) => {
            *root = other;
            for (placement, dest) in placements.iter_mut().zip(dests) {
                placement.dest_rel = dest;
            }
            staged
        }
        None => {
            for (placement, folder) in placements.iter_mut().zip(folders) {
                placement.dest_rel = landing_dest(root, &placement.dest_rel, folder);
            }
            sandbox
                .resolve_no_symlink(&root.id, ctx.task_dir)
                .map_err(|error| {
                    if matches!(error, PublishError::FolderMissing) {
                        tracing::warn!(
                            root = root.id,
                            "a landing stopped: the library folder is not there"
                        );
                        return ImportError::FolderMissing(root.path.display().to_string());
                    }
                    fault(error.to_string())
                })?
        }
    };
    // A folder that keeps its own tags takes the file as it came. The policy is
    // read here, at the final destination and under the lock, so the bytes and
    // the row's policy agree. The copy a join was judged by may have moved
    // since: nothing lands excluded.
    for placement in placements {
        placement.policy = root.policy_for(&root.path.join(&placement.dest_rel));
        if placement.policy == EffectivePolicy::Excluded {
            return Err(excluded_refusal(root, &placement.dest_rel));
        }
        if placement.policy == EffectivePolicy::LocalMetadata {
            placement.tags = TagUpdates::new();
        }
    }
    Ok(staged_dir)
}

/// The files of the tracks in `replaces` that `indexed` lists, each probed
/// once before the publish lock (see [`remove::probe`]), or why one of
/// them cannot be taken away. A track no longer indexed has no file to
/// take away.
fn old_copies(
    registry: &RootRegistry,
    indexed: &[sql::IndexedCopy],
    replaces: &[String],
) -> Result<Vec<Target>, String> {
    let mut targets = Vec::with_capacity(replaces.len());
    for copy in indexed.iter().filter(|copy| replaces.contains(&copy.id)) {
        let target = crate::removal::probed_target(
            registry,
            &copy.id,
            &copy.root_id,
            &copy.relative_path,
            None,
        );
        match target {
            Ok(target) => targets.push(target),
            Err(TargetFault::OutsideRoot) => return Err(OUTSIDE_ROOT.to_owned()),
            Err(TargetFault::Unreadable(error)) => {
                tracing::warn!(%error, track_id = copy.id, "the copy an imported file replaces could not be read");
                return Err("Your copy could not be read.".to_owned());
            }
        }
    }
    Ok(targets)
}

/// Whether something other than the files in `leaving` sits at `dest`, or,
/// when nothing has that exact name, beside it under a name that folds to
/// the same one (case or Unicode), as the publisher's collision gate
/// judges it. An old copy at the exact name leaves for the new file, so a
/// twin beside it is not looked at. A path that cannot be read counts as
/// taken.
fn taken(root_id: &str, dest: &Path, leaving: &[&Path]) -> bool {
    if std::fs::symlink_metadata(dest).is_ok() {
        return !leaving.contains(&dest);
    }
    let (Some(parent), Some(wanted)) = (dest.parent(), dest.file_name().and_then(|n| n.to_str()))
    else {
        return true;
    };
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let wanted_key = super::publish::collision_key(root_id, wanted);
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some(text) = name.to_str() else {
            return false;
        };
        text != wanted
            && super::publish::collision_key(root_id, text) == wanted_key
            && !leaving.contains(&parent.join(text).as_path())
    })
}

/// The folder every one of `dests` (paths relative to a library folder)
/// sits in, or under: `None` when they share none but the library folder.
fn shared_folder<'a>(mut dests: impl Iterator<Item = &'a str>) -> Option<String> {
    let parent = |dest: &'a str| Path::new(dest).parent().map(Path::to_path_buf);
    let mut shared = parent(dests.next()?)?;
    for dest in dests {
        let folder = parent(dest)?;
        while !folder.starts_with(&shared) {
            shared = shared.parent()?.to_path_buf();
        }
    }
    let text = shared.to_string_lossy().into_owned();
    (!text.is_empty()).then_some(text)
}

/// The first of `dests`, relative to `root`, that the folder or a path
/// rule in it leaves out.
fn excluded_dest<'a>(root: &LibraryRoot, dests: &'a [String]) -> Option<&'a str> {
    dests
        .iter()
        .find(|dest| root.policy_for(&root.path.join(dest)) == EffectivePolicy::Excluded)
        .map(String::as_str)
}

/// Why an import does not go to `root`: the naming script puts `dest`
/// where the library leaves files out. It waits like a script fault, for
/// the script or the rules to change.
fn excluded_refusal(root: &LibraryRoot, dest: &str) -> ImportError {
    ImportError::NamingScript(format!(
        "{dest} is in an excluded folder of {}",
        root.path.display()
    ))
}

/// Why a file is held when a track it replaces cannot be taken away: one
/// short sentence per cause, for the person to read. A publish failure's
/// own text is logged, never shown.
fn blocked_reason(refusal: &Refusal) -> String {
    match refusal {
        Refusal::Busy => "Another change to the library was using your copy.".to_owned(),
        Refusal::LibraryOff => "The library is switched off.".to_owned(),
        Refusal::Changed => "Your copy changed while it was being checked.".to_owned(),
        Refusal::OutsideRoot => OUTSIDE_ROOT.to_owned(),
        Refusal::BinsUnknown(cause) => {
            crate::removal::bins_unknown(*cause, crate::removal::BinUse::Wait)
                .message
                .to_owned()
        }
        Refusal::NoBin(_) => "Your copy's library folder has no usable recycle bin.".to_owned(),
        Refusal::Publish { error, .. } => {
            tracing::warn!(%error, "the copy an imported file replaces could not be taken away");
            "Your copy could not be moved to the recycle bin.".to_owned()
        }
    }
}

/// A replaced copy outside every library folder, in the person's words.
const OUTSIDE_ROOT: &str = "Your copy is not in a library folder.";

/// Name of the file in a task's import folder that says where each staged
/// copy came from, so a commit resumed after a crash keeps provenance.
const PROVENANCE_FILE: &str = "provenance.json";

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Provenance {
    task_id: String,
    /// Staged file name to the downloaded file it copies.
    sources: BTreeMap<String, String>,
    /// `download` or `drop`; empty in records written before drop imports.
    #[serde(default)]
    ingest_source: String,
    /// The bundle that publishes the staged copies; empty in records
    /// written before joins, which then join nothing.
    #[serde(default)]
    bundle_id: String,
    /// The album the files were fetched for.
    #[serde(default)]
    join: Option<AlbumJoin>,
    /// Staged file name to the track id the plan pinned and the file's
    /// place on the join's release.
    #[serde(default)]
    files: BTreeMap<String, ProvenanceFile>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ProvenanceFile {
    track_id: String,
    #[serde(default)]
    track: Option<JoinedTrack>,
    /// See [`ImportSource::set_aside`].
    #[serde(default)]
    set_aside: bool,
}

/// Record the task, the bundle and each staged copy's source, track id
/// and place, synced, before publish.
fn write_provenance(
    dir: &Path,
    import: &DownloadImport,
    bundle_id: &str,
    items: &[PlanItem],
) -> std::io::Result<()> {
    use std::io::Write as _;
    let staged = |item: &PlanItem| {
        Path::new(&item.source_rel)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    let provenance = Provenance {
        task_id: import.task_id.clone(),
        ingest_source: import.origin.as_str().to_owned(),
        sources: items
            .iter()
            .filter_map(|item| {
                let source = item.adopt.as_ref()?.source_path.clone()?;
                Some((staged(item)?, source))
            })
            .collect(),
        bundle_id: bundle_id.to_owned(),
        join: items
            .iter()
            .find_map(|item| item.adopt.as_ref()?.join.clone()),
        files: items
            .iter()
            .filter_map(|item| {
                Some((
                    staged(item)?,
                    ProvenanceFile {
                        track_id: item.track_id.clone(),
                        track: item.adopt.as_ref()?.track.clone(),
                        set_aside: item.adopt.as_ref()?.set_aside,
                    },
                ))
            })
            .collect(),
    };
    let body = serde_json::to_vec(&provenance).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(dir)?;
    let mut file = std::fs::File::create(dir.join(PROVENANCE_FILE))?;
    file.write_all(&body)?;
    file.sync_all()
}

/// What a resumed commit learns from an import's provenance record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recovered {
    /// The download task, for a download import.
    pub task_id: Option<String>,
    pub source_path: Option<String>,
    /// `download` or `drop`.
    pub ingest_source: String,
    /// The album the file was fetched for, and its place on its release.
    pub join: Option<AlbumJoin>,
    pub track: Option<JoinedTrack>,
    /// See [`ImportSource::set_aside`].
    pub set_aside: bool,
}

impl Default for Recovered {
    fn default() -> Self {
        Self {
            task_id: None,
            source_path: None,
            ingest_source: ImportOrigin::Download.as_str().to_owned(),
            join: None,
            track: None,
            set_aside: false,
        }
    }
}

/// The provenance recorded for a staged import copy (download defaults
/// when the record is gone). The join and the file's place count only
/// when the record names the journal's bundle and the file's track id: a
/// record of another landing never steers this commit.
pub(crate) fn recovered_provenance(staged: &Path, bundle_id: &str, track_id: &str) -> Recovered {
    let Some(dir) = staged.parent() else {
        return Recovered::default();
    };
    let Some(provenance) = std::fs::read(dir.join(PROVENANCE_FILE))
        .ok()
        .and_then(|body| serde_json::from_slice::<Provenance>(&body).ok())
    else {
        return Recovered::default();
    };
    let name = staged
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let source_path = provenance.sources.get(&name).cloned();
    let origin = [ImportOrigin::Drop, ImportOrigin::Folder]
        .into_iter()
        .find(|origin| provenance.ingest_source == origin.as_str())
        .unwrap_or(ImportOrigin::Download);
    let file = provenance
        .files
        .get(&name)
        .filter(|file| provenance.bundle_id == bundle_id && file.track_id == track_id);
    Recovered {
        task_id: Some(provenance.task_id)
            .filter(|id| !id.is_empty() && origin == ImportOrigin::Download),
        source_path,
        ingest_source: origin.as_str().to_owned(),
        join: file.and(provenance.join.clone()),
        track: file.and_then(|file| file.track.clone()),
        set_aside: file.is_some_and(|file| file.set_aside),
    }
}
