//! RFC 9639 section 8.2 FLAC `STREAMINFO` MD5 verification over decoded PCM.
//!
//! Symphonia's FLAC decoder shifts every decoded sample left by `32 - bps`
//! into MSB-aligned `S32`. Arithmetic right-shift recovers the exact
//! sign-extended RFC 9639 integer sample, which is packed little-endian into
//! `ceil(bps / 8)` bytes per sample and fed into `-O3` `md5::Context` in
//! 16 KiB chunks.
//!
//! If `STREAMINFO` carries an all-zero MD5 (unset), or if trailing-garbage
//! tolerance dropped a final frame (`total_samples > 0 && heard < total_samples`),
//! verification reports [`FlacMd5Status::Unset`] rather than a false failure.

use symphonia::core::audio::{Audio as _, GenericAudioBufferRef};
use symphonia::core::codecs::audio::well_known::CODEC_ID_FLAC;

use super::FlacMd5Status;
use crate::tags::probe::{StreamMeta, flac_streaminfo};

const CHUNK_BYTES: usize = 16 * 1024;

/// Streaming FLAC STREAMINFO MD5 verifier.
pub(crate) struct FlacMd5Sink {
    state: Md5State,
}

enum Md5State {
    NotApplicable,
    Unset,
    Active {
        expected: [u8; 16],
        total_samples: u64,
        heard_samples: u64,
        shift: u32,
        bytes_per_sample: usize,
        ctx: md5::Context,
        scratch: Vec<u8>,
    },
}

impl FlacMd5Sink {
    /// Disabled no-op verifier (used when landing policy disables MD5 checks).
    #[must_use]
    pub(crate) fn disabled() -> Self {
        Self {
            state: Md5State::NotApplicable,
        }
    }

    /// Initialise from stream metadata. Non-FLAC streams are a zero-cost no-op;
    /// FLAC streams with an all-zero MD5 skip hashing altogether.
    #[must_use]
    pub(crate) fn new(meta: &StreamMeta) -> Self {
        if meta.codec != CODEC_ID_FLAC {
            return Self {
                state: Md5State::NotApplicable,
            };
        }
        let Some(info) = meta.extra_data.as_deref().and_then(flac_streaminfo) else {
            return Self {
                state: Md5State::Unset,
            };
        };
        let Ok(expected) = <[u8; 16]>::try_from(&info[18..34]) else {
            return Self {
                state: Md5State::Unset,
            };
        };
        if expected == [0u8; 16] {
            return Self {
                state: Md5State::Unset,
            };
        }
        let Ok(packed_bytes) = <[u8; 8]>::try_from(&info[10..18]) else {
            return Self {
                state: Md5State::Unset,
            };
        };
        let packed = u64::from_be_bytes(packed_bytes);
        let bps = (((packed >> 36) & 0x1F) + 1) as u32;
        if !(1..=32).contains(&bps) {
            return Self {
                state: Md5State::Unset,
            };
        }
        let total_samples = packed & 0x000F_FFFF_FFFF;
        let bytes_per_sample = bps.div_ceil(8) as usize;
        Self {
            state: Md5State::Active {
                expected,
                total_samples,
                heard_samples: 0,
                shift: 32 - bps,
                bytes_per_sample,
                ctx: md5::Context::new(),
                scratch: Vec::with_capacity(CHUNK_BYTES),
            },
        }
    }

    /// Feed one decoded Symphonia audio buffer.
    pub(crate) fn feed(&mut self, buf: &GenericAudioBufferRef<'_>) {
        let Md5State::Active {
            heard_samples,
            shift,
            bytes_per_sample,
            ctx,
            scratch,
            ..
        } = &mut self.state
        else {
            return;
        };
        let GenericAudioBufferRef::S32(audio) = buf else {
            return;
        };
        let n_channels = audio.spec().channels().count();
        let n_frames = audio.frames();
        if n_channels == 0 || n_channels > 8 || n_frames == 0 {
            return;
        }
        // RFC 9639 limits FLAC to 1..=8 channels: keep plane pointers on stack
        // so the MD5 hot loop allocates zero heap memory per packet.
        let mut planes: [&[i32]; 8] = [&[]; 8];
        for (ch, slot) in planes.iter_mut().take(n_channels).enumerate() {
            let Some(plane) = audio.plane(ch) else {
                return;
            };
            *slot = plane;
        }
        let planes = &planes[..n_channels];
        let shift = *shift;
        let bps_bytes = *bytes_per_sample;
        let frame_bytes = n_channels * bps_bytes;
        match bps_bytes {
            2 => {
                for frame in 0..n_frames {
                    if scratch.len() + frame_bytes > CHUNK_BYTES {
                        ctx.consume(scratch.as_slice());
                        scratch.clear();
                    }
                    for plane in planes {
                        let raw = (plane[frame] >> shift) as i16;
                        scratch.extend_from_slice(&raw.to_le_bytes());
                    }
                }
            }
            3 => {
                for frame in 0..n_frames {
                    if scratch.len() + frame_bytes > CHUNK_BYTES {
                        ctx.consume(scratch.as_slice());
                        scratch.clear();
                    }
                    for plane in planes {
                        let raw = (plane[frame] >> shift).to_le_bytes();
                        scratch.extend_from_slice(&raw[..3]);
                    }
                }
            }
            1 => {
                for frame in 0..n_frames {
                    if scratch.len() + frame_bytes > CHUNK_BYTES {
                        ctx.consume(scratch.as_slice());
                        scratch.clear();
                    }
                    for plane in planes {
                        scratch.push((plane[frame] >> shift) as u8);
                    }
                }
            }
            4 => {
                for frame in 0..n_frames {
                    if scratch.len() + frame_bytes > CHUNK_BYTES {
                        ctx.consume(scratch.as_slice());
                        scratch.clear();
                    }
                    for plane in planes {
                        let raw = plane[frame] >> shift;
                        scratch.extend_from_slice(&raw.to_le_bytes());
                    }
                }
            }
            _ => return,
        }
        *heard_samples += n_frames as u64;
    }

    /// Conclude verification. Returns `None` for non-FLAC streams.
    #[must_use]
    pub(crate) fn finish(self) -> Option<FlacMd5Status> {
        match self.state {
            Md5State::NotApplicable => None,
            Md5State::Unset => Some(FlacMd5Status::Unset),
            Md5State::Active {
                expected,
                total_samples,
                heard_samples,
                mut ctx,
                scratch,
                ..
            } => {
                if total_samples > 0 {
                    if heard_samples > total_samples {
                        return Some(FlacMd5Status::Fail);
                    }
                    if heard_samples < total_samples {
                        // Trailing-garbage tolerance dropped the final frame:
                        // never report a false MD5 mismatch.
                        return Some(FlacMd5Status::Unset);
                    }
                }
                if !scratch.is_empty() {
                    ctx.consume(scratch.as_slice());
                }
                let computed = ctx.compute().0;
                if computed == expected {
                    Some(FlacMd5Status::Pass)
                } else {
                    Some(FlacMd5Status::Fail)
                }
            }
        }
    }
}
