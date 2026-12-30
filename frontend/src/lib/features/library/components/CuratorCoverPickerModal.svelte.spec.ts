import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { albumCoverRefreshToken, clearCoverRefresh } from '$lib/media/coverRefresh.svelte';
import { toastStore } from '$lib/stores/toast';
import CuratorCoverPickerModal from './CuratorCoverPickerModal.svelte';

const ALBUM_ID = 'local-album-1';
const RG_MBID = '11111111-1111-4111-8111-111111111111';

const mixedCandidates: RouteData<'GET /api/v3/library/albums/{id}/cover-candidates'> = {
	album_id: ALBUM_ID,
	active: {
		source: 'folder',
		is_manual: false,
		cover_version: 2,
		content_hash: 'folder-hash-1',
		width: 1400,
		height: 1400,
		format: 'JPEG',
		byte_size: 421_888,
		locator_label: 'cover.jpg'
	},
	embedded: [
		{
			id: 'track-1',
			label: '12 tracks',
			track_count: 12,
			width: 500,
			height: 500,
			format: 'JPEG',
			byte_size: 86_016,
			content_hash: 'emb-hash-1',
			is_active: false
		}
	],
	folder: [
		{
			id: '0:cover.jpg',
			label: 'cover.jpg',
			track_count: 0,
			width: 1400,
			height: 1400,
			format: 'JPEG',
			byte_size: 421_888,
			content_hash: 'folder-hash-1',
			is_active: true
		},
		{
			id: '0:front.png',
			label: 'front.png',
			track_count: 0,
			width: 1200,
			height: 1200,
			format: 'PNG',
			byte_size: 1_887_436,
			content_hash: 'folder-hash-2',
			is_active: false
		}
	],
	archive_status: 'loaded',
	archive: [
		{
			entity: 'release',
			image_id: 'caa-100',
			thumbnail_url:
				'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7',
			front: true,
			back: false,
			types: ['Front'],
			comment: 'Japanese obi'
		}
	]
};

beforeEach(() => {
	clearCoverRefresh();
	signInAs('trusted');
});

afterEach(() => {
	vi.restoreAllMocks();
	toastStore.hide();
});

