import '../../../../app.css';
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';

// Keep album covers on their initial source: these specs have no image server.
vi.mock('$lib/media/lazyImage', () => ({
	lazyImage: () => ({ destroy() {} }),
	resetLazyImage: () => {},
	swapEagerImage: () => {}
}));

import { launchRadio } from '$lib/features/player/playback/launchRadio';
import type { QueueItem } from '$lib/features/player/playback/types';
import { jamDrawer } from '$lib/features/jam/state/jamDrawer.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { playerDrawer } from '$lib/features/player/state/playerDrawer.svelte';
import { scrobbleManager } from '$lib/features/player/state/scrobble.svelte';
import { skipByRating } from '$lib/features/player/state/skipByRating.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type FakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { dragSeekBar, expectSeekNear, playSeekableTrack, seekBar } from '$lib/test/seekBar';
import Toaster from '$lib/ui/Toaster.svelte';
import Player from './Player.svelte';

function dispatchTouch(
	target: Element,
	type: 'touchstart' | 'touchend',
	x: number,
	y: number
): void {
	const touch = { clientX: x, clientY: y, identifier: 1, target } as unknown as Touch;
	const event = new Event(type, { bubbles: true, cancelable: true }) as unknown as TouchEvent;
	Object.defineProperty(event, 'touches', { value: type === 'touchstart' ? [touch] : [] });
	Object.defineProperty(event, 'changedTouches', { value: [touch] });
	target.dispatchEvent(event);
}

const ADA = toAuthUser({
	id: 'user-1',
	display_name: 'Ada',
	role: 'user',
	email: null,
	avatar_url: null,
	username: 'ada',
	username_display: 'Ada'
});

