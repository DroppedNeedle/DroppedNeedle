import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import { get } from 'svelte/store';

import { YOUTUBE_PLAYER_ELEMENT_ID } from '$lib/constants';
import { setAudioDecks } from '$lib/features/player/playback/audioElement';
import type { PlayQueue } from '$lib/features/player/playback/playbackGateway';
import type { QueueItem } from '$lib/features/player/playback/types';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, textReply, type FakeApi } from '$lib/test/api';
import { fakeDeck, type FakeDeck } from '$lib/test/audio';
import {
	forgetAsAnotherTab,
	queueOnDisk,
	readStored,
	storeAsAnotherTab
} from '$lib/test/storedSession';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import { nowPlayingReporter } from './nowPlayingReporter.svelte';
import { playerStore } from './player.svelte';
import { followSavedQueue, startQueueSync } from './queueSync.svelte';
import { radioSession } from './radioSession.svelte';
import { repeat } from './repeat.svelte';
import { restoreOwnQueue } from './restoreSession';
import type { SharedQueue } from './sharedQueue.svelte';
import { skipByRating } from './skipByRating.svelte';
import {
	POSITION_KEY,
	V3_KEY,
	flushStoredQueue,
	getStoredSession,
	type StoredSession
} from './storedSession';

const GET_QUEUE = 'GET /api/v3/me/play-queue';
const PUT_QUEUE = 'PUT /api/v3/me/play-queue';
const LOOKUP = 'POST /api/v3/ratings/lookup';

const song = (id: string, extra: Partial<QueueItem> = {}): QueueItem => ({
	trackSourceId: id,
	trackName: id,
	artistName: 'Artist',
	trackNumber: 1,
	albumId: 'album',
	albumName: 'Album',
	coverUrl: null,
	sourceType: 'local',
	format: 'mp3',
	duration: 200,
	availableSources: ['local'],
	sourceIds: { local: id },
	...extra
});
const songs = (...ids: string[]) => ids.map((id) => song(id));

const OWN = songs('own-1', 'own-2', 'own-3');

/** An app's saved queue, newer than anything this tab saved. */
const fromAnApp = (...ids: string[]): PlayQueue => ({
	tracks: ids.map((id) => ({
		id,
		title: id,
		artist_name: 'Artist',
		album_id: 'album',
		album_title: 'Album',
		disc_number: 1,
		track_number: 1,
		format: 'mp3'
	})),
	current_index: 0,
	position_ms: 9000,
	changed_at: 9_000_000,
	changed_by: 'Some App'
});

function keeper(answers: Partial<SharedQueue> = {}): SharedQueue {
	return {
		name: 'Shared',
		Panel: () => ({}),
		line: 'Shared',
		count: 0,
		upcoming: null,
		locked: null,
		playLocked: null,
		takesNext: true,
		passes: () => 0,
		elsewhere: false,
		play: vi.fn(() => true),
		add: vi.fn(),
		resume: () => false,
		close: () => false,
		...answers
	};
}

