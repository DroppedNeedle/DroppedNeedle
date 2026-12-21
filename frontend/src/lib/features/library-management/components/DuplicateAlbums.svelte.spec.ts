import { page } from 'vitest/browser';
import { afterEach, describe, expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

import DuplicateAlbums from './DuplicateAlbums.svelte';

afterEach(() => authStore.clear());

const GROUP_MBID = '3f3a6d95-326e-4384-80b0-0744f20f24ff';
const REC_MBID = '4f3a6d95-326e-4384-80b0-0744f20f2401';
const REC_NO_ARTIST_MBID = '4f3a6d95-326e-4384-80b0-0744f20f2402';
const RG_A = '5f3a6d95-326e-4384-80b0-0744f20f2401';
const RG_B = '5f3a6d95-326e-4384-80b0-0744f20f2402';

function signIn(role: 'admin' | 'trusted'): void {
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

const duplicatesPage: RouteData<'GET /api/v3/library/duplicates'> = {
	items: [
		{
			id: GROUP_MBID,
			kind: 'albums',
			title: 'Stunt',
			artist: 'Barenaked Ladies',
			classes: ['different_releases', 'incomplete_copy'],
			copies: [
				{
					album_id: 'copy-1',
					title: 'Stunt',
					artist: 'Barenaked Ladies',
					cover_available: false,
					decision_source: 'automatic',
					doubted: false,
					evidence: 'stored_match',
					formats: ['flac'],
					release_group_mbid: GROUP_MBID,
					release_mbid: 'rel-13',
					total_size_bytes: 30_000_000,
					track_count: 1
				},
				{
					album_id: 'copy-2',
					title: 'Stunt',
					artist: 'Barenaked Ladies',
					cover_available: false,
					decision_source: 'manual',
					doubted: false,
					evidence: 'stored_match',
					formats: ['flac'],
					release_group_mbid: GROUP_MBID,
					release_mbid: 'rel-16',
					total_size_bytes: 32_000_000,
					track_count: 1
				},
				{
					album_id: 'copy-doubted',
					title: 'Stunt (Tagged)',
					artist: 'Barenaked Ladies',
					cover_available: false,
					decision_source: null,
					doubted: true,
					evidence: 'file_tags',
					formats: ['mp3'],
					release_group_mbid: null,
					release_mbid: null,
					total_size_bytes: 12_000_000,
					track_count: 1
				},
				{
					album_id: 'copy-unmatched',
					title: 'STUNT',
					artist: 'Barenaked Ladies',
					cover_available: false,
					decision_source: null,
					doubted: false,
					evidence: 'same_names',
					formats: ['flac'],
					release_group_mbid: null,
					release_mbid: null,
					total_size_bytes: 30_000_000,
					track_count: 1
				}
			]
		}
	],
	next_cursor: null,
	total: 1
};

const recordingsPage: RouteData<'GET /api/v3/library/duplicates'> = {
	items: [
		{
			id: `recording:${REC_MBID}`,
			kind: 'recordings',
			title: 'Paranoid Android',
			artist: 'Radiohead',
			classes: [],
			copies: [
				{
					album_id: 'album-a',
					title: 'Paranoid Android (Single)',
					artist: 'Radiohead',
					cover_available: false,
					decision_source: 'automatic',
					doubted: false,
					evidence: 'recording',
					formats: ['flac'],
					release_group_mbid: RG_A,
					release_mbid: 'rel-single',
					total_size_bytes: 20_000_000,
					track_count: 1
				},
				{
					album_id: 'album-b',
					title: 'OK Computer',
					artist: 'Radiohead',
					cover_available: false,
					decision_source: 'manual',
					doubted: false,
					evidence: 'recording',
					formats: ['flac'],
					release_group_mbid: RG_B,
					release_mbid: 'rel-album',
					total_size_bytes: 318_000_000,
					track_count: 12
				}
			]
		},
		{
			id: `recording:${REC_NO_ARTIST_MBID}`,
			kind: 'recordings',
			title: 'Untitled Instrumental',
			artist: '',
			classes: [],
			copies: [
				{
					album_id: 'album-c',
					title: 'Archive A',
					artist: '',
					cover_available: false,
					decision_source: 'automatic',
					doubted: false,
					evidence: 'recording',
					formats: ['flac'],
					release_group_mbid: RG_A,
					release_mbid: 'rel-c',
					total_size_bytes: 10_000_000,
					track_count: 2
				},
				{
					album_id: 'album-d',
					title: 'Archive B',
					artist: '',
					cover_available: false,
					decision_source: 'automatic',
					doubted: false,
					evidence: 'recording',
					formats: ['mp3'],
					release_group_mbid: RG_B,
					release_mbid: 'rel-d',
					total_size_bytes: 5_000_000,
					track_count: 5
				}
			]
		}
	],
	next_cursor: null,
	total: 2
};

describe('DuplicateAlbums', () => {
	it('links matched copies with ?copy=<album_id> and gives admins a Merge copies link', async () => {
		signIn('admin');
		fakeApi({ 'GET /api/v3/library/duplicates': duplicatesPage });

		await renderWithQuery(DuplicateAlbums, {});

		const links = page.getByRole('link', { name: 'Open Stunt' });
		await expect.element(links.nth(0)).toHaveAttribute('href', `/album/${GROUP_MBID}?copy=copy-1`);
		await expect.element(links.nth(1)).toHaveAttribute('href', `/album/${GROUP_MBID}?copy=copy-2`);
		await expect
			.element(page.getByRole('link', { name: 'Open Stunt (Tagged)' }))
			.toHaveAttribute('href', '/album/copy-doubted');
		await expect
			.element(page.getByRole('link', { name: 'Open STUNT', exact: true }))
			.toHaveAttribute('href', '/album/copy-unmatched');
		await expect.element(page.getByText('Same title and artist')).toBeVisible();

		const mergeLink = page.getByRole('link', { name: 'Merge copies...' });
		await expect.element(mergeLink).toBeVisible();
		await expect
			.element(mergeLink)
			.toHaveAttribute('href', `/album/${GROUP_MBID}?copy=copy-1&merge=1`);
	});

	it('hides Merge copies for non-admin curators', async () => {
		signIn('trusted');
		fakeApi({ 'GET /api/v3/library/duplicates': duplicatesPage });

		await renderWithQuery(DuplicateAlbums, {});

		await expect.element(page.getByRole('link', { name: 'Open Stunt' }).first()).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Merge copies...' }))
			.not.toBeInTheDocument();
	});

	it('switches to Repeated recordings with quiet headers, copy links, and no merge or fewer-tracks warnings', async () => {
		signIn('admin');
		const api = fakeApi({
			'GET /api/v3/library/duplicates': (req) =>
				req.query.get('kind') === 'recordings' ? recordingsPage : duplicatesPage
		});

		await renderWithQuery(DuplicateAlbums, {});

		await expect.element(page.getByRole('link', { name: 'Merge copies...' })).toBeVisible();
		await page.getByRole('radio', { name: 'Repeated recordings' }).click();

		await expect.element(page.getByRole('list', { name: 'Repeated recordings' })).toBeVisible();
		await expect.element(page.getByText('Radiohead · on 2 albums')).toBeVisible();
		await expect.element(page.getByText('on 2 albums', { exact: true })).toBeVisible();
		await expect
			.element(page.getByText('Verified recording, found automatically').first())
			.toBeVisible();
		await expect.element(page.getByText('Verified recording, chosen by hand')).toBeVisible();

		await expect
			.element(page.getByRole('link', { name: 'Open Paranoid Android (Single)' }))
			.toHaveAttribute('href', `/album/${RG_A}?copy=album-a`);
		await expect
			.element(page.getByRole('link', { name: 'Open OK Computer' }))
			.toHaveAttribute('href', `/album/${RG_B}?copy=album-b`);
		await expect
			.element(page.getByRole('img', { name: 'OK Computer' }))
			.toHaveAttribute('data-src', '/api/v3/covers/album/album-b?size=250');

		await expect
			.element(page.getByRole('link', { name: 'Merge copies...' }))
			.not.toBeInTheDocument();
		await expect.element(page.getByText('Fewer tracks')).not.toBeInTheDocument();
		await expect
			.element(page.getByText('Repeated recording', { exact: true }))
			.not.toBeInTheDocument();

		const requestedKinds = api
			.calls('GET /api/v3/library/duplicates')
			.map((req) => req.query.get('kind'));
		expect(requestedKinds).toContain('recordings');
	});
});
