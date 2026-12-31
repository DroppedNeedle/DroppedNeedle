import { createQuery } from '@tanstack/svelte-query';
import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import { authStore } from '$lib/stores/authStore.svelte';
import { ProblemsQueryKeyFactory } from '$lib/queries/featureKeys';

export type ProblemsResponse = components['schemas']['ProblemsResponse'];
export type Problem = components['schemas']['Problem'];
export type ProblemKind = components['schemas']['ProblemKind'];
export type ProblemSeverity = components['schemas']['ProblemSeverity'];

/** What is wrong now. Admin only; safety-polled every 5 minutes while visible. */
export const getAdminProblemsQuery = (options?: { refetchOnMount?: boolean | 'always' }) =>
	createQuery(() => ({
		enabled: authStore.isAdmin,
		queryKey: ProblemsQueryKeyFactory.list(),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/admin/problems'), { signal }),
		refetchInterval: 5 * 60_000,
		refetchIntervalInBackground: false,
		refetchOnWindowFocus: false,
		...(options?.refetchOnMount !== undefined ? { refetchOnMount: options.refetchOnMount } : {})
	}));

/** Counts by severity. */
export function countBySeverity(problems: Problem[]): Record<ProblemSeverity, number> {
	const counts: Record<ProblemSeverity, number> = { broken: 0, warning: 0, info: 0 };
	for (const problem of problems) counts[problem.severity] += 1;
	return counts;
}

/** Stable identity of one problem, ignoring counts that drift as more items appear. */
export function problemKey(problem: Problem): string {
	return JSON.stringify([
		problem.severity,
		problem.kind,
		problem.subject ?? null,
		problem.disk?.path ?? null
	]);
}
