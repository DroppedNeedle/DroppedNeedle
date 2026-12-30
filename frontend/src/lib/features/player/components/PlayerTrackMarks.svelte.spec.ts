import { notifyManager } from '@tanstack/svelte-query';
import { tick } from 'svelte';
import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

// A Jellyfin track whose library copy is track-1: the heart and stars are the copy's.
vi.mock('$lib/features/player/state/player.svelte', () => ({
	playerStore: {
		nowPlaying: {
			albumId: 'album-1',
			albumName: 'Bloom',
			artistName: 'Beach House',
			coverUrl: null,
			sourceType: 'jellyfin',
			trackSourceId: 'jf-1',
			trackName: 'Myth'
		},
		currentQueueItem: {
			trackSourceId: 'jf-1',
			trackName: 'Myth',
			artistName: 'Beach House',
			trackNumber: 1,
			albumId: 'album-1',
			albumName: 'Bloom',
			coverUrl: null,
			sourceType: 'jellyfin',
			sourceIds: { jellyfin: 'jf-1', local: 'track-1' }
		}
	}
}));

import PlayerGenre from './PlayerGenre.svelte';
import PlayerTrackMarks from './PlayerTrackMarks.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { applyEffects, catalogChanged } from '$lib/queries/effects';
import { queryClient, setQueryDataWithPersister } from '$lib/queries/QueryClient';

type TrackPage = RouteData<'GET /api/v3/library/tracks'>;

const FAVORITES_KEY = LibraryQueryKeyFactory.catalog.tracks('user-1', {
	limit: 500,
	favorites: true
});

/** Wait for queued TanStack Query notifications and Svelte effects to settle. */
async function flushQueryAndSvelte(turns = 3): Promise<void> {
	for (let i = 0; i < turns; i++) {
		await new Promise<void>((resolve) => notifyManager.schedule(resolve));
		await tick();
	}
}

const track: TrackPage['items'][number] = {
	id: 'track-1',
	title: 'Myth',
	album_id: 'album-1',
	album_title: 'Bloom',
	artist_id: 'artist-1',
	artist_name: 'Beach House',
	album_artist_id: 'artist-1',
	album_artist_name: 'Beach House',
	row_revision: 1,
	disc_number: 1,
	track_number: 1,
	year: 2012,
	genre: null,
	duration_seconds: 258,
	format: 'mp3',
	bit_rate: 320,
	sample_rate: 44100,
	bit_depth: null,
	channels: 2,
	file_size_bytes: 1,
	date_added: 1,
	cover_available: true,
	art_missing: false,
	favorite: true,
	place: 'yours'
};

const favorites = (hearted: boolean): TrackPage => ({
	total: hearted ? 1 : 0,
	next: null,
	items: hearted ? [track] : []
});

