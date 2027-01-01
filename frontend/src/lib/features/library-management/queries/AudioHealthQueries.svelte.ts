import { createInfiniteQuery, createQuery, keepPreviousData } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { audioHealthChanged, createAppMutation, downloadsChanged } from '$lib/queries/effects';
import { STALE_DEFAULT } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';
import { LibraryManagementQueryKeyFactory } from './LibraryManagementQueryKeyFactory';

type Schemas = components['schemas'];

export type AudioHealthCategory = Schemas['AudioHealthCategory'];
export type AudioHealthGroupBy = Schemas['AudioHealthGroupBy'];
export type AudioHealthResponse = Schemas['AudioHealthResponse'];
export type AudioHealthItem = AudioHealthResponse['items'][number];
export type AudioHealthAlbumGroup = Schemas['AudioHealthAlbumGroup'];
export type AudioHealthDismissalCategory = Schemas['AudioHealthDismissalCategory'];
export type AudioHealthDismissalRequest = Schemas['AudioHealthDismissalRequest'];
export type AudioHealthDismissalResponse = Schemas['AudioHealthDismissalResponse'];
export type AudioHealthDismissalDeleteResponse = Schemas['AudioHealthDismissalDeleteResponse'];
export type RemeasureRequest = Schemas['RemeasureRequest'];
export type RemeasureResponse = Schemas['RemeasureResponse'];
export type ReplaceBlockReason = Schemas['ReplaceBlockReason'];
export type AudioHealthReplaceStage = Schemas['AudioHealthReplaceStage'];
export type ActiveHealthReplacement = Schemas['ActiveHealthReplacement'];
export type ActiveAlbumReplacement = Schemas['ActiveAlbumReplacement'];
export type AudioHealthReplacementsResponse = Schemas['AudioHealthReplacementsResponse'];
export type AudioHealthReplaceRequest = Schemas['AudioHealthReplaceRequest'];
export type AudioHealthReplaceResponse = Schemas['AudioHealthReplaceResponse'];
export type CancelHealthReplacementResponse = Schemas['CancelHealthReplacementResponse'];

const PAGE_LIMIT = 50;

/**
 * Lightweight count read for the Library Management tab badge. Uses `limit=1`
 * so the header never pulls a full findings page when another tab is open.
 */
export const getAudioHealthSummaryQuery = (getEnabled: Getter<boolean>) =>
	createQuery(() => ({
		queryKey: LibraryManagementQueryKeyFactory.audioHealthSummary(),
		enabled: getEnabled(),
		staleTime: STALE_DEFAULT,
		refetchOnWindowFocus: false,
		queryFn: ({ signal }): Promise<AudioHealthResponse> =>
			api.v3.GET(
				v3('/api/v3/library/management/audio-health', {
					query: { category: 'all', limit: 1 }
				}),
				{ signal }
			)
	}));

/**
 * Keyset-paged admin Audio Health report (progress, counts, and findings or
 * album groups). Refreshes via SSE `activity.changed` with zero polling timers.
 */
export const getAudioHealthQuery = (
	getCategory: Getter<AudioHealthCategory>,
	getEnabled: Getter<boolean>,
	getGroupBy: Getter<AudioHealthGroupBy> = () => 'track'
) =>
	createInfiniteQuery(() => {
		const category = getCategory();
		const groupBy = getGroupBy();
		return {
			queryKey: LibraryManagementQueryKeyFactory.audioHealth(category, groupBy, PAGE_LIMIT),
			enabled: getEnabled(),
			staleTime: STALE_DEFAULT,
			refetchOnWindowFocus: false,
			placeholderData: keepPreviousData,
			initialPageParam: null as string | null,
			getNextPageParam: (lastPage: AudioHealthResponse) => lastPage.next_cursor ?? undefined,
			queryFn: ({ pageParam, signal }): Promise<AudioHealthResponse> =>
				api.v3.GET(
					v3('/api/v3/library/management/audio-health', {
						query: {
							category,
							group_by: groupBy,
							limit: PAGE_LIMIT,
							...(pageParam ? { cursor: pageParam } : {})
						}
					}),
					{ signal }
				)
		};
	});

