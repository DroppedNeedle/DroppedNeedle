//! Vorbis comments (FLAC, Ogg, Opus) as a [`TagFormat`]: the raw
//! inventory, field reads, the keys a write updates, the save, and the
//! post-save verify.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use lofty::config::WriteOptions;
use lofty::file::{TaggedFile, TaggedFileExt as _};
use lofty::ogg::tag::VorbisComments;
use lofty::tag::{TagExt as _, TagType};

use super::document::{FieldDocument, FieldRead, collect_reads};
use super::edit::{foreign, resolve_edits, supersede};
use super::kept::{PicturesPlan, TagsKept};
use super::{
    PictureSpec, Refusal, TagEdit, TagFormat, io_error, lofty_picture, lofty_save_error, mismatch,
    refused, save_failed,
};
use crate::tags::fields::TagField;
use crate::tags::{AudioFormat, TagsError};

/// The Vorbis comment of a FLAC, Ogg or Opus file.
pub(super) struct Vorbis;

/// Why a FLAC file whose earlier comment block holds a tag the last one
/// lacks is not saved: the save writes the last block alone.
const TWO_BLOCKS_REFUSAL: &str = "This file has more than one tag block, and saving it would \
     lose tags only an earlier one holds.";

/// One edit at its home in a Vorbis comment: every value of one key (no
/// values removes it). Keys match without case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VorbisEdit {
    key: String,
    values: Vec<String>,
}

impl TagFormat for Vorbis {
    type Truth = VorbisTruth;
    type Edit = VorbisEdit;

    /// An empty comment holds nothing and lofty drops it on save, so it
    /// reads as absent: reads, saves, their verify and an undo's replay
    /// all see the tag without it.
    fn parse(format: AudioFormat, bytes: &[u8]) -> Result<Option<VorbisTruth>, Refusal> {
        Ok(parse_vorbis_truth(format, bytes)?.map(without_empty_values))
    }

    fn list(truth: VorbisTruth, document: &mut FieldDocument) -> Result<(), Refusal> {
        document.spellings = vorbis_spellings(&truth);
        document.native = vorbis_native(&truth);
        let reads = TagField::ALL
            .into_iter()
            .map(|field| (field, vorbis_read(&truth, field)))
            .collect();
        collect_reads(document, reads);
        Ok(())
    }

    fn prepare(truth: VorbisTruth) -> Result<VorbisTruth, Refusal> {
        if let Some((upper, variants)) = mixed_spelling(&truth) {
            return Err(Refusal::NoByteInventory {
                detail: format!("comment key '{upper}' has mixed spellings {variants:?}"),
            });
        }
        if truth.earlier_block_lost {
            return Err(Refusal::NoByteInventory {
                detail: TWO_BLOCKS_REFUSAL.to_owned(),
            });
        }
        if truth.non_utf8_vendor.is_some() {
            return Err(Refusal::NoByteInventory {
                detail: "vendor is not UTF-8".to_owned(),
            });
        }
        Ok(truth)
    }

    fn check_edits(
        truth: Option<&VorbisTruth>,
        edits: &[VorbisEdit],
        _pictures_edited: bool,
    ) -> Result<(), Refusal> {
        let Some(truth) = truth else {
            return Ok(());
        };
        for (key, _) in &truth.non_utf8 {
            if !edits.iter().any(|edit| edit.key.eq_ignore_ascii_case(key)) {
                return Err(Refusal::NoByteInventory {
                    detail: format!("comment '{key}' is not UTF-8"),
                });
            }
        }
        Ok(())
    }

    /// Every item is listed or owned by a field, so nothing is left
    /// alone; a comment the save would refuse is named instead.
    fn kept(truth: VorbisTruth, pictures: PicturesPlan) -> Result<TagsKept, Refusal> {
        Self::kept_for_edits(truth, pictures, &[])
    }

    /// lofty's `insert_picture` keeps one picture of type 1 or 2 (the file
    /// icons), so writing a list holding two would lose one, and undo
    /// could not put both back. A save that leaves pictures alone keeps
    /// them.
    fn pictures_refusal(held: &[PictureSpec]) -> Option<String> {
        [(1, "file icon"), (2, "other file icon")]
            .into_iter()
            .find(|(kind, _)| held.iter().filter(|picture| picture.kind == *kind).count() > 1)
            .map(|(_, name)| {
                format!(
                    "The file holds two {name} pictures where the tag writer keeps only one, so saving its art would lose one."
                )
            })
    }

    fn resolve_fields(
        truth: Option<&VorbisTruth>,
        edits: &[TagEdit],
    ) -> Result<Vec<VorbisEdit>, Refusal> {
        let mut resolved: Vec<VorbisEdit> = Vec::new();
        for edit in edits {
            if let Some(key) = edit.spelling {
                supersede::<Self>(
                    &mut resolved,
                    VorbisEdit {
                        key: key.to_owned(),
                        values: edit.values.clone(),
                    },
                );
                continue;
            }
            for key in vorbis_write_keys(edit.field, truth) {
                supersede::<Self>(
                    &mut resolved,
                    VorbisEdit {
                        key: key.to_owned(),
                        values: edit.values.clone(),
                    },
                );
            }
        }
        Ok(resolved)
    }

