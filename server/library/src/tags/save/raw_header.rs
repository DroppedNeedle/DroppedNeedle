//! Pure byte-level header-only raw Undo envelopes and structural tag healing.
//!
//! Operates strictly on byte slices and `Write` sinks with zero filesystem
//! mutations so every file write remains confined to `publish/`.
//!
//! Each writable container captures only its non-audio framing (headers,
//! metadata boxes, or EOF tag trailers) plus a core audio digest so Undo and
//! Baseline Restore reconstruct the exact original bytes (`sha256 == source_sha256`)
//! without storing full audio copies.

use std::io::{Cursor, Write};

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::AudioFile as _;
use lofty::mpeg::MpegFile;
use lofty::tag::TagExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::Refusal;
use super::id3_bytes::{Id3ByteReport, id3v2_end, inspect_id3_bytes, mixed_v23_detail};
use super::vorbis::{
    copy_ogg_audio_pages, encode_vorbis_comment_block, flac_regions, ogg_comment_packet,
    ogg_packets, parse_vorbis_payload_healed, payload_has_non_utf8, rewrite_ogg_comment_packet,
};
use crate::tags::AudioFormat;

/// Maximum non-audio header/framing bytes captured in one raw header blob.
pub const MAX_RAW_HEADER_BYTES: usize = 32 * 1024 * 1024;

/// Binary envelope magic and version.
const ENVELOPE_MAGIC: &[u8; 5] = b"DNRH\x01";

/// Kind of header-only raw undo envelope stored in the blob store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawHeaderKind {
    FlacPrefix,
    Mp3Envelope,
    OggHeaderPages,
    Mp4BoxBlueprint,
}

impl RawHeaderKind {
    fn tag_byte(self) -> u8 {
        match self {
            Self::FlacPrefix => 1,
            Self::Mp3Envelope => 2,
            Self::OggHeaderPages => 3,
            Self::Mp4BoxBlueprint => 4,
        }
    }

    fn from_tag_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::FlacPrefix),
            2 => Some(Self::Mp3Envelope),
            3 => Some(Self::OggHeaderPages),
            4 => Some(Self::Mp4BoxBlueprint),
            _ => None,
        }
    }
}

/// Reference persisted in `BeforeState` and `PlanItem` pointing to the
/// content-addressed header-only raw undo blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawHeaderSnapshot {
    pub format: AudioFormat,
    pub blob_sha256: String,
    pub header_kind: RawHeaderKind,
    /// Lowercase hex SHA-256 of the core audio payload verified during restore.
    pub original_audio_digest: String,
}

