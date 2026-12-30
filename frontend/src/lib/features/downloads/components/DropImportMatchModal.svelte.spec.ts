import { flushSync } from 'svelte';
import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import DropImportMatchModal from './DropImportMatchModal.svelte';

const SEARCH = 'GET /api/v3/search/{bucket}';
type Page = RouteData<typeof SEARCH>;

function answer(status: Page['status'], titles: string[] = []): Page {
	return {
		bucket: 'albums',
		limit: 20,
		offset: 0,
		status,
		results: titles.map((title, index) => ({
			art_missing: true,
			artist: 'Portishead',
			in_library: false,
			place: 'not_held',
			kind: 'album',
			musicbrainz_id: `release-group-${index}`,
			requested: false,
			score: 90,
			title
		}))
	};
}

function openModal() {
	return renderWithQuery(DropImportMatchModal, {
		entryId: 8,
		name: 'Dummy.zip',
		search: 'Dummy',
		fileCount: 11,
		onclose: () => {}
	});
}

beforeEach(() => {
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'Admin',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'admin',
			username_display: 'Admin'
		})
	);
});

describe('the match dialog when MusicBrainz cannot answer', () => {
	it('says the search failed, not that no album exists, and finds the album on Retry', async () => {
		let up = false;
		fakeApi({ [SEARCH]: () => (up ? answer('ok', ['Dummy']) : answer('error')) });
		await openModal();

		await expect
			.element(page.getByText('MusicBrainz album search is temporarily unavailable.'))
			.toBeVisible();
		await expect
			.element(page.getByText('No albums found', { exact: false }))
			.not.toBeInTheDocument();

		up = true;
		await page.getByRole('button', { name: 'Retry' }).click();

		await expect.element(page.getByText('Dummy', { exact: true })).toBeVisible();
		await expect
			.element(page.getByText('MusicBrainz album search is temporarily unavailable.'))
			.not.toBeInTheDocument();
	});

	it('says the search timed out', async () => {
		fakeApi({ [SEARCH]: answer('timeout') });
		await openModal();

		await expect.element(page.getByText('MusicBrainz album search timed out.')).toBeVisible();
		await expect
			.element(page.getByText('No albums found', { exact: false }))
			.not.toBeInTheDocument();
	});

	it('says the search failed when the request itself fails', async () => {
		fakeApi({ [SEARCH]: apiError(503, 'unavailable') });
		await openModal();

		await expect
			.element(page.getByText('MusicBrainz album search is temporarily unavailable.'))
			.toBeVisible();
		await expect
			.element(page.getByText('No albums found', { exact: false }))
			.not.toBeInTheDocument();
	});

	it('lists the library albums under the notice when MusicBrainz failed', async () => {
		fakeApi({ [SEARCH]: answer('error', ['Dummy']) });
		await openModal();

		await expect.element(page.getByText('Dummy', { exact: true })).toBeVisible();
		await expect
			.element(page.getByText('MusicBrainz album search is temporarily unavailable.'))
			.toBeVisible();
	});

	it('still says no albums found when MusicBrainz answered with none', async () => {
		fakeApi({ [SEARCH]: answer('ok') });
		await openModal();

		await expect.element(page.getByText('No albums found', { exact: false })).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Retry' })).not.toBeInTheDocument();
	});
});

