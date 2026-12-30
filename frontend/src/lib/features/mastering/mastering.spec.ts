import { describe, expect, it } from 'vitest';
import { isLosslessCodec } from '$lib/utils/losslessCodecs';
import { abxPValue, computeLevelMatchGains, formatAbxVerdict, generateAbxTrials } from './abxMath';
import { buildDrLogText, drDescriptor, drSemanticTone, formatDrRange } from './drLog';
import { pairDuplicateTracks, type DuplicateTrackCandidate } from './duplicatePairing';
import {
	decodeSpectrogram,
	frequencyAxisTicks,
	getPrintThermalLut,
	sampleSpectrogramAt
} from './spectrogramData';

describe('Mastering Comparator ABX math & loudness matching', () => {
	it('computes exact one-sided binomial p-values for 5 trials', () => {
		expect(abxPValue(5, 5)).toBeCloseTo(1 / 32, 6);
		expect(abxPValue(4, 5)).toBeCloseTo(6 / 32, 6);
		expect(abxPValue(3, 5)).toBeCloseTo(16 / 32, 6);
		expect(abxPValue(0, 5)).toBe(1);
		expect(abxPValue(0, 0)).toBe(1);
	});

	it('classifies 5/5 as distinguishable (p <= 0.05), 4/5 as suggestive, and 3/5 as transparent', () => {
		const five = formatAbxVerdict(5, 5);
		expect(five.distinguishable).toBe(true);
		expect(five.headline).toContain('5/5');

		const four = formatAbxVerdict(4, 5);
		expect(four.distinguishable).toBe(false);
		expect(four.headline).toContain('Suggestive');

		const three = formatAbxVerdict(3, 5);
		expect(three.distinguishable).toBe(false);
		expect(three.headline).toContain('No reliable difference');
	});

	it('generates deterministic trials with a seeded rng', () => {
		const seq = [0.1, 0.9, 0.4, 0.7, 0.2];
		let idx = 0;
		const trials = generateAbxTrials(5, () => seq[idx++]);
		expect(trials.map((t) => t.hidden)).toEqual(['A', 'B', 'A', 'B', 'A']);
		expect(trials.every((t) => t.guess === null)).toBe(true);
	});

	it('attenuates only the louder master down to the quieter LUFS without boosting above unity', () => {
		const matched = computeLevelMatchGains(-8.0, -14.0);
		expect(matched.matched).toBe(true);
		expect(matched.deltaADb).toBe(-6);
		expect(matched.deltaBDb).toBe(0);
		expect(matched.gainB).toBe(1);
		expect(matched.gainA).toBeCloseTo(10 ** (-6 / 20), 4);

		const unmatched = computeLevelMatchGains(-12, null);
		expect(unmatched.matched).toBe(false);
		expect(unmatched.gainA).toBe(1);
		expect(unmatched.gainB).toBe(1);
	});
});

describe('Semantic DR tones, DR range, and Copy DR.txt builder', () => {
	it('maps DR11+ to success, DR7-10 to neutral, DR0-6 to warning, and never returns action', () => {
		expect(drSemanticTone(14)).toBe('success');
		expect(drSemanticTone(11)).toBe('success');
		expect(drSemanticTone(10.6)).toBe('success');
		expect(drSemanticTone(10)).toBe('neutral');
		expect(drSemanticTone(7)).toBe('neutral');
		expect(drSemanticTone(6)).toBe('warning');
		expect(drSemanticTone(4.2)).toBe('warning');
		expect(drSemanticTone(null)).toBe('neutral');
		expect(drDescriptor(15)).toBe('Very dynamic');
		expect(drDescriptor(5)).toBe('Heavily compressed');
	});

	it('formats album DR range or single DR score cleanly', () => {
		expect(formatDrRange(11, 9, 13)).toBe('DR9-DR13');
		expect(formatDrRange(11, 11, 11)).toBe('DR11');
		expect(formatDrRange(11.4, null, null)).toBe('DR11');
		expect(formatDrRange(null, null, null)).toBeNull();
	});

	it('builds a clean foobar2000-style DR log with hyphens only', () => {
		const text = buildDrLogText(
			{
				title: 'In Rainbows',
				artist_name: 'Radiohead',
				year: 2007,
				dr_score: 9.8,
				dr_min: 8,
				dr_max: 12
			},
			[
				{
					disc_number: 1,
					track_number: 1,
					title: '15 Step',
					duration_seconds: 237,
					dr_score: 8,
					true_peak_dbtp: -0.1,
					plr_db: 11.2,
					lra_lu: 5.4,
					format: 'flac',
					bit_depth: 16,
					sample_rate: 44100
				},
				{
					disc_number: 1,
					track_number: 2,
					title: 'Weird Fishes',
					duration_seconds: 318,
					dr_score: 12,
					true_peak_dbtp: -0.8,
					plr_db: 14.1,
					lra_lu: 7.2,
					format: 'flac',
					bit_depth: 16,
					sample_rate: 44100
				}
			]
		);
		expect(text).toContain('Artist:   Radiohead');
		expect(text).toContain('Album:    In Rainbows (2007)');
		expect(text).toContain('Format:   FLAC / 16-bit / 44.1 kHz');
		expect(text).toContain('DR8');
		expect(text).toContain('DR12');
		expect(text).toContain('Official DR value: DR10 (range DR8-DR12)');
		expect(text).not.toMatch(/[—–]/);
	});
});

