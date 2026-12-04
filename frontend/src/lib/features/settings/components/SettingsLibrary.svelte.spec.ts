import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

const baseSettings = {
	library_roots: [
		{
			id: 'root-1',
			path: '/music/archive',
			label: 'Archive',
			policy: 'automatic',
			rules: []
		}
	],
	staging_path: '/staging',
	naming_script: '{albumartist}/{album}/{track} {title}.{ext}',
	acoustid_api_key: '••••',
	acoustid_user_key: '••••',
	enabled: true,
	policy_revision: 'policy-1',
	reconciliation_required: false,
	reconciliation_state: 'applied',
	pending_policy_revision: null,
	affected_scope_ids: [],
	actions_applied: [],
	warnings: [],
	naming_example: 'Radiohead/OK Computer/2 Paranoid Android.flac'
};

const h = vi.hoisted(() => ({
	settings: { data: {}, isLoading: false, isError: false } as Record<string, unknown>,
	restorable: { data: {} } as Record<string, unknown>,
	removedRoots: { data: {} } as Record<string, unknown>,
	impactResult: {
		current_policy_revision: 'policy-1',
		proposed_policy_revision: 'policy-2',
		stale: false,
		reconciliation_required: true,
		affected_scope_ids: ['root-1'],
		indexed_file_count: 80,
		on_disk_file_count: 100,
		content_will_become_unavailable: true,
		queued_work_will_be_cancelled: false,
		warnings: []
	} as Record<string, unknown>,
	impact: vi.fn(),
	impactError: null as unknown,
	save: vi.fn(),
	restore: vi.fn(),
	dropRemovedTracks: vi.fn(),
	applyPreview: vi.fn(),
	requestRun: vi.fn(),
	toast: vi.fn(),
	isAdmin: true
}));

vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: {
		get isAdmin() {
			return h.isAdmin;
		}
	},
	LAST_USER_ID_KEY: 'msr:last_user_id'
}));
vi.mock('$lib/stores/toast', () => ({ toastStore: { show: h.toast } }));
vi.mock('$lib/features/library-management/queries/LibraryPolicyQueries.svelte', () => ({
	getTargetLibrarySettingsQuery: () => h.settings,
	getLibraryRestorableRootsQuery: () => h.restorable,
	getRemovedLibraryRootsQuery: () => h.removedRoots,
	getLibraryPolicyTreeQuery: () => ({
		data: {
			roots: [
				{
					id: 'root-1',
					label: 'Archive',
					path: '/music/archive',
					policy: 'automatic',
					available: false,
					indexed_file_count: 80,
					on_disk_file_count: null,
					children: []
				}
			]
		}
	})
}));
vi.mock('$lib/features/library-management/queries/LibraryPolicyMutations.svelte', () => ({
	createPreviewLibraryPolicyImpactMutation: () => ({
		mutateAsync: h.impact,
		get data() {
			return h.impactResult;
		},
		get isError() {
			return h.impactError != null;
		},
		get error() {
			return h.impactError;
		},
		isPending: false
	}),
	createSaveTargetLibrarySettingsMutation: () => ({ mutateAsync: h.save, isPending: false }),
	createRestoreLibraryRootsMutation: () => ({ mutateAsync: h.restore, isPending: false }),
	createDropRemovedRootTracksMutation: () => ({
		mutateAsync: h.dropRemovedTracks,
		isPending: false
	}),
	createPreviewLibraryPolicyApplyMutation: () => ({
		mutateAsync: h.applyPreview,
		data: {
			policy_revision: 'policy-2',
			scope_ids: ['root-1'],
			estimated_file_count: 80,
			content_will_become_unavailable: true,
			queued_work_was_cancelled_on_save: false
		},
		isPending: false
	})
}));
vi.mock('$lib/features/library-management/queries/LibraryManagementQueries.svelte', () => ({
	getScriptPreviewQuery: () => ({
		data: {
			fault: null,
			samples: [
				{
					sample: 'one_disc',
					path: 'Radiohead/OK Computer/2 Paranoid Android.flac',
					empty_name_parts: null,
					fault: null,
					tags: [],
					values: {}
				}
			]
		},
		isFetching: false,
		isPlaceholderData: false
	})
}));
vi.mock('$lib/features/library-management/queries/LibraryOperationMutations.svelte', () => ({
	createRequestLibraryRunMutation: () => ({ mutateAsync: h.requestRun, isPending: false })
}));
vi.mock('$lib/features/library/queries/LibraryQueries.svelte', () => ({
	getLibraryStatsQuery: () => ({ data: { total_size_bytes: 0 } }),
	getLibraryScanScheduleQuery: () => ({
		data: { scan_frequency: 'manual', daily_scan_time: '03:00' },
		isLoading: false,
		isError: false
	})
}));
vi.mock('$lib/features/library/queries/LibraryMutations.svelte', () => ({
	createSaveLibraryScanScheduleMutation: () => ({ mutateAsync: vi.fn(), isPending: false })
}));
vi.mock('$lib/features/downloads/queries/DownloadClientsQueries.svelte', () => ({
	getDownloadPolicyQuery: () => ({ data: { max_library_size_gb: 0 } }),
	createSaveDownloadPolicyMutation: () => ({ mutateAsync: vi.fn(), isPending: false })
}));
vi.mock('$lib/features/settings/queries/SectionSettingsQueries.svelte', async (importOriginal) => ({
	...(await importOriginal<
		typeof import('$lib/features/settings/queries/SectionSettingsQueries.svelte')
	>()),
	getLibraryWatcherSettingsQuery: () => ({
		data: { enabled: true, poll_interval_seconds: 300, batch_window_seconds: 60 },
		isPending: false,
		isError: false
	}),
	createSaveLibraryWatcherSettingsMutation: () => ({ mutateAsync: vi.fn(), isPending: false }),
	getImportFolderSettingsQuery: () => ({ data: { path: '' }, isPending: false, isError: false }),
	createSaveImportFolderSettingsMutation: () => ({ mutateAsync: vi.fn(), isPending: false }),
	getImportFolderStatusQuery: () => ({
		data: { state: 'off', overlap: null, overlap_path: null, waiting: 0 }
	}),
	getSoundAnalysisSettingsQuery: () => ({
		data: { sound_analysis_enabled: false, sound_analysis_paused: false },
		isPending: false,
		isError: false
	}),
	createSaveSoundAnalysisSettingsMutation: () => ({ mutateAsync: vi.fn(), isPending: false }),
	getSoundAnalysisStatusQuery: () => ({ data: undefined }),
	getAdvancedSettingsQuery: () => ({
		data: { prefer_local_cover_art: true },
		isPending: false,
		isError: false
	}),
	createSaveAdvancedSettingsMutation: () => ({ mutateAsync: vi.fn(), isPending: false })
}));
vi.mock('$lib/features/settings/queries/LyricsSettingsQueries.svelte', () => ({
	getLyricsSettingsQuery: () => ({ data: { enabled: true }, isPending: false, isError: false }),
	createSaveLyricsSettingsMutation: () => ({ mutateAsync: vi.fn(), isPending: false })
}));
import SettingsLibrary from './SettingsLibrary.svelte';

beforeEach(() => {
	vi.clearAllMocks();
	h.isAdmin = true;
	h.settings = { data: structuredClone(baseSettings), isLoading: false, isError: false };
	h.restorable = { data: { policy_revision: 'policy-1', restorable_roots: [] } };
	h.removedRoots = { data: { policy_revision: 'policy-1', removed_roots: [] } };
	h.impactResult = {
		current_policy_revision: 'policy-1',
		proposed_policy_revision: 'policy-2',
		stale: false,
		reconciliation_required: true,
		affected_scope_ids: ['root-1'],
		indexed_file_count: 80,
		on_disk_file_count: 100,
		content_will_become_unavailable: true,
		queued_work_will_be_cancelled: false,
		warnings: []
	};
	h.impact.mockResolvedValue(h.impactResult);
	h.impactError = null;
	h.save.mockResolvedValue({
		...structuredClone(baseSettings),
		policy_revision: 'policy-2',
		pending_policy_revision: 'policy-2',
		reconciliation_required: true,
		reconciliation_state: 'awaiting_reconciliation',
		affected_scope_ids: ['root-1']
	});
	h.restore.mockResolvedValue({
		...structuredClone(baseSettings),
		policy_revision: 'policy-2',
		library_roots: [
			{
				id: 'root-old',
				path: '/music',
				label: 'Music',
				policy: 'automatic',
				rules: []
			}
		]
	});
	h.dropRemovedTracks.mockResolvedValue({
		root_id: 'root-overlap',
		marked_missing_count: 12,
		policy_revision: 'policy-9'
	});
	h.applyPreview.mockResolvedValue({});
	h.requestRun.mockResolvedValue({});
});

