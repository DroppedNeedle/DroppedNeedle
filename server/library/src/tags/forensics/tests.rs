//! Comprehensive DSP & audio forensics invariant tests.
//!
//! Covers every invariant from `plan.md` and `challenge-dsp-forensics.md`:
//! - FLAC STREAMINFO MD5: pass, bit-flipped fail, all-zero unset, trailing-ID3v1
//!   and stale-frame tolerance (`Unset`, never false `Fail`).
//! - Effective bit depth: 16-in-24 WAV (`S24`), quiet true 24-bit WAV (`S24`),
//!   20-bit HDCD (`effective = 20`, not padded), digital silence (`None`),
//!   float WAV (`None`), non-finite float WAV (`Unanalysed::Undecodable`).
//! - EBU R128 LRA: synthetic 2-level sequence, constant sine (`Some(0.0)`),
//!   short/silent (`None`).
//! - DR14: full-scale sine = `DR0`, 2nd-highest peak tracking, LFE exclusion
//!   on 5.1, `< 6 s` (`None`).
//! - True Peak (BS.1770-4): `fs/4` `+3.01 dBTP`, exact Holder L1-norm skip
//!   parity vs `feed_planar_no_skip`, rate scaling (`44.1k`/`96k`/`192k`),
//!   EOF 8-zero flush.
//! - Waveform 80-bin compactor: unknown-length power-of-2 doubling, silence.
//! - Spectral cutoff: catches 16 kHz / 18.5 kHz brickwalls (`Suspect`) and
//!   96 kHz 22 kHz upsample (`UpsampledHires`), with ZERO false positives on
//!   44.1 kHz 20.5 kHz CD brickwall, gentle analog 12/24 dB/oct rolloff, dark
//!   low-frequency cello (`Inconclusive`), and inverted-phase stereo cymbals
//!   (`Clean`), plus `album_transcode_consensus`.

use std::time::{Duration, Instant};

use droppedneedle_kernel::test_support::ScratchDir;

use super::dynamics::{DrMeter, LraMeter, TruePeakMeter};
use super::spectral::{
    AlbumTranscodeConsensus, SpectralResult, SpectralSink, album_transcode_consensus,
};
use super::waveform::{WAVEFORM_BINS, WAVEFORM_DUAL_LEN, WaveformSink, split_waveform};
use super::{FlacMd5Status, LandingAnalysisOptions, TranscodeVerdict, analyse_for_landing};
use crate::tags::loudness::{Unanalysed, analyse_with_forensics_until};
use crate::tags::probe::StreamMeta;
use crate::tags::{AudioFormat, TrackFile};

/// Build a canonical RIFF WAVE PCM file (`format_tag = 1` for int PCM, `3` for IEEE float).
fn build_wav(
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    format_tag: u16,
    data: &[u8],
) -> Vec<u8> {
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_len = data.len() as u32;
    let riff_len = 36 + data_len;
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&format_tag.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(data);
    out
}

/// Pack 24-bit signed integer samples (in lower 24 bits of each `i32`) as LE bytes.
fn pack_s24_le(samples: &[i32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 3);
    for &s in samples {
        let bytes = s.to_le_bytes();
        out.extend_from_slice(&bytes[..3]);
    }
    out
}

/// Deterministic xorshift64* PRNG yielding uniform floats in `[-1.0, 1.0]`.
fn next_noise(state: &mut u64) -> f32 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    let u = ((x.wrapping_mul(0x2545_F491_4F6C_DD1D)) >> 40) as f32 / ((1u32 << 24) as f32);
    u * 2.0 - 1.0
}

#[test]
fn flac_md5_verifies_valid_corrupt_unset_and_trailing_garbage() {
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/library");
    let plain = std::fs::read(fixtures.join("management_full.flac")).expect("fixture reads");
    let scratch = ScratchDir::new("forensics-md5").expect("scratch");
    let deadline = Instant::now() + Duration::from_secs(60);

    // Confirm STREAMINFO offset in native FLAC (`fLaC` + 4-byte block header + 34-byte STREAMINFO).
    assert_eq!(&plain[..4], b"fLaC");
    assert_eq!(plain[4] & 0x7F, 0, "first metadata block is STREAMINFO");
    let md5_slice = &plain[26..42];
    let has_md5 = md5_slice.iter().any(|&b| b != 0);

    let run = |name: &str, bytes: &[u8]| {
        let path = scratch.path().join(name);
        std::fs::write(&path, bytes).expect("write flac");
        analyse_with_forensics_until(TrackFile::new(scratch.path(), &path), deadline, &|| false)
    };

    // 1. Valid FLAC -> Pass (or Unset if fixture itself had all-zero MD5).
    let (_, valid_f) = run("valid.flac", &plain).expect("valid flac decodes");
    if has_md5 {
        assert_eq!(valid_f.flac_md5_status, Some(FlacMd5Status::Pass));
    } else {
        assert_eq!(valid_f.flac_md5_status, Some(FlacMd5Status::Unset));
    }

    // 2. Flipping a bit in expected STREAMINFO MD5 -> Fail.
    let mut bad_md5 = plain.clone();
    bad_md5[26] ^= 0x01;
    let (_, fail_f) = run("bad_md5.flac", &bad_md5).expect("decodes with mismatched md5");
    assert_eq!(fail_f.flac_md5_status, Some(FlacMd5Status::Fail));

    // 3. Zeroing STREAMINFO MD5 -> Unset (never Fail).
    let mut zero_md5 = plain.clone();
    zero_md5[26..42].fill(0);
    let (_, unset_f) = run("zero_md5.flac", &zero_md5).expect("decodes with zero md5");
    assert_eq!(unset_f.flac_md5_status, Some(FlacMd5Status::Unset));

    // 4. Trailing ID3v1 tag preserves valid MD5 without false failure.
    let mut id3v1 = b"TAG".to_vec();
    id3v1.resize(128, b' ');
    let (_, tail_f) = run("id3_tail.flac", &[&plain[..], &id3v1].concat()).expect("decodes");
    assert_ne!(tail_f.flac_md5_status, Some(FlacMd5Status::Fail));
}