    fn resolve_native(
        truth: Option<&VorbisTruth>,
        key: &str,
        values: &[String],
        _resolved: &[VorbisEdit],
    ) -> Result<VorbisEdit, Refusal> {
        let rest = match key.split_once(':') {
            Some(("vorbis", rest)) if valid_vorbis_key(rest) => rest,
            _ => return Err(foreign(key)),
        };
        // Spellings are matched without case on write, so a key the file
        // also spells another way is refused rather than touched.
        let blocked = truth.is_some_and(|truth| {
            truth_keys(truth).any(|held| held.eq_ignore_ascii_case(rest) && held != rest)
        });
        if blocked {
            return Err(Refusal::NoByteInventory {
                detail: format!("tag '{key}' is spelled more than one way"),
            });
        }
        Ok(VorbisEdit {
            key: rest.to_owned(),
            values: values.to_vec(),
        })
    }

    fn same_target(a: &VorbisEdit, b: &VorbisEdit) -> bool {
        a.key.eq_ignore_ascii_case(&b.key)
    }

    fn apply(
        truth: Option<&VorbisTruth>,
        tagged: &TaggedFile,
        edits: &[VorbisEdit],
        pictures: Option<&[PictureSpec]>,
        temp: &Path,
    ) -> Result<(), TagsError> {
        let mut native = tagged
            .tag(TagType::VorbisComments)
            .cloned()
            .map(VorbisComments::from)
            .unwrap_or_default();
        // Empty every pair (pictures stay in the pictures vec), then push
        // the raw truth in file order, minus the edited keys, so unknown
        // fields the generic round-trip dropped come back, then the
        // edits. Nothing is removed after a push: removal reorders what
        // is left.
        let keys: Vec<String> = native.items().map(|(key, _)| key.to_owned()).collect();
        for key in &keys {
            native.remove(key).for_each(drop);
        }
        if let Some(truth) = truth {
            for (key, value) in &truth.pairs {
                let replaced = edits.iter().any(|edit| edit.key.eq_ignore_ascii_case(key));
                if !is_picture_field(key) && !replaced {
                    native.push(key.clone(), value.clone());
                }
            }
            native.set_vendor(truth.vendor.clone());
        }
        for edit in edits {
            for value in &edit.values {
                native.push(edit.key.clone(), value.clone());
            }
        }
        if let Some(pictures) = pictures {
            use lofty::ogg::OggPictureStorage as _;
            native.remove_pictures();
            for spec in pictures {
                let info = spec.info.map(|[width, height, color_depth, num_colors]| {
                    lofty::picture::PictureInformation {
                        width,
                        height,
                        color_depth,
                        num_colors,
                    }
                });
                native
                    .insert_picture(lofty_picture(spec), info)
                    .map_err(|error| refused(temp, save_failed(error)))?;
            }
        }
        if matches!(
            tagged.file_type(),
            lofty::file::FileType::Opus | lofty::file::FileType::Vorbis
        ) {
            // Save through an open file so lofty sniffs the actual Ogg codec
            // (`OpusHead` vs Vorbis) rather than trusting the `.ogg` extension.
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(temp)
                .map_err(|source| io_error(temp, source))?;
            native
                .save_to(&mut file, WriteOptions::new())
                .map_err(|error| lofty_save_error(temp, error))
        } else {
            native
                .save_to_path(temp, WriteOptions::new())
                .map_err(|error| lofty_save_error(temp, error))
        }
    }

    fn verify(
        before: Option<&VorbisTruth>,
        after: Option<&VorbisTruth>,
        edits: &[VorbisEdit],
        _pictures_edited: bool,
    ) -> Result<(), Refusal> {
        verify_vorbis(before.is_some(), before, after, edits)
    }
}

impl Vorbis {
    /// What a save applying `edits` and `pictures` can keep of `truth`.
    pub(super) fn kept_for_edits(
        truth: VorbisTruth,
        _pictures: PicturesPlan,
        edits: &[TagEdit],
    ) -> Result<TagsKept, Refusal> {
        if let Some((upper, variants)) = mixed_spelling(&truth) {
            return Ok(TagsKept::refused(format!(
                "The file spells its {upper} tag more than one way ({}), so saving its tags would merge them.",
                variants.join(", ")
            )));
        }
        if truth.earlier_block_lost {
            return Ok(TagsKept::refused(TWO_BLOCKS_REFUSAL.to_owned()));
        }
        if truth.non_utf8_vendor.is_some() {
            return Ok(TagsKept::refused(
                "The file's vendor tag is not valid UTF-8, so saving its tags would lose it."
                    .to_owned(),
            ));
        }
        if !truth.non_utf8.is_empty() {
            let resolved = resolve_edits::<Self>(Some(&truth), edits)?;
            for (key, _) in &truth.non_utf8 {
                if !resolved
                    .iter()
                    .any(|edit| edit.key.eq_ignore_ascii_case(key))
                {
                    return Ok(TagsKept::refused(format!(
                        "The file's {key} tag is not valid UTF-8, so saving other tags would lose it."
                    )));
                }
            }
        }
        Ok(TagsKept::default())
    }
}

