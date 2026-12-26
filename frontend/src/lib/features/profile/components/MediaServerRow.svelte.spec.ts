import { tick } from 'svelte';
import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { queryClient } from '$lib/queries/QueryClient';
import { pendingLinks } from '$lib/features/profile/state/pendingLinks.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$lib/stores/authStore.svelte', () => ({
	LAST_USER_ID_KEY: 'test:last-user',
	authStore: { user: { id: 'u1', providers: [] }, isAuthenticated: true, isAdmin: false }
}));

import MediaServerRow from './MediaServerRow.svelte';
import ProfileRowTestHarness from './ProfileRowTestHarness.svelte';

const linked = (service: string) => ({
	connections: [{ service, enabled: true, username: 'robin' }]
});

describe('a media server row on Profile', () => {
	afterEach(() => {
		pendingLinks.setPlex(null);
		vi.restoreAllMocks();
	});

	it('asks a refused login to sign in again until it is signed in again', async () => {
		let refused = true;
		const status = (reconnect: boolean) => ({
			source: 'navidrome' as const,
			configured: true,
			connected: !reconnect,
			link: reconnect ? ('reconnect' as const) : ('linked' as const),
			account_label: 'robin',
			server_url: null
		});
		fakeApi({
			'GET /api/v3/me/connections': linked('navidrome'),
			'GET /api/v3/remotes/{source}/connection': ({ query }) =>
				status(refused && query.get('check') === 'true'),
			'PUT /api/v3/remotes/{source}/connection': () => {
				refused = false;
				return status(false);
			},
			// Read while the plain status still says it can be browsed.
			'GET /api/v3/remotes/navidrome/folders': {
				mode: 'all',
				folder_ids: [],
				available_folders: [],
				stale_folder_ids: [],
				source_available: true
			}
		});
		// The app's client, which the sign-in's refresh reaches.
		await renderWithQuery(
			ProfileRowTestHarness,
			{
				section: 'accounts',
				row: MediaServerRow,
				props: { source: 'navidrome', block: 'my-navidrome' }
			},
			{ client: queryClient }
		);

		const reconnect = page.getByText('Reconnect', { exact: true });
		await expect.element(reconnect).toBeVisible();
		// Another section reads the plain status again on its own.
		await queryClient.refetchQueries({
			predicate: ({ queryKey }) => queryKey.at(-1) === 'connection'
		});
		await tick();
		await expect.element(reconnect).toBeVisible();

		await page.getByRole('button', { name: 'Navidrome' }).click();
		await expect.element(page.getByRole('button', { name: 'Disconnect' })).toBeVisible();
		await page.getByLabelText('Navidrome username').fill('robin');
		await page.getByLabelText('Navidrome password').fill('new-pass');
		await page.getByRole('button', { name: 'Sign in' }).click();
		await expect.element(page.getByText('Linked', { exact: true })).toBeVisible();
		await expect.element(reconnect).not.toBeInTheDocument();
	});

	it('lets a link go once its server is no longer set up', async () => {
		fakeApi({
			'GET /api/v3/me/connections': linked('plex'),
			'GET /api/v3/remotes/{source}/connection': {
				source: 'plex',
				configured: false,
				connected: false,
				link: 'linked',
				account_label: '',
				server_url: null
			}
		});
		await renderWithQuery(ProfileRowTestHarness, {
			section: 'accounts',
			row: MediaServerRow,
			props: { source: 'plex', block: 'my-plex' }
		});

		await expect.element(page.getByText('Not set up on this server')).toBeVisible();
		await page.getByRole('button', { name: 'Plex' }).click();
		await expect.element(page.getByRole('button', { name: 'Disconnect' })).toBeVisible();
	});

	it('refuses a non-http(s) Plex auth_url without opening a popup or stranding the row in Waiting', async () => {
		const open = vi.spyOn(window, 'open').mockReturnValue(null);
		fakeApi({
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/remotes/{source}/connection': {
				source: 'plex',
				configured: true,
				connected: false,
				link: 'none',
				account_label: '',
				server_url: 'https://plex.example'
			},
			'POST /api/v3/auth/plex/start/link': {
				pin_id: 77,
				pin_secret: 'sec-77',
				authorize_url: 'javascript:alert(1)'
			}
		});
		await renderWithQuery(ProfileRowTestHarness, {
			section: 'accounts',
			row: MediaServerRow,
			props: { source: 'plex', block: 'my-plex' }
		});

		await page.getByRole('button', { name: 'Plex' }).click();
		await page.getByRole('button', { name: 'Connect Plex' }).click();

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('Could not start Plex sign-in.');
		expect(open).not.toHaveBeenCalled();
		expect(pendingLinks.plex).toBeNull();
		await expect.element(page.getByText('Waiting', { exact: true })).not.toBeInTheDocument();
	});
});
