import { createInfiniteQuery, createQuery, useQueryClient } from '@tanstack/svelte-query';
import type { Getter } from 'runed';
import { ApiError } from '$lib/api/errors';
import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import {
	applyEffectsIn,
	createAppMutation,
	smartPlaylistChanged,
	smartPlaylistRemoved
} from '$lib/queries/effects';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';
import { PlaylistQueryKeyFactory as keys } from './PlaylistQueryKeyFactory';

export type SmartPlaylist = components['schemas']['SmartPlaylist'];
export type SmartPlaylistDefinition = components['schemas']['SmartPlaylistDefinition'];
export type SmartTracksPage = components['schemas']['Page_TrackView'];
type SmartPlaylistInput = components['schemas']['SmartPlaylistInput'];
const userId = () => authStore.user?.id;

/** Songs shown per read as the list scrolls. */
const SHOWN_PAGE = 100;

/** "5 stars" for the top rule, else "4+ stars". */
export const ruleLabel = (playlist: SmartPlaylist) => {
	if (playlist.definition) return 'Custom rules';
	const minRating = playlist.min_rating ?? 5;
	return minRating >= 5 ? 'Rated 5 stars' : `Rated ${minRating}+ stars`;
};

/** One page of a smart playlist's matching songs, in title order. */
export const fetchSmartTracks = (
	id: string,
	cursor: string | null,
	limit: number,
	signal?: AbortSignal
) =>
	api.v3.GET(
		v3('/api/v3/smart-playlists/{playlist_id}/tracks', {
			path: { playlist_id: id },
			query: { cursor: cursor ?? undefined, limit }
		}),
		{ signal }
	);

// A save or delete queued while offline runs only for the account that asked.
function sameAccount(asked: string, action: 'saved' | 'deleted') {
	if (asked !== authStore.user?.id) {
		throw new Error(`Your account changed before the playlist could be ${action}.`);
	}
}

export const getSmartPlaylistsQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => ({
		queryKey: keys.smartList(userId()),
		enabled: Boolean(userId()) && getEnabled(),
		staleTime: STALE_LIVE,
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/smart-playlists', { query: { include_rule_groups: true } }), {
				signal
			})
	}));

export const getSmartPlaylistQuery = (getId: Getter<string>) =>
	createQuery(() => {
		const id = getId();
		return {
			queryKey: keys.smartDetail(userId(), id),
			enabled: Boolean(userId()),
			staleTime: STALE_LIVE,
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/smart-playlists/{playlist_id}', {
						path: { playlist_id: id },
						query: { include_rule_groups: true }
					}),
					{
						signal
					}
				)
		};
	});

/** The matching songs, read a page at a time as the list scrolls. */
export const getSmartTracksQuery = (getId: Getter<string>) =>
	createInfiniteQuery(() => {
		const id = getId();
		return {
			queryKey: keys.smartTracks(userId(), id),
			enabled: Boolean(userId()),
			staleTime: STALE_LIVE,
			initialPageParam: null as string | null,
			queryFn: ({ pageParam, signal }) => fetchSmartTracks(id, pageParam, SHOWN_PAGE, signal),
			getNextPageParam: (last: SmartTracksPage) => last.next_cursor ?? undefined
		};
	});

function refreshOnConflict(
	client: ReturnType<typeof useQueryClient>,
	error: unknown,
	{ userId, id }: { userId: string; id?: string }
) {
	if (id && error instanceof ApiError && error.status === 409 && authStore.user?.id === userId) {
		return applyEffectsIn(client, [smartPlaylistChanged(userId, id)]);
	}
}

export const createSaveSmartPlaylistMutation = () => {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: ({
				id,
				input,
				revision,
				userId
			}: {
				id?: string;
				revision?: number;
				userId: string;
				input: SmartPlaylistInput;
			}) => {
				sameAccount(userId, 'saved');
				return id
					? api.v3.PUT(
							v3('/api/v3/smart-playlists/{playlist_id}', {
								path: { playlist_id: id },
								query: { if_revision: revision }
							}),
							input
						)
					: api.v3.POST(v3('/api/v3/smart-playlists'), input);
			},
			onError: (error, variables) => refreshOnConflict(client, error, variables),
			effects: (saved, variables) => [smartPlaylistChanged(variables.userId, saved.id)]
		}),
		client
	);
};

export const createDeleteSmartPlaylistMutation = () => {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: async ({
				id,
				revision,
				userId
			}: {
				id: string;
				revision: number;
				userId: string;
			}) => {
				sameAccount(userId, 'deleted');
				await api.v3.DELETE(
					v3('/api/v3/smart-playlists/{playlist_id}', {
						path: { playlist_id: id },
						query: { if_revision: revision }
					})
				);
			},
			// Back to its page must not show the deleted playlist from the cache.
			onSuccess: (_done, { id, userId }) => {
				client.removeQueries({ queryKey: keys.smartDetail(userId, id) });
				client.removeQueries({ queryKey: keys.smartTracks(userId, id) });
			},
			onError: (error, variables) => refreshOnConflict(client, error, variables),
			effects: (_done, variables) => [smartPlaylistRemoved(variables.userId)]
		}),
		client
	);
};
