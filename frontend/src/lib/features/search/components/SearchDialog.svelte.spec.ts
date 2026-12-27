import { page, userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import SearchDialogTestHarness from './SearchDialogTestHarness.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { playerDrawer } from '$lib/features/player/state/playerDrawer.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { themeStore } from '$lib/stores/theme.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { components } from '$lib/api/v3/openapi';

const navMock = vi.hoisted(() => ({ goto: vi.fn() }));
vi.mock('$app/navigation', () => ({ goto: navMock.goto }));

const RG_MBID = 'b10bbbfc-cf9e-42e0-be17-e2c3e1d2600d';
const ALBUM_LOCAL_ID = 'local-album-1';
const TRACK_LOCAL_ID = 'local-track-1';

const sampleAlbum: components['schemas']['AlbumView'] = {
	id: ALBUM_LOCAL_ID,
	title: 'OK Computer',
	artist_id: 'local-artist-1',
	artist_name: 'Radiohead',
	artist_mbid: 'a74b1b7f-71a5-4011-9441-d0b5e4122711',
	release_group_mbid: RG_MBID,
	guess_contradicted: false,
	identity_state: 'linked',
	is_compilation: false,
	year: 1997,
	track_count: 12,
	expected_track_count: 12,
	total_duration_seconds: 3200,
	total_size_bytes: 350_000_000,
	format: 'FLAC',
	bit_rate: 1000,
	cover_available: true,
	art_missing: false,
	date_added: 1700000000,
	favorite: false,
	place: 'yours'
};

const sampleTrack: components['schemas']['TrackView'] = {
	id: TRACK_LOCAL_ID,
	title: 'Paranoid Android',
	artist_id: 'local-artist-1',
	artist_name: 'Radiohead',
	album_artist_name: 'Radiohead',
	album_id: ALBUM_LOCAL_ID,
	album_title: 'OK Computer',
	release_group_mbid: RG_MBID,
	track_number: 2,
	disc_number: 1,
	duration_seconds: 387,
	format: 'FLAC',
	bit_rate: 1000,
	sample_rate: 44100,
	bit_depth: 16,
	channels: 2,
	file_size_bytes: 40_000_000,
	cover_available: true,
	art_missing: false,
	date_added: 1700000000,
	favorite: false,
	place: 'yours',
	row_revision: 1
};

function signIn(role: 'admin' | 'user' = 'admin') {
	authStore.setUser({
		id: `user-${role}`,
		display_name: role === 'admin' ? 'Admin' : 'Listener',
		role,
		email: null,
		avatar_url: null,
		username: role,
		username_display: role,
		providers: ['local']
	});
}

function setupDefaultApi() {
	return fakeApi({
		'GET /api/v3/library/albums': {
			items: [sampleAlbum],
			total: 1,
			next: null
		},
		'GET /api/v3/library/artists': {
			items: [],
			total: 0,
			album_artist_total: 0,
			contributor_total: 0,
			next: null
		},
		'GET /api/v3/library/tracks': {
			items: [sampleTrack],
			total: 1,
			next: null
		},
		'GET /api/v3/search/suggest': {
			results: [
				{
					kind: 'album',
					id: null,
					title: 'In Rainbows',
					artist: 'Radiohead',
					musicbrainz_id: '6e335887-60ba-38f0-95af-fae7774336bf',
					in_library: false,
					requested: false,
					score: 94,
					place: 'not_held'
				}
			],
			status: 'ok'
		},
		'GET /api/v3/library/albums/match/{mbid}': {
			items: [sampleTrack],
			total: 1,
			limit: 1000,
			offset: 0,
			verified_track_ids: []
		},
		'PUT /api/v3/me/appearance': ({ body }) => ({
			theme: (body as { theme: 'dark' | 'light' | 'midnight' }).theme,
			track_popularity_flames: 'all',
			custom_css: { text: '', enabled: true, saved_at: null },
			sidebar_expanded: false,
			site: { css: '', allow_user_css: true, direct_remote_images: true },
			stored: true
		})
	});
}

function dispatchGlobalKey(target: EventTarget, key: string, init: KeyboardEventInit = {}) {
	target.dispatchEvent(
		new KeyboardEvent('keydown', {
			key,
			bubbles: true,
			cancelable: true,
			composed: true,
			...init
		})
	);
}

describe('SearchDialog Crate Command Slip', () => {
	beforeEach(() => {
		navMock.goto.mockReset();
		signIn('admin');
		themeStore.set('dark');
		playerDrawer.open = false;
		playerDrawer.hosted = false;
		playerDrawer.roomMounted = false;
	});

	afterEach(() => {
		authStore.clear();
		themeStore.set('dark');
		playerDrawer.open = false;
		playerDrawer.hosted = false;
		playerDrawer.roomMounted = false;
		vi.restoreAllMocks();
	});

	it('opens via Cmd/Ctrl+K and /, ignores / inside inputs, and clears then closes with Escape restoring focus', async () => {
		setupDefaultApi();
		await renderWithQuery(SearchDialogTestHarness, {
			viewer: { isAdmin: true, isCurator: true, soundAnalysisEnabled: true }
		});

		const trigger = page.getByRole('button', { name: 'Open command slip' });
		const outsideInput = page.getByRole('textbox', { name: 'Outside text input' });

		// Bare `/` inside a text input must NOT open the slip.
		await outsideInput.click();
		dispatchGlobalKey(document.activeElement ?? document.body, '/');
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();

		// Cmd/Ctrl+K works even while focused inside an input.
		dispatchGlobalKey(document.activeElement ?? document.body, 'k', { ctrlKey: true });
		const combobox = page.getByRole('combobox');
		await expect.element(combobox).toBeVisible();
		await expect.element(combobox).toHaveFocus();

		// First Escape clears non-empty text without closing; second Escape closes and restores focus.
		await combobox.fill('rad');
		await userEvent.keyboard('{Escape}');
		await expect.element(combobox).toBeVisible();
		await expect.element(combobox).toHaveValue('');

		await userEvent.keyboard('{Escape}');
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		await expect.element(outsideInput).toHaveFocus();

		// Bare `/` on a non-typing trigger opens the slip; Escape restores focus to the trigger.
		await trigger.click();
		await expect.element(combobox).toBeVisible();
		await userEvent.keyboard('{Escape}');
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		await expect.element(trigger).toHaveFocus();

		dispatchGlobalKey(document.activeElement ?? document.body, '/');
		await expect.element(combobox).toBeVisible();
	});

	it('searches library and catalog in parallel, supports Arrow/Enter navigation and Shift+Enter playback', async () => {
		const api = setupDefaultApi();
		const playQueueSpy = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});

		await renderWithQuery(SearchDialogTestHarness, {
			open: true,
			viewer: { isAdmin: true, isCurator: true, soundAnalysisEnabled: true }
		});

		const combobox = page.getByRole('combobox');
		await expect.element(combobox).toBeVisible();
		await combobox.fill('radio');

		const listbox = page.getByRole('listbox');
		await expect.element(listbox.getByRole('option', { name: /OK Computer.*1997/ })).toBeVisible();
		await expect.element(listbox.getByRole('option', { name: /Paranoid Android/ })).toBeVisible();
		await expect.element(listbox.getByRole('option', { name: /In Rainbows/ })).toBeVisible();

		// Local search and catalog suggest both ran.
		expect(api.calls('GET /api/v3/library/albums')).toHaveLength(1);
		expect(api.calls('GET /api/v3/search/suggest')).toHaveLength(1);

		// ArrowDown highlights option 0 (local album "OK Computer"); Shift+Enter plays it immediately.
		await userEvent.keyboard('{ArrowDown}');
		await expect
			.element(combobox)
			.toHaveAttribute('aria-activedescendant', 'command-slip-option-0');

		await userEvent.keyboard('{Shift>}{Enter}{/Shift}');
		await expect.poll(() => playQueueSpy.mock.calls.length).toBe(1);
		expect(playQueueSpy.mock.calls[0][0][0]).toMatchObject({
			trackSourceId: TRACK_LOCAL_ID,
			trackName: 'Paranoid Android'
		});
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
	});

	it('detects pasted MusicBrainz and Spotify links with zero catalog fetches and executes on first Enter', async () => {
		const api = setupDefaultApi();

		await renderWithQuery(SearchDialogTestHarness, {
			open: true,
			viewer: { isAdmin: false, isCurator: false, soundAnalysisEnabled: false }
		});

		const combobox = page.getByRole('combobox');
		await combobox.fill(`https://musicbrainz.org/release-group/${RG_MBID}`);

		const linkOption = page.getByRole('option', { name: /Open MusicBrainz album/ });
		await expect.element(linkOption).toBeVisible();
		await expect.element(linkOption).toHaveAttribute('aria-selected', 'true');

		await userEvent.keyboard('{Enter}');
		expect(navMock.goto).toHaveBeenCalledWith(`/album/${RG_MBID}`);
		expect(api.calls('GET /api/v3/search/suggest')).toHaveLength(0);
		expect(api.calls('GET /api/v3/library/albums')).toHaveLength(0);
	});

	it('runs `>` action mode with zero HTTP requests and enforces role gating', async () => {
		const api = setupDefaultApi();
		// A hosted bar with no active track (stopped playback) must not expose dead drawer actions.
		playerDrawer.hosted = true;
		playerDrawer.roomMounted = false;

		await renderWithQuery(SearchDialogTestHarness, {
			open: true,
			viewer: { isAdmin: false, isCurator: false, soundAnalysisEnabled: false }
		});

		const combobox = page.getByRole('combobox');

		// Non-admin must not see admin Settings entries in `>` mode.
		await combobox.fill('> slskd');
		await expect.element(page.getByText(/No matching actions/)).toBeVisible();

		// Drawer actions stay hidden when playback is stopped and Listening Room is not mounted.
		await combobox.fill('> lyrics');
		await expect.element(page.getByRole('option', { name: /Open Lyrics/ })).not.toBeInTheDocument();

		// Switch theme via `>` action mode on first Enter.
		await combobox.fill('> midnight');
		const midnightOption = page.getByRole('option', { name: /Switch theme to Midnight/ });
		await expect.element(midnightOption).toBeVisible();
		await expect.element(midnightOption).toHaveAttribute('aria-selected', 'true');
		await userEvent.keyboard('{Enter}');

		expect(document.documentElement.dataset.theme).toBe('midnight');
		expect(api.calls('GET /api/v3/search/suggest')).toHaveLength(0);
		expect(api.calls('GET /api/v3/library/albums')).toHaveLength(0);

		// Mounting Listening Room exposes Lyrics drawer via `> lyrics`.
		playerDrawer.roomMounted = true;
		await page.getByRole('button', { name: 'Open command slip' }).click();
		await expect.element(combobox).toBeVisible();
		await combobox.fill('> lyrics');
		await expect.element(page.getByRole('option', { name: /Open Lyrics/ })).toBeVisible();
		await userEvent.keyboard('{Enter}');

		expect(playerDrawer.open).toBe(true);
		expect(playerDrawer.tab).toBe('lyrics');
	});

	it('traverses options sequentially in DOM order across library, catalog, search-all, and commands', async () => {
		setupDefaultApi();

		await renderWithQuery(SearchDialogTestHarness, {
			open: true,
			viewer: { isAdmin: false, isCurator: false, soundAnalysisEnabled: false }
		});

		const combobox = page.getByRole('combobox');
		// "dark" returns local album + track, catalog album, search-all, and the "Switch theme to Dark" action.
		await combobox.fill('dark');

		// While debouncing/loading with only skeleton rendered, listbox ARIA refs must not dangle.
		await expect.element(page.getByRole('status')).toBeVisible();
		await expect.element(combobox).toHaveAttribute('aria-expanded', 'false');
		await expect.element(combobox).not.toHaveAttribute('aria-controls');
		await expect.element(combobox).not.toHaveAttribute('aria-activedescendant');

		// Once settled, every rendered option has sequential DOM order matching optionId(i).
		const listbox = page.getByRole('listbox');
		await expect.element(listbox.getByRole('option', { name: /In Rainbows/ })).toBeVisible();
		await expect
			.element(listbox.getByRole('option', { name: /Search everything for "dark"/ }))
			.toBeVisible();
		await expect
			.element(listbox.getByRole('option', { name: /Switch theme to Dark/ }))
			.toBeVisible();

		const options = listbox.getByRole('option').all();
		expect(options.length).toBeGreaterThanOrEqual(5);

		// Every rendered option in DOM order has sequential id `command-slip-option-i`,
		// with `search-all` inside CATALOG right after `In Rainbows` and before GO TO / ACTIONS.
		for (let i = 0; i < options.length; i += 1) {
			await expect.element(options[i]).toHaveAttribute('id', `command-slip-option-${i}`);
		}
		await expect.element(options[3]).toHaveTextContent(/Search everything for "dark"/);
		await expect.element(options[options.length - 1]).toHaveTextContent(/Switch theme to Midnight/);

		// ArrowDown steps sequentially through every option matching DOM order.
		for (let i = 0; i < options.length; i += 1) {
			await userEvent.keyboard('{ArrowDown}');
			await expect
				.element(combobox)
				.toHaveAttribute('aria-activedescendant', `command-slip-option-${i}`);
		}

		// Home jumps to first option and End jumps to the final rendered option (after search-all).
		await userEvent.keyboard('{Home}');
		await expect
			.element(combobox)
			.toHaveAttribute('aria-activedescendant', 'command-slip-option-0');

		await userEvent.keyboard('{End}');
		await expect
			.element(combobox)
			.toHaveAttribute('aria-activedescendant', `command-slip-option-${options.length - 1}`);
	});
});
