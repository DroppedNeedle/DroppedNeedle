import { heldListQuery } from '$lib/features/downloads/queries/heldFilters';
import { v3 } from '$lib/api/v3/endpoint';
import { createInfiniteQuery, createQuery } from '@tanstack/svelte-query';
import type { Getter } from 'runed';

import { api } from '$lib/api/client';
import { SessionExpiredError } from '$lib/api/errors';
import { authStore } from '$lib/stores/authStore.svelte';
import { safeErrorMessage, toastStore } from '$lib/stores/toast';
import type { components } from '$lib/api/v3/openapi';

import { STALE_DEFAULT } from '$lib/queries/staleTime';
import { DownloadQueryKeyFactory } from './DownloadQueryKeyFactory';
import type { HeldListFilters } from './heldFilters';
import {
	albumStatusChanged,
	applyEffects,
	createAppMutation,
	downloadsChanged,
	dropImportsChanged,
	type Effect,
	libraryChanged
} from '$lib/queries/effects';

type HeldActionResult = components['schemas']['HeldActionResponse'];
type HeldRecheckAllResult = components['schemas']['HeldRecheckAllResponse'];
type HeldBulkItem = components['schemas']['HeldBulkItem'];
type HeldBulkAction = components['schemas']['HeldBulkAction'];
export type HeldBulkJobStatus = components['schemas']['HeldBulkJobStatusResponse'];
export type HeldMatchResolve = components['schemas']['HeldMatchResolveResponse'];
export type HeldPage = components['schemas']['Page_HeldEntryResponse'];

// Held files waiting for a decision, one entry per download or upload. Three
// callers: the Downloads queue (every entry), the import tab (an upload's
// entry inside its job) and the album page (one album's). Keyed under tasks()
// so a download mutation's refresh of the tasks reaches it too; the activity
// revision invalidates this prefix after held rows change.
export const getHeldEntriesQuery = (
	getFilters: Getter<HeldListFilters> = () => ({}),
	getEnabled: Getter<boolean> = () => true
) =>
	createQuery(() => ({
		enabled: getEnabled(),
		queryKey: DownloadQueryKeyFactory.held(authStore.user?.id, getFilters()),
		queryFn: ({ signal }) =>
			api.v3.GET(
				v3('/api/v3/held', {
					query: heldListQuery(getFilters())
				}),
				{ signal }
			)
	}));

// Cursor-paginated held entries for surfaces that list every held entry
// (Downloads queue, unconfigured Downloads fallback, and drop-import jobs).
export const getHeldEntriesInfiniteQuery = (
	getFilters: Getter<HeldListFilters> = () => ({}),
	getEnabled: Getter<boolean> = () => true
) =>
	createInfiniteQuery(() => {
		const filters = getFilters();
		return {
			enabled: getEnabled(),
			queryKey: DownloadQueryKeyFactory.heldPages(authStore.user?.id, filters),
			initialPageParam: null as string | null,
			queryFn: ({ pageParam, signal }) =>
				api.v3.GET(
					v3('/api/v3/held', {
						query: heldListQuery({
							...filters,
							cursor: pageParam ?? undefined
						})
					}),
					{ signal }
				),
			getNextPageParam: (lastPage: HeldPage) => lastPage.next_cursor ?? undefined
		};
	});

function plural(n: number, word: string): string {
	return `${n} ${word}${n === 1 ? '' : 's'}`;
}

// The answer in one line: what moved, and the server's reason when a file stays.
function actionSummary(result: HeldActionResult): string {
	const parts = [
		result.imported > 0 ? `${plural(result.imported, 'file')} imported` : null,
		result.already_owned > 0 ? `${result.already_owned} already in your library` : null,
		result.discarded > 0 ? `${plural(result.discarded, 'file')} discarded` : null,
		result.still_held > 0 ? `${result.still_held} still held` : null
	].filter((part): part is string => part !== null);
	const summary = parts.join(', ') || 'Nothing changed';
	return result.message ? `${summary}. ${result.message}` : summary;
}

// A held action can move files into the library, end a download's hold and
// settle a drop item: refresh the queue (which holds the held lists), the
// import jobs, and, when files went in, the library surfaces that show them.
function afterAction(imported: boolean, albums: (string | null | undefined)[]): Effect[] {
	const userId = authStore.user?.id;
	const effects = [downloadsChanged(userId), dropImportsChanged(userId)];
	for (const mbid of albums) {
		if (mbid) effects.push(albumStatusChanged(userId, mbid));
	}
	if (imported) effects.push(libraryChanged());
	return effects;
}

export interface HeldFilesInput {
	entryId: number;
	/** The files the action takes; every held file of the entry when left out. */
	fileIds?: number[];
	releaseGroupMbid?: string | null;
}

export interface HeldMatchInput extends HeldFilesInput {
	/** The album the curator picked. */
	matchMbid: string;
}

