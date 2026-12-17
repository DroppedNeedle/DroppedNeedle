import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { AlbumDetailView, TrackView } from '$lib/features/library/queries/types';
import type { MembershipPreviewResponse } from '$lib/features/library-management/queries/LibraryOperationsTypes';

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

function track(id: string, number: number): TrackView {
	return {
		id,
		title: `Track ${number}`,
		album_id: album.id,
		album_title: album.title,
		artist_id: album.artist_id,
		artist_name: album.artist_name,
		album_artist_id: album.artist_id,
		album_artist_name: album.artist_name,
		recording_mbid: null,
		release_group_mbid: album.release_group_mbid,
		artist_mbid: null,
		album_artist_mbid: null,
		disc_number: 1,
		track_number: number,
		year: 2024,
		genre: 'Rock',
		duration_seconds: 150,
		format: 'flac',
		bit_rate: null,
		sample_rate: null,
		bit_depth: null,
		channels: null,
		file_size_bytes: 500,
		date_added: 1,
		cover_available: false,
		art_missing: false,
		favorite: false,
		place: 'yours',
		row_revision: 1
	};
}

const tracks = [track('track-1', 1), track('track-2', 2)];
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

const h = vi.hoisted(() => ({
	previewData: undefined as MembershipPreviewResponse | undefined,
	preview: vi.fn(),
	apply: vi.fn(),
	setLock: vi.fn(),
	previewKinds: [] as string[],
	applyKinds: [] as string[]
}));

vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: { isAdmin: true, user: { id: 'admin-1' } },
	LAST_USER_ID_KEY: 'msr:last_user_id'
}));
vi.mock('$lib/features/library/queries/LibraryQueries.svelte', () => ({
	getLibraryAlbumsQuery: () => ({ data: { items: [] } }),
	getLibraryAlbumDetailQuery: () => ({ data: undefined, refetch: vi.fn() })
}));
vi.mock('$lib/features/library/queries/LibraryCatalogMutations.svelte', () => ({
	createPreviewAlbumMembershipMutation: (kind: string) => {
		h.previewKinds.push(kind);
		return {
			mutateAsync: async (input: unknown) => {
				const result = await h.preview(input);
				h.previewData = previewResult;
				return result;
			},
			get data() {
				return h.previewData;
			},
			isPending: false,
			reset: () => {
				h.previewData = undefined;
			}
		};
	},
	createApplyAlbumMembershipMutation: (kind: string) => {
		h.applyKinds.push(kind);
		return { mutateAsync: h.apply, isPending: false };
	},
	createSetAlbumGroupingLockMutation: () => ({
		mutateAsync: h.setLock,
		isPending: false
	})
}));

import AlbumGroupingDialog from './AlbumGroupingDialog.svelte';

async function openSplitAndPreview(dialog: { start: (action: 'split') => void }): Promise<void> {
	dialog.start('split');
	await page.getByRole('checkbox', { name: /1.1 Track 1/ }).click();
	await page.getByRole('button', { name: 'Preview changes' }).click();
}

beforeEach(() => {
	vi.clearAllMocks();
	h.previewData = undefined;
	h.previewKinds = [];
	h.applyKinds = [];
	h.preview.mockResolvedValue(previewResult);
	h.apply.mockResolvedValue({ kind: 'split' });
	h.setLock.mockResolvedValue({
		local_album_id: album.id,
		grouping_locked: true,
		album_revision: 6,
		catalog_revision: 12
	});
});

describe('AlbumGroupingDialog', () => {
	it('keeps a stale grouping open and returns to Preview', async () => {
		h.apply.mockRejectedValue(new Error('stale revision'));
		const view = await render(AlbumGroupingDialog, {
			props: { album, tracks }
		} as unknown as Parameters<typeof render>[1]);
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
		const view = await render(AlbumGroupingDialog, {
			props: { album, tracks, siblingCopies: [album, sibling] }
		} as unknown as Parameters<typeof render>[1]);

		(view.component as unknown as { start: (action: 'merge') => void }).start('merge');

		await expect.element(page.getByText('Other copies of this album')).toBeVisible();
		const radio = page.getByRole('radio', {
			name: /Stunt.*1\/13 tracks.*1998 · US · CD.*FLAC.*One Week/
		});
		await expect.element(radio).toBeVisible();
		await expect.element(radio).toBeChecked();
	});

	it('lets an admin toggle Lock track grouping from the dialog', async () => {
		const view = await render(AlbumGroupingDialog, {
			props: { album, tracks }
		} as unknown as Parameters<typeof render>[1]);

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

		expect(h.setLock).toHaveBeenCalledWith({
			albumId: 'album-1',
			locked: true,
			expectedAlbumRevision: 5
		});

		// Subsequent preview uses the bumped revision (6), not the stale initial revision (5).
		await page.getByRole('checkbox', { name: /1.1 Track 1/ }).click();
		await page.getByRole('button', { name: 'Preview changes' }).click();
		expect(h.preview).toHaveBeenCalledWith(
			expect.objectContaining({
				albumId: 'album-1',
				request: expect.objectContaining({
					expected_album_revisions: { 'album-1': 6 }
				})
			})
		);
	});
});
