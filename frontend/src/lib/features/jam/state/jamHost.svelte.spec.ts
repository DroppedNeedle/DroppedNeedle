import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import { get } from 'svelte/store';

import { setAudioDecks } from '$lib/features/player/playback/audioElement';
import type { QueueItem } from '$lib/features/player/playback/types';
import { crossfade } from '$lib/features/player/state/crossfade.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { serverEvents } from '$lib/queries/events/dispatcher';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type FakeApi } from '$lib/test/api';
import { fakeDeck, type FakeDeck } from '$lib/test/audio';
import { queueOnDisk, readStored } from '$lib/test/storedSession';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import { askJam, currentJam, type JamWord } from '../queries/jam.svelte';
import type { JamChanged, JamSong } from './copy';
import { startJamFeed } from './jamFeed.svelte';
import { loadHost } from './loadHost';

const WORD = 'PUT /api/v3/jam/playing';

// The one stream to the server, in the spec's hands.
const { stream } = vi.hoisted(() => ({ stream: new EventTarget() }));
vi.mock('$lib/api/channels', async (original) => ({
	...(await original<typeof import('$lib/api/channels')>()),
	openEventStream: () => Object.assign(stream, { readyState: 1, CLOSED: 2, close: () => {} })
}));

/** The decks play every song for 200 s; the library lists this one as shorter. */
const LISTED = (id: string) => (id === 'long' ? 180 : 200);

const own = (id: string): QueueItem => ({
	trackSourceId: id,
	trackName: id,
	artistName: 'Artist',
	trackNumber: 1,
	albumId: 'album',
	albumName: 'Album',
	coverUrl: null,
	sourceType: 'local',
	format: 'mp3',
	duration: LISTED(id)
});

