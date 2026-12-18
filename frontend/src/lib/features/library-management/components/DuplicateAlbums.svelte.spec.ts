import { page } from 'vitest/browser';
import { afterEach, describe, expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

import DuplicateAlbums from './DuplicateAlbums.svelte';

afterEach(() => authStore.clear());

const GROUP_MBID = '3f3a6d95-326e-4384-80b0-0744f20f24ff';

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

	it('lists a repeated recording as its own group with album links and no Merge', async () => {
		signIn('admin');
		fakeApi({
			'GET /api/v3/library/duplicates': {
				items: [
					{
						id: 'recording:rec-732',
						title: 'Song',
						artist: 'Aurora',
						classes: ['repeated_recording'],
						copies: [
							{
								album_id: 'album-1',
								title: 'First Pressing',
								artist: 'Aurora',
								cover_available: false,
								decision_source: null,
								doubted: false,
								evidence: 'recording',
								formats: ['flac'],
								release_mbid: null,
								total_size_bytes: 30_000_000,
								track_count: 1
							},
							{
								album_id: 'album-2',
								title: 'Second Pressing',
								artist: 'Aurora',
								cover_available: false,
								decision_source: null,
								doubted: false,
								evidence: 'recording',
								formats: ['flac'],
								release_mbid: null,
								total_size_bytes: 30_000_000,
								track_count: 1
							}
						]
					}
				],
				next_cursor: null,
				total: 1
			}
		});

		await renderWithQuery(DuplicateAlbums, {});

		await expect.element(page.getByText('Repeated recording')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Open First Pressing' }))
			.toHaveAttribute('href', '/album/album-1');
		await expect
			.element(page.getByRole('link', { name: 'Open Second Pressing' }))
			.toHaveAttribute('href', '/album/album-2');
		await expect.element(page.getByText('Shares the recording').first()).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Merge copies...' }))
			.not.toBeInTheDocument();
	});
});