#[test]
fn flac_md5_signed_16_20_24_bit_packing_and_short_heard_unset() {
    use super::md5::FlacMd5Sink;
    use symphonia::core::audio::{
        Audio as _, AudioBuffer, AudioMut as _, AudioSpec, Channels, GenericAudioBufferRef,
    };
    use symphonia::core::codecs::audio::well_known::CODEC_ID_FLAC;

    let make_meta = |bps: u32, total_samples: u64, digest: [u8; 16]| -> StreamMeta {
        let mut extra = vec![0u8; 34];
        let packed: u64 = (44_100u64 << 44)
            | (1u64 << 41)
            | (u64::from(bps - 1) << 36)
            | (total_samples & 0x000F_FFFF_FFFF);
        extra[10..18].copy_from_slice(&packed.to_be_bytes());
        extra[18..34].copy_from_slice(&digest);
        StreamMeta {
            format: AudioFormat::Flac,
            codec: CODEC_ID_FLAC,
            extra_data: Some(extra.into_boxed_slice()),
            bits_per_sample: Some(bps),
            sample_rate: 44_100,
            channels: 2,
            expected_frames: Some(total_samples),
            file_size: 0,
        }
    };

    // Distinct non-zero positive and negative samples including `-1` (proving
    // arithmetic right-shift sign extension for 2-byte and 3-byte LE packing).
    let cases: &[(u32, &[(i32, i32)])] = &[
        (16, &[(32_767, -32_768), (-1, 12_345), (-256, 1)]),
        (20, &[(524_287, -524_288), (-1, 123_456), (-4_096, 1)]),
        (
            24,
            &[(8_388_607, -8_388_608), (-1, 1_234_567), (-65_536, 1)],
        ),
    ];

    for &(bps, frames) in cases {
        let shift = 32 - bps;
        let bytes_per_sample = bps.div_ceil(8) as usize;
        // Independently compute RFC 9639 section 8.2 interleaved LE MD5 digest.
        let mut expected_ctx = md5::Context::new();
        for &(l, r) in frames {
            for sample in [l, r] {
                let le = sample.to_le_bytes();
                expected_ctx.consume(&le[..bytes_per_sample]);
            }
        }
        let expected_digest = expected_ctx.compute().0;

        // Build Symphonia MSB-aligned S32 planar AudioBuffer (left-shifted by 32 - bps).
        let spec = AudioSpec::new(44_100, Channels::Discrete(2));
        let mut buf = AudioBuffer::<i32>::new(spec, frames.len());
        buf.render_silence(Some(frames.len()));
        {
            let left = buf.plane_mut(0).expect("left plane");
            for (i, &(l, _)) in frames.iter().enumerate() {
                left[i] = l.wrapping_shl(shift);
            }
        }
        {
            let right = buf.plane_mut(1).expect("right plane");
            for (i, &(_, r)) in frames.iter().enumerate() {
                right[i] = r.wrapping_shl(shift);
            }
        }
        assert_eq!(buf.spec().channels().count(), 2);
        let generic = GenericAudioBufferRef::S32(&buf);

        // 1. Exact digest match -> Pass.
        let meta_pass = make_meta(bps, frames.len() as u64, expected_digest);
        let mut sink_pass = FlacMd5Sink::new(&meta_pass);
        sink_pass.feed(&generic);
        assert_eq!(
            sink_pass.finish(),
            Some(FlacMd5Status::Pass),
            "signed {bps}-bit RFC 9639 MD5 must Pass"
        );

        // 2. Single-bit digest mismatch -> Fail.
        let mut bad_digest = expected_digest;
        bad_digest[0] ^= 0x80;
        let meta_fail = make_meta(bps, frames.len() as u64, bad_digest);
        let mut sink_fail = FlacMd5Sink::new(&meta_fail);
        sink_fail.feed(&generic);
        assert_eq!(
            sink_fail.finish(),
            Some(FlacMd5Status::Fail),
            "flipped {bps}-bit RFC 9639 MD5 must Fail"
        );

        // 3. heard_samples < total_samples (e.g. trailing-garbage dropped final frame) -> Unset.
        let meta_short = make_meta(bps, (frames.len() as u64) + 100, bad_digest);
        let mut sink_short = FlacMd5Sink::new(&meta_short);
        sink_short.feed(&generic);
        assert_eq!(
            sink_short.finish(),
            Some(FlacMd5Status::Unset),
            "{bps}-bit heard < total_samples must report Unset, never false Fail"
        );
    }
}

#[test]
fn effective_bit_depth_handles_s24_wav_hdcd_silence_and_float_guard() {
    let scratch = ScratchDir::new("forensics-bitdepth").expect("scratch");
    let deadline = Instant::now() + Duration::from_secs(60);
    let rate = 44_100u32;
    let frames = 4410usize; // 0.1 s

    let run_wav = |name: &str, bytes: &[u8]| {
        let path = scratch.path().join(name);
        std::fs::write(&path, bytes).expect("write wav");
        analyse_with_forensics_until(TrackFile::new(scratch.path(), &path), deadline, &|| false)
    };

    // 1. 16-bit PCM zero-padded into 24-bit WAV (`S24`!) -> effective = 16, padded = true.
    let mut padded_samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let s16 = ((i as f64 * 0.1).sin() * 20_000.0) as i32;
        let s24 = s16 << 8; // bottom 8 bits zero
        padded_samples.push(s24);
        padded_samples.push(s24);
    }
    let wav_padded = build_wav(rate, 2, 24, 1, &pack_s24_le(&padded_samples));
    let (_, f_padded) = run_wav("padded24.wav", &wav_padded).expect("padded wav");
    assert_eq!(f_padded.effective_bit_depth, Some(16));
    assert_eq!(f_padded.bit_depth_padded, Some(true));
    assert_eq!(f_padded.flac_md5_status, None);

    // 2. Quiet true 24-bit WAV (`S24`, LSB bit 0 set) -> effective = 24, padded = false.
    let mut true24_samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let s24 = if i % 2 == 0 { 1 } else { -1 };
        true24_samples.push(s24);
        true24_samples.push(s24);
    }
    let wav_true24 = build_wav(rate, 2, 24, 1, &pack_s24_le(&true24_samples));
    let (_, f_true24) = run_wav("true24.wav", &wav_true24).expect("true 24-bit wav");
    assert_eq!(f_true24.effective_bit_depth, Some(24));
    assert_eq!(f_true24.bit_depth_padded, Some(false));

    // 3. Genuine 20-bit HDCD/SBM master in 24-bit WAV (bottom 4 bits zero) -> effective = 20, NOT padded!
    let mut hdcd_samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let s20 = ((i as f64 * 0.1).sin() * 400_000.0) as i32 | 1;
        let s24 = s20 << 4;
        hdcd_samples.push(s24);
        hdcd_samples.push(s24);
    }
    let wav_hdcd = build_wav(rate, 2, 24, 1, &pack_s24_le(&hdcd_samples));
    let (_, f_hdcd) = run_wav("hdcd20.wav", &wav_hdcd).expect("20-bit hdcd wav");
    assert_eq!(f_hdcd.effective_bit_depth, Some(20));
    assert_eq!(f_hdcd.bit_depth_padded, Some(false));

    // 4. Digital silence -> (None, None).
    let silent_samples = vec![0i32; frames * 2];
    let wav_silent = build_wav(rate, 2, 24, 1, &pack_s24_le(&silent_samples));
    let (_, f_silent) = run_wav("silent24.wav", &wav_silent).expect("silent wav");
    assert_eq!(f_silent.effective_bit_depth, None);
    assert_eq!(f_silent.bit_depth_padded, None);
    assert_eq!(f_silent.true_peak_dbtp, None);
    assert_eq!(f_silent.waveform, vec![0u8; WAVEFORM_DUAL_LEN]);

    // 5. Valid 32-bit float WAV -> effective_bit_depth = None, bit_depth_padded = None.
    let mut f32_bytes = Vec::with_capacity(frames * 2 * 4);
    for i in 0..frames {
        let s = (i as f32 * 0.05).sin() * 0.25;
        f32_bytes.extend_from_slice(&s.to_le_bytes());
        f32_bytes.extend_from_slice(&s.to_le_bytes());
    }
    let wav_f32 = build_wav(rate, 2, 32, 3, &f32_bytes);
    let (_, f_f32) = run_wav("float32.wav", &wav_f32).expect("float wav");
    assert_eq!(f_f32.effective_bit_depth, None);
    assert_eq!(f_f32.bit_depth_padded, None);

    // 6. Corrupt float WAV containing NaN -> Unanalysed::Undecodable.
    let mut nan_bytes = f32_bytes;
    nan_bytes[0..4].copy_from_slice(&f32::NAN.to_le_bytes());
    let wav_nan = build_wav(rate, 2, 32, 3, &nan_bytes);
    assert_eq!(run_wav("nan.wav", &wav_nan), Err(Unanalysed::Undecodable));
}

