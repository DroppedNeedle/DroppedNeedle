import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import type { DownloadTask } from '$lib/features/downloads/queries/types';
import { RequestQueryKeyFactory } from '$lib/features/requests/queries/RequestQueryKeyFactory';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import DownloadItem from './DownloadItem.svelte';

type SearchJob = RouteData<'GET /api/v3/downloads/search/{job_id}'>;

function makeTask(over: Partial<DownloadTask> = {}): DownloadTask {
	return {
		id: 'task-1',
		user_id: 'curator-1',
		download_type: 'album',
		origin: 'user',
		source: 'soulseek',
		release_group_mbid: 'rg-1',
		release_mbid: 'rel-pinned',
		edition_pinned: false,
		release_track_mbid: null,
		recording_mbid: null,
		artist_name: 'Modest Mouse',
		album_title: 'Strangers to Ourselves',
		track_title: null,
		year: 2015,
		status: 'failed',
		progress_percent: 0,
		total_size_bytes: null,
		downloaded_bytes: 0,
		files_total: 0,
		files_completed: 0,
		files_failed: 0,
		source_username: null,
		search_job_id: null,
		candidate_index: null,
		final_path: null,
		retry_count: 0,
		created_at: 1,
		updated_at: 1,
		completed_at: null,
		next_retry_at: null,
		retry_max: 0,
		retry_ladder_minutes: [],
		acquisition_cleanup_state: 'not_tracked',
		quality_format: null,
		quality_bit_depth: null,
		quality_sample_rate: null,
		advertised_queue_depth: null,
		queue_position_start: null,
		queue_position_end: null,
		remote_queued: false,
		attempt_number: 0,
		attempt_total: 0,
		has_next_source: false,
		held_for_review: false,
		...over
	};
}

function makeSearchJob(over: Partial<SearchJob> = {}): SearchJob {
	return {
		job_id: 'job-pinned',
		status: 'completed',
		artist_name: 'Modest Mouse',
		album_title: 'Strangers to Ourselves',
		year: 2015,
		release_group_mbid: 'rg-1',
		release_mbid: 'rel-pinned',
		edition_pinned: true,
		tracks_total: 15,
		candidate_count: 1,
		candidates: [
			{
				candidate_index: 0,
				source: 'soulseek',
				title: 'Strangers to Ourselves [FLAC]',
				tier: 'recommended',
				note: {
					code: 'minor_length_drift',
					text: 'Holds all 15 tracks; 1 track length differs slightly.'
				},
				refusal: [],
				username: 'peer1',
				files: [],
				file_count: 15,
				size_bytes: 500_000_000,
				tracks_matched: 15,
				length_misses: 0,
				tracks_total: 15,
				format: 'FLAC 24-bit',
				has_free_slot: true,
				queue_length: 0,
				upload_speed: 1_000_000,
				indexer: null,
				posted_at: null,
				grabs: null,
				score: null
			}
		],
		reason: null,
		task_id: null,
		...over
	};
}

beforeEach(() => {
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'curator-1',
			display_name: 'Curator',
			role: 'trusted',
			email: null,
			avatar_url: null,
			username: 'curator',
			username_display: 'Curator'
		})
	);
});

