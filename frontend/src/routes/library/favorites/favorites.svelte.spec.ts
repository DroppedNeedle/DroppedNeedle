import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { applyEffectsIn, favoritesChanged } from '$lib/queries/effects';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import FavoritesLandingPage from './+page.svelte';
import FavoriteAlbumsPage from './albums/+page.svelte';
import FavoriteArtistsPage from './artists/+page.svelte';
import FavoriteTracksPage from './tracks/+page.svelte';
import { testGoto, testPage } from '$lib/test/page.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

type Stats = RouteData<'GET /api/v3/library/stats'>;
type AlbumPage = RouteData<'GET /api/v3/library/albums'>;
type ArtistPage = RouteData<'GET /api/v3/library/artists'>;
type TrackPage = RouteData<'GET /api/v3/library/tracks'>;

function makeStats(overrides: Partial<Stats> = {}): Stats {
	return {
		total_albums: 10,
		total_artists: 5,
		total_tracks: 80,
		total_size_bytes: 1024,
		format_breakdown: { FLAC: 80 },
		lossless_tracks: 80,
		your_plays: 0,
		favorite_albums: 2,
		favorite_artists: 1,
		favorite_tracks: 3,
		check_count: 0,
		guess_count: 0,
		local_only_count: 0,
		looks_wrong_count: 0,
		review_count: 0,
		not_found_count: 0,
		...overrides
	};
}

function makeAlbum(id: string, title: string): AlbumPage['items'][number] {
	return {
		id,
		title,
		artist_name: 'Aurora',
		artist_id: 'artist-1',
		release_group_mbid: null,
		release_mbid: null,
		artist_mbid: null,
		identity_state: 'local_only',
		guess_contradicted: false,
		track_count: 10,
		total_duration_seconds: 2400,
		total_size_bytes: 1048576,
		format: 'flac',
		year: 2024,
		is_compilation: false,
		cover_available: false,
		art_missing: true,
		favorite: true,
		place: 'yours',
		date_added: 1,
		contribution_id: null,
		contribution_state: null
	};
}

function makeArtist(id: string, name: string): ArtistPage['items'][number] {
	return {
		id,
		name,
		artist_mbid: null,
		disambiguation: null,
		identity_state: 'local_only',
		album_count: 2,
		track_count: 20,
		led_track_count: 20,
		appearance_album_count: 0,
		appearance_track_count: 0,
		art_missing: true,
		favorite: true
	};
}

function makeTrack(id: string, title: string): TrackPage['items'][number] {
	return {
		id,
		title,
		album_id: 'album-1',
		row_revision: 1,
		album_title: 'First Light',
		artist_id: 'artist-1',
		artist_name: 'Aurora',
		album_artist_id: 'artist-1',
		album_artist_name: 'Aurora',
		disc_number: 1,
		track_number: 1,
		year: 2024,
		genre: null,
		duration_seconds: 210,
		format: 'flac',
		bit_rate: null,
		sample_rate: null,
		bit_depth: null,
		channels: null,
		file_size_bytes: 1024,
		date_added: 1,
		cover_available: false,
		art_missing: true,
		favorite: true,
		place: 'yours'
	};
}

beforeEach(() => {
	localStorage.clear();
	testGoto.mockClear();
	testPage.url = new URL('http://localhost/library/favorites');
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
});

