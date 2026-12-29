import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { PlaylistSummary } from '$lib/api/playlists';
import PlaylistRow from './PlaylistRow.svelte';

function makePlaylist(overrides: Partial<PlaylistSummary> = {}): PlaylistSummary {
	return {
		id: 'pl-spotify-1',
		name: 'Late Night Drives',
		track_count: 14,
		total_duration: 2400,
		cover_urls: [],
		custom_cover_url: null,
		source_ref: 'spotify:37i9dQZF1DXcBWIGoYBM5M',
		is_public: true,
		is_owner: true,
		is_shared: false,
		can_edit: true,
		can_delete: true,
		owner_name: 'Owner',
		kind: 'imported',
		rotation: null,
		created_at: '2026-01-01T00:00:00.000Z',
		updated_at: '2026-01-02T00:00:00.000Z',
		is_redacted: false,
		...overrides
	};
}

beforeEach(() => {
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'owner-1',
			display_name: 'Owner',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'owner',
			username_display: 'Owner'
		})
	);
});

describe('PlaylistRow inline sync attention', () => {
	it('renders Sync stopped from inline sync_attention with zero per-row sync GETs', async () => {
		const api = fakeApi({});
		await renderWithQuery(PlaylistRow, {
			playlist: makePlaylist({
				sync_attention: { kind: 'not_linked', stopped: true }
			})
		});

		await expect.element(page.getByText('Late Night Drives')).toBeVisible();
		await expect.element(page.getByText('Sync stopped')).toBeVisible();
		expect(api.calls('GET /api/v3/playlists/{playlist_id}/sync')).toHaveLength(0);
	});

	it('renders Sync held for quota/storage holds and omits warning for non-owners', async () => {
		const api = fakeApi({});
		await renderWithQuery(PlaylistRow, {
			playlist: makePlaylist({
				id: 'pl-held',
				name: 'Held Playlist',
				sync_attention: { kind: 'hold_quota', stopped: false }
			})
		});
		await expect.element(page.getByText('Sync held')).toBeVisible();

		await renderWithQuery(PlaylistRow, {
			playlist: makePlaylist({
				id: 'pl-shared',
				name: 'Shared Playlist',
				is_owner: false,
				owner_name: 'Ada',
				sync_attention: { kind: 'not_linked', stopped: true }
			})
		});
		await expect.element(page.getByText('Shared Playlist')).toBeVisible();
		await expect.element(page.getByText('By Ada')).toBeVisible();
		await expect.element(page.getByText('Sync stopped')).not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/playlists/{playlist_id}/sync')).toHaveLength(0);
	});

	it('renders ListenBrainz inline sync_attention wording with zero per-row sync GETs', async () => {
		const api = fakeApi({});
		await renderWithQuery(PlaylistRow, {
			playlist: makePlaylist({
				id: 'pl-lb-1',
				name: 'Crate Picks',
				source_ref: 'listenbrainz:11111111-1111-4111-8111-111111111111',
				sync_attention: { kind: 'source_off', stopped: true }
			})
		});

		await expect.element(page.getByText('Crate Picks')).toBeVisible();
		await expect.element(page.getByText('Sync stopped')).toBeVisible();
		await expect
			.element(page.getByText(': ListenBrainz is turned off on this server.'))
			.toBeInTheDocument();
		expect(api.calls('GET /api/v3/playlists/{playlist_id}/sync')).toHaveLength(0);
	});
});
