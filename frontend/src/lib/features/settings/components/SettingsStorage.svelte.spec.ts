import { page } from 'vitest/browser';
import { beforeEach, describe, expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';

import type { AdvancedSettings } from './advanced-settings-types';
import SettingsStorage from './SettingsStorage.svelte';

const STATS = 'GET /api/v3/admin/cache/stats';
const READ = 'GET /api/v3/settings/advanced';
const SAVE = 'PUT /api/v3/settings/advanced';
const PREVIEW = 'GET /api/v3/settings/retention/unheld-preview';

const baseStats: RouteData<typeof STATS> = {
	entries: 12,
	sources: [],
	provider_data_on: true,
	kept_facts: 4,
	cover_images: 0,
	cover_bytes: 0,
	cover_limit_bytes: 1536 * 1024 * 1024,
	cover_limit_automatic: true,
	speaker_audio_files: 2,
	speaker_audio_bytes: 12 * 1024 * 1024,
	speaker_audio_limit_bytes: 256 * 1024 * 1024,
	database_bytes: 1024 * 1024,
	wal_bytes: 0
};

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

const samplePreview: RouteData<typeof PREVIEW> = {
	tracking_active: false,
	days: 30,
	unheld_tracks: 6,
	unheld_albums: 2,
	unheld_bytes: 64_000_000,
	due_now_tracks: 0,
	due_now_bytes: 0,
	whole_library_users: 0,
	recycle_bin_retention_days: 30
};

beforeEach(() => {
	signInAs('admin');
});

describe('SettingsStorage (joined Retention page)', () => {
	it('opens the paper confirm dialog even after collapsing the Retention row, and supports Cancel and Confirm', async () => {
		const api = fakeApi({
			[STATS]: baseStats,
			[READ]: stored,
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: samplePreview
		});
		await renderWithQuery(SettingsStorage, {});

		const retentionToggle = page.getByRole('button', { name: 'Retention', exact: true });
		await expect.element(retentionToggle).toHaveAttribute('aria-expanded', 'true');

		await page.getByRole('checkbox', { name: 'Auto-recycle songs nobody has' }).click();
		await expect.element(page.getByText(/6 songs/)).toBeVisible();

		// Collapse the Retention row so its body becomes display: none.
		await retentionToggle.click();
		await expect.element(retentionToggle).toHaveAttribute('aria-expanded', 'false');
		expect(document.getElementById('retention-body')?.hidden).toBe(true);
		await expect
			.element(page.getByRole('checkbox', { name: 'Auto-recycle songs nobody has' }))
			.not.toBeInTheDocument();

		// Clicking Review and save on the page bar opens the portalled paper dialog.
		await page.getByRole('button', { name: 'Review and save' }).click();
		const dialog = page.getByRole('dialog', { name: 'Turn on auto-recycle?' });
		await expect.element(dialog).toBeVisible();

		// Cancelling aborts without sending PUT.
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(dialog).not.toBeInTheDocument();
		expect(api.calls(SAVE)).toHaveLength(0);

		// Confirming sends PUT and persists the change.
		await page.getByRole('button', { name: 'Review and save' }).click();
		await expect.element(dialog).toBeVisible();
		await dialog.getByRole('button', { name: 'Turn on auto-recycle' }).click();
		await expect.element(dialog).not.toBeInTheDocument();
		expect(api.calls(SAVE)).toHaveLength(1);
		expect(api.calls(SAVE)[0].body).toEqual({
			...stored,
			unheld_songs_auto_recycle_enabled: true,
			unheld_songs_retention_days: 30
		});
	});

	it('sends the exact reviewed body on joined split refetch without re-reading after confirm', async () => {
		const refreshed: AdvancedSettings = {
			...stored,
			audiodb_enabled: false,
			prefer_local_cover_art: false,
			unheld_songs_retention_days: 45
		};
		let reads = 0;
		const api = fakeApi({
			[STATS]: baseStats,
			[READ]: () => {
				reads += 1;
				return reads === 1 ? stored : refreshed;
			},
			[SAVE]: ({ body }) => body as AdvancedSettings,
			[PREVIEW]: samplePreview
		});
		await renderWithQuery(SettingsStorage, {});

		await page.getByRole('checkbox', { name: 'Auto-recycle songs nobody has' }).click();
		await expect.element(page.getByText(/6 songs/)).toBeVisible();

		// Reviewing runs the split refetch, which returns changed non-owned
		// fields and a changed retention window; the confirm preview reflects
		// the merged body that will be saved.
		await page.getByRole('button', { name: 'Review and save' }).click();
		const dialog = page.getByRole('dialog', { name: 'Turn on auto-recycle?' });
		await expect.element(dialog).toBeVisible();
		expect(api.calls(READ)).toHaveLength(2);
		expect(api.calls(PREVIEW).at(-1)?.query.get('days')).toBe('45');

		await dialog.getByRole('button', { name: 'Turn on auto-recycle' }).click();
		await expect.element(dialog).not.toBeInTheDocument();

		// Confirming must not re-read the record or re-merge; it saves the
		// exact body that was reviewed.
		expect(api.calls(READ)).toHaveLength(2);
		expect(api.calls(SAVE)).toHaveLength(1);
		expect(api.calls(SAVE)[0].body).toEqual({
			...refreshed,
			unheld_songs_auto_recycle_enabled: true
		});
	});

	it('pluralizes singular 1 day cleanly in the collapsed Retention summary', async () => {
		fakeApi({
			[STATS]: baseStats,
			[READ]: {
				...stored,
				unheld_songs_auto_recycle_enabled: true,
				unheld_songs_retention_days: 1
			},
			[PREVIEW]: { ...samplePreview, tracking_active: true, days: 1 }
		});
		await renderWithQuery(SettingsStorage, {});

		await expect.element(page.getByText(/unheld songs after 1 day\b/)).toBeVisible();
	});
});