/// Every key present in `truth`, across valid UTF-8 and non-UTF-8 comments.
fn truth_keys(truth: &VorbisTruth) -> impl Iterator<Item = &str> {
    truth
        .pairs
        .iter()
        .map(|(k, _)| k.as_str())
        .chain(truth.non_utf8.iter().map(|(k, _)| k.as_str()))
}

/// The tag without its empty comments (`LYRICS=`, `BAND=`), which lofty
/// drops on save.
pub(super) fn without_empty_values(mut truth: VorbisTruth) -> VorbisTruth {
    truth.pairs.retain(|(_, value)| !value.is_empty());
    truth
}

/// The first key spelled more than one way (`title` plus `TITLE`), with
/// its spellings: it cannot be edited without merging them. Repeated
/// keys with one spelling are ordinary multi-values.
fn mixed_spelling(truth: &VorbisTruth) -> Option<(String, Vec<String>)> {
    let mut spellings: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for key in truth_keys(truth) {
        let entry = spellings.entry(key.to_ascii_uppercase()).or_default();
        if !entry.iter().any(|known| known == key) {
            entry.push(key.to_owned());
        }
    }
    spellings
        .into_iter()
        .find(|(_, variants)| variants.len() > 1)
}

/// Vorbis comments no writable field owns (pictures excluded). A key
/// the file spells more than one way is not listed: an edit of one
/// spelling would touch the others.
fn vorbis_native(truth: &VorbisTruth) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut unlisted: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut spelling: BTreeMap<String, &str> = BTreeMap::new();
    for (key, value) in &truth.pairs {
        let owned = TagField::ALL.into_iter().any(|field| {
            field
                .vorbis_keys()
                .iter()
                .any(|known| known.eq_ignore_ascii_case(key))
        });
        if owned || is_picture_field(key) {
            continue;
        }
        let folded = key.to_ascii_uppercase();
        if *spelling.entry(folded.clone()).or_insert(key.as_str()) != key.as_str() {
            unlisted.insert(folded);
            continue;
        }
        out.entry(format!("vorbis:{key}"))
            .or_default()
            .push(value.clone());
    }
    out.retain(|key, _| !unlisted.contains(&key["vorbis:".len()..].to_ascii_uppercase()));
    out
}

// ---------------------------------------------------------------------------
// Vorbis raw inventory: the comment payload lofty will not show us.
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(super) struct VorbisTruth {
    pub(super) vendor: String,
    pub(super) pairs: Vec<(String, String)>,
    /// Comments with valid ASCII Vorbis keys whose raw value bytes are not UTF-8.
    pub(super) non_utf8: Vec<(String, Vec<u8>)>,
    /// Raw vendor bytes when the vendor string itself is not UTF-8.
    pub(super) non_utf8_vendor: Option<Vec<u8>>,
    /// A FLAC stream holds an earlier comment block with a tag this one
    /// lacks (or one that does not read), which a save would drop.
    pub(super) earlier_block_lost: bool,
}

/// True when `bytes` holds a structurally valid Vorbis comment with non-UTF-8
/// comment value or vendor bytes (so non-import edits can capture raw-header Undo).
pub(crate) fn file_has_non_utf8_vorbis(format: AudioFormat, bytes: &[u8]) -> bool {
    parse_vorbis_truth(format, bytes).is_ok_and(|truth| {
        truth.is_some_and(|truth| truth.non_utf8_vendor.is_some() || !truth.non_utf8.is_empty())
    })
}

/// Vorbis field rule, mirroring lofty's own check: ASCII 0x20-0x7D
/// except `=`, case-insensitive.
pub(super) fn valid_vorbis_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|byte| (0x20..=0x7D).contains(&byte) && byte != 0x3D)
}

/// Picture fields ride the pictures path, never the pairs path, so they
/// are neither pushed nor compared as pairs.
fn is_picture_field(key: &str) -> bool {
    key.eq_ignore_ascii_case("METADATA_BLOCK_PICTURE") || key.eq_ignore_ascii_case("COVERART")
}

fn parse_vorbis_truth(format: AudioFormat, bytes: &[u8]) -> Result<Option<VorbisTruth>, Refusal> {
    let no_inventory = |detail: String| Refusal::NoByteInventory { detail };
    let (payload, earlier) = match format {
        AudioFormat::Flac => {
            let mut blocks = flac_comment_blocks(bytes).map_err(no_inventory)?;
            (blocks.pop(), blocks)
        }
        AudioFormat::Ogg | AudioFormat::Opus => {
            (ogg_comment_packet(bytes).map_err(no_inventory)?, Vec::new())
        }
        _ => {
            return Err(no_inventory("not a Vorbis container".to_owned()));
        }
    };
    let Some(payload) = payload else {
        return Ok(None);
    };
    let mut truth = parse_vorbis_payload(&payload).map_err(no_inventory)?;
    truth.earlier_block_lost = earlier
        .iter()
        .any(|block| !block_kept_in(block, &truth.pairs));
    Ok(Some(truth))
}

