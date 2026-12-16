import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import SettingsLibrary from './SettingsLibrary.svelte';

type Library = RouteData<'GET /api/v3/settings/library'>;
type Impact = RouteData<'POST /api/v3/settings/library/policy-impact'>;

const LOADING = () => new Promise<never>(() => {});

function library(overrides: Partial<Library> = {}): Library {
	return {
		library_roots: [
			{ id: 'root-1', path: '/music/archive', label: 'Archive', policy: 'automatic', rules: [] }
		],
		staging_path: '/staging',
		naming_script: '{albumartist}/{album}/{track} {title}.{ext}',
		naming_example: 'Radiohead/OK Computer/2 Paranoid Android.flac',
		acoustid_api_key: '••••',
		acoustid_user_key: '••••',
		enabled: true,
		import_write_tags: true,
		import_embed_artwork: false,
		import_external_cover: false,
		import_move_sidecars: true,
		policy_revision: 'policy-1',
		pending_policy_revision: null,
		reconciliation_required: false,
		reconciliation_state: 'applied',
		affected_scope_ids: [],
		actions_applied: [],
		warnings: [],
		...overrides
	};
}

function impact(overrides: Partial<Impact> = {}): Impact {
	return {
		current_policy_revision: 'policy-1',
		proposed_policy_revision: 'policy-2',
		stale: false,
		reconciliation_required: false,
		affected_scope_ids: [],
		indexed_file_count: null,
		on_disk_file_count: null,
		content_will_become_unavailable: false,
		queued_work_will_be_cancelled: false,
		warnings: [],
		...overrides
	};
}

// Everything the page reads; a test overrides what it is about.
function routes(saved: Library = library()): FakeRoutes {
	return {
		'GET /api/v3/settings/library': saved,
		'GET /api/v3/library/stats': LOADING,
		'GET /api/v3/settings/library/schedule': {
			scan_frequency: '24hr',
			daily_scan_time: '03:00',
			server_timezone: 'UTC'
		},
		'GET /api/v3/settings/library/watcher': {
			enabled: true,
			poll_interval_seconds: 300,
			batch_window_seconds: 60
		},
		'GET /api/v3/settings/library/import-folder': { path: '/import' },
		'GET /api/v3/settings/library/import-folder/status': {
			state: 'watching',
			overlap: null,
			overlap_path: null,
			waiting: 0
		},
		'GET /api/v3/settings/download-clients/policy': LOADING,
		'GET /api/v3/settings/library/sound-analysis': {
			sound_analysis_enabled: false,
			sound_analysis_paused: false
		},
		'GET /api/v3/settings/library/sound-analysis/status': LOADING,
		'GET /api/v3/settings/library/removed-roots': {
			policy_revision: 'policy-1',
			removed_roots: []
		},
		'GET /api/v3/settings/library/restorable-roots': {
			policy_revision: 'policy-1',
			restorable_roots: []
		},
		'GET /api/v3/settings/library/policy-tree': {
			policy_revision: 'policy-1',
			warnings: [],
			roots: [
				{
					id: 'root-1',
					kind: 'root',
					label: 'Archive',
					path: '/music/archive',
					policy: 'automatic',
					available: true,
					indexed_file_count: 80,
					on_disk_file_count: null,
					children: []
				}
			]
		},
		'GET /api/v3/settings/library-management': LOADING,
		'GET /api/v3/settings/library-management/activation-health': LOADING
	};
}

const row = (name: string) => page.getByRole('button', { name, exact: true });
const save = () => page.getByRole('button', { name: 'Save', exact: true });

beforeEach(() => {
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'Ada',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'Ada'
		})
	);
});

afterEach(() => authStore.clear());

