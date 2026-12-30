import { entries } from 'idb-keyval';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$lib/utils/fullPageLoad', () => ({ loadPage: vi.fn() }));

import { queryClient } from '$lib/queries/QueryClient';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { PERSIST } from '$lib/queries/persistedCache';
import {
	getMusicBrainzSourceScope,
	setMusicBrainzSourceScope
} from '$lib/queries/musicbrainz/sourceScope.svelte';
import { getScrobblePreferencesQueryOptions } from '$lib/features/profile/queries/scrobble-preferences.svelte';
import { authStore, LAST_USER_ID_KEY, type AuthUser } from '$lib/stores/authStore.svelte';
import { restoreSessionData } from '$lib/features/player/state/playerSessionManager';
import {
	V3_KEY,
	flushStoredQueue,
	storeSessionData,
	type StoredSession
} from '$lib/features/player/state/storedSession';
import '$lib/features/player/state/scrobble.svelte';
import { fakeApi } from '$lib/test/api';
import { queueOnDisk } from '$lib/test/storedSession';
import { logout } from '$lib/utils/logout';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';

// Kept per device, not per person: how loud, how it sounds, how it looks.
const DEVICE_KEYS = [
	'droppedneedle_player_volume',
	'droppedneedle_eq_settings',
	'droppedneedle_theme',
	'droppedneedle_sampler_volume'
];

function user(id: string, name: string): AuthUser {
	return {
		id,
		display_name: name,
		role: 'user',
		email: null,
		avatar_url: null,
		username: id,
		username_display: name,
		providers: ['local']
	};
}

const ALICE = user('user-a', 'Alice');
const BOB = user('user-b', 'Bob');

/** Alice's session as the app leaves it: a cached and persisted query, her stores and storage. */
async function signInAlice(): Promise<void> {
	authStore.setUser(ALICE);
	localStorage.setItem(LAST_USER_ID_KEY, ALICE.id);
	fakeApi({
		'GET /api/v3/me/scrobble-preferences': {
			scrobble_to_lastfm: true,
			scrobble_to_listenbrainz: false,
			navidrome_handles_external_scrobbles: true,
			now_playing_visibility: 'full',
			auto_request_personal_mix: false
		}
	});
	await queryClient.fetchQuery(getScrobblePreferencesQueryOptions(ALICE.id));
	await queryClient.fetchQuery({
		queryKey: LibraryQueryKeyFactory.catalog.stats(ALICE.id),
		meta: PERSIST,
		queryFn: async () => ({ favorite_albums: 3 })
	});
	await expect.poll(async () => (await entries()).length).toBeGreaterThan(0);

	setMusicBrainzSourceScope({ source_mode: 'mirror', source_id: 'mirror-a', generation: 7 });
	const session: StoredSession = {
		userId: ALICE.id,
		nowPlaying: {
			albumId: 'album-a',
			albumName: 'Album',
			artistName: 'Alice',
			coverUrl: null,
			sourceType: 'local',
			trackSourceId: 'track-a',
			trackName: "Alice's song"
		},
		queue: [],
		currentIndex: 0,
		progress: 12,
		shuffleEnabled: false,
		shuffleOrder: []
	};
	storeSessionData(session);
	await flushStoredQueue();
	expect(await queueOnDisk()).toBeDefined();
	localStorage.setItem(V3_KEY, JSON.stringify(session));
	for (const key of DEVICE_KEYS) localStorage.setItem(key, 'kept');
}

async function expectNothingOfAlice(): Promise<void> {
	expect(queryClient.getQueryCache().getAll()).toEqual([]);
	expect(await entries()).toEqual([]);
	expect(Object.keys(localStorage).sort()).toEqual([...DEVICE_KEYS].sort());
	expect(JSON.stringify({ ...localStorage })).not.toContain(ALICE.id);
	expect(restoreSessionData()).toBeNull();
	expect(getMusicBrainzSourceScope().userId).not.toBe(ALICE.id);
	expect(authStore.user?.id).not.toBe(ALICE.id);
	await expect.poll(async () => await queueOnDisk()).toBeUndefined();
}

beforeEach(async () => {
	localStorage.clear();
	await clearUserSessionState();
});

afterEach(() => localStorage.clear());

describe('signing in as another person on the same browser', () => {
	it('leaves nothing of the first person after a sign-out', async () => {
		await signInAlice();
		fakeApi({ 'POST /api/v3/auth/logout': undefined });

		await logout();
		authStore.setUser(BOB);

		await expectNothingOfAlice();
	});

	it('leaves nothing of the first person when the next session arrives without a sign-out', async () => {
		await signInAlice();

		// The start-up check: a different account than last time clears the old one.
		authStore.setUser(BOB);
		await clearUserSessionState({ clearAuth: false });

		await expectNothingOfAlice();
		expect(authStore.user?.id).toBe(BOB.id);
	});
});
