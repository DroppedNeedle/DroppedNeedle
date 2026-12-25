import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { baseSettings } from '$lib/test/libraryManagementTestFixtures';
import { renderWithQuery } from '$lib/test/render';
import { readLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';

const h = vi.hoisted(() => ({
	workspace: {} as { initialBucket?: string }
}));

vi.mock('./NeedsCallQueue.svelte', () => ({ default: () => null }));
vi.mock('./PreviewReviewWorkspace.svelte', () => ({
	default: (_anchor: unknown, props: { ondiscard?: () => void; initialBucket?: string }) => {
		h.workspace = props;
		return { close: async () => props.ondiscard?.() };
	}
}));
vi.mock('$lib/utils/uuid', () => ({ createUuid: () => 'uuid-1' }));

import OrganizeTab from './OrganizeTab.svelte';

type OverviewData = RouteData<'GET /api/v3/library/management/overview'>;
type SettingsData = RouteData<'GET /api/v3/settings/library-management'>;
type PolicyData = RouteData<'GET /api/v3/settings/library'>;
type OpData = RouteData<'GET /api/v3/library/management/operations/{job_id}'>;

const templateProfile = baseSettings().profiles[0];

// A rule set's switches as the confirms read them: moves, renames and covers on, tags off.
const standardProfile = {
	...templateProfile,
	id: 'prof-1',
	name: 'Standard',
	organization: { ...templateProfile.organization, move_enabled: true, rename_enabled: true },
	metadata: { ...templateProfile.metadata, enabled: false },
	genres: { ...templateProfile.genres, enabled: false },
	enrichment: {
		lyrics: { ...templateProfile.enrichment.lyrics, enabled: false },
		replaygain: { ...templateProfile.enrichment.replaygain, enabled: false }
	},
	artwork: { ...templateProfile.artwork, embedded_enabled: false, external_enabled: true }
};

// A second rule set that only writes tags.
const tagsOnlyProfile = {
	...templateProfile,
	id: 'prof-2',
	name: 'Tags only',
	organization: { ...templateProfile.organization, move_enabled: false, rename_enabled: false },
	metadata: { ...templateProfile.metadata, enabled: true },
	genres: { ...templateProfile.genres, enabled: false },
	enrichment: {
		lyrics: { ...templateProfile.enrichment.lyrics, enabled: false },
		replaygain: { ...templateProfile.enrichment.replaygain, enabled: false }
	},
	artwork: { ...templateProfile.artwork, embedded_enabled: false, external_enabled: false }
};

function overview(overrides: Record<string, unknown> = {}): OverviewData {
	return {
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
		],
		...overrides
	} as unknown as OverviewData;
}

function settings(overrides: Record<string, unknown> = {}): SettingsData {
	return {
		...baseSettings(),
		settings_revision: 'set-1',
		undo_retention_days: 90,
		default_profile_id: 'prof-1',
		profiles: [standardProfile],
		root_assignments: [{ root_id: 'root-1', profile_id: 'prof-1' }],
		...overrides
	} as unknown as SettingsData;
}

function policy(roots = [{ id: 'root-1', label: 'Music', path: '/music' }]): PolicyData {
	return {
		policy_revision: 'pol-1',
		library_roots: roots
	} as unknown as PolicyData;
}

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

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/library/management/overview': overview(),
		'GET /api/v3/settings/library-management': settings(),
		'GET /api/v3/settings/library': policy(),
		'GET /api/v3/library/management/operations/{job_id}': {
			job_id: 'job-try-5',
			state: 'succeeded',
			operation_row_revision: 9,
			succeeded_count: 5,
			undo_available_count: 5,
			summary: { bundle_count: 5 }
		} as unknown as OpData,
		'GET /api/v3/library/management/previews/{job_id}': {
			job_id: 'prev-1',
			state: 'ready',
			ready_for_confirmation: true,
			summary: {}
		} as unknown as RouteData<'GET /api/v3/library/management/previews/{job_id}'>,
		'POST /api/v3/library/management/organize': {
			job_id: 'job-try-5',
			selected_album_count: 5,
			operation: { id: 'job-try-5', row_revision: 3, state: 'queued' }
		} as unknown as RouteData<'POST /api/v3/library/management/organize'>,
		'POST /api/v3/library/management/previews': {
			job_id: 'prev-1',
			preview_token: 'tok-1'
		} as unknown as RouteData<'POST /api/v3/library/management/previews'>,
		'POST /api/v3/library/management/operations/{job_id}/undo': {
			status: 'applied',
			bundle_count: 5
		} as unknown as RouteData<'POST /api/v3/library/management/operations/{job_id}/undo'>,
		'POST /api/v3/library/management/operations/{job_id}/replan-blocked': {
			job_id: 'replan-1',
			preview_token: 'tok-r'
		} as unknown as RouteData<'POST /api/v3/library/management/operations/{job_id}/replan-blocked'>,
		'POST /api/v3/library/management/jobs/{job_id}/replan-failed': {
			job_id: 'retry-1',
			preview_token: 'tok-f'
		} as unknown as RouteData<'POST /api/v3/library/management/jobs/{job_id}/replan-failed'>,
		...overrides
	});
}

