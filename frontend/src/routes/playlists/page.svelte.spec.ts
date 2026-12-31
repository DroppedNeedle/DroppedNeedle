import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { PlaylistListItemV3 } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
import type { PlaylistFoldersV3 } from '$lib/features/playlists/queries/folders.svelte';
import { testPage } from '$lib/test/page.svelte';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import PlaylistsPage from './+page.svelte';

type Sync = RouteData<'GET /api/v3/playlists/{playlist_id}/sync'>;

const SYNC_OK: Sync = {
	source: 'spotify',
	enabled: true,
	whole_albums: false,
	grant: 'not_needed',
	progress: 'caught_up',
	songs_left: 0,
	hold: null,
	failure: null,
	source_off: false,
	checked_at: null
};

// Monday 30 November 2026, 00:00 UTC.
const NEXT = 1_795_996_800;

function playlist(id: string, name: string, overrides: Partial<PlaylistListItemV3> = {}) {
	return {
		id,
		name,
		track_count: 5,
		total_duration: 900,
		cover_urls: [],
		custom_cover_url: null,
		source_ref: null,
		created_at: 1_767_225_600,
		updated_at: 1_767_312_000,
		is_public: false,
		is_owner: true,
		is_shared: false,
		can_edit: true,
		can_delete: true,
		owner_name: null,
		is_redacted: false,
		kind: 'own',
		rotation: null,
		...overrides
	} as PlaylistListItemV3;
}

const LISTS: PlaylistListItemV3[] = [
	playlist('road', 'Road trip', { updated_at: 1_767_400_000 }),
	playlist('liked', 'Liked Songs', { kind: 'imported', source_ref: 'spotify:liked' }),
	playlist('indie', 'Indie summer', {
		kind: 'imported',
		source_ref: 'spotify:abc',
		updated_at: 1_767_000_000,
		sync_attention: { kind: 'playlist_gone', stopped: true }
	}),
	playlist('mix', 'Your Weekly Mix', { kind: 'weekly_mix', source_ref: 'weekly_mix:u1' }),
	playlist('added', 'Added recently', {
		kind: 'rotation',
		can_edit: false,
		rotation: {
			idea: 'added_recently',
			decade: null,
			pinned: false,
			always_on: true,
			next_change_at: NEXT
		}
	}),
	playlist('sams', 'Wedding', {
		is_owner: false,
		can_edit: false,
		can_delete: false,
		is_public: true,
		owner_name: 'Sam'
	}),
	{ id: 'locked', track_count: 4, owner_name: 'Cara', can_delete: false, is_redacted: true }
];

const NO_FOLDERS: PlaylistFoldersV3 = { folders: [], placements: [] };

function routes(
	lists: PlaylistListItemV3[],
	spotifyLinked = false,
	folders: PlaylistFoldersV3 = NO_FOLDERS,
	smart: RouteData<'GET /api/v3/smart-playlists'> = []
) {
	return fakeApi({
		'GET /api/v3/playlists': { playlists: lists },
		'GET /api/v3/playlist-folders': folders,
		'GET /api/v3/smart-playlists': smart,
		'GET /api/v3/me/connections': {
			connections: spotifyLinked ? [{ service: 'spotify', enabled: true, username: 'me' }] : []
		},
		'GET /api/v3/me/rotation': {
			enabled: true,
			follow_taste: true,
			next_change_at: NEXT,
			waiting: [],
			thin: []
		},
		'GET /api/v3/playlists/{playlist_id}/sync': (request) =>
			request.params.playlist_id === 'indie' ? { ...SYNC_OK, failure: 'playlist_gone' } : SYNC_OK
	});
}

const region = (name: string) => page.getByRole('region', { name });
const rowNames = () =>
	region('Your playlists')
		.getByRole('heading', { level: 3 })
		.elements()
		.map((el) => el.textContent?.trim());

