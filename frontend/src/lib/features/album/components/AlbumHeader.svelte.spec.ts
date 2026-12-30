import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { clearCoverRefresh, coverRefreshToken } from '$lib/media/coverRefresh.svelte';
import { toastStore } from '$lib/stores/toast';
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
	signInAs('admin');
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
		signInAs('trusted');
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
		signInAs('admin');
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
		signInAs('trusted');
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
		signInAs('user');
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

describe('AlbumHeader matched local album features', () => {
	it('shows Choose cover when onchoosecover is provided, calls it on click, and hides it when omitted', async () => {
		signInAs('trusted');
		fakeApi({ 'GET /api/v3/discover/found': { items: [] } });
		const onchoosecover = vi.fn();

		const withCallback = await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			libraryInLibrary: true,
			localAlbumId: 'local-album-1',
			onchoosecover
		});

		await page.getByLabelText('More album actions').click();
		const chooseItem = page.getByRole('menuitem', { name: 'Choose cover...' });
		await expect.element(chooseItem).toBeVisible();
		await chooseItem.click();
		expect(onchoosecover).toHaveBeenCalledTimes(1);
		withCallback.unmount();

		await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			libraryInLibrary: true,
			localAlbumId: 'local-album-1'
		});
		await page.getByLabelText('More album actions').click();
		await expect.element(page.getByRole('menuitem', { name: 'Start radio' })).toBeVisible();
		expect(page.getByRole('menuitem', { name: 'Choose cover...' }).elements()).toHaveLength(0);
	});

	it('forwards localAlbumId and coverVersion to the hero AlbumImage URL', async () => {
		fakeApi({ 'GET /api/v3/discover/found': { items: [] } });

		await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			libraryInLibrary: true,
			localAlbumId: 'local-album-42',
			coverVersion: 7
		});

		const heroImg = page.getByAltText(
			`Album cover for ${baseAlbum.title} by ${baseAlbum.artist_name}`
		);
		await expect
			.element(heroImg)
			.toHaveAttribute('src', expect.stringContaining('/api/v3/covers/album/local-album-42'));
		await expect.element(heroImg).toHaveAttribute('src', expect.stringContaining('v=7'));
	});

	it('renders techReceiptParts mono strip and suppresses duplicate formats in meta', async () => {
		fakeApi({ 'GET /api/v3/discover/found': { items: [] } });

		const withReceipt = await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			formats: 'FLAC',
			techReceiptParts: ['FLAC', '24-bit / 96 kHz', '-8.2 LUFS']
		});

		const strip = page.getByLabelText('Audio specifications');
		await expect.element(strip).toBeVisible();
		await expect.element(strip).toHaveTextContent('FLAC');
		await expect.element(strip).toHaveTextContent('24-bit / 96 kHz');
		await expect.element(strip).toHaveTextContent('-8.2 LUFS');
		expect(page.getByText('FLAC', { exact: true }).elements()).toHaveLength(1);
		withReceipt.unmount();

		await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			formats: 'FLAC',
			techReceiptParts: []
		});
		expect(page.getByLabelText('Audio specifications').elements()).toHaveLength(0);
		await expect.element(page.getByText('FLAC', { exact: true })).toBeVisible();
	});

	it('renders the torn-paper automatic-edition undo ReceiptStrip when provided and wires Undo + Keep', async () => {
		fakeApi({ 'GET /api/v3/discover/found': { items: [] } });
		const onundo = vi.fn();
		const ondismiss = vi.fn();

		const view = await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			automaticUndo: { pending: false, onundo, ondismiss }
		});

		await expect.element(page.getByText('MATCHED AUTOMATICALLY')).toBeVisible();
		await page.getByRole('button', { name: 'Undo match' }).click();
		expect(onundo).toHaveBeenCalledTimes(1);
		await page.getByRole('button', { name: 'Keep', exact: true }).click();
		expect(ondismiss).toHaveBeenCalledTimes(1);
		view.unmount();

		await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			automaticUndo: null
		});
		expect(page.getByText('MATCHED AUTOMATICALLY').elements()).toHaveLength(0);
	});

	it('renders genre chips in a row beneath meta and omits them when empty', async () => {
		fakeApi({ 'GET /api/v3/discover/found': { items: [] } });

		const withGenres = await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			genres: ['Post-Punk', 'New Wave', 'Shoegaze']
		});
		const artistBtn = page.getByRole('button', { name: baseAlbum.artist_name });
		await expect.element(artistBtn).toBeVisible();
		const artistRect = artistBtn.element().getBoundingClientRect();
		for (const name of ['Post-Punk', 'New Wave', 'Shoegaze']) {
			const link = page.getByRole('link', { name });
			await expect.element(link).toHaveAttribute('href', `/genre?name=${encodeURIComponent(name)}`);
			expect(link.element().getBoundingClientRect().top).toBeGreaterThanOrEqual(
				artistRect.bottom - 1
			);
		}
		withGenres.unmount();

		await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			genres: []
		});
		expect(page.getByRole('link', { name: 'Post-Punk' }).query()).toBeNull();
	});

	it('shows visible Option A hero actions on owned partial albums and incomplete server copies', async () => {
		signInAs('user');
		const api = fakeApi({
			'GET /api/v3/discover/found': { items: [] },
			'GET /api/v3/library/albums/{album_id}/edition': apiError(404, 'NOT_FOUND', 'No edition'),
			'POST /api/v3/me/library/albums': { albums: [{ id: 'local-part-1', place: 'yours' }] },
			'POST /api/v3/me/library/tracks': { tracks: [{ id: 'tr-1', place: 'yours' }] }
		});

		const ownedPartial = await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			libraryInLibrary: true,
			localAlbumId: 'local-part-1',
			place: 'yours',
			localCopies: [
				{
					id: 'local-part-1',
					title: baseAlbum.title,
					artist_name: baseAlbum.artist_name,
					track_count: 12,
					mine_track_count: 3,
					total_size_bytes: 1024,
					place: 'yours',
					formats: ['FLAC']
				} as never
			]
		});
		await expect.element(page.getByText(/3 of 12 tracks/)).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Add whole album' })).toBeVisible();
		await page.getByRole('button', { name: 'Add whole album' }).click();
		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/me/library/albums').map((c) => c.body)).toEqual([
				{ album_ids: ['local-part-1'] }
			])
		);
		ownedPartial.unmount();

		const singleTrackHere = await renderWithQuery(AlbumHeader, {
			...defaultProps(),
			libraryInLibrary: true,
			localAlbumId: 'local-part-2',
			place: 'on_server',
			songsHere: ['tr-1']
		});
		await expect.element(page.getByRole('button', { name: 'Add only this track' })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Add whole album' })).toBeVisible();
		singleTrackHere.unmount();
	});
});
