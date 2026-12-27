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
});
