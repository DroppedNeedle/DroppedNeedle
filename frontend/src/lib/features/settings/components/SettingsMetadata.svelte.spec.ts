import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';
import SettingsMetadata from './SettingsMetadata.svelte';

type Advanced = RouteData<'GET /api/v3/settings/advanced'>;

const ADVANCED: Advanced = {
	audiodb_api_key: SECRET_MASK,
	audiodb_enabled: true,
	audiodb_name_search_fallback: false,
	direct_remote_images_enabled: true,
	ignored_releases_retention_days: 365,
	prefer_local_cover_art: true,
	request_history_retention_days: 180,
	store_prune_interval_hours: 6,
	unheld_songs_auto_recycle_enabled: false,
	unheld_songs_retention_days: 30
};

const LOADING = () => new Promise<never>(() => {});

beforeEach(() => {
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

afterEach(() => authStore.clear());

describe('Settings > Metadata', () => {
	it('saves its two rows of the advanced record in one request', async () => {
		const api = fakeApi({
			'GET /api/v3/settings/advanced': ADVANCED,
			'PUT /api/v3/settings/advanced': ({ body }) => body as Advanced,
			'GET /api/v3/settings/library': LOADING,
			'GET /api/v3/settings/musicbrainz': LOADING,
			'GET /api/v3/settings/lyrics': { enabled: true, base_url: null }
		});
		await renderWithQuery(SettingsMetadata, {});

		await page.getByRole('button', { name: 'Artist images', exact: true }).click();
		await page.getByRole('checkbox', { name: 'Search by name when the ID finds nothing' }).click();
		await page.getByRole('checkbox', { name: 'Local covers first' }).click();
		await expect
			.element(page.getByText('Unsaved: Artist images, Local covers first'))
			.toBeVisible();
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		await expect.poll(() => api.calls('PUT /api/v3/settings/advanced').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/advanced')[0].body).toEqual({
			...ADVANCED,
			audiodb_name_search_fallback: true,
			prefer_local_cover_art: false
		});
	});

	it('opens Online lyrics, tests a custom server, and saves it', async () => {
		const api = fakeApi({
			'GET /api/v3/settings/advanced': ADVANCED,
			'GET /api/v3/settings/library': LOADING,
			'GET /api/v3/settings/musicbrainz': LOADING,
			'GET /api/v3/settings/lyrics': { enabled: true, base_url: null },
			'POST /api/v3/settings/lyrics/test': ({ body }) => {
				const submitted = body as { base_url?: string | null };
				return {
					valid: true,
					message: `Connected to ${submitted.base_url ?? 'https://lrclib.net'}`
				};
			},
			'PUT /api/v3/settings/lyrics': ({ body }) => body as RouteData<'GET /api/v3/settings/lyrics'>
		});
		await renderWithQuery(SettingsMetadata, {});

		await expect.element(page.getByText('LRCLIB lrclib.net')).toBeVisible();
		await page.getByRole('button', { name: 'Online lyrics', exact: true }).click();
		const address = page.getByLabelText('LRCLIB server address');
		await address.fill('http://lrclib:3300');
		await page.getByRole('button', { name: 'Test connection' }).click();
		await expect.element(page.getByText('Connected to http://lrclib:3300')).toBeVisible();
		expect(api.calls('POST /api/v3/settings/lyrics/test')[0].body).toEqual({
			enabled: true,
			base_url: 'http://lrclib:3300'
		});

		await expect.element(page.getByText('Unsaved: Online lyrics')).toBeVisible();
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		await expect.poll(() => api.calls('PUT /api/v3/settings/lyrics').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/lyrics')[0].body).toEqual({
			enabled: true,
			base_url: 'http://lrclib:3300'
		});
		await expect.element(page.getByText('LRCLIB http://lrclib:3300')).toBeVisible();
	});
});
