import '../../../app.css';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';

import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import Page from './+page.svelte';

type Mix = RouteData<'GET /api/v3/library/suggestions'>;

// The page's other lists are not this spec's.
const LOADING = () => new Promise<never>(() => {});

/** The crate's nth mix: one song, named after it. */
function mix(n: number): Mix {
	return {
		items: [
			{
				track_id: `track-${n}`,
				title: `Mix ${n}`,
				artist_name: 'Artist',
				album_id: 'album',
				album_title: 'Album',
				art_missing: true,
				cover_available: false,
				format: 'flac',
				reason: 'recent'
			}
		]
	};
}

beforeEach(() => {
	vi.useFakeTimers({
		toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date']
	});
});

afterEach(() => {
	vi.useRealTimers();
});

const seconds = (n: number) => vi.advanceTimersByTimeAsync(n * 1000);

it('sits still between mixes and loads the next one every 35 seconds, a failed one too', async () => {
	const api = fakeApi({
		'GET /api/v3/library/recently-added': LOADING,
		'GET /api/v3/library/albums': LOADING,
		'GET /api/v3/library/decades': LOADING,
		'GET /api/v3/library/stats': LOADING,
		'GET /api/v3/library/suggestions': () => {
			const n = api.calls('GET /api/v3/library/suggestions').length;
			return n === 3 ? apiError(500, 'INTERNAL_ERROR') : mix(n);
		}
	});
	await renderWithQuery(Page, {});
	await seconds(0.1);
	await expect.element(page.getByText('Mix 1')).toBeVisible();

	// A page that keeps starting the countdown over never gets here.
	await seconds(10);
	await expect.element(page.getByText('Refresh in 25s')).toBeInTheDocument();
	const asked = () => api.calls('GET /api/v3/library/suggestions').length;
	await seconds(24);
	expect(asked()).toBe(1);

	await seconds(1);
	await expect.element(page.getByText('Mix 2')).toBeVisible();
	await seconds(34);
	expect(asked()).toBe(2);
	await seconds(1.2);
	expect(asked()).toBe(3);
	await seconds(35);
	await expect.element(page.getByText('Mix 4')).toBeVisible();
});