describe('SettingsLibrary target policy UI', () => {
	it('previews consequences, saves without starting work, and leaves reconciliation explicit', async () => {
		await render(SettingsLibrary);
		await expect
			.element(page.getByText('Radiohead/OK Computer/2 Paranoid Android.flac'))
			.toBeVisible();
		await page.getByRole('combobox').first().selectOptions('excluded');
		const opener = page.getByRole('button', { name: 'Preview and save settings' });
		await opener.click();
		expect(h.impact).toHaveBeenCalledWith(
			expect.objectContaining({ expected_policy_revision: 'policy-1' })
		);
		await expect
			.element(page.getByRole('heading', { name: 'Save library policy changes?' }))
			.toHaveFocus();
		await expect.element(page.getByText(/Some music will become unavailable/)).toBeVisible();
		await expect.element(page.getByText('Saving does not start a scan.')).toBeVisible();
		await page.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(opener).toHaveFocus();
		await opener.click();
		await page.getByRole('button', { name: 'Save policies' }).click();
		expect(h.save).toHaveBeenCalled();
		expect(h.requestRun).not.toHaveBeenCalled();
		await expect.element(page.getByText('Awaiting reconciliation')).toBeVisible();
	});

	it('previews and explicitly starts reconciliation with the saved revision', async () => {
		h.settings = {
			data: {
				...structuredClone(baseSettings),
				policy_revision: 'policy-2',
				pending_policy_revision: 'policy-2',
				reconciliation_required: true,
				reconciliation_state: 'awaiting_reconciliation',
				affected_scope_ids: ['root-1']
			},
			isLoading: false,
			isError: false
		};
		await render(SettingsLibrary);
		await page.getByRole('button', { name: 'Apply changes...' }).click();
		expect(h.applyPreview).toHaveBeenCalledWith({
			scope_ids: ['root-1'],
			expected_policy_revision: 'policy-2'
		});
		await expect
			.element(page.getByRole('heading', { name: 'Apply policy changes?' }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Apply policy changes' }).click();
		expect(h.requestRun).toHaveBeenCalledWith({
			kind: 'policy_reconcile',
			scope_ids: ['root-1'],
			expected_policy_revision: 'policy-2'
		});
	});

	it('keeps a stale preview from saving or starting work', async () => {
		h.impactResult = { ...h.impactResult, stale: true };
		h.impact.mockResolvedValue(h.impactResult);
		await render(SettingsLibrary);
		await page.getByRole('combobox').first().selectOptions('excluded');
		await page.getByRole('button', { name: 'Preview and save settings' }).click();
		expect(h.save).not.toHaveBeenCalled();
		expect(h.requestRun).not.toHaveBeenCalled();
		expect(h.toast).toHaveBeenCalledWith(
			expect.objectContaining({ message: expect.stringContaining('Reload this page') })
		);
	});

	it('offers no save until the settings have loaded', async () => {
		h.settings = { data: undefined, isPending: true, isError: false };
		await render(SettingsLibrary);
		await expect
			.element(page.getByRole('button', { name: 'Preview and save settings' }))
			.not.toBeInTheDocument();
		expect(h.impact).not.toHaveBeenCalled();
		expect(h.save).not.toHaveBeenCalled();
	});

	it('offers to restore removed roots and keeps their original identities', async () => {
		h.settings = {
			data: {
				...structuredClone(baseSettings),
				library_roots: [],
				policy_revision: 'policy-1'
			},
			isLoading: false,
			isError: false
		};
		h.restorable = {
			data: {
				policy_revision: 'policy-1',
				restorable_roots: [{ root_id: 'root-old', path: '/music', indexed_file_count: 2 }]
			}
		};
		await render(SettingsLibrary);
		await expect.element(page.getByText('Removed library folders still in catalog')).toBeVisible();
		await page.getByRole('button', { name: 'Restore roots...' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Restore removed library roots' }))
			.toBeVisible();
		const pathInput = page.getByRole('textbox', { name: 'Path for root-old' });
		await expect.element(pathInput).toHaveValue('/music');
		await page.getByRole('button', { name: 'Restore root', exact: true }).click();
		expect(h.restore).toHaveBeenCalledWith({
			expected_policy_revision: 'policy-1',
			paths: { 'root-old': '/music' }
		});
		await expect.element(page.getByRole('heading', { name: 'Music' })).toBeVisible();
	});

	it('deduplicates removed and restorable roots and drops catalog tracks after confirmation', async () => {
		h.restorable = {
			data: {
				policy_revision: 'policy-9',
				restorable_roots: [
					{ root_id: 'root-standalone', path: '/music/old', indexed_file_count: 5 }
				]
			}
		};
		h.removedRoots = {
			data: {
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
			}
		};

		await render(SettingsLibrary);
		await expect.element(page.getByText('Removed library folders still in catalog')).toBeVisible();
		await expect.element(page.getByText('/music/archive/sub')).toBeVisible();
		await expect.element(page.getByText('Overlaps "Archive"')).toBeVisible();
		await expect.element(page.getByText('/music/old')).toBeVisible();
		await expect.element(page.getByText('Folder on disk')).toBeVisible();
		// Standalone root appears once (deduplicated across restorable and removed lists).
		expect(page.getByText('/music/old').elements().length).toBe(1);
		// Header offers Restore roots... once (no duplicate per-row Restore... button);
		// both removed roots offer Drop tracks...
		expect(page.getByRole('button', { name: 'Restore roots...' }).elements().length).toBe(1);
		expect(page.getByRole('button', { name: 'Restore...' }).elements().length).toBe(0);
		expect(page.getByRole('button', { name: 'Drop tracks...' }).elements().length).toBe(2);

		await page.getByRole('button', { name: 'Drop tracks...' }).first().click();
		await expect
			.element(page.getByRole('heading', { name: 'Drop catalog tracks for /music/archive/sub?' }))
			.toBeVisible();
		await expect.element(page.getByText(/12 indexed tracks/)).toBeVisible();
		await expect
			.element(page.getByText(/Your active root "Archive" is not affected/))
			.toBeVisible();
		await page.getByRole('button', { name: 'Drop catalog tracks' }).click();
		expect(h.dropRemovedTracks).toHaveBeenCalledWith({
			root_id: 'root-overlap',
			expected_policy_revision: 'policy-9'
		});
	});

	it('warns when the AcoustID application key is set without a user key and hides once both are set', async () => {
		h.settings = {
			data: {
				...structuredClone(baseSettings),
				acoustid_api_key: '••••',
				acoustid_user_key: ''
			},
			isLoading: false,
			isError: false
		};
		const screen = await render(SettingsLibrary);
		await expect.element(page.getByText(/Add your AcoustID user key/)).toBeVisible();
		await expect.element(page.getByText(/No AcoustID application key/)).not.toBeInTheDocument();
		await screen.unmount();

		h.settings = {
			data: {
				...structuredClone(baseSettings),
				acoustid_api_key: '••••',
				acoustid_user_key: '••••'
			},
			isLoading: false,
			isError: false
		};
		await render(SettingsLibrary);
		await expect.element(page.getByText(/Add your AcoustID user key/)).not.toBeInTheDocument();
		await expect.element(page.getByText(/No AcoustID application key/)).not.toBeInTheDocument();
	});
});