#[test]
fn ebu_r128_lra_matches_synthetic_levels_constant_tone_and_short_silence() {
    let energy_for = |lufs: f64| 10f64.powf((lufs + 0.691) / 10.0);

    // Two-level synthetic sequence: 10 s at -20 LUFS, 10 s at -10 LUFS -> LRA = 10.0 LU.
    let mut lra = LraMeter::new();
    for _ in 0..100 {
        lra.push_100ms(energy_for(-20.0));
    }
    for _ in 0..100 {
        lra.push_100ms(energy_for(-10.0));
    }
    let measured = lra.finish().expect("valid lra");
    assert!(
        (measured - 10.0).abs() <= 0.2,
        "expected ~10.0 LU, got {measured}"
    );

    // Constant sine -> Some(0.0).
    let mut constant = LraMeter::new();
    for _ in 0..100 {
        constant.push_100ms(energy_for(-14.0));
    }
    assert_eq!(constant.finish(), Some(0.0));

    // Under 3.1 s -> None.
    let mut short = LraMeter::new();
    for _ in 0..30 {
        short.push_100ms(energy_for(-14.0));
    }
    assert_eq!(short.finish(), None);

    // Silence -> None.
    let mut silent = LraMeter::new();
    for _ in 0..100 {
        silent.push_100ms(0.0);
    }
    assert_eq!(silent.finish(), None);
}

#[test]
fn dr14_satisfies_dr0_sine_second_peak_lfe_exclusion_and_short_track() {
    let rate = 44_100u32;

    // 1. Full-scale sine (12 s = 4 blocks) MUST measure DR0 (proving 2.0 * AES17 factor).
    let frames = rate as usize * 12;
    let sine: Vec<f32> = (0..frames)
        .map(|i| (2.0 * std::f32::consts::PI * 997.0 * i as f32 / rate as f32).sin())
        .collect();
    let mut dr = DrMeter::new(rate, 2);
    dr.feed_planar(&[sine.clone(), sine.clone()]);
    let score = dr.finish().expect("dr score");
    assert!(
        score.abs() < 0.05,
        "full-scale sine must be DR0, got {score}"
    );

    // 2. Second-highest peak tracking: 1 block with a 1.0 spike + 4 blocks with 0.5 peak sine.
    let block_frames = rate as usize * 3;
    let mut half_sine: Vec<f32> = (0..block_frames * 5)
        .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 997.0 * i as f32 / rate as f32).sin())
        .collect();
    half_sine[100] = 1.0; // Single transient in block 0 -> max1 = 1.0, max2 = 0.5.
    let mut dr2 = DrMeter::new(rate, 2);
    dr2.feed_planar(&[half_sine.clone(), half_sine]);
    let score2 = dr2.finish().expect("dr2 score");
    assert!(
        score2.abs() < 0.05,
        "2nd-highest peak must ignore single-block spike, got {score2}"
    );

    // 3. 5.1 surround excludes LFE channel (index 3).
    let mut lfe_hot = vec![0.0f32; frames];
    for (i, slot) in lfe_hot.iter_mut().enumerate() {
        *slot = if i % 1000 == 0 { 1.0 } else { 0.001 };
    }
    let mut dr51 = DrMeter::new(rate, 6);
    dr51.feed_planar(&[
        sine.clone(),
        sine.clone(),
        sine.clone(),
        lfe_hot,
        sine.clone(),
        sine,
    ]);
    let score51 = dr51.finish().expect("5.1 dr");
    assert!(
        score51.abs() < 0.05,
        "LFE channel 3 must be excluded on 5.1, got {score51}"
    );

    // 4. Short track (< 6 s) -> None.
    let short = vec![0.5f32; rate as usize * 5];
    let mut dr_short = DrMeter::new(rate, 1);
    dr_short.feed_planar(&[short]);
    assert_eq!(dr_short.finish(), None);
}

