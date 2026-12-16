import { describe, expect, it } from 'vitest';

import {
	PATH_RULE_PRESETS,
	faultsNow,
	firstFaultSentence,
	placesNow,
	presetOf,
	shadowedBy,
	withDiscFolder
} from './pathRulePresets';

describe('path rule presets', () => {
	it('reads every preset, its older spellings and any spacing back as itself', () => {
		for (const preset of PATH_RULE_PRESETS.filter((entry) => entry.id !== 'custom')) {
			expect(presetOf(preset.condition)).toBe(preset.id);
		}
		expect(
			presetOf('or( equals(primary_release_type,"Single") ,equals(primary_release_type, "EP"))')
		).toBe('single_or_ep');
		expect(presetOf('contains(release_type, "live")')).toBe('live');
		expect(presetOf('contains(release_type, "demo")')).toBe('demo');
		expect(presetOf('contains(release_type, "soundtrack")')).toBe('soundtrack');
		expect(presetOf('equals(compilation, "1")')).toBe('compilation');
		expect(presetOf('not(equals(total_discs, "1"))')).toBe('multi_disc');
	});

	it('keeps any other condition as a custom one, spaces inside quotes included', () => {
		expect(presetOf('and(is_multi_disc, equals(primary_release_type, "Album"))')).toBe('custom');
		expect(presetOf('contains(secondary_release_types, "Live ")')).toBe('custom');
		expect(presetOf('')).toBe('custom');
	});

	it('starts a multi-disc layout with a disc folder above the file name', () => {
		expect(withDiscFolder('{albumartist}/{album}/{track:02d} - {title}.{ext}')).toBe(
			'{albumartist}/{album}/{default(medium_format, "Disc")} - {disc:02d}/{track:02d} - {title}.{ext}'
		);
		// A slash inside an expression is not a folder.
		expect(withDiscFolder('{album}/{replace(title, "/", "-")}.{ext}')).toBe(
			'{album}/{default(medium_format, "Disc")} - {disc:02d}/{replace(title, "/", "-")}.{ext}'
		);
		expect(withDiscFolder('{title}.{ext}')).toBe(
			'{default(medium_format, "Disc")} - {disc:02d}/{title}.{ext}'
		);
	});

	it('says which earlier rule takes every example a preset rule is for', () => {
		const conditions = [
			'is_multi_disc',
			'contains(secondary_release_types, "Live")',
			PATH_RULE_PRESETS[0].condition,
			'not(is_empty(album))'
		];
		const samples = [
			{ sample: 'two_discs' as const, matched_rule_index: 0 },
			{ sample: 'live' as const, matched_rule_index: 0 },
			{ sample: 'single' as const, matched_rule_index: 2 },
			{ sample: 'ep' as const, matched_rule_index: 3 }
		];
		// Live is taken by rule 1; Single or EP still gets the Single; custom
		// rules are never flagged.
		expect(shadowedBy(conditions, samples)).toEqual([null, 0, null, null]);
		expect(
			shadowedBy(conditions, [
				{ sample: 'single', matched_rule_index: 1 },
				{ sample: 'ep', matched_rule_index: 0 }
			])[2]
		).toBe(0);
		expect(shadowedBy(conditions, [])).toEqual([null, null, null, null]);
	});

	it('lines a preview answer up with the rules as they are now', () => {
		expect(placesNow(['a', 'b', 'c'], ['a', 'b', 'c'])).toEqual([0, 1, 2]);
		expect(placesNow(['a', 'b', 'c'], ['c', 'a'])).toEqual([1, null, 0]);
		// Draft ids that repeat line up only where nothing moved.
		expect(placesNow(['x', 'x'], ['x', 'x'])).toEqual([0, 1]);
		expect(placesNow(['x', 'x'], ['x', 'x', 'y'])).toEqual([null, null]);

		const fault = { line: 1, column: 5, message: 'Unknown value "albm".' };
		const faults = faultsNow(
			[
				{ id: 'a', template_fault: null },
				{ id: 'b', condition_fault: null, template_fault: fault, multi_disc_fault: null }
			],
			['b', 'a']
		);
		expect(faults.map((entry) => entry?.id ?? null)).toEqual(['b', null]);
		expect(firstFaultSentence(faults)).toBe('Rule 1 has an error in its path template.');
		expect(firstFaultSentence([null, { id: 'c', multi_disc_fault: fault }])).toBe(
			'Rule 2 has an error in its multi-disc layout.'
		);
		expect(firstFaultSentence([null])).toBeNull();
	});
});
