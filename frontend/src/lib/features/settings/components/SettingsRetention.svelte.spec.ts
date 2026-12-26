import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';

import type { AdvancedSettings } from './advanced-settings-types';
import SettingsRetention from './SettingsRetention.svelte';

const READ = 'GET /api/v3/settings/advanced';
const SAVE = 'PUT /api/v3/settings/advanced';

const stored: AdvancedSettings = {
	audiodb_api_key: SECRET_MASK,
	audiodb_enabled: true,
	audiodb_name_search_fallback: false,
	direct_remote_images_enabled: true,
	ignored_releases_retention_days: 365,
	prefer_local_cover_art: true,
	request_history_retention_days: 180,
	store_prune_interval_hours: 6,
	unheld_songs_retention_days: 0
};

describe('Retention', () => {
	it('shows the retention settings in their units and bounds, and saves them with the other values', async () => {
		const api = fakeApi({ [READ]: stored, [SAVE]: ({ body }) => body as AdvancedSettings });
		await renderWithQuery(SettingsRetention, {});

		const history = page.getByRole('spinbutton', { name: 'Request History (days)' });
		await expect.element(history).toHaveValue(180);
		await expect.element(history).toHaveAttribute('min', '30');
		await expect.element(history).toHaveAttribute('max', '3650');
		await expect
			.element(page.getByRole('spinbutton', { name: 'Ignored Albums (days)' }))
			.toHaveValue(365);
		const interval = page.getByRole('spinbutton', { name: 'Clean-up Interval (hours)' });
		await expect.element(interval).toHaveValue(6);
		await expect.element(interval).toHaveAttribute('max', '168');

		const unheld = page.getByRole('spinbutton', { name: 'Songs Nobody Has (days)' });
		await expect.element(unheld).toHaveValue(0);
		await unheld.fill('30');
		await history.fill('90');
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({
			...stored,
			request_history_retention_days: 90,
			unheld_songs_retention_days: 30
		});
	});
});
