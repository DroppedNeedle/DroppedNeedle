//! The save wrapper: every tag mutation passes through here.
//!
//! Rule zero: never round-trip music through the
//! generic `Tag` API. The generic round-trip is lossy in ways that matter
//! here: known `TXXX` descriptions are rewritten to map-canonical spelling
//! (`Artists` becomes `ARTISTS`), `Work` becomes an invalid `WORK` frame
//! that aborts the whole save (lofty-rs#732), several text frames keep
//! only their first value, and unknown Vorbis fields vanish entirely. So
//! this wrapper parses the tag bytes itself, rebuilds the losable frames
//! and fields from that truth on top of lofty's native tag, saves to a
//! temp copy with the ID3 version pinned, and verifies the re-read bytes
//! against the snapshot. Anything it cannot preserve it refuses loudly,
//! leaving the original untouched.
//!
//! Each tag format (ID3, Vorbis comments, MP4) implements [`TagFormat`]
//! with its own edit type: the container is matched to its format once,
//! and an edit resolved for one format cannot reach another's writer.
//!
//! The writable fields are Picard's tag set ([`TagField`]): titles and
//! credits, track and disc numbers with totals, dates, release facts,
//! work and movement, comment, copyright, encoder, and the MusicBrainz
//! and AcoustID ids, each under Picard's native name for the format.
//! An edit with no values removes the field. Fields sharing an ID3 frame
//! own only their part of it: arranger and producer their `TIPL` (v2.3
//! `IPLS`) pairs, the comment the `COMM` frame with no description; the
//! other pairs and comments stay as they were, in their places.
//!
//! Preserved across one unrelated title edit: unknown ID3 frames,
//! multi-valued tags, `TXXX` description case, unknown Vorbis fields,
//! `TOTALTRACKS`/`TOTALDISCS` spelling, the vendor string, MP4 freeforms,
//! the order of MP4 items and of their values, each MP4 item's data
//! type, pictures, `CUSTOM_KEEP` everywhere,
//! and byte-identical audio. An empty Vorbis value reads as absent and
//! is dropped. Refused: values a field cannot hold (see [`Refusal`]), a
//! performer or arranger in MP4 (which has no home for either), a NUL
//! in a credit or comment, unparseable tag bytes, audio whose bounds
//! cannot be worked out, and any post-save delta outside the edit, the
//! audio included (see [`audio`]).
//!
//! An MP3 keeps its ID3 version, except an ID3v2.3 tag that already holds
//! ID3v2.4 frames or multi-valued text frames, or receives a write setting
//! multiple values on a text or `TXXX` frame other than `TSRC`: such a tag is
//! saved whole as ID3v2.4 so every value stays separate (see [`id3_upgrade`]).
//! An unsynchronised ID3 tag is read with its unsynchronisation undone and
//! saved without it; frame bytes are compared in their restored form.
//!
//! `WAV` and `AAC` are read-only (the ID3-chunk fork and the never-persist
//! APE tag, per the measured format matrix), and WMA is unrecognized like everywhere.
//!
//! Non-UTF-8 Vorbis & tag healing: edits replacing non-UTF-8 Vorbis values
//! succeed cleanly (capturing header-only raw bytes in `UndoDir` for existing
//! library tracks). Untouched non-UTF-8 Vorbis values or vendors refuse unless
//! opt-in `normalize_tags` heals them via pure byte-level FLAC/Ogg rewrite
//! (Windows-1252) after `AudioDigest` verification, storing header-only raw
//! bytes in `UndoDir`.

mod audio;
mod document;
mod edit;
mod id3;
mod id3_bytes;
mod id3_edit;
mod id3_upgrade;
mod inspect;
mod kept;
mod mp4;
mod mp4_edit;
pub mod raw_header;
mod v2_captured;
mod vorbis;

