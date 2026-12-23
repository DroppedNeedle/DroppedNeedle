import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import { tick } from 'svelte';

import { setAudioDecks } from '$lib/features/player/playback/audioElement';
import { launchRadio, playingStation } from '$lib/features/player/playback/launchRadio';
import type { QueueItem } from '$lib/features/player/playback/types';
import { crossfade } from '$lib/features/player/state/crossfade.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { queueMenuItems } from '$lib/features/player/state/queueMenu';
import { startQueueSync } from '$lib/features/player/state/queueSync.svelte';
import { serverEvents } from '$lib/queries/events/dispatcher';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { fakeApi, textReply, type FakeApi } from '$lib/test/api';
import { fakeDeck, type FakeDeck } from '$lib/test/audio';
import { queueOnDisk, readStored } from '$lib/test/storedSession';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';
import { currentJam } from '../queries/jam.svelte';
import type { JamChanged, JamSong } from './copy';
import { startJamFeed } from './jamFeed.svelte';
import { jamListen } from './jamListen.svelte';

type Stored = NonNullable<Awaited<ReturnType<typeof readStored>>>;

const JAM = 'GET /api/v3/jam';
const PUT_QUEUE = 'PUT /api/v3/me/play-queue';

// The one stream to the server, in the spec's hands.
const { stream } = vi.hoisted(() => ({ stream: new EventTarget() }));
vi.mock('$lib/api/channels', async (original) => ({
	...(await original<typeof import('$lib/api/channels')>()),
	openEventStream: () => Object.assign(stream, { readyState: 1, CLOSED: 2, close: () => {} })
}));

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
	duration: 200
});
const OWN = ['own-1', 'own-2', 'own-3'].map(own);

/** Song `id` of the Jam, 10 and 11 in a format the browser can't play, in an order of its own so none follows another on its album. */
const song = (id: number): JamSong => ({
	id,
	track: {
		id: `jam-${id}`,
		title: `jam-${id}`,
		artist_name: 'Artist',
		album_id: `album-${id}`,
		album_title: 'Album',
		disc_number: 1,
		track_number: 1,
		format: id === 10 || id === 11 ? 'alac' : 'mp3',
		duration_seconds: 200
	}
});

