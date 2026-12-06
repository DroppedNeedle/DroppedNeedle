// Canonical 27 built-in read-only feeds for `dn.read(id, params)` and visual
// cards. Every read runs through TanStack Query (`queryClient.fetchQuery`) and
// the typed v3 client so cards share cache with Home, never duplicate network
// requests, and never trigger ListenBrainz/MetaBrainz upstream calls.

import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { getHomeQueryOptions } from '$lib/features/home/queries/home.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { CardQueryKeyFactory } from '$lib/queries/featureKeys';
import { STALE_DEFAULT, STALE_LIVE, STALE_SLOW } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';
import type { CanonicalReadId } from '../runtime/manifest';
import type { DnEntityRef, DnPlayerState } from '../runtime/protocol';
import { CardBridgeError } from './errors';

type Schemas = components['schemas'];
type AlbumListSort = Schemas['AlbumListSort'];
type ArtistListSort = Schemas['ArtistListSort'];
type TrackListSort = Schemas['TrackListSort'];
type ListOrder = Schemas['ListOrder'];
type RatingMode = Schemas['RatingMode'];

export const MAX_CARD_READ_LIMIT = 24;

const MAX_U32 = 0xffff_ffff;
const ENCODED_DOT_RE = /%2e/i;

const ALBUM_SORTS = new Set<AlbumListSort>([
	'name',
	'date_added',
	'year',
	'artist',
	'random',
	'rediscover'
]);
const ARTIST_SORTS = new Set<ArtistListSort>([
	'name',
	'album_count',
	'appearance_count',
	'my_plays',
	'date_added'
]);
const TRACK_SORTS = new Set<TrackListSort>(['title', 'date_added', 'artist', 'album', 'random']);

function clampLimit(raw: unknown, fallback = 12, max = MAX_CARD_READ_LIMIT): number {
	if (typeof raw !== 'number' || !Number.isFinite(raw)) return Math.min(fallback, max);
	return Math.min(Math.max(Math.trunc(raw), 1), max);
}

function optionalInt(raw: unknown, min: number, max: number): number | undefined {
	if (typeof raw !== 'number' || !Number.isFinite(raw)) return undefined;
	const n = Math.trunc(raw);
	return n >= min && n <= max ? n : undefined;
}

function optionalString(raw: unknown, maxLen = 128): string | undefined {
	if (typeof raw !== 'string') return undefined;
	const trimmed = raw.trim();
	if (trimmed.length === 0 || trimmed.length > maxLen) return undefined;
	return trimmed;
}

function optionalBool(raw: unknown): boolean | undefined {
	return typeof raw === 'boolean' ? raw : undefined;
}

function optionalOrder(raw: unknown): ListOrder | undefined {
	return raw === 'asc' || raw === 'desc' ? raw : undefined;
}

