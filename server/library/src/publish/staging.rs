//! Real tag staging: the publish→tags seam.
//!
//! The publisher copies each source into its journal temp, whose name
//! ends in the real audio extension, and the tags save wrapper writes the
//! managed updates in that temp: one temp per file. The hash the wrapper
//! reads back while it verifies the write is the one the journal keeps.
//! A refusal leaves the temp to its row's unwind.
//!
//! Two loudness rules:
//!
//! * Managed-field names outside the save wrapper's fields (Picard's
//!   tag set, see `tags::fields`) block at preview time
//!   ([`from_request`]), never mid-publish.
//! * Items with no managed updates stage byte-identical without
//!   touching the tag stack, so pure moves never trip tag refusals
//!   (read-only formats, mixed ID3) on files whose tags they keep.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use super::super::tags::save::{accepts, check_writable, inspect_file, writable};

use super::super::tags::{
    AudioFormat, Refusal, TagEdit, TagField, TagsError, TrackFile, format_for_path,
};
use super::PublishError;
use super::tags_seam::{
    FULL_FIELDS_VERSION, PictureRef, RICH_FIELDS_VERSION, TAG_DOCUMENT_VERSION, TagDocument,
    TagTarget, TagUpdate, TagUpdates, recorded_since,
};

/// Map managed updates onto save-wrapper edits. An empty value list
/// removes the field (undo uses that for fields an edit added). Values
/// are written as given: new values are checked at preview
/// ([`from_request`]), and values replayed from a file go back exactly
/// as they were. Pictures ride beside the edits (see `stage_tags`).
pub fn tag_edits(updates: &TagUpdates) -> Vec<TagEdit> {
    updates
        .iter()
        .filter_map(|update| match update {
            TagUpdate::Field { field, values } => Some(TagEdit::verbatim(field, values.to_vec())),
            TagUpdate::Spelling {
                field,
                spelling,
                values,
            } => Some(TagEdit::verbatim_spelling(field, spelling, values.to_vec())),
            TagUpdate::Native { key, values } => Some(TagEdit::native(key, values.to_vec())),
            TagUpdate::Pictures(_) => None,
        })
        .collect()
}

/// The updates a caller asks to write, checked: known field names, and
/// values each field can hold (dates parse, counts are numbers, one value
/// where the field holds one). A native item outside the fields may only
/// be removed, and pictures must read. Runs at preview, so Apply never
/// meets a bad value.
pub fn from_request(requested: &BTreeMap<String, Vec<String>>) -> Result<TagUpdates, PublishError> {
    let mut updates = TagUpdates::new();
    for (name, values) in requested {
        if updates.insert_requested_extra(name, values) {
            continue;
        }
        let field = TagField::from_name(name).ok_or_else(|| {
            PublishError::Capability(
                format!("field {name} is outside the staged writer's surface").into(),
            )
        })?;
        if !accepts(&TagEdit::new(field, values.clone())) {
            return Err(PublishError::Capability(
                format!("field {name} cannot hold {values:?}").into(),
            ));
        }
        updates.insert(TagTarget::Field(field), values.clone());
    }
    Ok(updates)
}

/// The extension of a tag write's temp, which names its container to the
/// save wrapper. A container the wrapper only reads is refused here,
/// before anything is journaled.
pub fn writable_extension(format: AudioFormat) -> Result<&'static str, PublishError> {
    check_writable(format)
        .map_err(|refusal| PublishError::Capability(refusal.to_string().into()))?;
    Ok(format.as_str())
}

/// Write one plan item's tags into its journal temp, which already holds
/// the source's bytes and whose extension names the container. Returns
/// the SHA-256 the save wrapper read back while it verified the write.
/// A refusal leaves the temp for its row's unwind to remove.
pub fn stage_tags(
    temp: &Path,
    managed_updates: &TagUpdates,
    pictures: Option<&[super::super::tags::save::PictureSpec]>,
) -> Result<String, PublishError> {
    stage_tags_with_bytes(temp, managed_updates, pictures, None).map(|saved| saved.sha256)
}

