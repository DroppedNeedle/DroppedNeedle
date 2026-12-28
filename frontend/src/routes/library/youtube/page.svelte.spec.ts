import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient, setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import YouTubePage from './+page.svelte';

const YOUTUBE_LINKS = 'GET /api/v3/youtube/links';

const sampleLink = {
	album_id: 'rg-yt-1',
	album_name: 'Mezzanine',
	artist_name: 'Massive Attack',
	cover_url: null,
	video_id: 'dQw4w9WgXcQ',
	embed_url: null,
	is_manual: false,
	track_count: 11,
	created_at: '2026-01-01T00:00:00Z'
};

beforeEach(() => {
	localStorage.clear();
	queryClient.clear();
});

afterEach(() => {
	vi.restoreAllMocks();
	queryClient.clear();
	authStore.clear();
});

describe('YouTube links page', () => {
	it('renders non-nested cards with clean metadata in the footer', async () => {
		const user = signInAs('user');
		setQueryDataWithPersister(HomeQueryKeyFactory.integrationStatus(user.id), {
			youtube: true,
			youtube_api: true
		});
		fakeApi({ [YOUTUBE_LINKS]: [sampleLink] });

		await renderWithQuery(YouTubePage, {}, { client: queryClient });

		const openBtn = page.getByRole('button', { name: 'Open Mezzanine' });
		await expect.element(openBtn).toBeVisible();
		await expect.element(page.getByText('Full video')).toBeVisible();
		await expect.element(page.getByText('11 tracks')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Play Mezzanine' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Shuffle Mezzanine' })).toBeVisible();
		await expect.element(page.getByLabelText('More actions for Mezzanine')).toBeVisible();

		const el = openBtn.element();
		expect(el.tagName).toBe('BUTTON');
		expect(el.querySelector('button, a, summary, [role="button"]')).toBeNull();
		expect(el.closest('[role="button"]')).toBeNull();

		const card = el.closest('article');
		expect(card).not.toBeNull();
		expect(getComputedStyle(card!).isolation).toBe('isolate');
		const firstFocusable = card!.querySelector(
			'a[href], button:not([disabled]), summary, [tabindex]:not([tabindex="-1"])'
		);
		expect(firstFocusable).toBe(el);
	});

	it('shows a single Add link button in the empty state', async () => {
		const user = signInAs('user');
		setQueryDataWithPersister(HomeQueryKeyFactory.integrationStatus(user.id), {
			youtube: true,
			youtube_api: true
		});
		fakeApi({ [YOUTUBE_LINKS]: [] });

		await renderWithQuery(YouTubePage, {}, { client: queryClient });

		await expect.element(page.getByText('No saved YouTube links')).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Add link' })).toBeVisible();
		expect(page.getByRole('button', { name: 'Add link' }).elements()).toHaveLength(1);
	});

	it('hides Settings links from non-admins when YouTube is disabled', async () => {
		const user = signInAs('user');
		setQueryDataWithPersister(HomeQueryKeyFactory.integrationStatus(user.id), {
			youtube: false,
			youtube_api: false
		});
		fakeApi({ [YOUTUBE_LINKS]: [] });

		await renderWithQuery(YouTubePage, {}, { client: queryClient });

		await expect
			.element(page.getByText('YouTube is not enabled. An admin can enable YouTube in Settings.'))
			.toBeVisible();
		await expect.element(page.getByRole('link', { name: /settings/i })).not.toBeInTheDocument();
	});

	it('shows Settings link to admins when YouTube is disabled', async () => {
		const admin = signInAs('admin');
		setQueryDataWithPersister(HomeQueryKeyFactory.integrationStatus(admin.id), {
			youtube: false,
			youtube_api: false
		});
		fakeApi({ [YOUTUBE_LINKS]: [] });

		await renderWithQuery(YouTubePage, {}, { client: queryClient });

		await expect.element(page.getByRole('link', { name: 'Enable it in Settings' })).toBeVisible();
	});

	it('shows QueryBoundary error state when loading links fails', async () => {
		const user = signInAs('user');
		setQueryDataWithPersister(HomeQueryKeyFactory.integrationStatus(user.id), {
			youtube: true,
			youtube_api: true
		});
		fakeApi({ [YOUTUBE_LINKS]: apiError(500, 'INTERNAL_ERROR') });

		await renderWithQuery(YouTubePage, {}, { client: queryClient });

		await expect.element(page.getByText("YouTube links didn't load")).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Try again' })).toBeVisible();
	});
});
