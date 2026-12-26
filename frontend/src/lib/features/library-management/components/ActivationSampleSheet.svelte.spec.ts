import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
import type {
	LibraryManagementActivationConfirmRequest,
	LibraryManagementSettings,
	LibraryManagementSettingsResponse
} from '$lib/features/library-management/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import ActivationSampleSheet from './ActivationSampleSheet.svelte';

vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

const testRoots: LibraryRootSettings[] = [
	{
		id: 'root-music',
		label: 'Music',
		path: '/music',
		policy: 'automatic',
		rules: []
	},
	{
		id: 'root-flac',
		label: 'Lossless',
		path: '/flac',
		policy: 'automatic',
		rules: []
	}
];

const proposedSettings: LibraryManagementSettings = {
	schema_version: 1,
	preset_catalog_version: 3,
	default_profile_id: 'prof-1',
	profiles: [],
	naming_scripts: [],
	tagging_scripts: [],
	root_assignments: [
		{
			root_id: 'root-music',
			profile_id: null,
			overrides: null,
			enabled: true,
			automatic_acquisitions: true,
			automatic_drop_imports: true,
			automatic_scan_discovered: false,
			automatic_custom_editions: false,
			activation_profile_revision: null,
			activation_naming_policy_revision: null,
			activation_policy_revision: null,
			activation_settings_revision: null,
			activation_preview_token: null,
			activation_preview_hash: null,
			activation_confirmed_at: null,
			activation_confirmed_by: null
		}
	],
	preview_retention_hours: 24,
	undo_retention_days: 90,
	recycle_retention_days: 30,
	recycle_bin_path: '',
	external_refresh: {
		enabled: false,
		jellyfin_enabled: false,
		plex_enabled: false,
		navidrome_enabled: false
	}
};

beforeEach(() => {
	authStore.setUser({
		id: 'admin-1',
		display_name: 'Admin',
		role: 'admin',
		email: null,
		avatar_url: null,
		username: 'admin',
		username_display: 'admin',
		providers: []
	});
});

