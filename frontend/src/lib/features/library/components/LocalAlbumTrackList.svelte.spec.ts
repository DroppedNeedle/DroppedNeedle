import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const mockGoto = vi.fn();
vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args)
}));

import { playerStore } from '$lib/features/player/state/player.svelte';
import { soundTrackMenuItems } from '$lib/features/sound/state/soundMenu';
import { makeTrack } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import LocalAlbumTrackList from './LocalAlbumTrackList.svelte';

const tracks = [
	makeTrack({
		id: 'tr-1',
		album_id: 'al-1',
		title: 'Harbour Mist',
		disc_number: 1,
		track_number: 1,
		duration_seconds: 205
	}),
	makeTrack({
		id: 'tr-2',
		album_id: 'al-1',
		title: 'Low Tide',
		disc_number: 1,
		track_number: 2,
		duration_seconds: 190
	})
];

describe('LocalAlbumTrackList', () => {
	beforeEach(() => {
		mockGoto.mockReset();
		playerStore.stop();
	});

	it('renders unified TrackPlayCell controls, active now-playing indicator, and See on Sound Map menu action', async () => {
		const playSpy = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});
		try {
			await renderWithQuery(LocalAlbumTrackList, {
				tracks,
				framed: false,
				getTrackMenuItems: (track) =>
					soundTrackMenuItems(track.id, true, {
						title: track.title,
						artist_name: track.artist_name,
						album_id: track.album_id,
						album_title: track.album_title
					})
			});

			await expect.element(page.getByText('Harbour Mist')).toBeVisible();
			await page.getByRole('button', { name: 'Play Harbour Mist' }).click();
			expect(playSpy).toHaveBeenCalledTimes(1);

			const menuTriggers = await page.getByLabelText('More actions').all();
			await menuTriggers[0].click();
			await page.getByRole('menuitem', { name: 'See on Sound Map' }).click();
			expect(mockGoto).toHaveBeenCalledWith(
				'/sound?tab=map&album=al-1&track=tr-1',
				expect.objectContaining({
					state: expect.objectContaining({
						soundSeedTrack: expect.objectContaining({ id: 'tr-1', album_id: 'al-1' })
					})
				})
			);
		} finally {
			playSpy.mockRestore();
		}
	});

	it('disables TrackPlayCell when the album is not playable', async () => {
		await renderWithQuery(LocalAlbumTrackList, {
			tracks: [tracks[0]],
			playable: false
		});
		await expect.element(page.getByRole('button', { name: 'Play Harbour Mist' })).toBeDisabled();
	});

	it('pauses the active playing track and resumes when paused instead of restarting the queue', async () => {
		const playSpy = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});
		const toggleSpy = vi.spyOn(playerStore, 'togglePlay').mockImplementation(() => {});
		const nowPlayingSpy = vi.spyOn(playerStore, 'nowPlaying', 'get').mockReturnValue({
			albumId: 'al-1',
			albumName: 'Harbour',
			artistName: 'Artist',
			trackName: 'Harbour Mist',
			coverUrl: null,
			sourceType: 'local',
			trackSourceId: 'tr-1'
		});
		const currentItemSpy = vi.spyOn(playerStore, 'currentQueueItem', 'get').mockReturnValue({
			trackSourceId: 'tr-1',
			trackName: 'Harbour Mist',
			artistName: 'Artist',
			trackNumber: 1,
			discNumber: 1,
			albumId: 'al-1',
			albumName: 'Harbour',
			coverUrl: null,
			sourceType: 'local'
		});
		let playingNow = true;
		const isPlayingSpy = vi
			.spyOn(playerStore, 'isPlaying', 'get')
			.mockImplementation(() => playingNow);

		try {
			const view = await renderWithQuery(LocalAlbumTrackList, {
				tracks,
				framed: false
			});

			const pauseBtn = page.getByRole('button', { name: 'Pause Harbour Mist' });
			await expect.element(pauseBtn).toHaveAttribute('aria-pressed', 'true');
			await pauseBtn.click();
			expect(toggleSpy).toHaveBeenCalledTimes(1);
			expect(playSpy).not.toHaveBeenCalled();

			view.unmount();
			playingNow = false;

			await renderWithQuery(LocalAlbumTrackList, {
				tracks,
				framed: false
			});
			const resumeBtn = page.getByRole('button', { name: 'Play Harbour Mist' });
			await expect.element(resumeBtn).toHaveAttribute('aria-pressed', 'false');
			await resumeBtn.click();
			expect(toggleSpy).toHaveBeenCalledTimes(2);
			expect(playSpy).not.toHaveBeenCalled();
		} finally {
			playSpy.mockRestore();
			toggleSpy.mockRestore();
			nowPlayingSpy.mockRestore();
			currentItemSpy.mockRestore();
			isPlayingSpy.mockRestore();
		}
	});
});
