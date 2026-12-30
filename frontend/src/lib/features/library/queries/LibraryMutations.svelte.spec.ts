import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { entries, get } from 'idb-keyval';
import { notifyManager } from '@tanstack/svelte-query';
import { PERSISTER_KEY_PREFIX } from '@tanstack/svelte-query-persist-client';

import { RatingQueryKeyFactory, WantedQueryKeyFactory } from '$lib/queries/featureKeys';
import { clearPersistedQueryCache } from '$lib/queries/IndexedDbPersister.svelte';
import { PERSIST } from '$lib/queries/persistedCache';
import { queryClient } from '$lib/queries/QueryClient';
import { libraryStore } from '$lib/stores/library';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import { createSetFavoriteMutation } from './FavoriteMutations.svelte';
import { createRemoveLibraryAlbumMutation } from './LibraryMutations.svelte';
import { LibraryQueryKeyFactory } from './LibraryQueryKeyFactory';
import { createSetRatingMutation, type RatingLookup } from './ratings.svelte';

beforeEach(async () => {
	queryClient.clear();
	await clearPersistedQueryCache();
	signInAs('admin', { id: 'admin-1' });
});

afterEach(async () => {
	vi.restoreAllMocks();
	queryClient.clear();
	await clearPersistedQueryCache();
});

describe('album removal mutation', () => {
	it('clears exact membership and declares the catalog and wanted changed', async () => {
		const removeMbid = vi.spyOn(libraryStore, 'removeMbid').mockImplementation(() => {});
		const albumKey = LibraryQueryKeyFactory.album('admin-1', 'release-1');
		const catalogKey = LibraryQueryKeyFactory.catalog.stats('admin-1');
		const wantedKey = WantedQueryKeyFactory.list('admin-1');
		queryClient.setQueryData(albumKey, {
			in_library: true,
			track_count: 5,
			tracks: [{ id: 't-1' }]
		});
		queryClient.setQueryData(catalogKey, { items: [] });
		queryClient.setQueryData(wantedKey, { items: [] });

		const api = fakeApi({
			'DELETE /api/v3/library/albums/{id}': {
				id: 'rg-1',
				removed_track_ids: []
			} as unknown as RouteData<'DELETE /api/v3/library/albums/{id}'>
		});

		const { result } = await mountQueryHook(() => createRemoveLibraryAlbumMutation(), {
			client: queryClient
		});

		await result.mutateAsync({
			mbid: 'release-1',
			albumId: 'local-1',
			expectedRevision: 4,
			expectedListingRevision: 6,
			stopWanted: true
		});

		const call = api.calls('DELETE /api/v3/library/albums/{id}')[0];
		expect(call?.params).toEqual({ id: 'local-1' });
		expect(call?.query.get('expected_revision')).toBe('4');
		expect(call?.query.get('expected_listing_revision')).toBe('6');
		expect(call?.query.get('delete_files')).toBe('true');
		expect(call?.query.get('stop_wanted')).toBe('true');
		expect(call?.query.get('for_everyone')).toBe('false');

		expect(removeMbid).toHaveBeenCalledWith('release-1');
		expect(removeMbid).toHaveBeenCalledWith('rg-1');
		expect(queryClient.getQueryData(albumKey)).toEqual({
			in_library: false,
			track_count: 0,
			tracks: []
		});
		expect(queryClient.getQueryState(catalogKey)?.isInvalidated).toBe(true);
		expect(queryClient.getQueryState(wantedKey)?.isInvalidated).toBe(true);
	});

	it('does not report cache housekeeping failures as removal failures', async () => {
		vi.spyOn(libraryStore, 'removeMbid').mockImplementation(() => {});
		vi.spyOn(queryClient, 'setQueryData').mockImplementationOnce(() => {
			throw new Error('IndexedDB unavailable');
		});
		const consoleError = vi.spyOn(console, 'error').mockImplementation(() => undefined);
		fakeApi({
			'DELETE /api/v3/library/albums/{id}': {
				id: 'rg-1',
				removed_track_ids: []
			} as unknown as RouteData<'DELETE /api/v3/library/albums/{id}'>
		});

		const { result } = await mountQueryHook(() => createRemoveLibraryAlbumMutation(), {
			client: queryClient
		});

		await expect(
			result.mutateAsync({
				mbid: 'rg-1',
				albumId: 'local-1',
				expectedRevision: 4,
				expectedListingRevision: 6,
				stopWanted: false
			})
		).resolves.toMatchObject({ id: 'rg-1' });
		expect(consoleError).toHaveBeenCalledTimes(1);
	});
});

