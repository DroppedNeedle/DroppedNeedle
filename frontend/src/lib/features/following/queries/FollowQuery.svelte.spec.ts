import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import { FollowQueryKeyFactory } from './FollowQueryKeyFactory';
import {
	getUnseenConcertsCountQuery,
	getUnseenNewReleasesCountQuery
} from './FollowQueries.svelte';
import { createSetAutoDownloadMutation } from './FollowMutations.svelte';
import type { FollowStatus } from './types';

const MBID = 'artist-1';

beforeEach(() => {
	queryClient.clear();
	authStore.clear();
});

afterEach(() => {
	vi.restoreAllMocks();
});

describe('unseen counts', () => {
	it('key each count to the signed-in user, and stay off while nobody is', async () => {
		const api = fakeApi({
			'GET /api/v3/following/new-releases/unseen-count': { count: 2 },
			'GET /api/v3/following/concerts/unseen-count': { count: 1 }
		});

		// Signed out: both queries stay disabled and fire no requests.
		const signedOut = await mountQueryHook(
			() => ({
				releases: getUnseenNewReleasesCountQuery(),
				concerts: getUnseenConcertsCountQuery()
			}),
			{ client: queryClient }
		);
		expect(api.calls()).toHaveLength(0);
		signedOut.unmount();

		for (const id of ['userA', 'userB']) {
			signInAs('user', { id });
			const mounted = await mountQueryHook(
				() => ({
					releases: getUnseenNewReleasesCountQuery(),
					concerts: getUnseenConcertsCountQuery()
				}),
				{ client: queryClient }
			);
			await vi.waitFor(() => {
				expect(mounted.result.releases.isSuccess).toBe(true);
				expect(mounted.result.concerts.isSuccess).toBe(true);
			});
			expect(queryClient.getQueryData(FollowQueryKeyFactory.newReleasesUnseen(id))).toEqual({
				count: 2
			});
			expect(queryClient.getQueryData(FollowQueryKeyFactory.concertsUnseen(id))).toEqual({
				count: 1
			});
			mounted.unmount();
		}

		expect(api.calls('GET /api/v3/following/new-releases/unseen-count')).toHaveLength(2);
		expect(api.calls('GET /api/v3/following/concerts/unseen-count')).toHaveLength(2);
	});
});

describe('follow mutations', () => {
	it('auto-download goes pending for a user and approved for an admin before the answer', async () => {
		for (const [role, expectedState] of [
			['user', 'pending'],
			['admin', 'approved']
		] as const) {
			queryClient.clear();
			signInAs(role, { id: 'userA' });
			const gate =
				Promise.withResolvers<RouteData<'PUT /api/v3/artists/{artist_mbid}/auto-download'>>();
			const api = fakeApi({
				'PUT /api/v3/artists/{artist_mbid}/auto-download': () => gate.promise
			});
			const mounted = await mountQueryHook(() => createSetAutoDownloadMutation(() => MBID), {
				client: queryClient
			});

			const pending = mounted.result.mutateAsync(true);
			await vi.waitFor(() =>
				expect(api.calls('PUT /api/v3/artists/{artist_mbid}/auto-download')).toHaveLength(1)
			);

			const cached = queryClient.getQueryData<FollowStatus>(
				FollowQueryKeyFactory.status('userA', MBID)
			);
			expect(cached?.auto_download).toBe(true);
			expect(cached?.auto_download_state).toBe(expectedState);

			gate.resolve({
				followed: true,
				auto_download: true,
				auto_download_state: expectedState
			} as RouteData<'PUT /api/v3/artists/{artist_mbid}/auto-download'>);
			await pending;
			mounted.unmount();
		}
	});
});
