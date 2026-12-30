//! Technical probe and decode through symphonia.
//!
//! Sample rate, channel count, and codec come from the decode side.
//! Duration is decode-counted (every delivered sample is tallied), except
//! for ADTS, which uses the demux-count fallback:
//! packets x 1024 / rate, with no decode. Bitrate and bit depth ride along
//! from lofty's header parse, with v2's suppression rules (meaningful bit
//! depth only for lossless containers, and for M4A only when ALAC).
//!
//! Mid-stream decode wobbles are tolerated the way v2 tolerated fpcalc's
//! nonzero exit with output: the samples decoded so far stand, and
//! the partial flag tells downstream to corroborate before acting.

use std::path::Path;
use std::sync::OnceLock;

use lofty::file::AudioFile as _;
use symphonia::core::audio::GenericAudioBufferRef;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_ALAC, CODEC_ID_FLAC, CODEC_ID_PCM_F32BE, CODEC_ID_PCM_F32BE_PLANAR,
    CODEC_ID_PCM_F32LE, CODEC_ID_PCM_F32LE_PLANAR, CODEC_ID_PCM_F64BE, CODEC_ID_PCM_F64BE_PLANAR,
    CODEC_ID_PCM_F64LE, CODEC_ID_PCM_F64LE_PLANAR, CODEC_ID_PCM_S8, CODEC_ID_PCM_S8_PLANAR,
    CODEC_ID_PCM_S16BE, CODEC_ID_PCM_S16BE_PLANAR, CODEC_ID_PCM_S16LE, CODEC_ID_PCM_S16LE_PLANAR,
    CODEC_ID_PCM_S24BE, CODEC_ID_PCM_S24BE_PLANAR, CODEC_ID_PCM_S24LE, CODEC_ID_PCM_S24LE_PLANAR,
    CODEC_ID_PCM_S32BE, CODEC_ID_PCM_S32BE_PLANAR, CODEC_ID_PCM_S32LE, CODEC_ID_PCM_S32LE_PLANAR,
    CODEC_ID_PCM_U8, CODEC_ID_PCM_U8_PLANAR, CODEC_ID_PCM_U16BE, CODEC_ID_PCM_U16BE_PLANAR,
    CODEC_ID_PCM_U16LE, CODEC_ID_PCM_U16LE_PLANAR, CODEC_ID_PCM_U24BE, CODEC_ID_PCM_U24BE_PLANAR,
    CODEC_ID_PCM_U24LE, CODEC_ID_PCM_U24LE_PLANAR, CODEC_ID_PCM_U32BE, CODEC_ID_PCM_U32BE_PLANAR,
    CODEC_ID_PCM_U32LE, CODEC_ID_PCM_U32LE_PLANAR,
};
use symphonia::core::codecs::audio::{
    AudioCodecId, AudioCodecParameters, AudioDecoder, AudioDecoderOptions,
};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration as SymphoniaDuration, Timestamp};
use symphonia_adapter_libopus::OpusDecoder;

use super::{AudioFormat, TagsError, TrackFile, format_for_path};

/// Technical properties of the audio stream and file on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioInfo {
    pub duration_seconds: f64,
    /// Container-average kilobits per second (tags included).
    pub bitrate: u32,
    pub sample_rate: u32,
    pub channels: u32,
    pub file_format: String,
    pub file_size_bytes: u64,
    /// Meaningful bit depth, or `None` for lossy containers.
    pub bit_depth: Option<u8>,
}

/// Outcome of a streamed s16 PCM decode.
pub(crate) struct StreamS16End {
    /// True when a mid-stream error was tolerated.
    pub partial: bool,
}

/// Codec registry with every enabled symphonia codec plus Opus via the
/// libopus adapter (`symphonia-adapter-libopus`). Built once: the
/// contents never vary, and rebuilding per file churns the scan heap.
fn codec_registry() -> &'static CodecRegistry {
    static REGISTRY: OnceLock<CodecRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        registry.register_audio_decoder::<OpusDecoder>();
        registry
    })
}

/// Probe technical info. WMA is rejected before any byte is read.
pub fn probe(at: TrackFile<'_>) -> Result<AudioInfo, TagsError> {
    let path = at.path();
    let format = format_for_path(path)?;
    if format == AudioFormat::Aac {
        return probe_adts(at);
    }

    let opened = open_reader(at, format)?;
    let file_size_bytes = opened.size;
    let is_lossless_m4a = matches!(opened.params.codec, CODEC_ID_ALAC | CODEC_ID_FLAC);
    let fallback_bps = resolved_bits_per_sample(&opened.params);
    let (duration_seconds, sample_rate) = decode_count_duration(opened.reader, opened.params)
        .map_err(|reason| TagsError::Probe {
            path: path.display().to_string(),
            reason,
        })?;
    let bitrate = average_bitrate(file_size_bytes, duration_seconds);
    let bit_depth = bit_depth_for(at, format, is_lossless_m4a).or_else(|| {
        let lossless_container = matches!(format, AudioFormat::Flac | AudioFormat::Wav)
            || (format == AudioFormat::M4a && is_lossless_m4a);
        lossless_container
            .then_some(fallback_bps)
            .flatten()
            .and_then(|bps| u8::try_from(bps).ok())
            .filter(|&bps| bps > 0)
    });
    Ok(AudioInfo {
        duration_seconds,
        bitrate,
        sample_rate,
        channels: opened.channels,
        file_format: format.as_str().to_owned(),
        file_size_bytes,
        bit_depth,
    })
}

