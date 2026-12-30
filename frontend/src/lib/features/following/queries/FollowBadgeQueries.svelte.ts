import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { createQuery } from '@tanstack/svelte-query';
import { authStore } from '$lib/stores/authStore.svelte';
import { STALE_SLOW } from '$lib/queries/staleTime';
import { FollowQueryKeyFactory } from './FollowQueryKeyFactory';

// Drives the concerts half of the sidebar badge pair; SSE `concerts_new` +
// reconnectEffects + window focus keep it current without an idle poll timer.
export const getUnseenConcertsCountQuery = () =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.concertsUnseen(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/following/concerts/unseen-count'), { signal }),
		enabled: !!authStore.user?.id,
		staleTime: STALE_SLOW
	}));

// Drives the sidebar badge; the feed only changes when the daily poller runs,
// so SSE `auto_download_enqueued` + reconnectEffects + focus refetch are enough.
export const getUnseenNewReleasesCountQuery = () =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.newReleasesUnseen(authStore.user?.id),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/following/new-releases/unseen-count'), { signal }),
		enabled: !!authStore.user?.id,
		staleTime: STALE_SLOW
	}));
