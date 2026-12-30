//! Single-pass header-only inspection for read-only tag reads, `tags_kept`,
//! structural healing checks, and `check_file_writable`.
//!
//! Each writable container reads only its metadata framing (FLAC metadata
//! blocks, MP3 leading ID3v2 + EOF trailer check, MP4 `moov` box, Ogg header
//! packets + page headers) without loading audio payloads into heap buffers or
//! hashing audio payloads.

use std::borrow::Cow;
use std::fs::File;
use std::io::{BufReader, Cursor, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use super::document::{
    FieldDocument, read_pictures_flac, read_pictures_mp3, read_pictures_mp4, read_pictures_ogg,
};
use super::edit::{check_edit, resolve_edits};
use super::id3::Id3;
use super::id3_bytes::{DeepId3, id3v2_end, inspect_id3_bytes, mixed_v23_detail, syncsafe_u32};
use super::id3_edit::{DEFAULT_JUNK_WINDOW, MAX_PADDING_AFTER_TAG};
use super::id3_upgrade::is_mixed_v23;
use super::kept::{PicturesPlan, TagsKept};
use super::mp4::{Mp4, Mp4AtomTruth, parse_mp4_atoms_from_moov};
use super::raw_header;
use super::vorbis::{
    Vorbis, VorbisTruth, parse_vorbis_payload, parse_vorbis_payload_healed, payload_has_non_utf8,
    without_empty_values,
};
use super::{PictureSpec, Refusal, TagEdit, TagFormat, check_writable, refused};
use crate::tags::{AudioFormat, TagsError, TrackFile, format_for_path};

/// Parsed format-specific tag truth held inside [`InspectedFile`].
enum ParsedTruth {
    Id3(Option<DeepId3>),
    Vorbis(Option<VorbisTruth>),
    Mp4(Option<Vec<Mp4AtomTruth>>),
    ReadOnly,
}

enum InspectedPictures {
    Loaded(Result<Vec<PictureSpec>, Refusal>),
    /// Raw bytes were moved into a `TagDocument` by `take_field_document`;
    /// only the refusal verdict for `tags_kept` / `check_writable` remains.
    Released(Result<Option<String>, Refusal>),
}

impl InspectedPictures {
    fn refusal_for(&self, format: AudioFormat) -> Result<Option<String>, Refusal> {
        match self {
            Self::Loaded(result) => {
                let held = result.as_ref().map_err(Clone::clone)?;
                Ok(pictures_refusal(format, held))
            }
            Self::Released(result) => result.clone(),
        }
    }
}

fn pictures_refusal(format: AudioFormat, held: &[PictureSpec]) -> Option<String> {
    match format {
        AudioFormat::Mp3 => Id3::pictures_refusal(held),
        AudioFormat::Flac | AudioFormat::Ogg | AudioFormat::Opus => Vorbis::pictures_refusal(held),
        AudioFormat::M4a => Mp4::pictures_refusal(held),
        AudioFormat::Aac | AudioFormat::Wav => None,
    }
}

/// Read-only inspection of one audio file's tags, pictures, container bounds,
/// and optional structural-healing status, parsed once without loading audio
/// payloads into memory.
pub struct InspectedFile {
    path: PathBuf,
    format: AudioFormat,
    parsed: Result<ParsedTruth, Refusal>,
    pictures: InspectedPictures,
    audio_bounds: Result<(), Refusal>,
    needs_healing: bool,
}

impl InspectedFile {
    /// True when the file has structural defects that `normalize_tags` can heal.
    #[must_use]
    pub fn needs_structural_healing(&self) -> bool {
        self.needs_healing
    }

    fn list_parsed(
        parsed: &Result<ParsedTruth, Refusal>,
        format: AudioFormat,
        path: &Path,
        document: &mut FieldDocument,
    ) -> Result<(), TagsError> {
        if matches!(format, AudioFormat::Aac | AudioFormat::Wav) {
            return Ok(());
        }
        let unreadable = |refusal: Refusal| TagsError::TagRead {
            path: path.display().to_string(),
            reason: refusal.to_string(),
        };
        match parsed.as_ref().map_err(|r| unreadable(r.clone()))? {
            ParsedTruth::Id3(Some(truth)) => {
                Id3::list(truth.clone(), document).map_err(unreadable)?;
            }
            ParsedTruth::Vorbis(Some(truth)) => {
                Vorbis::list(truth.clone(), document).map_err(unreadable)?;
            }
            ParsedTruth::Mp4(Some(truth)) => {
                Mp4::list(truth.clone(), document).map_err(unreadable)?;
            }
            ParsedTruth::Id3(None)
            | ParsedTruth::Vorbis(None)
            | ParsedTruth::Mp4(None)
            | ParsedTruth::ReadOnly => {}
        }
        Ok(())
    }

    /// Build the file's [`FieldDocument`] from the cached inspection.
    pub fn field_document(&self) -> Result<FieldDocument, TagsError> {
        let mut document = FieldDocument::default();
        Self::list_parsed(&self.parsed, self.format, &self.path, &mut document)?;
        if matches!(self.format, AudioFormat::Aac | AudioFormat::Wav) {
            return Ok(document);
        }
        let unreadable = |refusal: Refusal| TagsError::TagRead {
            path: self.path.display().to_string(),
            reason: refusal.to_string(),
        };
        match &self.pictures {
            InspectedPictures::Loaded(Ok(pics)) => document.pictures = pics.clone(),
            InspectedPictures::Loaded(Err(refusal)) => return Err(unreadable(refusal.clone())),
            InspectedPictures::Released(_) => {
                return Err(unreadable(Refusal::SaveFailed {
                    reason: "pictures already taken".to_owned(),
                }));
            }
        }
        Ok(document)
    }

    /// Move the file's pictures into a [`FieldDocument`] without cloning them,
    /// retaining only the `pictures_refusal` verdict for subsequent
    /// `tags_kept` and `check_writable` checks.
    pub(crate) fn take_field_document(&mut self) -> Result<FieldDocument, TagsError> {
        let mut document = FieldDocument::default();
        Self::list_parsed(&self.parsed, self.format, &self.path, &mut document)?;
        if matches!(self.format, AudioFormat::Aac | AudioFormat::Wav) {
            return Ok(document);
        }
        let unreadable = |refusal: Refusal| TagsError::TagRead {
            path: self.path.display().to_string(),
            reason: refusal.to_string(),
        };
        let previous = std::mem::replace(
            &mut self.pictures,
            InspectedPictures::Released(Err(Refusal::SaveFailed {
                reason: "pictures unavailable".to_owned(),
            })),
        );
        match previous {
            InspectedPictures::Loaded(Ok(pics)) => {
                let refusal = pictures_refusal(self.format, &pics);
                self.pictures = InspectedPictures::Released(Ok(refusal));
                document.pictures = pics;
            }
            InspectedPictures::Loaded(Err(refusal)) => {
                self.pictures = InspectedPictures::Loaded(Err(refusal.clone()));
                return Err(unreadable(refusal));
            }
            InspectedPictures::Released(result) => {
                self.pictures = InspectedPictures::Released(result);
                return Err(unreadable(Refusal::SaveFailed {
                    reason: "pictures already taken".to_owned(),
                }));
            }
        }
        Ok(document)
    }

    /// Whether a save of this file writes ID3v2.3 (an unmixed v2.3 MP3 tag).
    pub fn id3_lands_as_v23(&self) -> Result<bool, TagsError> {
        if self.format != AudioFormat::Mp3 {
            return Ok(false);
        }
        let unreadable = |refusal: Refusal| TagsError::TagRead {
            path: self.path.display().to_string(),
            reason: refusal.to_string(),
        };
        match self.parsed.as_ref().map_err(|r| unreadable(r.clone()))? {
            ParsedTruth::Id3(Some(tag)) => Ok(tag.major == 3 && !is_mixed_v23(tag)),
            _ => Ok(false),
        }
    }

    /// True when this file is an MP3 with readable container bounds and a
    /// parseable ID3v2.3 header carrying v2.4-only frames.
    #[must_use]
    pub fn id3_v23_has_v24_frames(&self) -> bool {
        self.format == AudioFormat::Mp3
            && self.audio_bounds.is_ok()
            && matches!(
                &self.parsed,
                Ok(ParsedTruth::Id3(Some(tag)))
                    if tag.major == 3 && super::id3_upgrade::holds_v24_frames(tag)
            )
    }

    /// What a tag write that does `pictures` can keep of this file's tag.
    pub fn tags_kept(&self, pictures: PicturesPlan) -> Result<TagsKept, TagsError> {
        self.tags_kept_for_edits(pictures, &[])
    }

    /// What a tag write applying `edits` and `pictures` can keep of this file's tag.
    pub fn tags_kept_for_edits(
        &self,
        pictures: PicturesPlan,
        edits: &[TagEdit],
    ) -> Result<TagsKept, TagsError> {
        if matches!(self.format, AudioFormat::Aac | AudioFormat::Wav) {
            return Ok(TagsKept::default());
        }
        let unreadable = |refusal: Refusal| TagsError::TagRead {
            path: self.path.display().to_string(),
            reason: refusal.to_string(),
        };
        let parsed = self.parsed.as_ref().map_err(|r| unreadable(r.clone()))?;
        let kept = match parsed {
            ParsedTruth::Id3(Some(truth)) => {
                Id3::kept_for_edits(truth.clone(), pictures, edits).map_err(unreadable)?
            }
            ParsedTruth::Vorbis(Some(truth)) => {
                Vorbis::kept_for_edits(truth.clone(), pictures, edits).map_err(unreadable)?
            }
            ParsedTruth::Mp4(Some(truth)) => {
                Mp4::kept(truth.clone(), pictures).map_err(unreadable)?
            }
            ParsedTruth::Id3(None)
            | ParsedTruth::Vorbis(None)
            | ParsedTruth::Mp4(None)
            | ParsedTruth::ReadOnly => TagsKept::default(),
        };
        if kept.refusal.is_none() && pictures == PicturesPlan::Written {
            let refusal = self.pictures.refusal_for(self.format).map_err(unreadable)?;
            if let Some(reason) = refusal {
                return Ok(TagsKept::refused(reason));
            }
        }
        Ok(kept)
    }

    /// Read-only writability preflight using the cached inspection (no disk
    /// writes, no extra file reads, no audio SHA-256).
    pub fn check_writable(
        &self,
        edits: &[TagEdit],
        pictures: Option<&[PictureSpec]>,
    ) -> Result<(), TagsError> {
        let path = &self.path;
        check_writable(self.format).map_err(|refusal| refused(path, refusal))?;
        if edits.is_empty() && pictures.is_none() {
            return Ok(());
        }
        self.audio_bounds
            .as_ref()
            .map_err(|r| refused(path, r.clone()))?;
        let parsed = self.parsed.as_ref().map_err(|r| refused(path, r.clone()))?;
        let held_refusal = self
            .pictures
            .refusal_for(self.format)
            .map_err(|r| refused(path, r))?;
        match parsed {
            ParsedTruth::Id3(truth) => {
                check_parsed::<Id3>(path, truth.clone(), held_refusal, edits, pictures)
            }
            ParsedTruth::Vorbis(truth) => {
                check_parsed::<Vorbis>(path, truth.clone(), held_refusal, edits, pictures)
            }
            ParsedTruth::Mp4(truth) => {
                check_parsed::<Mp4>(path, truth.clone(), held_refusal, edits, pictures)
            }
            ParsedTruth::ReadOnly => Ok(()),
        }
    }
}

fn check_parsed<F: TagFormat>(
    path: &Path,
    truth: Option<F::Truth>,
    held_refusal: Option<String>,
    edits: &[TagEdit],
    pictures: Option<&[PictureSpec]>,
) -> Result<(), TagsError> {
    if pictures.is_some()
        && let Some(detail) = held_refusal
    {
        return Err(refused(path, Refusal::NoByteInventory { detail }));
    }
    for edit in edits {
        check_edit(edit).map_err(|refusal| refused(path, refusal))?;
    }
    let truth = truth
        .map(|truth| F::prepare_for_edits(truth, edits))
        .transpose()
        .map_err(|refusal| refused(path, refusal))?;
    let native =
        resolve_edits::<F>(truth.as_ref(), edits).map_err(|refusal| refused(path, refusal))?;
    F::check_edits(truth.as_ref(), &native, pictures.is_some())
        .map_err(|refusal| refused(path, refusal))?;
    Ok(())
}

fn read_only_inspected(path: &Path, format: AudioFormat) -> InspectedFile {
    InspectedFile {
        path: path.to_path_buf(),
        format,
        parsed: Ok(ParsedTruth::ReadOnly),
        pictures: InspectedPictures::Loaded(Ok(Vec::new())),
        audio_bounds: Ok(()),
        needs_healing: false,
    }
}

/// Inspect `at` in one seekable pass without reading audio payloads into RAM.
pub fn inspect_file(at: TrackFile<'_>, check_healing: bool) -> Result<InspectedFile, TagsError> {
    let path = at.path();
    let format = format_for_path(path)?;
    if matches!(format, AudioFormat::Aac | AudioFormat::Wav) {
        return Ok(read_only_inspected(path, format));
    }
    let file = at.open().map_err(|source| TagsError::Io {
        path: path.display().to_string(),
        source,
    })?;
    inspect_opened(path, file, check_healing)
}

/// Inspect an already-opened seekable file in one header-only pass without
/// reading audio payloads into RAM.
pub(crate) fn inspect_opened(
    path: &Path,
    mut file: File,
    check_healing: bool,
) -> Result<InspectedFile, TagsError> {
    let format = format_for_path(path)?;
    if matches!(format, AudioFormat::Aac | AudioFormat::Wav) {
        return Ok(read_only_inspected(path, format));
    }
    let io_err = |source: std::io::Error| TagsError::Io {
        path: path.display().to_string(),
        source,
    };
    let file_len = file.metadata().map_err(io_err)?.len();
    match format {
        AudioFormat::Flac => inspect_flac(path, &mut file, file_len, check_healing).map_err(io_err),
        AudioFormat::Mp3 => inspect_mp3(path, &mut file, file_len, check_healing).map_err(io_err),
        AudioFormat::M4a => inspect_mp4(path, &mut file, file_len).map_err(io_err),
        AudioFormat::Ogg | AudioFormat::Opus => {
            inspect_ogg(path, format, &mut file, file_len, check_healing).map_err(io_err)
        }
        AudioFormat::Aac | AudioFormat::Wav => unreachable!(),
    }
}

fn read_up_to<R: std::io::Read>(reader: &mut R, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(limit.min(64 * 1024));
    reader.take(limit as u64).read_to_end(&mut out)?;
    Ok(out)
}

fn read_exact_vec<R: std::io::Read>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    len: usize,
) -> std::io::Result<bool> {
    let start = buf.len();
    buf.reserve(len);
    let mut read = 0usize;
    let mut chunk = [0u8; 8192];
    while read < len {
        let want = (len - read).min(chunk.len());
        let n = reader.read(&mut chunk[..want])?;
        if n == 0 {
            buf.truncate(start);
            return Ok(false);
        }
        buf.extend_from_slice(&chunk[..n]);
        read += n;
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// 1. FLAC (reads only 0..audio_start)
// ---------------------------------------------------------------------------

fn inspect_flac(
    path: &Path,
    file: &mut File,
    file_len: u64,
    check_healing: bool,
) -> std::io::Result<InspectedFile> {
    let mut reader = BufReader::new(file);
    match read_flac_prefix(&mut reader, file_len)? {
        Ok(prefix) => {
            let needs_healing =
                check_healing && raw_header::needs_structural_healing(AudioFormat::Flac, &prefix);
            let header = if needs_healing {
                raw_header::heal_flac(&prefix)
            } else {
                Ok(prefix)
            };
            let (parsed, pictures) = match header {
                Ok(bytes) => (
                    Vorbis::parse(AudioFormat::Flac, &bytes).map(ParsedTruth::Vorbis),
                    read_pictures_flac(&mut Cursor::new(&bytes)),
                ),
                Err(refusal) => (Err(refusal.clone()), Err(refusal)),
            };
            Ok(InspectedFile {
                path: path.to_path_buf(),
                format: AudioFormat::Flac,
                parsed,
                pictures: InspectedPictures::Loaded(pictures),
                audio_bounds: Ok(()),
                needs_healing,
            })
        }
        Err(detail) => {
            let refusal = Refusal::NoByteInventory {
                detail: detail.clone(),
            };
            let audio_refusal = Refusal::NoByteInventory {
                detail: format!("audio unreadable: {detail}"),
            };
            Ok(InspectedFile {
                path: path.to_path_buf(),
                format: AudioFormat::Flac,
                parsed: Err(refusal.clone()),
                pictures: InspectedPictures::Loaded(Err(refusal)),
                audio_bounds: Err(audio_refusal),
                needs_healing: false,
            })
        }
    }
}

fn read_flac_prefix<R: std::io::Read>(
    reader: &mut R,
    file_len: u64,
) -> std::io::Result<Result<Vec<u8>, String>> {
    let mut prefix = Vec::with_capacity(file_len.min(64 * 1024) as usize);
    let head = read_up_to(reader, 10)?;
    prefix.extend_from_slice(&head);

    let offset: u64 = if prefix.len() >= 10 && &prefix[..3] == b"ID3" {
        let size = u64::from(syncsafe_u32(&prefix[6..10]));
        let frames_end = 10u64.saturating_add(size);
        if frames_end > file_len {
            return Ok(Err("tag overruns the file".to_owned()));
        }
        let body_len = usize::try_from(size).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "ID3 tag size overflow")
        })?;
        if !read_exact_vec(reader, &mut prefix, body_len)? {
            return Ok(Err("tag overruns the file".to_owned()));
        }
        let stream_start = if prefix[5] & 0x10 != 0 {
            if frames_end.saturating_add(10) > file_len || !read_exact_vec(reader, &mut prefix, 10)?
            {
                return Ok(Err("tag footer missing".to_owned()));
            }
            let footer_start = prefix.len() - 10;
            if &prefix[footer_start..footer_start + 3] != b"3DI" {
                return Ok(Err("tag footer missing".to_owned()));
            }
            frames_end + 10
        } else {
            frames_end
        };
        // Now read the 4-byte fLaC marker right after ID3v2.
        if stream_start.saturating_add(4) > file_len || !read_exact_vec(reader, &mut prefix, 4)? {
            return Ok(Err("not a FLAC stream".to_owned()));
        }
        if &prefix[prefix.len() - 4..] != b"fLaC" {
            return Ok(Err("not a FLAC stream".to_owned()));
        }
        stream_start + 4
    } else {
        if prefix.len() < 4 || &prefix[..4] != b"fLaC" {
            return Ok(Err("not a FLAC stream".to_owned()));
        }
        // We already read up to 10 bytes; bytes 4..prefix.len() are the start of
        // the first metadata block! Process buffered bytes cleanly below.
        4
    };

    // Read metadata blocks until the last-metadata-block flag (0x80) is set.
    let mut cursor = offset as usize;
    loop {
        while prefix.len() < cursor + 4 {
            let need = (cursor + 4) - prefix.len();
            if !read_exact_vec(reader, &mut prefix, need)? {
                return Ok(Err("FLAC metadata ends mid-block".to_owned()));
            }
        }
        let header = prefix[cursor];
        let len = u32::from_be_bytes([
            0,
            prefix[cursor + 1],
            prefix[cursor + 2],
            prefix[cursor + 3],
        ]) as usize;
        let block_end = (cursor as u64).saturating_add(4).saturating_add(len as u64);
        if block_end > file_len {
            return Ok(Err("FLAC block overruns the file".to_owned()));
        }
        let needed_total = cursor + 4 + len;
        if prefix.len() < needed_total {
            let need = needed_total - prefix.len();
            if !read_exact_vec(reader, &mut prefix, need)? {
                return Ok(Err("FLAC block overruns the file".to_owned()));
            }
        }
        cursor = needed_total;
        if header & 0x80 != 0 {
            prefix.truncate(cursor);
            return Ok(Ok(prefix));
        }
    }
}

