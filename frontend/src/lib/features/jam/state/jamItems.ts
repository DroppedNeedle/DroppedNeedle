/** What a Jam's songs and people are to the rest of the app. */
import { buildDiscoveryQueueFromLocal } from '$lib/features/player/playback/queueHelpers';
import type { QueueItem } from '$lib/features/player/playback/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { listOf, type Jam, type JamPerson, type JamSong } from './copy';

// One object for each song for as long as the Jam lasts, so a list that
// changes round a song leaves its row, and a player that has it loaded, alone.
// The server never gives a song's number twice, to no other Jam either.
const items = new Map<number, QueueItem>();

/** The queue item of a Jam's song. */
export function itemOf(song: JamSong): QueueItem {
	const known = items.get(song.id);
	if (known) return known;
	const [built] = buildDiscoveryQueueFromLocal([song.track]);
	// Its entry is given here: the player copies an item that has none, each time.
	const item = { ...built, entryId: `jam-${song.id}` };
	items.set(song.id, item);
	return item;
}

/**
 * The host's own queue items stand in for the songs a new Jam made of them, so
 * a player that has them loaded goes on. The first is always the first; any
 * other may have stayed out.
 */
export function standIn(jam: Jam, own: QueueItem[]): void {
	let from = 0;
	for (const song of listOf(jam)) {
		const is = (item: QueueItem) =>
			item.sourceType === 'local' && item.trackSourceId === song.track.id;
		const at =
			song.id === jam.playing.song_id ? 0 : own.findIndex((item, i) => i >= from && is(item));
		if (at < 0) continue;
		items.set(song.id, own[at]);
		from = at + 1;
	}
}

export const forgetItems = (): void => items.clear();

// What the server calls someone who never chose a display name.
const UNNAMED = 'No display name';

/** A host's name in a sentence, or at its `start`; one with no name is the host. */
export function hostName(name: string, start = false): string {
	if (name !== UNNAMED) return name;
	return start ? 'The host' : 'the host';
}

export const hostOf = (jam: Jam, start = false): string =>
	hostName(jam.people.find((person) => person.host)?.name ?? UNNAMED, start);

/** A person's name in a list. */
export const nameOf = ({ host, name }: JamPerson): string => (host ? hostName(name, true) : name);

export interface SongAsker {
	text: string;
	suffix?: string;
}

/**
 * Who asked for a song: "You" or a name, with ` (guest)` kept separate so a
 * long guest name truncates without cutting the label off. Null for the host's
 * own, and for one whose asker is no longer in the Jam.
 */
export function whoAsked(jam: Jam, song: JamSong): SongAsker | null {
	const asker = jam.people.find((person) => person.id === song.added_by);
	if (!asker || asker.host) return null;
	if (asker.user_id && asker.user_id === authStore.user?.id) return { text: 'You' };
	return asker.user_id ? { text: asker.name } : { text: asker.name, suffix: ' (guest)' };
}
