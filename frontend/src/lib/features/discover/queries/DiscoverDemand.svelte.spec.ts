import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushSync } from 'svelte';

import {
	getMusicBrainzSourceScope,
	resetMusicBrainzSourceScope,
	setMusicBrainzSourceScope
} from '$lib/queries/musicbrainz/sourceScope.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { mountQueryHook } from '$lib/test/render';
import { recordDiscoverActivity, useDiscoverActivity } from './DiscoverDemand.svelte';

type ActivityAnswer = RouteData<'POST /api/v3/discover/activity'>;

let visibility: DocumentVisibilityState;
let intersection: ((entries: { isIntersecting: boolean }[]) => void) | undefined;
const RealIntersectionObserver = globalThis.IntersectionObserver;

beforeEach(() => {
	localStorage.clear();
	resetMusicBrainzSourceScope();
	signInAs('user', { id: 'user-a' });
	setMusicBrainzSourceScope(
		{ source_mode: 'brainzmash', source_id: 'source-a', generation: 1 },
		'user-a'
	);
	visibility = 'visible';
	intersection = undefined;
	vi.spyOn(document, 'visibilityState', 'get').mockImplementation(() => visibility);
	globalThis.IntersectionObserver = class {
		constructor(callback: typeof intersection) {
			intersection = callback;
		}
		observe() {}
		disconnect() {}
	} as unknown as typeof IntersectionObserver;
});

afterEach(() => {
	globalThis.IntersectionObserver = RealIntersectionObserver;
	vi.restoreAllMocks();
});

describe('visible discovery demand', () => {
	it('records Home entry without a data GET and revalidates source on focus', async () => {
		const api = fakeApi({
			'POST /api/v3/discover/activity': {
				source_mode: 'brainzmash',
				source_id: 'source-b',
				generation: 2
			} as ActivityAnswer
		});

		await mountQueryHook(() => useDiscoverActivity(() => ({ feature: 'home' })));
		flushSync();

		await vi.waitFor(() =>
			expect(getMusicBrainzSourceScope()).toEqual({
				userId: 'user-a',
				sourceMode: 'brainzmash',
				sourceId: 'source-b',
				generation: 2
			})
		);
		expect(api.calls('POST /api/v3/discover/activity')).toHaveLength(1);

		window.dispatchEvent(new Event('focus'));
		await vi.waitFor(() => expect(api.calls('POST /api/v3/discover/activity')).toHaveLength(2));
		expect(api.calls('POST /api/v3/discover/activity')[1]?.body).toEqual({ feature: 'home' });
	});

	it('does not record a hidden or offscreen artist section, then records its selected provider on entry', async () => {
		visibility = 'hidden';
		const api = fakeApi({
			'POST /api/v3/discover/activity': {
				source_mode: 'brainzmash',
				source_id: 'source-b',
				generation: 2
			} as ActivityAnswer
		});
		const element = document.createElement('section');

		await mountQueryHook(() =>
			useDiscoverActivity(
				() => ({
					feature: 'artist',
					artist_mbid: 'artist-a',
					section: 'top_songs',
					provider: 'listenbrainz'
				}),
				() => element
			)
		);
		flushSync();
		intersection?.([{ isIntersecting: true }]);
		expect(api.calls('POST /api/v3/discover/activity')).toHaveLength(0);

		visibility = 'visible';
		document.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(api.calls('POST /api/v3/discover/activity')).toHaveLength(1));
		expect(api.calls('POST /api/v3/discover/activity')[0]?.body).toEqual({
			feature: 'artist',
			artist_mbid: 'artist-a',
			section: 'top_songs',
			provider: 'listenbrainz'
		});
	});

	it('does not restore a late source response after an account switch', async () => {
		const pending = Promise.withResolvers<ActivityAnswer>();
		const api = fakeApi({
			'POST /api/v3/discover/activity': () => pending.promise
		});

		const recording = recordDiscoverActivity({ feature: 'queue' });
		await vi.waitFor(() => expect(api.calls('POST /api/v3/discover/activity')).toHaveLength(1));

		signInAs('user', { id: 'user-b' });
		setMusicBrainzSourceScope(
			{ source_mode: 'community', source_id: 'source-user-b', generation: 9 },
			'user-b'
		);
		pending.resolve({
			source_mode: 'brainzmash',
			source_id: 'source-a',
			generation: 1
		} as ActivityAnswer);
		await recording;

		expect(getMusicBrainzSourceScope()).toEqual({
			userId: 'user-b',
			sourceMode: 'community',
			sourceId: 'source-user-b',
			generation: 9
		});
	});

	it('does not revive an earlier source generation after a newer source was observed', async () => {
		const pending = Promise.withResolvers<ActivityAnswer>();
		const api = fakeApi({
			'POST /api/v3/discover/activity': () => pending.promise
		});

		const recording = recordDiscoverActivity({ feature: 'queue' });
		await vi.waitFor(() => expect(api.calls('POST /api/v3/discover/activity')).toHaveLength(1));

		setMusicBrainzSourceScope(
			{ source_mode: 'brainzmash', source_id: 'source-c', generation: 3 },
			'user-a'
		);
		pending.resolve({
			source_mode: 'brainzmash',
			source_id: 'source-b',
			generation: 2
		} as ActivityAnswer);
		await recording;

		expect(getMusicBrainzSourceScope()).toEqual({
			userId: 'user-a',
			sourceMode: 'brainzmash',
			sourceId: 'source-c',
			generation: 3
		});
	});
});
