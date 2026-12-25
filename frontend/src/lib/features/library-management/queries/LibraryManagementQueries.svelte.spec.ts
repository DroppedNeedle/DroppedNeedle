import { describe, expect, it, vi } from 'vitest';

import { fakeApi, type RouteData } from '$lib/test/api';
import { mountQueryHook } from '$lib/test/render';
import { LibraryManagementQueryKeyFactory } from './LibraryManagementQueryKeyFactory';
import {
	getLibraryManagementActivationPreviewQuery,
	getLibraryManagementOverviewQuery,
	getLibraryManagementPlanItemsQuery,
	getLibraryManagementPreviewAlbumsQuery
} from './LibraryManagementQueries.svelte';

describe('LibraryManagementQueryKeyFactory', () => {
	it('keys history and plan items by every filter, never by a page cursor', () => {
		const keys = LibraryManagementQueryKeyFactory;
		const first = keys.operations('admin-a', { cursor: 'page-1', state: 'succeeded' });
		expect(first).toEqual(keys.operations('admin-a', { cursor: 'page-2', state: 'succeeded' }));
		for (const other of [
			{ state: 'failed' },
			{ state: 'succeeded', rootId: 'root-1' }
		] as Parameters<typeof keys.operations>[1][]) {
			expect(first).not.toEqual(keys.operations('admin-a', other));
		}

		const filters = { artistId: 'artist-1', changeKind: 'artwork' } as const;
		expect(keys.previewItems('admin-a', 'job-1', filters)).not.toEqual(
			keys.previewItems('admin-a', 'job-1', { ...filters, artistId: 'artist-2' })
		);
		expect(keys.tagEditor('admin-a', 'track-1')).toEqual([
			'user:admin-a',
			'library-management',
			'tag-editor',
			'track-1'
		]);
	});
});

describe('Library Management query endpoints', () => {
	it('sends the plan-item filters, the artist included', async () => {
		const api = fakeApi({
			'GET /api/v3/library/management/previews/{job_id}/items': {
				items: [],
				next_cursor: null
			} as unknown as RouteData<'GET /api/v3/library/management/previews/{job_id}/items'>
		});

		const { result } = await mountQueryHook(() =>
			getLibraryManagementPlanItemsQuery(
				() => 'admin-a',
				() => 'job-1',
				() => ({ artistId: 'artist-1', changeKind: 'artwork' })
			)
		);
		await vi.waitFor(() => expect(result.isSuccess).toBe(true));

		const call = api.calls('GET /api/v3/library/management/previews/{job_id}/items')[0];
		expect(call?.params).toEqual({ job_id: 'job-1' });
		expect(call?.query.get('artist_id')).toBe('artist-1');
		expect(call?.query.get('change_kind')).toBe('artwork');
	});

	it('polls an activation preview until it is ready or terminal', async () => {
		fakeApi({
			'GET /api/v3/settings/library-management/activation-previews/{job_id}': {
				id: 'activation-1',
				state: 'ready',
				ready_for_confirmation: true,
				stale: false,
				expired: false
			} as unknown as RouteData<'GET /api/v3/settings/library-management/activation-previews/{job_id}'>
		});

		const { client, result } = await mountQueryHook(() =>
			getLibraryManagementActivationPreviewQuery(
				() => 'admin-a',
				() => 'activation-1'
			)
		);
		await vi.waitFor(() => expect(result.isSuccess).toBe(true));

		const queryKey = LibraryManagementQueryKeyFactory.activationPreview('admin-a', 'activation-1');
		const observer = client.getQueryCache().find({ queryKey })?.observers[0] as unknown as {
			options: {
				refetchInterval: (query: {
					state: {
						data?: {
							state: string;
							ready_for_confirmation: boolean;
							stale: boolean;
							expired: boolean;
						};
					};
				}) => number | false;
			};
		};
		const refetchInterval = observer.options.refetchInterval;
		const preview = {
			state: 'planning',
			ready_for_confirmation: false,
			stale: false,
			expired: false
		};

		expect(refetchInterval({ state: {} })).toBe(2000);
		expect(refetchInterval({ state: { data: preview } })).toBe(2000);
		expect(
			refetchInterval({
				state: { data: { ...preview, state: 'ready', ready_for_confirmation: true } }
			})
		).toBe(false);
		expect(refetchInterval({ state: { data: { ...preview, state: 'failed' } } })).toBe(false);
		expect(refetchInterval({ state: { data: { ...preview, state: 'stopped' } } })).toBe(false);
	});

	it('polls overview while active_job is non-terminal and stops once terminal', async () => {
		fakeApi({
			'GET /api/v3/library/management/overview': {
				active_job: null
			} as unknown as RouteData<'GET /api/v3/library/management/overview'>
		});

		const { client, result } = await mountQueryHook(() =>
			getLibraryManagementOverviewQuery(() => 'admin-a')
		);
		await vi.waitFor(() => expect(result.isSuccess).toBe(true));

		const queryKey = LibraryManagementQueryKeyFactory.overview('admin-a');
		const observer = client.getQueryCache().find({ queryKey })?.observers[0] as unknown as {
			options: {
				refetchInterval: (query: {
					state: { data?: { active_job?: { state: string } | null } };
				}) => number | false;
			};
		};
		const refetchInterval = observer.options.refetchInterval;

		expect(refetchInterval({ state: {} })).toBe(false);
		expect(refetchInterval({ state: { data: { active_job: null } } })).toBe(false);
		expect(refetchInterval({ state: { data: { active_job: { state: 'running' } } } })).toBe(2000);
		expect(refetchInterval({ state: { data: { active_job: { state: 'succeeded' } } } })).toBe(
			false
		);
	});

	it('sends album-grouped preview filters and search params', async () => {
		const api = fakeApi({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [],
				next_cursor: null,
				total: 0
			} as unknown as RouteData<'GET /api/v3/library/management/previews/{job_id}/albums'>
		});

		const { result } = await mountQueryHook(() =>
			getLibraryManagementPreviewAlbumsQuery(
				() => 'admin-a',
				() => 'job-2',
				() => ({ bucket: 'ready', risk: 'worth_a_look', rootId: 'root-1', search: 'Radiohead' })
			)
		);
		await vi.waitFor(() => expect(result.isSuccess).toBe(true));

		const call = api.calls('GET /api/v3/library/management/previews/{job_id}/albums')[0];
		expect(call?.params).toEqual({ job_id: 'job-2' });
		expect(call?.query.get('bucket')).toBe('ready');
		expect(call?.query.get('risk')).toBe('worth_a_look');
		expect(call?.query.get('root_id')).toBe('root-1');
		expect(call?.query.get('search')).toBe('Radiohead');
	});
});
