import {
	operationsQuery,
	previewAlbumsQuery,
	previewItemsQuery
} from '$lib/features/library-management/queries/listQueries';
import { v3 } from '$lib/api/v3/endpoint';
import {
	createInfiniteQuery,
	createQuery,
	keepPreviousData,
	queryOptions
} from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { getApiUrl } from '$lib/api/api-utils';
import { api } from '$lib/api/client';
import {
	toHistory,
	toPlanAlbumPage,
	toPlanItemPage,
	toPreviewDetail,
	toResultPage,
	toTagEditor
} from './libraryManagementAdapters';

import { LibraryManagementQueryKeyFactory } from './LibraryManagementQueryKeyFactory';
import type {
	LibraryManagementHistoryParams,
	LibraryManagementOperationHistoryResponse,
	LibraryManagementPlanAlbumPageResponse,
	LibraryManagementPlanAlbumParams,
	LibraryManagementPlanItemPageResponse,
	LibraryManagementPlanItemParams,
	LibraryManagementPreviewDetailResponse,
	LibraryManagementRecoveryDiagnosticsResponse,
	LibraryManagementResultPageResponse,
	LibraryManagementTagEditorContext,
	ManagementItemScope,
	ManagementOverviewResponse,
	ManagementSampleReceiptResponse,
	SamplePreviewRequest,
	ScriptPreviewKind
} from './types';

type PreviewQuery = { state: { data?: LibraryManagementPreviewDetailResponse } };
type OverviewQuery = { state: { data?: ManagementOverviewResponse } };
type ResultsQuery = {
	state: { data?: { pages: LibraryManagementResultPageResponse[] } };
};

const TERMINAL_JOB_STATES = ['failed', 'cancelled', 'discarded', 'stopped', 'succeeded'];

const activeOverviewRefetchInterval = (query: OverviewQuery): number | false => {
	const active = query.state.data?.active_job;
	if (!active) return false;
	return TERMINAL_JOB_STATES.includes(active.state) ? false : 2000;
};

const activePreviewRefetchInterval = (jobId: string | null, query: PreviewQuery) => {
	if (!jobId) return false;
	const preview = query.state.data;
	if (!preview) return 2000;
	if (
		preview.ready_for_confirmation ||
		preview.stale ||
		preview.expired ||
		['failed', 'cancelled', 'discarded', 'stopped', 'succeeded'].includes(preview.state)
	)
		return false;
	return 2000;
};

const activeResultsRefetchInterval = (
	jobId: string | null,
	operationState: string | null,
	query: ResultsQuery
) => {
	if (!jobId) return false;
	const terminalOperationStates = ['failed', 'cancelled', 'discarded', 'stopped', 'succeeded'];
	if (operationState && !terminalOperationStates.includes(operationState)) {
		return 2000;
	}
	const pages = query.state.data?.pages;
	if (!pages) return 2000;
	const hasPendingResults = pages.some((page) =>
		page.items.some(
			(item) => !['succeeded', 'failed', 'skipped', 'not_scheduled'].includes(item.work_state)
		)
	);
	if (!hasPendingResults) return false;
	if (operationState && ['failed', 'cancelled', 'discarded', 'stopped'].includes(operationState)) {
		return false;
	}
	return 2000;
};

export const getLibraryManagementSettingsQueryOptions = (userId: string | null | undefined) =>
	queryOptions({
		queryKey: LibraryManagementQueryKeyFactory.settings(userId),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/settings/library-management'), { signal })
	});

export const getLibraryManagementSettingsQuery = (
	getUserId: Getter<string | null | undefined>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		...getLibraryManagementSettingsQueryOptions(getUserId()),
		enabled: enabled()
	}));

export const getLibraryManagementTagEditorQuery = (
	getUserId: Getter<string | null | undefined>,
	getTrackId: Getter<string | null>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const trackId = getTrackId();
		return {
			enabled: enabled() && Boolean(trackId),
			queryKey: LibraryManagementQueryKeyFactory.tagEditor(getUserId(), trackId ?? ''),
			queryFn: async ({ signal }): Promise<LibraryManagementTagEditorContext> =>
				toTagEditor(
					await api.v3.GET(
						v3('/api/v3/library/management/tracks/{track_id}/tag-editor', {
							path: { track_id: trackId ?? '' }
						}),
						{
							signal
						}
					)
				)
		};
	});

