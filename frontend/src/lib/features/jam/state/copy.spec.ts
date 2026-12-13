import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { authStore } from '$lib/stores/authStore.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { fakeApi } from '$lib/test/api';
import { askJam, currentJam, forgetJam, tellJam } from '../queries/jam.svelte';
import { received, type Jam, type JamChanged, type JamSong } from './copy';

const JAM = 'GET /api/v3/jam';

const song = (id: number): JamSong => ({
	id,
	track: {
		id: `track-${id}`,
		title: `Song ${id}`,
		artist_name: 'Artist',
		album_id: 'album',
		album_title: 'Album',
		disc_number: 1,
		track_number: id,
		format: 'flac'
	}
});

const line = (song_id: number) => ({
	player: 'page',
	song_id,
	position_ms: 0,
	at_ms: 1000,
	is_playing: true
});

const change = (revision: number, what: Partial<JamChanged> = {}): JamChanged => ({
	id: 'J',
	revision,
	now_ms: 1000,
	expires_at: 9000,
	name: "Harvey's Jam",
	songs_wait: true,
	members_steer: false,
	playing: line(1),
	songs: [],
	...what
});

const HARVEY = { id: 1, name: 'Harvey', host: true, state: 'joined' as const };
const SAM = { id: 2, name: 'Sam', host: false, state: 'joined' as const };

/** Revision 7: the queue 1 2 3, with 4 waiting. */
const held = (songs = [1, 2, 3, 4].map(song)): Jam => ({
	...change(7),
	people: [HARVEY],
	queue: [1, 2, 3],
	waiting: [4],
	songs
});

describe('one change of the Jam', () => {
	const gone = [1, 2, 4].map(song);
	const lists = (queue: number[], waiting: number[] = [4]) => ({ queue, waiting });

	it.each<[string, Jam | null, JamChanged, 'ask' | 'kept' | Partial<Jam>]>([
		['no Jam held', null, change(8), 'ask'],
		['another Jam', held(), change(8, { id: 'K' }), 'ask'],
		['the same change again', held(), change(7), 'kept'],
		['an older one', held(), change(5, lists([1])), 'kept'],
		['one was missed', held(), change(9), 'ask'],
		[
			'only the line',
			held(),
			change(8, { playing: line(2) }),
			{ ...lists([1, 2, 3]), people: [HARVEY] }
		],
		[
			'a song came in',
			held(),
			change(8, { ...lists([1, 5, 2, 3]), songs: [song(5)] }),
			lists([1, 5, 2, 3])
		],
		['a waiting one let in', held(), change(8, lists([1, 4, 2, 3], [])), lists([1, 4, 2, 3], [])],
		['a song taken out', held(), change(8, lists([1, 3])), lists([1, 3])],
		['more than 50 came in', held(), change(8, lists([1, 2, 3, 5, 6])), 'ask'],
		['a song without its details', held(gone), change(8, lists([1, 3, 2])), lists([1, 3, 2])],
		['only the people', held(), change(8, { people: [HARVEY, SAM] }), { people: [HARVEY, SAM] }]
	])('%s', (_, copy, told, then) => {
		const next = received(copy, told);

		if (then === 'ask') return expect(next).toBe('ask');
		if (then === 'kept') return expect(next).toBe(copy);
		expect(next).toMatchObject({ ...then, revision: 8, playing: told.playing });
		// The songs still listed, each the object it was.
		const { songs, queue, waiting } = next as Jam;
		const known = [...copy!.songs, ...told.songs];
		expect(songs.map((one) => one.id).sort()).toEqual(
			[...queue, ...waiting].filter((id) => known.some((one) => one.id === id)).sort()
		);
		for (const one of songs) expect(known).toContain(one);
	});
});

describe('asking for the whole Jam', () => {
	beforeEach(() => {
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
		forgetJam();
		queryClient.clear();
		authStore.clear();
	});

	it('asks again while something newer was heard meanwhile, and no more than that', async () => {
		const reads: ((jam: JamChanged | null) => void)[] = [];
		const answers = () =>
			new Promise<JamChanged | null>((resolve) => reads.push(resolve)).then((jam) => ({
				jam,
				invites: []
			}));
		const api = fakeApi({ [JAM]: answers });
		const whole = (revision: number): JamChanged => ({ ...held(), revision });

		// Two changes are missed, and two more are heard while the read is out.
		void askJam();
		await vi.waitFor(() => expect(reads).toHaveLength(1));
		tellJam(change(8));
		tellJam(change(9));
		reads[0](whole(7));
		await vi.waitFor(() => expect(reads).toHaveLength(2));
		reads[1](whole(9));
		await vi.waitFor(() => expect(currentJam()?.revision).toBe(9));
		expect(api.calls(JAM)).toHaveLength(2);

		// The next change is taken without a read, and so is one heard already. The songs
		// held stay the objects they were.
		const [first, , third] = currentJam()!.songs;
		tellJam(change(10, { queue: [1, 5, 3], waiting: [4], songs: [song(5)] }));
		tellJam(change(10, { playing: line(3) }));
		expect(currentJam()).toMatchObject({ revision: 10, playing: { song_id: 1 } });
		expect(
			currentJam()!
				.songs.slice(0, 2)
				.every((one, at) => one === [first, third][at])
		).toBe(true);

		// A Jam joined on another page: the answer from before it is not the last word.
		const asked = askJam();
		await vi.waitFor(() => expect(reads).toHaveLength(3));
		tellJam(change(3, { id: 'K' }));
		reads[2](null);
		await vi.waitFor(() => expect(reads).toHaveLength(4));
		reads[3]({ ...whole(3), id: 'K' });
		await asked;
		expect(currentJam()?.id).toBe('K');

		// An answer behind what was heard before the question is taken as it is.
		const last = askJam();
		await vi.waitFor(() => expect(reads).toHaveLength(5));
		reads[4](null);
		await last;
		expect(currentJam()).toBeNull();
		expect(api.calls(JAM)).toHaveLength(5);
	});
});
