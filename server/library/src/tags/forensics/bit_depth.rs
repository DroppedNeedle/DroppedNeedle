//! Exact MSB-normalized effective bit depth across all Symphonia integer
//! sample variants (`S32`, `U32`, `S24`, `U24`, `S16`, `U16`, `S8`, `U8`).
//!
//! Zero-padded 16-bit audio stored inside a 24-bit container (FLAC, ALAC, or
//! WAV `S24`) has all 16 lower bits of the MSB-aligned 32-bit word equal to 0,
//! yielding `effective_bit_depth <= 16` and `bit_depth_padded = true`. Genuine
//! 20-bit HDCD/SBM masters report `effective_bit_depth = 20` and are not
//! flagged as padded. Float PCM, lossy codecs, and digital silence return
//! `(None, None)`.

use symphonia::core::audio::{Audio as _, GenericAudioBufferRef};
use symphonia::core::codecs::audio::well_known::{CODEC_ID_ALAC, CODEC_ID_FLAC};

use crate::tags::probe::StreamMeta;

/// Streaming effective bit-depth detector.
pub(crate) struct BitDepthSink {
    active: bool,
    allow_infer: bool,
    container_bps: Option<u32>,
    inferred_bps: Option<u32>,
    or_mask: u32,
    saw_integer: bool,
    saw_float: bool,
}

impl BitDepthSink {
    #[must_use]
    pub(crate) fn new(meta: &StreamMeta) -> Self {
        Self {
            active: meta.is_integer_lossless(),
            // ALAC and FLAC always decode into MSB-aligned S32 buffers regardless
            // of container bit depth, so inferring 32-bit from S32 would falsely
            // flag genuine 16-bit files as padded whenever container bps is absent.
            allow_infer: !matches!(meta.codec, CODEC_ID_ALAC | CODEC_ID_FLAC),
            container_bps: meta.bits_per_sample,
            inferred_bps: None,
            or_mask: 0,
            saw_integer: false,
            saw_float: false,
        }
    }

    /// Feed one raw decoded Symphonia buffer.
    pub(crate) fn feed(&mut self, buf: &GenericAudioBufferRef<'_>) {
        if !self.active || self.saw_float {
            return;
        }
        let mut mask = self.or_mask;
        match buf {
            GenericAudioBufferRef::S32(audio) => {
                self.saw_integer = true;
                self.inferred_bps.get_or_insert(32);
                for ch in 0..audio.spec().channels().count() {
                    if let Some(plane) = audio.plane(ch) {
                        for &s in plane {
                            mask |= s as u32;
                        }
                    }
                }
            }
            GenericAudioBufferRef::U32(audio) => {
                self.saw_integer = true;
                self.inferred_bps.get_or_insert(32);
                for ch in 0..audio.spec().channels().count() {
                    if let Some(plane) = audio.plane(ch) {
                        for &s in plane {
                            mask |= s ^ 0x8000_0000;
                        }
                    }
                }
            }
            GenericAudioBufferRef::S24(audio) => {
                self.saw_integer = true;
                self.inferred_bps.get_or_insert(24);
                for ch in 0..audio.spec().channels().count() {
                    if let Some(plane) = audio.plane(ch) {
                        for &s in plane {
                            mask |= (s.inner() as u32) << 8;
                        }
                    }
                }
            }
            GenericAudioBufferRef::U24(audio) => {
                self.saw_integer = true;
                self.inferred_bps.get_or_insert(24);
                for ch in 0..audio.spec().channels().count() {
                    if let Some(plane) = audio.plane(ch) {
                        for &s in plane {
                            mask |= (s.inner() ^ 0x0080_0000) << 8;
                        }
                    }
                }
            }
            GenericAudioBufferRef::S16(audio) => {
                self.saw_integer = true;
                self.inferred_bps.get_or_insert(16);
                for ch in 0..audio.spec().channels().count() {
                    if let Some(plane) = audio.plane(ch) {
                        for &s in plane {
                            mask |= (s as i32 as u32) << 16;
                        }
                    }
                }
            }
            GenericAudioBufferRef::U16(audio) => {
                self.saw_integer = true;
                self.inferred_bps.get_or_insert(16);
                for ch in 0..audio.spec().channels().count() {
                    if let Some(plane) = audio.plane(ch) {
                        for &s in plane {
                            mask |= ((s ^ 0x8000) as u32) << 16;
                        }
                    }
                }
            }
            GenericAudioBufferRef::S8(audio) => {
                self.saw_integer = true;
                self.inferred_bps.get_or_insert(8);
                for ch in 0..audio.spec().channels().count() {
                    if let Some(plane) = audio.plane(ch) {
                        for &s in plane {
                            mask |= (s as i32 as u32) << 24;
                        }
                    }
                }
            }
            GenericAudioBufferRef::U8(audio) => {
                self.saw_integer = true;
                self.inferred_bps.get_or_insert(8);
                for ch in 0..audio.spec().channels().count() {
                    if let Some(plane) = audio.plane(ch) {
                        for &s in plane {
                            mask |= ((s ^ 0x80) as u32) << 24;
                        }
                    }
                }
            }
            GenericAudioBufferRef::F32(_) | GenericAudioBufferRef::F64(_) => {
                self.saw_float = true;
            }
        }
        self.or_mask = mask;
    }

    /// Conclude analysis, returning `(effective_bit_depth, bit_depth_padded)`.
    #[must_use]
    pub(crate) fn finish(self) -> (Option<u8>, Option<bool>) {
        if !self.active || self.saw_float || !self.saw_integer || self.or_mask == 0 {
            return (None, None);
        }
        let container = self
            .container_bps
            .or_else(|| self.allow_infer.then_some(self.inferred_bps).flatten());
        let Some(container) = container else {
            return (None, None);
        };
        let raw_effective = 32 - self.or_mask.trailing_zeros();
        let effective = raw_effective.min(container).clamp(1, 64) as u8;
        let padded = container >= 24 && effective <= 16;
        (Some(effective), Some(padded))
    }
}
