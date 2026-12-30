import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';

import { playerStore } from '$lib/features/player/state/player.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { dragSeekBar, expectSeekNear, playSeekableTrack, seekBar } from '$lib/test/seekBar';
import { deckVisualiserMode } from './deckVisualiserMode.svelte';
import DeckVisualiser from './DeckVisualiser.svelte';
import { recordLook } from './recordLook.svelte';
import Turntable from './Turntable.svelte';

const noop = () => {};
const props = {
	stats: null,
	reducedMotion: true,
	onDropPlay: noop,
	onDropAlbum: noop,
	onPlayAll: noop,
	onShuffleAll: noop,
	onSurprise: noop,
	onOpenQueue: noop,
	onOpenSound: noop
};

describe('the Listening Room deck', () => {
	beforeEach(async () => {
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' },
			'GET /api/v3/library/tracks': { total: 0, next: null, items: [] },
			'GET /api/v3/library/tracks/{id}': apiError(404, 'NOT_FOUND'),
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
		});
		await playSeekableTrack();
	});

	afterEach(() => {
		if (recordLook.coloured) recordLook.toggle();
		deckVisualiserMode.set('spectrum');
		playerStore.stop();
		authStore.clear();
		localStorage.clear();
		vi.restoreAllMocks();
	});

	it('seeks to where a drag lets go', async () => {
		await renderWithQuery(Turntable, props);
		const bar = await seekBar();
		await dragSeekBar(bar, 0.75);
		await expectSeekNear(150);
	});

	it('toggles coloured vinyl and stores the choice', async () => {
		authStore.setUser({
			id: 'deck-user',
			display_name: 'Deck',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'deck',
			username_display: 'Deck',
			providers: ['local']
		});
		await renderWithQuery(Turntable, props);
		const btn = page.getByRole('button', { name: 'Colour the record' });
		await expect.element(btn).toHaveAttribute('aria-pressed', 'false');
		await btn.click();
		await expect.element(btn).toHaveAttribute('aria-pressed', 'true');
		expect(localStorage.getItem('droppedneedle_deck_record_colour:deck-user')).toBe('true');
	});

	it('switches between Spectrum and Stereo VU visualiser modes, keeps Lyrics toggle visible without lyrics, and skips rAF on 30s previews', async () => {
		authStore.setUser({
			id: 'deck-user',
			display_name: 'Deck',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'deck',
			username_display: 'Deck',
			providers: ['local']
		});
		const view = await renderWithQuery(Turntable, props);

		await expect.element(page.getByRole('button', { name: 'Toggle lyrics' })).toBeVisible();
		await expect.element(page.getByRole('radio', { name: 'Spectrum' })).toBeChecked();

		await page.getByRole('radio', { name: 'VU' }).click();
		await expect.element(page.getByRole('radio', { name: 'VU' })).toBeChecked();
		expect(localStorage.getItem('droppedneedle_deck_visualiser:deck-user')).toBe('"vu"');
		view.unmount();

		// Playing an unrouted 30s preview must not schedule DeckVisualiser rAF frames.
		vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue({
			albumId: 'alb',
			albumName: 'Album',
			artistName: 'Artist',
			coverUrl: null,
			sourceType: 'preview',
			isPreview: true,
			trackName: 'Sample'
		});
		vi.spyOn(playerStore, 'isPlaying', 'get').mockReturnValue(true);
		const rafSpy = vi.spyOn(window, 'requestAnimationFrame');
		await renderWithQuery(DeckVisualiser, { reducedMotion: false, mode: 'vu' });
		await new Promise((r) => setTimeout(r, 40));
		expect(rafSpy).not.toHaveBeenCalled();
	});

	it('links the genre of the playing library track beside audio quality', async () => {
		authStore.setUser({
			id: 'deck-user',
			display_name: 'Deck',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'deck',
			username_display: 'Deck',
			providers: ['local']
		});
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' },
			'GET /api/v3/library/tracks': { total: 0, next: null, items: [] },
			'GET /api/v3/library/tracks/{id}': {
				id: 't1',
				title: 'Track',
				album_id: 'album-1',
				album_title: 'Album',
				artist_id: 'artist-1',
				artist_name: 'Artist',
				album_artist_id: 'artist-1',
				album_artist_name: 'Artist',
				row_revision: 1,
				disc_number: 1,
				track_number: 1,
				year: 2024,
				genre: 'Post-Punk',
				duration_seconds: 200,
				format: 'flac',
				bit_rate: null,
				sample_rate: 44100,
				bit_depth: 16,
				channels: 2,
				file_size_bytes: 1024,
				date_added: 1,
				cover_available: true,
				art_missing: false,
				favorite: false,
				place: 'yours'
			},
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
		});
		await renderWithQuery(Turntable, props);
		await expect
			.element(page.getByRole('link', { name: 'Post-Punk' }))
			.toHaveAttribute('href', '/genre?name=Post-Punk');
	});
});
