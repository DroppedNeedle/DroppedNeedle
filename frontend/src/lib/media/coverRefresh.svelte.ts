import { SvelteMap } from 'svelte/reactivity';

const tokens = new SvelteMap<string, string>();
let sequence = 0;
let preferenceEpoch = $state(0);

function normalizeKey(value: string | null | undefined): string {
	return (value ?? '').trim().toLowerCase();
}

/** Cache-busting key for a local library album's preferred cover route. */
export function albumCoverRefreshKey(albumId: string | null | undefined): string {
	const id = (albumId ?? '').trim();
	return id ? `album:${id}` : '';
}

/** Current cache-busting token for a refreshed MusicBrainz album cover, if any. */
export function coverRefreshToken(mbid: string | null | undefined): string | null {
	const key = normalizeKey(mbid);
	if (!key) return null;
	return tokens.get(key) ?? null;
}

/** Current cache-busting token for a local library album id, if any. */
export function albumCoverRefreshToken(albumId: string | null | undefined): string | null {
	const key = normalizeKey(albumCoverRefreshKey(albumId));
	if (!key) return null;
	return tokens.get(key) ?? null;
}

/** Current cover preference epoch; bumped when Prefer local cover art changes. */
export function coverPreferenceEpoch(): number {
	return preferenceEpoch;
}

/** Bump the cover preference epoch so mounted album covers reload under the new setting. */
export function bumpCoverPreferenceEpoch(): void {
	preferenceEpoch += 1;
}

/** Record that cover art changed for these MusicBrainz ids or `album:<id>` keys. */
export function bumpCoverRefresh(
	keys: ReadonlyArray<string | null | undefined>,
	token?: string | null
): void {
	const cleanToken = token?.trim() || null;
	for (const raw of keys) {
		const key = normalizeKey(raw);
		if (!key) continue;
		const previous = tokens.get(key);
		if (cleanToken && cleanToken !== previous) {
			tokens.set(key, cleanToken);
		} else {
			sequence += 1;
			tokens.set(key, cleanToken ? `${cleanToken}-${sequence}` : String(sequence));
		}
	}
}

/** Clear all recorded cover refresh tokens (for tests). */
export function clearCoverRefresh(): void {
	tokens.clear();
	sequence = 0;
	preferenceEpoch = 0;
}
