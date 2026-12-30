import { afterEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { songsToast, songsToPlay, type LibraryPlace } from './place';

const song = (id: string, place?: LibraryPlace) => ({ id, place });
const ids = (songs: { id: string }[]) => songs.map((each) => each.id);

afterEach(() => authStore.clear());

describe('the songs of an album that play together', () => {
	it('are the ones they have, with a song pressed on its own row', () => {
		const songs = [song('a', 'yours'), song('b', 'on_server'), song('c', 'yours')];
		expect(ids(songsToPlay(songs))).toEqual(['a', 'c']);
		expect(ids(songsToPlay(songs, songs[1]))).toEqual(['a', 'b', 'c']);
	});

	it('are all of them on an album that is not theirs, unless they may not play it', () => {
		const songs = [song('a', 'on_server'), song('b', 'on_server'), song('c')];
		expect(ids(songsToPlay(songs))).toEqual(['a', 'b', 'c']);

		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Someone',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'someone',
				username_display: 'Someone',
				adds_need_approval: true,
				library_mode: 'own'
			})
		);
		expect(ids(songsToPlay(songs))).toEqual(['c']);
	});
});

describe('songsToast', () => {
	it('reports both added and waiting counts for mixed batches', () => {
		expect(songsToast(['yours', 'waiting'])).toEqual({
			message: 'Added 1 track, 1 waiting for approval.',
			type: 'success'
		});
		expect(songsToast(['yours', 'yours', 'waiting'])).toEqual({
			message: 'Added 2 tracks, 1 waiting for approval.',
			type: 'success'
		});
		expect(songsToast(['waiting'])).toEqual({
			message: 'Waiting for approval.',
			type: 'info'
		});
	});
});
