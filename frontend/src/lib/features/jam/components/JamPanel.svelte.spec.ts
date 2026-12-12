import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

import type { QueueItem } from '$lib/features/player/playback/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { queueMenuItems } from '$lib/features/player/state/queueMenu';
import { queueMenuExtra } from '$lib/features/player/state/queueMenuExtra.svelte';
import { startQueueSync } from '$lib/features/player/state/queueSync.svelte';
import { serverEvents } from '$lib/queries/events/dispatcher';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { currentJam, declineJam } from '../queries/jam.svelte';
import type { JamChanged, JamSong } from '../state/copy';
import { jamDrawer } from '../state/jamDrawer.svelte';
import { startJamFeed } from '../state/jamFeed.svelte';
import JamDrawer from './JamDrawer.svelte';

const STORED = 'droppedneedle_player_session_v3';
const JAM = 'GET /api/v3/jam';

// The one stream to the server, in the spec's hands.
const { stream } = vi.hoisted(() => ({ stream: new EventTarget() }));
vi.mock('$lib/api/channels', async (original) => ({
	...(await original<typeof import('$lib/api/channels')>()),
	openEventStream: () => Object.assign(stream, { readyState: 1, CLOSED: 2, close: () => {} })
}));
const say = (event: string, data: unknown, lastEventId = '') =>
	stream.dispatchEvent(new MessageEvent(event, { data: JSON.stringify(data), lastEventId }));

const song = (id: number, title: string, added_by?: number): JamSong => ({
	id,
	added_by,
	track: {
		id: `track-${id}`,
		title,
		artist_name: 'Artist',
		album_id: 'album',
		album_title: 'Album',
		disc_number: 1,
		track_number: id,
		duration_seconds: 200,
		format: 'flac'
	}
});

/** A change as the server words it: Harvey hosts, Sam and Alex are in. */
const change = (revision: number, what: Partial<JamChanged> = {}): JamChanged => {
	const now = Date.now();
	return {
		id: 'J',
		revision,
		now_ms: now,
		expires_at: now + 8 * 3_600_000,
		name: "Harvey's Jam",
		songs_wait: true,
		playing: { player: 'page', song_id: 2, position_ms: 0, at_ms: now, is_playing: true },
		songs: [],
		...what
	};
};

const whole = change(7, {
	people: [
		{ id: 1, user_id: 'harvey', name: 'Harvey', host: true, state: 'joined' },
		{ id: 2, user_id: 'sam', name: 'Sam', host: false, state: 'joined' },
		{ id: 3, user_id: 'alex', name: 'Alex', host: false, state: 'joined' }
	],
	queue: [1, 2, 3, 4, 5],
	waiting: [6, 7],
	songs: [
		song(1, 'Played', 2),
		song(2, 'Playing', 2),
		song(3, 'Mine', 2),
		song(4, 'Theirs', 3),
		song(5, 'Hosted'),
		song(6, 'Mine too', 2),
		song(7, 'Theirs too', 3)
	]
});

const own: QueueItem = {
	trackSourceId: 'own',
	trackName: 'Own',
	artistName: 'Artist',
	trackNumber: 1,
	albumId: 'album',
	albumName: 'Album',
	coverUrl: null,
	sourceType: 'local'
};