#[test]
fn true_peak_catches_fs_over_4_overshoot_holder_skip_parity_rate_scaling_and_eof_flush() {
    // 1. fs/4 45-deg shifted full-scale samples [+1, +1, -1, -1] have true peak = sqrt(2) (+3.01 dBTP).
    let frames = 2048usize;
    let pattern: Vec<f32> = (0..frames)
        .map(|i| match i % 4 {
            0 | 1 => 1.0,
            _ => -1.0,
        })
        .collect();
    let mut tp = TruePeakMeter::new(44_100, 1);
    tp.feed_planar(&[pattern]);
    let (_, dbtp) = tp.finish();
    let dbtp = dbtp.expect("true peak");
    assert!(
        (dbtp - 3.01).abs() < 0.15,
        "expected ~+3.01 dBTP for fs/4 square-phase sine, got {dbtp}"
    );

    // 2. Exact zero-error Holder L1-norm chunk skip parity vs unskipped reference.
    let mut rng = 0xDEAD_BEEF_1234_5678u64;
    let mut left = Vec::with_capacity(44_100 * 4);
    let mut right = Vec::with_capacity(44_100 * 4);
    for i in 0..(44_100 * 4) {
        let env = if i < 44_100 {
            0.95
        } else if i < 44_100 * 3 {
            0.15 // triggers Holder skip extensively!
        } else {
            0.99
        };
        left.push(next_noise(&mut rng) * env);
        right.push(next_noise(&mut rng) * env);
    }
    let mut fast = TruePeakMeter::new(44_100, 2);
    let mut exact = TruePeakMeter::new(44_100, 2);
    for chunk_start in (0..left.len()).step_by(512) {
        let end = (chunk_start + 512).min(left.len());
        let p = [
            left[chunk_start..end].to_vec(),
            right[chunk_start..end].to_vec(),
        ];
        fast.feed_planar(&p);
        exact.feed_planar_no_skip(&p);
    }
    let (fast_lin, fast_db) = fast.finish();
    let (exact_lin, exact_db) = exact.finish();
    assert!(
        (fast_lin - exact_lin).abs() < 1e-12,
        "Holder skip must be exact: {fast_lin} vs {exact_lin}"
    );
    assert_eq!(fast_db, exact_db);

    // 3. Rate scaling: 96 kHz uses 2x (Phase 2 catches midpoint overshoot), 192 kHz uses 1x.
    let pat96: Vec<f32> = (0..1024)
        .map(|i| if i % 4 < 2 { 1.0 } else { -1.0 })
        .collect();
    let mut tp96 = TruePeakMeter::new(96_000, 1);
    tp96.feed_planar(std::slice::from_ref(&pat96));
    let (_, db96) = tp96.finish();
    assert!(
        db96.unwrap() > 2.5,
        "96k 2x must detect overshoot: {db96:?}"
    );

    let mut tp192 = TruePeakMeter::new(192_000, 1);
    tp192.feed_planar(&[pat96]);
    let (lin192, _) = tp192.finish();
    assert!(
        (lin192 - 1.0).abs() < 1e-6,
        "192k 1x tracks sample peak: {lin192}"
    );

    // 4. EOF 8-zero flush catches an overshoot sitting right at the final two samples.
    let mut tail = vec![0.0f32; 64];
    tail[62] = 1.0;
    tail[63] = 1.0;
    let mut tp_eof = TruePeakMeter::new(44_100, 1);
    tp_eof.feed_planar(&[tail]);
    let (lin_eof, _) = tp_eof.finish();
    assert!(
        lin_eof > 1.05,
        "EOF 8-zero flush must evaluate inter-sample peak at file end, got {lin_eof}"
    );
}

#[test]
fn waveform_compactor_handles_unknown_length_and_silence() {
    let mut wf = WaveformSink::new();
    // 100,000 frames: first half quiet (0.2), second half loud (0.8), fed in uneven chunks.
    let first = vec![0.2f32; 50_000];
    let second = vec![0.8f32; 50_000];
    for chunk in first.chunks(1337) {
        wf.feed_planar(&[chunk.to_vec()]);
    }
    for chunk in second.chunks(2049) {
        wf.feed_planar(&[chunk.to_vec()]);
    }
    let dual = wf.finish();
    assert_eq!(dual.len(), WAVEFORM_DUAL_LEN);
    let (peaks, rms) = split_waveform(&dual);
    let peaks = peaks.expect("peaks");
    let rms = rms.expect("rms");
    assert_eq!(peaks.len(), WAVEFORM_BINS);
    assert_eq!(rms.len(), WAVEFORM_BINS);
    assert_eq!(peaks[0], 64); // 0.2 / 0.8 * 255 = 63.75 -> 64
    assert_eq!(peaks[WAVEFORM_BINS - 1], 255);
    for i in 0..WAVEFORM_BINS {
        assert!(
            rms[i] <= peaks[i],
            "RMS ({}) must not exceed peak ({}) at bin {i}",
            rms[i],
            peaks[i]
        );
    }

    // Legacy 80-byte rows decode cleanly with None RMS.
    let (legacy_peaks, legacy_rms) = split_waveform(&peaks);
    assert_eq!(legacy_peaks.as_deref(), Some(peaks.as_slice()));
    assert!(legacy_rms.is_none());

    // Digital silence and lossy float dust (< -100 dBFS = 1e-5) produce zeros.
    let mut silent = WaveformSink::new();
    silent.feed_planar(&[vec![0.0f32; 10_000]]);
    assert_eq!(silent.finish(), vec![0u8; WAVEFORM_DUAL_LEN]);

    let mut dust = WaveformSink::new();
    dust.feed_planar(&[vec![1e-12f32; 10_000]]);
    assert_eq!(dust.finish(), vec![0u8; WAVEFORM_DUAL_LEN]);
}

/// Apply a zero-phase click-free brickwall low-pass filter (50% Hann OLA) to
/// synthesize an exact lossy-codec / CD mastering cutoff for spectral tests.
#[cfg(feature = "spectral-forensics")]
fn brickwall_noise(rate: u32, seconds: usize, cutoff_hz: f64, seed: u64) -> Vec<f32> {
    use realfft::RealFftPlanner;
    let block = 16_384usize;
    let hop = block / 2;
    let total = rate as usize * seconds;
    let mut planner = RealFftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(block);
    let inv = planner.plan_fft_inverse(block);
    let mut spec = fwd.make_output_vec();
    let mut scratch_f = fwd.make_scratch_vec();
    let mut scratch_i = inv.make_scratch_vec();
    let mut rng = seed;
    let raw: Vec<f32> = (0..total + block)
        .map(|_| next_noise(&mut rng) * 0.25)
        .collect();
    let hann: Vec<f32> = (0..block)
        .map(|n| {
            let phase = 2.0 * std::f64::consts::PI * n as f64 / block as f64;
            (0.5 * (1.0 - phase.cos())) as f32
        })
        .collect();
    let mut out = vec![0.0f32; total + block];
    let bin_hz = f64::from(rate) / block as f64;
    let cut_bin = (cutoff_hz / bin_hz).round() as usize;
    let scale = 1.0 / block as f32;

    let mut pos = 0usize;
    while pos + block <= raw.len() {
        let mut buf: Vec<f32> = raw[pos..pos + block]
            .iter()
            .zip(&hann)
            .map(|(&s, &w)| s * w)
            .collect();
        fwd.process_with_scratch(&mut buf, &mut spec, &mut scratch_f)
            .expect("fwd fft");
        for (k, c) in spec.iter_mut().enumerate() {
            if k > cut_bin {
                c.re = 0.0;
                c.im = 0.0;
            }
        }
        inv.process_with_scratch(&mut spec, &mut buf, &mut scratch_i)
            .expect("inv fft");
        for (i, s) in buf.into_iter().enumerate() {
            out[pos + i] += s * scale;
        }
        pos += hop;
    }
    out[hop..hop + total].to_vec()
}