beforeEach(() => {
	sessionStorage.clear();
	localStorage.clear();
	h.workspace = {};
	signInAs('admin', { id: 'admin-1' });
});

describe('OrganizeTab', () => {
	it('confirms Try it on 5 albums with a paper dialog and sends live revision on confirmed Undo', async () => {
		const api = serve();
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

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

		const organizeRoute = 'POST /api/v3/library/management/organize' as const;
		await expect.poll(() => api.calls(organizeRoute).length).toBe(1);
		expect(api.calls(organizeRoute)[0]?.body).toEqual({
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

		const undoRoute = 'POST /api/v3/library/management/operations/{job_id}/undo' as const;
		await expect.poll(() => api.calls(undoRoute).length).toBe(1);
		expect(api.calls(undoRoute)[0]?.params).toEqual({ job_id: 'job-try-5' });
		expect(api.calls(undoRoute)[0]?.body).toEqual({
			expected_operation_row_revision: 9,
			idempotency_key: 'uuid-1',
			mode: 'direct'
		});
	});

	it('ignores unrelated recent_undoable_apply and shows Dismiss when Try-5 status query errors', async () => {
		const api = serve({
			'GET /api/v3/library/management/overview': overview({
				recent_undoable_apply: {
					job_id: 'other-run-99',
					mode: 'apply',
					operation_row_revision: 4,
					profile_name: 'Standard',
					succeeded_count: 20,
					undo_available_count: 20,
					completed_at: 100
				}
			})
		});
		const first = await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });
		await expect.element(page.getByRole('button', { name: 'Try it on 5 albums' })).toBeVisible();
		await expect.element(page.getByText(/Check them in your player/)).not.toBeInTheDocument();
		first.unmount();

		api.use({
			'GET /api/v3/library/management/operations/{job_id}': apiError(500, 'INTERNAL', 'Down')
		});
		sessionStorage.setItem('dn:mgmt:try-five', JSON.stringify({ jobId: 'job-err', count: 5 }));
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });
		await expect.element(page.getByText(/Could not check the sample run status/)).toBeVisible();
		await page.getByRole('button', { name: 'Dismiss' }).click();
		await expect
			.element(page.getByText(/Could not check the sample run status/))
			.not.toBeInTheDocument();
	});

	it("shows the last run's blocked, failed and deferred albums in one bar with their actions", async () => {
		const onpreviewchange = vi.fn();
		const api = serve({
			'GET /api/v3/library/management/overview': overview({
				last_direct_run: lastRun({
					written_albums: 180,
					organized_albums: 4,
					failed_albums: 2,
					blocked_albums: 4,
					deferred_albums: 12
				})
			})
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange });

		await expect.element(page.getByText('Last run organized 184 albums.')).toBeVisible();
		await expect.element(page.getByText('4 blocked', { exact: true })).toBeVisible();
		await expect.element(page.getByText('2 failed', { exact: true })).toBeVisible();
		await expect.element(page.getByText('12 finish later', { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'View run' }))
			.toHaveAttribute('href', expect.stringContaining('/library/management/operations/run-1'));

		await page.getByRole('button', { name: 'Re-plan failed' }).click();
		const replanFailedRoute =
			'POST /api/v3/library/management/jobs/{job_id}/replan-failed' as const;
		await expect.poll(() => api.calls(replanFailedRoute).length).toBe(1);
		expect(api.calls(replanFailedRoute)[0]?.params).toEqual({ job_id: 'run-1' });
		expect(api.calls(replanFailedRoute)[0]?.body).toEqual({ idempotency_key: 'uuid-1' });

		await page.getByRole('button', { name: 'Review blocked' }).click();
		const replanBlockedRoute =
			'POST /api/v3/library/management/operations/{job_id}/replan-blocked' as const;
		await expect.poll(() => api.calls(replanBlockedRoute).length).toBe(1);
		expect(api.calls(replanBlockedRoute)[0]?.params).toEqual({ job_id: 'run-1' });
		expect(api.calls(replanBlockedRoute)[0]?.body).toEqual({ idempotency_key: 'uuid-1' });
		expect(readLibraryManagementPreviewToken('replan-1')).toBe('tok-r');
		expect(onpreviewchange).toHaveBeenLastCalledWith('replan-1');
		expect(h.workspace.initialBucket).toBe('needs_call');

		await page.getByRole('button', { name: 'Dismiss' }).click();
		await expect.element(page.getByText('Last run organized 184 albums.')).not.toBeInTheDocument();
	});

	it('opens a parked run on its blocked albums as it is, or reviews again when it went out of date', async () => {
		const onpreviewchange = vi.fn();
		const api = serve({
			'GET /api/v3/library/management/overview': overview({
				last_direct_run: lastRun({ state: 'ready', phase: 'ready', blocked_albums: 4 })
			})
		});
		const parked = await renderWithQuery(OrganizeTab, { onpreviewchange });

		await expect
			.element(page.getByText('Nothing was organized. 4 albums are blocked.'))
			.toBeVisible();
		await expect.element(page.getByRole('link', { name: 'View run' })).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Review blocked' }).click();
		expect(
			api.calls('POST /api/v3/library/management/operations/{job_id}/replan-blocked')
		).toHaveLength(0);
		expect(onpreviewchange).toHaveBeenLastCalledWith('run-1');
		expect(h.workspace.initialBucket).toBe('needs_call');
		parked.unmount();

		api.use({
			'GET /api/v3/library/management/overview': overview({
				last_direct_run: lastRun({ state: 'ready', phase: 'ready', stale: true })
			})
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange });
		await expect
			.element(page.getByText('Nothing was organized: the plan went out of date.'))
			.toBeVisible();
		await page.getByRole('button', { name: 'Review changes', exact: true }).click();
		await expect.poll(() => api.calls('POST /api/v3/library/management/previews').length).toBe(1);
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
			serve({
				'GET /api/v3/library/management/overview': overview({ last_direct_run: lastRun(run) })
			});
			await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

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
		const onpreviewchange = vi.fn();
		serve({
			'GET /api/v3/library/management/operations/{job_id}': {
				job_id: 'job-try-5',
				state: 'ready',
				operation_row_revision: 4,
				succeeded_count: 0,
				failed_count: 0,
				undo_available_count: 0,
				summary: { bundle_count: 5, needs_call_bundle_count: 5 }
			} as unknown as OpData,
			'GET /api/v3/library/management/overview': overview({
				last_direct_run: lastRun({
					job_id: 'job-try-5',
					state: 'ready',
					phase: 'ready',
					blocked_albums: 5
				})
			})
		});
		sessionStorage.setItem('dn:mgmt:try-five', JSON.stringify({ jobId: 'job-try-5', count: 5 }));
		await renderWithQuery(OrganizeTab, { onpreviewchange });

		await expect
			.element(page.getByText('None of the 5 could be organized. 5 are blocked.'))
			.toBeVisible();
		await expect.element(page.getByText('Organizing 5 albums...')).not.toBeInTheDocument();
		await expect.element(page.getByText(/^Nothing was organized/)).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: /Organize the other/ }))
			.not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Review blocked' }).click();
		expect(onpreviewchange).toHaveBeenLastCalledWith('job-try-5');
		expect(h.workspace.initialBucket).toBe('needs_call');

		await page.getByRole('button', { name: 'Dismiss' }).click();
		await expect.element(page.getByText(/could be organized/)).not.toBeInTheDocument();
		await expect.element(page.getByText(/^Nothing was organized/)).not.toBeInTheDocument();
	});

	it('disables Undo while Try-5 is still running', async () => {
		serve({
			'GET /api/v3/library/management/operations/{job_id}': {
				job_id: 'job-try-5',
				state: 'running',
				operation_row_revision: 4,
				succeeded_count: 0,
				summary: { bundle_count: 5 }
			} as unknown as OpData
		});
		sessionStorage.setItem('dn:mgmt:try-five', JSON.stringify({ jobId: 'job-try-5', count: 5 }));

		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });
		await expect.element(page.getByText('Organizing 5 albums...')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Undo', exact: true })).toBeDisabled();
	});

	it('falls back to overview roots when policy roots have not loaded yet', async () => {
		const gate = Promise.withResolvers<PolicyData>();
		const api = serve({ 'GET /api/v3/settings/library': () => gate.promise });
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

		await page.getByRole('button', { name: 'Organize 12 albums' }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Organize 12 albums' }).click();
		const organizeRoute = 'POST /api/v3/library/management/organize' as const;
		await expect.poll(() => api.calls(organizeRoute).length).toBe(1);
		expect(api.calls(organizeRoute)[0]?.body).toEqual({
			selection: { kind: 'roots', ids: ['root-1'] },
			profile_id: null,
			limit: null,
			idempotency_key: 'uuid-1'
		});
		gate.resolve(policy());
	});

	it('confirms Organize all without a typed CONFIRM phrase', async () => {
		const api = serve();
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

		await page.getByRole('button', { name: 'Organize 12 albums' }).click();
		await expect.element(page.getByRole('heading', { name: 'Organize 12 albums?' })).toBeVisible();
		await expect.element(page.getByRole('textbox')).not.toBeInTheDocument();

		await page.getByRole('dialog').getByRole('button', { name: 'Organize 12 albums' }).click();
		const organizeRoute = 'POST /api/v3/library/management/organize' as const;
		await expect.poll(() => api.calls(organizeRoute).length).toBe(1);
		expect(api.calls(organizeRoute)[0]?.body).toEqual({
			selection: { kind: 'roots', ids: ['root-1'] },
			profile_id: null,
			limit: null,
			idempotency_key: 'uuid-1'
		});
	});

	it('lists only the kinds of change the rule set has switched on in the Organize confirm', async () => {
		serve();
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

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
		const onpreviewchange = vi.fn();
		const api = serve();
		await renderWithQuery(OrganizeTab, { onpreviewchange });

		await page.getByRole('button', { name: 'Review changes first' }).click();
		const previewRoute = 'POST /api/v3/library/management/previews' as const;
		await expect.poll(() => api.calls(previewRoute).length).toBe(1);
		expect(api.calls(previewRoute)[0]?.body).toEqual({
			selection: { kind: 'roots', ids: ['root-1'] },
			profile_id: null,
			expected_settings_revision: 'set-1',
			expected_policy_revision: 'pol-1',
			include_organized: false,
			fetch_online: false,
			stale_rules_only: false,
			idempotency_key: 'uuid-1'
		});
		expect(readLibraryManagementPreviewToken('prev-1')).toBe('tok-1');
		expect(onpreviewchange).toHaveBeenCalledWith('prev-1');
	});

	it('scopes Review updates to stale_rules_only', async () => {
		const api = serve();
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

		await page.getByRole('button', { name: 'Review updates' }).click();
		const previewRoute = 'POST /api/v3/library/management/previews' as const;
		await expect.poll(() => api.calls(previewRoute).length).toBe(1);
		expect(api.calls(previewRoute)[0]?.body).toEqual({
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
		serve({
			'GET /api/v3/library/management/previews/{job_id}': {
				job_id: 'prev-1',
				state: 'ready',
				ready_for_confirmation: true,
				summary: {
					ready_bundle_count: 0,
					needs_call_bundle_count: 1,
					organized_bundle_count: 2,
					deferred_no_change_bundle_count: 1
				}
			} as unknown as RouteData<'GET /api/v3/library/management/previews/{job_id}'>
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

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
		serve({
			'GET /api/v3/library/management/previews/{job_id}': {
				job_id: 'prev-1',
				ready_for_confirmation: false,
				...plan
			} as unknown as RouteData<'GET /api/v3/library/management/previews/{job_id}'>
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

		await page.getByRole('button', { name: 'Review updates', exact: true }).click();
		await expect.element(page.getByText(message)).toBeVisible();
		await expect.element(page.getByText(/^Checking/)).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'Review updates', exact: true }))
			.toBeVisible();
	});

	it('sums up a manual single folder in the setup band and links each half into Rules', async () => {
		serve();
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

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
		serve({
			'GET /api/v3/settings/library-management': settings({
				root_assignments: [
					{
						root_id: 'root-1',
						profile_id: 'prof-1',
						enabled: true,
						automatic_acquisitions: true,
						automatic_drop_imports: true,
						automatic_scan_discovered: false
					}
				]
			})
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

		await expect.element(page.getByText('On', { exact: true })).toBeVisible();
		await expect.element(page.getByTitle('Downloads, imports')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Automatic organizing rules' }))
			.toHaveAttribute('href', expect.stringContaining('#rules-automatic'));
	});

	it("runs mixed folders on each folder's own rule set unless one is chosen", async () => {
		await page.viewport(1280, 800);
		const api = serve({
			'GET /api/v3/settings/library-management': settings({
				profiles: [standardProfile, tagsOnlyProfile],
				root_assignments: [
					{
						root_id: 'root-1',
						profile_id: 'prof-1',
						enabled: true,
						automatic_acquisitions: true,
						automatic_drop_imports: false,
						automatic_scan_discovered: false
					},
					{ root_id: 'root-2', profile_id: 'prof-2', enabled: true }
				]
			}),
			'GET /api/v3/settings/library': policy([
				{ id: 'root-1', label: 'Main', path: '/music' },
				{ id: 'root-2', label: 'Classical', path: '/classical' }
			])
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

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

		const organizeRoute = 'POST /api/v3/library/management/organize' as const;
		await expect.poll(() => api.calls(organizeRoute).length).toBe(1);
		expect(api.calls(organizeRoute)[0]?.body).toMatchObject({
			selection: { kind: 'roots', ids: ['root-1', 'root-2'] },
			profile_id: null
		});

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
		const api = serve({
			'GET /api/v3/settings/library-management': settings({
				root_assignments: [
					{ root_id: 'root-1', profile_id: 'prof-1', enabled: true },
					{ root_id: 'root-2', profile_id: 'prof-1', enabled: false }
				]
			}),
			'GET /api/v3/settings/library': policy([
				{ id: 'root-1', label: 'Main', path: '/music' },
				{ id: 'root-2', label: 'Classical', path: '/classical' }
			])
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

		await expect.element(page.getByText('Main: Standard · Classical: left alone')).toBeVisible();
		await page.getByRole('button', { name: 'Review changes first' }).click();
		const previewRoute = 'POST /api/v3/library/management/previews' as const;
		await expect.poll(() => api.calls(previewRoute).length).toBe(1);
		expect(api.calls(previewRoute)[0]?.body).toMatchObject({
			selection: { kind: 'roots', ids: ['root-1'] }
		});

		await page.getByRole('button', { name: /Change/ }).click();
		await expect
			.element(page.getByRole('option', { name: 'Classical (left alone)' }))
			.toBeDisabled();
	});

	it('holds the run buttons while every folder is left alone', async () => {
		serve({
			'GET /api/v3/settings/library-management': settings({
				root_assignments: [{ root_id: 'root-1', profile_id: 'prof-1', enabled: false }]
			})
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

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
		serve();
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

		await expect
			.element(page.getByRole('link', { name: '3 Need your call' }))
			.toHaveAttribute('href', '#organize-needs-call');
		expect(document.getElementById('organize-needs-call')).not.toBeNull();
	});

	it("lists the change kinds a folder's own overrides add, but not under a chosen rule set", async () => {
		serve({
			'GET /api/v3/settings/library-management': settings({
				profiles: [standardProfile, tagsOnlyProfile],
				root_assignments: [
					{
						root_id: 'root-1',
						profile_id: 'prof-2',
						enabled: true,
						overrides: { external_artwork_enabled: true }
					}
				]
			})
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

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
		serve({
			'GET /api/v3/settings/library': policy([]),
			'GET /api/v3/library/management/overview': overview({ roots: [] }),
			'GET /api/v3/settings/library-management': settings({ root_assignments: [] })
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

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
		let attempts = 0;
		const api = serve({
			'GET /api/v3/settings/library-management': () => {
				attempts += 1;
				return attempts === 1 ? apiError(500, 'INTERNAL', 'Down') : settings();
			}
		});
		await renderWithQuery(OrganizeTab, { onpreviewchange: vi.fn() });

		await expect.element(page.getByText('Could not load folder setup.')).toBeVisible();
		await page.getByRole('button', { name: 'Retry' }).click();
		await expect.poll(() => api.calls('GET /api/v3/settings/library-management').length).toBe(2);
	});
});
