// What Home's custom widgets read. Every read is the library's own or the
// caller's: nothing here asks a metadata provider. A shelf reads a fixed page
// of 24 and the widget shows as many as its rows hold, so a resize reads
// nothing new.
import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { DownloadQueryKeyFactory } from '$lib/features/downloads/queries/DownloadQueryKeyFactory';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { RequestQueryKeyFactory } from '$lib/features/requests/queries/RequestQueryKeyFactory';
import { LayoutQueryKeyFactory } from '$lib/queries/featureKeys';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';
import type { CustomWidgetConfig } from './layouts.svelte';

type Schemas = components['schemas'];
export type LibraryShelfConfig = Extract<CustomWidgetConfig, { widget: 'library_shelf' }>;

/** The most a shelf widget reads: three rows of seven. */
export const SHELF_LIMIT = 24;

const userId = () => authStore.user?.id;

// Each shelf order as the list routes spell it.
const ALBUM_ORDER = {
	recently_added: { sort: 'date_added', order: 'desc' },
	release_year_desc: { sort: 'year', order: 'desc' },
	name_asc: { sort: 'name', order: 'asc' },
	random: { sort: 'random' },
	rediscover: { sort: 'rediscover' }
} as const;
const ARTIST_ORDER = {
	name_asc: { sort: 'name', order: 'asc' },
	most_played: { sort: 'my_plays', order: 'desc' },
	recently_added: { sort: 'date_added', order: 'desc' }
} as const;
const TRACK_ORDER = {
	recently_added: { sort: 'date_added', order: 'desc' },
	name_asc: { sort: 'title', order: 'asc' },
	random: { sort: 'random' }
} as const;

const defined = <T extends object>(query: T): T =>
	Object.fromEntries(
		Object.entries(query).filter(([, value]) => value !== undefined && value !== null)
	) as T;

function albumsQuery(config: LibraryShelfConfig) {
	const order = ALBUM_ORDER[config.sort as keyof typeof ALBUM_ORDER] ?? ALBUM_ORDER.recently_added;
	return defined({
		limit: SHELF_LIMIT,
		...order,
		format: config.format ?? undefined,
		lossless: config.lossless ?? undefined,
		genre: config.genre ?? undefined,
		year_from: config.year_from ?? undefined,
		year_to: config.year_to ?? undefined
	});
}

function artistsQuery(config: LibraryShelfConfig) {
	const order =
		ARTIST_ORDER[config.sort as keyof typeof ARTIST_ORDER] ?? ARTIST_ORDER.recently_added;
	return { limit: SHELF_LIMIT, scope: 'album_artists' as const, ...order };
}

function tracksQuery(config: LibraryShelfConfig) {
	const order = TRACK_ORDER[config.sort as keyof typeof TRACK_ORDER] ?? TRACK_ORDER.recently_added;
	return defined({
		limit: SHELF_LIMIT,
		...order,
		formats: config.format ?? undefined,
		lossless: config.lossless ?? undefined,
		genre: config.genre ?? undefined
	});
}

export type ShelfRows =
	| { entity: 'albums'; albums: Schemas['AlbumView'][] }
	| { entity: 'artists'; artists: Schemas['ArtistView'][] }
	| { entity: 'tracks'; tracks: Schemas['TrackView'][] };

function shelfQuery(config: LibraryShelfConfig): Record<string, unknown> {
	if (config.entity === 'artists') return artistsQuery(config);
	if (config.entity === 'tracks') return tracksQuery(config);
	return albumsQuery(config);
}

async function readShelf(config: LibraryShelfConfig, signal: AbortSignal): Promise<ShelfRows> {
	if (config.entity === 'artists') {
		const query = artistsQuery(config);
		const page = await api.v3.GET(v3('/api/v3/library/artists', { query }), { signal });
		return { entity: 'artists', artists: page.items };
	}
	if (config.entity === 'tracks') {
		const query = tracksQuery(config);
		const page = await api.v3.GET(v3('/api/v3/library/tracks', { query }), { signal });
		return { entity: 'tracks', tracks: page.items };
	}
	const query = albumsQuery(config);
	const page = await api.v3.GET(v3('/api/v3/library/albums', { query }), { signal });
	return { entity: 'albums', albums: page.items };
}

/** A library shelf's albums, artists or tracks, as its widget filters and orders them. */
export const getLibraryShelfQuery = (
	getConfig: () => LibraryShelfConfig,
	getEnabled: () => boolean = () => true
) =>
	createQuery(() => {
		const config = getConfig();
		return {
			queryKey: LibraryQueryKeyFactory.catalog.homeShelf(
				userId(),
				config.entity,
				shelfQuery(config)
			),
			enabled: getEnabled() && Boolean(userId()),
			queryFn: ({ signal }: { signal: AbortSignal }) => readShelf(config, signal)
		};
	});

/** An artist's albums the library lacks, from the discography already kept. */
export const getArtistGapQuery = (getArtistId: () => string, getEnabled: () => boolean) =>
	createQuery(() => ({
		queryKey: LibraryQueryKeyFactory.catalog.artistGap(userId(), getArtistId()),
		enabled: getEnabled() && Boolean(userId()),
		queryFn: ({ signal }) =>
			api.v3.GET(
				v3('/api/v3/library/artists/{id}/gap', {
					path: { id: getArtistId() },
					query: { limit: 6 }
				}),
				{ signal }
			)
	}));

/** The caller's own open requests, even for an admin who can see everyone's. */
export const getMyActiveRequestsQuery = () =>
	createQuery(() => ({
		queryKey: RequestQueryKeyFactory.activeMine(userId()),
		enabled: Boolean(userId()),
		staleTime: STALE_LIVE,
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/requests/active', { query: { mine_only: true } }), { signal })
	}));

/** The first page of the download queue, for admins; `downloads.changed` keeps it current. */
export const getRecentDownloadsQuery = () =>
	createQuery(() => ({
		queryKey: DownloadQueryKeyFactory.recent(userId()),
		enabled: Boolean(userId()) && authStore.isAdmin,
		staleTime: STALE_LIVE,
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/downloads/tasks', { query: { page: 1, page_size: 20 } }), {
				signal
			})
	}));

/** Up to 50 of the library's album artists by name, those matching `q` when given. */
export const getArtistChoicesQuery = (getSearch: () => string, getEnabled: () => boolean) =>
	createQuery(() => {
		const q = getSearch().trim();
		const query = {
			limit: 50,
			sort: 'name',
			order: 'asc',
			scope: 'album_artists',
			...(q ? { q } : {})
		} as const;
		return {
			queryKey: LibraryQueryKeyFactory.catalog.homeShelf(userId(), 'artist-choices', query),
			enabled: getEnabled() && Boolean(userId()),
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(v3('/api/v3/library/artists', { query }), { signal }).then((page) => page.items)
		};
	});

/** Supplementary sound and mastering figures backing the Home board `stat_ticket` metrics. */
export const getLayoutStatMetricsQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: LayoutQueryKeyFactory.statMetrics(userId()),
		enabled: getEnabled() && Boolean(userId()),
		queryFn: ({ signal }: { signal: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/me/layouts/stat-metrics'), { signal })
	}));
