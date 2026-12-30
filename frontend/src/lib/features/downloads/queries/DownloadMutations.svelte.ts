import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { isAlreadyInLibrary } from '$lib/api/errors';
import type { components } from '$lib/api/v3/openapi';
import type { IntakeResponse, TrackIntakeResponse } from '$lib/features/requests/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { readIntegrationStatus } from '$lib/features/home/queries/home.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { libraryStore } from '$lib/stores/library';
import { safeErrorMessage, toastStore } from '$lib/stores/toast';
// Request-surface copy lives beside the other acquisition label mappings.
import {
	WAITING_FOR_SOURCE_COPY,
	batchRequestCopy,
	requestStatusCopy
} from '$lib/features/downloads/components/acquisitionLabels';
import { albumRequestOutcome } from '$lib/features/downloads/queries/requestOutcome';
import { placeToast } from '$lib/features/library/state/place';
import { DownloadQueryKeyFactory } from '$lib/features/downloads/queries/DownloadQueryKeyFactory';
import {
	albumStatusChanged,
	anyDownloadChanged,
	anyFollowChanged,
	anyRequestChanged,
	applyEffects,
	createAppMutation,
	downloadsChanged,
	libraryPlacesChanged,
	searchResultsChanged
} from '$lib/queries/effects';

/** Where a request was made, kept on the asker's own row. */
export type MadeFrom = components['schemas']['MadeFrom'];

interface AlbumRequestInput {
	release_group_mbid: string;
	/** The surface the request is made on. */
	made_from: MadeFrom;
	artist_name?: string | null;
	album_title?: string | null;
	year?: number | null;
	artist_mbid?: string | null;
	/** The edition to fetch; omitted, the library's chosen edition is fetched. */
	release_mbid?: string | null;
	/** Release date (`YYYY-MM-DD` or `YYYY-MM`) from the catalog; future dates hold until release day. */
	release_date?: string | null;
	/** Skip release-day holding and search immediately. */
	search_now?: boolean;
	monitor_artist?: boolean;
	auto_download_artist?: boolean;
}

interface TrackRequestInput {
	recording_mbid: string;
	artist_name: string;
	track_title: string;
	album_title?: string | null;
	duration_seconds?: number | null;
	release_group_mbid?: string | null;
	artist_mbid?: string | null;
	release_id?: string | null;
}

const tasks = () => [downloadsChanged(authStore.user?.id)];

// A request accepted while no download source is set up waits for one; the
// toast says so instead of claiming a search began.
function noSourceReady(): boolean {
	const status = readIntegrationStatus();
	return status !== undefined && !status.download_client;
}

// An accepted, dispatched or duplicate album answer may have created tasks or
// history rows, in the caller's views and the admin's.
const requestSurface = () => [anyDownloadChanged(), anyRequestChanged()];

// One click, one toast, one cache path (Acquisition "Request surfaces"). The
// response status is mapped to the spec's four copy lines by albumRequestOutcome;
// the summary sentence comes from the response when the backend carries one.
export function createRequestAlbumMutation() {
	return createAppMutation(() => ({
		mutationFn: async (input: AlbumRequestInput): Promise<IntakeResponse> => {
			const initiatingUserId = authStore.user?.id;
			let data: IntakeResponse;
			try {
				data = await api.v3.POST(v3('/api/v3/requests/albums'), {
					musicbrainz_id: input.release_group_mbid,
					artist: input.artist_name ?? null,
					album: input.album_title ?? null,
					year: input.year ?? null,
					artist_mbid: input.artist_mbid ?? null,
					release_mbid: input.release_mbid ?? null,
					made_from: input.made_from,
					...(input.release_date ? { release_date: input.release_date } : {}),
					...(input.search_now ? { search_now: true } : {}),
					...(input.monitor_artist || input.auto_download_artist
						? {
								monitor_artist: input.monitor_artist === true,
								auto_download_artist: input.auto_download_artist === true
							}
						: {})
				});
			} catch (err) {
				toastStore.fromError(err, 'Request failed');
				throw err;
			}
			// Session switched while the POST was in flight: touch nothing cached and
			// report a plain failure so no badge or toast fires for the previous user.
			if (!initiatingUserId || authStore.user?.id !== initiatingUserId) {
				return { ...data, success: false };
			}

			if (!data.success) {
				toastStore.show({ message: data.message || 'Request failed', type: 'error' });
				return data;
			}
			// The server already held it: it joined the caller's library (or
			// waits for an admin) and nothing downloads.
			if (data.place) {
				toastStore.show(placeToast([data.place]));
				return data;
			}
			libraryStore.addRequested(input.release_group_mbid);
			if (data.status === 'cancelling') {
				toastStore.show({
					message: data.message || 'Request is being cancelled',
					type: 'info'
				});
				return data;
			}
			if (data.scheduled_for) {
				const shortDate = await import('$lib/features/following/state/releaseDate')
					.then((m) => m.formatScheduledShort(data.scheduled_for))
					.catch(() => data.scheduled_for ?? '');
				const isDuplicate = data.message.toLowerCase().startsWith('already scheduled');
				const message =
					data.status === 'awaiting_approval'
						? `Submitted for approval - scheduled for ${shortDate} once approved.`
						: isDuplicate
							? `Already scheduled for ${shortDate}.`
							: `Scheduled for ${shortDate} - DroppedNeedle will search on release day.`;
				toastStore.show({
					message,
					type: isDuplicate ? 'info' : 'success'
				});
				return data;
			}
			const outcome = albumRequestOutcome(data) ?? 'dispatched';
			toastStore.show({
				message:
					outcome === 'dispatched' && noSourceReady()
						? WAITING_FOR_SOURCE_COPY
						: requestStatusCopy(outcome),
				type: outcome === 'duplicate_active' || outcome === 'in_library' ? 'info' : 'success'
			});
			return data;
		},
		effects: (result, input) => [
			...requestSurface(),
			...(result.place ? [libraryPlacesChanged(authStore.user?.id)] : []),
			...(input.monitor_artist || input.auto_download_artist ? [anyFollowChanged()] : [])
		]
	}));
}