export const getLibraryManagementPresetDiffQuery = (
	getUserId: Getter<string | null | undefined>,
	getProfileId: Getter<string | null>
) =>
	createQuery(() => {
		const profileId = getProfileId();
		return {
			enabled: Boolean(profileId),
			queryKey: LibraryManagementQueryKeyFactory.presetDiff(getUserId(), profileId ?? ''),
			queryFn: ({ signal }) =>
				api.v3.GET(
					v3('/api/v3/settings/library-management/profiles/{profile_id}/preset-diff', {
						path: { profile_id: profileId ?? '' }
					}),
					{ signal }
				)
		};
	});

export const getLibraryManagementActivationPreviewQuery = (
	getUserId: Getter<string | null | undefined>,
	getJobId: Getter<string | null>
) =>
	createQuery(() => {
		const jobId = getJobId();
		return {
			enabled: Boolean(jobId),
			refetchInterval: (query: PreviewQuery) => activePreviewRefetchInterval(jobId, query),
			queryKey: LibraryManagementQueryKeyFactory.activationPreview(getUserId(), jobId ?? ''),
			queryFn: async ({ signal }): Promise<LibraryManagementPreviewDetailResponse> =>
				toPreviewDetail(
					await api.v3.GET(
						v3('/api/v3/settings/library-management/activation-previews/{job_id}', {
							path: { job_id: jobId ?? '' }
						}),
						{
							signal
						}
					)
				)
		};
	});

export const getLibraryManagementPreviewQuery = (
	getUserId: Getter<string | null | undefined>,
	getJobId: Getter<string | null>
) =>
	createQuery(() => {
		const jobId = getJobId();
		return {
			enabled: Boolean(jobId),
			refetchInterval: (query: PreviewQuery) => activePreviewRefetchInterval(jobId, query),
			queryKey: LibraryManagementQueryKeyFactory.preview(getUserId(), jobId ?? ''),
			queryFn: async ({ signal }) =>
				toPreviewDetail(
					await api.v3.GET(
						v3('/api/v3/library/management/previews/{job_id}', { path: { job_id: jobId ?? '' } }),
						{ signal }
					)
				)
		};
	});

export const getLibraryManagementPlanItemsQuery = (
	getUserId: Getter<string | null | undefined>,
	getJobId: Getter<string | null>,
	getParams: Getter<LibraryManagementPlanItemParams> = () => ({})
) =>
	createInfiniteQuery(() => {
		const jobId = getJobId();
		const params = getParams();
		const limit = params.limit ?? 100;
		return {
			enabled: Boolean(jobId),
			queryKey: LibraryManagementQueryKeyFactory.previewItems(getUserId(), jobId ?? '', params),
			initialPageParam: undefined as string | undefined,
			queryFn: async ({ pageParam, signal }) =>
				toPlanItemPage(
					await api.v3.GET(
						v3('/api/v3/library/management/previews/{job_id}/items', {
							path: { job_id: jobId ?? '' },
							query: previewItemsQuery({
								...params,
								cursor: pageParam,
								limit
							})
						}),
						{ signal }
					)
				),
			getNextPageParam: (lastPage: LibraryManagementPlanItemPageResponse) =>
				lastPage.next_cursor ?? undefined
		};
	});

export const getLibraryManagementOperationsQuery = (
	getUserId: Getter<string | null | undefined>,
	getParams: Getter<LibraryManagementHistoryParams> = () => ({})
) =>
	createInfiniteQuery(() => {
		const params = getParams();
		return {
			queryKey: LibraryManagementQueryKeyFactory.operations(getUserId(), params),
			initialPageParam: undefined as string | undefined,
			queryFn: async ({ pageParam, signal }) =>
				toHistory(
					await api.v3.GET(
						v3('/api/v3/library/management/operations', {
							query: operationsQuery({ ...params, cursor: pageParam })
						}),
						{ signal }
					)
				),
			getNextPageParam: (lastPage: LibraryManagementOperationHistoryResponse) =>
				lastPage.next_cursor ?? undefined
		};
	});

export const fetchLibraryManagementOperation = async (
	jobId: string,
	signal?: AbortSignal
): Promise<LibraryManagementPreviewDetailResponse> =>
	toPreviewDetail(
		await api.v3.GET(
			v3('/api/v3/library/management/operations/{job_id}', { path: { job_id: jobId } }),
			{ signal }
		)
	);

