import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi, onTestFinished } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
// Keep the image on its first source: the test has no server to answer it.
// An eager image with a srcset is handed its src here, as the real module does.
vi.mock('$lib/media/lazyImage', async (importOriginal) => ({
	...(await importOriginal<typeof import('$lib/media/lazyImage')>()),
	lazyImage: (img: HTMLImageElement, options: { eager?: boolean } = {}) => {
		if (options.eager && img.dataset.src) img.src = img.dataset.src;
		return { destroy() {} };
	},
	resetLazyImage: () => {},
	swapEagerImage: () => {}
}));

import SearchPage from './+page.svelte';
import { goto } from '$app/navigation';
import { recentSearches } from '$lib/features/search/state/recentSearches.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

type SearchResponse = RouteData<'GET /api/v3/search'>;

const empty: SearchResponse = {
	artists: [],
	albums: [],
	tracks: [],
	top_artist: null,
	top_album: null,
	top_track: null,
	artist_status: 'ok',
	album_status: 'ok',
	track_status: 'ok',
	link: null
};

beforeEach(() => {
	localStorage.clear();
	vi.mocked(goto).mockReset();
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
	recentSearches.clear();
});

afterEach(() => {
	vi.restoreAllMocks();
});

// Two library albums with no MusicBrainz id: one with art of its own, one the
// server says has none.
const withAlbums: SearchResponse = {
	...empty,
	albums: [
		{
			kind: 'album',
			id: 'album-art',
			title: 'Kitchen Tapes',
			artist: 'Someone',
			year: 2020,
			musicbrainz_id: null,
			in_library: true,
			place: 'yours',
			requested: false,
			score: 70,
			disambiguation: null,
			type_info: null,
			art_missing: false,
			track: null
		},
		{
			kind: 'album',
			id: 'album-bare',
			title: 'Home Demos',
			artist: 'Someone',
			year: 2021,
			musicbrainz_id: null,
			in_library: true,
			place: 'yours',
			requested: false,
			score: 70,
			disambiguation: null,
			type_info: null,
			art_missing: true,
			track: null
		}
	]
};

describe('search page album covers', () => {
	it('asks for no cover the server says is missing and shows the placeholder', async () => {
		fakeApi({
			'GET /api/v3/search': withAlbums,
			'GET /api/v3/labels': { items: [], next_cursor: null, total: 0 }
		});
		// The cover has no file here, so its image can fail and leave the page
		// before a locator sees it: note each image as it arrives.
		const asked: string[] = [];
		const images = new MutationObserver((records) => {
			for (const node of records.flatMap((record) => [...record.addedNodes])) {
				if (!(node instanceof Element)) continue;
				const found = node instanceof HTMLImageElement ? [node] : node.getElementsByTagName('img');
				for (const image of found) asked.push(image.src);
			}
		});
		images.observe(document.body, { childList: true, subtree: true });
		onTestFinished(() => images.disconnect());
		await renderWithQuery(SearchPage, { data: { query: 'someone' } });

		const bare = page.getByRole('link', { name: 'Open Home Demos' });
		await expect.element(bare.getByTestId('cover-placeholder')).toBeInTheDocument();
		await expect.element(page.getByRole('img', { name: 'Home Demos' })).not.toBeInTheDocument();
		await expect
			.poll(() => asked)
			.toContainEqual(expect.stringContaining('/covers/album/album-art'));
		expect(asked).not.toContainEqual(expect.stringContaining('/covers/album/album-bare'));
	});
});

describe('search page song links', () => {
	it('says why a link found nothing, and searches no artists or albums', async () => {
		fakeApi({ 'GET /api/v3/search': { ...empty, link: 'unreadable' } });
		await renderWithQuery(SearchPage, {
			data: { query: 'https://music.apple.com/us/song/1' }
		});

		await expect.element(page.getByText("Couldn't read this link")).toBeInTheDocument();
		await expect.element(page.getByRole('heading', { name: 'Artists' })).not.toBeInTheDocument();
		await expect.element(page.getByText('No albums found')).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('navigation', { name: 'Search results' }))
			.not.toBeInTheDocument();
	});

	it('says a Spotify link needs Spotify set up', async () => {
		fakeApi({ 'GET /api/v3/search': { ...empty, link: 'needs_spotify' } });
		await renderWithQuery(SearchPage, {
			data: { query: 'https://open.spotify.com/track/1a2B3c4D5e6F7g8H9i0JkL' }
		});

		await expect
			.element(page.getByText('Spotify links need Spotify set up by an admin.'))
			.toBeInTheDocument();
	});

	it('says when no song matches a link', async () => {
		fakeApi({ 'GET /api/v3/search': { ...empty, link: 'no_match' } });
		await renderWithQuery(SearchPage, {
			data: { query: 'https://music.apple.com/us/song/1' }
		});

		await expect.element(page.getByText('No song matches this link')).toBeInTheDocument();
	});
});

describe('search empty landing', () => {
	it('shows catalogue index and real destination links without fake recent searches, and focuses input on /', async () => {
		await page.viewport(390, 844);
		await renderWithQuery(SearchPage, { data: { query: '' } });

		await expect.element(page.getByRole('heading', { name: 'What you can search' })).toBeVisible();
		await expect.element(page.getByRole('heading', { name: 'Quick ways in' })).toBeVisible();
		await expect
			.element(page.getByRole('region', { name: 'Recent searches' }))
			.not.toBeInTheDocument();

		await expect
			.element(page.getByRole('link', { name: /Library/ }))
			.toHaveAttribute('href', '/library');
		await expect
			.element(page.getByRole('link', { name: /Discover/ }))
			.toHaveAttribute('href', '/discover');
		await expect
			.element(page.getByRole('link', { name: /Following/ }))
			.toHaveAttribute('href', '/following');
		await expect
			.element(page.getByRole('link', { name: /Playlists/ }))
			.toHaveAttribute('href', '/playlists');

		const searchInput = page.getByRole('searchbox', {
			name: 'Search artists, albums, songs, labels, MBID, or link'
		});
		await expect.element(searchInput).not.toHaveFocus();
		window.dispatchEvent(
			new KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true })
		);
		await expect.element(searchInput).toHaveFocus();

		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);
	});

	it('records submitted searches per user, runs them on click, and clears recent history', async () => {
		await renderWithQuery(SearchPage, { data: { query: '' } });

		const searchInput = page.getByRole('searchbox', {
			name: 'Search artists, albums, songs, labels, MBID, or link'
		});
		await searchInput.fill('Broadcast');
		await page.getByRole('button', { name: 'Search', exact: true }).click();

		expect(vi.mocked(goto)).toHaveBeenCalledWith('/search?q=Broadcast');

		const recentRegion = page.getByRole('region', { name: 'Recent searches' });
		await expect.element(recentRegion).toBeVisible();
		await expect
			.element(recentRegion.getByRole('button', { name: 'Broadcast', exact: true }))
			.toBeVisible();

		vi.mocked(goto).mockReset();
		await recentRegion.getByRole('button', { name: 'Broadcast', exact: true }).click();
		expect(vi.mocked(goto)).toHaveBeenCalledWith('/search?q=Broadcast');

		await recentRegion.getByRole('button', { name: 'Clear recent' }).click();
		await expect.element(recentRegion).not.toBeInTheDocument();
	});
});
