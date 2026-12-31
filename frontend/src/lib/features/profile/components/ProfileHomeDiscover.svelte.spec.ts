// Rows share stored records: Home and Discover's rows the Discover prefs,
// with the depth on the Discover page; Your Weekly Mix the scrobble
// preferences, with Scrobbling's rows. Changes made close together in two
// rows, on a page holding an older copy, all have to survive.
import { flushSync } from 'svelte';
import { afterEach, expect, it } from 'vitest';
import { page } from 'vitest/browser';
import type { DiscoverPrefs } from '$lib/features/discover/queries/week.svelte';
import type { ScrobblePreferences } from '$lib/features/profile/queries/scrobble-preferences.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type FakeRequest } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import ProfileHomeDiscover from './ProfileHomeDiscover.svelte';
import ProfileScrobbling from './ProfileScrobbling.svelte';

afterEach(async () => {
	await clearUserSessionState();
	flushSync();
});

it('keeps both of two quick changes in two rows, and a depth chosen in another tab', async () => {
	let stored: DiscoverPrefs = { set_day: 'friday', depth: 'next_door', app_playlists: true };
	let release = () => {};
	const held = new Promise<void>((resolve) => (release = resolve));
	const api = fakeApi({
		'GET /api/v3/discover/prefs': () => stored,
		'PUT /api/v3/discover/prefs': async (request: FakeRequest) => {
			await held;
			stored = request.body as DiscoverPrefs;
			return stored;
		},
		'GET /api/v3/me/section-prefs': { pages: {} },
		'GET /api/v3/me/connections': { connections: [] },
		'GET /api/v3/me/connections/scrobble-servers': [],
		'GET /api/v3/me/scrobble-preferences': {
			scrobble_to_lastfm: false,
			scrobble_to_listenbrainz: false,
			navidrome_handles_external_scrobbles: true,
			now_playing_visibility: 'full',
			auto_request_personal_mix: false
		},
		'GET /api/v3/me/rotation': {
			enabled: true,
			follow_taste: true,
			next_change_at: 0,
			thin: [],
			waiting: []
		}
	});
	authStore.setUser({
		id: 'user-discover',
		display_name: 'user-discover',
		role: 'user',
		email: null,
		avatar_url: null,
		username: null,
		username_display: null,
		providers: []
	});
	flushSync();
	await renderWithQuery(ProfileHomeDiscover, {}, { client: queryClient });
	await expect.element(page.getByText('New every Friday')).toBeVisible();
	// Another tab chooses a new depth after this page read the prefs.
	stored = { ...stored, depth: 'far_out' };

	await page.getByRole('button', { name: 'Weekly set' }).click();
	await page.getByRole('combobox', { name: 'New set on' }).selectOptions('saturday');
	const apps = page.getByRole('checkbox', { name: 'Playlists in my apps' });
	await expect.element(apps).toBeChecked();
	// The day's save is still out when the switch moves.
	await apps.click();
	release();

	await expect
		.poll(() => stored)
		.toEqual({ set_day: 'saturday', depth: 'far_out', app_playlists: false });
	expect(api.calls('PUT /api/v3/discover/prefs').map((call) => call.body)).toEqual([
		{ set_day: 'saturday', depth: 'far_out', app_playlists: true },
		{ set_day: 'saturday', depth: 'far_out', app_playlists: false }
	]);
	await expect.element(page.getByText('New every Saturday')).toBeVisible();
	await expect.element(apps).not.toBeChecked();
});

it('keeps two quick scrobble changes from two sections, and one made in another tab', async () => {
	let stored: ScrobblePreferences = {
		scrobble_to_lastfm: false,
		scrobble_to_listenbrainz: false,
		navidrome_handles_external_scrobbles: true,
		now_playing_visibility: 'full',
		auto_request_personal_mix: false
	};
	let release = () => {};
	const held = new Promise<void>((resolve) => (release = resolve));
	const api = fakeApi({
		'GET /api/v3/me/scrobble-preferences': () => stored,
		// The server keeps what a save leaves out.
		'PUT /api/v3/me/scrobble-preferences': async (request: FakeRequest) => {
			await held;
			stored = { ...stored, ...(request.body as Partial<ScrobblePreferences>) };
			return stored;
		},
		'GET /api/v3/me/connections': {
			connections: [{ service: 'listenbrainz', enabled: true, username: 'ada' }]
		},
		'GET /api/v3/me/connections/scrobble-servers': [],
		'GET /api/v3/me/scrobble-status': {
			lastfm: { last_scrobbled_at: null, waiting: 0, issue: null },
			listenbrainz: { last_scrobbled_at: null, waiting: 0, issue: null }
		},
		'GET /api/v3/home/integration-status': {
			download_client: false,
			jellyfin: false,
			lastfm: true,
			library: false,
			listenbrainz: true,
			localfiles: false,
			navidrome: false,
			plex: false,
			sound_analysis: false,
			speakers: false,
			youtube: false,
			youtube_api: false
		},
		'GET /api/v3/me/listening-history': {
			state: null,
			source: null,
			account: null,
			imported_listens: 0,
			plays: 0,
			oldest_listened_at: null,
			newest_listened_at: null,
			last_synced_at: null
		},
		'GET /api/v3/remotes/{source}/connection': {
			source: 'navidrome',
			configured: false,
			connected: false,
			link: 'none',
			account_label: ''
		},
		'GET /api/v3/discover/prefs': { set_day: 'friday', depth: 'next_door', app_playlists: true },
		'GET /api/v3/me/section-prefs': { pages: {} },
		'GET /api/v3/me/rotation': {
			enabled: true,
			follow_taste: true,
			next_change_at: 0,
			thin: [],
			waiting: []
		}
	});
	authStore.setUser({
		id: 'user-scrobble',
		display_name: 'user-scrobble',
		role: 'user',
		email: null,
		avatar_url: null,
		username: null,
		username_display: null,
		providers: []
	});
	flushSync();
	await renderWithQuery(ProfileHomeDiscover, {}, { client: queryClient });
	await renderWithQuery(ProfileScrobbling, {}, { client: queryClient });
	await page.getByRole('button', { name: 'Your Weekly Mix' }).click();
	await page.getByRole('button', { name: 'ListenBrainz', exact: true }).click();
	const requests = page.getByRole('checkbox', { name: 'Request missing music' });
	const scrobble = page.getByRole('checkbox', { name: 'Scrobble to ListenBrainz' });
	await expect.element(requests).toBeEnabled();
	await expect.element(scrobble).toBeEnabled();
	// Another tab hides the person's activity after this page read the preferences.
	stored = { ...stored, now_playing_visibility: 'offline' };

	await requests.click();
	await scrobble.click();
	release();

	await expect
		.poll(() => stored)
		.toEqual({
			scrobble_to_lastfm: false,
			scrobble_to_listenbrainz: true,
			navidrome_handles_external_scrobbles: true,
			now_playing_visibility: 'offline',
			auto_request_personal_mix: true
		});
	expect(api.calls('PUT /api/v3/me/scrobble-preferences').map((call) => call.body)).toEqual([
		{ auto_request_personal_mix: true },
		{ scrobble_to_listenbrainz: true }
	]);
	await expect.element(requests).toBeChecked();
	await expect.element(scrobble).toBeChecked();
});