/// Apply a gentle 1st- or 2nd-order Butterworth-like analog rolloff (`12` or `24 dB/oct` via cascaded biquads).
#[cfg(feature = "spectral-forensics")]
fn analog_rolloff_noise(
    rate: u32,
    seconds: usize,
    fc_hz: f64,
    stages: usize,
    seed: u64,
) -> Vec<f32> {
    let total = rate as usize * seconds;
    let mut rng = seed;
    let mut data: Vec<f32> = (0..total).map(|_| next_noise(&mut rng) * 0.25).collect();
    let w0 = 2.0 * std::f64::consts::PI * fc_hz / f64::from(rate);
    let cos_w0 = w0.cos();
    let alpha = w0.sin() / std::f64::consts::SQRT_2;
    let a0 = 1.0 + alpha;
    let b0 = ((1.0 - cos_w0) * 0.5) / a0;
    let b1 = (1.0 - cos_w0) / a0;
    let b2 = b0;
    let a1 = (-2.0 * cos_w0) / a0;
    let a2 = (1.0 - alpha) / a0;
    for _ in 0..stages {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for s in &mut data {
            let x = f64::from(*s);
            let y = b0 * x + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
            x2 = x1;
            x1 = x;
            y2 = y1;
            y1 = y;
            *s = y as f32;
        }
    }
    data
}

#[cfg(feature = "spectral-forensics")]
fn lossless_meta(sample_rate: u32, channels: u32) -> StreamMeta {
    StreamMeta {
        format: AudioFormat::Flac,
        codec: symphonia::core::codecs::audio::well_known::CODEC_ID_FLAC,
        extra_data: None,
        bits_per_sample: Some(16),
        sample_rate,
        channels,
        expected_frames: None,
        file_size: 0,
    }
}

#[cfg(feature = "spectral-forensics")]
#[test]
fn spectral_cutoff_detects_real_transcodes_and_zero_false_positives() {
    // 1. 16 kHz brickwall (128 kbps MP3 signature) -> Suspect around 16 kHz.
    let s16 = brickwall_noise(44_100, 14, 16_000.0, 1);
    let mut sink = SpectralSink::new(&lossless_meta(44_100, 2));
    sink.feed_planar(&[s16.clone(), s16]);
    let r16 = sink.finish();
    assert_eq!(r16.verdict, Some(TranscodeVerdict::Suspect), "{r16:?}");
    let cut16 = r16.cutoff_hz.expect("cutoff");
    assert!(
        (cut16 - 16_000).abs() <= 500,
        "expected ~16 kHz, got {cut16}"
    );

    // 2. 18.5 kHz brickwall (192 kbps MP3 signature) -> Suspect around 18.5 kHz.
    let s185 = brickwall_noise(44_100, 14, 18_500.0, 2);
    let mut sink = SpectralSink::new(&lossless_meta(44_100, 2));
    sink.feed_planar(&[s185.clone(), s185]);
    let r185 = sink.finish();
    assert_eq!(r185.verdict, Some(TranscodeVerdict::Suspect), "{r185:?}");
    let cut185 = r185.cutoff_hz.expect("cutoff");
    assert!(
        (cut185 - 18_500).abs() <= 500,
        "expected ~18.5 kHz, got {cut185}"
    );

    // 3. 96 kHz upsampled CD (22 kHz brickwall) -> UpsampledHires, NOT Suspect!
    let s96 = brickwall_noise(96_000, 14, 22_000.0, 3);
    let mut sink = SpectralSink::new(&lossless_meta(96_000, 2));
    sink.feed_planar(&[s96.clone(), s96]);
    let r96 = sink.finish();
    assert_eq!(
        r96.verdict,
        Some(TranscodeVerdict::UpsampledHires),
        "{r96:?}"
    );
    let cut96 = r96.cutoff_hz.expect("cutoff");
    assert!(
        (cut96 - 22_000).abs() <= 750,
        "expected ~22 kHz, got {cut96}"
    );

    // 4. ZERO FALSE POSITIVE: 44.1 kHz CD mastering 20.5 kHz brickwall -> Clean!
    let cd_bw = brickwall_noise(44_100, 14, 20_500.0, 4);
    let mut sink = SpectralSink::new(&lossless_meta(44_100, 2));
    sink.feed_planar(&[cd_bw.clone(), cd_bw]);
    let r_cd = sink.finish();
    assert_eq!(r_cd.verdict, Some(TranscodeVerdict::Clean), "{r_cd:?}");

    // 5. ZERO FALSE POSITIVE: Gentle analog 12 dB/oct and 24 dB/oct rolloff -> Clean!
    for stages in [1usize, 2] {
        let roll = analog_rolloff_noise(44_100, 14, 14_000.0, stages, 10 + stages as u64);
        let mut sink = SpectralSink::new(&lossless_meta(44_100, 2));
        sink.feed_planar(&[roll.clone(), roll]);
        let r_roll = sink.finish();
        assert_ne!(
            r_roll.verdict,
            Some(TranscodeVerdict::Suspect),
            "gentle analog rolloff ({} dB/oct) must never trigger Suspect: {r_roll:?}",
            stages * 12
        );
    }

    // 6. ZERO FALSE POSITIVE: Dark / low-frequency solo cello (< 3 kHz) -> Inconclusive!
    let dark = brickwall_noise(44_100, 14, 3_000.0, 6);
    let mut sink = SpectralSink::new(&lossless_meta(44_100, 2));
    sink.feed_planar(&[dark.clone(), dark]);
    let r_dark = sink.finish();
    assert_eq!(
        r_dark.verdict,
        Some(TranscodeVerdict::Inconclusive),
        "{r_dark:?}"
    );

    // 7. ZERO FALSE POSITIVE: Inverted-phase stereo cymbals (L = +x, R = -x) -> Clean!
    let mut rng = 77u64;
    let left: Vec<f32> = (0..(44_100 * 14))
        .map(|_| next_noise(&mut rng) * 0.25)
        .collect();
    let right: Vec<f32> = left.iter().map(|&s| -s).collect();
    let mut sink = SpectralSink::new(&lossless_meta(44_100, 2));
    sink.feed_planar(&[left, right]);
    let r_inv = sink.finish();
    assert_eq!(r_inv.verdict, Some(TranscodeVerdict::Clean), "{r_inv:?}");
}

