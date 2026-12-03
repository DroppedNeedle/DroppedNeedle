import { v3 } from '$lib/api/v3/endpoint';
import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import { STALE_SLOW } from '$lib/queries/staleTime';
import { compareDiscTrack } from '$lib/features/player/playback/queueHelpers';
import type { AlbumBasicInfo } from '$lib/features/album/queries/types';
import type { YouTubeLink, YouTubeTrackLink } from '$lib/features/youtube/queries/types';
import { AlbumQueryKeyFactory } from './AlbumQueryKeyFactory';
import { fetchAlbumTracks } from './albumTracks';
import { PERSIST, PERSIST_PROVIDER } from '$lib/queries/persistedCache';
import { authStore } from '$lib/stores/authStore.svelte';
import { isValidMbid } from '$lib/utils/formatting';
import { getMyAppearanceQuery } from '$lib/features/profile/queries/appearance.svelte';
import type { TrackPopularityTiers } from '$lib/media/trackPopularity';

type UserId = string | null | undefined;

// The album page's reads, keyed by the id the page was opened with (a
// release group, or a local album id the server resolves to one).

export const getAlbumBasicQuery = (getUserId: Getter<UserId>, getAlbumId: Getter<string>) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			meta: PERSIST_PROVIDER,
			queryKey: AlbumQueryKeyFactory.basic(getUserId(), albumId),
			enabled: !!albumId,
			staleTime: STALE_SLOW,
			queryFn: ({ signal }: { signal: AbortSignal }): Promise<AlbumBasicInfo> =>
				api.v3.GET(v3('/api/v3/albums/{album_id}/basic', { path: { album_id: albumId } }), {
					signal
				})
		};
	});

export const getAlbumTracksQuery = (getUserId: Getter<UserId>, getAlbumId: Getter<string>) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			meta: PERSIST_PROVIDER,
			queryKey: AlbumQueryKeyFactory.tracks(getUserId(), albumId),
			enabled: !!albumId,
			staleTime: STALE_SLOW,
			queryFn: ({ signal }: { signal: AbortSignal }) => fetchAlbumTracks(albumId, signal)
		};
	});

export const getAlbumTrackPopularityQuery = (
	getRecordingMbids: Getter<(string | null | undefined)[]>
) => {
	const recordingMbids = $derived.by(() => {
		const sorted = getRecordingMbids()
			.flatMap((id) => (id && isValidMbid(id) ? [id.toLowerCase()] : []))
			.sort();
		return sorted.filter((id, index) => id !== sorted[index - 1]);
	});
	const canRank = () => recordingMbids.length > 0 && recordingMbids.length <= 1000;
	const appearance = getMyAppearanceQuery(canRank);
	return createQuery(() => {
		const preference = appearance.data?.track_popularity;
		const threshold = preference?.red_flames_enabled ? preference.red_flame_min_listeners : null;
		const ids = recordingMbids;
		return {
			queryKey: AlbumQueryKeyFactory.trackPopularity(ids),
			enabled: !!authStore.user?.id && canRank(),
			staleTime: STALE_SLOW,
			retry: false,
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.POST(v3('/api/v3/albums/track-popularity'), { recording_mbids: ids }, { signal }),
			select: ({ album_standouts, listener_counts }): TrackPopularityTiers => {
				const tiers: TrackPopularityTiers = Object.fromEntries(
					album_standouts.map((id) => [id, 'album_standout'])
				);
				if (threshold !== null) {
					for (const [id, listeners] of Object.entries(listener_counts)) {
						if (listeners >= threshold) tiers[id] = 'widely_played';
					}
				}
				return tiers;
			}
		};
	});
};

interface DiscoveryParams {
	albumId: string;
	artistId: string;
	/** The shelves wait for the tracklist, which the page needs first. */
	enabled: boolean;
}

export const getMoreByArtistQuery = (
	getUserId: Getter<UserId>,
	getParams: Getter<DiscoveryParams>
) =>
	createQuery(() => {
		const { albumId, artistId, enabled } = getParams();
		return {
			meta: PERSIST_PROVIDER,
			queryKey: AlbumQueryKeyFactory.moreByArtist(getUserId(), albumId, artistId),
			enabled: enabled && !!albumId && !!artistId,
			staleTime: STALE_SLOW,
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(
					v3('/api/v3/albums/{album_id}/more-by-artist', {
						path: { album_id: albumId },
						query: { artist_id: artistId }
					}),
					{ signal }
				)
		};
	});

export const getSimilarAlbumsQuery = (
	getUserId: Getter<UserId>,
	getParams: Getter<DiscoveryParams>
) =>
	createQuery(() => {
		const { albumId, artistId, enabled } = getParams();
		return {
			meta: PERSIST_PROVIDER,
			queryKey: AlbumQueryKeyFactory.similar(getUserId(), albumId, artistId),
			enabled: enabled && !!albumId && !!artistId,
			staleTime: STALE_SLOW,
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(
					v3('/api/v3/albums/{album_id}/similar', {
						path: { album_id: albumId },
						query: { artist_id: artistId }
					}),
					{ signal }
				)
		};
	});

export const getAlbumAboutQuery = (getAlbumId: Getter<string>) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			meta: PERSIST_PROVIDER,
			queryKey: AlbumQueryKeyFactory.about(albumId),
			enabled: !!albumId,
			staleTime: STALE_SLOW,
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(v3('/api/v3/albums/{album_id}/about', { path: { album_id: albumId } }), {
					signal
				})
		};
	});

// The album's saved YouTube link; none saved answers 204, read as null.
export const getAlbumYouTubeLinkQuery = (getAlbumId: Getter<string>) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			meta: PERSIST,
			queryKey: AlbumQueryKeyFactory.youtubeLink(albumId),
			enabled: !!albumId,
			staleTime: STALE_SLOW,
			queryFn: async ({ signal }: { signal: AbortSignal }): Promise<YouTubeLink | null> =>
				(await api.v3.GET(v3('/api/v3/youtube/link/{album_id}', { path: { album_id: albumId } }), {
					signal
				})) ?? null
		};
	});

export const getAlbumYouTubeTrackLinksQuery = (getAlbumId: Getter<string>) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			meta: PERSIST,
			queryKey: AlbumQueryKeyFactory.youtubeTrackLinks(albumId),
			enabled: !!albumId,
			staleTime: STALE_SLOW,
			queryFn: async ({ signal }: { signal: AbortSignal }): Promise<YouTubeTrackLink[]> =>
				[
					...(await api.v3.GET(
						v3('/api/v3/youtube/track-links/{album_id}', { path: { album_id: albumId } }),
						{ signal }
					))
				].sort(compareDiscTrack)
		};
	});

// Library albums with no MusicBrainz match named like the album the page
// shows, for an album the library does not hold; null asks nothing.
export const getUnlinkedCopiesQuery = (getName: Getter<{ title: string; artist: string } | null>) =>
	createQuery(() => {
		const name = getName();
		const title = name?.title.trim() ?? '';
		const artist = name?.artist.trim() ?? '';
		return {
			queryKey: AlbumQueryKeyFactory.unlinkedCopies(authStore.user?.id, title, artist),
			enabled: !!title && !!artist,
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(v3('/api/v3/library/albums/unlinked-copies', { query: { title, artist } }), {
					signal
				})
		};
	});