/// [`stage_tags`], passing pre-read source bytes when available and returning
/// the full [`super::super::tags::save::SavedInPlace`] (including parsed
/// post-edit scan metadata and whether audio bytes were verified unchanged).
pub fn stage_tags_with_bytes(
    temp: &Path,
    managed_updates: &TagUpdates,
    pictures: Option<&[super::super::tags::save::PictureSpec]>,
    original_bytes: Option<Vec<u8>>,
) -> Result<super::super::tags::save::SavedInPlace, PublishError> {
    let edits = tag_edits(managed_updates);
    super::super::tags::save::save_in_place_with_bytes(temp, &edits, pictures, original_bytes)
        .map_err(map_tags_error)
}

/// Write `bytes` over journal temp `temp` and fsync it.
fn overwrite_temp(temp: &Path, bytes: &[u8]) -> Result<(), PublishError> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(temp)?;
    file.write_all(bytes)?;
    super::journal::fsync_file(&file)?;
    Ok(())
}

/// Parse scan metadata and wrap a staged byte buffer as `SavedInPlace`.
fn saved_from_bytes(
    temp: &Path,
    format: AudioFormat,
    bytes: &[u8],
    edits_applied: usize,
) -> Result<super::super::tags::save::SavedInPlace, PublishError> {
    let sha256 = super::snapshots::sha256_hex(bytes);
    let (tag, header) = match crate::tags::read::read_tagged_from_bytes(bytes, temp) {
        Ok(tagged) => crate::tags::read::scan_metadata_from_bytes(bytes, format, &tagged),
        Err(error) => {
            return Err(PublishError::TagRefused(
                format!("staged file unreadable: {error}").into(),
            ));
        }
    };
    Ok(super::super::tags::save::SavedInPlace {
        report: super::super::tags::save::SaveReport {
            format,
            id3_version: None,
            edits_applied,
        },
        sha256,
        size: bytes.len() as u64,
        tag,
        header,
        audio_verified_unchanged: true,
    })
}

/// Reconstruct the exact original bytes in journal temp `temp` from a captured
/// header-only raw Undo blob, verifying BOTH the core audio digest AND that the
/// reconstructed bytes match `expected_source_sha256` before replacing `temp`.
pub fn stage_raw_header_restore(
    temp: &Path,
    format: AudioFormat,
    raw_blob: &[u8],
    restore: &super::planner::RawHeaderRestore,
) -> Result<super::super::tags::save::SavedInPlace, PublishError> {
    let current_bytes = std::fs::read(temp)?;
    let mut reconstructed = Vec::with_capacity(current_bytes.len());
    super::super::tags::save::raw_header::reconstruct_raw_header(
        format,
        raw_blob,
        &current_bytes,
        &restore.snapshot.original_audio_digest,
        &mut reconstructed,
    )
    .map_err(|refusal| {
        map_tags_error(TagsError::SaveRefused {
            path: temp.display().to_string(),
            refusal,
        })
    })?;
    if super::snapshots::sha256_hex(&reconstructed) != restore.expected_source_sha256 {
        return Err(PublishError::VerifyMismatch(
            "raw header restore did not reproduce expected original file hash".into(),
        ));
    }
    overwrite_temp(temp, &reconstructed)?;
    saved_from_bytes(temp, format, &reconstructed, 1)
}

/// Capture a header-only raw Undo blob, heal structural container defects in
/// memory, optionally apply tag/picture updates on top, and verify BOTH
/// `core_audio_digest(before) == core_audio_digest(after)` AND bit-for-bit
/// reconstruction (`sha256 == source_sha256`) before returning.
pub fn stage_normalized_tags(
    temp: &Path,
    format: AudioFormat,
    managed_updates: &TagUpdates,
    pictures: Option<&[super::super::tags::save::PictureSpec]>,
    original_bytes: Option<Vec<u8>>,
    source_sha256: &str,
    planned_before: Option<(&Path, &str, &TagDocument)>,
) -> Result<
    (
        super::super::tags::save::SavedInPlace,
        super::super::tags::save::RawHeaderSnapshot,
        Vec<u8>,
    ),
    PublishError,