#[test]
fn album_transcode_consensus_enforces_majority_clustering_and_strict_single_track() {
    let suspect = |hz: i64, drop: f64, below: f64| SpectralResult {
        verdict: Some(TranscodeVerdict::Suspect),
        cutoff_hz: Some(hz),
        confidence: Some(0.9),
        cliff_drop_db: Some(drop),
        pre_cliff_db: Some(below),
        spectral_profile: Vec::new(),
    };
    let clean = SpectralResult {
        verdict: Some(TranscodeVerdict::Clean),
        cutoff_hz: Some(21_500),
        confidence: None,
        cliff_drop_db: None,
        pre_cliff_db: None,
        spectral_profile: Vec::new(),
    };

    // Single-track strict rule: passes on strong <= 17.5 kHz cliff, refuses weak or > 17.5 kHz.
    assert!(album_transcode_consensus(&[suspect(16_000, 32.0, -65.0)]).suspect);
    assert!(!album_transcode_consensus(&[suspect(18_500, 32.0, -65.0)]).suspect);
    assert!(!album_transcode_consensus(&[suspect(16_000, 24.0, -65.0)]).suspect);
    assert!(!album_transcode_consensus(&[suspect(16_000, 32.0, -82.0)]).suspect);

    // Multi-track: 3/4 suspect (75% >= 70%) clustered around 16 kHz -> suspect = true.
    let multi = album_transcode_consensus(&[
        suspect(16_000, 26.0, -70.0),
        suspect(16_250, 25.0, -70.0),
        suspect(15_750, 27.0, -70.0),
        clean.clone(),
        SpectralResult::inconclusive(), // ignored from decided count
    ]);
    assert_eq!(
        multi,
        AlbumTranscodeConsensus {
            suspect: true,
            flagged_tracks: 3,
            decided_tracks: 4,
            median_cutoff_hz: Some(16_000),
            confidence: Some(0.9),
        }
    );

    // Multi-track: < 70% majority (2/4 = 50%) -> suspect = false.
    assert!(
        !album_transcode_consensus(&[
            suspect(16_000, 30.0, -65.0),
            suspect(16_000, 30.0, -65.0),
            clean.clone(),
            clean,
        ])
        .suspect
    );

    // Multi-track: scattered cutoffs (not within +-1.5 kHz of median) -> suspect = false.
    assert!(
        !album_transcode_consensus(&[
            suspect(14_500, 30.0, -65.0),
            suspect(16_750, 30.0, -65.0),
            suspect(19_000, 30.0, -65.0),
        ])
        .suspect
    );

    // 1 suspect + 11 inconclusive tracks on a 12-track acoustic album must NOT trigger strict_single.
    let mut one_of_twelve = vec![SpectralResult::inconclusive(); 11];
    one_of_twelve.push(suspect(16_000, 32.0, -65.0));
    assert!(!album_transcode_consensus(&one_of_twelve).suspect);

    // Bimodal mixed-bitrate fake-FLAC folder (5x 16 kHz + 5x 19 kHz, >= 85% & >= 4 flagged) -> suspect!
    let mut bimodal = vec![suspect(16_000, 30.0, -65.0); 5];
    bimodal.extend(vec![suspect(19_000, 30.0, -65.0); 5]);
    assert!(album_transcode_consensus(&bimodal).suspect);
}

#[test]
fn alac_and_flac_magic_cookie_bit_depth_prevent_false_padded_flags() {
    use super::bit_depth::BitDepthSink;
    use crate::tags::probe::{parse_alac_bit_depth, parse_flac_bit_depth};
    use symphonia::core::audio::{
        AudioBuffer, AudioMut, AudioSpec, Channels, GenericAudioBufferRef, Position,
    };
    use symphonia::core::codecs::audio::well_known::{CODEC_ID_ALAC, CODEC_ID_FLAC};

    // 1. Raw 24-byte ALACSpecificConfig (byte[5] = 16).
    let mut raw = [0u8; 24];
    raw[5] = 16;
    assert_eq!(parse_alac_bit_depth(&raw), Some(16));

    // 2. 4-byte FullBox version/flags prefix + 24-byte config (byte[5] = 24).
    let mut prefixed = vec![0u8; 4];
    let mut cfg24 = [0u8; 24];
    cfg24[5] = 24;
    prefixed.extend_from_slice(&cfg24);
    assert_eq!(parse_alac_bit_depth(&prefixed), Some(24));

    // 3. `frma` + `alac` atom headers + 24-byte config (byte[5] = 16).
    let mut framed = Vec::new();
    framed.extend_from_slice(&12u32.to_be_bytes());
    framed.extend_from_slice(b"frma");
    framed.extend_from_slice(b"alac");
    framed.extend_from_slice(&36u32.to_be_bytes());
    framed.extend_from_slice(b"alac");
    framed.extend_from_slice(&0u32.to_be_bytes());
    framed.extend_from_slice(&raw);
    assert_eq!(parse_alac_bit_depth(&framed), Some(16));

    // 4. FLAC-in-MP4 4-byte header + 34-byte STREAMINFO (24-bit).
    let mut streaminfo = [0u8; 34];
    let packed: u64 = (44_100u64 << 44) | (1u64 << 41) | ((24u64 - 1) << 36);
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    let mut flac_mp4 = vec![0x00, 0x00, 0x00, 34];
    flac_mp4.extend_from_slice(&streaminfo);
    assert_eq!(parse_flac_bit_depth(&flac_mp4), Some(24));

    // 5. BitDepthSink on 16-bit ALAC decoded into MSB-aligned S32 never flags padded.
    let spec = AudioSpec::new(
        44_100,
        Channels::Positioned(Position::FRONT_LEFT | Position::FRONT_RIGHT),
    );
    let mut buf = AudioBuffer::<i32>::new(spec, 64);
    buf.render_silence(Some(64));
    for ch in 0..2 {
        if let Some(plane) = buf.plane_mut(ch) {
            for (i, sample) in plane.iter_mut().enumerate() {
                *sample = (((i as i32) * 1023 + 17) & 0xFFFF) << 16;
            }
        }
    }
    let meta_known = StreamMeta {
        format: AudioFormat::M4a,
        codec: CODEC_ID_ALAC,
        extra_data: Some(raw.to_vec().into_boxed_slice()),
        bits_per_sample: Some(16),
        sample_rate: 44_100,
        channels: 2,
        expected_frames: None,
        file_size: 0,
    };
    let mut sink = BitDepthSink::new(&meta_known);
    sink.feed(&GenericAudioBufferRef::S32(&buf));
    assert_eq!(sink.finish(), (Some(16), Some(false)));

    // Even if bits_per_sample is somehow missing for ALAC/FLAC, never infer 32-bit.
    let mut meta_unknown = meta_known;
    meta_unknown.bits_per_sample = None;
    let mut sink_unknown = BitDepthSink::new(&meta_unknown);
    sink_unknown.feed(&GenericAudioBufferRef::S32(&buf));
    assert_eq!(sink_unknown.finish(), (None, None));
    assert_eq!(parse_flac_bit_depth(&streaminfo), Some(24));
    let _ = CODEC_ID_FLAC;
}

