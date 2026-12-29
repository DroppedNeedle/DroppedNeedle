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
export type SmartTracksPage = components['schemas']['Page_TrackView'];
export type SmartPlaylistInput = components['schemas']['SmartPlaylistInput'];
export type CreateSmartPlaylist = components['schemas']['CreateSmartPlaylist'];
export type SmartPlaylistSort = components['schemas']['SmartPlaylistSort'];
export type ListOrder = components['schemas']['ListOrder'];
export type NspImport = components['schemas']['NspImport'];
export type NspImportRequest = components['schemas']['NspImportRequest'];
export type NspNote = components['schemas']['NspNote'];
export type NspReason = components['schemas']['NspReason'];
const userId = () => authStore.user?.id;

/** Songs shown per read as the list scrolls. */
const SHOWN_PAGE = 100;

const SORT_LABELS: Record<SmartPlaylistSort, string> = {
	title: 'Title',
	date_added: 'Date added',
	artist: 'Artist',
	album: 'Album',
	random: 'Random',
	play_count: 'Play count',
	rating: 'Rating',
	last_played: 'Last played',
	dynamic_range: 'Dynamic range'
};

/** Short sort label for smart playlist facts lines (e.g. "Date added (desc)"). */
export function formatSmartPlaylistSort(sort: SmartPlaylistSort, order: ListOrder): string {
	return `${SORT_LABELS[sort]} (${order})`;
}

/** Fetch the latest server definition for one smart playlist (used on 409 reload). */
export const fetchSmartPlaylist = (id: string, signal?: AbortSignal) =>
	api.v3.GET(v3('/api/v3/smart-playlists/{playlist_id}', { path: { playlist_id: id } }), {
		signal
	});

/** One page of a smart playlist's matching tracks, in its saved order. */
export const fetchSmartTracks = (
	id: string,
	cursor: string | null,
	limit: number,
	signal?: AbortSignal,
	seed?: number
) =>
	api.v3.GET(
		v3('/api/v3/smart-playlists/{playlist_id}/tracks', {
			path: { playlist_id: id },
			query: {
				cursor: cursor ?? undefined,
				limit,
				...(cursor === null && seed !== undefined ? { seed } : {})
			}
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
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/smart-playlists'), { signal })
	}));

export const getSmartPlaylistQuery = (getId: Getter<string>) =>
	createQuery(() => {
		const id = getId();
		return {
			queryKey: keys.smartDetail(userId(), id),
			enabled: Boolean(userId()),
			staleTime: STALE_LIVE,
			queryFn: ({ signal }) => fetchSmartPlaylist(id, signal)
		};
	});

/** The matching tracks, read a page at a time as the list scrolls. */
export const getSmartTracksQuery = (getId: Getter<string>) => {
	// One shuffle seed per mount, outside the query key: refetches keep the
	// same random order and non-random sorts ignore it.
	const seed = Math.floor(Math.random() * 0x1_0000_0000);
	return createInfiniteQuery(() => {
		const id = getId();
		return {
			queryKey: keys.smartTracks(userId(), id),
			enabled: Boolean(userId()),
			staleTime: STALE_LIVE,
			initialPageParam: null as string | null,
			queryFn: ({ pageParam, signal }) =>
				fetchSmartTracks(id, pageParam, SHOWN_PAGE, signal, pageParam === null ? seed : undefined),
			getNextPageParam: (last: SmartTracksPage) => last.next_cursor ?? undefined
		};
	});
};

/** Read a `.nsp` file's text into a draft and report; nothing is saved. */
export const createImportSmartPlaylistMutation = () =>
	createAppMutation(() => ({
		mutationFn: ({
			content,
			fileName,
			signal
		}: {
			content: string;
			fileName?: string | null;
			signal?: AbortSignal;
		}) =>
			api.v3.POST(
				v3('/api/v3/smart-playlists/import'),
				{ content, ...(fileName ? { file_name: fileName } : {}) },
				{ signal }
			),
		effects: () => []
	}));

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
				idempotencyKey,
				userId
			}: {
				id?: string;
				revision?: number;
				idempotencyKey?: string;
				userId: string;
				input: SmartPlaylistInput;
			}) => {
				sameAccount(userId, 'saved');
				return id
					? api.v3.PUT(
							v3('/api/v3/smart-playlists/{playlist_id}', {
								path: { playlist_id: id },
								query: { expected_revision: revision }
							}),
							input
						)
					: api.v3.POST(v3('/api/v3/smart-playlists'), {
							...input,
							...(idempotencyKey ? { idempotency_key: idempotencyKey } : {})
						});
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
						query: { expected_revision: revision }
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
