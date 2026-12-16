import { page, userEvent } from 'vitest/browser';
import { expect, it, onTestFinished, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto,
	replaceState: vi.fn(),
	beforeNavigate: vi.fn()
}));

import SettingsPage from './+page.svelte';
import { testPage } from '$lib/test/page.svelte';

it('finds a setting by another word for it and lands on it, asking before an edit is dropped', async () => {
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
	onTestFinished(() => authStore.clear());
	testPage.url = new URL('http://localhost/settings?tab=wrapped');
	const waits = () => new Promise<never>(() => {});
	fakeApi({
		'GET /api/v3/admin/problems': { checked_at: 0, problems: [] },
		'GET /api/v3/settings/library': waits,
		// the rest of Apps and keys
		'GET /api/v3/admin/app-passwords': waits,
		'GET /api/v3/settings/connect-apps': waits,
		'GET /api/v3/settings/app-connect': waits,
		'GET /api/v3/admin/api-keys': waits,
		// the rest of Home and look
		'GET /api/v3/settings/personalization': waits,
		'GET /api/v3/admin/layouts/{page}': waits,
		'GET /api/v3/settings/custom-cards': waits,
		'GET /api/v3/admin/custom-cards/usage': waits,
		'GET /api/v3/admin/card-feeds': waits,
		'GET /api/v3/settings/appearance': waits,
		'GET /api/v3/version/check-update': {
			check_failed: false,
			comparison_failed: false,
			current_version: '3.2.0',
			latest_version: '3.2.0',
			update_available: false
		},
		'GET /api/v3/settings/wrapped': { api_key: '' },
		'GET /api/v3/settings/get-it': { store_region: 'US' }
	});
	await renderWithQuery(SettingsPage, {});

	const key = page.getByRole('textbox', { name: 'API key' });
	await key.fill('typed-but-not-saved');
	const search = page.getByRole('searchbox', { name: 'Search settings' });

	// "region" names no page: the setting is found by its own label.
	await search.fill('region');
	const result = page.getByRole('link', { name: /Store region/ });
	await expect.element(result).toHaveAttribute('href', '/settings?tab=home-look#buy-links');
	await result.click();
	await page.getByRole('button', { name: 'Keep editing' }).click();
	await search.click();
	await userEvent.keyboard('{Escape}');
	await expect.element(search).toHaveValue('');
	await expect.element(key).toHaveValue('typed-but-not-saved');

	await search.fill('region');
	await userEvent.keyboard('{Enter}');
	await page.getByRole('button', { name: 'Discard' }).click();
	await expect.element(page.getByRole('combobox', { name: 'Store region' })).toBeVisible();
	await expect.poll(() => document.activeElement?.id).toBe('buy-links');
});