pub use document::{FieldDocument, read_document, read_document_bytes, read_fields};
pub use edit::accepts;
pub use id3_bytes::{Id3ByteReport, inspect_id3_bytes, mixed_v23_detail};
pub use id3_upgrade::id3_lands_as_v23;
pub use inspect::{InspectedFile, inspect_file};
pub use kept::{LeftAlone, PicturesPlan, TagsKept, tags_kept};
pub use raw_header::{RawHeaderKind, RawHeaderSnapshot};
pub use v2_captured::{CapturedAtom, CapturedTags, CapturedValue, document_from_captured};

pub(crate) use id3::mixed_v23_date;
pub(crate) use id3_edit::{as_v23_holds, joined_on_v23};
pub(crate) use inspect::inspect_opened;
pub(crate) use vorbis::file_has_non_utf8_vorbis;

use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lofty::file::TaggedFile;
use thiserror::Error;

use super::fields::TagField;
use super::{AudioFormat, TagsError, format_for_path};
use audio::{AudioDigest, audio_digest};
use document::read_pictures;
use edit::{check_edit, resolve_edits};
use id3::Id3;
use mp4::Mp4;
use vorbis::Vorbis;

/// One requested mutation: a field with its replacement values. No
/// values removes the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagEdit {
    pub field: TagField,
    pub values: Vec<String>,
    /// Values read back from a file (undo, baseline restore): written as
    /// they were, without the checks a new value gets. The post-save
    /// verify still refuses anything that does not land exactly.
    pub verbatim: bool,
    /// One Vorbis spelling to write (a file holding `TOTALTRACKS` and
    /// `TRACKTOTAL` with different values gets each back); `None` writes
    /// every spelling the file uses.
    pub spelling: Option<&'static str>,
    /// A native item outside the writable fields (`vorbis:COMPOSER`,
    /// `id3:TCOM`, `id3:TXXX:<description>`, `mp4:<atom>`,
    /// `mp4:----:<name>`), as [`FieldDocument::native`] lists them. Its
    /// values go back verbatim; none removes it. `field` is unused then.
    pub native: Option<String>,
}

impl TagEdit {
    #[must_use]
    pub fn new(field: TagField, values: Vec<String>) -> Self {
        Self {
            field,
            values,
            verbatim: false,
            spelling: None,
            native: None,
        }
    }

    /// A native item outside the writable fields, written back verbatim
    /// (or removed, with no values).
    #[must_use]
    pub fn native(key: impl Into<String>, values: Vec<String>) -> Self {
        Self {
            field: TagField::Title,
            values,
            verbatim: true,
            spelling: None,
            native: Some(key.into()),
        }
    }

    /// Values a file held, to be written back unchanged.
    #[must_use]
    pub fn verbatim(field: TagField, values: Vec<String>) -> Self {
        Self {
            field,
            values,
            verbatim: true,
            spelling: None,
            native: None,
        }
    }

    /// One Vorbis spelling's values, written back unchanged. Other
    /// formats have one home per field and ignore this edit.
    #[must_use]
    pub fn verbatim_spelling(field: TagField, spelling: &'static str, values: Vec<String>) -> Self {
        Self {
            field,
            values,
            verbatim: true,
            spelling: Some(spelling),
            native: None,
        }
    }

    #[must_use]
    pub fn set_title(title: impl Into<String>) -> Self {
        Self::new(TagField::Title, vec![title.into()])
    }
}

/// Why a save was refused. Every variant leaves the original untouched.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Refusal {
    #[error("refusing to write {format}: {reason}")]
    ReadOnlyFormat { format: String, reason: String },
    #[error("unencodable {field:?}: {reason}")]
    UnencodableItem { field: TagField, reason: String },
    #[error("post-save verify found an out-of-edit delta: {detail}")]
    VerifyMismatch { detail: String },
    #[error("no byte inventory possible: {detail}")]
    NoByteInventory { detail: String },
    #[error("native save failed (original untouched): {reason}")]
    SaveFailed { reason: String },
}

/// What a successful save did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveReport {
    pub format: AudioFormat,
    /// ID3 version the tag was pinned to, when applicable (`"2.3"`, `"2.4"`).
    pub id3_version: Option<String>,
    pub edits_applied: usize,
}

