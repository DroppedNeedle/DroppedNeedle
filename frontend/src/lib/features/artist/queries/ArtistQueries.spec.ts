import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tanstack/svelte-query', () => ({
	createInfiniteQuery: vi.fn((factory: () => unknown) => factory()),
	createQuery: vi.fn((factory: () => unknown) => factory()),
	queryOptions: vi.fn((options: unknown) => options)
}));

const authState = vi.hoisted(() => ({ userId: null as string | null }));

vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: {
		get user() {
			return authState.userId ? { id: authState.userId } : null;
		}
	}
}));

const mockGet = vi.fn();
const mockV3Get = vi.fn();
vi.mock('$lib/api/client', () => ({
	api: {
		get: (...args: unknown[]) => mockGet(...args),
		v3: { GET: (...args: unknown[]) => mockV3Get(...args) }
	}
}));

vi.mock('$lib/queries/QueryClient', () => ({
	setQueryDataWithPersister: vi.fn(),
	queryClient: {
		fetchQuery: vi.fn(({ queryFn }: { queryFn: (ctx: { signal: AbortSignal }) => unknown }) =>
			queryFn({ signal: new AbortController().signal })
		)
	}
}));

beforeEach(() => {
	authState.userId = null;
	mockGet.mockReset();
	mockV3Get.mockReset();
});

import {
	fetchArtistDiscography,
	getArtistReleasesInfiniteQuery,
	getArtistTopSongsQuery
} from './ArtistQueries.svelte';

describe('artist release pagination query', () => {
	it('caps warming polls at 30 per artist key, resetting on cool-down or key change (T9)', () => {
		let artistId = 'artist-1';
		const query = getArtistReleasesInfiniteQuery(() => artistId) as unknown as {
			refetchInterval: (q: {
				state: { data?: { pages?: Array<{ warming?: boolean }> } };
			}) => number | false;
		};

		const state = (warming?: boolean) => ({
			state: { data: { pages: [{ warming }] } }
		});

		for (let i = 0; i < 30; i += 1) {
			expect(query.refetchInterval(state(true))).toBe(2_000);
		}
		expect(query.refetchInterval(state(true))).toBe(false);

		// warming:false resets the budget
		expect(query.refetchInterval(state(false))).toBe(false);
		expect(query.refetchInterval(state(true))).toBe(2_000);

		// artist-key change resets the budget
		artistId = 'artist-2';
		for (let i = 0; i < 30; i += 1) {
			expect(query.refetchInterval(state(true))).toBe(2_000);
		}
		expect(query.refetchInterval(state(true))).toBe(false);
	});
});

it('includes the authenticated user in every source-dependent discovery key', () => {
	authState.userId = 'user-a';
	const userA = getArtistTopSongsQuery(() => ({
		artistId: 'artist-1',
		source: 'listenbrainz'
	})) as unknown as { queryKey: readonly unknown[] };

	authState.userId = 'user-b';
	const userB = getArtistTopSongsQuery(() => ({
		artistId: 'artist-1',
		source: 'listenbrainz'
	})) as unknown as { queryKey: readonly unknown[] };

	expect(userA.queryKey).not.toEqual(userB.queryKey);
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
		const page0Albums = Array.from({ length: 200 }, (_, i) => makeItem(i + 1, 'Album'));
		const page1Albums = Array.from({ length: 40 }, (_, i) => makeItem(201 + i, 'Album'));
		const page1Eps = Array.from({ length: 10 }, (_, i) => makeItem(301 + i, 'EP'));
		const page1Singles = Array.from({ length: 5 }, (_, i) => makeItem(401 + i, 'Single'));

		mockV3Get
			.mockResolvedValueOnce({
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
			})
			.mockResolvedValueOnce({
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
			});

		const result = await fetchArtistDiscography('artist-mbid-1');

		expect(mockV3Get).toHaveBeenCalledTimes(2);
		expect(mockV3Get).toHaveBeenNthCalledWith(
			1,
			'/api/v3/artists/artist-mbid-1/releases?offset=0&limit=200',
			expect.objectContaining({ signal: expect.any(AbortSignal) })
		);
		expect(mockV3Get).toHaveBeenNthCalledWith(
			2,
			'/api/v3/artists/artist-mbid-1/releases?offset=200&limit=200',
			expect.objectContaining({ signal: expect.any(AbortSignal) })
		);
		expect(result.albums).toHaveLength(240);
		expect(result.eps).toHaveLength(10);
		expect(result.singles).toHaveLength(5);
		expect(result.warming).toBe(true);
		expect(result.source_total_count).toBe(255);
	});
});
