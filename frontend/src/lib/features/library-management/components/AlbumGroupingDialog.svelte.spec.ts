import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { apiError, fakeApi, type FakeRoutes } from '$lib/test/api';
import { makeTrack, signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import type { AlbumDetailView, TrackView } from '$lib/features/library/queries/types';
import type { MembershipPreviewResponse } from '$lib/features/library-management/queries/LibraryOperationsTypes';

import AlbumGroupingDialog from './AlbumGroupingDialog.svelte';

const album: AlbumDetailView = {
	id: 'album-1',
	title: 'Grouped Album',
	artist_name: 'Local Artist',
	artist_id: 'artist-1',
	release_group_mbid: 'rg-1',
	release_mbid: null,
	artist_mbid: null,
	identity_state: 'linked',
	guess_contradicted: false,
	track_count: 2,
	total_duration_seconds: 300,
	total_size_bytes: 1000,
	format: 'flac',
	year: 2024,
	is_compilation: false,
	cover_available: false,
	art_missing: false,
	favorite: false,
	place: 'yours',
	date_added: 1,
	row_revision: 5,
	listing_revision: 1,
	can_forget: false,
	grouping_locked: false,
	pending_review_id: null,
	contribution_id: null,
	contribution_state: null
};

const tracks: TrackView[] = [1, 2].map((number) =>
	makeTrack({
		id: `track-${number}`,
		title: `Track ${number}`,
		album_id: album.id,
		album_title: album.title,
		artist_id: album.artist_id,
		artist_name: album.artist_name,
		album_artist_id: album.artist_id,
		album_artist_name: album.artist_name,
		release_group_mbid: album.release_group_mbid,
		track_number: number,
		genre: 'Rock',
		duration_seconds: 150,
		file_size_bytes: 500,
		art_missing: false
	})
);

const previewResult: MembershipPreviewResponse = {
	preview_token: 'preview-1',
	source_album_ids: ['album-1'],
	target_album_id: null,
	track_ids: ['track-1'],
	identity_conflicts: ['rg-1'],
	aliases: ['album-1'],
	automatic_groups: [],
	reference_counts: { playlists: 2, play_history: 7 },
	edition_changes: []
};

function serve(overrides: FakeRoutes = {}) {
	let currentAlbum = { ...album };
	return fakeApi({
		'GET /api/v3/library/albums/{id}': () => currentAlbum,
		'POST /api/v3/library/albums/{album_id}/split-preview': previewResult,
		'POST /api/v3/library/albums/{album_id}/split': {
			kind: 'split',
			source_album_ids: ['album-1'],
			retired_artist_ids: [],
			track_ids: ['track-1'],
			target_album_id: 'album-new',
			catalog_revision: 13
		},
		'PUT /api/v3/library/albums/{album_id}/grouping-lock': ({ body }) => {
			const locked = Boolean((body as { locked?: boolean })?.locked);
			currentAlbum = { ...currentAlbum, grouping_locked: locked, row_revision: 6 };
			return {
				local_album_id: album.id,
				grouping_locked: locked,
				album_revision: 6,
				catalog_revision: 12
			};
		},
		...overrides
	});
}

async function openSplitAndPreview(dialog: { start: (action: 'split') => void }): Promise<void> {
	dialog.start('split');
	await page.getByRole('checkbox', { name: /1.1 Track 1/ }).click();
	await page.getByRole('button', { name: 'Preview changes' }).click();
}

beforeEach(() => {
	signInAs('admin');
});

describe('AlbumGroupingDialog', () => {
	it('keeps a stale grouping open and returns to Preview', async () => {
		serve({
			'POST /api/v3/library/albums/{album_id}/split': apiError(409, 'CONFLICT', 'stale revision')
		});
		const view = await renderWithQuery(AlbumGroupingDialog, { album, tracks });
		await openSplitAndPreview(view.component as unknown as { start: (action: 'split') => void });
		await page.getByRole('checkbox', { name: /preserves files and tags/ }).click();
		await page.getByRole('button', { name: 'Apply split album' }).click();
		await expect.element(page.getByText(/local grouping changed after this preview/)).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Preview changes' })).toBeVisible();
	});

	it('pre-lists sibling copies with readable labels and pre-selects the only sibling on merge', async () => {
		const sibling = {
			...album,
			id: 'album-2',
			title: 'Stunt',
			track_count: 1,
			expected_track_count: 13,
			format: 'flac',
			edition_label: '1998 · US · CD',
			sample_track_title: 'One Week'
		};
		serve({
			'GET /api/v3/library/albums/{id}': ({ params }) => (params.id === 'album-2' ? sibling : album)
		});
		const view = await renderWithQuery(AlbumGroupingDialog, {
			album,
			tracks,
			siblingCopies: [album, sibling]
		});

		(view.component as unknown as { start: (action: 'merge') => void }).start('merge');

		await expect.element(page.getByText('Other copies of this album')).toBeVisible();
		const radio = page.getByRole('radio', {
			name: /Stunt.*1\/13 tracks.*1998 · US · CD.*FLAC.*One Week/
		});
		await expect.element(radio).toBeVisible();
		await expect.element(radio).toBeChecked();
	});

	it('lets an admin toggle Lock track grouping from the dialog', async () => {
		const api = serve();
		const view = await renderWithQuery(AlbumGroupingDialog, { album, tracks });

		(view.component as unknown as { start: (action: 'split') => void }).start('split');

		await expect
			.element(
				page.getByText(
					'Changes how tracks are grouped in DroppedNeedle. Does not touch files on disk.'
				)
			)
			.toBeVisible();
		const toggle = page.getByRole('checkbox', { name: 'Lock track grouping' });
		await expect.element(toggle).not.toBeChecked();
		await toggle.click();

		const lockRoute = 'PUT /api/v3/library/albums/{album_id}/grouping-lock' as const;
		await expect.poll(() => api.calls(lockRoute).length).toBe(1);
		expect(api.calls(lockRoute)[0]?.params).toEqual({ album_id: 'album-1' });
		expect(api.calls(lockRoute)[0]?.body).toEqual({
			locked: true,
			expected_album_revision: 5
		});

		// Subsequent preview uses the bumped revision (6), not the stale initial revision (5).
		await page.getByRole('checkbox', { name: /1.1 Track 1/ }).click();
		await page.getByRole('button', { name: 'Preview changes' }).click();
		const previewRoute = 'POST /api/v3/library/albums/{album_id}/split-preview' as const;
		await expect.poll(() => api.calls(previewRoute).length).toBe(1);
		expect(api.calls(previewRoute)[0]?.params).toEqual({ album_id: 'album-1' });
		expect(api.calls(previewRoute)[0]?.body).toMatchObject({
			expected_album_revisions: { 'album-1': 6 }
		});
	});
});
