import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$lib/stores/authStore.svelte', () => ({
	LAST_USER_ID_KEY: 'test:last-user',
	authStore: { user: { id: 'u1', providers: [] }, isAuthenticated: true, isAdmin: false }
}));

import ProfileRowTestHarness from './ProfileRowTestHarness.svelte';
import SpotifyRow from './SpotifyRow.svelte';

const linked = { connections: [{ service: 'spotify', enabled: true, username: 'robin' }] };

describe('the Spotify row on Profile', () => {
	it('asks a link missing library and follow scopes to sign in again', async () => {
		fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/acquire/spotify/link': {
				linked: true,
				username: 'robin',
				liked_songs: 'needs_reconnect',
				followed_artists: 'needs_reconnect'
			}
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SpotifyRow });

		// Closed, the row says why it needs the person.
		await expect
			.element(page.getByText('reconnect to import Liked Songs, saved albums and followed artists'))
			.toBeVisible();
		await expect.element(page.getByText('Reconnect', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Spotify' }).click();
		await expect
			.element(
				page.getByText('Reconnect to import Liked Songs, saved albums and followed artists.')
			)
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Reconnect' })).toBeVisible();
	});

	it('asks a link missing only followed artists scope to sign in again', async () => {
		fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/acquire/spotify/link': {
				linked: true,
				username: 'robin',
				liked_songs: 'ready',
				followed_artists: 'needs_reconnect'
			}
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SpotifyRow });

		await expect.element(page.getByText('reconnect to import followed artists')).toBeVisible();
		await expect.element(page.getByText('Reconnect', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Spotify' }).click();
		await expect.element(page.getByText('Reconnect to import followed artists.')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Reconnect' })).toBeVisible();
	});

	it('asks nothing of a link that carries both scopes', async () => {
		fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/acquire/spotify/link': {
				linked: true,
				username: 'robin',
				liked_songs: 'ready',
				followed_artists: 'ready'
			}
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SpotifyRow });

		await expect.element(page.getByText('Linked', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Spotify' }).click();
		await expect.element(page.getByRole('button', { name: 'Disconnect' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Reconnect' })).not.toBeInTheDocument();
	});

	it('POSTs to auth/url and displays server INVALID_INPUT errors cleanly', async () => {
		const mismatch =
			'Open DroppedNeedle at the configured Spotify redirect address to connect Spotify.';
		const api = fakeApi({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/acquire/spotify/link': {
				linked: false,
				username: null,
				liked_songs: null,
				followed_artists: null
			},
			'POST /api/v3/acquire/spotify/auth/url': apiError(400, 'INVALID_INPUT', mismatch)
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SpotifyRow });

		await page.getByRole('button', { name: 'Spotify' }).click();
		await page.getByRole('button', { name: 'Connect Spotify' }).click();

		await expect.element(page.getByRole('alert')).toHaveTextContent(mismatch);
		expect(api.calls('POST /api/v3/acquire/spotify/auth/url')).toHaveLength(1);
		await expect.element(page.getByText('Ask an admin to set up Spotify.')).not.toBeInTheDocument();
	});

	it('falls back to the setup hint on non-validation connect failures', async () => {
		const api = fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/acquire/spotify/link': {
				linked: true,
				username: 'robin',
				liked_songs: 'needs_reconnect',
				followed_artists: 'ready'
			},
			'POST /api/v3/acquire/spotify/auth/url': apiError(500, 'INTERNAL_ERROR', 'Internal error')
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SpotifyRow });

		await page.getByRole('button', { name: 'Spotify' }).click();
		await page.getByRole('button', { name: 'Reconnect' }).click();

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('Could not start Spotify sign-in. Ask an admin to set up Spotify.');
		expect(api.calls('POST /api/v3/acquire/spotify/auth/url')).toHaveLength(1);
	});

	it('refuses a non-http(s) auth_url instead of navigating to it', async () => {
		const api = fakeApi({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/acquire/spotify/link': {
				linked: false,
				username: null,
				liked_songs: null,
				followed_artists: null
			},
			'POST /api/v3/acquire/spotify/auth/url': { auth_url: 'javascript:void(0)' }
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SpotifyRow });

		await page.getByRole('button', { name: 'Spotify' }).click();
		await page.getByRole('button', { name: 'Connect Spotify' }).click();

		await expect.element(page.getByRole('alert')).toBeVisible();
		expect(api.calls('POST /api/v3/acquire/spotify/auth/url')).toHaveLength(1);
	});
});
