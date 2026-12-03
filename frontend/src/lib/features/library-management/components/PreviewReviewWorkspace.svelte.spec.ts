import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

const worthAlbum = {
	bundle_ordinal: 1,
	local_album_id: 'album-worth',
	title: 'Kid A',
	album_artist_name: 'Radiohead',
	year: 2000,
	has_cover: true,
	bucket: 'ready' as const,
	risk: 'worth_a_look' as const,
	root_id: 'root-1',
	change_kinds: ['path', 'tags'],
	reason_codes: [],
	plan_origin: 'musicbrainz',
	folder_from: '/music/Radiohead - Kid A',
	folder_to: '/music/Radiohead/Kid A (2000)',
	items: [
		{
			item_id: 'item-1',
			local_track_id: 'track-1',
			bundle_ordinal: 1,
			local_album_id: 'album-worth',
			root_id: 'root-1',
			eligibility: 'eligible',
			source_relative_path: 'Radiohead - Kid A/01.flac',
			destination_relative_path: 'Radiohead/Kid A (2000)/01 Everything In Its Right Place.flac',
			desired_document: { title: 'Everything In Its Right Place', album: 'Kid A', format: 'flac' },
			diff: {
				path_changed: true,
				field_mutations: [{ field_name: 'album', before: 'Kid A (rip)', after: 'Kid A' }]
			},
			artwork_choices: [],
			capability: { warnings: [] },
			collisions: [],
			reason_code: null,
			reason: null
		}
	]
};

const routineAlbum = {
	bundle_ordinal: 2,
	local_album_id: 'album-routine',
	title: 'In Rainbows',
	album_artist_name: 'Radiohead',
	year: 2007,
	has_cover: true,
	bucket: 'ready' as const,
	risk: 'routine' as const,
	root_id: 'root-1',
	change_kinds: ['tags'],
	reason_codes: [],
	plan_origin: 'musicbrainz',
	folder_from: '/music/Radiohead/In Rainbows',
	folder_to: '/music/Radiohead/In Rainbows',
	items: [
		{
			item_id: 'item-2',
			local_track_id: 'track-2',
			bundle_ordinal: 2,
			local_album_id: 'album-routine',
			root_id: 'root-1',
			eligibility: 'eligible',
			source_relative_path: 'Radiohead/In Rainbows/01 15 Step.flac',
			destination_relative_path: 'Radiohead/In Rainbows/01 15 Step.flac',
			desired_document: { title: '15 Step', album: 'In Rainbows', format: 'flac' },
			diff: {
				path_changed: false,
				field_mutations: [{ field_name: 'date', before: '2007', after: '2007-10-10' }]
			},
			artwork_choices: [],
			capability: { warnings: [] },
			collisions: [],
			reason_code: null,
			reason: null
		}
	]
};

const h = vi.hoisted(() => ({
	preview: {
		data: {
			job_id: 'prev-1',
			mode: 'preview',
			operation_row_revision: 7,
			state: 'ready',
			ready_for_confirmation: true,
			stale: false,
			expired: false,
			summary: {
				eligible_count: 2,
				warning_count: 0,
				blocked_count: 1,
				organized_album_count: 10,
				ready_bundle_count: 2,
				needs_call_bundle_count: 1,
				organized_bundle_count: 10
			}
		},
		isPending: false,
		isError: false,
		error: null,
		refetch: vi.fn()
	},
	albumsPages: {
		data: {
			pages: [{ items: [] as unknown[], total: 2, next_cursor: null }]
		},
		isPending: false,
		isError: false,
		error: null,
		hasNextPage: false,
		isFetchingNextPage: false,
		fetchNextPage: vi.fn(),
		refetch: vi.fn()
	},
	activity: { data: { work_items: [] as Record<string, unknown>[] } },
	control: vi.fn(),
	apply: vi.fn(),
	reissue: vi.fn(),
	discard: vi.fn(),
	replan: vi.fn(),
	onApplied: vi.fn(),
	onDiscard: vi.fn()
}));

vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: { isAdmin: true, isTrusted: true, user: { id: 'admin-1' } },
	LAST_USER_ID_KEY: 'msr:last_user_id'
}));
vi.mock('$lib/utils/uuid', () => ({ createUuid: () => 'apply-key-1' }));
vi.mock('$lib/features/library-management/queries/LibraryManagementPreviewTokens', () => ({
	readLibraryManagementPreviewToken: () => 'tok-1',
	rememberLibraryManagementPreviewToken: vi.fn()
}));
vi.mock('$lib/features/library-management/queries/LibraryManagementQueries.svelte', () => ({
	getLibraryManagementPreviewQuery: () => h.preview,
	getLibraryManagementPreviewAlbumsQuery: () => h.albumsPages,
	getLibraryManagementSettingsQuery: () => ({
		data: { undo_retention_days: 90, settings_revision: 's1', profiles: [], root_assignments: [] }
	})
}));
vi.mock('$lib/features/library-management/queries/LibraryPolicyQueries.svelte', () => ({
	getTargetLibrarySettingsQuery: () => ({
		data: {
			policy_revision: 'p1',
			library_roots: [{ id: 'root-1', label: 'Music', path: '/music' }]
		}
	})
}));
vi.mock('$lib/features/library-management/queries/LibraryManagementMutations.svelte', () => ({
	createApplyLibraryManagementPreviewMutation: () => ({ mutateAsync: h.apply, isPending: false }),
	createReissueLibraryManagementPreviewMutation: () => ({
		mutateAsync: h.reissue,
		isPending: false
	}),
	createDiscardLibraryManagementPreviewMutation: () => ({
		mutateAsync: h.discard,
		isPending: false
	}),
	createReplanLibraryManagementAlbumMutation: () => ({ mutateAsync: h.replan, isPending: false }),
	createControlLibraryManagementOperationMutation: (action: string) => ({
		mutateAsync: (args: unknown) => h.control(action, args),
		isPending: false
	})
}));
vi.mock('$lib/features/library-management/queries/LibraryActivityQueries.svelte', () => ({
	getLibraryActivityQuery: () => h.activity
}));
vi.mock('$lib/features/library/components/edition/EditionSheet.svelte', () => ({
	default: () => null
}));

import PreviewReviewWorkspace from './PreviewReviewWorkspace.svelte';

beforeEach(() => {
	vi.clearAllMocks();
	h.preview.data = {
		job_id: 'prev-1',
		mode: 'preview',
		operation_row_revision: 7,
		state: 'ready',
		ready_for_confirmation: true,
		stale: false,
		expired: false,
		summary: {
			eligible_count: 2,
			warning_count: 0,
			blocked_count: 1,
			organized_album_count: 10,
			ready_bundle_count: 2,
			needs_call_bundle_count: 1,
			organized_bundle_count: 10
		}
	};
	h.albumsPages.data = {
		pages: [{ items: [worthAlbum, routineAlbum], total: 2, next_cursor: null }]
	};
	h.activity.data = { work_items: [] };
	h.apply.mockResolvedValue({ id: 'op-applied-1' });
	h.discard.mockResolvedValue({});
	h.replan.mockResolvedValue({});
});

