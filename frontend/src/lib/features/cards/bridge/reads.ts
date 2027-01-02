// Canonical 30 built-in read-only feeds for `dn.read(id, params)` and visual
// cards. Every read runs through TanStack Query (`queryClient.fetchQuery`) and
// the typed v3 client so cards share cache with Home, never duplicate network
// requests, and never trigger ListenBrainz/MetaBrainz upstream calls.

import type { QueryKey, QueryMeta } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { DiscoverQueryKeyFactory } from '$lib/features/discover/queries/DiscoverQueryKeyFactory';
import { LATER_PAGE } from '$lib/features/discover/queries/later.svelte';
import { getWeekQueryOptions } from '$lib/features/discover/queries/week.svelte';
import { DownloadQueryKeyFactory } from '$lib/features/downloads/queries/DownloadQueryKeyFactory';
import { FollowQueryKeyFactory } from '$lib/features/following/queries/FollowQueryKeyFactory';
import { getHomeQueryOptions } from '$lib/features/home/queries/home.svelte';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { playbackTelemetry } from '$lib/features/player/state/playbackTelemetry.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { queueDjModeChoice } from '$lib/features/player/state/queueDjMode.svelte';
import { PlaylistQueryKeyFactory } from '$lib/features/playlists/queries/PlaylistQueryKeyFactory';
import { RequestQueryKeyFactory } from '$lib/features/requests/queries/RequestQueryKeyFactory';
import { queryClient } from '$lib/queries/QueryClient';
import {
	CardQueryKeyFactory,
	ProblemsQueryKeyFactory,
	SoundQueryKeyFactory,
	SystemQueryKeyFactory,
	YearReviewQueryKeyFactory
} from '$lib/queries/featureKeys';
import { PERSIST } from '$lib/queries/persistedCache';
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
type TaskStatus = Schemas['TaskStatus'];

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
const TASK_STATUSES = new Set<TaskStatus>([
	'queued',
	'downloading',
	'processing',
	'completed',
	'partial',
	'failed',
	'cancelled'
]);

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

const LOSSLESS_CODECS = new Set([
	'flac',
	'alac',
	'wav',
	'aiff',
	'aif',
	'ape',
	'wv',
	'wavpack',
	'pcm',
	'dsd',
	'dsf',
	'dff'
]);

function deriveSignalPathTier(): string | null {
	const np = playerStore.nowPlaying;
	if (!np) return null;
	const loudness = playbackTelemetry.currentLoudness;
	if (loudness?.transcode_verdict === 'suspect') return 'suspect';
	if (np.isPreview || np.sourceType === 'preview') return 'preview';
	if (np.sourceType === 'youtube') return 'youtube';
	if (playerStore.converting || playbackTelemetry.transcodeFormat) return 'transcoded';
	const codec = np.format?.trim().toLowerCase() ?? '';
	if (LOSSLESS_CODECS.has(codec)) {
		return (np.bitDepth ?? 0) > 16 || (np.sampleRate ?? 0) > 48_000 ? 'hi_res' : 'lossless';
	}
	return codec ? 'lossy' : 'direct';
}

/**
 * Snapshot of the live audio player state exposed to `dn.player.state`,
 * `dn.read('player.now')`, and throttled `dn.on('player', ...)` pushes.
 */
export function readPlayerSnapshot(): DnPlayerState {
	const np = playerStore.nowPlaying;
	const rawState = playerStore.playbackState;
	const state: DnPlayerState['state'] = rawState === 'buffering' ? 'loading' : rawState;
	const loudness = playbackTelemetry.currentLoudness;
	const drScore = loudness?.dr_score != null ? Math.round(loudness.dr_score * 10) / 10 : null;
	const lufs =
		loudness?.track_gain_db != null ? Math.round((-18 - loudness.track_gain_db) * 10) / 10 : null;
	const djValue = queueDjModeChoice.value;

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
					format: np.format ?? null,
					codec: np.format ?? null,
					bitDepth: np.bitDepth ?? null,
					sampleRate: np.sampleRate ?? null,
					channels: np.audioChannels ?? null,
					drScore,
					lufs,
					signalPathTier: deriveSignalPathTier()
				}
			: null,
		progress: playerStore.progress,
		duration: playerStore.duration,
		queue_length: playerStore.queue.length,
		queue_index: playerStore.currentIndex,
		djMode: djValue === 'off' ? null : djValue
	};
}

export interface CardReadQueryOptions {
	readonly queryKey: QueryKey;
	readonly staleTime: number;
	readonly meta?: QueryMeta;
	readonly refetchOnWindowFocus?: boolean;
	readonly queryFn: (context: { signal: AbortSignal }) => Promise<unknown>;
	readonly select?: (data: unknown) => unknown;
}