function heldMutation<I extends HeldFilesInput>(
	post: (input: I) => Promise<HeldActionResult>,
	failure: string,
	options?: { silentError?: boolean }
) {
	return createAppMutation(() => ({
		mutationFn: post,
		onSuccess: (result: HeldActionResult) => {
			toastStore.show({
				message: actionSummary(result),
				type: result.imported > 0 ? 'success' : 'info'
			});
		},
		effects: (result: HeldActionResult, input: I) => {
			const match = (input as Partial<HeldMatchInput>).matchMbid;
			return afterAction(result.imported > 0, [input.releaseGroupMbid, match]);
		},
		onError: (err: unknown, input: I) => {
			if (!options?.silentError) {
				toastStore.fromError(err, failure);
			}
			void applyEffects(...afterAction(false, [input.releaseGroupMbid]));
		}
	}));
}

const fileBody = (input: HeldFilesInput) => ({ file_ids: input.fileIds ?? null });

/** Import, Retry, "Use this version" and "Use this file" all place files this way. */
export const createImportHeldMutation = () =>
	heldMutation(
		(input: HeldFilesInput) =>
			api.v3.POST(
				v3('/api/v3/held/{entry_id}/import', { path: { entry_id: input.entryId } }),
				fileBody(input)
			),
		'Could not import the held files'
	);

/** Curators only: import the files as the album picked. Modal renders errors inline. */
export const createMatchHeldMutation = () =>
	heldMutation(
		(input: HeldMatchInput) =>
			api.v3.POST(v3('/api/v3/held/{entry_id}/match', { path: { entry_id: input.entryId } }), {
				release_group_mbid: input.matchMbid,
				file_ids: input.fileIds ?? null
			}),
		'Match failed',
		{ silentError: true }
	);

export const createRecheckHeldMutation = () =>
	heldMutation(
		(input: HeldFilesInput) =>
			api.v3.POST(
				v3('/api/v3/held/{entry_id}/recheck', { path: { entry_id: input.entryId } }),
				fileBody(input)
			),
		'Could not re-check the held files'
	);

export const createDiscardHeldMutation = () =>
	heldMutation(
		(input: HeldFilesInput) =>
			api.v3.POST(
				v3('/api/v3/held/{entry_id}/discard', { path: { entry_id: input.entryId } }),
				fileBody(input)
			),
		'Could not discard the held files'
	);

// Re-check AcoustID holds across entries. The server takes at most 25 checks a
// call, so entry ids pass through untouched.
export const createRecheckAllHeldMutation = () =>
	createAppMutation(() => ({
		mutationFn: (entryIds: number[] | null) =>
			api.v3.POST(v3('/api/v3/held/recheck'), { entry_ids: entryIds }),
		onSuccess: (data: HeldRecheckAllResult) => {
			const imported = data.results.filter((r) => r.status === 'imported').length;
			const stillHeld = data.results.filter((r) => r.status === 'still_held').length;
			const failed = data.results.length - imported - stillHeld;
			if (data.results.length === 0) {
				toastStore.show({ message: 'Nothing to re-check', type: 'info' });
			} else {
				const parts = [
					imported > 0 ? `${imported} imported` : null,
					stillHeld > 0 ? `${stillHeld} still held` : null,
					failed > 0 ? `${failed} failed` : null
				].filter((p): p is string => p !== null);
				toastStore.show({
					message: `Re-checked ${data.results.length}: ${parts.join(', ')}`,
					type: imported > 0 ? 'success' : 'info'
				});
			}
		},
		effects: (data: HeldRecheckAllResult) =>
			afterAction(
				data.results.some((r) => r.status === 'imported'),
				[]
			),
		errorFallback: 'Could not re-check'
	}));

export interface HeldBulkInput {
	/** The entries, in order, with the album each belongs to. */
	entries: { id: number; release_group_mbid?: string | null }[];
	action: HeldBulkAction;
	/** Called after each call with how many entries are done. */
	onProgress?: (done: number) => void;
}

/** What a run got through, and why it stopped early or queued asynchronously. */
export interface HeldBulkRun {
	results: HeldBulkItem[];
	/**
	 * Why a call failed and the run stopped. That call's entries may still have
	 * been handled on the server; the ones after it were not tried.
	 */
	stopped: string | null;
	stoppedError?: unknown;
	/** Durable job id returned on 202 Accepted for large bulk imports (> 5 entries). */
	jobId: string | null;
	/** Number of entries queued on the durable job, when queued asynchronously. */
	queued: number | null;
	/** Remaining entry IDs beyond the 25-entry batch limit, kept selected for the next batch. */
	remainingIds: number[];
}

// Server takes at most 25 entries per POST /api/v3/held/bulk call.
// Imports <= 5 settle synchronously (200); 6..=25 queue durably (202);
// discards chunk synchronously in groups of 25.
export const HELD_BULK_LIMIT = 25;

const HeldQueryKeyFactory = {
	bulkJob: (userId: string | undefined, jobId: string) =>
		[...DownloadQueryKeyFactory.heldPrefix(userId), 'bulk-job', jobId] as const,
	resolveMbid: (userId: string | undefined, input: string) =>
		[...DownloadQueryKeyFactory.heldPrefix(userId), 'resolve-mbid', input.trim()] as const
};

