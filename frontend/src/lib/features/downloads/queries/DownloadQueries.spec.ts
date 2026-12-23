import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('@tanstack/svelte-query', () => ({
	createQuery: vi.fn((factory: () => unknown) => factory()),
	createInfiniteQuery: vi.fn((factory: () => unknown) => factory()),
	queryOptions: vi.fn((opts: unknown) => opts)
}));

const mockGet = vi.fn();
const mockPost = vi.fn();
vi.mock('$lib/api/client', () => ({
	api: {
		v3: {
			GET: (...args: unknown[]) => mockGet(...args),
			POST: (...args: unknown[]) => mockPost(...args)
		}
	}
}));

vi.mock('$lib/queries/effects', async (importOriginal) => ({
	...(await importOriginal<typeof import('$lib/queries/effects')>()),
	createAppMutation: vi.fn((factory: () => unknown) => factory())
}));

const { mockInvalidate } = vi.hoisted(() => ({ mockInvalidate: vi.fn() }));
vi.mock('$lib/queries/QueryClient', () => ({
	invalidateQueriesWithPersister: (...args: unknown[]) => mockInvalidate(...args)
}));
const authStoreUser = vi.hoisted(() => ({ current: { id: 'user-1' } }));
vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: {
		get user() {
			return authStoreUser.current;
		}
	}
}));

const { mockToast, mockAddRequested } = vi.hoisted(() => ({
	mockToast: vi.fn(),
	mockAddRequested: vi.fn()
}));
vi.mock('$lib/stores/toast', () => ({
	toastStore: { show: (...args: unknown[]) => mockToast(...args) }
}));

vi.mock('$lib/stores/library', () => ({
	libraryStore: { addRequested: (...args: unknown[]) => mockAddRequested(...args) }
}));

import {
	getDownloadActivitySummaryQueryOptions,
	getDownloadsQueryOptions
} from './DownloadQueries.svelte';
import { createRequestAlbumMutation, createRequestBatchMutation } from './DownloadMutations.svelte';

