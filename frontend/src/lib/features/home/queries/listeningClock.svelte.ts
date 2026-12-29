import { createQuery } from '@tanstack/svelte-query';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import { createAppMutation } from '$lib/queries/effects';
import { SoundQueryKeyFactory } from '$lib/queries/featureKeys';
import { authStore } from '$lib/stores/authStore.svelte';

const userId = () => authStore.user?.id;

/** Lightweight Listening Clock summary for the lazy-loaded Home board `listening_clock` widget. */
export const getHomeListeningClockQuery = (getEnabled: () => boolean = () => true) =>
	createQuery(() => ({
		enabled: getEnabled() && Boolean(userId()),
		queryKey: SoundQueryKeyFactory.clock(userId(), null),
		queryFn: ({ signal }: { signal: AbortSignal }) =>
			api.v3.GET(v3('/api/v3/sound/clock'), { signal }),
		retry: (count: number, error: unknown) =>
			!(error instanceof ApiError && error.status < 500) && count < 1
	}));

/** Start continuous circadian radio for the caller's current local hour from Home. */
export const createHomeClockRightNowMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (vars: { tz?: string | null; limit?: number } = {}) =>
			api.v3.POST(v3('/api/v3/sound/clock/right-now'), {
				...(vars.tz ? { tz: vars.tz } : {}),
				limit: vars.limit ?? 25
			})
	}));
