import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';

import type { EditionPreferences } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import SettingsEditions from './SettingsEditions.svelte';

vi.mock('$app/navigation', () => ({
	beforeNavigate: vi.fn()
}));

const serverPrefs: EditionPreferences = {
	avoid_types: ['live', 'compilation'],
	status_order: ['official'],
	format_order: ['digital media', 'cd'],
	countries: ['GB'],
	date: 'earliest',
	version: 'standard',
	manage_unconfirmed: true
};

describe('SettingsEditions', () => {
	it('links to Library Management > Rules instead of showing manage_unconfirmed, and preserves it on save', async () => {
		let savedBody: EditionPreferences | null = null;

		fakeApi({
			'GET /api/v3/settings/edition-preferences': serverPrefs,
			'PUT /api/v3/settings/edition-preferences': (req) => {
				savedBody = req.body as EditionPreferences;
				return savedBody;
			}
		});

		await renderWithQuery(SettingsEditions, {});

		await expect
			.element(page.getByText(/Best-guess file organization is configured in/))
			.toBeVisible();
		await expect
			.element(page.getByRole('link', { name: /Library Management > Rules/ }))
			.toBeVisible();
		await expect
			.element(page.getByRole('checkbox', { name: /Also manage unconfirmed/i }))
			.not.toBeInTheDocument();

		await page.getByRole('combobox', { name: 'Release date' }).selectOptions('latest');
		await page.getByRole('button', { name: 'Save' }).click();

		await expect.element(page.getByText('Saved')).toBeVisible();
		expect(savedBody).not.toBeNull();
		expect(savedBody!.date).toBe('latest');
		expect(savedBody!.manage_unconfirmed).toBe(true);
	});
});
