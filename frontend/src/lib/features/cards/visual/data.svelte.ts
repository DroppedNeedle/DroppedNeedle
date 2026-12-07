// A Studio card's sources, read. Each source is one built-in read through
// the cards' shared reads (`bridge/reads.ts`), so a card shares its answers
// with Home and Code cards and never asks a provider. A shuffled source
// that changes each day or week reads with a seed made from the date.
import { createQuery } from '@tanstack/svelte-query';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { CardQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';
import type { VisualSource } from '../queries/cards.svelte';
import { getCardReadQueryOptions } from '../bridge/reads';
import { READ_FEED_REGISTRY, isCanonicalReadId, type CanonicalReadId } from '../runtime/manifest';
import type { DnPlayerState } from '../runtime/protocol';
import { needsBinding, SOURCE_IDS } from './document';
import { readParams } from './seed';
import { kindOf, toAnswer, type SourceAnswer } from './sources';

export type SourceState =
	| { status: 'loading' }
	| { status: 'ready'; answer: SourceAnswer }
	| { status: 'failed'; retry: () => void }
	/** Reads one artist or list the card has not been given. */
	| { status: 'unbound' }
	/** A read this viewer cannot make, or one the Studio does not draw. */
	| { status: 'unavailable' };

function readable(source: VisualSource | undefined): CanonicalReadId | null {
	if (!source || !isCanonicalReadId(source.read) || source.read === 'player.now') return null;
	if (needsBinding(source)) return null;
	if (READ_FEED_REGISTRY[source.read].adminOnly && !authStore.isAdmin) return null;
	return source.read;
}

/** The player as a now-playing source reads it, without the position that moves every second. */
function playerNow(): DnPlayerState {
	const now = playerStore.nowPlaying;
	const state = playerStore.playbackState;
	return {
		playing: state === 'playing',
		state: state === 'buffering' ? 'loading' : state,
		track: now
			? {
					id: now.trackSourceId ?? '',
					title: now.trackName ?? now.albumName,
					artist: now.artistName,
					album: now.albumName,
					album_id: now.albumId || null,
					artist_id: now.artistId ?? null,
					cover_ref: now.albumId ? { kind: 'album', id: now.albumId } : null,
					duration: 0,
					format: now.format ?? null
				}
			: null,
		progress: 0,
		duration: 0,
		queue_length: playerStore.queue.length,
		queue_index: playerStore.currentIndex
	};
}

export interface VisualData {
	/** How a source stands, by its id. */
	state(id: string | null | undefined): SourceState | null;
}

/**
 * Reads up to three sources while `getEnabled` holds. Called once while a
 * component starts, like any query.
 */
export function createVisualData(
	getSources: () => readonly VisualSource[],
	getEnabled: () => boolean = () => true
): VisualData {
	const queries = SOURCE_IDS.map((_, slot) =>
		createQuery(() => {
			const source = getSources()[slot];
			const read = readable(source);
			const params = source ? readParams(source) : {};
			const uid = authStore.user?.id;
			let options = null;
			if (read) {
				try {
					options = getCardReadQueryOptions(read, params, uid);
				} catch {
					options = null;
				}
			}
			if (!options) {
				return {
					queryKey: CardQueryKeyFactory.read(uid, source?.read ?? 'disabled', params),
					enabled: false,
					queryFn: () => Promise.resolve(undefined)
				};
			}
			return {
				...options,
				enabled: Boolean(uid && getEnabled())
			};
		})
	);

	const states = $derived.by(() => {
		const out: Record<string, SourceState> = {};
		getSources().forEach((source, slot) => {
			const kind = kindOf(source.read);
			const query = queries[slot];
			if (!kind || !query) {
				out[source.id] = { status: 'unavailable' };
			} else if (needsBinding(source)) {
				out[source.id] = { status: 'unbound' };
			} else if (kind === 'now_playing') {
				out[source.id] = { status: 'ready', answer: toAnswer(kind, playerNow()) };
			} else if (!readable(source)) {
				out[source.id] = { status: 'unavailable' };
			} else if (query.isError) {
				out[source.id] = { status: 'failed', retry: () => void query.refetch() };
			} else if (query.data === undefined) {
				out[source.id] = { status: 'loading' };
			} else {
				out[source.id] = { status: 'ready', answer: toAnswer(kind, query.data) };
			}
		});
		return out;
	});

	return {
		state: (id) => (id ? (states[id] ?? null) : null)
	};
}
