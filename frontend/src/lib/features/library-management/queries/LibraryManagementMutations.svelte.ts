import { v3 } from '$lib/api/v3/endpoint';
import {
	albumMatchesChanged,
	catalogChanged,
	createAppMutation,
	libraryOperationsChanged,
	libraryPlacementChanged
} from '$lib/queries/effects';
import { authStore } from '$lib/stores/authStore.svelte';

import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { toPreviewDetail, toReplanAlbumResponse } from './libraryManagementAdapters';
import type { OperationResponse } from '$lib/features/library-management/queries/LibraryOperationsTypes';
import { operationControlUrl } from '$lib/features/library-management/queries/LibraryOperationMutations.svelte';
import { toastStore } from '$lib/stores/toast';

import type {
	AlbumGenreSuggestionsResponse,
	ApplyAlbumGenresRequest,
	ApplyAlbumGenresResponse,
	GenreExportRequest,
	GenreImportRequest,
	LibraryManagementActivationConfirmRequest,
	LibraryManagementActivationPreflightRequest,
	LibraryManagementActivationPreflightResponse,
	LibraryManagementActivationPreviewRequest,
	LibraryManagementApplyRequest,
	LibraryManagementBaselinePurgeRequest,
	LibraryManagementBaselineRestorePreviewRequest,
	LibraryManagementDirectOrganizeRequest,
	LibraryManagementDirectOrganizeResponse,
	LibraryManagementDiscardRequest,
	LibraryManagementPreviewCreateRequest,
	LibraryManagementPreviewCreatedResponse,
	LibraryManagementPreviewDetailResponse,
	LibraryManagementPreviewReissueResponse,
	LibraryManagementProfileCopyRequest,
	LibraryManagementProfileDeleteRequest,
	LibraryManagementProfileExportRequest,
	LibraryManagementProfileImportPreviewRequest,
	LibraryManagementProfileImportRequest,
	LibraryManagementReplanAlbumRequest,
	LibraryManagementReplanAlbumResponse,
	LibraryManagementReplanFailedRequest,
	LibraryManagementSettingsImpactRequest,
	LibraryManagementSettingsUpdateRequest,
	LibraryManagementTagEditPreviewRequest,
	LibraryManagementTagEditResponse,
	LibraryManagementUndoRequest,
	LibraryManagementUndoResponse
} from './types';

const showActionError = (fallback: string) => (error: Error) => {
	toastStore.fromError(error, fallback);
};

const showQueued = (message: string) => () => {
	toastStore.show({ message, type: 'success' });
};

const catalog = () => [catalogChanged(authStore.user?.id)];

export const createUpdateLibraryManagementSettingsMutation = () =>
	createAppMutation(() => ({
		mutationFn: (request: LibraryManagementSettingsUpdateRequest) =>
			api.v3.PUT(v3('/api/v3/settings/library-management'), request),
		effects: catalog
	}));

export const createPreviewLibraryManagementSettingsImpactMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (request: LibraryManagementSettingsImpactRequest) =>
			api.v3.POST(v3('/api/v3/settings/library-management/impact'), request)
	}));

export const createClassifyLibraryManagementDriftMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (request: LibraryManagementSettingsImpactRequest) =>
			api.v3.POST(v3('/api/v3/settings/library-management/classify-drift'), request)
	}));

export const createValidateLibraryManagementSettingsMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (request: LibraryManagementSettingsImpactRequest) =>
			api.v3.POST(v3('/api/v3/settings/library-management/validate'), request)
	}));

export const createCopyLibraryManagementProfileMutation = () =>
	createAppMutation(() => ({
		mutationFn: (input: { profileId: string; request: LibraryManagementProfileCopyRequest }) =>
			api.v3.POST(
				v3('/api/v3/settings/library-management/profiles/{profile_id}/copy', {
					path: { profile_id: input.profileId }
				}),
				input.request
			),
		effects: catalog
	}));