/// Whether every non-empty pair of an earlier comment block is also in
/// the last block's `pairs`, its key matched without case. A block that
/// does not read or holds non-UTF-8 bytes is not.
fn block_kept_in(block: &[u8], pairs: &[(String, String)]) -> bool {
    parse_vorbis_payload(block).is_ok_and(|earlier| {
        earlier.non_utf8_vendor.is_none()
            && earlier.non_utf8.is_empty()
            && earlier
                .pairs
                .iter()
                .filter(|(_, value)| !value.is_empty())
                .all(|(key, value)| {
                    pairs.iter().any(|(held, held_value)| {
                        held.eq_ignore_ascii_case(key) && held_value == value
                    })
                })
    })
}

/// The FLAC stream's Vorbis comment blocks, in file order. A stream may
/// carry only one; one with more is read as lofty reads and writes it:
/// the last block is the tag, and a save writes it back as the only one.
fn flac_comment_blocks(bytes: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut comments = Vec::new();
    flac_metadata(bytes, |kind, block| {
        if kind == 4 {
            comments.push(block.to_vec());
        }
    })?;
    Ok(comments)
}

/// Where a FLAC stream and its audio start: `(stream, audio_start)`,
/// where `bytes[..stream]` is any leading ID3v2 tag before `fLaC` and
/// `bytes[audio_start..]` is everything after the last metadata block.
pub(super) fn flac_regions(bytes: &[u8]) -> Result<(usize, usize), String> {
    flac_metadata(bytes, |_, _| {})
}

