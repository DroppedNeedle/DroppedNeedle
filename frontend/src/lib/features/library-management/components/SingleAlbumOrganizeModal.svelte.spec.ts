import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { readLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';
import type {
	LibraryManagementRootAssignment,
	LibraryManagementRootOverrides,
	LibraryManagementSettingsResponse
} from '$lib/features/library-management/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { baseSettings, profileId } from '$lib/test/libraryManagementTestFixtures';
import { renderWithQuery } from '$lib/test/render';

import '../../../../app.css';
import { undoUntilDate } from './LibraryManagementDisplay';
import SingleAlbumOrganizeModal from './SingleAlbumOrganizeModal.svelte';

type PreviewDetail = RouteData<'GET /api/v3/library/management/previews/{job_id}'>;
type PlanItemPage = RouteData<'GET /api/v3/library/management/previews/{job_id}/items'>;
type PolicyTree = RouteData<'GET /api/v3/settings/library/policy-tree'>;

const SECOND_PROFILE_ID = 'd3852334-eb8d-6342-cdf6-8dfbe38c18ea';
const TAKEN_OVER_WARNING =
	'This album is left unmanaged because its files were changed outside DroppedNeedle. Applying this preview overwrites those changes.';

const UNREADABLE_TRACKS = [
	'Radiohead/In Rainbows/06 - Faust Arp.flac',
	'Radiohead/In Rainbows/07 - Reckoner.flac',
	'Radiohead/In Rainbows/08 - House of Cards.flac',
	'Radiohead/In Rainbows/09 - Jigsaw Falling Into Place.flac'
];

const rootOverrides: LibraryManagementRootOverrides = {
	metadata_enabled: true,
	genres_enabled: false,
	embedded_artwork_enabled: true,
	external_artwork_enabled: true,
	rename_enabled: true,
	move_enabled: true,
	move_sidecars: true,
	naming_script_id: null,
	multi_disc_naming_mode: 'inherit',
	multi_disc_naming_script_id: null
};

function makeAssignment(
	rootId: string,
	assignedProfileId: string | null,
	overrides: LibraryManagementRootOverrides | null = null
): LibraryManagementRootAssignment {
	return {
		root_id: rootId,
		profile_id: assignedProfileId,
		overrides,
		auto_on_scan: false,
		auto_on_import: false,
		auto_on_reidentify: false,
		activation_confirmed_at: null,
		activation_confirmed_by: null,
		activation_naming_policy_revision: null,
		activation_policy_revision: null,
		activation_preview_hash: null,
		activation_preview_token: null,
		activation_profile_revision: null,
		activation_settings_revision: null
	} as unknown as LibraryManagementRootAssignment;
}

function twoProfileSettings(
	assignments: LibraryManagementRootAssignment[] = []
): LibraryManagementSettingsResponse {
	const base = baseSettings();
	const secondProfile = {
		...base.profiles[0],
		id: SECOND_PROFILE_ID,
		name: 'Minimal Tagger',
		description: 'Tags only, keep file paths.'
	};
	return {
		...base,
		profiles: [base.profiles[0], secondProfile],
		root_assignments: assignments
	};
}

function singleRootTree(): PolicyTree {
	return {
		policy_revision: 'policy-1',
		warnings: [],
		roots: [
			{
				id: 'root-1',
				kind: 'root',
				label: 'Music',
				path: '/music',
				available: true,
				policy: 'automatic',
				children: []
			}
		]
	};
}

function previewDetail(overrides: Partial<PreviewDetail> = {}): PreviewDetail {
	return {
		job_id: 'preview-1',
		mode: 'preview',
		origin: 'manual',
		phase: 'ready',
		state: 'ready',
		profile_id: profileId,
		profile_name: 'Picard-style Organizer',
		profile_revision: 'profile-1',
		settings_revision: 'settings-1',
		policy_revision: 'policy-1',
		naming_policy_revision: 'script-1',
		catalog_revision: 12,
		created_at: 1700000000,
		expires_at: 1700086400,
		expired: false,
		stale: false,
		stale_reasons: [],
		stale_input_count: 0,
		stale_sample_relative_paths: [],
		ready_for_confirmation: true,
		operation_row_revision: 7,
		operation_event_revision: 2,
		completed_count: 1,
		expected_work_count: 1,
		failed_count: 0,
		baseline_available_count: 0,
		plan_cleared: false,
		proposed_settings_revision: null,
		terminal_code: null,
		linked_job_id: null,
		control_request: 'none',
		external_refreshes: [],
		selection: {},
		summary: {
			item_count: 1,
			bundle_count: 1,
			eligible_count: 1,
			warning_count: 0,
			blocked_count: 0,
			stale_count: 0,
			no_change_count: 0,
			tag_change_count: 1,
			artwork_change_count: 1,
			path_change_count: 1,
			sidecar_change_count: 1,
			expanded_track_count: 0,
			estimated_temporary_bytes: 1024,
			organized_album_count: 0,
			organized_file_count: 0,
			reasons: {},
			roots: { 'root-1': 1 },
			formats: { flac: 1 },
			deferred_sources: {},
			metadata_snapshot_ids: []
		},
		...overrides
	} as PreviewDetail;
}

function planItems(items: Array<Record<string, unknown>>): PlanItemPage {
	return {
		items,
		next_cursor: null
	} as unknown as PlanItemPage;
}

const samplePlanItem = {
	ordinal: 0,
	bundle_ordinal: 0,
	eligibility: 'eligible',
	local_album_id: 'album-1',
	local_track_id: 'track-1',
	source_root_id: 'root-1',
	source_relative_path: 'Unsorted/01 Airbag.flac',
	destination_root_id: 'root-1',
	destination_relative_path: 'Radiohead/OK Computer (1997)/01 - Airbag.flac',
	estimated_temporary_bytes: 1024,
	reason_code: null,
	reason: null,
	desired_document: {
		fields: [
			{ name: 'title', value: 'Airbag' },
			{ name: 'track_number', value: '1' }
		]
	},
	diff: {
		tags_changed: true,
		path_changed: true,
		artwork_changed: true,
		field_mutations: [
			{ name: 'album', operation: 'set', before: 'OK Computer', after: 'OK Computer (Remaster)' },
			{ name: 'date', operation: 'set', before: null, after: '1997-05-21' }
		],
		sidecars: [
			{
				source_relative_path: 'Unsorted/ok.cue',
				destination_relative_path: 'Radiohead/OK Computer (1997)/ok.cue'
			}
		],
		generated: [
			{ kind: 'artwork', destination_relative_path: 'Radiohead/OK Computer (1997)/cover.jpg' }
		]
	},
	artwork_choices: [
		{
			output_kind: 'embedded',
			image_type: 'front',
			source: 'cover_art_archive_release',
			width: 1000,
			height: 1000,
			format: 'jpeg',
			mime_type: 'image/jpeg'
		}
	],
	capability: {
		audio_format: 'flac',
		catalog_track_title: 'Airbag',
		catalog_track_number: 1,
		catalog_disc_number: 1,
		warnings: [],
		blockers: []
	},
	collisions: []
};

beforeEach(() => {
	sessionStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'Admin',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'admin',
			username_display: 'Admin'
		})
	);
});

