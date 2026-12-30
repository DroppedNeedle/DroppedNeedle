import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { goto } from '$app/navigation';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { PlaylistListItemV3 } from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

import ListenBrainzImportPage from './+page.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

function localPlaylist(id: string, name: string, cover_urls: string[]): PlaylistListItemV3 {
	return {
		id,
		name,
		track_count: 4,
		total_duration: 720,
		cover_urls,
		custom_cover_url: null,
		source_ref: 'listenbrainz:lb-band',
		created_at: 1_767_225_600,
		updated_at: 1_767_312_000,
		is_public: false,
		is_owner: true,
		is_shared: false,
		can_edit: true,
		can_delete: true,
		owner_name: null,
		is_redacted: false,
		kind: 'imported',
		rotation: null
	} as PlaylistListItemV3;
}

beforeEach(() => {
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
});

const PIXEL = 'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7';

describe('Import from ListenBrainz', () => {
	it('renders the MediaTile grid with 2x2 mosaic on imported playlists, View Playlist, Re-import, and single Import', async () => {
		const api = fakeApi({
			'GET /api/v3/playlists': {
				playlists: [
					localPlaylist('pl-band', 'Band Night', [
						`${PIXEL}#a`,
						`${PIXEL}#b`,
						`${PIXEL}#c`,
						`${PIXEL}#d`
					])
				]
			},
			'GET /api/v3/acquire/listenbrainz/playlists': {
				playlists: [
					{ id: 'lb-road', title: 'Road Trip', creator: 'someone', imported_as: null },
					{ id: 'lb-band', title: 'Band Night', creator: 'friend', imported_as: 'pl-band' }
				]
			},
			'POST /api/v3/acquire/listenbrainz/playlists/{id}/import': (req) => ({
				playlist_id: req.params.id === 'lb-band' ? 'pl-band' : 'pl-road'
			})
		});
		await renderWithQuery(ListenBrainzImportPage, {});

		await expect.element(page.getByText('ListenBrainz connected')).toBeVisible();
		await expect.element(page.getByText('by friend')).toBeVisible();
		await expect.element(page.getByRole('img', { name: 'Imported' })).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'View Playlist' }))
			.toHaveAttribute('href', '/playlists/pl-band');
		// Imported MediaTile itself links to the playlist for touch users.
		await expect
			.element(page.getByRole('link', { name: 'Band Night' }))
			.toHaveAttribute('href', '/playlists/pl-band');

		// Imported playlist renders the local playlist's 2x2 mosaic (4 cover cells).
		const mosaicCovers = page
			.getByRole('region', { name: 'ListenBrainz playlists' })
			.getByAltText('', { exact: true });
		await expect
			.poll(
				() =>
					mosaicCovers.elements().filter((el) => el.getAttribute('src')?.startsWith(PIXEL)).length
			)
			.toBe(4);

		// Re-import calls the endpoint in place without navigating away or re-fetching the LB list.
		const reimportBtn = page.getByRole('button', { name: 'Re-import Band Night' });
		(reimportBtn.element() as HTMLElement).focus();
		await reimportBtn.click();
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/listenbrainz/playlists/{id}/import').length)
			.toBe(1);
		expect(api.calls('POST /api/v3/acquire/listenbrainz/playlists/{id}/import')[0].params.id).toBe(
			'lb-band'
		);
		expect(vi.mocked(goto)).not.toHaveBeenCalled();

		// First-time Import navigates straight to the new playlist (activated via keyboard).
		const importBtn = page.getByRole('button', { name: 'Import Road Trip' });
		await expect.element(importBtn).toBeEnabled();
		(importBtn.element() as HTMLElement).focus();
		await userEvent.keyboard('{Enter}');
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/listenbrainz/playlists/{id}/import').length)
			.toBe(2);
		await expect.poll(() => vi.mocked(goto).mock.calls.at(-1)?.[0]).toBe('/playlists/pl-road');
		expect(api.calls('GET /api/v3/acquire/listenbrainz/playlists').length).toBe(1);
	});

	it('imports all unimported playlists sequentially without refetching the ListenBrainz list per item', async () => {
		const api = fakeApi({
			'GET /api/v3/playlists': { playlists: [] },
			'GET /api/v3/acquire/listenbrainz/playlists': {
				playlists: [
					{ id: 'lb-one', title: 'One', creator: 'someone', imported_as: null },
					{ id: 'lb-two', title: 'Two', creator: 'someone', imported_as: null },
					{ id: 'lb-done', title: 'Done', creator: 'someone', imported_as: 'pl-done' }
				]
			},
			'POST /api/v3/acquire/listenbrainz/playlists/{id}/import': (req) => ({
				playlist_id: `pl-${req.params.id}`
			})
		});
		await renderWithQuery(ListenBrainzImportPage, {});

		await page.getByRole('button', { name: 'Import all (2)' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/listenbrainz/playlists/{id}/import').length)
			.toBe(2);
		expect(
			api.calls('POST /api/v3/acquire/listenbrainz/playlists/{id}/import').map((c) => c.params.id)
		).toEqual(['lb-one', 'lb-two']);
		// In-place cache update marks both imported and never re-fetches GET /listenbrainz/playlists.
		await expect.element(page.getByText('3 imported')).toBeVisible();
		expect(api.calls('GET /api/v3/acquire/listenbrainz/playlists').length).toBe(1);
	});

	it('stops Import all early when ListenBrainz returns 503', async () => {
		const api = fakeApi({
			'GET /api/v3/playlists': { playlists: [] },
			'GET /api/v3/acquire/listenbrainz/playlists': {
				playlists: [
					{ id: 'lb-one', title: 'One', creator: 'someone', imported_as: null },
					{ id: 'lb-two', title: 'Two', creator: 'someone', imported_as: null }
				]
			},
			'POST /api/v3/acquire/listenbrainz/playlists/{id}/import': () =>
				apiError(503, 'PROVIDER_UNAVAILABLE', 'ListenBrainz is unavailable', {
					provider: 'listenbrainz',
					retry_after: 30
				})
		});
		await renderWithQuery(ListenBrainzImportPage, {});

		await page.getByRole('button', { name: 'Import all (2)' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/acquire/listenbrainz/playlists/{id}/import').length)
			.toBe(1);
		// Button returns once loop exits cleanly in finally; second playlist is not hammered.
		await expect.element(page.getByRole('button', { name: 'Import all (2)' })).toBeVisible();
		expect(api.calls('POST /api/v3/acquire/listenbrainz/playlists/{id}/import').length).toBe(1);
	});

	it('links unlinked callers to Profile to connect ListenBrainz', async () => {
		fakeApi({
			'GET /api/v3/playlists': { playlists: [] },
			'GET /api/v3/acquire/listenbrainz/playlists': () =>
				apiError(400, 'INVALID_INPUT', 'Connect ListenBrainz first')
		});
		await renderWithQuery(ListenBrainzImportPage, {});

		await expect.element(page.getByText(/Connect ListenBrainz first/)).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Go to Profile' }))
			.toHaveAttribute('href', '/profile#my-listenbrainz');
	});

	it('shows the ListenBrainz unavailable message on 503', async () => {
		fakeApi({
			'GET /api/v3/playlists': { playlists: [] },
			'GET /api/v3/acquire/listenbrainz/playlists': () =>
				apiError(503, 'PROVIDER_UNAVAILABLE', 'ListenBrainz is unavailable', {
					provider: 'listenbrainz',
					retry_after: 30
				})
		});
		await renderWithQuery(ListenBrainzImportPage, {});

		await expect
			.element(page.getByText('ListenBrainz is not answering. Try again in 30 seconds.'))
			.toBeVisible();
	});
});