describe('listening along to a Jam', () => {
	let api: FakeApi;
	let decks: FakeDeck[];
	let loads: string[];
	let time: number;
	let away: boolean;
	let jam: JamChanged;
	const stops: (() => void)[] = [];

	const isNow = (id: string, state = 'playing') =>
		expect
			.poll(() => [playerStore.nowPlaying?.trackName, playerStore.playbackState], { timeout: 6000 })
			.toEqual([id, state]);
	/** The deck of the song shown, while it plays. One that fades out after a skip is not it. */
	const sounding = () => {
		const { trackName } = playerStore.nowPlaying ?? {};
		const isShown = ({ element }: FakeDeck) => element.src.split('?')[0].endsWith(`/${trackName}`);
		return decks.filter((deck) => deck.playing() && isShown(deck));
	};
	const silent = () => expect.poll(() => decks.some((deck) => deck.playing())).toBe(false);
	const spot = () => sounding()[0]?.element.currentTime;
	const loadsOf = (name: string) => loads.filter((url) => url.includes(name));
	const stored = async (): Promise<Stored | null> => await readStored('sam');
	/** The song plays on for `seconds`, and the clock for as long or a little longer. */
	const goOn = (seconds: number, late = 0) => {
		time += (seconds + late) * 1000;
		for (const deck of sounding()) deck.at(deck.element.currentTime + seconds);
	};
	const runOut = () => {
		const [deck] = sounding();
		time += (200 - deck.element.currentTime) * 1000;
		deck.end();
	};
	const changed = (what: Partial<JamChanged>): JamChanged =>
		(jam = { ...jam, ...what, revision: jam.revision + 1, now_ms: time });
	const tell = (what: Partial<JamChanged>) =>
		stream.dispatchEvent(new MessageEvent('jam_changed', { data: JSON.stringify(changed(what)) }));
	/** The host's word: song `song_id`, this far in, as of now. */
	const word = (song_id: number, seconds = 0, is_playing = true) =>
		tell({
			playing: { ...jam.playing, song_id, position_ms: seconds * 1000, at_ms: time, is_playing }
		});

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
			id: 'sam',
			display_name: 'Sam',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'sam',
			username_display: 'Sam',
			providers: ['local']
		});
		time = 1_000_000_000;
		vi.spyOn(Date, 'now').mockImplementation(() => time);
		away = false;
		const ids = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
		jam = {
			id: 'J',
			revision: 1,
			now_ms: time,
			expires_at: time + 8 * 3_600_000,
			name: "Harvey's Jam",
			songs_wait: true,
			members_steer: false,
			people: [
				{ id: 1, user_id: 'harvey', name: 'Harvey', host: true, state: 'joined' },
				{ id: 2, user_id: 'sam', name: 'Sam', host: false, state: 'joined' }
			],
			queue: ids,
			waiting: [],
			songs: ids.map(song),
			playing: {
				player: 'page',
				song_id: 2,
				position_ms: 60_000,
				at_ms: time - 20_000,
				is_playing: true,
				fade: { seconds: 6, smart: true, inside_albums: false }
			}
		};
		let landed = 1000;
		api = fakeApi({
			[JAM]: () => ({ jam: { ...jam, now_ms: time }, invites: [] }),
			'POST /api/v3/jam/songs': () => changed({}),
			'GET /api/v3/playback/conversion': { conversion: 'on' },
			'POST /api/v3/discover/radio/plan': {
				title: 'Radio',
				tracks: ['new-1', 'new-2'].map((id) => ({
					track_name: id,
					artist_name: 'Artist',
					artist_mbid: '',
					in_library: true,
					local_file_id: id,
					file_format: 'mp3',
					duration_s: 200
				}))
			},
			'GET /api/v3/me/play-queue': { tracks: [], position_ms: 0, changed_at: 0, changed_by: '' },
			[PUT_QUEUE]: () => ({ changed_at: ++landed }),
			'GET /api/v3/library/tracks/{id}/loudness': ({ params }) => ({
				track_gain_db: null,
				track_peak: null,
				album_gain_db: null,
				album_peak: null,
				// This one is silent for its last 24 seconds.
				...(params.id === 'jam-5' && {
					sound_start_ms: 0,
					fade_start_ms: 170_000,
					sound_end_ms: 176_000
				})
			}),
			'HEAD /api/v3/stream/{source}/{*key}': () =>
				away ? textReply(502, 'Bad Gateway') : undefined,
			'GET /api/v3/version': () =>
				away
					? textReply(502, 'Bad Gateway')
					: { version: 'v3.1.0', build_date: null, channel: 'stable' }
		});
		loads = [];
		const load = () => (away ? 2 : null);
		decks = [fakeDeck(load, loads), fakeDeck(load, loads)];
		setAudioDecks(decks.map((deck) => deck.element));
		serverEvents.start({ userId: 'sam', isAdmin: false });
		stops.push(startQueueSync(playerStore), startJamFeed('sam'));
		muxEventStream.connect('sam');
		await expect.poll(currentJam).not.toBeNull();
	});

	afterEach(async () => {
		await clearUserSessionState();
		await expect.poll(async () => await queueOnDisk()).toBeUndefined();
		for (const stop of stops.splice(0)) stop();
		serverEvents.stop();
		muxEventStream.disconnect();
		toastStore.hide();
		authStore.clear();
		vi.restoreAllMocks();
	});

	/** Their own second song, 1:10 in, and the switch. */
	async function listen(): Promise<void> {
		playerStore.playQueue(OWN, 1);
		await isNow('own-2');
		sounding()[0].at(70);
		jamListen.start(() => ({}));
		await isNow('jam-2');
	}

	it('plays the Jam in time, and leaves their own queue as it was', async () => {
		crossfade.setSeconds(2);
		const setting = JSON.stringify(localStorage);
		const kept = async (): Promise<[Stored | null, unknown[]]> => [
			await stored(),
			api.calls(PUT_QUEUE).map((call) => call.body)
		];
		await listen();
		expect(spot()).toBe(80);
		const saved = { track_ids: ['own-1', 'own-2', 'own-3'], current_index: 1, position_ms: 70_000 };
		await expect.poll(async () => (await kept())[1]).toEqual([saved]);
		await expect.poll(async () => (await kept())[0]?.progress).toBe(70);
		const before = await kept();
		const keys = JSON.stringify(localStorage);

		// The sound came 0.8 s late. A moment later it is put right, and the next look finds it there.
		goOn(1, 0.8);
		await expect.poll(spot).toBe(81.8);
		goOn(5);
		goOn(5);
		expect(spot()).toBe(91.8);

		// It goes on to the next song by itself, with the host's crossfade and not with its own.
		goOn(98);
		expect(crossfade.inForce.seconds).toBe(6);
		expect(crossfade.seconds).toBe(2);
		runOut();
		await isNow('jam-3');
		expect(loadsOf('jam-3')).toHaveLength(1);

		// The host's word for it comes as it starts here. It is looked at once its sound has run
		// for a moment, not in the middle of its start.
		word(3, 0.4);
		goOn(0.5);
		await tick();
		expect(spot()).toBe(0.5);
		goOn(0.5);
		await expect.poll(spot).toBe(1.4);

		// The list grew with that word, so the song after it is loaded ahead and joined in its turn.
		goOn(180);
		await expect.poll(() => loadsOf('jam-4')).toHaveLength(1);
		runOut();
		await isNow('jam-4');
		word(4);
		goOn(1);
		expect(loadsOf('jam-4')).toHaveLength(1);

		// The host goes on while the server is out of reach here: the song is held, not skipped.
		away = true;
		word(5);
		await expect.poll(() => jamListen.line).toBe('Waiting for the server.');
		expect(playerStore.nowPlaying?.trackName).toBe('jam-5');
		// The host left the last one, and this person skipped nothing.
		expect(playerStore.playEnd).toBe('stopped');
		away = false;
		time += 10_000;
		await isNow('jam-5');
		goOn(1);
		await expect.poll(spot).toBe(11);
		expect(await kept()).toEqual(before);
		expect(JSON.stringify(localStorage)).toBe(keys);

		// Off: their own queue is back where it was, silent, and nothing was said of it.
		jamListen.stop();
		await isNow('own-2', 'paused');
		expect([playerStore.progress, playerStore.queue.length]).toEqual([70, 3]);
		expect([playerStore.shared, jamListen.on]).toEqual([null, false]);
		await silent();
		expect(crossfade.inForce.seconds).toBe(2);
		expect(await kept()).toEqual(before);
		expect(setting).toContain('"seconds\\":2');

		// On again: playing library songs adds them to the Jam and keeps listen-along on.
		jamListen.start(() => ({}));
		await isNow('jam-5');
		playerStore.playQueue([own('own-1'), own('own-2')], 0, false);
		await expect.poll(() => api.calls('POST /api/v3/jam/songs').length).toBe(1);
		expect(api.calls('POST /api/v3/jam/songs')[0]?.body).toEqual({
			track_ids: ['own-1', 'own-2'],
			next: false
		});
		expect([jamListen.on, playerStore.shared !== null, playerStore.nowPlaying?.trackName]).toEqual([
			true,
			true,
			'jam-5'
		]);

		// Playing a non-library item leaves listen-along and plays locally.
		playerStore.playQueue([{ ...own('prev-1'), isPreview: true }], 0, false);
		await isNow('prev-1');
		expect([playerStore.shared, jamListen.on]).toEqual([null, false]);
		expect(api.calls('POST /api/v3/jam/songs')).toHaveLength(1);

		// On again, and playing a Daily Mix leaves listen-along and plays locally.
		jamListen.start(() => ({}));
		await isNow('jam-5');
		playerStore.playQueue([{ ...own('mix-1'), playedFrom: { kind: 'mix', id: 'm1' } }], 0, false);
		await isNow('mix-1');
		expect([playerStore.shared, jamListen.on]).toEqual([null, false]);
		expect(api.calls('POST /api/v3/jam/songs')).toHaveLength(1);

		// On again, and they start a station of their own: it plays, goes on, and is their queue.
		jamListen.start(() => ({}));
		await isNow('jam-5');
		expect(await launchRadio({ seed_type: 'track', seed_id: 'seed' }, false)).toBe(true);
		await isNow('new-1');
		expect([playerStore.shared, jamListen.on]).toEqual([null, false]);
		expect(playingStation()).not.toBeNull();
		expect(JSON.stringify(await stored())).toContain('new-1');
		word(6);
		goOn(6);
		await isNow('new-1');
	});

	it('counts a song with pauses in it as one play', async () => {
		await listen();
		const play = playerStore.playId;
		// A browser tells of a pause a moment after it.
		for (const { element } of decks) {
			const tell = element.dispatchEvent.bind(element);
			vi.spyOn(element, 'dispatchEvent').mockImplementation((event) => {
				setTimeout(() => tell(event));
				return true;
			});
		}

		// The host pauses and plays on, also so quickly that both words come at once.
		goOn(5);
		word(2, 85, false);
		await isNow('jam-2', 'paused');
		time += 60_000;
		word(2, 85);
		await isNow('jam-2');
		word(2, 100, false);
		word(2, 100);
		await isNow('jam-2');
		expect(spot()).toBe(100);
		// He pauses, and moves on in the song before he plays. It shows where he is.
		word(2, 100, false);
		await isNow('jam-2', 'paused');
		word(2, 120, false);
		await expect.poll(() => playerStore.progress).toBe(120);
		word(2, 120);
		await isNow('jam-2');
		// They pause it themselves, and play on.
		playerStore.pause();
		await isNow('jam-2', 'paused');
		time += 5000;
		playerStore.play();
		await isNow('jam-2');
		expect(spot()).toBe(125);
		expect([playerStore.playId, loadsOf('jam-2').length]).toEqual([play, 1]);

		// A converted song is let go of while he has paused, or it would hold a conversion on the
		// server. It starts anew where he plays on, and is the same play all the same.
		word(10, 30);
		await isNow('jam-10');
		expect(loads.at(-1)).toContain('jam-10?format=flac&start_seconds=30');
		const converted = playerStore.playId;
		goOn(5);
		word(10, 35, false);
		await isNow('jam-10', 'paused');
		expect(decks.map((deck) => deck.element.src)).not.toContainEqual(
			expect.stringMatching('jam-10')
		);
		expect(playerStore.progress).toBe(35);
		time += 60_000;
		word(10, 35);
		await isNow('jam-10');
		expect(loads.at(-1)).toContain('jam-10?format=flac&start_seconds=35');
		expect([playerStore.playId, loadsOf('jam-10').length]).toEqual([converted, 2]);

		// It can't jump for little, and is 0.5 s late. The next one, converted too, makes up for that.
		goOn(5, 0.5);
		// The song before it has faded out by now, and its deck is free.
		await expect.poll(() => decks.filter((deck) => deck.playing())).toHaveLength(1);
		goOn(135);
		await expect.poll(() => loads.at(-1)).toContain('jam-11?format=flac&start_seconds=0.5');
	});

	it('tells their own pause from the host', async () => {
		const release = vi.fn();
		vi.spyOn(muxEventStream, 'hold').mockReturnValue(release);
		await listen();
		const labels = queueMenuItems(() => OWN, { library: true }).map((item) => item.label);
		expect(labels).toEqual(['Add to Queue']);
		// The player has one song more than the line's. The Jam has nine.
		expect([playerStore.queue.length, playerStore.upcomingQueueLength]).toEqual([3, 9]);

		// Paused here, it stays silent whatever the host plays, and Play joins back in.
		playerStore.pause();
		await expect.poll(() => jamListen.line).toBe('Paused here. Play joins back in.');
		for (const id of [3, 4, 5]) {
			time += 10_000;
			word(id, 30);
		}
		await silent();
		expect(playerStore.nowPlaying?.trackName).toBe('jam-2');
		expect(playerStore.shared?.playLocked).toBeNull();
		time += 5000;
		playerStore.play();
		await isNow('jam-5');
		expect(spot()).toBe(35);

		// The host pauses: silent, and Play does nothing until he plays on.
		word(5, 40, false);
		await isNow('jam-5', 'paused');
		expect([jamListen.line, playerStore.shared?.playLocked]).toEqual([
			'Harvey paused.',
			'Harvey paused'
		]);
		playerStore.play();
		await silent();
		word(5, 40);
		await isNow('jam-5');

		// The host goes on where the song's sound fades out, well before the song ends. It is
		// about to here as well, so it is left to, and the next one is not started over.
		goOn(129.6);
		await expect.poll(() => loads.at(-1)).toMatch('jam-6');
		word(6);
		goOn(0.1);
		await isNow('jam-6');
		expect(loadsOf('jam-6')).toHaveLength(1);

		// Silenced while its song still loads, the host's next one does not start it.
		word(7);
		playerStore.pause();
		word(8);
		await isNow('jam-7', 'paused');
		await silent();
		playerStore.play();
		await isNow('jam-8');

		// No word comes any more: one song on by itself, one question, then it waits.
		const asked = api.calls(JAM).length;
		runOut();
		await isNow('jam-9');
		for (const seconds of [1, 5, 5, 5]) goOn(seconds);
		await expect.poll(() => api.calls(JAM).length).toBe(asked + 1);
		runOut();
		await isNow('jam-9', 'ended');
		expect([jamListen.line, playerStore.shared?.playLocked]).toEqual([
			'Waiting for Harvey.',
			'Waiting for Harvey'
		]);

		// The Jam ends, and their own queue is back.
		stream.dispatchEvent(
			new MessageEvent('jam_notice', {
				data: JSON.stringify({
					kind: 'ended',
					jam_id: 'J',
					name: 'J',
					host_name: 'H',
					event_id: 'e'
				})
			})
		);
		await isNow('own-2', 'paused');
		expect(jamListen.on).toBe(false);
		expect(release).toHaveBeenCalled();
	});

	it('is silent for a song that lost its file, and off once they sign out', async () => {
		crossfade.setSeconds(2);
		await listen();
		jam = { ...jam, songs: jam.songs.filter(({ id }) => id !== 7) };
		tell({ queue: [...jam.queue!, 12], waiting: [] });
		await expect.poll(() => currentJam()?.queue).toContain(12);
		word(7);
		await silent();
		expect(jamListen.line).toBe("Can't play this one here. The next one tries again.");
		word(8);
		await isNow('jam-8');

		await clearUserSessionState();
		expect([jamListen.on, playerStore.shared, await stored()]).toEqual([false, null, null]);
		await silent();
		word(9);
		await tick();
		expect(playerStore.nowPlaying).toBeNull();
	});

	it('is silent when the host plays and pauses again at once', async () => {
		await listen();
		const pending: Promise<void>[] = [];
		for (const { element } of decks) {
			const tell = element.dispatchEvent.bind(element);
			vi.spyOn(element, 'dispatchEvent').mockImplementation((event) => {
				pending.push(
					new Promise<void>((resolve) =>
						setTimeout(() => {
							tell(event);
							resolve();
						})
					)
				);
				return true;
			});
		}
		goOn(5);
		word(2, 85, false);
		await isNow('jam-2', 'paused');
		time += 5000;
		word(2, 85);
		word(2, 85.2, false);
		while (pending.length) {
			await Promise.all(pending.splice(0));
			await tick();
		}
		expect([
			jamListen.line,
			playerStore.playbackState,
			decks.filter((deck) => deck.playing() && deck.element.src.includes('jam-')).length
		]).toEqual(['Harvey paused.', 'paused', 0]);
	});

	it('begins a converted song at its start after a seek into the last one', async () => {
		await listen();
		word(10, 30);
		await isNow('jam-10');
		goOn(5);
		await expect.poll(() => decks.filter((deck) => deck.playing())).toHaveLength(1);
		word(10, 180);
		await expect.poll(() => loads.at(-1)).toContain('jam-10?format=flac&start_seconds=180');
		await isNow('jam-10');
		goOn(0.3);
		goOn(0.3);
		await expect.poll(() => loads.some((url) => url.includes('jam-11'))).toBe(true);
		expect(loads.filter((url) => url.includes('jam-11'))).toEqual([
			expect.not.stringContaining('start_seconds')
		]);
	});

	it('ignores a steer wish on the line and updates the bar lock text when steer is on', async () => {
		await listen();
		expect(playerStore.shared?.locked).toBe('Harvey picks the song');
		// Exhaust the 3 drift moves for this word, then drift once more.
		for (let i = 0; i < 3; i++) {
			goOn(11, 2);
			await tick();
		}
		goOn(11, 2);
		await tick();
		const drifted = spot()!;
		// A member wish on playing must not reset tries or pull the deck back.
		tell({
			members_steer: true,
			playing: { ...jam.playing, asked: { does: 'next', song_id: 2, at_ms: time } }
		});
		await tick();
		expect(playerStore.shared?.locked).toBe("Skip in the Jam's panel");
		expect(spot()).toBe(drifted);
	});
});
