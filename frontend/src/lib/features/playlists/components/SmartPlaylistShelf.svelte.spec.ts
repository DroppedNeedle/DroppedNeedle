import { onlineManager } from '@tanstack/svelte-query';
import { page } from 'vitest/browser';
import { expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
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
	place: 'yours',
	disc_number: 1,
	track_number: 1,
	file_size_bytes: 1024,
	format: 'flac',
	row_revision: 1
});

it('shows only its heading and button until a playlist is saved, then renders count, covers, and rules', async () => {
	authStore.setUser(listener('owner'));
	const lists: RouteData<'GET /api/v3/smart-playlists'> = [];
	const api = fakeApi({
		'GET /api/v3/smart-playlists': () => lists,
		'GET /api/v3/library/tracks': { items: [], total: 120, next: null },
		'POST /api/v3/smart-playlists': ({ body }) => {
			const payload = body as {
				name: string;
				rule_group: RouteData<'GET /api/v3/smart-playlists'>[number]['rule_group'];
				sort: RouteData<'GET /api/v3/smart-playlists'>[number]['sort'];
				order: RouteData<'GET /api/v3/smart-playlists'>[number]['order'];
				limit: number | null;
			};
			const saved: RouteData<'GET /api/v3/smart-playlists'>[number] = {
				id: 'five-stars',
				name: payload.name,
				revision: 1,
				rule_group: payload.rule_group,
				sort: payload.sort,
				order: payload.order,
				limit: payload.limit,
				track_count: 25,
				cover_urls: ['/api/v3/covers/album/alb-1?size=250&v=1'],
				artist_names: {}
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
	const dialog = page.getByRole('dialog', { name: 'New smart playlist' });
	await expect.element(dialog).toBeVisible();
	await expect.element(dialog.getByText('120 tracks match')).toBeVisible();

	await dialog.getByRole('textbox', { name: 'Playlist name' }).fill('  Keepers  ');
	await dialog.getByRole('combobox', { name: 'Sort by' }).selectOptions('date_added');
	await dialog.getByRole('radio', { name: 'Descending' }).click();
	await dialog.getByRole('checkbox', { name: 'Limit number of tracks' }).click();
	await dialog.getByRole('spinbutton', { name: 'Maximum tracks' }).fill('25');
	await expect.element(dialog.getByText('25 of 120 matching tracks')).toBeVisible();

	await dialog.getByRole('button', { name: 'Create playlist' }).click();
	await expect
		.element(shelf.getByRole('link', { name: 'Keepers' }))
		.toHaveAttribute('href', '/playlists/smart/five-stars');
	await expect.element(shelf.getByText('25 tracks · 5+ stars')).toBeVisible();
	expect(api.calls('POST /api/v3/smart-playlists')[0]?.body).toEqual({
		name: 'Keepers',
		rule_group: {
			match: 'all',
			rules: [{ field: 'rating', op: 'at_least', value: 5 }]
		},
		sort: 'date_added',
		order: 'desc',
		limit: 25,
		idempotency_key: expect.stringMatching(
			/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i
		)
	});
});

it("plays every song a row's rule matches, page after page", async () => {
	authStore.setUser(listener('owner'));
	fakeApi({
		'GET /api/v3/smart-playlists': [
			{
				id: 'keepers',
				name: 'Keepers',
				revision: 1,
				rule_group: { match: 'all', rules: [{ field: 'rating', op: 'at_least', value: 4 }] },
				sort: 'title',
				order: 'asc',
				limit: null,
				track_count: 2,
				cover_urls: [],
				artist_names: {}
			}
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
		await expect.element(page.getByText('2 tracks · 4+ stars')).toBeVisible();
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
		'GET /api/v3/library/tracks': { items: [], total: 0, next: null },
		'POST /api/v3/smart-playlists': () => ({
			id: 'wrong',
			name: 'Private list',
			revision: 1,
			rule_group: { match: 'all', rules: [{ field: 'rating', op: 'at_least', value: 5 }] },
			sort: 'title',
			order: 'asc',
			limit: null,
			track_count: 0,
			cover_urls: [],
			artist_names: {}
		})
	});
	const { client } = await renderWithQuery(SmartPlaylistShelf, {});
	await page.getByRole('button', { name: 'New smart playlist' }).first().click();
	await page.getByRole('textbox', { name: 'Playlist name' }).fill('Private list');
	const lastSave = () => client.getMutationCache().getAll().at(-1)?.state;
	onlineManager.setOnline(false);
	try {
		await page.getByRole('button', { name: 'Create playlist' }).click();
		await expect.poll(() => lastSave()?.isPaused).toBe(true);
		authStore.setUser(listener('second'));
	} finally {
		onlineManager.setOnline(true);
	}
	await expect.poll(() => lastSave()?.status).toBe('error');
	expect(api.calls('POST /api/v3/smart-playlists')).toHaveLength(0);
});

it('adds a nested group with an extended track field and saves it', async () => {
	authStore.setUser(listener('owner'));
	const lists: RouteData<'GET /api/v3/smart-playlists'> = [];
	const api = fakeApi({
		'GET /api/v3/smart-playlists': () => lists,
		'GET /api/v3/library/tracks': { items: [], total: 3, next: null },
		'POST /api/v3/smart-playlists': ({ body }) => {
			const payload = body as {
				name: string;
				rule_group: RouteData<'GET /api/v3/smart-playlists'>[number]['rule_group'];
				sort: RouteData<'GET /api/v3/smart-playlists'>[number]['sort'];
				order: RouteData<'GET /api/v3/smart-playlists'>[number]['order'];
				limit: number | null;
			};
			const saved: RouteData<'GET /api/v3/smart-playlists'>[number] = {
				id: 'grouped',
				name: payload.name,
				revision: 1,
				rule_group: payload.rule_group,
				sort: payload.sort,
				order: payload.order,
				limit: payload.limit,
				track_count: 3,
				cover_urls: [],
				artist_names: {}
			};
			lists.push(saved);
			return saved;
		}
	});
	await renderWithQuery(SmartPlaylistShelf, {});
	await page.getByRole('button', { name: 'New smart playlist' }).first().click();
	const dialog = page.getByRole('dialog', { name: 'New smart playlist' });
	await dialog.getByRole('textbox', { name: 'Playlist name' }).fill('Grouped');
	await dialog.getByRole('button', { name: 'Add group' }).click();
	await dialog.getByRole('combobox', { name: 'Group 1 rule 1 field' }).selectOptions('lossless');
	await dialog.getByRole('button', { name: 'Add rule to group 1' }).click();
	await expect.element(dialog.getByText('3 / 16 rules')).toBeVisible();
	await expect.element(dialog.getByText('3 tracks match')).toBeVisible();

	await dialog.getByRole('button', { name: 'Create playlist' }).click();
	await expect
		.element(page.getByRole('link', { name: 'Grouped' }))
		.toHaveAttribute('href', '/playlists/smart/grouped');
	expect(api.calls('POST /api/v3/smart-playlists')[0]?.body).toEqual({
		name: 'Grouped',
		rule_group: {
			match: 'all',
			rules: [{ field: 'rating', op: 'at_least', value: 5 }],
			groups: [
				{
					match: 'any',
					rules: [
						{ field: 'lossless', value: true },
						{ field: 'rating', op: 'at_least', value: 4 }
					]
				}
			]
		},
		sort: 'title',
		order: 'asc',
		limit: null,
		idempotency_key: expect.stringMatching(
			/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i
		)
	});
	await expect
		.element(page.getByText('3 tracks · 5+ stars · (Lossless or 4+ stars)'))
		.toBeVisible();
});

it('locks removing a group when it would leave no rules', async () => {
	authStore.setUser(listener('owner'));
	fakeApi({
		'GET /api/v3/smart-playlists': [],
		'GET /api/v3/library/tracks': { items: [], total: 1, next: null }
	});
	await renderWithQuery(SmartPlaylistShelf, {});
	await page.getByRole('button', { name: 'New smart playlist' }).first().click();
	const dialog = page.getByRole('dialog', { name: 'New smart playlist' });
	await dialog.getByRole('button', { name: 'Add group' }).click();
	await dialog.getByRole('button', { name: 'Remove Rule 1', exact: true }).first().click();
	await expect
		.element(dialog.getByRole('button', { name: 'Remove group 1', exact: true }))
		.toBeDisabled();
});
