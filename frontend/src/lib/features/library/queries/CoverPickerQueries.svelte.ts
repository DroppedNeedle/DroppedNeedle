import { v3 } from '$lib/api/v3/endpoint';
import { getApiUrl } from '$lib/api/api-utils';
import { createQuery, useQueryClient } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { authStore } from '$lib/stores/authStore.svelte';
import { STALE_DEFAULT } from '$lib/queries/staleTime';
import { LibraryQueryKeyFactory } from './LibraryQueryKeyFactory';
import { albumCoverRefreshKey, bumpCoverRefresh } from '$lib/media/coverRefresh.svelte';
import type { components } from '$lib/api/v3/openapi';
import { albumCoverRefreshed, createAppMutation } from '$lib/queries/effects';

export type CoverCandidatesResponse = components['schemas']['CoverCandidatesResponse'];
export type SetAlbumCoverRequest = components['schemas']['SetAlbumCoverRequest'];
export type AlbumCoverMutationResponse = components['schemas']['AlbumCoverMutationResponse'];

export interface CoverBustTarget {
	albumId: string;
	releaseGroupMbid?: string | null;
	releaseMbid?: string | null;
}

/** Preview image URL for one validated local cover candidate (`embedded` or `folder`). */
export function coverCandidatePreviewUrl(
	albumId: string,
	kind: 'embedded' | 'folder',
	locator: string
): string {
	return getApiUrl(
		v3('/api/v3/library/albums/{id}/cover-candidates/preview', {
			path: { id: albumId },
			query: { kind, locator }
		})
	);
}

/** Live cover candidates (embedded, album folder, and optionally Cover Art Archive) for a local album. */
export function getAlbumCoverCandidatesQuery(
	albumId: () => string,
	enabled: () => boolean,
	includeArchive: () => boolean
) {
	return createQuery(() => {
		const id = albumId();
		const withArchive = includeArchive();
		return {
			queryKey: LibraryQueryKeyFactory.catalog.coverCandidates(authStore.user?.id, id, withArchive),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/library/albums/{id}/cover-candidates', {
						path: { id },
						query: { include_archive: withArchive }
					}),
					{ signal }
				),
			enabled: Boolean(id) && enabled(),
			staleTime: STALE_DEFAULT
		};
	});
}

/** Pin an embedded, album-folder, or Cover Art Archive candidate as the album's manual cover. */
export function createSetAlbumCoverMutation() {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: ({
				albumId,
				choice
			}: CoverBustTarget & {
				choice: SetAlbumCoverRequest;
			}) => api.v3.PUT(v3('/api/v3/library/albums/{id}/cover', { path: { id: albumId } }), choice),
			onSuccess: (result, vars) => {
				bumpCoverRefresh(
					[albumCoverRefreshKey(vars.albumId), vars.releaseGroupMbid, vars.releaseMbid],
					result.content_hash ?? String(result.cover_version ?? Date.now())
				);
			},
			effects: (_result, vars) => [albumCoverRefreshed(authStore.user?.id, vars.albumId)]
		}),
		client
	);
}

/** Upload a custom JPEG, PNG, or WebP cover image and pin it as the album's manual cover. */
export function createUploadAlbumCoverMutation() {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: ({ albumId, file }: CoverBustTarget & { file: File }) => {
				const form = new FormData();
				form.append('file', file, file.name);
				return api.upload<AlbumCoverMutationResponse>(
					v3('/api/v3/library/albums/{id}/cover/upload', { path: { id: albumId } }),
					form
				);
			},
			onSuccess: (result, vars) => {
				bumpCoverRefresh(
					[albumCoverRefreshKey(vars.albumId), vars.releaseGroupMbid, vars.releaseMbid],
					result.content_hash ?? String(result.cover_version ?? Date.now())
				);
			},
			effects: (_result, vars) => [albumCoverRefreshed(authStore.user?.id, vars.albumId)]
		}),
		client
	);
}

/** Clear a manual cover pin and restore automatic folder/embedded/archive artwork. */
export function createResetAlbumCoverMutation() {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			mutationFn: ({ albumId }: CoverBustTarget) =>
				api.v3.DELETE(v3('/api/v3/library/albums/{id}/cover', { path: { id: albumId } })),
			onSuccess: (result, vars) => {
				bumpCoverRefresh(
					[albumCoverRefreshKey(vars.albumId), vars.releaseGroupMbid, vars.releaseMbid],
					result.content_hash ?? `reset-${result.cover_version ?? Date.now()}`
				);
			},
			effects: (_result, vars) => [albumCoverRefreshed(authStore.user?.id, vars.albumId)]
		}),
		client
	);
}
