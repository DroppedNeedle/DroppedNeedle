import { get } from 'svelte/store';
import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type {
	AudioHealthAlbumGroup,
	AudioHealthItem,
	AudioHealthReplacementsResponse,
	AudioHealthResponse
} from '../queries/AudioHealthQueries.svelte';
import AudioHealthTab from './AudioHealthTab.svelte';

const ITEM_MD5: AudioHealthItem = {
	track_id: 'trk-md5',
	album_id: 'alb-1',
	track_title: 'Weird Fishes',
	album_title: 'In Rainbows',
	artist_name: 'Radiohead',
	relative_path: 'Radiohead/In Rainbows/04 Weird Fishes.flac',
	category: 'corrupt_md5',
	event_at: 1_700_000_000_000,
	flac_md5_status: 'fail',
	file_format: 'flac',
	bit_depth: 16,
	sample_rate: 44100,
	replaceable: true
};

const ITEM_CUT: AudioHealthItem = {
	track_id: 'trk-cut',
	album_id: 'alb-2',
	track_title: 'Archangel',
	album_title: 'Untrue',
	artist_name: 'Burial',
	relative_path: 'Burial/Untrue/02 Archangel.flac',
	category: 'suspect_transcode',
	event_at: 1_700_000_000_000,
	spectral_cutoff_hz: 16100,
	transcode_confidence: 0.84,
	file_format: 'flac',
	bit_depth: 16,
	sample_rate: 44100,
	replaceable: true
};

const POPULATED: AudioHealthResponse = {
	items: [ITEM_MD5, ITEM_CUT],
	next_cursor: null,
	total: 2,
	progress: {
		measured_v3: 14820,
		total_indexed: 16400,
		unmeasurable_count: 1
	},
	counts: {
		attention_count: 2,
		total_findings: 3,
		corrupt_md5: 1,
		unmeasurable: 1,
		playback_failed: 0,
		suspect_transcode: 1,
		padded_bit_depth: 0,
		upsampled_hires: 1
	}
};

const CLEAN: AudioHealthResponse = {
	items: [],
	next_cursor: null,
	total: 0,
	progress: {
		measured_v3: 16400,
		total_indexed: 16400,
		unmeasurable_count: 0
	},
	counts: {
		attention_count: 0,
		total_findings: 0,
		corrupt_md5: 0,
		unmeasurable: 0,
		playback_failed: 0,
		suspect_transcode: 0,
		padded_bit_depth: 0,
		upsampled_hires: 0
	}
};

const EMPTY_REPLACEMENTS: AudioHealthReplacementsResponse = {
	download_source_available: true,
	by_track: {},
	by_album: {}
};

const NO_SKIPS = {
	unmatched_album: 0,
	missing_edition: 0,
	unplaced_track: 0,
	already_active: 0,
	not_found: 0
};

function replaceStarted(started: { task_id: string; album_id: string; track_ids: string[] }[]) {
	return {
		started: started.map((item) => ({ ...item, status: 'queued' })),
		skipped: NO_SKIPS,
		active_task_ids_by_track: {}
	};
}

