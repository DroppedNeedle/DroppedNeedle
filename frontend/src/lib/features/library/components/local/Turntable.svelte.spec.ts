import { afterEach, beforeEach, describe, it, vi } from 'vitest';

import { playerStore } from '$lib/features/player/state/player.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { dragSeekBar, expectSeekNear, playSeekableTrack, seekBar } from '$lib/test/seekBar';
import Turntable from './Turntable.svelte';

const noop = () => {};

describe("the deck's seek bar", () => {
	beforeEach(async () => {
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/library/tracks/{id}/lyrics': { is_synced: false, lines: [], text: '' }
		});
		await playSeekableTrack();
	});

	afterEach(() => {
		playerStore.stop();
		vi.restoreAllMocks();
	});

	it('seeks to where a drag lets go', async () => {
		await renderWithQuery(Turntable, {
			stats: null,
			reducedMotion: true,
			onDropPlay: noop,
			onDropAlbum: noop,
			onPlayAll: noop,
			onShuffleAll: noop,
			onSurprise: noop,
			onOpenQueue: noop,
			onOpenSound: noop
		});
		const bar = await seekBar();
		await dragSeekBar(bar, 0.75);
		await expectSeekNear(150);
	});
});
