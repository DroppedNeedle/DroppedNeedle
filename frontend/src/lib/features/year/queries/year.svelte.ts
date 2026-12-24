import { createQuery, keepPreviousData, useQueryClient } from '@tanstack/svelte-query';
import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { createAppMutation, yearReviewListensChanged } from '$lib/queries/effects';
import {
	ScrobblePreferencesQueryKeyFactory,
	YearReviewQueryKeyFactory
} from '$lib/queries/featureKeys';

export type YearReviewYears = components['schemas']['YearReviewYears'];
export type YearReview = components['schemas']['YearReview'];

// The year is counted in the calendar of this device's time zone.
const deviceZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone;

export const getYearReviewYearsQuery = (enabled: () => boolean = () => true) => {
	const zone = deviceZone();
	return createQuery(() => ({
		queryKey: YearReviewQueryKeyFactory.years(authStore.user?.id, zone),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/me/year-in-review', { query: { zone } }), { signal }),
		placeholderData: keepPreviousData,
		enabled: Boolean(authStore.user?.id) && enabled()
	}));
};

// The year honors the caller's stored account preference for ListenBrainz listens.
export const getYearReviewQuery = (year: () => number) => {
	const zone = deviceZone();
	return createQuery(() => ({
		queryKey: YearReviewQueryKeyFactory.year(authStore.user?.id, year(), zone),
		queryFn: ({ signal }) =>
			api.v3.GET(
				v3('/api/v3/me/year-in-review/{year}', {
					path: { year: year() },
					query: { zone }
				}),
				{ signal }
			),
		placeholderData: keepPreviousData,
		enabled: Boolean(authStore.user?.id)
	}));
};

// Save the caller's account-level ListenBrainz opt-in through scrobble preferences.
export const createSetYearListensMutation = () => {
	const client = useQueryClient();
	return createAppMutation(
		() => ({
			effects: () => [yearReviewListensChanged(authStore.user?.id)],
			mutationFn: (enabled: boolean) =>
				api.v3.PUT(v3('/api/v3/me/scrobble-preferences'), {
					auto_request_personal_mix: null,
					navidrome_handles_external_scrobbles: null,
					now_playing_visibility: null,
					scrobble_to_lastfm: null,
					scrobble_to_listenbrainz: null,
					timezone: null,
					year_review_include_listens: enabled
				}),
			onMutate: () => ({ userId: authStore.user?.id }),
			onSuccess: async (preferences, _enabled, context) => {
				const userId = context.userId;
				if (!userId || authStore.user?.id !== userId) return;
				await setQueryDataWithPersister(
					ScrobblePreferencesQueryKeyFactory.get(userId),
					preferences,
					undefined,
					client
				);
			},
			onError: () => {
				toastStore.notify('Could not update your ListenBrainz setting.', 'error');
			}
		}),
		client
	);
};