// ---------------------------------------------------------------------------
// 2. MP3 (reads only leading ID3v2 + seekable probe + EOF trailer check)
// ---------------------------------------------------------------------------

fn inspect_mp3(
    path: &Path,
    file: &mut File,
    file_len: u64,
    check_healing: bool,
) -> std::io::Result<InspectedFile> {
    let mut prefix = read_up_to(file, 10)?;
    let mut v2_end_for_healing: Option<u64> = Some(0);

    if prefix.len() >= 10 && &prefix[..3] == b"ID3" {
        let major = prefix[3];
        let flags = prefix[5];
        let size = u64::from(syncsafe_u32(&prefix[6..10]));
        let frames_end = 10u64.saturating_add(size);
        let declared_end = frames_end.saturating_add(if major >= 3 && (flags & 0x10 != 0) {
            10
        } else {
            0
        });
        if check_healing
            && frames_end <= file_len
            && declared_end > raw_header::MAX_RAW_HEADER_BYTES as u64
            && (major == 2 || flags & 0x80 != 0 || flags & 0x40 != 0)
        {
            let refusal = Refusal::NoByteInventory {
                detail: format!(
                    "MP3 framing ({declared_end} bytes) exceeds {}-byte limit",
                    raw_header::MAX_RAW_HEADER_BYTES
                ),
            };
            return Ok(InspectedFile {
                path: path.to_path_buf(),
                format: AudioFormat::Mp3,
                parsed: Err(refusal.clone()),
                pictures: InspectedPictures::Loaded(Err(refusal.clone())),
                audio_bounds: Err(refusal),
                needs_healing: false,
            });
        }
        if frames_end > file_len {
            v2_end_for_healing = None;
        } else {
            let body_len = usize::try_from(size).unwrap_or(usize::MAX);
            if read_exact_vec(file, &mut prefix, body_len)? {
                if flags & 0x10 != 0 {
                    if frames_end.saturating_add(10) <= file_len
                        && read_exact_vec(file, &mut prefix, 10)?
                    {
                        let footer_start = prefix.len() - 10;
                        if &prefix[footer_start..footer_start + 3] == b"3DI" {
                            v2_end_for_healing = Some(frames_end + 10);
                        } else if major >= 3 {
                            v2_end_for_healing = None;
                        } else {
                            v2_end_for_healing = Some(frames_end);
                        }
                    } else if major >= 3 {
                        v2_end_for_healing = None;
                    } else {
                        v2_end_for_healing = Some(frames_end);
                    }
                } else {
                    v2_end_for_healing = Some(frames_end);
                }
            } else {
                v2_end_for_healing = None;
            }
        }
    } else if file_len > prefix.len() as u64 {
        let want = (file_len.min(DEFAULT_JUNK_WINDOW as u64) as usize).saturating_sub(prefix.len());
        if want > 0 {
            let _ = read_exact_vec(file, &mut prefix, want)?;
        }
    }

    let (header_rewritten, needs_healing) = if check_healing {
        match v2_end_for_healing {
            None => (false, false),
            Some(v2_end) => {
                let report = inspect_id3_bytes(&prefix);
                let rewritten = report
                    .as_ref()
                    .is_some_and(raw_header::mp3_header_needs_rewrite);
                let mixed = report
                    .as_ref()
                    .is_some_and(|report| mixed_v23_detail(report).is_some());
                (
                    rewritten,
                    rewritten || mixed || mp3_has_eof_trailer(file, file_len, v2_end)?,
                )
            }
        }
    } else {
        (false, false)
    };

    // The tags as a repair will leave them, from the file's own bytes.
    let header = match v2_end_for_healing.filter(|_| header_rewritten) {
        Some(v2_end) => match read_mp3_heal_buffer(file, file_len, &prefix, v2_end)? {
            Ok(bytes) => raw_header::heal_mp3(&bytes).map(Cow::Owned),
            Err(refusal) => Err(refusal),
        },
        None => Ok(Cow::Borrowed(prefix.as_slice())),
    };
    let (parsed, pictures, audio_bounds) = match header {
        Ok(bytes) => {
            let parsed = Id3::parse(AudioFormat::Mp3, &bytes).map(ParsedTruth::Id3);
            let tag_at_start = matches!(&parsed, Ok(ParsedTruth::Id3(Some(_))));
            let pictures = if header_rewritten {
                read_pictures_mp3(&mut Cursor::new(&bytes), tag_at_start, &bytes)
            } else {
                file.seek(SeekFrom::Start(0))?;
                read_pictures_mp3(&mut BufReader::new(file), tag_at_start, &bytes)
            };
            (parsed, pictures, id3v2_end(&bytes).map(|_| ()))
        }
        Err(refusal) => (
            Err(refusal.clone()),
            Err(refusal),
            id3v2_end(&prefix).map(|_| ()),
        ),
    };

    Ok(InspectedFile {
        path: path.to_path_buf(),
        format: AudioFormat::Mp3,
        parsed,
        pictures: InspectedPictures::Loaded(pictures),
        audio_bounds,
        needs_healing,
    })
}

