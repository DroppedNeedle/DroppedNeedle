import { key, userScope } from '$lib/queries/keys';
import type { LibraryV3AlbumsParams } from './LibraryQueryKeyFactory';

export type LocalV3AlbumsParams = Pick<
	LibraryV3AlbumsParams,
	'limit' | 'sort' | 'order' | 'q' | 'decade'
>;

export interface LocalV3PageParams {
	limit?: number;
	offset?: number;
}

type UserId = string | null | undefined;

// Local-library keys. Each list is the caller's library, so every key is
// the caller's.
export const LOCAL_KEYS = {
	feature: 'local',
	downloadAccess: (userId: UserId) => key(userScope(userId), 'local', 'download-access'),
	albums: (userId: UserId, params: LocalV3AlbumsParams) =>
		key(userScope(userId), 'local', 'albums', params),
	recent: (userId: UserId, limit: number | null) =>
		key(userScope(userId), 'local', 'recent', limit),
	suggestions: (
		userId: UserId,
		limit: number,
		decade: number | null,
		seedTrackId: string | null = null
	) => key(userScope(userId), 'local', 'suggestions', limit, decade, seedTrackId),
	search: (userId: UserId, term: string) => key(userScope(userId), 'local', 'search', term),
	decades: (userId: UserId) => key(userScope(userId), 'local', 'decades'),
	stats: (userId: UserId) => key(userScope(userId), 'local', 'stats'),
	albumTracks: (userId: UserId, albumId: string, page: LocalV3PageParams) =>
		key(userScope(userId), 'local', 'album-tracks', albumId, page)
};