fn refused(path: &Path, refusal: Refusal) -> TagsError {
    TagsError::SaveRefused {
        path: path.display().to_string(),
        refusal,
    }
}

/// lofty's save errors hide the cause behind `..` Debug; unfold it.
fn error_chain(error: &impl std::error::Error) -> String {
    let mut parts = vec![error.to_string()];
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        parts.push(cause.to_string());
        source = std::error::Error::source(cause);
    }
    parts.join(": caused by: ")
}

type SaveFn = fn(
    &Path,
    AudioFormat,
    &[TagEdit],
    Option<&[PictureSpec]>,
    Option<Vec<u8>>,
) -> Result<SavedInPlace, TagsError>;

/// The save for this container's tag format, or why it is read-only.
fn writer(format: AudioFormat) -> Result<SaveFn, Refusal> {
    let reason = match format {
        AudioFormat::Mp3 => return Ok(save_as::<Id3>),
        AudioFormat::Flac | AudioFormat::Ogg | AudioFormat::Opus => return Ok(save_as::<Vorbis>),
        AudioFormat::M4a => return Ok(save_as::<Mp4>),
        AudioFormat::Aac => "APE tags on ADTS never persist; read-only",
        AudioFormat::Wav => {
            "WAV writes fork a second ID3 chunk and RIFF INFO is unwritten; read-only"
        }
    };
    Err(Refusal::ReadOnlyFormat {
        format: format.as_str().to_owned(),
        reason: reason.to_owned(),
    })
}

/// True when the save wrapper can write this container at all.
#[must_use]
pub fn writable(format: AudioFormat) -> bool {
    writer(format).is_ok()
}

/// Why the save wrapper cannot write this container, if it cannot.
pub fn check_writable(format: AudioFormat) -> Result<(), Refusal> {
    writer(format).map(|_| ())
}

/// Read-only preflight proving `at` can be saved with `edits` and `pictures`
/// without risking data loss or corruption. Performs zero disk writes: checks
/// container writability, parses the tag header, verifies container bounds,
/// validates edits, and runs format edit checks (such as conflicting duplicate
/// ID3 frames and picture preservation) without hashing audio payloads.
pub fn check_file_writable(
    at: crate::tags::TrackFile<'_>,
    edits: &[TagEdit],
    pictures: Option<&[PictureSpec]>,
) -> Result<(), TagsError> {
    let path = at.path();
    let format = format_for_path(path)?;
    check_writable(format).map_err(|refusal| refused(path, refusal))?;
    if edits.is_empty() && pictures.is_none() {
        return Ok(());
    }
    inspect::inspect_file(at, false)?.check_writable(edits, pictures)
}

/// Apply `edits` to `path` through the full wrapper pipeline, on a copy
/// beside it that replaces it only once verified.
pub fn save_tags(path: &Path, edits: &[TagEdit]) -> Result<SaveReport, TagsError> {
    save_tags_with_pictures(path, edits, None)
}

/// One embedded picture, as written and as read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PictureSpec {
    /// ID3 / FLAC picture type (3 is the front cover). MP4 stores none:
    /// its first `covr` reads as the front cover, the rest as 0.
    pub kind: u8,
    pub mime: String,
    pub description: String,
    pub data: Vec<u8>,
    /// FLAC and Ogg picture-block facts (width, height, colour depth,
    /// colours used) as the file held them, so a restore writes them back
    /// unchanged. `None` lets the writer work them out from the image.
    pub info: Option<[u32; 4]>,
}