beforeEach(() => {
	localStorage.clear();
	queryClient.clear();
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

describe('the player heart and stars', () => {
	it('hearts and rates the library copy of the track playing', async () => {
		let hearted = false;
		let rating = 0;
		const api = fakeApi({
			'GET /api/v3/library/tracks': () => favorites(hearted),
			'POST /api/v3/ratings/lookup': () => {
				const tracks: Record<string, number> = rating ? { 'track-1': rating } : {};
				return { albums: {}, artists: {}, tracks };
			},
			'PUT /api/v3/favorites/{kind}/{item_id}': () => {
				hearted = true;
				return { kind: 'track', item_id: 'track-1', favorited: true };
			},
			'PUT /api/v3/ratings/{kind}/{item_id}': () => {
				rating = 4;
				return { kind: 'track', item_id: 'track-1', rating: 4, recording_copy_ids: [] };
			}
		});
		await renderWithQuery(PlayerTrackMarks, {}, { client: queryClient });

		await page.getByRole('button', { name: 'Add to favourites' }).click();
		await expect
			.element(page.getByRole('button', { name: 'Remove from favourites' }))
			.toBeVisible();
		expect(api.calls('PUT /api/v3/favorites/{kind}/{item_id}')[0].params.item_id).toBe('track-1');
		// The favourites list is read again, so the heart stays once the save settles.
		await expect.poll(() => api.calls('GET /api/v3/library/tracks').length).toBe(2);
		await expect
			.poll(() => {
				const state = queryClient.getQueryState(FAVORITES_KEY);
				return state?.status === 'success' && state?.fetchStatus === 'idle' && !state.isInvalidated;
			})
			.toBe(true);
		await expect
			.element(page.getByRole('button', { name: 'Remove from favourites' }))
			.toBeVisible();

		await page.getByRole('button', { name: '4 stars' }).click();
		await expect.element(page.getByRole('group')).toHaveAccessibleName('Myth: 4 of 5 stars');
		const rated = api.calls('PUT /api/v3/ratings/{kind}/{item_id}');
		expect(rated[0].params.item_id).toBe('track-1');
		expect(rated[0].body).toEqual({ rating: 4 });
		// Rating only marks catalog lists stale; it must not re-read favourites.
		await expect.poll(() => queryClient.getQueryState(FAVORITES_KEY)?.isInvalidated).toBe(true);
		await flushQueryAndSvelte();
		expect(api.calls('GET /api/v3/library/tracks')).toHaveLength(2);
	});

	it('stops after a refused favourites refresh instead of looping', async () => {
		const api = fakeApi({
			'GET /api/v3/library/tracks': () =>
				api.calls('GET /api/v3/library/tracks').length === 1
					? favorites(false)
					: apiError(403, 'FORBIDDEN', 'Forbidden'),
			'POST /api/v3/ratings/lookup': () => ({ albums: {}, artists: {}, tracks: {} }),
			'PUT /api/v3/favorites/{kind}/{item_id}': () => ({
				kind: 'track',
				item_id: 'track-1',
				favorited: true
			})
		});
		await renderWithQuery(PlayerTrackMarks, {}, { client: queryClient });

		await expect.poll(() => api.calls('GET /api/v3/library/tracks').length).toBe(1);
		await page.getByRole('button', { name: 'Add to favourites' }).click();
		await expect
			.poll(() => {
				const state = queryClient.getQueryState(FAVORITES_KEY);
				return state?.status === 'error' && state?.fetchStatus === 'idle';
			})
			.toBe(true);
		await flushQueryAndSvelte();
		expect(api.calls('GET /api/v3/library/tracks')).toHaveLength(2);
	});

	it('stops after a refused favourites next-page read instead of looping', async () => {
		const api = fakeApi({
			'GET /api/v3/library/tracks': ({ query }) =>
				query.get('after')
					? apiError(403, 'FORBIDDEN', 'Forbidden')
					: { ...favorites(false), total: 501, next: 'cursor-2' },
			'POST /api/v3/ratings/lookup': () => ({ albums: {}, artists: {}, tracks: {} })
		});
		await renderWithQuery(PlayerTrackMarks, {}, { client: queryClient });

		await expect
			.poll(() => {
				const state = queryClient.getQueryState(FAVORITES_KEY);
				return (
					api.calls('GET /api/v3/library/tracks').length >= 2 &&
					state?.status === 'error' &&
					state?.fetchStatus === 'idle'
				);
			})
			.toBe(true);
		await flushQueryAndSvelte();
		const reads = api.calls('GET /api/v3/library/tracks');
		expect(reads).toHaveLength(2);
		expect(reads[1].query.get('after')).toBe('cursor-2');
	});
});

describe("the player's genre", () => {
	it('links the genre of the library copy of the track playing', async () => {
		const api = fakeApi({ 'GET /api/v3/library/tracks/{id}': { ...track, genre: 'Dream Pop' } });
		await renderWithQuery(PlayerGenre, {}, { client: queryClient });

		await expect
			.element(page.getByRole('link', { name: 'Dream Pop' }))
			.toHaveAttribute('href', '/genre?name=Dream%20Pop');
		expect(api.calls('GET /api/v3/library/tracks/{id}')[0].params.id).toBe('track-1');
	});

	it('uses warm albumTracks cache without fetching and updates live on catalogChanged', async () => {
		let serverGenre = 'Dream Pop';
		const api = fakeApi({
			'GET /api/v3/library/tracks/{id}': () => ({ ...track, genre: serverGenre })
		});
		const albumTracksKey = LibraryQueryKeyFactory.catalog.albumTracks('user-1', 'album-1', {
			limit: 1000
		});
		await setQueryDataWithPersister(albumTracksKey, {
			items: [{ ...track, genre: 'Dream Pop' }],
			total: 1,
			offset: 0,
			limit: 1000,
			verified_track_ids: []
		});

		const onnavigate = vi.fn();
		await renderWithQuery(PlayerGenre, { onnavigate }, { client: queryClient });

		const link = page.getByRole('link', { name: 'Dream Pop' });
		await expect.element(link).toHaveAttribute('href', '/genre?name=Dream%20Pop');
		await flushQueryAndSvelte();
		expect(api.calls('GET /api/v3/library/tracks/{id}')).toHaveLength(0);

		link.element().addEventListener('click', (event) => event.preventDefault());
		await link.click();
		expect(onnavigate).toHaveBeenCalledTimes(1);

		serverGenre = 'Shoegaze';
		await applyEffects(catalogChanged('user-1'));
		await expect
			.element(page.getByRole('link', { name: 'Shoegaze' }))
			.toHaveAttribute('href', '/genre?name=Shoegaze');
		expect(api.calls('GET /api/v3/library/tracks/{id}')).toHaveLength(1);
	});

	it('uses warm infinite tracks and trackBlock caches without fetching, including untagged null', async () => {
		const api = fakeApi({
			'GET /api/v3/library/tracks/{id}': { ...track, genre: 'Ambient' }
		});
		await setQueryDataWithPersister(FAVORITES_KEY, {
			pages: [{ ...favorites(true), items: [{ ...track, genre: null }] }],
			pageParams: [null]
		});
		const view = await renderWithQuery(PlayerGenre, {}, { client: queryClient });
		await flushQueryAndSvelte();
		expect(page.getByRole('link').query()).toBeNull();
		expect(api.calls('GET /api/v3/library/tracks/{id}')).toHaveLength(0);
		view.unmount();

		queryClient.clear();
		const blockKey = LibraryQueryKeyFactory.catalog.trackBlock('user-1', { limit: 50 }, 0);
		await setQueryDataWithPersister(blockKey, {
			items: [{ ...track, genre: 'Ambient' }],
			total: 1,
			next: null
		});
		await renderWithQuery(PlayerGenre, {}, { client: queryClient });
		await expect
			.element(page.getByRole('link', { name: 'Ambient' }))
			.toHaveAttribute('href', '/genre?name=Ambient');
		await flushQueryAndSvelte();
		expect(api.calls('GET /api/v3/library/tracks/{id}')).toHaveLength(0);
	});
});
