import { key, userScope } from '$lib/queries/keys';
import type { HistoryParams } from './historyQuery';

type UserId = string | null | undefined;

// Every key is the caller's and nests under `all(userId)`, so one prefix
// invalidation sweeps the whole request surface after any mutation.
export const RequestQueryKeyFactory = {
	feature: 'requests',
	all: (userId: UserId) => key(userScope(userId), 'requests'),
	active: (userId: UserId) => [...RequestQueryKeyFactory.all(userId), 'active'] as const,
	activeCount: (userId: UserId) => [...RequestQueryKeyFactory.all(userId), 'active-count'] as const,
	// The caller's own open requests, even for an admin who sees everyone's.
	activeMine: (userId: UserId) => [...RequestQueryKeyFactory.all(userId), 'active-mine'] as const,
	history: (userId: UserId, params: HistoryParams) =>
		[
			...RequestQueryKeyFactory.all(userId),
			'history',
			params.page ?? 1,
			params.pageSize ?? 20,
			params.status ?? '',
			params.sort ?? '',
			params.kind ?? '',
			params.requester ?? ''
		] as const,
	approvals: (userId: UserId) => [...RequestQueryKeyFactory.all(userId), 'approvals'] as const,
	approvalBatches: (userId: UserId) =>
		[...RequestQueryKeyFactory.all(userId), 'approval-batches'] as const
};