> {
    use super::super::tags::save::raw_header;
    let map_refusal = |refusal: Refusal| {
        map_tags_error(TagsError::SaveRefused {
            path: temp.display().to_string(),
            refusal,
        })
    };
    let original_bytes = match original_bytes {
        Some(bytes) => bytes,
        None => std::fs::read(temp)?,
    };
    let original_len = original_bytes.len();
    let (raw_snapshot, raw_blob) =
        raw_header::capture_raw_header(format, &original_bytes).map_err(map_refusal)?;
    let healed_bytes =
        raw_header::heal_container_bytes(format, &original_bytes).map_err(map_refusal)?;
    drop(original_bytes);
    overwrite_temp(temp, &healed_bytes)?;
    if let Some((root, track_id, expected)) = planned_before {
        let actual = document_for_write(TrackFile::new(root, temp), managed_updates, false)?;
        if actual != *expected {
            return Err(PublishError::Validation(
                format!("repaired tags for track {track_id} differed from planning").into(),
            ));
        }
    }
    let (saved, final_bytes) = if !managed_updates.is_empty()
        || pictures.is_some()
        || raw_header::needs_structural_healing(format, &healed_bytes)
    {
        let edits = tag_edits(managed_updates);
        let saved = super::super::tags::save::save_in_place_with_bytes(
            temp,
            &edits,
            pictures,
            Some(healed_bytes),
        )
        .map_err(map_tags_error)?;
        let final_bytes = std::fs::read(temp)?;
        (saved, final_bytes)
    } else {
        let saved = saved_from_bytes(temp, format, &healed_bytes, 1)?;
        (saved, healed_bytes)
    };
    let final_digest = raw_header::core_audio_digest(format, &final_bytes).map_err(map_refusal)?;
    if final_digest != raw_snapshot.original_audio_digest {
        return Err(PublishError::VerifyMismatch(
            "normalized file audio digest diverged from original".into(),
        ));
    }
    let mut round_trip = Vec::with_capacity(original_len);
    raw_header::reconstruct_raw_header(
        format,
        &raw_blob,
        &final_bytes,
        &raw_snapshot.original_audio_digest,
        &mut round_trip,
    )
    .map_err(map_refusal)?;
    drop(final_bytes);
    if super::snapshots::sha256_hex(&round_trip) != source_sha256 {
        return Err(PublishError::VerifyMismatch(
            "raw header undo round-trip did not reproduce original file bytes".into(),
        ));
    }
    Ok((saved, raw_snapshot, raw_blob))
}

/// Content-addressed pool sharing identical embedded picture bytes across
/// tracks in a single album or bundle by SHA-256.
#[derive(Debug, Default)]
pub struct PicturePool {
    by_sha256: HashMap<String, Arc<[u8]>>,
}

impl PicturePool {
    /// Create an empty pool.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the pooled bytes for `sha256`, storing `data` on first sight.
    pub fn intern(&mut self, sha256: &str, data: Vec<u8>) -> Arc<[u8]> {
        if let Some(existing) = self.by_sha256.get(sha256) {
            return Arc::clone(existing);
        }
        let shared: Arc<[u8]> = Arc::from(data);
        self.by_sha256
            .insert(sha256.to_owned(), Arc::clone(&shared));
        shared
    }

    /// Look up already-interned picture bytes by SHA-256.
    #[must_use]
    pub fn get(&self, sha256: &str) -> Option<Arc<[u8]>> {
        self.by_sha256.get(sha256).map(Arc::clone)
    }

    /// Number of distinct picture blobs currently held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_sha256.len()
    }

    /// Drop pooled entries referenced only by the pool itself.
    pub fn prune_unshared(&mut self) {
        self.by_sha256
            .retain(|_, bytes| Arc::strong_count(bytes) > 1);
    }

    /// Whether the pool holds no picture blobs.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_sha256.is_empty()
    }
}