describe('CuratorCoverPickerModal', () => {
	it('lists mixed candidates, lets a curator select and apply one, and busts the album cover cache', async () => {
		const api = fakeApi({
			'GET /api/v3/library/albums/{id}/cover-candidates': mixedCandidates,
			'PUT /api/v3/library/albums/{id}/cover': {
				album_id: ALBUM_ID,
				source: 'manual',
				is_manual: true,
				cover_version: 3,
				content_hash: 'caa-hash-100'
			}
		});
		const toastSpy = vi.spyOn(toastStore, 'show');

		await renderWithQuery(CuratorCoverPickerModal, {
			open: true,
			albumId: ALBUM_ID,
			albumTitle: 'Dummy',
			artistName: 'Portishead',
			releaseGroupMbid: RG_MBID,
			coverVersion: 2
		});

		await expect.element(page.getByText('Embedded (1)')).toBeVisible();
		await expect.element(page.getByText('Album folder (2)')).toBeVisible();
		await expect.element(page.getByText('Cover Art Archive (1)')).toBeVisible();
		expect(page.getByRole('button', { name: 'Reset to automatic' }).elements()).toHaveLength(0);
		expect(page.getByRole('button', { name: 'Open Organize...' }).elements()).toHaveLength(0);

		const applyBtn = page.getByRole('button', { name: 'Use selected cover' });
		await expect.element(applyBtn).toBeDisabled();

		await page.getByRole('button', { name: /Front cover/i }).click();
		await expect.element(applyBtn).toBeEnabled();
		await applyBtn.click();

		await vi.waitFor(() =>
			expect(api.calls('PUT /api/v3/library/albums/{id}/cover')).toHaveLength(1)
		);
		expect(api.calls('PUT /api/v3/library/albums/{id}/cover')[0].body).toEqual({
			kind: 'archive',
			entity: 'release',
			image_id: 'caa-100'
		});
		await vi.waitFor(() => expect(albumCoverRefreshToken(ALBUM_ID)).toBe('caa-hash-100'));
		await vi.waitFor(() =>
			expect(toastSpy).toHaveBeenCalledWith({
				message: 'Album cover updated.',
				type: 'success'
			})
		);
	});

	it('shows Reset to automatic and scan-protection note for active manual covers, and admin-only Organize handoff', async () => {
		const onorganizefiles = vi.fn();
		const toastSpy = vi.spyOn(toastStore, 'show');
		const api = fakeApi({
			'GET /api/v3/library/albums/{id}/cover-candidates': {
				...mixedCandidates,
				active: {
					...mixedCandidates.active,
					source: 'manual',
					is_manual: true,
					cover_version: 5
				}
			},
			'DELETE /api/v3/library/albums/{id}/cover': {
				album_id: ALBUM_ID,
				source: 'folder',
				is_manual: false,
				cover_version: 6,
				content_hash: 'folder-hash-1'
			}
		});

		await renderWithQuery(CuratorCoverPickerModal, {
			open: true,
			albumId: ALBUM_ID,
			albumTitle: 'Dummy',
			artistName: 'Portishead',
			releaseGroupMbid: RG_MBID,
			onorganizefiles
		});

		await expect.element(page.getByText('Protected from library scans.')).toBeVisible();
		const resetBtn = page.getByRole('button', { name: 'Reset to automatic' });
		await expect.element(resetBtn).toBeVisible();
		const organizeBtn = page.getByRole('button', { name: 'Open Organize...' });
		await expect.element(organizeBtn).toBeVisible();

		await organizeBtn.click();
		expect(onorganizefiles).toHaveBeenCalledTimes(1);

		await resetBtn.click();
		await vi.waitFor(() =>
			expect(api.calls('DELETE /api/v3/library/albums/{id}/cover')).toHaveLength(1)
		);
		await vi.waitFor(() => expect(albumCoverRefreshToken(ALBUM_ID)).toBe('folder-hash-1'));
		await vi.waitFor(() =>
			expect(toastSpy).toHaveBeenCalledWith({
				message: 'Reset to automatic album cover.',
				type: 'success'
			})
		);
	});

	it('renders unlinked notice, CAA outage partial state with Retry, and validates file uploads before submitting', async () => {
		const toastSpy = vi.spyOn(toastStore, 'show');
		const api = fakeApi({
			'GET /api/v3/library/albums/{id}/cover-candidates': {
				...mixedCandidates,
				archive_status: 'unavailable',
				archive: []
			},
			'POST /api/v3/library/albums/{id}/cover/upload': {
				album_id: ALBUM_ID,
				source: 'manual',
				is_manual: true,
				cover_version: 4,
				content_hash: 'uploaded-png-hash'
			}
		});

		const view = await renderWithQuery(CuratorCoverPickerModal, {
			open: true,
			albumId: ALBUM_ID,
			albumTitle: 'Dummy',
			artistName: 'Portishead'
		});

		await expect
			.element(page.getByText('Cover Art Archive did not answer. Local covers stay selectable.'))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Retry' })).toBeVisible();
		// Local candidates remain selectable during CAA outage.
		await expect.element(page.getByRole('button', { name: /cover\.jpg/i })).toBeVisible();

		// Reject SVG client-side with role="alert".
		const fileInput = page.getByLabelText('Upload cover image');
		const svgFile = new File(['<svg></svg>'], 'cover.svg', { type: 'image/svg+xml' });
		await fileInput.upload(svgFile);
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('Unsupported format. Choose a JPEG, PNG, or WebP image under 10 MB.');
		expect(api.calls('POST /api/v3/library/albums/{id}/cover/upload')).toHaveLength(0);

		// Accept valid PNG and upload on apply.
		const pngFile = new File(
			[new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])],
			'custom.png',
			{
				type: 'image/png'
			}
		);
		await fileInput.upload(pngFile);
		await expect.element(page.getByText('custom.png')).toBeVisible();
		await page.getByRole('button', { name: 'Use selected cover' }).click();

		await vi.waitFor(() =>
			expect(api.calls('POST /api/v3/library/albums/{id}/cover/upload')).toHaveLength(1)
		);
		await vi.waitFor(() => expect(albumCoverRefreshToken(ALBUM_ID)).toBe('uploaded-png-hash'));
		await vi.waitFor(() =>
			expect(toastSpy).toHaveBeenCalledWith({
				message: 'Album cover updated.',
				type: 'success'
			})
		);
		view.unmount();

		// Unlinked album shows calm notice.
		api.use({
			'GET /api/v3/library/albums/{id}/cover-candidates': {
				...mixedCandidates,
				archive_status: 'unlinked',
				archive: []
			}
		});
		await renderWithQuery(CuratorCoverPickerModal, {
			open: true,
			albumId: ALBUM_ID,
			albumTitle: 'Unlinked Demo',
			artistName: 'Local Band'
		});
		await expect
			.element(page.getByText('Match this album to MusicBrainz to browse Cover Art Archive.'))
			.toBeVisible();
	});
});
