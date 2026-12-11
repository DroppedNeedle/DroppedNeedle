import { cdp, page, userEvent } from 'vitest/browser';
import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { fakeApi, textReply, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { playerStore } from '$lib/features/player/state/player.svelte';
import type { YearReview } from '../queries/year.svelte';
import StoryButton from './StoryButton.svelte';

// Every picture is marked missing, so the cards and their images read
// nothing: fakeApi fails the test on any request.
function review(state: YearReview['state'] = 'complete'): YearReview {
	const artist = (n: number) => ({
		id: `r${n}`,
		mbid: null,
		name: `Artist ${n}`,
		plays: 60 - n,
		listened_ms: 0,
		art_missing: true
	});
	const song = (n: number) => ({
		id: `s${n}`,
		copy: 'plays' as const,
		name: `Song ${n}`,
		artist_name: `Artist ${n}`,
		album_id: null,
		album_name: null,
		plays: 20 - n,
		art_missing: true,
		cover_available: false,
		release_group_mbid: null
	});
	return {
		year: 2026,
		zone: 'Europe/London',
		state,
		first_day: '2026-01-01',
		last_day: '2026-12-31',
		plays: 400,
		plays_without_length: 0,
		listened_ms: 118 * 3_600_000,
		artists: 40,
		days_played: 120,
		months: [],
		songs: 0,
		month_artists: [],
		top_genres: [],
		genres: 0,
		has_imported_listens: false,
		listens_enabled: false,
		includes_listens: false,
		top_albums: [],
		top_artists: [artist(1), artist(2), artist(3)],
		top_songs: [song(1), song(2), song(3)],
		new_artists: null
	};
}

function browserShares() {
	const share = vi.fn((_: ShareData) => Promise.resolve());
	Object.defineProperty(navigator, 'canShare', { configurable: true, value: () => true });
	Object.defineProperty(navigator, 'share', { configurable: true, value: share });
	onTestFinished(() => {
		Reflect.deleteProperty(navigator, 'canShare');
		Reflect.deleteProperty(navigator, 'share');
	});
	return share;
}

describe('Play your year', () => {
	it('is not offered for a year with too few plays', async () => {
		fakeApi({});
		await renderWithQuery(StoryButton, { review: review('too_few_plays') });

		await expect
			.element(page.getByRole('button', { name: 'Play your year' }))
			.not.toBeInTheDocument();
	});

	it('steps through the cards by key, closes, and shares the card shown', async () => {
		fakeApi({});
		const share = browserShares();
		await renderWithQuery(StoryButton, { review: review() });

		await page.getByRole('button', { name: 'Play your year' }).click();
		const story = page.getByRole('dialog', { name: 'Needle Drop 2026' });
		await expect.element(story.getByText('2026, in music.')).toBeVisible();

		// Hold the story still while the test reads it.
		await story.getByRole('button', { name: 'Pause' }).click();
		await userEvent.keyboard('{ArrowRight}');
		await expect.element(story.getByRole('heading', { name: '7,080 minutes' })).toBeVisible();
		await userEvent.keyboard('{ArrowRight}');
		await expect.element(story.getByRole('heading', { name: 'Artist 1' })).toBeVisible();
		await userEvent.keyboard('{ArrowLeft}');
		await expect.element(story.getByRole('heading', { name: '7,080 minutes' })).toBeVisible();

		const shareButton = story.getByRole('button', { name: 'Share this card' });
		await expect.element(shareButton).toBeEnabled();
		await shareButton.click();
		expect(share).toHaveBeenCalledTimes(1);
		const shared = share.mock.calls[0]?.[0]?.files?.[0];
		expect(shared?.name).toBe('droppedneedle-2026-minutes.png');

		await story.getByRole('button', { name: 'Close' }).first().click();
		await expect.element(story).not.toBeInTheDocument();
	});

	it('lets Space activate a focused button instead of toggling pause twice', async () => {
		fakeApi({});
		await renderWithQuery(StoryButton, { review: review() });

		await page.getByRole('button', { name: 'Play your year' }).click();
		const story = page.getByRole('dialog', { name: 'Needle Drop 2026' });
		const pause = story.getByRole('button', { name: 'Pause' });
		await expect.element(pause).toBeVisible();

		(pause.element() as HTMLElement).focus();
		await userEvent.keyboard(' ');

		// Single toggle: Pause becomes Play instead of toggling back to Pause.
		await expect.element(story.getByRole('button', { name: 'Play' })).toBeVisible();
	});

	it('ignores Space under reduced motion when auto-advance is inactive', async () => {
		const setReducedMotion = (on: boolean) =>
			cdp().send('Emulation.setEmulatedMedia', {
				features: [{ name: 'prefers-reduced-motion', value: on ? 'reduce' : 'no-preference' }]
			});
		await setReducedMotion(true);
		onTestFinished(async () => {
			await setReducedMotion(false);
		});

		fakeApi({});
		await renderWithQuery(StoryButton, { review: review() });

		await page.getByRole('button', { name: 'Play your year' }).click();
		const story = page.getByRole('dialog', { name: 'Needle Drop 2026' });
		await expect.element(story.getByRole('button', { name: 'Pause' })).not.toBeInTheDocument();
		await userEvent.keyboard(' ');
		// Live region must not announce "Story paused" / "Story playing" under reduced motion.
		await expect.element(story.getByText(/Story (paused|playing)/)).not.toBeInTheDocument();
	});

	it('keeps dark-stock halftone blending and vertical fade on Card 3 in light theme', async () => {
		const prevTheme = document.documentElement.getAttribute('data-theme');
		document.documentElement.setAttribute('data-theme', 'light');
		onTestFinished(() => {
			if (prevTheme === null) document.documentElement.removeAttribute('data-theme');
			else document.documentElement.setAttribute('data-theme', prevTheme);
		});

		fakeApi({});
		await renderWithQuery(StoryButton, { review: review() });

		await page.getByRole('button', { name: 'Play your year' }).click();
		const story = page.getByRole('dialog', { name: 'Needle Drop 2026' });
		await story.getByRole('button', { name: 'Pause' }).click();
		await userEvent.keyboard('{ArrowRight}');
		await userEvent.keyboard('{ArrowRight}');
		await expect.element(story.getByRole('heading', { name: 'Artist 1' })).toBeVisible();

		const halftone = story.element().querySelector('.dn-halftone');
		expect(halftone).not.toBeNull();
		expect(halftone?.getAttribute('data-fade')).toBe('vertical');
		expect(getComputedStyle(halftone!).mixBlendMode).toBe('lighten');
	});

	it('falls back to CoverPlaceholder when an album cover answers 404 and cleans up on unmount', async () => {
		fakeApi({
			'GET /api/v3/covers/album/{album_id}': () => textReply(404, '')
		});
		const data = review();
		data.top_albums = [
			{
				id: 'album-missing',
				name: 'Ghost Record',
				artist_name: 'Artist 1',
				plays: 30,
				art_missing: false,
				cover_available: true,
				release_group_mbid: null
			}
		];
		const { unmount } = await renderWithQuery(StoryButton, { review: data });

		await page.getByRole('button', { name: 'Play your year' }).click();
		const story = page.getByRole('dialog', { name: 'Needle Drop 2026' });
		await story.getByRole('button', { name: 'Pause' }).click();

		// Step to the No. 1 album card (intro -> minutes -> top-artist -> top-artists -> top-song -> top-songs -> top-album).
		for (let i = 0; i < 6; i++) await userEvent.keyboard('{ArrowRight}');
		await expect.element(story.getByRole('heading', { name: 'Ghost Record' })).toBeVisible();
		await expect.element(story.getByTestId('cover-placeholder').first()).toBeVisible();

		// Unmounting while open releases timers and bitmaps without throwing.
		await unmount();
		await expect.element(story).not.toBeInTheDocument();
	});

	it("offers to play the matching year's Needle Drop playlist and closes on Play", async () => {
		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Someone',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'someone',
				username_display: 'Someone'
			})
		);
		const playQueue = vi.spyOn(playerStore, 'playQueue').mockImplementation(() => {});
		onTestFinished(() => {
			playQueue.mockRestore();
			authStore.clear();
		});
		const needleDrop: RouteData<'GET /api/v3/playlists/{playlist_id}'> = {
			id: 'pl-needle',
			name: 'Needle Drop 2026',
			track_count: 1,
			tracks: [
				{
					id: 'pt-1',
					position: 0,
					track_name: 'Song 1',
					artist_name: 'Artist 1',
					album_name: 'Album 1',
					album_id: 'alb-1',
					artist_id: 'art-1',
					track_source_id: 'trk-1',
					cover_url: null,
					source_type: 'library',
					available_sources: ['library'],
					format: 'flac',
					track_number: 1,
					disc_number: 1,
					duration: 240,
					created_at: 0,
					plex_rating_key: null,
					library_file_id: 'trk-1',
					recording_mbid: null
				}
			],
			cover_urls: [],
			created_at: 0,
			updated_at: 0,
			is_owner: true,
			is_public: false,
			is_shared: false,
			is_redacted: false,
			can_edit: false,
			can_delete: true,
			kind: 'rotation',
			rotation: {
				idea: 'needle_drop',
				decade: null,
				year: 2026,
				pinned: false,
				always_on: true,
				next_change_at: 0
			}
		};
		const { tracks: _, ...summary } = needleDrop;
		fakeApi({
			'GET /api/v3/playlists': { playlists: [summary] },
			'GET /api/v3/playlists/{playlist_id}': needleDrop
		});
		await renderWithQuery(StoryButton, { review: review() });

		await page.getByRole('button', { name: 'Play your year' }).click();
		const story = page.getByRole('dialog', { name: 'Needle Drop 2026' });
		await story.getByRole('button', { name: 'Pause' }).click();
		for (let i = 0; i < 6; i++) await userEvent.keyboard('{ArrowRight}');
		await expect
			.element(story.getByText('Your 1 most played song this year. In Playlists and your apps.'))
			.toBeVisible();
		const playBtn = story.getByRole('button', { name: 'Play Needle Drop 2026' });
		await expect.element(playBtn).toBeEnabled();
		await playBtn.click();
		expect(playQueue).toHaveBeenCalledTimes(1);
		await expect.element(story).not.toBeInTheDocument();
	});

	it("hides the current year's Needle Drop playlist on a past year's story", async () => {
		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Someone',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'someone',
				username_display: 'Someone'
			})
		);
		onTestFinished(() => authStore.clear());
		fakeApi({
			'GET /api/v3/playlists': {
				playlists: [
					{
						id: 'pl-needle-2026',
						name: 'Needle Drop 2026',
						track_count: 10,
						cover_urls: [],
						created_at: 0,
						updated_at: 0,
						is_owner: true,
						is_public: false,
						is_shared: false,
						is_redacted: false,
						can_edit: false,
						can_delete: true,
						kind: 'rotation',
						rotation: {
							idea: 'needle_drop',
							decade: null,
							year: 2026,
							pinned: false,
							always_on: true,
							next_change_at: 0
						}
					}
				]
			}
		});
		const past = { ...review(), year: 2025, first_day: '2025-01-01', last_day: '2025-12-31' };
		await renderWithQuery(StoryButton, { review: past });

		await page.getByRole('button', { name: 'Play your year' }).click();
		const story = page.getByRole('dialog', { name: 'Needle Drop 2025' });
		await story.getByRole('button', { name: 'Pause' }).click();
		for (let i = 0; i < 6; i++) await userEvent.keyboard('{ArrowRight}');
		// Step 6 lands straight on the summary ticket, not the 2026 playlist card.
		await expect.element(story.getByText('No. 2025')).toBeVisible();
		await expect.element(story.getByText('Needle Drop 2026')).not.toBeInTheDocument();
	});
});
