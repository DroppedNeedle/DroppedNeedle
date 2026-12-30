import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

import SpotifyImportPage from './+page.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

beforeEach(() => {
	localStorage.clear();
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

describe('Import from Spotify', () => {
	it('sends a person with no Spotify link to their profile, not to a retry', async () => {
		fakeApi({
			'GET /api/v3/acquire/spotify/playlists': apiError(
				400,
				'IMPORT_NOT_CONFIGURED',
				'Spotify account not linked'
			)
		});
		await renderWithQuery(SpotifyImportPage, {});

		await expect
			.element(page.getByText('Spotify is not connected. Link it in Profile > Linked accounts.'))
			.toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Go to Profile' }))
			.toHaveAttribute('href', '/profile#my-spotify');
		await expect.element(page.getByRole('button', { name: 'Retry' })).not.toBeInTheDocument();
	});

	it('lists Liked Songs, saved albums and followed artists first and shows a synced playlist as Synced, not Re-import', async () => {
		const api = fakeApi({
			'GET /api/v3/acquire/spotify/playlists': {
				liked_songs: {
					access: 'ready',
					track_count: 1284,
					imported_playlist_id: null,
					synced: false
				},
				saved_albums: { access: 'ready', album_count: 37, importing: false },
				followed_artists: { access: 'ready', artist_count: 12, importing: false },
				playlists: [
					{
						id: 'sp-road',
						name: 'Road Trip',
						description: '',
						track_count: 142,
						cover_url: null,
						owner: 'Someone',
						imported_playlist_id: 'pl-road',
						synced: true
					}
				]
			},
			'POST /api/v3/acquire/spotify/liked-songs/import': { playlist_id: 'pl-liked' },
			'POST /api/v3/acquire/spotify/saved-albums/import': undefined,
			'POST /api/v3/acquire/spotify/followed-artists/import': undefined
		});
		await renderWithQuery(SpotifyImportPage, {});

		await expect.element(page.getByText('1284 songs')).toBeVisible();
		await expect.element(page.getByText('Synced')).toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Re-import' })).not.toBeInTheDocument();
		(
			page.getByRole('button', { name: 'Import Liked Songs' }).element() as HTMLButtonElement
		).click();
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/spotify/liked-songs/import').length)
			.toBe(1);
		await expect.element(page.getByText('37 albums')).toBeVisible();
		(
			page.getByRole('button', { name: 'Import saved albums' }).element() as HTMLButtonElement
		).click();
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/spotify/saved-albums/import').length)
			.toBe(1);
		await expect.element(page.getByText('12 artists')).toBeVisible();
		(
			page.getByRole('button', { name: 'Import followed artists' }).element() as HTMLButtonElement
		).click();
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/spotify/followed-artists/import').length)
			.toBe(1);
	});

	it('asks a person linked before Liked Songs and saved albums to reconnect', async () => {
		fakeApi({
			'GET /api/v3/acquire/spotify/playlists': {
				liked_songs: {
					access: 'needs_reconnect',
					track_count: null,
					imported_playlist_id: null,
					synced: false
				},
				saved_albums: { access: 'needs_reconnect', album_count: null, importing: false },
				followed_artists: { access: 'needs_reconnect', artist_count: null, importing: false },
				playlists: []
			}
		});
		await renderWithQuery(SpotifyImportPage, {});

		await expect.element(page.getByText('Reconnect Spotify to import Liked Songs.')).toBeVisible();
		await expect.element(page.getByText('Reconnect Spotify to import saved albums.')).toBeVisible();
		await expect
			.element(page.getByText('Reconnect Spotify to import followed artists.'))
			.toBeVisible();
		expect(page.getByRole('button', { name: 'Reconnect' }).elements()).toHaveLength(3);
	});

	it('shows failed saved-albums and followed-artists import states with Retry', async () => {
		const api = fakeApi({
			'GET /api/v3/acquire/spotify/playlists': {
				liked_songs: {
					access: 'ready',
					track_count: 10,
					imported_playlist_id: null,
					synced: false
				},
				saved_albums: {
					access: 'ready',
					album_count: 12,
					importing: false,
					failure: 'unavailable'
				},
				followed_artists: {
					access: 'ready',
					artist_count: 8,
					importing: false,
					failure: 'rate_limited'
				},
				playlists: []
			},
			'POST /api/v3/acquire/spotify/saved-albums/import': undefined,
			'POST /api/v3/acquire/spotify/followed-artists/import': undefined
		});
		await renderWithQuery(SpotifyImportPage, {});

		await expect.element(page.getByText("Couldn't reach Spotify. Try again.")).toBeVisible();
		await expect
			.element(page.getByText('Spotify asked us to slow down. Try again shortly.'))
			.toBeVisible();
		const retries = page.getByRole('button', { name: 'Retry' }).elements();
		expect(retries).toHaveLength(2);
		(retries[0] as HTMLButtonElement).click();
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/spotify/saved-albums/import').length)
			.toBe(1);
		(retries[1] as HTMLButtonElement).click();
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/spotify/followed-artists/import').length)
			.toBe(1);
	});
});