export const createDeleteLibraryManagementProfileMutation = () =>
	createAppMutation(() => ({
		mutationFn: (input: { profileId: string; request: LibraryManagementProfileDeleteRequest }) =>
			api.v3.DELETE(
				v3('/api/v3/settings/library-management/profiles/{profile_id}', {
					path: { profile_id: input.profileId }
				}),
				input.request
			),
		effects: catalog
	}));

export const createExportLibraryManagementProfileMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (input: { profileId: string; request: LibraryManagementProfileExportRequest }) =>
			api.v3.POST(
				v3('/api/v3/settings/library-management/profiles/{profile_id}/export', {
					path: { profile_id: input.profileId }
				}),
				input.request
			)
	}));

export const createPreviewLibraryManagementProfileImportMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (request: LibraryManagementProfileImportPreviewRequest) =>
			api.v3.POST(v3('/api/v3/settings/library-management/profile-imports/preview'), request)
	}));

export const createImportLibraryManagementProfileMutation = () =>
	createAppMutation(() => ({
		mutationFn: (request: LibraryManagementProfileImportRequest) =>
			api.v3.POST(v3('/api/v3/settings/library-management/profile-imports'), request),
		effects: catalog
	}));

export const createLibraryManagementActivationPreviewMutation = (options?: { silent?: boolean }) =>
	createAppMutation(() => ({
		mutationFn: (request: LibraryManagementActivationPreviewRequest) =>
			api.v3.POST(v3('/api/v3/settings/library-management/activation-previews'), request),
		onSuccess: (result) => {
			if (options?.silent) return;
			toastStore.show({
				message: result.existing ? 'Active dry run resumed' : 'Activation dry run queued',
				type: 'success'
			});
		},
		effects: catalog,
		onError: (error: Error) => {
			if (!options?.silent) showActionError('Could not queue the activation preview')(error);
		}
	}));

export const createPreflightManagementActivationMutation = (options?: { silent?: boolean }) =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (
			request: LibraryManagementActivationPreflightRequest
		): Promise<LibraryManagementActivationPreflightResponse> =>
			api.v3.POST(v3('/api/v3/settings/library-management/activation/preflight'), request),
		onError: (error: Error) => {
			if (!options?.silent) showActionError('Could not run activation sample check')(error);
		}
	}));

export const createConfirmLibraryManagementActivationMutation = (options?: { silent?: boolean }) =>
	createAppMutation(() => ({
		mutationFn: (request: LibraryManagementActivationConfirmRequest) =>
			api.v3.POST(v3('/api/v3/settings/library-management/activation-confirmations'), request),
		effects: catalog,
		onSuccess: (result) => {
			if (options?.silent) return;
			toastStore.show({
				message: result.organize_job_id
					? 'Automatic organization activated and existing albums queued'
					: 'File organization activated',
				type: 'success'
			});
		},
		onError: (error: Error) => {
			if (!options?.silent) showActionError('Could not activate file organization')(error);
		}
	}));

export const createLibraryManagementPreviewMutation = (options?: { silent?: boolean }) =>
	createAppMutation(() => ({
		mutationFn: (
			request: LibraryManagementPreviewCreateRequest
		): Promise<LibraryManagementPreviewCreatedResponse> =>
			api.v3.POST(v3('/api/v3/library/management/previews'), request),
		effects: options?.silent ? () => [] : catalog,
		onSuccess: () => {
			if (!options?.silent) showQueued('Organization preview queued')();
		},
		onError: (error: Error) => {
			if (!options?.silent) showActionError('Could not queue the management preview')(error);
		}
	}));