export type BatchAlbumItem = components['schemas']['BatchItem'];

/** Matches the server's per-request batch intake bound. */
export const BATCH_MAX_ITEMS = 500;

export interface BatchRequestResult {
	success: boolean;
	requested: number;
	skipped: number;
	overflow: number;
	/** Albums the server already held, which joined the caller's library instead. */
	added?: number;
	submittedIds?: string[];
	error?: string;
}

// Discography/discovery bulk requests. Counts are rendered verbatim by
// batchRequestCopy - skipped and over-limit albums are never claimed as queued.
// Lists over BATCH_MAX_ITEMS are sent sequentially in 500-item chunks so the
// server keeps each transaction bounded.
export function createRequestBatchMutation() {
	return createAppMutation(() => ({
		mutationFn: async (input: {
			items: BatchAlbumItem[];
			monitorArtist?: boolean;
			autoDownloadArtist?: boolean;
			onProgress?: (completed: number, total: number) => void;
		}): Promise<BatchRequestResult> => {
			const initiatingUserId = authStore.user?.id;
			const total = input.items.length;
			let requested = 0;
			let skipped = 0;
			let overflow = 0;
			let added = 0;
			let anySucceeded = false;
			const submittedIds: string[] = [];

			for (
				let offset = 0, chunkIndex = 0;
				offset < total;
				offset += BATCH_MAX_ITEMS, chunkIndex += 1
			) {
				const chunk = input.items.slice(offset, offset + BATCH_MAX_ITEMS);
				try {
					const response = await api.v3.POST(v3('/api/v3/requests/batches'), {
						items: chunk,
						monitor_artist: chunkIndex === 0 && input.monitorArtist === true,
						auto_download_artist: chunkIndex === 0 && input.autoDownloadArtist === true
					});
					if (!initiatingUserId || authStore.user?.id !== initiatingUserId) {
						return {
							success: false,
							requested: requested + response.requested,
							skipped: skipped + response.skipped,
							overflow: overflow + response.overflow,
							submittedIds
						};
					}
					requested += response.requested;
					skipped += response.skipped;
					overflow += response.overflow;
					added += response.added;
					if (response.success) {
						anySucceeded = true;
						for (const item of chunk) {
							libraryStore.addRequested(item.musicbrainz_id);
							submittedIds.push(item.musicbrainz_id);
						}
					}
					input.onProgress?.(Math.min(offset + chunk.length, total), total);
				} catch (err) {
					if (!initiatingUserId || authStore.user?.id !== initiatingUserId) {
						return { success: false, requested, skipped, overflow, submittedIds };
					}
					const detail = safeErrorMessage(err, 'Network error occurred');
					if (requested > 0 || skipped > 0) {
						const message = `${batchRequestCopy(requested, skipped, overflow, added)}. Stopped early: ${detail}`;
						toastStore.fromError(err, 'Network error occurred', { message });
					} else {
						toastStore.fromError(err, 'Network error occurred');
					}
					return { success: false, requested, skipped, overflow, submittedIds, error: detail };
				}
			}

			toastStore.show({
				message: batchRequestCopy(requested, skipped, overflow, added),
				type: 'info'
			});
			return {
				success: anySucceeded,
				requested,
				skipped,
				overflow,
				added,
				submittedIds
			};
		},
		effects: (result, input) =>
			result.error === undefined ||
			result.requested > 0 ||
			result.skipped > 0 ||
			result.overflow > 0
				? [
						...requestSurface(),
						...(result.added ? [libraryPlacesChanged(authStore.user?.id)] : []),
						...(input.monitorArtist || input.autoDownloadArtist ? [anyFollowChanged()] : [])
					]
				: []
	}));
}

