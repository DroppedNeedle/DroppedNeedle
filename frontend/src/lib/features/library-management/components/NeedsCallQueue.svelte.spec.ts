import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type FakeRoutes } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import NeedsCallQueue from './NeedsCallQueue.svelte';

const REFUSAL =
	"The album's files could not be read, so it was not handed back and stays unmanaged.";
const REFUSAL_ACTION = 'Check that the library folder is mounted and readable, then try again.';

function queueRoutes(): FakeRoutes {
	return {
		'GET /api/v3/library/management/takeovers': {
			handing_back: 0,
			total: 6,
			items: [
				{
					album_id: 'album-1',
					album_title: 'In Rainbows',
					artist_name: 'Radiohead',
					cause: 'files_changed',
					hand_back_given_up: false,
					noticed_at: 1700000000000
				},
				{
					album_id: 'album-2',
					album_title: '22, A Million',
					artist_name: 'Bon Iver',
					cause: 'run_undone',
					hand_back_given_up: false,
					noticed_at: 1700000000000
				}
			]
		},
		'GET /api/v3/library/management/automatic/skipped': { items: [] },
		'GET /api/v3/library/retag-pairs': { items: [], next_cursor: null, total: 0 },
		'GET /api/v3/library/unconfirmed': { items: [], next_cursor: null, total: 0 }
	};
}

beforeEach(() => {
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'Admin',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'admin',
			username_display: 'Admin'
		})
	);
});

describe('NeedsCallQueue', () => {
	it('confirms Manage all again on paper, counting every album, before handing them back', async () => {
		const api = fakeApi({
			...queueRoutes(),
			'POST /api/v3/library/management/hand-back': { albums: 6 }
		});
		await renderWithQuery(NeedsCallQueue, {});

		await page.getByRole('button', { name: 'Manage all again' }).click();
		const dialog = page.getByRole('dialog');
		await expect
			.element(dialog.getByRole('heading', { name: 'Manage 6 albums again?' }))
			.toBeVisible();
		await expect.element(dialog.getByText(/will be overwritten/)).toBeVisible();
		await dialog.getByRole('button', { name: 'Keep as they are' }).click();
		expect(api.calls('POST /api/v3/library/management/hand-back')).toHaveLength(0);

		await page.getByRole('button', { name: 'Manage all again' }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Manage 6 albums again' }).click();
		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/library/management/hand-back')).toHaveLength(1)
		);
	});

	it('names the album in the row confirm and shows an unreadable-files refusal inside it', async () => {
		const api = fakeApi({
			...queueRoutes(),
			'POST /api/v3/library/albums/{album_id}/management/hand-back': apiError(
				409,
				'HAND_BACK_UNREADABLE',
				REFUSAL,
				{ action: REFUSAL_ACTION }
			)
		});
		await renderWithQuery(NeedsCallQueue, {});

		await page.getByRole('button', { name: 'Manage again', exact: true }).first().click();
		const dialog = page.getByRole('dialog');
		await expect
			.element(dialog.getByRole('heading', { name: 'Manage this album again?' }))
			.toBeVisible();
		await expect.element(dialog.getByText(/In Rainbows by Radiohead/)).toBeVisible();
		await dialog.getByRole('button', { name: 'Manage again', exact: true }).click();

		await expect
			.element(dialog.getByRole('alert'))
			.toHaveTextContent(`${REFUSAL} ${REFUSAL_ACTION}`);
		await expect.element(dialog.getByRole('button', { name: 'Keep as it is' })).toBeVisible();
		expect(
			api.calls('POST /api/v3/library/albums/{album_id}/management/hand-back')[0].params
		).toEqual({ album_id: 'album-1' });
	});
});