export const createApplyLibraryManagementPreviewMutation = (options?: { silent?: boolean }) =>
	createAppMutation(() => ({
		mutationFn: async (input: {
			jobId: string;
			request: LibraryManagementApplyRequest;
		}): Promise<OperationResponse> =>
			await api.v3.POST(
				v3('/api/v3/library/management/previews/{job_id}/apply', { path: { job_id: input.jobId } }),
				{
					...input.request,
					confirmation: input.request.confirmation ?? false,
					...(input.request.selection !== undefined ? { selection: input.request.selection } : {})
				}
			),
		effects: catalog,
		onSuccess: () => {
			if (!options?.silent) showQueued('Organization work queued')();
		},
		onError: (error: Error) => {
			// The apply dialog replaces a refused token and tries once more.
			if (error instanceof ApiError && error.code === 'PREVIEW_TOKEN_INVALID') return;
			if (!options?.silent) showActionError('Could not apply this management preview')(error);
		}
	}));

export const createReplanLibraryManagementAlbumMutation = () =>
	createAppMutation(() => ({
		mutationFn: async (input: {
			jobId: string;
			albumId: string;
			request: LibraryManagementReplanAlbumRequest;
		}): Promise<LibraryManagementReplanAlbumResponse> =>
			toReplanAlbumResponse(
				await api.v3.POST(
					v3('/api/v3/library/management/previews/{job_id}/albums/{album_id}/replan', {
						path: { job_id: input.jobId, album_id: input.albumId }
					}),
					input.request
				)
			),
		effects: catalog,
		onError: showActionError('Could not update this album in the preview')
	}));

export const createReplanFailedManagementJobMutation = () =>
	createAppMutation(() => ({
		mutationFn: (input: {
			jobId: string;
			request: LibraryManagementReplanFailedRequest;
		}): Promise<LibraryManagementPreviewCreatedResponse> =>
			api.v3.POST(
				v3('/api/v3/library/management/jobs/{job_id}/replan-failed', {
					path: { job_id: input.jobId }
				}),
				input.request
			),
		effects: catalog,
		onSuccess: showQueued('Retry preview queued for failed albums'),
		onError: showActionError('Could not prepare a retry for failed albums')
	}));

// A fresh preview of only the albums a run left blocked, opened for review.
export const createReplanBlockedManagementOperationMutation = () =>
	createAppMutation(() => ({
		mutationFn: (input: {
			jobId: string;
			request: LibraryManagementReplanFailedRequest;
		}): Promise<LibraryManagementPreviewCreatedResponse> =>
			api.v3.POST(
				v3('/api/v3/library/management/operations/{job_id}/replan-blocked', {
					path: { job_id: input.jobId }
				}),
				input.request
			),
		effects: catalog,
		onError: showActionError('Could not review the blocked albums')
	}));

export const createDirectOrganizeMutation = (options?: { silent?: boolean }) =>
	createAppMutation(() => ({
		mutationFn: (
			request: LibraryManagementDirectOrganizeRequest
		): Promise<LibraryManagementDirectOrganizeResponse> =>
			api.v3.POST(v3('/api/v3/library/management/organize'), request),
		effects: catalog,
		onSuccess: (result) => {
			if (!options?.silent) {
				const count = result.selected_album_count;
				toastStore.show({
					message: `Organizing ${count} ${count === 1 ? 'album' : 'albums'}`,
					type: 'success'
				});
			}
		},
		onError: (error: Error) => {
			if (!options?.silent) showActionError('Could not start organizing albums')(error);
		}
	}));

export const createLibraryManagementTagEditMutation = () =>
	createAppMutation(() => ({
		mutationFn: (
			request: LibraryManagementTagEditPreviewRequest
		): Promise<LibraryManagementTagEditResponse> =>
			api.v3.POST(v3('/api/v3/library/management/tag-edits'), request),
		effects: catalog,
		onError: showActionError('Could not save tag changes')
	}));

export const createUndoLibraryManagementOperationMutation = (options?: { silent?: boolean }) =>
	createAppMutation(() => ({
		mutationFn: (input: {
			jobId: string;
			request: LibraryManagementUndoRequest;
		}): Promise<LibraryManagementUndoResponse> =>
			api.v3.POST(
				v3('/api/v3/library/management/operations/{job_id}/undo', {
					path: { job_id: input.jobId }
				}),
				input.request
			),
		effects: catalog,
		onSuccess: (result) => {
			if (options?.silent) return;
			if (result.status === 'queued') {
				const count = result.bundle_count;
				toastStore.show({
					message: `Undoing ${count} ${count === 1 ? 'album' : 'albums'}`,
					type: 'success'
				});
			}
		},
		onError: (error: Error) => {
			if (!options?.silent) showActionError('Could not undo this run')(error);
		}
	}));

export const createReissueLibraryManagementPreviewMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (input: {
			jobId: string;
			silent?: boolean;
		}): Promise<LibraryManagementPreviewReissueResponse> =>
			api.v3.POST(
				v3('/api/v3/library/management/previews/{job_id}/reissue', {
					path: { job_id: input.jobId }
				})
			),
		onError: (error: Error, input: { jobId: string; silent?: boolean }) => {
			if (!input.silent) showActionError('Could not resume this management preview')(error);
		}
	}));

export const createDiscardLibraryManagementPreviewMutation = () =>
	createAppMutation(() => ({
		mutationFn: async (input: {
			jobId: string;
			request: LibraryManagementDiscardRequest;
			silent?: boolean;
		}): Promise<LibraryManagementPreviewDetailResponse> =>
			toPreviewDetail(
				await api.v3.POST(
					v3('/api/v3/library/management/previews/{job_id}/discard', {
						path: { job_id: input.jobId }
					}),
					input.request
				)
			),
		onSuccess: (
			_response: LibraryManagementPreviewDetailResponse,
			input: { jobId: string; request: LibraryManagementDiscardRequest; silent?: boolean }
		) => {
			if (!input.silent) showQueued('Organization preview discarded')();
		},
		effects: (
			_response: LibraryManagementPreviewDetailResponse,
			input: { jobId: string; request: LibraryManagementDiscardRequest; silent?: boolean }
		) => (input.silent ? [] : catalog()),
		onError: (
			error: Error,
			input: { jobId: string; request: LibraryManagementDiscardRequest; silent?: boolean }
		) => {
			if (!input.silent) showActionError('Could not discard this management preview')(error);
		}
	}));

export const createLibraryManagementBaselineRestorePreviewMutation = () =>
	createAppMutation(() => ({
		mutationFn: (request: LibraryManagementBaselineRestorePreviewRequest) =>
			api.v3.POST(v3('/api/v3/library/management/baselines/restore-previews'), request),
		effects: catalog,
		onSuccess: showQueued('Baseline restore preview queued'),
		onError: showActionError('Could not queue the baseline restore preview')
	}));

export const createPreviewLibraryManagementBaselinePurgeMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: () => api.v3.POST(v3('/api/v3/library/management/baselines/purge-impact'))
	}));

export const createPurgeLibraryManagementBaselinesMutation = () =>
	createAppMutation(() => ({
		mutationFn: (request: LibraryManagementBaselinePurgeRequest) =>
			api.v3.POST(v3('/api/v3/library/management/baselines/purge'), request),
		effects: catalog,
		onSuccess: showQueued('Organization baselines purged'),
		onError: showActionError('Could not purge organization baselines')
	}));

export const createResolveLibraryManagementImportBundleMutation = () =>
	createAppMutation(() => ({
		effects: () => [libraryOperationsChanged()],
		mutationFn: (input: { bundleId: string; keepCurrentFiles?: boolean }) =>
			api.v3.POST(
				v3('/api/v3/library/management/recovery/import-bundles/{bundle_id}/resolve', {
					path: { bundle_id: input.bundleId }
				}),
				{ keep_current_files: input.keepCurrentFiles ?? false }
			)
	}));

const HAND_BACK_UNREADABLE = 'HAND_BACK_UNREADABLE';

// The sentence, with what to do, when an album's files could not be read
// for a hand-back; null for any other outcome.
export function handBackRefusalMessage(error: unknown): string | null {
	if (!(error instanceof ApiError) || error.code !== HAND_BACK_UNREADABLE) return null;
	const action = (error.details as { action?: unknown } | null)?.action;
	return typeof action === 'string' ? `${error.message} ${action}` : error.message;
}