fn no_inventory(detail: impl Into<String>) -> Refusal {
    Refusal::NoByteInventory {
        detail: detail.into(),
    }
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn length_prefixed(hash: &mut Sha256, piece: &[u8]) {
    hash.update((piece.len() as u64).to_be_bytes());
    hash.update(piece);
}

fn finish_hex(hash: Sha256) -> String {
    let digest = hash.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

// ---------------------------------------------------------------------------
// Core audio digest (invariant across structural tag healing)
// ---------------------------------------------------------------------------

/// Lowercase hex SHA-256 of a container's immutable core audio payload:
/// - FLAC: `bytes[audio_start..]` (excludes any leading ID3v2 prefix and metadata blocks)
/// - MP3: `bytes[id3v2_end..trailer_start]` (excludes leading ID3v2 and trailing ID3v1/APEv2)
/// - Ogg Vorbis / Opus: length-prefixed packets after stream-0 comment packet across all valid Ogg pages (excludes trailing non-Ogg garbage)
/// - MP4 / M4A: length-prefixed payloads of every top-level `mdat` box in order
pub fn core_audio_digest(format: AudioFormat, bytes: &[u8]) -> Result<String, Refusal> {
    let mut hash = Sha256::new();
    match format {
        AudioFormat::Flac => {
            let (_stream, audio_start) = flac_regions(bytes).map_err(no_inventory)?;
            hash.update(&bytes[audio_start..]);
        }
        AudioFormat::Mp3 => {
            let v2_end = id3v2_end(bytes)?;
            let trailer_start = mp3_trailer_start(bytes, v2_end);
            hash.update(&bytes[v2_end..trailer_start]);
        }
        AudioFormat::Ogg | AudioFormat::Opus => {
            let parsed = parse_ogg_layout(bytes)?;
            ogg_packets(&bytes[..parsed.ogg_end], |stream, index, packet| {
                if stream > 0 || index >= 2 {
                    length_prefixed(&mut hash, &packet);
                }
                true
            })
            .map_err(no_inventory)?;
        }
        AudioFormat::M4a => {
            let boxes = parse_mp4_top_boxes(bytes)?;
            for bx in boxes {
                if &bx.kind == b"mdat" {
                    length_prefixed(&mut hash, &bytes[bx.content..bx.end]);
                }
            }
        }
        AudioFormat::Aac | AudioFormat::Wav => {
            return Err(Refusal::ReadOnlyFormat {
                format: format.as_str().to_owned(),
                reason: "container is read-only".to_owned(),
            });
        }
    }
    Ok(finish_hex(hash))
}

// ---------------------------------------------------------------------------
// Capture and exact bit-for-bit reconstruction
// ---------------------------------------------------------------------------

/// Capture a header-only raw Undo envelope for `bytes` of `format`.
/// Returns `(snapshot, envelope_bytes)` where `snapshot.blob_sha256` equals
/// `sha256(envelope_bytes)`.
pub fn capture_raw_header(
    format: AudioFormat,
    bytes: &[u8],
) -> Result<(RawHeaderSnapshot, Vec<u8>), Refusal> {
    let original_audio_digest = core_audio_digest(format, bytes)?;
    let (header_kind, envelope) = match format {
        AudioFormat::Flac => (RawHeaderKind::FlacPrefix, capture_flac(bytes)?),
        AudioFormat::Mp3 => (RawHeaderKind::Mp3Envelope, capture_mp3(bytes)?),
        AudioFormat::Ogg | AudioFormat::Opus => {
            (RawHeaderKind::OggHeaderPages, capture_ogg(bytes)?)
        }
        AudioFormat::M4a => (RawHeaderKind::Mp4BoxBlueprint, capture_mp4(bytes)?),
        AudioFormat::Aac | AudioFormat::Wav => {
            return Err(Refusal::ReadOnlyFormat {
                format: format.as_str().to_owned(),
                reason: "container is read-only".to_owned(),
            });
        }
    };
    let blob_sha256 = hex_sha256(&envelope);
    Ok((
        RawHeaderSnapshot {
            format,
            blob_sha256,
            header_kind,
            original_audio_digest,
        },
        envelope,
    ))
}

/// Reconstruct the exact original file bytes into `out` from `envelope` and
/// `current_bytes`, refusing if the core audio digest no longer matches
/// `expected_audio_digest` or the envelope is corrupt.
pub fn reconstruct_raw_header<W: Write>(
    format: AudioFormat,
    envelope: &[u8],
    current_bytes: &[u8],
    expected_audio_digest: &str,
    out: &mut W,
) -> Result<(), Refusal> {
    let live_digest = core_audio_digest(format, current_bytes)?;
    if live_digest != expected_audio_digest {
        return Err(Refusal::VerifyMismatch {
            detail: "audio payload digest changed since raw header capture".to_owned(),
        });
    }
    if envelope.len() < ENVELOPE_MAGIC.len() + 1 || &envelope[..5] != ENVELOPE_MAGIC {
        return Err(no_inventory("raw header envelope magic mismatch"));
    }
    let kind = RawHeaderKind::from_tag_byte(envelope[5])
        .ok_or_else(|| no_inventory("unknown raw header envelope kind"))?;
    let body = &envelope[6..];
    match (format, kind) {
        (AudioFormat::Flac, RawHeaderKind::FlacPrefix) => {
            reconstruct_flac(body, current_bytes, out)
        }
        (AudioFormat::Mp3, RawHeaderKind::Mp3Envelope) => reconstruct_mp3(body, current_bytes, out),
        (AudioFormat::Ogg | AudioFormat::Opus, RawHeaderKind::OggHeaderPages) => {
            reconstruct_ogg(body, current_bytes, out)
        }
        (AudioFormat::M4a, RawHeaderKind::Mp4BoxBlueprint) => {
            reconstruct_mp4(body, current_bytes, out)
        }
        _ => Err(no_inventory(
            "raw header envelope kind does not match container format",
        )),
    }
}

// ---------------------------------------------------------------------------
// Structural healing detection & pure byte-level normalization
// ---------------------------------------------------------------------------

/// True when `bytes` carries a structural tag/container defect that safe
/// normalization can heal (leading ID3v2 on FLAC, duplicate FLAC Vorbis
/// comment blocks, ID3v2.2 / unsynced / extended-header / mixed v2.3 MP3 tags,
/// EOF ID3v1/APEv2 trailers on MP3, or trailing non-Ogg garbage bytes).
pub fn needs_structural_healing(format: AudioFormat, bytes: &[u8]) -> bool {
    match format {
        AudioFormat::Flac => flac_needs_healing(bytes),
        AudioFormat::Mp3 => mp3_needs_healing(bytes),
        AudioFormat::Ogg | AudioFormat::Opus => ogg_needs_healing(bytes),
        AudioFormat::M4a | AudioFormat::Aac | AudioFormat::Wav => false,
    }
}

/// Produce structurally healed container bytes purely in memory without
/// altering core audio frames. Callers must capture a raw header undo blob
/// before healing and verify `core_audio_digest` + round-trip reconstruction
/// before committing.
pub fn heal_container_bytes(format: AudioFormat, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let before_digest = core_audio_digest(format, bytes)?;
    let healed = match format {
        AudioFormat::Flac => heal_flac(bytes)?,
        AudioFormat::Mp3 => heal_mp3(bytes)?,
        AudioFormat::Ogg | AudioFormat::Opus => heal_ogg(bytes)?,
        AudioFormat::M4a => bytes.to_vec(),
        AudioFormat::Aac | AudioFormat::Wav => {
            return Err(Refusal::ReadOnlyFormat {
                format: format.as_str().to_owned(),
                reason: "container is read-only".to_owned(),
            });
        }
    };
    let after_digest = core_audio_digest(format, &healed)?;
    if before_digest != after_digest {
        return Err(Refusal::VerifyMismatch {
            detail: "structural healing altered core audio bytes".to_owned(),
        });
    }
    Ok(healed)
}

// ---------------------------------------------------------------------------
// Binary envelope cursor helpers
// ---------------------------------------------------------------------------

fn begin_envelope(kind: RawHeaderKind, capacity: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(ENVELOPE_MAGIC.len() + 1 + capacity);
    buf.extend_from_slice(ENVELOPE_MAGIC);
    buf.push(kind.tag_byte());
    buf
}

fn push_bytes(buf: &mut Vec<u8>, data: &[u8]) -> Result<(), Refusal> {
    let len =
        u32::try_from(data.len()).map_err(|_| no_inventory("raw header section too large"))?;
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(data);
    Ok(())
}

fn read_u8(input: &mut &[u8]) -> Result<u8, Refusal> {
    let Some((&first, rest)) = input.split_first() else {
        return Err(no_inventory("truncated raw header envelope"));
    };
    *input = rest;
    Ok(first)
}

fn read_u32_be(input: &mut &[u8]) -> Result<u32, Refusal> {
    if input.len() < 4 {
        return Err(no_inventory("truncated raw header envelope"));
    }
    let bytes: [u8; 4] = [input[0], input[1], input[2], input[3]];
    *input = &input[4..];
    Ok(u32::from_be_bytes(bytes))
}

fn read_u64_be(input: &mut &[u8]) -> Result<u64, Refusal> {
    if input.len() < 8 {
        return Err(no_inventory("truncated raw header envelope"));
    }
    let bytes: [u8; 8] = [
        input[0], input[1], input[2], input[3], input[4], input[5], input[6], input[7],
    ];
    *input = &input[8..];
    Ok(u64::from_be_bytes(bytes))
}

fn read_bytes<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], Refusal> {
    let len = read_u32_be(input)? as usize;
    if input.len() < len {
        return Err(no_inventory("truncated raw header envelope"));
    }
    let (head, rest) = input.split_at(len);
    *input = rest;
    Ok(head)
}

fn write_all<W: Write>(out: &mut W, data: &[u8]) -> Result<(), Refusal> {
    out.write_all(data).map_err(|error| Refusal::SaveFailed {
        reason: format!("raw header restore write failed: {error}"),
    })
}

// ---------------------------------------------------------------------------
// 1. FLAC
// ---------------------------------------------------------------------------

fn capture_flac(bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let (_stream, audio_start) = flac_regions(bytes).map_err(no_inventory)?;
    if audio_start > MAX_RAW_HEADER_BYTES {
        return Err(no_inventory(format!(
            "FLAC header ({audio_start} bytes) exceeds {MAX_RAW_HEADER_BYTES}-byte limit"
        )));
    }
    let mut env = begin_envelope(RawHeaderKind::FlacPrefix, 4 + audio_start);
    push_bytes(&mut env, &bytes[..audio_start])?;
    Ok(env)
}

fn reconstruct_flac<W: Write>(
    mut body: &[u8],
    current_bytes: &[u8],
    out: &mut W,
) -> Result<(), Refusal> {
    let prefix = read_bytes(&mut body)?;
    if !body.is_empty() {
        return Err(no_inventory("trailing bytes in FLAC raw header envelope"));
    }
    let (_cur_stream, cur_audio_start) = flac_regions(current_bytes).map_err(no_inventory)?;
    write_all(out, prefix)?;
    write_all(out, &current_bytes[cur_audio_start..])?;
    Ok(())
}

fn flac_needs_healing(bytes: &[u8]) -> bool {
    let Ok((stream, _audio_start)) = flac_regions(bytes) else {
        return false;
    };
    if stream > 0 {
        return true;
    }
    flac_block_list(bytes, stream)
        .map(|blocks| {
            let mut comment_count = 0usize;
            for (kind, data) in blocks {
                if kind == 4 {
                    comment_count += 1;
                    if comment_count > 1 || payload_has_non_utf8(data) {
                        return true;
                    }
                }
            }
            false
        })
        .unwrap_or(false)
}

fn flac_block_list(bytes: &[u8], stream: usize) -> Result<Vec<(u8, &[u8])>, Refusal> {
    if !bytes
        .get(stream..)
        .is_some_and(|rest| rest.starts_with(b"fLaC"))
    {
        return Err(no_inventory("not a FLAC stream"));
    }
    let mut blocks = Vec::new();
    let mut offset = stream + 4;
    loop {
        if offset + 4 > bytes.len() {
            return Err(no_inventory("FLAC metadata ends mid-block"));
        }
        let header = bytes[offset];
        let len = u32::from_be_bytes([0, bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
            as usize;
        if offset + 4 + len > bytes.len() {
            return Err(no_inventory("FLAC metadata block overruns file"));
        }
        blocks.push((header & 0x7F, &bytes[offset + 4..offset + 4 + len]));
        offset += 4 + len;
        if header & 0x80 != 0 {
            return Ok(blocks);
        }
    }
}

pub(super) fn heal_flac(bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let (stream, audio_start) = flac_regions(bytes).map_err(no_inventory)?;
    let blocks = flac_block_list(bytes, stream)?;
    let comment_blocks: Vec<&[u8]> = blocks
        .iter()
        .filter(|(kind, _)| *kind == 4)
        .map(|(_, data)| *data)
        .collect();
    let mut output_blocks: Vec<(u8, Vec<u8>)> = Vec::with_capacity(blocks.len());
    if comment_blocks.len() > 1 {
        // Merge duplicate VORBIS_COMMENT blocks in file order, keeping unique
        // (case-insensitive key, value) entries and the last block's vendor.
        let mut vendor = String::new();
        let mut merged_pairs: Vec<(String, String)> = Vec::new();
        for raw in comment_blocks {
            let parsed = parse_vorbis_payload_healed(raw).map_err(no_inventory)?;
            vendor = parsed.vendor;
            for (key, value) in parsed.pairs {
                if value.is_empty() {
                    continue;
                }
                let dup = merged_pairs
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case(&key) && *v == value);
                if !dup {
                    merged_pairs.push((key, value));
                }
            }
        }
        let merged_block =
            encode_vorbis_comment_block(&vendor, &merged_pairs).map_err(no_inventory)?;
        let mut inserted_comment = false;
        for (kind, data) in blocks {
            if kind == 4 {
                if !inserted_comment {
                    output_blocks.push((4, merged_block.clone()));
                    inserted_comment = true;
                }
            } else {
                output_blocks.push((kind, data.to_vec()));
            }
        }
    } else if comment_blocks.len() == 1 && payload_has_non_utf8(comment_blocks[0]) {
        // Single block with non-UTF-8 bytes: heal via Windows-1252 and drop
        // only empty values without cross-block deduplication.
        let mut parsed = parse_vorbis_payload_healed(comment_blocks[0]).map_err(no_inventory)?;
        parsed.pairs.retain(|(_, value)| !value.is_empty());
        let healed_block =
            encode_vorbis_comment_block(&parsed.vendor, &parsed.pairs).map_err(no_inventory)?;
        for (kind, data) in blocks {
            if kind == 4 {
                output_blocks.push((4, healed_block.clone()));
            } else {
                output_blocks.push((kind, data.to_vec()));
            }
        }
    } else {
        for (kind, data) in blocks {
            output_blocks.push((kind, data.to_vec()));
        }
    }
    let mut healed = Vec::with_capacity(bytes.len().saturating_sub(stream));
    healed.extend_from_slice(b"fLaC");
    let total = output_blocks.len();
    for (idx, (kind, data)) in output_blocks.into_iter().enumerate() {
        if data.len() > 0x00FF_FFFF {
            return Err(no_inventory("FLAC metadata block exceeds 24-bit length"));
        }
        let last_flag = if idx + 1 == total { 0x80 } else { 0x00 };
        healed.push(last_flag | (kind & 0x7F));
        let len = data.len() as u32;
        healed.extend_from_slice(&len.to_be_bytes()[1..4]);
        healed.extend_from_slice(&data);
    }
    healed.extend_from_slice(&bytes[audio_start..]);
    Ok(healed)
}

// ---------------------------------------------------------------------------
// 2. MP3
// ---------------------------------------------------------------------------

/// Byte offset where trailing ID3v1 and/or APEv2 EOF tags begin (`bytes.len()`
/// when none are present). Handles at most one ID3v1 and one APEv2 trailer in
/// either order.
pub(crate) fn mp3_trailer_start(bytes: &[u8], audio_start: usize) -> usize {
    let mut end = bytes.len();
    let mut seen_id3v1 = false;
    let mut seen_ape = false;
    loop {
        if !seen_id3v1
            && end.saturating_sub(audio_start) >= 128
            && &bytes[end - 128..end - 125] == b"TAG"
        {
            end -= 128;
            seen_id3v1 = true;
            continue;
        }
        if !seen_ape
            && end.saturating_sub(audio_start) >= 32
            && &bytes[end - 32..end - 24] == b"APETAGEX"
        {
            let footer = &bytes[end - 32..end];
            let version = u32::from_le_bytes([footer[8], footer[9], footer[10], footer[11]]);
            let tag_size =
                u32::from_le_bytes([footer[12], footer[13], footer[14], footer[15]]) as usize;
            let flags = u32::from_le_bytes([footer[20], footer[21], footer[22], footer[23]]);
            let has_header = (flags & 0x8000_0000) != 0;
            let is_footer = (flags & 0x2000_0000) == 0;
            let reserved_zero = footer[24..32] == [0u8; 8];
            if matches!(version, 1000 | 2000) && tag_size >= 32 && is_footer && reserved_zero {
                let total = tag_size.saturating_add(if has_header { 32 } else { 0 });
                if end.saturating_sub(audio_start) >= total {
                    let candidate = end - total;
                    if !has_header || &bytes[candidate..candidate + 8] == b"APETAGEX" {
                        end = candidate;
                        seen_ape = true;
                        continue;
                    }
                }
            }
        }
        break;
    }
    end
}

fn capture_mp3(bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let v2_end = id3v2_end(bytes)?;
    let trailer_start = mp3_trailer_start(bytes, v2_end);
    let prefix = &bytes[..v2_end];
    let suffix = &bytes[trailer_start..];
    let total = prefix.len().saturating_add(suffix.len());
    if total > MAX_RAW_HEADER_BYTES {
        return Err(no_inventory(format!(
            "MP3 framing ({total} bytes) exceeds {MAX_RAW_HEADER_BYTES}-byte limit"
        )));
    }
    let mut env = begin_envelope(RawHeaderKind::Mp3Envelope, 8 + total);
    push_bytes(&mut env, prefix)?;
    push_bytes(&mut env, suffix)?;
    Ok(env)
}

fn reconstruct_mp3<W: Write>(
    mut body: &[u8],
    current_bytes: &[u8],
    out: &mut W,
) -> Result<(), Refusal> {
    let prefix = read_bytes(&mut body)?;
    let suffix = read_bytes(&mut body)?;
    if !body.is_empty() {
        return Err(no_inventory("trailing bytes in MP3 raw header envelope"));
    }
    let cur_v2_end = id3v2_end(current_bytes)?;
    let cur_trailer_start = mp3_trailer_start(current_bytes, cur_v2_end);
    write_all(out, prefix)?;
    write_all(out, &current_bytes[cur_v2_end..cur_trailer_start])?;
    write_all(out, suffix)?;
    Ok(())
}

/// True when `report` describes a leading ID3v2 header that [`heal_mp3`] rewrites.
pub(super) fn mp3_header_needs_rewrite(report: &Id3ByteReport) -> bool {
    report.version_major == 2 || report.unsynchronised || report.extended_header || report.truncated
}

fn mp3_needs_healing(bytes: &[u8]) -> bool {
    let Ok(v2_end) = id3v2_end(bytes) else {
        return false;
    };
    if mp3_trailer_start(bytes, v2_end) < bytes.len() {
        return true;
    }
    let Some(report) = inspect_id3_bytes(bytes) else {
        return false;
    };
    mp3_header_needs_rewrite(&report) || mixed_v23_detail(&report).is_some()
}

pub(super) fn heal_mp3(bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let v2_end = id3v2_end(bytes)?;
    let trailer_start = mp3_trailer_start(bytes, v2_end);
    let needs_header_rewrite =
        inspect_id3_bytes(bytes).is_some_and(|report| mp3_header_needs_rewrite(&report));
    if !needs_header_rewrite {
        // Strip any trailing ID3v1/APEv2 tags while keeping the byte-truth
        // ID3v2 header intact so the save wrapper handles any v2.3 -> v2.4
        // upgrade losslessly.
        return Ok(bytes[..trailer_start].to_vec());
    }
    let mut cursor = Cursor::new(bytes);
    let mpeg = MpegFile::read_from(&mut cursor, ParseOptions::new().read_properties(false))
        .map_err(|error| Refusal::SaveFailed {
            reason: format!("MP3 could not be parsed for normalization: {error}"),
        })?;
    let has_non_padding_body = v2_end > 10 && bytes[10..v2_end].iter().any(|&b| b != 0);
    let mut new_tag_bytes = Vec::new();
    match mpeg.id3v2() {
        Some(id3) if has_non_padding_body && id3.is_empty() => {
            return Err(Refusal::SaveFailed {
                reason:
                    "MP3 carried an ID3v2 tag whose frames could not be parsed for normalization"
                        .to_owned(),
            });
        }
        Some(id3) => {
            let mut clean = id3.clone();
            clean.set_flags(lofty::id3::v2::Id3v2TagFlags::default());
            clean.retain_mut(|frame| {
                let mut flags = frame.flags();
                flags.unsynchronisation = false;
                flags.compression = false;
                flags.data_length_indicator = None;
                frame.set_flags(flags);
                true
            });
            clean
                .dump_to(&mut new_tag_bytes, WriteOptions::new().use_id3v23(false))
                .map_err(|error| Refusal::SaveFailed {
                    reason: format!("normalized ID3v2.4 tag could not be serialized: {error}"),
                })?;
        }
        None if v2_end > 0 => {
            return Err(Refusal::SaveFailed {
                reason: "MP3 carried an ID3v2 header that could not be parsed for normalization"
                    .to_owned(),
            });
        }
        None => {}
    }
    let mut healed = Vec::with_capacity(new_tag_bytes.len() + (trailer_start - v2_end));
    healed.extend_from_slice(&new_tag_bytes);
    healed.extend_from_slice(&bytes[v2_end..trailer_start]);
    Ok(healed)
}

// ---------------------------------------------------------------------------
// 3. Ogg Vorbis / Opus (with exact repaging & Ogg CRC-32)
// ---------------------------------------------------------------------------

struct OggLayout {
    audio_pages_start: usize,
    ogg_end: usize,
    stream0_serial: u32,
    next_seqno: u32,
}

/// Ogg CRC-32 lookup table (polynomial `0x04C11DB7`, init 0, non-reflected, no final XOR).
const OGG_CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            if (r & 0x8000_0000) != 0 {
                r = (r << 1) ^ 0x04C1_1DB7;
            } else {
                r <<= 1;
            }
            bit += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
};

/// Compute the RFC 3533 Ogg page CRC-32 with bytes 22..26 treated as zero.
pub(crate) fn ogg_page_crc32(page: &[u8]) -> u32 {
    let mut crc = 0u32;
    for (idx, &byte) in page.iter().enumerate() {
        let b = if (22..26).contains(&idx) { 0 } else { byte };
        let table_idx = ((crc >> 24) as u8 ^ b) as usize;
        crc = (crc << 8) ^ OGG_CRC_TABLE[table_idx];
    }
    crc
}

/// Walk valid `"OggS"` pages from the start of `bytes`, finding:
/// - `audio_pages_start`: byte offset right after stream 0's header packets
///   (2 packets for Opus: `OpusHead` + `OpusTags`; 3 packets for Vorbis: ID +
///   Comment + Setup).
/// - `ogg_end`: byte offset right after the last valid `"OggS"` page (any
///   remaining bytes are trailing non-Ogg suffix).
fn parse_ogg_layout(bytes: &[u8]) -> Result<OggLayout, Refusal> {
    let mut offset = 0usize;
    let mut stream0_serial: Option<u32> = None;
    let mut in_stream0 = true;
    let mut header_packet_count: Option<usize> = None;
    let mut completed_packets = 0usize;
    let mut packet0_buf = Vec::new();
    let mut audio_pages_start: Option<usize> = None;
    let mut last_header_seqno = 0u32;
    let mut first_audio_seqno: Option<u32> = None;

    while offset + 27 <= bytes.len() && &bytes[offset..offset + 4] == b"OggS" {
        if bytes[offset + 4] != 0 {
            return Err(no_inventory("unsupported Ogg page version"));
        }
        let header_type = bytes[offset + 5];
        let serial = u32::from_le_bytes([
            bytes[offset + 14],
            bytes[offset + 15],
            bytes[offset + 16],
            bytes[offset + 17],
        ]);
        let seqno = u32::from_le_bytes([
            bytes[offset + 18],
            bytes[offset + 19],
            bytes[offset + 20],
            bytes[offset + 21],
        ]);
        let seg_count = bytes[offset + 26] as usize;
        let seg_end = offset + 27 + seg_count;
        if seg_end > bytes.len() {
            return Err(no_inventory("truncated Ogg segment table"));
        }
        let body_len: usize = bytes[offset + 27..seg_end]
            .iter()
            .map(|&l| usize::from(l))
            .sum();
        let page_end = seg_end + body_len;
        if page_end > bytes.len() {
            return Err(no_inventory("truncated Ogg page body"));
        }

        if stream0_serial.is_none() {
            if header_type & 0x02 == 0 {
                return Err(no_inventory("first Ogg page is not BOS"));
            }
            stream0_serial = Some(serial);
        } else if audio_pages_start.is_none() && stream0_serial != Some(serial) {
            return Err(no_inventory("multiplexed Ogg stream is not supported"));
        } else if audio_pages_start.is_some() && (header_type & 0x02 != 0) {
            in_stream0 = false;
        }

        if in_stream0 && stream0_serial == Some(serial) {
            if audio_pages_start.is_none() {
                let mut body_cursor = seg_end;
                for (seg_idx, &lacing) in bytes[offset + 27..seg_end].iter().enumerate() {
                    let seg_len = usize::from(lacing);
                    if completed_packets == 0 {
                        packet0_buf.extend_from_slice(&bytes[body_cursor..body_cursor + seg_len]);
                    }
                    body_cursor += seg_len;
                    if lacing < 255 {
                        completed_packets += 1;
                        if completed_packets == 1 {
                            header_packet_count = if packet0_buf.starts_with(b"OpusHead") {
                                Some(2)
                            } else if packet0_buf.starts_with(b"\x01vorbis") {
                                Some(3)
                            } else {
                                return Err(no_inventory(
                                    "Ogg stream 0 is neither Opus nor Vorbis",
                                ));
                            };
                        }
                        if header_packet_count == Some(completed_packets) {
                            if seg_idx + 1 != seg_count {
                                return Err(no_inventory(
                                    "Ogg audio packet shares a page with the header packets",
                                ));
                            }
                            audio_pages_start = Some(page_end);
                            last_header_seqno = seqno;
                        }
                    }
                }
            } else if first_audio_seqno.is_none() && (header_type & 0x02 == 0) {
                first_audio_seqno = Some(seqno);
            }
        }
        offset = page_end;
    }

    let Some(stream0_serial) = stream0_serial else {
        return Err(no_inventory("not an Ogg stream"));
    };
    let Some(audio_pages_start) = audio_pages_start else {
        return Err(no_inventory("Ogg header packets incomplete"));
    };
    let next_seqno = first_audio_seqno.unwrap_or_else(|| last_header_seqno.wrapping_add(1));
    Ok(OggLayout {
        audio_pages_start,
        ogg_end: offset,
        stream0_serial,
        next_seqno,
    })
}

fn capture_ogg(bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let layout = parse_ogg_layout(bytes)?;
    let header_pages = &bytes[..layout.audio_pages_start];
    let trailing_suffix = &bytes[layout.ogg_end..];
    let total = header_pages.len().saturating_add(trailing_suffix.len());
    if total > MAX_RAW_HEADER_BYTES {
        return Err(no_inventory(format!(
            "Ogg header pages ({total} bytes) exceed {MAX_RAW_HEADER_BYTES}-byte limit"
        )));
    }
    let mut env = begin_envelope(RawHeaderKind::OggHeaderPages, 16 + total);
    env.extend_from_slice(&layout.stream0_serial.to_be_bytes());
    env.extend_from_slice(&layout.next_seqno.to_be_bytes());
    push_bytes(&mut env, header_pages)?;
    push_bytes(&mut env, trailing_suffix)?;
    Ok(env)
}

fn reconstruct_ogg<W: Write>(
    mut body: &[u8],
    current_bytes: &[u8],
    out: &mut W,
) -> Result<(), Refusal> {
    let stream0_serial = read_u32_be(&mut body)?;
    let orig_next_seqno = read_u32_be(&mut body)?;
    let orig_header_pages = read_bytes(&mut body)?;
    let trailing_suffix = read_bytes(&mut body)?;
    if !body.is_empty() {
        return Err(no_inventory("trailing bytes in Ogg raw header envelope"));
    }
    let cur = parse_ogg_layout(current_bytes)?;
    if cur.stream0_serial != stream0_serial {
        return Err(Refusal::VerifyMismatch {
            detail: "Ogg stream serial changed since raw header capture".to_owned(),
        });
    }
    write_all(out, orig_header_pages)?;
    let delta = orig_next_seqno.wrapping_sub(cur.next_seqno);
    copy_ogg_audio_pages(
        current_bytes,
        cur.audio_pages_start,
        cur.ogg_end,
        stream0_serial,
        delta,
        out,
    )
    .map_err(no_inventory)?;
    write_all(out, trailing_suffix)?;
    Ok(())
}

fn ogg_needs_healing(bytes: &[u8]) -> bool {
    let Ok(layout) = parse_ogg_layout(bytes) else {
        return false;
    };
    layout.ogg_end < bytes.len()
        || ogg_comment_packet(&bytes[..layout.ogg_end])
            .ok()
            .flatten()
            .is_some_and(|payload| payload_has_non_utf8(&payload))
}

fn heal_ogg(bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let layout = parse_ogg_layout(bytes)?;
    let trimmed = &bytes[..layout.ogg_end];
    if ogg_comment_packet(trimmed)
        .map_err(no_inventory)?
        .is_some_and(|payload| payload_has_non_utf8(&payload))
    {
        return rewrite_ogg_comment_packet(
            trimmed,
            layout.audio_pages_start,
            layout.stream0_serial,
            layout.next_seqno,
        )
        .map_err(no_inventory);
    }
    Ok(trimmed.to_vec())
}

// ---------------------------------------------------------------------------
// 4. MP4 / M4A (ordered top-level box blueprint)
// ---------------------------------------------------------------------------

struct TopMp4Box {
    kind: [u8; 4],
    start: usize,
    content: usize,
    end: usize,
}

fn parse_mp4_top_boxes(bytes: &[u8]) -> Result<Vec<TopMp4Box>, Refusal> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + 8 <= bytes.len() {
        let size32 = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let kind: [u8; 4] = [
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ];
        let (content, end) = if size32 == 1 {
            if offset + 16 > bytes.len() {
                return Err(no_inventory("truncated 64-bit MP4 box header"));
            }
            let size64 = u64::from_be_bytes([
                bytes[offset + 8],
                bytes[offset + 9],
                bytes[offset + 10],
                bytes[offset + 11],
                bytes[offset + 12],
                bytes[offset + 13],
                bytes[offset + 14],
                bytes[offset + 15],
            ]);
            let size =
                usize::try_from(size64).map_err(|_| no_inventory("MP4 box size overflow"))?;
            if size < 16 || offset.saturating_add(size) > bytes.len() {
                return Err(no_inventory("MP4 64-bit box overruns file"));
            }
            (offset + 16, offset + size)
        } else if size32 == 0 {
            (offset + 8, bytes.len())
        } else {
            if size32 < 8 || offset.saturating_add(size32) > bytes.len() {
                return Err(no_inventory("MP4 box overruns file"));
            }
            (offset + 8, offset + size32)
        };
        if matches!(&kind, b"moof" | b"traf" | b"trun") {
            return Err(no_inventory(
                "fragmented MP4 is not supported for raw header undo",
            ));
        }
        out.push(TopMp4Box {
            kind,
            start: offset,
            content,
            end,
        });
        offset = end;
    }
    if offset != bytes.len() {
        return Err(no_inventory("trailing unboxed bytes in MP4 file"));
    }
    Ok(out)
}