beforeEach(() => {
	localStorage.clear();
	testPage.url = new URL('http://localhost/playlists');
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

describe('the Playlists page', () => {
	it('sorts the app-made lists, your own and shared ones into their sections, with no delete on a row', async () => {
		routes(LISTS);
		await renderWithQuery(PlaylistsPage, {});

		const made = region('Made for you');
		await expect.element(made.getByRole('link', { name: 'Your Weekly Mix' })).toBeVisible();
		await expect.element(made.getByText('Changes Mon')).toBeVisible();

		await expect.element(region('Your playlists').getByText('Road trip')).toBeVisible();
		expect(rowNames()).toEqual(['Road trip', 'Liked Songs', 'Indie summer']);

		// The source shows on an import; a sync shows only when it needs a look.
		await expect.element(region('Your playlists').getByText('Spotify').first()).toBeVisible();
		await expect
			.element(region('Your playlists').getByText('Sync stopped', { exact: true }))
			.toBeVisible();
		expect(region('Your playlists').getByText('Sync stopped').elements()).toHaveLength(1);

		const shared = region('Shared with you');
		await expect.element(shared.getByText('Wedding')).toBeVisible();
		await expect.element(shared.getByText('By Sam')).toBeVisible();
		await expect.element(shared.getByText('Private playlist')).toBeVisible();
		await expect.element(shared.getByText('4 songs · By Cara')).toBeVisible();

		await expect.element(page.getByRole('button', { name: 'Play Road trip' })).toBeInTheDocument();
		expect(page.getByRole('button', { name: /Delete/ }).elements()).toHaveLength(0);
	});

	it('puts smart playlists after your playlists and folders, before shared ones', async () => {
		routes(
			LISTS,
			false,
			{ folders: [{ id: 'f1', name: 'Road trips', parent_id: null }], placements: [] },
			[
				{
					id: 'keepers',
					name: 'Keepers',
					revision: 1,
					rule_group: { match: 'all', rules: [{ field: 'rating', op: 'at_least', value: 4 }] },
					sort: 'title',
					order: 'asc',
					limit: null,
					track_count: 0,
					cover_urls: [],
					artist_names: {}
				}
			]
		);
		await renderWithQuery(PlaylistsPage, {});

		const smart = region('Smart playlists');
		await expect
			.element(smart.getByRole('link', { name: 'Keepers' }))
			.toHaveAttribute('href', '/playlists/smart/keepers');
		await expect.element(smart.getByText('0 tracks · 4+ stars')).toBeVisible();
		await expect.element(region('Your playlists').getByText('Road trips')).toBeVisible();
		expect(
			page
				.getByRole('region')
				.elements()
				.map((el) => el.getAttribute('aria-label'))
				.filter((name) => name !== null)
		).toEqual(['Made for you', 'Your playlists', 'Smart playlists', 'Shared with you']);
	});

	it('finds and orders your playlists in the browser', async () => {
		routes(LISTS);
		await renderWithQuery(PlaylistsPage, {});
		await expect.element(region('Your playlists').getByText('Road trip')).toBeVisible();

		await page.getByRole('radio', { name: 'A-Z' }).click();
		expect(rowNames()).toEqual(['Indie summer', 'Liked Songs', 'Road trip']);

		await userEvent.fill(page.getByRole('searchbox', { name: 'Find a playlist' }), 'LIKED');
		await expect.poll(rowNames).toEqual(['Liked Songs']);

		await userEvent.fill(page.getByRole('searchbox', { name: 'Find a playlist' }), 'nothing');
		await expect.element(page.getByText('No playlist matches "nothing"')).toBeVisible();
	});

	it('imports from a file or, once Spotify is linked, from Spotify', async () => {
		routes(LISTS, true);
		await renderWithQuery(PlaylistsPage, {});

		await page.getByText('Import', { exact: true }).click();
		await expect.element(page.getByRole('menuitem', { name: 'From Spotify' })).toBeVisible();
		await page.getByRole('menuitem', { name: 'From a file' }).click();

		const dialog = page.getByRole('dialog', { name: 'Import a playlist file' });
		await expect.element(dialog).toBeVisible();
		await expect
			.element(dialog.getByRole('checkbox', { name: 'Only songs already in the library' }))
			.toBeVisible();
		await expect.element(dialog.getByRole('button', { name: 'Choose a file' })).toBeVisible();
	});

	it('imports a Navidrome smart playlist into the editor, shows its report, and saves it', async () => {
		const smart: RouteData<'GET /api/v3/smart-playlists'> = [];
		const api = fakeApi({
			'GET /api/v3/playlists': { playlists: LISTS },
			'GET /api/v3/playlist-folders': NO_FOLDERS,
			'GET /api/v3/smart-playlists': () => smart,
			'GET /api/v3/me/connections': { connections: [] },
			'GET /api/v3/me/rotation': {
				enabled: true,
				follow_taste: true,
				next_change_at: NEXT,
				waiting: [],
				thin: []
			},
			'GET /api/v3/playlists/{playlist_id}/sync': SYNC_OK,
			'GET /api/v3/library/tracks': { items: [], total: 142, next: null },
			'POST /api/v3/smart-playlists/import': ({
				body
			}): RouteData<'POST /api/v3/smart-playlists/import'> => {
				const request = body as { content: string; file_name?: string | null };
				expect(request.file_name).toBe('late-night.nsp');
				if (request.content.includes('bpm')) {
					return {
						draft: null,
						artist_names: {},
						direction: 'exact',
						kept: 0,
						total: 1,
						notes: [
							{
								source: '{"is":{"bpm":110}}',
								outcome: 'dropped',
								reason: 'unknown_field',
								effect: 'same'
							}
						]
					};
				}
				return {
					draft: {
						name: 'late-night',
						rule_group: {
							match: 'all',
							rules: [
								{ field: 'date_added', op: 'in_last', days: 90 },
								{ field: 'lossless', value: true }
							],
							groups: [
								{
									match: 'any',
									rules: [
										{ field: 'duration', op: 'at_least', value: 360 },
										{ field: 'album_artist', op: 'is', artist_id: 'art-1' }
									]
								}
							]
						},
						sort: 'rating',
						order: 'desc',
						limit: 25
					},
					artist_names: { 'art-1': 'Aurora' },
					direction: 'wider',
					kept: 4,
					total: 5,
					notes: [
						{
							source: '{"lt":{"bpm":110}}',
							outcome: 'dropped',
							reason: 'unknown_field',
							effect: 'wider'
						}
					]
				};
			},
			'POST /api/v3/smart-playlists': ({ body }) => {
				const payload = body as {
					name: string;
					rule_group: RouteData<'GET /api/v3/smart-playlists'>[number]['rule_group'];
					sort: RouteData<'GET /api/v3/smart-playlists'>[number]['sort'];
					order: RouteData<'GET /api/v3/smart-playlists'>[number]['order'];
					limit?: number | null;
				};
				const saved: RouteData<'GET /api/v3/smart-playlists'>[number] = {
					id: 'imported-1',
					name: payload.name,
					revision: 1,
					rule_group: payload.rule_group,
					sort: payload.sort,
					order: payload.order,
					limit: payload.limit ?? null,
					track_count: 25,
					cover_urls: [],
					artist_names: { 'art-1': 'Aurora' }
				};
				smart.push(saved);
				return saved;
			}
		});
		await renderWithQuery(PlaylistsPage, {});
		await page.getByText('Import', { exact: true }).click();
		await expect
			.element(page.getByRole('menuitem', { name: 'Navidrome smart playlist' }))
			.toBeVisible();
		await userEvent.keyboard('{Escape}');

		const file = new File(['{"all":[{"is":{"loved":true}}]}'], 'late-night.nsp', {
			type: 'application/json'
		});
		await userEvent.upload(page.getByLabelText('Navidrome smart playlist file'), file);
		const dialog = page.getByRole('dialog', { name: 'New smart playlist' });
		await expect.element(dialog).toBeVisible();
		await expect
			.element(dialog.getByRole('textbox', { name: 'Playlist name' }))
			.toHaveValue('late-night');
		await expect
			.element(dialog.getByText('Kept 4 of 5 rules. May include more songs than in Navidrome.'))
			.toBeVisible();
		await expect.element(dialog.getByText('25 of 142 matching tracks')).toBeVisible();
		await expect.element(dialog.getByRole('combobox', { name: 'Sort by' })).toHaveValue('rating');
		await expect
			.element(dialog.getByRole('checkbox', { name: 'Limit number of tracks' }))
			.toBeChecked();
		await expect
			.element(dialog.getByRole('spinbutton', { name: 'Maximum tracks' }))
			.toHaveValue(25);
		await expect
			.element(dialog.getByRole('combobox', { name: 'Rule 1 field', exact: true }))
			.toHaveValue('date_added');
		await expect
			.element(dialog.getByRole('spinbutton', { name: 'Rule 1 days', exact: true }))
			.toHaveValue(90);
		await expect.element(dialog.getByText('Group 1', { exact: true })).toBeVisible();
		await expect.element(dialog.getByLabelText('Group 1 rule 1 length')).toHaveValue('6:00');
		await expect.element(dialog.getByText('Aurora', { exact: true })).toBeVisible();
		await dialog.getByText('What changed during import (1)').click();
		await expect.element(dialog.getByText('Field not supported (wider)')).toBeVisible();

		await dialog.getByRole('button', { name: 'Create playlist' }).click();
		await expect
			.element(region('Smart playlists').getByRole('link', { name: 'late-night' }))
			.toHaveAttribute('href', '/playlists/smart/imported-1');
		expect(api.calls('POST /api/v3/smart-playlists')[0]?.body).toEqual({
			name: 'late-night',
			rule_group: {
				match: 'all',
				rules: [
					{ field: 'date_added', op: 'in_last', days: 90 },
					{ field: 'lossless', value: true }
				],
				groups: [
					{
						match: 'any',
						rules: [
							{ field: 'duration', op: 'at_least', value: 360 },
							{ field: 'album_artist', op: 'is', artist_id: 'art-1' }
						]
					}
				]
			},
			sort: 'rating',
			order: 'desc',
			limit: 25,
			idempotency_key: expect.stringMatching(
				/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i
			)
		});

		const unusable = new File(['{"all":[{"is":{"bpm":110}}]}'], 'late-night.nsp', {
			type: 'application/json'
		});
		await userEvent.upload(page.getByLabelText('Navidrome smart playlist file'), unusable);
		const refused = page.getByRole('dialog', { name: 'Nothing in this file can be used here' });
		await expect.element(refused).toBeVisible();
		await expect.element(refused.getByText('No rules were kept.')).toBeVisible();
		await expect.element(refused.getByText('Field not supported (same)')).toBeVisible();
		await refused.getByRole('button', { name: 'Close' }).first().click();
		await expect.element(refused).not.toBeInTheDocument();
	});

	it('files playlists in your own folders, which open in place and nest', async () => {
		routes(LISTS, false, {
			folders: [
				{ id: 'trips', name: 'Trips', parent_id: null, sort_order: 1 },
				{ id: 'summer', name: 'Summer', parent_id: 'trips', sort_order: 1 }
			],
			placements: [
				{ playlist_id: 'road', folder_id: 'summer', sort_order: 1 },
				{ playlist_id: 'sams', folder_id: 'trips', sort_order: 2 },
				{ playlist_id: 'mix', folder_id: 'trips', sort_order: 3 }
			]
		});
		await renderWithQuery(PlaylistsPage, {});

		// The top shows the folder first and leaves out what is filed away;
		// a list the app keeps stays on its shelf and out of every folder.
		const tripsLink = region('Your playlists').getByRole('link', { name: /Trips/ });
		await expect.element(tripsLink).toHaveAttribute('href', '/playlists?folder=trips');
		await expect.poll(rowNames).toEqual(['Trips', 'Liked Songs', 'Indie summer']);
		await expect.element(region('Your playlists').getByText('3', { exact: true })).toBeVisible();
		await expect.element(region('Shared with you').getByText('Wedding')).not.toBeInTheDocument();
		await expect.element(region('Your playlists').getByText('1 playlist · 1 folder')).toBeVisible();

		testPage.url = new URL('http://localhost/playlists?folder=trips');
		const trips = region('Trips');
		await expect
			.element(trips.getByRole('link', { name: /Summer/ }))
			.toHaveAttribute('href', '/playlists?folder=summer');
		await expect.element(trips.getByText('Wedding')).toBeVisible();
		await expect.element(trips.getByText('Your Weekly Mix')).not.toBeInTheDocument();

		testPage.url = new URL('http://localhost/playlists?folder=summer');
		await expect.element(region('Summer').getByText('Road trip')).toBeVisible();
		const trail = page.getByRole('navigation', { name: 'Folder' });
		await expect.element(trail.getByText('Summer')).toHaveAttribute('aria-current', 'page');
		await expect
			.element(trail.getByRole('link', { name: 'Trips' }))
			.toHaveAttribute('href', '/playlists?folder=trips');
		await expect
			.element(trail.getByRole('link', { name: 'Your playlists' }))
			.toHaveAttribute('href', '/playlists');
	});

	it('keeps an open folder waiting, never showing the top, until the folders load', async () => {
		testPage.url = new URL('http://localhost/playlists?folder=trips');
		const api = routes(LISTS);
		api.use({ 'GET /api/v3/playlist-folders': () => new Promise<never>(() => {}) });
		await renderWithQuery(PlaylistsPage, {});
		await expect.poll(() => api.calls('GET /api/v3/playlists').length).toBe(1);
		await expect.element(page.getByLabelText('Loading playlists')).toBeVisible();
		expect(region('Your playlists').elements()).toHaveLength(0);
	});

	it('says when an open folder cannot be read, and tries again', async () => {
		testPage.url = new URL('http://localhost/playlists?folder=trips');
		const api = routes(LISTS);
		api.use({ 'GET /api/v3/playlist-folders': apiError(500, 'INTERNAL') });
		await renderWithQuery(PlaylistsPage, {});
		await expect.element(page.getByText("Your folders didn't load")).toBeVisible();
		expect(region('Your playlists').elements()).toHaveLength(0);

		api.use({
			'GET /api/v3/playlist-folders': {
				folders: [{ id: 'trips', name: 'Trips', parent_id: null, sort_order: 1 }],
				placements: [{ playlist_id: 'road', folder_id: 'trips', sort_order: 1 }]
			}
		});
		await page.getByRole('button', { name: 'Try again' }).click();
		await expect.element(region('Trips').getByText('Road trip')).toBeVisible();
	});

	it('shows your folders when all you have filed is a shared playlist', async () => {
		routes([LISTS[5]], false, {
			folders: [{ id: 'trips', name: 'Trips', parent_id: null, sort_order: 1 }],
			placements: [{ playlist_id: 'sams', folder_id: 'trips', sort_order: 1 }]
		});
		await renderWithQuery(PlaylistsPage, {});

		await expect
			.element(region('Your playlists').getByRole('link', { name: /Trips/ }))
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: /Create your first playlist/ }))
			.not.toBeInTheDocument();
		await expect.element(region('Shared with you')).not.toBeInTheDocument();

		// A search finds the shared playlist in its folder.
		await userEvent.fill(page.getByRole('searchbox', { name: 'Find a playlist' }), 'wed');
		await expect.poll(rowNames).toEqual(['Wedding']);
	});

	it('makes, renames and moves folders in small dialogs', async () => {
		const FOLDERS: PlaylistFoldersV3 = {
			folders: [
				{ id: 'trips', name: 'Trips', parent_id: null, sort_order: 1 },
				{ id: 'summer', name: 'Summer', parent_id: 'trips', sort_order: 1 },
				{ id: 'work', name: 'Work', parent_id: null, sort_order: 2 }
			],
			placements: []
		};
		const api = routes(LISTS, false, FOLDERS);
		api.use({
			'POST /api/v3/playlist-folders': FOLDERS,
			'PATCH /api/v3/playlist-folders/{folder_id}': FOLDERS
		});
		await renderWithQuery(PlaylistsPage, {});
		const head = region('Your playlists');

		// A phone gets the same button as an icon.
		await head.getByRole('button', { name: 'New folder' }).first().click();
		let dialog = page.getByRole('dialog', { name: 'New folder' });
		await expect.element(dialog.getByRole('textbox', { name: 'Name' })).toHaveFocus();
		await userEvent.keyboard('Gym');
		await dialog.getByRole('button', { name: 'Create' }).click();
		await expect.poll(() => api.calls('POST /api/v3/playlist-folders').length).toBe(1);
		expect(api.calls('POST /api/v3/playlist-folders')[0].body).toEqual({
			name: 'Gym',
			parent_id: null
		});

		await head.getByLabelText('Actions for folder Work').click();
		await page.getByRole('menuitem', { name: 'Rename folder' }).click();
		dialog = page.getByRole('dialog', { name: 'Rename folder' });
		const name = dialog.getByRole('textbox', { name: 'Name' });
		await expect.element(name).toHaveValue('Work');
		await userEvent.fill(name, 'Office');
		await userEvent.keyboard('{Enter}');
		const patches = () => api.calls('PATCH /api/v3/playlist-folders/{folder_id}');
		await expect.poll(() => patches().length).toBe(1);
		expect(patches()[0].params.folder_id).toBe('work');
		expect(patches()[0].body).toEqual({ name: 'Office' });

		// A folder moves into another, never into itself or what it holds.
		await head.getByLabelText('Actions for folder Trips').click();
		await page.getByRole('menuitem', { name: 'Move folder' }).click();
		dialog = page.getByRole('dialog', { name: 'Move folder' });
		const into = dialog.getByRole('combobox', { name: 'Move into' });
		await expect.element(into).toHaveValue('');
		expect(
			[...(into.element() as HTMLSelectElement).options].map((option) => option.textContent)
		).toEqual(['Top level', 'Work']);
		await into.selectOptions('Work');
		await dialog.getByRole('button', { name: 'Move' }).click();
		await expect.poll(() => patches().length).toBe(2);
		expect(patches()[1].body).toEqual({ parent_id: 'work' });

		// And back to the top, from inside its folder.
		testPage.url = new URL('http://localhost/playlists?folder=trips');
		await region('Trips').getByLabelText('Actions for folder Summer').click();
		await page.getByRole('menuitem', { name: 'Move folder' }).click();
		dialog = page.getByRole('dialog', { name: 'Move folder' });
		await dialog.getByRole('combobox', { name: 'Move into' }).selectOptions('Top level');
		await dialog.getByRole('button', { name: 'Move' }).click();
		await expect.poll(() => patches().length).toBe(3);
		expect(patches()[2].params.folder_id).toBe('summer');
		expect(patches()[2].body).toEqual({ parent_id: null });
	});

	it('files a playlist or a folder dropped on a folder or a step of the trail', async () => {
		const FOLDERS: PlaylistFoldersV3 = {
			folders: [
				{ id: 'trips', name: 'Trips', parent_id: null, sort_order: 1 },
				{ id: 'summer', name: 'Summer', parent_id: 'trips', sort_order: 1 },
				{ id: 'work', name: 'Work', parent_id: null, sort_order: 2 }
			],
			placements: []
		};
		const sharedMix = playlist('sams-mix', "Sam's Weekly Mix", {
			kind: 'weekly_mix',
			source_ref: 'weekly_mix:u2',
			is_owner: false,
			can_edit: false,
			can_delete: false,
			is_public: true,
			owner_name: 'Sam'
		});
		const api = routes([...LISTS, sharedMix], false, FOLDERS);
		api.use({
			'PUT /api/v3/playlists/{playlist_id}/folder': FOLDERS,
			'PATCH /api/v3/playlist-folders/{folder_id}': FOLDERS
		});
		await renderWithQuery(PlaylistsPage, {});
		const heading = (name: string) => page.getByRole('heading', { name, exact: true });
		const row = (name: string) => heading(name).element().closest('article') as HTMLElement;
		const link = (name: string) => heading(name).element().closest('a') as HTMLAnchorElement;
		// Whether the target took the drop; dispatches dragstart on the inner link as real drags do.
		const drag = async (from: string, onto: () => Element) => {
			await expect.element(heading(from)).toBeVisible();
			const to = onto();
			const data = new DataTransfer();
			const fire = (node: Element, type: string) => {
				const event = new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: data });
				node.dispatchEvent(event);
				return event.defaultPrevented;
			};
			const sourceLink = link(from);
			expect(sourceLink.getAttribute('draggable')).toBe('false');
			fire(sourceLink, 'dragstart');
			fire(to, 'dragenter');
			fire(to, 'dragover');
			const took = fire(to, 'drop');
			fire(sourceLink, 'dragend');
			return took;
		};
		const puts = () => api.calls('PUT /api/v3/playlists/{playlist_id}/folder');
		const patches = () => api.calls('PATCH /api/v3/playlist-folders/{folder_id}');

		expect(await drag('Liked Songs', () => row('Work'))).toBe(true);
		await expect.poll(() => puts().length).toBe(1);
		expect(puts()[0].params.playlist_id).toBe('liked');
		expect(puts()[0].body).toEqual({ folder_id: 'work' });

		// Shared app-kept mixes stay non-draggable so they cannot be filed.
		await expect.element(heading("Sam's Weekly Mix")).toBeVisible();
		expect(row("Sam's Weekly Mix").draggable).toBe(false);

		// A folder never goes into itself.
		expect(await drag('Trips', () => row('Trips'))).toBe(false);
		expect(await drag('Trips', () => row('Work'))).toBe(true);
		await expect.poll(() => patches().length).toBe(1);
		expect(patches()[0].params.folder_id).toBe('trips');
		expect(patches()[0].body).toEqual({ parent_id: 'work' });

		// External drags without the filing MIME type never highlight or drop onto a folder.
		const work = row('Work');
		const external = new DataTransfer();
		external.setData('text/uri-list', 'https://example.com');
		const extOver = new DragEvent('dragover', {
			bubbles: true,
			cancelable: true,
			dataTransfer: external
		});
		work.dispatchEvent(extOver);
		expect(extOver.defaultPrevented).toBe(false);
		expect(work.dataset.dropOver).toBeUndefined();
		const extDrop = new DragEvent('drop', {
			bubbles: true,
			cancelable: true,
			dataTransfer: external
		});
		work.dispatchEvent(extDrop);
		expect(extDrop.defaultPrevented).toBe(false);
		expect(puts()).toHaveLength(1);
		expect(patches()).toHaveLength(1);

		// Cancelling a drag clears data-drop-over on window dragend even without dragleave.
		const cancelData = new DataTransfer();
		link('Liked Songs').dispatchEvent(
			new DragEvent('dragstart', { bubbles: true, cancelable: true, dataTransfer: cancelData })
		);
		work.dispatchEvent(
			new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: cancelData })
		);
		expect(work.dataset.dropOver).toBe('');
		window.dispatchEvent(new DragEvent('dragend', { bubbles: true, cancelable: true }));
		expect(work.dataset.dropOver).toBeUndefined();
		row('Liked Songs').dispatchEvent(new DragEvent('dragend', { bubbles: true, cancelable: true }));

		// From inside a folder, the trail takes it back to the top.
		testPage.url = new URL('http://localhost/playlists?folder=trips');
		const top = page.getByRole('navigation', { name: 'Folder' }).getByRole('link', {
			name: 'Your playlists'
		});
		await expect.element(top).toBeVisible();
		expect(await drag('Summer', () => top.element())).toBe(true);
		await expect.poll(() => patches().length).toBe(2);
		expect(patches()[1].params.folder_id).toBe('summer');
		expect(patches()[1].body).toEqual({ parent_id: null });
	});

	it('keeps a way to create the first playlist and to delete an ownerless private one', async () => {
		routes([
			{ id: 'stray', track_count: 2, owner_name: null, can_delete: true, is_redacted: true }
		]);
		await renderWithQuery(PlaylistsPage, {});

		await expect
			.element(page.getByRole('button', { name: /Create your first playlist/ }))
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Delete private playlist with no owner' }))
			.toBeVisible();
		await expect
			.element(page.getByRole('heading', { name: 'Made for you' }))
			.not.toBeInTheDocument();
	});

	it('shows inline Sync stopped wording for a ListenBrainz playlist', async () => {
		routes([
			playlist('lb-sync', 'LB Mix', {
				kind: 'imported',
				source_ref: 'listenbrainz:11111111-1111-4111-8111-111111111111',
				sync_attention: { kind: 'not_linked', stopped: true }
			})
		]);
		await renderWithQuery(PlaylistsPage, {});

		const yours = region('Your playlists');
		await expect.element(yours.getByText('LB Mix')).toBeVisible();
		await expect.element(yours.getByText('Sync stopped', { exact: true })).toBeVisible();
		await expect
			.element(
				yours.getByText(": ListenBrainz isn't connected. Connect it in Profile > Scrobbling.")
			)
			.toBeInTheDocument();
	});
});
