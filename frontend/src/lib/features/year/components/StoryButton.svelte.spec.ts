import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, onTestFinished, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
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
		await expect.element(story.getByText('7,080 minutes')).toBeVisible();
		await userEvent.keyboard('{ArrowRight}');
		await expect.element(story.getByRole('heading', { name: 'Artist 1' })).toBeVisible();
		await userEvent.keyboard('{ArrowLeft}');
		await expect.element(story.getByText('7,080 minutes')).toBeVisible();

		const shareButton = story.getByRole('button', { name: 'Share this card' });
		await expect.element(shareButton).toBeEnabled();
		await shareButton.click();
		expect(share).toHaveBeenCalledTimes(1);
		const shared = share.mock.calls[0]?.[0]?.files?.[0];
		expect(shared?.name).toBe('droppedneedle-2026-minutes.png');

		await story.getByRole('button', { name: 'Close' }).first().click();
		await expect.element(story).not.toBeInTheDocument();
	});

	it("offers to play the year's Needle Drop playlist", async () => {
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
		const needleDrop: RouteData<'GET /api/v3/playlists/{playlist_id}'> = {
			id: 'pl-needle',
			name: 'Needle Drop 2026',
			track_count: 1,
			tracks: [],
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
		await expect.element(story.getByText(/kept up to date until the year ends/)).toBeVisible();
		await expect
			.element(story.getByRole('button', { name: 'Play Needle Drop 2026' }))
			.toBeEnabled();
	});
});
