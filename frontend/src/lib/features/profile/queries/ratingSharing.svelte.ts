import { createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { authStore } from '$lib/stores/authStore.svelte';
import { STALE_LIVE } from '$lib/queries/staleTime';
import { createAppMutation, ratingSharingChanged } from '$lib/queries/effects';
import { RatingQueryKeyFactory } from '$lib/queries/featureKeys';
import { captureUserContext, isSameUser } from '$lib/queries/userContext';

/** Whether the caller shares ratings across copies of a recording. */
export const getRatingSharingQuery = (getEnabled: Getter<boolean>) =>
	createQuery(() => ({
		enabled: getEnabled() && Boolean(authStore.user?.id),
		staleTime: STALE_LIVE,
		queryKey: RatingQueryKeyFactory.sharing(authStore.user?.id),
		queryFn: ({ signal }: { signal?: AbortSignal } = {}) =>
			api.v3.GET(v3('/api/v3/me/rating-sharing'), { signal })
	}));

/**
 * How many recordings the caller rated copies of differently, read fresh on
 * the click that turns sharing on.
 */
export const fetchRatingSharingConflicts = async (signal?: AbortSignal): Promise<number> =>
	(await api.v3.GET(v3('/api/v3/me/rating-sharing/conflicts'), { signal })).conflicts;

/** Turns sharing ratings across copies on or off. */
export const createSetRatingSharingMutation = () =>
	createAppMutation(() => ({
		mutationFn: (enabled: boolean) => api.v3.PUT(v3('/api/v3/me/rating-sharing'), { enabled }),
		onMutate: captureUserContext,
		effects: (_data, _enabled, ctx) => (isSameUser(ctx) ? [ratingSharingChanged(ctx.userId)] : [])
	}));