// A requested song shows as requested in search.
const trackRequested = (data: TrackIntakeResponse) => [
	...tasks(),
	searchResultsChanged(authStore.user?.id),
	...(data.place ? [libraryPlacesChanged(authStore.user?.id)] : [])
];

export function createRequestTrackMutation() {
	return createAppMutation(() => ({
		effects: trackRequested,
		mutationFn: (input: TrackRequestInput) =>
			api.v3.POST(v3('/api/v3/requests/tracks'), {
				recording_mbid: input.recording_mbid,
				artist_name: input.artist_name,
				track_title: input.track_title,
				album_title: input.album_title ?? null,
				duration_seconds: input.duration_seconds ?? null,
				release_group_mbid: input.release_group_mbid ?? null,
				artist_mbid: input.artist_mbid ?? null,
				release_mbid: input.release_id ?? null
			}),
		onSuccess: (data: TrackIntakeResponse) => {
			if (data.place) {
				toastStore.show(placeToast([data.place]));
				return;
			}
			toastStore.show({
				message:
					data.status === 'awaiting_approval'
						? 'Track request submitted for admin approval'
						: noSourceReady()
							? WAITING_FOR_SOURCE_COPY
							: 'Track requested - searching for downloads',
				type: 'success'
			});
		},
		onError: (err: unknown) => {
			if (isAlreadyInLibrary(err)) {
				toastStore.show({ message: err.message, type: 'info' });
				return;
			}
			toastStore.fromError(err, 'Track request failed');
		}
	}));
}

export function createCancelDownloadMutation() {
	return createAppMutation(() => ({
		effects: tasks,
		mutationFn: (id: string) =>
			api.v3.POST(v3('/api/v3/downloads/tasks/{task_id}/cancel', { path: { task_id: id } })),
		onSuccess: () => {
			toastStore.show({ message: 'Download cancelled', type: 'info' });
		},
		errorFallback: 'Failed to cancel download'
	}));
}

interface NextSourceInput {
	id: string;
	candidateIndex: number;
}

export function createTryNextSourceMutation() {
	return createAppMutation(() => ({
		effects: tasks,
		mutationFn: (input: NextSourceInput) =>
			api.v3.POST(
				v3('/api/v3/downloads/tasks/{task_id}/next-source', { path: { task_id: input.id } }),
				{
					expected_candidate_index: input.candidateIndex
				}
			),
		onSuccess: () => {
			toastStore.show({ message: 'Trying the next source', type: 'info' });
		},
		onError: (err: unknown) => {
			void applyEffects(...tasks());
			toastStore.fromError(err, 'Could not switch sources');
		}
	}));
}

// Stop a scheduled auto-retry. Cancelling the failed/partial task drops it out of the
// retry sweep (status -> cancelled); a manual Retry is still available afterwards.
export function createStopAutoRetryMutation() {
	return createAppMutation(() => ({
		effects: tasks,
		mutationFn: (id: string) =>
			api.v3.POST(v3('/api/v3/downloads/tasks/{task_id}/cancel', { path: { task_id: id } })),
		onSuccess: () => {
			toastStore.show({ message: 'Stopped retrying', type: 'info' });
		},
		errorFallback: 'Failed to stop retrying'
	}));
}

type DownloadList = components['schemas']['DownloadListResponse'];

/**
 * Whether a retry answered with a download already running instead of a new
 * attempt. Read once the lists have refreshed: a new attempt is the owner's
 * and shows in them; a running download is someone else's or not shown.
 * False while the retried task is in no loaded list, as nothing can be told.
 */
export function retryJoinedRunning(taskId: string, answeredId: string): boolean {
	const items = queryClient
		.getQueriesData<DownloadList | { pages: DownloadList[] }>({
			queryKey: DownloadQueryKeyFactory.tasksPrefix(authStore.user?.id)
		})
		.flatMap(([, data]) => {
			if (!data) return [];
			if ('pages' in data && Array.isArray(data.pages)) {
				return data.pages.flatMap((page) => page.items ?? []);
			}
			return 'items' in data && Array.isArray(data.items) ? data.items : [];
		});
	const source = items.find((task) => task.id === taskId);
	if (!source) return false;
	const answered = items.find((task) => task.id === answeredId);
	return answered?.user_id !== source.user_id;
}

export type RetryDownloadInput = string | { taskId: string; dropEditionPin?: boolean };

