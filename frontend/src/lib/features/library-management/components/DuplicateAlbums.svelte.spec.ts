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
				}
			]
		}
	],
	next_cursor: null,
	total: 1
};

const duplicatesTagPage: RouteData<'GET /api/v3/library/duplicates'> = {
	items: [
		{
			id: 'tag:shared-key',
			title: 'Face to Face',
			artist: 'The Angels',
			classes: [],
			copies: [
				{
					album_id: 'tag-copy-1',
					title: 'Face to Face',
					artist: 'The Angels',
					cover_available: false,
					decision_source: null,
					doubted: false,
					evidence: 'file_tags',
					formats: ['flac'],
					release_mbid: null,
					total_size_bytes: 30_000_000,
					track_count: 2
				},
				{
					album_id: 'tag-copy-2',
					title: 'Face to Face',
					artist: 'The Angels',
					cover_available: false,
					decision_source: null,
					doubted: false,
					evidence: 'file_tags',
					formats: ['flac'],
					release_mbid: null,
					total_size_bytes: 30_000_000,
					track_count: 2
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

	it('links tag-grouped copies to their album pages and hides Merge', async () => {
		signIn('admin');
		fakeApi({ 'GET /api/v3/library/duplicates': duplicatesTagPage });

		await renderWithQuery(DuplicateAlbums, {});

		const links = page.getByRole('link', { name: 'Open Face to Face' });
		await expect.element(links.nth(0)).toHaveAttribute('href', '/album/tag-copy-1');
		await expect.element(links.nth(1)).toHaveAttribute('href', '/album/tag-copy-2');
		await expect.element(page.getByText('Grouped by its tags').first()).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Merge copies...' }))
			.not.toBeInTheDocument();
	});
});
