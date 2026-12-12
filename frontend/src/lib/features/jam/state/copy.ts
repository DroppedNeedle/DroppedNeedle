/**
 * The page's copy of the Jam: how one change moves it on. Every change the
 * server tells of raises the revision by one and carries what moved, so the
 * next one is taken as it is. Anything else that is newer means something was
 * missed, and the whole Jam is asked for.
 */
import type { components } from '$lib/api/v3/openapi';

/** A change of a Jam; what did not move is left out. */
export type JamChanged = components['schemas']['JamChanged'];
export type JamPerson = components['schemas']['JamPerson'];
export type JamSong = components['schemas']['JamSong'];

/** A Jam as this page holds it: a change with nothing left out. */
export type Jam = JamChanged & { people: JamPerson[]; queue: number[]; waiting: number[] };

/** The copy after a change somebody told us of, or 'ask' when it does not follow the copy held. */
export function received(held: Jam | null, change: JamChanged): Jam | 'ask' {
	if (!held || held.id !== change.id) return 'ask';
	if (change.revision <= held.revision) return held;
	if (change.revision > held.revision + 1) return 'ask';
	const queue = change.queue ?? held.queue;
	const waiting = change.waiting ?? held.waiting;
	// Known is an id a list held, not one whose song is in hand: a song that
	// lost its file has no details, and asking for it again would never end.
	const known = new Set([...held.queue, ...held.waiting, ...change.songs.map((song) => song.id)]);
	const listed = new Set([...queue, ...waiting]);
	if ([...listed].some((id) => !known.has(id))) return 'ask';
	// Songs held keep their objects: a new one would make a player load the next song again.
	const songs = [...held.songs, ...change.songs].filter((song) => listed.has(song.id));
	return { ...held, ...change, people: change.people ?? held.people, queue, waiting, songs };
}

/** The songs in play order. One that lost its file has a place and no details, so it has no row and can't play. */
export function listOf(jam: Jam): JamSong[] {
	const byId = new Map(jam.songs.map((song) => [song.id, song]));
	return jam.queue.flatMap((id) => byId.get(id) ?? []);
}

/** The songs after the line's that can play. */
export function afterLine(jam: Jam): JamSong[] {
	const line = jam.queue.indexOf(jam.playing.song_id);
	const coming = new Set(jam.queue.slice(line + 1));
	return listOf(jam).filter((song) => coming.has(song.id));
}
