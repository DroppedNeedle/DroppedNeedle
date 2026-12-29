import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { AudioHealthResponse } from '../queries/AudioHealthQueries.svelte';
import AudioHealthTab from './AudioHealthTab.svelte';

const POPULATED: AudioHealthResponse = {
	items: [
		{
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
			sample_rate: 44100
		},
		{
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
			sample_rate: 44100
		}
	],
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

describe('AudioHealthTab', () => {
	beforeEach(() => {
		localStorage.clear();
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

	afterEach(() => {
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

		await page.getByRole('button', { name: 'Re-measure' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/library/management/audio-health/remeasure').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/library/management/audio-health/remeasure')[0].body).toEqual({
			track_ids: ['trk-md5']
		});
		first.unmount();

		fakeApi({
			'GET /api/v3/library/management/audio-health': CLEAN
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
					sample_rate: 44100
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
								tracks: [POPULATED.items[1]]
							}
						]
					};
				}
				return playbackFailResp;
			},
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
});
