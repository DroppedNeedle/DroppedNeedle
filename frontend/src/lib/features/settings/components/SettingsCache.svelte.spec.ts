import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';

import SettingsCache from './SettingsCache.svelte';

const baseStats = (): RouteData<'GET /api/v3/admin/cache/stats'> => ({
	entries: 42,
	sources: [],
	provider_data_on: true,
	kept_facts: 12,
	cover_images: 0,
	cover_bytes: 0,
	cover_limit_bytes: 1536 * 1024 * 1024,
	cover_limit_automatic: true,
	database_bytes: 0,
	wal_bytes: 0
});

function serve(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/admin/cache/stats': baseStats(),
		'POST /api/v3/admin/cache/clear': {
			cleared: 3,
			message: 'Cleared 3 cached images'
		} as unknown as RouteData<'POST /api/v3/admin/cache/clear'>,
		...overrides
	});
}

beforeEach(() => {
	signInAs('admin');
});

describe('SettingsCache', () => {
	it('shows an automatic image limit', async () => {
		serve();
		await renderWithQuery(SettingsCache, {});
		await expect.element(page.getByText('Image limit 1.5 GB (automatic)')).toBeInTheDocument();
	});

	it('names the variable that set a fixed image limit', async () => {
		serve({
			'GET /api/v3/admin/cache/stats': {
				...baseStats(),
				cover_limit_bytes: 500 * 1024 * 1024,
				cover_limit_automatic: false
			}
		});
		await renderWithQuery(SettingsCache, {});
		await expect
			.element(page.getByText('Image limit 500 MB (set by COVER_CACHE_MAX_SIZE_MB)'))
			.toBeInTheDocument();
	});

	it('shows how many provider facts are kept', async () => {
		serve();
		await renderWithQuery(SettingsCache, {});
		await expect.element(page.getByText('12 kept facts', { exact: false })).toBeInTheDocument();
	});

	it('clears a cache only after the confirm, and declining clears nothing', async () => {
		const api = serve();
		await renderWithQuery(SettingsCache, {});
		const dialog = page.getByRole('dialog', { name: 'Clear cache' });

		await page.getByRole('button', { name: 'Clear provider data' }).click();
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(dialog).not.toBeInTheDocument();
		expect(api.calls('POST /api/v3/admin/cache/clear')).toHaveLength(0);

		await page.getByRole('button', { name: 'Clear images' }).click();
		expect(api.calls('POST /api/v3/admin/cache/clear')).toHaveLength(0);
		await dialog.getByRole('button', { name: 'Clear', exact: true }).click();

		await expect.poll(() => api.calls('POST /api/v3/admin/cache/clear').length).toBe(1);
		expect(api.calls('POST /api/v3/admin/cache/clear')[0]?.body).toEqual({ scope: 'covers' });
		await expect.element(page.getByRole('status')).toHaveTextContent('Cleared 3 cached images');
	});
});
