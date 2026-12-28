import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import { playerStore } from '$lib/features/player/state/player.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { fakeApi, type RouteData } from '$lib/test/api';
import { makeTrack, signInAs } from '$lib/test/fixtures';
import { testPage } from '$lib/test/page.svelte';
import { renderWithQuery } from '$lib/test/render';
import LibraryTracksBrowser from './LibraryTracksBrowser.svelte';

const stats: RouteData<'GET /api/v3/library/stats'> = {
	total_albums: 1,
	total_artists: 1,
	total_tracks: 3,
	total_size_bytes: 1024,
	format_breakdown: { FLAC: 3 },
	lossless_tracks: 3,
	your_plays: 0,
	favorite_albums: 0,
	favorite_artists: 0,
	favorite_tracks: 1,
	check_count: 0,
	guess_count: 0,
	local_only_count: 0,
	looks_wrong_count: 0,
	review_count: 0,
	not_found_count: 0
};

describe('LibraryTracksBrowser interactive ratings and hearts', () => {
	beforeEach(async () => {
		await page.viewport(1280, 800);
		queryClient.clear();
		localStorage.clear();
		playerStore.stop();
		signInAs('user');
	});

	it('batch-warms ratings once per window and lets users rate and heart without triggering row playback', async () => {
		testPage.url = new URL('http://localhost/library/tracks?columns=artist,rating,duration');
		const tracks = [
			makeTrack({ id: 't-1', title: 'First Cut', favorite: false }),
			makeTrack({ id: 't-2', title: 'Second Cut', favorite: true }),
			makeTrack({ id: 't-3', title: 'Third Cut', favorite: false })
		];
		const api = fakeApi({
			'GET /api/v3/library/tracks': { items: tracks, total: 3, next: null },
			'GET /api/v3/library/stats': stats,
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: { 't-1': 4 } },
			'PUT /api/v3/ratings/{kind}/{item_id}': ({ params, body }) => ({
				kind: 'track' as const,
				item_id: params.item_id,
				rating: (body as { rating: number }).rating,
				recording_copy_ids: []
			}),
			'PUT /api/v3/favorites/{kind}/{item_id}': ({ params, body }) => ({
				kind: params.kind,
				item_id: params.item_id,
				favorited: (body as { favorited: boolean }).favorited
			})
		});

		const playSpy = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});
		try {
			await renderWithQuery(LibraryTracksBrowser, { mode: 'all' }, { client: queryClient });

			const firstStars = page.getByRole('group', { name: 'First Cut: 4 of 5 stars' });
			await expect.element(firstStars).toBeVisible();
			// Single batch lookup for all three rows in the window (zero N+1).
			expect(api.calls('POST /api/v3/ratings/lookup')).toHaveLength(1);
			expect(
				(api.calls('POST /api/v3/ratings/lookup')[0]?.body as { track_ids: string[] }).track_ids
			).toEqual(['t-1', 't-2', 't-3']);

			// Clicking a star updates the rating without firing row playback.
			await firstStars.getByRole('button', { name: '5 stars' }).click();
			await expect.poll(() => api.calls('PUT /api/v3/ratings/{kind}/{item_id}').length).toBe(1);
			expect(api.calls('PUT /api/v3/ratings/{kind}/{item_id}')[0]?.params).toEqual({
				kind: 'track',
				item_id: 't-1'
			});
			expect(api.calls('PUT /api/v3/ratings/{kind}/{item_id}')[0]?.body).toEqual({ rating: 5 });

			// Clicking the heart toggles favourite without firing row playback.
			const favButtons = await page.getByRole('button', { name: 'Add to favourites' }).all();
			await favButtons[0].click();
			await expect.poll(() => api.calls('PUT /api/v3/favorites/{kind}/{item_id}').length).toBe(1);
			expect(api.calls('PUT /api/v3/favorites/{kind}/{item_id}')[0]?.params).toEqual({
				kind: 'track',
				item_id: 't-1'
			});
			expect(api.calls('PUT /api/v3/favorites/{kind}/{item_id}')[0]?.body).toEqual({
				favorited: true
			});

			expect(playSpy).not.toHaveBeenCalled();
		} finally {
			playSpy.mockRestore();
		}
	});
});
