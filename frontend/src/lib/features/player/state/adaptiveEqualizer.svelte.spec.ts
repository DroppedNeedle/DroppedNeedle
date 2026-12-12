import { expect, it, onTestFinished, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { PlaybackSource } from '../playback/types';
import AdaptiveEqualizerTestHarness from './AdaptiveEqualizerTestHarness.svelte';
import { eqStore } from './eq.svelte';
import { playerStore } from './player.svelte';

it('holds the curve through resolve retries and clears it after an unmatched track or sign-out', async () => {
	const endpoint = 'POST /api/v3/me/equalizer-presets/resolve';
	type Matches = RouteData<typeof endpoint>;
	const result = (id: string, gain: number): Matches => [
		{
			requested_track_id: id,
			track_id: id,
			album_id: 'album',
			genres: [],
			matched_target: { scope: 'default' },
			preset: { id: 'preset', name: 'Test', gains_db: Array(10).fill(gain) }
		}
	];
	const next = Promise.withResolvers<Matches>();
	let nextAttempts = 0;
	const transport = fakeApi({
		[endpoint]: ({ body }) => {
			const [id] = (body as { track_ids: string[] }).track_ids;
			if (id === 'first') return result(id, 2);
			if (id === 'offline') return apiError(503, 'UNAVAILABLE', 'Try again');
			if (id === 'unmatched') return [];
			if (nextAttempts++ === 0) return apiError(503, 'UNAVAILABLE', 'Try again');
			return next.promise;
		}
	});
	const source: PlaybackSource = {
		type: 'local',
		load: vi.fn(),
		play: vi.fn(),
		pause: vi.fn(),
		seekTo: vi.fn(),
		setVolume: vi.fn(),
		getCurrentTime: () => 0,
		getDuration: () => 100,
		destroy: vi.fn(),
		onStateChange: vi.fn(),
		onReady: vi.fn(),
		onError: vi.fn(),
		onProgress: vi.fn()
	};
	function select(id: string) {
		playerStore.playAlbum(source, {
			albumId: 'album',
			albumName: 'Album',
			artistName: 'Artist',
			coverUrl: null,
			sourceType: 'local',
			trackSourceId: id,
			trackName: id
		});
	}
	authStore.setUser(
		toAuthUser({
			id: 'listener',
			username: 'listener',
			username_display: 'Listener',
			display_name: 'Listener',
			role: 'user',
			email: null,
			avatar_url: null
		})
	);
	if (!eqStore.enabled) eqStore.toggleEq();
	eqStore.setAdaptive(true);
	onTestFinished(() => {
		next.resolve([]);
		authStore.clear();
		eqStore.setAdaptive(false);
		if (eqStore.enabled) eqStore.toggleEq();
		playerStore.stop();
	});
	await renderWithQuery(AdaptiveEqualizerTestHarness, {});
	select('first');
	await expect.poll(() => eqStore.appliedGains[0]).toBe(2);
	select('next');
	await expect.poll(() => transport.calls(endpoint).length, { timeout: 3000 }).toBe(3);
	expect(eqStore.appliedGains[0]).toBe(2);
	next.resolve(result('next', 4));
	await expect.poll(() => eqStore.appliedGains[0]).toBe(4);
	select('offline');
	await expect.poll(() => eqStore.appliedGains[0], { timeout: 5500 }).toBe(0);
	expect(eqStore.adaptiveName).toBeNull();
	select('first');
	await expect.poll(() => eqStore.appliedGains[0]).toBe(2);
	select('unmatched');
	await expect.poll(() => eqStore.appliedGains[0]).toBe(0);
	select('first');
	await expect.poll(() => eqStore.appliedGains[0]).toBe(2);
	authStore.clear();
	await expect.poll(() => eqStore.appliedGains[0]).toBe(0);
});
