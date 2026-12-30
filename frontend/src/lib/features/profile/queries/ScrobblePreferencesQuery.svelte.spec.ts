import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
	createUpdateScrobblePreferencesMutation,
	getScrobblePreferencesQueryOptions
} from '$lib/features/profile/queries/scrobble-preferences.svelte';
import { ScrobblePreferencesQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient } from '$lib/queries/QueryClient';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';

type PrefsWire = RouteData<'GET /api/v3/me/scrobble-preferences'>;

const UPDATED_PREFS = {
	scrobble_to_lastfm: true,
	scrobble_to_listenbrainz: false,
	navidrome_handles_external_scrobbles: true,
	now_playing_visibility: 'full',
	auto_request_personal_mix: false,
	auto_request_state: 'none'
} as unknown as PrefsWire;

beforeEach(() => {
	queryClient.clear();
	signInAs('user', { id: 'userA' });
});

afterEach(() => {
	vi.restoreAllMocks();
});

describe('getScrobblePreferencesQuery', () => {
	it('reuses one session bootstrap fetch across ordinary navigation', async () => {
		const api = fakeApi({
			'GET /api/v3/me/scrobble-preferences': {
				scrobble_to_lastfm: false,
				scrobble_to_listenbrainz: false
			} as unknown as PrefsWire
		});

		const options = getScrobblePreferencesQueryOptions('userA');
		await queryClient.ensureQueryData(options);
		const cachedStart = performance.now();
		for (let transition = 0; transition < 10; transition += 1) {
			await queryClient.ensureQueryData(options);
		}
		const cachedDuration = performance.now() - cachedStart;

		expect(api.calls('GET /api/v3/me/scrobble-preferences')).toHaveLength(1);
		expect(cachedDuration).toBeLessThan(400);
		expect(options.gcTime).toBe(Infinity);
	});
});

describe('update scrobble preferences', () => {
	it('lands a saved change only under the user who made it', async () => {
		for (const switched of [false, true]) {
			queryClient.clear();
			signInAs('user', { id: 'userA' });
			const gate = Promise.withResolvers<PrefsWire>();
			const api = fakeApi({
				'PUT /api/v3/me/scrobble-preferences': () => gate.promise
			});
			const mounted = await mountQueryHook(() => createUpdateScrobblePreferencesMutation(), {
				client: queryClient
			});

			const pending = mounted.result.mutateAsync({ scrobble_to_lastfm: true });
			await vi.waitFor(() =>
				expect(api.calls('PUT /api/v3/me/scrobble-preferences')).toHaveLength(1)
			);

			// A delayed answer after an account switch is dropped.
			if (switched) signInAs('user', { id: 'userB' });
			gate.resolve(UPDATED_PREFS);
			await pending;

			const saved = queryClient.getQueryData(ScrobblePreferencesQueryKeyFactory.get('userA'));
			if (switched) expect(saved).toBeUndefined();
			else expect(saved).toMatchObject({ scrobble_to_lastfm: true });
			expect(
				queryClient.getQueryData(ScrobblePreferencesQueryKeyFactory.get('userB'))
			).toBeUndefined();
			mounted.unmount();
		}
	});
});
