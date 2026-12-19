import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { clearCoverRefresh, coverRefreshToken } from '$lib/media/coverRefresh.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { AlbumBasicInfo } from '$lib/features/album/queries/types';
import type { EditionRequestPick } from '$lib/features/library/components/edition/editionSheetState.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/features/player/playback/launchRadio', () => ({ startRadio: vi.fn() }));

import '../../../../app.css';
import AlbumHeader from './AlbumHeader.svelte';

const RG_MBID = 'b1392450-e666-3926-a536-22c65f834433';

const baseAlbum: AlbumBasicInfo = {
	musicbrainz_id: RG_MBID,
	title: 'OK Computer',
	artist_id: 'a74b1b7f-71a5-4011-9441-d0b5e4122711',
	artist_name: 'Radiohead',
	in_library: false,
	place: 'not_held',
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

beforeEach(async () => {
	await page.viewport(1280, 900);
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

describe('AlbumHeader unowned edition picker', () => {
	const RELEASE_DIGITAL = '11111111-1111-4111-8111-111111111111';
	const RELEASE_VINYL = '22222222-2222-4222-8222-222222222222';

	const editionsResponse: RouteData<'GET /api/v3/albums/{album_id}/editions'> = {
		items: [
			{
				release_mbid: RELEASE_DIGITAL,
				title: 'OK Computer',
				disambiguation: '2017 Remaster',
				date: '2017-06-23',
				country: 'XW',
				media_formats: ['Digital Media'],
				track_count: 12,
				is_owned: false,
				is_pinned: false
			},
			{
				release_mbid: RELEASE_VINYL,
				title: 'OK Computer',
				disambiguation: null,
				date: '1997-05-21',
				country: 'GB',
				media_formats: ['12" Vinyl'],
				track_count: 12,
				is_owned: false,
				is_pinned: false
			}
		],
		selected_release_mbid: RELEASE_DIGITAL,
		selected_basis: 'preferred'
	};

	const releaseTracksResponse: RouteData<'GET /api/v3/albums/{album_id}/editions/{release_mbid}/tracks'> =
		{
			tracks: [
				{
					disc_number: 1,
					position: 1,
					title: 'Airbag',
					length: 284000,
					media_format: 'Digital Media',
					recording_id: 'rec-1',
					release_track_id: 'rt-1'
				}
			],
			total_tracks: 12,
			video_discs: [],
			total_length: 284000,
			selected_release_mbid: RELEASE_DIGITAL
		};

	it('preserves existing unowned controls, makes 0 /editions calls on mount, and pins + clears lazily', async () => {
		signIn('trusted');
		const api = fakeApi({
			'GET /api/v3/discover/found': { items: [] },
			'GET /api/v3/albums/{album_id}/editions': editionsResponse,
			'GET /api/v3/albums/{album_id}/editions/{release_mbid}/tracks': releaseTracksResponse
		});

		let pickedRelease: string | null = null;
		const makePick = (): EditionRequestPick => ({
			release: pickedRelease ?? RELEASE_DIGITAL,
			picked: pickedRelease != null,
			requested: false,
			locked: false,
			albumTitle: baseAlbum.title,
			pick: async (release) => {
				pickedRelease = release;
				await view.rerender({ editionPick: makePick() });
			},
			clear: () => {
				pickedRelease = null;
				void view.rerender({ editionPick: makePick() });
			}
		});

		const view = await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			onlater: vi.fn(),
			editionPick: makePick()
		});

		await expect.element(page.getByRole('button', { name: 'Add to Library' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Sample' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Later' })).toBeVisible();
		await expect.element(page.getByLabelText('More album actions')).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Choose edition' }))
			.not.toBeInTheDocument();
		const anyPlate = page.getByRole('button', {
			name: 'Any edition. Best available copy. Change edition'
		});
		await expect.element(anyPlate).toBeVisible();
		await expect.element(anyPlate.getByText('Any edition', { exact: true })).toBeVisible();
		await expect.element(anyPlate.getByText('Best available copy', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Pinned', { exact: true })).not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/albums/{album_id}/editions')).toHaveLength(0);

		await anyPlate.click();
		const sheet = page.getByRole('dialog', { name: 'Edition of OK Computer' });
		await expect.element(sheet).toBeVisible();
		await vi.waitFor(() =>
			expect(api.calls('GET /api/v3/albums/{album_id}/editions')).toHaveLength(1)
		);

		await sheet.getByRole('button', { name: /2017 Remaster/ }).click();
		await sheet.getByRole('button', { name: 'Pin this edition' }).click();
		await expect.element(sheet).not.toBeInTheDocument();

		const plate = page.getByRole('button', {
			name: /Pinned edition: 2017 Remaster\. Change edition/
		});
		await expect.element(plate).toBeVisible();
		await expect.element(plate.getByText('Pinned', { exact: true })).toBeVisible();

		await page.getByRole('button', { name: 'Clear edition pin' }).click();
		await expect.element(plate).not.toBeInTheDocument();
		await expect.element(anyPlate).toBeVisible();
	});

	it('hides edition picking for non-trusted users and makes 0 /editions calls', async () => {
		signIn('user');
		const api = fakeApi({
			'GET /api/v3/discover/found': { items: [] },
			'GET /api/v3/albums/{album_id}/editions': editionsResponse
		});

		await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			onlater: vi.fn(),
			editionPick: {
				release: RELEASE_DIGITAL,
				picked: false,
				requested: false,
				locked: false,
				albumTitle: baseAlbum.title,
				pick: vi.fn(),
				clear: vi.fn()
			}
		});

		await expect.element(page.getByRole('button', { name: 'Add to Library' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Sample' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Later' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: /Any edition/ })).not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/albums/{album_id}/editions')).toHaveLength(0);
	});
});
