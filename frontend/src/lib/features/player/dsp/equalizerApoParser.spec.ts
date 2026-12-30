import { describe, expect, it } from 'vitest';
import { parseEqualizerApo } from './equalizerApoParser';

describe('parseEqualizerApo', () => {
	it('parses preamp, all filter aliases, decimal commas, kHz units, OFF skips, and shelf default Q', () => {
		const input = `
# Sample EqualizerAPO export
Preamp: -6,1 dB
Filter 1: ON LSC Fc 105 Hz Gain 5,8 dB Q 0,70
Filter 2: ON PK Fc 1.2 kHz Gain -2.5 dB Q 2.1
Filter 3: OFF PK Fc 500 Hz Gain 4.0 dB Q 1.0
Filter 4: ON LS Fc 80 Hz Gain 3 dB
Filter 5: ON HSQ Fc 10 kHz Gain -1.5 dB
Filter 6: ON PEQ Fc 3500 Hz Gain +1.2 dB Q 3.4
Filter 7: ON LSQ Fc 60 Hz Gain 2 dB Q 0.8
Filter 8: ON HSC Fc 8000 Hz Gain -0.5 dB Q 0.71
Filter 9: ON HS Fc 12 kHz Gain 1 dB
`;
		const result = parseEqualizerApo(input);
		expect(result.ok).toBe(true);
		if (!result.ok) return;

		expect(result.preampDb).toBe(-6.1);
		expect(result.warnings).toEqual([]);
		expect(result.filters).toEqual([
			{ type: 'lowshelf', frequency: 105, gain: 5.8, q: 0.7 },
			{ type: 'peaking', frequency: 1200, gain: -2.5, q: 2.1 },
			{ type: 'lowshelf', frequency: 80, gain: 3, q: 0.71 },
			{ type: 'highshelf', frequency: 10000, gain: -1.5, q: 0.71 },
			{ type: 'peaking', frequency: 3500, gain: 1.2, q: 3.4 },
			{ type: 'lowshelf', frequency: 60, gain: 2, q: 0.8 },
			{ type: 'highshelf', frequency: 8000, gain: -0.5, q: 0.71 },
			{ type: 'highshelf', frequency: 12000, gain: 1, q: 0.71 }
		]);
	});

	it('caps active filters at 10 and clamps out-of-range values with warnings', () => {
		const lines = [
			'Preamp: -40 dB',
			...Array.from(
				{ length: 12 },
				(_, i) => `Filter ${i + 1}: ON PK Fc ${100 + i * 200} Hz Gain ${i === 0 ? 35 : 1} dB Q 1.5`
			)
		].join('\n');

		const result = parseEqualizerApo(lines);
		expect(result.ok).toBe(true);
		if (!result.ok) return;

		expect(result.preampDb).toBe(-24);
		expect(result.filters).toHaveLength(10);
		expect(result.filters[0].gain).toBe(24);
		expect(result.warnings.some((w) => w.includes('Preamp'))).toBe(true);
		expect(result.warnings.some((w) => w.includes('Filter 1 gain'))).toBe(true);
		expect(result.warnings.some((w) => w.includes('first 10 active filters'))).toBe(true);
	});

	it('returns a typed error when no active filters are found', () => {
		const empty = parseEqualizerApo('Preamp: -3 dB\nFilter 1: OFF PK Fc 100 Hz Gain 2 dB Q 1');
		expect(empty.ok).toBe(false);
		if (!empty.ok) expect(empty.error).toContain('No active EqualizerAPO filters');

		const junk = parseEqualizerApo('hello world');
		expect(junk.ok).toBe(false);
	});

	it('supports ON None skips, LS/HS 6 dB slope syntax, BW Oct Q conversion, and missing-Preamp headroom warning', () => {
		const input = `
Filter 1: ON None Fc 100 Hz Gain 0 dB Q 1.0
Filter 2: ON LS 6 dB Fc 105 Hz Gain 5.0 dB
Filter 3: ON HS 6 dB Fc 8000 Hz Gain 2.5 dB
Filter 4: ON PK Fc 2000 Hz Gain 3.0 dB BW Oct 1.0
`;
		const result = parseEqualizerApo(input);
		expect(result.ok).toBe(true);
		if (!result.ok) return;

		expect(result.hasExplicitPreamp).toBe(false);
		expect(result.preampDb).toBe(0);
		expect(result.suggestedPreampDb).toBeLessThan(-4);
		expect(result.warnings.some((w) => w.includes('No Preamp line found'))).toBe(true);
		expect(result.filters).toHaveLength(3);
		expect(result.filters[0]).toEqual({ type: 'lowshelf', frequency: 105, gain: 5, q: 0.5 });
		expect(result.filters[1]).toEqual({ type: 'highshelf', frequency: 8000, gain: 2.5, q: 0.5 });
		expect(result.filters[2].type).toBe('peaking');
		expect(result.filters[2].q).toBeCloseTo(1.41, 2);
	});
});
