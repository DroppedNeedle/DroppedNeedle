// Home and Discover's rows share one stored record, the Discover prefs, with
// the depth on the Discover page. Changes made close together in two rows, on
// a page holding an older copy, all have to survive.
import { flushSync } from 'svelte';
import { afterEach, expect, it } from 'vitest';
import { page } from 'vitest/browser';
import type { DiscoverPrefs } from '$lib/features/discover/queries/week.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type FakeRequest } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import ProfileHomeDiscover from './ProfileHomeDiscover.svelte';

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
		'GET /api/v3/me/scrobble-preferences': {
			scrobble_to_lastfm: false,
			scrobble_to_listenbrainz: false,
			navidrome_handles_external_scrobbles: true,
			now_playing_visibility: 'full',
			auto_request_personal_mix: false
		},
		'GET /api/v3/me/rotation': { enabled: true, next_change_at: 0, thin: [], waiting: [] }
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