export const getLibraryManagementOperationQuery = (
	getUserId: Getter<string | null | undefined>,
	getJobId: Getter<string | null>
) =>
	createQuery(() => {
		const jobId = getJobId();
		return {
			enabled: Boolean(jobId),
			refetchInterval: (query: PreviewQuery) => activePreviewRefetchInterval(jobId, query),
			queryKey: LibraryManagementQueryKeyFactory.operation(getUserId(), jobId ?? ''),
			queryFn: ({ signal }) => fetchLibraryManagementOperation(jobId ?? '', signal)
		};
	});

export const getLibraryManagementOperationResultsQuery = (
	getUserId: Getter<string | null | undefined>,
	getJobId: Getter<string | null>,
	getLimit: Getter<number> = () => 100,
	getOperationState: Getter<string | null> = () => null,
	getScope: Getter<ManagementItemScope | undefined> = () => undefined
) =>
	createInfiniteQuery(() => {
		const jobId = getJobId();
		const limit = getLimit();
		const scope = getScope();
		return {
			enabled: Boolean(jobId),
			refetchInterval: (query: ResultsQuery) =>
				activeResultsRefetchInterval(jobId, getOperationState(), query),
			queryKey: LibraryManagementQueryKeyFactory.operationResults(
				getUserId(),
				jobId ?? '',
				limit,
				scope
			),
			initialPageParam: undefined as string | undefined,
			queryFn: async ({ pageParam, signal }) =>
				toResultPage(
					await api.v3.GET(
						v3('/api/v3/library/management/operations/{job_id}/results', {
							path: { job_id: jobId ?? '' },
							query: { cursor: pageParam, limit, scope }
						}),
						{ signal }
					)
				),
			getNextPageParam: (lastPage: LibraryManagementResultPageResponse) =>
				lastPage.next_cursor ?? undefined
		};
	});

export const getLibraryManagementRecoveryQuery = (
	getUserId: Getter<string | null | undefined>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		enabled: enabled(),
		queryKey: LibraryManagementQueryKeyFactory.recovery(getUserId()),
		queryFn: async ({ signal }): Promise<LibraryManagementRecoveryDiagnosticsResponse> =>
			await api.v3.GET(v3('/api/v3/library/management/recovery/diagnostics'), { signal })
	}));

export const getLibraryManagementAutomaticSkippedQuery = (
	getUserId: Getter<string | null | undefined>,
	enabled: Getter<boolean> = () => true,
	refetchInterval: Getter<number | false> = () => false
) =>
	createQuery(() => ({
		enabled: enabled(),
		refetchInterval: refetchInterval(),
		queryKey: LibraryManagementQueryKeyFactory.automaticSkipped(getUserId()),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/library/management/automatic/skipped'), { signal })
	}));

export const TAKEOVERS_POLL_MS = 5_000;

// Albums left unmanaged because their files were changed outside the app,
// and how many of them wait to be handed back. Read again while any wait.
export const getLibraryManagementTakeoversQuery = (
	getUserId: Getter<string | null | undefined>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		enabled: enabled(),
		refetchInterval: (query: { state: { data?: { handing_back: number } } }) =>
			(query.state.data?.handing_back ?? 0) > 0 ? TAKEOVERS_POLL_MS : false,
		queryKey: LibraryManagementQueryKeyFactory.takeovers(getUserId()),
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/library/management/takeovers'), { signal })
	}));

export const getLibraryManagementActivationHealthQuery = (
	getUserId: Getter<string | null | undefined>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		enabled: enabled(),
		queryKey: LibraryManagementQueryKeyFactory.activationHealth(getUserId()),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/settings/library-management/activation-health'), { signal })
	}));

// How safely each library folder can be written to, as last checked.
// Reading it checks nothing.
export const getLibraryManagementPlacementQuery = (
	getUserId: Getter<string | null | undefined>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		enabled: enabled(),
		queryKey: LibraryManagementQueryKeyFactory.placement(getUserId()),
		queryFn: ({ signal }) =>
			api.v3.GET(v3('/api/v3/settings/library-management/placement'), { signal })
	}));

/** How long typing must pause before a script is shown again. */
export const SCRIPT_PREVIEW_PAUSE_MS = 300;

