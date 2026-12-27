import { withBasePath } from '$lib/utils/basePath';
import { isValidMbid } from '$lib/utils/formatting';

const KNOWN_LOCAL_ID_LIMIT = 512;
const VARIOUS_ARTISTS_ID = '00000000-0000-4000-8000-000000000001';
const UNKNOWN_ARTIST_ID = '00000000-0000-4000-8000-000000000002';
const PERMANENT_LOCAL_ARTIST_IDS = new Set([VARIOUS_ARTISTS_ID, UNKNOWN_ARTIST_ID]);

const knownLocalAlbumIds = new Set<string>();
const knownLocalArtistIds = new Set<string>();

function rememberLocalId(cache: Set<string>, id: string): void {
	const key = id.trim().toLowerCase();
	if (!key || cache.has(key)) return;
	if (cache.size >= KNOWN_LOCAL_ID_LIMIT) {
		const oldest = cache.values().next().value;
		if (oldest !== undefined) cache.delete(oldest);
	}
	cache.add(key);
}

export function markKnownLocalAlbumId(id: string): void {
	rememberLocalId(knownLocalAlbumIds, id);
}

export function isKnownLocalAlbumId(id: string): boolean {
	return knownLocalAlbumIds.has(id.trim().toLowerCase());
}

export function markKnownLocalArtistId(id: string): void {
	const key = id.trim().toLowerCase();
	if (!key || PERMANENT_LOCAL_ARTIST_IDS.has(key)) return;
	rememberLocalId(knownLocalArtistIds, key);
}

export function isKnownLocalArtistId(id: string): boolean {
	const key = id.trim().toLowerCase();
	return PERMANENT_LOCAL_ARTIST_IDS.has(key) || knownLocalArtistIds.has(key);
}

export function albumHref(id: string): string {
	return withBasePath(`/album/${encodeURIComponent(id)}`);
}

/**
 * Open a specific local copy on its release group's album page (`?copy=<copyId>`),
 * with optional extra query parameters such as `{ merge: '1' }`.
 */
export function albumCopyHref(
	releaseGroupMbid: string,
	copyId: string,
	extra?: Record<string, string>
): string {
	const params = new URLSearchParams({ copy: copyId, ...extra });
	return `${albumHref(releaseGroupMbid)}?${params.toString()}`;
}

export function artistHref(id: string): string {
	return withBasePath(`/artist/${encodeURIComponent(id)}`);
}

/**
 * A library album's page: the release group it owns, else its own page. A
 * guess its files contradict owns no group, so it opens as itself.
 */
export function libraryAlbumHref(album: {
	id: string;
	release_group_mbid?: string | null;
	guess_contradicted: boolean;
}): string {
	if (album.release_group_mbid && !album.guess_contradicted) {
		return albumHref(album.release_group_mbid);
	}
	markKnownLocalAlbumId(album.id);
	return albumHref(album.id);
}

export function localAlbumHref(id: string): string {
	markKnownLocalAlbumId(id);
	return albumHref(id);
}

export function localArtistHref(id: string): string {
	markKnownLocalArtistId(id);
	return artistHref(id);
}

export function albumHrefOrNull(id: string | null | undefined): string | null {
	return id ? albumHref(id) : null;
}

export function artistHrefOrNull(id: string | null | undefined): string | null {
	return id ? artistHref(id) : null;
}

/** The playing album's page: a MusicBrainz release group, or a local album on a local track. */
export function playedAlbumHref(albumId: string | null | undefined, local: boolean): string | null {
	return albumId && (isValidMbid(albumId) || local) ? albumHref(albumId) : null;
}

/** The playing track's credited artist page. */
export function playedArtistHref(artistId: string | null | undefined): string | null {
	return artistHrefOrNull(artistId);
}
