import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';
import type { LastFmSettings } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';

import SettingsLastFmApp from './SettingsLastFmApp.svelte';

const READ = 'GET /api/v3/settings/lastfm';
const SAVE = 'PUT /api/v3/settings/lastfm';
const VERIFY = 'POST /api/v3/settings/lastfm/verify';

const stored: LastFmSettings = {
	enabled: true,
	api_key: SECRET_MASK,
	shared_secret: SECRET_MASK
};

describe('SettingsLastFmApp', () => {
	it('shows scrobbling-only copy, the Pro-once helper, tests connection and saves changes', async () => {
		const api = fakeApi({
			[READ]: stored,
			[SAVE]: ({ body }) => body as LastFmSettings,
			[VERIFY]: { valid: true, message: 'Last.fm API key works.' }
		});
		await renderWithQuery(SettingsLastFmApp, {});

		await expect
			.element(page.getByText('Scrobbling and Now Playing for the whole server.'))
			.toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'profile' }))
			.toHaveAttribute('href', '/profile');
		await expect
			.element(page.getByRole('link', { name: 'Create a Last.fm API key' }))
			.toHaveAttribute('href', 'https://www.last.fm/api/account/create');
		await expect
			.element(
				page.getByText(
					'Existing keys scrobble free. Last.fm requires Pro once to create a new key.'
				)
			)
			.toBeVisible();

		await page.getByRole('button', { name: 'Test connection' }).click();
		await expect.element(page.getByText('Last.fm API key works.')).toBeVisible();
		expect(api.calls(VERIFY)[0].body).toEqual(stored);

		const toggle = page.getByRole('checkbox', { name: 'Allow Last.fm scrobbling' });
		await expect.element(toggle).toBeChecked();
		await toggle.click();
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({ ...stored, enabled: false });
	});
});
