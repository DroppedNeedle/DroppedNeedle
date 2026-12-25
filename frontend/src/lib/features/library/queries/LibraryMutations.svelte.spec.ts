import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { WantedQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient } from '$lib/queries/QueryClient';
import { libraryStore } from '$lib/stores/library';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import { createRemoveLibraryAlbumMutation } from './LibraryMutations.svelte';
import { LibraryQueryKeyFactory } from './LibraryQueryKeyFactory';

beforeEach(() => {
	queryClient.clear();
	signInAs('admin', { id: 'admin-1' });
});

afterEach(() => {
	vi.restoreAllMocks();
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