/// Read the first ID3v2 tag (`prefix[..v2_end]`), every consecutive leading
/// ID3v2 tag starting immediately after the previous one, and up to
/// [`MAX_PADDING_AFTER_TAG`] real bytes following them (or to EOF), bounding
/// every declared tag size against `file_len`.
fn read_mp3_heal_buffer(
    file: &mut File,
    file_len: u64,
    prefix: &[u8],
    v2_end: u64,
) -> std::io::Result<Result<Vec<u8>, Refusal>> {
    let first_end = usize::try_from(v2_end)
        .unwrap_or(prefix.len())
        .min(prefix.len());
    if first_end > raw_header::MAX_RAW_HEADER_BYTES {
        return Ok(Err(Refusal::NoByteInventory {
            detail: format!(
                "MP3 framing ({first_end} bytes) exceeds {}-byte limit",
                raw_header::MAX_RAW_HEADER_BYTES
            ),
        }));
    }
    let tail_hint = file_len
        .saturating_sub(first_end as u64)
        .min(MAX_PADDING_AFTER_TAG as u64) as usize;
    let mut buf = Vec::with_capacity(first_end.saturating_add(tail_hint));
    buf.extend_from_slice(&prefix[..first_end]);

    let mut pos = first_end as u64;
    let mut header = [0u8; 10];
    loop {
        if pos.saturating_add(10) > file_len {
            break;
        }
        file.seek(SeekFrom::Start(pos))?;
        if file.read_exact(&mut header).is_err()
            || &header[..3] != b"ID3"
            || header[3] == 0xFF
            || header[4] == 0xFF
            || header[6..10].iter().any(|&b| b >= 0x80)
        {
            break;
        }
        let major = header[3];
        let flags = header[5];
        let size = u64::from(syncsafe_u32(&header[6..10]));
        let body_end = pos.saturating_add(10).saturating_add(size);
        if body_end > file_len {
            break;
        }
        let declared_end = body_end.saturating_add(if major >= 3 && (flags & 0x10 != 0) {
            10
        } else {
            0
        });
        if declared_end > raw_header::MAX_RAW_HEADER_BYTES as u64 {
            return Ok(Err(Refusal::NoByteInventory {
                detail: format!(
                    "MP3 framing ({declared_end} bytes) exceeds {}-byte limit",
                    raw_header::MAX_RAW_HEADER_BYTES
                ),
            }));
        }
        let Ok(body_len) = usize::try_from(size) else {
            break;
        };
        let start_len = buf.len();
        buf.extend_from_slice(&header);
        if !read_exact_vec(file, &mut buf, body_len)? {
            buf.truncate(start_len);
            break;
        }
        let mut next_pos = body_end;
        if major >= 3 && (flags & 0x10 != 0) {
            if next_pos.saturating_add(10) > file_len || !read_exact_vec(file, &mut buf, 10)? {
                buf.truncate(start_len);
                break;
            }
            let footer_start = buf.len() - 10;
            if &buf[footer_start..footer_start + 3] != b"3DI" {
                buf.truncate(start_len);
                break;
            }
            next_pos += 10;
        }
        pos = next_pos;
    }

    file.seek(SeekFrom::Start(pos))?;
    let tail = read_up_to(file, MAX_PADDING_AFTER_TAG)?;
    buf.extend_from_slice(&tail);
    Ok(Ok(buf))
}