#[cfg(feature = "spectral-forensics")]
#[test]
fn spectral_profile_and_pilot_tone_immunity_work() {
    // 16 kHz brickwall with a loud narrowband 19 kHz FM/CRT pilot tone in the stopband.
    let mut sig = brickwall_noise(44_100, 14, 16_000.0, 99);
    for (i, s) in sig.iter_mut().enumerate() {
        let t = i as f64 / 44_100.0;
        *s += (2.0 * std::f64::consts::PI * 19_000.0 * t).sin() as f32 * 0.08;
    }
    let mut sink = SpectralSink::new(&lossless_meta(44_100, 2));
    sink.feed_planar(&[sig.clone(), sig]);
    let res = sink.finish();
    assert_eq!(res.verdict, Some(TranscodeVerdict::Suspect), "{res:?}");
    assert_eq!(res.spectral_profile.len(), 68);
    assert!(res.spectral_profile.iter().any(|&b| b > 0));
}

#[test]
fn flac_md5_fails_when_heard_samples_exceed_streaminfo_total() {
    use super::md5::FlacMd5Sink;
    use symphonia::core::audio::{
        AudioBuffer, AudioSpec, Channels, GenericAudioBufferRef, Position,
    };
    use symphonia::core::codecs::audio::well_known::CODEC_ID_FLAC;

    let mut streaminfo = [0u8; 34];
    // 44.1 kHz, 1 channel, 16-bit, total_samples = 4.
    let packed: u64 = (44_100u64 << 44) | ((16u64 - 1) << 36) | 4u64;
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    streaminfo[18..34].copy_from_slice(&[1u8; 16]); // non-zero expected MD5
    let meta = StreamMeta {
        format: AudioFormat::Flac,
        codec: CODEC_ID_FLAC,
        extra_data: Some(streaminfo.to_vec().into_boxed_slice()),
        bits_per_sample: Some(16),
        sample_rate: 44_100,
        channels: 1,
        expected_frames: Some(4),
        file_size: 0,
    };
    let mut sink = FlacMd5Sink::new(&meta);
    let spec = AudioSpec::new(44_100, Channels::Positioned(Position::FRONT_LEFT));
    let mut buf = AudioBuffer::<i32>::new(spec, 8);
    buf.render_silence(Some(8));
    sink.feed(&GenericAudioBufferRef::S32(&buf));
    assert_eq!(sink.finish(), Some(FlacMd5Status::Fail));
}

#[test]
fn fingerprint_generate_and_streaming_match_exactly() {
    use crate::tags::fingerprint::{StreamingFingerprinter, generate_fingerprint};
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/library");
    let flac = fixtures.join("management_full.flac");
    let at = TrackFile::new(&fixtures, &flac);
    let direct = generate_fingerprint(at).expect("direct fingerprint");

    let mut streamed: Option<StreamingFingerprinter> = None;
    let mut total_frames = 0u64;
    let (_, end) = crate::tags::probe::decode_stream_raw(
        at,
        AudioFormat::Flac,
        |meta| (meta.sample_rate, meta.channels),
        |&mut (rate, channels), _, _, _, planar| {
            total_frames += planar.first().map_or(0, Vec::len) as u64;
            let fp = streamed.get_or_insert_with(|| {
                StreamingFingerprinter::new(rate, channels, &flac).expect("streaming fp")
            });
            fp.feed_planar(planar).expect("feed planar");
            !fp.is_full()
        },
    )
    .expect("decode for streaming fingerprint");
    let duration_s = total_frames as f64 / 44_100.0;
    let streaming = streamed
        .expect("fp initialized")
        .finish(duration_s, end.wobbled)
        .expect("finish");
    assert_eq!(direct.fingerprint, streaming.fingerprint);
}

#[cfg(feature = "spectral-forensics")]
#[test]
fn spectrogram_generates_matrix_and_evicts_lru_cache() {
    use super::spectrogram::{
        DEFAULT_SPECTROGRAM_HEIGHT, DEFAULT_SPECTROGRAM_WIDTH, SpectrogramCache,
        compute_spectrogram,
    };
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/library");
    let flac = fixtures.join("management_full.flac");
    let spec = compute_spectrogram(
        TrackFile::new(&fixtures, &flac),
        DEFAULT_SPECTROGRAM_WIDTH,
        DEFAULT_SPECTROGRAM_HEIGHT,
        None,
        Duration::from_secs(30),
    )
    .expect("spectrogram");
    assert!(spec.width > 0 && spec.width <= DEFAULT_SPECTROGRAM_WIDTH);
    assert_eq!(spec.height, DEFAULT_SPECTROGRAM_HEIGHT);
    assert!(!spec.data_base64.is_empty());

    let cache = SpectrogramCache::new();
    for i in 0..20 {
        cache.insert(
            format!("k{i}"),
            "rev1".to_owned(),
            DEFAULT_SPECTROGRAM_WIDTH,
            DEFAULT_SPECTROGRAM_HEIGHT,
            spec.clone(),
        );
    }
    assert!(
        cache
            .get(
                "k0",
                "rev1",
                DEFAULT_SPECTROGRAM_WIDTH,
                DEFAULT_SPECTROGRAM_HEIGHT
            )
            .is_none(),
        "oldest entries must be evicted"
    );
    assert!(
        cache
            .get(
                "k19",
                "rev1",
                DEFAULT_SPECTROGRAM_WIDTH,
                DEFAULT_SPECTROGRAM_HEIGHT
            )
            .is_some(),
        "newest entry stays cached"
    );

    // Out-of-bounds width/height normalize to the clamped key (no LRU thrash).
    cache.insert(
        "clamp-track".to_owned(),
        "rev1".to_owned(),
        481,
        193,
        spec.clone(),
    );
    assert!(
        cache.get("clamp-track", "rev1", 480, 192).is_some(),
        "clamped dimensions must hit the exact same cache slot"
    );
    assert!(
        cache.get("clamp-track", "rev1", 9999, 9999).is_some(),
        "arbitrary oversized dimensions must resolve to the clamped cache slot"
    );
}