struct OpenStream {
    /// The file's size in bytes, 0 when it could not be read.
    size: u64,
    reader: Box<dyn FormatReader>,
    track_id: u32,
    params: AudioCodecParameters,
    sample_rate: u32,
    channels: u32,
    /// The samples per channel the stream says it holds, when it says.
    frames: Option<u64>,
}

/// Packet-count duration over an opened ADTS stream. Shared by the path
/// and shared-bytes probes so the fallback stays one implementation.
fn probe_adts_duration(
    mut reader: Box<dyn FormatReader>,
    track_id: u32,
    sample_rate: u32,
    path: &Path,
) -> Result<f64, TagsError> {
    let mut packets: u64 = 0;
    while let Ok(Some(packet)) = reader.next_packet() {
        if packet.track_id == track_id {
            packets += 1;
        }
    }
    if packets == 0 {
        return Err(TagsError::Probe {
            path: path.display().to_string(),
            reason: "no ADTS packets found".to_owned(),
        });
    }
    Ok(packets as f64 * 1024.0 / f64::from(sample_rate))
}

fn open_reader(at: TrackFile<'_>, format: AudioFormat) -> Result<OpenStream, TagsError> {
    let path = at.path();
    let file = at.open().map_err(|source| TagsError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    open_stream(Box::new(file), size, path, format)
}

fn open_stream(
    source: Box<dyn MediaSource>,
    size: u64,
    path: &Path,
    format: AudioFormat,
) -> Result<OpenStream, TagsError> {
    let source = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    hint.with_extension(format.as_str());
    let reader = symphonia::default::get_probe()
        .probe(
            &hint,
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|error| TagsError::Probe {
            path: path.display().to_string(),
            reason: error.to_string(),
        })?;
    let track = reader
        .default_track(TrackType::Audio)
        .ok_or_else(|| TagsError::Probe {
            path: path.display().to_string(),
            reason: "no default audio track".to_owned(),
        })?;
    let params = match track.codec_params.as_ref() {
        Some(CodecParameters::Audio(params)) => params.clone(),
        _ => {
            return Err(TagsError::Probe {
                path: path.display().to_string(),
                reason: "default track is not audio".to_owned(),
            });
        }
    };
    let sample_rate = params.sample_rate.ok_or_else(|| TagsError::Probe {
        path: path.display().to_string(),
        reason: "stream has no sample rate".to_owned(),
    })?;
    let channels = params
        .channels
        .as_ref()
        .map_or(0, |layout| layout.count() as u32);
    if channels == 0 {
        return Err(TagsError::Probe {
            path: path.display().to_string(),
            reason: "stream has no channels".to_owned(),
        });
    }
    let track_id = track.id;
    let frames = track.num_frames;
    Ok(OpenStream {
        size,
        reader,
        track_id,
        params,
        sample_rate,
        channels,
        frames,
    })
}

/// ADTS has no trustworthy container duration (symphonia's measured
/// 10x wrong), so duration comes from the packet count: every ADTS
/// frame carries exactly 1024 samples.
fn probe_adts(at: TrackFile<'_>) -> Result<AudioInfo, TagsError> {
    let opened = open_reader(at, AudioFormat::Aac)?;
    if opened.sample_rate == 0 {
        return Err(TagsError::Probe {
            path: at.path().display().to_string(),
            reason: "stream has sample rate 0".to_owned(),
        });
    }
    let file_size_bytes = opened.size;
    let duration_seconds = probe_adts_duration(
        opened.reader,
        opened.track_id,
        opened.sample_rate,
        at.path(),
    )?;
    Ok(AudioInfo {
        duration_seconds,
        bitrate: average_bitrate(file_size_bytes, duration_seconds),
        sample_rate: opened.sample_rate,
        channels: opened.channels,
        file_format: AudioFormat::Aac.as_str().to_owned(),
        file_size_bytes,
        bit_depth: None,
    })
}

/// Decode the whole default track and tally delivered samples. Slow for
/// long files, but exact everywhere container math is not.
fn decode_count_duration(
    mut reader: Box<dyn FormatReader>,
    params: AudioCodecParameters,
) -> Result<(f64, u32), String> {
    let track_id = reader
        .default_track(TrackType::Audio)
        .map(|track| track.id)
        .ok_or_else(|| "no default audio track".to_owned())?;
    let registry = codec_registry();
    let mut decoder = registry
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|error| error.to_string())?;
    let mut sample_rate = decoder
        .codec_params()
        .sample_rate
        .filter(|rate| *rate > 0)
        .or_else(|| params.sample_rate.filter(|rate| *rate > 0));
    let mut frames: u64 = 0;
    loop {
        let packet = match reader.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(SymphoniaError::IoError(_)) | Err(SymphoniaError::ResetRequired) => break,
            Err(error) => return Err(error.to_string()),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                if sample_rate.is_none() {
                    let rate = decoded.spec().rate();
                    if rate > 0 {
                        sample_rate = Some(rate);
                    }
                }
                frames += decoded.frames() as u64;
            }
            Err(SymphoniaError::DecodeError(_)) | Err(SymphoniaError::ResetRequired) => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    let sample_rate = sample_rate.ok_or_else(|| "stream has sample rate 0".to_owned())?;
    Ok((frames as f64 / f64::from(sample_rate), sample_rate))
}

