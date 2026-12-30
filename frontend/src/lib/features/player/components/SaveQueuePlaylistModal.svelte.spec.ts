import '../../../../app.css';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';
import type { QueueItem } from '$lib/features/player/playback/types';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

const gotoCalls: string[] = [];

vi.mock('$app/navigation', () => ({
	goto: (href: string) => {
		gotoCalls.push(String(href));
		return Promise.resolve();
	}
}));

vi.mock('$lib/media/lazyImage', () => ({
	lazyImage: () => ({ destroy() {} }),
	resetLazyImage: () => {},
	swapEagerImage: () => {}
}));

vi.mock('$lib/features/player/playback/createSource', () => ({
	ensureSourceModule: async () => undefined,
	createPlaybackSource: () => ({
		type: 'local',
		load: async () => undefined,
		play: () => undefined,
		pause: () => undefined,
		seekTo: () => undefined,
		setVolume: () => undefined,
		getCurrentTime: () => 0,
		getDuration: () => 180,
		isSeekable: () => true,
		destroy: () => undefined,
		onStateChange: () => undefined,
		onReady: () => undefined,
		onError: () => undefined,
		onProgress: () => undefined
	})
}));

import { toAuthUser } from '$lib/features/auth/queries/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { playerDrawer } from '$lib/features/player/state/playerDrawer.svelte';
import { radioSession } from '$lib/features/player/state/radioSession.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import Toaster from '$lib/ui/Toaster.svelte';
import QueueList from './QueueList.svelte';
import SaveQueuePlaylistModal from './SaveQueuePlaylistModal.svelte';

const CREATE = 'POST /api/v3/playlists';
const ADD = 'POST /api/v3/playlists/{playlist_id}/tracks';
const UNMEASURED = {
	track_gain_db: null,
	track_peak: null,
	album_gain_db: null,
	album_peak: null
};

function makeTrack(n: number, overrides: Partial<QueueItem> = {}): QueueItem {
	return {
		trackSourceId: `track-${n}`,
		trackName: `Song ${n}`,
		artistName: 'Artist',
		trackNumber: n + 1,
		albumId: 'album-1',
		albumName: 'Album',
		coverUrl: null,
		sourceType: 'local',
		duration: 180,
		...overrides
	};
}

function createdDetail(id: string, name: string) {
	return {
		id,
		name,
		track_count: 0,
		total_duration: null,
		cover_urls: [],
		custom_cover_url: null,
		source_ref: null,
		created_at: 1767225600,
		updated_at: 1767225600,
		is_public: false,
		is_owner: true,
		is_shared: false,
		can_edit: true,
		can_delete: true,
		owner_name: null,
		is_redacted: false,
		kind: 'own' as const,
		rotation: null,
		tracks: []
	};
}

beforeEach(() => {
	gotoCalls.length = 0;
	localStorage.clear();
	queryClient.clear();
	toastStore.hide();
	radioSession.end();
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Ada',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'Ada'
		})
	);
});

afterEach(() => {
	radioSession.end();
	if (playerStore.shuffleEnabled) playerStore.toggleShuffle();
	playerStore.stop();
	playerDrawer.open = false;
	playerDrawer.sheetOpen = false;
	toastStore.hide();
	queryClient.clear();
});

