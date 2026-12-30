import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { IntegrationStatus } from '$lib/features/home/queries/home.svelte';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import HomeEmptyLibrary from './HomeEmptyLibrary.svelte';

const library: RouteData<'GET /api/v3/settings/library'> = {
	library_roots: [{ id: 'root-1', label: 'Music', path: '/music', policy: 'automatic', rules: [] }],
	staging_path: '',
	naming_script: '',
	acoustid_api_key: '',
	acoustid_user_key: '',
	enabled: true,
	import_write_tags: true,
	import_embed_artwork: false,
	import_external_cover: false,
	import_move_sidecars: true,
	actions_applied: [],
	affected_scope_ids: [],
	policy_revision: 'r1',
	reconciliation_required: false,
	reconciliation_state: 'applied',
	warnings: []
};

const queued: RouteData<'POST /api/v3/library/scan/runs'> = {
	conflicting_kind: null,
	disposition: 'started',
	queued_reason: null,
	row_revision: 1,
	run_id: 'run-1',
	state: 'queued'
};

function setIntegrationStatus(userId: string, localfiles: boolean): void {
	const status: IntegrationStatus = {
		download_client: false,
		jellyfin: false,
		lastfm: false,
		library: localfiles,
		listenbrainz: false,
		localfiles,
		navidrome: false,
		plex: false,
		sound_analysis: false,
		speakers: false,
		youtube: false,
		youtube_api: false
	};
	queryClient.setQueryData(HomeQueryKeyFactory.integrationStatus(userId), status);
}

beforeEach(() => {
	queryClient.clear();
	localStorage.clear();
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'Ada',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'Ada'
		})
	);
});

afterEach(() => {
	queryClient.clear();
});

describe('Home with an empty library', () => {
	it('starts a scan of every library folder when an admin presses Start scan', async () => {
		const api = fakeApi({
			'GET /api/v3/settings/library': library,
			'POST /api/v3/library/scan/runs': queued
		});
		await renderWithQuery(HomeEmptyLibrary, {});

		await page.getByRole('button', { name: 'Start scan' }).click();

		await expect.poll(() => api.calls('POST /api/v3/library/scan/runs').length).toBe(1);
		expect(api.calls('POST /api/v3/library/scan/runs')[0]?.body).toEqual({
			kind: 'incremental',
			scope_ids: [],
			expected_policy_revision: 'r1'
		});
	});

	it('leads to Settings > Library while there is no library folder', async () => {
		const api = fakeApi({
			'GET /api/v3/settings/library': { ...library, library_roots: [] },
			'POST /api/v3/library/scan/runs': queued
		});
		await renderWithQuery(HomeEmptyLibrary, {});

		const link = page.getByRole('link', { name: 'Add a library folder' });
		await expect.element(link).toHaveAttribute('href', expect.stringContaining('tab=library'));
		expect(api.calls('POST /api/v3/library/scan/runs')).toHaveLength(0);
	});

	it('gives non-admins Search and On the server when local files are on', async () => {
		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Ben',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'ben',
				username_display: 'Ben'
			})
		);
		setIntegrationStatus('user-1', true);
		const api = fakeApi({ 'GET /api/v3/settings/library': library });
		await renderWithQuery(HomeEmptyLibrary, {});

		await expect
			.element(page.getByText('Search for music and add it to your library.'))
			.toBeVisible();
		await expect.element(page.getByText(/admin/i)).not.toBeInTheDocument();

		const searchLink = page.getByRole('link', { name: 'Search' });
		await expect.element(searchLink).toBeVisible();
		await expect.element(searchLink).toHaveAttribute('href', '/search');
		await expect.element(searchLink).toHaveClass('dn-btn-action');

		const serverLink = page.getByRole('link', { name: 'On the server' });
		await expect.element(serverLink).toBeVisible();
		await expect.element(serverLink).toHaveAttribute('href', '/library/albums?show=server');

		await expect.element(page.getByRole('link', { name: 'Go to Library' })).not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Start scan' })).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Add a library folder' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Library settings' }))
			.not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/settings/library')).toHaveLength(0);
	});

	it('hides On the server from non-admins when local files are off', async () => {
		authStore.setUser(
			toAuthUser({
				id: 'user-1',
				display_name: 'Ben',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'ben',
				username_display: 'Ben'
			})
		);
		setIntegrationStatus('user-1', false);
		const api = fakeApi({ 'GET /api/v3/settings/library': library });
		await renderWithQuery(HomeEmptyLibrary, {});

		const searchLink = page.getByRole('link', { name: 'Search' });
		await expect.element(searchLink).toBeVisible();
		await expect.element(searchLink).toHaveAttribute('href', '/search');
		await expect.element(page.getByRole('link', { name: 'On the server' })).not.toBeInTheDocument();
		await expect.element(page.getByRole('link', { name: 'Go to Library' })).not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Start scan' })).not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Add a library folder' }))
			.not.toBeInTheDocument();
		await expect
			.element(page.getByRole('link', { name: 'Library settings' }))
			.not.toBeInTheDocument();
		expect(api.calls('GET /api/v3/settings/library')).toHaveLength(0);
	});
});
