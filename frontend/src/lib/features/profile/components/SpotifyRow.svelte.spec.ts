import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$lib/stores/authStore.svelte', () => ({
	LAST_USER_ID_KEY: 'test:last-user',
	authStore: { user: { id: 'u1', providers: [] }, isAuthenticated: true, isAdmin: false }
}));

import ProfileRowTestHarness from './ProfileRowTestHarness.svelte';
import SpotifyRow from './SpotifyRow.svelte';

const linked = { connections: [{ service: 'spotify', enabled: true, username: 'robin' }] };

describe('the Spotify row on Profile', () => {
	it('asks a link made before Liked Songs to sign in again', async () => {
		fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/acquire/spotify/link': {
				linked: true,
				username: 'robin',
				liked_songs: 'needs_reconnect'
			}
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SpotifyRow });

		// Closed, the row says why it needs the person.
		await expect
			.element(page.getByText('reconnect to import Liked Songs and saved albums'))
			.toBeVisible();
		await expect.element(page.getByText('Reconnect', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Spotify' }).click();
		await expect
			.element(page.getByText('Reconnect to import Liked Songs and saved albums.'))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Reconnect' })).toBeVisible();
	});

	it('asks nothing of a link that can read Liked Songs', async () => {
		fakeApi({
			'GET /api/v3/me/connections': linked,
			'GET /api/v3/acquire/spotify/link': { linked: true, username: 'robin', liked_songs: 'ready' }
		});
		await renderWithQuery(ProfileRowTestHarness, { section: 'accounts', row: SpotifyRow });

		await expect.element(page.getByText('Linked', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Spotify' }).click();
		await expect.element(page.getByRole('button', { name: 'Disconnect' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Reconnect' })).not.toBeInTheDocument();
	});
});
