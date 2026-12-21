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
			fills_in_on_apply: true,
			stale: false,
			expired: false,
			summary: {
				eligible_count: 2,
				warning_count: 0,
				blocked_count: 1,
				no_change_count: 0,
				organized_album_count: 10,
				ready_bundle_count: 2,
				needs_call_bundle_count: 1,
				organized_bundle_count: 10,
				deferred_sources: {} as Record<string, number>
			}
		},
		isPending: false,
		isError: false,
		error: null,
		refetch: vi.fn()
	},
	albumsPages: {
		data: {
			pages: [{ items: [] as unknown[], total: 2, next_cursor: null as string | null }]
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
	onDiscard: vi.fn(),
	settings: {
		data: {
			undo_retention_days: 90,
			settings_revision: 's1',
			profiles: [] as Record<string, unknown>[],
			root_assignments: []
		}
	}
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
	getLibraryManagementSettingsQuery: () => h.settings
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
		fills_in_on_apply: true,
		stale: false,
		expired: false,
		summary: {
			eligible_count: 2,
			warning_count: 0,
			blocked_count: 1,
			no_change_count: 0,
			organized_album_count: 10,
			ready_bundle_count: 2,
			needs_call_bundle_count: 1,
			organized_bundle_count: 10,
			deferred_sources: {}
		}
	};
	h.albumsPages.data = {
		pages: [{ items: [worthAlbum, routineAlbum], total: 2, next_cursor: null }]
	};
	h.activity.data = { work_items: [] };
	h.settings.data.profiles = [];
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

	it('opens on Needs a check when nothing is ready, and points the empty Ready list there', async () => {
		h.preview.data = {
			...h.preview.data,
			summary: { ...h.preview.data.summary, ready_bundle_count: 0, needs_call_bundle_count: 1 }
		};
		h.albumsPages.data = { pages: [{ items: [], total: 0, next_cursor: null }] };
		await render(PreviewReviewWorkspace, { jobId: 'prev-1', ondiscard: h.onDiscard });

		const needsCheck = page.getByRole('tab', { name: /Needs a check/ });
		await expect.element(needsCheck).toHaveAttribute('aria-selected', 'true');

		await page.getByRole('tab', { name: /Ready/ }).click();
		await expect.element(page.getByText('1 album needs a check.')).toBeVisible();
		await expect.element(page.getByRole('button', { name: /Organize 0/ })).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Needs a check (1)' }).click();
		await expect.element(needsCheck).toHaveAttribute('aria-selected', 'true');
		await page.getByRole('button', { name: 'Close preview' }).click();
		expect(h.onDiscard).toHaveBeenCalled();
	});

	it('leaves its close control to the page that draws one in its own bar', async () => {
		h.preview.data = {
			...h.preview.data,
			summary: { ...h.preview.data.summary, ready_bundle_count: 0, needs_call_bundle_count: 1 }
		};
		h.albumsPages.data = { pages: [{ items: [], total: 0, next_cursor: null }] };
		const view = await render(PreviewReviewWorkspace, {
			jobId: 'prev-1',
			ondiscard: h.onDiscard,
			headerClose: true
		});

		await expect
			.element(page.getByRole('tab', { name: /Needs a check/ }))
			.toHaveAttribute('aria-selected', 'true');
		await expect
			.element(page.getByRole('button', { name: 'Close preview' }))
			.not.toBeInTheDocument();
		await view.component.close();
		expect(h.discard).toHaveBeenCalled();
		expect(h.onDiscard).toHaveBeenCalled();
	});

	it('counts each warning once per album and says a warning every album shares above the list', async () => {
		const warned = (ordinal: number, title: string, warnings: string[][]) => ({
			...worthAlbum,
			bundle_ordinal: ordinal,
			local_album_id: `album-${ordinal}`,
			title,
			items: warnings.map((list, index) => ({
				...worthAlbum.items[0],
				item_id: `item-${ordinal}-${index}`,
				capability: { warnings: list }
			}))
		});
		const shared = 'Embedded art is larger than the size limit';
		h.albumsPages.data = {
			pages: [
				{
					items: [
						warned(1, 'Kid A', [
							[shared, 'Lyrics tag is too long'],
							[shared, 'Lyrics tag is too long'],
							[shared]
						]),
						warned(2, 'Amnesiac', [[shared], [shared]])
					],
					total: 2,
					next_cursor: null
				}
			]
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect.element(page.getByRole('note', { name: 'Warnings on every album' })).toBeVisible();
		await expect.element(page.getByText(shared)).toBeVisible();
		await expect.element(page.getByText('1 warning', { exact: true })).toBeVisible();
		await expect.element(page.getByText(/\d+ warnings/)).not.toBeInTheDocument();
	});

	it('says in the apply confirm only what the plan holds and its rule set switches on', async () => {
		h.settings.data.profiles = [
			{
				id: 'prof-1',
				organization: { move_enabled: true, rename_enabled: false },
				metadata: { enabled: true },
				genres: { enabled: false },
				enrichment: { lyrics: { enabled: false }, replaygain: { enabled: false } },
				artwork: { embedded_enabled: false, external_enabled: false }
			}
		];
		h.preview.data = {
			...h.preview.data,
			profile_id: 'prof-1',
			summary: {
				...h.preview.data.summary,
				path_change_count: 1,
				tag_change_count: 2,
				artwork_change_count: 0
			}
		} as typeof h.preview.data;
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await page.getByRole('button', { name: 'Organize 2 albums' }).click();
		await expect
			.element(
				page
					.getByRole('dialog')
					.getByText(
						/^2 albums, 2 files\. Moves and tags\. You can undo this from Activity until \S+\u00a0\S+\.$/
					)
			)
			.toBeVisible();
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

	it('names a cover, a tag repair, a lyrics file and a sidecar instead of saying nothing changes', async () => {
		const coverAlbum = {
			...worthAlbum,
			items: [
				{
					...worthAlbum.items[0],
					ordinal: 0,
					will_fetch_on_apply: [],
					diff: {
						tags_changed: true,
						artwork_changed: true,
						generated: true,
						field_mutations: []
					},
					artwork_choices: [{ output_kind: 'external_art', destination_relative_path: 'cover.jpg' }]
				}
			]
		};
		const layoutAlbum = {
			...worthAlbum,
			bundle_ordinal: 2,
			local_album_id: 'album-layout',
			title: 'OK Computer',
			has_cover: false,
			items: [
				{
					...routineAlbum.items[0],
					ordinal: 0,
					item_id: 'item-layout',
					local_album_id: 'album-layout',
					source_relative_path: 'Radiohead/OK Computer/01 Airbag.flac',
					destination_relative_path: 'Radiohead/OK Computer/01 Airbag.flac',
					desired_document: { fields: [{ name: 'title', value: 'Airbag' }] },
					diff: {
						tags_changed: true,
						path_changed: false,
						field_mutations: []
					},
					will_fetch_on_apply: []
				}
			]
		};
		const lyricsAlbum = {
			...worthAlbum,
			bundle_ordinal: 3,
			local_album_id: 'album-lyrics',
			title: 'Amnesiac',
			has_cover: false,
			items: [
				{
					...routineAlbum.items[0],
					ordinal: 0,
					item_id: 'item-lyrics',
					local_album_id: 'album-lyrics',
					source_relative_path: 'Radiohead/Amnesiac/01 Packt.flac',
					destination_relative_path: 'Radiohead/Amnesiac/01 Packt.flac',
					desired_document: { fields: [{ name: 'title', value: 'Packt' }] },
					diff: {
						tags_changed: false,
						path_changed: false,
						field_mutations: [],
						generated: [
							{ kind: 'lyrics', destination_relative_path: 'Radiohead/Amnesiac/01 Packt.lrc' }
						]
					},
					will_fetch_on_apply: []
				}
			]
		};
		const sidecarAlbum = {
			...worthAlbum,
			bundle_ordinal: 4,
			local_album_id: 'album-sidecar',
			title: 'Hail to the Thief',
			has_cover: false,
			items: [
				{
					...routineAlbum.items[0],
					ordinal: 0,
					item_id: 'item-sidecar',
					local_album_id: 'album-sidecar',
					source_relative_path: 'Radiohead/Hail to the Thief/01 2 + 2 = 5.flac',
					destination_relative_path: 'Radiohead/Hail to the Thief/01 2 + 2 = 5.flac',
					diff: {
						tags_changed: false,
						path_changed: false,
						field_mutations: [],
						sidecars: [
							{
								source_relative_path: 'Radiohead/Hail to the Thief/folder.jpg',
								destination_relative_path: 'Radiohead/Hail to the Thief/cover.jpg'
							}
						]
					},
					will_fetch_on_apply: []
				}
			]
		};
		// The server filed this album under Ready for a reason the row cannot name.
		const unnamedAlbum = {
			...worthAlbum,
			bundle_ordinal: 5,
			local_album_id: 'album-unnamed',
			title: 'Pablo Honey',
			has_cover: false,
			items: [
				{
					...routineAlbum.items[0],
					ordinal: 0,
					item_id: 'item-unnamed',
					local_album_id: 'album-unnamed',
					source_relative_path: 'Radiohead/Pablo Honey/01 You.flac',
					destination_relative_path: 'Radiohead/Pablo Honey/01 You.flac',
					diff: { tags_changed: false, path_changed: false, field_mutations: [] },
					will_fetch_on_apply: []
				}
			]
		};
		h.albumsPages.data = {
			pages: [
				{
					items: [coverAlbum, layoutAlbum, lyricsAlbum, sidecarAlbum, unnamedAlbum],
					total: 5,
					next_cursor: null
				}
			]
		};
		const { unmount } = await render(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await expect.element(page.getByText('Replaces cover')).toBeVisible();
		await expect.element(page.getByText('TAG LAYOUT 1', { exact: true })).toBeVisible();
		// An embedded cover is sent as a tag change too, and is not a repair.
		await expect.element(page.getByText(/TAG LAYOUT 1 ·/)).not.toBeInTheDocument();
		await expect.element(page.getByText('LYRICS 1', { exact: true })).toBeVisible();
		await expect.element(page.getByText('SIDECARS 1', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Pablo Honey', { exact: true })).toBeVisible();
		await expect.element(page.getByText('NO FILE CHANGES')).not.toBeInTheDocument();

		await page.getByRole('button', { name: 'Toggle OK Computer tracks' }).click();
		await expect.element(page.getByText('Layout', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: 'Inspect file changes for 01 Airbag.flac' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Tag changes', exact: true }))
			.toBeVisible();
		await expect
			.element(page.getByText('Only how the tags are stored changes. Every value stays the same.'))
			.toBeVisible();
		await expect.element(page.getByText('No tag changes for this file.')).not.toBeInTheDocument();

		// Only an album the server filed under Organized says nothing changes.
		unmount();
		h.albumsPages.data = {
			pages: [
				{
					items: [{ ...unnamedAlbum, bucket: 'organized' as const }],
					total: 1,
					next_cursor: null
				}
			]
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1', initialBucket: 'organized' });
		await expect.element(page.getByText('NO FILE CHANGES')).toBeVisible();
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

	it('shows only the reason and Skip for a FOLDER_CASE_COLLISION album', async () => {
		const collidedAlbum = {
			...routineAlbum,
			bundle_ordinal: 4,
			local_album_id: 'album-folder-case',
			title: 'Live at X',
			bucket: 'needs_call' as const,
			items: [
				{
					...routineAlbum.items[0],
					item_id: 'item-4a',
					local_album_id: 'album-folder-case',
					eligibility: 'blocked',
					reason_code: 'FOLDER_CASE_COLLISION',
					reason: {
						code: 'FOLDER_CASE_COLLISION',
						message: 'Folder Artist/Live At X differs only in letter case from Artist/Live at X.',
						action: "Review the album's folder names or start a new preview to use one spelling."
					}
				}
			]
		};
		h.albumsPages.data = {
			pages: [{ items: [collidedAlbum], total: 1, next_cursor: null }]
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1', initialBucket: 'needs_call' });

		const message = 'Folder Artist/Live At X differs only in letter case from Artist/Live at X.';
		await expect.element(page.getByText(message)).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Skip' })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Resolve edition' }))
			.not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Keep both' })).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: 'Replace existing' }))
			.not.toBeInTheDocument();
	});

	it('expands Routine section on click and reveals routine albums', async () => {
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await page.getByRole('button', { name: /Routine \(1\)/ }).click();
		await expect.element(page.getByText('In Rainbows', { exact: true })).toBeVisible();
	});

	it('excludes no_change_count from the fallback selected file count', async () => {
		h.preview.data = {
			...h.preview.data,
			summary: {
				...h.preview.data.summary,
				eligible_count: 14,
				warning_count: 0,
				no_change_count: 12,
				ready_bundle_count: 2
			}
		};
		// Simulate paginated ready list (only 1 of 2 ready albums loaded) so fallback summary count runs.
		h.albumsPages.data = {
			pages: [{ items: [worthAlbum], total: 2, next_cursor: 'cursor-2' }]
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect.element(page.getByText(/2 albums · 2 files/)).toBeVisible();
	});

	it('says once that a cache-only review looks up genres, lyrics and covers when organizing', async () => {
		h.preview.data = {
			...h.preview.data,
			summary: {
				...h.preview.data.summary,
				deferred_sources: { listenbrainz: 2, lrclib: 2, cover: 1, musicbrainz: 2 }
			}
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect
			.element(
				page.getByText('Genres, lyrics and covers not cached yet are looked up when you organize.')
			)
			.toBeVisible();
	});

	it('keeps that line off a review that deferred nothing an apply looks up, off a live preview, and off an undo preview', async () => {
		const line = /looked up when you organize/;
		h.preview.data = {
			...h.preview.data,
			summary: { ...h.preview.data.summary, deferred_sources: { musicbrainz: 3, acoustid: 1 } }
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await expect.element(page.getByRole('tab', { name: /Ready/ })).toBeVisible();
		await expect.element(page.getByText(line)).not.toBeInTheDocument();

		h.preview.data = {
			...h.preview.data,
			fills_in_on_apply: false,
			summary: { ...h.preview.data.summary, deferred_sources: { lrclib: 3 } }
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await expect.element(page.getByText(line)).not.toBeInTheDocument();

		h.preview.data = {
			...h.preview.data,
			mode: 'undo',
			fills_in_on_apply: false,
			summary: { ...h.preview.data.summary, deferred_sources: { lrclib: 3 } }
		};
		await render(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await expect.element(page.getByText(line)).not.toBeInTheDocument();
	});
});
