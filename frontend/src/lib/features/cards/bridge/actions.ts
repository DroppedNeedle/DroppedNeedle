// Click-gated host bridge actions: playback (`player.*`), allowlisted SPA
// navigation (`open`), favorites (`favorite`), and star ratings (`rate`).

import { goto } from '$app/navigation';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import {
	buildDiscoveryQueueFromLocal,
	playlistTrackToQueueItem
} from '$lib/features/player/playback/queueHelpers';
import type { QueueItem, TrackView } from '$lib/features/player/playback/types';
import { songsToPlay } from '$lib/features/library/state/place';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { toPageTrack } from '$lib/features/playlists/queries/playlistV3Adapter';
import { applyEffects, favoritesChanged, ratingsChanged } from '$lib/queries/effects';
import { authStore } from '$lib/stores/authStore.svelte';
import { withBasePath } from '$lib/utils/basePath';
import type { DnEntityRef } from '../runtime/protocol';
import { CardBridgeError } from './errors';

/** Exact singular SPA route prefixes a code card is allowed to open. */
export const ALLOWED_OPEN_ROOTS: ReadonlySet<string> = new Set([
	'library',
	'album',
	'artist',
	'playlists',
	'discover',
	'following',
	'requests',
	'downloads',
	'your-year',
	'genre',
	'popular',
	'trending',
	'your-top',
	'search'
]);

const MUTABLE_ENTITY_KINDS = new Set(['album', 'artist', 'track']);
const ENCODED_DOT_RE = /%2e/i;
const ENCODED_SLASH_RE = /%(?:2f|5c)/i;
const DUMMY_ORIGIN = 'http://x.invalid';

