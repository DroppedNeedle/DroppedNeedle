import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { baseSettings } from '$lib/test/libraryManagementTestFixtures';
import { renderWithQuery } from '$lib/test/render';
import { readLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';

vi.mock('$lib/utils/uuid', () => ({ createUuid: () => 'undo-key-1' }));

import ActivityTab from './ActivityTab.svelte';

const nowSec = Math.floor(Date.now() / 1000);
const pastSec = nowSec - 86400 * 3;
const futureSec = nowSec + 86400 * 20;
const startOfToday = Math.floor(new Date().setHours(0, 0, 0, 0) / 1000);

type HistoryItem = RouteData<'GET /api/v3/library/management/operations'>['items'][number];
type ScanRun = RouteData<'GET /api/v3/library/scan/runs/history'>['items'][number];
type ResultItem =
	RouteData<'GET /api/v3/library/management/operations/{job_id}/results'>['items'][number];

const manualOp = {
	operation: {
		id: 'op-1',
		row_revision: 4,
		state: 'succeeded',
		succeeded_count: 8,
		failed_count: 0,
		skipped_count: 0,
		created_at: nowSec - 600,
		updated_at: nowSec - 500
	},
	phase: 'complete',
	mode: 'apply',
	origin: 'manual',
	profile_name: 'Standard',
	bundle_count: 2,
	// Preview expiry is in the past, while undo retention is still active.
	expires_at: pastSec,
	undo_available_count: 8,
	undo_expires_at: futureSec
} as unknown as HistoryItem;

const failedOp = {
	operation: {
		id: 'op-failed',
		row_revision: 2,
		state: 'failed',
		succeeded_count: 4,
		failed_count: 2,
		skipped_count: 0,
		created_at: nowSec - 1200,
		updated_at: nowSec - 1100
	},
	phase: 'complete',
	mode: 'apply',
	origin: 'manual',
	profile_name: 'Standard',
	bundle_count: 1,
	expires_at: pastSec,
	undo_available_count: 0,
	undo_expires_at: null
} as unknown as HistoryItem;

const restoreOp = {
	operation: {
		id: 'op-restore',
		row_revision: 3,
		state: 'succeeded',
		succeeded_count: 5,
		failed_count: 0,
		skipped_count: 0,
		created_at: nowSec - 1800,
		updated_at: nowSec - 1700
	},
	phase: 'complete',
	mode: 'baseline_restore',
	origin: 'manual',
	profile_name: 'Standard',
	bundle_count: 1,
	expires_at: null,
	undo_available_count: 0,
	undo_expires_at: null
} as unknown as HistoryItem;

const autoOp1 = {
	operation: {
		id: 'op-auto-1',
		row_revision: 5,
		state: 'succeeded',
		succeeded_count: 10,
		failed_count: 0,
		skipped_count: 0,
		created_at: nowSec - 400,
		updated_at: nowSec - 350
	},
	phase: 'complete',
	mode: 'apply',
	origin: 'acquisition',
	profile_name: 'Standard',
	bundle_count: 1,
	expires_at: pastSec,
	undo_available_count: 10,
	undo_expires_at: futureSec
} as unknown as HistoryItem;

const autoOp2 = {
	operation: {
		id: 'op-auto-2',
		row_revision: 6,
		state: 'succeeded',
		succeeded_count: 12,
		failed_count: 0,
		skipped_count: 0,
		created_at: nowSec - 300,
		updated_at: nowSec - 250
	},
	phase: 'complete',
	mode: 'apply',
	origin: 'scan_discovered',
	profile_name: 'Standard',
	bundle_count: 2,
	expires_at: pastSec,
	undo_available_count: 12,
	undo_expires_at: futureSec
} as unknown as HistoryItem;

const scanRun = {
	id: 'scan-1',
	kind: 'incremental',
	state: 'succeeded',
	counters: { new_count: 3, changed_count: 1, missing_count: 0, errored_count: 0 },
	queued_at: nowSec - 300,
	started_at: nowSec - 290,
	terminal_at: nowSec - 200
} as unknown as ScanRun;

/** A finished scan that found nothing new, changed or missing. */
function quietScan(id: string, at: number): ScanRun {
	return {
		id,
		kind: 'incremental',
		state: 'completed',
		counters: { new_count: 0, changed_count: 0, missing_count: 0, errored_count: 0 },
		queued_at: at - 20,
		started_at: at - 10,
		terminal_at: at
	} as unknown as ScanRun;
}

const failedResult = {
	plan: {
		ordinal: 0,
		bundle_ordinal: 0,
		local_album_id: 'album-failed',
		local_artist_id: null,
		local_track_id: 'track-failed',
		source_root_id: 'music',
		source_relative_path: 'incoming/Live at X/01.flac',
		destination_root_id: 'music',
		destination_relative_path: 'Artist/Live At X/01.flac',
		eligibility: 'eligible',
		reason_code: null,
		reason: null,
		estimated_temporary_bytes: 0,
		desired_document: { fields: [{ name: 'album', value: 'Live at X' }] },
		artwork_choices: [],
		diff: {},
		capability: {},
		collisions: [],
		will_fetch_on_apply: []
	},
	work_state: 'failed',
	failure_code: 'FOLDER_CASE_COLLISION',
	failure_reason: {
		code: 'FOLDER_CASE_COLLISION',
		message: 'Folder Artist/Live At X differs only in letter case from Artist/Live at X.',
		action: "Review the album's folder names or start a new preview to use one spelling."
	},
	result: {},
	journal_states: []
} as unknown as ResultItem;

const okResult = {
	plan: {
		ordinal: 1,
		bundle_ordinal: 1,
		local_album_id: 'album-ok',
		local_artist_id: null,
		local_track_id: 'track-ok',
		source_root_id: 'music',
		source_relative_path: 'incoming/Other Album/01.flac',
		destination_root_id: 'music',
		destination_relative_path: 'Other Artist/Other Album/01.flac',
		eligibility: 'eligible',
		reason_code: null,
		reason: null,
		estimated_temporary_bytes: 0,
		desired_document: { fields: [{ name: 'album', value: 'Other Album' }] },
		artwork_choices: [],
		diff: {},
		capability: {},
		collisions: [],
		will_fetch_on_apply: []
	},
	work_state: 'succeeded',
	failure_code: null,
	failure_reason: null,
	result: {},
	journal_states: []
} as unknown as ResultItem;

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/library/management/operations': {
			items: [manualOp, failedOp, restoreOp],
			next_cursor: null,
			total: 3
		},
		'GET /api/v3/library/management/operations/{job_id}': ({ params }) =>
			({
				job_id: params.job_id,
				mode: 'apply',
				state: params.job_id === 'op-failed' ? 'failed' : 'succeeded',
				operation_row_revision: 2,
				ready_for_confirmation: false,
				stale: false,
				expired: false,
				summary: {}
			}) as unknown as RouteData<'GET /api/v3/library/management/operations/{job_id}'>,
		'GET /api/v3/library/management/operations/{job_id}/results': ({ query }) => {
			const items = query.get('failed') === 'true' ? [failedResult] : [okResult, failedResult];
			return { items, next_cursor: null, total: items.length };
		},
		'GET /api/v3/settings/library-management': {
			...baseSettings(),
			settings_revision: 's1',
			undo_retention_days: 90,
			profiles: [],
			root_assignments: []
		},
		'GET /api/v3/settings/library': {
			policy_revision: 'p1',
			library_roots: []
		} as unknown as RouteData<'GET /api/v3/settings/library'>,
		'GET /api/v3/library/scan/runs/history': { items: [scanRun], next_cursor: null, total: 1 },
		'POST /api/v3/library/management/operations/{job_id}/undo': {
			status: 'queued',
			bundle_count: 1
		} as unknown as RouteData<'POST /api/v3/library/management/operations/{job_id}/undo'>,
		'POST /api/v3/library/management/jobs/{job_id}/replan-failed': {
			job_id: 'retry-1',
			preview_token: 'tok-retry'
		} as unknown as RouteData<'POST /api/v3/library/management/jobs/{job_id}/replan-failed'>,
		...overrides
	});
}