/// Read the current semantic tag document for one audio file: every
/// field the staged writer can write back. Undo and baseline restore
/// replay `managed` through staging, so anything stored here must
/// round-trip; unknown frames and custom tags stay preserved by the
/// save wrapper's byte-level handling, not by this document.
pub fn document_from_file(file: TrackFile<'_>) -> Result<TagDocument, PublishError> {
    document_from_file_with(file, false, None)
}

fn document_from_file_with(
    file: TrackFile<'_>,
    check_healing: bool,
    pool: Option<&mut PicturePool>,
) -> Result<TagDocument, PublishError> {
    let name = message_name_path(file.path());
    let fields = inspect_file(file, check_healing)
        .and_then(|mut inspected| inspected.take_field_document())
        .map_err(|error| match error {
            TagsError::UnrecognizedExtension { extension } => {
                PublishError::Capability(format!("format {extension} has no staged writer").into())
            }
            other => PublishError::Validation(sanitize_tags_message(&name, other).into()),
        })?;
    Ok(document_from_fields_inner(fields, pool))
}

/// The semantic document of a file's fields, however they were read
/// (from the file itself, or from tags captured before an earlier
/// version of DroppedNeedle changed it).
pub fn document_from_fields(fields: super::super::tags::FieldDocument) -> TagDocument {
    document_from_fields_inner(fields, None)
}

/// [`document_from_fields`], interning identical picture bytes through `pool`.
pub fn document_from_fields_with_pool(
    fields: super::super::tags::FieldDocument,
    pool: &mut PicturePool,
) -> TagDocument {
    document_from_fields_inner(fields, Some(pool))
}

fn document_from_fields_inner(
    fields: super::super::tags::FieldDocument,
    mut pool: Option<&mut PicturePool>,
) -> TagDocument {
    let mut managed = TagUpdates::new();
    for (field, values) in fields.values {
        managed.insert(TagTarget::Field(field), values);
    }
    // Each spelling's own values sort after the field's own entry, so on
    // replay they override what the field entry wrote to every spelling.
    for ((field, spelling), values) in fields.spellings {
        managed.insert(TagTarget::Spelling(field, spelling), values);
    }
    let mut picture_bytes: BTreeMap<String, Arc<[u8]>> = BTreeMap::new();
    let pictures = fields
        .pictures
        .into_iter()
        .map(|picture| {
            let sha256 = super::snapshots::sha256_hex(&picture.data);
            let bytes = match pool.as_deref_mut() {
                Some(pool) => pool.intern(&sha256, picture.data),
                None => match picture_bytes.get(&sha256) {
                    Some(existing) => Arc::clone(existing),
                    None => Arc::from(picture.data),
                },
            };
            picture_bytes.entry(sha256.clone()).or_insert(bytes);
            PictureRef::new(
                picture.kind,
                picture.mime,
                &picture.description,
                sha256,
                picture.info,
            )
        })
        .collect();
    TagDocument {
        pictures: Some(pictures),
        picture_bytes,
        managed,
        custom: fields.native,
        unknown_frames: BTreeMap::new(),
        opaque: fields
            .opaque
            .into_iter()
            .map(|field| field.name().to_owned())
            .collect(),
        version: TAG_DOCUMENT_VERSION,
    }
}

/// The before-state document for a write of `managed_updates`: the
/// file's fields, plus an empty entry for each field the write adds, so
/// undo removes what the write put there. A write that would overwrite
/// a field the file holds in a shape undo cannot put back is refused
/// here, before anything is staged.
pub fn document_for_write(
    file: TrackFile<'_>,
    updates: &TagUpdates,
    heal: bool,
) -> Result<TagDocument, PublishError> {
    let document = document_from_file_with(file, heal, None)?;
    prepare_document_for_write(document, file.path(), updates)
}

/// [`document_for_write`], interning identical picture bytes through `pool`.
pub fn document_for_write_with_pool(
    file: TrackFile<'_>,
    updates: &TagUpdates,
    heal: bool,
    pool: &mut PicturePool,
) -> Result<TagDocument, PublishError> {
    let document = document_from_file_with(file, heal, Some(pool))?;
    prepare_document_for_write(document, file.path(), updates)
}