describe('library favourites routes', () => {
	it('redirects /library/favorites to the first non-empty tab with replaceState', async () => {
		fakeApi({
			'GET /api/v3/library/stats': makeStats({
				favorite_albums: 0,
				favorite_artists: 2,
				favorite_tracks: 4
			})
		});

		await renderWithQuery(FavoritesLandingPage, {});

		await expect.poll(() => testGoto.mock.calls.length).toBe(1);
		expect(testGoto).toHaveBeenCalledWith('/library/favorites/artists', { replaceState: true });
	});

	it('redirects /library/favorites to albums when all counts are zero', async () => {
		fakeApi({
			'GET /api/v3/library/stats': makeStats({
				favorite_albums: 0,
				favorite_artists: 0,
				favorite_tracks: 0
			})
		});

		await renderWithQuery(FavoritesLandingPage, {});

		await expect.poll(() => testGoto.mock.calls.length).toBe(1);
		expect(testGoto).toHaveBeenCalledWith('/library/favorites/albums', { replaceState: true });
	});

	it('renders Albums tab with deferred stats counts, Recently Favourited sort, and isolated filters', async () => {
		localStorage.setItem('library.filters.user-1.albums', JSON.stringify({ rating: '5' }));
		localStorage.setItem('library.filters.user-1.album-sort', JSON.stringify({ sort: 'title' }));

		let resolveStats!: (value: Stats) => void;
		const statsPending = new Promise<Stats>((resolve) => {
			resolveStats = resolve;
		});

		const api = fakeApi({
			'GET /api/v3/library/stats': () => statsPending,
			'GET /api/v3/library/albums': {
				items: [makeAlbum('a1', 'Night Drive')],
				total: 1,
				next: null
			},
			'GET /api/v3/library/albums/formats': { items: [{ format: 'flac', album_count: 1 }] },
			'GET /api/v3/library/albums/letters': { letters: [] }
		});

		testPage.url = new URL('http://localhost/library/favorites/albums');
		await renderWithQuery(FavoriteAlbumsPage, {});

		await expect.element(page.getByText('Night Drive')).toBeVisible();
		await expect.element(page.getByRole('heading', { name: 'Favourites' })).toBeVisible();

		const nav = page.getByRole('navigation', { name: 'Favourite types' });
		const albumsTab = nav.getByRole('link', { name: /Albums/ });
		const artistsTab = nav.getByRole('link', { name: /Artists/ });
		const tracksTab = nav.getByRole('link', { name: /Tracks/ });

		await expect.element(albumsTab).toHaveAttribute('aria-current', 'page');
		await expect.element(albumsTab).toHaveAttribute('href', '/library/favorites/albums');
		await expect.element(artistsTab).toHaveAttribute('href', '/library/favorites/artists');
		await expect.element(tracksTab).toHaveAttribute('href', '/library/favorites/tracks');

		// Counts stay absent while stats are still loading.
		await expect.element(albumsTab).toHaveTextContent(/^Albums$/);
		await expect.element(artistsTab).toHaveTextContent(/^Artists$/);
		await expect.element(tracksTab).toHaveTextContent(/^Tracks$/);

		resolveStats(makeStats({ favorite_albums: 4, favorite_artists: 2, favorite_tracks: 9 }));
		await expect.element(albumsTab).toHaveTextContent('4');
		await expect.element(artistsTab).toHaveTextContent('2');
		await expect.element(tracksTab).toHaveTextContent('9');

		await expect
			.element(page.getByRole('combobox', { name: 'Sort albums' }))
			.toHaveValue('hearted');
		const sent = api.calls('GET /api/v3/library/albums').at(-1)?.query;
		expect(sent?.get('favorites')).toBe('true');
		expect(sent?.get('rating')).toBeNull();
		expect(sent?.get('sort')).toBeNull();

		// The tab keeps its own sort, apart from All Albums'.
		await userEvent.selectOptions(
			page.getByRole('combobox', { name: 'Sort albums' }),
			'title_desc'
		);
		await expect
			.poll(() => localStorage.getItem('library.filters.user-1.favorite-album-sort'))
			.toBe(JSON.stringify({ sort: 'title_desc' }));
		expect(localStorage.getItem('library.filters.user-1.album-sort')).toBe(
			JSON.stringify({ sort: 'title' })
		);

		// Favourites tab never exposes the redundant "Favourites only" switch inside Filters.
		await page.getByRole('button', { name: /All formats/ }).click();
		expect(page.getByRole('checkbox', { name: 'Favourites only' }).elements()).toHaveLength(0);
	});

	it('renders Artists tab with favorites=true, its kept sort, and the filter-mismatch empty state', async () => {
		localStorage.setItem(
			'library.filters.user-1.favorite-artist-sort',
			JSON.stringify({ sort: 'name', order: 'desc' })
		);
		const api = fakeApi({
			'GET /api/v3/library/stats': makeStats({
				favorite_albums: 0,
				favorite_artists: 1,
				favorite_tracks: 0
			}),
			'GET /api/v3/library/artists': ({ query }) =>
				query.get('rating')
					? {
							items: [],
							total: 0,
							album_artist_total: 0,
							contributor_total: 0,
							next: null
						}
					: {
							items: [makeArtist('ar1', 'Aurora')],
							total: 1,
							album_artist_total: 1,
							contributor_total: 0,
							next: null
						},
			'GET /api/v3/library/artists/letters': { letters: [] }
		});

		testPage.url = new URL('http://localhost/library/favorites/artists?rating=5');
		await renderWithQuery(FavoriteArtistsPage, {});

		await expect.element(page.getByText('No matching artists')).toBeVisible();
		expect(page.getByText('No favourite artists yet').elements()).toHaveLength(0);
		await expect
			.element(
				page.getByRole('navigation', { name: 'Favourite types' }).getByRole('link', {
					name: /Artists/
				})
			)
			.toHaveAttribute('aria-current', 'page');
		await expect
			.element(page.getByRole('combobox', { name: 'Sort artists' }))
			.toHaveValue('name:desc');

		const sent = api.calls('GET /api/v3/library/artists').at(-1)?.query;
		expect(sent?.get('favorites')).toBe('true');
		expect(sent?.get('rating')).toBe('5');
		expect([sent?.get('sort'), sent?.get('order')]).toEqual(['name', 'desc']);
	});

	it('refreshes Tracks tab counts and rows live when favourites change', async () => {
		let tracks: TrackPage['items'] = [
			makeTrack('t1', 'First Song'),
			makeTrack('t2', 'Second Song')
		];
		let favTrackCount = 2;

		const api = fakeApi({
			'GET /api/v3/library/stats': () => makeStats({ favorite_tracks: favTrackCount }),
			'GET /api/v3/library/tracks': () => ({
				items: tracks,
				total: tracks.length,
				next: null
			})
		});

		testPage.url = new URL('http://localhost/library/favorites/tracks');
		const { client } = await renderWithQuery(FavoriteTracksPage, {});

		await expect.element(page.getByText('First Song')).toBeVisible();
		await expect.element(page.getByText('Second Song')).toBeVisible();
		const tracksTab = page
			.getByRole('navigation', { name: 'Favourite types' })
			.getByRole('link', { name: /Tracks/ });
		await expect.element(tracksTab).toHaveAttribute('aria-current', 'page');
		await expect.element(tracksTab).toHaveTextContent('2');
		await expect
			.element(page.getByRole('combobox', { name: 'Sort tracks' }))
			.toHaveValue('hearted');
		expect(api.calls('GET /api/v3/library/tracks').at(-1)?.query.get('favorites')).toBe('true');
		expect(api.calls('GET /api/v3/library/tracks').at(-1)?.query.has('sort')).toBe(false);

		// Simulate unhearting t2 from the player bar while viewing Favourite Tracks.
		tracks = [makeTrack('t1', 'First Song')];
		favTrackCount = 1;
		await applyEffectsIn(client, [favoritesChanged('user-1')]);

		await expect.element(tracksTab).toHaveTextContent('1');
		await expect.poll(() => page.getByText('Second Song').elements().length).toBe(0);
		await expect.element(page.getByText('First Song')).toBeVisible();
	});
});