/// True when the MP3 file has a trailing ID3v1 and/or APEv2 tag at EOF.
/// Matches `raw_header::mp3_trailer_start(bytes, v2_end) < bytes.len()` by
/// reading only the tail bytes.
fn mp3_has_eof_trailer(file: &mut File, file_len: u64, audio_start: u64) -> std::io::Result<bool> {
    let available = file_len.saturating_sub(audio_start);
    if available < 32 {
        return Ok(false);
    }
    let tail_len = available.min(160) as usize;
    file.seek(SeekFrom::Start(file_len - tail_len as u64))?;
    let mut tail = Vec::with_capacity(tail_len);
    if !read_exact_vec(file, &mut tail, tail_len)? {
        return Ok(false);
    }
    if tail.len() >= 128 && &tail[tail.len() - 128..tail.len() - 125] == b"TAG" {
        return Ok(true);
    }
    let footer = &tail[tail.len() - 32..];
    if &footer[..8] != b"APETAGEX" {
        return Ok(false);
    }
    let version = u32::from_le_bytes([footer[8], footer[9], footer[10], footer[11]]);
    let tag_size = u64::from(u32::from_le_bytes([
        footer[12], footer[13], footer[14], footer[15],
    ]));
    let flags = u32::from_le_bytes([footer[20], footer[21], footer[22], footer[23]]);
    let has_header = (flags & 0x8000_0000) != 0;
    let is_footer = (flags & 0x2000_0000) == 0;
    let reserved_zero = footer[24..32] == [0u8; 8];
    if !matches!(version, 1000 | 2000) || tag_size < 32 || !is_footer || !reserved_zero {
        return Ok(false);
    }
    let total = tag_size.saturating_add(if has_header { 32 } else { 0 });
    if available < total {
        return Ok(false);
    }
    if !has_header {
        return Ok(true);
    }
    let candidate = file_len - total;
    file.seek(SeekFrom::Start(candidate))?;
    let mut magic = [0u8; 8];
    if file.read_exact(&mut magic).is_err() {
        return Ok(false);
    }
    Ok(&magic == b"APETAGEX")
}