/// [`save_tags`], also replacing the file's embedded pictures with
/// `pictures` (in order) when given; `Some(&[])` removes them all. The
/// verify then expects exactly those picture bytes.
pub fn save_tags_with_pictures(
    path: &Path,
    edits: &[TagEdit],
    pictures: Option<&[PictureSpec]>,
) -> Result<SaveReport, TagsError> {
    let format = format_for_path(path)?;
    let save = writer(format).map_err(|refusal| refused(path, refusal))?;
    if edits.is_empty() && pictures.is_none() {
        return Ok(SaveReport {
            format,
            id3_version: None,
            edits_applied: 0,
        });
    }
    let temp = sibling_copy(path)?;
    let saved = save(&temp, format, edits, pictures, None).and_then(|saved| {
        fs::rename(&temp, path).map_err(|source| TagsError::Io {
            path: path.display().to_string(),
            source,
        })?;
        if let Some(dir) = path.parent()
            && let Ok(handle) = File::open(dir)
        {
            let _ = handle.sync_all();
        }
        Ok(saved.report)
    });
    if saved.is_err() {
        let _ = fs::remove_file(&temp);
    }
    saved
}

/// What a save in place left in the file: the report, the SHA-256 and size
/// of the bytes saved, the post-edit scan metadata parsed from the same
/// verify buffer, and whether the audio payload was verified byte-identical.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedInPlace {
    pub report: SaveReport,
    pub sha256: String,
    pub size: u64,
    pub tag: super::AudioTag,
    pub header: super::HeaderInfo,
    pub audio_verified_unchanged: bool,
}