describe('the page that plays a Jam', () => {
	let api: FakeApi;
	let decks: FakeDeck[];
	let loads: string[];
	let time: number;
	// How far ahead of this device's clock the server's is, ms.
	let ahead: number;
	let stopFeed: () => void;

	// A small server: the list, the line, and who may move it.
	let jam: JamChanged & { queue: number[]; songs: JamSong[] };
	let down: boolean;
	let hangs: boolean;
	let lastId: number;
	// The time limits of the calls out, for the spec to let run out.
	let limits: AbortController[];
	const giveUp = () => {
		time += 5000;
		hangs = false;
		for (const limit of limits) limit.abort();
	};

	const add = (track: string): number => {
		jam.songs = [
			...jam.songs,
			{
				id: ++lastId,
				track: {
					id: track,
					title: track,
					artist_name: 'Artist',
					album_id: 'album',
					album_title: 'Album',
					disc_number: 1,
					track_number: 1,
					format: 'mp3',
					duration_seconds: LISTED(track)
				}
			}
		];
		return lastId;
	};
	/** The whole Jam after a change; the page takes what is new of it. */
	const changed = (what: Partial<typeof jam>): JamChanged =>
		(jam = { ...jam, ...what, revision: jam.revision + 1, now_ms: time + ahead });
	const tell = (what: Partial<typeof jam>) =>
		stream.dispatchEvent(new MessageEvent('jam_changed', { data: JSON.stringify(changed(what)) }));

	const words = () => api.calls(WORD).map((call) => call.body as JamWord);
	const said = () =>
		words().map(({ song_id, position_ms, is_playing }) => [song_id, position_ms, is_playing]);
	const isNow = (id: string, state = 'playing') =>
		expect
			.poll(() => [playerStore.nowPlaying?.trackName, playerStore.playbackState], { timeout: 4000 })
			.toEqual([id, state]);
	const sounding = () => decks.filter((deck) => deck.playing());
	/** The song plays on, as the clock does. */
	const goOn = (seconds: number) => {
		time += seconds * 1000;
		for (const deck of sounding()) deck.at(deck.element.currentTime + seconds);
	};
	/** The song plays to its end, and the next one starts. */
	const runOut = () => {
		const [deck] = sounding();
		time += (200 - deck.element.currentTime) * 1000;
		deck.end();
	};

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
			id: 'harvey',
			display_name: 'Harvey',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'harvey',
			username_display: 'Harvey',
			providers: ['local']
		});
		time = 1_000_000_000;
		ahead = 0;
		vi.spyOn(Date, 'now').mockImplementation(() => time);
		jam = undefined as unknown as typeof jam;
		down = hangs = false;
		lastId = 0;
		limits = [];
		vi.spyOn(AbortSignal, 'timeout').mockImplementation(() => {
			const limit = new AbortController();
			limits.push(limit);
			return limit.signal;
		});
		loads = [];
		api = fakeApi({
			'GET /api/v3/jam': () => ({
				jam: jam ? { ...jam, now_ms: time + ahead } : null,
				invites: []
			}),
			'POST /api/v3/jam': ({ body }) => {
				const start = body as JamWord & { track_ids: string[] };
				jam = {
					id: 'J',
					revision: 1,
					now_ms: time,
					expires_at: time + 8 * 3_600_000,
					name: "Harvey's Jam",
					songs_wait: true,
					members_steer: false,
					people: [{ id: 1, user_id: 'harvey', name: 'Harvey', host: true, state: 'joined' }],
					waiting: [],
					queue: [],
					songs: [],
					playing: { ...start, song_id: 1, at_ms: time, fade: start.fade ?? undefined }
				};
				jam.queue = start.track_ids.map(add);
				return jam;
			},
			'DELETE /api/v3/jam': undefined,
			[WORD]: ({ body, signal }) => {
				const { take, answered_at_ms, ...word } = body as JamWord;
				if (hangs) {
					return new Promise((_, reject) => {
						signal?.addEventListener('abort', () => reject(signal.reason));
					});
				}
				if (down) return apiError(500, 'INTERNAL', 'Broken');
				if (!take && word.player !== jam.playing.player) {
					return apiError(409, 'JAM_PLAYS_ELSEWHERE', 'Another page plays it');
				}
				const prev = jam.playing;
				const { at_ms, fade } = word;
				const asked =
					prev.asked &&
					prev.song_id === word.song_id &&
					prev.player === word.player &&
					word.is_playing &&
					answered_at_ms !== prev.asked.at_ms &&
					time + ahead - prev.asked.at_ms < 8_000
						? prev.asked
						: undefined;
				return changed({
					playing: { ...word, at_ms: at_ms ?? time, fade: fade ?? undefined, asked }
				});
			},
			'GET /api/v3/me/play-queue': {
				tracks: [],
				position_ms: 0,
				changed_at: 0,
				changed_by: ''
			},
			'PUT /api/v3/me/play-queue': { changed_at: 1 },
			'GET /api/v3/library/tracks/{id}/loudness': {
				track_gain_db: null,
				track_peak: null,
				album_gain_db: null,
				album_peak: null
			}
		});
		decks = [fakeDeck(undefined, loads), fakeDeck(undefined, loads)];
		setAudioDecks(decks.map((deck) => deck.element));
		serverEvents.start({ userId: 'harvey', isAdmin: false });
		stopFeed = startJamFeed('harvey');
		muxEventStream.connect('harvey');
	});

	afterEach(async () => {
		await clearUserSessionState();
		await expect.poll(async () => await queueOnDisk()).toBeUndefined();
		stopFeed();
		serverEvents.stop();
		muxEventStream.disconnect();
		toastStore.hide();
		authStore.clear();
		vi.restoreAllMocks();
	});

	it('leads the line, hands it over and takes it back, and keeps the songs at the end', async () => {
		// The queue becomes the Jam while its song plays on: one call, and no song loads again.
		playerStore.playQueue(['a', 'long', 'b', 'c', 'd', 'e'].map(own));
		await isNow('a');
		goOn(30);
		// The player heard of its spot a moment ago. The sound is a little further by now.
		sounding()[0].element.currentTime = 30.2;
		const jamHost = await loadHost();
		await jamHost.start([]);
		expect(playerStore.shared?.name).toBe('Jam');
		expect(api.calls('POST /api/v3/jam')[0].body).toMatchObject({
			track_ids: ['a', 'long', 'b', 'c', 'd', 'e'],
			position_ms: 30_200,
			is_playing: true
		});
		expect([sounding()[0].element.currentTime, jamHost.here]).toEqual([30.2, true]);
		expect(loads).toEqual(['/api/v3/stream/local/a']);

		// Each song is said once, as it starts, also after one longer than the library has it.
		for (const id of ['long', 'b', 'c', 'd']) {
			goOn(20);
			runOut();
			await isNow(id);
			await expect.poll(() => said().at(-1)).toEqual([jam.queue[said().length], 0, true]);
			goOn(id === 'long' ? 190 : 100);
		}
		expect(said()).toEqual([2, 3, 4, 5].map((song) => [song, 0, true]));
		expect(words().every((word) => !word.take)).toBe(true);

		// Another page takes it. This one is silent, and says nothing more to anyone.
		const page = jam.playing.player;
		tell({ playing: { ...jam.playing, player: 'another', position_ms: 101_000, at_ms: time } });
		await isNow('d', 'paused');
		expect(playerStore.shared).toMatchObject({ elsewhere: true, locked: expect.any(String) });
		await expect.poll(() => sounding()).toEqual([]);
		expect(get(toastStore)?.message).toBe('Playing on another device or tab now');
		playerStore.nextTrack();
		playerStore.seekTo(10);
		playerStore.pause();
		expect(playerStore.nowPlaying?.trackName).toBe('d');

		// Play brings it back, where it is by now, with the one word that takes it. One that
		// gets no answer is given up, and Play can be pressed again.
		hangs = true;
		playerStore.play();
		await expect.poll(() => words()).toHaveLength(5);
		giveUp();
		await expect.poll(() => jamHost.taking).toBe(false);
		expect(get(toastStore)?.message).toBe("Couldn't move the Jam here");
		playerStore.play();
		await isNow('d');
		await expect.poll(() => jam.playing.player).toBe(page);
		const took = { player: page, song_id: 5, is_playing: true, take: true };
		expect(words().slice(4)).toMatchObject([
			{ ...took, position_ms: 101_000 },
			{ ...took, position_ms: 106_000 }
		]);

		// The one given up can land later all the same: then the Jam goes on here too.
		tell({ playing: { ...jam.playing, player: 'another' } });
		await isNow('d', 'paused');
		tell({ playing: { ...jam.playing, player: page, position_ms: 120_000 } });
		await isNow('d');
		await expect.poll(() => said().slice(6)).toEqual([[5, 120_000, true]]);

		// A word that fails does not hold up the next song's, nor does one that hangs. What
		// lands late, over a newer one, is put right.
		down = true;
		goOn(1);
		playerStore.pause();
		await expect.poll(() => words()).toHaveLength(8);
		down = false;
		hangs = true;
		playerStore.nextTrack();
		await isNow('e');
		await expect.poll(() => words()).toHaveLength(9);
		goOn(20);
		playerStore.pause();
		giveUp();
		await expect.poll(() => said().slice(9)).toEqual([[6, 20_000, false]]);
		playerStore.play();
		await isNow('e');
		await expect.poll(() => said().slice(10)).toEqual([[6, 20_000, true]]);
		tell({ playing: { ...jam.playing, position_ms: 0 } });
		await expect.poll(() => said().slice(11)).toEqual([[6, 20_000, true]]);

		// The list runs out, which is no pause. A song comes in, and plays.
		runOut();
		await isNow('e', 'ended');
		time += 60_000;
		const [late, last] = [add('late'), add('last')];
		tell({ queue: [...jam.queue, late] });
		await isNow('late');
		await expect.poll(() => said().slice(12)).toEqual([[late, 0, true]]);

		// One that is taken out in the moment it starts is passed over.
		tell({ queue: [...jam.queue, last, add('after')] });
		const gone = { queue: jam.queue.filter((id) => id !== last) };
		runOut();
		tell(gone);
		await isNow('after');
		await expect.poll(() => said().at(-1)).toEqual([lastId, 0, true]);

		// Whoever plays along goes by his crossfade, so another one is a word, with its time.
		crossfade.setSeconds(4);
		const faded = { song_id: lastId, at_ms: time, fade: { seconds: 4 } };
		await expect.poll(() => words().at(-1)).toMatchObject(faded);

		// This device's clock is set back 4 s. The word that follows still goes by the old one, its
		// answer tells, and it is said again with the time it was true.
		time -= 4000;
		ahead = 4000;
		goOn(0.25);
		await expect.poll(() => words().at(-1)?.at_ms).toBe(time + ahead);

		// An app takes over: this page goes silent with the app toast; Play here warns to stop it
		// there while the app was playing, and stays quiet when the app was already paused.
		tell({
			playing: { ...jam.playing, player: 'app:0123456789abcdef', position_ms: 10_000, at_ms: time }
		});
		await isNow('after', 'paused');
		expect(get(toastStore)?.message).toBe('Playing in your app now');
		toastStore.hide();
		await jamHost.take();
		await isNow('after');
		expect(get(toastStore)?.message).toBe('Playing here. Stop it in your app too.');
		tell({
			playing: {
				...jam.playing,
				player: 'app:0123456789abcdef',
				position_ms: 12_000,
				at_ms: time,
				is_playing: false
			}
		});
		await isNow('after', 'paused');
		toastStore.hide();
		await jamHost.take();
		await isNow('after');
		expect(get(toastStore)).toBeNull();

		// The end: the songs are their own queue now, stored, and play on.
		const { leaveJam } = await import('../queries/jam.svelte');
		await leaveJam();
		await expect.poll(() => playerStore.shared).toBeNull();
		expect(get(toastStore)?.message).toBe('Jam ended. The songs are still in your queue.');
		await isNow('after');
		const stored = await readStored('harvey');
		expect(stored?.queue.map((item: QueueItem) => item.trackSourceId)).toEqual(
			gone.queue.map((id) => jam.songs.find((song) => song.id === id)!.track.id)
		);
	});

	it('obeys each wish once, answers even no-op presses, and ignores stale or quiet states', async () => {
		playerStore.playQueue(['a', 'b', 'c'].map(own));
		await isNow('a');
		const jamHost = await loadHost();
		await jamHost.start([]);
		const wish = (
			does: 'next' | 'previous' | 'seek',
			song_id: number,
			at_ms: number,
			position_ms?: number
		) => ({
			does,
			song_id,
			at_ms,
			...(position_ms !== undefined ? { position_ms } : {})
		});

		// A wish for Next skips once and answers with answered_at_ms; re-delivering the same wish
		// (e.g. a duplicate message or read) never skips a second time.
		const w1 = wish('next', 1, time);
		tell({ playing: { ...jam.playing, asked: w1 } });
		await isNow('b');
		await expect.poll(() => words().at(-1)).toMatchObject({ song_id: 2, answered_at_ms: w1.at_ms });
		const countAfterW1 = words().length;
		// Even if a stale replay brings back the same wish at_ms on song 2, obeyed guards it.
		tell({ playing: { ...jam.playing, asked: { ...w1, song_id: 2 } } });
		await isNow('b');
		expect(words()).toHaveLength(countAfterW1);

		// A wish > 8 s old or for the wrong song is ignored.
		tell({ playing: { ...jam.playing, asked: wish('next', 2, time - 8_000) } });
		tell({ playing: { ...jam.playing, asked: wish('next', 1, time) } });
		await isNow('b');
		expect(words()).toHaveLength(countAfterW1);

		// Seek within 0.3 s of current spot (no-op for wordDue normally) still sends answering word.
		goOn(10);
		const wSeekSame = wish('seek', 2, time, 10_100);
		tell({ playing: { ...jam.playing, asked: wSeekSame } });
		await expect
			.poll(() => words().at(-1))
			.toMatchObject({ song_id: 2, position_ms: 10_100, answered_at_ms: wSeekSame.at_ms });

		// Next on the last song still sends an answering word so the presser unlocks.
		const wToLast = wish('next', 2, time + 100);
		tell({ playing: { ...jam.playing, asked: wToLast } });
		await isNow('c');
		await expect
			.poll(() => words().at(-1))
			.toMatchObject({ song_id: 3, answered_at_ms: wToLast.at_ms });
		const wLastNext = wish('next', 3, time + 200);
		tell({ playing: { ...jam.playing, asked: wLastNext } });
		await expect
			.poll(() => words().at(-1))
			.toMatchObject({ song_id: 3, answered_at_ms: wLastNext.at_ms });

		// Wish arriving while an earlier word is in flight (out > 0): once the earlier word lands
		// (without clearing asked), the answering word goes out with answered_at_ms.
		const inflightBefore = limits.length;
		hangs = true;
		goOn(5);
		playerStore.seekTo(40);
		await expect.poll(() => limits.length).toBeGreaterThan(inflightBefore);
		const wInflight = wish('seek', 3, time, 40_100);
		tell({ playing: { ...jam.playing, asked: wInflight } });
		// Release the hung in-flight word (abort fails it), then clear hangs so retry/check succeeds.
		hangs = false;
		const firstLimit = limits.pop()!;
		firstLimit.abort();
		await expect
			.poll(() => words().at(-1))
			.toMatchObject({ song_id: 3, position_ms: 40_100, answered_at_ms: wInflight.at_ms });

		// Wish arriving right after a failed word does not wait for retry.
		down = true;
		goOn(2);
		playerStore.seekTo(60);
		await expect.poll(() => words().at(-1)?.position_ms).toBe(60_000);
		down = false;
		const wAfterFail = wish('seek', 3, time, 80_000);
		tell({ playing: { ...jam.playing, asked: wAfterFail } });
		await expect
			.poll(() => words().at(-1))
			.toMatchObject({ song_id: 3, position_ms: 80_000, answered_at_ms: wAfterFail.at_ms });

		// A lost word is tried again after 1 s (not 5 s), then backs off and resets on success.
		down = true;
		goOn(2);
		playerStore.seekTo(70);
		await expect.poll(() => words().at(-1)?.position_ms).toBe(70_000);
		const failedCount = words().length;
		down = false;
		await expect.poll(() => words().length, { timeout: 2000 }).toBe(failedCount + 1);
		expect(words().at(-1)).toMatchObject({ song_id: 3, position_ms: 70_000 });

		// Overwritten wish while answering word failed: pendingAnswer updates to the newer wish
		// and sends the newer answered_at_ms once the server recovers.
		down = true;
		const wOld = wish('seek', 3, time + 100, 90_000);
		tell({ playing: { ...jam.playing, asked: wOld } });
		await expect.poll(() => words().at(-1)?.answered_at_ms).toBe(wOld.at_ms);
		down = false;
		time += 5_000;
		const wNew = wish('seek', 3, time, 110_000);
		tell({ playing: { ...jam.playing, asked: wNew } });
		await expect
			.poll(() => words().at(-1))
			.toMatchObject({ song_id: 3, position_ms: 110_000, answered_at_ms: wNew.at_ms });

		// Wish arriving via askJam() read (heartbeat fallback when SSE is dead) is obeyed too.
		const wRead = wish('previous', 3, time + 500);
		changed({ playing: { ...jam.playing, asked: wRead } });
		await askJam();
		await isNow('b');
		await expect
			.poll(() => words().at(-1))
			.toMatchObject({ song_id: 2, answered_at_ms: wRead.at_ms });

		// Never wakes a paused, ended, or closed player.
		playerStore.pause();
		await isNow('b', 'paused');
		await expect.poll(() => words().at(-1)?.is_playing).toBe(false);
		const pausedWords = words().length;
		tell({ playing: { ...jam.playing, is_playing: true, asked: wish('next', 2, time + 600) } });
		await isNow('b', 'paused');
		expect(words()).toHaveLength(pausedWords);

		// Ended: resume, go to last song, run it out; a wish never wakes it.
		playerStore.play();
		await isNow('b');
		playerStore.nextTrack();
		await isNow('c');
		await expect.poll(() => words().at(-1)?.song_id).toBe(3);
		runOut();
		await isNow('c', 'ended');
		const endedWords = words().length;
		tell({ playing: { ...jam.playing, asked: wish('previous', 3, time + 700) } });
		await isNow('c', 'ended');
		expect(words()).toHaveLength(endedWords);

		// Closed: resume, close player; a wish never wakes it.
		playerStore.play();
		await isNow('c');
		playerStore.stop();
		await expect.poll(() => words().at(-1)?.is_playing).toBe(false);
		await expect.poll(() => sounding()).toEqual([]);
		const closedWords = words().length;
		tell({ playing: { ...jam.playing, asked: wish('previous', 3, time + 800) } });
		expect([jamHost.here, playerStore.nowPlaying]).toEqual([false, null]);
		expect(words()).toHaveLength(closedWords);

		// Taking: a wish arriving while take() is in flight is not dropped before take finishes;
		// once take() completes, apply() obeys it.
		tell({ playing: { ...jam.playing, player: 'another', is_playing: true, asked: undefined } });
		await expect.poll(() => currentJam()?.playing.player).toBe('another');
		const takeBefore = limits.length;
		hangs = true;
		const takingPromise = jamHost.take();
		await expect.poll(() => limits.length).toBeGreaterThan(takeBefore);
		const wDuringTake = wish('seek', 3, time + 900, 55_000);
		// Let take's PUT fail so take() falls back to askJam() which returns the Jam owned by us with wDuringTake.
		const takeLimit = limits.pop()!;
		hangs = false;
		changed({
			playing: { ...jam.playing, player: words()[0].player, is_playing: true, asked: wDuringTake }
		});
		takeLimit.abort();
		await takingPromise;
		await expect
			.poll(() => words().at(-1))
			.toMatchObject({ song_id: 3, position_ms: 55_000, answered_at_ms: wDuringTake.at_ms });
	});
});
