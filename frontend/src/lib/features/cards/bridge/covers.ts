// Host cover proxy for `dn.cover(ref, { size })`. Strictly resolves entity
// references to DroppedNeedle's own artwork routes (never arbitrary URLs),
// refuses `image/svg+xml`, enforces a 2 MiB size ceiling, and returns a raw
// `{ mime, buffer }` payload for zero-copy MessagePort transfer.

import { api } from '$lib/api/client';
import { albumArtworkPath, artistArtworkPath, coverPath } from '$lib/api/covers';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import {
	CARD_MAX_COVER_BYTES,
	type DnCoverResponse,
	type DnCoverSize,
	type DnEntityRef
} from '../runtime/protocol';
import { CardBridgeError } from './errors';

type RemoteSourceName = components['schemas']['SourceName'];

const REMOTE_SOURCES = new Set<RemoteSourceName>(['navidrome', 'jellyfin', 'plex']);
const ENCODED_DOT_RE = /%2e/i;

function normalizeId(raw: unknown): string | null {
	if (typeof raw !== 'string') return null;
	const trimmed = raw.trim();
	if (
		trimmed.length === 0 ||
		trimmed.length > 256 ||
		trimmed === '.' ||
		trimmed === '..' ||
		ENCODED_DOT_RE.test(trimmed) ||
		/[/\\?#\s]/.test(trimmed)
	) {
		return null;
	}
	return trimmed;
}

export function normalizeCoverSize(size: unknown): DnCoverSize {
	return size === 500 ? 500 : 250;
}

export function resolveCoverRoute(ref: DnEntityRef, size: DnCoverSize = 250): string | null {
	if (!ref || typeof ref !== 'object' || typeof ref.kind !== 'string') return null;
	if ('art_missing' in ref && ref.art_missing) return null;

	const px = normalizeCoverSize(size);

	switch (ref.kind) {
		case 'album': {
			const rg = normalizeId(ref.release_group_mbid);
			if (rg) return coverPath('release-group', rg, px);
			const id = normalizeId(ref.id);
			return id ? albumArtworkPath(id, undefined, px) : null;
		}
		case 'artist': {
			const mbid = normalizeId(ref.mbid);
			if (mbid) return coverPath('artist', mbid, px);
			const id = normalizeId(ref.id);
			return id ? artistArtworkPath(id, px) : null;
		}
		case 'track': {
			const albumId = normalizeId(ref.album_id);
			return albumId ? albumArtworkPath(albumId, undefined, px) : null;
		}
		case 'playlist': {
			const id = normalizeId(ref.id);
			return id ? v3('/api/v3/playlists/{playlist_id}/cover', { path: { playlist_id: id } }) : null;
		}
		case 'release_group': {
			const id = normalizeId(ref.id);
			return id ? coverPath('release-group', id, px) : null;
		}
		case 'release': {
			const id = normalizeId(ref.id);
			return id ? coverPath('release', id, px) : null;
		}
		case 'remote_image': {
			const id = normalizeId(ref.id);
			if (!id || !REMOTE_SOURCES.has(ref.source as RemoteSourceName)) return null;
			return v3('/api/v3/remotes/{source}/images/{id}', {
				path: { source: ref.source as RemoteSourceName, id },
				query: { size: px }
			});
		}
		default:
			return null;
	}
}

export async function fetchCardCover(
	ref: DnEntityRef,
	size: DnCoverSize = 250,
	signal?: AbortSignal
): Promise<DnCoverResponse | null> {
	const route = resolveCoverRoute(ref, size);
	if (!route) return null;

	const res = await api.raw(route, { signal, timeoutMs: 10_000 });
	if (res.status === 404 || res.status === 204 || !res.ok) {
		return null;
	}

	const rawMime =
		(res.headers.get('content-type') ?? '').split(';', 1)[0]?.trim().toLowerCase() ?? '';
	if (!rawMime.startsWith('image/') || rawMime === 'image/svg+xml') {
		return null;
	}

	const contentLength = Number(res.headers.get('content-length') ?? '0');
	if (Number.isFinite(contentLength) && contentLength > CARD_MAX_COVER_BYTES) {
		throw new CardBridgeError('too_big', 'Cover image exceeds the 2 MiB bridge limit.');
	}

	const buffer = await res.arrayBuffer();
	if (buffer.byteLength === 0) return null;
	if (buffer.byteLength > CARD_MAX_COVER_BYTES) {
		throw new CardBridgeError('too_big', 'Cover image exceeds the 2 MiB bridge limit.');
	}

	return { mime: rawMime, buffer };
}