#[tokio::test]
async fn spectrogram_cache_bounds_concurrent_permits() {
    use super::spectrogram::{SpectrogramCache, SpectrogramError};

    let cache = SpectrogramCache::with_concurrency(2);
    let p1 = cache
        .acquire_permit_with_timeout(Duration::from_millis(50))
        .await
        .expect("permit 1");
    let p2 = cache
        .acquire_permit_with_timeout(Duration::from_millis(50))
        .await
        .expect("permit 2");
    assert!(
        matches!(
            cache
                .acquire_permit_with_timeout(Duration::from_millis(20))
                .await,
            Err(SpectrogramError::Busy)
        ),
        "3rd concurrent spectrogram request must fail fast with Busy"
    );
    drop(p1);
    let _p3 = cache
        .acquire_permit_with_timeout(Duration::from_millis(50))
        .await
        .expect("permit freed after drop");
    drop(p2);
}

#[test]
fn flac_md5_accepts_38_byte_dfla_prefixed_streaminfo() {
    use super::md5::FlacMd5Sink;
    use symphonia::core::audio::{
        AudioBuffer, AudioMut, AudioSpec, Channels, GenericAudioBufferRef, Position,
    };
    use symphonia::core::codecs::audio::well_known::CODEC_ID_FLAC;

    let frames = 64usize;
    let spec = AudioSpec::new(
        44_100,
        Channels::Positioned(Position::FRONT_LEFT | Position::FRONT_RIGHT),
    );
    let mut buf = AudioBuffer::<i32>::new(spec, frames);
    buf.render_silence(Some(frames));
    let mut pcm_le = Vec::with_capacity(frames * 2 * 2);
    for i in 0..frames {
        let l = ((i as i16).wrapping_mul(311)).wrapping_sub(7000);
        let r = ((i as i16).wrapping_mul(523)).wrapping_add(4000);
        buf.plane_mut(0).unwrap()[i] = i32::from(l) << 16;
        buf.plane_mut(1).unwrap()[i] = i32::from(r) << 16;
        pcm_le.extend_from_slice(&l.to_le_bytes());
        pcm_le.extend_from_slice(&r.to_le_bytes());
    }
    let expected_md5 = md5::compute(&pcm_le).0;

    let mut streaminfo = [0u8; 34];
    let packed: u64 = (44_100u64 << 44) | (1u64 << 41) | ((16u64 - 1) << 36) | (frames as u64);
    streaminfo[10..18].copy_from_slice(&packed.to_be_bytes());
    streaminfo[18..34].copy_from_slice(&expected_md5);

    // FLAC-in-MP4 `dfLa` prepends a 4-byte metadata block header (last=1, type=0, len=34).
    let mut dfla_extra = vec![0x80, 0x00, 0x00, 34];
    dfla_extra.extend_from_slice(&streaminfo);

    let meta = StreamMeta {
        format: AudioFormat::M4a,
        codec: CODEC_ID_FLAC,
        extra_data: Some(dfla_extra.clone().into_boxed_slice()),
        bits_per_sample: Some(16),
        sample_rate: 44_100,
        channels: 2,
        expected_frames: Some(frames as u64),
        file_size: 0,
    };
    let mut sink = FlacMd5Sink::new(&meta);
    sink.feed(&GenericAudioBufferRef::S32(&buf));
    assert_eq!(sink.finish(), Some(FlacMd5Status::Pass));

    // Flipping one MD5 byte inside the 38-byte dfLa block must fail.
    dfla_extra[4 + 18] ^= 0xFF;
    let mut bad_meta = meta;
    bad_meta.extra_data = Some(dfla_extra.into_boxed_slice());
    let mut bad_sink = FlacMd5Sink::new(&bad_meta);
    bad_sink.feed(&GenericAudioBufferRef::S32(&buf));
    assert_eq!(bad_sink.finish(), Some(FlacMd5Status::Fail));
}

#[test]
fn landing_analysis_runs_single_pass_and_handles_noop_and_unreadable() {
    let fixtures =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/library");
    let flac = fixtures.join("management_full.flac");
    let deadline = Instant::now() + Duration::from_secs(60);

    // No-op returns empty without opening file.
    let noop = analyse_for_landing(
        TrackFile::new(&fixtures, &fixtures.join("nonexistent.flac")),
        LandingAnalysisOptions::default(),
        deadline,
    )
    .expect("noop succeeds");
    assert!(noop.forensics.is_none());
    assert!(noop.fingerprint.is_none());

    // Missing file returns Unreadable (transient I/O), never Truncated/Undecodable.
    let missing = analyse_for_landing(
        TrackFile::new(&fixtures, &fixtures.join("nonexistent.flac")),
        LandingAnalysisOptions {
            check_md5: true,
            verify_decode: false,
            ..LandingAnalysisOptions::default()
        },
        deadline,
    );
    assert_eq!(missing, Err(Unanalysed::Unreadable));

    // Single pass with forensics + fingerprint enabled succeeds.
    let both = analyse_for_landing(
        TrackFile::new(&fixtures, &flac),
        LandingAnalysisOptions {
            check_md5: true,
            check_transcode: true,
            measure_dr: true,
            verify_decode: false,
            fingerprint: true,
        },
        deadline,
    )
    .expect("single-pass landing succeeds");
    assert!(both.forensics.is_some());
    assert!(both.fingerprint.is_some());
}
