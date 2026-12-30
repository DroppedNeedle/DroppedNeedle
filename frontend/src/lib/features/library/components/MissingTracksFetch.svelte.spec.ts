import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

import MissingTracksFetch from './MissingTracksFetch.svelte';

type AlbumPage = RouteData<'GET /api/v3/library/albums'>;
type Album = AlbumPage['items'][number];

function album(id: string, group: string | null, tracks: number, expected: number): Album {
	return {
		id,
		title: `Album ${id}`,
		artist_name: 'Willow Fen',
		artist_id: 'ar-1',
		release_group_mbid: group,
		identity_state: group ? 'linked' : 'local_only',
		guess_contradicted: false,
		track_count: tracks,
		expected_track_count: expected,
		total_duration_seconds: 1200,
		total_size_bytes: 1,
		is_compilation: false,
		cover_available: false,
		art_missing: true,
		favorite: false,
		place: 'yours'
	};
}

const GROUP_1 = '5907a1b0-0000-4000-8000-000000000001';
const GROUP_2 = '5907a1b0-0000-4000-8000-000000000002';

beforeEach(() => {
	queryClient.clear();
	authStore.setUser(
		toAuthUser({
			id: 'curator-1',
			display_name: 'Ada',
			role: 'trusted',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'Ada'
		})
	);
});

describe('get missing tracks for the listed albums', () => {
	it('reads every page, says how many albums and tracks, and asks for them once', async () => {
		const api = fakeApi({
			'GET /api/v3/library/albums': ({ query }) =>
				query.get('after')
					? { items: [album('al-3', null, 4, 6)], next: null, total: 3 }
					: {
							items: [album('al-1', GROUP_1, 9, 10), album('al-2', GROUP_2, 3, 5)],
							next: 'c2',
							total: 3
						},
			'POST /api/v3/requests/missing-tracks': { job_id: '7', albums: 2 },
			'GET /api/v3/requests/missing-tracks/{job_id}': {
				job_id: '7',
				state: 'done',
				total: 2,
				processed: 2,
				results: [
					{ album_id: 'al-1', status: 'started', requested: 1, message: null },
					{ album_id: 'al-2', status: 'already_in_progress', requested: null, message: null }
				],
				message: null
			}
		});
		await renderWithQuery(MissingTracksFetch, { params: { limit: 50, missingTracks: true } });

		expect(api.calls('GET /api/v3/library/albums')).toHaveLength(0);
		await page.getByRole('button', { name: 'Get missing tracks' }).click();
		const dialog = page.getByRole('dialog');
		// The album with no MusicBrainz group is left out.
		await expect.element(dialog.getByText(/Asks for 3 missing tracks on 2 albums/)).toBeVisible();
		const pages = api.calls('GET /api/v3/library/albums');
		expect(pages).toHaveLength(2);
		expect(pages[0].query.get('missing_tracks')).toBe('true');
		expect(api.calls('POST /api/v3/requests/missing-tracks')).toHaveLength(0);

		await dialog.getByRole('button', { name: 'Get missing tracks' }).click();
		await expect
			.element(page.getByRole('status'))
			.toHaveTextContent('1 album asked for, 1 already downloading.');
		const [press] = api.calls('POST /api/v3/requests/missing-tracks');
		expect(press.body).toEqual({
			albums: [
				{ album_id: 'al-1', release_group_mbid: GROUP_1 },
				{ album_id: 'al-2', release_group_mbid: GROUP_2 }
			]
		});
	});

	it('says so and asks for nothing when no listed album is missing tracks', async () => {
		const api = fakeApi({
			'GET /api/v3/library/albums': { items: [], next: null, total: 0 }
		});
		await renderWithQuery(MissingTracksFetch, { params: { limit: 50, missingTracks: true } });

		await page.getByRole('button', { name: 'Get missing tracks' }).click();
		const dialog = page.getByRole('dialog');
		await expect.element(dialog.getByText('No album here is missing tracks.')).toBeVisible();
		await expect
			.element(dialog.getByRole('button', { name: 'Get missing tracks' }))
			.not.toBeInTheDocument();
		expect(api.calls('POST /api/v3/requests/missing-tracks')).toHaveLength(0);
	});
});