describe('a queue the player plays and does not own', () => {
	let server: FakeApi;
	let saved: PlayQueue;
	let away: boolean;
	let broken: string[];
	let loads: string[];
	let decks: FakeDeck[];
	let stopSync: () => void;
	let streamOpens: () => void;

	const stored = () => getStoredSession('user-1');
	const snapshot = () => JSON.stringify(stored());
	const storedIds = () => stored()?.queue.map((s) => s.trackSourceId) ?? [];
	const idsOf = (session: StoredSession | null) => session?.queue.map((s) => s.trackSourceId) ?? [];
	const puts = () => server.calls(PUT_QUEUE).map((call) => call.body);
	const queued = () => playerStore.queue.map((s) => s.trackSourceId);
	const shown = () => playerStore.nowPlaying?.trackName;
	const isNow = (id: string, state = 'playing') =>
		expect.poll(() => [shown(), playerStore.playbackState], { timeout: 4000 }).toEqual([id, state]);
	// The deck of the song shown, not one that fades out after a skip.
	const sounding = () => decks.find((deck) => deck.element.src.endsWith(`/${shown()}`))!;

	async function setHidden(hidden: boolean): Promise<void> {
		const value = hidden ? 'hidden' : 'visible';
		Object.defineProperty(document, 'visibilityState', { value, configurable: true });
		document.dispatchEvent(new Event('visibilitychange'));
		await new Promise((resolve) => setTimeout(resolve, 10));
	}

	/** Their own second song, 42 seconds in. */
	async function playOwn(): Promise<void> {
		playerStore.playQueue(OWN, 1);
		await isNow('own-2');
		sounding().at(42);
	}

	beforeEach(async () => {
		// Playback starts from a person's click; the audio engine waits for one.
		const button = document.createElement('button');
		button.textContent = 'play';
		document.body.append(button);
		await userEvent.click(button);
		button.remove();
		localStorage.clear();
		queryClient.clear();
		authStore.setUser({
			id: 'user-1',
			display_name: 'Someone',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'someone',
			username_display: 'Someone',
			providers: ['local']
		});
		saved = { ...fromAnApp(), changed_at: 0 };
		away = false;
		broken = [];
		let landed = 1000;
		server = fakeApi({
			[GET_QUEUE]: () => saved,
			[PUT_QUEUE]: () => ({ changed_at: ++landed }),
			'GET /api/v3/library/tracks/{id}/loudness': {
				track_gain_db: null,
				track_peak: null,
				album_gain_db: null,
				album_peak: null
			},
			'HEAD /api/v3/stream/{source}/{*key}': () =>
				away ? textReply(502, 'Bad Gateway') : undefined,
			'GET /api/v3/version': () =>
				away
					? textReply(502, 'Bad Gateway')
					: { version: 'v3.1.0', build_date: null, channel: 'stable' }
		});
		loads = [];
		const load = (url: string) => (away || broken.some((id) => url.endsWith(id)) ? 2 : null);
		decks = [fakeDeck(load, loads), fakeDeck(load, loads)];
		setAudioDecks(decks.map((deck) => deck.element));
		const onConnect = vi.spyOn(muxEventStream, 'onConnect');
		stopSync = startQueueSync(playerStore);
		streamOpens = () => onConnect.mock.calls.forEach(([listener]) => listener(true));
	});

	afterEach(async () => {
		Reflect.deleteProperty(document, 'visibilityState');
		skipByRating.turnOff();
		while (repeat.mode !== 'off') repeat.cycle();
		await clearUserSessionState();
		stopSync();
		toastStore.hide();
		vi.restoreAllMocks();
		await expect.poll(async () => await queueOnDisk()).toBeUndefined();
	});

	it('leaves their own queue stored as it was, whatever the shared one does', async () => {
		await playOwn();
		server.use({ [PUT_QUEUE]: textReply(502, 'Bad Gateway') });
		const player = playerStore.share(keeper());
		player.list([...playerStore.queue.slice(1), ...songs('in-1', 'in-2')], 0);

		// The spot of this second goes out once, though it fails, and the song plays on.
		await expect
			.poll(puts)
			.toEqual([{ track_ids: ['own-1', 'own-2', 'own-3'], current_index: 1, position_ms: 42_000 }]);
		expect(loads).toEqual(['/api/v3/stream/local/own-2']);
		await flushStoredQueue();
		const before = (await readStored('user-1'))!;
		const pointer = localStorage.getItem(POSITION_KEY);
		const queueRecord = await queueOnDisk();
		expect(before).toMatchObject({ currentIndex: 1, progress: 42 });
		const untouched = async () => {
			await flushStoredQueue();
			expect(await readStored('user-1')).toEqual(before);
			expect(localStorage.getItem(POSITION_KEY)).toBe(pointer);
			expect(await queueOnDisk()).toEqual(queueRecord);
			expect(puts()).toHaveLength(1);
		};

		// The list changes, a song ends, then one is chosen, sought in and paused.
		player.list([...playerStore.queue, ...songs('in-3')], 0);
		sounding().end();
		await isNow('own-3');
		playerStore.nextTrack();
		await isNow('in-1');
		playerStore.seekTo(90);
		playerStore.pause();
		await setHidden(true);
		await setHidden(false);
		await untouched();

		// The server goes out of reach and comes back.
		away = true;
		playerStore.nextTrack();
		await expect.poll(() => playerStore.serverNote).toBe('Waiting for the server');
		await untouched();
		away = false;
		window.dispatchEvent(new Event('online'));
		await isNow('in-2');

		// Three songs in a row fail: it stops on the third, and Play tries that one again.
		broken = ['bad-1', 'bad-2', 'bad-3'];
		player.play(songs('bad-1', 'bad-2', 'bad-3', 'good', 'last'), 0);
		await isNow('bad-1', 'error');
		playerStore.nextTrack();
		await isNow('bad-2', 'error');
		playerStore.nextTrack();
		await isNow('bad-3', 'error');
		expect(get(toastStore)?.message).toMatch(/^Stopped/);
		expect(queued()).toHaveLength(5);
		broken = [];
		playerStore.play();
		await isNow('bad-3');

		// The last song ends: the player waits on it, and a pause there is a pause.
		playerStore.nextTrack();
		await isNow('good');
		playerStore.nextTrack();
		await isNow('last');
		sounding().end();
		await isNow('last', 'ended');
		expect(queued()).toHaveLength(5);
		playerStore.pause();
		await isNow('last', 'paused');
		playerStore.removeFromQueue(0);
		playerStore.stop();
		expect(playerStore.isPlayerVisible).toBe(false);
		await untouched();

		// Let go, their own queue is back where it was, paused.
		player.letGo('left');
		await restoreOwnQueue(false);
		await isNow('own-2', 'paused');
		expect([queued(), playerStore.currentIndex]).toEqual([['own-1', 'own-2', 'own-3'], 1]);
		expect(playerStore.progress).toBe(42);
		await untouched();

		// Every call from a keeper that let go does nothing, also once another has the player.
		player.play(songs('late'), 0);
		playerStore.share(keeper()).show(songs('other'), 0, 5);
		player.letGo('left');
		expect([shown(), playerStore.progress]).toEqual(['other', 5]);
		await untouched();
	});

	it('lets go without touching what is stored, wherever the player was', async () => {
		// Nothing stored: the player closes, and stays closed.
		let player = playerStore.share(keeper());
		player.play(songs('in-1'), 0);
		await isNow('in-1');
		player.letGo('left');
		saved = fromAnApp('app-1');
		await restoreOwnQueue(false);
		expect([shown(), stored(), puts()]).toEqual([undefined, null, []]);
		saved = { ...fromAnApp(), changed_at: 0 };

		// Taken before the page brought their own queue back.
		await playOwn();
		await flushStoredQueue();
		const beforeSession = (await readStored('user-1'))!;
		const before = JSON.stringify(beforeSession);
		await clearUserSessionState({ clearAuth: false });
		await storeAsAnotherTab(beforeSession);
		player = playerStore.share(keeper());
		expect(await readStored('user-1')).toEqual(beforeSession);

		// Let go while a song of the shared queue loads: what that load does last stores nothing.
		player.play(songs('in-1', 'in-2'), 0);
		await isNow('in-1');
		playerStore.nextTrack();
		player.letGo('left');
		await new Promise((resolve) => setTimeout(resolve, 20));
		expect(JSON.stringify(await readStored('user-1'))).toBe(before);

		// Paused here with an old queue, while another tab stored a newer one.
		await restoreOwnQueue(false);
		await isNow('own-2', 'paused');
		const newer = JSON.parse(before.replaceAll('own-', 'newer-')) as StoredSession;
		await storeAsAnotherTab(newer);
		const sent = puts().length;
		player = playerStore.share(keeper());
		player.show(songs('in-1'), 0, 5);
		expect([await readStored('user-1'), puts().length]).toEqual([newer, sent]);
		player.letGo('left');
		await restoreOwnQueue(false);
		await isNow('newer-2', 'paused');

		// Or that tab closes its player, before or after, so only this one still has a queue.
		playerStore.toggleShuffle();
		await flushStoredQueue();
		for (const taken of [false, true]) {
			if (!taken) {
				await forgetAsAnotherTab();
				await expect.poll(async () => await queueOnDisk()).toBeUndefined();
			}
			player = playerStore.share(keeper());
			player.show(songs('in-1'), 0, 5);
			if (taken) {
				await forgetAsAnotherTab();
				await expect.poll(async () => await queueOnDisk()).toBeUndefined();
			}
			player.letGo('left');
			await restoreOwnQueue(false);
			await isNow('newer-2', 'paused');
			expect([queued(), playerStore.shuffleEnabled]).toEqual([
				['newer-1', 'newer-2', 'newer-3'],
				true
			]);
		}
		// Only the press on Shuffle was sent.
		expect(puts()).toHaveLength(sent + 1);
	});

	it('leaves the queue that came back to itself while a shared song still loads', async () => {
		let answer = () => {};
		const asked = new Promise<void>((resolve) => (answer = resolve));
		playerStore.playQueue(songs('o-1', 'o-2', 'o-3', 'o-4', 'o-5', 'o-6'), 4);
		await isNow('o-5');
		const player = playerStore.share(keeper());
		player.play(songs('in-1', 'in-2'), 0);
		await isNow('in-1');
		server.use({
			'GET /api/v3/library/tracks/{id}/loudness': async () => {
				await asked;
				return { track_gain_db: null, track_peak: null, album_gain_db: null, album_peak: null };
			}
		});
		playerStore.nextTrack();
		await expect.poll(shown).toBe('in-2');
		const before = await readStored('user-1');
		player.letGo('left');
		await restoreOwnQueue(false);
		answer();
		await isNow('o-5', 'paused');
		await new Promise((resolve) => setTimeout(resolve, 20));
		expect([queued().length, await readStored('user-1')]).toEqual([6, before]);
	});

	it('brings back a queue with a video playing in it, whole and paused', async () => {
		const videos: string[] = [];
		class Player {
			constructor(_: string, { videoId }: { videoId: string }) {
				videos.push(videoId);
			}
			destroy() {}
		}
		vi.stubGlobal('YT', { Player });
		const mount = document.createElement('div');
		mount.id = YOUTUBE_PLAYER_ELEMENT_ID;
		document.body.append(mount);
		const video = song('vid', { sourceType: 'youtube', availableSources: [], sourceIds: {} });
		playerStore.playQueue([song('own-1'), video, song('own-3')], 1);
		await expect.poll(() => videos).toEqual(['vid']);
		await flushStoredQueue();
		const before = (await readStored('user-1'))!;
		const player = playerStore.share(keeper());
		player.show(songs('in-1'), 0, 5);
		player.letGo('left');

		// After the shared queue, and on a page that opens.
		for (const pageOpen of [false, true]) {
			await restoreOwnQueue(pageOpen);
			await isNow('vid', 'paused');
			expect([queued(), await readStored('user-1')]).toEqual([['own-1', 'vid', 'own-3'], before]);
			await clearUserSessionState({ clearAuth: false });
			await storeAsAnotherTab(before);
		}
		await restoreOwnQueue(true);
		expect(videos).toEqual(['vid']);
		playerStore.play();
		await expect.poll(() => videos).toEqual(['vid', 'vid']);
		mount.remove();
	});

	it('ends with the queue it was loading a long list for', async () => {
		const pages = () => new AbortController();
		const [first, second, third] = [pages(), pages(), pages()];
		playerStore.playQueue(songs('w-1'), 0, false, first);
		await isNow('w-1');
		playerStore.appendQueueSilent(songs('w-2'));
		expect([queued(), first.signal.aborted]).toEqual([['w-1', 'w-2'], false]);

		// The person's phone plays the same list a song on: it goes on loading here.
		playerStore.pause();
		await isNow('w-1', 'paused');
		saved = { ...fromAnApp('w-1', 'w-2'), current_index: 1 };
		expect(await followSavedQueue(playerStore, { changedAt: saved.changed_at })).toBe(true);
		await isNow('w-2', 'paused');
		playerStore.appendQueueSilent(songs('w-3'));
		expect([queued(), first.signal.aborted]).toEqual([['w-1', 'w-2', 'w-3'], false]);

		// The player is taken, and takes a list that is not its own.
		const player = playerStore.share(keeper());
		expect(first.signal.aborted).toBe(true);
		playerStore.playQueue(songs('x-1'), 0, false, second);
		expect(second.signal.aborted).toBe(true);
		player.letGo('left');
		await restoreOwnQueue(false);
		await isNow('w-2', 'paused');

		// And as any other queue takes the place of the one it loads for.
		playerStore.playQueue(songs('y-1'), 0, false, third);
		await isNow('y-1');
		playerStore.playQueue(songs('z-1'));
		expect(third.signal.aborted).toBe(true);
	});

	it('brings back a queue the browser had no room to store', async () => {
		const setItem = Storage.prototype.setItem;
		vi.spyOn(Storage.prototype, 'setItem').mockImplementation(function (this: Storage, key, value) {
			if (key === V3_KEY && value.includes('own-3'))
				throw new DOMException('', 'QuotaExceededError');
			setItem.call(this, key, value);
		});
		const put = IDBObjectStore.prototype.put;
		vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementation(function (
			this: IDBObjectStore,
			value: unknown,
			key?: IDBValidKey
		) {
			if (typeof value === 'string' && value.includes('own-3'))
				throw new DOMException('', 'QuotaExceededError');
			return put.call(this, value, key);
		});
		playerStore.playQueue(songs('old-1'));
		await isNow('old-1');
		await flushStoredQueue();
		expect(storedIds()).toEqual(['old-1']);
		await playOwn();
		expect(idsOf(await readStored('user-1'))).toEqual(['old-1']);

		const player = playerStore.share(keeper());
		player.show(songs('in-1'), 0, 5);
		player.letGo('left');
		await restoreOwnQueue(false);

		await isNow('own-2', 'paused');
		expect([queued(), playerStore.progress]).toEqual([['own-1', 'own-2', 'own-3'], 42]);
	});

	it('picks up no queue an app saves meanwhile, until it is let go', async () => {
		await playOwn();
		playerStore.pause();
		await expect.poll(puts).toHaveLength(1);
		// The look of a page open is out as the player is taken, and answers after.
		let answer = () => {};
		const asked = new Promise<void>((resolve) => (answer = resolve));
		server.use({
			[GET_QUEUE]: async () => {
				await asked;
				return saved;
			}
		});
		saved = fromAnApp('app-1', 'app-2');
		const before = snapshot();
		const look = followSavedQueue(playerStore);
		await expect.poll(() => server.calls(GET_QUEUE)).toHaveLength(1);
		const player = playerStore.share(keeper());
		player.show(songs('in-1'), 0, 5);
		answer();

		expect(await look).toBe(false);
		expect(snapshot()).toBe(before);
		// One it hears of and one it finds as the tab comes back are not asked for.
		expect(await followSavedQueue(playerStore, { changedAt: 9_000_000 })).toBe(false);
		await setHidden(true);
		await setHidden(false);
		expect(server.calls(GET_QUEUE)).toHaveLength(1);
		expect([snapshot(), shown()]).toEqual([before, 'in-1']);

		player.letGo('left');
		await restoreOwnQueue(false);
		await isNow('app-1', 'paused');
		expect(storedIds()).toEqual(['app-1', 'app-2']);

		// Undo on that toast, pressed once a shared queue has the player again.
		const again = playerStore.share(keeper());
		again.show(songs('in-1'), 0, 5);
		get(toastStore)?.action?.run();
		expect(shown()).toBe('in-1');
		again.letGo('left');
		await restoreOwnQueue(false);
		await isNow('own-2', 'paused');
		expect(queued()).toEqual(['own-1', 'own-2', 'own-3']);

		// The look at leaving gets no answer: it looks again once the stream is back.
		const outage = playerStore.share(keeper());
		outage.show(songs('in-1'), 0, 5);
		saved = { ...fromAnApp('app-3'), changed_at: 9_500_000 };
		server.use({ [GET_QUEUE]: textReply(502, 'Bad Gateway') });
		outage.letGo('left');
		await restoreOwnQueue(false);
		await isNow('own-2', 'paused');
		server.use({ [GET_QUEUE]: () => saved });
		streamOpens();
		await isNow('app-3', 'paused');
		const looks = server.calls(GET_QUEUE).length;
		streamOpens();
		await new Promise((resolve) => setTimeout(resolve, 20));
		expect(server.calls(GET_QUEUE)).toHaveLength(looks);
	});

	it('stores again once the songs are kept, or their own replace them', async () => {
		await playOwn();
		let player = playerStore.share(keeper());
		player.list(songs('own-2', 'in-1'), 0);
		player.letGo('kept');
		expect([playerStore.shared, shown(), playerStore.isPlaying]).toEqual([null, 'own-2', true]);
		expect(storedIds()).toEqual(['own-2', 'in-1']);
		playerStore.pause();
		await expect.poll(() => puts().at(-1)).toMatchObject({ track_ids: ['own-2', 'in-1'] });

		// Kept while paused, they are sent only once Play is pressed: a phone may have a newer queue.
		player = playerStore.share(keeper());
		player.list(songs('own-2', 'in-2'), 0);
		player.letGo('kept');
		expect(storedIds()).toEqual(['own-2', 'in-2']);
		const sent = puts().length;
		playerStore.seekTo(50);
		await setHidden(true);
		expect(puts()).toHaveLength(sent);
		playerStore.play();
		await isNow('own-2');
		playerStore.pause();
		await expect.poll(() => puts().at(-1)).toMatchObject({ track_ids: ['own-2', 'in-2'] });

		// A keeper that does not take the songs has let the player go.
		player = playerStore.share(keeper({ play: () => false }));
		player.show(songs('in-1'), 0, 5);
		playerStore.playQueue(songs('new-1', 'new-2'));
		await isNow('new-1');
		expect(playerStore.shared).toBeNull();
		expect(storedIds()).toEqual(['new-1', 'new-2']);

		// Signing out forgets their queue, whoever has the player.
		const close = vi.fn(() => true);
		player = playerStore.share(keeper({ close }));
		player.list(songs('new-1', 'in-1'), 0);
		await clearUserSessionState({ clearAuth: false });
		expect([playerStore.shared, shown(), stored()]).toEqual([null, undefined, null]);
		expect(close).not.toHaveBeenCalled();
	});

	it('hands what is played, added and pressed to the shared queue', async () => {
		const shared = $state(keeper({ locked: 'Not here', resume: vi.fn(() => true) }));
		radioSession.start(radioSession.beginLaunch().generation);
		const player = playerStore.share(shared);
		expect(radioSession.active).toBe(false);
		player.show(songs('in-1', 'in-2', 'in-3'), 1, 5);

		// Locked: the song can't be chosen here, and Play is the keeper's.
		playerStore.nextTrack();
		playerStore.previousTrack();
		playerStore.seekTo(90);
		playerStore.play();
		expect([shown(), playerStore.progress, loads]).toEqual(['in-2', 5, []]);
		expect(shared.resume).toHaveBeenCalledOnce();
		player.spot(6);
		expect(playerStore.progress).toBe(6);

		// A station's songs go there in order, and the station ends.
		const launch = radioSession.beginLaunch();
		radioSession.start(launch.generation);
		playerStore.playQueue(
			['r1', 'r2', 'r3'].map((id) => song(id, { playlistTrackId: `radio:${id}` })),
			1
		);
		expect(vi.mocked(shared.play).mock.calls[0][0].map((s) => s.trackSourceId)).toEqual([
			'r2',
			'r3'
		]);
		expect(radioSession.active).toBe(false);

		// What is added goes there, and the pages of a long list still loading add nothing.
		playerStore.addMultipleToQueue(songs('a'));
		playerStore.playMultipleNext(songs('b'));
		playerStore.appendQueueSilent(songs('c'));
		playerStore.dropTracks(['in-3']);
		playerStore.resumeSession();
		expect(
			vi.mocked(shared.add).mock.calls.map(([items, next]) => [items[0].trackName, next])
		).toEqual([
			['a', false],
			['b', true]
		]);
		expect(get(toastStore)).toBeNull();

		// Nothing else changes it either, nor the person's own Repeat.
		playerStore.jumpToTrack(2);
		playerStore.toggleShuffle();
		playerStore.cycleRepeat();
		playerStore.removeFromQueue(2);
		playerStore.reorderQueue(1, 2);
		playerStore.clearQueue();
		expect([shown(), playerStore.shuffleEnabled, repeat.mode]).toEqual(['in-2', false, 'off']);
		expect(queued()).toEqual(['in-1', 'in-2', 'in-3']);

		// A song that fails while locked is not skipped: the keeper moves on.
		broken = ['bad-1'];
		player.play(songs('bad-1', 'in-1'), 0);
		await isNow('bad-1', 'error');
		expect(get(toastStore)?.message).toMatch(/^Can't play/);
	});

	it('plays the list once through, by no rating floor and no Repeat', async () => {
		server.use({
			[LOOKUP]: { albums: {}, artists: {}, tracks: { 'in-1': 5, 'in-2': 1 } }
		});
		skipByRating.setMinStars(4);
		repeat.cycle();
		const player = playerStore.share(keeper());
		player.play(songs('in-1', 'in-2'), 0, 30);
		await isNow('in-1');
		expect(playerStore.progress).toBe(30);
		expect(decks[0].element.currentTime).toBe(30);

		sounding().end();
		await isNow('in-2');
		sounding().end();
		await isNow('in-2', 'ended');
		expect(server.calls(LOOKUP)).toEqual([]);
	});

	it("keeps quiet on the person's card while the song plays somewhere else", async () => {
		server.use({
			'POST /api/v3/now-playing': { epoch: 'e1', seq: 1, now_ms: 1 },
			'DELETE /api/v3/now-playing': undefined
		});
		const beats = () => server.calls('POST /api/v3/now-playing').length;
		nowPlayingReporter.start();
		await playOwn();
		await expect.poll(beats).toBeGreaterThan(0);
		const player = playerStore.share(keeper({ elsewhere: true }));
		const sent = beats();
		player.show(songs('in-1'), 0, 5);
		await new Promise((resolve) => setTimeout(resolve, 20));
		playerStore.stop();
		nowPlayingReporter.stop();

		expect(beats()).toBe(sent);
		expect(server.calls('DELETE /api/v3/now-playing')).toEqual([]);
	});

	// A refused page that keeps its pace gets its address banned by tools like CrowdSec.
	it.each([
		{ status: 403, inFiveMinutes: 6 },
		{ status: 502, inFiveMinutes: 12 }
	])('spaces its beats out while they fail with $status', async ({ status, inFiveMinutes }) => {
		const BEAT = 'POST /api/v3/now-playing';
		server.use({
			[BEAT]: apiError(status, 'REFUSED'),
			'DELETE /api/v3/now-playing': undefined
		});
		const beats = () => server.calls(BEAT).length;
		// One tick at a time, each with a real moment for its beat to be answered.
		const ticks = async (count: number) => {
			for (let i = 0; i < count; i += 1) {
				await vi.advanceTimersByTimeAsync(5_000);
				await new Promise((resolve) => setTimeout(resolve, 5));
			}
		};
		await playOwn();
		vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] });
		try {
			nowPlayingReporter.start();
			await ticks(59);
			expect(beats()).toBe(inFiveMinutes);

			server.use({ [BEAT]: { epoch: 'e1', seq: 1, now_ms: Date.now() } });
			await ticks(60);
			const answered = beats();
			await ticks(4);
			expect(beats()).toBe(answered + 4);
		} finally {
			nowPlayingReporter.stop();
			vi.useRealTimers();
		}
	});
});
