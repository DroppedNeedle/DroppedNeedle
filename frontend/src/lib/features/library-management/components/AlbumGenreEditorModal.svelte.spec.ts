import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import type {
	AlbumGenreEditorResponse,
	AlbumGenreSuggestionsResponse,
	ApplyAlbumGenresRequest,
	ApplyAlbumGenresResponse
} from '$lib/features/library-management/queries/types';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type FakeRoutes } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import '../../../../app.css';
import AlbumGenreEditorModal from './AlbumGenreEditorModal.svelte';

vi.mock('$app/navigation', () => ({
	goto: vi.fn()
}));

const baseEditor: AlbumGenreEditorResponse = {
	local_album_id: 'alb-1',
	title: 'Spiderland',
	album_artist_id: 'art-1',
	album_artist_name: 'Slint',
	year: 1991,
	has_cover: false,
	root_id: 'root-music',
	profile_id: 'prof-1',
	profile_name: 'Standard Organizer',
	settings_revision: 'set-rev-1',
	policy_revision: 'pol-rev-1',
	track_count: 6,
	formats: ['MP3'],
	has_id3v23_mp3: true,
	matched: true,
	release_mbid: '11111111-1111-4111-8111-111111111111',
	release_group_mbid: '22222222-2222-4222-8222-222222222222',
	can_reset_to_rules: true,
	current_genres: ['Rock'],
	proposed_genres: ['Rock'],
	excluded_by_limit: [],
	mixed_across_tracks: false,
	track_genres: [
		{
			local_track_id: 'trk-1',
			disc_number: 1,
			track_number: 1,
			title: 'Breadcrumb Trail',
			genres: ['Rock'],
			has_track_override: false
		}
	],
	album_override_id: null,
	album_override_mode: null,
	album_override_values: [],
	album_override_row_revision: null,
	track_override_count: 0,
	musicbrainz_cache_state: 'uncached',
	listenbrainz_cache_state: 'uncached',
	musicbrainz_suggestions: [],
	listenbrainz_suggestions: [],
	canonical_genres: ['Post-Rock', 'Math Rock', 'Indie Rock'],
	artist_album_count: 3,
	artist_writable_album_count: 2,
	artist_skipped_album_count: 1,
	artist_writable_track_count: 14
};

describe('AlbumGenreEditorModal', () => {
	beforeEach(async () => {
		await page.viewport(1280, 900);
		authStore.setUser(
			toAuthUser({
				id: 'admin-1',
				username: 'admin',
				username_display: 'Admin',
				role: 'admin',
				display_name: 'Admin',
				email: null,
				avatar_url: null
			})
		);
	});

	it('opens with RYM link, artist toggle default off, on-demand fetch, ID3v2.4 notice, and paper confirm before writing', async () => {
		let fetchCalls = 0;
		const applyBodies: ApplyAlbumGenresRequest[] = [];

		const routes: FakeRoutes = {
			'GET /api/v3/library/management/albums/{local_album_id}/genre-editor': () => baseEditor,
			'GET /api/v3/library/genres': () => ({
				items: [{ name: 'Slowcore', album_count: 2, track_count: 18 }]
			}),
			'POST /api/v3/library/management/albums/{local_album_id}/genre-editor/fetch-suggestions':
				() => {
					fetchCalls += 1;
					const response: AlbumGenreSuggestionsResponse = {
						musicbrainz_cache_state: 'cached',
						listenbrainz_cache_state: 'cached',
						musicbrainz_suggestions: [
							{
								raw_name: 'postrock',
								mapped_outputs: ['Post-Rock'],
								status: 'mapped',
								source: 'musicbrainz',
								count: 12,
								curated: true
							}
						],
						listenbrainz_suggestions: [
							{
								raw_name: 'math rock',
								mapped_outputs: ['Math Rock'],
								status: 'mapped',
								source: 'listenbrainz',
								count: 8,
								curated: true
							}
						]
					};
					return response;
				},
			'POST /api/v3/library/management/albums/{local_album_id}/genre-editor/apply': ({ body }) => {
				applyBodies.push(body as ApplyAlbumGenresRequest);
				const response: ApplyAlbumGenresResponse = {
					job_id: 'job-genre-1',
					operation_row_revision: 1,
					state: 'queued',
					scope: (body as ApplyAlbumGenresRequest).scope ?? 'album',
					affected_album_count: 1,
					affected_track_count: 6,
					skipped_albums: [],
					existing: false
				};
				return response;
			}
		};
		fakeApi(routes);

		await renderWithQuery(AlbumGenreEditorModal, { open: true, albumId: 'alb-1' });

		// RateYourMusic external search link is safe and targets new tab.
		const rymLink = page.getByRole('link', { name: 'RateYourMusic' });
		await expect.element(rymLink).toBeVisible();
		await expect
			.element(rymLink)
			.toHaveAttribute(
				'href',
				'https://rateyourmusic.com/search?searchtype=l&searchterm=Slint%20Spiderland'
			);
		await expect.element(rymLink).toHaveAttribute('target', '_blank');

		// Artist-wide toggle defaults OFF.
		const artistToggle = page.getByRole('checkbox', { name: /Apply to all 2 albums by Slint/i });
		await expect.element(artistToggle).toBeVisible();
		await expect.element(artistToggle).not.toBeChecked();

		// Zero automatic fetches on open; clicking Fetch latest populates suggestions.
		expect(fetchCalls).toBe(0);
		await page.getByRole('button', { name: 'Fetch latest' }).click();
		await expect.poll(() => fetchCalls).toBe(1);
		const mbPill = page.getByRole('button', { name: 'postrock -> Post-Rock' });
		await expect.element(mbPill).toBeVisible();

		// Adding a second genre on an ID3v2.3 MP3 album shows the ID3v2.4 upgrade notice.
		await expect
			.element(page.getByText(/This album has ID3v2\.3 MP3 files/i))
			.not.toBeInTheDocument();
		await mbPill.click();
		await expect.element(page.getByText(/This album has ID3v2\.3 MP3 files/i)).toBeVisible();

		// Cancel while dirty asks before discarding; Keep editing keeps the sheet open.
		await page.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(page.getByText('Discard your genre changes?')).toBeVisible();
		await page.getByRole('button', { name: 'Keep editing' }).click();
		await expect.element(page.getByText('Discard your genre changes?')).not.toBeVisible();

		// Clicking Write genres opens a paper confirmation dialog before POSTing apply.
		await page.getByRole('button', { name: 'Write genres to album' }).click();
		expect(applyBodies).toHaveLength(0);
		await expect.element(page.getByText('Write genres to 1 album?')).toBeVisible();

		// Confirming sends the ordered album genre apply request.
		await page.getByRole('button', { name: 'Write genres to album' }).last().click();
		await expect.poll(() => applyBodies.length).toBe(1);
		expect(applyBodies[0].scope).toBe('album');
		expect(applyBodies[0].mode).toBe('save_override');
		expect(applyBodies[0].genres).toEqual(['Rock', 'Post-Rock']);
	});
});
