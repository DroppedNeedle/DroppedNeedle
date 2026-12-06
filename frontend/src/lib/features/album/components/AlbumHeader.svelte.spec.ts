import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { clearCoverRefresh, coverRefreshToken } from '$lib/media/coverRefresh.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { AlbumBasicInfo } from '$lib/features/album/queries/types';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/features/player/playback/launchRadio', () => ({ startRadio: vi.fn() }));

import AlbumHeader from './AlbumHeader.svelte';

const RG_MBID = 'b1392450-e666-3926-a536-22c65f834433';

const baseAlbum: AlbumBasicInfo = {
	musicbrainz_id: RG_MBID,
	title: 'OK Computer',
	artist_id: 'a74b1b7f-71a5-4011-9441-d0b5e4122711',
	artist_name: 'Radiohead',
	in_library: false,
	year: 1997,
	release_date: '1997-05-21',
	cover_url: null,
	type: 'Album',
	disambiguation: null
};

function signIn(role: 'admin' | 'trusted' | 'user') {
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Someone',
			role,
			email: null,
			avatar_url: null,
			username: 'someone',
			username_display: 'Someone'
		})
	);
}

function defaultProps() {
	return {
		album: baseAlbum,
		tracksInfo: null,
		loadingTracks: false,
		inLibrary: false,
		isRequested: false,
		requesting: false,
		refreshing: false,
		headerDownloadTask: null,
		downloadClientConfigured: false,
		releaseGroupMbid: RG_MBID,
		onrequest: vi.fn(),
		ondelete: vi.fn(),
		onrefresh: vi.fn(),
		onartistclick: vi.fn()
	};
}

beforeEach(() => {
	clearCoverRefresh();
	signIn('admin');
});

describe('AlbumHeader cover refresh', () => {
	it('shows Refresh cover for admins on unowned provider albums and busts cover cache on found', async () => {
		const toastSpy = vi.spyOn(toastStore, 'show');
		const api = fakeApi({
			'GET /api/v3/discover/found': { items: [] },
			'POST /api/v3/covers/refresh': {
				outcome: 'found',
				cover_hash: 'deadbeef01',
				has_local_art: false,
				prefer_local_cover_art: true
			}
		});

		await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			libraryInLibrary: false,
			localAlbumId: ''
		});

		await page.getByLabelText('More album actions').click();
		const item = page.getByRole('menuitem', { name: 'Refresh cover' });
		await expect.element(item).toBeVisible();
		await item.click();

		await vi.waitFor(() => expect(api.calls('POST /api/v3/covers/refresh')).toHaveLength(1));
		expect(api.calls('POST /api/v3/covers/refresh')[0].body).toEqual({
			local_album_id: null,
			release_mbid: null,
			release_group_mbid: RG_MBID
		});
		expect(coverRefreshToken(RG_MBID)).toBe('deadbeef01');
		expect(toastSpy).toHaveBeenCalledWith({
			message: 'Cover refreshed from Cover Art Archive.',
			type: 'success'
		});
		toastSpy.mockRestore();
	});

	it('passes local_album_id when owned and shows exact toast copy for every outcome', async () => {
		const cases: Array<{
			response: RouteData<'POST /api/v3/covers/refresh'>;
			expected: { message: string; type: 'success' | 'info' | 'error' };
		}> = [
			{
				response: {
					outcome: 'found',
					cover_hash: 'local001',
					has_local_art: true,
					prefer_local_cover_art: true
				},
				expected: {
					message: 'Archive cover refreshed (this page still shows local cover art).',
					type: 'success'
				}
			},
			{
				response: {
					outcome: 'missing',
					cover_hash: null,
					has_local_art: false,
					prefer_local_cover_art: true
				},
				expected: {
					message: 'No cover on Cover Art Archive yet.',
					type: 'info'
				}
			},
			{
				response: {
					outcome: 'unavailable',
					cover_hash: null,
					has_local_art: false,
					prefer_local_cover_art: true
				},
				expected: {
					message: 'Cover Art Archive did not answer. Try again shortly.',
					type: 'error'
				}
			},
			{
				response: {
					outcome: 'unlinked',
					cover_hash: null,
					has_local_art: false,
					prefer_local_cover_art: true
				},
				expected: {
					message: 'This album is not linked to MusicBrainz.',
					type: 'info'
				}
			}
		];

		for (const testCase of cases) {
			clearCoverRefresh();
			const toastSpy = vi.spyOn(toastStore, 'show');
			const api = fakeApi({
				'GET /api/v3/discover/found': { items: [] },
				'POST /api/v3/covers/refresh': testCase.response
			});
			const view = await renderWithQuery(AlbumHeader, {
				...defaultProps(),
				libraryInLibrary: true,
				localAlbumId: 'local-album-1'
			});

			await page.getByLabelText('More album actions').click();
			await page.getByRole('menuitem', { name: 'Refresh cover' }).click();

			await vi.waitFor(() => expect(api.calls('POST /api/v3/covers/refresh')).toHaveLength(1));
			expect(api.calls('POST /api/v3/covers/refresh')[0].body).toEqual({
				local_album_id: 'local-album-1',
				release_mbid: null,
				release_group_mbid: RG_MBID
			});
			await vi.waitFor(() => expect(toastSpy).toHaveBeenCalledWith(testCase.expected));
			toastSpy.mockRestore();
			view.unmount();
		}
	});

	it('hides Refresh cover for non-admins', async () => {
		signIn('trusted');
		fakeApi({
			'GET /api/v3/discover/found': { items: [] }
		});

		await renderWithQuery(AlbumHeader, defaultProps());

		await page.getByLabelText('More album actions').click();
		await expect.element(page.getByRole('menuitem', { name: 'Start radio' })).toBeVisible();
		await expect
			.element(page.getByRole('menuitem', { name: 'Refresh cover' }))
			.not.toBeInTheDocument();
	});

	it('hides Refresh cover when the album id is not a valid MBID', async () => {
		signIn('admin');
		fakeApi({
			'GET /api/v3/discover/found': { items: [] }
		});

		await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			album: { ...baseAlbum, musicbrainz_id: 'al-4f8b92c7e1a03d651209ab' },
			releaseGroupMbid: ''
		});

		await page.getByLabelText('More album actions').click();
		await expect.element(page.getByRole('menuitem', { name: 'Start radio' })).toBeVisible();
		await expect
			.element(page.getByRole('menuitem', { name: 'Refresh cover' }))
			.not.toBeInTheDocument();
	});
});