// ---------------------------------------------------------------------------
// 3. M4A / MP4 (walks top-level boxes via seek, reads only `moov`)
// ---------------------------------------------------------------------------

fn inspect_mp4(path: &Path, file: &mut File, file_len: u64) -> std::io::Result<InspectedFile> {
    let moov_result = read_mp4_moov(file, file_len)?;
    let (parsed, audio_bounds) = match moov_result {
        Ok(Some(moov_bytes)) => (
            parse_mp4_atoms_from_moov(&moov_bytes).map(ParsedTruth::Mp4),
            Ok(()),
        ),
        Ok(None) => (Ok(ParsedTruth::Mp4(None)), Ok(())),
        Err(detail) => (
            Err(Refusal::NoByteInventory {
                detail: detail.clone(),
            }),
            Err(Refusal::NoByteInventory {
                detail: format!("audio unreadable: {detail}"),
            }),
        ),
    };
    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(file);
    let pictures = read_pictures_mp4(&mut reader);
    Ok(InspectedFile {
        path: path.to_path_buf(),
        format: AudioFormat::M4a,
        parsed,
        pictures: InspectedPictures::Loaded(pictures),
        audio_bounds,
        needs_healing: false,
    })
}

/// Walk top-level MP4 boxes matching `mp4::read_boxes(bytes, 0, bytes.len())`,
/// seeking past every non-`moov` box (including `mdat`) and reading only the
/// first `moov` payload into memory.
fn read_mp4_moov(
    file: &mut File,
    file_len: u64,
) -> std::io::Result<Result<Option<Vec<u8>>, String>> {
    let mut offset: u64 = 0;
    let mut moov: Option<Vec<u8>> = None;
    let mut header8 = [0u8; 8];
    let mut ext8 = [0u8; 8];

    while offset.saturating_add(8) <= file_len {
        file.seek(SeekFrom::Start(offset))?;
        if file.read_exact(&mut header8).is_err() {
            return Ok(Err("broken box".to_owned()));
        }
        let mut size = u64::from(u32::from_be_bytes([
            header8[0], header8[1], header8[2], header8[3],
        ]));
        let kind = [header8[4], header8[5], header8[6], header8[7]];
        let mut content = offset + 8;
        if size == 1 {
            if offset.saturating_add(16) > file_len {
                return Ok(Err("broken large box".to_owned()));
            }
            if file.read_exact(&mut ext8).is_err() {
                return Ok(Err("broken box".to_owned()));
            }
            size = u64::from_be_bytes(ext8);
            content = offset + 16;
        } else if size == 0 {
            size = file_len - offset;
        }
        let Some(box_end) = offset
            .checked_add(size)
            .filter(|box_end| size >= content - offset && *box_end <= file_len)
        else {
            return Ok(Err("box overruns its parent".to_owned()));
        };
        if &kind == b"moov" && moov.is_none() {
            let payload_len = usize::try_from(box_end - content).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "moov too large")
            })?;
            let mut payload = Vec::with_capacity(payload_len);
            if !read_exact_vec(file, &mut payload, payload_len)? {
                return Ok(Err("box overruns its parent".to_owned()));
            }
            moov = Some(payload);
        }
        offset = box_end;
    }
    Ok(Ok(moov))
}

