import { QueryClient } from '@tanstack/svelte-query';
import { describe, expect, it } from 'vitest';

import { fakeApi, type RouteData } from '$lib/test/api';
import { getLibraryMembershipQueryOptions } from './LibraryQueries.svelte';

describe('library query endpoints', () => {
	it('chunks discographies larger than the membership request limit', async () => {
		const ids = Array.from(
			{ length: 501 },
			(_, index) => `album-${index.toString().padStart(3, '0')}`
		);
		let chunk = 0;
		const api = fakeApi({
			'POST /api/v3/library/membership': () => {
				chunk += 1;
				if (chunk === 1) {
					return {
						owned_ids: ['album-000'],
						requested_ids: [],
						held_tracks: [{ id: 'album-000', held: 3, expected: 12 }],
						places: [{ id: 'album-000', place: 'on_server' }]
					} as RouteData<'POST /api/v3/library/membership'>;
				}
				return {
					owned_ids: [],
					requested_ids: ['album-500'],
					held_tracks: [],
					places: []
				} as RouteData<'POST /api/v3/library/membership'>;
			}
		});
		const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });

		const result = await client.fetchQuery(getLibraryMembershipQueryOptions('user-a', ids));

		const calls = api.calls('POST /api/v3/library/membership');
		expect(calls).toHaveLength(2);
		expect((calls[0]?.body as { album_ids: string[] }).album_ids).toHaveLength(500);
		expect((calls[1]?.body as { album_ids: string[] }).album_ids).toEqual(['album-500']);
		expect(result).toEqual({
			owned_ids: ['album-000'],
			requested_ids: ['album-500'],
			held_tracks: [{ id: 'album-000', held: 3, expected: 12 }],
			places: [{ id: 'album-000', place: 'on_server' }]
		});
	});
});
