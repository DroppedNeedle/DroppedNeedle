import { describe, expect, it } from 'vitest';
import { suggestionToCrateTrack } from './LocalV3Adapters';
import type { SuggestionTrackV3 } from './LocalV3Queries.svelte';

const RG = '33b4653d-006e-3cc1-8afb-386b15a6cd6e';

function suggestion(overrides: Partial<SuggestionTrackV3> = {}): SuggestionTrackV3 {
	return {
		track_id: 't1',
		title: 'Whole Lotta Love',
		album_title: 'Led Zeppelin II',
		artist_name: 'Led Zeppelin',
		artist_id: 'a1',
		album_id: 'al1',
		release_group_mbid: null,
		cover_available: false,
		art_missing: false,
		format: 'flac',
		year: 1969,
		duration_seconds: 334,
		reason: 'surprise',
		...overrides
	};
}

describe('suggestionToCrateTrack covers', () => {
	it('uses the release group cover when the album has no art of its own', () => {
		const track = suggestionToCrateTrack(suggestion({ release_group_mbid: RG }));
		expect(track.album_mbid).toBe(RG);
		expect(track.cover_url).toBe(`/api/v3/covers/release-group/${RG}?size=250`);
	});

	it('asks for no cover when the server knows there is none', () => {
		const track = suggestionToCrateTrack(suggestion({ release_group_mbid: RG, art_missing: true }));
		expect(track.cover_url).toBeNull();
	});

	it("uses the album's own artwork route without a release group", () => {
		const track = suggestionToCrateTrack(suggestion());
		expect(track.album_mbid).toBeNull();
		expect(track.cover_url).toBe('/api/v3/library/albums/al1/artwork?size=250');
	});
});