describe('ActivationSampleSheet', () => {
	it('runs 5-album preflight, hands off full folder preview in proofs without duplicates, and confirms without typed CONFIRM', async () => {
		let confirmBody: LibraryManagementActivationConfirmRequest | null = null;
		let fullPreviewCalled = false;

		fakeApi({
			'POST /api/v3/settings/library-management/activation/preflight': {
				root_id: 'root-music',
				preflight_token: 'pf-token-1',
				proposed_settings_revision: 'prop-rev-1',
				profile_revision: 'prof-rev-1',
				naming_revision: 'nam-rev-1',
				root_policy_revision: 'rpol-1',
				expires_at: Date.now() / 1000 + 600,
				total_root_albums: 120,
				waiting_unorganized_albums: 18,
				sampled_albums: [
					{
						local_album_id: 'alb-1',
						album_title: 'Mellon Collie',
						artist_name: 'The Smashing Pumpkins',
						year: 1995,
						track_count: 28,
						stratum: 'multi_disc',
						bucket: 'ready',
						risk: 'worth_a_look',
						path_change_count: 28,
						tag_change_count: 14,
						artwork_change_count: 1,
						lyrics_files_count: 0,
						sidecar_change_count: 0,
						warning_count: 0,
						blocked_count: 0,
						sample_paths: [
							{
								before_relative_path: 'unsorted/01.flac',
								after_relative_path: 'The Smashing Pumpkins/Mellon Collie/Disc 01/01.flac',
								changed: true
							}
						],
						sample_tag_changes: [],
						warnings: [],
						blockers: [],
						will_fetch_on_apply: []
					},
					{
						local_album_id: 'alb-2',
						album_title: 'Bootleg Tape',
						artist_name: 'Unknown',
						year: null,
						track_count: 6,
						stratum: 'unconfirmed',
						bucket: 'needs_call',
						risk: 'routine',
						path_change_count: 0,
						tag_change_count: 0,
						artwork_change_count: 0,
						lyrics_files_count: 0,
						sidecar_change_count: 0,
						warning_count: 0,
						blocked_count: 6,
						sample_paths: [],
						sample_tag_changes: [],
						warnings: [],
						blockers: ['Best-guess match needs confirmation'],
						will_fetch_on_apply: []
					}
				]
			},
			'POST /api/v3/settings/library-management/activation-previews': () => {
				fullPreviewCalled = true;
				return {
					job_id: 'full-job-1',
					preview_token: 'full-tok-1',
					existing: false,
					created_at: 0,
					expires_at: Date.now() / 1000 + 3600
				};
			},
			'GET /api/v3/settings/library-management/activation-previews/{job_id}': {
				job_id: 'full-job-1',
				operation_row_revision: 1,
				operation_event_revision: 1,
				catalog_revision: 1,
				mode: 'preview',
				origin: 'manual',
				phase: 'ready',
				state: 'ready',
				control_request: 'none',
				plan_cleared: false,
				profile_id: 'prof-1',
				profile_name: 'Default',
				profile_revision: 'prof-rev-1',
				settings_revision: 'set-1',
				proposed_settings_revision: 'prop-rev-1',
				fills_in_on_apply: false,
				selection: {},
				ready_for_confirmation: true,
				stale: false,
				stale_input_count: 0,
				stale_reasons: [],
				stale_sample_relative_paths: [],
				expired: false,
				expires_at: Date.now() / 1000 + 3600,
				expected_work_count: 180,
				completed_count: 180,
				succeeded_count: 0,
				failed_count: 0,
				skipped_count: 0,
				baseline_available_count: 0,
				undo_available_count: 0,
				undo_expired_count: 0,
				external_refreshes: [],
				worker_stalled: false,
				created_at: 0,
				updated_at: 0,
				summary: {
					item_count: 1190,
					bundle_count: 120,
					ready_bundle_count: 18,
					needs_call_bundle_count: 2,
					organized_bundle_count: 100,
					deferred_bundle_count: 0,
					deferred_no_change_bundle_count: 0,
					organized_album_count: 100,
					organized_file_count: 1000,
					eligible_count: 180,
					expanded_track_count: 1190,
					estimated_temporary_bytes: 0,
					warning_count: 0,
					blocked_count: 10,
					stale_count: 0,
					no_change_count: 1000,
					tag_change_count: 40,
					artwork_change_count: 2,
					path_change_count: 180,
					sidecar_change_count: 5,
					lyrics_files_count: 0,
					deferred_sources: {},
					formats: { flac: 1190 },
					metadata_snapshot_ids: [],
					reasons: {},
					roots: { 'root-music': 1190 }
				}
			},
			'POST /api/v3/settings/library-management/activation-confirmations': (req) => {
				confirmBody = req.body as LibraryManagementActivationConfirmRequest;
				const response: LibraryManagementSettingsResponse = {
					...proposedSettings,
					settings_revision: 'set-rev-2',
					managed_fields: [],
					recycle_bin_warning: null,
					settings_unreadable: false,
					organize_job_id: 'org-job-99'
				};
				return response;
			}
		});

		const onconfirmed = vi.fn();
		await renderWithQuery(ActivationSampleSheet, {
			open: true,
			proposedSettings,
			widenedRootIds: ['root-music'],
			roots: testRoots,
			expectedSettingsRevision: 'set-rev-1',
			expectedPolicyRevision: 'pol-1',
			onconfirmed
		});

		await expect.element(page.getByText('Mellon Collie', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Multi-disc')).toBeVisible();
		await expect.element(page.getByText('Best guess')).toBeVisible();
		await expect.element(page.getByText('Albums already in Music (18)').first()).toBeVisible();

		// Optional full folder preview renders plain Ready chip and disables duplicate start.
		const fullPreviewBtn = page.getByRole('button', { name: /Preview entire folder instead/ });
		await fullPreviewBtn.click();
		await expect.element(page.getByText('Full folder preview')).toBeVisible();
		await expect.element(page.getByText('Ready', { exact: true })).toBeVisible();
		await expect.element(page.getByRole('link', { name: 'Inspect full preview' })).toBeVisible();
		await expect.element(fullPreviewBtn).toBeDisabled();
		expect(fullPreviewCalled).toBe(true);

		// Confirm hands off full-folder preview in `proofs` and omits duplicate from `preflight_proofs`.
		await page.getByRole('radio', { name: /Organize them now/ }).click();
		await page.getByRole('button', { name: 'Turn on and organize 18 albums' }).click();

		expect(onconfirmed).toHaveBeenCalledTimes(1);
		expect(confirmBody).not.toBeNull();
		expect(confirmBody!.organize_existing).toBe(true);
		expect(confirmBody!.proofs).toEqual([
			{ root_id: 'root-music', job_id: 'full-job-1', preview_token: 'full-tok-1' }
		]);
		expect(confirmBody!.preflight_proofs).toEqual([]);
	});

	it('isolates per-root preflight errors with retry, keeps the waiting-albums choice in place and offers Run sample check again on confirm failure', async () => {
		let flacAttempts = 0;
		let confirmCalls = 0;

		fakeApi({
			'POST /api/v3/settings/library-management/activation/preflight': (req) => {
				const body = req.body as { root_id: string };
				if (body.root_id === 'root-flac') {
					flacAttempts += 1;
					if (flacAttempts === 1) {
						return apiError(500, 'internal', 'Disk busy');
					}
				}
				return {
					root_id: body.root_id,
					preflight_token: `pf-${body.root_id}-${flacAttempts}`,
					proposed_settings_revision: 'prop-rev-1',
					profile_revision: 'prof-rev-1',
					naming_revision: 'nam-rev-1',
					root_policy_revision: 'rpol-1',
					expires_at: Date.now() / 1000 + 600,
					total_root_albums: 10,
					waiting_unorganized_albums: body.root_id === 'root-flac' ? 3 : 0,
					sampled_albums: []
				};
			},
			'POST /api/v3/settings/library-management/activation-confirmations': () => {
				confirmCalls += 1;
				if (confirmCalls === 1) {
					return apiError(409, 'STALE_REVISION', 'Sample token expired.');
				}
				return {
					...proposedSettings,
					settings_revision: 'set-rev-2',
					managed_fields: [],
					recycle_bin_warning: null,
					settings_unreadable: false,
					organize_job_id: null
				};
			}
		});

		await renderWithQuery(ActivationSampleSheet, {
			open: true,
			proposedSettings,
			widenedRootIds: ['root-music', 'root-flac'],
			roots: testRoots,
			expectedSettingsRevision: 'set-rev-1',
			expectedPolicyRevision: 'pol-1',
			onconfirmed: vi.fn()
		});

		// Music succeeded while Lossless failed: banner identifies Lossless and confirm stays disabled.
		await expect.element(page.getByText(/Sample check failed for:/)).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Turn on automatic management' }))
			.toBeDisabled();

		// The waiting-albums choice is already on show while a folder is unchecked,
		// and a pick made then survives the retry.
		await expect
			.element(page.getByText('Albums already in these folders', { exact: true }).first())
			.toBeVisible();
		await page.getByRole('radio', { name: /Organize them now/ }).click();

		// Retry failed folder succeeds without losing Music.
		await page.getByRole('button', { name: 'Retry failed' }).click();
		await expect
			.element(page.getByText('Albums already in these folders (3)').first())
			.toBeVisible();
		await expect.element(page.getByRole('radio', { name: /Organize them now/ })).toBeChecked();
		const confirmBtn = page.getByRole('button', { name: 'Turn on and organize 3 albums' });
		await expect.element(confirmBtn).toBeEnabled();

		// First confirm fails -> inline alert exposes "Run sample check again".
		await confirmBtn.click();
		await expect.element(page.getByText('Sample token expired.')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Run sample check again' }))
			.toBeVisible();
	});

	it('asks about waiting albums before the samples, leaves them alone by default and hoists a shared warning', async () => {
		let confirmBody: LibraryManagementActivationConfirmRequest | null = null;
		const shared = 'Some files are read-only';
		const sample = (id: string, title: string, stratum: 'standard' | 'with_artwork') => ({
			local_album_id: id,
			album_title: title,
			artist_name: 'Slowdive',
			year: 1993,
			track_count: 10,
			stratum,
			bucket: 'ready' as const,
			risk: 'routine' as const,
			path_change_count: 10,
			tag_change_count: 0,
			artwork_change_count: 0,
			lyrics_files_count: 0,
			sidecar_change_count: 0,
			warning_count: 1,
			blocked_count: 0,
			sample_paths: [],
			sample_tag_changes: [],
			warnings: [shared],
			blockers: [],
			will_fetch_on_apply: []
		});
		fakeApi({
			'POST /api/v3/settings/library-management/activation/preflight': {
				root_id: 'root-music',
				preflight_token: 'pf-token-1',
				proposed_settings_revision: 'prop-rev-1',
				profile_revision: 'prof-rev-1',
				naming_revision: 'nam-rev-1',
				root_policy_revision: 'rpol-1',
				expires_at: Date.now() / 1000 + 600,
				total_root_albums: 40,
				waiting_unorganized_albums: 7,
				sampled_albums: [
					sample('alb-a', 'Souvlaki', 'standard'),
					sample('alb-b', 'Pygmalion', 'with_artwork')
				]
			},
			'POST /api/v3/settings/library-management/activation-confirmations': (req) => {
				confirmBody = req.body as LibraryManagementActivationConfirmRequest;
				return {
					...proposedSettings,
					settings_revision: 'set-rev-2',
					managed_fields: [],
					recycle_bin_warning: null,
					settings_unreadable: false,
					organize_job_id: null
				} satisfies LibraryManagementSettingsResponse;
			}
		});

		await renderWithQuery(ActivationSampleSheet, {
			open: true,
			proposedSettings,
			widenedRootIds: ['root-music'],
			roots: testRoots,
			expectedSettingsRevision: 'set-rev-1',
			expectedPolicyRevision: 'pol-1',
			onconfirmed: vi.fn()
		});

		await expect.element(page.getByText('Souvlaki', { exact: true })).toBeVisible();
		const onlyNew = page.getByRole('radio', { name: /Only new music/ });
		await expect.element(onlyNew).toBeChecked();
		const choice = onlyNew.element();
		const firstSample = page.getByText('Souvlaki', { exact: true }).element();
		expect(
			choice.compareDocumentPosition(firstSample) & Node.DOCUMENT_POSITION_FOLLOWING
		).toBeTruthy();

		await expect
			.element(page.getByRole('note', { name: 'Warnings on every sampled album' }))
			.toBeVisible();
		expect(page.getByText(shared).all()).toHaveLength(1);
		await expect.element(page.getByText('Standard', { exact: true })).not.toBeInTheDocument();
		await expect.element(page.getByText('With artwork')).toBeVisible();

		await page.getByRole('button', { name: 'Turn on automatic management' }).click();
		expect(confirmBody).not.toBeNull();
		expect(confirmBody!.organize_existing).toBe(false);
	});

	it('renders lyrics file counts for a lyrics-only sampled album instead of saying no changes', async () => {
		fakeApi({
			'POST /api/v3/settings/library-management/activation/preflight': {
				root_id: 'root-music',
				preflight_token: 'pf-token-lyrics',
				proposed_settings_revision: 'prop-rev-1',
				profile_revision: 'prof-rev-1',
				naming_revision: 'nam-rev-1',
				root_policy_revision: 'rpol-1',
				expires_at: Date.now() / 1000 + 600,
				total_root_albums: 1,
				waiting_unorganized_albums: 1,
				sampled_albums: [
					{
						local_album_id: 'alb-lyrics',
						album_title: 'Lyrics Only Album',
						artist_name: 'Cocteau Twins',
						year: 1990,
						track_count: 2,
						stratum: 'standard',
						bucket: 'ready',
						risk: 'routine',
						path_change_count: 0,
						tag_change_count: 0,
						artwork_change_count: 0,
						lyrics_files_count: 2,
						sidecar_change_count: 0,
						warning_count: 0,
						blocked_count: 0,
						sample_paths: [],
						sample_tag_changes: [],
						warnings: [],
						blockers: [],
						will_fetch_on_apply: []
					},
					{
						local_album_id: 'alb-lyrics-one',
						album_title: 'Single Lyric Track',
						artist_name: 'Slowdive',
						year: 1993,
						track_count: 1,
						stratum: 'standard',
						bucket: 'ready',
						risk: 'routine',
						path_change_count: 0,
						tag_change_count: 0,
						artwork_change_count: 0,
						lyrics_files_count: 1,
						sidecar_change_count: 0,
						warning_count: 0,
						blocked_count: 0,
						sample_paths: [],
						sample_tag_changes: [],
						warnings: [],
						blockers: [],
						will_fetch_on_apply: []
					}
				]
			}
		});

		await renderWithQuery(ActivationSampleSheet, {
			open: true,
			proposedSettings,
			widenedRootIds: ['root-music'],
			roots: testRoots,
			expectedSettingsRevision: 'set-rev-1',
			expectedPolicyRevision: 'pol-1',
			onconfirmed: vi.fn()
		});

		await expect.element(page.getByText('Lyrics Only Album', { exact: true })).toBeVisible();
		await expect.element(page.getByText('2 lyrics files', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Single Lyric Track', { exact: true })).toBeVisible();
		await expect.element(page.getByText('1 lyrics file', { exact: true })).toBeVisible();
		await expect.element(page.getByText('No file changes needed')).not.toBeInTheDocument();
	});
});
