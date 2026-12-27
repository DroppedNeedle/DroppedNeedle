import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { createQuery } from '@tanstack/svelte-query';
import { FollowQueryKeyFactory } from './FollowQueryKeyFactory';
import { authStore } from '$lib/stores/authStore.svelte';
import { STALE_DEFAULT } from '$lib/queries/staleTime';

type Getter<T> = () => T;

export const getAutoDownloadApprovalsQuery = (getEnabled: Getter<boolean>) =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.adminApprovals(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/requests/auto-download-approvals'), { signal }),
		enabled: getEnabled()
	}));

// The bulk "Lidarr Import" approval cards.
export const getAutoDownloadApprovalBatchesQuery = (getEnabled: Getter<boolean>) =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.adminApprovalBatches(authStore.user?.id),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/requests/auto-download-approval-batches'), {
				signal
			}),
		enabled: getEnabled()
	}));

export const getPendingApprovalCountQuery = (getEnabled: Getter<boolean>) =>
	createQuery(() => ({
		queryKey: FollowQueryKeyFactory.pendingApprovalCount(authStore.user?.id),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/requests/approvals/count'), { signal }),
		enabled: getEnabled() && !!authStore.user?.id,
		staleTime: STALE_DEFAULT,
		// Safety net behind `approvals.changed` SSE.
		refetchInterval: 5 * 60_000,
		refetchIntervalInBackground: false,
		refetchOnReconnect: 'always' as const,
		refetchOnWindowFocus: false
	}));
