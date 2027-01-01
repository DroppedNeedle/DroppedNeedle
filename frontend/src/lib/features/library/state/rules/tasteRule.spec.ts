import { describe, expect, it } from 'vitest';
import { formatRule } from './summary';
import { defaultRuleForField, serializeRuleGroup, validateRule } from './types';
import { parseRuleGroupParam, parseTrackRuleGroupParam } from './url';

describe('Artist in my taste rule', () => {
	it('defaults to is, reads both ways and survives the URL, for tracks only', () => {
		const rule = defaultRuleForField('artist_taste');
		expect(rule).toEqual({ field: 'artist_taste', op: 'is' });
		expect(validateRule(rule)).toBeNull();
		expect(formatRule(rule)).toBe('Artist in my taste');
		expect(formatRule({ field: 'artist_taste', op: 'is_not' })).toBe('Artist not in my taste');

		const param = serializeRuleGroup({
			match: 'all',
			rules: [{ field: 'artist_taste', op: 'is_not' }]
		});
		expect(parseTrackRuleGroupParam(param)?.rules).toEqual([
			{ field: 'artist_taste', op: 'is_not' }
		]);
		// A stray value or an album list drops it.
		expect(
			parseTrackRuleGroupParam(
				JSON.stringify({ match: 'all', rules: [{ field: 'artist_taste', op: 'is', value: 1 }] })
			)
		).toBeNull();
		expect(parseRuleGroupParam(param, 'albums')).toBeNull();
	});
});
