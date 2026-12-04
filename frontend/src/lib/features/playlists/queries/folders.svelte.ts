import { v3 } from '$lib/api/v3/endpoint';
import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';
import { createAppMutation, playlistFoldersChanged } from '$lib/queries/effects';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { PlaylistQueryKeyFactory } from './PlaylistQueryKeyFactory';

export type PlaylistFolderV3 = components['schemas']['PlaylistFolder'];
export type PlaylistFoldersV3 = components['schemas']['PlaylistFoldersResponse'];

const changed = () => [playlistFoldersChanged(authStore.user?.id)];

/** The caller's playlist folders and where they filed their playlists. */
export const getPlaylistFoldersQuery = (getEnabled: Getter<boolean>) =>
	createQuery(() => ({
		enabled: getEnabled() && Boolean(authStore.user?.id),
		staleTime: STALE_LIVE,
		queryKey: PlaylistQueryKeyFactory.folders(authStore.user?.id),
		queryFn: ({ signal }: { signal?: AbortSignal } = {}) =>
			api.v3.GET(v3('/api/v3/playlist-folders'), { signal })
	}));

export const createPlaylistFolderMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { name: string; parentId: string | null }) =>
			api.v3.POST(v3('/api/v3/playlist-folders'), {
				name: vars.name,
				parent_id: vars.parentId
			}),
		effects: changed
	}));

/** Rename a folder, move it (`parentId` null is the top), or both. */
export const createUpdatePlaylistFolderMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { id: string; name?: string; parentId?: string | null }) =>
			api.v3.PATCH(v3('/api/v3/playlist-folders/{folder_id}', { path: { folder_id: vars.id } }), {
				name: vars.name,
				parent_id: vars.parentId
			}),
		effects: changed
	}));

export const createDeletePlaylistFolderMutation = () =>
	createAppMutation(() => ({
		mutationFn: (id: string) =>
			api.v3.DELETE(v3('/api/v3/playlist-folders/{folder_id}', { path: { folder_id: id } })),
		effects: changed
	}));

/** File a playlist in one folder, or at the top with `folderId` null. */
export const createMovePlaylistToFolderMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: { playlistId: string; folderId: string | null }) =>
			api.v3.PUT(
				v3('/api/v3/playlists/{playlist_id}/folder', { path: { playlist_id: vars.playlistId } }),
				{
					folder_id: vars.folderId
				}
			),
		effects: changed
	}));
