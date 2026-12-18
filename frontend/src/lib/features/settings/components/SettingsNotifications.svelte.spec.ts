import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';
import type { NotificationSettings } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
import { profileHref } from '$lib/features/settings/state/settingsPages';

import SettingsNotifications from './SettingsNotifications.svelte';

const READ = 'GET /api/v3/settings/notifications';
const SAVE = 'PUT /api/v3/settings/notifications';

const stored: NotificationSettings = {
	enabled: false,
	ntfy_server: 'https://ntfy.sh',
	ntfy_token: SECRET_MASK
};

describe('SettingsNotifications', () => {
	it('points people to their profile and saves the switch and the server, keeping the token', async () => {
		const api = fakeApi({
			[READ]: stored,
			[SAVE]: ({ body }) => body as NotificationSettings
		});
		await renderWithQuery(SettingsNotifications, {});

		await expect
			.element(page.getByRole('link', { name: 'profile' }))
			.toHaveAttribute('href', profileHref('my-notifications'));

		await page.getByRole('checkbox', { name: 'Send notifications' }).click();
		await page.getByRole('textbox', { name: 'ntfy server' }).fill('https://ntfy.example.test');
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({
			enabled: true,
			ntfy_server: 'https://ntfy.example.test',
			ntfy_token: SECRET_MASK
		});
	});
});
