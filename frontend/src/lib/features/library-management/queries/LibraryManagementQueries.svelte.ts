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
	AlbumGenreEditorResponse,
	GenreCleanupAlbumPageResponse,
	GenreCleanupAlbumsParams,
	GenrePreviewRequest,
	GenrePreviewResponse,
	GenreStarterPacksResponse,
	LibraryGenreCatalogResponse,
	LibraryManagementDriftResponse,
	LibraryManagementHistoryParams,
	LibraryManagementOperationHistoryResponse,
	LibraryManagementPlanAlbumPageResponse,
	LibraryManagementPlanAlbumParams,
	LibraryManagementPlanItemPageResponse,
	LibraryManagementPlanItemParams,
	LibraryManagementPreviewDetailResponse,
	LibraryManagementRecoveryDiagnosticsResponse,
	LibraryManagementResultPageResponse,
	LibraryManagementSettingsImpactRequest,
	LibraryManagementTagEditorContext,
	ManagementItemScope,
	ManagementOverviewResponse,
	ManagementSampleReceiptResponse,
	NamingRulesPreviewRequest,
	NamingRulesPreviewResponse,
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
	getScope: Getter<ManagementItemScope | undefined> = () => undefined,
	getFailed: Getter<boolean> = () => false
) =>
	createInfiniteQuery(() => {
		const jobId = getJobId();
		const limit = getLimit();
		const scope = getScope();
		const failed = getFailed();
		return {
			enabled: Boolean(jobId),
			refetchInterval: (query: ResultsQuery) =>
				activeResultsRefetchInterval(jobId, getOperationState(), query),
			queryKey: LibraryManagementQueryKeyFactory.operationResults(
				getUserId(),
				jobId ?? '',
				limit,
				scope,
				failed
			),
			initialPageParam: undefined as string | undefined,
			queryFn: async ({ pageParam, signal }) =>
				toResultPage(
					await api.v3.GET(
						v3('/api/v3/library/management/operations/{job_id}/results', {
							path: { job_id: jobId ?? '' },
							query: { cursor: pageParam, limit, scope, failed }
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

/** How long editing must pause before a preview is asked for again. */
export const PREVIEW_PAUSE_MS = 300;

/**
 * `input` once it has stayed the same for a pause, with its key; `live` is
 * the key of what is typed now. Going to nothing, or to something from
 * nothing, settles at once: there is no typing to wait out.
 */
function settledInput<T>(input: Getter<T>, keyOf: (value: T) => string) {
	const live = $derived(keyOf(input()));
	const initial = input();
	let settled = $state.raw({ value: initial, key: keyOf(initial) });
	$effect(() => {
		const next = { value: input(), key: live };
		if (next.key === settled.key) return;
		if (!next.key || !settled.key) {
			settled = next;
			return;
		}
		const timer = setTimeout(() => (settled = next), PREVIEW_PAUSE_MS);
		return () => clearTimeout(timer);
	});
	return {
		get value() {
			return settled.value;
		},
		get key() {
			return settled.key;
		},
		get live() {
			return live;
		}
	};
}

const requestKey = (request: object | null) => (request ? JSON.stringify(request) : '');

/**
 * A script shown on the example albums, asked for once typing pauses. The
 * last answer stays while the next one loads.
 */
export const getScriptPreviewQuery = (kind: Getter<ScriptPreviewKind>, source: Getter<string>) => {
	const settled = settledInput(source, (text) => text.trim() && text);
	return createQuery(() => ({
		enabled: settled.key !== '',
		queryKey: LibraryManagementQueryKeyFactory.scriptPreview(kind(), settled.value),
		queryFn: ({ signal }) =>
			api.v3.POST(
				v3('/api/v3/settings/library/script-preview'),
				{ kind: kind(), source: settled.value },
				{ signal }
			),
		placeholderData: keepPreviousData,
		staleTime: Infinity
	}));
};

/**
 * A rule set's path rules and default naming scripts shown on the release-type
 * example albums, asked for once editing pauses. `query.data` keeps the last
 * answer of this opening while the next one loads, so rows never jump while
 * typing. `current` is the answer to the request as it is now, and nothing
 * while that is still on its way or failed: what blocks or opens anything
 * reads it, never an older answer.
 */
export const getNamingRulesPreviewQuery = (request: Getter<NamingRulesPreviewRequest | null>) => {
	const settled = settledInput(request, requestKey);
	// Keys asked for since the request last went to nothing: an answer from
	// before the sheet closed never stands in for this opening's.
	let opening: Record<string, true> = {};
	$effect(() => {
		const key = settled.key;
		if (key) opening[key] = true;
		else opening = {};
	});
	const query = createQuery<NamingRulesPreviewResponse>(() => ({
		enabled: settled.key !== '',
		queryKey: LibraryManagementQueryKeyFactory.namingRulesPreview(settled.key),
		queryFn: ({ signal }): Promise<NamingRulesPreviewResponse> => {
			const body = settled.value;
			if (!body) throw new Error('Missing naming rules preview request');
			return api.v3.POST(v3('/api/v3/settings/library/naming-rules-preview'), body, { signal });
		},
		placeholderData: (previous, previousQuery) =>
			previousQuery && opening[String(previousQuery.queryKey.at(-1))] ? previous : undefined,
		staleTime: Infinity
	}));
	const current = $derived(
		settled.key !== '' && settled.key === settled.live && !query.isPlaceholderData && !query.isError
			? query.data
			: undefined
	);
	return {
		query,
		get current() {
			return current;
		}
	};
};

/**
 * Authoritative per-root drift classification for an unsaved settings draft,
 * debounced after the first flip and cancelled via `AbortSignal` on newer edits.
 */
export const getLibraryManagementDriftQuery = (
	getUserId: Getter<string | null | undefined>,
	getRequest: Getter<LibraryManagementSettingsImpactRequest | null>,
	enabled: Getter<boolean> = () => true
) => {
	const settled = settledInput(getRequest, requestKey);
	const MAX_SESSION_KEYS = 8;
	let sessionKeys: string[] = [];
	$effect(() => {
		const key = settled.key;
		if (key && enabled()) {
			if (!sessionKeys.includes(key)) {
				sessionKeys.push(key);
				if (sessionKeys.length > MAX_SESSION_KEYS) sessionKeys.shift();
			}
		} else {
			sessionKeys = [];
		}
	});
	return createQuery<LibraryManagementDriftResponse>(() => ({
		enabled: enabled() && settled.key !== '',
		queryKey: LibraryManagementQueryKeyFactory.drift(getUserId(), settled.key),
		queryFn: ({ signal }): Promise<LibraryManagementDriftResponse> => {
			const body = settled.value;
			if (!body) throw new Error('Missing drift classification request');
			return api.v3.POST(v3('/api/v3/settings/library-management/classify-drift'), body, {
				signal
			});
		},
		retry: false,
		staleTime: 30_000,
		gcTime: 30_000,
		placeholderData: (previous, previousQuery) =>
			previousQuery && sessionKeys.includes(String(previousQuery.queryKey.at(-1)))
				? previous
				: undefined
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

export const getLibraryManagementSampleReceiptQuery = (
	getUserId: Getter<string | null | undefined>,
	getRequest: Getter<SamplePreviewRequest | null>,
	enabled: Getter<boolean> = () => true
) => {
	const settled = settledInput(getRequest, requestKey);
	return createQuery(() => ({
		enabled: enabled() && settled.key !== '',
		queryKey: LibraryManagementQueryKeyFactory.sampleReceipt(getUserId(), settled.key),
		queryFn: ({ signal }): Promise<ManagementSampleReceiptResponse> => {
			const body = settled.value;
			if (!body) throw new Error('Missing sample preview request');
			return api.v3.POST(v3('/api/v3/library/management/preview-sample'), body, { signal });
		},
		placeholderData: keepPreviousData
	}));
};

export const getLibraryManagementGenreCatalogQuery = (
	getUserId: Getter<string | null | undefined>,
	getProfileId: Getter<string | null>,
	getRootId: Getter<string | null>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const profileId = getProfileId();
		const rootId = getRootId();
		return {
			enabled: enabled(),
			queryKey: LibraryManagementQueryKeyFactory.genreCatalog(getUserId(), profileId, rootId),
			queryFn: ({ signal }): Promise<LibraryGenreCatalogResponse> =>
				api.v3.GET(
					v3('/api/v3/library/management/genres/catalog', {
						query: {
							...(profileId ? { profile_id: profileId } : {}),
							...(rootId ? { root_id: rootId } : {})
						}
					}),
					{ signal }
				),
			placeholderData: keepPreviousData
		};
	});

export const getLibraryManagementGenreStartersQuery = (
	getUserId: Getter<string | null | undefined>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		enabled: enabled(),
		queryKey: LibraryManagementQueryKeyFactory.genreStarters(getUserId()),
		queryFn: ({ signal }): Promise<GenreStarterPacksResponse> =>
			api.v3.GET(v3('/api/v3/library/management/genres/starters'), { signal }),
		staleTime: 60 * 60 * 1000
	}));

export const getLibraryManagementGenrePreviewQuery = (
	getUserId: Getter<string | null | undefined>,
	getRequest: Getter<GenrePreviewRequest | null>,
	enabled: Getter<boolean> = () => true
) => {
	const settled = settledInput(getRequest, requestKey);
	return createQuery(() => ({
		enabled: enabled() && settled.key !== '',
		queryKey: LibraryManagementQueryKeyFactory.genrePreview(getUserId(), settled.key),
		queryFn: ({ signal }): Promise<GenrePreviewResponse> => {
			const body = settled.value;
			if (!body) throw new Error('Missing genre preview request');
			return api.v3.POST(v3('/api/v3/library/management/genres/preview'), body, { signal });
		},
		placeholderData: keepPreviousData
	}));
};

export const getAlbumGenreEditorQuery = (
	getUserId: Getter<string | null | undefined>,
	getAlbumId: Getter<string | null>,
	enabled: Getter<boolean> = () => true
) =>
	createQuery(() => {
		const albumId = getAlbumId();
		return {
			enabled: enabled() && Boolean(albumId),
			queryKey: LibraryManagementQueryKeyFactory.albumGenreEditor(getUserId(), albumId ?? ''),
			queryFn: ({ signal }): Promise<AlbumGenreEditorResponse> =>
				api.v3.GET(
					v3('/api/v3/library/management/albums/{local_album_id}/genre-editor', {
						path: { local_album_id: albumId ?? '' }
					}),
					{ signal }
				)
		};
	});

export const getLibraryManagementGenreAlbumsQuery = (
	getUserId: Getter<string | null | undefined>,
	getParams: Getter<GenreCleanupAlbumsParams>,
	enabled: Getter<boolean> = () => true
) =>
	createInfiniteQuery(() => {
		const params = getParams();
		const limit = params.limit ?? 50;
		const search = params.search?.trim() || undefined;
		return {
			enabled: enabled(),
			queryKey: LibraryManagementQueryKeyFactory.genreAlbumQueue(getUserId(), params),
			initialPageParam: undefined as string | undefined,
			queryFn: ({ pageParam, signal }): Promise<GenreCleanupAlbumPageResponse> =>
				api.v3.GET(
					v3('/api/v3/library/management/genres/albums', {
						query: {
							filter: params.filter ?? 'needs_review',
							...(search ? { search } : {}),
							...(params.rootId ? { root_id: params.rootId } : {}),
							...(params.profileId ? { profile_id: params.profileId } : {}),
							limit,
							...(pageParam ? { cursor: pageParam } : {})
						}
					}),
					{ signal }
				),
			getNextPageParam: (lastPage: GenreCleanupAlbumPageResponse) =>
				lastPage.next_cursor ?? undefined,
			placeholderData: keepPreviousData
		};
	});