/**
 * Builds TanStack Query options for a single-query canonical card read,
 * reusing canonical feature query keys (and matching `staleTime`/`meta`)
 * wherever endpoint and response shape match an existing feature query.
 * Returns `null` for live player snapshots (`player.now`) and multi-query
 * admin composites (`admin.downloads`, `admin.health`).
 */
export function getCardReadQueryOptions(
	readId: CanonicalReadId,
	rawParams: Record<string, unknown> = {},
	userId: string | null | undefined = authStore.user?.id
): CardReadQueryOptions | null {
	const params = rawParams ?? {};

	switch (readId) {
		case 'player.now':
		case 'admin.downloads':
		case 'admin.health':
		case 'admin.audio_health':
			return null;

		case 'sound.clock': {
			const tz = browserTimeZone();
			return {
				queryKey: SoundQueryKeyFactory.clock(userId, tz ?? null),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/sound/clock', tz ? { query: { tz } } : {}), { signal })
			};
		}

		case 'sound.tags': {
			const view: Schemas['SoundViewScope'] = params.view === 'server' ? 'server' : 'mine';
			const selected = optionalString(params.selected, 128);
			const selectedList = selected
				? selected
						.split(',')
						.map((s) => s.trim())
						.filter(Boolean)
						.slice(0, 3)
				: [];
			return {
				queryKey: SoundQueryKeyFactory.tags(userId, view, selectedList),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(
						v3('/api/v3/sound/tags', {
							query: {
								view,
								...(selectedList.length > 0 ? { selected: selectedList.join(',') } : {})
							}
						}),
						{ signal }
					)
			};
		}

		case 'library.stats':
			return {
				queryKey: LibraryQueryKeyFactory.catalog.stats(userId),
				meta: PERSIST,
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/stats'), { signal })
			};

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
			return {
				queryKey: cardReadKey(userId, readId, query),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/albums', { query }), { signal })
			};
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
			return {
				queryKey: cardReadKey(userId, readId, query),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/artists', { query }), { signal })
			};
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
			return {
				queryKey: cardReadKey(userId, readId, query),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/tracks', { query }), { signal })
			};
		}

		case 'library.genres':
			return {
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/genres'), { signal })
			};

		case 'library.decades':
			return {
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/decades'), { signal })
			};

		case 'library.formats':
			return {
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/albums/formats'), { signal })
			};

		case 'library.album_tracks': {
			const id = requireId(params, 'album_id', 'id');
			const offset = optionalInt(params.offset, 0, 10_000);
			const query = {
				limit: clampLimit(params.limit, MAX_CARD_READ_LIMIT),
				...(offset !== undefined ? { offset } : {})
			};
			return {
				queryKey: LibraryQueryKeyFactory.catalog.albumTracks(userId, id, query),
				meta: PERSIST,
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/library/albums/{id}/tracks', { path: { id }, query }), { signal })
			};
		}

		case 'library.artist': {
			const id = requireId(params, 'artist_id', 'id');
			return {
				queryKey: LibraryQueryKeyFactory.catalog.artistDetail(userId, id),
				meta: PERSIST,
				staleTime: STALE_DEFAULT,
				queryFn: async ({ signal }) =>
					(await api.v3.GET(v3('/api/v3/library/artists/{id}', { path: { id } }), { signal })) ??
					null,
				select: (artist) => {
					if (artist === null) {
						throw new CardBridgeError('unavailable', 'That artist is not in the library.');
					}
					return artist;
				}
			};
		}

		case 'library.artist_albums': {
			const id = requireId(params, 'artist_id', 'id');
			const query = { limit: clampLimit(params.limit, 12) };
			return {
				queryKey: LibraryQueryKeyFactory.catalog.artistAlbums(userId, id, query),
				meta: PERSIST,
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/library/artists/{id}/albums', { path: { id }, query }), {
						signal
					})
			};
		}

		case 'library.artist_gap': {
			const id = requireId(params, 'artist_id', 'id');
			const limit = clampLimit(params.limit, 6, 12);
			const query = { limit };
			return {
				queryKey:
					limit === 6
						? LibraryQueryKeyFactory.catalog.artistGap(userId, id)
						: cardReadKey(userId, readId, { id, ...query }),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/library/artists/{id}/gap', { path: { id }, query }), { signal })
			};
		}

		case 'playlists.list': {
			const limit = clampLimit(params.limit, MAX_CARD_READ_LIMIT);
			return {
				queryKey: cardReadKey(userId, readId),
				staleTime: STALE_LIVE,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/playlists'), { signal }),
				select: (data) => (Array.isArray(data) ? data.slice(0, limit) : data)
			};
		}

		case 'playlists.tracks': {
			const playlistId = requireId(params, 'playlist_id', 'id');
			const limit = clampLimit(params.limit, MAX_CARD_READ_LIMIT);
			return {
				queryKey: PlaylistQueryKeyFactory.detail(userId, playlistId),
				staleTime: STALE_LIVE,
				refetchOnWindowFocus: false,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/playlists/{playlist_id}', { path: { playlist_id: playlistId } }), {
						signal
					}),
				select: (raw) => {
					const detail = raw as Schemas['PlaylistDetail'];
					return {
						id: detail.id,
						name: detail.name,
						track_count: detail.track_count,
						items: detail.tracks.slice(0, limit)
					};
				}
			};
		}

		case 'smart_playlists.list': {
			const limit = clampLimit(params.limit, MAX_CARD_READ_LIMIT);
			return {
				queryKey: PlaylistQueryKeyFactory.smartList(userId),
				staleTime: STALE_LIVE,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/smart-playlists'), { signal }),
				select: (data) => (Array.isArray(data) ? data.slice(0, limit) : data)
			};
		}

		case 'smart_playlists.tracks': {
			const playlistId = requireId(params, 'playlist_id', 'id');
			const query = { limit: clampLimit(params.limit, MAX_CARD_READ_LIMIT) };
			return {
				queryKey: cardReadKey(userId, readId, { playlistId, ...query }),
				staleTime: STALE_LIVE,
				queryFn: ({ signal }) =>
					api.v3.GET(
						v3('/api/v3/smart-playlists/{playlist_id}/tracks', {
							path: { playlist_id: playlistId },
							query
						}),
						{ signal }
					)
			};
		}

		case 'listening.recent': {
			const limit = clampLimit(params.limit, 12);
			const homeOptions = getHomeQueryOptions(userId);
			const fetchHomeFn = homeOptions.queryFn;
			return {
				queryKey: homeOptions.queryKey,
				staleTime: STALE_SLOW,
				meta: homeOptions.meta,
				queryFn: async (ctx) =>
					typeof fetchHomeFn === 'function' ? await fetchHomeFn(ctx as never) : null,
				select: (raw) => {
					const home = raw as Schemas['HomeResponse'];
					const section = home.sections.find((s) => s.key === 'recently_played');
					const shelf = section?.content.shape === 'shelf' ? section.content.shelf : null;
					return {
						title: shelf?.title ?? 'Recently Played',
						items: (shelf?.items ?? []).slice(0, limit)
					};
				}
			};
		}

		case 'listening.top_albums': {
			const limit = clampLimit(params.limit, 12);
			const homeOptions = getHomeQueryOptions(userId);
			const fetchHomeFn = homeOptions.queryFn;
			return {
				queryKey: homeOptions.queryKey,
				staleTime: STALE_SLOW,
				meta: homeOptions.meta,
				queryFn: async (ctx) =>
					typeof fetchHomeFn === 'function' ? await fetchHomeFn(ctx as never) : null,
				select: (raw) => {
					const home = raw as Schemas['HomeResponse'];
					const section = home.sections.find((s) => s.key === 'your_top_albums');
					const shelf = section?.content.shape === 'shelf' ? section.content.shelf : null;
					return {
						title: shelf?.title ?? 'Your Top Albums',
						items: (shelf?.items ?? []).slice(0, limit)
					};
				}
			};
		}

		case 'listening.year': {
			const year = optionalInt(params.year, 1900, 9999) ?? new Date().getFullYear();
			const zone = browserTimeZone();
			const query = zone ? { zone } : undefined;
			return {
				queryKey: YearReviewQueryKeyFactory.year(userId, year, zone ?? ''),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) =>
					api.v3.GET(
						v3('/api/v3/me/year-in-review/{year}', { path: { year: String(year) }, query }),
						{ signal }
					)
			};
		}

		case 'discover.pick': {
			const homeOptions = getHomeQueryOptions(userId);
			const fetchHomeFn = homeOptions.queryFn;
			return {
				queryKey: homeOptions.queryKey,
				staleTime: STALE_SLOW,
				meta: homeOptions.meta,
				queryFn: async (ctx) =>
					typeof fetchHomeFn === 'function' ? await fetchHomeFn(ctx as never) : null,
				select: (raw) => (raw as Schemas['HomeResponse']).discover_preview ?? null
			};
		}

		case 'discover.week': {
			const weekOptions = getWeekQueryOptions(userId);
			const fetchWeekFn = weekOptions.queryFn;
			return {
				queryKey: weekOptions.queryKey,
				staleTime: STALE_SLOW,
				meta: weekOptions.meta,
				refetchOnWindowFocus: false,
				queryFn: async (ctx) =>
					typeof fetchWeekFn === 'function' ? await fetchWeekFn(ctx as never) : null
			};
		}

		case 'discover.later': {
			const limit = clampLimit(params.limit, 12);
			return {
				queryKey: DiscoverQueryKeyFactory.v3.later(userId),
				staleTime: STALE_DEFAULT,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/discover/later', { query: { limit: LATER_PAGE } }), { signal }),
				select: (raw) => {
					const data = raw as Schemas['Page_LaterAlbum'];
					return { ...data, items: data.items.slice(0, limit) };
				}
			};
		}

		case 'following.concerts': {
			const limit = clampLimit(params.limit, 12);
			return {
				queryKey: FollowQueryKeyFactory.concerts(userId),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/following/concerts'), { signal }),
				select: (raw) => {
					const data = raw as Schemas['ConcertsResponse'];
					return { ...data, items: data.items.slice(0, limit) };
				}
			};
		}

		case 'following.releases': {
			const query = {
				limit: clampLimit(params.limit, 12),
				days: optionalInt(params.days, 1, 365),
				include_owned: optionalBool(params.include_owned)
			};
			return {
				queryKey: cardReadKey(userId, readId, query),
				staleTime: STALE_SLOW,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/following/new-releases/recent', { query }), { signal })
			};
		}

		case 'requests.mine': {
			const limit = clampLimit(params.limit, MAX_CARD_READ_LIMIT);
			return {
				queryKey: RequestQueryKeyFactory.activeMine(userId),
				staleTime: STALE_LIVE,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/requests/active', { query: { mine_only: true } }), { signal }),
				select: (raw) => {
					const data = raw as Schemas['ActiveRequestsResponse'];
					return { ...data, items: data.items.slice(0, limit) };
				}
			};
		}
	}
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

	if (readId === 'player.now') return readPlayerSnapshot();

	if (readId === 'admin.downloads') {
		if (!authStore.isAdmin) {
			throw new CardBridgeError('unavailable', 'Admin access is required to read downloads.');
		}
		const pageSize = clampLimit(params.limit, 20, MAX_CARD_READ_LIMIT);
		const rawStatus = optionalString(params.status, 32);
		const status: TaskStatus | undefined =
			rawStatus && TASK_STATUSES.has(rawStatus as TaskStatus)
				? (rawStatus as TaskStatus)
				: undefined;
		const taskQuery = { page: 1, page_size: pageSize, status };
		const useRecentKey = pageSize === 20 && status === undefined;
		const [summary, tasks] = await Promise.all([
			queryClient.fetchQuery({
				queryKey: DownloadQueryKeyFactory.activity(userId),
				staleTime: STALE_LIVE,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/downloads/activity-summary'), { signal })
			}),
			queryClient.fetchQuery({
				queryKey: useRecentKey
					? DownloadQueryKeyFactory.recent(userId)
					: cardReadKey(userId, readId, { part: 'tasks', ...taskQuery }),
				staleTime: STALE_LIVE,
				queryFn: ({ signal }) =>
					api.v3.GET(v3('/api/v3/downloads/tasks', { query: taskQuery }), { signal })
			})
		]);
		return { summary, tasks };
	}

	if (readId === 'admin.health') {
		if (!authStore.isAdmin) {
			throw new CardBridgeError('unavailable', 'Admin access is required to read server health.');
		}
		const [health, problems] = await Promise.all([
			queryClient.fetchQuery({
				queryKey: SystemQueryKeyFactory.health(),
				staleTime: STALE_LIVE,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/system/health'), { signal })
			}),
			queryClient.fetchQuery({
				queryKey: ProblemsQueryKeyFactory.list(),
				staleTime: STALE_LIVE,
				queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/admin/problems'), { signal })
			})
		]);
		return { health, problems };
	}

	if (readId === 'admin.audio_health') {
		if (!authStore.isAdmin) {
			throw new CardBridgeError('unavailable', 'Admin access is required to read audio health.');
		}
		const data = await queryClient.fetchQuery({
			queryKey: cardReadKey(userId, readId),
			staleTime: STALE_LIVE,
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/library/management/audio-health', { query: { limit: 1 } }), {
					signal
				})
		});
		return {
			counts: data.counts,
			progress: data.progress
		};
	}

	const options = getCardReadQueryOptions(readId, params, userId);
	if (!options) {
		throw new CardBridgeError('unavailable', `Unknown card read '${readId}'.`);
	}
	const raw = await queryClient.fetchQuery({
		queryKey: options.queryKey,
		staleTime: options.staleTime,
		meta: options.meta,
		queryFn: options.queryFn
	});
	return options.select ? options.select(raw) : raw;
}