describe('SaveQueuePlaylistModal', () => {
	it('saves current + upcoming tracks in 2 taps from QueueList and opens the playlist from the toast', async () => {
		const server = fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} },
			'PUT /api/v3/me/play-queue': { changed_at: 1 },
			[CREATE]: ({ body }) => {
				const name = (body as { name: string }).name;
				return createdDetail('pl-new-1', name);
			},
			[ADD]: { tracks: [] }
		});

		playerStore.playQueue(
			[0, 1, 2, 3].map((n) => makeTrack(n)),
			1
		);
		const launch = radioSession.beginLaunch();
		radioSession.start(launch.generation, {
			request: { seed_type: 'genre', seed_id: 'ambient', mode: 'library' },
			ytConfigured: false,
			playedFrom: { kind: 'radio', id: 'genre:ambient' },
			title: 'Late-Night Ambient Radio'
		});
		playerDrawer.open = true;

		const queueView = await renderWithQuery(
			QueueList,
			{ oncleared: () => undefined },
			{ client: queryClient }
		);
		const toasterView = await renderWithQuery(Toaster, {}, { client: queryClient });

		await page.getByRole('button', { name: 'Save queue as playlist' }).click();
		const dialog = page.getByRole('dialog', { name: 'Save queue as playlist' });
		await expect.element(dialog).toBeVisible();

		const nameInput = dialog.getByLabelText('Playlist name');
		await expect.element(nameInput).toHaveValue('Late-Night Ambient Radio');
		await expect.element(dialog.getByRole('radio', { name: 'Upcoming (3)' })).toBeChecked();
		await expect.element(dialog.getByRole('radio', { name: 'All tracks (4)' })).not.toBeChecked();

		await dialog.getByRole('button', { name: 'Save playlist' }).click();
		await expect.element(dialog).not.toBeInTheDocument();

		expect(server.calls(CREATE)).toHaveLength(1);
		expect(server.calls(CREATE)[0]?.body).toEqual({ name: 'Late-Night Ambient Radio' });
		expect(server.calls(ADD)).toHaveLength(1);
		const added = (server.calls(ADD)[0]?.body as { tracks: { track_name: string }[] }).tracks;
		expect(added.map((t) => t.track_name)).toEqual(['Song 1', 'Song 2', 'Song 3']);

		await expect
			.element(page.getByText('Saved "Late-Night Ambient Radio" (3 tracks)'))
			.toBeVisible();
		await page.getByRole('button', { name: 'Open playlist' }).click();
		expect(gotoCalls).toEqual(['/playlists/pl-new-1']);
		expect(playerDrawer.open).toBe(false);

		queueView.unmount();
		toasterView.unmount();
	});

	it('shows the skipped-preview receipt note and saves only savable tracks when switching to Whole session', async () => {
		const server = fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
			'PUT /api/v3/me/play-queue': { changed_at: 1 },
			[CREATE]: ({ body }) => createdDetail('pl-mixed', (body as { name: string }).name),
			[ADD]: { tracks: [] }
		});

		playerStore.playQueue(
			[
				makeTrack(0),
				makeTrack(1, { sourceType: 'preview', isPreview: true, trackName: 'Clip 1' }),
				makeTrack(2),
				makeTrack(3, { sourceType: 'preview', isPreview: true, trackName: 'Clip 2' })
			],
			1
		);

		const view = await renderWithQuery(
			SaveQueuePlaylistModal,
			{ open: true },
			{ client: queryClient }
		);
		const dialog = page.getByRole('dialog', { name: 'Save queue as playlist' });
		await expect.element(dialog).toBeVisible();

		// Upcoming starts at index 1: Clip 1, Song 2, Clip 2 -> 2 previews skipped, 1 track added.
		await expect
			.element(dialog.getByText("2 previews can't be saved - 1 track will be added"))
			.toBeVisible();

		// Switch to All tracks: Song 0, Clip 1, Song 2, Clip 2 -> 2 previews skipped, 2 tracks added.
		await dialog.getByText('All tracks (4)').click();
		await expect
			.element(dialog.getByText("2 previews can't be saved - 2 tracks will be added"))
			.toBeVisible();

		await dialog.getByRole('button', { name: 'Save playlist' }).click();
		await expect.element(dialog).not.toBeInTheDocument();

		const added = (server.calls(ADD)[0]?.body as { tracks: { track_name: string }[] }).tracks;
		expect(added.map((t) => t.track_name)).toEqual(['Song 0', 'Song 2']);
		view.unmount();
	});

	it('disables Save playlist when all tracks in the chosen scope are 30-second previews', async () => {
		fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
			'PUT /api/v3/me/play-queue': { changed_at: 1 }
		});

		playerStore.playQueue(
			[
				makeTrack(0, { sourceType: 'preview', isPreview: true, trackName: 'Preview A' }),
				makeTrack(1, { sourceType: 'preview', isPreview: true, trackName: 'Preview B' })
			],
			0
		);

		const view = await renderWithQuery(
			SaveQueuePlaylistModal,
			{ open: true },
			{ client: queryClient }
		);
		const dialog = page.getByRole('dialog', { name: 'Save queue as playlist' });
		await expect.element(dialog).toBeVisible();
		await expect
			.element(dialog.getByText("30-second previews can't be saved to a playlist"))
			.toBeVisible();
		await expect.element(dialog.getByRole('button', { name: 'Save playlist' })).toBeDisabled();
		view.unmount();
	});

	it('recovers from partial track-add failure on retry without creating a duplicate playlist and chunks >200 tracks', async () => {
		let failSecondChunk = true;
		const server = fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
			'PUT /api/v3/me/play-queue': { changed_at: 1 },
			[CREATE]: ({ body }) => createdDetail('pl-chunked', (body as { name: string }).name),
			[ADD]: () => {
				if (server.calls(ADD).length === 2 && failSecondChunk) {
					return apiError(503, 'SERVER_BUSY', 'Server is busy');
				}
				return { tracks: [] };
			}
		});

		const bigQueue = Array.from({ length: 240 }, (_, i) => makeTrack(i));
		playerStore.playQueue(bigQueue, 0);

		const view = await renderWithQuery(
			SaveQueuePlaylistModal,
			{ open: true },
			{ client: queryClient }
		);
		const toasterView = await renderWithQuery(Toaster, {}, { client: queryClient });
		const dialog = page.getByRole('dialog', { name: 'Save queue as playlist' });
		await expect.element(dialog).toBeVisible();

		// First attempt creates playlist, lands chunk 1 (200), fails chunk 2 (40).
		await dialog.getByRole('button', { name: 'Save playlist' }).click();
		await expect.element(dialog.getByRole('alert')).toBeVisible();
		await expect.element(dialog.getByText(/with 200 tracks added/)).toBeVisible();
		const recoveryLink = dialog.getByRole('link', { name: 'Open playlist' });
		await expect.element(recoveryLink).toBeVisible();
		await expect.element(recoveryLink).toHaveClass(/dn-btn-outline/);
		expect(server.calls(CREATE)).toHaveLength(1);
		expect(server.calls(ADD)).toHaveLength(2);
		expect((server.calls(ADD)[0]?.body as { tracks: unknown[] }).tracks).toHaveLength(200);
		expect((server.calls(ADD)[1]?.body as { tracks: unknown[] }).tracks).toHaveLength(40);

		// Retry only sends the remaining 40 tracks and never creates a second playlist.
		failSecondChunk = false;
		await dialog.getByRole('button', { name: 'Retry adding tracks' }).click();
		await expect.element(dialog).not.toBeInTheDocument();
		expect(server.calls(CREATE)).toHaveLength(1);
		expect(server.calls(ADD)).toHaveLength(3);
		expect((server.calls(ADD)[2]?.body as { tracks: unknown[] }).tracks).toHaveLength(40);
		await expect.element(page.getByText(/Saved ".*" \(240 tracks\)/)).toBeVisible();

		view.unmount();
		toasterView.unmount();
	});

	it('fits cleanly at 320px and 390px with a 3-digit upcoming count, 44px touch targets, and no SegmentedChoice overflow', async () => {
		const prevWidth = window.innerWidth;
		const prevHeight = window.innerHeight;
		try {
			fakeApi({
				'GET /api/v3/library/tracks/{id}/loudness': UNMEASURED,
				'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} },
				'PUT /api/v3/me/play-queue': { changed_at: 1 }
			});

			const bigQueue = Array.from({ length: 241 }, (_, n) => makeTrack(n));
			playerStore.playQueue(bigQueue, 0);

			for (const width of [390, 320]) {
				await page.viewport(width, 844);
				const view = await renderWithQuery(
					QueueList,
					{ oncleared: () => undefined },
					{ client: queryClient }
				);

				await expect.element(page.getByText('240 upcoming')).toBeVisible();
				const trigger = page.getByRole('button', { name: 'Save queue as playlist' });
				const clearBtn = page.getByRole('button', { name: 'Clear' });
				await expect.element(trigger).toBeVisible();
				await expect.element(clearBtn).toBeVisible();

				const triggerRect = trigger.element().getBoundingClientRect();
				expect(triggerRect.width).toBeGreaterThanOrEqual(44);
				expect(triggerRect.height).toBeGreaterThanOrEqual(44);
				expect(clearBtn.element().getBoundingClientRect().right).toBeLessThanOrEqual(width + 1);
				expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(width);

				await trigger.click();
				const dialog = page.getByRole('dialog', { name: 'Save queue as playlist' });
				await expect.element(dialog).toBeVisible();

				const box = dialog.element().querySelector('.modal-box') as HTMLElement | null;
				expect(box).not.toBeNull();
				expect(box!.scrollWidth).toBeLessThanOrEqual(box!.clientWidth + 1);

				const radiogroup = dialog.getByRole('radiogroup', { name: 'Tracks to include' }).element();
				expect(radiogroup.scrollWidth).toBeLessThanOrEqual(radiogroup.clientWidth + 1);

				await dialog.getByRole('button', { name: 'Cancel' }).click();
				await expect.element(dialog).not.toBeInTheDocument();
				view.unmount();
			}
		} finally {
			await page.viewport(prevWidth, prevHeight);
		}
	});
});
