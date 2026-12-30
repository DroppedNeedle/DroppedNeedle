import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import type {
	OperationResponse,
	RepairReportSummary
} from '$lib/features/library-management/queries/LibraryOperationsTypes';

import LibraryRepairPanel from './LibraryRepairPanel.svelte';

const summary: RepairReportSummary = {
	total_identities: 12,
	remaining_identities: 0,
	input_track_count: 120,
	playable_after_detach_track_count: 120,
	estimated_apply_changes: 3,
	catalog_snapshot_revision: 42,
	target_matcher_version: 'feedback-fixes-v1',
	counts_by_finding: {
		valid: 6,
		safe_detach: 3,
		needs_review: 1,
		unverifiable: 1,
		stale: 1,
		manual_identity: 0
	},
	counts_by_reason: { ZERO_SUPPORT: 3 },
	album_counts_by_root: { 'root-1': 12 },
	provider_deferred_count: 1,
	failed_evidence_count: 1,
	purpose: 'existing_matches',
	ready_album_count: 0,
	mapping_candidate_count: 0,
	exact_release_required_count: 0,
	needs_review_count: 1
};

function repair(overrides: Partial<OperationResponse> = {}): OperationResponse {
	return {
		id: 'repair-1',
		kind: 'repair',
		state: 'ready',
		expected_work_count: 12,
		completed_count: 12,
		succeeded_count: 12,
		failed_count: 0,
		skipped_count: 0,
		control_request: 'none',
		terminal_code: 'DRY_RUN_READY',
		row_revision: 7,
		event_revision: 4,
		created_at: 1,
		updated_at: 2,
		results: [],
		results_truncated: false,
		repair_summary: summary,
		reidentification_candidates: [],
		selected_reidentification_candidate_key: null,
		...overrides
	};
}

function serve(items: OperationResponse[], overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/library/identity-repairs': { items, next_cursor: null, total: items.length },
		'GET /api/v3/library/identity-repairs/estimate': {
			identity_count: 12,
			selected_root_count: 0,
			queued_repair_count: 0
		},
		'GET /api/v3/library/identity-repairs/{job_id}/findings': {
			items: [
				{
					id: 'finding-1',
					local_album_id: 'album-1',
					review_id: 'review-1',
					album_title: 'Low Tide',
					album_artist_name: 'The Alphas',
					finding_code: 'safe_detach',
					reason_code: 'ZERO_SUPPORT',
					reason: {
						code: 'ZERO_SUPPORT',
						message: 'Not one file fits the release this album is linked to.',
						action: 'Apply the report to remove the link; the album is then matched again.'
					},
					confidence: 'complete',
					apply_eligible: true,
					state: 'open',
					apply_result: null,
					updated_at: 2,
					row_revision: 1
				}
			],
			next_cursor: null,
			total: 1
		} as RouteData<'GET /api/v3/library/identity-repairs/{job_id}/findings'>,
		'GET /api/v3/settings/library/policy-tree': {
			policy_revision: 'p1',
			warnings: [],
			roots: [
				{
					id: 'root-1',
					kind: 'root',
					label: 'Main library',
					path: '/music',
					policy: 'automatic',
					inherited_from_id: 'root-1',
					available: true,
					indexed_file_count: 10,
					on_disk_file_count: 10,
					children: []
				},
				{
					id: 'root-2',
					kind: 'root',
					label: 'Archive',
					path: '/archive',
					policy: 'automatic',
					inherited_from_id: 'root-2',
					available: true,
					indexed_file_count: 10,
					on_disk_file_count: 10,
					children: []
				}
			]
		},
		'POST /api/v3/library/operations/{job_id}/pause': repair({ state: 'paused' }),
		'POST /api/v3/library/identity-repairs/{job_id}/apply': repair({ state: 'succeeded' }),
		...overrides
	});
}

beforeEach(() => {
	signInAs('admin');
});

describe('LibraryRepairPanel', () => {
	it('uses durable controls and confirms the exact safe Apply count', async () => {
		const api = serve([repair({ state: 'running', row_revision: 9 })]);
		const running = await renderWithQuery(LibraryRepairPanel, {});
		await page.getByRole('button', { name: 'Pause' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/library/operations/{job_id}/pause').length)
			.toBe(1);
		const [pauseCall] = api.calls('POST /api/v3/library/operations/{job_id}/pause');
		expect(pauseCall?.params).toEqual({ job_id: 'repair-1' });
		expect(pauseCall?.body).toEqual({ expected_row_revision: 9 });
		running.unmount();

		api.use({
			'GET /api/v3/library/identity-repairs': { items: [repair()], next_cursor: null, total: 1 }
		});
		await renderWithQuery(LibraryRepairPanel, {});
		await page.getByRole('button', { name: 'View report' }).last().click();
		await expect.element(page.getByText('Low Tide · The Alphas')).toBeVisible();
		await expect
			.element(page.getByText('Not one file fits the release this album is linked to.'))
			.toBeVisible();
		await expect.element(page.getByText(/the album is then matched again/)).toBeVisible();
		await page.getByRole('button', { name: 'Apply safe repairs...' }).last().click();
		await expect.element(page.getByText(/Local files, album IDs/).last()).toBeVisible();
		await expect.element(page.getByText('3 identities are eligible.')).toBeVisible();
		await page.getByRole('button', { name: 'Apply safe repairs', exact: true }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/library/identity-repairs/{job_id}/apply').length)
			.toBe(1);
		const [applyCall] = api.calls('POST /api/v3/library/identity-repairs/{job_id}/apply');
		expect(applyCall?.params).toEqual({ job_id: 'repair-1' });
		expect(applyCall?.body).toEqual({ expected_row_revision: 7, confirmation: true });
	});

	it('expands New check inline without a nested dialog, limits amber Apply fill to one row, and omits matcher jargon', async () => {
		const api = serve([repair({ id: 'repair-1' }), repair({ id: 'repair-2' })], {
			'POST /api/v3/library/identity-repairs': repair({ id: 'repair-3', state: 'queued' })
		});
		await renderWithQuery(LibraryRepairPanel, {});

		const applyButtons = page.getByRole('button', { name: 'Apply safe repairs...' });
		await expect.element(applyButtons.nth(0)).toHaveClass(/btn-warning/);
		await expect.element(applyButtons.nth(1)).toHaveClass(/dn-btn-outline/);
		await expect.element(applyButtons.nth(1)).not.toHaveClass(/btn-warning/);

		await page.getByRole('button', { name: 'View report' }).first().click();
		await expect.element(page.getByText('Main library: 12')).toBeVisible();
		await expect.element(page.getByText(/catalog revision/i)).not.toBeInTheDocument();

		const toggle = page.getByRole('button', { name: 'New check' });
		await toggle.click();
		expect(page.getByRole('dialog').query()).toBeNull();
		const panel = page.getByRole('region', { name: 'Check existing matches' });
		await expect.element(panel).toBeVisible();
		await expect.element(panel.getByText('12')).toBeVisible();

		await panel.getByRole('button', { name: 'Start check' }).click();
		await expect.poll(() => api.calls('POST /api/v3/library/identity-repairs').length).toBe(1);
		await expect.element(panel).not.toBeInTheDocument();
	});
});