/** Live status of a queued background bulk held job. Refetched via SSE, never polled. */
export const getHeldBulkJobQuery = (getJobId: Getter<string | null>) =>
	createQuery(() => {
		const jobId = getJobId();
		const numeric = jobId ? Number(jobId) : NaN;
		return {
			enabled: Boolean(authStore.user?.id && jobId && Number.isFinite(numeric)),
			queryKey: HeldQueryKeyFactory.bulkJob(authStore.user?.id, jobId ?? ''),
			retry: false,
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/held/bulk/{job_id}', { path: { job_id: numeric } }), { signal })
		};
	});

/** Curator MBID / MusicBrainz URL instant match resolver. */
export const getHeldResolveMbidQuery = (getInput: Getter<string | null>) =>
	createQuery(() => {
		const input = getInput()?.trim() ?? '';
		return {
			enabled: Boolean(authStore.user?.id && input),
			staleTime: STALE_DEFAULT,
			retry: false,
			queryKey: HeldQueryKeyFactory.resolveMbid(authStore.user?.id, input),
			queryFn: ({ signal }) =>
				api.v3.GET(v3('/api/v3/held/resolve-mbid', { query: { input } }), { signal })
		};
	});

// Import or discard many entries. Discard chunks at 25 synchronously; import
// sends up to 25 in one call (<= 5 settles synchronously, 6..=25 queues on JobQueue).
export const createBulkHeldMutation = () =>
	createAppMutation(() => ({
		mutationFn: async (input: HeldBulkInput): Promise<HeldBulkRun> => {
			if (input.action === 'import') {
				const batch = input.entries.slice(0, HELD_BULK_LIMIT);
				const remainingIds = input.entries.slice(HELD_BULK_LIMIT).map((entry) => entry.id);
				try {
					const answer = await api.v3.POST(v3('/api/v3/held/bulk'), {
						entry_ids: batch.map((entry) => entry.id),
						action: 'import'
					});
					if (answer.job_id) {
						return {
							results: [],
							stopped: null,
							jobId: answer.job_id,
							queued: answer.queued ?? batch.length,
							remainingIds
						};
					}
					input.onProgress?.(answer.results.length);
					return {
						results: answer.results,
						stopped: null,
						jobId: null,
						queued: null,
						remainingIds
					};
				} catch (err) {
					if (err instanceof SessionExpiredError) throw err;
					return {
						results: [],
						stopped: safeErrorMessage(err, 'Could not finish'),
						stoppedError: err,
						jobId: null,
						queued: null,
						remainingIds: []
					};
				}
			}

			const results: HeldBulkItem[] = [];
			for (let i = 0; i < input.entries.length; i += HELD_BULK_LIMIT) {
				try {
					const answer = await api.v3.POST(v3('/api/v3/held/bulk'), {
						entry_ids: input.entries.slice(i, i + HELD_BULK_LIMIT).map((entry) => entry.id),
						action: 'discard'
					});
					results.push(...answer.results);
				} catch (err) {
					if (err instanceof SessionExpiredError) throw err;
					return {
						results,
						stopped: safeErrorMessage(err, 'Could not finish'),
						stoppedError: err,
						jobId: null,
						queued: null,
						remainingIds: []
					};
				}
				input.onProgress?.(results.length);
			}
			return { results, stopped: null, jobId: null, queued: null, remainingIds: [] };
		},
		onSuccess: (run: HeldBulkRun, input: HeldBulkInput) => {
			if (run.jobId) return;
			const done = run.results.filter((r) => r.status === 'done').length;
			const failed = run.results.length - done;
			const verb = input.action === 'import' ? 'Imported' : 'Discarded';
			const summary = failed > 0 ? `${verb} ${done}, ${failed} not handled` : `${verb} ${done}`;
			if (run.stopped !== null) {
				toastStore.fromError(
					run.stoppedError,
					'Could not finish',
					run.results.length > 0 ? { message: `${summary}. Stopped: ${run.stopped}` } : undefined
				);
			} else {
				toastStore.show({ message: summary, type: failed > 0 ? 'info' : 'success' });
			}
		},
		effects: (run: HeldBulkRun, input: HeldBulkInput) => {
			if (run.jobId) {
				return [downloadsChanged(authStore.user?.id)];
			}
			const failed = run.results.filter((r) => r.status === 'failed').map((r) => r.entry_id);
			const imported = run.results.some((r) => (r.done?.imported ?? 0) > 0);
			// A call that failed may still have finished on the server (a proxy
			// timing out, say), so a stopped run refreshes as if files went in.
			return afterAction(
				imported || run.stopped !== null,
				input.entries
					.filter((entry) => !failed.includes(entry.id))
					.map((entry) => entry.release_group_mbid)
			);
		},
		onError: (err: unknown) => {
			toastStore.fromError(err, 'Could not finish');
			void applyEffects(...afterAction(true, []));
		}
	}));
