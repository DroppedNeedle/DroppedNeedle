import { expect, it, onTestFinished, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { playerStore } from '../state/player.svelte';
import PlayerDrawer from './PlayerDrawer.svelte';

it('reopens saved queues after restore and leaves the drawer open on Escape', async () => {
	authStore.setUser(
		toAuthUser({
			id: 'listener',
			display_name: 'Listener',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'listener',
			username_display: 'Listener'
		})
	);
	const resume = vi.spyOn(playerStore, 'restoreNamedQueue').mockImplementation(() => {});
	onTestFinished(() => {
		resume.mockRestore();
		authStore.clear();
	});
	fakeApi({
		'GET /api/v3/playback/queues': {
			revision: 1,
			queues: [{ id: 'q', name: 'Evening', revision: 1, track_count: 1 }]
		},
		'GET /api/v3/playback/queues/{queue_id}/entries': {
			cursor: 0,
			offset: 0,
			position_ms: 6000,
			revision: 1,
			shuffled: false,
			repeat: 'off',
			total: 1,
			next: null,
			entries: [
				{
					index: 0,
					saved_id: 't',
					track: {
						id: 't',
						title: 'Song',
						artist: 'Artist',
						album: 'Album',
						album_id: 'a',
						format: 'flac',
						disc_number: 1,
						track_number: 1,
						cover_available: false,
						duration_seconds: 4
					}
				}
			]
		}
	});
	const close = vi.fn();
	await renderWithQuery(PlayerDrawer, { open: true, tab: 'queue', onclose: close });
	const button = page.getByRole('button', { name: 'Saved queues' });
	const dialog = page.getByRole('dialog', { name: 'Saved queues' });
	await button.click();
	await dialog.getByRole('button', { name: 'Restore' }).click();
	await expect.element(dialog).not.toBeInTheDocument();
	expect(resume.mock.calls[0]?.[0]?.session.progress).toBe(4);
	await button.click();
	await expect.element(dialog).toBeVisible();
	await userEvent.keyboard('{Escape}');
	await expect.element(dialog).not.toBeInTheDocument();
	expect(close).not.toHaveBeenCalled();
	await expect.element(button).toBeVisible();
});