function isSafePathId(value: string): boolean {
	return (
		value.length > 0 &&
		value.length <= 128 &&
		value !== '.' &&
		value !== '..' &&
		!ENCODED_DOT_RE.test(value) &&
		!/[/\\?#\s]/.test(value)
	);
}

function requireId(params: Record<string, unknown>, ...keys: string[]): string {
	for (const key of keys) {
		const value = optionalString(params[key], 128);
		if (value && isSafePathId(value)) return value;
	}
	throw new CardBridgeError('failed', `Missing or invalid '${keys[0]}' parameter.`);
}

function cardReadKey(userId: string | null | undefined, readId: CanonicalReadId, params?: unknown) {
	return CardQueryKeyFactory.read(userId, readId, params);
}

function browserTimeZone(): string | undefined {
	try {
		return Intl.DateTimeFormat().resolvedOptions().timeZone || undefined;
	} catch {
		return undefined;
	}
}

/**
 * Snapshot of the live audio player state exposed to `dn.player.state`,
 * `dn.read('player.now')`, and throttled `dn.on('player', ...)` pushes.
 */
export function readPlayerSnapshot(): DnPlayerState {
	const np = playerStore.nowPlaying;
	const rawState = playerStore.playbackState;
	const state: DnPlayerState['state'] = rawState === 'buffering' ? 'loading' : rawState;

	let coverRef: DnEntityRef | null = null;
	if (np?.albumId) {
		coverRef = { kind: 'album', id: np.albumId };
	}

	return {
		playing: rawState === 'playing',
		state,
		track: np
			? {
					id: np.trackSourceId ?? '',
					title: np.trackName ?? np.albumName,
					artist: np.artistName,
					album: np.albumName,
					album_id: np.albumId || null,
					artist_id: np.artistId ?? null,
					cover_ref: coverRef,
					duration: playerStore.duration,
					format: np.format ?? null
				}
			: null,
		progress: playerStore.progress,
		duration: playerStore.duration,
		queue_length: playerStore.queue.length,
		queue_index: playerStore.currentIndex
	};
}

/**
 * Dispatch one declared canonical read feed (`dn.read(id, params)`).
 * Capability checks happen in the bridge host before calling this function.
 * Never forwards a single card's unmount AbortSignal into shared `fetchQuery`
 * entries so unmounting one card never aborts a shared Home/sibling query.
 */
export async function executeCardRead(
	readId: CanonicalReadId,
	rawParams: Record<string, unknown> = {}
): Promise<unknown> {
	const userId = authStore.user?.id;
	const params = rawParams ?? {};

	switch (readId) {
		case 'player.now':
			return readPlayerSnapshot();

		case 'library.stats':
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/stats'), { signal })
			});

		case 'library.albums': {
			const query = {
				limit: clampLimit(params.limit, 12),
				offset: optionalInt(params.offset, 0, 10_000),
				seed: optionalInt(params.seed, 0, MAX_U32),
				sort:
					typeof params.sort === 'string' && ALBUM_SORTS.has(params.sort as AlbumListSort)
						? (params.sort as AlbumListSort)
						: undefined,
				order: optionalOrder(params.order),
				q: optionalString(params.q, 80),
				artist_id: optionalString(params.artist_id),
				decade: optionalInt(params.decade, 1800, 2100),
				genre: optionalString(params.genre, 80),
				year_from: optionalInt(params.year_from, 1800, 2100),
				year_to: optionalInt(params.year_to, 1800, 2100),
				lossless: optionalBool(params.lossless),
				format: optionalString(params.format, 24),
				rating: optionalInt(params.rating, 1, 5),
				rating_mode:
					params.rating_mode === 'at_least' || params.rating_mode === 'at_most'
						? (params.rating_mode as RatingMode)
						: undefined,
				favorites: optionalBool(params.favorites)
			};
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, query),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/albums', { query }), { signal })
			});
		}

		case 'library.artists': {
			const query = {
				limit: clampLimit(params.limit, 12),
				offset: optionalInt(params.offset, 0, 10_000),
				sort:
					typeof params.sort === 'string' && ARTIST_SORTS.has(params.sort as ArtistListSort)
						? (params.sort as ArtistListSort)
						: undefined,
				order: optionalOrder(params.order),
				q: optionalString(params.q, 80),
				favorites: optionalBool(params.favorites),
				include_play_stats: optionalBool(params.include_play_stats)
			};
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, query),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/artists', { query }), { signal })
			});
		}

		case 'library.tracks': {
			const query = {
				limit: clampLimit(params.limit, 12),
				offset: optionalInt(params.offset, 0, 10_000),
				seed: optionalInt(params.seed, 0, MAX_U32),
				sort:
					typeof params.sort === 'string' && TRACK_SORTS.has(params.sort as TrackListSort)
						? (params.sort as TrackListSort)
						: undefined,
				order: optionalOrder(params.order),
				q: optionalString(params.q, 80),
				album_id: optionalString(params.album_id),
				artist_id: optionalString(params.artist_id),
				genre: optionalString(params.genre, 80),
				formats: optionalString(params.formats ?? params.format, 80),
				lossless: optionalBool(params.lossless),
				favorites: optionalBool(params.favorites),
				include_play_stats: optionalBool(params.include_play_stats)
			};
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, query),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/tracks', { query }), { signal })
			});
		}

		case 'library.genres':
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/genres'), { signal })
			});

		case 'library.decades':
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/decades'), { signal })
			});

		case 'library.formats':
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/albums/formats'), { signal })
			});

		case 'library.album_tracks': {
			const id = requireId(params, 'album_id', 'id');
			const query = {
				limit: clampLimit(params.limit, MAX_CARD_READ_LIMIT),
				offset: optionalInt(params.offset, 0, 10_000)
			};
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, { id, ...query }),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/library/albums/{id}/tracks', { path: { id }, query }), { signal })
			});
		}

		case 'library.artist': {
			const id = requireId(params, 'artist_id', 'id');
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, { id }),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/library/artists/{id}', { path: { id } }), { signal })
			});
		}

		case 'library.artist_albums': {
			const id = requireId(params, 'artist_id', 'id');
			const query = { limit: clampLimit(params.limit, 12) };
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, { id, ...query }),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/library/artists/{id}/albums', { path: { id }, query }), {
						signal
					})
			});
		}

		case 'library.artist_gap': {
			const id = requireId(params, 'artist_id', 'id');
			const query = { limit: clampLimit(params.limit, 6, 12) };
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, { id, ...query }),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/library/artists/{id}/gap', { path: { id }, query }), { signal })
			});
		}

		case 'playlists.list': {
			const limit = clampLimit(params.limit, MAX_CARD_READ_LIMIT);
			const data = await queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/playlists'), { signal })
			});
			return Array.isArray(data) ? data.slice(0, limit) : data;
		}

		case 'playlists.tracks': {
			const playlistId = requireId(params, 'playlist_id', 'id');
			const limit = clampLimit(params.limit, MAX_CARD_READ_LIMIT);
			const detail = await queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, { playlistId }),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/playlists/{playlist_id}', { path: { playlist_id: playlistId } }), {
						signal
					})
			});
			return {
				id: detail.id,
				name: detail.name,
				track_count: detail.track_count,
				items: detail.tracks.slice(0, limit)
			};
		}

		case 'smart_playlists.list': {
			const limit = clampLimit(params.limit, MAX_CARD_READ_LIMIT);
			const data = await queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/smart-playlists'), { signal })
			});
			return Array.isArray(data) ? data.slice(0, limit) : data;
		}

		case 'smart_playlists.tracks': {
			const playlistId = requireId(params, 'playlist_id', 'id');
			const query = { limit: clampLimit(params.limit, MAX_CARD_READ_LIMIT) };
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, { playlistId, ...query }),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(
						v3('/api/v3/smart-playlists/{playlist_id}/tracks', {
							path: { playlist_id: playlistId },
							query
						}),
						{ signal }
					)
			});
		}

		case 'listening.recent': {
			const limit = clampLimit(params.limit, 12);
			const home = await queryClient.fetchQuery(getHomeQueryOptions(userId));
			const section = home.sections.find((s) => s.key === 'recently_played');
			const shelf = section?.content.shape === 'shelf' ? section.content.shelf : null;
			return {
				title: shelf?.title ?? 'Recently Played',
				items: (shelf?.items ?? []).slice(0, limit)
			};
		}

		case 'listening.top_albums': {
			const limit = clampLimit(params.limit, 12);
			const home = await queryClient.fetchQuery(getHomeQueryOptions(userId));
			const section = home.sections.find((s) => s.key === 'your_top_albums');
			const shelf = section?.content.shape === 'shelf' ? section.content.shelf : null;
			return {
				title: shelf?.title ?? 'Your Top Albums',
				items: (shelf?.items ?? []).slice(0, limit)
			};
		}

		case 'listening.year': {
			const year = optionalInt(params.year, 1900, 9999) ?? new Date().getFullYear();
			const zone = browserTimeZone();
			const query = zone ? { zone } : undefined;
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, { year, zone }),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) =>
					api.v3.GET(
						v3('/api/v3/me/year-in-review/{year}', { path: { year: String(year) }, query }),
						{ signal }
					)
			});
		}

		case 'discover.pick': {
			const home = await queryClient.fetchQuery(getHomeQueryOptions(userId));
			return home.discover_preview ?? null;
		}

		case 'discover.week':
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/discover/week'), { signal })
			});

		case 'discover.later': {
			const query = { limit: clampLimit(params.limit, 12) };
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, query),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/discover/later', { query }), { signal })
			});
		}

		case 'following.concerts': {
			const limit = clampLimit(params.limit, 12);
			const data = await queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/following/concerts'), { signal })
			});
			return {
				...data,
				items: data.items.slice(0, limit)
			};
		}

		case 'following.releases': {
			const query = {
				limit: clampLimit(params.limit, 12),
				days: optionalInt(params.days, 1, 365),
				include_owned: optionalBool(params.include_owned)
			};
			return queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, query),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/following/new-releases/recent', { query }), { signal })
			});
		}

		case 'requests.mine': {
			const limit = clampLimit(params.limit, MAX_CARD_READ_LIMIT);
			const data = await queryClient.fetchQuery({
				queryKey: cardReadKey(userId, readId, { mine_only: true }),
				staleTime: STALE_LIVE,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/requests/active', { query: { mine_only: true } }), { signal })
			});
			return { ...data, items: data.items.slice(0, limit) };
		}

		case 'admin.downloads': {
			if (!authStore.isAdmin) {
				throw new CardBridgeError('unavailable', 'Admin access is required to read downloads.');
			}
			const pageSize = clampLimit(params.limit, 20, MAX_CARD_READ_LIMIT);
			const status = optionalString(params.status, 32);
			const taskQuery = { page: 1, page_size: pageSize, status };
			const [summary, tasks] = await Promise.all([
				queryClient.fetchQuery({
					queryKey: cardReadKey(userId, readId, { part: 'summary' }),
					staleTime: STALE_LIVE,
					queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/downloads/activity-summary'), { signal })
				}),
				queryClient.fetchQuery({
					queryKey: cardReadKey(userId, readId, { part: 'tasks', ...taskQuery }),
					staleTime: STALE_LIVE,
					queryFn: ({ signal }) =>
						api.v3.GET(v3('/api/v3/downloads/tasks', { query: taskQuery }), { signal })
				})
			]);
			return { summary, tasks };
		}

		case 'admin.health': {
			if (!authStore.isAdmin) {
				throw new CardBridgeError('unavailable', 'Admin access is required to read server health.');
			}
			const [health, problems] = await Promise.all([
				queryClient.fetchQuery({
					queryKey: cardReadKey(userId, readId, { part: 'health' }),
					staleTime: STALE_LIVE,
					queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/system/health'), { signal })
				}),
				queryClient.fetchQuery({
					queryKey: cardReadKey(userId, readId, { part: 'problems' }),
					staleTime: STALE_LIVE,
					queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/admin/problems'), { signal })
				})
			]);
			return { health, problems };
		}
	}
}
