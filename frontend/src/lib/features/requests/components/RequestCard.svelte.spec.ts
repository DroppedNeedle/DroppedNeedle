import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { DownloadTask } from '$lib/features/downloads/queries/types';
import type { RequestItem } from '$lib/features/requests/queries/types';
import { withBasePath } from '$lib/utils/basePath';

import RequestCard from './RequestCard.svelte';

const RECORDING = '6d0b7a1e-0000-4000-8000-000000000028';

const held: RequestItem = {
	musicbrainz_id: RECORDING,
	artist_name: 'Portishead',
	album_title: 'Glory Box',
	requested_at: 1_700_000_000,
	completed_at: 1_700_000_100,
	status: 'failed',
	request_kind: 'track',
	origin: 'user',
	track_title: 'Glory Box',
	user_id: 'user-1',
	requester_count: 0,
	album_version_only: true
};

beforeEach(() => {
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Ada',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'Ada'
		})
	);
});

describe('a request card for a single found only on its album', () => {
	it('says why and takes the song from the album in one click', async () => {
		const api = fakeApi({
			'POST /api/v3/requests/tracks/{musicbrainz_id}/from-album': {
				success: true,
				message: 'Re-requested Glory Box'
			}
		});
		await renderWithQuery(RequestCard, { item: held, mode: 'history', onretry: () => {} });

		await expect.element(page.getByText('Only the album version was found')).toBeVisible();
		await page.getByRole('button', { name: 'Get it from the album' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/requests/tracks/{musicbrainz_id}/from-album').length)
			.toBe(1);
		const [call] = api.calls('POST /api/v3/requests/tracks/{musicbrainz_id}/from-album');
		expect(call?.params).toEqual({ musicbrainz_id: RECORDING });
	});
});

describe('an active request card that waits to start', () => {
	const waiting: RequestItem = {
		musicbrainz_id: '6d0b7a1e-0000-4000-8000-000000000029',
		artist_name: 'Massive Attack',
		album_title: 'Mezzanine',
		requested_at: 1_700_000_000,
		status: 'queued',
		request_kind: 'album',
		origin: 'follow',
		user_id: 'user-1',
		requester_count: 0
	};

	it('says why it waits to start, and reads as queued once nothing holds it back', async () => {
		fakeApi({});
		for (const [reason, note] of [
			['request_quota_full', 'Waiting: request quota full'],
			['storage_full', 'Waiting: storage full'],
			['no_download_source', 'Waiting: no download source configured'],
			['settings_unreadable', 'Waiting: download settings unreadable'],
			['waiting_to_start', 'Waiting to start']
		] as const) {
			const view = await renderWithQuery(RequestCard, {
				item: { ...waiting, waiting_reason: reason },
				mode: 'active'
			});

			await expect.element(page.getByLabelText('Status: Waiting')).toBeVisible();
			await expect.element(page.getByText(note)).toBeVisible();
			await expect.element(page.getByText('Followed artist')).toBeVisible();
			view.unmount();
		}

		await renderWithQuery(RequestCard, { item: waiting, mode: 'active' });
		await expect.element(page.getByLabelText('Status: Queued')).toBeVisible();
		await expect.element(page.getByText(/^Waiting/)).not.toBeInTheDocument();
	});
});

describe("an admin reviewing another user's download from Requests", () => {
	const ALBUM = '6d0b7a1e-0000-4000-8000-000000000030';
	const parked: RequestItem = {
		musicbrainz_id: ALBUM,
		artist_name: 'Portishead',
		album_title: 'Dummy',
		requested_at: 1_700_000_000,
		status: 'downloading',
		task_state: 'awaiting_review',
		task_id: 'task-9',
		request_kind: 'album',
		origin: 'user',
		user_id: 'user-2',
		requested_by_name: 'Bea',
		requester_count: 0
	};

	function task(over: Partial<DownloadTask> = {}): DownloadTask {
		return {
			id: 'task-9',
			user_id: 'user-2',
			download_type: 'album',
			origin: 'user',
			source: 'soulseek',
			release_group_mbid: ALBUM,
			release_mbid: null,
			edition_pinned: false,
			release_track_mbid: null,
			recording_mbid: null,
			artist_name: 'Portishead',
			album_title: 'Dummy',
			track_title: null,
			year: 1994,
			status: 'queued',
			progress_percent: 0,
			total_size_bytes: null,
			downloaded_bytes: 0,
			files_total: 0,
			files_completed: 0,
			files_failed: 0,
			source_username: null,
			search_job_id: 'job-9',
			candidate_index: null,
			retry_count: 0,
			created_at: 1,
			updated_at: 1,
			completed_at: null,
			next_retry_at: null,
			retry_max: 0,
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

	const job: RouteData<'GET /api/v3/downloads/search/{job_id}'> = {
		job_id: 'job-9',
		status: 'completed',
		artist_name: 'Portishead',
		album_title: 'Dummy',
		year: 1994,
		release_group_mbid: ALBUM,
		release_mbid: null,
		edition_pinned: false,
		tracks_total: 11,
		candidate_count: 1,
		candidates: [
			{
				candidate_index: 0,
				source: 'soulseek',
				title: 'Dummy (1994)',
				tier: 'recommended',
				note: { code: 'complete', text: 'Holds all 11 tracks of this edition.' },
				refusal: [],
				username: 'collector',
				files: [],
				file_count: 11,
				size_bytes: 320_000_000,
				tracks_matched: 11,
				length_misses: 0,
				tracks_total: 11,
				format: 'FLAC 16-bit',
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
		task_id: 'task-9'
	};

	const cancelSearch = 'POST /api/v3/downloads/search/{job_id}/cancel' as const;

	beforeEach(() => {
		authStore.setUser(
			toAuthUser({
				id: 'admin-1',
				display_name: 'Root',
				role: 'admin',
				email: null,
				avatar_url: null,
				username: 'root',
				username_display: 'Root'
			})
		);
	});

	it('opens the parked search inside the card and hides it without closing the search', async () => {
		const api = fakeApi({
			'GET /api/v3/downloads/tasks': {
				items: [task()],
				page: 1,
				page_size: 100,
				total: 1,
				has_more: false,
				retry_ladder_minutes: []
			},
			'GET /api/v3/downloads/search/{job_id}': job,
			'GET /api/v3/plugins/sources': { sources: [] },
			[cancelSearch]: { success: true }
		});
		await renderWithQuery(RequestCard, { item: parked, mode: 'active' });

		await expect.element(page.getByText('Requested by Bea')).toBeVisible();
		await page.getByRole('button', { name: 'Review', exact: true }).click();

		const panel = page.getByRole('region', { name: 'Manual search results' });
		await expect.element(panel.getByRole('button', { name: /^Pick Dummy \(1994\)/ })).toBeVisible();
		await expect
			.element(panel.getByRole('button', { name: /close|stop search/i }))
			.not.toBeInTheDocument();
		const [lookup] = api.calls('GET /api/v3/downloads/tasks');
		expect(lookup?.query.get('release_group_mbid')).toBe(ALBUM);

		await page.getByRole('button', { name: 'Hide review' }).click();
		await expect.element(panel).not.toBeInTheDocument();
		expect(api.calls(cancelSearch)).toHaveLength(0);
	});

	it('closes the review once the row moves on, so it never reopens by itself', async () => {
		const api = fakeApi({
			'GET /api/v3/downloads/tasks': {
				items: [task()],
				page: 1,
				page_size: 100,
				total: 1,
				has_more: false,
				retry_ladder_minutes: []
			},
			'GET /api/v3/downloads/search/{job_id}': job,
			'GET /api/v3/plugins/sources': { sources: [] }
		});
		const view = await renderWithQuery(RequestCard, { item: parked, mode: 'active' });
		await page.getByRole('button', { name: 'Review', exact: true }).click();
		const panel = page.getByRole('region', { name: 'Manual search results' });
		await expect.element(panel).toBeVisible();

		await view.rerender({ item: { ...parked, task_state: 'downloading' } });
		await expect.element(panel).not.toBeInTheDocument();
		await view.rerender({ item: parked });

		await expect
			.element(page.getByRole('button', { name: 'Review', exact: true }))
			.toHaveAttribute('aria-expanded', 'false');
		await expect.element(panel).not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/downloads/tasks')).toHaveLength(1);

		// Re-open on the original task, then switch directly to a new awaiting_review task id:
		// the review panel must close for the new task as well.
		await page.getByRole('button', { name: 'Review', exact: true }).click();
		await expect.element(panel).toBeVisible();
		await view.rerender({ item: { ...parked, task_id: 'task-2' } });
		await expect
			.element(page.getByRole('button', { name: 'Review', exact: true }))
			.toHaveAttribute('aria-expanded', 'false');
		await expect.element(panel).not.toBeInTheDocument();
	});

	it('points a held download to Downloads instead of an empty review', async () => {
		fakeApi({
			'GET /api/v3/downloads/tasks': {
				items: [task({ status: 'completed', search_job_id: null, held_for_review: true })],
				page: 1,
				page_size: 100,
				total: 1,
				has_more: false,
				retry_ladder_minutes: []
			}
		});
		// the admin's own request, which names no requester
		const own = { ...parked, user_id: 'admin-1', requested_by_name: 'Root' };
		await renderWithQuery(RequestCard, { item: own, mode: 'active' });

		await page.getByRole('button', { name: 'Review', exact: true }).click();

		await expect.element(page.getByText(/Requested by/)).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Open it in Downloads' }))
			.toHaveAttribute('href', withBasePath('/downloads'));
		await expect.element(page.getByText(/no release choices/)).not.toBeInTheDocument();
	});
});

describe('a scheduled release-day request card', () => {
	const UPCOMING = '6d0b7a1e-0000-4000-8000-000000000041';
	const scheduledItem: RequestItem = {
		musicbrainz_id: UPCOMING,
		artist_name: 'FKA twigs',
		album_title: 'Future LP',
		requested_at: 1_700_000_000,
		status: 'queued',
		waiting_reason: 'scheduled_for_release',
		scheduled_for: '2027-10-16',
		request_kind: 'album',
		origin: 'user',
		user_id: 'user-1',
		requester_count: 0
	};

	it('renders calm info pill, neutral border, Cancel request, and Search now anyway for owner', async () => {
		const api = fakeApi({
			'POST /api/v3/requests/active/{musicbrainz_id}/dispatch-now': {
				success: true,
				message: 'Searching now: Future LP'
			}
		});
		await renderWithQuery(RequestCard, {
			item: scheduledItem,
			mode: 'active'
		});

		const statusPill = page.getByLabelText('Status: Scheduled');
		await expect.element(statusPill).toBeVisible();
		expect(statusPill.element().classList.contains('rq-pill--info')).toBe(true);
		expect(statusPill.element().closest('.rq-row--warning')).toBeNull();
		await expect
			.element(page.getByText('Releases Oct 16, 2027 - searches on release day'))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Cancel request' })).toBeVisible();

		await page.getByRole('button', { name: 'Search now anyway' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/requests/active/{musicbrainz_id}/dispatch-now').length)
			.toBe(1);
		expect(
			api.calls('POST /api/v3/requests/active/{musicbrainz_id}/dispatch-now')[0]?.params
		).toEqual({ musicbrainz_id: UPCOMING });
	});

	it('hides Search now anyway for co-requesters and awaiting-approval scheduled requests', async () => {
		fakeApi({});
		const coRequesterView = await renderWithQuery(RequestCard, {
			item: { ...scheduledItem, user_id: 'other-user' },
			mode: 'active'
		});
		await expect.element(page.getByLabelText('Status: Scheduled')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Search now anyway' }))
			.not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Cancel my request' })).toBeVisible();
		coRequesterView.unmount();

		await renderWithQuery(RequestCard, {
			item: {
				...scheduledItem,
				status: 'awaiting_approval',
				waiting_reason: undefined
			},
			mode: 'active'
		});
		await expect.element(page.getByLabelText('Status: Awaiting Approval')).toBeVisible();
		await expect.element(page.getByText('Scheduled for Oct 16, 2027 once approved')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Search now anyway' }))
			.not.toBeInTheDocument();
	});
});
