import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import { FollowQueryKeyFactory } from './FollowQueryKeyFactory';
import {
	getUnseenConcertsCountQuery,
	getUnseenNewReleasesCountQuery
} from './FollowQueries.svelte';
import {
	createMarkConcertsSeenMutation,
	createMarkNewReleasesSeenMutation,
	createReplaceEventCitiesMutation,
	createSetAutoDownloadMutation,
	createSetFollowMutation,
	createUnfollowMutation
} from './FollowMutations.svelte';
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

	it('isolates Artist A follow and auto-download caches when navigating to Artist B mid-flight', async () => {
		const statusA: FollowStatus = {
			followed: false,
			auto_download: false,
			auto_download_state: 'none'
		};
		const statusB: FollowStatus = {
			followed: true,
			auto_download: true,
			auto_download_state: 'approved'
		};

		for (const outcome of ['error', 'success'] as const) {
			queryClient.clear();
			signInAs('user', { id: 'user-a' });
			let currentMbid = 'artist-a';
			let currentName = 'Artist A';
			const keyA = FollowQueryKeyFactory.status('user-a', 'artist-a');
			const keyB = FollowQueryKeyFactory.status('user-a', 'artist-b');
			queryClient.setQueryData(keyA, statusA);
			queryClient.setQueryData(keyB, statusB);

			const followGate = Promise.withResolvers<
				RouteData<'PUT /api/v3/artists/{artist_mbid}/follow'> | ReturnType<typeof apiError>
			>();
			const api = fakeApi({
				'PUT /api/v3/artists/{artist_mbid}/follow': () => followGate.promise
			});
			const mounted = await mountQueryHook(
				() =>
					createSetFollowMutation(
						() => currentMbid,
						() => currentName
					),
				{ client: queryClient }
			);

			const pending = mounted.result.mutateAsync(true).catch(() => undefined);
			await vi.waitFor(() =>
				expect(api.calls('PUT /api/v3/artists/{artist_mbid}/follow')).toHaveLength(1)
			);
			expect(api.calls('PUT /api/v3/artists/{artist_mbid}/follow')[0]?.params).toEqual({
				artist_mbid: 'artist-a'
			});

			// User navigates from Artist A to Artist B while the PUT is in flight.
			currentMbid = 'artist-b';
			currentName = 'Artist B';

			if (outcome === 'error') {
				followGate.resolve(apiError(500, 'INTERNAL', 'Follow failed'));
			} else {
				followGate.resolve({
					artist_mbid: 'artist-a',
					followed: true,
					auto_download: false,
					auto_download_state: 'none'
				});
			}
			await pending;

			expect(queryClient.getQueryData(keyB)).toEqual(statusB);
			expect(queryClient.getQueryData(keyA)).toEqual(
				outcome === 'error'
					? statusA
					: { followed: true, auto_download: false, auto_download_state: 'none' }
			);
			mounted.unmount();
		}

		for (const outcome of ['error', 'success'] as const) {
			queryClient.clear();
			signInAs('user', { id: 'user-a' });
			let currentMbid = 'artist-a';
			const keyA = FollowQueryKeyFactory.status('user-a', 'artist-a');
			const keyB = FollowQueryKeyFactory.status('user-a', 'artist-b');
			const startA: FollowStatus = {
				followed: true,
				auto_download: false,
				auto_download_state: 'none'
			};
			queryClient.setQueryData(keyA, startA);
			queryClient.setQueryData(keyB, statusB);

			const adGate = Promise.withResolvers<
				RouteData<'PUT /api/v3/artists/{artist_mbid}/auto-download'> | ReturnType<typeof apiError>
			>();
			const api = fakeApi({
				'PUT /api/v3/artists/{artist_mbid}/auto-download': () => adGate.promise
			});
			const mounted = await mountQueryHook(() => createSetAutoDownloadMutation(() => currentMbid), {
				client: queryClient
			});

			const pending = mounted.result.mutateAsync(true).catch(() => undefined);
			await vi.waitFor(() =>
				expect(api.calls('PUT /api/v3/artists/{artist_mbid}/auto-download')).toHaveLength(1)
			);

			currentMbid = 'artist-b';

			if (outcome === 'error') {
				adGate.resolve(apiError(500, 'INTERNAL', 'Auto-download failed'));
			} else {
				adGate.resolve({
					artist_mbid: 'artist-a',
					followed: true,
					auto_download: true,
					auto_download_state: 'pending'
				});
			}
			await pending;

			expect(queryClient.getQueryData(keyB)).toEqual(statusB);
			expect(queryClient.getQueryData(keyA)).toEqual(
				outcome === 'error'
					? startA
					: { followed: true, auto_download: true, auto_download_state: 'pending' }
			);
			mounted.unmount();
		}
	});

	it('never leaks caches, invalidations or toasts into User B across all 6 follow mutations', async () => {
		const toastSpy = vi.spyOn(toastStore, 'show').mockImplementation(() => undefined);

		const runSwitchCase = async (
			name: string,
			setup: () => Promise<{
				start: () => Promise<{ done: Promise<unknown> }>;
				unmount: () => void;
				resolve: () => void;
				seedUserB: () => void;
				assertUserB: () => void;
			}>
		) => {
			queryClient.clear();
			toastSpy.mockClear();
			signInAs('user', { id: 'user-a' });
			const { start, unmount, resolve, seedUserB, assertUserB } = await setup();
			const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries');
			try {
				const { done } = await start();
				await clearUserSessionState();
				signInAs('user', { id: 'user-b' });
				seedUserB();
				invalidateSpy.mockClear();

				resolve();
				await done;

				assertUserB();
				expect(invalidateSpy, `${name}: must not invalidate User B`).not.toHaveBeenCalled();
				expect(toastSpy, `${name}: must not toast User B`).not.toHaveBeenCalled();
			} finally {
				unmount();
				invalidateSpy.mockRestore();
			}
		};

		// 1. setFollow (error + success)
		for (const fail of [true, false]) {
			await runSwitchCase(`setFollow (${fail ? 'error' : 'success'})`, async () => {
				const gate = Promise.withResolvers<
					RouteData<'PUT /api/v3/artists/{artist_mbid}/follow'> | ReturnType<typeof apiError>
				>();
				const api = fakeApi({ 'PUT /api/v3/artists/{artist_mbid}/follow': () => gate.promise });
				const mounted = await mountQueryHook(
					() =>
						createSetFollowMutation(
							() => 'artist-1',
							() => 'Artist 1'
						),
					{ client: queryClient }
				);
				const keyB = FollowQueryKeyFactory.status('user-b', 'artist-1');
				const keepB: FollowStatus = {
					followed: true,
					auto_download: true,
					auto_download_state: 'approved'
				};
				return {
					start: async () => {
						const done = mounted.result.mutateAsync(false).catch(() => undefined);
						await vi.waitFor(() =>
							expect(api.calls('PUT /api/v3/artists/{artist_mbid}/follow')).toHaveLength(1)
						);
						return { done };
					},
					unmount: mounted.unmount,
					resolve: () =>
						gate.resolve(
							fail
								? apiError(500, 'INTERNAL', 'boom')
								: {
										artist_mbid: 'artist-1',
										followed: false,
										auto_download: false,
										auto_download_state: 'none'
									}
						),
					seedUserB: () => queryClient.setQueryData(keyB, keepB),
					assertUserB: () => {
						expect(queryClient.getQueryData(keyB)).toEqual(keepB);
						expect(
							queryClient.getQueryData(FollowQueryKeyFactory.status('user-a', 'artist-1'))
						).toBeUndefined();
					}
				};
			});
		}

		// 2. setAutoDownload (pending toast + cache write on success, rollback on error)
		for (const fail of [true, false]) {
			await runSwitchCase(`setAutoDownload (${fail ? 'error' : 'success'})`, async () => {
				const gate = Promise.withResolvers<
					RouteData<'PUT /api/v3/artists/{artist_mbid}/auto-download'> | ReturnType<typeof apiError>
				>();
				const api = fakeApi({
					'PUT /api/v3/artists/{artist_mbid}/auto-download': () => gate.promise
				});
				const mounted = await mountQueryHook(
					() => createSetAutoDownloadMutation(() => 'artist-1'),
					{ client: queryClient }
				);
				const keyB = FollowQueryKeyFactory.status('user-b', 'artist-1');
				const keepB: FollowStatus = {
					followed: true,
					auto_download: false,
					auto_download_state: 'none'
				};
				return {
					start: async () => {
						const done = mounted.result.mutateAsync(true).catch(() => undefined);
						await vi.waitFor(() =>
							expect(api.calls('PUT /api/v3/artists/{artist_mbid}/auto-download')).toHaveLength(1)
						);
						return { done };
					},
					unmount: mounted.unmount,
					resolve: () =>
						gate.resolve(
							fail
								? apiError(500, 'INTERNAL', 'boom')
								: {
										artist_mbid: 'artist-1',
										followed: true,
										auto_download: true,
										auto_download_state: 'pending'
									}
						),
					seedUserB: () => queryClient.setQueryData(keyB, keepB),
					assertUserB: () => {
						expect(queryClient.getQueryData(keyB)).toEqual(keepB);
						expect(
							queryClient.getQueryData(FollowQueryKeyFactory.status('user-a', 'artist-1'))
						).toBeUndefined();
					}
				};
			});
		}

		// 3. markNewReleasesSeen
		await runSwitchCase('markNewReleasesSeen', async () => {
			const gate = Promise.withResolvers<RouteData<'POST /api/v3/following/new-releases/seen'>>();
			const api = fakeApi({ 'POST /api/v3/following/new-releases/seen': () => gate.promise });
			const mounted = await mountQueryHook(() => createMarkNewReleasesSeenMutation(), {
				client: queryClient
			});
			const keyB = FollowQueryKeyFactory.newReleasesUnseen('user-b');
			return {
				start: async () => {
					const done = mounted.result.mutateAsync().catch(() => undefined);
					await vi.waitFor(() =>
						expect(api.calls('POST /api/v3/following/new-releases/seen')).toHaveLength(1)
					);
					return { done };
				},
				unmount: mounted.unmount,
				resolve: () => gate.resolve({ count: 0 }),
				seedUserB: () => queryClient.setQueryData(keyB, { count: 4 }),
				assertUserB: () => expect(queryClient.getQueryData(keyB)).toEqual({ count: 4 })
			};
		});

		// 4. replaceEventCities (success + error)
		for (const fail of [false, true]) {
			await runSwitchCase(`replaceEventCities (${fail ? 'error' : 'success'})`, async () => {
				const gate = Promise.withResolvers<
					RouteData<'PUT /api/v3/following/concerts/cities'> | ReturnType<typeof apiError>
				>();
				const api = fakeApi({ 'PUT /api/v3/following/concerts/cities': () => gate.promise });
				const mounted = await mountQueryHook(() => createReplaceEventCitiesMutation(), {
					client: queryClient
				});
				const keyB = FollowQueryKeyFactory.concertCities('user-b');
				const citiesB = {
					items: [
						{
							city_name: 'London',
							country_code: 'GB',
							latitude: 51.5,
							longitude: -0.1,
							radius_km: 50
						}
					]
				};
				const berlin = {
					city_name: 'Berlin',
					country_code: 'DE',
					latitude: 52.5,
					longitude: 13.4,
					radius_km: 50
				};
				return {
					start: async () => {
						const done = mounted.result.mutateAsync([berlin]).catch(() => undefined);
						await vi.waitFor(() =>
							expect(api.calls('PUT /api/v3/following/concerts/cities')).toHaveLength(1)
						);
						return { done };
					},
					unmount: mounted.unmount,
					resolve: () =>
						gate.resolve(fail ? apiError(500, 'INTERNAL', 'boom') : { items: [berlin] }),
					seedUserB: () => queryClient.setQueryData(keyB, citiesB),
					assertUserB: () => expect(queryClient.getQueryData(keyB)).toEqual(citiesB)
				};
			});
		}

		// 5. markConcertsSeen
		await runSwitchCase('markConcertsSeen', async () => {
			const gate = Promise.withResolvers<RouteData<'POST /api/v3/following/concerts/seen'>>();
			const api = fakeApi({ 'POST /api/v3/following/concerts/seen': () => gate.promise });
			const mounted = await mountQueryHook(() => createMarkConcertsSeenMutation(), {
				client: queryClient
			});
			const keyB = FollowQueryKeyFactory.concertsUnseen('user-b');
			return {
				start: async () => {
					const done = mounted.result.mutateAsync().catch(() => undefined);
					await vi.waitFor(() =>
						expect(api.calls('POST /api/v3/following/concerts/seen')).toHaveLength(1)
					);
					return { done };
				},
				unmount: mounted.unmount,
				resolve: () => gate.resolve({ count: 0 }),
				seedUserB: () => queryClient.setQueryData(keyB, { count: 3 }),
				assertUserB: () => expect(queryClient.getQueryData(keyB)).toEqual({ count: 3 })
			};
		});

		// 6. unfollow (success + error)
		for (const fail of [false, true]) {
			await runSwitchCase(`unfollow (${fail ? 'error' : 'success'})`, async () => {
				const gate = Promise.withResolvers<
					RouteData<'PUT /api/v3/artists/{artist_mbid}/follow'> | ReturnType<typeof apiError>
				>();
				const api = fakeApi({ 'PUT /api/v3/artists/{artist_mbid}/follow': () => gate.promise });
				const mounted = await mountQueryHook(() => createUnfollowMutation(), {
					client: queryClient
				});
				const keyB = FollowQueryKeyFactory.status('user-b', 'artist-1');
				const keepB: FollowStatus = {
					followed: true,
					auto_download: false,
					auto_download_state: 'none'
				};
				return {
					start: async () => {
						const done = mounted.result.mutateAsync('artist-1').catch(() => undefined);
						await vi.waitFor(() =>
							expect(api.calls('PUT /api/v3/artists/{artist_mbid}/follow')).toHaveLength(1)
						);
						return { done };
					},
					unmount: mounted.unmount,
					resolve: () =>
						gate.resolve(
							fail
								? apiError(500, 'INTERNAL', 'boom')
								: {
										artist_mbid: 'artist-1',
										followed: false,
										auto_download: false,
										auto_download_state: 'none'
									}
						),
					seedUserB: () => queryClient.setQueryData(keyB, keepB),
					assertUserB: () => expect(queryClient.getQueryData(keyB)).toEqual(keepB)
				};
			});
		}
	});
});