describe('the match dialog search', () => {
	it('searches once the typing pauses, not on every change', async () => {
		const api = fakeApi({ [SEARCH]: answer('ok', ['Dummy']) });
		await openModal();
		await expect.element(page.getByText('Dummy', { exact: true })).toBeVisible();

		// In one go, so a slow machine cannot pause between two letters.
		const input = page.getByLabelText('Search for an album').element() as HTMLInputElement;
		for (const typed of ['Pri', 'Prin', 'Pride']) {
			input.value = typed;
			input.dispatchEvent(new Event('input', { bubbles: true }));
			flushSync();
		}

		await expect
			.poll(() => api.calls(SEARCH).map((call) => call.query.get('q')))
			.toEqual(['Dummy', 'Pride']);
	});

	it('resolves a pasted MusicBrainz release URL into an instant pick card with track-count fit', async () => {
		const releaseUrl = 'https://musicbrainz.org/release/11111111-2222-3333-4444-555555555555';
		const api = fakeApi({
			[SEARCH]: answer('ok', ['Dummy']),
			'GET /api/v3/held/resolve-mbid': {
				release_group_mbid: 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee',
				release_mbid: '11111111-2222-3333-4444-555555555555',
				title: 'Dummy',
				artist: 'Portishead',
				year: 1994,
				album_type: 'Album',
				disambiguation: null,
				track_counts: [10, 11],
				matched_release_track_count: 11,
				formats: ['CD'],
				in_library: false
			},
			'POST /api/v3/held/{entry_id}/match': {
				imported: 11,
				already_owned: 0,
				discarded: 0,
				still_held: 0,
				message: null
			}
		});
		await openModal();

		const input = page.getByLabelText('Search for an album');
		await input.fill(releaseUrl);

		await expect.element(page.getByText('11 / 11 tracks')).toBeVisible();
		await expect.element(page.getByText('CD', { exact: true })).toBeVisible();

		await page.getByRole('button', { name: 'Match to this album' }).click();
		await expect.poll(() => api.calls('POST /api/v3/held/{entry_id}/match').length).toBe(1);
		expect(api.calls('POST /api/v3/held/{entry_id}/match')[0].body).toEqual({
			release_group_mbid: 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee',
			file_ids: null
		});
	});

	it('browses by artist discography and matches a selected release', async () => {
		const api = fakeApi({
			[SEARCH]: (request) => {
				if (request.params.bucket === 'artists') {
					return {
						bucket: 'artists',
						limit: 15,
						offset: 0,
						status: 'ok',
						results: [
							{
								art_missing: true,
								in_library: false,
								place: 'not_held',
								kind: 'artist',
								musicbrainz_id: 'artist-mbid-1',
								requested: false,
								score: 100,
								title: 'Portishead',
								type_info: 'Group'
							}
						]
					};
				}
				return answer('ok', []);
			},
			'GET /api/v3/artists/{artist_mbid}/releases': {
				albums: [
					{
						id: 'rg-third',
						title: 'Third',
						type: 'Album',
						year: 2008,
						first_release_date: '2008-04-28',
						in_library: false,
						place: 'not_held',
						requested: false
					}
				],
				eps: [],
				singles: [],
				offset: 0,
				limit: 50,
				returned_count: 1,
				has_more: false,
				next_offset: null,
				warming: false,
				source_total_count: 1,
				source: 'musicbrainz',
				service_status: null
			},
			'POST /api/v3/held/{entry_id}/match': {
				imported: 11,
				already_owned: 0,
				discarded: 0,
				still_held: 0,
				message: null
			}
		});
		await renderWithQuery(DropImportMatchModal, {
			entryId: 8,
			name: 'Third.zip',
			search: 'Third',
			artist: 'Portishead',
			fileCount: 11,
			onclose: () => {}
		});

		await page.getByRole('tab', { name: 'Browse by artist' }).click();
		await page.getByRole('button', { name: /Portishead/ }).click();
		await expect.element(page.getByText('Third', { exact: true })).toBeVisible();
		await page.getByRole('button', { name: /Third/ }).click();

		await expect.poll(() => api.calls('POST /api/v3/held/{entry_id}/match').length).toBe(1);
		expect(api.calls('POST /api/v3/held/{entry_id}/match')[0].body).toEqual({
			release_group_mbid: 'rg-third',
			file_ids: null
		});
	});

	it('shows match failure inline without firing a duplicate background error toast', async () => {
		const showSpy = vi.spyOn(toastStore, 'show');
		try {
			fakeApi({
				[SEARCH]: answer('ok', ['Dummy']),
				'POST /api/v3/held/{entry_id}/match': apiError(
					409,
					'CONFLICT',
					'This entry is already being handled.'
				)
			});
			await openModal();

			await page.getByRole('button', { name: /Dummy/ }).click();
			await expect
				.element(page.getByRole('alert').getByText('This entry is already being handled.'))
				.toBeVisible();
			expect(showSpy).not.toHaveBeenCalled();
		} finally {
			showSpy.mockRestore();
		}
	});
});