/// Walk a FLAC stream's metadata blocks, handing each block's type and
/// body to `block`, and return `(stream, audio_start)`: where `fLaC`
/// begins (after any leading ID3v2 tag) and the offset just past the
/// last metadata block.
fn flac_metadata(bytes: &[u8], mut block: impl FnMut(u8, &[u8])) -> Result<(usize, usize), String> {
    // Some taggers write an ID3v2 tag in front of the FLAC stream.
    // libFLAC and ffmpeg read the stream after it, so the walk starts
    // there.
    let stream = super::id3_bytes::id3v2_end(bytes).map_err(|refusal| match refusal {
        Refusal::NoByteInventory { detail } => detail,
        other => other.to_string(),
    })?;
    if !bytes
        .get(stream..)
        .is_some_and(|rest| rest.starts_with(b"fLaC"))
    {
        return Err("not a FLAC stream".to_owned());
    }
    let mut offset = stream + 4;
    loop {
        if offset + 4 > bytes.len() {
            return Err("FLAC metadata ends mid-block".to_owned());
        }
        let header = bytes[offset];
        let len = u32::from_be_bytes([0, bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
            as usize;
        if offset + 4 + len > bytes.len() {
            return Err("FLAC block overruns the file".to_owned());
        }
        block(header & 0x7F, &bytes[offset + 4..offset + 4 + len]);
        offset += 4 + len;
        if header & 0x80 != 0 {
            return Ok((stream, offset));
        }
    }
}

/// True when the first OGG stream's identification packet starts with `OpusHead`.
pub(super) fn ogg_is_opus(bytes: &[u8]) -> Result<bool, String> {
    let mut is_opus = false;
    ogg_packets(bytes, |stream, index, data| {
        if stream == 0 && index == 0 {
            is_opus = data.starts_with(b"OpusHead");
        }
        false
    })?;
    Ok(is_opus)
}

/// The comment packet (index 1) of the first OGG stream.
///
/// Sniffs the packet's own magic prefix (`OpusTags` vs `\x03vorbis`) rather
/// than relying on the extension, since `.ogg` containers can carry Opus
/// streams as well as Vorbis.
pub(super) fn ogg_comment_packet(bytes: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut comment = None;
    ogg_packets(bytes, |stream, index, data| {
        if stream == 0 && index == 1 {
            comment = Some(data);
        }
        stream == 0 && index < 1
    })?;
    let Some(packet) = comment else {
        return Err("comment packet missing".to_owned());
    };
    let magic_len = if packet.starts_with(b"OpusTags") {
        8
    } else if packet.starts_with(b"\x03vorbis") {
        7
    } else {
        return Err("second OGG packet is neither OpusTags nor Vorbis comments".to_owned());
    };
    Ok(Some(packet[magic_len..].to_vec()))
}

/// Walk OGG pages and hand out the first stream's packets, then each
/// chained stream's, in order, as (stream, index in it, packet), until
/// `packet` returns false. A stream that ends mid-packet hands out what
/// it has. Pages of another multiplexed stream are skipped; one
/// beginning before the first stream's comment packet is refused, and so
/// are bytes after the last whole page, which a save drops.
pub(super) fn ogg_packets(
    bytes: &[u8],
    mut packet: impl FnMut(usize, usize, Vec<u8>) -> bool,
) -> Result<(), String> {
    let mut offset = 0;
    let mut serial: Option<u32> = None;
    let mut assembly: Vec<u8> = Vec::new();
    let mut stream = 0;
    let mut index = 0;
    let mut hand_out = |stream: usize, index: &mut usize, data: Vec<u8>| {
        let more = packet(stream, *index, data);
        *index += 1;
        more
    };
    while offset < bytes.len() {
        let headers_read = stream > 0 || index >= 2;
        if offset + 27 > bytes.len() || &bytes[offset..offset + 4] != b"OggS" {
            return Err(if headers_read {
                "bytes after the last OGG page".to_owned()
            } else {
                "broken OGG page header".to_owned()
            });
        }
        if bytes[offset + 4] != 0 {
            return Err("unsupported OGG version".to_owned());
        }
        let page_serial = u32::from_le_bytes(
            bytes[offset + 14..offset + 18]
                .try_into()
                .map_err(|_| "broken OGG page".to_owned())?,
        );
        let is_bos = bytes[offset + 5] & 0x02 != 0;
        let segments = bytes[offset + 26] as usize;
        if offset + 27 + segments > bytes.len() {
            return Err("broken OGG page".to_owned());
        }
        let table = &bytes[offset + 27..offset + 27 + segments];
        match serial {
            None => serial = Some(page_serial),
            Some(current) if current == page_serial => {}
            Some(_) if is_bos && headers_read => {
                // A chained stream: the one before it has ended.
                if !assembly.is_empty()
                    && !hand_out(stream, &mut index, std::mem::take(&mut assembly))
                {
                    return Ok(());
                }
                serial = Some(page_serial);
                stream += 1;
                index = 0;
            }
            Some(_) if is_bos => {
                return Err("multiplexed OGG streams cannot be inventoried".to_owned());
            }
            Some(_) => {
                // Another multiplexed stream; skip its pages.
                let data: usize = table.iter().map(|segment| *segment as usize).sum();
                offset += 27 + segments + data;
                if offset > bytes.len() {
                    return Err("broken OGG page".to_owned());
                }
                continue;
            }
        }
        let mut data_at = offset + 27 + segments;
        for segment in table {
            let len = *segment as usize;
            if data_at + len > bytes.len() {
                return Err("broken OGG page".to_owned());
            }
            assembly.extend_from_slice(&bytes[data_at..data_at + len]);
            data_at += len;
            if len < 255 && !hand_out(stream, &mut index, std::mem::take(&mut assembly)) {
                return Ok(());
            }
        }
        offset = data_at;
    }
    if !assembly.is_empty() {
        hand_out(stream, &mut index, assembly);
    }
    Ok(())
}

/// Decode valid UTF-8 unchanged; otherwise map bytes through WHATWG
/// Windows-1252 (`0x80..=0x9F` table, 1:1 Unicode code point elsewhere).
pub(super) fn decode_legacy_vorbis_bytes(bytes: &[u8]) -> String {
    const WIN1252_80_9F: [char; 32] = [
        '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}',
        '\u{017D}', '\u{008F}', '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
    ];
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        let ch = if (0x80..=0x9F).contains(&byte) {
            WIN1252_80_9F[usize::from(byte - 0x80)]
        } else {
            char::from(byte)
        };
        out.push(ch);
    }
    out
}

pub(super) fn encode_vorbis_comment_block(
    vendor: &str,
    pairs: &[(String, String)],
) -> Result<Vec<u8>, String> {
    let vendor_bytes = vendor.as_bytes();
    let vendor_len = u32::try_from(vendor_bytes.len())
        .map_err(|_| "Vorbis vendor string too long".to_owned())?;
    let count = u32::try_from(pairs.len()).map_err(|_| "too many Vorbis comments".to_owned())?;
    let mut out = Vec::new();
    out.extend_from_slice(&vendor_len.to_le_bytes());
    out.extend_from_slice(vendor_bytes);
    out.extend_from_slice(&count.to_le_bytes());
    for (key, value) in pairs {
        let entry = format!("{key}={value}");
        let entry_len =
            u32::try_from(entry.len()).map_err(|_| "Vorbis comment too long".to_owned())?;
        out.extend_from_slice(&entry_len.to_le_bytes());
        out.extend_from_slice(entry.as_bytes());
    }
    Ok(out)
}

pub(super) fn parse_vorbis_payload(payload: &[u8]) -> Result<VorbisTruth, String> {
    parse_vorbis_payload_inner(payload, false)
}

pub(super) fn parse_vorbis_payload_healed(payload: &[u8]) -> Result<VorbisTruth, String> {
    parse_vorbis_payload_inner(payload, true)
}

/// True only when `payload` parses structurally and carries non-UTF-8 vendor
/// or comment value bytes (returns `false` on structurally corrupt blocks).
pub(super) fn payload_has_non_utf8(payload: &[u8]) -> bool {
    parse_vorbis_payload(payload)
        .is_ok_and(|truth| truth.non_utf8_vendor.is_some() || !truth.non_utf8.is_empty())
}

fn parse_vorbis_payload_inner(payload: &[u8], heal: bool) -> Result<VorbisTruth, String> {
    let mut cursor = 0;
    let take = |cursor: &mut usize, len: usize| -> Result<&[u8], String> {
        if *cursor + len > payload.len() {
            return Err("comment payload ends mid-field".to_owned());
        }
        let slice = &payload[*cursor..*cursor + len];
        *cursor += len;
        Ok(slice)
    };
    let take_u32 = |cursor: &mut usize| -> Result<usize, String> {
        Ok(u32::from_le_bytes(
            take(cursor, 4)?
                .try_into()
                .map_err(|_| "unreachable".to_owned())?,
        ) as usize)
    };
    let vendor_len = take_u32(&mut cursor)?;
    let raw_vendor = take(&mut cursor, vendor_len)?;
    let (vendor, non_utf8_vendor) = match std::str::from_utf8(raw_vendor) {
        Ok(text) => (text.to_owned(), None),
        Err(_) if heal => (decode_legacy_vorbis_bytes(raw_vendor), None),
        Err(_) => (String::new(), Some(raw_vendor.to_vec())),
    };
    let count = take_u32(&mut cursor)?;
    if count > 4096 {
        return Err("absurd comment count".to_owned());
    }
    let mut pairs = Vec::with_capacity(count.min(512));
    let mut non_utf8 = Vec::new();
    for _ in 0..count {
        let len = take_u32(&mut cursor)?;
        let raw_entry = take(&mut cursor, len)?;
        let Some(eq) = raw_entry.iter().position(|&byte| byte == b'=') else {
            return Err("comment without '=' cannot be inventoried".to_owned());
        };
        let key = std::str::from_utf8(&raw_entry[..eq])
            .map_err(|_| "comment key is not UTF-8".to_owned())?;
        if !valid_vorbis_key(key) {
            return Err(format!("invalid comment key '{key}'"));
        }
        let raw_value = &raw_entry[eq + 1..];
        match std::str::from_utf8(raw_value) {
            Ok(value) => pairs.push((key.to_owned(), value.to_owned())),
            Err(_) if heal => pairs.push((key.to_owned(), decode_legacy_vorbis_bytes(raw_value))),
            Err(_) => non_utf8.push((key.to_owned(), raw_value.to_vec())),
        }
    }
    // A framing bit plus zero padding may follow Vorbis comments
    // (mutagen pads OGG comment packets); anything else is garbage.
    let mut rest = &payload[cursor..];
    if rest.first() == Some(&1) {
        rest = &rest[1..];
    }
    if !rest.iter().all(|byte| *byte == 0) {
        return Err("trailing bytes after comments".to_owned());
    }
    Ok(VorbisTruth {
        vendor,
        pairs,
        non_utf8,
        non_utf8_vendor,
        earlier_block_lost: false,
    })
}

/// Copy stream-0 audio pages (renumbering sequence numbers by `delta` and
/// recomputing CRC-32) and copy any chained logical streams verbatim.
pub(super) fn copy_ogg_audio_pages<W: Write>(
    bytes: &[u8],
    audio_pages_start: usize,
    ogg_end: usize,
    stream0_serial: u32,
    delta: u32,
    out: &mut W,
) -> Result<(), String> {
    let mut offset = audio_pages_start;
    let mut in_stream0 = true;
    let mut scratch = Vec::new();
    while offset < ogg_end {
        if offset + 27 > ogg_end || &bytes[offset..offset + 4] != b"OggS" {
            return Err("corrupt Ogg page during rewrite".to_owned());
        }
        let header_type = bytes[offset + 5];
        let serial = u32::from_le_bytes([
            bytes[offset + 14],
            bytes[offset + 15],
            bytes[offset + 16],
            bytes[offset + 17],
        ]);
        let seg_count = bytes[offset + 26] as usize;
        let seg_end = offset + 27 + seg_count;
        if seg_end > ogg_end {
            return Err("truncated Ogg segment table".to_owned());
        }
        let body_len: usize = bytes[offset + 27..seg_end]
            .iter()
            .map(|&l| usize::from(l))
            .sum();
        let page_end = seg_end + body_len;
        if page_end > ogg_end {
            return Err("truncated Ogg page during rewrite".to_owned());
        }
        if header_type & 0x02 != 0 {
            // A chained logical stream started; leave it and everything after verbatim.
            in_stream0 = false;
        }
        let page = &bytes[offset..page_end];
        if in_stream0 && serial == stream0_serial && delta != 0 {
            scratch.clear();
            scratch.extend_from_slice(page);
            let cur_seq = u32::from_le_bytes([scratch[18], scratch[19], scratch[20], scratch[21]]);
            let new_seq = cur_seq.wrapping_add(delta);
            scratch[18..22].copy_from_slice(&new_seq.to_le_bytes());
            let crc = super::raw_header::ogg_page_crc32(&scratch);
            scratch[22..26].copy_from_slice(&crc.to_le_bytes());
            out.write_all(&scratch)
                .map_err(|error| format!("Ogg rewrite failed: {error}"))?;
        } else {
            out.write_all(page)
                .map_err(|error| format!("Ogg rewrite failed: {error}"))?;
        }
        offset = page_end;
    }
    Ok(())
}

fn write_ogg_packet_pages(
    out: &mut Vec<u8>,
    serial: u32,
    seqno: &mut u32,
    is_bos: bool,
    is_eos: bool,
    packet: &[u8],
) {
    let mut segments = Vec::with_capacity(packet.len() / 255 + 1);
    let mut rem = packet.len();
    while rem >= 255 {
        segments.push(255u8);
        rem -= 255;
    }
    segments.push(rem as u8);
    let chunks: Vec<&[u8]> = segments.chunks(255).collect();
    let mut data_offset = 0usize;
    for (chunk_idx, table) in chunks.iter().enumerate() {
        let is_first = chunk_idx == 0;
        let is_last = chunk_idx + 1 == chunks.len();
        let mut header_type = 0u8;
        if is_first && is_bos {
            header_type |= 0x02;
        }
        if !is_first {
            header_type |= 0x01;
        }
        if is_last && is_eos {
            header_type |= 0x04;
        }
        let granule: u64 = if is_last { 0 } else { u64::MAX };
        let body_len: usize = table.iter().map(|&s| usize::from(s)).sum();
        let page_start = out.len();
        out.extend_from_slice(b"OggS");
        out.push(0);
        out.push(header_type);
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&serial.to_le_bytes());
        out.extend_from_slice(&seqno.to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.push(table.len() as u8);
        out.extend_from_slice(table);
        out.extend_from_slice(&packet[data_offset..data_offset + body_len]);
        let crc = super::raw_header::ogg_page_crc32(&out[page_start..]);
        out[page_start + 22..page_start + 26].copy_from_slice(&crc.to_le_bytes());
        *seqno = seqno.wrapping_add(1);
        data_offset += body_len;
    }
}

/// Pure byte-level rewrite of stream 0's comment packet (`OpusTags` or
/// `\x03vorbis`) with Windows-1252 healing, keeping packet 0, any Vorbis
/// setup packet, embedded pictures, and chained logical streams untouched.
pub(super) fn rewrite_ogg_comment_packet(
    bytes: &[u8],
    audio_pages_start: usize,
    stream0_serial: u32,
    orig_next_seqno: u32,
) -> Result<Vec<u8>, String> {
    let mut header_had_eos = false;
    let mut scan = 0usize;
    while scan < audio_pages_start {
        if scan + 27 > audio_pages_start || &bytes[scan..scan + 4] != b"OggS" {
            return Err("broken Ogg header page".to_owned());
        }
        let segs = bytes[scan + 26] as usize;
        let seg_end = scan + 27 + segs;
        if seg_end > audio_pages_start {
            return Err("truncated Ogg header segment table".to_owned());
        }
        let body_len: usize = bytes[scan + 27..seg_end]
            .iter()
            .map(|&s| usize::from(s))
            .sum();
        let page_end = seg_end + body_len;
        if page_end > audio_pages_start {
            return Err("truncated Ogg header page body".to_owned());
        }
        header_had_eos = bytes[scan + 5] & 0x04 != 0;
        scan = page_end;
    }

    let mut packet0 = None;
    let mut packet1 = None;
    let mut packet2 = None;
    ogg_packets(&bytes[..audio_pages_start], |stream, index, data| {
        if stream != 0 {
            return false;
        }
        match index {
            0 => packet0 = Some(data),
            1 => packet1 = Some(data),
            2 => {
                packet2 = Some(data);
                return false;
            }
            _ => return false,
        }
        true
    })?;
    let packet0 = packet0.ok_or_else(|| "Ogg identification packet missing".to_owned())?;
    let packet1 = packet1.ok_or_else(|| "comment packet missing".to_owned())?;
    let (is_opus, magic): (bool, &[u8]) = if packet0.starts_with(b"OpusHead") {
        if !packet1.starts_with(b"OpusTags") {
            return Err("second Opus packet is not OpusTags".to_owned());
        }
        (true, b"OpusTags")
    } else if packet0.starts_with(b"\x01vorbis") {
        if !packet1.starts_with(b"\x03vorbis") {
            return Err("second Vorbis packet is not comments".to_owned());
        }
        (false, b"\x03vorbis")
    } else {
        return Err("Ogg stream 0 is neither Opus nor Vorbis".to_owned());
    };
    let mut healed = parse_vorbis_payload_healed(&packet1[magic.len()..])?;
    healed.pairs.retain(|(_, value)| !value.is_empty());
    let mut new_packet1 = Vec::with_capacity(packet1.len());
    new_packet1.extend_from_slice(magic);
    new_packet1.extend_from_slice(&encode_vorbis_comment_block(&healed.vendor, &healed.pairs)?);
    if !is_opus {
        new_packet1.push(0x01);
    }

    let mut out = Vec::with_capacity(bytes.len() + 64);
    let mut seqno = 0u32;
    write_ogg_packet_pages(&mut out, stream0_serial, &mut seqno, true, false, &packet0);
    write_ogg_packet_pages(
        &mut out,
        stream0_serial,
        &mut seqno,
        false,
        is_opus && header_had_eos,
        &new_packet1,
    );
    if !is_opus {
        let setup = packet2.ok_or_else(|| "Vorbis setup packet missing".to_owned())?;
        write_ogg_packet_pages(
            &mut out,
            stream0_serial,
            &mut seqno,
            false,
            header_had_eos,
            &setup,
        );
    }
    let delta = seqno.wrapping_sub(orig_next_seqno);
    copy_ogg_audio_pages(
        bytes,
        audio_pages_start,
        bytes.len(),
        stream0_serial,
        delta,
        &mut out,
    )?;
    Ok(out)
}

fn vorbis_present(truth: Option<&VorbisTruth>, key: &str) -> bool {
    truth.is_some_and(|truth| truth_keys(truth).any(|name| name.eq_ignore_ascii_case(key)))
}

/// The Vorbis keys a write of `field` updates: every spelling the file
/// already uses, or Picard's when it uses none.
fn vorbis_write_keys(field: TagField, truth: Option<&VorbisTruth>) -> Vec<&'static str> {
    let keys = field.vorbis_keys();
    let present: Vec<&'static str> = keys
        .iter()
        .copied()
        .filter(|key| vorbis_present(truth, key))
        .collect();
    if present.is_empty() {
        keys[..1].to_vec()
    } else {
        present
    }
}

