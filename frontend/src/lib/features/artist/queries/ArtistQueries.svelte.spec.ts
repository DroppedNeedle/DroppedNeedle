import { beforeEach, describe, expect, it, vi } from 'vitest';

import { queryClient } from '$lib/queries/QueryClient';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import { ArtistQueryKeyFactory } from './ArtistQueryKeyFactory';
import {
	fetchArtistDiscography,
	getArtistReleasesInfiniteQuery,
	getArtistTopSongsQuery
} from './ArtistQueries.svelte';

type ReleasesWire = RouteData<'GET /api/v3/artists/{artist_mbid}/releases'>;

function emptyReleases(): ReleasesWire {
	return {
		albums: [],
		eps: [],
		singles: [],
		offset: 0,
		limit: 50,
		returned_count: 0,
		has_more: false,
		next_offset: null,
		warming: false,
		source_total_count: 0,
		source: 'musicbrainz',
		service_status: null
	} as unknown as ReleasesWire;
}

beforeEach(() => {
	queryClient.clear();
});

describe('artist release pagination query', () => {
	it('caps warming polls at 30 per artist key, resetting on cool-down or key change (T9)', async () => {
		signInAs('user', { id: 'user-a' });
		fakeApi({
			'GET /api/v3/artists/{artist_mbid}/releases': emptyReleases()
		});
		let artistId = 'artist-1';
		const { client } = await mountQueryHook(() => getArtistReleasesInfiniteQuery(() => artistId));

		const queryKey = ArtistQueryKeyFactory.releases('user-a', 'artist-1');
		await vi.waitFor(() => {
			expect(client.getQueryCache().find({ queryKey })?.observers.length).toBeGreaterThan(0);
		});
		const observer = client.getQueryCache().find({ queryKey })?.observers[0] as unknown as {
			options: {
				refetchInterval: (q: {
					state: { data?: { pages?: Array<{ warming?: boolean }> } };
				}) => number | false;
			};
		};
		const refetchInterval = observer.options.refetchInterval;

		const state = (warming?: boolean) => ({
			state: { data: { pages: [{ warming }] } }
		});

		for (let i = 0; i < 30; i += 1) {
			expect(refetchInterval(state(true))).toBe(2_000);
		}
		expect(refetchInterval(state(true))).toBe(false);

		// warming:false resets the budget
		expect(refetchInterval(state(false))).toBe(false);
		expect(refetchInterval(state(true))).toBe(2_000);

		// artist-key change resets the budget
		artistId = 'artist-2';
		for (let i = 0; i < 30; i += 1) {
			expect(refetchInterval(state(true))).toBe(2_000);
		}
		expect(refetchInterval(state(true))).toBe(false);
	});
});

it('includes the authenticated user in every source-dependent discovery key', async () => {
	fakeApi({
		'GET /api/v3/artists/{artist_mbid}/top-songs': {
			tracks: [],
			source: 'listenbrainz',
			service_status: null
		} as unknown as RouteData<'GET /api/v3/artists/{artist_mbid}/top-songs'>
	});

	signInAs('user', { id: 'user-a' });
	const first = await mountQueryHook(
		() =>
			getArtistTopSongsQuery(() => ({
				artistId: 'artist-1',
				source: 'listenbrainz'
			})),
		{ client: queryClient }
	);
	await vi.waitFor(() => expect(first.result.isSuccess).toBe(true));
	first.unmount();

	signInAs('user', { id: 'user-b' });
	const second = await mountQueryHook(
		() =>
			getArtistTopSongsQuery(() => ({
				artistId: 'artist-1',
				source: 'listenbrainz'
			})),
		{ client: queryClient }
	);
	await vi.waitFor(() => expect(second.result.isSuccess).toBe(true));

	const keys = queryClient
		.getQueryCache()
		.getAll()
		.map((q) => q.queryKey);
	expect(keys).toHaveLength(2);
	expect(keys[0]).not.toEqual(keys[1]);
});

describe('fetchArtistDiscography', () => {
	const makeItem = (n: number, type: 'Album' | 'EP' | 'Single') => ({
		id: `rg-${n}`,
		title: `Release ${n}`,
		type,
		year: 2000 + (n % 25),
		in_library: false,
		requested: false
	});

	it('paginates across multiple 200-item pages until has_more is false and merges results', async () => {
		signInAs('user', { id: 'user-a' });
		const page0Albums = Array.from({ length: 200 }, (_, i) => makeItem(i + 1, 'Album'));
		const page1Albums = Array.from({ length: 40 }, (_, i) => makeItem(201 + i, 'Album'));
		const page1Eps = Array.from({ length: 10 }, (_, i) => makeItem(301 + i, 'EP'));
		const page1Singles = Array.from({ length: 5 }, (_, i) => makeItem(401 + i, 'Single'));

		const api = fakeApi({
			'GET /api/v3/artists/{artist_mbid}/releases': ({ query }) => {
				if (query.get('offset') === '0') {
					return {
						albums: page0Albums,
						eps: [],
						singles: [],
						offset: 0,
						limit: 200,
						returned_count: 200,
						has_more: true,
						next_offset: 200,
						warming: true,
						source_total_count: 255,
						source: 'musicbrainz',
						service_status: null
					} as unknown as ReleasesWire;
				}
				return {
					albums: page1Albums,
					eps: page1Eps,
					singles: page1Singles,
					offset: 200,
					limit: 200,
					returned_count: 55,
					has_more: false,
					next_offset: null,
					warming: false,
					source_total_count: 255,
					source: 'musicbrainz',
					service_status: null
				} as unknown as ReleasesWire;
			}
		});

		const result = await fetchArtistDiscography('artist-mbid-1');

		const calls = api.calls('GET /api/v3/artists/{artist_mbid}/releases');
		expect(calls).toHaveLength(2);
		expect(calls[0]?.params).toEqual({ artist_mbid: 'artist-mbid-1' });
		expect(calls[0]?.query.get('offset')).toBe('0');
		expect(calls[0]?.query.get('limit')).toBe('200');
		expect(calls[1]?.query.get('offset')).toBe('200');
		expect(calls[1]?.query.get('limit')).toBe('200');
		expect(result.albums).toHaveLength(240);
		expect(result.eps).toHaveLength(10);
		expect(result.singles).toHaveLength(5);
		expect(result.warming).toBe(true);
		expect(result.source_total_count).toBe(255);
	});
});