describe('download queue queries', () => {
	// Promise.withResolvers needs Node 22+; this repo runs Node 20. The deferred
	// below keeps the same linear hand-off for the session-switch tests.
	function deferred<T>() {
		let resolve!: (value: T) => void;
		const promise = new Promise<T>((settle) => {
			resolve = settle;
		});
		return { promise, resolve };
	}

	beforeEach(() => {
		authStoreUser.current.id = 'user-1';
		mockGet.mockClear();
		mockPost.mockClear();
		mockInvalidate.mockClear();
		mockToast.mockClear();
		mockAddRequested.mockClear();
	});

	it('polls the compact summary every 5 min and gives the detailed list no competing interval', async () => {
		const summary = getDownloadActivitySummaryQueryOptions() as unknown as {
			queryFn: (a: { signal?: AbortSignal }) => unknown;
			refetchInterval: number;
			refetchIntervalInBackground: boolean;
			refetchOnReconnect: string;
			refetchOnWindowFocus: string | undefined;
			staleTime: number;
		};
		const list = getDownloadsQueryOptions() as unknown as {
			refetchInterval?: number;
			refetchOnWindowFocus: string | undefined;
			refetchOnReconnect: string | undefined;
			staleTime: number;
		};

		await summary.queryFn({ signal: undefined });

		expect(mockGet.mock.calls.at(-1)?.[0]).toBe('/api/v3/downloads/activity-summary');
		expect(summary).toMatchObject({
			refetchInterval: 300_000,
			refetchIntervalInBackground: false,
			refetchOnReconnect: 'always',
			staleTime: 0
		});
		// Invalidations and the interval own freshness, so no focus refetch.
		expect(summary.refetchOnWindowFocus).toBe(false);
		// The list keeps the default stale window and no always-flag.
		for (const option of [
			list.refetchInterval,
			list.refetchOnWindowFocus,
			list.refetchOnReconnect,
			list.staleTime
		]) {
			expect(option).toBeUndefined();
		}
	});

	it('pages the download task list with the next page parameter', async () => {
		const list = getDownloadsQueryOptions() as unknown as {
			queryFn: (ctx: { pageParam?: number; signal?: AbortSignal }) => Promise<unknown>;
			initialPageParam?: number;
			getNextPageParam?: (last: {
				items: unknown[];
				page: number;
				page_size: number;
			}) => number | undefined;
		};

		expect(list.initialPageParam).toBe(1);
		expect(list.getNextPageParam).toBeTypeOf('function');
		mockGet.mockResolvedValueOnce({ items: [], page: 2, page_size: 100 });
		await list.queryFn({ pageParam: 2, signal: undefined });
		expect(mockGet.mock.calls.at(-1)?.[0]).toBe('/api/v3/downloads/tasks?page=2&page_size=100');
		const full = { items: Array.from({ length: 100 }, () => ({})), page: 2, page_size: 100 };
		expect(list.getNextPageParam?.(full)).toBe(3);
		expect(list.getNextPageParam?.({ items: [], page: 3, page_size: 100 })).toBeUndefined();
	});

	it('drops album and batch badge writes when the account changes before the response', async () => {
		const cases: [() => unknown, unknown, unknown, Record<string, unknown>][] = [
			[
				createRequestAlbumMutation,
				{ release_group_mbid: 'release-a', made_from: 'search' },
				{ success: true, message: '', musicbrainz_id: 'release-a', status: 'pending' },
				{ success: false }
			],
			[
				createRequestBatchMutation,
				{ items: [{ musicbrainz_id: 'release-a' }] },
				{ success: true, message: 'ok', requested: 1, skipped: 0, overflow: 0 },
				{ success: false, requested: 1 }
			]
		];
		for (const [create, input, answer, expected] of cases) {
			authStoreUser.current.id = 'user-1';
			const { promise, resolve } = deferred<unknown>();
			mockPost.mockReturnValueOnce(promise);
			const m = create() as { mutationFn: (i: unknown) => Promise<unknown> };

			const pending = m.mutationFn(input);
			authStoreUser.current.id = 'user-b';
			resolve(answer);

			expect(await pending).toMatchObject(expected);
			expect(mockAddRequested).not.toHaveBeenCalled();
			expect(mockToast).not.toHaveBeenCalled();
		}
		expect(mockPost).toHaveBeenCalledWith(
			expect.anything(),
			expect.objectContaining({ musicbrainz_id: 'release-a', made_from: 'search' })
		);
	});

	it('chunks >500 batch items into sequential 500-item POSTs with follow flags on chunk 1 only', async () => {
		const items = Array.from({ length: 620 }, (_, i) => ({
			musicbrainz_id: `rg-${i + 1}`,
			artist_name: 'Buckethead',
			album_title: `Pike ${i + 1}`
		}));
		mockPost
			.mockResolvedValueOnce({
				success: true,
				message: 'ok',
				requested: 480,
				skipped: 20,
				overflow: 0,
				added: 2
			})
			.mockResolvedValueOnce({
				success: true,
				message: 'ok',
				requested: 115,
				skipped: 5,
				overflow: 0,
				added: 1
			});

		const progressCalls: [number, number][] = [];
		const mutation = createRequestBatchMutation() as unknown as {
			mutationFn: (input: {
				items: typeof items;
				monitorArtist?: boolean;
				autoDownloadArtist?: boolean;
				onProgress?: (done: number, total: number) => void;
			}) => Promise<{
				success: boolean;
				requested: number;
				skipped: number;
				overflow: number;
				submittedIds?: string[];
				error?: string;
			}>;
		};

		const result = await mutation.mutationFn({
			items,
			monitorArtist: true,
			autoDownloadArtist: true,
			onProgress: (done, total) => progressCalls.push([done, total])
		});

		expect(mockPost).toHaveBeenCalledTimes(2);
		expect(mockPost.mock.calls[0]?.[1]).toMatchObject({
			monitor_artist: true,
			auto_download_artist: true
		});
		expect((mockPost.mock.calls[0]?.[1] as { items: unknown[] }).items).toHaveLength(500);
		expect(mockPost.mock.calls[1]?.[1]).toMatchObject({
			monitor_artist: false,
			auto_download_artist: false
		});
		expect((mockPost.mock.calls[1]?.[1] as { items: unknown[] }).items).toHaveLength(120);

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
		expect(mockAddRequested).toHaveBeenCalledTimes(620);
		expect(mockToast).toHaveBeenCalledTimes(1);
		expect(mockToast).toHaveBeenCalledWith({
			message: '3 added, 595 requested, 25 skipped',
			type: 'info'
		});
	});

	it('stops on chunk 2 failure, reports partial counts, and still runs effects', async () => {
		const items = Array.from({ length: 1050 }, (_, i) => ({
			musicbrainz_id: `rg-${i + 1}`,
			artist_name: 'Buckethead',
			album_title: `Pike ${i + 1}`
		}));
		mockPost
			.mockResolvedValueOnce({
				success: true,
				message: 'ok',
				requested: 490,
				skipped: 10,
				overflow: 0
			})
			.mockRejectedValueOnce(new Error('Disk full'));

		const mutation = createRequestBatchMutation() as unknown as {
			mutationFn: (input: { items: typeof items; monitorArtist?: boolean }) => Promise<{
				success: boolean;
				requested: number;
				skipped: number;
				overflow: number;
				submittedIds?: string[];
				error?: string;
			}>;
			effects: (
				result: {
					success: boolean;
					requested: number;
					skipped: number;
					overflow: number;
					error?: string;
				},
				input: { items: typeof items; monitorArtist?: boolean }
			) => unknown[];
		};

		const input = { items, monitorArtist: true };
		const result = await mutation.mutationFn(input);

		// Chunk 3 (the remaining 50 items) must never be sent after chunk 2 failed.
		expect(mockPost).toHaveBeenCalledTimes(2);
		expect(result).toMatchObject({
			success: false,
			requested: 490,
			skipped: 10,
			overflow: 0,
			error: 'Disk full'
		});
		expect(result.submittedIds).toHaveLength(500);
		expect(mockAddRequested).toHaveBeenCalledTimes(500);
		expect(mockToast).toHaveBeenCalledTimes(1);
		expect(mockToast).toHaveBeenCalledWith({
			message: expect.stringMatching(/490 requested, 10 skipped.*Disk full/),
			type: 'error'
		});
		expect(mutation.effects(result, input).length).toBeGreaterThan(0);
	});
});