/// Technical metadata of an opened audio stream before decoding begins.
#[derive(Debug, Clone)]
pub struct StreamMeta {
    pub format: AudioFormat,
    pub codec: AudioCodecId,
    pub extra_data: Option<Box<[u8]>>,
    pub bits_per_sample: Option<u32>,
    pub sample_rate: u32,
    pub channels: u32,
    pub expected_frames: Option<u64>,
    pub file_size: u64,
}

impl StreamMeta {
    /// True for lossless codecs (FLAC, ALAC, and uncompressed linear PCM).
    #[must_use]
    pub fn is_lossless(&self) -> bool {
        is_lossless_codec(self.codec)
    }

    /// True when the decoded stream is uncompressed integer PCM or lossless
    /// integer codec (excludes float PCM and lossy codecs).
    #[must_use]
    pub fn is_integer_lossless(&self) -> bool {
        self.is_lossless()
            && !matches!(
                self.codec,
                CODEC_ID_PCM_F32LE
                    | CODEC_ID_PCM_F32LE_PLANAR
                    | CODEC_ID_PCM_F32BE
                    | CODEC_ID_PCM_F32BE_PLANAR
                    | CODEC_ID_PCM_F64LE
                    | CODEC_ID_PCM_F64LE_PLANAR
                    | CODEC_ID_PCM_F64BE
                    | CODEC_ID_PCM_F64BE_PLANAR
            )
    }
}

/// Whether `codec` is a lossless codec (FLAC, ALAC, or linear PCM).
#[must_use]
pub fn is_lossless_codec(codec: AudioCodecId) -> bool {
    matches!(
        codec,
        CODEC_ID_FLAC
            | CODEC_ID_ALAC
            | CODEC_ID_PCM_S32LE
            | CODEC_ID_PCM_S32LE_PLANAR
            | CODEC_ID_PCM_S32BE
            | CODEC_ID_PCM_S32BE_PLANAR
            | CODEC_ID_PCM_S24LE
            | CODEC_ID_PCM_S24LE_PLANAR
            | CODEC_ID_PCM_S24BE
            | CODEC_ID_PCM_S24BE_PLANAR
            | CODEC_ID_PCM_S16LE
            | CODEC_ID_PCM_S16LE_PLANAR
            | CODEC_ID_PCM_S16BE
            | CODEC_ID_PCM_S16BE_PLANAR
            | CODEC_ID_PCM_S8
            | CODEC_ID_PCM_S8_PLANAR
            | CODEC_ID_PCM_U32LE
            | CODEC_ID_PCM_U32LE_PLANAR
            | CODEC_ID_PCM_U32BE
            | CODEC_ID_PCM_U32BE_PLANAR
            | CODEC_ID_PCM_U24LE
            | CODEC_ID_PCM_U24LE_PLANAR
            | CODEC_ID_PCM_U24BE
            | CODEC_ID_PCM_U24BE_PLANAR
            | CODEC_ID_PCM_U16LE
            | CODEC_ID_PCM_U16LE_PLANAR
            | CODEC_ID_PCM_U16BE
            | CODEC_ID_PCM_U16BE_PLANAR
            | CODEC_ID_PCM_U8
            | CODEC_ID_PCM_U8_PLANAR
            | CODEC_ID_PCM_F32LE
            | CODEC_ID_PCM_F32LE_PLANAR
            | CODEC_ID_PCM_F32BE
            | CODEC_ID_PCM_F32BE_PLANAR
            | CODEC_ID_PCM_F64LE
            | CODEC_ID_PCM_F64LE_PLANAR
            | CODEC_ID_PCM_F64BE
            | CODEC_ID_PCM_F64BE_PLANAR
    )
}