export function createRetryDownloadMutation() {
	return createAppMutation(() => ({
		effects: (_data, input: RetryDownloadInput) => {
			const dropEditionPin = typeof input !== 'string' && Boolean(input.dropEditionPin);
			return dropEditionPin ? [...tasks(), anyRequestChanged()] : tasks();
		},
		mutationFn: (input: RetryDownloadInput) => {
			const taskId = typeof input === 'string' ? input : input.taskId;
			const dropEditionPin = typeof input !== 'string' && Boolean(input.dropEditionPin);
			return api.v3.POST(
				v3('/api/v3/downloads/tasks/{task_id}/retry', {
					path: { task_id: taskId },
					query: dropEditionPin ? { drop_edition_pin: true } : undefined
				})
			);
		},
		// After the lists refreshed, so a retry that joined a running download says so.
		onSettled: (data, _error, input) => {
			if (!data) return;
			const taskId = typeof input === 'string' ? input : input.taskId;
			const message = retryJoinedRunning(taskId, data.task_id)
				? 'Already downloading.'
				: 'Download retry initiated';
			toastStore.show({ message, type: 'info' });
		},
		errorFallback: 'Failed to retry download'
	}));
}

// Bulk queue actions for the dashboard. Each reports how many rows it touched so the
// toast is honest ("Cleared 12 downloads", "Nothing to clear").
function pluralDownloads(n: number): string {
	return `${n} download${n === 1 ? '' : 's'}`;
}

export function createClearFinishedMutation() {
	return createAppMutation(() => ({
		effects: tasks,
		mutationFn: (releaseGroupMbid: string | void) =>
			api.v3.POST(
				v3('/api/v3/downloads/clear', {
					query:
						typeof releaseGroupMbid === 'string'
							? { release_group_mbid: releaseGroupMbid }
							: undefined
				})
			),
		onSuccess: (data: { cleared: number }, releaseGroupMbid: string | void) => {
			const message =
				typeof releaseGroupMbid === 'string'
					? data.cleared > 0
						? 'Notice dismissed'
						: "This download isn't finished yet, so its notice stays."
					: data.cleared > 0
						? `Cleared ${pluralDownloads(data.cleared)}`
						: 'Nothing to clear';
			toastStore.show({ message, type: 'info' });
		},
		errorFallback: (releaseGroupMbid: string | void) =>
			typeof releaseGroupMbid === 'string'
				? 'Failed to dismiss notice'
				: 'Failed to clear downloads'
	}));
}

export function createStopAllRetriesMutation() {
	return createAppMutation(() => ({
		effects: tasks,
		mutationFn: () => api.v3.POST(v3('/api/v3/downloads/stop-all-retries')),
		onSuccess: (data: { stopped: number }) => {
			toastStore.show({
				message:
					data.stopped > 0
						? `Stopped retrying ${pluralDownloads(data.stopped)}`
						: 'No retries to stop',
				type: 'info'
			});
		},
		errorFallback: 'Failed to stop retries'
	}));
}

export function createRetryAllFailedMutation() {
	return createAppMutation(() => ({
		effects: tasks,
		mutationFn: () => api.v3.POST(v3('/api/v3/downloads/retry-all-failed')),
		onSuccess: (data: { retried: number }) => {
			toastStore.show({
				message:
					data.retried > 0 ? `Retrying ${pluralDownloads(data.retried)}` : 'Nothing to retry',
				type: 'info'
			});
		},
		errorFallback: 'Failed to retry downloads'
	}));
}

interface ReimportInput {
	id: string;
	release_group_mbid?: string | null;
}

// Admin reimport: the task goes back in line with its picked candidate
// kept, so the worker checks the downloads mount again without
// re-searching.
export function createReimportDownloadMutation() {
	return createAppMutation(() => ({
		mutationFn: (input: ReimportInput) =>
			api.v3.POST(
				v3('/api/v3/downloads/tasks/{task_id}/reimport', { path: { task_id: input.id } })
			),
		onSuccess: (data) => {
			if (data.status === 'completed') {
				toastStore.show({ message: 'Import complete', type: 'success' });
			} else if (data.status === 'partial') {
				toastStore.show({
					message: 'Imported what was found, some files still missing',
					type: 'info'
				});
			} else {
				toastStore.show({
					message: data.reason?.text ?? "Couldn't find the files in the downloads folder yet",
					type: 'error'
				});
			}
		},
		effects: (_data, input: ReimportInput) => [
			...tasks(),
			anyRequestChanged(),
			...(input.release_group_mbid
				? [albumStatusChanged(authStore.user?.id, input.release_group_mbid)]
				: [])
		],
		errorFallback: 'Failed to reimport download'
	}));
}
