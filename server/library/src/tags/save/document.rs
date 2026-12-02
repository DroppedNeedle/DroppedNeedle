//! A file's writable fields and pictures as a [`FieldDocument`], read
//! from the native homes the writer uses.

use std::collections::BTreeMap;
use std::path::Path;

use lofty::file::TaggedFileExt as _;
use lofty::tag::TagType;

use super::id3::Id3;
use super::id3_bytes::parse_id3_deep;
use super::id3_edit::save_parse_options;
use super::mp4::Mp4;
use super::vorbis::Vorbis;
use super::{PictureSpec, Refusal, TagFormat, error_chain};
use crate::tags::fields::TagField;
use crate::tags::{AudioFormat, TagsError, TrackFile, format_for_path};

/// Every writable field a file carries, read from the native homes the
/// writer uses and kept exactly as written, so writing them back
/// verbatim restores the file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FieldDocument {
    pub values: BTreeMap<TagField, Vec<String>>,
    /// Fields present in a shape that is not text (an MP4 atom holding a
    /// number, a non-UTF-8 identifier, a v2.3 date split oddly): they
    /// cannot be written back, so nothing may overwrite or remove them.
    pub opaque: std::collections::BTreeSet<TagField>,
    /// Each Vorbis spelling's own values, for fields the file spells more
    /// than one way (`TOTALTRACKS` and `TRACKTOTAL`).
    pub spellings: BTreeMap<(TagField, &'static str), Vec<String>>,
    /// Text items outside the writable fields (a mood, an encoder
    /// setting, a custom `TXXX`), keyed the way [`TagEdit::native`] takes
    /// them, so a scrub can remove them and a restore put them back.
    /// ID3 comment, URL, private and object frames are listed whole
    /// (`id3:COMM`, one base64 payload per frame), except the comment the
    /// comment field owns. Pictures and other non-text items are not
    /// listed: they are never scrubbed.
    pub native: BTreeMap<String, Vec<String>>,
    /// Embedded pictures in file order.
    pub pictures: Vec<PictureSpec>,
}

/// Read a file's [`FieldDocument`]. Read-only containers report nothing:
/// there is nothing to write back.
pub fn read_document(at: TrackFile<'_>) -> Result<FieldDocument, TagsError> {
    super::inspect::inspect_file(at, false)?.field_document()
}

/// Parse a [`FieldDocument`] from bytes already read from `path`.
pub fn read_document_bytes(path: &Path, bytes: &[u8]) -> Result<FieldDocument, TagsError> {
    let format = format_for_path(path)?;
    let mut document = FieldDocument::default();
    let list: ListFn = match format {
        AudioFormat::Mp3 => list_as::<Id3>,
        AudioFormat::Flac | AudioFormat::Ogg | AudioFormat::Opus => list_as::<Vorbis>,
        AudioFormat::M4a => list_as::<Mp4>,
        AudioFormat::Aac | AudioFormat::Wav => return Ok(document),
    };
    let unreadable = |refusal: Refusal| TagsError::TagRead {
        path: path.display().to_string(),
        reason: refusal.to_string(),
    };
    list(format, bytes, &mut document).map_err(unreadable)?;
    document.pictures = read_pictures(bytes, format).map_err(unreadable)?;
    Ok(document)
}

type ListFn = fn(AudioFormat, &[u8], &mut FieldDocument) -> Result<(), Refusal>;

fn list_as<F: TagFormat>(
    format: AudioFormat,
    bytes: &[u8],
    document: &mut FieldDocument,
) -> Result<(), Refusal> {
    match F::parse(format, bytes)? {
        Some(truth) => F::list(truth, document),
        None => Ok(()),
    }
}

/// A file's embedded pictures in file order. A file lofty cannot read is
/// an error, never "no pictures": a plan built on that would remove
/// them.
pub(super) fn read_pictures(
    bytes: &[u8],
    format: AudioFormat,
) -> Result<Vec<PictureSpec>, Refusal> {
    let mut reader = std::io::Cursor::new(bytes);
    match format {
        AudioFormat::Flac => read_pictures_flac(&mut reader),
        AudioFormat::Ogg => {
            let is_opus =
                super::vorbis::ogg_is_opus(bytes).map_err(|reason| Refusal::SaveFailed {
                    reason: format!("pictures unreadable: {reason}"),
                })?;
            read_pictures_ogg(&mut reader, is_opus)
        }
        AudioFormat::Opus => read_pictures_ogg(&mut reader, true),
        AudioFormat::Mp3 => {
            let tag_at_start = matches!(parse_id3_deep(bytes), Ok(Some(_)));
            read_pictures_mp3(&mut reader, tag_at_start, bytes)
        }
        AudioFormat::M4a => read_pictures_mp4(&mut reader),
        AudioFormat::Aac | AudioFormat::Wav => Ok(Vec::new()),
    }
}

fn picture_read_failed<E: std::error::Error>(error: E) -> Refusal {
    Refusal::SaveFailed {
        reason: format!("pictures unreadable: {}", error_chain(&error)),
    }
}

fn picture_spec(picture: &lofty::picture::Picture, info: Option<[u32; 4]>) -> PictureSpec {
    PictureSpec {
        kind: picture.pic_type().as_u8(),
        mime: picture
            .mime_type()
            .map(|mime| mime.as_str().to_owned())
            .unwrap_or_default(),
        description: picture.description().unwrap_or_default().to_owned(),
        data: picture.data().to_vec(),
        info,
    }
}

