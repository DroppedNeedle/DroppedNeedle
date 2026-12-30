import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { baseSettings } from '$lib/test/libraryManagementTestFixtures';
import { renderWithQuery } from '$lib/test/render';
import { rememberLibraryManagementPreviewToken } from '$lib/features/library-management/queries/LibraryManagementPreviewTokens';

vi.mock('$lib/utils/uuid', () => ({ createUuid: () => 'apply-key-1' }));
vi.mock('$lib/features/library/components/edition/EditionSheet.svelte', () => ({
	default: () => null
}));

import PreviewReviewWorkspace from './PreviewReviewWorkspace.svelte';

type PreviewData = RouteData<'GET /api/v3/library/management/previews/{job_id}'>;
type PlanAlbum =
	RouteData<'GET /api/v3/library/management/previews/{job_id}/albums'>['items'][number];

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

function basePreview(overrides: Record<string, unknown> = {}): PreviewData {
	return {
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
			lyrics_files_count: 0,
			deferred_sources: {}
		},
		...overrides
	} as unknown as PreviewData;
}

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/library/management/previews/{job_id}': basePreview(),
		'GET /api/v3/library/management/previews/{job_id}/albums': {
			items: [worthAlbum, routineAlbum] as unknown as PlanAlbum[],
			total: 2,
			next_cursor: null
		},
		'GET /api/v3/settings/library-management': {
			...baseSettings(),
			undo_retention_days: 90,
			settings_revision: 's1',
			profiles: [],
			root_assignments: []
		},
		'GET /api/v3/settings/library': {
			policy_revision: 'p1',
			library_roots: [{ id: 'root-1', label: 'Music', path: '/music' }]
		} as unknown as RouteData<'GET /api/v3/settings/library'>,
		'GET /api/v3/library/activity': {
			work_items: []
		} as unknown as RouteData<'GET /api/v3/library/activity'>,
		'POST /api/v3/library/management/previews/{job_id}/apply': {
			id: 'op-applied-1'
		} as unknown as RouteData<'POST /api/v3/library/management/previews/{job_id}/apply'>,
		'POST /api/v3/library/management/previews/{job_id}/discard': basePreview({
			state: 'discarded'
		}),
		'POST /api/v3/library/management/previews/{job_id}/albums/{album_id}/replan': {
			album: routineAlbum,
			operation_row_revision: 8
		} as unknown as RouteData<'POST /api/v3/library/management/previews/{job_id}/albums/{album_id}/replan'>,
		'POST /api/v3/library/operations/{job_id}/stop': {
			id: 'prev-1',
			state: 'stopped'
		} as unknown as RouteData<'POST /api/v3/library/operations/{job_id}/stop'>,
		...overrides
	});
}

beforeEach(() => {
	sessionStorage.clear();
	rememberLibraryManagementPreviewToken('prev-1', 'tok-1');
	signInAs('admin', { id: 'admin-1' });
});