describe('Spectrogram decoding & aligned frequency axis ticks', () => {
	it('decodes row-major matrix and samples accurate time/frequency/dB coordinates', () => {
		// 2 cols x 2 rows: row 0 (0 Hz) = [0, 128], row 1 (Nyquist) = [255, 64]
		const raw = new Uint8Array([0, 128, 255, 64]);
		const spec = decodeSpectrogram({
			width: 2,
			height: 2,
			sample_rate: 48000,
			nyquist_hz: 24000,
			duration_ms: 10000,
			min_db: -120,
			max_db: 0,
			cutoff_hz: 16000,
			data_base64: btoa(String.fromCharCode(...raw))
		});
		// Top-left (u=0, v=0) -> Nyquist (row 1, col 0) = byte 255 = 0 dB
		const topLeft = sampleSpectrogramAt(spec, 0, 0);
		expect(topLeft.freqHz).toBe(24000);
		expect(topLeft.db).toBeCloseTo(0, 1);

		// Bottom-left (u=0, v=1) -> 0 Hz (row 0, col 0) = byte 0 = -120 dB
		const bottomLeft = sampleSpectrogramAt(spec, 0, 1);
		expect(bottomLeft.freqHz).toBe(0);
		expect(bottomLeft.db).toBeCloseTo(-120, 1);

		// Thermal LUT has 256 RGBA entries with opaque alpha.
		const lut = getPrintThermalLut();
		expect(lut.length).toBe(256 * 4);
		expect(lut[3]).toBe(255);
		expect(lut[255 * 4 + 3]).toBe(255);
	});

	it('produces evenly aligned kHz axis ticks matching exact Nyquist and drops crowded ticks within 12% of Nyquist', () => {
		const cd = frequencyAxisTicks(22050);
		expect(cd[0].hz).toBe(0);
		expect(cd.at(-1)?.hz).toBe(22050);
		expect(cd.at(-1)?.ratio).toBe(1);
		// 20 kHz sits within 9.3% of 22.05 kHz Nyquist -> dropped so labels never crowd on 390px screens.
		expect(cd.some((t) => t.hz === 20000)).toBe(false);
		for (const tick of cd.slice(0, -1)) {
			expect((22050 - tick.hz) / 22050).toBeGreaterThanOrEqual(0.12);
		}

		const hires = frequencyAxisTicks(48000);
		expect(hires.map((t) => t.hz)).toEqual([0, 10000, 20000, 30000, 40000, 48000]);
		expect(hires[2].ratio).toBeCloseTo(20000 / 48000, 5);
	});
});

describe('Unified lossless codec detection', () => {
	it('recognizes all standard lossless containers including aiff/aif/dsf/dff/wv/ape', () => {
		for (const codec of ['flac', 'ALAC', 'wav', 'aiff', 'aif', 'ape', 'wv', 'dsf', 'dff']) {
			expect(isLosslessCodec(codec)).toBe(true);
		}
		for (const codec of ['mp3', 'opus', 'aac', 'ogg', 'm4a', null, undefined, '']) {
			expect(isLosslessCodec(codec)).toBe(false);
		}
	});
});

describe('Duplicate recordings vs albums A/B pairing', () => {
	const mkTrack = (
		id: string,
		title: string,
		trackNumber: number,
		mbid: string | null,
		albumTitle: string
	): DuplicateTrackCandidate => ({
		id,
		title,
		artist_name: 'Artist',
		album_title: albumTitle,
		disc_number: 1,
		track_number: trackNumber,
		recording_mbid: mbid
	});

	it('pairs recordings groups strictly by target recording_mbid and never by blind disc/track index', () => {
		const studioTracks = [
			mkTrack('s-1', 'Album Intro', 1, 'mbid-intro', 'Studio LP'),
			mkTrack('s-7', 'Hit Single', 7, 'mbid-hit', 'Studio LP')
		];
		const hitsTracks = [
			mkTrack('g-1', 'Other Opening Song', 1, 'mbid-other', 'Greatest Hits'),
			mkTrack('g-3', 'Hit Single', 3, 'mbid-hit', 'Greatest Hits')
		];

		const pairs = pairDuplicateTracks(
			{ id: 'recording:mbid-hit', kind: 'recordings' },
			{ title: 'Studio LP', formats: ['flac'] },
			{ title: 'Greatest Hits', formats: ['flac'] },
			studioTracks,
			hitsTracks
		);
		expect(pairs).toHaveLength(1);
		expect(pairs[0].sideA.source).toEqual({ kind: 'track', trackId: 's-7' });
		expect(pairs[0].sideB.source).toEqual({ kind: 'track', trackId: 'g-3' });

		// Unrelated tracks with matching track numbers 1/1 must NEVER pair on a recordings group.
		const none = pairDuplicateTracks(
			{ id: 'recording:mbid-missing', kind: 'recordings' },
			{ title: 'Studio LP', formats: ['flac'] },
			{ title: 'Greatest Hits', formats: ['flac'] },
			[mkTrack('s-1', 'Alpha', 1, 'mbid-a', 'Studio LP')],
			[mkTrack('g-1', 'Omega', 1, 'mbid-b', 'Greatest Hits')]
		);
		expect(none).toHaveLength(0);
	});
});
