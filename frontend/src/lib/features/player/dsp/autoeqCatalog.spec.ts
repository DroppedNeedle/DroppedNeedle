import { describe, expect, it } from 'vitest';
import {
	AUTOEQ_CATALOG_SENTINEL,
	AUTOEQ_COUNT,
	getAutoEqProfile,
	searchAutoEqCatalog
} from './autoeqCatalog';

describe('autoeqCatalog', () => {
	it('exports the bundle sentinel and decodes Sennheiser HD 650 via compact token search', () => {
		expect(AUTOEQ_CATALOG_SENTINEL).toBe('AUTOEQ_CATALOG_V1');
		expect(AUTOEQ_COUNT).toBeGreaterThan(2000);

		const hits = searchAutoEqCatalog('hd650');
		const hd650 = hits.find((h) => h.name === 'Sennheiser HD 650');
		expect(hd650).toBeDefined();
		expect(hd650!.preampDb).toBe(-6.1);
		expect(hd650!.source).toBe('oratory1990');

		const profile = getAutoEqProfile(hd650!.index);
		expect(profile).not.toBeNull();
		expect(profile!.preampDb).toBe(-6.1);
		expect(profile!.filters).toHaveLength(10);
		expect(profile!.filters[0]).toEqual({
			type: 'lowshelf',
			frequency: 105,
			gain: 6.4,
			q: 0.7
		});
		expect(profile!.filters.some((f) => f.type === 'highshelf')).toBe(true);
		expect(profile!.filters.some((f) => f.gain < 0)).toBe(true);
	});

	it('respects the search limit and returns null for out-of-range indices', () => {
		expect(searchAutoEqCatalog('', 15)).toHaveLength(15);
		expect(getAutoEqProfile(-1)).toBeNull();
		expect(getAutoEqProfile(AUTOEQ_COUNT + 10)).toBeNull();
	});
});
