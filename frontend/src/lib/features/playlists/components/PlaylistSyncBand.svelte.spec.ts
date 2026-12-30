import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type FakeRequest, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { toastStore } from '$lib/stores/toast';
import PlaylistSyncBand from './PlaylistSyncBand.svelte';

type Sync = RouteData<'GET /api/v3/playlists/{playlist_id}/sync'>;

const OFF: Sync = {
	source: 'spotify',
	enabled: false,
	whole_albums: false,
	grant: 'waiting',
	progress: 'off',
	songs_left: 0,
	hold: null,
	failure: null,
	source_off: false,
	checked_at: null
};

const ON: Sync = { ...OFF, enabled: true, progress: 'starting' };

let toast: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
	localStorage.clear();
	toastStore.hide();
	toast = vi.spyOn(toastStore, 'show');
	authStore.setUser(
		toAuthUser({
			id: 'owner-1',
			display_name: 'Owner',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'owner',
			username_display: 'Owner'
		})
	);
});

afterEach(() => {
	toast.mockRestore();
	toastStore.hide();
});

describe('the sync band', () => {
	it('turns sync on, then asks for whole albums, and says a plain user waits for an admin', async () => {
		let current = OFF;
		const api = fakeApi({
			'GET /api/v3/playlists/{playlist_id}/sync': () => current,
			'PUT /api/v3/playlists/{playlist_id}/sync': (request: FakeRequest) => {
				const body = request.body as { enabled: boolean; whole_albums: boolean };
				current = { ...ON, progress: 'catching_up', whole_albums: body.whole_albums };
				return current;
			}
		});
		await renderWithQuery(PlaylistSyncBand, { playlistId: 'pl-1', isOwner: true });

		await expect
			.element(page.getByText('Add new songs from Spotify here and request the missing ones.'))
			.toBeVisible();
		await expect.element(page.getByRole('radiogroup', { name: 'Request' })).not.toBeInTheDocument();
		await page.getByRole('checkbox', { name: 'Keep in sync' }).click();

		await expect
			.poll(() => api.calls('PUT /api/v3/playlists/{playlist_id}/sync')[0]?.body)
			.toEqual({
				enabled: true,
				whole_albums: false
			});
		await expect
			.element(
				page.getByText('Waiting for an admin to approve requests. New songs are still added.')
			)
			.toBeVisible();
		await expect.element(page.getByRole('radio', { name: 'Songs' })).toBeChecked();
		await page.getByRole('radio', { name: 'Whole albums' }).click();
		await expect
			.poll(() => api.calls('PUT /api/v3/playlists/{playlist_id}/sync')[1]?.body)
			.toEqual({
				enabled: true,
				whole_albums: true
			});
		await expect.element(page.getByRole('radio', { name: 'Whole albums' })).toBeChecked();
	});

	it.each([
		{
			source: 'spotify',
			failure: 'not_linked',
			text: "Spotify isn't connected. Connect it in Profile > Linked accounts.",
			profileHref: '/profile#my-spotify'
		},
		{
			source: 'spotify',
			failure: 'needs_reconnect',
			text: 'Reconnect Spotify in Profile > Linked accounts to sync Liked Songs.',
			profileHref: '/profile#my-spotify'
		},
		{
			source: 'spotify',
			failure: 'playlist_gone',
			text: 'This playlist is no longer on your Spotify account.',
			profileHref: null
		},
		{
			source: 'spotify',
			failure: 'unavailable',
			text: "Spotify couldn't be reached. Trying again later.",
			profileHref: null
		},
		{
			source: 'spotify',
			failure: 'rate_limited',
			text: 'Spotify asked to slow down. Trying again later.',
			profileHref: null
		},
		{
			source: 'spotify',
			failure: 'save_failed',
			text: "New songs couldn't be saved. Trying again later.",
			profileHref: null
		},
		{
			source: 'listenbrainz',
			failure: 'not_linked',
			text: "ListenBrainz isn't connected. Connect it in Profile > Scrobbling.",
			profileHref: '/profile#my-listenbrainz'
		},
		{
			source: 'listenbrainz',
			failure: 'needs_reconnect',
			text: 'Reconnect ListenBrainz in Profile > Scrobbling.',
			profileHref: '/profile#my-listenbrainz'
		},
		{
			source: 'listenbrainz',
			failure: 'playlist_gone',
			text: 'This playlist is no longer on your ListenBrainz account.',
			profileHref: null
		},
		{
			source: 'listenbrainz',
			failure: 'unavailable',
			text: "ListenBrainz couldn't be reached. Trying again later.",
			profileHref: null
		},
		{
			source: 'listenbrainz',
			failure: 'rate_limited',
			text: 'ListenBrainz asked to slow down. Trying again later.',
			profileHref: null
		},
		{
			source: 'listenbrainz',
			failure: 'save_failed',
			text: "New songs couldn't be saved. Trying again later.",
			profileHref: null
		}
	] as const)(
		'says $source $failure in its own words',
		async ({ source, failure, text, profileHref }) => {
			fakeApi({ 'GET /api/v3/playlists/{playlist_id}/sync': { ...ON, source, failure } });
			await renderWithQuery(PlaylistSyncBand, { playlistId: 'pl-1', isOwner: true });

			await expect.element(page.getByText(text)).toBeVisible();
			if (profileHref) {
				await expect
					.element(page.getByRole('link', { name: 'Open Profile' }))
					.toHaveAttribute('href', profileHref);
			} else {
				await expect
					.element(page.getByRole('link', { name: 'Open Profile' }))
					.not.toBeInTheDocument();
			}
		}
	);

	it('disables the toggle and names the turned-off source', async () => {
		fakeApi({
			'GET /api/v3/playlists/{playlist_id}/sync': {
				...OFF,
				source: 'listenbrainz',
				source_off: true
			}
		});
		await renderWithQuery(PlaylistSyncBand, { playlistId: 'pl-1', isOwner: true });

		await expect
			.element(page.getByText('ListenBrainz is turned off on this server.'))
			.toBeVisible();
		await expect.element(page.getByRole('checkbox', { name: 'Keep in sync' })).toBeDisabled();
	});

	it('shows an editor the line and no switches, and nothing while sync is off', async () => {
		fakeApi({
			'GET /api/v3/playlists/{playlist_id}/sync': {
				...ON,
				grant: 'not_needed',
				progress: 'catching_up',
				songs_left: 120
			}
		});
		await renderWithQuery(PlaylistSyncBand, { playlistId: 'pl-1', isOwner: false });

		await expect
			.element(page.getByText('Synced with Spotify. Requesting missing songs: 120 left.'))
			.toBeVisible();
		await expect
			.element(page.getByRole('checkbox', { name: 'Keep in sync' }))
			.not.toBeInTheDocument();
		await expect.element(page.getByRole('radiogroup', { name: 'Request' })).not.toBeInTheDocument();
	});

	it("points an editor at the owner's link, not their own Profile", async () => {
		fakeApi({
			'GET /api/v3/playlists/{playlist_id}/sync': { ...ON, failure: 'not_linked' }
		});
		await renderWithQuery(PlaylistSyncBand, { playlistId: 'pl-1', isOwner: false });

		await expect
			.element(page.getByText("Synced with Spotify. The owner's Spotify isn't connected."))
			.toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Open Profile' })).not.toBeInTheDocument();
	});

	it.each([
		{
			source: 'spotify',
			code: 'SPOTIFY_NOT_LINKED',
			upstream: 'The owner has no Spotify link stored.',
			message: "Spotify isn't connected. Connect it in Profile > Linked accounts."
		},
		{
			source: 'listenbrainz',
			code: 'LISTENBRAINZ_NOT_LINKED',
			upstream: 'The owner has no ListenBrainz link stored.',
			message: "ListenBrainz isn't connected. Connect it in Profile > Scrobbling."
		},
		{
			source: 'listenbrainz',
			code: 'LISTENBRAINZ_OFF',
			upstream: 'ListenBrainz reads are disabled.',
			message: 'ListenBrainz is turned off on this server.'
		}
	] as const)(
		'tells the owner why $code was refused, in its own words',
		async ({ source, code, upstream, message }) => {
			fakeApi({
				'GET /api/v3/playlists/{playlist_id}/sync': { ...OFF, source },
				'PUT /api/v3/playlists/{playlist_id}/sync': apiError(409, code, upstream)
			});
			await renderWithQuery(PlaylistSyncBand, { playlistId: 'pl-1', isOwner: true });

			await page.getByRole('checkbox', { name: 'Keep in sync' }).click();

			await expect
				.poll(() => toast.mock.calls.at(-1)?.[0])
				.toEqual({
					message,
					type: 'error'
				});
		}
	);
});
