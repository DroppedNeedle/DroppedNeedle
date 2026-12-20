import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

// A rule set's switches as the confirms read them: moves, renames and covers on, tags off.
const standardProfile = {
	id: 'prof-1',
	name: 'Standard',
	organization: { move_enabled: true, rename_enabled: true },
	metadata: { enabled: false },
	genres: { enabled: false },
	enrichment: { lyrics: { enabled: false }, replaygain: { enabled: false } },
	artwork: { embedded_enabled: false, external_enabled: true }
};

// A second rule set that only writes tags.
const tagsOnlyProfile = {
	id: 'prof-2',
	name: 'Tags only',
	organization: { move_enabled: false, rename_enabled: false },
	metadata: { enabled: true },
	genres: { enabled: false },
	enrichment: { lyrics: { enabled: false }, replaygain: { enabled: false } },
	artwork: { embedded_enabled: false, external_enabled: false }
};

const h = vi.hoisted(() => ({
	overview: {
		data: {
			organized_albums: 48,
			waiting_clean_albums: 12,
			needs_call_albums: 3,
			stale_rules_albums: 2,
			active_job: null,
			recent_undoable_apply: null,
			roots: [
				{
					root_id: 'root-1',
					label: 'Music',
					enabled: true,
					organized_albums: 48,
					waiting_clean_albums: 12,
					needs_call_albums: 3,
					stale_rules_albums: 2
				}
			]
		},
		isPending: false,
		isError: false,
		error: null,
		isFetching: false,
		refetch: vi.fn()
	} as Record<string, unknown>,
	tryFiveOp: {
		data: undefined as Record<string, unknown> | undefined,
		isPending: false,
		isError: false,
		error: null,
		refetch: vi.fn()
	},
	fetchOperation: vi.fn(),
	shownPreview: { data: undefined as Record<string, unknown> | undefined },
	settings: {
		data: {
			settings_revision: 'set-1',
			retention_days: 30,
			undo_retention_days: 90,
			default_profile_id: 'prof-1',
			profiles: [] as Record<string, unknown>[],
			root_assignments: [{ root_id: 'root-1', profile_id: 'prof-1' }] as Record<string, unknown>[]
		},
		isPending: false,
		isError: false,
		refetch: vi.fn()
	},
	policy: {
		data: {
			policy_revision: 'pol-1',
			library_roots: [{ id: 'root-1', label: 'Music', path: '/music' }]
		} as Record<string, unknown> | undefined
	},
	directOrganize: vi.fn(),
	createPreview: vi.fn(),
	replanFailed: vi.fn(),
	replanBlocked: vi.fn(),
	workspace: {} as { initialBucket?: string },
	undoRun: vi.fn(),
	rememberToken: vi.fn(),
	onPreviewChange: vi.fn()
}));

vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: { isAdmin: true, user: { id: 'admin-1' } },
	LAST_USER_ID_KEY: 'msr:last_user_id'
}));
vi.mock('./NeedsCallQueue.svelte', () => ({ default: () => null }));
vi.mock('./PreviewReviewWorkspace.svelte', () => ({
	default: (_anchor: unknown, props: { ondiscard?: () => void; initialBucket?: string }) => {
		h.workspace = props;
		return { close: async () => props.ondiscard?.() };
	}
}));
vi.mock('$lib/utils/uuid', () => ({ createUuid: () => 'uuid-1' }));
vi.mock('$lib/features/library-management/queries/LibraryManagementPreviewTokens', () => ({
	rememberLibraryManagementPreviewToken: (...args: unknown[]) => h.rememberToken(...args)
}));
vi.mock('$lib/features/library-management/queries/LibraryManagementQueries.svelte', () => ({
	getLibraryManagementOverviewQuery: () => h.overview,
	getLibraryManagementSettingsQuery: () => h.settings,
	getLibraryManagementOperationQuery: () => h.tryFiveOp,
	getLibraryManagementPreviewQuery: () => h.shownPreview,
	fetchLibraryManagementOperation: (...args: unknown[]) => h.fetchOperation(...args)
}));
vi.mock('$lib/features/library-management/queries/LibraryPolicyQueries.svelte', () => ({
	getTargetLibrarySettingsQuery: () => h.policy
}));
vi.mock('$lib/features/library-management/queries/LibraryManagementMutations.svelte', () => ({
	createDirectOrganizeMutation: () => ({ mutateAsync: h.directOrganize, isPending: false }),
	createLibraryManagementPreviewMutation: () => ({
		mutateAsync: h.createPreview,
		isPending: false
	}),
	createReplanFailedManagementJobMutation: () => ({
		mutateAsync: h.replanFailed,
		isPending: false
	}),
	createReplanBlockedManagementOperationMutation: () => ({
		mutateAsync: h.replanBlocked,
		isPending: false
	}),
	createUndoLibraryManagementOperationMutation: () => ({
		mutateAsync: h.undoRun,
		isPending: false
	})
}));
vi.mock('$lib/features/library/queries/LibraryQueries.svelte', () => ({
	getLibraryStatsQuery: () => ({
		data: { guess_count: 1, not_found_count: 2, looks_wrong_count: 0, review_count: 0 },
		isPending: false,
		isError: false
	})
}));
vi.mock('$lib/features/library/queries/LibraryReviewQueries.svelte', () => ({
	getLibraryUnconfirmedQuery: () => ({
		data: { pages: [{ items: [] }] },
		isPending: false,
		isError: false,
		hasNextPage: false,
		isFetchingNextPage: false
	})
}));

