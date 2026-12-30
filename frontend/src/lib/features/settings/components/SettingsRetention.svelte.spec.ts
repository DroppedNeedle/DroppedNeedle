import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';

import type { AdvancedSettings } from './advanced-settings-types';
import SettingsRetention from './SettingsRetention.svelte';

const READ = 'GET /api/v3/settings/advanced';
const SAVE = 'PUT /api/v3/settings/advanced';
const PREVIEW = 'GET /api/v3/settings/retention/unheld-preview';

type Preview = RouteData<typeof PREVIEW>;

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

const samplePreview: Preview = {
	tracking_active: false,
	days: 30,
	unheld_tracks: 14,
	unheld_albums: 3,
	unheld_bytes: 509_607_936,
	due_now_tracks: 0,
	due_now_bytes: 0,
	whole_library_users: 1,
	recycle_bin_retention_days: 30
};

describe('Retention', () => {
	it('shows the retention settings in their units and bounds, and saves them with the other values', async () => {
		const api = fakeApi({
			[READ]: stored,
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: samplePreview
		});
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

		await expect
			.element(page.getByRole('checkbox', { name: 'Auto-recycle songs nobody has' }))
			.not.toBeChecked();
		expect(api.calls(PREVIEW)).toHaveLength(0);

		await history.fill('90');
		await page.getByRole('button', { name: 'Save' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({ ...stored, request_history_retention_days: 90 });
	});

	it('reveals wait days and live dry-run preview when enabling, and requires paper confirmation', async () => {
		const api = fakeApi({
			[READ]: stored,
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: samplePreview
		});
		await renderWithQuery(SettingsRetention, {});

		await page.getByRole('checkbox', { name: 'Auto-recycle songs nobody has' }).click();

		const waitDays = page.getByRole('spinbutton', { name: 'Wait before recycling (days)' });
		await expect.element(waitDays).toHaveValue(30);
		await expect.element(page.getByText(/14 songs/)).toBeVisible();
		await expect.element(page.getByText(/1 account uses the whole library/)).toBeVisible();

		// Widening writes switches SaveBar to "Review and save".
		await page.getByRole('button', { name: 'Review and save' }).click();
		await expect
			.element(page.getByRole('heading', { name: 'Turn on auto-recycle?' }))
			.toBeVisible();

		// Cancelling saves nothing.
		await page.getByRole('button', { name: 'Cancel' }).click();
		expect(api.calls(SAVE)).toHaveLength(0);

		// Confirming saves the enabled switch and grace period.
		await page.getByRole('button', { name: 'Review and save' }).click();
		await page.getByRole('button', { name: 'Turn on auto-recycle' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({
			...stored,
			unheld_songs_auto_recycle_enabled: true,
			unheld_songs_retention_days: 30
		});
	});

	it('preserves a non-default wait when turning off without confirmation', async () => {
		const enabledStored: AdvancedSettings = {
			...stored,
			unheld_songs_auto_recycle_enabled: true,
			unheld_songs_retention_days: 14
		};
		const api = fakeApi({
			[READ]: enabledStored,
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: {
				...samplePreview,
				days: 14,
				tracking_active: true,
				recycle_bin_retention_days: null
			}
		});
		await renderWithQuery(SettingsRetention, {});

		// Nullable recycle bin retention omits day count cleanly.
		await expect
			.element(page.getByText(/Recycled files go to the Recycle Bin and can be put back\./))
			.toBeVisible();

		// Turning off uses normal Save, opens no confirm dialog, and preserves 14 days.
		await page.getByRole('checkbox', { name: 'Auto-recycle songs nobody has' }).click();
		await page.getByRole('button', { name: 'Save', exact: true }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({
			...enabledStored,
			unheld_songs_auto_recycle_enabled: false,
			unheld_songs_retention_days: 14
		});
	});

	it('requires shortening confirmation (including null recycle bin copy) when reducing wait days while ON', async () => {
		const enabledStored: AdvancedSettings = {
			...stored,
			unheld_songs_auto_recycle_enabled: true,
			unheld_songs_retention_days: 30
		};
		const api = fakeApi({
			[READ]: enabledStored,
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: ({ query }) => {
				const days = Number(query.get('days') ?? 30);
				return {
					...samplePreview,
					tracking_active: true,
					days,
					due_now_tracks: days <= 7 ? 5 : 0,
					due_now_bytes: days <= 7 ? 12_000_000 : 0,
					recycle_bin_retention_days: null
				};
			}
		});
		await renderWithQuery(SettingsRetention, {});

		const waitDays = page.getByRole('spinbutton', { name: 'Wait before recycling (days)' });
		await waitDays.fill('7');

		await expect.element(page.getByText(/5 songs/)).toBeVisible();
		await page.getByRole('button', { name: 'Review and save' }).click();
		const dialog = page.getByRole('dialog', { name: 'Shorten wait before recycling?' });
		await expect.element(dialog).toBeVisible();
		await expect
			.element(dialog.getByText(/Recycled files go to the Recycle Bin and can be put back\./))
			.toBeVisible();

		expect(api.calls(PREVIEW).some((call) => call.query.get('days') === '7')).toBe(true);

		await page.getByRole('button', { name: 'Save shorter wait' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({
			...enabledStored,
			unheld_songs_retention_days: 7
		});
	});

	it('saves immediately without confirmation when lengthening wait days while ON', async () => {
		const enabledStored: AdvancedSettings = {
			...stored,
			unheld_songs_auto_recycle_enabled: true,
			unheld_songs_retention_days: 7
		};
		const api = fakeApi({
			[READ]: enabledStored,
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: ({ query }) => ({
				...samplePreview,
				tracking_active: true,
				days: Number(query.get('days') ?? 7)
			})
		});
		await renderWithQuery(SettingsRetention, {});

		const waitDays = page.getByRole('spinbutton', { name: 'Wait before recycling (days)' });
		await waitDays.fill('30');

		await page.getByRole('button', { name: 'Save', exact: true }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		expect(api.calls(SAVE)[0].body).toEqual({
			...enabledStored,
			unheld_songs_retention_days: 30
		});
	});

	it('blocks invalid wait days client-side without stale preview or bypassing confirmation', async () => {
		const api = fakeApi({
			[READ]: stored,
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: samplePreview
		});
		await renderWithQuery(SettingsRetention, {});

		await page.getByRole('checkbox', { name: 'Auto-recycle songs nobody has' }).click();
		await expect.element(page.getByText(/14 songs/)).toBeVisible();

		const waitDays = page.getByRole('spinbutton', { name: 'Wait before recycling (days)' });
		await waitDays.fill('0');

		await expect.element(page.getByText(/Must be a whole number between 1 and 3650/)).toBeVisible();
		await expect.element(page.getByText(/14 songs/)).not.toBeInTheDocument();
		await expect.element(page.getByText(/Checking unheld songs/)).not.toBeInTheDocument();
		await expect.element(page.getByRole('button', { name: 'Review and save' })).toBeDisabled();
		expect(api.calls(SAVE)).toHaveLength(0);
	});

	it('fails closed and sends no PUT when the preview endpoint errors', async () => {
		const api = fakeApi({
			[READ]: stored,
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: () => apiError(500, 'INTERNAL', 'preview unavailable')
		});
		await renderWithQuery(SettingsRetention, {});

		await page.getByRole('checkbox', { name: 'Auto-recycle songs nobody has' }).click();
		await expect.element(page.getByText('Could not load the unheld songs preview.')).toBeVisible();

		await page.getByRole('button', { name: 'Review and save' }).click();
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		// The inline preview error and the SaveBar status can carry the same sentence; check the bar's.
		await expect
			.element(
				page
					.getByText(
						'Could not load the unheld songs preview. Try again before saving so you can review which files would be affected.'
					)
					.last()
			)
			.toBeVisible();
		expect(api.calls(SAVE)).toHaveLength(0);
	});

	it('evaluates split refetch fresh server state before confirming and preserves non-owned fields', async () => {
		const initial: AdvancedSettings = {
			...stored,
			unheld_songs_auto_recycle_enabled: true,
			unheld_songs_retention_days: 30
		};
		// Another admin changed prefer_local_cover_art to false AND raised unheld_songs_retention_days to 45.
		const refetched: AdvancedSettings = {
			...initial,
			prefer_local_cover_art: false,
			unheld_songs_retention_days: 45
		};
		let reads = 0;
		const api = fakeApi({
			[READ]: () => {
				reads += 1;
				return reads === 1 ? initial : refetched;
			},
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: ({ query }) => {
				const days = Number(query.get('days') ?? 30);
				return {
					...samplePreview,
					tracking_active: true,
					days,
					due_now_tracks: 2,
					due_now_bytes: 4_000_000
				};
			}
		});
		await renderWithQuery(SettingsRetention, {});

		// Editing 30 -> 35 looks like lengthening vs stale 30, but is shortening vs fresh server 45.
		const waitDays = page.getByRole('spinbutton', { name: 'Wait before recycling (days)' });
		await waitDays.fill('35');
		await page.getByRole('button', { name: 'Save', exact: true }).click();

		// Fresh split read detects 35 < 45 and requires shortening confirmation!
		await expect
			.element(page.getByRole('dialog', { name: 'Shorten wait before recycling?' }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Save shorter wait' }).click();
		await expect.element(page.getByText('Saved.', { exact: true })).toBeVisible();
		expect(api.calls(SAVE)[0].body).toEqual({
			...refetched,
			unheld_songs_retention_days: 35
		});
	});
});
