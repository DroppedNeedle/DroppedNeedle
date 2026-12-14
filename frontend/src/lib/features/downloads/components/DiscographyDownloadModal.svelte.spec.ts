import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import {
	discographyDownloadStore,
	type DiscographyRelease
} from '$lib/features/downloads/state/discographyDownload.svelte';
import FollowControl from '$lib/features/following/components/FollowControl.svelte';

import DiscographyDownloadModal from './DiscographyDownloadModal.svelte';

const ARTIST = '10adbe5e-0000-4000-8000-000000000072';
const RELEASES: DiscographyRelease[] = [
	{
		id: '20adbe5e-0000-4000-8000-000000000001',
		title: 'Mezzanine',
		type: 'Album',
		year: 1998
	}
];

const BATCH_OK = {
	success: true,
	message: 'Requested 1 album',
	requested: 1,
	skipped: 0,
	overflow: 0,
	status: 'pending' as const
};

beforeEach(() => {
	localStorage.clear();
	discographyDownloadStore.close();
	authStore.setUser(
		toAuthUser({
			id: 'user-1',
			display_name: 'Ada',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'Ada'
		})
	);
});

afterEach(() => {
	discographyDownloadStore.close();
});

describe('DiscographyDownloadModal follow sync', () => {
	it('does not fetch follow status while the modal is closed', async () => {
		const api = fakeApi({
			'GET /api/v3/artists/{artist_mbid}/follow-status': {
				artist_mbid: ARTIST,
				followed: false,
				auto_download: false,
				auto_download_state: 'none'
			}
		});

		await renderWithQuery(DiscographyDownloadModal, {}, { client: queryClient });

		await expect.element(page.getByText('Download Discography')).not.toBeVisible();
		expect(api.calls('GET /api/v3/artists/{artist_mbid}/follow-status')).toHaveLength(0);
	});

	it('shows a quiet loading line without flashing switches while status loads', async () => {
		let resolveStatus!: (value: {
			artist_mbid: string;
			followed: boolean;
			auto_download: boolean;
			auto_download_state: 'none';
		}) => void;
		const statusPromise = new Promise<{
			artist_mbid: string;
			followed: boolean;
			auto_download: boolean;
			auto_download_state: 'none';
		}>((resolve) => {
			resolveStatus = resolve;
		});

		fakeApi({
			'GET /api/v3/artists/{artist_mbid}/follow-status': () => statusPromise
		});

		discographyDownloadStore.show('Massive Attack', ARTIST, RELEASES);
		await renderWithQuery(DiscographyDownloadModal, {}, { client: queryClient });

		await expect.element(page.getByText('Checking follow status...')).toBeVisible();
		await expect
			.element(page.getByRole('checkbox', { name: 'Follow artist for new releases' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('checkbox', { name: 'Auto-download new releases' }))
			.not.toBeInTheDocument();

		resolveStatus({
			artist_mbid: ARTIST,
			followed: false,
			auto_download: false,
			auto_download_state: 'none'
		});

		await expect
			.element(page.getByRole('checkbox', { name: 'Follow artist for new releases' }))
			.toBeVisible();
	});

	it('lets a non-follower turn on Follow + Auto-download and updates FollowControl on submit', async () => {
		let followed = false;
		let autoDownload = false;
		const api = fakeApi({
			'GET /api/v3/artists/{artist_mbid}/follow-status': () => ({
				artist_mbid: ARTIST,
				followed,
				auto_download: autoDownload,
				auto_download_state: autoDownload ? ('pending' as const) : ('none' as const)
			}),
			'POST /api/v3/requests/batches': (req) => {
				const body = req.body as { monitor_artist?: boolean; auto_download_artist?: boolean };
				if (body.monitor_artist) {
					followed = true;
					autoDownload = Boolean(body.auto_download_artist);
				}
				return BATCH_OK;
			}
		});

		await renderWithQuery(
			FollowControl,
			{ artistMbid: ARTIST, artistName: 'Massive Attack' },
			{ client: queryClient }
		);
		await expect.element(page.getByRole('button', { name: 'Follow this artist' })).toBeVisible();

		discographyDownloadStore.show('Massive Attack', ARTIST, RELEASES);
		await renderWithQuery(DiscographyDownloadModal, {}, { client: queryClient });

		const followSwitch = page.getByRole('checkbox', { name: 'Follow artist for new releases' });
		await expect.element(followSwitch).toBeVisible();
		await expect.element(followSwitch).not.toBeChecked();
		await expect
			.element(page.getByRole('checkbox', { name: 'Auto-download new releases' }))
			.not.toBeInTheDocument();

		await followSwitch.click();
		const autoSwitch = page.getByRole('checkbox', { name: 'Auto-download new releases' });
		await expect.element(autoSwitch).toBeVisible();
		await autoSwitch.click();

		await page.getByRole('button', { name: 'Download 1 Album' }).click();

		await expect.poll(() => api.calls('POST /api/v3/requests/batches').length).toBe(1);
		expect(api.calls('POST /api/v3/requests/batches')[0]?.body).toMatchObject({
			monitor_artist: true,
			auto_download_artist: true
		});
		await expect.element(page.getByText('Download Discography')).not.toBeVisible();

		// FollowControl refreshes through the shared query client without a manual reload.
		await expect
			.element(page.getByRole('button', { name: 'Following this artist, click to unfollow' }))
			.toBeVisible();
		await expect.element(page.getByText('Pending admin approval')).toBeVisible();
	});

	it('hides the Follow switch when already following and sends both flags when enabling Auto-download', async () => {
		const api = fakeApi({
			'GET /api/v3/artists/{artist_mbid}/follow-status': {
				artist_mbid: ARTIST,
				followed: true,
				auto_download: false,
				auto_download_state: 'rejected'
			},
			'POST /api/v3/requests/batches': BATCH_OK
		});

		discographyDownloadStore.show('Massive Attack', ARTIST, RELEASES);
		await renderWithQuery(DiscographyDownloadModal, {}, { client: queryClient });

		await expect.element(page.getByText('Following this artist')).toBeVisible();
		await expect.element(page.getByText('Approval declined')).toBeVisible();
		await expect
			.element(page.getByRole('checkbox', { name: 'Follow artist for new releases' }))
			.not.toBeInTheDocument();

		const autoSwitch = page.getByRole('checkbox', { name: 'Auto-download new releases' });
		await expect.element(autoSwitch).toBeVisible();
		await autoSwitch.click();

		await page.getByRole('button', { name: 'Download 1 Album' }).click();

		await expect.poll(() => api.calls('POST /api/v3/requests/batches').length).toBe(1);
		expect(api.calls('POST /api/v3/requests/batches')[0]?.body).toMatchObject({
			monitor_artist: true,
			auto_download_artist: true
		});
		await expect.element(page.getByText('Download Discography')).not.toBeVisible();
	});

	it('shows Auto-download on with zero switches when already approved', async () => {
		const api = fakeApi({
			'GET /api/v3/artists/{artist_mbid}/follow-status': {
				artist_mbid: ARTIST,
				followed: true,
				auto_download: true,
				auto_download_state: 'approved'
			},
			'POST /api/v3/requests/batches': BATCH_OK
		});

		discographyDownloadStore.show('Massive Attack', ARTIST, RELEASES);
		await renderWithQuery(DiscographyDownloadModal, {}, { client: queryClient });

		await expect.element(page.getByText('Following this artist')).toBeVisible();
		await expect.element(page.getByText('Auto-download on')).toBeVisible();
		await expect
			.element(page.getByRole('checkbox', { name: 'Follow artist for new releases' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('checkbox', { name: 'Auto-download new releases' }))
			.not.toBeInTheDocument();

		await page.getByRole('button', { name: 'Download 1 Album' }).click();

		await expect.poll(() => api.calls('POST /api/v3/requests/batches').length).toBe(1);
		expect(api.calls('POST /api/v3/requests/batches')[0]?.body).toMatchObject({
			monitor_artist: false,
			auto_download_artist: false
		});
		await expect.element(page.getByText('Download Discography')).not.toBeVisible();
	});

	it('shows Pending admin approval with zero switches when auto-download is pending', async () => {
		const api = fakeApi({
			'GET /api/v3/artists/{artist_mbid}/follow-status': {
				artist_mbid: ARTIST,
				followed: true,
				auto_download: true,
				auto_download_state: 'pending'
			},
			'POST /api/v3/requests/batches': BATCH_OK
		});

		discographyDownloadStore.show('Massive Attack', ARTIST, RELEASES);
		await renderWithQuery(DiscographyDownloadModal, {}, { client: queryClient });

		await expect.element(page.getByText('Following this artist')).toBeVisible();
		await expect.element(page.getByText('Pending admin approval')).toBeVisible();
		await expect
			.element(page.getByRole('checkbox', { name: 'Follow artist for new releases' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('checkbox', { name: 'Auto-download new releases' }))
			.not.toBeInTheDocument();

		await page.getByRole('button', { name: 'Download 1 Album' }).click();

		await expect.poll(() => api.calls('POST /api/v3/requests/batches').length).toBe(1);
		expect(api.calls('POST /api/v3/requests/batches')[0]?.body).toMatchObject({
			monitor_artist: false,
			auto_download_artist: false
		});
		await expect.element(page.getByText('Download Discography')).not.toBeVisible();
	});
});