describe('a member in a Jam', () => {
	const stops: (() => void)[] = [];

	beforeEach(() => {
		localStorage.clear();
		sessionStorage.clear();
		authStore.setUser({
			id: 'sam',
			display_name: 'Sam',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'sam',
			username_display: 'Sam',
			providers: ['local']
		});
	});
	afterEach(() => {
		for (const stop of stops.splice(0)) stop();
		serverEvents.stop();
		muxEventStream.disconnect();
		toastStore.hide();
		authStore.clear();
	});

	it('sees it, adds to it and takes back only their own, and keeps their own queue', async () => {
		let held: RouteData<typeof JAM> = { jam: whole, invites: [] };
		let onItsWay = Promise.resolve();
		const api = fakeApi({
			[JAM]: async () => {
				const answer = held;
				await onItsWay;
				return answer;
			},
			'POST /api/v3/jam/songs': () =>
				change(8, { queue: whole.queue, waiting: [6, 7, 8], songs: [song(8, 'New', 2)] }),
			'DELETE /api/v3/jam/songs': () => change(10, { queue: [1, 2, 4, 5, 8], waiting: [6, 7] }),
			'DELETE /api/v3/jam/invites/{jam_id}': undefined
		});
		const session = { userId: 'sam', nowPlaying: own, queue: [own], currentIndex: 0, progress: 12 };
		const stored = JSON.stringify(session);
		localStorage.setItem(STORED, stored);

		serverEvents.start({ userId: 'sam', isAdmin: false });
		stops.push(startQueueSync(playerStore), startJamFeed('sam'));
		muxEventStream.connect('sam');
		await renderWithQuery(JamDrawer, {}, { client: queryClient });
		jamDrawer.open = true;
		// Started over, it goes on from the copy the page holds.
		await expect.poll(() => jamDrawer.open && currentJam()).toBeTruthy();
		stops.pop()!();
		expect(queueMenuExtra.item).toBeNull();
		stops.push(startJamFeed('sam'));
		expect(queueMenuExtra.item?.label).toBe('Add to Jam');
		jamDrawer.open = true;

		// The rows play nothing and don't move. Only what they asked for themselves can go,
		// and not once it plays; what others wait for is not theirs to see.
		const panel = page.getByRole('dialog', { name: "Harvey's Jam" });
		const row = (title: string) => panel.getByText(title, { exact: true });
		const rows = panel.getByRole('group', { name: "Harvey's Jam" });
		await expect.element(row('Hosted')).toBeVisible();
		const buttons = () =>
			rows
				.getByRole('button')
				.elements()
				.map((one) => one.ariaLabel);
		expect(buttons()).toEqual(['Remove Mine']);
		await expect
			.element(panel.getByRole('region', { name: '1 song waiting' }))
			.toHaveTextContent(/^Waiting for Harvey1\s*Mine too/);
		expect(row('Theirs too').query()).toBeNull();

		// A song is added from a library menu. The answer alone shows it.
		const menu = queueMenuItems(() => [own], { library: true });
		menu.find((item) => item.label === 'Add to Jam')!.onclick!();
		await expect.element(row('New')).toBeVisible();
		expect(get(toastStore)?.message).toBe("Waiting for Harvey's OK");
		expect(api.calls('POST /api/v3/jam/songs')[0].body).toEqual({
			track_ids: ['own'],
			next: false
		});

		// The host lets it in; the message alone moves it. Then they take one back.
		say('jam_changed', change(9, { queue: [1, 2, 3, 4, 5, 8], waiting: [6, 7] }));
		await expect.poll(buttons).toEqual(['Remove Mine', 'Remove New']);
		await rows.getByRole('button', { name: 'Remove Mine' }).click();
		await expect.poll(buttons).toEqual(['Remove New']);
		expect(api.calls('DELETE /api/v3/jam/songs')[0].body).toEqual({ song_ids: [3] });
		expect(api.calls(JAM)).toHaveLength(1);

		// The stream dies without a sign, so the song on screen is over and nothing says what
		// came after it. The panel asks, and shows it.
		const { playing } = whole;
		say('jam_changed', change(11, { playing: { ...playing, at_ms: Date.now() - 206_000 } }));
		const lists = { queue: [1, 2, 4, 5, 8], waiting: [6, 7] };
		const songs = [...whole.songs, song(8, 'New', 2)];
		const later = change(12, { people: whole.people, ...lists, songs });
		held = { jam: { ...later, playing: { ...later.playing, song_id: 4 } }, invites: [] };
		const now = () => document.querySelector('.dn-queue-row--current .dn-queue-title')?.textContent;
		await expect.poll(() => now()?.trim(), { timeout: 4000 }).toBe('Theirs');
		expect(api.calls(JAM)).toHaveLength(2);

		// The host takes them out: it all goes, said once, whatever the stream repeats.
		const toasts: string[] = [];
		stops.push(toastStore.subscribe((toast) => toast && toasts.push(toast.message)));
		toasts.length = 0;
		const out = { event_id: 'e', kind: 'out', jam_id: 'J', name: "Harvey's Jam", host_name: 'H' };
		say('jam_notice', out);
		say('jam_notice', out);
		await expect.element(panel).not.toBeInTheDocument();
		expect(toasts).toEqual(["You're no longer in Harvey's Jam"]);
		expect(queueMenuItems(() => [own], { library: true }).map((item) => item.label)).toEqual([
			'Add to Queue',
			'Play Next'
		]);

		expect(api.calls(JAM)).toHaveLength(2);

		// Asked back, twice. Each time is said, also when a read was out already, and once,
		// whatever the stream repeats.
		held = { invites: [] };
		toasts.length = 0;
		const ask = { ...out, kind: 'invited', host_name: 'Harvey' };
		const invited = "Harvey invited you to Harvey's Jam";
		let arrive = () => {};
		onItsWay = new Promise((resolve) => (arrive = resolve));
		say('jam_notice', { ...ask, event_id: 'first' });
		await expect.poll(() => api.calls(JAM)).toHaveLength(3);
		held = { invites: [{ jam_id: 'J', name: "Harvey's Jam", host_name: 'Harvey' }] };
		say('jam_notice', { ...ask, event_id: 'first' });
		arrive();
		await expect.poll(() => toasts).toEqual([invited]);
		say('jam_notice', { ...ask, event_id: 'again' });
		await expect.poll(() => toasts).toEqual([invited, invited]);
		expect(api.calls(JAM)).toHaveLength(5);
		// What the stream repeats as it opens was there to be read before, and asks nothing.
		say('stream.hello', { epoch: 'e', seq: 9 });
		say('jam_changed', change(13), '9');
		say('jam_notice', { ...ask, event_id: 'again' }, '9');
		// Turned down another way, the message goes with it.
		await declineJam('J');
		await expect.poll(() => get(toastStore)).toBeNull();
		expect(api.calls(JAM)).toHaveLength(5);

		// Nothing of their own was touched.
		expect(playerStore.queue).toEqual([]);
		expect(localStorage.getItem(STORED)).toBe(stored);
		expect(api.calls('PUT /api/v3/me/play-queue')).toHaveLength(0);
	});
});