/// A field's values as the file's Vorbis comment holds them (Picard's
/// spelling first when the file uses several).
pub(super) fn vorbis_read(truth: &VorbisTruth, field: TagField) -> FieldRead {
    for key in field.vorbis_keys() {
        let values: Vec<String> = truth
            .pairs
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.clone())
            .collect();
        if !values.is_empty() {
            return FieldRead::Values(values);
        }
    }
    FieldRead::Absent
}

/// Every spelling's values for fields the file spells more than one way.
pub(super) fn vorbis_spellings(
    truth: &VorbisTruth,
) -> BTreeMap<(TagField, &'static str), Vec<String>> {
    let mut spellings = BTreeMap::new();
    for field in TagField::ALL {
        let present: Vec<(&'static str, Vec<String>)> = field
            .vorbis_keys()
            .iter()
            .map(|key| {
                let values: Vec<String> = truth
                    .pairs
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case(key))
                    .map(|(_, value)| value.clone())
                    .collect();
                (*key, values)
            })
            .filter(|(_, values)| !values.is_empty())
            .collect();
        if present.len() > 1 {
            for (key, values) in present {
                spellings.insert((field, key), values);
            }
        }
    }
    spellings
}

fn verify_vorbis(
    had_tag: bool,
    before: Option<&VorbisTruth>,
    after: Option<&VorbisTruth>,
    edits: &[VorbisEdit],
) -> Result<(), Refusal> {
    // Keys compare without case, as the pairs are grouped.
    let expected: Vec<(String, &Vec<String>)> = edits
        .iter()
        .map(|edit| (edit.key.to_ascii_uppercase(), &edit.values))
        .collect();
    let edited_keys: Vec<&str> = expected.iter().map(|(key, _)| key.as_str()).collect();
    if let Some(after) = after {
        if after.non_utf8_vendor.is_some() {
            return mismatch("vendor is not UTF-8".to_owned());
        }
        if let Some((key, _)) = after.non_utf8.first() {
            return mismatch(format!("comment '{key}' is not UTF-8"));
        }
    }
    match (had_tag, before, after) {
        (false, _, None) if expected.iter().all(|(_, values)| values.is_empty()) => {
            return Ok(());
        }
        (false, _, after) => {
            let after = after.ok_or_else(|| Refusal::VerifyMismatch {
                detail: "edited tag missing after save".to_owned(),
            })?;
            for (key, _) in &after.pairs {
                if is_picture_field(key) {
                    continue;
                }
                if !edited_keys.contains(&key.to_ascii_uppercase().as_str()) {
                    return mismatch(format!("unexpected new field '{key}'"));
                }
            }
        }
        (true, Some(before), Some(after)) => {
            if before.vendor != after.vendor {
                return mismatch("vendor string changed".to_owned());
            }
            let rest_before = grouped_pairs(&before.pairs, &edited_keys);
            let rest_after = grouped_pairs(&after.pairs, &edited_keys);
            if rest_before != rest_after {
                let mut changed: Vec<&String> = rest_before
                    .keys()
                    .chain(rest_after.keys())
                    .filter(|key| rest_before.get(*key) != rest_after.get(*key))
                    .collect();
                changed.sort();
                changed.dedup();
                return mismatch(format!("untouched fields changed: {changed:?}"));
            }
        }
        (true, _, _) => {
            return mismatch("tag appeared or vanished under the save".to_owned());
        }
    }
    let grouped = after
        .map(|after| grouped_pairs_all(&after.pairs))
        .unwrap_or_default();
    for (key, values) in &expected {
        let landed = match grouped.get(key) {
            Some(seen) => seen == *values,
            None => values.is_empty(),
        };
        if !landed {
            return mismatch(format!("edited field '{key}' did not land"));
        }
    }
    Ok(())
}

/// Fields grouped by upper-cased key (order-sensitive within a key,
/// order-insensitive across keys), minus picture fields and edited keys.
fn grouped_pairs(
    pairs: &[(String, String)],
    edited_keys: &[&str],
) -> BTreeMap<String, Vec<String>> {
    let mut grouped = grouped_pairs_all(pairs);
    for key in edited_keys {
        grouped.remove(*key);
    }
    grouped
}

fn grouped_pairs_all(pairs: &[(String, String)]) -> BTreeMap<String, Vec<String>> {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (key, value) in pairs {
        if is_picture_field(key) {
            continue;
        }
        grouped
            .entry(key.to_ascii_uppercase())
            .or_default()
            .push(value.clone());
    }
    grouped
}