/** Clears selected tracks (or all unmeasurable tracks) and wakes the loudness worker. */
export const createRemeasureAudioHealthMutation = () =>
	createAppMutation<RemeasureResponse, Error, RemeasureRequest>(() => ({
		mutationFn: (body) =>
			api.v3.POST(v3('/api/v3/library/management/audio-health/remeasure'), body),
		effects: () => [audioHealthChanged()]
	}));

/** Dismisses a track or album Audio Health finding (known lo-fi) or clears playback failures. */
export const createDismissAudioHealthMutation = () =>
	createAppMutation<AudioHealthDismissalResponse, Error, AudioHealthDismissalRequest>(() => ({
		mutationFn: (body) => api.v3.POST(v3('/api/v3/library/audio-health/dismissals'), body),
		effects: () => [audioHealthChanged()]
	}));

export interface RestoreAudioHealthInput {
	readonly track_id?: string;
	readonly album_id?: string;
	readonly category: AudioHealthDismissalCategory;
}

/** Restores a previously dismissed track or album Audio Health finding. */
export const createRestoreAudioHealthMutation = () =>
	createAppMutation<AudioHealthDismissalDeleteResponse, Error, RestoreAudioHealthInput>(() => ({
		mutationFn: (params) =>
			api.v3.DELETE(
				v3('/api/v3/library/audio-health/dismissals', {
					query: {
						category: params.category,
						...(params.track_id ? { track_id: params.track_id } : {}),
						...(params.album_id ? { album_id: params.album_id } : {})
					}
				})
			),
		effects: () => [audioHealthChanged()]
	}));

/**
 * Live overlay of active Audio Health replacements and album downloads.
 * Refreshes on `downloads.changed` without reloading the findings list.
 */
export const getAudioHealthReplacementsQuery = (getEnabled: Getter<boolean>) =>
	createQuery(() => ({
		queryKey: LibraryManagementQueryKeyFactory.audioHealthReplacements(),
		enabled: getEnabled(),
		staleTime: STALE_DEFAULT,
		refetchOnWindowFocus: false,
		queryFn: ({ signal }): Promise<AudioHealthReplacementsResponse> =>
			api.v3.GET(v3('/api/v3/library/management/audio-health/replacements'), { signal })
	}));

/** Starts 1-click or grouped album replacement searches for Audio Health tracks. */
export const createReplaceAudioHealthTracksMutation = () =>
	createAppMutation<AudioHealthReplaceResponse, Error, AudioHealthReplaceRequest>(() => ({
		mutationFn: (body) => api.v3.POST(v3('/api/v3/library/management/audio-health/replace'), body),
		effects: () => [downloadsChanged(authStore.user?.id)]
	}));

/** Surgically cancels one track's Audio Health replacement search. */
export const createCancelAudioHealthReplacementMutation = () =>
	createAppMutation<CancelHealthReplacementResponse, Error, string>(() => ({
		mutationFn: (trackId) =>
			api.v3.DELETE(
				v3('/api/v3/library/management/audio-health/replacements/{track_id}', {
					path: { track_id: trackId }
				})
			),
		effects: () => [downloadsChanged(authStore.user?.id)]
	}));

/** Cancels an entire Audio Health replacement album task from the album view. */
export const createCancelAudioHealthAlbumReplacementMutation = () =>
	createAppMutation<Schemas['DownloadActionResponse'], Error, string>(() => ({
		mutationFn: (taskId) =>
			api.v3.POST(v3('/api/v3/downloads/tasks/{task_id}/cancel', { path: { task_id: taskId } })),
		effects: () => [downloadsChanged(authStore.user?.id)]
	}));