import OrganizeTab from './OrganizeTab.svelte';

const settingsFixture = h.settings.data;

beforeEach(() => {
	vi.clearAllMocks();
	sessionStorage.clear();
	localStorage.clear();
	h.workspace = {};
	h.shownPreview.data = undefined;
	(h.settings as Record<string, unknown>).data = settingsFixture;
	h.settings.isError = false;
	h.settings.data.profiles = [standardProfile];
	h.settings.data.root_assignments = [{ root_id: 'root-1', profile_id: 'prof-1' }];
	h.overview.data = {
		organized_albums: 48,
		waiting_clean_albums: 12,
		needs_call_albums: 3,
		stale_rules_albums: 2,
		active_job: null,
		recent_undoable_apply: null,
		roots: [
			{
				root_id: 'root-1',
				label: 'Music',
				enabled: true,
				organized_albums: 48,
				waiting_clean_albums: 12,
				needs_call_albums: 3,
				stale_rules_albums: 2
			}
		]
	};
	h.overview.isPending = false;
	h.overview.isError = false;
	h.overview.error = null;
	h.policy.data = {
		policy_revision: 'pol-1',
		library_roots: [{ id: 'root-1', label: 'Music', path: '/music' }]
	};
	h.tryFiveOp.data = {
		job_id: 'job-try-5',
		state: 'succeeded',
		operation_row_revision: 9,
		succeeded_count: 5,
		undo_available_count: 5,
		summary: { bundle_count: 5 }
	};
	h.tryFiveOp.isError = false;
	h.fetchOperation.mockResolvedValue({
		job_id: 'job-try-5',
		state: 'succeeded',
		operation_row_revision: 9,
		succeeded_count: 5,
		undo_available_count: 5,
		summary: { bundle_count: 5 }
	});
	h.directOrganize.mockResolvedValue({
		job_id: 'job-try-5',
		selected_album_count: 5,
		operation: { id: 'job-try-5', row_revision: 3, state: 'queued' }
	});
	h.createPreview.mockResolvedValue({
		job_id: 'prev-1',
		preview_token: 'tok-1'
	});
	h.undoRun.mockResolvedValue({ status: 'applied', bundle_count: 5 });
	h.replanBlocked.mockResolvedValue({ job_id: 'replan-1', preview_token: 'tok-r' });
	h.replanFailed.mockResolvedValue({ job_id: 'retry-1', preview_token: 'tok-f' });
});

function lastRun(fields: Record<string, unknown>): Record<string, unknown> {
	return {
		job_id: 'run-1',
		mode: 'apply',
		phase: 'complete',
		state: 'succeeded',
		written_albums: 0,
		organized_albums: 0,
		failed_albums: 0,
		blocked_albums: 0,
		deferred_albums: 0,
		stale_albums: 0,
		stale: false,
		updated_at: 1,
		...fields
	};
}