describe('SingleAlbumOrganizeModal', () => {
	it('auto-selects the single-root profile and overrides, and switches profiles cleanly', async () => {
		let previewSeq = 0;
		const api = fakeApi({
			'GET /api/v3/settings/library-management': twoProfileSettings([
				makeAssignment('root-1', SECOND_PROFILE_ID, rootOverrides)
			]),
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': () => {
				previewSeq += 1;
				return {
					job_id: `preview-${previewSeq}`,
					preview_token: `token-${previewSeq}`,
					created_at: 1700000000,
					expires_at: 1700086400,
					existing: false
				};
			},
			'GET /api/v3/library/management/previews/{job_id}': ({ params }) =>
				previewDetail({
					job_id: params.job_id,
					profile_id: params.job_id === 'preview-1' ? SECOND_PROFILE_ID : profileId,
					profile_name: params.job_id === 'preview-1' ? 'Minimal Tagger' : 'Picard-style Organizer'
				}),
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([samplePlanItem]),
			'POST /api/v3/library/management/previews/{job_id}/discard': ({ params }) =>
				previewDetail({
					job_id: params.job_id,
					state: 'cancelled',
					ready_for_confirmation: false,
					terminal_code: 'PREVIEW_DISCARDED'
				})
		});

		await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});

		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/library/management/previews')).toHaveLength(1)
		);
		const firstBody = api.calls('POST /api/v3/library/management/previews')[0].body as Record<
			string,
			unknown
		>;
		expect(firstBody).toMatchObject({
			selection: { kind: 'albums', ids: ['album-1'] },
			profile_id: SECOND_PROFILE_ID,
			expected_settings_revision: 'settings-1',
			expected_policy_revision: 'policy-1',
			target_root_id: null,
			overrides: rootOverrides,
			include_organized: false,
			fetch_online: true
		});
		expect(readLibraryManagementPreviewToken('preview-1')).toBe('token-1');

		const profileSelect = page.getByLabelText('Rule set');
		await expect.element(profileSelect).toHaveValue(SECOND_PROFILE_ID);
		await profileSelect.selectOptions(profileId);

		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/library/management/previews/{job_id}/discard')).toHaveLength(1)
		);
		expect(
			api.calls('POST /api/v3/library/management/previews/{job_id}/discard')[0].params
		).toEqual({ job_id: 'preview-1' });
		expect(readLibraryManagementPreviewToken('preview-1')).toBeNull();

		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/library/management/previews')).toHaveLength(2)
		);
		const secondBody = api.calls('POST /api/v3/library/management/previews')[1].body as Record<
			string,
			unknown
		>;
		expect(secondBody).toMatchObject({
			profile_id: profileId,
			overrides: null,
			fetch_online: true
		});
		expect(readLibraryManagementPreviewToken('preview-2')).toBe('token-2');
	});

	it('renders path changes, expandable tag/artwork/sidecar diffs, and the Already organized empty state', async () => {
		const api = fakeApi({
			'GET /api/v3/settings/library-management': baseSettings(),
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': {
				job_id: 'preview-1',
				preview_token: 'token-1',
				created_at: 1700000000,
				expires_at: 1700086400,
				existing: false
			},
			'GET /api/v3/library/management/previews/{job_id}': previewDetail(),
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([samplePlanItem]),
			'POST /api/v3/library/management/previews/{job_id}/discard': previewDetail({
				state: 'cancelled',
				ready_for_confirmation: false
			})
		});

		const view = await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});

		await expect.element(page.getByText('Unsorted/01 Airbag.flac')).toBeVisible();
		await expect
			.element(page.getByText('Radiohead/OK Computer (1997)/01 - Airbag.flac'))
			.toBeVisible();

		await page.getByText(/Details/).click();
		await expect.element(page.getByText('OK Computer (Remaster)')).toBeVisible();
		await expect.element(page.getByText('1997-05-21')).toBeVisible();
		await expect.element(page.getByText(/Embedded · Front/)).toBeVisible();
		await expect.element(page.getByText(/ok\.cue/)).toBeVisible();
		await expect.element(page.getByText(/cover\.jpg/)).toBeVisible();
		view.unmount();

		api.use({
			'GET /api/v3/library/management/previews/{job_id}': previewDetail({
				job_id: 'preview-empty',
				summary: {
					...previewDetail().summary,
					item_count: 2,
					eligible_count: 2,
					no_change_count: 2,
					tag_change_count: 0,
					artwork_change_count: 0,
					path_change_count: 0,
					sidecar_change_count: 0
				}
			}),
			'POST /api/v3/library/management/previews': {
				job_id: 'preview-empty',
				preview_token: 'token-empty',
				created_at: 1700000000,
				expires_at: 1700086400,
				existing: false
			},
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([])
		});

		await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-2',
			albumTitle: 'Kid A'
		});

		await expect.element(page.getByText('Already organized')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Apply changes' }))
			.not.toBeInTheDocument();
	});

	it('deduplicates TAKEN_OVER_WARNING and surfaces blocked items with links', async () => {
		fakeApi({
			'GET /api/v3/settings/library-management': baseSettings(),
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': {
				job_id: 'preview-warn',
				preview_token: 'token-warn',
				created_at: 1700000000,
				expires_at: 1700086400,
				existing: false
			},
			'GET /api/v3/library/management/previews/{job_id}': previewDetail({
				job_id: 'preview-warn',
				summary: {
					...previewDetail().summary,
					item_count: 3,
					eligible_count: 0,
					warning_count: 2,
					blocked_count: 1,
					reasons: { PATH_COLLISION_DIFFERENT: 1 }
				}
			}),
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([
				{
					...samplePlanItem,
					ordinal: 0,
					eligibility: 'warning',
					capability: { ...samplePlanItem.capability, warnings: [TAKEN_OVER_WARNING] }
				},
				{
					...samplePlanItem,
					ordinal: 1,
					local_track_id: 'track-2',
					eligibility: 'warning',
					capability: { ...samplePlanItem.capability, warnings: [TAKEN_OVER_WARNING] }
				},
				{
					...samplePlanItem,
					ordinal: 2,
					local_track_id: 'track-3',
					eligibility: 'blocked',
					reason_code: 'PATH_COLLISION_DIFFERENT',
					reason: {
						code: 'PATH_COLLISION_DIFFERENT',
						message: 'A different file is already at that path.',
						action: 'Open the full preview to resolve the collision.'
					},
					capability: {
						...samplePlanItem.capability,
						blockers: ['A different file is already at that path.']
					}
				},
				...UNREADABLE_TRACKS.map((path, index) => ({
					...samplePlanItem,
					ordinal: 10 + index,
					local_track_id: `track-unreadable-${index}`,
					source_relative_path: path,
					eligibility: 'blocked',
					reason_code: 'FILE_UNREADABLE',
					reason: {
						code: 'FILE_UNREADABLE',
						message: `The file ${path} could not be read, so its tags are unknown.`,
						action:
							'Check that the file exists and the server can read it, then rescan the library.'
					}
				})),
				{
					...samplePlanItem,
					ordinal: 3,
					local_track_id: 'track-4',
					source_relative_path: 'Unsorted/02 Paranoid Android.flac',
					eligibility: 'blocked',
					reason_code: 'BUNDLE_BLOCKED',
					reason: {
						code: 'BUNDLE_BLOCKED',
						message: 'Another file in this album is blocked.',
						action: ''
					}
				}
			]),
			'POST /api/v3/library/management/previews/{job_id}/discard': previewDetail({
				state: 'cancelled',
				ready_for_confirmation: false
			})
		});

		await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});

		await expect.element(page.getByText(TAKEN_OVER_WARNING)).toBeVisible();
		expect(page.getByText(TAKEN_OVER_WARNING).elements()).toHaveLength(1);
		await expect.element(page.getByText(/Different file already at the destination/)).toBeVisible();
		const blocked = page.getByRole('status').filter({ hasText: '5 files stop this album' });
		await expect.element(blocked.getByText('The other file waits with it.')).toBeVisible();
		expect(blocked.getByText('A different file is already at that path.').elements()).toHaveLength(
			1
		);
		await expect.element(blocked.getByText('Unsorted/01 Airbag.flac')).toBeVisible();
		await expect.element(blocked.getByText(/Another file in this album/)).not.toBeInTheDocument();
		expect(blocked.getByText('File metadata could not be read').elements()).toHaveLength(1);
		expect(blocked.getByText(/Check that the file exists/).elements()).toHaveLength(1);
		await expect
			.element(blocked.getByText(/could not be read, so its tags/))
			.not.toBeInTheDocument();
		for (const path of UNREADABLE_TRACKS.slice(0, 3)) {
			await expect.element(blocked.getByText(path, { exact: true })).toBeVisible();
		}
		await expect.element(blocked.getByText(UNREADABLE_TRACKS[3])).not.toBeVisible();
		await blocked.getByText('and 1 more file').click();
		await expect.element(blocked.getByText(UNREADABLE_TRACKS[3])).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: /Full preview/i }).first())
			.toHaveAttribute(
				'href',
				expect.stringContaining('/library/management/previews/preview-warn')
			);
	});

	it('confirms on paper, keeps a failed start in the confirm, retries a stale token, and reports files not albums', async () => {
		let applyAttempt = 0;
		let runFinished = false;
		const tenFiles = {
			...previewDetail().summary,
			item_count: 10,
			eligible_count: 10,
			path_change_count: 10,
			tag_change_count: 10
		};
		const run = (overrides: Partial<PreviewDetail>) =>
			previewDetail({
				job_id: 'op-42',
				mode: 'apply',
				ready_for_confirmation: false,
				summary: tenFiles,
				...overrides
			});
		const api = fakeApi({
			'GET /api/v3/settings/library-management': baseSettings(),
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': {
				job_id: 'preview-1',
				preview_token: 'stale-token',
				created_at: 1700000000,
				expires_at: 1700086400,
				existing: false
			},
			'GET /api/v3/library/management/previews/{job_id}': previewDetail({ summary: tenFiles }),
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([samplePlanItem]),
			'POST /api/v3/library/management/previews/{job_id}/reissue': {
				job_id: 'preview-1',
				preview_token: 'fresh-token',
				created_at: 1700000000,
				expires_at: 1700086400
			},
			'POST /api/v3/library/management/previews/{job_id}/apply': () => {
				applyAttempt += 1;
				if (applyAttempt === 1) return apiError(409, 'CONFLICT', 'The library is busy.');
				if (applyAttempt === 2) {
					return apiError(400, 'PREVIEW_TOKEN_INVALID', 'Preview token rejected.');
				}
				return {
					id: 'op-42',
					kind: 'library_management',
					state: 'queued',
					row_revision: 1,
					created_at: 1700000010,
					updated_at: 1700000010,
					progress: null
				} as unknown as RouteData<'POST /api/v3/library/management/previews/{job_id}/apply'>;
			},
			// The run counts albums: one album of ten files is 0 of 1, then 1 of 1.
			'GET /api/v3/library/management/operations/{job_id}': () =>
				runFinished
					? run({ phase: 'complete', state: 'succeeded', completed_count: 1, failed_count: 0 })
					: run({ phase: 'applying', state: 'running', completed_count: 0 })
		});

		await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});

		const applyButton = page.getByRole('button', { name: 'Apply changes' });
		await expect.element(applyButton).toBeEnabled();
		await expect.element(applyButton).toHaveClass(/btn-warning/);
		await expect.element(applyButton).not.toHaveClass(/btn-primary/);
		await applyButton.click();

		const confirm = page.getByRole('dialog', { name: 'Organize "OK Computer"?', exact: true });
		await expect
			.element(
				confirm.getByText(
					`10 files: 10 paths, 10 tag updates, 1 artwork update, 1 sidecar. You can undo this from Activity until ${undoUntilDate(90)}.`,
					{ exact: true }
				)
			)
			.toBeVisible();
		expect(api.calls('POST /api/v3/library/management/previews/{job_id}/apply')).toHaveLength(0);

		const organize = confirm.getByRole('button', { name: 'Organize 10 files' });
		await organize.click();
		await expect.element(confirm.getByRole('alert')).toHaveTextContent('The library is busy.');

		await organize.click();
		await expect.element(page.getByText('Updating 10 files...')).toBeVisible();
		await expect.element(confirm).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'View run' }))
			.toHaveAttribute('href', expect.stringContaining('/library/management/operations/op-42'));

		const applyCalls = api.calls('POST /api/v3/library/management/previews/{job_id}/apply');
		expect(applyCalls).toHaveLength(3);
		const [failedReq, staleReq, freshReq] = applyCalls.map(
			(call) => call.body as Record<string, unknown>
		);
		expect(failedReq).toMatchObject({ preview_token: 'stale-token', confirmation: true });
		expect(staleReq).toMatchObject({
			preview_token: 'stale-token',
			expected_operation_row_revision: 7,
			confirmation: true
		});
		expect(freshReq).toMatchObject({
			preview_token: 'fresh-token',
			expected_operation_row_revision: 7,
			idempotency_key: staleReq.idempotency_key,
			confirmation: true
		});
		expect(api.calls('POST /api/v3/library/management/previews/{job_id}/reissue')).toHaveLength(1);
		expect(readLibraryManagementPreviewToken('preview-1')).toBeNull();

		runFinished = true;
		await expect.element(page.getByText('10 files updated.'), { timeout: 5000 }).toBeVisible();
		await expect.element(page.getByText('Organized', { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Activity' }))
			.toHaveAttribute('href', expect.stringContaining('/library/management?tab=activity'));
		await expect
			.element(page.getByRole('link', { name: 'View run' }))
			.toHaveAttribute('href', expect.stringContaining('/library/management/operations/op-42'));
	});

	it("names each failed file's own reason when organizing fails", async () => {
		fakeApi({
			'GET /api/v3/settings/library-management': baseSettings(),
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': {
				job_id: 'preview-1',
				preview_token: 'token-1',
				created_at: 1700000000,
				expires_at: 1700086400,
				existing: false
			},
			'GET /api/v3/library/management/previews/{job_id}': previewDetail(),
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([samplePlanItem]),
			'POST /api/v3/library/management/previews/{job_id}/apply': {
				id: 'op-9',
				kind: 'library_management',
				state: 'queued',
				row_revision: 1,
				created_at: 1700000010,
				updated_at: 1700000010,
				progress: null
			} as unknown as RouteData<'POST /api/v3/library/management/previews/{job_id}/apply'>,
			'GET /api/v3/library/management/operations/{job_id}': previewDetail({
				job_id: 'op-9',
				mode: 'apply',
				phase: 'complete',
				state: 'failed',
				ready_for_confirmation: false,
				failed_count: 1,
				terminal_code: 'APPLY_FAILED'
			}),
			'GET /api/v3/library/management/operations/{job_id}/results': {
				items: [
					{
						work_state: 'failed',
						failure_code: 'SIDECAR_COLLISION',
						failure_reason: {
							code: 'SIDECAR_COLLISION',
							message:
								'Radiohead/OK Computer (1997)/01 - Airbag.lrc already exists at the destination, and files are never overwritten.',
							action: ''
						},
						journal_states: [],
						plan: samplePlanItem,
						result: {}
					}
				],
				next_cursor: null
			} as unknown as RouteData<'GET /api/v3/library/management/operations/{job_id}/results'>
		});

		await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});
		await page.getByRole('button', { name: 'Apply changes' }).click();
		await page.getByRole('button', { name: 'Organize 1 file' }).click();

		const failed = page.getByRole('alert');
		await expect.element(failed.getByText('Organizing failed')).toBeVisible();
		await expect
			.element(failed.getByText(/01 - Airbag\.lrc already exists at the destination/))
			.toBeVisible();
		await expect
			.element(failed.getByRole('link', { name: 'View run' }))
			.toHaveAttribute('href', expect.stringContaining('/library/management/operations/op-9'));
	});

	it('respects folder artwork overrides and hasMusicBrainzLink for Refresh cover visibility', async () => {
		const emptyDetail = previewDetail({
			job_id: 'preview-empty',
			summary: {
				...previewDetail().summary,
				item_count: 1,
				eligible_count: 1,
				no_change_count: 1,
				tag_change_count: 0,
				artwork_change_count: 0,
				path_change_count: 0,
				sidecar_change_count: 0
			}
		});
		const base = baseSettings();
		const artOffProfile = {
			...base.profiles[0],
			artwork: {
				...base.profiles[0].artwork,
				embedded_enabled: false,
				external_enabled: false
			}
		};

		// 1. Profile has artwork OFF, but folder override turns embedded artwork ON -> visible.
		const api = fakeApi({
			'GET /api/v3/settings/library-management': {
				...base,
				profiles: [artOffProfile],
				root_assignments: [
					makeAssignment('root-1', profileId, {
						...rootOverrides,
						embedded_artwork_enabled: true,
						external_artwork_enabled: false
					})
				]
			},
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': {
				job_id: 'preview-empty',
				preview_token: 'token-empty',
				created_at: 1700000000,
				expires_at: 1700086400,
				existing: false
			},
			'GET /api/v3/library/management/previews/{job_id}': emptyDetail,
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([]),
			'POST /api/v3/library/management/previews/{job_id}/discard': emptyDetail
		});

		const overrideOnView = await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'Kid A',
			hasMusicBrainzLink: true
		});
		await expect.element(page.getByText('Already organized')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Refresh cover' })).toBeVisible();
		overrideOnView.unmount();

		// 2. Profile has artwork ON, but folder override disables both embedded & external -> hidden.
		api.use({
			'GET /api/v3/settings/library-management': {
				...base,
				root_assignments: [
					makeAssignment('root-1', profileId, {
						...rootOverrides,
						embedded_artwork_enabled: false,
						external_artwork_enabled: false
					})
				]
			}
		});
		const overrideOffView = await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'Kid A',
			hasMusicBrainzLink: true
		});
		await expect.element(page.getByText('Already organized')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Refresh cover' }))
			.not.toBeInTheDocument();
		overrideOffView.unmount();

		// 3. Unlinked album (hasMusicBrainzLink = false) -> hidden even when artwork is ON.
		api.use({
			'GET /api/v3/settings/library-management': base
		});
		const unlinkedView = await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'Kid A',
			hasMusicBrainzLink: false
		});
		await expect.element(page.getByText('Already organized')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Refresh cover' }))
			.not.toBeInTheDocument();
		unlinkedView.unmount();

		// 4. Shown beside change summary chips when writable changes exist without artwork changes,
		//    and hidden once artwork_change_count > 0.
		api.use({
			'GET /api/v3/library/management/previews/{job_id}': previewDetail({
				job_id: 'preview-tags-only',
				summary: {
					...previewDetail().summary,
					tag_change_count: 1,
					artwork_change_count: 0,
					path_change_count: 0,
					sidecar_change_count: 0
				}
			}),
			'POST /api/v3/library/management/previews': {
				job_id: 'preview-tags-only',
				preview_token: 'token-tags',
				created_at: 1700000000,
				expires_at: 1700086400,
				existing: false
			},
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([
				{ ...samplePlanItem, diff: { ...samplePlanItem.diff, artwork_changed: false } }
			])
		});
		const tagsOnlyView = await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});
		await expect.element(page.getByRole('button', { name: 'Refresh cover' })).toBeVisible();
		tagsOnlyView.unmount();

		api.use({
			'GET /api/v3/library/management/previews/{job_id}': previewDetail({
				job_id: 'preview-art-change',
				summary: { ...previewDetail().summary, artwork_change_count: 1 }
			}),
			'POST /api/v3/library/management/previews': {
				job_id: 'preview-art-change',
				preview_token: 'token-art',
				created_at: 1700000000,
				expires_at: 1700086400,
				existing: false
			},
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([samplePlanItem])
		});
		await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});
		await expect.element(page.getByRole('button', { name: 'Apply changes' })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Refresh cover' }))
			.not.toBeInTheDocument();
	});

	it('refreshes cover, re-plans preview, and shows the local-art-kept info bar when local art stays', async () => {
		let previewSeq = 0;
		const emptyDetail = (jobId: string) =>
			previewDetail({
				job_id: jobId,
				summary: {
					...previewDetail().summary,
					item_count: 1,
					eligible_count: 1,
					no_change_count: 1,
					tag_change_count: 0,
					artwork_change_count: 0,
					path_change_count: 0,
					sidecar_change_count: 0
				}
			});
		const api = fakeApi({
			'GET /api/v3/settings/library-management': baseSettings(),
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': () => {
				previewSeq += 1;
				return {
					job_id: `preview-${previewSeq}`,
					preview_token: `token-${previewSeq}`,
					created_at: 1700000000,
					expires_at: 1700086400,
					existing: false
				};
			},
			'GET /api/v3/library/management/previews/{job_id}': ({ params }) =>
				emptyDetail(params.job_id),
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([]),
			'POST /api/v3/library/management/previews/{job_id}/discard': ({ params }) =>
				emptyDetail(params.job_id),
			'POST /api/v3/covers/refresh': {
				outcome: 'found',
				cover_hash: 'abc12345',
				has_local_art: true,
				prefer_local_cover_art: true
			}
		});

		await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'Kid A',
			releaseGroupMbid: 'b1392450-e666-3926-a536-22c65f834433'
		});

		await expect.element(page.getByText('Already organized')).toBeVisible();
		await page.getByRole('button', { name: 'Refresh cover' }).click();

		await vi.waitFor(() => expect(api.calls('POST /api/v3/covers/refresh')).toHaveLength(1));
		expect(api.calls('POST /api/v3/covers/refresh')[0].body).toEqual({
			local_album_id: 'album-1',
			release_mbid: null,
			release_group_mbid: null
		});
		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/library/management/previews')).toHaveLength(2)
		);
		await expect
			.element(page.getByText('Archive cover fetched, but this rule set keeps existing local art.'))
			.toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Rules', exact: true }))
			.toHaveAttribute('href', expect.stringContaining('/library/management?tab=rules'));
	});

	it('guards against zombie previews when switching rule sets or closing mid-refresh', async () => {
		let previewSeq = 0;
		let resolveRefresh: ((value: unknown) => void) | null = null;
		const emptyDetail = (jobId: string, pid: string) =>
			previewDetail({
				job_id: jobId,
				profile_id: pid,
				summary: {
					...previewDetail().summary,
					item_count: 1,
					eligible_count: 1,
					no_change_count: 1,
					tag_change_count: 0,
					artwork_change_count: 0,
					path_change_count: 0,
					sidecar_change_count: 0
				}
			});
		const api = fakeApi({
			'GET /api/v3/settings/library-management': twoProfileSettings(),
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': () => {
				previewSeq += 1;
				return {
					job_id: `preview-${previewSeq}`,
					preview_token: `token-${previewSeq}`,
					created_at: 1700000000,
					expires_at: 1700086400,
					existing: false
				};
			},
			'GET /api/v3/library/management/previews/{job_id}': ({ params }) =>
				emptyDetail(params.job_id, params.job_id === 'preview-1' ? profileId : SECOND_PROFILE_ID),
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([]),
			'POST /api/v3/library/management/previews/{job_id}/discard': ({ params }) =>
				emptyDetail(params.job_id, profileId),
			'POST /api/v3/covers/refresh': () =>
				new Promise((resolve) => {
					resolveRefresh = resolve;
				}) as unknown as RouteData<'POST /api/v3/covers/refresh'>
		});

		const view = await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'Kid A'
		});
		await expect.element(page.getByText('Already organized')).toBeVisible();
		await page.getByRole('button', { name: 'Refresh cover' }).click();
		await vi.waitFor(() => expect(resolveRefresh).not.toBeNull());

		// Switch rule set while refresh is still in flight -> starts preview-2.
		await page.getByLabelText('Rule set').selectOptions(SECOND_PROFILE_ID);
		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/library/management/previews')).toHaveLength(2)
		);

		// Resolve the stale refresh -> must NOT trigger a 3rd preview!
		resolveRefresh!({
			outcome: 'found',
			cover_hash: 'stale123',
			has_local_art: false,
			prefer_local_cover_art: true
		});
		await new Promise((r) => setTimeout(r, 50));
		expect(api.calls('POST /api/v3/library/management/previews')).toHaveLength(2);

		// Now start another refresh and close the modal mid-flight -> must NOT trigger a preview!
		resolveRefresh = null;
		await page.getByRole('button', { name: 'Refresh cover' }).click();
		await vi.waitFor(() => expect(resolveRefresh).not.toBeNull());
		await view.rerender({
			open: false,
			albumId: 'album-1',
			albumTitle: 'Kid A'
		});
		resolveRefresh!({
			outcome: 'found',
			cover_hash: 'closed123',
			has_local_art: false,
			prefer_local_cover_art: true
		});
		await new Promise((r) => setTimeout(r, 50));
		expect(api.calls('POST /api/v3/library/management/previews')).toHaveLength(2);
	});

	it('disables Apply changes while Refresh cover is pending and prevents an in-flight refresh from resetting applyJobId', async () => {
		let previewSeq = 0;
		let resolveRefresh: ((value: unknown) => void) | null = null;
		const tagsOnlyDetail = (jobId: string) =>
			previewDetail({
				job_id: jobId,
				summary: {
					...previewDetail().summary,
					tag_change_count: 1,
					artwork_change_count: 0,
					path_change_count: 0,
					sidecar_change_count: 0
				}
			});
		const api = fakeApi({
			'GET /api/v3/settings/library-management': baseSettings(),
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': () => {
				previewSeq += 1;
				return {
					job_id: `preview-${previewSeq}`,
					preview_token: `token-${previewSeq}`,
					created_at: 1700000000,
					expires_at: 1700086400,
					existing: false
				};
			},
			'GET /api/v3/library/management/previews/{job_id}': ({ params }) =>
				tagsOnlyDetail(params.job_id),
			'GET /api/v3/library/management/previews/{job_id}/items': planItems([
				{ ...samplePlanItem, diff: { ...samplePlanItem.diff, artwork_changed: false } }
			]),
			'POST /api/v3/library/management/previews/{job_id}/discard': ({ params }) =>
				tagsOnlyDetail(params.job_id),
			'POST /api/v3/covers/refresh': () =>
				new Promise((resolve) => {
					resolveRefresh = resolve;
				}) as unknown as RouteData<'POST /api/v3/covers/refresh'>,
			'POST /api/v3/library/management/previews/{job_id}/apply': {
				id: 'op-99',
				kind: 'library_management',
				state: 'queued',
				row_revision: 1,
				created_at: 1700000010,
				updated_at: 1700000010,
				progress: null
			} as unknown as RouteData<'POST /api/v3/library/management/previews/{job_id}/apply'>,
			// One album with a file that failed: the run still succeeds.
			'GET /api/v3/library/management/operations/{job_id}': previewDetail({
				job_id: 'op-99',
				mode: 'apply',
				phase: 'complete',
				state: 'succeeded',
				ready_for_confirmation: false,
				completed_count: 1,
				expected_work_count: 1,
				failed_count: 1
			}),
			'GET /api/v3/library/management/operations/{job_id}/results': {
				items: [
					{
						work_state: 'failed',
						failure_code: 'WRITE_FAILED',
						failure_reason: { code: 'WRITE_FAILED', message: '01 - Airbag.flac is read-only.' },
						journal_states: [],
						plan: samplePlanItem,
						result: {}
					}
				],
				next_cursor: null
			} as unknown as RouteData<'GET /api/v3/library/management/operations/{job_id}/results'>
		});

		await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});

		const applyButton = page.getByRole('button', { name: 'Apply changes' });
		await expect.element(applyButton).toBeEnabled();

		await page.getByRole('button', { name: 'Refresh cover' }).click();
		await vi.waitFor(() => expect(resolveRefresh).not.toBeNull());
		// While Refresh cover is in flight, Apply changes must stay disabled.
		await expect.element(applyButton).toBeDisabled();

		// Finish refresh with `missing` (no re-plan), then Apply changes becomes enabled again.
		resolveRefresh!({
			outcome: 'missing',
			cover_hash: null,
			has_local_art: false,
			prefer_local_cover_art: true
		});
		await expect.element(applyButton).toBeEnabled();

		// Once Apply changes runs, Refresh cover disappears and cannot reset applyJobId.
		await applyButton.click();
		await page.getByRole('button', { name: 'Organize 1 file' }).click();
		await expect.element(page.getByText('Organized', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Some files were not updated.')).toBeVisible();
		await expect.element(page.getByText('01 - Airbag.flac is read-only.')).toBeVisible();
		await expect.element(page.getByText(/file failed/)).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'Refresh cover' }))
			.not.toBeInTheDocument();
		expect(api.calls('POST /api/v3/library/management/previews')).toHaveLength(1);
	});

	it('shows the local-art-kept banner on writable 0-artwork previews and hides it on blocked previews', async () => {
		let previewSeq = 0;
		let blockedAfterRefresh = false;
		const makeDetail = (jobId: string) =>
			blockedAfterRefresh
				? previewDetail({
						job_id: jobId,
						ready_for_confirmation: false,
						summary: {
							...previewDetail().summary,
							item_count: 1,
							eligible_count: 0,
							warning_count: 0,
							blocked_count: 1,
							tag_change_count: 0,
							artwork_change_count: 0,
							path_change_count: 0,
							sidecar_change_count: 0,
							reasons: { PATH_COLLISION_DIFFERENT: 1 }
						}
					})
				: previewDetail({
						job_id: jobId,
						summary: {
							...previewDetail().summary,
							tag_change_count: 1,
							artwork_change_count: 0,
							path_change_count: 0,
							sidecar_change_count: 0
						}
					});

		const api = fakeApi({
			'GET /api/v3/settings/library-management': baseSettings(),
			'GET /api/v3/settings/library/policy-tree': singleRootTree(),
			'POST /api/v3/library/management/previews': () => {
				previewSeq += 1;
				return {
					job_id: `preview-${previewSeq}`,
					preview_token: `token-${previewSeq}`,
					created_at: 1700000000,
					expires_at: 1700086400,
					existing: false
				};
			},
			'GET /api/v3/library/management/previews/{job_id}': ({ params }) => makeDetail(params.job_id),
			'GET /api/v3/library/management/previews/{job_id}/items': () =>
				blockedAfterRefresh
					? planItems([
							{
								...samplePlanItem,
								eligibility: 'blocked',
								diff: { ...samplePlanItem.diff, artwork_changed: false },
								reason_code: 'PATH_COLLISION_DIFFERENT',
								reason: {
									code: 'PATH_COLLISION_DIFFERENT',
									message: 'A different file is already at that path.',
									action: 'Open the full preview to resolve the collision.'
								}
							}
						])
					: planItems([
							{ ...samplePlanItem, diff: { ...samplePlanItem.diff, artwork_changed: false } }
						]),
			'POST /api/v3/library/management/previews/{job_id}/discard': ({ params }) =>
				makeDetail(params.job_id),
			'POST /api/v3/covers/refresh': {
				outcome: 'found',
				cover_hash: 'keptlocal1',
				has_local_art: true,
				prefer_local_cover_art: true
			}
		});

		// 1. Writable preview with 0 artwork changes -> banner IS shown after refresh.
		const writableView = await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});
		await expect.element(page.getByRole('button', { name: 'Refresh cover' })).toBeVisible();
		await page.getByRole('button', { name: 'Refresh cover' }).click();
		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/library/management/previews')).toHaveLength(2)
		);
		await expect
			.element(page.getByText('Archive cover fetched, but this rule set keeps existing local art.'))
			.toBeVisible();
		writableView.unmount();

		// 2. When the post-refresh preview is blocked (writableChangeCount === 0, blockedCount > 0),
		//    the local-art-kept banner must NOT appear.
		previewSeq = 0;
		const blockedView = await renderWithQuery(SingleAlbumOrganizeModal, {
			open: true,
			albumId: 'album-1',
			albumTitle: 'OK Computer'
		});
		await expect.element(page.getByRole('button', { name: 'Refresh cover' })).toBeVisible();
		blockedAfterRefresh = true;
		await page.getByRole('button', { name: 'Refresh cover' }).click();
		await vi.waitFor(() => expect(page.getByText('1 file stops this album')).toBeVisible());
		await expect
			.element(page.getByText('Archive cover fetched, but this rule set keeps existing local art.'))
			.not.toBeInTheDocument();
		blockedView.unmount();
	});
});