beforeEach(() => {
	sessionStorage.clear();
	signInAs('admin', { id: 'admin-1' });
});

describe('ActivityTab', () => {
	it('renders interleaved scans and organize runs, leads with albums, and filters by type', async () => {
		serve();
		await renderWithQuery(ActivityTab, { onopenpreview: vi.fn() });

		await expect.element(page.getByText('Scanned library')).toBeVisible();
		await expect.element(page.getByText('Organized 2 albums')).toBeVisible();
		await expect.element(page.getByText('Restored originals (1 album)')).toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Recycle Bin' })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Purge original backups' }))
			.not.toBeInTheDocument();

		// Only manualOp has undo_available_count > 0 and apply mode; baseline_restore and failedOp hide Undo.
		expect(page.getByRole('button', { name: 'Undo...' }).all()).toHaveLength(1);

		await page.getByRole('radio', { name: 'Scans' }).click();
		await expect.element(page.getByText('Scanned library')).toBeVisible();
		await expect.element(page.getByText('Organized 2 albums')).not.toBeInTheDocument();

		await page.getByRole('radio', { name: 'Organized' }).click();
		await expect.element(page.getByText('Organized 2 albums')).toBeVisible();
		await expect.element(page.getByText('Scanned library')).not.toBeInTheDocument();
	});

	it('groups same-day non-manual automatic runs without a group-level Undo button', async () => {
		serve({
			'GET /api/v3/library/management/operations': {
				items: [autoOp1, autoOp2],
				next_cursor: null,
				total: 2
			},
			'GET /api/v3/library/scan/runs/history': { items: [], next_cursor: null, total: 0 }
		});
		await renderWithQuery(ActivityTab, { onopenpreview: vi.fn() });

		await expect.element(page.getByText('Auto-organized 3 albums')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Latest run' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Undo...' })).not.toBeInTheDocument();

		await page.getByRole('button', { name: /^Show 2 runs from / }).click();
		expect(page.getByRole('button', { name: 'Undo...' }).all()).toHaveLength(2);
	});

	it('triggers 1-click Undo and opens MixedUndoSheet when the backend reports needs_review', async () => {
		let undoCalls = 0;
		const api = serve({
			'POST /api/v3/library/management/operations/{job_id}/undo': () => {
				undoCalls += 1;
				if (undoCalls === 1) {
					return {
						status: 'needs_review',
						blocked_bundles: [
							{
								bundle_ordinal: 1,
								local_album_id: 'a1',
								album_title: 'Kid A',
								artist_name: 'Radiohead',
								reason_detail: 'Edited externally'
							}
						],
						clean_bundles: [
							{
								bundle_ordinal: 2,
								local_album_id: 'a2',
								album_title: 'Amnesiac',
								artist_name: 'Radiohead'
							}
						]
					} as unknown as RouteData<'POST /api/v3/library/management/operations/{job_id}/undo'>;
				}
				return {
					status: 'queued',
					bundle_count: 1
				} as unknown as RouteData<'POST /api/v3/library/management/operations/{job_id}/undo'>;
			}
		});

		await renderWithQuery(ActivityTab, { onopenpreview: vi.fn() });

		await page.getByRole('button', { name: 'Undo...' }).first().click();
		await expect.element(page.getByRole('button', { name: 'Undo changes' })).toBeVisible();
		await page.getByRole('button', { name: 'Undo changes' }).click();

		const undoRoute = 'POST /api/v3/library/management/operations/{job_id}/undo' as const;
		await expect.poll(() => api.calls(undoRoute).length).toBe(1);
		expect(api.calls(undoRoute)[0]?.params).toEqual({ job_id: 'op-1' });
		expect(api.calls(undoRoute)[0]?.body).toEqual({
			expected_operation_row_revision: 4,
			idempotency_key: 'undo-key-1',
			mode: 'direct'
		});

		await expect.element(page.getByText('Kid A')).toBeVisible();
		await page.getByRole('button', { name: 'Undo 1 clean album' }).click();
		await expect.poll(() => api.calls(undoRoute).length).toBe(2);
		expect(api.calls(undoRoute)[1]?.body).toEqual({
			expected_operation_row_revision: 4,
			idempotency_key: 'undo-key-1',
			mode: 'direct',
			bundle_ordinals: [2]
		});
	});

	it('retries failed albums via Re-plan failed', async () => {
		const onopenpreview = vi.fn();
		const api = serve({
			'GET /api/v3/library/management/operations': {
				items: [failedOp],
				next_cursor: null,
				total: 1
			},
			'GET /api/v3/library/scan/runs/history': { items: [], next_cursor: null, total: 0 }
		});
		await renderWithQuery(ActivityTab, { onopenpreview });

		await page.getByRole('button', { name: 'Retry' }).click();
		const replanRoute = 'POST /api/v3/library/management/jobs/{job_id}/replan-failed' as const;
		await expect.poll(() => api.calls(replanRoute).length).toBe(1);
		expect(api.calls(replanRoute)[0]?.params).toEqual({ job_id: 'op-failed' });
		expect(api.calls(replanRoute)[0]?.body).toEqual({ idempotency_key: 'undo-key-1' });
		expect(readLibraryManagementPreviewToken('retry-1')).toBe('tok-retry');
		expect(onopenpreview).toHaveBeenCalledWith('retry-1');

		await page.getByRole('button', { name: 'Details' }).click();
		const message = 'Folder Artist/Live At X differs only in letter case from Artist/Live at X.';
		await expect.element(page.getByText(message)).toBeVisible();
		expect(page.getByText(message).all()).toHaveLength(1);
	});

	it('surfaces query errors instead of a false empty state', async () => {
		serve({
			'GET /api/v3/library/management/operations': apiError(500, 'INTERNAL', 'Network error'),
			'GET /api/v3/library/scan/runs/history': apiError(500, 'INTERNAL', 'Network error')
		});

		await renderWithQuery(ActivityTab, { onopenpreview: vi.fn() });
		await expect.element(page.getByRole('button', { name: /try again/i })).toBeVisible();
		await expect.element(page.getByText('No activity yet')).not.toBeInTheDocument();
	});

	it('folds a day of scans that changed nothing into one row named by its day', async () => {
		serve({
			'GET /api/v3/library/management/operations': { items: [], next_cursor: null, total: 0 },
			'GET /api/v3/library/scan/runs/history': {
				items: [
					scanRun,
					quietScan('quiet-1', startOfToday + 60),
					quietScan('quiet-2', startOfToday + 120),
					quietScan('quiet-3', startOfToday + 180),
					quietScan('quiet-old', startOfToday - 86400 * 3)
				],
				next_cursor: null,
				total: 5
			}
		});
		await renderWithQuery(ActivityTab, { onopenpreview: vi.fn() });

		await expect.element(page.getByText('3 scans, no changes')).toBeVisible();
		await expect.element(page.getByText('Today', { exact: true })).toBeVisible();
		expect(page.getByText('Scanned library').all()).toHaveLength(2);
		expect(page.getByRole('button', { name: 'Details' }).all()).toHaveLength(2);

		await page.getByRole('button', { name: 'Show 3 scans from Today' }).click();
		expect(page.getByRole('button', { name: 'Details' }).all()).toHaveLength(5);
		await expect.element(page.getByRole('list', { name: '3 scans from Today' })).toBeVisible();
	});

	it('says what each filter would show when it has nothing', async () => {
		serve({
			'GET /api/v3/library/management/operations': { items: [], next_cursor: null, total: 0 },
			'GET /api/v3/library/scan/runs/history': { items: [], next_cursor: null, total: 0 }
		});
		await renderWithQuery(ActivityTab, { onopenpreview: vi.fn() });

		await expect.element(page.getByText('No activity yet')).toBeVisible();
		await page.getByRole('radio', { name: 'Scans' }).click();
		await expect.element(page.getByText('No scans yet')).toBeVisible();
		await page.getByRole('radio', { name: 'Organized' }).click();
		await expect.element(page.getByText('Nothing organized yet')).toBeVisible();
	});
});
