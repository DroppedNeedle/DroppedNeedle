import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';

import {
	createSaveAdvancedSettingsMutation,
	getAdvancedSettingsQuery
} from '../queries/SectionSettingsQueries.svelte';
import type { AdvancedSettings } from './advanced-settings-types';
import SettingsSwitch from './SettingsSwitch.svelte';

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
	unheld_songs_auto_recycle_enabled: false,
	unheld_songs_retention_days: 30
};

describe('a settings switch', () => {
	it('saves the switch off with every other value of its record and the AudioDB key mask', async () => {
		const api = fakeApi({ [READ]: stored, [SAVE]: ({ body }) => body as AdvancedSettings });
		await renderWithQuery(SettingsSwitch<AdvancedSettings>, {
			read: getAdvancedSettingsQuery,
			save: createSaveAdvancedSettingsMutation,
			field: 'prefer_local_cover_art',
			label: 'Local covers first'
		});

		const local = page.getByRole('checkbox', { name: 'Local covers first' });
		await expect.element(local).toBeChecked();
		await local.click();
		await expect.element(page.getByRole('button', { name: 'Save' })).toBeEnabled();
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();

		const body = api.calls(SAVE)[0].body as AdvancedSettings;
		expect(body).toEqual({ ...stored, prefer_local_cover_art: false });
		expect(body.audiodb_api_key).toBe(SECRET_MASK);
	});
});