fn mp4_contains_fragment_box(bytes: &[u8], start: usize, end: usize, depth: usize) -> bool {
    if depth > 4 {
        return false;
    }
    let mut offset = start;
    while offset + 8 <= end {
        let size32 = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let kind: [u8; 4] = [
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ];
        let (content, box_end) = if size32 == 1 {
            if offset + 16 > end {
                return false;
            }
            let size64 = u64::from_be_bytes([
                bytes[offset + 8],
                bytes[offset + 9],
                bytes[offset + 10],
                bytes[offset + 11],
                bytes[offset + 12],
                bytes[offset + 13],
                bytes[offset + 14],
                bytes[offset + 15],
            ]);
            let Ok(size) = usize::try_from(size64) else {
                return false;
            };
            if size < 16 || offset.saturating_add(size) > end {
                return false;
            }
            (offset + 16, offset + size)
        } else if size32 == 0 {
            (offset + 8, end)
        } else {
            if size32 < 8 || offset.saturating_add(size32) > end {
                return false;
            }
            (offset + 8, offset + size32)
        };
        if matches!(&kind, b"moof" | b"traf" | b"trun" | b"mvex") {
            return true;
        }
        if matches!(&kind, b"moov" | b"trak")
            && mp4_contains_fragment_box(bytes, content, box_end, depth + 1)
        {
            return true;
        }
        offset = box_end;
    }
    false
}