// Hands one album the app stepped back from to automatic management again.
// Its files are then retagged and renamed from its edition.
export const createHandBackLibraryAlbumMutation = () =>
	createAppMutation(() => ({
		mutationFn: (input: { albumId: string }) =>
			api.v3.POST(
				v3('/api/v3/library/albums/{album_id}/management/hand-back', {
					path: { album_id: input.albumId }
				})
			),
		effects: catalog,
		// Unreadable files are a state the page shows beside the button, not a toast.
		onError: (error: Error) => {
			if (handBackRefusalMessage(error) !== null) return;
			showActionError('Could not hand this album back')(error);
		}
	}));

// Hands back every album the app stepped back from. The server works
// through them in the background. Its confirm shows a refusal.
export const createHandBackAllLibraryAlbumsMutation = () =>
	createAppMutation(() => ({
		mutationFn: () => api.v3.POST(v3('/api/v3/library/management/hand-back')),
		effects: catalog
	}));

export const createControlLibraryManagementOperationMutation = (
	action: 'pause' | 'resume' | 'stop'
) =>
	createAppMutation(() => ({
		mutationFn: async (input: {
			jobId: string;
			expectedRevision: number;
		}): Promise<OperationResponse> =>
			await api.v3.POST(operationControlUrl(action, input.jobId), {
				expected_row_revision: input.expectedRevision
			}),
		onSuccess: () => {
			toastStore.show({ message: `Organization ${action} requested`, type: 'success' });
		},
		effects: catalog,
		onError: showActionError(`Could not ${action} this organization operation`)
	}));

// Checks one library folder now. The server creates and removes a folder
// at the top of it.
export const createCheckLibraryManagementPlacementMutation = (
	getUserId: () => string | null | undefined
) =>
	createAppMutation(() => ({
		mutationFn: (rootId: string) =>
			api.v3.POST(
				v3('/api/v3/settings/library-management/placement/{root_id}/check', {
					path: { root_id: rootId }
				})
			),
		effects: () => [libraryPlacementChanged(getUserId())],
		onSuccess: (result) => {
			if (!result.answered) {
				toastStore.show({
					message:
						result.mode === 'unknown'
							? 'Could not check this library right now. The server log has the reason.'
							: 'Could not check this library right now. Its last result is kept.',
					type: 'error'
				});
			}
		},
		onError: showActionError('Could not check this library')
	}));

export const createImportLibraryManagementGenreRulesMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (request: GenreImportRequest) =>
			api.v3.POST(v3('/api/v3/library/management/genres/import'), request)
	}));

export const createExportLibraryManagementGenreRulesMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (request: GenreExportRequest) =>
			api.v3.POST(v3('/api/v3/library/management/genres/export'), request)
	}));

export const createFetchAlbumGenreSuggestionsMutation = () =>
	createAppMutation(() => ({
		effects: () => [],
		mutationFn: (albumId: string): Promise<AlbumGenreSuggestionsResponse> =>
			api.v3.POST(
				v3('/api/v3/library/management/albums/{local_album_id}/genre-editor/fetch-suggestions', {
					path: { local_album_id: albumId }
				})
			),
		onError: showActionError('Could not fetch latest genre suggestions')
	}));

export const createApplyAlbumGenresMutation = () =>
	createAppMutation(() => ({
		mutationFn: (input: {
			albumId: string;
			request: ApplyAlbumGenresRequest;
		}): Promise<ApplyAlbumGenresResponse> =>
			api.v3.POST(
				v3('/api/v3/library/management/albums/{local_album_id}/genre-editor/apply', {
					path: { local_album_id: input.albumId }
				}),
				input.request
			),
		effects: () => [catalogChanged(authStore.user?.id), albumMatchesChanged(authStore.user?.id)],
		onError: showActionError('Could not save album genres')
	}));
