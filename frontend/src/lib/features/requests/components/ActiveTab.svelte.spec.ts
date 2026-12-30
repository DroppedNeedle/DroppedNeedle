import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import type { RequestItem } from '$lib/features/requests/queries/types';

vi.mock('$lib/features/requests/components/RequestCard.svelte', async () => {
	const harness = await import('./RequestCardTestHarness.svelte');
	return { default: harness.default };
});

import ActiveTab from './ActiveTab.svelte';

const row = (overrides: Partial<RequestItem>): RequestItem =>
	({
		album_title: 'Blue Lines',
		artist_mbid: 'artist-mbid',
		artist_name: 'Massive Attack',
		completed_at: null,
		duration_seconds: null,
		musicbrainz_id: 'album-mbid-1',
		request_kind: 'album',
		requested_at: 1700000000,
		requested_by_name: 'Alice',
		requester_count: 0,
		reviewed_by_name: null,
		status: 'downloading',
		task_id: null,
		track_title: null,
		user_id: 'user-1',
		year: 1991,
		...overrides
	}) as RequestItem;

const activeItems = [
	row({}),
	row({
		musicbrainz_id: 'track-mbid-2',
		request_kind: 'track',
		user_id: 'user-2',
		track_title: 'Unfinished Sympathy',
		status: 'pending'
	}),
	row({ musicbrainz_id: 'album-mbid-3', album_title: 'Protection', user_id: null })
];

function serve() {
	return fakeApi({
		'GET /api/v3/requests/active': { items: activeItems, count: activeItems.length },
		'POST /api/v3/requests/batches/cancel': {
			success: true,
			cancelled: 1,
			failed: 0,
			message: 'Cancelled'
		}
	});
}

beforeEach(() => {
	signInAs('admin', { id: 'user-1' });
});

describe('requests Active tab', () => {
	it('filters by primary requester and clears selections for hidden rows', async () => {
		serve();
		await renderWithQuery(ActiveTab, { active: true });
		await page.getByRole('checkbox', { name: 'Select Blue Lines' }).click();
		await page.getByRole('combobox', { name: 'Filter by requester' }).selectOptions('others');
		await expect
			.element(page.getByRole('checkbox', { name: 'Select Blue Lines' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('checkbox', { name: 'Select Unfinished Sympathy' }))
			.toBeVisible();
		// a row with no requester is not the admin's own
		await expect.element(page.getByRole('checkbox', { name: 'Select Protection' })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Cancel selected' }))
			.not.toBeInTheDocument();
	});

	it('batch-cancels the selected rows with one call per kind', async () => {
		const api = serve();
		await renderWithQuery(ActiveTab, { active: true });

		await page.getByRole('checkbox', { name: 'Select Blue Lines' }).click();
		await page.getByRole('checkbox', { name: 'Select Unfinished Sympathy' }).click();
		await expect.element(page.getByText('2 selected')).toBeInTheDocument();
		await page.getByRole('button', { name: 'Cancel selected' }).click();

		const cancelRoute = 'POST /api/v3/requests/batches/cancel' as const;
		await expect.poll(() => api.calls(cancelRoute).length).toBe(2);
		expect(api.calls(cancelRoute).map((c) => c.body)).toEqual(
			expect.arrayContaining([
				{ musicbrainz_ids: ['album-mbid-1'], kind: 'album' },
				{ musicbrainz_ids: ['track-mbid-2'], kind: 'track' }
			])
		);
	});
});