/// How a streamed decode ended, short of a hard error.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamEnd {
    /// A read stopped before the stream's end: either truncated or hit a
    /// transient I/O error (`truncated || transient_io`).
    pub cut_short: bool,
    /// The file ended early (unexpected EOF or fewer frames than declared
    /// beyond the container tolerance).
    pub truncated: bool,
    /// A transient OS I/O error (`EIO`, `EACCES`, `ETIMEDOUT`, etc.) stopped
    /// the read mid-stream.
    pub transient_io: bool,
    /// A packet did not decode or contained non-finite float samples.
    pub wobbled: bool,
    /// Total frames decoded across all packets.
    pub heard_frames: u64,
    /// Largest packet frame count decoded.
    pub largest_packet_frames: u64,
    /// True when the sink returned `false` to stop early.
    pub stopped_early: bool,
}

/// Parse ALAC `bitDepth` from the `ALACSpecificConfig` magic cookie in
/// `extra_data`, skipping optional leading `frma`/`alac` atom headers or
/// 4-byte version/flags prefixes.
pub(crate) fn parse_alac_bit_depth(extra: &[u8]) -> Option<u32> {
    let mut slice = extra;
    // Skip optional leading `frma` atom (size + "frma" + 4-byte format).
    if slice.len() >= 12 && &slice[4..8] == b"frma" {
        let atom_len = u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as usize;
        let skip = if atom_len >= 12 && atom_len <= slice.len() {
            atom_len
        } else {
            12
        };
        slice = &slice[skip..];
    }
    // Skip optional leading `alac` FullBox header (4-byte size + "alac" + 4-byte version/flags).
    if slice.len() >= 36 && &slice[4..8] == b"alac" {
        slice = &slice[12..];
    } else if slice.len() >= 28 && slice[0..4] == [0, 0, 0, 0] {
        // Optional 4-byte FullBox version/flags prefix without box size/type.
        slice = &slice[4..];
    }
    if slice.len() < 24 {
        return None;
    }
    let bps = slice[5];
    matches!(bps, 16 | 20 | 24 | 32).then_some(u32::from(bps))
}

/// Extract the 34-byte FLAC `STREAMINFO` payload from Symphonia `extra_data`,
/// stripping the 4-byte metadata block header (`dfLa` in MP4) when present.
pub(crate) fn flac_streaminfo(extra: &[u8]) -> Option<&[u8; 34]> {
    let slice = if extra.len() >= 38 && (extra[0] & 0x7F) == 0 {
        let block_len =
            (usize::from(extra[1]) << 16) | (usize::from(extra[2]) << 8) | usize::from(extra[3]);
        if block_len == 34 {
            &extra[4..38]
        } else {
            &extra[..34]
        }
    } else if extra.len() >= 34 {
        &extra[..34]
    } else {
        return None;
    };
    slice.try_into().ok()
}

/// Parse FLAC `bits_per_sample` from a 34-byte `STREAMINFO` block (raw or
/// prefixed with its 4-byte metadata block header, as seen in FLAC-in-MP4).
pub(crate) fn parse_flac_bit_depth(extra: &[u8]) -> Option<u32> {
    let info = flac_streaminfo(extra)?;
    let packed = u64::from_be_bytes(info[10..18].try_into().ok()?);
    let bps = (((packed >> 36) & 0x1F) + 1) as u32;
    (1..=32).contains(&bps).then_some(bps)
}

/// Resolve container bit depth from Symphonia codec parameters, falling back to
/// ALAC magic-cookie and FLAC STREAMINFO parsing when Symphonia omits it.
fn resolved_bits_per_sample(params: &AudioCodecParameters) -> Option<u32> {
    params
        .bits_per_sample
        .or(params.bits_per_coded_sample)
        .filter(|&bps| bps > 0)
        .or_else(|| {
            let extra = params.extra_data.as_deref()?;
            if params.codec == CODEC_ID_ALAC {
                parse_alac_bit_depth(extra)
            } else if params.codec == CODEC_ID_FLAC {
                parse_flac_bit_depth(extra)
            } else {
                None
            }
        })
}

/// Recognize trailing metadata or stale tagger bytes that may legally follow a
/// complete final FLAC frame without indicating truncated audio.
fn tail_is_recognized_trailing(tail: &[u8]) -> bool {
    if tail.is_empty() {
        return false;
    }
    if tail.len() == 128 && tail.starts_with(b"TAG") {
        return true;
    }
    if tail.starts_with(b"APETAGEX") || tail.starts_with(b"LYRICSBEGIN") {
        return true;
    }
    if tail.iter().all(|&b| b == 0) {
        return true;
    }
    // Stale copy of an earlier FLAC frame left behind by a tagger.
    if tail.len() >= 2 && tail[0] == 0xFF && (tail[1] == 0xF8 || tail[1] == 0xF9) {
        return true;
    }
    false
}

