import '../../../app.css';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';

import Player from '$lib/features/player/components/Player.svelte';
import { deckFocus } from '$lib/features/player/state/deckFocus.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { playerDrawer } from '$lib/features/player/state/playerDrawer.svelte';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { playSeekableTrack } from '$lib/test/seekBar';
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
	playerDrawer.open = false;
	playerDrawer.tab = 'queue';
	playerStore.stop();
	deckFocus.set(false);
	vi.useRealTimers();
});

const seconds = (n: number) => vi.advanceTimersByTimeAsync(n * 1000);

it('sits still between mixes and loads the next one every 35 seconds, a failed one too', async () => {
	const api = fakeApi({
		'GET /api/v3/library/recently-added': LOADING,
		'GET /api/v3/library/albums': LOADING,
		'GET /api/v3/library/decades': LOADING,
		'GET /api/v3/library/stats': LOADING,
		'GET /api/v3/me/section-prefs': LOADING,
		'GET /api/v3/library/tracks/{id}/loudness': {},
		'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' },
		'GET /api/v3/library/tracks/{id}': apiError(404, 'NOT_FOUND'),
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

	// The Room's Sound button and the player bar's Queue button share one drawer.
	vi.useRealTimers();
	await playSeekableTrack();
	await renderWithQuery(Player, {});
	await page.getByRole('button', { name: 'Open sound' }).click();
	const soundDialog = page.getByRole('dialog', { name: 'Sound' });
	await expect.element(soundDialog).toBeVisible();
	await expect
		.element(soundDialog.getByRole('tab', { name: 'Sound', selected: true }))
		.toBeVisible();

	// With the deck scrolled out of view, the bar shows and drives the same single drawer.
	deckFocus.set(false);
	await page.getByRole('button', { name: 'Toggle queue' }).click();
	const queueDialog = page.getByRole('dialog', { name: 'Queue' });
	await expect.element(queueDialog).toBeVisible();
	await expect
		.element(queueDialog.getByRole('tab', { name: 'Queue', selected: true }))
		.toBeVisible();
	expect(page.getByRole('dialog').elements()).toHaveLength(1);

	// Scrolling the deck in and out of view keeps that drawer open.
	deckFocus.set(true);
	await expect.element(queueDialog).toBeVisible();
	deckFocus.set(false);
	await expect.element(queueDialog).toBeVisible();

	// Close the Queue drawer, then open the same single PlayerDrawer on Lyrics from the Turntable.
	await userEvent.keyboard('{Escape}');
	await expect.element(queueDialog).not.toBeInTheDocument();

	deckFocus.set(true);
	const lyricsBtn = page.getByRole('button', { name: 'Toggle lyrics' });
	await expect.element(lyricsBtn).toBeVisible();
	await expect.element(lyricsBtn).toHaveAttribute('aria-expanded', 'false');
	await lyricsBtn.click();
	const lyricsDialog = page.getByRole('dialog', { name: 'Lyrics' });
	await expect.element(lyricsDialog).toBeVisible();
	await expect
		.element(lyricsDialog.getByRole('tab', { name: 'Lyrics', selected: true }))
		.toBeVisible();
	expect(page.getByRole('dialog').elements()).toHaveLength(1);
	await expect.element(lyricsBtn).toHaveAttribute('aria-expanded', 'true');

	// Escape closes the shared Lyrics drawer and restores focus to the Turntable button.
	await userEvent.keyboard('{Escape}');
	await expect.element(lyricsDialog).not.toBeInTheDocument();
	await expect.element(lyricsBtn).toHaveAttribute('aria-expanded', 'false');
	await expect.element(lyricsBtn).toHaveFocus();
});

it('links unmatched local album tiles and local artists to their local routes', async () => {
	vi.useRealTimers();
	fakeApi({
		'GET /api/v3/library/recently-added': {
			items: [
				{
					id: 'local-album-42',
					title: 'Basement Tape',
					artist_id: 'local-artist-7',
					artist_name: 'Unmatched Band',
					artist_mbid: null,
					release_group_mbid: null,
					guess_contradicted: false,
					year: 1999,
					track_count: 6,
					total_size_bytes: 40_000_000,
					format: 'flac',
					cover_available: false,
					art_missing: true,
					date_added: 1_700_000_000
				}
			],
			total: 1,
			next_cursor: null
		} as unknown as RouteData<'GET /api/v3/library/recently-added'>,
		'GET /api/v3/library/albums': {
			items: [],
			total: 0,
			next_cursor: null
		} as unknown as RouteData<'GET /api/v3/library/albums'>,
		'GET /api/v3/library/decades': { items: [] },
		'GET /api/v3/library/stats': LOADING,
		'GET /api/v3/me/section-prefs': LOADING,
		'GET /api/v3/library/suggestions': { items: [] }
	});

	await renderWithQuery(Page, {});

	await expect
		.element(page.getByRole('link', { name: 'Basement Tape' }))
		.toHaveAttribute('href', '/album/local-album-42');
	await expect
		.element(page.getByRole('link', { name: 'Unmatched Band' }))
		.toHaveAttribute('href', '/artist/local-artist-7');
});
