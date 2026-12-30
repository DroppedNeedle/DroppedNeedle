import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

import { goto } from '$app/navigation';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { apiError, fakeApi, type FakeReply, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { localArtistHref } from '$lib/utils/entityRoutes';
import ArtistRoute from './+page.svelte';

const ARTIST_MBID = '4f3a6d95-326e-4384-80b0-0744f20f24ff';
const UNKNOWN_ARTIST_ID = '00000000-0000-4000-8000-000000000002';
type LocalArtist = RouteData<'GET /api/v3/library/artists/{id}'>;

describe('artist route parallel basic read', () => {
	beforeEach(() => {
		signInAs('user', { id: 'user-1' });
		vi.mocked(goto).mockReset();
	});

	it('fires MusicBrainz basic artist read in parallel with local detail and avoids duplicate GETs', async () => {
		const localGate = Promise.withResolvers<LocalArtist | FakeReply>();
		const api = fakeApi({
			'GET /api/v3/library/artists/{id}': () => localGate.promise,
			'GET /api/v3/artists/{artist_mbid}': {
				musicbrainz_id: ARTIST_MBID,
				name: 'Broadcast',
				sort_name: 'Broadcast',
				artist_type: 'Group',
				country: 'GB',
				disambiguation: null,
				begin_date: '1995',
				end_date: null,
				ended: false,
				tags: [],
				external_links: [],
				albums: [],
				singles: [],
				eps: [],
				images: null,
				in_library: false,
				source: 'musicbrainz',
				service_status: null
			} as unknown as RouteData<'GET /api/v3/artists/{artist_mbid}'>,
			'GET /api/v3/artists/{artist_mbid}/extended': {
				description: null,
				description_source: null,
				images: null,
				external_links: [],
				tags: []
			} as unknown as RouteData<'GET /api/v3/artists/{artist_mbid}/extended'>,
			'GET /api/v3/artists/{artist_mbid}/releases': {
				albums: [],
				eps: [],
				singles: [],
				offset: 0,
				limit: 50,
				returned_count: 0,
				has_more: false,
				next_offset: null,
				warming: false,
				source_total_count: 0,
				source: 'musicbrainz',
				service_status: null
			} as unknown as RouteData<'GET /api/v3/artists/{artist_mbid}/releases'>,
			'GET /api/v3/artists/{artist_mbid}/top-albums': {
				albums: [],
				configured: false,
				source: 'listenbrainz'
			} as unknown as RouteData<'GET /api/v3/artists/{artist_mbid}/top-albums'>,
			'GET /api/v3/artists/{artist_mbid}/top-songs': {
				tracks: [],
				configured: false,
				source: 'listenbrainz'
			} as unknown as RouteData<'GET /api/v3/artists/{artist_mbid}/top-songs'>,
			'GET /api/v3/artists/{artist_mbid}/similar': {
				artists: [],
				configured: false,
				source: 'listenbrainz'
			} as unknown as RouteData<'GET /api/v3/artists/{artist_mbid}/similar'>,
			'GET /api/v3/covers/artist/{artist_id}/credit': {
				author: null,
				license: null,
				source_url: null
			} as unknown as RouteData<'GET /api/v3/covers/artist/{artist_id}/credit'>,
			'GET /api/v3/artists/{artist_mbid}/follow-status': {
				following: false,
				mode: null
			} as unknown as RouteData<'GET /api/v3/artists/{artist_mbid}/follow-status'>,
			'GET /api/v3/following/artists': {
				artists: []
			} as unknown as RouteData<'GET /api/v3/following/artists'>,
			'GET /api/v3/library/artists/{id}/albums': {
				items: [],
				total: 0,
				next: null
			} as unknown as RouteData<'GET /api/v3/library/artists/{id}/albums'>,
			'GET /api/v3/library/artists/{id}/appearances': {
				items: [],
				total: 0,
				next: null
			} as unknown as RouteData<'GET /api/v3/library/artists/{id}/appearances'>,
			'GET /api/v3/artists/{artist_mbid}/purchase-options': {
				bandcamp_search_url: 'https://bandcamp.com/search?q=Broadcast',
				digital: [],
				free: [],
				physical: []
			} as unknown as RouteData<'GET /api/v3/artists/{artist_mbid}/purchase-options'>
		});

		await renderWithQuery(ArtistRoute, { data: { artistId: ARTIST_MBID } });

		// MusicBrainz basic artist read fires immediately alongside local artist lookup.
		await vi.waitFor(() => {
			expect(api.calls('GET /api/v3/artists/{artist_mbid}')).toHaveLength(1);
		});
		expect(api.calls('GET /api/v3/library/artists/{id}')).toHaveLength(1);

		localGate.resolve(apiError(404, 'NOT_FOUND', 'Unknown artist'));
		await expect.element(page.getByRole('heading', { name: 'Broadcast', level: 1 })).toBeVisible();
		// ProviderArtistPage hydrates from the shared TanStack cache with zero duplicate GETs.
		expect(api.calls('GET /api/v3/artists/{artist_mbid}')).toHaveLength(1);
	});

	it('skips MusicBrainz basic read for non-MBID ids, localArtistHref UUIDs, and UNKNOWN_ARTIST_ID', async () => {
		const localUuid = '7c2d3e4f-5a6b-4c7d-8e9f-0a1b2c3d4e5f';
		localArtistHref(localUuid);
		const localGate = Promise.withResolvers<LocalArtist | FakeReply>();
		const api = fakeApi({
			'GET /api/v3/library/artists/{id}': () => localGate.promise,
			'GET /api/v3/artists/{artist_mbid}': () =>
				apiError(500, 'UNEXPECTED', 'Should not dial MusicBrainz')
		});

		const nonMbid = await renderWithQuery(ArtistRoute, { data: { artistId: 'local-artist-1' } });
		await vi.waitFor(() => {
			expect(
				api.calls('GET /api/v3/library/artists/{id}').some((c) => c.params.id === 'local-artist-1')
			).toBe(true);
		});
		expect(api.calls('GET /api/v3/artists/{artist_mbid}')).toHaveLength(0);
		nonMbid.unmount();

		const knownLocal = await renderWithQuery(ArtistRoute, { data: { artistId: localUuid } });
		await vi.waitFor(() => {
			expect(
				api.calls('GET /api/v3/library/artists/{id}').some((c) => c.params.id === localUuid)
			).toBe(true);
		});
		expect(api.calls('GET /api/v3/artists/{artist_mbid}')).toHaveLength(0);
		knownLocal.unmount();

		const unknownLocal = await renderWithQuery(ArtistRoute, {
			data: { artistId: UNKNOWN_ARTIST_ID }
		});
		await vi.waitFor(() => {
			expect(
				api.calls('GET /api/v3/library/artists/{id}').some((c) => c.params.id === UNKNOWN_ARTIST_ID)
			).toBe(true);
		});
		expect(api.calls('GET /api/v3/artists/{artist_mbid}')).toHaveLength(0);
		unknownLocal.unmount();
	});

	it('does not dial MusicBrainz when a cached local artist redirects to its canonical artist MBID', async () => {
		const cachedLocalUuid = '9e8d7c6b-5a4f-4321-8765-abcdef123456';
		const api = fakeApi({
			'GET /api/v3/library/artists/{id}': () =>
				apiError(500, 'UNEXPECTED', 'Cached local artist should satisfy read'),
			'GET /api/v3/artists/{artist_mbid}': () =>
				apiError(500, 'UNEXPECTED', 'Should not dial MusicBrainz before redirect')
		});

		const { QueryClient } = await import('@tanstack/svelte-query');
		const client = new QueryClient({
			defaultOptions: { queries: { retry: false, staleTime: 60_000 } }
		});
		client.setQueryData(LibraryQueryKeyFactory.catalog.artistDetail('user-1', cachedLocalUuid), {
			id: cachedLocalUuid,
			name: 'Broadcast',
			artist_mbid: ARTIST_MBID,
			album_count: 3,
			track_count: 30,
			cover_available: false,
			art_missing: false
		});

		await renderWithQuery(ArtistRoute, { data: { artistId: cachedLocalUuid } }, { client });
		await vi.waitFor(() => {
			expect(goto).toHaveBeenCalledWith(`/artist/${ARTIST_MBID}`, { replaceState: true });
		});
		expect(api.calls('GET /api/v3/artists/{artist_mbid}')).toHaveLength(0);
	});
});
