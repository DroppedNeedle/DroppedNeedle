import { onTestFinished, vi } from 'vitest';
import type { RouteData } from '$lib/test/api';
import { authStore, type AuthUser } from '$lib/stores/authStore.svelte';
import type { QueueItem } from '$lib/features/player/playback/types';

export type LibraryTrack = RouteData<'GET /api/v3/library/tracks'>['items'][number];
export type LibraryAlbum = RouteData<'GET /api/v3/library/albums'>['items'][number];

const DEFAULT_NAMES: Record<AuthUser['role'], string> = {
	admin: 'Admin',
	trusted: 'Trusted',
	user: 'Listener'
};

/**
 * Sign in as a test user and automatically clear `authStore` when the test
 * finishes so session state never leaks into the next test.
 */
export function signInAs(
	role: AuthUser['role'] = 'user',
	overrides: Partial<AuthUser> = {}
): AuthUser {
	const id = overrides.id ?? `${role}-1`;
	const displayName = overrides.display_name ?? DEFAULT_NAMES[role];
	const user: AuthUser = {
		id,
		display_name: displayName,
		role,
		email: null,
		avatar_url: null,
		username: id,
		username_display: displayName,
		providers: [],
		...overrides
	};
	authStore.setUser(user);
	onTestFinished(() => authStore.clear());
	return user;
}

/** Build a typed library track fixture (`GET /api/v3/library/tracks` item). */
export function makeTrack(overrides: Partial<LibraryTrack> = {}): LibraryTrack {
	const id = overrides.id ?? 'track-1';
	return {
		id,
		title: 'Track One',
		album_id: 'album-1',
		row_revision: 1,
		album_title: 'First Light',
		artist_id: 'artist-1',
		artist_name: 'Aurora',
		album_artist_id: 'artist-1',
		album_artist_name: 'Aurora',
		disc_number: 1,
		track_number: 1,
		year: 2024,
		genre: null,
		duration_seconds: 210,
		format: 'flac',
		bit_rate: null,
		sample_rate: null,
		bit_depth: null,
		channels: null,
		file_size_bytes: 1024,
		date_added: 1,
		cover_available: false,
		art_missing: true,
		favorite: false,
		place: 'yours',
		...overrides
	};
}

/** Build a typed library album fixture (`GET /api/v3/library/albums` item). */
export function makeAlbum(overrides: Partial<LibraryAlbum> = {}): LibraryAlbum {
	const id = overrides.id ?? 'album-1';
	return {
		id,
		title: 'First Light',
		artist_name: 'Aurora',
		artist_id: 'artist-1',
		release_group_mbid: null,
		release_mbid: null,
		artist_mbid: null,
		identity_state: 'local_only',
		guess_contradicted: false,
		track_count: 10,
		total_duration_seconds: 2400,
		total_size_bytes: 1_048_576,
		format: 'flac',
		year: 2024,
		is_compilation: false,
		cover_available: false,
		art_missing: true,
		favorite: false,
		place: 'yours',
		date_added: 1,
		contribution_id: null,
		contribution_state: null,
		...overrides
	};
}

/** Build a player `QueueItem` fixture. */
export function makeQueueItem(overrides: Partial<QueueItem> = {}): QueueItem {
	const id = overrides.trackSourceId ?? 'track-1';
	return {
		trackSourceId: id,
		trackName: 'Test Track',
		artistName: 'Test Artist',
		trackNumber: 1,
		albumId: 'album-1',
		albumName: 'Test Album',
		coverUrl: null,
		sourceType: 'local',
		...overrides
	};
}

/**
 * Install an in-memory `localStorage` stub with Vitest spies on `globalThis`.
 * Safe to call either at module scope or inside a test/hook.
 */
export function stubLocalStorage(initial: Record<string, string> = {}) {
	const store = new Map<string, string>(Object.entries(initial));
	const storage = {
		getItem: vi.fn((key: string) => store.get(key) ?? null),
		setItem: vi.fn((key: string, value: string) => {
			store.set(key, String(value));
		}),
		removeItem: vi.fn((key: string) => {
			store.delete(key);
		}),
		clear: vi.fn(() => {
			store.clear();
		}),
		key: vi.fn((index: number) => [...store.keys()][index] ?? null),
		get length() {
			return store.size;
		},
		store
	};
	vi.stubGlobal('localStorage', storage);
	return storage;
}