fn capture_mp4(bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let boxes = parse_mp4_top_boxes(bytes)?;
    for bx in &boxes {
        if &bx.kind == b"moov" && mp4_contains_fragment_box(bytes, bx.content, bx.end, 0) {
            return Err(no_inventory(
                "fragmented MP4 is not supported for raw header undo",
            ));
        }
    }
    let mdat_count = boxes.iter().filter(|bx| &bx.kind == b"mdat").count();
    if mdat_count == 0 {
        return Err(no_inventory("MP4 has no mdat box"));
    }
    let mut non_mdat_bytes = 0usize;
    for bx in &boxes {
        if &bx.kind != b"mdat" {
            non_mdat_bytes = non_mdat_bytes.saturating_add(bx.end - bx.start);
            if non_mdat_bytes > MAX_RAW_HEADER_BYTES {
                return Err(no_inventory(format!(
                    "MP4 non-mdat framing ({non_mdat_bytes} bytes) exceeds {MAX_RAW_HEADER_BYTES}-byte limit"
                )));
            }
        }
    }
    let entry_count =
        u32::try_from(boxes.len()).map_err(|_| no_inventory("too many top-level MP4 boxes"))?;
    let mut env = begin_envelope(
        RawHeaderKind::Mp4BoxBlueprint,
        4 + non_mdat_bytes + boxes.len() * 24,
    );
    env.extend_from_slice(&entry_count.to_be_bytes());
    let mut mdat_index = 0u32;
    for bx in boxes {
        if &bx.kind == b"mdat" {
            env.push(1); // MdatSlot
            env.extend_from_slice(&mdat_index.to_be_bytes());
            let payload_len = (bx.end - bx.content) as u64;
            env.extend_from_slice(&payload_len.to_be_bytes());
            push_bytes(&mut env, &bytes[bx.start..bx.content])?;
            mdat_index += 1;
        } else {
            env.push(0); // BoxBytes
            push_bytes(&mut env, &bytes[bx.start..bx.end])?;
        }
    }
    Ok(env)
}

