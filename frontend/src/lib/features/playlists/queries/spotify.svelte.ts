import { SpotifyQueryKeyFactory } from '$lib/queries/featureKeys';

import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { authStore } from '$lib/stores/authStore.svelte';
import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { createAppMutation, playlistsChanged, spotifyPlaylistsChanged } from '$lib/queries/effects';

export const getSpotifyPlaylistsQuery = () =>
	createQuery(() => ({
		gcTime: 10 * 60_000,
		refetchOnWindowFocus: false,
		queryKey: SpotifyQueryKeyFactory.playlists(authStore.user?.id),
		queryFn: ({ signal }: { signal: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/acquire/spotify/playlists'), { signal }),
		retry: false
	}));

interface ImportSpotifyPlaylistInput {
	id: string;
	name: string;
}

export const createImportSpotifyPlaylistMutation = () =>
	createAppMutation(() => ({
		// The name seeds the internal playlist record the import fills.
		mutationFn: (input: ImportSpotifyPlaylistInput) =>
			api.v3.POST(v3('/api/v3/acquire/spotify/playlists/{id}/import', { path: { id: input.id } }), {
				name: input.name
			}),
		effects: () => [
			playlistsChanged(authStore.user?.id),
			spotifyPlaylistsChanged(authStore.user?.id)
		]
	}));

/** Imports the caller's Liked Songs as a playlist of that name. */
export const createImportLikedSongsMutation = () =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.POST(v3('/api/v3/acquire/spotify/liked-songs/import')),
		effects: () => [
			playlistsChanged(authStore.user?.id),
			spotifyPlaylistsChanged(authStore.user?.id)
		]
	}));

/**
 * Imports the caller's saved albums: the ones in the library become album
 * favorites, the others are requested. It runs in the background and ends
 * with a `saved_albums_imported` event.
 */
export const createImportSavedAlbumsMutation = () =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.POST(v3('/api/v3/acquire/spotify/saved-albums/import')),
		effects: () => [spotifyPlaylistsChanged(authStore.user?.id)]
	}));

/**
 * Follows the artists the caller follows on Spotify that MusicBrainz links.
 * It runs in the background and ends with a `followed_artists_imported`
 * event.
 */
export const createImportFollowedArtistsMutation = () =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.POST(v3('/api/v3/acquire/spotify/followed-artists/import')),
		effects: () => [spotifyPlaylistsChanged(authStore.user?.id)]
	}));

/** The caller's own Spotify link and whether it may read Liked Songs. */
export const getSpotifyLinkQuery = () =>
	createQuery(() => ({
		enabled: Boolean(authStore.user?.id),
		queryKey: SpotifyQueryKeyFactory.link(authStore.user?.id),
		queryFn: ({ signal }: { signal: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/acquire/spotify/link'), { signal })
	}));

/** The address Spotify sends the browser back to, for the saved redirect origin. */
export const getSpotifyRedirectUriQuery = (getOrigin: Getter<string | undefined>) =>
	createQuery(() => {
		const origin = getOrigin();
		return {
			enabled: origin !== undefined,
			queryKey: SpotifyQueryKeyFactory.redirectUri(authStore.user?.id, origin ?? null),
			queryFn: ({ signal }: { signal: AbortSignal }) =>
				api.v3.GET(v3('/api/v3/acquire/spotify/redirect-uri'), { signal })
		};
	});