fn pictures_with_info(
    list: &[(lofty::picture::Picture, lofty::picture::PictureInformation)],
) -> Vec<PictureSpec> {
    list.iter()
        .map(|(picture, info)| {
            picture_spec(
                picture,
                Some([info.width, info.height, info.color_depth, info.num_colors]),
            )
        })
        .collect()
}

pub(super) fn read_pictures_flac<R: std::io::Read + std::io::Seek>(
    reader: &mut R,
) -> Result<Vec<PictureSpec>, Refusal> {
    use lofty::file::AudioFile as _;
    use lofty::ogg::OggPictureStorage as _;
    let options = lofty::config::ParseOptions::new().read_properties(false);
    let file = lofty::flac::FlacFile::read_from(reader, options).map_err(picture_read_failed)?;
    // Pictures sit in their own blocks; any inside the comment
    // block come after them, as lofty writes them back.
    let mut out = pictures_with_info(file.pictures());
    if let Some(comments) = file.vorbis_comments() {
        out.extend(pictures_with_info(comments.pictures()));
    }
    Ok(out)
}

pub(super) fn read_pictures_ogg<R: std::io::Read + std::io::Seek>(
    reader: &mut R,
    is_opus: bool,
) -> Result<Vec<PictureSpec>, Refusal> {
    use lofty::file::AudioFile as _;
    use lofty::ogg::OggPictureStorage as _;
    let options = lofty::config::ParseOptions::new().read_properties(false);
    if is_opus {
        let file = lofty::ogg::OpusFile::read_from(reader, options).map_err(picture_read_failed)?;
        Ok(pictures_with_info(file.vorbis_comments().pictures()))
    } else {
        let file =
            lofty::ogg::VorbisFile::read_from(reader, options).map_err(picture_read_failed)?;
        Ok(pictures_with_info(file.vorbis_comments().pictures()))
    }
}

pub(super) fn read_pictures_mp3<R: std::io::Read + std::io::Seek>(
    reader: &mut R,
    tag_at_start: bool,
    head: &[u8],
) -> Result<Vec<PictureSpec>, Refusal> {
    let options = lofty::config::ParseOptions::new().read_properties(false);
    // The format is known, as it is to the save's own read from the
    // path; guessing it from the bytes fails on an MP3 whose ID3v2
    // tag is followed by padding outside its size. The save still
    // checks the type from the bytes, with its own window, so a
    // file that check would not recognise is unreadable here.
    let guessed = lofty::probe::Probe::new(&mut *reader)
        .options(save_parse_options(tag_at_start, head))
        .guess_file_type()
        .map_err(picture_read_failed)?
        .file_type();
    if guessed != Some(lofty::file::FileType::Mpeg) {
        return Err(Refusal::SaveFailed {
            reason: "pictures unreadable: the save would not recognise the file as an MP3"
                .to_owned(),
        });
    }
    reader
        .seek(std::io::SeekFrom::Start(0))
        .map_err(picture_read_failed)?;
    let tagged = lofty::probe::Probe::with_file_type(reader, lofty::file::FileType::Mpeg)
        .options(options)
        .read()
        .map_err(picture_read_failed)?;
    Ok(tagged
        .tag(TagType::Id3v2)
        .map(|tag| {
            tag.pictures()
                .iter()
                .map(|picture| picture_spec(picture, None))
                .collect()
        })
        .unwrap_or_default())
}

pub(super) fn read_pictures_mp4<R: std::io::Read + std::io::Seek>(
    reader: &mut R,
) -> Result<Vec<PictureSpec>, Refusal> {
    let options = lofty::config::ParseOptions::new().read_properties(false);
    let tagged = lofty::probe::Probe::with_file_type(reader, lofty::file::FileType::Mp4)
        .options(options)
        .read()
        .map_err(picture_read_failed)?;
    let mut out: Vec<PictureSpec> = tagged
        .tag(TagType::Mp4Ilst)
        .map(|tag| {
            tag.pictures()
                .iter()
                .map(|picture| picture_spec(picture, None))
                .collect()
        })
        .unwrap_or_default();
    // MP4 stores no picture type; the first `covr` is the front
    // cover by convention (iTunes, Picard).
    for (index, picture) in out.iter_mut().enumerate() {
        picture.kind = if index == 0 { 3 } else { 0 };
    }
    Ok(out)
}

/// File each field read into the document.
pub(super) fn collect_reads(document: &mut FieldDocument, reads: Vec<(TagField, FieldRead)>) {
    for (field, read) in reads {
        match read {
            FieldRead::Absent => {}
            FieldRead::Values(values) => {
                document.values.insert(field, values);
            }
            FieldRead::Opaque => {
                document.opaque.insert(field);
            }
        }
    }
}

/// The writable fields a file carries as text (see [`read_document`]).
pub fn read_fields(at: TrackFile<'_>) -> Result<BTreeMap<TagField, Vec<String>>, TagsError> {
    Ok(read_document(at)?.values)
}

/// What a file holds for one field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FieldRead {
    Absent,
    Values(Vec<String>),
    /// Present, but not as text this code can write back unchanged.
    Opaque,
}

pub(super) fn values_or_absent(values: Vec<String>) -> FieldRead {
    if values.is_empty() {
        FieldRead::Absent
    } else {
        FieldRead::Values(values)
    }
}
