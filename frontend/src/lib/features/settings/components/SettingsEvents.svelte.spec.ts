import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';
import type { EventsSettings } from '$lib/features/settings/queries/SectionSettingsQueries.svelte';

import SettingsEvents from './SettingsEvents.svelte';

const READ = 'GET /api/v3/settings/events';
const SAVE = 'PUT /api/v3/settings/events';
const TEST = 'POST /api/v3/settings/events/test/{source}';

const saved: EventsSettings = {
	enabled: true,
	sweep_scope: 'followed',
	poll_time: '06:00',
	source_order: ['jambase', 'ticketmaster', 'skiddle'],
	jambase_enabled: true,
	jambase_api_key: SECRET_MASK,
	ticketmaster_enabled: false,
	ticketmaster_api_key: '',
	skiddle_enabled: false,
	skiddle_api_key: ''
};

const card = (index: number) => page.getByRole('listitem').nth(index);

describe('SettingsEvents', () => {
	it('reorders sources, keeps focus on the moved card and saves the order with the stored key kept', async () => {
		const api = fakeApi({
			[READ]: saved,
			[SAVE]: ({ body }) => body as EventsSettings
		});
		await renderWithQuery(SettingsEvents, {});

		const up = page.getByRole('button', { name: 'Move JamBase up' });
		const down = page.getByRole('button', { name: 'Move JamBase down' });
		await expect.element(card(0).getByRole('heading', { name: 'JamBase' })).toBeVisible();
		await expect.element(up).toBeDisabled();

		await down.click();
		await expect.element(card(0).getByRole('heading', { name: 'Ticketmaster' })).toBeVisible();
		await expect.element(card(1).getByRole('heading', { name: 'JamBase' })).toBeVisible();
		await expect.element(down).toHaveFocus();
		await expect.element(page.getByText('JamBase is now 2 of 3.')).toBeInTheDocument();

		await down.click();
		await expect.element(card(2).getByRole('heading', { name: 'JamBase' })).toBeVisible();
		await expect.element(down).toBeDisabled();
		await expect.element(up).toHaveFocus();

		await page.getByRole('button', { name: 'Save' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		const [put] = api.calls(SAVE);
		expect(put.body).toMatchObject({
			source_order: ['ticketmaster', 'skiddle', 'jambase'],
			jambase_api_key: SECRET_MASK
		});
	});

	it('tests one source with the draft and drops the verdict when its key changes or is saved', async () => {
		const api = fakeApi({
			[READ]: saved,
			[SAVE]: ({ body }) => ({ ...(body as EventsSettings), jambase_api_key: SECRET_MASK }),
			[TEST]: { valid: true, message: 'Key works.' }
		});
		await renderWithQuery(SettingsEvents, {});

		await expect
			.element(page.getByRole('button', { name: 'Test Ticketmaster key' }))
			.toBeDisabled();

		await page.getByRole('button', { name: 'Test JamBase key' }).click();
		await expect.element(page.getByRole('status').getByText('Key works.')).toBeVisible();
		const [test] = api.calls(TEST);
		expect(test.params.source).toBe('jambase');
		expect(test.body).toMatchObject({ jambase_api_key: SECRET_MASK });

		await page.getByLabelText('JamBase API key', { exact: true }).fill('new-key');
		await expect.element(page.getByText('Key works.')).not.toBeInTheDocument();

		// The saved key comes back as the mask again, but it is not the key that was tested.
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Key works.')).not.toBeInTheDocument();
	});
});
