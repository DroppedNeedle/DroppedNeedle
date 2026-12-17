import { key, userScope } from '$lib/queries/keys';
import type {
	RemoteAlbumParams,
	RemoteArtistParams,
	RemoteMixParams,
	RemotePageParams,
	RemoteRandomParams,
	RemoteTrackParams
} from '$lib/queries/remotes/params';
import type { RemoteSource } from './types';

type UserId = string | null | undefined;

// Every key is the caller's (their own connections). Keys nest
// source-first: one source-prefix sweep clears an adapter after
// a reconnect without touching the others.
export const RemoteQueryKeyFactory = {
	feature: 'remotes',
	source: (userId: UserId, source: RemoteSource) => key(userScope(userId), 'remotes', source),
	hub: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'hub'] as const,
	connection: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'connection'] as const,
	// Under the plain status, so whatever refreshes one refreshes both.
	checkedConnection: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.connection(userId, source), 'checked'] as const,
	artistIndex: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'artists', 'index'] as const,
	favorites: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'favorites'] as const,
	history: (userId: UserId, source: RemoteSource, params: RemotePageParams) =>
		[
			...RemoteQueryKeyFactory.source(userId, source),
			'history',
			params.limit ?? null,
			params.offset ?? null
		] as const,
	stats: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'stats'] as const,
	infoArtist: (userId: UserId, source: RemoteSource, id: string) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'info', 'artists', id] as const,
	infoAlbum: (userId: UserId, source: RemoteSource, id: string) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'info', 'albums', id] as const,
	mix: (userId: UserId, source: RemoteSource, id: string, params: RemoteMixParams) =>
		[
			...RemoteQueryKeyFactory.source(userId, source),
			'mix',
			id,
			params.kind ?? '',
			params.limit ?? null
		] as const,
	similar: (userId: UserId, source: RemoteSource, id: string, params: RemotePageParams) =>
		[
			...RemoteQueryKeyFactory.source(userId, source),
			'similar',
			id,
			params.limit ?? null,
			params.offset ?? null
		] as const,
	top: (userId: UserId, source: RemoteSource, artist: string, limit: number | undefined) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'top', artist, limit ?? null] as const,
	random: (userId: UserId, source: RemoteSource, params: RemoteRandomParams) =>
		[
			...RemoteQueryKeyFactory.source(userId, source),
			'random',
			params.limit ?? null,
			params.genre ?? ''
		] as const,
	discovery: (userId: UserId, source: RemoteSource, count: number | undefined) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'discovery', count ?? null] as const,
	albums: (userId: UserId, source: RemoteSource, params: RemoteAlbumParams, search: string) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'albums', params, search] as const,
	albumTracks: (userId: UserId, source: RemoteSource, id: string) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'albums', 'tracks', id] as const,
	artists: (userId: UserId, source: RemoteSource, params: RemoteArtistParams) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'artists', params] as const,
	tracks: (userId: UserId, source: RemoteSource, params: RemoteTrackParams) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'tracks', params] as const,
	recent: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'recent'] as const,
	genres: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'genres'] as const,
	genreSongs: (
		userId: UserId,
		source: RemoteSource,
		genres: readonly string[],
		params: RemotePageParams
	) =>
		[
			...RemoteQueryKeyFactory.source(userId, source),
			'genres',
			'songs',
			[...genres].join(','),
			params.limit ?? null,
			params.offset ?? null
		] as const,
	moods: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'moods'] as const,
	filters: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'filters'] as const,
	analytics: (userId: UserId, source: RemoteSource) =>
		[...RemoteQueryKeyFactory.source(userId, source), 'analytics'] as const,
	folders: (userId: UserId) =>
		[...RemoteQueryKeyFactory.source(userId, 'navidrome'), 'folders'] as const
};
