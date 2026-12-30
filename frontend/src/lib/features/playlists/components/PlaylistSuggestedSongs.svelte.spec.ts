import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import type { components } from '$lib/api/v3/openapi';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { toPageDetail } from '$lib/features/playlists/queries/playlistV3Adapter';

import PlaylistSuggestedSongs from './PlaylistSuggestedSongs.svelte';

type Detail = RouteData<'GET /api/v3/playlists/{playlist_id}'>;
type Plan = RouteData<'POST /api/v3/discover/radio/plan'>;
type PlanTrack = Plan['tracks'][number];

const playlist = toPageDetail({
	id: 'pl-1',
	name: 'Road Trip',
	track_count: 1,
	total_duration: null,
	cover_urls: [],
	custom_cover_url: null,
	source_ref: null,
	created_at: 1767225600,
	updated_at: 1767225600,
	is_public: false,
	is_owner: true,
	is_shared: false,
	can_edit: true,
	can_delete: true,
	owner_name: 'Ada',
	is_redacted: false,
	kind: 'own',
	tracks: [
		{
			id: 'e1',
			position: 0,
			track_name: 'Paper Lanterns',
			artist_name: 'Willow Fen',
			album_name: 'Harbour Lights',
			album_id: null,
			artist_id: null,
			track_source_id: 'lt-1',
			cover_url: null,
			source_type: 'local',
			available_sources: null,
			format: null,
			track_number: null,
			disc_number: null,
			duration: null,
			created_at: 1767225600,
			plex_rating_key: null,
			library_file_id: 'lt-1',
			recording_mbid: null
		}
	] satisfies Detail['tracks']
});

function song(name: string, overrides: Partial<PlanTrack> = {}): PlanTrack {
	return {
		track_name: name,
		artist_name: 'Salt Marsh',
		artist_mbid: '',
		in_library: true,
		local_file_id: `lt-${name}`,
		reason: {
			kind: 'sounds_like',
			line: 'Sounds close to Paper Lanterns.',
			seed_name: 'Paper Lanterns'
		},
		...overrides
	};
}

const plan = (...tracks: PlanTrack[]): Plan => ({ title: 'Road Trip radio', tracks });

type Asked = components['schemas']['RadioPlanRequest'];
const asked = (body: unknown) => body as Asked;

beforeEach(() => {
	queryClient.clear();
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'owner-1',
			display_name: 'Ada',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'Ada'
		})
	);
});

describe('suggested songs under a playlist', () => {
	it('stays closed and reads nothing until opened, then asks the playlist radio', async () => {
		const api = fakeApi({
			'POST /api/v3/discover/radio/plan': plan(
				song('Paper Lanterns', { local_file_id: 'lt-1', artist_name: 'Willow Fen' }),
				song('Tidewater')
			)
		});
		await renderWithQuery(PlaylistSuggestedSongs, { playlist });

		const toggle = page.getByRole('button', { name: 'Suggested songs' });
		await expect.element(toggle).toHaveAttribute('aria-expanded', 'false');
		expect(api.calls('POST /api/v3/discover/radio/plan')).toHaveLength(0);

		await toggle.click();
		await expect.element(page.getByText('Tidewater')).toBeVisible();
		await expect.element(page.getByText('Sounds close to Paper Lanterns.')).toBeVisible();
		// The playlist's own song is never suggested.
		await expect.element(page.getByText('Paper Lanterns', { exact: true })).not.toBeInTheDocument();
		const [ask] = api.calls('POST /api/v3/discover/radio/plan');
		expect(ask.body).toMatchObject({ seed_type: 'playlist', seed_id: 'pl-1', mode: 'hybrid' });
		expect(asked(ask.body).station_tracks).toEqual([
			expect.objectContaining({ local_track_id: 'lt-1', track_name: 'Paper Lanterns' })
		]);
		// Open stays open on this device.
		expect(localStorage.getItem('dn:playlist-suggestions-open:owner-1')).toBe('1');
	});

	it('adds a song, hides one for good, and refreshes past the ones shown', async () => {
		localStorage.setItem('dn:playlist-suggestions-open:owner-1', '1');
		const api = fakeApi({
			'POST /api/v3/discover/radio/plan': ({ body }) =>
				(asked(body).station_tracks?.length ?? 0) > 1
					? plan(song('Low Tide'))
					: plan(song('Tidewater'), song('Brine')),
			'POST /api/v3/playlists/{playlist_id}/tracks': { tracks: [] }
		});
		await renderWithQuery(PlaylistSuggestedSongs, { playlist });

		await page.getByRole('button', { name: 'Add Tidewater' }).click();
		await expect
			.poll(() => api.calls('POST /api/v3/playlists/{playlist_id}/tracks').length)
			.toBe(1);
		const added = api.calls('POST /api/v3/playlists/{playlist_id}/tracks')[0].body;
		expect((added as components['schemas']['AddTracksBody']).tracks).toEqual([
			expect.objectContaining({
				track_name: 'Tidewater',
				track_source_id: 'lt-Tidewater',
				source_type: 'local'
			})
		]);

		await page.getByRole('button', { name: 'Hide Brine' }).click();
		await expect.element(page.getByText('Brine')).not.toBeInTheDocument();
		expect(
			JSON.parse(localStorage.getItem('dn:playlist-suggestions-hidden:owner-1') ?? '{}')
		).toEqual({
			'pl-1': ['t:lt-Brine']
		});

		await page.getByRole('button', { name: 'Refresh' }).click();
		await expect.element(page.getByText('Low Tide')).toBeVisible();
		const asks = api.calls('POST /api/v3/discover/radio/plan');
		expect(asked(asks.at(-1)?.body).station_tracks).toEqual(
			expect.arrayContaining([expect.objectContaining({ track_name: 'Tidewater' })])
		);
		expect(asked(asks.at(-1)?.body).not_this).toEqual(['lt-Brine']);
	});
});
