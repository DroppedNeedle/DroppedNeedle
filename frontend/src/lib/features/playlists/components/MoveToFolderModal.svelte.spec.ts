import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { PlaylistFoldersV3 } from '../queries/folders.svelte';
import MoveToFolderModal from './MoveToFolderModal.svelte';

const FILED: PlaylistFoldersV3 = {
	folders: [
		{ id: 'trips', name: 'Trips', parent_id: null, sort_order: 1 },
		{ id: 'work', name: 'Work', parent_id: null, sort_order: 2 }
	],
	placements: [{ playlist_id: 'road', folder_id: 'trips', sort_order: 1 }]
};

async function open() {
	const view = await renderWithQuery(MoveToFolderModal, { playlistId: 'road' });
	(view.component as unknown as { show: () => void }).show();
	return page.getByRole('dialog', { name: 'Move to folder' });
}

beforeEach(() => {
	authStore.setUser(
		toAuthUser({
			id: 'u1',
			display_name: 'Me',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'me',
			username_display: 'Me'
		})
	);
});

describe('Move to folder', () => {
	it('can not move while the folders are loading', async () => {
		fakeApi({ 'GET /api/v3/playlist-folders': () => new Promise<never>(() => {}) });
		const dialog = await open();
		await expect.element(dialog.getByRole('button', { name: 'Move' })).toBeDisabled();
	});

	it('can not move when the folders fail to load, and says so', async () => {
		fakeApi({ 'GET /api/v3/playlist-folders': apiError(500, 'INTERNAL') });
		const dialog = await open();
		await expect.element(dialog.getByText("Couldn't load your folders.")).toBeVisible();
		await expect.element(dialog.getByRole('button', { name: 'Move' })).toBeDisabled();
		await expect.element(dialog.getByText('Make a folder')).not.toBeInTheDocument();
	});

	it('sends nothing when the folder stays the same', async () => {
		const api = fakeApi({
			'GET /api/v3/playlist-folders': FILED,
			'PUT /api/v3/playlists/{playlist_id}/folder': FILED
		});
		const dialog = await open();
		const folder = dialog.getByRole('combobox', { name: 'Folder' });
		await expect.element(folder).toHaveValue('trips');

		await dialog.getByRole('button', { name: 'Move' }).click();
		await expect.element(dialog).not.toBeInTheDocument();
		expect(api.calls('PUT /api/v3/playlists/{playlist_id}/folder')).toHaveLength(0);
	});

	it('moves to the folder picked', async () => {
		const api = fakeApi({
			'GET /api/v3/playlist-folders': FILED,
			'PUT /api/v3/playlists/{playlist_id}/folder': FILED
		});
		const dialog = await open();
		const folder = dialog.getByRole('combobox', { name: 'Folder' });
		await expect.element(folder).toHaveValue('trips');
		await folder.selectOptions('Work');
		await dialog.getByRole('button', { name: 'Move' }).click();
		await expect.poll(() => api.calls('PUT /api/v3/playlists/{playlist_id}/folder').length).toBe(1);
		expect(api.calls('PUT /api/v3/playlists/{playlist_id}/folder')[0].body).toEqual({
			folder_id: 'work'
		});
	});
});