/// Apply [`document_for_write`]'s before-state preparation to an already-read
/// [`TagDocument`], checking opaque-field conflicts, inserting missing update
/// targets, and recording held pictures when `updates` replaces them.
pub(crate) fn prepare_document_for_write(
    mut document: TagDocument,
    path: &Path,
    updates: &TagUpdates,
) -> Result<TagDocument, PublishError> {
    let opaque = updates.targets().find_map(|target| match target {
        TagTarget::Field(field) if document.opaque.iter().any(|name| name == field.name()) => {
            Some(field.name())
        }
        _ => None,
    });
    if let Some(name) = opaque {
        return Err(PublishError::Capability(
            format!(
                "field {name} of '{}' holds a value undo could not restore",
                message_name_path(path)
            )
            .into(),
        ));
    }
    for target in updates.targets() {
        // A scrubbed native item's before-state is its values now.
        let before = match target {
            TagTarget::Native(key) => document.custom.get(key).cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        document.managed.insert_missing(target.clone(), before);
    }
    // Replaced pictures are the ones the file holds now, so undo writes
    // them back. One the before-state cannot record blocks the write.
    if updates.pictures().is_some() {
        let held = document.pictures.clone().unwrap_or_default();
        if !held.iter().all(PictureRef::recordable) {
            return Err(PublishError::Capability(
                format!(
                    "a picture in '{}' has a MIME type undo could not restore",
                    message_name_path(path)
                )
                .into(),
            ));
        }
        if document.managed.pictures().is_none() {
            document.managed.set_pictures(held);
        }
    }
    Ok(document)
}

/// What a baseline restore writes: the baseline's fields, plus a removal
/// for every other writable field, so fields added by any later write go
/// away. No removal touches a field the baseline held in an unwritable
/// shape, or one the file holds in such a shape now (that would block
/// the restore). Read-only containers get no tag writes at all, and a
/// baseline from before documents recorded every field gets no removals:
/// it cannot say what was absent. Fields newer than the baseline's shape
/// (ISRC in a version 2 baseline) get no removal either.
pub fn restore_updates(
    baseline: &TagDocument,
    current: &TagDocument,
    rel_path: &str,
) -> TagUpdates {
    let writable_format = format_for_path(Path::new(rel_path)).is_ok_and(writable);
    if !writable_format || baseline.version < FULL_FIELDS_VERSION {
        return baseline.managed.clone();
    }
    let mut updates = baseline.managed.clone();
    // The baseline's pictures go back when the file's differ (a later
    // run embedded art), when the baseline's shape recorded them.
    // A baseline stored before records refused tabs may hold one in a
    // description; it reads back as the file now reads it, with a space.
    if let (Some(original), Some(now)) = (&baseline.pictures, &current.pictures)
        && baseline.version >= RICH_FIELDS_VERSION
    {
        let original: Vec<PictureRef> = original.iter().map(PictureRef::normalised).collect();
        if original.len() != now.len()
            || original
                .iter()
                .zip(now)
                .any(|(original, now)| !original.same_picture(now))
        {
            updates.set_pictures(original);
        }
    }
    // Native items the baseline held and the file no longer holds as it
    // did (a later scrub) go back. Items added since are left alone.
    for (key, values) in &baseline.custom {
        if current.custom.get(key) != Some(values) {
            updates.insert(TagTarget::Native(key.clone()), values.clone());
        }
    }
    for field in TagField::ALL {
        if baseline.version < recorded_since(field) {
            continue;
        }
        let name = field.name();
        let opaque = |document: &TagDocument| document.opaque.iter().any(|kept| kept == name);
        if !opaque(baseline) && !opaque(current) {
            updates.insert_missing(TagTarget::Field(field), Vec::new());
        }
    }
    updates
}

/// Map a tag-save [`Refusal`] onto the corresponding [`PublishError`] gate.
pub fn map_refusal(refusal: Refusal) -> PublishError {
    match refusal {
        Refusal::ReadOnlyFormat { .. } => PublishError::Capability(refusal.to_string().into()),
        Refusal::VerifyMismatch { .. } => PublishError::VerifyMismatch(refusal.to_string().into()),
        Refusal::NoByteInventory { .. }
        | Refusal::UnencodableItem { .. }
        | Refusal::SaveFailed { .. } => PublishError::TagRefused(refusal.to_string().into()),
    }
}

/// Map a tag failure onto the publisher gates. Deterministic
/// refusals (read-only format, unencodable item, mixed tag) are
/// capability blocks: retrying cannot help. Verify and save faults
/// are validation: the bytes moved under the preview.
fn map_tags_error(error: TagsError) -> PublishError {
    match error {
        TagsError::UnrecognizedExtension { extension } => {
            PublishError::Capability(format!("format {extension} has no staged writer").into())
        }
        TagsError::Io { path, source } => {
            PublishError::Io(format!("io error on '{}': {source}", message_name(&path)).into())
        }
        TagsError::TagRead { path, reason }
        | TagsError::Probe { path, reason }
        | TagsError::Decode { path, reason }
        | TagsError::Fingerprint { path, reason } => PublishError::Validation(
            format!("unreadable audio '{}': {reason}", message_name(&path)).into(),
        ),
        TagsError::SaveRefused { refusal, .. } => map_refusal(refusal),
    }
}

/// File name for a 4xx message. Staging works on hidden temp paths
/// under the sandbox; the absolute server path never leaves the
/// server, so failures name the file only.
fn message_name(path: &str) -> String {
    message_name_path(Path::new(path))
}

fn message_name_path(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_owned()
}

/// Re-render a tag failure naming the file only. `TagsError`
/// displays carry the absolute work path, which must not reach a
/// 4xx body.
fn sanitize_tags_message(name: &str, error: TagsError) -> String {
    match error {
        TagsError::UnrecognizedExtension { extension } => {
            format!("unrecognized audio extension '.{extension}'")
        }
        TagsError::Io { source, .. } => {
            format!("io error on '{name}': {source}")
        }
        TagsError::TagRead { reason, .. } => {
            format!("tag read failed for '{name}': {reason}")
        }
        TagsError::Probe { reason, .. } => {
            format!("probe failed for '{name}': {reason}")
        }
        TagsError::Decode { reason, .. } => {
            format!("decode failed for '{name}': {reason}")
        }
        TagsError::Fingerprint { reason, .. } => {
            format!("fingerprint failed for '{name}': {reason}")
        }
        TagsError::SaveRefused { refusal, .. } => {
            format!("save refused for '{name}': {refusal}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::save::PictureSpec;

    #[test]
    fn picture_pool_deduplicates_identical_cover_bytes_across_documents() {
        let cover_a = vec![0x42_u8; 4096];
        let cover_b = vec![0x99_u8; 2048];
        let sha_a = super::super::snapshots::sha256_hex(&cover_a);
        let sha_b = super::super::snapshots::sha256_hex(&cover_b);

        let doc_with = |data: Vec<u8>| crate::tags::FieldDocument {
            pictures: vec![PictureSpec {
                kind: 3,
                mime: "image/jpeg".to_owned(),
                description: String::new(),
                info: None,
                data,
            }],
            ..Default::default()
        };

        let mut pool = PicturePool::new();
        let first = document_from_fields_with_pool(doc_with(cover_a.clone()), &mut pool);
        let second = document_from_fields_with_pool(doc_with(cover_a), &mut pool);
        let third = document_from_fields_with_pool(doc_with(cover_b), &mut pool);

        assert_eq!(pool.len(), 2);
        let a1 = first.picture_bytes.get(&sha_a).expect("first cover");
        let a2 = second.picture_bytes.get(&sha_a).expect("second cover");
        let b3 = third.picture_bytes.get(&sha_b).expect("third cover");
        assert!(
            Arc::ptr_eq(a1, a2),
            "identical cover bytes across documents must share one Arc<[u8]>"
        );
        assert!(!Arc::ptr_eq(a1, b3));
    }
}
