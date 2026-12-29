import { describe, expect, it } from 'vitest';
import { formatRule } from './summary';
import { defaultRuleForField, normalizeRule, serializeRuleGroup, validateRule } from './types';
import { parseTrackRuleGroupParam } from './url';

describe('Mastering & Audio Health smart playlist rules', () => {
	it('builds sensible defaults, validates, and formats all 5 new rules', () => {
		const dr = defaultRuleForField('dynamic_range');
		expect(dr).toEqual({ field: 'dynamic_range', op: 'at_least', value: 11 });
		expect(validateRule(dr)).toBeNull();
		expect(formatRule(dr)).toBe('DR 11+');

		const lra = { field: 'loudness_range' as const, op: 'between' as const, min: 4, max: 12 };
		expect(validateRule(lra)).toBeNull();
		expect(formatRule(lra)).toBe('LRA 4-12 LU');

		const tp = { field: 'true_peak' as const, op: 'at_most' as const, value: -1 };
		expect(validateRule(tp)).toBeNull();
		expect(formatRule(tp)).toContain('-1');

		const plr = { field: 'plr' as const, op: 'at_least' as const, value: 12 };
		expect(validateRule(plr)).toBeNull();
		expect(formatRule(plr)).toContain('12');

		const health = defaultRuleForField('audio_health');
		expect(health).toEqual({ field: 'audio_health', value: 'verified_lossless' });
		expect(validateRule(health)).toBeNull();
		expect(formatRule(health)).toContain('Verified lossless');
	});

	it('rejects inverted between bounds and empty numbers, and matches Wave 1 server rule bounds', () => {
		expect(
			validateRule(normalizeRule({ field: 'dynamic_range', op: 'between', min: 14, max: 8 }))
		).not.toBeNull();
		expect(validateRule({ field: 'dynamic_range', op: 'at_least', value: null })).not.toBeNull();

		// Widened Wave 1 server bounds: DR 0..60, LRA 0..100, True Peak -60..12, PLR 0..60.
		expect(validateRule({ field: 'dynamic_range', op: 'at_most', value: 60 })).toBeNull();
		expect(validateRule({ field: 'dynamic_range', op: 'at_most', value: 61 })).not.toBeNull();
		expect(validateRule({ field: 'loudness_range', op: 'at_most', value: 100 })).toBeNull();
		expect(validateRule({ field: 'loudness_range', op: 'at_most', value: 101 })).not.toBeNull();
		expect(validateRule({ field: 'true_peak', op: 'at_most', value: 12 })).toBeNull();
		expect(validateRule({ field: 'true_peak', op: 'at_most', value: 13 })).not.toBeNull();
		expect(validateRule({ field: 'plr', op: 'at_most', value: 60 })).toBeNull();
		expect(validateRule({ field: 'plr', op: 'at_most', value: 61 })).not.toBeNull();
	});

	it('round-trips mastering and audio_health rules through URL query parameters', () => {
		const group = {
			match: 'all' as const,
			rules: [
				{ field: 'dynamic_range' as const, op: 'at_least' as const, value: 11 },
				{ field: 'true_peak' as const, op: 'at_most' as const, value: -1 },
				{ field: 'audio_health' as const, value: 'clean' as const }
			]
		};
		const encoded = serializeRuleGroup(group);
		expect(encoded).toBeTruthy();
		const parsed = parseTrackRuleGroupParam(encoded);
		expect(parsed).toEqual(group);
	});
});