describe('PreviewReviewWorkspace', () => {
	it('shows the build progress and its Pause and Stop in the plan card while it is built', async () => {
		const api = serve({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				state: 'running',
				ready_for_confirmation: false
			}),
			'GET /api/v3/library/activity': {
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
			} as unknown as RouteData<'GET /api/v3/library/activity'>
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect.element(page.getByText('3 / 10 · 30%')).toBeVisible();
		await expect.element(page.getByText('· Planning paths')).toBeVisible();
		await page.getByRole('button', { name: 'Stop' }).click();

		const stopRoute = 'POST /api/v3/library/operations/{job_id}/stop' as const;
		await expect.poll(() => api.calls(stopRoute).length).toBe(1);
		expect(api.calls(stopRoute)[0]?.params).toEqual({ job_id: 'prev-1' });
		expect(api.calls(stopRoute)[0]?.body).toEqual({ expected_row_revision: 7 });
	});

	it('opens on Needs a check when nothing is ready, and points the empty Ready list there', async () => {
		const ondiscard = vi.fn();
		serve({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				summary: {
					...basePreview().summary,
					ready_bundle_count: 0,
					needs_call_bundle_count: 1
				}
			}),
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [],
				total: 0,
				next_cursor: null
			}
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1', ondiscard });

		const needsCheck = page.getByRole('tab', { name: /Needs a check/ });
		await expect.element(needsCheck).toHaveAttribute('aria-selected', 'true');

		await page.getByRole('tab', { name: /Ready/ }).click();
		await expect.element(page.getByText('1 album needs a check.')).toBeVisible();
		await expect.element(page.getByRole('button', { name: /Organize 0/ })).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Needs a check (1)' }).click();
		await expect.element(needsCheck).toHaveAttribute('aria-selected', 'true');
		await page.getByRole('button', { name: 'Close preview' }).click();
		await expect.poll(() => ondiscard.mock.calls.length).toBe(1);
	});

	it('leaves its close control to the page that draws one in its own bar', async () => {
		const ondiscard = vi.fn();
		const api = serve({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				summary: {
					...basePreview().summary,
					ready_bundle_count: 0,
					needs_call_bundle_count: 1
				}
			}),
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [],
				total: 0,
				next_cursor: null
			}
		});
		const view = await renderWithQuery(PreviewReviewWorkspace, {
			jobId: 'prev-1',
			ondiscard,
			headerClose: true
		});

		await expect
			.element(page.getByRole('tab', { name: /Needs a check/ }))
			.toHaveAttribute('aria-selected', 'true');
		await expect
			.element(page.getByRole('button', { name: 'Close preview' }))
			.not.toBeInTheDocument();
		await (view.component as unknown as { close: () => Promise<void> }).close();
		expect(api.calls('POST /api/v3/library/management/previews/{job_id}/discard')).toHaveLength(1);
		expect(ondiscard).toHaveBeenCalled();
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
		serve({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [
					warned(1, 'Kid A', [
						[shared, 'Lyrics tag is too long'],
						[shared, 'Lyrics tag is too long'],
						[shared]
					]),
					warned(2, 'Amnesiac', [[shared], [shared]])
				] as unknown as PlanAlbum[],
				total: 2,
				next_cursor: null
			}
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect.element(page.getByRole('note', { name: 'Warnings on every album' })).toBeVisible();
		await expect.element(page.getByText(shared)).toBeVisible();
		await expect.element(page.getByText('1 warning', { exact: true })).toBeVisible();
		await expect.element(page.getByText(/\d+ warnings/)).not.toBeInTheDocument();
	});

	it('says in the apply confirm only what the plan holds and its rule set switches on', async () => {
		const settings = baseSettings();
		settings.profiles[0] = {
			...settings.profiles[0],
			id: 'prof-1',
			organization: {
				...settings.profiles[0].organization,
				move_enabled: true,
				rename_enabled: false
			},
			metadata: { ...settings.profiles[0].metadata, enabled: true },
			genres: { ...settings.profiles[0].genres, enabled: false },
			enrichment: {
				lyrics: { ...settings.profiles[0].enrichment.lyrics, enabled: false },
				replaygain: { ...settings.profiles[0].enrichment.replaygain, enabled: false }
			},
			artwork: {
				...settings.profiles[0].artwork,
				embedded_enabled: false,
				external_enabled: false
			}
		};
		serve({
			'GET /api/v3/settings/library-management': settings,
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				profile_id: 'prof-1',
				summary: {
					...basePreview().summary,
					path_change_count: 1,
					tag_change_count: 2,
					artwork_change_count: 0
				}
			})
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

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
		const onapplied = vi.fn();
		const ondiscard = vi.fn();
		const api = serve();
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1', onapplied, ondiscard });

		await expect.element(page.getByText('Worth a look (1)')).toBeVisible();
		await expect.element(page.getByText('Kid A', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Routine (1)')).toBeVisible();
		await expect.element(page.getByText('In Rainbows', { exact: true })).not.toBeInTheDocument();

		await page.getByRole('checkbox', { name: /Select Kid A/i }).click();
		await expect.element(page.getByText('1 of 2 selected')).toBeVisible();

		await page.getByRole('button', { name: 'Organize 1 album' }).click();
		await expect.element(page.getByRole('heading', { name: 'Organize 1 album?' })).toBeVisible();
		await page.getByRole('dialog').getByRole('button', { name: 'Organize 1 album' }).click();

		const applyRoute = 'POST /api/v3/library/management/previews/{job_id}/apply' as const;
		await expect.poll(() => api.calls(applyRoute).length).toBe(1);
		expect(api.calls(applyRoute)[0]?.params).toEqual({ job_id: 'prev-1' });
		expect(api.calls(applyRoute)[0]?.body).toEqual({
			preview_token: 'tok-1',
			expected_operation_row_revision: 7,
			idempotency_key: 'apply-key-1',
			confirmation: true,
			selection: { mode: 'all_writable', exclude_bundle_ordinals: [1] }
		});
		expect(onapplied).toHaveBeenCalledWith('op-applied-1');
	});

	it('keeps exact unfiltered album totals when filtered and supports uncheck-all then pick-one', async () => {
		const api = serve({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [worthAlbum] as unknown as PlanAlbum[],
				total: 1,
				next_cursor: null
			}
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1', onapplied: vi.fn() });

		await expect.element(page.getByText('2 of 2 selected')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Organize 2 albums' })).toBeVisible();

		await page.getByLabelText('2 of 2 selected').click();
		await expect.element(page.getByText('0 of 2 selected')).toBeVisible();
		await page.getByRole('checkbox', { name: /Select Kid A/i }).click();
		await expect.element(page.getByText('1 of 2 selected')).toBeVisible();

		await page.getByRole('button', { name: 'Organize 1 album' }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Organize 1 album' }).click();

		const applyRoute = 'POST /api/v3/library/management/previews/{job_id}/apply' as const;
		await expect.poll(() => api.calls(applyRoute).length).toBe(1);
		expect(api.calls(applyRoute)[0]?.body).toMatchObject({
			selection: { mode: 'selected_bundles', bundle_ordinals: [1] }
		});
	});

	it('adapts SaveBar and ConfirmDialog wording for baseline_restore and undo previews', async () => {
		serve({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({ mode: 'baseline_restore' })
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect.element(page.getByRole('button', { name: 'Restore 2 albums' })).toBeVisible();
		await page.getByRole('button', { name: 'Restore 2 albums' }).click();
		await expect.element(page.getByRole('heading', { name: 'Restore 2 albums?' })).toBeVisible();
	});

	it('shows Close preview and Activity guidance on an expired undo preview instead of Refresh', async () => {
		const ondiscard = vi.fn();
		serve({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				mode: 'undo',
				expired: true,
				ready_for_confirmation: false
			})
		});
		await renderWithQuery(PreviewReviewWorkspace, {
			jobId: 'prev-1',
			ondiscard,
			onrefresh: vi.fn()
		});

		await expect
			.element(page.getByText('This undo preview has expired. Start the undo again from Activity.'))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Refresh' })).not.toBeInTheDocument();
		await page.getByRole('button', { name: 'Close preview' }).click();
		await expect.poll(() => ondiscard.mock.calls.length).toBe(1);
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
					diff: { tags_changed: true, path_changed: false, field_mutations: [] },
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
		const api = serve({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [
					coverAlbum,
					layoutAlbum,
					lyricsAlbum,
					sidecarAlbum,
					unnamedAlbum
				] as unknown as PlanAlbum[],
				total: 5,
				next_cursor: null
			}
		});
		const { unmount } = await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await expect.element(page.getByText('Replaces cover')).toBeVisible();
		await expect.element(page.getByText('TAG LAYOUT 1', { exact: true })).toBeVisible();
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

		unmount();
		api.use({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [{ ...unnamedAlbum, bucket: 'organized' as const }] as unknown as PlanAlbum[],
				total: 1,
				next_cursor: null
			}
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1', initialBucket: 'organized' });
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
		const api = serve({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [blockedAlbum] as unknown as PlanAlbum[],
				total: 1,
				next_cursor: null
			}
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1', initialBucket: 'needs_call' });
		await page.getByRole('button', { name: 'Manage again' }).click();

		const replanRoute =
			'POST /api/v3/library/management/previews/{job_id}/albums/{album_id}/replan' as const;
		await expect.poll(() => api.calls(replanRoute).length).toBe(1);
		expect(api.calls(replanRoute)[0]?.params).toEqual({
			job_id: 'prev-1',
			album_id: 'album-blocked'
		});
		expect(api.calls(replanRoute)[0]?.body).toEqual({
			expected_operation_row_revision: 7,
			action: { kind: 'override_external_edit' }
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
		serve({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [collidedAlbum] as unknown as PlanAlbum[],
				total: 1,
				next_cursor: null
			}
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1', initialBucket: 'needs_call' });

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
		serve();
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await page.getByRole('button', { name: /Routine \(1\)/ }).click();
		await expect.element(page.getByText('In Rainbows', { exact: true })).toBeVisible();
	});

	it('excludes no_change_count from the fallback selected file count', async () => {
		serve({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				summary: {
					...basePreview().summary,
					eligible_count: 14,
					warning_count: 0,
					no_change_count: 12,
					ready_bundle_count: 2
				}
			}),
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [worthAlbum] as unknown as PlanAlbum[],
				total: 2,
				next_cursor: 'cursor-2'
			}
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect.element(page.getByText(/2 albums · 2 files/)).toBeVisible();
	});

	it('says once that a cache-only review looks up genres, lyrics and covers when organizing', async () => {
		serve({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				summary: {
					...basePreview().summary,
					deferred_sources: { listenbrainz: 2, lrclib: 2, cover: 1, musicbrainz: 2 }
				}
			})
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect
			.element(
				page.getByText('Genres, lyrics and covers not cached yet are looked up when you organize.')
			)
			.toBeVisible();
	});

	it('keeps that line off a review that deferred nothing an apply looks up, off a live preview, and off an undo preview', async () => {
		const line = /looked up when you organize/;
		const api = serve({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				summary: { ...basePreview().summary, deferred_sources: { musicbrainz: 3, acoustid: 1 } }
			})
		});
		const first = await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await expect.element(page.getByRole('tab', { name: /Ready/ })).toBeVisible();
		await expect.element(page.getByText(line)).not.toBeInTheDocument();
		first.unmount();

		api.use({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				fills_in_on_apply: false,
				summary: { ...basePreview().summary, deferred_sources: { lrclib: 3 } }
			})
		});
		const second = await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await expect.element(page.getByRole('tab', { name: /Ready/ })).toBeVisible();
		await expect.element(page.getByText(line)).not.toBeInTheDocument();
		second.unmount();

		api.use({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				mode: 'undo',
				fills_in_on_apply: false,
				summary: { ...basePreview().summary, deferred_sources: { lrclib: 3 } }
			})
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await expect.element(page.getByRole('tab', { name: /Ready/ })).toBeVisible();
		await expect.element(page.getByText(line)).not.toBeInTheDocument();
	});

	it('resets showAllTracks when an album row is collapsed externally by opening another album', async () => {
		const sixTrackAlbum = {
			...worthAlbum,
			bundle_ordinal: 1,
			local_album_id: 'album-six',
			title: 'Kid A',
			items: Array.from({ length: 6 }, (_, i) => ({
				...worthAlbum.items[0],
				ordinal: i,
				item_id: `item-six-${i}`,
				local_track_id: `track-six-${i}`,
				source_relative_path: `Radiohead - Kid A/0${i + 1}.flac`,
				destination_relative_path: `Radiohead/Kid A (2000)/0${i + 1}.flac`
			}))
		};
		const otherAlbum = {
			...worthAlbum,
			bundle_ordinal: 2,
			local_album_id: 'album-other',
			title: 'Amnesiac',
			items: [
				{
					...worthAlbum.items[0],
					ordinal: 0,
					item_id: 'item-other-0',
					local_album_id: 'album-other',
					source_relative_path: 'Radiohead/Amnesiac/01.flac',
					destination_relative_path: 'Radiohead/Amnesiac/01.flac'
				}
			]
		};
		serve({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [sixTrackAlbum, otherAlbum] as unknown as PlanAlbum[],
				total: 2,
				next_cursor: null
			}
		});

		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });
		await page.getByRole('button', { name: 'Toggle Kid A tracks' }).click();
		await page.getByRole('button', { name: 'Showing 4 of 6 tracks (Show all 6)' }).click();
		await expect.element(page.getByRole('button', { name: 'Show fewer tracks' })).toBeVisible();

		// Expanding Amnesiac collapses Kid A externally.
		await page.getByRole('button', { name: 'Toggle Amnesiac tracks' }).click();
		await expect
			.element(page.getByRole('button', { name: 'Show fewer tracks' }))
			.not.toBeInTheDocument();

		// Re-expanding Kid A starts collapsed at 4 tracks again.
		await page.getByRole('button', { name: 'Toggle Kid A tracks' }).click();
		await expect
			.element(page.getByRole('button', { name: 'Showing 4 of 6 tracks (Show all 6)' }))
			.toBeVisible();
	});

	it('renders the 1280px split diff slip, supports j/k/Space/Enter triage, and ignores keys while filtering', async () => {
		await page.viewport(1280, 900);
		onTestFinished(() => page.viewport(414, 896));

		const secondWorth = {
			...routineAlbum,
			bundle_ordinal: 2,
			local_album_id: 'album-second',
			title: 'Amnesiac',
			risk: 'worth_a_look' as const,
			items: [
				{
					...routineAlbum.items[0],
					ordinal: 0,
					item_id: 'item-amnesiac-1',
					local_album_id: 'album-second',
					source_relative_path: 'Radiohead/Amnesiac/01 Packt.flac',
					destination_relative_path: 'Radiohead/Amnesiac (2001)/01 Packt.flac',
					desired_document: { fields: [{ name: 'title', value: 'Packt Like Sardines' }] },
					diff: {
						path_changed: true,
						field_mutations: [
							{ name: 'date', operation: 'set', before: '2001', after: '2001-06-05' }
						]
					}
				}
			]
		};

		serve({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [worthAlbum, secondWorth] as unknown as PlanAlbum[],
				total: 2,
				next_cursor: null
			}
		});

		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		const slip = page.getByRole('complementary', { name: 'Selected album diff slip' });
		await expect.element(slip).toBeVisible();
		await expect.element(slip.getByRole('heading', { name: 'Kid A' })).toBeVisible();
		await expect.element(slip.getByText('Radiohead/Kid A (2000)/')).toBeVisible();
		await expect.element(slip.getByText('~Album').first()).toBeVisible();
		await expect
			.element(slip.getByRole('button', { name: 'Inspect file changes for 01.flac' }))
			.toBeVisible();

		// Typing in Filter albums must not fire keyboard triage shortcuts.
		const filterInput = page.getByRole('searchbox', { name: 'Filter albums' });
		await filterInput.click();
		await userEvent.keyboard('j');
		await expect.element(filterInput).toHaveValue('j');
		await expect.element(slip.getByRole('heading', { name: 'Kid A' })).toBeVisible();
		await filterInput.fill('');
		(document.activeElement as HTMLElement | null)?.blur();

		// j moves to the next album; k moves back.
		await userEvent.keyboard('j');
		await expect.element(slip.getByRole('heading', { name: 'Amnesiac' })).toBeVisible();
		await expect
			.element(page.getByRole('status').filter({ hasText: 'Inspecting Amnesiac by Radiohead' }))
			.toBeInTheDocument();

		// Space toggles include/skip and syncs SaveBar + ConfirmDialog counts.
		await userEvent.keyboard(' ');
		await expect.element(slip.getByText('Skipped', { exact: true })).toBeVisible();
		await expect.element(page.getByText('1 of 2 selected')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Organize 1 album' })).toBeVisible();

		await userEvent.keyboard('k');
		await expect.element(slip.getByRole('heading', { name: 'Kid A' })).toBeVisible();

		// Enter opens the first changed track in PreviewTrackDrawer.
		await userEvent.keyboard('{Enter}');
		const trackDrawer = page.getByRole('dialog', { name: /Track changes for/i });
		await expect.element(trackDrawer).toBeVisible();
		await trackDrawer.getByRole('button', { name: 'Close track changes' }).click();

		// ConfirmDialog reflects the Space-toggled count.
		await page.getByRole('button', { name: 'Organize 1 album' }).click();
		await expect.element(page.getByRole('heading', { name: 'Organize 1 album?' })).toBeVisible();
	});

	it('falls back to inline expandable album rows below 1280px without rendering the split diff slip', async () => {
		await page.viewport(1024, 900);
		onTestFinished(() => page.viewport(414, 896));

		serve();
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		await expect
			.element(page.getByRole('complementary', { name: 'Selected album diff slip' }))
			.not.toBeInTheDocument();
		const toggleBtn = page.getByRole('button', { name: 'Toggle Kid A tracks' });
		await expect.element(toggleBtn).toBeVisible();
		await toggleBtn.click();
		await expect
			.element(page.getByRole('button', { name: 'Inspect file changes for 01.flac' }))
			.toBeVisible();
	});

	it('ignores Space triage on settled apply runs at 1280px', async () => {
		await page.viewport(1280, 900);
		onTestFinished(() => page.viewport(414, 896));

		serve({
			'GET /api/v3/library/management/previews/{job_id}': basePreview({
				mode: 'apply',
				state: 'succeeded',
				ready_for_confirmation: false
			})
		});
		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		const slip = page.getByRole('complementary', { name: 'Selected album diff slip' });
		await expect.element(slip.getByRole('heading', { name: 'Kid A' })).toBeVisible();
		await userEvent.keyboard(' ');
		await expect.element(slip.getByText('Skipped')).not.toBeInTheDocument();
	});

	it('activates a Tab-focused inactive row on Enter/Space without acting on the prior album, keeps focus synced on j/k, and pauses shortcuts while Filter popover is open', async () => {
		await page.viewport(1280, 900);
		onTestFinished(() => page.viewport(414, 896));

		const secondWorth = {
			...routineAlbum,
			bundle_ordinal: 2,
			local_album_id: 'album-second',
			title: 'Amnesiac',
			risk: 'worth_a_look' as const,
			items: [
				{
					...routineAlbum.items[0],
					ordinal: 0,
					item_id: 'item-amnesiac-1',
					local_album_id: 'album-second',
					source_relative_path: 'Radiohead/Amnesiac/01 Packt.flac',
					destination_relative_path: 'Radiohead/Amnesiac (2001)/01 Packt.flac',
					desired_document: { fields: [{ name: 'title', value: 'Packt Like Sardines' }] },
					will_fetch_on_apply: [],
					diff: {
						path_changed: true,
						field_mutations: [
							{ name: 'date', operation: 'set', before: '2001', after: '2001-06-05' }
						]
					}
				}
			]
		};

		serve({
			'GET /api/v3/library/management/previews/{job_id}/albums': {
				items: [worthAlbum, secondWorth] as unknown as PlanAlbum[],
				total: 2,
				next_cursor: null
			}
		});

		await renderWithQuery(PreviewReviewWorkspace, { jobId: 'prev-1' });

		const slip = page.getByRole('complementary', { name: 'Selected album diff slip' });
		await expect.element(slip.getByRole('heading', { name: 'Kid A' })).toBeVisible();

		// Focus the inactive second row trigger (as if reached via Tab) and press Enter:
		// it must activate Amnesiac rather than opening Kid A's track drawer.
		const amnesiacRowBtn = page.getByRole('button', { name: /Amnesiac/ });
		const kidARowBtn = page.getByRole('button', { name: /Kid A/ });
		(amnesiacRowBtn.element() as HTMLElement).focus();
		await expect.element(amnesiacRowBtn).toHaveFocus();
		await userEvent.keyboard('{Enter}');
		await expect.element(slip.getByRole('heading', { name: 'Amnesiac' })).toBeVisible();
		await expect
			.element(page.getByRole('dialog', { name: /Track changes for/i }))
			.not.toBeInTheDocument();

		// Focus the now-inactive Kid A row trigger and press Space:
		// it must activate Kid A rather than skipping Amnesiac.
		(kidARowBtn.element() as HTMLElement).focus();
		await expect.element(kidARowBtn).toHaveFocus();
		await userEvent.keyboard(' ');
		await expect.element(slip.getByRole('heading', { name: 'Kid A' })).toBeVisible();
		await expect.element(page.getByText('2 of 2 selected')).toBeVisible();

		// Pressing j while focused on Kid A's row trigger moves both selection and focus to Amnesiac.
		await userEvent.keyboard('j');
		await expect.element(slip.getByRole('heading', { name: 'Amnesiac' })).toBeVisible();
		await expect.element(amnesiacRowBtn).toHaveFocus();

		// Opening the Filter popover (role="dialog") pauses keyboard triage shortcuts.
		await page.getByRole('button', { name: /^Filter$/ }).click();
		await expect.element(page.getByRole('dialog', { name: 'Filter albums' })).toBeVisible();
		await userEvent.keyboard('k');
		await expect.element(slip.getByRole('heading', { name: 'Amnesiac' })).toBeVisible();
	});
});