/**
 * A script shown on the example albums, asked for once typing pauses. The
 * last answer stays while the next one loads.
 */
export const getScriptPreviewQuery = (kind: Getter<ScriptPreviewKind>, source: Getter<string>) => {
	let settled = $state(source());
	$effect(() => {
		const next = source();
		const timer = setTimeout(() => (settled = next), SCRIPT_PREVIEW_PAUSE_MS);
		return () => clearTimeout(timer);
	});
	return createQuery(() => ({
		enabled: settled.trim() !== '',
		queryKey: LibraryManagementQueryKeyFactory.scriptPreview(kind(), settled),
		queryFn: ({ signal }) =>
			api.v3.POST(
				v3('/api/v3/settings/library/script-preview'),
				{ kind: kind(), source: settled },
				{ signal }
			),
		placeholderData: keepPreviousData,
		staleTime: Infinity
	}));
};

export const getLibraryManagementOverviewQuery = (
	getUserId: Getter<string | null | undefined>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		enabled: enabled(),
		refetchInterval: (query: OverviewQuery) => activeOverviewRefetchInterval(query),
		queryKey: LibraryManagementQueryKeyFactory.overview(getUserId()),
		queryFn: ({ signal }): Promise<ManagementOverviewResponse> =>
			api.v3.GET(v3('/api/v3/library/management/overview'), { signal })
	}));

export const getLibraryManagementPreviewAlbumsQuery = (
	getUserId: Getter<string | null | undefined>,
	getJobId: Getter<string | null>,
	getParams: Getter<LibraryManagementPlanAlbumParams> = () => ({})
) =>
	createInfiniteQuery(() => {
		const jobId = getJobId();
		const params = getParams();
		const limit = params.limit ?? 50;
		return {
			enabled: Boolean(jobId),
			queryKey: LibraryManagementQueryKeyFactory.previewAlbums(getUserId(), jobId ?? '', params),
			initialPageParam: undefined as string | undefined,
			queryFn: async ({ pageParam, signal }) =>
				toPlanAlbumPage(
					await api.v3.GET(
						v3('/api/v3/library/management/previews/{job_id}/albums', {
							path: { job_id: jobId ?? '' },
							query: previewAlbumsQuery({
								...params,
								cursor: pageParam,
								limit
							})
						}),
						{ signal }
					)
				),
			getNextPageParam: (lastPage: LibraryManagementPlanAlbumPageResponse) =>
				lastPage.next_cursor ?? undefined
		};
	});

/** How long edits must pause before a live sample receipt is requested again. */
export const SAMPLE_RECEIPT_PAUSE_MS = 300;

export const getLibraryManagementSampleReceiptQuery = (
	getUserId: Getter<string | null | undefined>,
	getRequest: Getter<SamplePreviewRequest | null>,
	enabled: Getter<boolean> = () => true
) => {
	let settled = $state<{ request: SamplePreviewRequest | null; fingerprint: string }>({
		request: getRequest(),
		fingerprint: getRequest() ? JSON.stringify(getRequest()) : ''
	});
	$effect(() => {
		const next = getRequest();
		const fingerprint = next ? JSON.stringify(next) : '';
		const timer = setTimeout(() => {
			settled = { request: next, fingerprint };
		}, SAMPLE_RECEIPT_PAUSE_MS);
		return () => clearTimeout(timer);
	});
	return createQuery(() => ({
		enabled: enabled() && Boolean(settled.request),
		queryKey: LibraryManagementQueryKeyFactory.sampleReceipt(getUserId(), settled.fingerprint),
		queryFn: ({ signal }): Promise<ManagementSampleReceiptResponse> => {
			const body = settled.request;
			if (!body) throw new Error('Missing sample preview request');
			return api.v3.POST(v3('/api/v3/library/management/preview-sample'), body, { signal });
		},
		placeholderData: keepPreviousData
	}));
};

/** URL for an embedded/external artwork thumbnail cached on a management preview item. */
export function libraryManagementPreviewArtworkUrl(
	jobId: string,
	ordinal: number,
	sha256: string
): string {
	return getApiUrl(
		v3('/api/v3/library/management/previews/{job_id}/items/{ordinal}/artwork/{sha256}', {
			path: { job_id: jobId, ordinal, sha256 }
		})
	);
}
