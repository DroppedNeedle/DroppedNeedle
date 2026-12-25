import { QueryClient } from '@tanstack/svelte-query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { queryClient } from '$lib/queries/QueryClient';
import { libraryStore } from '$lib/stores/library';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import {
	getDownloadActivitySummaryQueryOptions,
	getDownloadsQueryOptions
} from './DownloadQueries.svelte';
import { createRequestAlbumMutation, createRequestBatchMutation } from './DownloadMutations.svelte';

describe('download queue queries', () => {
	beforeEach(() => {
		queryClient.clear();
		signInAs('user', { id: 'user-1' });
	});

	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('polls the compact summary every 5 min and gives the detailed list no competing interval', async () => {
		const api = fakeApi({
			'GET /api/v3/downloads/activity-summary': {
				revision: 1,
				active_count: 0,
				held_count: 0,
				failed_count: 0,
				landed_release_group_mbids: []
			}
		});
		const summary = getDownloadActivitySummaryQueryOptions();
		const list = getDownloadsQueryOptions();
		const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });

		await client.fetchQuery(summary);

		expect(api.calls('GET /api/v3/downloads/activity-summary')).toHaveLength(1);
		expect(summary).toMatchObject({
			refetchInterval: 300_000,
			refetchIntervalInBackground: false,
			refetchOnReconnect: 'always',
			staleTime: 0,
			refetchOnWindowFocus: false
		});
		expect('refetchInterval' in list).toBe(false);
		expect('refetchOnWindowFocus' in list).toBe(false);
		expect('refetchOnReconnect' in list).toBe(false);
		expect('staleTime' in list).toBe(false);
	});

	it('drops album and batch badge writes when the account changes before the response', async () => {
		const addRequested = vi.spyOn(libraryStore, 'addRequested').mockImplementation(() => {});
		const toast = vi.spyOn(toastStore, 'show');

		// Album request mid-flight user switch
		{
			signInAs('user', { id: 'user-1' });
			const gate = Promise.withResolvers<RouteData<'POST /api/v3/requests/albums'>>();
			const api = fakeApi({
				'POST /api/v3/requests/albums': () => gate.promise
			});
			const { result } = await mountQueryHook(() => createRequestAlbumMutation(), {
				client: queryClient
			});

			const pending = result.mutateAsync({
				release_group_mbid: 'release-a',
				made_from: 'search'
			});
			await vi.waitFor(() => expect(api.calls('POST /api/v3/requests/albums')).toHaveLength(1));

			signInAs('user', { id: 'user-b' });
			gate.resolve({
				success: true,
				message: '',
				musicbrainz_id: 'release-a',
				status: 'pending'
			} as RouteData<'POST /api/v3/requests/albums'>);

			expect(await pending).toMatchObject({ success: false });
			expect(api.calls('POST /api/v3/requests/albums')[0]?.body).toMatchObject({
				musicbrainz_id: 'release-a',
				made_from: 'search'
			});
			expect(addRequested).not.toHaveBeenCalled();
			expect(toast).not.toHaveBeenCalled();
		}

		// Batch request mid-flight user switch
		{
			signInAs('user', { id: 'user-1' });
			const gate = Promise.withResolvers<RouteData<'POST /api/v3/requests/batches'>>();
			const api = fakeApi({
				'POST /api/v3/requests/batches': () => gate.promise
			});
			const { result } = await mountQueryHook(() => createRequestBatchMutation(), {
				client: queryClient
			});

			const pending = result.mutateAsync({
				items: [{ musicbrainz_id: 'release-a' }]
			});
			await vi.waitFor(() => expect(api.calls('POST /api/v3/requests/batches')).toHaveLength(1));

			signInAs('user', { id: 'user-b' });
			gate.resolve({
				success: true,
				message: 'ok',
				requested: 1,
				skipped: 0,
				overflow: 0,
				added: 0
			} as RouteData<'POST /api/v3/requests/batches'>);

			expect(await pending).toMatchObject({ success: false, requested: 1 });
			expect(addRequested).not.toHaveBeenCalled();
			expect(toast).not.toHaveBeenCalled();
		}
	});

	it('chunks >500 batch items into sequential 500-item POSTs with follow flags on chunk 1 only', async () => {
		const addRequested = vi.spyOn(libraryStore, 'addRequested').mockImplementation(() => {});
		const toast = vi.spyOn(toastStore, 'show');
		const items = Array.from({ length: 620 }, (_, i) => ({
			musicbrainz_id: `rg-${i + 1}`,
			artist_name: 'Buckethead',
			album_title: `Pike ${i + 1}`
		}));
		let chunk = 0;
		const api = fakeApi({
			'POST /api/v3/requests/batches': () => {
				chunk += 1;
				if (chunk === 1) {
					return {
						success: true,
						message: 'ok',
						requested: 480,
						skipped: 20,
						overflow: 0,
						added: 2
					} as RouteData<'POST /api/v3/requests/batches'>;
				}
				return {
					success: true,
					message: 'ok',
					requested: 115,
					skipped: 5,
					overflow: 0,
					added: 1
				} as RouteData<'POST /api/v3/requests/batches'>;
			}
		});

		const progressCalls: [number, number][] = [];
		const { result: mutation } = await mountQueryHook(() => createRequestBatchMutation(), {
			client: queryClient
		});

		const result = await mutation.mutateAsync({
			items,
			monitorArtist: true,
			autoDownloadArtist: true,
			onProgress: (done, total) => progressCalls.push([done, total])
		});

		const calls = api.calls('POST /api/v3/requests/batches');
		expect(calls).toHaveLength(2);
		expect(calls[0]?.body).toMatchObject({
			monitor_artist: true,
			auto_download_artist: true
		});
		expect((calls[0]?.body as { items: unknown[] }).items).toHaveLength(500);
		expect(calls[1]?.body).toMatchObject({
			monitor_artist: false,
			auto_download_artist: false
		});
		expect((calls[1]?.body as { items: unknown[] }).items).toHaveLength(120);

		expect(result).toEqual({
			success: true,
			requested: 595,
			skipped: 25,
			overflow: 0,
			added: 3,
			submittedIds: items.map((i) => i.musicbrainz_id)
		});
		expect(progressCalls).toEqual([
			[500, 620],
			[620, 620]
		]);
		expect(addRequested).toHaveBeenCalledTimes(620);
		expect(toast).toHaveBeenCalledTimes(1);
		expect(toast).toHaveBeenCalledWith({
			message: '3 added, 595 requested, 25 skipped',
			type: 'info'
		});
	});

	it('stops on chunk 2 failure, reports partial counts, and still runs effects', async () => {
		const addRequested = vi.spyOn(libraryStore, 'addRequested').mockImplementation(() => {});
		const toast = vi.spyOn(toastStore, 'show');
		const invalidate = vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined);
		const items = Array.from({ length: 1050 }, (_, i) => ({
			musicbrainz_id: `rg-${i + 1}`,
			artist_name: 'Buckethead',
			album_title: `Pike ${i + 1}`
		}));
		let chunk = 0;
		const api = fakeApi({
			'POST /api/v3/requests/batches': () => {
				chunk += 1;
				if (chunk === 1) {
					return {
						success: true,
						message: 'ok',
						requested: 490,
						skipped: 10,
						overflow: 0,
						added: 0
					} as RouteData<'POST /api/v3/requests/batches'>;
				}
				return apiError(507, 'DISK_FULL', 'Disk full');
			}
		});

		const { result: mutation } = await mountQueryHook(() => createRequestBatchMutation(), {
			client: queryClient
		});

		const result = await mutation.mutateAsync({ items, monitorArtist: true });

		// Chunk 3 (the remaining 50 items) must never be sent after chunk 2 failed.
		expect(api.calls('POST /api/v3/requests/batches')).toHaveLength(2);
		expect(result).toMatchObject({
			success: false,
			requested: 490,
			skipped: 10,
			overflow: 0,
			error: 'Disk full'
		});
		expect(result.submittedIds).toHaveLength(500);
		expect(addRequested).toHaveBeenCalledTimes(500);
		expect(toast).toHaveBeenCalledTimes(1);
		expect(toast).toHaveBeenCalledWith({
			message: expect.stringMatching(/490 requested, 10 skipped.*Disk full/),
			type: 'error'
		});
		await vi.waitFor(() => expect(invalidate).toHaveBeenCalled());
	});
});
