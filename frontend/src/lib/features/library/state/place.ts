import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';

// Where an album or a song stands in the caller's library, and what follows
// from it: the one copy of these rules for every screen.

export type LibraryPlace = components['schemas']['LibraryPlace'];

/** An item's place; a source with none reads the server's holdings as the caller's. */
export function placeOf(item: { place?: LibraryPlace | null; in_library?: boolean }): LibraryPlace {
	return item.place ?? (item.in_library ? 'yours' : 'not_held');
}

/** On the server but not the caller's (yet): it gets the place mark, not the library badge. */
export function notMine(place: LibraryPlace | undefined): place is 'on_server' | 'waiting' {
	return place === 'on_server' || place === 'waiting';
}

/** Whether the caller may play it: not while it waits, nor off their library while restricted. */
export function mayPlay(place: LibraryPlace | undefined): boolean {
	return place !== 'waiting' && !(place === 'on_server' && authStore.restricted);
}

/**
 * The songs of one album that play together: the caller's own, or all they
 * may play when none is theirs. `pressed` is a song played from its own row,
 * which comes along though it is not theirs.
 */
export function songsToPlay<T extends { place?: LibraryPlace }>(songs: T[], pressed?: T): T[] {
	if (!songs.some((song) => song.place === 'yours')) {
		return songs.filter((song) => mayPlay(song.place));
	}
	return songs.filter((song) => song.place === 'yours' || song === pressed);
}

/** The add button's word: Ask when the caller's adds wait. */
export function addWord(): 'Ask' | 'Add' {
	return authStore.restricted ? 'Ask' : 'Add';
}

/** The add button's accessible name. */
export function addLabel(title: string): string {
	return `${authStore.restricted ? 'Ask to add' : 'Add'} ${title} to your library`;
}

/** What an admin is asked when a removal from the server would take someone else's music. */
export const FOR_EVERYONE =
	"Other listeners hold tracks here in their libraries. Removing these files from the server takes them out of everyone's library.";

/** What an add of songs the server holds says, from where they stand now. */
export function songsToast(places: LibraryPlace[]): ReturnType<typeof placeToast> {
	const added = places.filter((place) => place === 'yours').length;
	const waiting = places.filter((place) => place === 'waiting').length;
	if (added === 0 && waiting === 0) {
		return { message: "The server doesn't have that song.", type: 'info' };
	}
	if (added > 0 && waiting > 0) {
		return {
			message: `Added ${added.toLocaleString()} ${added === 1 ? 'track' : 'tracks'}, ${waiting.toLocaleString()} waiting for approval.`,
			type: 'success'
		};
	}
	return added > 0
		? { message: 'Added to your library.', type: 'success' }
		: { message: 'Waiting for approval.', type: 'info' };
}

/** What an add of albums the server holds says, from where they stand now. */
export function placeToast(places: LibraryPlace[]): {
	message: string;
	type: 'success' | 'info';
} {
	const held = places.filter((place) => place !== 'not_held');
	if (held.length === 0) return { message: "The server doesn't have that album.", type: 'info' };
	if (held.length === 1) {
		if (held[0] === 'waiting') return { message: 'Waiting for approval.', type: 'info' };
		return { message: 'Added to your library.', type: 'success' };
	}
	const added = held.filter((place) => place === 'yours').length;
	const waiting = held.filter((place) => place === 'waiting').length;
	return bulkPlaceToast(added, waiting);
}

/** What a bulk add from the server view says from its counts. */
export function bulkPlaceToast(
	added: number,
	waiting: number
): {
	message: string;
	type: 'success' | 'info';
} {
	if (added === 0 && waiting === 0) {
		return {
			message: authStore.restricted
				? 'Everything matching is already in your library or waiting for approval.'
				: 'Everything matching is already in your library.',
			type: 'info'
		};
	}
	if (waiting > 0 && added === 0) {
		return {
			message:
				waiting === 1
					? 'Waiting for approval.'
					: `Asked to add ${waiting.toLocaleString()} albums. Waiting for approval.`,
			type: 'info'
		};
	}
	if (added > 0 && waiting === 0) {
		return {
			message:
				added === 1
					? 'Added to your library.'
					: `Added ${added.toLocaleString()} albums to your library.`,
			type: 'success'
		};
	}
	return {
		message: `Added ${added.toLocaleString()} ${added === 1 ? 'album' : 'albums'}, ${waiting.toLocaleString()} waiting for approval.`,
		type: 'success'
	};
}
