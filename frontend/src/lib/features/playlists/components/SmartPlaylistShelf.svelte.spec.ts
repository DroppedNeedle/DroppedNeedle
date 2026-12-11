import { onlineManager } from '@tanstack/svelte-query';
import { page, userEvent } from 'vitest/browser';
import { expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import SmartPlaylistShelf from './SmartPlaylistShelf.svelte';
import SmartPlaylistEditor from './SmartPlaylistEditor.svelte';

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

type Track = RouteData<'GET /api/v3/smart-playlists/{playlist_id}/tracks'>['items'][number];
const track = (title: string): Track => ({
	id: title,
	title,
	album_id: 'album',
	album_title: 'Collection',
	artist_name: 'Quartet',
	album_artist_name: 'Quartet',
	art_missing: true,
	cover_available: false,
	favorite: false,
	disc_number: 1,
	track_number: 1,
	file_size_bytes: 1024,
	format: 'flac',
	row_revision: 1
});

it('shows only its heading and button until a rule is saved, then a row for it', async () => {
	authStore.setUser(listener('owner'));
	const lists: RouteData<'GET /api/v3/smart-playlists'> = [];
	const api = fakeApi({
		'GET /api/v3/smart-playlists': () => lists,
		'POST /api/v3/smart-playlists': () => {
			const saved = {
				id: 'five-stars',
				name: 'Keepers',
				revision: 1,
				min_rating: 5,
				track_count: 0,
				cover_urls: []
			};
			lists.push(saved);
			return saved;
		}
	});
	await renderWithQuery(SmartPlaylistShelf, {});
	const shelf = page.getByRole('region', { name: 'Smart playlists' });
	await expect.element(shelf.getByRole('heading', { name: 'Smart playlists' })).toBeVisible();
	expect(shelf.getByRole('link').elements()).toHaveLength(0);
	expect(shelf.getByRole('paragraph').elements()).toHaveLength(0);

	await shelf.getByRole('button', { name: 'New smart playlist' }).first().click();
	await page.getByRole('textbox', { name: 'Playlist name' }).fill('  Keepers  ');
	await page.getByRole('button', { name: 'Save' }).click();
	await expect
		.element(shelf.getByRole('link', { name: 'Keepers' }))
		.toHaveAttribute('href', '/playlists/smart/five-stars');
	await expect.element(shelf.getByText('Rated 5 stars')).toBeVisible();
	expect(api.calls('POST /api/v3/smart-playlists')[0]?.body).toEqual({
		name: 'Keepers',
		min_rating: 5
	});
});

it('edits saved rules and ordering in the same revision-checked save', async () => {
	authStore.setUser(listener('owner'));
	const playlist: RouteData<'GET /api/v3/smart-playlists/{playlist_id}'> = {
		id: 'rule-list',
		name: 'Keepers',
		revision: 4,
		track_count: 0,
		cover_urls: [],
		definition: {
			version: 1,
			rules: { match: 'all', rules: [] },
			sort: 'title',
			order: 'asc',
			limit: 100
		}
	};
	const update = 'PUT /api/v3/smart-playlists/{playlist_id}' as const;
	const api = fakeApi({ [update]: { ...playlist, revision: 5 } });
	await renderWithQuery(SmartPlaylistEditor, { playlist, onclose: vi.fn() });
	await page.getByRole('button', { name: 'Edit rules' }).click();
	const rules = page.getByRole('dialog', { name: 'Edit playlist rules' });
	await rules.getByRole('button', { name: 'Add rule' }).click();
	await rules.getByRole('button', { name: 'Apply', exact: true }).click();
	const editor = page.getByRole('dialog', { name: 'Edit smart playlist' });
	await userEvent.selectOptions(
		editor.getByRole('combobox', { name: 'Sort tracks' }),
		'date_added'
	);
	await userEvent.selectOptions(editor.getByRole('combobox', { name: 'Sort direction' }), 'desc');
	await editor.getByRole('spinbutton', { name: 'Track limit' }).fill('25');
	await editor.getByRole('button', { name: 'Save', exact: true }).click();
	await expect
		.poll(() => api.calls(update)[0]?.body)
		.toEqual({
			name: 'Keepers',
			definition: {
				version: 1,
				rules: { match: 'all', rules: [{ field: 'rating', op: 'atLeast', value: 4 }] },
				sort: 'date_added',
				order: 'desc',
				limit: 25
			}
		});
	expect(api.calls(update)[0]?.query.get('if_revision')).toBe('4');
});

it("plays every song a row's rule matches, page after page", async () => {
	authStore.setUser(listener('owner'));
	fakeApi({
		'GET /api/v3/smart-playlists': [
			{ id: 'keepers', name: 'Keepers', revision: 1, min_rating: 4, track_count: 2, cover_urls: [] }
		],
		'GET /api/v3/smart-playlists/{playlist_id}/tracks': ({ query }) =>
			query.get('cursor')
				? { items: [track('Side B')], next_cursor: null, total: 2 }
				: { items: [track('Side A')], next_cursor: 'next', total: 2 }
	});
	const play = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});
	const append = vi.spyOn(playerStore, 'appendQueueSilent').mockImplementation(() => {});
	try {
		await renderWithQuery(SmartPlaylistShelf, {});
		await expect.element(page.getByText('4+ stars')).toBeVisible();
		await page.getByRole('button', { name: 'Play Keepers' }).click();
		await expect.poll(() => append.mock.calls.length).toBe(1);
		expect(play.mock.calls[0]?.[0].map((item) => item.trackName)).toEqual(['Side A']);
		expect(append.mock.calls[0]?.[0].map((item) => item.trackName)).toEqual(['Side B']);
	} finally {
		vi.restoreAllMocks();
	}
});

it('discards an offline save when another listener signs in before reconnection', async () => {
	authStore.setUser(listener('first'));
	const api = fakeApi({
		'GET /api/v3/smart-playlists': () => [],
		'POST /api/v3/smart-playlists': () => ({
			id: 'wrong',
			name: 'Private list',
			revision: 1,
			min_rating: 5,
			track_count: 0,
			cover_urls: []
		})
	});
	const { client } = await renderWithQuery(SmartPlaylistShelf, {});
	await page.getByRole('button', { name: 'New smart playlist' }).first().click();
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