describe('PreviewReviewWorkspace', () => {
	it('shows the build progress and its Pause and Stop in the plan card while it is built', async () => {
		h.preview.data = { ...h.preview.data, state: 'running', ready_for_confirmation: false };
		h.activity.data = {
			work_items: [
				{
					id: 'prev-1',
					state: 'running',
					processed: 3,
					total: 10,
					indeterminate: false,
					phase: 'Planning paths'
				}
			]
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect.element(page.getByText('3 / 10 · 30%')).toBeVisible();
		await expect.element(page.getByText('· Planning paths')).toBeVisible();
		await page.getByRole('button', { name: 'Stop' }).click();
		expect(h.control).toHaveBeenCalledWith('stop', { jobId: 'prev-1', expectedRevision: 7 });
	});

	it('points an empty Ready list to Needs your call instead of a dead Organize button', async () => {
		h.preview.data = {
			...h.preview.data,
			summary: { ...h.preview.data.summary, ready_bundle_count: 0, needs_call_bundle_count: 1 }
		};
		h.albumsPages.data = { pages: [{ items: [], total: 0, next_cursor: null }] };
		await render(PreviewReviewWorkspace, { jobId: 'prev-1', ondiscard: h.onDiscard });

		await expect.element(page.getByText('1 album needs your call.')).toBeVisible();
		await expect.element(page.getByRole('button', { name: /Organize 0/ })).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Needs your call (1)' }).click();
		await expect
			.element(page.getByRole('tab', { name: /Needs your call/ }))
			.toHaveAttribute('aria-selected', 'true');
		await page.getByRole('button', { name: 'Close preview' }).click();
		expect(h.onDiscard).toHaveBeenCalled();
	});

	it('splits Ready albums into Worth a look (open) and Routine (collapsed) and applies selection exclusions', async () => {
		await render(PreviewReviewWorkspace, {
			jobId: 'prev-1',
			onapplied: h.onApplied,
			ondiscard: h.onDiscard
		});

		await expect.element(page.getByText('Worth a look (1)')).toBeVisible();
		await expect.element(page.getByText('Kid A', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Routine (1)')).toBeVisible();
		await expect.element(page.getByText('In Rainbows', { exact: true })).not.toBeInTheDocument();

		// Uncheck Kid A so only album 2 stays selected
		await page.getByRole('checkbox', { name: /Select Kid A/i }).click();
		await expect.element(page.getByText('1 of 2 selected')).toBeVisible();

		await page.getByRole('button', { name: 'Organize 1 album' }).click();
		await expect.element(page.getByRole('heading', { name: 'Organize 1 album?' })).toBeVisible();
		await page.getByRole('dialog').getByRole('button', { name: 'Organize 1 album' }).click();

		expect(h.apply).toHaveBeenCalledWith({
			jobId: 'prev-1',
			request: {
				preview_token: 'tok-1',
				expected_operation_row_revision: 7,
				idempotency_key: 'apply-key-1',
				confirmation: true,
				selection: { mode: 'all_writable', exclude_bundle_ordinals: [1] }
			}
		});
		expect(h.onApplied).toHaveBeenCalledWith('op-applied-1');
	});

	it('keeps exact unfiltered album totals when filtered and supports uncheck-all then pick-one', async () => {
		h.albumsPages.data = {
			pages: [{ items: [worthAlbum], total: 1, next_cursor: null }]
		};
		await render(PreviewReviewWorkspace, {
			jobId: 'prev-1',
			onapplied: h.onApplied
		});

		// Unfiltered total from summary stays 2 even when only 1 album matches the current view.
		await expect.element(page.getByText('2 of 2 selected')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Organize 2 albums' })).toBeVisible();

		// Uncheck all via master checkbox, then check Kid A -> sends selected_bundles: [1]
		await page.getByLabelText('2 of 2 selected').click();
		await expect.element(page.getByText('0 of 2 selected')).toBeVisible();
		await page.getByRole('checkbox', { name: /Select Kid A/i }).click();
		await expect.element(page.getByText('1 of 2 selected')).toBeVisible();

		await page.getByRole('button', { name: 'Organize 1 album' }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Organize 1 album' }).click();
		expect(h.apply).toHaveBeenCalledWith(
			expect.objectContaining({
				request: expect.objectContaining({
					selection: { mode: 'selected_bundles', bundle_ordinals: [1] }
				})
			})
		);
	});

	it('adapts SaveBar and ConfirmDialog wording for baseline_restore and undo previews', async () => {
		h.preview.data = { ...h.preview.data, mode: 'baseline_restore' };
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect.element(page.getByRole('button', { name: 'Restore 2 albums' })).toBeVisible();
		await page.getByRole('button', { name: 'Restore 2 albums' }).click();
		await expect.element(page.getByRole('heading', { name: 'Restore 2 albums?' })).toBeVisible();
	});

	it('shows Close preview and Activity guidance on an expired undo preview instead of Refresh', async () => {
		h.preview.data = {
			...h.preview.data,
			mode: 'undo',
			expired: true,
			ready_for_confirmation: false
		};
		const onrefresh = vi.fn();
		await render(PreviewReviewWorkspace, {
			jobId: 'prev-1',
			ondiscard: h.onDiscard,
			onrefresh
		});

		await expect
			.element(page.getByText('This undo preview has expired. Start the undo again from Activity.'))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Refresh' })).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Close preview' }).click();
		expect(h.onDiscard).toHaveBeenCalled();
	});

	it('surfaces real cover replacement chip from ArtworkChoice output_kind', async () => {
		const coverAlbum = {
			...worthAlbum,
			items: [
				{
					...worthAlbum.items[0],
					diff: { artwork_changed: true, generated: true, field_mutations: [] },
					artwork_choices: [{ output_kind: 'external_art', destination_relative_path: 'cover.jpg' }]
				}
			]
		};
		h.albumsPages.data = {
			pages: [{ items: [coverAlbum], total: 1, next_cursor: null }]
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await expect.element(page.getByText('Replaces cover')).toBeVisible();
	});

	it('skips BUNDLE_BLOCKED and triggers override_external_edit replan for TAKEN_OVER needs_call albums', async () => {
		const blockedAlbum = {
			...routineAlbum,
			bundle_ordinal: 3,
			local_album_id: 'album-blocked',
			title: 'Amnesiac',
			bucket: 'needs_call' as const,
			items: [
				{
					...routineAlbum.items[0],
					item_id: 'item-3a',
					eligibility: 'blocked',
					reason_code: 'BUNDLE_BLOCKED',
					reason: 'Another file in this album is blocked'
				},
				{
					...routineAlbum.items[0],
					item_id: 'item-3b',
					eligibility: 'blocked',
					reason_code: 'TAKEN_OVER',
					reason: 'Changed outside DroppedNeedle'
				}
			]
		};
		h.albumsPages.data = {
			pages: [{ items: [blockedAlbum], total: 1, next_cursor: null }]
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1', initialBucket: 'needs_call' });
		await page.getByRole('button', { name: 'Manage again' }).click();
		expect(h.replan).toHaveBeenCalledWith({
			jobId: 'prev-1',
			albumId: 'album-blocked',
			request: {
				expected_operation_row_revision: 7,
				action: { kind: 'override_external_edit' }
			}
		});
	});

	it('expands Routine section on click and reveals routine albums', async () => {
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await page.getByRole('button', { name: /Routine \(1\)/ }).click();
		await expect.element(page.getByText('In Rainbows', { exact: true })).toBeVisible();
	});
});
