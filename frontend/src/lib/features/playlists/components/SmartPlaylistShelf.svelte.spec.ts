import { onlineManager } from '@tanstack/svelte-query';
import { page } from 'vitest/browser';
import { expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import SmartPlaylistShelf from './SmartPlaylistShelf.svelte';

const listener = (id: string) =>
	toAuthUser({
		id,
		display_name: id,
		role: 'user',
		email: null,
		avatar_url: null,
		username: id,
		username_display: id
	});

it('saves a named rating rule and links to its matching songs', async () => {
	authStore.setUser(listener('owner'));
	const lists: RouteData<'GET /api/v3/smart-playlists'> = [];
	const api = fakeApi({
		'GET /api/v3/smart-playlists': () => lists,
		'POST /api/v3/smart-playlists': () => {
			const saved = { id: 'five-stars', name: 'Keepers', min_rating: 5 };
			lists.push(saved);
			return saved;
		}
	});
	await renderWithQuery(SmartPlaylistShelf, {});
	await page.getByRole('button', { name: 'New smart playlist' }).click();
	await page.getByRole('textbox', { name: 'Playlist name' }).fill('  Keepers  ');
	await page.getByRole('button', { name: 'Save' }).click();
	await expect
		.element(page.getByRole('link', { name: 'Keepers' }))
		.toHaveAttribute('href', '/playlists/smart/five-stars');
	expect(api.calls('POST /api/v3/smart-playlists')[0]?.body).toEqual({
		name: 'Keepers',
		min_rating: 5
	});
});

it('discards an offline save when another listener signs in before reconnection', async () => {
	authStore.setUser(listener('first'));
	const api = fakeApi({
		'GET /api/v3/smart-playlists': () => [],
		'POST /api/v3/smart-playlists': () => ({
			id: 'wrong',
			name: 'Private list',
			min_rating: 5
		})
	});
	const { client } = await renderWithQuery(SmartPlaylistShelf, {});
	await page.getByRole('button', { name: 'New smart playlist' }).click();
	await page.getByRole('textbox', { name: 'Playlist name' }).fill('Private list');
	const lastSave = () => client.getMutationCache().getAll().at(-1)?.state;
	onlineManager.setOnline(false);
	try {
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.poll(() => lastSave()?.isPaused).toBe(true);
		authStore.setUser(listener('second'));
	} finally {
		onlineManager.setOnline(true);
	}
	await expect.poll(() => lastSave()?.status).toBe('error');
	expect(api.calls('POST /api/v3/smart-playlists')).toHaveLength(0);
});