describe('DownloadItem pinned edition retry and manual search', () => {
	it('shows Pinned edition chip, non-primary Retry any edition + Retry pinned, drops pin, and invalidates requests', async () => {
		const api = fakeApi({
			'POST /api/v3/downloads/tasks/{task_id}/retry': { success: true, task_id: 'task-2' }
		});
		const activeKey = RequestQueryKeyFactory.active('curator-1');
		queryClient.setQueryData(activeKey, { items: [] });
		onTestFinished(() => {
			queryClient.clear();
			toastStore.hide();
		});

		await renderWithQuery(
			DownloadItem,
			{ task: makeTask({ edition_pinned: true, origin: 'user' }) },
			{ client: queryClient }
		);

		await expect.element(page.getByText('Pinned edition', { exact: true })).toBeVisible();
		const retryAny = page.getByRole('button', { name: 'Retry any edition' });
		const retryPinned = page.getByRole('button', { name: 'Retry pinned' });
		await expect.element(retryAny).toBeVisible();
		await expect.element(retryPinned).toBeVisible();
		await expect.element(retryAny).toHaveClass(/dn-btn-outline/);
		await expect.element(retryAny).not.toHaveClass(/dn-btn-action/);
		await expect.element(retryPinned).toHaveClass(/dn-btn-ghost/);
		await expect.element(retryPinned).not.toHaveClass(/dn-btn-action/);

		await retryAny.click();
		await expect
			.poll(() => api.calls('POST /api/v3/downloads/tasks/{task_id}/retry').length)
			.toBe(1);
		const call = api.calls('POST /api/v3/downloads/tasks/{task_id}/retry')[0];
		expect(call.query.get('drop_edition_pin')).toBe('true');
		await expect.poll(() => queryClient.getQueryState(activeKey)?.isInvalidated).toBe(true);
	});

	it('retries pinned edition without drop_edition_pin query when Retry pinned is clicked', async () => {
		const api = fakeApi({
			'POST /api/v3/downloads/tasks/{task_id}/retry': { success: true, task_id: 'task-2' }
		});
		onTestFinished(() => {
			toastStore.hide();
		});

		await renderWithQuery(DownloadItem, {
			task: makeTask({ edition_pinned: true, origin: 'user' })
		});

		await page.getByRole('button', { name: 'Retry pinned' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/downloads/tasks/{task_id}/retry').length)
			.toBe(1);
		expect(
			api.calls('POST /api/v3/downloads/tasks/{task_id}/retry')[0].query.get('drop_edition_pin')
		).toBeNull();
	});

	it('keeps plain Retry on pinned upgrade and edition tasks', async () => {
		for (const origin of ['upgrade', 'edition'] as const) {
			const view = await renderWithQuery(DownloadItem, {
				task: makeTask({ id: `task-${origin}`, edition_pinned: true, origin })
			});

			await expect.element(page.getByText('Pinned edition', { exact: true })).toBeVisible();
			await expect.element(page.getByRole('button', { name: 'Retry download' })).toBeVisible();
			await expect
				.element(page.getByRole('button', { name: 'Retry any edition' }))
				.not.toBeInTheDocument();
			await expect
				.element(page.getByRole('button', { name: 'Retry pinned' }))
				.not.toBeInTheDocument();
			view.unmount();
		}
	});

	it('omits release_mbid on Pick a source when task is not edition_pinned', async () => {
		const api = fakeApi({
			'POST /api/v3/downloads/search/album': { status: 'started', job_id: 'job-any' },
			'GET /api/v3/downloads/search/{job_id}': makeSearchJob({
				job_id: 'job-any',
				edition_pinned: false,
				release_mbid: null
			}),
			'GET /api/v3/plugins/sources': { sources: [] }
		});

		await renderWithQuery(DownloadItem, {
			task: makeTask({ edition_pinned: false, release_mbid: 'rel-reference-only' })
		});

		await page.getByRole('button', { name: 'Search sources and pick a copy' }).click();
		await expect.poll(() => api.calls('POST /api/v3/downloads/search/album').length).toBe(1);
		const body = api.calls('POST /api/v3/downloads/search/album')[0].body as Record<
			string,
			unknown
		>;
		expect(body.release_mbid).toBeUndefined();
		await expect.element(page.getByText(/Best match \(any edition\)/)).toBeVisible();
	});

	it('cancels pinned search and starts unpinned search on Search any edition', async () => {
		let searchCalls = 0;
		const api = fakeApi({
			'POST /api/v3/downloads/search/album': () => {
				searchCalls += 1;
				return { status: 'started', job_id: searchCalls === 1 ? 'job-pinned' : 'job-any' };
			},
			'POST /api/v3/downloads/search/{job_id}/cancel': { success: true },
			'GET /api/v3/downloads/search/{job_id}': (req) =>
				req.params.job_id === 'job-pinned'
					? makeSearchJob({ job_id: 'job-pinned', edition_pinned: true })
					: makeSearchJob({ job_id: 'job-any', edition_pinned: false, release_mbid: null }),
			'GET /api/v3/plugins/sources': { sources: [] }
		});

		await renderWithQuery(DownloadItem, {
			task: makeTask({ edition_pinned: true, release_mbid: 'rel-pinned' })
		});

		await page.getByRole('button', { name: 'Search sources and pick a copy' }).click();
		await expect.element(page.getByText('1 candidate · Pinned edition · 15 tracks')).toBeVisible();
		expect(
			(api.calls('POST /api/v3/downloads/search/album')[0].body as Record<string, unknown>)
				.release_mbid
		).toBe('rel-pinned');

		const note = page.getByTestId('candidate-note');
		await expect.element(note).toHaveClass(/text-muted/);

		await page.getByRole('button', { name: 'Search any edition' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/downloads/search/{job_id}/cancel').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/downloads/search/{job_id}/cancel')[0].params.job_id).toBe(
			'job-pinned'
		);
		await expect.poll(() => api.calls('POST /api/v3/downloads/search/album').length).toBe(2);
		expect(
			(api.calls('POST /api/v3/downloads/search/album')[1].body as Record<string, unknown>)
				.release_mbid
		).toBeUndefined();
		await expect.element(page.getByText(/Best match \(any edition\)/)).toBeVisible();
	});
});
