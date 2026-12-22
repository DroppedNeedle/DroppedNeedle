/** Adding songs to the Jam from anywhere in the app, and saying what became of them. */
import type { QueueItem } from '$lib/features/player/playback/types';
import { libraryTrackId } from '$lib/features/player/state/skipByRating.svelte';
import { toastStore } from '$lib/stores/toast';
import { addJamSongs, currentJam, hosts, sayJamFailed } from '../queries/jam.svelte';
import type { Jam, JamChanged } from './copy';
import { hostOf } from './jamItems';

/** The songs a Jam takes: the one playing, those after it and those that wait. */
export const MOST_SONGS = 500;
const FULL = 'The Jam is full (500 songs)';

const roomIn = ({ queue, waiting, playing }: Jam) =>
	MOST_SONGS - (queue.length - Math.max(0, queue.indexOf(playing.song_id))) - waiting.length;

const songs = (count: number) => `${count} song${count === 1 ? '' : 's'}`;

/** An item the Jam takes: a library track, not a preview. */
export const takesSong = (item: QueueItem): boolean =>
	!item.isPreview && libraryTrackId(item) !== null;

/**
 * Adds the songs the library has, as many as fit, and says so; the host's
 * `next` go right after the one playing. Answers the change, or null when
 * none went in.
 */
export async function addToJam(items: QueueItem[], next = false): Promise<JamChanged | null> {
	const jam = currentJam();
	if (!jam) return null;
	const ids = items.filter(takesSong).flatMap((item) => libraryTrackId(item) ?? []);
	const room = roomIn(jam);
	if (ids.length === 0 || room <= 0) {
		toastStore.notify(ids.length ? FULL : 'Only songs in your library can go in a Jam', 'info');
		return null;
	}
	const sent = ids.slice(0, room);
	try {
		const answer = await addJamSongs(sent, next);
		// Past 50 new songs the answer names none of them.
		const added = answer.songs.length || sent.length;
		const waits = answer.songs.length
			? !!answer.waiting?.includes(answer.songs[0].id)
			: answer.songs_wait && !hosts(jam);
		say(jam, added, waits, items.length - added, ids.length > room);
		return answer;
	} catch (error) {
		sayJamFailed(error, "Couldn't add to the Jam");
		return null;
	}
}

/** One sentence for what went in, and a second for what stayed out. */
function say(jam: Jam, added: number, waits: boolean, out: number, full: boolean): void {
	const host = `${hostOf(jam)}'s OK`;
	if (out > 0) {
		const went = waits ? `${songs(added)} waiting for ${host}` : `${added} added`;
		const stayed = `${out} ${out === 1 ? "isn't" : "aren't"} in your library`;
		return toastStore.notify(`${went}. ${full ? FULL : stayed}.`, 'info');
	}
	if (waits) {
		const what = added === 1 ? 'Waiting' : `${songs(added)} waiting`;
		return toastStore.notify(`${what} for ${host}`, 'info');
	}
	toastStore.notify(
		added === 1 ? 'Added to the Jam' : `${songs(added)} added to the Jam`,
		'success'
	);
}
