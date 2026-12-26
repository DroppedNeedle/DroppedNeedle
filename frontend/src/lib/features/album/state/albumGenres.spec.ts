import { describe, expect, it } from 'vitest';
import { albumGenres } from './albumGenres';

describe('albumGenres', () => {
	it('puts the genre most tracks have first and keeps three', () => {
		const tagged = ['Soul', 'Trip Hop', null, 'Trip Hop', 'Dub', 'Jazz', undefined];
		expect(albumGenres(tagged.map((genre) => ({ genre })))).toEqual(['Trip Hop', 'Soul', 'Dub']);
		expect(albumGenres([{ genre: null }])).toEqual([]);
	});
});
