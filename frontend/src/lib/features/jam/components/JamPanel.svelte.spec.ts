import { page, userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { tick } from 'svelte';
import { get } from 'svelte/store';

import type { QueueItem } from '$lib/features/player/playback/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { queueMenuItems } from '$lib/features/player/state/queueMenu';
import { queueMenuExtra } from '$lib/features/player/state/queueMenuExtra.svelte';
import { startQueueSync } from '$lib/features/player/state/queueSync.svelte';
import { serverEvents } from '$lib/queries/events/dispatcher';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { JamQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { currentInvites, currentJam, declineJam } from '../queries/jam.svelte';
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
		members_steer: false,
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

const dana = { id: 4, user_id: 'dana', name: 'Dana', host: false, state: 'invited' as const };
const kim = { ...dana, id: 5, user_id: 'kim', name: 'Kim' };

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

describe('the Jam on screen', () => {
	const stops: (() => void)[] = [];

	beforeEach(() => {
		localStorage.clear();
		sessionStorage.clear();
	});

	/** Signs `id` in, and opens the Jam's drawer on the stream. */
	async function open(id: string): Promise<void> {
		authStore.setUser({
			id,
			display_name: id,
			role: 'user',
			email: null,
			avatar_url: null,
			username: id,
			username_display: id,
			providers: ['local']
		});
		serverEvents.start({ userId: id, isAdmin: false });
		stops.push(startQueueSync(playerStore), startJamFeed(id));
		muxEventStream.connect(id);
		await renderWithQuery(JamDrawer, {}, { client: queryClient });
		jamDrawer.open = true;
	}
	afterEach(() => {
		for (const stop of stops.splice(0)) stop();
		serverEvents.stop();
		muxEventStream.disconnect();
		toastStore.hide();
		authStore.clear();
	});

	it('lets a member see it, add and take back only their own, and keeps their queue', async () => {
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

		await open('sam');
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
		const along = panel.getByRole('checkbox', { name: 'Listen along' });
		await expect.element(along).not.toBeChecked();
		await expect
			.element(along)
			.toHaveAccessibleDescription('Play the Jam here, in time with Harvey.');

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

		// Asked once more, and the host takes it back: the message and the number go, with
		// nothing asked.
		say('jam_notice', { ...ask, event_id: 'third' });
		await expect.poll(() => get(toastStore)?.message).toBe(invited);
		expect(currentInvites()).toHaveLength(1);
		say('jam_notice', { ...ask, event_id: 'back', kind: 'out' });
		await expect.poll(() => get(toastStore)).toBeNull();
		expect(currentInvites()).toEqual([]);
		expect(api.calls(JAM)).toHaveLength(6);

		// Nothing of their own was touched.
		expect(playerStore.queue).toEqual([]);
		expect(localStorage.getItem(STORED)).toBe(stored);
		expect(api.calls('PUT /api/v3/me/play-queue')).toHaveLength(0);
	});

	it('lets the host let in, move, take out and clear, each with one call', async () => {
		const answers: (() => void)[] = [];
		const asked = () => new Promise<void>((resolve) => answers.push(resolve));
		const lists = { queue: [1, 2, 3, 4, 7, 5], waiting: [6] };
		const places = [
			() => change(8, lists),
			async () => {
				await asked();
				return change(9, { queue: [1, 2, 4, 3, 7, 5], waiting: [6] });
			},
			async () => {
				await asked();
				return change(10, { queue: [1, 2, 4, 7, 3, 5], waiting: [6] });
			}
		];
		const removes = [
			() => change(11, { queue: [1, 2, 4, 7, 3], waiting: [6] }),
			() => change(12, { queue: [1, 2], waiting: [6] })
		];
		const api = fakeApi({
			[JAM]: { jam: whole, invites: [] },
			'POST /api/v3/jam/songs/place': () => places.shift()!(),
			'DELETE /api/v3/jam/songs': () => removes.shift()!(),
			'GET /api/v3/me/play-queue': {
				tracks: [],
				position_ms: 0,
				changed_at: 0,
				changed_by: ''
			}
		});
		await open('harvey');

		const panel = page.getByRole('dialog', { name: "Harvey's Jam" });
		expect(panel.getByRole('checkbox', { name: 'Listen along' }).query()).toBeNull();
		const titles = () =>
			[...document.querySelectorAll<HTMLElement>('[data-display-pos]')]
				.sort((a, b) => Number(a.dataset.displayPos) - Number(b.dataset.displayPos))
				.map((row) => row.querySelector('.dn-queue-title')!.textContent!.trim());
		await panel.getByRole('button', { name: 'Let Theirs too in' }).click();
		await expect
			.poll(titles)
			.toEqual(['Played', 'Playing', 'Mine', 'Theirs', 'Theirs too', 'Hosted']);

		// A row moved stays where it was put while the server is told, also as it answers the
		// move before.
		const handle = panel.getByRole('button', { name: 'Drag to reorder', exact: true }).first();
		(handle.element() as HTMLElement).focus();
		await userEvent.keyboard('{ArrowDown}');
		await userEvent.keyboard('{ArrowDown}');
		const moved = ['Played', 'Playing', 'Theirs', 'Theirs too', 'Mine', 'Hosted'];
		await expect.poll(titles).toEqual(moved);
		await expect.poll(() => answers).toHaveLength(2);
		const key = JamQueryKeyFactory.mine('harvey');
		const revision = () => queryClient.getQueryData<RouteData<typeof JAM>>(key)?.jam?.revision;
		for (const [at, answer] of answers.entries()) {
			answer();
			await expect.poll(revision).toBe(9 + at);
			await tick();
			expect(titles()).toEqual(moved);
		}
		expect(api.calls('POST /api/v3/jam/songs/place').map((call) => call.body)).toEqual([
			{ song_ids: [7] },
			{ song_ids: [3], after: 4 },
			{ song_ids: [3], after: 7 }
		]);

		await panel.getByRole('button', { name: 'Remove Hosted', exact: true }).click();
		await expect.poll(titles).toEqual(moved.slice(0, 5));
		await panel.getByRole('button', { name: 'Clear' }).click();
		const sure = page.getByRole('dialog', { name: 'Clear 3 songs?' });
		await expect.element(sure.getByText('3 were added by others.')).toBeVisible();
		await sure.getByRole('button', { name: 'Clear' }).click();
		await expect.poll(titles).toEqual(['Played', 'Playing']);
		expect(api.calls('DELETE /api/v3/jam/songs').map((call) => call.body)).toEqual([
			{ song_ids: [5] },
			{ song_ids: [4, 7, 3] }
		]);

		// Somebody asked is in the list, and not still picked below it: also when the answer is
		// lost, and the next time the sheet opens.
		const replies = [
			() => {
				say('jam_changed', change(13, { people: [...whole.people!, dana] }));
				return apiError(502, 'BAD_GATEWAY');
			},
			() => change(14, { people: [...whole.people!, dana, kim] })
		];
		const users = [dana, kim].map(({ user_id: id, name }) => ({ id, display_name: name }));
		api.use({
			'GET /api/v3/users/directory': { users },
			'POST /api/v3/jam/invites': () => replies.shift()!()
		});
		const ask = panel.getByRole('button', { name: 'Invite people' });
		const sheet = page.getByRole('dialog', { name: 'People' });
		const send = sheet.getByRole('button', { name: 'Invite', exact: true });
		const times = (name: string) => sheet.getByText(name, { exact: true }).elements().length;
		const invite = async (name: string) => {
			await sheet.getByLabelText('Add people').fill(name);
			await sheet.getByRole('button', { name: `Add ${name}` }).click();
			await send.click();
		};
		await ask.click();
		await invite('Dana');
		await expect.element(sheet.getByText('invited', { exact: true })).toBeVisible();
		expect(times('Dana')).toBe(1);
		await expect.element(send).toBeDisabled();
		await invite('Kim');
		await expect.element(sheet).not.toBeInTheDocument();
		await ask.click();
		await expect.poll(() => [times('Dana'), times('Kim')]).toEqual([1, 1]);
		// One who turns it down is gone from the sheet, not picked again.
		say('jam_changed', change(15, { people: [...whole.people!, dana] }));
		await expect.poll(() => [times('Dana'), times('Kim')]).toEqual([1, 0]);
		await sheet.getByRole('button', { name: 'Close' }).first().click();

		// Playing in an app shows the refresh hint under status; pausing hides it.
		const appLine = { ...whole.playing, player: 'app:0123456789abcdef', is_playing: true };
		say('jam_changed', change(16, { playing: appLine }));
		const hint = panel.getByText('Open the playlist there again to hear new songs.');
		await expect.element(panel.getByRole('status')).toHaveTextContent('Playing in your app');
		await expect.element(hint).toBeVisible();
		say('jam_changed', change(17, { playing: { ...appLine, is_playing: false } }));
		await expect.element(panel.getByRole('status')).toHaveTextContent('Paused');
		expect(hint.query()).toBeNull();
		expect(api.calls(JAM)).toHaveLength(1);
	});
});
