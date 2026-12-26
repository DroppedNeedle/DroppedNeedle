import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';

import { playerStore } from '$lib/features/player/state/player.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { dragSeekBar, expectSeekNear, playSeekableTrack, seekBar } from '$lib/test/seekBar';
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
});