describe('cross-account favorite and rating rollback isolation', () => {
	it('never resurrects User A favorite rows in memory or IDB or toasts User B on mid-flight switch', async () => {
		const toastSpy = vi.spyOn(toastStore, 'show').mockImplementation(() => undefined);

		for (const outcome of ['error', 'merged'] as const) {
			await clearUserSessionState();
			toastSpy.mockClear();
			signInAs('user', { id: 'user-a' });

			const keyA = LibraryQueryKeyFactory.catalog.albumDetail('user-a', 'album-1');
			await queryClient.fetchQuery({
				queryKey: keyA,
				meta: PERSIST,
				queryFn: async () => ({
					id: 'album-1',
					is_compilation: false,
					favorite: false
				})
			});
			const hashA = queryClient.getQueryCache().find({ queryKey: keyA, exact: true })!.queryHash;
			const storageKeyA = `${PERSISTER_KEY_PREFIX}-${hashA}`;

			const gate = Promise.withResolvers<
				RouteData<'PUT /api/v3/favorites/{kind}/{item_id}'> | ReturnType<typeof apiError>
			>();
			const api = fakeApi({
				'PUT /api/v3/favorites/{kind}/{item_id}': () => gate.promise
			});
			const mounted = await mountQueryHook(() => createSetFavoriteMutation(), {
				client: queryClient
			});

			const pending = mounted.result
				.mutateAsync({ kind: 'album', itemId: 'album-1', favorited: true })
				.catch(() => undefined);
			await vi.waitFor(() =>
				expect(api.calls('PUT /api/v3/favorites/{kind}/{item_id}')).toHaveLength(1)
			);

			await clearUserSessionState();
			signInAs('user', { id: 'user-b' });
			const keyB = LibraryQueryKeyFactory.catalog.stats('user-b');
			queryClient.setQueryData(keyB, { albums: 5 });
			const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries');

			if (outcome === 'error') {
				gate.resolve(apiError(500, 'INTERNAL', 'Favorite failed'));
			} else {
				gate.resolve({
					kind: 'album',
					item_id: 'album-merged-2',
					favorited: true
				});
			}
			await pending;
			await new Promise<void>((resolve) => notifyManager.schedule(resolve));
			await Promise.resolve();

			expect(queryClient.getQueryData(keyA)).toBeUndefined();
			expect(await get(storageKeyA)).toBeUndefined();
			expect(await entries()).toEqual([]);
			expect(invalidateSpy).not.toHaveBeenCalled();
			expect(toastSpy).not.toHaveBeenCalled();

			mounted.unmount();
			invalidateSpy.mockRestore();
		}
	});

	it('never resurrects User A ratings in memory or IDB, invalidates User B, or toasts on mid-flight switch', async () => {
		const toastSpy = vi.spyOn(toastStore, 'show').mockImplementation(() => undefined);

		for (const outcome of ['error', 'merged'] as const) {
			await clearUserSessionState();
			toastSpy.mockClear();
			signInAs('user', { id: 'user-a' });

			const keyA = RatingQueryKeyFactory.lookup('user-a', [], ['track-1'], []);
			const lookupA: RatingLookup = { albums: {}, tracks: { 'track-1': 2 }, artists: {} };
			await queryClient.fetchQuery({
				queryKey: keyA,
				meta: PERSIST,
				queryFn: async () => lookupA
			});
			const hashA = queryClient.getQueryCache().find({ queryKey: keyA, exact: true })!.queryHash;
			const storageKeyA = `${PERSISTER_KEY_PREFIX}-${hashA}`;

			const gate = Promise.withResolvers<
				RouteData<'PUT /api/v3/ratings/{kind}/{item_id}'> | ReturnType<typeof apiError>
			>();
			const api = fakeApi({
				'PUT /api/v3/ratings/{kind}/{item_id}': () => gate.promise
			});
			const mounted = await mountQueryHook(() => createSetRatingMutation(), {
				client: queryClient
			});

			const pending = mounted.result
				.mutateAsync({ kind: 'track', itemId: 'track-1', rating: 5 })
				.catch(() => undefined);
			await vi.waitFor(() =>
				expect(api.calls('PUT /api/v3/ratings/{kind}/{item_id}')).toHaveLength(1)
			);

			await clearUserSessionState();
			signInAs('user', { id: 'user-b' });
			const keyB = RatingQueryKeyFactory.lookup('user-b', [], ['track-1'], []);
			queryClient.setQueryData(keyB, { albums: {}, tracks: { 'track-1': 4 }, artists: {} });
			const invalidateSpy = vi.spyOn(queryClient, 'invalidateQueries');

			if (outcome === 'error') {
				gate.resolve(apiError(500, 'INTERNAL', 'Rating failed'));
			} else {
				gate.resolve({
					kind: 'track',
					item_id: 'track-merged-2',
					rating: 5,
					recording_copy_ids: []
				});
			}
			await pending;
			await new Promise<void>((resolve) => notifyManager.schedule(resolve));
			await Promise.resolve();

			expect(queryClient.getQueryData(keyA)).toBeUndefined();
			expect(await get(storageKeyA)).toBeUndefined();
			expect(await entries()).toEqual([]);
			expect(invalidateSpy).not.toHaveBeenCalled();
			expect(toastSpy).not.toHaveBeenCalled();

			mounted.unmount();
			invalidateSpy.mockRestore();
		}
	});
});