fn reconstruct_mp4<W: Write>(
    mut body: &[u8],
    current_bytes: &[u8],
    out: &mut W,
) -> Result<(), Refusal> {
    let cur_boxes = parse_mp4_top_boxes(current_bytes)?;
    let cur_mdats: Vec<&[u8]> = cur_boxes
        .iter()
        .filter(|bx| &bx.kind == b"mdat")
        .map(|bx| &current_bytes[bx.content..bx.end])
        .collect();
    let entry_count = read_u32_be(&mut body)?;
    for _ in 0..entry_count {
        let tag = read_u8(&mut body)?;
        match tag {
            0 => {
                let raw = read_bytes(&mut body)?;
                write_all(out, raw)?;
            }
            1 => {
                let index = read_u32_be(&mut body)? as usize;
                let payload_len = read_u64_be(&mut body)?;
                let header_bytes = read_bytes(&mut body)?;
                let payload = cur_mdats
                    .get(index)
                    .ok_or_else(|| Refusal::VerifyMismatch {
                        detail: format!("MP4 mdat slot {index} missing during restore"),
                    })?;
                if payload.len() as u64 != payload_len {
                    return Err(Refusal::VerifyMismatch {
                        detail: format!("MP4 mdat slot {index} length changed"),
                    });
                }
                write_all(out, header_bytes)?;
                write_all(out, payload)?;
            }
            _ => return Err(no_inventory("unknown MP4 blueprint entry tag")),
        }
    }
    if !body.is_empty() {
        return Err(no_inventory("trailing bytes in MP4 raw header envelope"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "raw_header_tests.rs"]
mod tests;
