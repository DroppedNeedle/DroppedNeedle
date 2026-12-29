import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import SoundMapTab from './SoundMapTab.svelte';

const MAP_DATA: RouteData<'GET /api/v3/sound/map'> = {
	album_ids: ['al-1', 'al-2', 'al-3', 'al-4', 'al-5'],
	xs: [10000, 22000, 34000, 46000, 56000],
	ys: [12000, 25000, 38000, 20000, 52000],
	primary_tags: [0, 9, 11, 2, 0],
	curated_masks: [1 | (1 << 9), 1 << 9, 1 << 11, 1 << 2, 1],
	artist_groups: [0, 1, 2, 1, 0],
	track_counts: [10, 8, 12, 9, 11],
	release_years: [2018, 2020, 2022, 1998, 2024],
	album_dr_scores: [11.2, 8.4, 6.1, 12.5, null],
	user_play_counts: [12, 3, 0, 5, 0],
	user_last_played_at: [1_700_000_000_000, 1_690_000_000_000, null, 1_680_000_000_000, null],
	tag_labels: [
		'Mellow',
		'Chill',
		'Ambient',
		'Sad',
		'Happy',
		'Party',
		'Dance',
		'Experimental',
		'Acoustic',
		'Instrumental',
		'Guitar',
		'Electronic'
	],
	regions: [{ label: 'Mellow', slug: 'mellow', x: 18000, y: 18000, album_count: 3 }]
};

describe('SoundMapTab dynamic canvas import resilience', () => {
	beforeEach(() => {
		signInAs('user', { id: 'user-1' });
	});

	it('shows inline retry UI when the canvas chunk fails and recovers cleanly on retry', async () => {
		fakeApi({
			'GET /api/v3/sound/map': MAP_DATA
		});

		const loadCanvas = vi
			.fn()
			.mockRejectedValueOnce(new Error('Failed to fetch dynamically imported module'))
			.mockImplementationOnce(async () => (await import('./SoundMapCanvas.svelte')).default);

		await renderWithQuery(SoundMapTab, {
			view: 'mine',
			spotlightTags: [],
			initialAlbumId: '',
			journeyFromId: '',
			journeyToId: '',
			journeySteps: 7,
			enabled: true,
			ontagschange: () => {},
			onalbumchange: () => {},
			onopenjourney: () => {},
			onclearroute: () => {},
			loadCanvas
		});

		const alert = page.getByRole('alert');
		await expect.element(alert).toBeVisible();
		await expect.element(alert.getByText("Couldn't load the Sound Map canvas.")).toBeVisible();

		await alert.getByRole('button', { name: 'Try again' }).click();
		await expect.element(page.getByRole('application', { name: /2D Sound Map/i })).toBeVisible();
		expect(loadCanvas).toHaveBeenCalledTimes(2);
	});

	it('focuses the deep-linked album, highlights the target track in the inspector, and clears highlight on another album', async () => {
		fakeApi({
			'GET /api/v3/sound/map': MAP_DATA,
			'POST /api/v3/sound/map/inspect': ({ body }) => {
				const ids = (body as { album_ids: string[] }).album_ids ?? [];
				return {
					albums: ids.map((id) => ({
						album_id: id,
						title: id === 'al-2' ? 'Slow Air' : `Album ${id}`,
						artist_id: `ar-${id}`,
						artist_name: 'Still Corners',
						year: 2018,
						track_count: 2,
						analysed_count: 2,
						art_missing: true,
						place: 'yours' as const,
						playable: true,
						sample_track_id: 'tr-1',
						top_tags: ['mellow' as const]
					}))
				};
			},
			'GET /api/v3/library/albums/{id}/tracks': {
				items: [
					{
						id: 'tr-1',
						album_id: 'al-2',
						album_title: 'Slow Air',
						artist_id: 'ar-al-2',
						artist_name: 'Still Corners',
						album_artist_id: 'ar-al-2',
						album_artist_name: 'Still Corners',
						title: 'In the Middle of the Night',
						disc_number: 1,
						track_number: 1,
						duration_seconds: 224,
						format: 'flac',
						file_size_bytes: 1024,
						favorite: false,
						cover_available: false,
						art_missing: true,
						place: 'yours' as const,
						row_revision: 1
					},
					{
						id: 'tr-2',
						album_id: 'al-2',
						album_title: 'Slow Air',
						artist_id: 'ar-al-2',
						artist_name: 'Still Corners',
						album_artist_id: 'ar-al-2',
						album_artist_name: 'Still Corners',
						title: 'The Message',
						disc_number: 1,
						track_number: 2,
						duration_seconds: 211,
						format: 'flac',
						file_size_bytes: 1024,
						favorite: false,
						cover_available: false,
						art_missing: true,
						place: 'yours' as const,
						row_revision: 1
					}
				],
				total: 2,
				offset: 0,
				limit: 500,
				verified_track_ids: []
			},
			'GET /api/v3/library/albums': {
				items: [
					{
						id: 'al-3',
						title: 'Other Album',
						artist_id: 'ar-al-3',
						artist_name: 'Other Artist',
						identity_state: 'local_only',
						guess_contradicted: false,
						is_compilation: false,
						track_count: 8,
						total_duration_seconds: 1800,
						total_size_bytes: 1024,
						format: 'flac',
						cover_available: false,
						art_missing: true,
						favorite: false,
						place: 'yours' as const
					}
				],
				total: 1,
				next: null
			}
		});

		await renderWithQuery(SoundMapTab, {
			view: 'mine',
			spotlightTags: [],
			initialAlbumId: 'al-2',
			initialTrackId: 'tr-2',
			journeyFromId: '',
			journeyToId: '',
			journeySteps: 7,
			enabled: true,
			ontagschange: () => {},
			onalbumchange: () => {},
			onopenjourney: () => {},
			onclearroute: () => {}
		});

		const tracksRegion = page.getByRole('region', { name: 'Album tracks' });
		await expect.element(tracksRegion).toBeVisible();
		await expect.element(tracksRegion).toHaveAttribute('data-theme', 'light');
		const targetRow = tracksRegion.getByRole('listitem').filter({ hasText: 'The Message' });
		await expect.element(targetRow).toHaveAttribute('aria-current', 'true');
		const otherRow = tracksRegion
			.getByRole('listitem')
			.filter({ hasText: 'In the Middle of the Night' });
		await expect.element(otherRow).not.toHaveAttribute('aria-current');

		// Selecting another album via jump search clears the track highlight.
		await page.getByRole('searchbox', { name: 'Find album on map' }).fill('Other');
		await page.getByRole('button', { name: /Other Album/ }).click();
		await expect.element(page.getByRole('heading', { name: 'Album al-3' })).toBeVisible();
		await expect.element(tracksRegion).not.toBeInTheDocument();
	});
});