// ---------------------------------------------------------------------------
// 4. Ogg Vorbis / Opus (reads header packets, seeks past audio page bodies)
// ---------------------------------------------------------------------------

struct OggScan {
    packet0: Result<Vec<u8>, String>,
    comment_payload: Result<Vec<u8>, String>,
    audio_bounds: Result<(), String>,
    layout_healable: bool,
    has_trailing_garbage: bool,
}

fn inspect_ogg(
    path: &Path,
    format: AudioFormat,
    file: &mut File,
    file_len: u64,
    check_healing: bool,
) -> std::io::Result<InspectedFile> {
    let scan = scan_ogg_file(file, file_len, check_healing)?;
    let no_inventory = |detail: String| Refusal::NoByteInventory { detail };
    let comment_needs_heal = check_healing
        && scan.layout_healable
        && scan
            .comment_payload
            .as_ref()
            .is_ok_and(|payload| payload_has_non_utf8(payload));
    let needs_healing = (check_healing && scan.has_trailing_garbage) || comment_needs_heal;
    let parsed = scan
        .comment_payload
        .and_then(|payload| {
            if comment_needs_heal {
                parse_vorbis_payload_healed(&payload)
            } else {
                parse_vorbis_payload(&payload)
            }
        })
        .map(|truth| ParsedTruth::Vorbis(Some(without_empty_values(truth))))
        .map_err(no_inventory);
    let audio_bounds = if check_healing && scan.has_trailing_garbage {
        Ok(())
    } else {
        scan.audio_bounds
            .map_err(|detail| Refusal::NoByteInventory {
                detail: format!("audio unreadable: {detail}"),
            })
    };

    file.seek(SeekFrom::Start(0))?;
    let mut reader = BufReader::new(file);
    let pictures = match scan.packet0 {
        Ok(packet0) => read_pictures_ogg(&mut reader, packet0.starts_with(b"OpusHead")),
        Err(reason) => Err(Refusal::SaveFailed {
            reason: format!("pictures unreadable: {reason}"),
        }),
    };

    Ok(InspectedFile {
        path: path.to_path_buf(),
        format,
        parsed,
        pictures: InspectedPictures::Loaded(pictures),
        audio_bounds,
        needs_healing,
    })
}