describe('AudioHealthTab', () => {
	beforeEach(async () => {
		await page.viewport(1280, 900);
		localStorage.clear();
		toastStore.hide();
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

	afterEach(async () => {
		await page.viewport(414, 896);
		toastStore.hide();
		authStore.clear();
	});

	it('shows backfill progress, filters categories, triggers Re-measure, and renders clean empty state', async () => {
		const api = fakeApi({
			'GET /api/v3/library/management/audio-health': ({ url }) => {
				const cat = url.searchParams.get('category');
				if (cat === 'corrupt_md5') {
					return { ...POPULATED, items: [POPULATED.items[0]] };
				}
				return POPULATED;
			},
			'GET /api/v3/library/management/audio-health/replacements': EMPTY_REPLACEMENTS,
			'POST /api/v3/library/management/audio-health/remeasure': () => ({ cleared: 1 })
		});

		const first = await renderWithQuery(AudioHealthTab, {});
		await expect.element(page.getByTestId('audio-health-tab')).toHaveTextContent('14,820 / 16,400');
		await expect.element(page.getByText('Weird Fishes', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Archangel', { exact: true })).toBeVisible();

		await page.getByRole('button', { name: /Corrupt MD5/i }).click();
		await expect
			.poll(() =>
				api
					.calls('GET /api/v3/library/management/audio-health')
					.some((c) => c.url.searchParams.get('category') === 'corrupt_md5')
			)
			.toBe(true);
		await expect.element(page.getByText('Archangel', { exact: true })).not.toBeInTheDocument();

		await page.getByTestId('audio-health-list').getByRole('button', { name: 'Re-measure' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/library/management/audio-health/remeasure').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/library/management/audio-health/remeasure')[0].body).toEqual({
			track_ids: ['trk-md5']
		});
		first.unmount();

		fakeApi({
			'GET /api/v3/library/management/audio-health': CLEAN,
			'GET /api/v3/library/management/audio-health/replacements': EMPTY_REPLACEMENTS
		});
		await renderWithQuery(AudioHealthTab, {});
		await expect.element(page.getByText('Library audio healthy')).toBeVisible();
	});

	it('supports Group by album, Known lo-fi dismissal with undo restore, and Clear failure on playback failures', async () => {
		const playbackFailResp: AudioHealthResponse = {
			...POPULATED,
			items: [
				POPULATED.items[1],
				{
					track_id: 'trk-play',
					album_id: 'alb-3',
					track_title: 'Nude',
					album_title: 'In Rainbows',
					artist_name: 'Radiohead',
					relative_path: 'Radiohead/In Rainbows/03 Nude.flac',
					category: 'playback_failed',
					event_at: 1_700_000_000_000,
					playback_fail_count: 3,
					file_format: 'flac',
					bit_depth: 16,
					sample_rate: 44100,
					replaceable: true
				}
			],
			counts: {
				...POPULATED.counts,
				playback_failed: 1
			}
		};

		const api = fakeApi({
			'GET /api/v3/library/management/audio-health': ({ url }) => {
				if (url.searchParams.get('group_by') === 'album') {
					return {
						...playbackFailResp,
						items: [],
						next_cursor: 'alb-cursor-2',
						albums: [
							{
								album_id: 'alb-2',
								album_title: 'Untrue',
								artist_name: 'Burial',
								category: 'suspect_transcode' as const,
								track_count: 5,
								median_cutoff_hz: 16100,
								median_confidence: 0.84,
								latest_event_at: 1_700_000_000_000,
								replaceable: true,
								replaceable_track_count: 1,
								tracks: [POPULATED.items[1]]
							}
						]
					};
				}
				return playbackFailResp;
			},
			'GET /api/v3/library/management/audio-health/replacements': EMPTY_REPLACEMENTS,
			'POST /api/v3/library/audio-health/dismissals': () => ({ dismissed_at: 1_700_000_000_000 }),
			'DELETE /api/v3/library/audio-health/dismissals': () => ({ removed: true })
		});

		await renderWithQuery(AudioHealthTab, {});

		// Playback failure offers "Clear failure" instead of Re-measure.
		await expect.element(page.getByRole('button', { name: 'Clear failure' })).toBeVisible();
		await page.getByRole('button', { name: 'Clear failure' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/library/audio-health/dismissals').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/library/audio-health/dismissals')[0].body).toEqual({
			track_id: 'trk-play',
			category: 'playback_failed'
		});

		// Undo / restore shows human category label and sends DELETE.
		await page.getByRole('button', { name: /Show dismissed \(1\)/i }).click();
		await expect.element(page.getByText('Playback failed').nth(1)).toBeVisible();
		await page.getByRole('button', { name: 'Restore' }).click();
		await expect
			.poll(() => api.calls('DELETE /api/v3/library/audio-health/dismissals').length)
			.toBe(1);

		// Group by album switches query to group_by=album, renders album group row, and shows Load more pagination.
		await page.getByRole('radio', { name: 'Group by album' }).click();
		await expect
			.poll(() =>
				api
					.calls('GET /api/v3/library/management/audio-health')
					.some((c) => c.url.searchParams.get('group_by') === 'album')
			)
			.toBe(true);
		await expect
			.element(page.getByText('5 tracks · median 16.1 kHz cliff · 84% confidence'))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Load more' })).toBeVisible();
	});

	it('starts a 1-click replacement search and offers View Downloads in the toast', async () => {
		const api = fakeApi({
			'GET /api/v3/library/management/audio-health': POPULATED,
			'GET /api/v3/library/management/audio-health/replacements': EMPTY_REPLACEMENTS,
			'POST /api/v3/library/management/audio-health/replace': replaceStarted([
				{ task_id: 'task-1', album_id: 'alb-1', track_ids: ['trk-md5'] }
			])
		});

		await renderWithQuery(AudioHealthTab, {});
		const row = page.getByRole('listitem').filter({ hasText: 'Weird Fishes' });
		await row.getByRole('button', { name: 'Find replacement' }).click();

		await expect
			.poll(() => api.calls('POST /api/v3/library/management/audio-health/replace').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/library/management/audio-health/replace')[0]?.body).toEqual({
			track_ids: ['trk-md5']
		});
		await expect
			.poll(() => get(toastStore)?.message)
			.toBe('Started replacement search for "Weird Fishes".');
		expect(get(toastStore)).toMatchObject({
			type: 'success',
			action: { label: 'View Downloads' }
		});
	});

	it('shows live stages, surgical Cancel for health replacements, no Cancel for ordinary album downloads, and disabled blocked rows', async () => {
		const statusItems: AudioHealthItem[] = [
			{
				...ITEM_MD5,
				track_id: 'trk-album',
				album_id: 'alb-1',
				track_title: 'Weird Fishes'
			},
			{
				...ITEM_CUT,
				track_id: 'trk-health',
				album_id: 'alb-2',
				track_title: 'Archangel'
			},
			{
				...ITEM_CUT,
				track_id: 'trk-unmatched',
				album_id: 'alb-3',
				track_title: 'Live at Brixton',
				album_title: 'Brixton 1997',
				artist_name: 'Unknown Bootleg',
				relative_path: 'Bootlegs/Brixton 1997/03 Track 03.flac',
				replaceable: false,
				replace_block_reason: 'unmatched_album'
			},
			{
				...ITEM_MD5,
				track_id: 'trk-edition',
				album_id: 'alb-4',
				track_title: 'Xtal',
				album_title: 'Selected Ambient Works',
				artist_name: 'Aphex Twin',
				relative_path: 'Aphex Twin/SAW/01 Xtal.flac',
				replaceable: false,
				replace_block_reason: 'missing_edition'
			}
		];
		const statusResponse: AudioHealthResponse = {
			...POPULATED,
			items: statusItems,
			total: 4,
			counts: {
				...POPULATED.counts,
				attention_count: 1,
				total_findings: 4,
				corrupt_md5: 1,
				suspect_transcode: 2
			}
		};
		const replacements: AudioHealthReplacementsResponse = {
			download_source_available: true,
			by_track: {
				'trk-health': {
					task_id: 'task-health',
					album_id: 'alb-2',
					status: 'queued',
					stage: 'searching',
					search_job_id: 'job-1',
					grouped_track_count: 2,
					is_health_replace: true
				}
			},
			by_album: {
				'alb-1': {
					task_id: 'task-album',
					status: 'downloading',
					stage: 'downloading',
					is_health_replace: false,
					target_track_ids: []
				}
			}
		};
		const api = fakeApi({
			'GET /api/v3/library/management/audio-health': statusResponse,
			'GET /api/v3/library/management/audio-health/replacements': replacements,
			'DELETE /api/v3/library/management/audio-health/replacements/{track_id}': {
				action: 'cancelled',
				task_id: 'task-health',
				remaining_tracks: 0
			}
		});

		await renderWithQuery(AudioHealthTab, {});

		const albumRow = page.getByRole('listitem').filter({ hasText: 'Weird Fishes' });
		await expect.element(albumRow.getByText('Downloading')).toBeVisible();
		await expect.element(albumRow.getByRole('link', { name: 'Downloads' })).toBeVisible();
		await expect.element(albumRow.getByRole('checkbox')).toBeDisabled();
		await expect.element(albumRow.getByRole('button', { name: 'Cancel' })).not.toBeInTheDocument();

		const healthRow = page.getByRole('listitem').filter({ hasText: 'Archangel' });
		await expect.element(healthRow.getByText('Searching')).toBeVisible();
		await expect.element(healthRow.getByRole('checkbox')).toBeDisabled();
		await healthRow.getByRole('button', { name: 'Cancel' }).click();
		await expect
			.poll(
				() =>
					api.calls('DELETE /api/v3/library/management/audio-health/replacements/{track_id}').length
			)
			.toBe(1);
		expect(
			api.calls('DELETE /api/v3/library/management/audio-health/replacements/{track_id}')[0]?.params
		).toEqual({ track_id: 'trk-health' });
		await expect
			.poll(() => get(toastStore)?.message)
			.toBe('Cancelled replacement for "Archangel".');
		expect(get(toastStore)?.type).toBe('info');

		const unmatchedRow = page.getByRole('listitem').filter({ hasText: 'Live at Brixton' });
		await expect
			.element(unmatchedRow.getByRole('link', { name: 'Match album first' }))
			.toBeVisible();
		await expect.element(unmatchedRow.getByRole('checkbox')).toBeDisabled();

		const editionRow = page.getByRole('listitem').filter({ hasText: 'Xtal' });
		await expect
			.element(editionRow.getByRole('link', { name: 'Choose edition first' }))
			.toBeVisible();
		await expect.element(editionRow.getByRole('checkbox')).toBeDisabled();
	});

	it('shows the album live chip without per-track Cancel on an untargeted sibling of a partial replacement', async () => {
		const target: AudioHealthItem = {
			...ITEM_MD5,
			track_id: 'trk-partial-target',
			album_id: 'alb-partial',
			album_title: 'Partial Album',
			track_title: 'Target Song'
		};
		const sibling: AudioHealthItem = {
			...ITEM_CUT,
			track_id: 'trk-partial-sibling',
			album_id: 'alb-partial',
			album_title: 'Partial Album',
			track_title: 'Sibling Song'
		};
		const response: AudioHealthResponse = {
			...POPULATED,
			items: [target, sibling],
			total: 2
		};
		const replacements: AudioHealthReplacementsResponse = {
			download_source_available: true,
			by_track: {
				'trk-partial-target': {
					task_id: 'task-partial',
					album_id: 'alb-partial',
					status: 'queued',
					stage: 'searching',
					search_job_id: 'job-partial',
					grouped_track_count: 1,
					is_health_replace: true
				}
			},
			by_album: {
				'alb-partial': {
					task_id: 'task-partial',
					status: 'queued',
					stage: 'searching',
					is_health_replace: true,
					target_track_ids: ['trk-partial-target']
				}
			}
		};
		fakeApi({
			'GET /api/v3/library/management/audio-health': response,
			'GET /api/v3/library/management/audio-health/replacements': replacements,
			'DELETE /api/v3/library/management/audio-health/replacements/{track_id}': {
				action: 'narrowed',
				task_id: 'task-partial',
				remaining_tracks: 0
			}
		});

		await renderWithQuery(AudioHealthTab, {});
		const siblingRow = page.getByRole('listitem').filter({ hasText: 'Sibling Song' });
		await expect.element(siblingRow.getByText('Searching')).toBeVisible();
		await expect.element(siblingRow.getByRole('link', { name: 'Downloads' })).toBeVisible();
		await expect.element(siblingRow.getByRole('checkbox')).toBeDisabled();
		await expect
			.element(siblingRow.getByRole('button', { name: 'Cancel' }))
			.not.toBeInTheDocument();

		const targetRow = page.getByRole('listitem').filter({ hasText: 'Target Song' });
		await expect.element(targetRow.getByRole('button', { name: 'Cancel' })).toBeVisible();
	});

	it('reports skipped details and only offers View Downloads when a replacement started or is already active', async () => {
		const api = fakeApi({
			'GET /api/v3/library/management/audio-health': POPULATED,
			'GET /api/v3/library/management/audio-health/replacements': EMPTY_REPLACEMENTS,
			'POST /api/v3/library/management/audio-health/replace': {
				started: [],
				skipped: { ...NO_SKIPS, unmatched_album: 1, missing_edition: 1, unplaced_track: 1 },
				active_task_ids_by_track: {}
			}
		});

		await renderWithQuery(AudioHealthTab, {});
		const row = page.getByRole('listitem').filter({ hasText: 'Weird Fishes' });
		await row.getByRole('button', { name: 'Find replacement' }).click();
		await expect
			.poll(() => get(toastStore)?.message)
			.toBe(
				'No replacements started (3 skipped): 1 unmatched album, 1 missing edition, 1 unplaced track.'
			);
		expect(get(toastStore)?.action).toBeUndefined();

		api.use({
			'POST /api/v3/library/management/audio-health/replace': {
				started: [],
				skipped: { ...NO_SKIPS, already_active: 1 },
				active_task_ids_by_track: { 'trk-md5': 'task-active' }
			}
		});
		await row.getByRole('button', { name: 'Find replacement' }).click();
		await expect
			.poll(() => get(toastStore)?.message)
			.toBe('Already queued for replacement: 1 already active.');
		expect(get(toastStore)).toMatchObject({
			type: 'info',
			action: { label: 'View Downloads' }
		});
	});

	it('selects multiple tracks, re-measures them, and confirms bulk replace on a paper warning dialog', async () => {
		const api = fakeApi({
			'GET /api/v3/library/management/audio-health': POPULATED,
			'GET /api/v3/library/management/audio-health/replacements': EMPTY_REPLACEMENTS,
			'POST /api/v3/library/management/audio-health/remeasure': () => ({ cleared: 2 }),
			'POST /api/v3/library/management/audio-health/replace': replaceStarted([
				{ task_id: 'task-1', album_id: 'alb-1', track_ids: ['trk-md5'] },
				{ task_id: 'task-2', album_id: 'alb-2', track_ids: ['trk-cut'] }
			])
		});

		await renderWithQuery(AudioHealthTab, {});
		const bar = page.getByRole('region', { name: 'Bulk audio health actions' });
		const weirdRow = page.getByRole('listitem').filter({ hasText: 'Weird Fishes' });
		const archRow = page.getByRole('listitem').filter({ hasText: 'Archangel' });

		await weirdRow.getByRole('checkbox').click();
		await archRow.getByRole('checkbox').click();
		await expect
			.element(page.getByRole('status').filter({ hasText: '2 tracks · 2 albums' }))
			.toBeVisible();

		await bar.getByRole('button', { name: 'Re-measure' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/library/management/audio-health/remeasure').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/library/management/audio-health/remeasure')[0]?.body).toEqual({
			track_ids: ['trk-md5', 'trk-cut']
		});
		await expect.poll(() => get(toastStore)?.message).toBe('Queued 2 tracks for re-analysis.');
		await expect.element(bar.getByRole('button', { name: 'Replace selected' })).toBeDisabled();

		await weirdRow.getByRole('checkbox').click();
		await archRow.getByRole('checkbox').click();
		await bar.getByRole('button', { name: 'Replace 2' }).click();

		await expect
			.element(page.getByRole('heading', { name: 'Search for replacements?' }))
			.toHaveFocus();
		const dialog = page.getByRole('dialog');
		await expect.element(dialog.getByText('Tracks to replace')).toBeVisible();
		await expect.element(dialog.getByText('Grouped download searches')).toBeVisible();
		await expect.element(dialog.getByText('Burial - Untrue')).toBeVisible();
		await expect.element(dialog.getByText('Radiohead - In Rainbows')).toBeVisible();
		await expect.element(dialog.getByText(/Old files move to your recycle bin/)).toBeVisible();
		await expect.element(dialog.getByText(/FLAC MD5 and fake-lossless transcodes/)).toBeVisible();
		const confirmButton = dialog.getByRole('button', { name: 'Start replacement search' });
		expect(confirmButton.element().classList.contains('btn-warning')).toBe(true);
		expect(confirmButton.element().closest('[data-theme]')?.classList.contains('bg-paper')).toBe(
			true
		);

		await confirmButton.click();
		await expect
			.poll(() => api.calls('POST /api/v3/library/management/audio-health/replace').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/library/management/audio-health/replace')[0]?.body).toEqual({
			track_ids: ['trk-md5', 'trk-cut']
		});
		await expect
			.element(page.getByRole('heading', { name: 'Search for replacements?' }))
			.not.toBeInTheDocument();
		await expect
			.poll(() => get(toastStore)?.message)
			.toBe('Queued 2 album searches covering 2 tracks.');
		expect(get(toastStore)).toMatchObject({
			type: 'success',
			action: { label: 'View Downloads' }
		});
	});

	it('caps bulk selection at 100 tracks and shows the max status', async () => {
		const cappedItems: AudioHealthItem[] = Array.from({ length: 102 }, (_, index) => ({
			...ITEM_MD5,
			track_id: `trk-${index}`,
			album_id: 'alb-big',
			track_title: `Row ${index + 1}`,
			album_title: 'Big Album',
			relative_path: `Artist/Big Album/${String(index + 1).padStart(2, '0')} Row ${index + 1}.flac`
		}));
		const bigResponse: AudioHealthResponse = {
			...POPULATED,
			items: cappedItems,
			total: 102,
			counts: {
				...POPULATED.counts,
				attention_count: 102,
				total_findings: 102,
				corrupt_md5: 102
			}
		};
		const api = fakeApi({
			'GET /api/v3/library/management/audio-health': bigResponse,
			'GET /api/v3/library/management/audio-health/replacements': EMPTY_REPLACEMENTS,
			'POST /api/v3/library/management/audio-health/replace': replaceStarted([
				{
					task_id: 'task-big',
					album_id: 'alb-big',
					track_ids: cappedItems.slice(0, 100).map((item) => item.track_id)
				}
			])
		});

		await renderWithQuery(AudioHealthTab, {});
		const bar = page.getByRole('region', { name: 'Bulk audio health actions' });
		await bar.getByRole('button', { name: /Select all(?: replaceable)? \(100\)/ }).click();
		await expect
			.element(page.getByRole('status').filter({ hasText: '100 / 100 max' }))
			.toBeVisible();

		await page.getByRole('checkbox').nth(100).click();
		await expect
			.element(page.getByRole('status').filter({ hasText: '100 / 100 max' }))
			.toBeVisible();
		await bar.getByRole('button', { name: 'Replace 100' }).click();
		const dialog = page.getByRole('dialog');
		await expect
			.element(page.getByRole('heading', { name: 'Search for replacements?' }))
			.toBeVisible();
		await expect.element(dialog.getByText('100 tracks')).toBeVisible();
		await dialog.getByRole('button', { name: 'Start replacement search' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/library/management/audio-health/replace').length)
			.toBe(1);
		const body = api.calls('POST /api/v3/library/management/audio-health/replace')[0]?.body as {
			track_ids: string[];
		};
		expect(body.track_ids).toHaveLength(100);
		expect(new Set(body.track_ids).size).toBe(100);
	});

	it('replaces flagged tracks per album in Group by album view and cancels health-replace album tasks', async () => {
		const cut1: AudioHealthItem = {
			...ITEM_CUT,
			track_id: 'trk-cut-1',
			album_id: 'alb-2',
			track_title: 'Archangel'
		};
		const cut2: AudioHealthItem = {
			...ITEM_CUT,
			track_id: 'trk-cut-2',
			album_id: 'alb-2',
			track_title: 'Near Dark'
		};
		const cut3: AudioHealthItem = {
			...ITEM_CUT,
			track_id: 'trk-cut-3',
			album_id: 'alb-2',
			track_title: 'Ghost Hardware',
			replaceable: false,
			replace_block_reason: 'unplaced_track'
		};
		const activeTrack: AudioHealthItem = {
			...ITEM_MD5,
			track_id: 'trk-active',
			album_id: 'alb-active',
			track_title: 'Xtal',
			album_title: 'Active Album',
			artist_name: 'Active Artist'
		};
		const normalTrack: AudioHealthItem = {
			...ITEM_MD5,
			track_id: 'trk-normal-active',
			album_id: 'alb-normal-active',
			track_title: 'Ordinary Song',
			album_title: 'Ordinary Album',
			artist_name: 'Ordinary Artist'
		};
		const groups: AudioHealthAlbumGroup[] = [
			{
				album_id: 'alb-2',
				album_title: 'Untrue',
				artist_name: 'Burial',
				category: 'suspect_transcode',
				track_count: 3,
				median_cutoff_hz: 16100,
				median_confidence: 0.84,
				latest_event_at: 1_700_000_000_000,
				replaceable: true,
				replaceable_track_count: 2,
				tracks: [cut1, cut2, cut3]
			},
			{
				album_id: 'alb-active',
				album_title: 'Active Album',
				artist_name: 'Active Artist',
				category: 'corrupt_md5',
				track_count: 1,
				latest_event_at: 1_700_000_000_000,
				replaceable: true,
				replaceable_track_count: 1,
				tracks: [activeTrack]
			},
			{
				album_id: 'alb-normal-active',
				album_title: 'Ordinary Album',
				artist_name: 'Ordinary Artist',
				category: 'corrupt_md5',
				track_count: 1,
				latest_event_at: 1_700_000_000_000,
				replaceable: true,
				replaceable_track_count: 1,
				tracks: [normalTrack]
			}
		];
		const albumResponse: AudioHealthResponse = {
			...POPULATED,
			items: [],
			total: 5,
			albums: groups
		};
		const replacements: AudioHealthReplacementsResponse = {
			download_source_available: true,
			by_track: {},
			by_album: {
				'alb-active': {
					task_id: 'task-album-health',
					status: 'queued',
					stage: 'searching',
					is_health_replace: true,
					target_track_ids: ['trk-active']
				},
				'alb-normal-active': {
					task_id: 'task-album-normal',
					status: 'downloading',
					stage: 'downloading',
					is_health_replace: false,
					target_track_ids: []
				}
			}
		};
		const api = fakeApi({
			'GET /api/v3/library/management/audio-health': ({ url }) =>
				url.searchParams.get('group_by') === 'album' ? albumResponse : POPULATED,
			'GET /api/v3/library/management/audio-health/replacements': replacements,
			'POST /api/v3/library/management/audio-health/replace': replaceStarted([
				{ task_id: 'task-group', album_id: 'alb-2', track_ids: ['trk-cut-1', 'trk-cut-2'] }
			]),
			'POST /api/v3/downloads/tasks/{task_id}/cancel': { success: true }
		});

		await renderWithQuery(AudioHealthTab, {});
		await page.getByRole('radio', { name: 'Group by album' }).click();
		await expect
			.poll(() =>
				api
					.calls('GET /api/v3/library/management/audio-health')
					.some((c) => c.url.searchParams.get('group_by') === 'album')
			)
			.toBe(true);

		const albumRow = page.getByRole('listitem').filter({ hasText: 'Untrue' });
		await albumRow.getByRole('button', { name: 'Replace 2 tracks' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Search for replacements?' }))
			.toBeVisible();
		const dialog = page.getByRole('dialog');
		await expect.element(dialog.getByText('Burial - Untrue')).toBeVisible();
		await expect.element(dialog.getByText('1 without a track placement')).toBeVisible();
		await dialog.getByRole('button', { name: 'Start replacement search' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/library/management/audio-health/replace').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/library/management/audio-health/replace')[0]?.body).toEqual({
			track_ids: ['trk-cut-1', 'trk-cut-2']
		});

		const activeRow = page.getByRole('listitem').filter({ hasText: 'Active Album' });
		await expect.element(activeRow.getByRole('checkbox')).toBeDisabled();
		await expect.element(activeRow.getByText('Searching')).toBeVisible();
		await expect.element(activeRow.getByRole('link', { name: 'Downloads' })).toBeVisible();
		await expect
			.element(activeRow.getByRole('button', { name: /^Replace/ }))
			.not.toBeInTheDocument();
		await activeRow.getByRole('button', { name: 'Cancel' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/downloads/tasks/{task_id}/cancel').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/downloads/tasks/{task_id}/cancel')[0]?.params).toEqual({
			task_id: 'task-album-health'
		});

		const normalRow = page.getByRole('listitem').filter({ hasText: 'Ordinary Album' });
		await expect.element(normalRow.getByRole('checkbox')).toBeDisabled();
		await expect.element(normalRow.getByText('Downloading')).toBeVisible();
		await expect.element(normalRow.getByRole('link', { name: 'Downloads' })).toBeVisible();
		await expect.element(normalRow.getByRole('button', { name: 'Cancel' })).not.toBeInTheDocument();
		await expect
			.element(normalRow.getByRole('button', { name: /^Replace/ }))
			.not.toBeInTheDocument();
	});

	it('warns when no download source is configured and disables replacement triggers', async () => {
		fakeApi({
			'GET /api/v3/library/management/audio-health': POPULATED,
			'GET /api/v3/library/management/audio-health/replacements': {
				...EMPTY_REPLACEMENTS,
				download_source_available: false
			}
		});

		await renderWithQuery(AudioHealthTab, {});
		const banner = page.getByRole('status').filter({
			hasText: 'No download source is configured'
		});
		await expect.element(banner).toBeVisible();
		await expect
			.element(banner.getByRole('link', { name: 'Open Sources settings' }))
			.toHaveAttribute('href', '/settings?tab=sources');

		const row = page.getByRole('listitem').filter({ hasText: 'Weird Fishes' });
		await expect.element(row.getByRole('button', { name: 'Find replacement' })).toBeDisabled();
		await expect.element(row.getByRole('checkbox')).toBeDisabled();
		const bar = page.getByRole('region', { name: 'Bulk audio health actions' });
		await expect.element(bar.getByRole('button', { name: 'Replace selected' })).toBeDisabled();
	});
});