describe('MobileNowPlayingSheet and calm mobile mini-bar', () => {
	let prevWidth = 1280;
	let prevHeight = 800;
	let api: FakeApi;

	beforeEach(async () => {
		prevWidth = window.innerWidth;
		prevHeight = window.innerHeight;
		authStore.setUser(ADA);
		await playSeekableTrack();
		await page.viewport(390, 844);
		api = fakeApi({
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/library/tracks/{id}/lyrics': {
				is_synced: true,
				lines: [{ start_seconds: 0, text: 'First synced line' }],
				text: 'First synced line'
			},
			'GET /api/v3/me/section-prefs': { pages: {} },
			'GET /api/v3/library/tracks': { total: 0, next: null, items: [] },
			'GET /api/v3/library/tracks/{id}': apiError(404, 'NOT_FOUND'),
			'PUT /api/v3/me/play-queue': { changed_at: 1 },
			'POST /api/v3/ratings/lookup': { albums: {}, artists: {}, tracks: {} }
		});
	});

	afterEach(async () => {
		jamDrawer.open = false;
		playerDrawer.open = false;
		playerDrawer.sheetOpen = false;
		playerDrawer.sheetTab = 'playing';
		playerDrawer.tab = 'queue';
		skipByRating.turnOff();
		for (let i = 0; i < 3 && playerStore.repeatMode !== 'off'; i++) playerStore.cycleRepeat();
		if (playerStore.shuffleEnabled) playerStore.toggleShuffle();
		playerStore.stop();
		toastStore.hide();
		authStore.clear();
		document.body.classList.remove('overflow-hidden');
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
		await page.viewport(prevWidth, prevHeight);
	});

	it('shows the clock icon for a tracking scrobble in the Now Playing sheet', async () => {
		vi.spyOn(scrobbleManager, 'enabled', 'get').mockReturnValue(true);
		vi.spyOn(scrobbleManager, 'status', 'get').mockReturnValue('tracking');
		vi.spyOn(scrobbleManager, 'tooltip', 'get').mockReturnValue('Tracking');
		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet).toBeVisible();
		const chip = sheet.getByText('Tracking', { exact: true });
		await expect.element(chip).toBeVisible();
		expect(chip.element().getElementsByTagName('svg')[0]?.getAttribute('class')).toContain(
			'lucide-clock'
		);
	});

	it('renders the calm mini-bar, opens via tap or upward swipe, ignores action swipes, and collapses via header swipe or Escape', async () => {
		await renderWithQuery(Player, {});

		const trigger = page.getByRole('button', { name: 'Open Now Playing' });
		await expect.element(trigger).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Expand player' })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Close player' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('button', { name: /Toggle queue/ }))
			.not.toBeInTheDocument();
		expect(document.querySelector('.dn-player__hairline-fill')).not.toBeNull();

		// Swiping up from Play/Next action buttons must not open the sheet.
		const nextBtn = page.getByRole('button', { name: 'Next' }).element();
		dispatchTouch(nextBtn, 'touchstart', 300, 740);
		dispatchTouch(nextBtn, 'touchend', 300, 680);
		expect(page.getByRole('dialog').query()).toBeNull();

		// Swiping up on the expand trigger opens the sheet.
		const triggerEl = trigger.element();
		dispatchTouch(triggerEl, 'touchstart', 120, 740);
		dispatchTouch(triggerEl, 'touchend', 120, 680);
		const sheet = page.getByRole('dialog');
		await expect.element(sheet).toBeVisible();
		await expect.element(sheet).toHaveAttribute('aria-modal', 'true');
		expect(document.body.classList.contains('overflow-hidden')).toBe(true);

		// Downward swipe on the sheet header collapses it.
		const header = sheet.element().querySelector('header');
		expect(header).not.toBeNull();
		dispatchTouch(header!, 'touchstart', 180, 30);
		dispatchTouch(header!, 'touchend', 180, 110);
		await expect.element(sheet).not.toBeInTheDocument();
		expect(document.body.classList.contains('overflow-hidden')).toBe(false);

		// Opening via click, trapping Tab focus, and collapsing with Escape restores focus.
		triggerEl.focus();
		await trigger.click();
		await expect.element(page.getByRole('dialog')).toBeVisible();
		await userEvent.keyboard('{Shift>}{Tab}{/Shift}');
		expect(page.getByRole('dialog').element().contains(document.activeElement)).toBe(true);
		await userEvent.keyboard('{Escape}');
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		await expect.poll(() => document.activeElement).toBe(triggerEl);
	});

	it('wires Seek, Shuffle, Repeat, Heart/5-star marks, and Skip-by-rating popover Escape isolation', async () => {
		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet).toBeVisible();

		// Seek works inside the Playing tab.
		await dragSeekBar(await seekBar(), 0.5);
		await expectSeekNear(100);

		// Shuffle toggles aria-pressed.
		const shuffle = sheet.getByRole('button', { name: 'Toggle shuffle' });
		await expect.element(shuffle).toHaveAttribute('aria-pressed', 'false');
		await shuffle.click();
		await expect.element(shuffle).toHaveAttribute('aria-pressed', 'true');

		// Repeat cycles off -> queue -> this track -> off.
		await sheet.getByRole('button', { name: 'Repeat: off' }).click();
		await expect
			.element(sheet.getByRole('button', { name: 'Repeat: queue' }))
			.toHaveAttribute('aria-pressed', 'true');
		await sheet.getByRole('button', { name: 'Repeat: queue' }).click();
		await sheet.getByRole('button', { name: 'Repeat: this track' }).click();
		await expect
			.element(sheet.getByRole('button', { name: 'Repeat: off' }))
			.toHaveAttribute('aria-pressed', 'false');

		// Heart and 5-star marks are visible on phone widths.
		await expect.element(sheet.getByRole('button', { name: 'Add to favourites' })).toBeVisible();
		await expect.element(sheet.getByRole('group', { name: /Track/i })).toBeVisible();

		// Skip-by-rating popover opens; Escape closes only the popover, keeping the sheet open.
		const floorBtn = sheet.getByRole('button', { name: 'Skip by rating' });
		await floorBtn.click();
		const pop = page.getByRole('dialog', { name: 'Skip by rating' });
		await expect.element(pop).toBeVisible();
		await userEvent.keyboard('{Escape}');
		await expect.element(pop).not.toBeInTheDocument();
		await expect.element(sheet).toBeVisible();

		// Stop and close player stops playback and unlocks body scroll.
		await sheet.getByRole('button', { name: 'Stop and close player' }).click();
		await expect.element(sheet).not.toBeInTheDocument();
		expect(playerStore.isPlayerVisible).toBe(false);
		expect(document.body.classList.contains('overflow-hidden')).toBe(false);
	});

	it('switches Playing, Up Next, Lyrics, and Sound tabs, hides Lyrics when absent, and shows Undo toast on Clear', async () => {
		const extra: QueueItem = {
			trackSourceId: 'track-2',
			trackName: 'Second Song',
			artistName: 'Artist',
			trackNumber: 2,
			albumId: 'album-1',
			albumName: 'Album',
			coverUrl: null,
			sourceType: 'local',
			format: 'flac',
			duration: 180
		};
		playerStore.applyQueueEdit({ insertAt: 1, insert: [extra], recordUndo: false });

		await renderWithQuery(Player, {});
		await renderWithQuery(Toaster, {});
		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet).toBeVisible();

		await expect.element(sheet.getByRole('tab', { name: 'Lyrics' })).toBeVisible();
		await sheet.getByRole('tab', { name: 'Lyrics' }).click();
		await expect.element(sheet.getByText('First synced line')).toBeVisible();

		await sheet.getByRole('tab', { name: 'Sound' }).click();
		await expect.element(sheet.getByRole('heading', { name: 'Between songs' })).toBeVisible();

		await sheet.getByRole('tab', { name: /Up Next/ }).click();
		await expect.element(sheet.getByText('Second Song')).toBeVisible();

		// Clearing upcoming queue returns to Playing and shows Undo toast above the sheet.
		await sheet.getByRole('button', { name: 'Clear' }).click();
		await expect
			.element(sheet.getByRole('tab', { name: 'Playing' }))
			.toHaveAttribute('aria-selected', 'true');
		await expect.element(page.getByText('Upcoming queue cleared')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Undo' })).toBeVisible();
	});

	it('keeps the Lyrics tab visible and shows the empty state when the playing track has no lyrics', async () => {
		api.use({
			'GET /api/v3/library/tracks/{id}/lyrics': () => apiError(404, 'NOT_FOUND', 'Not found')
		});
		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet).toBeVisible();
		const lyricsTab = sheet.getByRole('tab', { name: 'Lyrics' });
		await expect.element(lyricsTab).toBeVisible();
		await lyricsTab.click();
		await expect.element(lyricsTab).toHaveAttribute('aria-selected', 'true');
		await expect.element(sheet.getByText("Lyrics aren't available for this track.")).toBeVisible();
	});

	it('steers a radio station track from Playing', async () => {
		api.use({
			'POST /api/v3/discover/radio/plan': {
				title: 'Radio',
				tracks: [
					{
						track_name: 'Song 1',
						artist_name: 'Julie Christmas',
						artist_mbid: '',
						in_library: true,
						local_file_id: 't1',
						file_format: 'mp3',
						duration_s: 200,
						reason: {
							kind: 'sounds_like',
							line: 'Sounds close to Supernatural',
							seed_name: 'Supernatural',
							seed_track_id: 'seed',
							closeness: 'close'
						}
					},
					{
						track_name: 'Song 2',
						artist_name: 'Julie Christmas',
						artist_mbid: '',
						in_library: true,
						local_file_id: 't2',
						file_format: 'mp3',
						duration_s: 200
					}
				]
			}
		});
		expect(await launchRadio({ seed_type: 'track', seed_id: 'seed' }, false)).toBe(true);
		await expect.poll(() => playerStore.playbackState).toBe('playing');

		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet.getByText('Radio station')).toBeVisible();
		await expect.element(sheet.getByText('Found by sound')).toBeVisible();
		await expect.element(sheet.getByText('Sounds close to Supernatural')).toBeVisible();

		await sheet.getByRole('button', { name: 'More like this' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/discover/radio/plan').length)
			.toBeGreaterThan(1);
		expect(api.calls('POST /api/v3/discover/radio/plan').at(-1)?.body).toMatchObject({
			more_like: ['t1']
		});
	});

	it('requests an unowned Keep track from Playing', async () => {
		const GROUP = '11111111-2222-4333-8444-555555555555';
		api.use({
			'POST /api/v3/discover/radio/plan': {
				title: 'Radio',
				tracks: [
					{
						track_name: 'Song 1',
						artist_name: 'Julie Christmas',
						artist_mbid: '',
						in_library: true,
						local_file_id: 't1',
						file_format: 'mp3',
						duration_s: 200
					}
				]
			},
			'POST /api/v3/requests/albums': {
				success: true,
				status: 'queued',
				message: 'Requested',
				musicbrainz_id: GROUP
			}
		});
		expect(await launchRadio({ seed_type: 'track', seed_id: 'seed' }, false)).toBe(true);
		await expect.poll(() => playerStore.playbackState).toBe('playing');

		const unowned: QueueItem = {
			trackSourceId: 'vid',
			trackName: 'Hudsonville, MI 1956',
			artistName: 'La Dispute',
			trackNumber: 0,
			albumId: GROUP,
			albumName: 'Wildlife',
			coverUrl: null,
			sourceType: 'youtube',
			queueOrigin: 'context',
			playlistTrackId: 'radio:la dispute|hudsonville, mi 1956'
		};
		vi.spyOn(playerStore, 'currentQueueItem', 'get').mockReturnValue(unowned);
		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await sheet.getByRole('button', { name: 'Keep' }).click();
		await expect.element(sheet.getByRole('button', { name: 'Requested' })).toBeDisabled();
		await expect.poll(() => api.calls('POST /api/v3/requests/albums').length).toBe(1);
	});

	it('respects Jam shared-queue locks and shows the Jam tab panel', async () => {
		const why = 'Press Play to bring it here';
		const keeper = {
			name: 'Friday Jam',
			Panel: () => ({}),
			line: 'Friday Jam',
			count: 3,
			upcoming: null,
			locked: why,
			playLocked: 'Harvey paused',
			takesNext: true,
			passes: () => 0,
			elsewhere: true,
			play: () => true,
			add: () => {},
			resume: () => true,
			close: () => false
		};
		const shared = playerStore.share(keeper);
		onTestFinished(() => shared.letGo('left'));
		shared.show([playerStore.currentQueueItem!], 0, 5);

		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet).toBeVisible();

		await expect.element(sheet.getByRole('status')).toHaveTextContent('Harvey paused');
		for (const name of [/^Repeat/, /shuffle/, /^Skip by rating/]) {
			expect(sheet.getByRole('button', { name }).query()).toBeNull();
		}
		await expect.element(sheet.getByRole('tab', { name: /Friday Jam/ })).toBeVisible();
	});

	it('hands off cleanly to desktop PlayerDrawer when resizing across 768px', async () => {
		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet).toBeVisible();
		await sheet.getByRole('tab', { name: /Up Next/ }).click();

		await page.viewport(1280, 800);
		await expect.poll(() => document.querySelectorAll('[role="dialog"]').length).toBe(1);
		await expect.poll(() => document.querySelector('.dn-mobile-sheet')).toBeNull();
		await expect.poll(() => document.querySelector('.dn-side-drawer')).not.toBeNull();
		await expect.element(page.getByRole('button', { name: 'Close player' })).toBeVisible();
	});

	it('shows the genre chip in the Playing sheet and closes the sheet when tapped', async () => {
		api.use({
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
			}
		});
		await renderWithQuery(Player, {});
		// Mini-bar stays calm without the genre chip.
		expect(page.getByRole('link', { name: 'Post-Punk' }).query()).toBeNull();

		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet).toBeVisible();
		const genreLink = sheet.getByRole('link', { name: 'Post-Punk' });
		await expect.element(genreLink).toHaveAttribute('href', '/genre?name=Post-Punk');
		genreLink.element().addEventListener('click', (event) => event.preventDefault());
		await genreLink.click();
		await expect.element(sheet).not.toBeInTheDocument();
	});

	it('closes cleanly without resetting jamDrawer when JamDrawer opens from Up Next', async () => {
		await renderWithQuery(Player, {});
		await page.getByRole('button', { name: 'Open Now Playing' }).click();
		const sheet = page.getByRole('dialog');
		await expect.element(sheet).toBeVisible();
		await sheet.getByRole('tab', { name: /Up Next/ }).click();
		await expect.poll(() => playerDrawer.open).toBe(true);

		jamDrawer.open = true;
		await expect.element(sheet).not.toBeInTheDocument();
		expect(jamDrawer.open).toBe(true);
		expect(playerDrawer.sheetOpen).toBe(false);
		expect(playerDrawer.open).toBe(false);
	});
});