fn scan_ogg_file(file: &mut File, file_len: u64, check_healing: bool) -> std::io::Result<OggScan> {
    let mut offset: u64 = 0;
    let mut serial: Option<u32> = None;
    let mut assembly: Vec<u8> = Vec::new();
    let mut stream = 0usize;
    let mut index = 0usize;

    let mut packet0: Option<Vec<u8>> = None;
    let mut packet1: Option<Vec<u8>> = None;
    let mut header_err: Option<String> = None;
    let mut bounds_err: Option<String> = None;

    // Layout tracking for `ogg_needs_healing` (matches `raw_header::parse_ogg_layout`).
    let mut layout_valid = true;
    let mut layout_header_packets_needed: Option<usize> = None;
    let mut layout_completed_packets = 0usize;
    let mut layout_audio_started = false;
    let mut layout_in_stream0 = true;
    let mut layout_ogg_end: u64 = 0;

    let mut page_hdr = [0u8; 27];
    let mut seg_table = [0u8; 255];

    while offset < file_len {
        let headers_read = stream > 0 || index >= 2;
        if offset.saturating_add(27) > file_len {
            let msg = if headers_read {
                "bytes after the last OGG page"
            } else {
                "broken OGG page header"
            };
            bounds_err = Some(msg.to_owned());
            if !headers_read {
                header_err = Some(msg.to_owned());
                layout_valid = false;
            }
            break;
        }
        file.seek(SeekFrom::Start(offset))?;
        if file.read_exact(&mut page_hdr).is_err() || &page_hdr[..4] != b"OggS" {
            let msg = if headers_read {
                "bytes after the last OGG page"
            } else {
                "broken OGG page header"
            };
            bounds_err = Some(msg.to_owned());
            if !headers_read {
                header_err = Some(msg.to_owned());
                layout_valid = false;
            }
            break;
        }
        if page_hdr[4] != 0 {
            bounds_err = Some("unsupported OGG version".to_owned());
            if !headers_read {
                header_err = Some("unsupported OGG version".to_owned());
            }
            layout_valid = false;
            break;
        }
        let header_type = page_hdr[5];
        let is_bos = header_type & 0x02 != 0;
        let page_serial =
            u32::from_le_bytes([page_hdr[14], page_hdr[15], page_hdr[16], page_hdr[17]]);
        let segments = page_hdr[26] as usize;
        let seg_end = offset + 27 + segments as u64;
        if seg_end > file_len || file.read_exact(&mut seg_table[..segments]).is_err() {
            bounds_err = Some("broken OGG page".to_owned());
            if !headers_read {
                header_err = Some("broken OGG page".to_owned());
            }
            layout_valid = false;
            break;
        }
        let table = &seg_table[..segments];
        let body_len: u64 = table.iter().map(|&s| u64::from(s)).sum();
        let page_end = seg_end + body_len;
        if page_end > file_len {
            bounds_err = Some("broken OGG page".to_owned());
            if !headers_read {
                header_err = Some("broken OGG page".to_owned());
            }
            layout_valid = false;
            break;
        }

        // Update layout validity for `ogg_needs_healing`.
        if layout_valid {
            if serial.is_none() {
                if !is_bos {
                    layout_valid = false;
                }
            } else if !layout_audio_started && serial != Some(page_serial) {
                layout_valid = false;
            } else if layout_audio_started && is_bos {
                layout_in_stream0 = false;
            }
        }

        match serial {
            None => serial = Some(page_serial),
            Some(current) if current == page_serial => {}
            Some(_) if is_bos && headers_read => {
                assembly.clear();
                serial = Some(page_serial);
                stream += 1;
                index = 0;
            }
            Some(_) if is_bos => {
                bounds_err = Some("multiplexed OGG streams cannot be inventoried".to_owned());
                header_err = bounds_err.clone();
                layout_valid = false;
                break;
            }
            Some(_) => {
                layout_ogg_end = page_end;
                offset = page_end;
                continue;
            }
        }

        if stream == 0
            && (!headers_read || (check_healing && layout_valid && !layout_audio_started))
        {
            let need_body = !headers_read;
            let body = if need_body {
                let mut buf = Vec::with_capacity(body_len as usize);
                if !read_exact_vec(file, &mut buf, body_len as usize)? {
                    bounds_err = Some("broken OGG page".to_owned());
                    header_err = bounds_err.clone();
                    layout_valid = false;
                    break;
                }
                buf
            } else {
                Vec::new()
            };
            let mut body_cursor = 0usize;
            for (seg_idx, &lacing) in table.iter().enumerate() {
                let len = usize::from(lacing);
                if need_body && index < 2 {
                    assembly.extend_from_slice(&body[body_cursor..body_cursor + len]);
                }
                body_cursor += len;
                if lacing < 255 {
                    let finished = std::mem::take(&mut assembly);
                    if index == 0 {
                        if layout_valid {
                            layout_header_packets_needed = if finished.starts_with(b"OpusHead") {
                                Some(2)
                            } else if finished.starts_with(b"\x01vorbis") {
                                Some(3)
                            } else {
                                layout_valid = false;
                                None
                            };
                        }
                        packet0 = Some(finished);
                    } else if index == 1 {
                        packet1 = Some(finished);
                    }
                    index += 1;
                    if layout_valid && layout_in_stream0 && !layout_audio_started {
                        layout_completed_packets += 1;
                        if layout_header_packets_needed == Some(layout_completed_packets) {
                            if seg_idx + 1 != segments {
                                layout_valid = false;
                            } else {
                                layout_audio_started = true;
                            }
                        }
                    }
                }
            }
        } else {
            // Audio page: no body read needed, seek straight to next page!
            for &lacing in table {
                if lacing < 255 {
                    index += 1;
                }
            }
        }
        layout_ogg_end = page_end;
        offset = page_end;
    }

    if !assembly.is_empty() && stream == 0 {
        if index == 0 && packet0.is_none() {
            packet0 = Some(std::mem::take(&mut assembly));
        } else if index == 1 && packet1.is_none() {
            packet1 = Some(std::mem::take(&mut assembly));
        }
    }

    let packet0_res = match (packet0, &header_err) {
        (Some(p0), _) => Ok(p0),
        (None, Some(err)) => Err(err.clone()),
        (None, None) => Err("broken OGG page header".to_owned()),
    };

    let comment_payload = match (packet1, &header_err) {
        (Some(packet), _) => {
            if let Some(rest) = packet.strip_prefix(b"OpusTags") {
                Ok(rest.to_vec())
            } else if let Some(rest) = packet.strip_prefix(b"\x03vorbis") {
                Ok(rest.to_vec())
            } else {
                Err("second OGG packet is neither OpusTags nor Vorbis comments".to_owned())
            }
        }
        (None, Some(err)) => Err(err.clone()),
        (None, None) => Err("comment packet missing".to_owned()),
    };

    let audio_bounds = match bounds_err {
        None => Ok(()),
        Some(err) => Err(err),
    };

    let layout_healable = layout_valid && layout_audio_started;
    let has_trailing_garbage = layout_healable && layout_ogg_end < file_len;

    Ok(OggScan {
        packet0: packet0_res,
        comment_payload,
        audio_bounds,
        layout_healable,
        has_trailing_garbage,
    })
}
