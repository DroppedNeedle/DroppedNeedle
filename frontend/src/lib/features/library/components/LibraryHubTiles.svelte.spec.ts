import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import LibraryHubTiles from './LibraryHubTiles.svelte';

type Stats = RouteData<'GET /api/v3/library/stats'>;

function makeStats(overrides: Partial<Stats> = {}): Stats {
	return {
		total_albums: 42,
		total_artists: 18,
		total_tracks: 350,
		total_size_bytes: 1024,
		format_breakdown: { FLAC: 350 },
		lossless_tracks: 350,
		your_plays: 0,
		favorite_albums: 0,
		favorite_artists: 0,
		favorite_tracks: 0,
		check_count: 0,
		guess_count: 0,
		local_only_count: 0,
		looks_wrong_count: 0,
		review_count: 0,
		not_found_count: 0,
		...overrides
	};
}

beforeEach(() => {
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Someone',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'someone',
			username_display: 'Someone'
		})
	);
	fakeApi({
		'GET /api/v3/library/artists': {
			items: [],
			total: 0,
			album_artist_total: 0,
			contributor_total: 0,
			next: null
		},
		'GET /api/v3/library/recently-added': { items: [], total: 0 }
	});
});

describe('LibraryHubTiles.svelte', () => {
	it('sums album, artist and track favourites and links to the first non-empty tab', async () => {
		await renderWithQuery(LibraryHubTiles, {
			stats: makeStats({ favorite_albums: 0, favorite_artists: 0, favorite_tracks: 7 })
		});

		const tile = page.getByRole('link', { name: 'View your favourites' });
		await expect.element(tile).toBeVisible();
		await expect.element(tile).toHaveTextContent('7');
		await expect.element(tile).toHaveAttribute('href', '/library/favorites/tracks');
	});

	it('links to artists when albums are empty and artists have favourites', async () => {
		await renderWithQuery(LibraryHubTiles, {
			stats: makeStats({ favorite_albums: 0, favorite_artists: 4, favorite_tracks: 9 })
		});

		const tile = page.getByRole('link', { name: 'View your favourites' });
		await expect.element(tile).toHaveTextContent('13');
		await expect.element(tile).toHaveAttribute('href', '/library/favorites/artists');
	});

	it('sums all three kinds and defaults to albums when albums exist or all counts are zero', async () => {
		const { rerender } = await renderWithQuery(LibraryHubTiles, {
			stats: makeStats({ favorite_albums: 3, favorite_artists: 2, favorite_tracks: 5 })
		});

		const tile = page.getByRole('link', { name: 'View your favourites' });
		await expect.element(tile).toHaveTextContent('10');
		await expect.element(tile).toHaveAttribute('href', '/library/favorites/albums');

		await rerender({
			stats: makeStats({ favorite_albums: 0, favorite_artists: 0, favorite_tracks: 0 })
		});

		await expect.element(tile).toHaveTextContent('0');
		await expect.element(tile).toHaveAttribute('href', '/library/favorites/albums');
	});
});
