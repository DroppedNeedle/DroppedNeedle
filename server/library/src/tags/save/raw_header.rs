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
#[cfg(test)]
use super::vorbis::parse_vorbis_payload;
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
mod tests {
    use super::*;

    fn flac_block(kind: u8, last: bool, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + payload.len());
        out.push((if last { 0x80 } else { 0 }) | (kind & 0x7F));
        let len = payload.len() as u32;
        out.extend_from_slice(&len.to_be_bytes()[1..4]);
        out.extend_from_slice(payload);
        out
    }

    fn vorbis_block(vendor: &str, pairs: &[(&str, &str)]) -> Vec<u8> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        encode_vorbis_comment_block(vendor, &owned).expect("encode vorbis")
    }

    fn build_ogg_page(
        header_type: u8,
        granule: u64,
        serial: u32,
        seqno: u32,
        segments: &[&[u8]],
    ) -> Vec<u8> {
        let mut lacing = Vec::new();
        let mut body = Vec::new();
        for seg in segments {
            let mut rem = *seg;
            while rem.len() >= 255 {
                lacing.push(255u8);
                body.extend_from_slice(&rem[..255]);
                rem = &rem[255..];
            }
            lacing.push(rem.len() as u8);
            body.extend_from_slice(rem);
        }
        let mut page = Vec::with_capacity(27 + lacing.len() + body.len());
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(header_type);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&serial.to_le_bytes());
        page.extend_from_slice(&seqno.to_le_bytes());
        page.extend_from_slice(&[0, 0, 0, 0]);
        page.push(lacing.len() as u8);
        page.extend_from_slice(&lacing);
        page.extend_from_slice(&body);
        let crc = ogg_page_crc32(&page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        page
    }

    fn build_ogg_page_raw_lacing(
        header_type: u8,
        granule: u64,
        serial: u32,
        seqno: u32,
        lacing: &[u8],
        body: &[u8],
    ) -> Vec<u8> {
        let mut page = Vec::with_capacity(27 + lacing.len() + body.len());
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(header_type);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&serial.to_le_bytes());
        page.extend_from_slice(&seqno.to_le_bytes());
        page.extend_from_slice(&[0, 0, 0, 0]);
        page.push(lacing.len() as u8);
        page.extend_from_slice(lacing);
        page.extend_from_slice(body);
        let crc = ogg_page_crc32(&page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        page
    }

    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn flac_leading_id3_and_duplicate_comments_heal_and_round_trip_bit_exact() {
        let mut orig = b"ID3\x03\x00\x00\x00\x00\x00\x04TEST".to_vec();
        orig.extend_from_slice(b"fLaC");
        orig.extend_from_slice(&flac_block(0, false, &[0u8; 34]));
        orig.extend_from_slice(&flac_block(
            4,
            false,
            &vorbis_block("vendor-old", &[("TITLE", "Song"), ("EXTRA", "KeepMe")]),
        ));
        orig.extend_from_slice(&flac_block(
            4,
            true,
            &vorbis_block("vendor-new", &[("TITLE", "Song"), ("ARTIST", "Artist")]),
        ));
        orig.extend_from_slice(b"FLAC_AUDIO_FRAMES_1234567890");
        let orig_sha = hex_sha256(&orig);

        assert!(needs_structural_healing(AudioFormat::Flac, &orig));
        let (snap, env) = capture_raw_header(AudioFormat::Flac, &orig).expect("capture");
        assert_eq!(snap.header_kind, RawHeaderKind::FlacPrefix);

        let healed = heal_container_bytes(AudioFormat::Flac, &orig).expect("heal");
        assert!(healed.starts_with(b"fLaC"), "leading ID3v2 stripped");
        assert!(!needs_structural_healing(AudioFormat::Flac, &healed));
        assert_eq!(
            core_audio_digest(AudioFormat::Flac, &healed).expect("digest"),
            snap.original_audio_digest
        );

        let mut restored = Vec::new();
        reconstruct_raw_header(
            AudioFormat::Flac,
            &env,
            &healed,
            &snap.original_audio_digest,
            &mut restored,
        )
        .expect("reconstruct");
        assert_eq!(hex_sha256(&restored), orig_sha);
        assert_eq!(restored, orig);
    }

    #[test]
    fn mp3_v22_and_mixed_v23_with_id3v1_and_apev2_round_trip_bit_exact() {
        // Build an MP3 with an ID3v2.2 header, MPEG audio core, APEv2 trailer, and ID3v1 trailer.
        let id3v22 = b"ID3\x02\x00\x00\x00\x00\x00\x08TT2\x00\x00\x02\x00A";
        let audio = b"\xFF\xFB\x90\x00MPEG_AUDIO_PAYLOAD_BYTES_0123456789";
        let mut ape = Vec::new();
        // APEv2 header (32B) + 0 items + APEv2 footer (32B); tag_size = 32 (footer only), flags has header bit 0x8000_0000
        let ape_header = {
            let mut h = [0u8; 32];
            h[..8].copy_from_slice(b"APETAGEX");
            h[8..12].copy_from_slice(&2000u32.to_le_bytes());
            h[12..16].copy_from_slice(&32u32.to_le_bytes());
            h[20..24].copy_from_slice(&0xA000_0000u32.to_le_bytes());
            h
        };
        let ape_footer = {
            let mut f = [0u8; 32];
            f[..8].copy_from_slice(b"APETAGEX");
            f[8..12].copy_from_slice(&2000u32.to_le_bytes());
            f[12..16].copy_from_slice(&32u32.to_le_bytes());
            f[20..24].copy_from_slice(&0x8000_0000u32.to_le_bytes());
            f
        };
        ape.extend_from_slice(&ape_header);
        ape.extend_from_slice(&ape_footer);
        let mut id3v1 = [0u8; 128];
        id3v1[..3].copy_from_slice(b"TAG");
        id3v1[3..7].copy_from_slice(b"Song");

        let mut orig = Vec::new();
        orig.extend_from_slice(id3v22);
        orig.extend_from_slice(audio);
        orig.extend_from_slice(&ape);
        orig.extend_from_slice(&id3v1);
        let orig_sha = hex_sha256(&orig);

        assert!(needs_structural_healing(AudioFormat::Mp3, &orig));
        let (snap, env) = capture_raw_header(AudioFormat::Mp3, &orig).expect("capture");
        assert_eq!(snap.header_kind, RawHeaderKind::Mp3Envelope);

        // Simulate rewrite to clean ID3v2.4 with trailers stripped.
        let mut rewritten =
            b"ID3\x04\x00\x00\x00\x00\x00\x0cTIT2\x00\x00\x00\x02\x00\x00\x03B".to_vec();
        rewritten.extend_from_slice(audio);
        assert_eq!(
            core_audio_digest(AudioFormat::Mp3, &rewritten).expect("digest"),
            snap.original_audio_digest
        );

        let mut restored = Vec::new();
        reconstruct_raw_header(
            AudioFormat::Mp3,
            &env,
            &rewritten,
            &snap.original_audio_digest,
            &mut restored,
        )
        .expect("reconstruct");
        assert_eq!(hex_sha256(&restored), orig_sha);
        assert_eq!(restored, orig);

        // Mixed ID3v2.3 carrying a v2.4-only TDRC frame triggers needs_structural_healing.
        let mut mixed =
            b"ID3\x03\x00\x00\x00\x00\x00\x0fTDRC\x00\x00\x00\x05\x00\x00\x002024".to_vec();
        mixed.extend_from_slice(audio);
        assert!(needs_structural_healing(AudioFormat::Mp3, &mixed));
        let (mixed_snap, mixed_env) =
            capture_raw_header(AudioFormat::Mp3, &mixed).expect("capture");
        let mut mixed_restored = Vec::new();
        reconstruct_raw_header(
            AudioFormat::Mp3,
            &mixed_env,
            &rewritten,
            &mixed_snap.original_audio_digest,
            &mut mixed_restored,
        )
        .expect("reconstruct mixed");
        assert_eq!(mixed_restored, mixed);
    }

    #[test]
    fn ogg_vorbis_and_opus_repaging_and_crc32_round_trip_bit_exact() {
        let serial = 0x1234_5678u32;

        // --- Ogg Vorbis: 3 header pages -> 5 header pages + trailing garbage ---
        let v_id = b"\x01vorbis_id_header";
        let v_comment_small = b"\x03vorbis_small_comment";
        let v_setup = b"\x05vorbis_setup_codebooks";
        let v_audio_1 = b"vorbis_audio_packet_one";
        let v_audio_2 = b"vorbis_audio_packet_two";
        let trailing = b"TRAILING_GARBAGE_BYTES";

        let mut vorbis_orig = Vec::new();
        vorbis_orig.extend_from_slice(&build_ogg_page(0x02, 0, serial, 0, &[v_id]));
        vorbis_orig.extend_from_slice(&build_ogg_page(0x00, 0, serial, 1, &[v_comment_small]));
        vorbis_orig.extend_from_slice(&build_ogg_page(0x00, 0, serial, 2, &[v_setup]));
        vorbis_orig.extend_from_slice(&build_ogg_page(0x00, 1024, serial, 3, &[v_audio_1]));
        vorbis_orig.extend_from_slice(&build_ogg_page(0x04, 2048, serial, 4, &[v_audio_2]));
        vorbis_orig.extend_from_slice(trailing);
        let vorbis_orig_sha = hex_sha256(&vorbis_orig);

        assert!(needs_structural_healing(AudioFormat::Ogg, &vorbis_orig));
        let (v_snap, v_env) = capture_raw_header(AudioFormat::Ogg, &vorbis_orig).expect("capture");
        assert_eq!(v_snap.header_kind, RawHeaderKind::OggHeaderPages);

        // Simulate rewrite where comment packet spans 3 pages (seqnos 1, 2, 3), setup at 4, audio shifted to 5, 6, trailing stripped.
        let mut vorbis_edited = Vec::new();
        vorbis_edited.extend_from_slice(&build_ogg_page(0x02, 0, serial, 0, &[v_id]));
        vorbis_edited.extend_from_slice(&build_ogg_page_raw_lacing(
            0x00,
            u64::MAX,
            serial,
            1,
            &[255],
            &vec![b'A'; 255],
        ));
        vorbis_edited.extend_from_slice(&build_ogg_page_raw_lacing(
            0x01,
            u64::MAX,
            serial,
            2,
            &[255],
            &vec![b'B'; 255],
        ));
        vorbis_edited.extend_from_slice(&build_ogg_page_raw_lacing(
            0x01,
            0,
            serial,
            3,
            &[5],
            b"CEND!",
        ));
        vorbis_edited.extend_from_slice(&build_ogg_page(0x00, 0, serial, 4, &[v_setup]));
        vorbis_edited.extend_from_slice(&build_ogg_page(0x00, 1024, serial, 5, &[v_audio_1]));
        vorbis_edited.extend_from_slice(&build_ogg_page(0x04, 2048, serial, 6, &[v_audio_2]));

        let mut vorbis_restored = Vec::new();
        reconstruct_raw_header(
            AudioFormat::Ogg,
            &v_env,
            &vorbis_edited,
            &v_snap.original_audio_digest,
            &mut vorbis_restored,
        )
        .expect("reconstruct vorbis");
        assert_eq!(hex_sha256(&vorbis_restored), vorbis_orig_sha);
        assert_eq!(vorbis_restored, vorbis_orig);

        // --- Ogg Opus: 2 header pages -> 4 header pages ---
        let o_head = b"OpusHead\x01\x02\x00\x00\x80\xBB\x00\x00\x00\x00\x00";
        let o_tags = b"OpusTags\x04\x00\x00\x00test\x00\x00\x00\x00";
        let o_audio_1 = b"opus_frame_1";
        let o_audio_2 = b"opus_frame_2";

        let mut opus_orig = Vec::new();
        opus_orig.extend_from_slice(&build_ogg_page(0x02, 0, serial, 0, &[o_head]));
        opus_orig.extend_from_slice(&build_ogg_page(0x00, 0, serial, 1, &[o_tags]));
        opus_orig.extend_from_slice(&build_ogg_page(0x00, 960, serial, 2, &[o_audio_1]));
        opus_orig.extend_from_slice(&build_ogg_page(0x04, 1920, serial, 3, &[o_audio_2]));
        let opus_orig_sha = hex_sha256(&opus_orig);

        let (o_snap, o_env) = capture_raw_header(AudioFormat::Opus, &opus_orig).expect("capture");
        let mut opus_edited = Vec::new();
        opus_edited.extend_from_slice(&build_ogg_page(0x02, 0, serial, 0, &[o_head]));
        opus_edited.extend_from_slice(&build_ogg_page_raw_lacing(
            0x00,
            u64::MAX,
            serial,
            1,
            &[255],
            &vec![b'X'; 255],
        ));
        opus_edited.extend_from_slice(&build_ogg_page_raw_lacing(
            0x01,
            u64::MAX,
            serial,
            2,
            &[255],
            &vec![b'Y'; 255],
        ));
        opus_edited.extend_from_slice(&build_ogg_page_raw_lacing(
            0x01,
            0,
            serial,
            3,
            &[4],
            b"DONE",
        ));
        opus_edited.extend_from_slice(&build_ogg_page(0x00, 960, serial, 4, &[o_audio_1]));
        opus_edited.extend_from_slice(&build_ogg_page(0x04, 1920, serial, 5, &[o_audio_2]));

        let mut opus_restored = Vec::new();
        reconstruct_raw_header(
            AudioFormat::Opus,
            &o_env,
            &opus_edited,
            &o_snap.original_audio_digest,
            &mut opus_restored,
        )
        .expect("reconstruct opus");
        assert_eq!(hex_sha256(&opus_restored), opus_orig_sha);
        assert_eq!(opus_restored, opus_orig);
    }

    #[test]
    fn mp4_moov_before_mdat_and_mdat_before_moov_round_trip_bit_exact() {
        let ftyp = mp4_box(b"ftyp", b"M4A \x00\x00\x00\x00M4A mp42isom");
        let moov_orig = mp4_box(b"moov", b"original_moov_with_stco_offsets");
        let moov_edited = mp4_box(b"moov", b"longer_edited_moov_box_with_new_ilst_atoms_12345");
        let mdat = mp4_box(b"mdat", b"AAC_OR_ALAC_AUDIO_PAYLOAD_BYTES_9876543210");

        // Case 1: moov before mdat
        let mut orig_a = Vec::new();
        orig_a.extend_from_slice(&ftyp);
        orig_a.extend_from_slice(&moov_orig);
        orig_a.extend_from_slice(&mdat);
        let sha_a = hex_sha256(&orig_a);

        let (snap_a, env_a) = capture_raw_header(AudioFormat::M4a, &orig_a).expect("capture a");
        assert_eq!(snap_a.header_kind, RawHeaderKind::Mp4BoxBlueprint);
        let mut edited_a = Vec::new();
        edited_a.extend_from_slice(&ftyp);
        edited_a.extend_from_slice(&moov_edited);
        edited_a.extend_from_slice(&mdat);

        let mut restored_a = Vec::new();
        reconstruct_raw_header(
            AudioFormat::M4a,
            &env_a,
            &edited_a,
            &snap_a.original_audio_digest,
            &mut restored_a,
        )
        .expect("reconstruct a");
        assert_eq!(hex_sha256(&restored_a), sha_a);
        assert_eq!(restored_a, orig_a);

        // Case 2: mdat before moov (and editor rewrote to fast-start moov before mdat!)
        let mut orig_b = Vec::new();
        orig_b.extend_from_slice(&ftyp);
        orig_b.extend_from_slice(&mdat);
        orig_b.extend_from_slice(&moov_orig);
        let sha_b = hex_sha256(&orig_b);

        let (snap_b, env_b) = capture_raw_header(AudioFormat::M4a, &orig_b).expect("capture b");
        let mut restored_b = Vec::new();
        reconstruct_raw_header(
            AudioFormat::M4a,
            &env_b,
            &edited_a,
            &snap_b.original_audio_digest,
            &mut restored_b,
        )
        .expect("reconstruct b");
        assert_eq!(hex_sha256(&restored_b), sha_b);
        assert_eq!(restored_b, orig_b);

        // Case 3: fragmented MP4 (moof) is refused cleanly.
        let mut fragmented = orig_a;
        fragmented.extend_from_slice(&mp4_box(b"moof", b"fragment_payload"));
        assert!(capture_raw_header(AudioFormat::M4a, &fragmented).is_err());
    }

    #[test]
    fn heal_mp3_preserves_unknown_frames_and_fails_closed_on_unparseable_header() {
        // Minimal unsynchronised ID3v2.4 tag carrying TIT2 + PRIV + UFID so
        // `heal_mp3` must rewrite the header via native `MpegFile::id3v2()`.
        let mut body = Vec::new();
        let push_v24_frame = |buf: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| {
            buf.extend_from_slice(id);
            let len = payload.len() as u32;
            buf.push(((len >> 21) & 0x7f) as u8);
            buf.push(((len >> 14) & 0x7f) as u8);
            buf.push(((len >> 7) & 0x7f) as u8);
            buf.push((len & 0x7f) as u8);
            buf.extend_from_slice(&[0, 0]);
            buf.extend_from_slice(payload);
        };
        push_v24_frame(&mut body, b"TIT2", b"\x03Song");
        push_v24_frame(&mut body, b"PRIV", b"owner.example\x00\x01\x02\x03");
        push_v24_frame(&mut body, b"UFID", b"http://musicbrainz.org\x00rec-123");

        let mut mp3 = Vec::new();
        let tag_size = body.len() as u32;
        // Flags 0x80 = unsynchronised -> forces header rewrite in heal_mp3.
        mp3.extend_from_slice(b"ID3\x04\x00\x80");
        mp3.push(((tag_size >> 21) & 0x7f) as u8);
        mp3.push(((tag_size >> 14) & 0x7f) as u8);
        mp3.push(((tag_size >> 7) & 0x7f) as u8);
        mp3.push((tag_size & 0x7f) as u8);
        mp3.extend_from_slice(&body);
        // Two consecutive valid MPEG-1 Layer III frames (417 bytes each at 128kbps 44.1kHz).
        let mut frame = vec![0u8; 417];
        frame[0] = 0xFF;
        frame[1] = 0xFB;
        frame[2] = 0x90;
        frame[3] = 0x00;
        mp3.extend_from_slice(&frame);
        mp3.extend_from_slice(&frame);

        let healed = heal_container_bytes(AudioFormat::Mp3, &mp3).expect("heal unsync mp3");
        let parsed = super::super::id3_bytes::parse_id3_deep(&healed)
            .expect("deep parse healed")
            .expect("id3 present");
        assert!(
            parsed.frames.iter().any(|f| f.id == "PRIV"),
            "PRIV frame must survive heal_mp3: {:?}",
            parsed.frames.iter().map(|f| &f.id).collect::<Vec<_>>()
        );
        assert!(
            parsed.frames.iter().any(|f| f.id == "UFID"),
            "UFID frame must survive heal_mp3"
        );

        // Corrupt ID3v2 header where lofty yields no tag must fail closed rather
        // than stripping the tag to 0 bytes.
        let mut bad = b"ID3\x02\x00\x00\x00\x00\x00\x04\xFF\xFF\xFF\xFF".to_vec();
        bad.extend_from_slice(&frame);
        bad.extend_from_slice(&frame);
        let err = heal_container_bytes(AudioFormat::Mp3, &bad);
        assert!(err.is_err(), "unparseable ID3v2 header must fail closed");
    }

    #[test]
    fn mp3_id3v23_footer_and_trailer_validation() {
        // 1. ID3v2.3 with footer flag (0x10) must skip the 10-byte `3DI` footer
        // to match `id3_bytes::id3v2_end`.
        let mut v23_with_footer = Vec::new();
        v23_with_footer.extend_from_slice(b"ID3\x03\x00\x10\x00\x00\x00\x00");
        v23_with_footer.extend_from_slice(b"3DI\x03\x00\x10\x00\x00\x00\x00");
        v23_with_footer.extend_from_slice(b"\xFF\xFB\x90\x00AUDIO");
        assert_eq!(
            id3v2_end(&v23_with_footer).expect("v23 footer"),
            20,
            "ID3v2.3 with 0x10 flag skips 10-byte 3DI footer"
        );

        // 2. False APEv2 footer with non-zero reserved bytes or header-flag bit
        // (0x2000_0000) must NOT be treated as a trailer.
        let mut audio = vec![0xAAu8; 64];
        let mut bad_ape_reserved = vec![0u8; 32];
        bad_ape_reserved[0..8].copy_from_slice(b"APETAGEX");
        bad_ape_reserved[8..12].copy_from_slice(&2000u32.to_le_bytes());
        bad_ape_reserved[12..16].copy_from_slice(&32u32.to_le_bytes());
        bad_ape_reserved[24] = 1; // non-zero reserved byte
        audio.extend_from_slice(&bad_ape_reserved);
        assert_eq!(
            mp3_trailer_start(&audio, 0),
            audio.len(),
            "APETAGEX with non-zero reserved bytes is not a valid APEv2 footer"
        );

        let mut audio2 = vec![0xBBu8; 64];
        let mut ape_header_as_footer = vec![0u8; 32];
        ape_header_as_footer[0..8].copy_from_slice(b"APETAGEX");
        ape_header_as_footer[8..12].copy_from_slice(&2000u32.to_le_bytes());
        ape_header_as_footer[12..16].copy_from_slice(&32u32.to_le_bytes());
        ape_header_as_footer[20..24].copy_from_slice(&0x2000_0000u32.to_le_bytes());
        audio2.extend_from_slice(&ape_header_as_footer);
        assert_eq!(
            mp3_trailer_start(&audio2, 0),
            audio2.len(),
            "APETAGEX with is-header bit set is not a valid footer"
        );

        // 3. Double ID3v1-like blocks: strip at most one ID3v1 trailer.
        let mut double_v1 = vec![0xCCu8; 64];
        for _ in 0..2 {
            let mut v1 = vec![0u8; 128];
            v1[0..3].copy_from_slice(b"TAG");
            double_v1.extend_from_slice(&v1);
        }
        assert_eq!(
            mp3_trailer_start(&double_v1, 0),
            64 + 128,
            "strip at most one ID3v1 trailer"
        );
    }

    #[test]
    fn heal_flac_fails_closed_on_unparseable_duplicate_vorbis_comment() {
        let streaminfo = vec![0u8; 34];
        let good_vc = encode_vorbis_comment_block("DN", &[("TITLE".to_owned(), "Keep".to_owned())])
            .expect("vc");
        // Truncated/corrupt VORBIS_COMMENT block (claims 9999-byte vendor).
        let corrupt_vc = vec![0x0F, 0x27, 0x00, 0x00, b'A'];
        let mut flac = b"fLaC".to_vec();
        flac.extend_from_slice(&flac_block(0, false, &streaminfo));
        flac.extend_from_slice(&flac_block(4, false, &good_vc));
        flac.extend_from_slice(&flac_block(4, true, &corrupt_vc));
        flac.extend_from_slice(b"AUDIO_FRAMES");

        assert!(
            heal_container_bytes(AudioFormat::Flac, &flac).is_err(),
            "unparseable duplicate VORBIS_COMMENT must fail closed"
        );
    }

    #[test]
    fn ogg_multiplexed_stream_is_refused_and_chained_bos_stops_stream0_seqno() {
        let serial0 = 0x1111_2222u32;
        let serial1 = 0x3333_4444u32;
        let head = b"OpusHead\x01\x02\x38\x01\x80\xBB\x00\x00\x00\x00\x00";
        let tags = b"OpusTags\x02\x00\x00\x00DN\x00\x00\x00\x00";

        // 1. Multiplexed second stream interleaved before stream 0 finishes headers.
        let mut mux = Vec::new();
        mux.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[head]));
        mux.extend_from_slice(&build_ogg_page(0x02, 0, serial1, 0, &[head]));
        mux.extend_from_slice(&build_ogg_page(0x00, 0, serial0, 1, &[tags]));
        mux.extend_from_slice(&build_ogg_page(0x04, 960, serial0, 2, &[b"AUDIO"]));
        assert!(
            parse_ogg_layout(&mux).is_err(),
            "multiplexed Ogg stream before audio_pages_start must be refused"
        );

        // 2. Chained stream reusing serial0 after stream 0 has no audio pages:
        // BOS of chained stream must stop stream 0's first_audio_seqno capture.
        let mut chained = Vec::new();
        chained.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[head]));
        chained.extend_from_slice(&build_ogg_page(0x04, 0, serial0, 1, &[tags]));
        // Chained stream starts with BOS (seqno 0) then its audio page (seqno 99).
        chained.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[head]));
        chained.extend_from_slice(&build_ogg_page(0x00, 0, serial0, 99, &[tags]));
        let layout = parse_ogg_layout(&chained).expect("chained layout parses");
        assert_eq!(
            layout.next_seqno, 2,
            "chained BOS must stop stream 0 first_audio_seqno capture"
        );
    }

    #[test]
    fn preview_buffer_heal_matches_full_file_heal_for_every_damaged_shape() {
        let ss = |n: usize| -> [u8; 4] { [21, 14, 7, 0].map(|s| ((n >> s) & 0x7F) as u8) };
        let cat = |parts: &[&[u8]]| parts.concat();
        let f24 = |id: &[u8; 4], fl: [u8; 2], b: &[u8]| cat(&[id, &ss(b.len()), &fl, b]);
        let f22 = |id: &[u8; 3], b: &[u8]| cat(&[id, &(b.len() as u32).to_be_bytes()[1..4], b]);
        let wrap = |v: u8, fl: u8, b: &[u8]| cat(&[&[b'I', b'D', b'3', v, 0, fl], &ss(b.len()), b]);
        let unsync = |data: &[u8]| -> Vec<u8> {
            let mut out = Vec::with_capacity(data.len() + 16);
            for (i, &b) in data.iter().enumerate() {
                out.push(b);
                if b == 0xFF && data.get(i + 1).copied().is_none_or(|n| n == 0 || n >= 0xE0) {
                    out.push(0);
                }
            }
            out
        };

        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        let audio = frame.repeat(170); // > 64 KiB so preview buffer stops short of EOF.
        let pic = b"\x00image/png\x00\x03front\x00\x89PNG\r\n\x1a\n\xFF\xE0fake";
        let base = cat(&[
            &f24(b"TIT2", [0, 0], b"\x03Orig Title"),
            &f24(b"APIC", [0, 0], pic),
        ]);
        let first = wrap(4, 0x80, &unsync(&f24(b"TIT2", [0, 0], b"\x03First Tag")));
        let second = wrap(
            4,
            0,
            &cat(&[
                &f24(b"TIT2", [0, 0], b"\x03Second"),
                &f24(b"APIC", [0, 0], pic),
            ]),
        );
        let padded = wrap(4, 0x80, &cat(&[&unsync(&base), &[0u8; 256]]));
        let ext_pad = cat(&[&[0u8; 512], &audio]);
        let trunc = cat(&[b"TENC", &ss(50), &[0, 0], b"\x03trun"]);
        let flag = f24(b"TENC", [0, 2], b"\x03Flag");
        let v22 = cat(&[
            &f22(b"TT2", b"\x00Orig Title"),
            &f22(b"PIC", b"\x00PNG\x03front\x00\x89PNG\r\n\x1a\nfake"),
        ]);
        let tiny = b"ID3\x02\x00\x00\x00\x00\x00\x08TT2\x00\x00\x02\x00A".to_vec();
        let win = super::super::id3_edit::MAX_PADDING_AFTER_TAG;

        let cases = [
            ("id3v22", wrap(2, 0, &v22), &[][..], audio.as_slice()),
            ("unsync", wrap(4, 0x80, &unsync(&base)), &[], &audio),
            (
                "ext_header",
                wrap(4, 0x40, &cat(&[&[0, 0, 0, 6, 1, 0], &base])),
                &[],
                &audio,
            ),
            (
                "truncated_frame",
                wrap(4, 0, &cat(&[&base, &trunc])),
                &[],
                &audio,
            ),
            (
                "frame_format_flag",
                wrap(4, 0, &cat(&[&base, &flag])),
                &[],
                &audio,
            ),
            ("tiny_tag", tiny, &[], &audio),
            ("internal_padding", padded.clone(), &[], &audio),
            ("external_padding", padded, &[], &ext_pad),
            ("two_leading_tags", first, &second, &audio),
            (
                "empty_first_before_second",
                wrap(2, 0, &[]),
                &second,
                &audio,
            ),
        ];
        for (label, t1, t2, tail) in cases {
            let lead = cat(&[&t1, t2]);
            let full = cat(&[&lead, tail]);
            let hp = heal_mp3(&cat(&[&lead, &tail[..tail.len().min(win)]])).expect(label);
            let hf = heal_mp3(&full).expect(label);
            let (pv2, fv2) = (id3v2_end(&hp).unwrap(), id3v2_end(&hf).unwrap());
            assert_eq!(hp[..pv2], hf[..fv2], "{label}: leading tag mismatch");
            assert_eq!(&hf[fv2..], &full[t1.len()..], "{label}: tail altered");
        }
        let corrupt = wrap(4, 0, &[0xFF, 0xFE, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert!(heal_mp3(&cat(&[&corrupt, &audio[..win]])).is_err());
        assert!(heal_mp3(&cat(&[&corrupt, &audio])).is_err());

        let flac_audio = b"FLAC_AUDIO_PAYLOAD_BYTES_1234567890";
        let si = flac_block(0, false, &[0u8; 34]);
        let v1 = flac_block(4, false, &vorbis_block("v1", &[("GENRE", "File Genre")]));
        let v2 = flac_block(4, true, &vorbis_block("v2", &[("TITLE", "Orig Title")]));
        let id3 = wrap(3, 0, &f24(b"TIT2", [0, 0], b"\x00Legacy"));
        for (label, prefix) in [
            ("flac_two_blocks", cat(&[b"fLaC", &si, &v1, &v2])),
            ("flac_leading_id3", cat(&[&id3, b"fLaC", &si, &v2])),
        ] {
            let hp = heal_flac(&prefix).expect(label);
            let hf = heal_flac(&cat(&[&prefix, flac_audio])).expect(label);
            let (_, audio_start) = flac_regions(&hf).expect("regions");
            assert_eq!(hp, hf[..audio_start], "{label}: header mismatch");
            assert_eq!(&hf[audio_start..], flac_audio, "{label}: audio altered");
        }
    }

    fn raw_vorbis_block(vendor: &[u8], pairs: &[&[u8]], framing_bit: bool) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        out.extend_from_slice(vendor);
        out.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
        for pair in pairs {
            out.extend_from_slice(&(pair.len() as u32).to_le_bytes());
            out.extend_from_slice(pair);
        }
        if framing_bit {
            out.push(0x01);
        }
        out
    }

    #[test]
    fn non_utf8_vorbis_heals_flac_ogg_opus_and_round_trips_bit_exact() {
        use super::super::vorbis::decode_legacy_vorbis_bytes;

        assert_eq!(decode_legacy_vorbis_bytes("café".as_bytes()), "café");
        assert_eq!(decode_legacy_vorbis_bytes(b"Coca\xEFne"), "Cocaïne");
        assert_eq!(
            decode_legacy_vorbis_bytes(b"\x80 \x93Hi\x94\x81"),
            "€ “Hi”\u{0081}"
        );

        // 1. Single-block FLAC: non-UTF-8 vendor + comment + intentional duplicate valid pair.
        let mut flac = b"fLaC".to_vec();
        flac.extend_from_slice(&flac_block(0, false, &[0u8; 34]));
        flac.extend_from_slice(&flac_block(
            4,
            true,
            &raw_vorbis_block(
                b"v\xEFndor",
                &[b"TITLE=Coca\xEFne", b"GENRE=Dub", b"GENRE=Dub", b"EMPTY="],
                false,
            ),
        ));
        flac.extend_from_slice(b"FLAC_AUDIO_SINGLE");
        assert!(needs_structural_healing(AudioFormat::Flac, &flac));
        let (snap, env) = capture_raw_header(AudioFormat::Flac, &flac).expect("capture flac");
        let healed = heal_container_bytes(AudioFormat::Flac, &flac).expect("heal flac");
        assert!(!needs_structural_healing(AudioFormat::Flac, &healed));
        let blocks = flac_block_list(&healed, 0).expect("blocks");
        let vc = blocks.iter().find(|(k, _)| *k == 4).expect("vc").1;
        let parsed = parse_vorbis_payload(vc).expect("healed utf8");
        assert_eq!(parsed.vendor, "vïndor");
        assert_eq!(
            parsed.pairs,
            vec![
                ("TITLE".to_owned(), "Cocaïne".to_owned()),
                ("GENRE".to_owned(), "Dub".to_owned()),
                ("GENRE".to_owned(), "Dub".to_owned()),
            ],
            "single-block heal must keep intentional duplicate values and drop empty values"
        );
        let mut restored = Vec::new();
        reconstruct_raw_header(
            AudioFormat::Flac,
            &env,
            &healed,
            &snap.original_audio_digest,
            &mut restored,
        )
        .expect("reconstruct flac");
        assert_eq!(restored, flac);

        // 2. Multi-block FLAC with non-UTF-8 in earlier block.
        let mut multi = b"fLaC".to_vec();
        multi.extend_from_slice(&flac_block(0, false, &[0u8; 34]));
        multi.extend_from_slice(&flac_block(
            4,
            false,
            &raw_vorbis_block(b"old", &[b"COMMENT=Coca\xEFne"], false),
        ));
        multi.extend_from_slice(&flac_block(
            4,
            true,
            &raw_vorbis_block(b"v\xEFndor2", &[b"TITLE=Track"], false),
        ));
        multi.extend_from_slice(b"FLAC_AUDIO_MULTI");
        assert!(needs_structural_healing(AudioFormat::Flac, &multi));
        let (msnap, menv) = capture_raw_header(AudioFormat::Flac, &multi).expect("capture multi");
        let mhealed = heal_container_bytes(AudioFormat::Flac, &multi).expect("heal multi");
        assert!(!needs_structural_healing(AudioFormat::Flac, &mhealed));
        let mut mrestored = Vec::new();
        reconstruct_raw_header(
            AudioFormat::Flac,
            &menv,
            &mhealed,
            &msnap.original_audio_digest,
            &mut mrestored,
        )
        .expect("reconstruct multi");
        assert_eq!(mrestored, multi);

        // 3. Corrupt FLAC comment payload with non-UTF-8 bytes (trailing non-zero after framing bit) is NOT healable.
        let mut corrupt_vc = raw_vorbis_block(b"v", &[b"TITLE=Coca\xEFne"], true);
        corrupt_vc.push(0x42);
        let mut corrupt_flac = b"fLaC".to_vec();
        corrupt_flac.extend_from_slice(&flac_block(0, false, &[0u8; 34]));
        corrupt_flac.extend_from_slice(&flac_block(4, true, &corrupt_vc));
        corrupt_flac.extend_from_slice(b"AUDIO");
        assert!(!needs_structural_healing(AudioFormat::Flac, &corrupt_flac));

        // 4. Ogg Vorbis: non-UTF-8 vendor + comment + large picture spanning >255 segments + chained stream + trailing garbage.
        let serial0 = 0x1020_3040u32;
        let serial1 = 0x5060_7080u32;
        let big_pic = format!("METADATA_BLOCK_PICTURE={}", "A".repeat(70_000));
        let v_id = b"\x01vorbis_id";
        let mut v_comment = b"\x03vorbis".to_vec();
        v_comment.extend_from_slice(&raw_vorbis_block(
            b"v\xEFndor",
            &[b"COMMENT=Coca\xEFne", big_pic.as_bytes(), b"CUSTOM=Stay"],
            true,
        ));
        let v_setup = b"\x05vorbis_setup";
        let mut seg_lacing = Vec::new();
        let mut rem = v_comment.as_slice();
        while rem.len() >= 255 {
            seg_lacing.push(255u8);
            rem = &rem[255..];
        }
        seg_lacing.push(rem.len() as u8);
        let first_segs = &seg_lacing[..255];
        let rest_segs = &seg_lacing[255..];
        let split_at = 255 * 255;
        let mut ogg = Vec::new();
        ogg.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[v_id]));
        ogg.extend_from_slice(&build_ogg_page_raw_lacing(
            0x00,
            u64::MAX,
            serial0,
            1,
            first_segs,
            &v_comment[..split_at],
        ));
        ogg.extend_from_slice(&build_ogg_page_raw_lacing(
            0x01,
            0,
            serial0,
            2,
            rest_segs,
            &v_comment[split_at..],
        ));
        ogg.extend_from_slice(&build_ogg_page(0x00, 0, serial0, 3, &[v_setup]));
        ogg.extend_from_slice(&build_ogg_page(0x00, 512, serial0, 4, &[b"vorbis_audio_1"]));
        ogg.extend_from_slice(&build_ogg_page(
            0x04,
            1024,
            serial0,
            5,
            &[b"vorbis_audio_2"],
        ));
        // Chained stream must remain verbatim.
        ogg.extend_from_slice(&build_ogg_page(0x02, 0, serial1, 0, &[v_id]));
        ogg.extend_from_slice(&build_ogg_page(0x04, 256, serial1, 1, &[b"chained_audio"]));
        let ogg_chained_slice = ogg[ogg.len()
            - build_ogg_page(0x02, 0, serial1, 0, &[v_id]).len()
            - build_ogg_page(0x04, 256, serial1, 1, &[b"chained_audio"]).len()..]
            .to_vec();
        ogg.extend_from_slice(b"TRAILING_JUNK");

        assert!(needs_structural_healing(AudioFormat::Ogg, &ogg));
        let (osnap, oenv) = capture_raw_header(AudioFormat::Ogg, &ogg).expect("capture ogg");
        let ohealed = heal_container_bytes(AudioFormat::Ogg, &ogg).expect("heal ogg");
        assert!(!needs_structural_healing(AudioFormat::Ogg, &ohealed));
        assert!(
            ohealed.ends_with(&ogg_chained_slice),
            "chained stream kept verbatim"
        );
        let mut opackets = Vec::new();
        ogg_packets(&ohealed, |stream, _, data| {
            if stream == 0 {
                opackets.push(data);
            }
            stream == 0
        })
        .expect("read healed ogg");
        let ocomment = parse_vorbis_payload(&opackets[1][7..]).expect("parse healed ogg comment");
        assert_eq!(ocomment.vendor, "vïndor");
        assert!(
            ocomment
                .pairs
                .contains(&("COMMENT".to_owned(), "Cocaïne".to_owned()))
        );
        assert!(
            ocomment
                .pairs
                .contains(&("CUSTOM".to_owned(), "Stay".to_owned()))
        );
        assert!(
            ocomment
                .pairs
                .iter()
                .any(|(k, v)| k == "METADATA_BLOCK_PICTURE" && v.len() == 70_000)
        );
        let mut orestored = Vec::new();
        reconstruct_raw_header(
            AudioFormat::Ogg,
            &oenv,
            &ohealed,
            &osnap.original_audio_digest,
            &mut orestored,
        )
        .expect("reconstruct ogg");
        assert_eq!(orestored, ogg);

        // 5. Ogg Opus: non-UTF-8 vendor + comment, no framing bit added.
        let o_head = b"OpusHead\x01\x02\x00\x00\x80\xBB\x00\x00\x00\x00\x00";
        let mut o_tags = b"OpusTags".to_vec();
        o_tags.extend_from_slice(&raw_vorbis_block(
            b"op\xEFs",
            &[b"COMMENT=Coca\xEFne", b"ARTIST=Keep"],
            false,
        ));
        let mut opus = Vec::new();
        opus.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[o_head]));
        opus.extend_from_slice(&build_ogg_page(0x00, 0, serial0, 1, &[&o_tags]));
        opus.extend_from_slice(&build_ogg_page(0x04, 960, serial0, 2, &[b"opus_audio"]));
        assert!(needs_structural_healing(AudioFormat::Opus, &opus));
        let (psnap, penv) = capture_raw_header(AudioFormat::Opus, &opus).expect("capture opus");
        let phealed = heal_container_bytes(AudioFormat::Opus, &opus).expect("heal opus");
        assert!(!needs_structural_healing(AudioFormat::Opus, &phealed));
        let mut ppackets = Vec::new();
        ogg_packets(&phealed, |stream, _, data| {
            if stream == 0 {
                ppackets.push(data);
            }
            stream == 0
        })
        .expect("read healed opus");
        let pcomment = parse_vorbis_payload(&ppackets[1][8..]).expect("parse healed opus");
        assert_eq!(pcomment.vendor, "opïs");
        assert_eq!(
            pcomment.pairs,
            vec![
                ("COMMENT".to_owned(), "Cocaïne".to_owned()),
                ("ARTIST".to_owned(), "Keep".to_owned()),
            ]
        );
        let mut prestored = Vec::new();
        reconstruct_raw_header(
            AudioFormat::Opus,
            &penv,
            &phealed,
            &psnap.original_audio_digest,
            &mut prestored,
        )
        .expect("reconstruct opus");
        assert_eq!(prestored, opus);

        // 6. Ogg with non-UTF-8 comment + audio sharing header page must fail closed (not healable).
        let mut bad_layout = Vec::new();
        bad_layout.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[o_head]));
        bad_layout.extend_from_slice(&build_ogg_page(0x04, 960, serial0, 1, &[&o_tags, b"audio"]));
        assert!(!needs_structural_healing(AudioFormat::Opus, &bad_layout));

        // 7. Ogg with non-UTF-8 comment + truncated trailing Ogg page must fail closed.
        let mut bad_tail = opus.clone();
        bad_tail.extend_from_slice(b"OggS\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x03\x00\x00\x00\x00\x00\x00\x00\x01\x0a123");
        assert!(!needs_structural_healing(AudioFormat::Opus, &bad_tail));
    }

    #[test]
    fn m4a_core_audio_digest_refuses_truncated_trailing_and_fragmented_boxes() {
        let make_box = |kind: &[u8; 4], payload: &[u8]| -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(payload);
            out
        };

        // 1. 1..=7-byte truncated header must fail closed.
        assert!(
            matches!(
                core_audio_digest(AudioFormat::M4a, b"junk"),
                Err(Refusal::NoByteInventory { .. })
            ),
            "truncated 4-byte MP4 must be refused"
        );

        // 2. Valid boxes followed by 1..=7 trailing unboxed bytes must fail closed.
        let mut valid = Vec::new();
        valid.extend_from_slice(&make_box(b"ftyp", b"M4A \x00\x00\x00\x00"));
        valid.extend_from_slice(&make_box(b"mdat", b"audio-bytes"));
        assert!(core_audio_digest(AudioFormat::M4a, &valid).is_ok());

        let mut with_tail = valid.clone();
        with_tail.extend_from_slice(b"tail");
        assert!(
            matches!(
                core_audio_digest(AudioFormat::M4a, &with_tail),
                Err(Refusal::NoByteInventory { .. })
            ),
            "trailing unboxed bytes after MP4 boxes must be refused"
        );

        // 3. Top-level fragmented MP4 `moof` box must fail closed.
        let mut fragmented = Vec::new();
        fragmented.extend_from_slice(&make_box(b"ftyp", b"M4A \x00\x00\x00\x00"));
        fragmented.extend_from_slice(&make_box(b"moof", b"frag"));
        fragmented.extend_from_slice(&make_box(b"mdat", b"audio-bytes"));
        assert!(
            matches!(
                core_audio_digest(AudioFormat::M4a, &fragmented),
                Err(Refusal::NoByteInventory { .. })
            ),
            "fragmented MP4 with top-level moof box must be refused"
        );
    }
}
