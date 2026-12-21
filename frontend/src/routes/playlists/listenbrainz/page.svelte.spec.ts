import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { goto } from '$app/navigation';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

import ListenBrainzImportPage from './+page.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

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
});

describe('Import from ListenBrainz', () => {
	it('imports a playlist with one press and opens one imported before', async () => {
		const api = fakeApi({
			'GET /api/v3/acquire/listenbrainz/playlists': {
				playlists: [
					{ id: 'lb-road', title: 'Road Trip', creator: 'someone', imported_as: null },
					{ id: 'lb-band', title: 'Band Night', creator: 'friend', imported_as: 'pl-band' }
				]
			},
			'POST /api/v3/acquire/listenbrainz/playlists/{id}/import': { playlist_id: 'pl-road' }
		});
		await renderWithQuery(ListenBrainzImportPage, {});

		await expect.element(page.getByText('by friend')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Open' }))
			.toHaveAttribute('href', '/playlists/pl-band');
		await page.getByRole('button', { name: 'Import' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/listenbrainz/playlists/{id}/import').length)
			.toBe(1);
		await expect.poll(() => vi.mocked(goto).mock.calls.at(-1)?.[0]).toBe('/playlists/pl-road');
	});
});