/// Verify whether a FLAC file that stopped with <= 1 block left actually
/// contains a complete, Symphonia-decodable final FLAC frame reaching
/// `expected_frames`, immediately followed by recognized trailing bytes
/// (ID3v1, APEv2, Lyrics3, zero padding, or a stale tagger frame copy).
/// Genuine 1-block or mid-block truncations fail this check and report
/// `Truncated`.
fn flac_has_complete_final_frame_before_trailing(
    at: TrackFile<'_>,
    decoder: &mut dyn AudioDecoder,
    track_id: u32,
    heard_frames: u64,
    expected_frames: u64,
    block_size: u64,
) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let remaining_frames = expected_frames.saturating_sub(heard_frames);
    if remaining_frames == 0 {
        return true;
    }
    let Ok(mut file) = at.open() else {
        return false;
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return false;
    };
    if len < 16 {
        return false;
    }
    let read_len = len.min(65_536) as usize;
    if file.seek(SeekFrom::Start(len - read_len as u64)).is_err() {
        return false;
    }
    let mut buf = vec![0u8; read_len];
    if file.read_exact(&mut buf).is_err() {
        return false;
    }
    let mut i = 0usize;
    while i + 8 < buf.len() {
        if buf[i] != 0xFF || (buf[i + 1] != 0xF8 && buf[i + 1] != 0xF9) {
            i += 1;
            continue;
        }
        let variable = (buf[i + 1] & 1) != 0;
        let bs_code = buf[i + 2] >> 4;
        let sr_code = buf[i + 2] & 0x0F;
        if bs_code == 0 || sr_code == 0x0F || (buf[i + 3] & 1) != 0 {
            i += 1;
            continue;
        }
        let Some((coded_num, num_len)) = decode_flac_utf8(&buf[i + 4..]) else {
            i += 1;
            continue;
        };
        let bs_extra = match bs_code {
            6 => 1,
            7 => 2,
            _ => 0,
        };
        let sr_extra = match sr_code {
            12 => 1,
            13 | 14 => 2,
            _ => 0,
        };
        let crc8_at = i + 4 + num_len + bs_extra + sr_extra;
        if crc8_at >= buf.len() {
            i += 1;
            continue;
        }
        if flac_crc8(&buf[i..crc8_at]) != buf[crc8_at] {
            i += 1;
            continue;
        }
        let start_sample = if variable {
            coded_num
        } else {
            coded_num.saturating_mul(block_size)
        };
        if start_sample != heard_frames {
            i += 1;
            continue;
        }
        // Scan for a CRC-16 == 0 boundary strictly before EOF where the bytes
        // after it are recognized trailing metadata/padding AND Symphonia's
        // FLAC decoder decodes the candidate frame to the exact remaining
        // frame count.
        let mut crc = 0u16;
        let min_end = crc8_at + 4;
        for (pos, &byte) in buf[i..buf.len() - 1].iter().enumerate() {
            crc = flac_crc16_byte(crc, byte);
            let frame_end = i + pos + 1;
            if frame_end >= min_end && crc == 0 && tail_is_recognized_trailing(&buf[frame_end..]) {
                decoder.reset();
                let candidate = Packet::new(
                    track_id,
                    Timestamp::ZERO,
                    SymphoniaDuration::ZERO,
                    &buf[i..frame_end],
                );
                if let Ok(decoded) = decoder.decode(&candidate)
                    && decoded.frames() as u64 == remaining_frames
                {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn decode_flac_utf8(bytes: &[u8]) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    if first & 0x80 == 0 {
        return Some((u64::from(first), 1));
    }
    let leading = first.leading_ones() as usize;
    if !(2..=7).contains(&leading) || bytes.len() < leading {
        return None;
    }
    let mask = if leading == 7 {
        0u8
    } else {
        (1u8 << (7 - leading)) - 1
    };
    let mut val = u64::from(first & mask);
    for &b in &bytes[1..leading] {
        if b & 0xC0 != 0x80 {
            return None;
        }
        val = (val << 6) | u64::from(b & 0x3F);
    }
    Some((val, leading))
}

fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn flac_crc16_byte(mut crc: u16, byte: u8) -> u16 {
    crc ^= u16::from(byte) << 8;
    for _ in 0..8 {
        crc = if (crc & 0x8000) != 0 {
            (crc << 1) ^ 0x8005
        } else {
            crc << 1
        };
    }
    crc
}

/// True only when Symphonia's `track.num_frames` represents an exact container
/// sample count rather than a bitrate-based estimate (ADTS, headerless VBR MP3,
/// or lossy MP4 with edit lists / HE-AAC).
fn has_exact_frame_count(
    at: TrackFile<'_>,
    format: AudioFormat,
    codec: AudioCodecId,
    frames: Option<u64>,
) -> bool {
    if !frames.is_some_and(|f| f > 0) {
        return false;
    }
    match format {
        AudioFormat::Flac | AudioFormat::Wav | AudioFormat::Ogg | AudioFormat::Opus => true,
        AudioFormat::M4a => matches!(codec, CODEC_ID_ALAC | CODEC_ID_FLAC),
        AudioFormat::Mp3 => super::mpeg_length::length_measured(at).unwrap_or(false),
        AudioFormat::Aac => false,
    }
}

/// Decode a file one packet at a time, first handing `StreamMeta` to `on_open`,
/// then handing each packet's raw [`GenericAudioBufferRef`] and contiguous
/// planar `f32` scratch slices (`&[Vec<f32>]`, one `Vec<f32>` per channel) to
/// `sink`. Nothing larger than one packet is held. `sink` answers `false` to
/// stop early.
pub fn decode_stream_raw<S>(
    at: TrackFile<'_>,
    format: AudioFormat,
    on_open: impl FnOnce(&StreamMeta) -> S,
    sink: impl FnMut(&mut S, u32, u32, &GenericAudioBufferRef<'_>, &[Vec<f32>]) -> bool,
) -> Result<(S, StreamEnd), TagsError> {
    decode_stream_raw_opts(at, format, true, on_open, sink)
}

/// Variant of [`decode_stream_raw`] allowing callers that only inspect raw
/// decoded integer buffers (such as FLAC MD5-only verification) to skip the
/// `f32` planar conversion pass.
pub fn decode_stream_raw_opts<S>(
    at: TrackFile<'_>,
    format: AudioFormat,
    need_planar_f32: bool,
    on_open: impl FnOnce(&StreamMeta) -> S,
    mut sink: impl FnMut(&mut S, u32, u32, &GenericAudioBufferRef<'_>, &[Vec<f32>]) -> bool,
) -> Result<(S, StreamEnd), TagsError> {
    let path = at.path();
    let opened = open_reader(at, format).map_err(|error| match error {
        TagsError::Probe { reason, .. } => TagsError::Decode {
            path: path.display().to_string(),
            reason,
        },
        other => other,
    })?;
    let exact_frames = has_exact_frame_count(at, format, opened.params.codec, opened.frames);
    let meta = StreamMeta {
        format,
        codec: opened.params.codec,
        extra_data: opened.params.extra_data.clone(),
        bits_per_sample: resolved_bits_per_sample(&opened.params),
        sample_rate: opened.sample_rate,
        channels: opened.channels,
        expected_frames: opened.frames,
        file_size: opened.size,
    };
    let is_lossless = meta.is_lossless();
    let mut state = on_open(&meta);

    let mut decoder = codec_registry()
        .make_audio_decoder(&opened.params, &AudioDecoderOptions::default())
        .map_err(|error| TagsError::Decode {
            path: path.display().to_string(),
            reason: error.to_string(),
        })?;
    let mut reader = opened.reader;
    let mut planar: Vec<Vec<f32>> = Vec::new();
    let mut end = StreamEnd::default();
    let mut any = false;
    let mut effective_rate = opened.sample_rate;
    loop {
        let packet = match reader.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => {
                if exact_frames && let Some(expected) = opened.frames.filter(|&f| f > 0) {
                    let trunc_tolerance = if is_lossless {
                        end.largest_packet_frames.max(4096)
                    } else {
                        end.largest_packet_frames
                            .saturating_mul(2)
                            .max(u64::from(effective_rate.max(1)))
                    };
                    if expected.saturating_sub(end.heard_frames) > trunc_tolerance {
                        end.truncated = true;
                        end.cut_short = true;
                    }
                }
                break;
            }
            Err(SymphoniaError::IoError(err)) => {
                match err.kind() {
                    std::io::ErrorKind::UnexpectedEof => {
                        // Never mask a genuine 1-block or mid-block truncation.
                        // Only forgive `UnexpectedEof` when all expected frames
                        // were already decoded, OR when a FLAC has a verified
                        // Symphonia-decodable final frame immediately followed
                        // by recognized trailing bytes (ID3v1, APEv2, Lyrics3,
                        // zero padding, or stale tagger frame copy).
                        let all_frames_decoded = exact_frames
                            && opened
                                .frames
                                .is_some_and(|frames| frames > 0 && end.heard_frames >= frames);
                        let trailing_after_complete_flac = format == AudioFormat::Flac
                            && opened.frames.is_some_and(|frames| {
                                frames > 0
                                    && frames > end.heard_frames
                                    && frames.saturating_sub(end.heard_frames)
                                        <= end.largest_packet_frames
                                    && flac_has_complete_final_frame_before_trailing(
                                        at,
                                        &mut *decoder,
                                        opened.track_id,
                                        end.heard_frames,
                                        frames,
                                        end.largest_packet_frames,
                                    )
                            });
                        if !(all_frames_decoded || trailing_after_complete_flac) {
                            end.truncated = true;
                            end.cut_short = true;
                        }
                    }
                    std::io::ErrorKind::InvalidData => {
                        end.wobbled = true;
                    }
                    _ => {
                        end.transient_io = true;
                        end.cut_short = true;
                    }
                }
                break;
            }
            // A non-IO demux error is a truncated stream unless all expected
            // frames were already decoded or a FLAC file has a verified
            // complete final frame before recognized trailing bytes.
            Err(_) => {
                let all_frames_decoded = exact_frames
                    && opened
                        .frames
                        .is_some_and(|frames| frames > 0 && end.heard_frames >= frames);
                let trailing_after_complete_flac = format == AudioFormat::Flac
                    && opened.frames.is_some_and(|frames| {
                        frames > 0
                            && frames > end.heard_frames
                            && frames.saturating_sub(end.heard_frames) <= end.largest_packet_frames
                            && flac_has_complete_final_frame_before_trailing(
                                at,
                                &mut *decoder,
                                opened.track_id,
                                end.heard_frames,
                                frames,
                                end.largest_packet_frames,
                            )
                    });
                if !(all_frames_decoded || trailing_after_complete_flac) {
                    end.truncated = true;
                    end.cut_short = true;
                }
                break;
            }
        };
        if packet.track_id != opened.track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = decoded.spec();
                let rate = match spec.rate() {
                    0 => opened.sample_rate,
                    rate => rate,
                };
                if rate == 0 {
                    return Err(TagsError::Decode {
                        path: path.display().to_string(),
                        reason: "stream has sample rate 0".to_owned(),
                    });
                }
                effective_rate = rate;
                let channels = spec.channels().count().max(1);
                let frames = decoded.frames();
                end.heard_frames += frames as u64;
                end.largest_packet_frames = end.largest_packet_frames.max(frames as u64);
                if frames == 0 {
                    continue;
                }
                if need_planar_f32 {
                    if planar.len() != channels {
                        planar.resize_with(channels, Vec::new);
                    }
                    for plane in &mut planar {
                        plane.clear();
                        plane.resize(frames, 0.0);
                    }
                    decoded.copy_to_slice_planar(&mut planar);
                    if matches!(
                        decoded,
                        GenericAudioBufferRef::F32(_) | GenericAudioBufferRef::F64(_)
                    ) && planar
                        .iter()
                        .any(|plane| plane.iter().any(|sample| !sample.is_finite()))
                    {
                        end.wobbled = true;
                        break;
                    }
                }
                any = true;
                if !sink(&mut state, rate, channels as u32, &decoded, &planar) {
                    end.stopped_early = true;
                    break;
                }
            }
            Err(SymphoniaError::DecodeError(_)) | Err(SymphoniaError::ResetRequired) => {
                let all_frames_decoded = exact_frames
                    && opened
                        .frames
                        .is_some_and(|frames| frames > 0 && end.heard_frames >= frames);
                if !all_frames_decoded {
                    end.wobbled = true;
                }
                break;
            }
            Err(SymphoniaError::IoError(err)) => {
                match err.kind() {
                    std::io::ErrorKind::UnexpectedEof => {
                        let all_frames_decoded = exact_frames
                            && opened
                                .frames
                                .is_some_and(|frames| frames > 0 && end.heard_frames >= frames);
                        if !all_frames_decoded {
                            end.truncated = true;
                            end.cut_short = true;
                        }
                    }
                    std::io::ErrorKind::InvalidData => {
                        end.wobbled = true;
                    }
                    _ => {
                        end.transient_io = true;
                        end.cut_short = true;
                    }
                }
                break;
            }
            Err(_) => {
                end.wobbled = true;
                break;
            }
        }
    }
    if !any && !end.transient_io {
        return Err(TagsError::Decode {
            path: path.display().to_string(),
            reason: "decoder produced no samples".to_owned(),
        });
    }
    Ok((state, end))
}

/// Decode a file one packet at a time, handing each block of interleaved
/// samples (scaled to -1..1) to `sink` with the sample rate and channel
/// count. Nothing larger than one packet is held. `sink` answers false to
/// stop early.
pub fn decode_stream(
    at: TrackFile<'_>,
    format: AudioFormat,
    mut sink: impl FnMut(u32, u32, &[f32]) -> bool,
) -> Result<StreamEnd, TagsError> {
    let mut block: Vec<f32> = Vec::new();
    let ((), end) = decode_stream_raw(
        at,
        format,
        |_| {},
        |_, rate, channels, _, planar| {
            let frames = planar.first().map_or(0, Vec::len);
            let ch = channels as usize;
            block.clear();
            block.resize(frames * ch, 0.0);
            for (c, plane) in planar.iter().enumerate() {
                for (f, &sample) in plane.iter().enumerate() {
                    block[f * ch + c] = sample;
                }
            }
            sink(rate, channels, &block)
        },
    )?;
    Ok(end)
}

/// Decode one packet at a time into a reusable interleaved s16 scratch buffer,
/// stopping after `max_seconds` of audio or when `sink` returns `Ok(false)`.
/// Tolerates mid-stream `DecodeError` / `ResetRequired` with `partial = true`
/// and continues to subsequent packets; a decode that yields nothing at all is
/// a hard error.
pub(crate) fn stream_pcm_s16<S>(
    at: TrackFile<'_>,
    format: AudioFormat,
    max_seconds: Option<f64>,
    mut on_open: impl FnMut(u32, u32) -> Result<S, TagsError>,
    mut sink: impl FnMut(&mut S, &[i16]) -> Result<bool, TagsError>,
) -> Result<(S, StreamS16End), TagsError> {
    let path = at.path();
    let opened = open_reader(at, format).map_err(|error| match error {
        TagsError::Probe { reason, .. } => TagsError::Decode {
            path: path.display().to_string(),
            reason,
        },
        other => other,
    })?;
    let registry = codec_registry();
    let mut decoder = registry
        .make_audio_decoder(&opened.params, &AudioDecoderOptions::default())
        .map_err(|error| TagsError::Decode {
            path: path.display().to_string(),
            reason: error.to_string(),
        })?;
    let mut reader = opened.reader;
    let mut sample_rate = decoder
        .codec_params()
        .sample_rate
        .filter(|rate| *rate > 0)
        .or((opened.sample_rate > 0).then_some(opened.sample_rate));
    let mut sample_cap = sample_rate
        .and_then(|rate| max_seconds.map(|seconds| (seconds * f64::from(rate)).ceil() as usize));
    let mut chunk: Vec<i16> = Vec::new();
    let mut state: Option<S> = None;
    let mut total_frames: usize = 0;
    let mut partial = false;
    loop {
        let packet = match reader.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(SymphoniaError::IoError(_)) | Err(SymphoniaError::ResetRequired) => break,
            Err(_) => {
                partial = true;
                break;
            }
        };
        if packet.track_id != opened.track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let rate = match sample_rate {
                    Some(rate) => rate,
                    None => {
                        let rate = decoded.spec().rate();
                        if rate == 0 {
                            return Err(TagsError::Decode {
                                path: path.display().to_string(),
                                reason: "stream has sample rate 0".to_owned(),
                            });
                        }
                        sample_rate = Some(rate);
                        sample_cap =
                            max_seconds.map(|seconds| (seconds * f64::from(rate)).ceil() as usize);
                        rate
                    }
                };
                let frames = decoded.frames();
                if frames == 0 {
                    continue;
                }
                let channels = decoded.spec().channels().count().max(1);
                let required = frames * channels;
                chunk.resize(required, 0);
                decoded.copy_to_slice_interleaved(&mut chunk);
                let keep_frames = match sample_cap {
                    Some(cap) => frames.min(cap.saturating_sub(total_frames)),
                    None => frames,
                };
                if keep_frames > 0 {
                    let s = match state.as_mut() {
                        Some(existing) => existing,
                        None => state.insert(on_open(rate, opened.channels)?),
                    };
                    let keep_going = sink(s, &chunk[..keep_frames * channels])?;
                    total_frames += keep_frames;
                    if !keep_going {
                        break;
                    }
                }
            }
            Err(SymphoniaError::DecodeError(_)) | Err(SymphoniaError::ResetRequired) => {
                partial = true;
                continue;
            }
            Err(_) => {
                partial = true;
                break;
            }
        }
        if sample_cap.is_some_and(|cap| total_frames >= cap) {
            break;
        }
    }
    let Some(state) = state.filter(|_| total_frames > 0) else {
        return Err(TagsError::Decode {
            path: path.display().to_string(),
            reason: "decoder produced no samples".to_owned(),
        });
    };
    let _ = sample_rate.ok_or_else(|| TagsError::Decode {
        path: path.display().to_string(),
        reason: "stream has sample rate 0".to_owned(),
    })?;
    Ok((state, StreamS16End { partial }))
}