function validateId(raw: unknown): string {
	if (typeof raw !== 'string') {
		throw new CardBridgeError('failed', 'Entity id must be a non-empty string.');
	}
	const trimmed = raw.trim();
	if (
		trimmed.length === 0 ||
		trimmed.length > 128 ||
		trimmed === '.' ||
		trimmed === '..' ||
		ENCODED_DOT_RE.test(trimmed) ||
		/[/\\?#\s]/.test(trimmed)
	) {
		throw new CardBridgeError('failed', 'Invalid entity id.');
	}
	return trimmed;
}

/**
 * Validate a relative SPA path for `dn.open(path)` against the exact route
 * allowlist, rejecting schemes, protocol-relative URLs, raw or percent-encoded
 * dot traversal, `/api/`, and `/settings/`.
 */
export function validateOpenPath(rawPath: unknown): string {
	if (typeof rawPath !== 'string') {
		throw new CardBridgeError('failed', 'Navigation path must be a string.');
	}
	const path = rawPath.trim();
	if (
		path.length === 0 ||
		path.length > 512 ||
		!path.startsWith('/') ||
		path.startsWith('//') ||
		path.includes('\\') ||
		path.includes('..') ||
		ENCODED_DOT_RE.test(path) ||
		ENCODED_SLASH_RE.test(path) ||
		/[\r\n\0]/.test(path)
	) {
		throw new CardBridgeError('unavailable', 'Navigation path is not allowed.');
	}

	const rawPathOnly = path.split(/[?#]/, 1)[0] ?? '';
	if (rawPathOnly.includes(':')) {
		throw new CardBridgeError('unavailable', 'Navigation path may not contain a URL scheme.');
	}

	let parsed: URL;
	try {
		parsed = new URL(path, DUMMY_ORIGIN);
	} catch {
		throw new CardBridgeError('unavailable', 'Navigation path is not valid.');
	}
	if (parsed.origin !== DUMMY_ORIGIN) {
		throw new CardBridgeError('unavailable', 'Navigation path must stay same-origin.');
	}
	if (ENCODED_DOT_RE.test(parsed.pathname) || ENCODED_SLASH_RE.test(parsed.pathname)) {
		throw new CardBridgeError('unavailable', 'Navigation path contains disallowed encoding.');
	}

	const segments = parsed.pathname.split('/').filter(Boolean);
	if (segments.some((seg) => seg === '.' || seg === '..')) {
		throw new CardBridgeError('unavailable', 'Navigation path may not contain traversal segments.');
	}
	const root = segments[0] ?? '';
	if (!ALLOWED_OPEN_ROOTS.has(root)) {
		throw new CardBridgeError('unavailable', `Cards cannot navigate to '/${root}'.`);
	}

	return `${parsed.pathname}${parsed.search}${parsed.hash}`;
}

async function resolvePlayableQueue(ref: DnEntityRef, signal?: AbortSignal): Promise<QueueItem[]> {
	if (!ref || typeof ref !== 'object' || typeof ref.kind !== 'string') {
		throw new CardBridgeError('failed', 'Playable reference must include a kind and id.');
	}
	const id = validateId('id' in ref ? ref.id : '');

	switch (ref.kind) {
		case 'album': {
			const page = await api.v3.GET(
				v3('/api/v3/library/albums/{id}/tracks', { path: { id }, query: { limit: 200 } }),
				{ signal }
			);
			return buildDiscoveryQueueFromLocal(songsToPlay(page.items as TrackView[]));
		}
		case 'track': {
			const albumId = ref.album_id ? validateId(ref.album_id) : null;
			if (!albumId) {
				throw new CardBridgeError('unavailable', 'Playing a single track requires album_id.');
			}
			const page = await api.v3.GET(
				v3('/api/v3/library/albums/{id}/tracks', { path: { id: albumId }, query: { limit: 200 } }),
				{ signal }
			);
			const match = page.items.find((item) => item.id === id);
			if (!match) {
				throw new CardBridgeError('unavailable', 'Track was not found on that album.');
			}
			return buildDiscoveryQueueFromLocal([match as TrackView]);
		}
		case 'playlist': {
			const detail = await api.v3.GET(
				v3('/api/v3/playlists/{playlist_id}', { path: { playlist_id: id } }),
				{ signal }
			);
			return detail.tracks
				.map((row) => playlistTrackToQueueItem(toPageTrack(row)))
				.filter((item): item is QueueItem => item !== null);
		}
		case 'smart_playlist': {
			const page = await api.v3.GET(
				v3('/api/v3/smart-playlists/{playlist_id}/tracks', {
					path: { playlist_id: id },
					query: { limit: 200 }
				}),
				{ signal }
			);
			return buildDiscoveryQueueFromLocal(page.items as TrackView[]);
		}
		default:
			throw new CardBridgeError('unavailable', `Cannot play items of kind '${ref.kind}'.`);
	}
}

export async function executePlayerPlay(
	ref: DnEntityRef,
	shuffle: boolean,
	signal?: AbortSignal
): Promise<void> {
	const items = await resolvePlayableQueue(ref, signal);
	if (items.length === 0) {
		throw new CardBridgeError('unavailable', 'No playable tracks found for this item.');
	}
	playerStore.playQueue(items, 0, shuffle);
}

export async function executePlayerQueue(
	ref: DnEntityRef,
	next: boolean,
	signal?: AbortSignal
): Promise<void> {
	const items = await resolvePlayableQueue(ref, signal);
	if (items.length === 0) {
		throw new CardBridgeError('unavailable', 'No playable tracks found for this item.');
	}
	if (next) {
		playerStore.playMultipleNext(items);
	} else {
		playerStore.addMultipleToQueue(items);
	}
}

export function executePlayerControl(
	op: 'toggle' | 'next' | 'previous' | 'seek',
	seconds?: number
): void {
	const locked = playerStore.shared?.locked;
	if (locked && op !== 'toggle') throw new CardBridgeError('unavailable', locked);
	switch (op) {
		case 'toggle':
			playerStore.togglePlay();
			return;
		case 'next':
			playerStore.nextTrack();
			return;
		case 'previous':
			playerStore.previousTrack();
			return;
		case 'seek': {
			if (typeof seconds !== 'number' || !Number.isFinite(seconds) || seconds < 0) {
				throw new CardBridgeError('failed', 'Seek position must be a non-negative number.');
			}
			playerStore.seekTo(seconds);
		}
	}
}

export async function executeCardOpen(rawPath: unknown): Promise<void> {
	const clean = validateOpenPath(rawPath);
	await goto(withBasePath(clean));
}

export async function executeCardFavorite(
	ref: DnEntityRef,
	on: boolean,
	signal?: AbortSignal
): Promise<void> {
	if (!ref || typeof ref !== 'object' || !MUTABLE_ENTITY_KINDS.has(ref.kind)) {
		throw new CardBridgeError('unavailable', 'Only albums, artists, and tracks can be favorited.');
	}
	const itemId = validateId('id' in ref ? ref.id : '');
	await api.v3.PUT(
		v3('/api/v3/favorites/{kind}/{item_id}', { path: { kind: ref.kind, item_id: itemId } }),
		{ favorited: Boolean(on) },
		{ signal }
	);
	await applyEffects(favoritesChanged(authStore.user?.id));
}

export async function executeCardRate(
	ref: DnEntityRef,
	stars: unknown,
	signal?: AbortSignal
): Promise<void> {
	if (!ref || typeof ref !== 'object' || !MUTABLE_ENTITY_KINDS.has(ref.kind)) {
		throw new CardBridgeError('unavailable', 'Only albums, artists, and tracks can be rated.');
	}
	if (typeof stars !== 'number' || !Number.isInteger(stars) || stars < 0 || stars > 5) {
		throw new CardBridgeError('failed', 'Rating must be an integer from 0 to 5.');
	}
	const itemId = validateId('id' in ref ? ref.id : '');
	await api.v3.PUT(
		v3('/api/v3/ratings/{kind}/{item_id}', { path: { kind: ref.kind, item_id: itemId } }),
		{ rating: stars },
		{ signal }
	);
	await applyEffects(ratingsChanged(authStore.user?.id));
}
