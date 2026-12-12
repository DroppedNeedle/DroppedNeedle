/** What a Jam's songs and people are to the rest of the app. */
import { buildDiscoveryQueueFromLocal } from '$lib/features/player/playback/queueHelpers';
import type { QueueItem } from '$lib/features/player/playback/types';
import { authStore } from '$lib/stores/authStore.svelte';
import type { Jam, JamPerson, JamSong } from './copy';

// One object for each song for as long as the Jam lasts, so a list that
// changes round a song leaves its row, and a player that has it loaded, alone.
// The server never gives a song's number twice, to no other Jam either.
const items = new Map<number, QueueItem>();

/** The queue item of a Jam's song. */
export function itemOf(song: JamSong): QueueItem {
	const known = items.get(song.id);
	if (known) return known;
	const [item] = buildDiscoveryQueueFromLocal([song.track]);
	items.set(song.id, item);
	return item;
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

/** The caller among the Jam's people. */
export const meIn = (jam: Jam): JamPerson | undefined =>
	jam.people.find((person) => person.user_id === authStore.user?.id);

export const hosts = (jam: Jam): boolean => !!meIn(jam)?.host;

/**
 * Who asked for a song: "You" or a name. Null for the host's own, and for one
 * whose asker is no longer in the Jam.
 */
export function whoAsked(jam: Jam, song: JamSong): string | null {
	const asker = jam.people.find((person) => person.id === song.added_by);
	if (!asker || asker.host) return null;
	return asker.user_id === authStore.user?.id ? 'You' : asker.name;
}