describe('Settings > Library', () => {
	it('saves every changed row with one Save, and a refused row stays open with its edit', async () => {
		const api = fakeApi({
			...routes(),
			'POST /api/v3/settings/library/policy-impact': impact(),
			'PUT /api/v3/settings/library': ({ body }) =>
				library((body as { settings: Partial<Library> }).settings),
			'PUT /api/v3/settings/library/watcher': ({ body }) =>
				body as RouteData<'GET /api/v3/settings/library/watcher'>,
			'PUT /api/v3/settings/library/import-folder': apiError(
				400,
				'INVALID_INPUT',
				'Folder: must be an absolute path',
				{ field: 'path', reason: 'must be an absolute path' }
			)
		});
		await renderWithQuery(SettingsLibrary, {});

		await row('On import').click();
		await page.getByRole('checkbox', { name: 'Write tags' }).click();
		await row('On import').click();
		await row('Scanning').click();
		await page.getByRole('checkbox', { name: 'Watch folders for changes' }).click();
		await row('Scanning').click();
		await row('Import folder').click();
		await page.getByLabelText('Folder', { exact: true }).fill('relative/folder');
		await row('Import folder').click();
		await expect
			.element(page.getByText('Unsaved: Scanning, On import, Import folder'))
			.toBeVisible();

		await save().click();

		// nothing it affects, so no question: the preview's revision goes with the save
		await expect
			.element(page.getByText('Import folder: must be an absolute path', { exact: true }))
			.toBeVisible();
		expect(api.calls('PUT /api/v3/settings/library').map((call) => call.body)).toEqual([
			{
				settings: expect.objectContaining({ import_write_tags: false }),
				expected_policy_revision: 'policy-1'
			}
		]);
		expect(api.calls('PUT /api/v3/settings/library/watcher').map((call) => call.body)).toEqual([
			{ enabled: false, poll_interval_seconds: 300, batch_window_seconds: 60 }
		]);
		const folder = page.getByLabelText('Folder', { exact: true });
		await expect.element(row('Import folder')).toHaveAttribute('aria-expanded', 'true');
		await expect.element(folder).toHaveValue('relative/folder');
		await expect.element(folder).toHaveFocus();
		await expect.element(save()).toBeEnabled();
		await expect.element(page.getByText(/^Unsaved:/)).not.toBeInTheDocument();
	});

	it('asks before a save that affects folders, and Cancel saves nothing on the page', async () => {
		const api = fakeApi({
			...routes(),
			'POST /api/v3/settings/library/policy-impact': impact({
				reconciliation_required: true,
				affected_scope_ids: ['root-1'],
				indexed_file_count: 80,
				on_disk_file_count: 100,
				content_will_become_unavailable: true
			}),
			'PUT /api/v3/settings/library': ({ body }) =>
				library({
					...(body as { settings: Partial<Library> }).settings,
					policy_revision: 'policy-2',
					pending_policy_revision: 'policy-2',
					reconciliation_required: true,
					reconciliation_state: 'awaiting_reconciliation',
					affected_scope_ids: ['root-1']
				}),
			'PUT /api/v3/settings/library/watcher': ({ body }) =>
				body as RouteData<'GET /api/v3/settings/library/watcher'>
		});
		await renderWithQuery(SettingsLibrary, {});
		await expect.element(row('Folders')).toBeVisible();
		await expect.element(save()).not.toBeInTheDocument();

		await row('Folders').click();
		await page.getByRole('combobox').first().selectOptions('excluded');
		await row('Scanning').click();
		await page.getByRole('checkbox', { name: 'Watch folders for changes' }).click();
		await save().click();

		await expect
			.element(page.getByRole('heading', { name: 'Save library policy changes?' }))
			.toHaveFocus();
		await expect.element(page.getByText(/Some music will become unavailable/)).toBeVisible();
		await expect.element(page.getByText('Saving does not start a scan.')).toBeVisible();
		await page.getByRole('button', { name: 'Cancel' }).click();
		expect(api.calls('PUT /api/v3/settings/library')).toEqual([]);
		expect(api.calls('PUT /api/v3/settings/library/watcher')).toEqual([]);
		await expect.element(page.getByText('Unsaved: Folders, Scanning')).toBeVisible();

		await save().click();
		await page.getByRole('button', { name: 'Save policies' }).click();
		await expect.element(page.getByText('Changes waiting to be applied').first()).toBeVisible();
		expect(api.calls('PUT /api/v3/settings/library')).toHaveLength(1);
		expect(api.calls('PUT /api/v3/settings/library/watcher')).toHaveLength(1);
		expect(api.calls('POST /api/v3/library/scan/runs')).toEqual([]);
	});

	it('keeps a stale preview from saving and says why', async () => {
		const api = fakeApi({
			...routes(),
			'POST /api/v3/settings/library/policy-impact': impact({ stale: true })
		});
		await renderWithQuery(SettingsLibrary, {});
		await row('On import').click();
		await page.getByRole('checkbox', { name: 'Write tags' }).click();
		await save().click();
		await expect
			.element(
				page.getByText('On import: Library settings changed. Reload this page before saving.')
			)
			.toBeVisible();
		expect(api.calls('PUT /api/v3/settings/library')).toEqual([]);
	});

	it('previews and explicitly starts reconciliation with the saved revision', async () => {
		const api = fakeApi({
			...routes(
				library({
					policy_revision: 'policy-2',
					pending_policy_revision: 'policy-2',
					reconciliation_required: true,
					reconciliation_state: 'awaiting_reconciliation',
					affected_scope_ids: ['root-1']
				})
			),
			'POST /api/v3/settings/library/policy-apply-preview': {
				policy_revision: 'policy-2',
				scope_ids: ['root-1'],
				estimated_file_count: 80,
				content_will_become_unavailable: true,
				queued_work_was_cancelled_on_save: false
			},
			'POST /api/v3/library/scan/runs': {
				run_id: 'run-1',
				row_revision: 1,
				state: 'queued',
				disposition: 'queued',
				queued_reason: null,
				conflicting_kind: null
			}
		});
		await renderWithQuery(SettingsLibrary, {});
		// what waits on the person shows on the folded row
		await expect.element(page.getByText('Changes waiting to be applied')).toBeVisible();
		await row('Folders').click();
		await page.getByRole('button', { name: 'Apply changes...' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Apply policy changes?' }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Apply policy changes' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/library/scan/runs').map((call) => call.body))
			.toEqual([
				{ kind: 'policy_reconcile', scope_ids: ['root-1'], expected_policy_revision: 'policy-2' }
			]);
	});

	it('offers to restore removed folders and keeps their original identities', async () => {
		const api = fakeApi({
			...routes(library({ library_roots: [] })),
			'GET /api/v3/settings/library/restorable-roots': {
				policy_revision: 'policy-1',
				restorable_roots: [{ root_id: 'root-old', path: '/music', indexed_file_count: 2 }]
			},
			'POST /api/v3/settings/library/restore-roots': library({
				policy_revision: 'policy-2',
				library_roots: [
					{ id: 'root-old', path: '/music', label: 'Music', policy: 'automatic', rules: [] }
				]
			})
		});
		await renderWithQuery(SettingsLibrary, {});
		await expect.element(page.getByText('A removed folder is still in the catalog')).toBeVisible();
		await expect.element(page.getByText('Needs you')).toBeVisible();
		await row('Folders').click();
		await page.getByRole('button', { name: 'Restore folders...' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Restore removed folders' }))
			.toBeVisible();
		await expect
			.element(page.getByRole('textbox', { name: 'Path for root-old' }))
			.toHaveValue('/music');
		await page.getByRole('button', { name: 'Restore folder', exact: true }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/settings/library/restore-roots').map((c) => c.body))
			.toEqual([{ expected_policy_revision: 'policy-1', paths: { 'root-old': '/music' } }]);
		await expect.element(page.getByRole('heading', { name: 'Music' })).toBeVisible();
	});

	it('lists each removed folder once and drops its catalog tracks after confirmation', async () => {
		const api = fakeApi({
			...routes(),
			'GET /api/v3/settings/library/restorable-roots': {
				policy_revision: 'policy-9',
				restorable_roots: [
					{ root_id: 'root-standalone', path: '/music/old', indexed_file_count: 5 }
				]
			},
			'GET /api/v3/settings/library/removed-roots': {
				policy_revision: 'policy-9',
				removed_roots: [
					{
						root_id: 'root-overlap',
						path: '/music/archive/sub',
						indexed_track_count: 12,
						restorable: false,
						overlapping_root_label: 'Archive'
					},
					{
						root_id: 'root-standalone',
						path: '/music/old',
						indexed_track_count: 5,
						restorable: true,
						overlapping_root_label: null
					}
				]
			},
			'POST /api/v3/settings/library/removed-roots/drop-tracks': {
				root_id: 'root-overlap',
				marked_missing_count: 12,
				policy_revision: 'policy-10'
			}
		});
		await renderWithQuery(SettingsLibrary, {});
		await expect
			.element(page.getByText('2 removed folders are still in the catalog'))
			.toBeVisible();
		await row('Folders').click();
		await expect.element(page.getByText('/music/archive/sub')).toBeVisible();
		await expect.element(page.getByText('Overlaps "Archive"')).toBeVisible();
		await expect.element(page.getByText('Folder on disk')).toBeVisible();
		expect(page.getByText('/music/old').elements()).toHaveLength(1);
		expect(page.getByRole('button', { name: 'Restore folders...' }).elements()).toHaveLength(1);
		expect(page.getByRole('button', { name: 'Drop tracks...' }).elements()).toHaveLength(2);

		await page.getByRole('button', { name: 'Drop tracks...' }).first().click();
		await expect
			.element(page.getByRole('heading', { name: 'Drop catalog tracks for /music/archive/sub?' }))
			.toBeVisible();
		await expect.element(page.getByText(/12 indexed tracks/)).toBeVisible();
		await expect.element(page.getByText(/Your folder "Archive" is not affected/)).toBeVisible();
		await page.getByRole('button', { name: 'Drop catalog tracks' }).click();
		await expect
			.poll(() =>
				api.calls('POST /api/v3/settings/library/removed-roots/drop-tracks').map((c) => c.body)
			)
			.toEqual([{ root_id: 'root-overlap', expected_policy_revision: 'policy-9' }]);
	});

	it('says on folded rows what needs the person and what is running', async () => {
		fakeApi({
			...routes(library({ reconciliation_required: true })),
			'GET /api/v3/settings/library/sound-analysis': {
				sound_analysis_enabled: true,
				sound_analysis_paused: false
			},
			'GET /api/v3/settings/library/sound-analysis/status': {
				state: 'waiting',
				waiting_for: 'scan',
				tracks: 2128,
				analysed: 1240,
				to_go: 876,
				not_analysed: 12,
				library_seconds: 22_557,
				seconds_left: 10_800,
				last_not_analysed: null,
				model: 'MSD_musicnn',
				analysis_version: 1
			}
		});
		const view = await renderWithQuery(SettingsLibrary, {});
		await expect.element(page.getByText('Changes waiting to be applied')).toBeVisible();
		await expect.element(page.getByText('Needs you')).toBeVisible();
		await expect
			.element(page.getByText('Waiting for the scan to finish. Carries on by itself.'))
			.toBeVisible();
		await expect.element(page.getByText('Waiting', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Watching', { exact: true })).toBeVisible();
		await view.unmount();

		fakeApi(routes());
		await renderWithQuery(SettingsLibrary, {});
		await expect.element(page.getByText('1 folder', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Needs you')).not.toBeInTheDocument();
	});
});
