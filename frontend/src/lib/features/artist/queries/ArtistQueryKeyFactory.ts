import type { components } from '$lib/api/v3/openapi';
import { key, SHARED, userScope } from '$lib/queries/keys';

type UserId = string | null | undefined;
type ListenSource = components['schemas']['ListenSource'];

// The artist page. The links and image credit are the same for everyone.
// The header and releases say where each album stands in the caller's
// library, and the top lists and similar artists follow the caller's
// listening source, so those are the caller's.
export const ArtistQueryKeyFactory = {
	feature: 'artist',
	basic: (userId: UserId, id: string) => key(userScope(userId), 'artist', id),
	extended: (id: string) => key(SHARED, 'artist', id, 'extended'),
	releases: (userId: UserId, id: string) => key(userScope(userId), 'artist', id, 'releases'),
	ownedReleases: (userId: UserId, id: string) =>
		key(userScope(userId), 'artist', id, 'owned-releases'),
	imageCredit: (mbid: string) => key(SHARED, 'artist', 'image-credit', mbid),
	purchaseOptions: (mbid: string) => key(SHARED, 'artist', 'purchase-options', mbid),
	topAlbums: (userId: UserId, id: string, source: ListenSource = 'listenbrainz') =>
		key(userScope(userId), 'artist', id, 'top-albums', { source }),
	topSongs: (userId: UserId, id: string, source: ListenSource = 'listenbrainz') =>
		key(userScope(userId), 'artist', id, 'top-songs', { source }),
	similarArtists: (userId: UserId, id: string, source: ListenSource = 'listenbrainz') =>
		key(userScope(userId), 'artist', id, 'similar-artists', { source })
};