/// Container-average bitrate. Packet-byte tallying is not available:
/// symphonia 0.6 demuxers do not populate packet payload sizes uniformly
/// (the OGG reader yields one-byte packet shells), so the reliable uniform
/// figure divides the whole file by the decode-counted duration.
fn average_bitrate(file_size_bytes: u64, duration_seconds: f64) -> u32 {
    if duration_seconds <= 0.0 {
        return 0;
    }
    (file_size_bytes as f64 * 8.0 / duration_seconds / 1000.0).round() as u32
}

/// Bit depth from lofty's header parse with v2's suppression rules: only
/// for lossless containers (FLAC/WAV), and for M4A only when ALAC.
fn bit_depth_for(at: TrackFile<'_>, format: AudioFormat, is_alac: bool) -> Option<u8> {
    let lossy = match format {
        AudioFormat::Flac | AudioFormat::Wav => false,
        AudioFormat::M4a => !is_alac,
        _ => true,
    };
    if lossy {
        return None;
    }
    let file = at.open().ok()?;
    let file_type = lofty::file::FileType::from_path(at.path())?;
    lofty::probe::Probe::with_file_type(std::io::BufReader::new(file), file_type)
        .read()
        .ok()
        .and_then(|tagged| tagged.properties().bit_depth())
        .filter(|depth| *depth > 0)
}
