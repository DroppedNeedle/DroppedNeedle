import { describe, expect, it } from 'vitest';
import { toAnswer } from './sources';

// A cover address the server already chose is one of its own image routes:
// it is drawn as given (`customUrl`), never as an outside image that gets a
// size suffix, and an answer that does not say whether an album has art of
// its own names no `albumId`, so no artwork route is guessed for it.
const LOCAL = '/api/v3/library/albums/a1/artwork?size=500&v=1';
const GROUP = '/api/v3/covers/release-group/0b8e1e0e-1a3c-4d6e-9f1a-1c2d3e4f5a6b?size=250';

const art = (kind: Parameters<typeof toAnswer>[0], data: unknown) =>
	toAnswer(kind, data).items[0]?.art;

describe('cover addresses from answers that already chose one', () => {
	it('draws a top album and a recently played song by their own address', () => {
		const album = art('top_albums', {
			items: [
				{
					kind: 'album',
					title: 'In Rainbows',
					in_library: true,
					requested: false,
					local_id: 'a1',
					musicbrainz_id: 'rg-1',
					cover_url: LOCAL
				}
			]
		});
		expect(album).toEqual({ kind: 'album', mbid: 'rg-1', customUrl: LOCAL, artMissing: false });

		const song = art('recent', {
			items: [{ kind: 'track', title: 'Reckoner', local_album_id: 'a2', cover_url: GROUP }]
		});
		expect(song).toEqual({ kind: 'album', customUrl: GROUP, artMissing: false });
	});

	it('draws an artist by its ids, never by an image address the answer carries', () => {
		const artist = art('recent', {
			items: [
				{
					kind: 'artist',
					name: 'Radiohead',
					in_library: true,
					local_id: 'ar-1',
					musicbrainz_id: 'mb-1',
					image_url: 'https://example.invalid/radiohead.jpg'
				}
			]
		});
		expect(artist).toEqual({ kind: 'artist', mbid: 'mb-1', localId: 'ar-1', artMissing: false });
	});

	it('draws a Discover pick, a missing album and a request by their own address', () => {
		const pick = art('discover_pick', {
			next: {
				pick_no: 1,
				reason: 'Because you play Portishead',
				album: { title: 'Mezzanine', in_library: false, requested: false, cover_url: GROUP }
			},
			albums: [],
			next_set_at: 0,
			week_number: 1
		});
		expect(pick?.customUrl).toBe(GROUP);
		expect(pick).not.toHaveProperty('albumId');

		const missing = art('artist_gap', {
			artist_id: 'ar-1',
			listed: true,
			missing: [
				{
					title: 'Amnesiac',
					artist_name: 'Radiohead',
					release_group_mbid: 'rg-2',
					art_missing: false,
					requested: false,
					cover_url: GROUP
				}
			]
		});
		expect(missing).toEqual({ kind: 'album', mbid: 'rg-2', customUrl: GROUP, artMissing: false });

		const request = art('requests', {
			count: 1,
			items: [
				{
					album_title: 'Kid A',
					artist_name: 'Radiohead',
					musicbrainz_id: 'rg-3',
					origin: 'user',
					request_kind: 'album',
					requested_at: 1,
					requester_count: 1,
					status: 'pending',
					cover_url: GROUP
				}
			]
		});
		expect(request).toEqual({ kind: 'album', mbid: 'rg-3', customUrl: GROUP, artMissing: false });
	});
});