/// Apply `edits` (and `pictures`, as [`save_tags_with_pictures`] takes
/// them) to `path` itself, through the full wrapper pipeline: for a file
/// that is already a private copy, such as the publisher's journal temp.
/// Reuses `original_bytes` when the caller already read the file during
/// staging so the pre-edit parse avoids an extra disk read. A refusal may
/// leave `path` part written. Its extension names the container.
pub fn save_in_place_with_bytes(
    path: &Path,
    edits: &[TagEdit],
    pictures: Option<&[PictureSpec]>,
    original_bytes: Option<Vec<u8>>,
) -> Result<SavedInPlace, TagsError> {
    let format = format_for_path(path)?;
    let save = writer(format).map_err(|refusal| refused(path, refusal))?;
    save(path, format, edits, pictures, original_bytes)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A hidden copy of `original` in its own folder, with its extension, for
/// [`save_tags_with_pictures`] to save in and rename over it.
fn sibling_copy(original: &Path) -> Result<PathBuf, TagsError> {
    let dir = original.parent().filter(|dir| !dir.as_os_str().is_empty());
    let dir = dir.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let extension = original
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("tmp");
    let io = |path: &Path, source| TagsError::Io {
        path: path.display().to_string(),
        source,
    };
    for _ in 0..100 {
        let count = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(
            ".dn-tagtmp-{}-{count}.{extension}",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(_) => {
                return match fs::copy(original, &temp) {
                    Ok(_) => Ok(temp),
                    Err(source) => {
                        let _ = fs::remove_file(&temp);
                        Err(io(&temp, source))
                    }
                };
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(source) => return Err(io(&temp, source)),
        }
    }
    Err(io(
        original,
        std::io::Error::new(ErrorKind::AlreadyExists, "could not pick a temp name"),
    ))
}

/// The whole file, with the SHA-256 of what was read.
fn read_hashed(path: &Path) -> Result<(Vec<u8>, String), TagsError> {
    use sha2::{Digest as _, Sha256};
    let bytes = fs::read(path).map_err(|source| TagsError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let sha256 = hex::encode(Sha256::digest(&bytes));
    Ok((bytes, sha256))
}

// ---------------------------------------------------------------------------
// One tag format, and the save every format goes through.
// ---------------------------------------------------------------------------

/// One tag format the writer handles: its own byte parser (the check on
/// lofty), its own edit type, and each step of a save.
trait TagFormat {
    /// The tag as the file's bytes hold it.
    type Truth;
    /// One edit at its native home in this format's tag.
    type Edit;

    /// Pictures compare by their bytes alone: the format keeps no
    /// picture type, MIME type or description.
    const PICTURE_BYTES_ONLY: bool = false;

    /// The file's tag, or `None` when it has none.
    fn parse(format: AudioFormat, bytes: &[u8]) -> Result<Option<Self::Truth>, Refusal>;

    /// The writable fields and native items the tag holds.
    fn list(truth: Self::Truth, document: &mut FieldDocument) -> Result<(), Refusal>;

    /// The tag a save starts from, or why this file cannot be edited.
    fn prepare(truth: Self::Truth) -> Result<Self::Truth, Refusal> {
        Ok(truth)
    }

    /// Edit-aware variant of [`Self::prepare`]; defaults to [`Self::prepare`].
    fn prepare_for_edits(truth: Self::Truth, _edits: &[TagEdit]) -> Result<Self::Truth, Refusal> {
        Self::prepare(truth)
    }

    /// Whether a save that does `pictures` can keep this tag whole, in
    /// words, and the items it leaves as they are.
    fn kept(truth: Self::Truth, pictures: PicturesPlan) -> Result<TagsKept, Refusal>;

    /// Why writing pictures to a file holding `held` would lose one.
    fn pictures_refusal(_held: &[PictureSpec]) -> Option<String> {
        None
    }

    /// Field edits at their homes in this tag.
    fn resolve_fields(
        truth: Option<&Self::Truth>,
        edits: &[TagEdit],
    ) -> Result<Vec<Self::Edit>, Refusal>;

    /// The edit a [`TagEdit::native`] key names, given the edits resolved
    /// before it.
    fn resolve_native(
        truth: Option<&Self::Truth>,
        key: &str,
        values: &[String],
        resolved: &[Self::Edit],
    ) -> Result<Self::Edit, Refusal>;

    /// True when both edits write one home, so the later one wins.
    fn same_target(a: &Self::Edit, b: &Self::Edit) -> bool;

    /// True when the tag already holds exactly what `edit` writes, so the
    /// save leaves that home as it is.
    fn unchanged(_truth: &Self::Truth, _edit: &Self::Edit) -> bool {
        false
    }

    /// Format-specific pre-save edit checks (for example refusing unedited
    /// conflicting duplicate frames or non-deduplicable frames kept once).
    fn check_edits(
        _truth: Option<&Self::Truth>,
        _edits: &[Self::Edit],
        _pictures_edited: bool,
    ) -> Result<(), Refusal> {
        Ok(())
    }

    /// Write the edits, and the pictures when given, to `temp`.
    fn apply(
        truth: Option<&Self::Truth>,
        tagged: &TaggedFile,
        edits: &[Self::Edit],
        pictures: Option<&[PictureSpec]>,
        temp: &Path,
    ) -> Result<(), TagsError>;

    /// Refuse any change outside the edits and any edit that did not
    /// land. Picture bytes are checked on their own.
    fn verify(
        before: Option<&Self::Truth>,
        after: Option<&Self::Truth>,
        edits: &[Self::Edit],
        pictures_edited: bool,
    ) -> Result<(), Refusal>;

    /// The tag version a save keeps (`"2.4"`), for formats that have one.
    fn version(_truth: &Self::Truth) -> Option<String> {
        None
    }
}

fn save_as<F: TagFormat>(
    path: &Path,
    format: AudioFormat,
    edits: &[TagEdit],
    pictures: Option<&[PictureSpec]>,
    original_bytes: Option<Vec<u8>>,
) -> Result<SavedInPlace, TagsError> {
    // The file's bytes are held only while they are parsed, never across
    // the save.
    let original_bytes = match original_bytes {
        Some(bytes) => bytes,
        None => fs::read(path).map_err(|source| TagsError::Io {
            path: path.display().to_string(),
            source,
        })?,
    };
    let tagged = super::read::read_tagged_from_bytes(&original_bytes, path).map_err(|error| {
        TagsError::TagRead {
            path: path.display().to_string(),
            reason: error.to_string(),
        }
    })?;
    let mut snapshot = Snapshot::<F>::capture(format, &original_bytes)
        .map_err(|refusal| refused(path, refusal))?;
    drop(original_bytes);

    for edit in edits {
        check_edit(edit).map_err(|refusal| refused(path, refusal))?;
    }
    snapshot.truth = snapshot
        .truth
        .take()
        .map(|truth| F::prepare_for_edits(truth, edits))
        .transpose()
        .map_err(|refusal| refused(path, refusal))?;
    let native = resolve_edits::<F>(snapshot.truth.as_ref(), edits)
        .map_err(|refusal| refused(path, refusal))?;
    F::check_edits(snapshot.truth.as_ref(), &native, pictures.is_some())
        .map_err(|refusal| refused(path, refusal))?;

    F::apply(snapshot.truth.as_ref(), &tagged, &native, pictures, path)?;
    drop(tagged);
    // The verify read: its hash, snapshot, and scan metadata all come from
    // this one read of the saved file.
    let (after, sha256, size, tag, header) = {
        let (saved_bytes, sha256) = read_hashed(path)?;
        let after = Snapshot::<F>::capture_saved(format, &saved_bytes)
            .map_err(|refusal| refused(path, refusal))?;
        // The written file must still read as a whole.
        let after_tagged =
            super::read::read_tagged_from_bytes(&saved_bytes, path).map_err(|error| {
                TagsError::TagRead {
                    path: path.display().to_string(),
                    reason: error.to_string(),
                }
            })?;
        let (tag, header) =
            super::read::scan_metadata_from_bytes(&saved_bytes, format, &after_tagged);
        (after, sha256, saved_bytes.len() as u64, tag, header)
    };
    snapshot
        .verify_against(&after, &native, pictures)
        .map_err(|refusal| refused(path, refusal))?;
    let audio_verified_unchanged = snapshot.audio == after.audio;
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|source| TagsError::Io {
            path: path.display().to_string(),
            source,
        })?;
    Ok(SavedInPlace {
        report: SaveReport {
            format,
            id3_version: snapshot.truth.as_ref().and_then(F::version),
            edits_applied: edits.len(),
        },
        sha256,
        size,
        tag,
        header,
        audio_verified_unchanged,
    })
}

/// A file's tag, pictures and audio digest, before or after a save.
struct Snapshot<F: TagFormat> {
    truth: Option<F::Truth>,
    pictures: Vec<PictureSpec>,
    audio: AudioDigest,
}

impl<F: TagFormat> Snapshot<F> {
    fn capture(format: AudioFormat, file_bytes: &[u8]) -> Result<Self, Refusal> {
        let audio = audio_digest(format, file_bytes)?;
        Self::with_audio(format, file_bytes, audio)
    }

    /// [`Self::capture`] of the saved file: audio whose bounds no longer
    /// read is audio the save changed.
    fn capture_saved(format: AudioFormat, file_bytes: &[u8]) -> Result<Self, Refusal> {
        let audio = audio_digest(format, file_bytes).map_err(|_| Refusal::VerifyMismatch {
            detail: "audio changed".to_owned(),
        })?;
        Self::with_audio(format, file_bytes, audio)
    }

    fn with_audio(
        format: AudioFormat,
        file_bytes: &[u8],
        audio: AudioDigest,
    ) -> Result<Self, Refusal> {
        Ok(Self {
            truth: F::parse(format, file_bytes)?,
            pictures: read_pictures(file_bytes, format)?,
            audio,
        })
    }

    fn verify_against(
        &self,
        after: &Self,
        edits: &[F::Edit],
        pictures: Option<&[PictureSpec]>,
    ) -> Result<(), Refusal> {
        if self.audio != after.audio {
            return mismatch("audio changed".to_owned());
        }
        F::verify(
            self.truth.as_ref(),
            after.truth.as_ref(),
            edits,
            pictures.is_some(),
        )?;
        // MP4 keeps only the bytes; ID3 and FLAC/Ogg keep the type, MIME
        // type and description too, and picture-block facts when given.
        let same = |want: &PictureSpec, got: &PictureSpec, facts: bool| {
            want.data == got.data
                && (F::PICTURE_BYTES_ONLY
                    || (want.kind == got.kind
                        && want.mime == got.mime
                        && want.description == got.description
                        && (!facts || want.info.is_none() || want.info == got.info)))
        };
        let (want, facts): (&[PictureSpec], bool) = match pictures {
            Some(expected) => (expected, true),
            None => (self.pictures.as_slice(), false),
        };
        let hold = want.len() == after.pictures.len()
            && want
                .iter()
                .zip(&after.pictures)
                .all(|(want, got)| same(want, got, facts));
        if !hold {
            return mismatch("pictures changed".to_owned());
        }
        Ok(())
    }
}

fn mismatch(detail: String) -> Result<(), Refusal> {
    Err(Refusal::VerifyMismatch { detail })
}

/// lofty's picture for one spec.
fn lofty_picture(spec: &PictureSpec) -> lofty::picture::Picture {
    lofty::picture::Picture::unchecked(spec.data.clone())
        .pic_type(lofty::picture::PictureType::from_u8(spec.kind))
        .mime_type(lofty::picture::MimeType::from_str(&spec.mime))
        .description(spec.description.clone())
        .build()
}

fn io_error(path: &Path, source: std::io::Error) -> TagsError {
    TagsError::Io {
        path: path.display().to_string(),
        source,
    }
}

fn lofty_save_error(path: &Path, error: lofty::error::FileEncodingError) -> TagsError {
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<std::io::Error>()
            && io.kind() != ErrorKind::UnexpectedEof
        {
            let cloned = match io.raw_os_error() {
                Some(code) => std::io::Error::from_raw_os_error(code),
                None => std::io::Error::new(io.kind(), io.to_string()),
            };
            return io_error(path, cloned);
        }
        source = cause.source();
    }
    refused(path, save_failed(error))
}

fn save_failed<E: std::error::Error>(error: E) -> Refusal {
    Refusal::SaveFailed {
        reason: error_chain(&error),
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::path::Path;

    use super::{Id3, Refusal, Snapshot, TagEdit, audio_digest, save_in_place_with_bytes};
    use crate::tags::{AudioFormat, TagsError};

    fn snapshot(bytes: &[u8]) -> Snapshot<Id3> {
        Snapshot {
            truth: None,
            pictures: Vec::new(),
            audio: audio_digest(AudioFormat::Mp3, bytes).unwrap(),
        }
    }

    /// A save that leaves every tag as it was but changes one audio byte
    /// is refused; a new tag in front of the same audio is not a change.
    #[test]
    fn a_changed_audio_region_is_refused() {
        let audio: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
        let mut tagged = b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec();
        tagged.extend_from_slice(&audio);
        let mut damaged = audio.clone();
        damaged[100] ^= 0xFF;

        let before = snapshot(&audio);
        assert_eq!(before.verify_against(&snapshot(&tagged), &[], None), Ok(()));
        assert_eq!(
            before.verify_against(&snapshot(&damaged), &[], None),
            Err(Refusal::VerifyMismatch {
                detail: "audio changed".to_owned()
            })
        );
    }

    /// An I/O error during `TagFormat::apply` (for example a missing or
    /// unwritable target or a full disk) propagates as `TagsError::Io`,
    /// never `TagsError::SaveRefused`.
    #[test]
    fn io_error_during_apply_is_tags_error_io_not_save_refused() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/library");
        let missing_dir = fixtures.join("nonexistent-dir-for-io-test");
        let edits = [TagEdit::set_title("Updated Title")];
        for name in [
            "mp3_full_01.mp3",
            "flac_full_01.flac",
            "management_full.ogg",
            "m4a_full_01.m4a",
        ] {
            let bytes = std::fs::read(fixtures.join(name)).unwrap();
            let missing = missing_dir.join(name);
            let err = save_in_place_with_bytes(&missing, &edits, None, Some(bytes)).unwrap_err();
            assert!(
                matches!(err, TagsError::Io { ref source, .. } if source.kind() == ErrorKind::NotFound),
                "{name}: expected TagsError::Io(NotFound), got {err:?}"
            );
        }
    }
}