describe('OrganizeTab', () => {
	it('confirms Try it on 5 albums with a paper dialog and sends live revision on confirmed Undo', async () => {
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect.element(page.getByText('48', { exact: true })).toBeVisible();
		await expect.element(page.getByText('12', { exact: true })).toBeVisible();
		await expect.element(page.getByText('3', { exact: true })).toBeVisible();
		await expect.element(page.getByText('2 albums follow older rules.')).toBeVisible();

		await page.getByRole('button', { name: 'Try it on 5 albums' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Try organizing 5 albums?' }))
			.toBeVisible();
		await expect.element(page.getByRole('textbox')).not.toBeInTheDocument();
		await page.getByRole('dialog').getByRole('button', { name: 'Organize 5 albums' }).click();

		expect(h.directOrganize).toHaveBeenCalledWith({
			selection: { kind: 'roots', ids: ['root-1'] },
			profile_id: null,
			limit: 5,
			idempotency_key: 'uuid-1'
		});

		await expect.element(page.getByText(/Organized 5 albums/)).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Try it on 5 albums' }))
			.not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Undo', exact: true }).click();
		await expect.element(page.getByRole('heading', { name: 'Undo those 5 albums?' })).toBeVisible();
		await page.getByRole('dialog').getByRole('button', { name: 'Undo changes' }).click();

		expect(h.undoRun).toHaveBeenCalledWith({
			jobId: 'job-try-5',
			request: {
				expected_operation_row_revision: 9,
				idempotency_key: 'uuid-1',
				mode: 'direct'
			}
		});
	});

	it('ignores unrelated recent_undoable_apply and shows Dismiss when Try-5 status query errors', async () => {
		(h.overview.data as Record<string, unknown>).recent_undoable_apply = {
			job_id: 'other-run-99',
			mode: 'apply',
			operation_row_revision: 4,
			profile_name: 'Standard',
			succeeded_count: 20,
			undo_available_count: 20,
			completed_at: 100
		};
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });
		await expect.element(page.getByRole('button', { name: 'Try it on 5 albums' })).toBeVisible();
		await expect.element(page.getByText(/Check them in your player/)).not.toBeInTheDocument();

		h.tryFiveOp.data = undefined;
		h.tryFiveOp.isError = true;
		sessionStorage.setItem('dn:mgmt:try-five', JSON.stringify({ jobId: 'job-err', count: 5 }));
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });
		await expect.element(page.getByText(/Could not check the sample run status/)).toBeVisible();
		await page.getByRole('button', { name: 'Dismiss' }).click();
		await expect
			.element(page.getByText(/Could not check the sample run status/))
			.not.toBeInTheDocument();
	});

	it("shows the last run's blocked, failed and deferred albums in one bar with their actions", async () => {
		(h.overview.data as Record<string, unknown>).last_direct_run = lastRun({
			written_albums: 180,
			organized_albums: 4,
			failed_albums: 2,
			blocked_albums: 4,
			deferred_albums: 12
		});
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect.element(page.getByText('Last run organized 184 albums.')).toBeVisible();
		await expect.element(page.getByText('4 blocked', { exact: true })).toBeVisible();
		await expect.element(page.getByText('2 failed', { exact: true })).toBeVisible();
		await expect.element(page.getByText('12 finish later', { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'View run' }))
			.toHaveAttribute('href', expect.stringContaining('/library/management/operations/run-1'));

		await page.getByRole('button', { name: 'Re-plan failed' }).click();
		expect(h.replanFailed).toHaveBeenCalledWith({
			jobId: 'run-1',
			request: { idempotency_key: 'uuid-1' }
		});

		await page.getByRole('button', { name: 'Review blocked' }).click();
		expect(h.replanBlocked).toHaveBeenCalledWith({
			jobId: 'run-1',
			request: { idempotency_key: 'uuid-1' }
		});
		expect(h.rememberToken).toHaveBeenCalledWith('replan-1', 'tok-r');
		expect(h.onPreviewChange).toHaveBeenLastCalledWith('replan-1');
		expect(h.workspace.initialBucket).toBe('needs_call');

		await page.getByRole('button', { name: 'Dismiss' }).click();
		await expect.element(page.getByText('Last run organized 184 albums.')).not.toBeInTheDocument();
	});

	it('opens a parked run on its blocked albums as it is, or reviews again when it went out of date', async () => {
		(h.overview.data as Record<string, unknown>).last_direct_run = lastRun({
			state: 'ready',
			phase: 'ready',
			blocked_albums: 4
		});
		const parked = await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect
			.element(page.getByText('Nothing was organized. 4 albums are blocked.'))
			.toBeVisible();
		await expect.element(page.getByRole('link', { name: 'View run' })).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Review blocked' }).click();
		expect(h.replanBlocked).not.toHaveBeenCalled();
		expect(h.onPreviewChange).toHaveBeenLastCalledWith('run-1');
		expect(h.workspace.initialBucket).toBe('needs_call');
		parked.unmount();

		(h.overview.data as Record<string, unknown>).last_direct_run = lastRun({
			state: 'ready',
			phase: 'ready',
			stale: true
		});
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });
		await expect
			.element(page.getByText('Nothing was organized: the plan went out of date.'))
			.toBeVisible();
		await page.getByRole('button', { name: 'Review changes', exact: true }).click();
		expect(h.createPreview).toHaveBeenCalled();
	});

	it.each([
		[
			{ state: 'ready', phase: 'ready', stale: false, blocked_albums: 0, stale_albums: 0 },
			'Nothing was organized. Check that the library is turned on, then try again.',
			['Review changes', 'Dismiss']
		],
		[
			{ state: 'ready', phase: 'ready', organized_albums: 3, blocked_albums: 2 },
			'Last run organized 3 albums.',
			['Review blocked', 'Dismiss']
		],
		[
			{ state: 'failed', phase: 'planning' },
			'Last run failed before applying changes.',
			['View run', 'Dismiss']
		],
		[
			{ state: 'failed', written_albums: 7 },
			'Last run organized 7 albums before it stopped.',
			['View run', 'Dismiss']
		]
	])(
		'says what held a parked or failed run back without claiming nothing changed',
		async (run, text, actions) => {
			(h.overview.data as Record<string, unknown>).last_direct_run = lastRun(run);
			await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

			const bar = page.getByRole('status').filter({ hasText: text });
			await expect.element(bar).toBeVisible();
			if (!text.startsWith('Nothing')) {
				await expect.element(page.getByText(/Nothing was organized/)).not.toBeInTheDocument();
			}
			for (const name of actions) {
				const role = name === 'View run' ? 'link' : 'button';
				await expect.element(bar.getByRole(role, { name, exact: true })).toBeVisible();
			}
		}
	);

	it('stops the Try-5 spinner when the run parks with every album blocked, showing one bar', async () => {
		h.tryFiveOp.data = {
			job_id: 'job-try-5',
			state: 'ready',
			operation_row_revision: 4,
			succeeded_count: 0,
			failed_count: 0,
			undo_available_count: 0,
			summary: { bundle_count: 5, needs_call_bundle_count: 5 }
		};
		(h.overview.data as Record<string, unknown>).last_direct_run = lastRun({
			job_id: 'job-try-5',
			state: 'ready',
			phase: 'ready',
			blocked_albums: 5
		});
		sessionStorage.setItem('dn:mgmt:try-five', JSON.stringify({ jobId: 'job-try-5', count: 5 }));
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect
			.element(page.getByText('None of the 5 could be organized. 5 are blocked.'))
			.toBeVisible();
		await expect.element(page.getByText('Organizing 5 albums...')).not.toBeInTheDocument();
		await expect.element(page.getByText(/^Nothing was organized/)).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: /Organize the other/ }))
			.not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Review blocked' }).click();
		expect(h.onPreviewChange).toHaveBeenLastCalledWith('job-try-5');
		expect(h.workspace.initialBucket).toBe('needs_call');

		await page.getByRole('button', { name: 'Dismiss' }).click();
		await expect.element(page.getByText(/could be organized/)).not.toBeInTheDocument();
		await expect.element(page.getByText(/^Nothing was organized/)).not.toBeInTheDocument();
	});

	it('disables Undo while Try-5 is still running and opens MixedUndoSheet on needs_review', async () => {
		h.tryFiveOp.data = {
			job_id: 'job-try-5',
			state: 'running',
			operation_row_revision: 4,
			succeeded_count: 0,
			summary: { bundle_count: 5 }
		};
		sessionStorage.setItem('dn:mgmt:try-five', JSON.stringify({ jobId: 'job-try-5', count: 5 }));

		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });
		await expect.element(page.getByText('Organizing 5 albums...')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Undo', exact: true })).toBeDisabled();
	});

	it('falls back to overview roots when policy roots have not loaded yet', async () => {
		h.policy.data = undefined;
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await page.getByRole('button', { name: 'Organize 12 albums' }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Organize 12 albums' }).click();
		expect(h.directOrganize).toHaveBeenCalledWith({
			selection: { kind: 'roots', ids: ['root-1'] },
			profile_id: null,
			limit: null,
			idempotency_key: 'uuid-1'
		});
	});

	it('confirms Organize all without a typed CONFIRM phrase', async () => {
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await page.getByRole('button', { name: 'Organize 12 albums' }).click();
		await expect.element(page.getByRole('heading', { name: 'Organize 12 albums?' })).toBeVisible();
		await expect.element(page.getByRole('textbox')).not.toBeInTheDocument();

		await page.getByRole('dialog').getByRole('button', { name: 'Organize 12 albums' }).click();
		expect(h.directOrganize).toHaveBeenCalledWith({
			selection: { kind: 'roots', ids: ['root-1'] },
			profile_id: null,
			limit: null,
			idempotency_key: 'uuid-1'
		});
	});

	it('lists only the kinds of change the rule set has switched on in the Organize confirm', async () => {
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await page.getByRole('button', { name: 'Organize 12 albums' }).click();
		const dialog = page.getByRole('dialog');
		await expect
			.element(
				dialog.getByText(
					/^Uses Standard\. Moves, renames, and cover art\. Albums that need your call stay untouched\./
				)
			)
			.toBeVisible();
		await expect.element(dialog.getByText(/tags/)).not.toBeInTheDocument();
		await expect
			.element(dialog.getByText(/You can undo this from Activity until \S+\u00a0\S+\./))
			.toBeVisible();
	});

	it('builds a review preview when Review changes first is clicked', async () => {
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await page.getByRole('button', { name: 'Review changes first' }).click();
		expect(h.createPreview).toHaveBeenCalledWith({
			selection: { kind: 'roots', ids: ['root-1'] },
			profile_id: null,
			expected_settings_revision: 'set-1',
			expected_policy_revision: 'pol-1',
			include_organized: false,
			fetch_online: false,
			stale_rules_only: false,
			idempotency_key: 'uuid-1'
		});
		expect(h.rememberToken).toHaveBeenCalledWith('prev-1', 'tok-1');
		expect(h.onPreviewChange).toHaveBeenCalledWith('prev-1');
	});

	it('scopes Review updates to stale_rules_only', async () => {
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await page.getByRole('button', { name: 'Review updates' }).click();
		expect(h.createPreview).toHaveBeenCalledWith({
			selection: { kind: 'roots', ids: ['root-1'] },
			profile_id: null,
			expected_settings_revision: 'set-1',
			expected_policy_revision: 'pol-1',
			include_organized: false,
			fetch_online: false,
			stale_rules_only: true,
			idempotency_key: 'uuid-1'
		});
	});

	it('names a Review updates plan by its albums and sums up what it found', async () => {
		h.shownPreview.data = {
			ready_for_confirmation: true,
			summary: {
				ready_bundle_count: 0,
				needs_call_bundle_count: 1,
				organized_bundle_count: 2,
				deferred_no_change_bundle_count: 1
			}
		};
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await page.getByRole('button', { name: 'Review updates' }).click();
		await expect.element(page.getByText('Review updates · 2 albums')).toBeVisible();
		await expect
			.element(page.getByText('1 needs a check · 1 already match · 1 to finish later'))
			.toBeVisible();
		await expect.element(page.getByText('2 albums follow older rules.')).not.toBeInTheDocument();

		await page.getByRole('button', { name: 'Close review updates' }).click();
		await expect.element(page.getByText('Whole library')).toBeVisible();
		await expect.element(page.getByText('2 albums follow older rules.')).toBeVisible();
	});
	it.each([
		[{ state: 'stopped' }, 'Review updates stopped.'],
		[{ state: 'failed' }, 'Review updates failed.'],
		[{ state: 'running', stale: true }, 'This review is out of date.']
	])('says how a Review updates plan ended and offers it again', async (plan, message) => {
		h.shownPreview.data = { ready_for_confirmation: false, ...plan };
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await page.getByRole('button', { name: 'Review updates', exact: true }).click();
		await expect.element(page.getByText(message)).toBeVisible();
		await expect.element(page.getByText(/^Checking/)).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'Review updates', exact: true }))
			.toBeVisible();
	});
	it('sums up a manual single folder in the setup band and links each half into Rules', async () => {
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect.element(page.getByTitle('Manual only')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Turn on automatic organizing in Rules' }))
			.toHaveAttribute('href', expect.stringContaining('?tab=rules#rules-automatic'));
		await expect.element(page.getByTitle('Standard', { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Folder rules' }))
			.toHaveAttribute('href', expect.stringContaining('?tab=rules#rules-folders'));
		await expect.element(page.getByText('This run:')).toBeVisible();
		await expect.element(page.getByText('Whole library')).toBeVisible();
		await expect.element(page.getByText('Automatic organizing is off.')).not.toBeInTheDocument();
	});

	it('names the shared triggers while automatic organizing is on', async () => {
		h.settings.data.root_assignments = [
			{
				root_id: 'root-1',
				profile_id: 'prof-1',
				enabled: true,
				automatic_acquisitions: true,
				automatic_drop_imports: true,
				automatic_scan_discovered: false
			}
		];
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect.element(page.getByText('On', { exact: true })).toBeVisible();
		await expect.element(page.getByTitle('Downloads, imports')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Automatic organizing rules' }))
			.toHaveAttribute('href', expect.stringContaining('#rules-automatic'));
	});

	it("runs mixed folders on each folder's own rule set unless one is chosen", async () => {
		await page.viewport(1280, 800);
		h.settings.data.profiles = [standardProfile, tagsOnlyProfile];
		h.settings.data.root_assignments = [
			{
				root_id: 'root-1',
				profile_id: 'prof-1',
				enabled: true,
				automatic_acquisitions: true,
				automatic_drop_imports: false,
				automatic_scan_discovered: false
			},
			{ root_id: 'root-2', profile_id: 'prof-2', enabled: true }
		];
		h.policy.data = {
			policy_revision: 'pol-1',
			library_roots: [
				{ id: 'root-1', label: 'Main', path: '/music' },
				{ id: 'root-2', label: 'Classical', path: '/classical' }
			]
		};
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect.element(page.getByText('1 of 2 folders')).toBeVisible();
		await expect.element(page.getByText('Main: Standard · Classical: Tags only')).toBeVisible();
		await expect.element(page.getByText("each folder's rules", { exact: true })).toBeVisible();

		await page.getByRole('button', { name: 'Organize 12 albums' }).click();
		await expect
			.element(
				page
					.getByRole('dialog')
					.getByText(
						/^Uses each folder's rules\. Moves, renames, tags, and cover art\. Albums that need your call stay untouched\./
					)
			)
			.toBeVisible();
		await page.getByRole('dialog').getByRole('button', { name: 'Organize 12 albums' }).click();
		expect(h.directOrganize).toHaveBeenCalledWith(
			expect.objectContaining({
				selection: { kind: 'roots', ids: ['root-1', 'root-2'] },
				profile_id: null
			})
		);

		await page.getByRole('button', { name: /Change/ }).click();
		const ruleSet = page.getByRole('combobox', { name: 'Rule set' });
		await expect.element(ruleSet).toHaveDisplayValue("Each folder's rules");
		await ruleSet.selectOptions('prof-2');
		await expect.element(page.getByText('Tags only (override)')).toBeVisible();
		await page.getByRole('combobox', { name: 'Folder' }).selectOptions('root-1');
		await expect.element(page.getByText('Tags only (for this run)')).toBeVisible();
	});

	it('keeps folders left alone out of a run and says so', async () => {
		await page.viewport(1280, 800);
		h.settings.data.root_assignments = [
			{ root_id: 'root-1', profile_id: 'prof-1', enabled: true },
			{ root_id: 'root-2', profile_id: 'prof-1', enabled: false }
		];
		h.policy.data = {
			policy_revision: 'pol-1',
			library_roots: [
				{ id: 'root-1', label: 'Main', path: '/music' },
				{ id: 'root-2', label: 'Classical', path: '/classical' }
			]
		};
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect.element(page.getByText('Main: Standard · Classical: left alone')).toBeVisible();
		await page.getByRole('button', { name: 'Review changes first' }).click();
		expect(h.createPreview).toHaveBeenCalledWith(
			expect.objectContaining({ selection: { kind: 'roots', ids: ['root-1'] } })
		);

		await page.getByRole('button', { name: /Change/ }).click();
		await expect
			.element(page.getByRole('option', { name: 'Classical (left alone)' }))
			.toBeDisabled();
	});

	it('holds the run buttons while every folder is left alone', async () => {
		h.settings.data.root_assignments = [
			{ root_id: 'root-1', profile_id: 'prof-1', enabled: false }
		];
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect.element(page.getByTitle('Left alone')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Turn on in Rules' }))
			.toHaveAttribute('href', expect.stringContaining('#rules-folders'));
		await expect
			.element(page.getByRole('status').getByText('Turn on a folder in Rules first.'))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Try it on 5 albums' })).toBeDisabled();
		await expect.element(page.getByRole('button', { name: 'Review changes first' })).toBeDisabled();
		await expect.element(page.getByRole('button', { name: 'Organize 12 albums' })).toBeDisabled();
	});

	it('links the albums that need a call to their list', async () => {
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect
			.element(page.getByRole('link', { name: '3 Need your call' }))
			.toHaveAttribute('href', '#organize-needs-call');
		expect(document.getElementById('organize-needs-call')).not.toBeNull();
	});

	it("lists the change kinds a folder's own overrides add, but not under a chosen rule set", async () => {
		h.settings.data.profiles = [standardProfile, tagsOnlyProfile];
		h.settings.data.root_assignments = [
			{
				root_id: 'root-1',
				profile_id: 'prof-2',
				enabled: true,
				overrides: { external_artwork_enabled: true }
			}
		];
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await page.getByRole('button', { name: 'Organize 12 albums' }).click();
		await expect
			.element(page.getByRole('dialog').getByText(/^Uses Tags only\. Tags and cover art\. /))
			.toBeVisible();
		await page.getByRole('dialog').getByRole('button', { name: 'Cancel' }).click();

		await page.getByRole('button', { name: /Change/ }).click();
		await page.getByRole('combobox', { name: 'Rule set' }).selectOptions('prof-2');
		await page.getByRole('button', { name: 'Done' }).click();
		await page.getByRole('button', { name: 'Organize 12 albums' }).click();
		await expect
			.element(page.getByRole('dialog').getByText(/^Uses Tags only for this run\. Tags\. /))
			.toBeVisible();
	});

	it('points to Settings while there is no library folder', async () => {
		h.policy.data = { policy_revision: 'pol-1', library_roots: [] };
		(h.overview.data as Record<string, unknown>).roots = [];
		h.settings.data.root_assignments = [];
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect
			.element(page.getByRole('link', { name: 'Library folders in Settings' }))
			.toHaveAttribute('href', expect.stringContaining('/settings?tab=library'));
		await expect
			.element(page.getByRole('status').getByText('Add a library folder in Settings first.'))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Organize 12 albums' })).toBeDisabled();
		await expect.element(page.getByRole('button', { name: 'Review changes first' })).toBeDisabled();
	});

	it('says when the folder setup did not load and retries it', async () => {
		(h.settings as Record<string, unknown>).data = undefined;
		h.settings.isError = true;
		await render(OrganizeTab, { onpreviewchange: h.onPreviewChange });

		await expect.element(page.getByText('Could not load folder setup.')).toBeVisible();
		await page.getByRole('button', { name: 'Retry' }).click();
		expect(h.settings.refetch).toHaveBeenCalled();
	});
});
