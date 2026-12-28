import { createInfiniteQuery, createQuery, keepPreviousData } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { audioHealthChanged, createAppMutation } from '$lib/queries/effects';
import { STALE_DEFAULT } from '$lib/queries/staleTime';
import { LibraryManagementQueryKeyFactory } from './LibraryManagementQueryKeyFactory';

type Schemas = components['schemas'];

export type AudioHealthCategory = Schemas['AudioHealthCategory'];
export type AudioHealthResponse = Schemas['AudioHealthResponse'];
export type AudioHealthItem = AudioHealthResponse['items'][number];
export type RemeasureRequest = Schemas['RemeasureRequest'];
export type RemeasureResponse = Schemas['RemeasureResponse'];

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
 * Keyset-paged admin Audio Health report (progress, counts, and findings).
 * Refreshes via SSE `activity.changed` (`LIBRARY_MANAGEMENT` sweep) with zero
 * polling timers.
 */
export const getAudioHealthQuery = (
	getCategory: Getter<AudioHealthCategory>,
	getEnabled: Getter<boolean>
) =>
	createInfiniteQuery(() => {
		const category = getCategory();
		return {
			queryKey: LibraryManagementQueryKeyFactory.audioHealth(category, PAGE_LIMIT),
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
