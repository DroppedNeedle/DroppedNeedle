import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import type { DownloadPolicySettings } from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type FakeRoutes } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import type { QualityRecipeEntry } from './acquisition/qualityRecipeModel';
import SettingsQuality from './SettingsQuality.svelte';

const LOADING = () => new Promise<never>(() => {});

const recipe: QualityRecipeEntry[] = [
	{ format: 'flac', quality: 'cd' },
	{ format: 'mp3', quality: '320_plus', min_bitrate_kbps: 320, max_bitrate_kbps: null }
];

const basePolicy: DownloadPolicySettings = {
	quality_min: 'mp3_320',
	quality_max: 'lossless',
	preflight_score_auto_accept: 0.7,
	preflight_score_manual_min: 0.5,
	download_stall_timeout_minutes: 30,
	download_queued_timeout_minutes: 120,
	preferred_quality_wait_minutes: 15,
	max_failover_attempts: 3,
	max_concurrent_downloads: 3,
	auto_retry_enabled: true,
	auto_retry_max_attempts: 6,
	auto_retry_base_interval_minutes: 15,
	quality_cutoff: 'lossless',
	upgrade_allowed: false,
	max_library_size_gb: 0,
	default_request_quota_count: 0,
	default_request_quota_days: 7,
	default_storage_quota_gb: 0,
	background_upgrade_scan_enabled: false,
	background_upgrade_scan_interval_hours: 12,
	background_upgrade_max_per_run: 3,
	ignored_terms: [],
	required_terms: [],
	max_size_mb: 0,
	search_review: 'when_unsure',
	usenet_retention_days: 0,
	quality_recipe: recipe,
	quality_recipe_status: 'valid',
	quality_recipe_error: null,
	lossless_transcode_check: 'off',
	flac_md5_check: 'off',
	protect_dynamic_range: 'off',
	dynamic_range_drop_threshold: 3
};

// Everything the page reads; a test overrides what it is about.
function routes(policy: DownloadPolicySettings = basePolicy): FakeRoutes {
	return {
		'GET /api/v3/settings/download-clients/wanted': LOADING,
		'GET /api/v3/settings/download-clients/policy': policy
	};
}

const row = (name: string) => page.getByRole('button', { name, exact: true });
const save = () => page.getByRole('button', { name: 'Save', exact: true });

function recipeRows(): Element[] {
	return [...document.querySelectorAll('[data-motion="quality-recipe"] ol > li')];
}

beforeEach(() => {
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'Ada',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'Ada'
		})
	);
});

afterEach(() => authStore.clear());

describe('Settings > Quality and upgrades', () => {
	it('saves the edited order, a custom step and upgrades from one Save', async () => {
		const api = fakeApi({
			...routes(),
			'PUT /api/v3/settings/download-clients/policy': ({ body }) => body as DownloadPolicySettings
		});
		await renderWithQuery(SettingsQuality, {});
		await row('Quality').click();
		await page.getByText('Add a custom step').click();
		await page.getByRole('radio', { name: 'MP3', exact: true }).click();
		await page.getByRole('radio', { name: /Custom/ }).click();
		await page.getByRole('spinbutton', { name: 'Minimum (kbps)' }).fill('16');
		await page.getByRole('spinbutton', { name: 'Maximum (kbps)' }).fill('191');
		await page.getByRole('button', { name: 'Add MP3 step' }).click();
		await page.getByRole('button', { name: 'Move MP3 · Custom · 16-191 kbps up' }).click();
		await row('Upgrades').click();
		await page.getByRole('checkbox', { name: 'Allow automatic upgrades' }).click();
		await page.getByRole('checkbox', { name: 'Scan for upgrades in the background' }).click();
		await page.getByRole('spinbutton', { name: 'Scan every (hours)' }).fill('6');
		await page.getByRole('spinbutton', { name: 'Albums per scan' }).fill('10');
		await expect.element(page.getByText('Unsaved: Quality, Upgrades')).toBeVisible();
		await save().click();

		await expect
			.poll(() => api.calls('PUT /api/v3/settings/download-clients/policy').length)
			.toBe(1);
		const saved = api.calls('PUT /api/v3/settings/download-clients/policy')[0].body as Record<
			string,
			unknown
		>;
		expect(saved).toMatchObject({
			background_upgrade_scan_enabled: true,
			background_upgrade_scan_interval_hours: 6,
			background_upgrade_max_per_run: 10
		});
		expect(saved.quality_recipe).toEqual([
			recipe[0],
			{ format: 'mp3', quality: 'custom', min_bitrate_kbps: 16, max_bitrate_kbps: 191 },
			recipe[1]
		]);
	});

	it('saves the range and cutoff the recipe covers after a step is removed', async () => {
		const api = fakeApi({
			...routes({
				...basePolicy,
				quality_min: 'low',
				quality_recipe: [
					{ format: 'flac', quality: 'cd' },
					{ format: 'mp3', quality: '320_plus', min_bitrate_kbps: 320, max_bitrate_kbps: null },
					{ format: 'mp3', quality: '256_319', min_bitrate_kbps: 256, max_bitrate_kbps: 319 },
					{ format: 'mp3', quality: '192_255', min_bitrate_kbps: 192, max_bitrate_kbps: 255 },
					{ format: 'mp3', quality: 'below_192', min_bitrate_kbps: 16, max_bitrate_kbps: 191 }
				]
			}),
			'PUT /api/v3/settings/download-clients/policy': ({ body }) => body as DownloadPolicySettings
		});
		await renderWithQuery(SettingsQuality, {});
		await row('Quality').click();
		await expect.poll(() => recipeRows().length).toBe(5);
		await page.getByRole('button', { name: 'Remove FLAC · CD quality' }).click();
		await save().click();

		await expect
			.poll(() => api.calls('PUT /api/v3/settings/download-clients/policy').length)
			.toBe(1);
		const saved = api.calls('PUT /api/v3/settings/download-clients/policy')[0].body as Record<
			string,
			unknown
		>;
		expect(saved.quality_min).toBe('low');
		expect(saved.quality_max).toBe('mp3_320');
		expect(saved.quality_cutoff).toBe('mp3_320');
	});

	it('holds every Save while the quality order cannot be saved, and says what to fix', async () => {
		const api = fakeApi({
			...routes({ ...basePolicy, quality_recipe: [] }),
			'PUT /api/v3/settings/download-clients/policy': ({ body }) => body as DownloadPolicySettings
		});
		await renderWithQuery(SettingsQuality, {});
		await row('Picking a copy').click();
		await page.getByRole('radio', { name: /Always let me pick/ }).click();

		await expect
			.element(page.getByText('Quality: Add at least one quality to the order.'))
			.toBeVisible();
		await expect.element(save()).toBeDisabled();
		expect(api.calls('PUT /api/v3/settings/download-clients/policy')).toEqual([]);
	});

	it('saves audio verification modes and preserves Max allowed drop draft across Off toggle', async () => {
		const api = fakeApi({
			...routes(),
			'PUT /api/v3/settings/download-clients/policy': ({ body }) => body as DownloadPolicySettings
		});
		await renderWithQuery(SettingsQuality, {});
		await row('Audio verification').click();

		const transcodeGroup = page.getByRole('radiogroup', { name: 'Fake-FLAC / transcode check' });
		const md5Group = page.getByRole('radiogroup', { name: 'Corrupt FLAC checksum (MD5)' });
		const drGroup = page.getByRole('radiogroup', { name: 'Protect dynamic range on upgrades' });

		await transcodeGroup.getByRole('radio', { name: 'Hold', exact: true }).click();
		await md5Group.getByRole('radio', { name: 'Reject', exact: true }).click();
		await drGroup.getByRole('radio', { name: 'Hold', exact: true }).click();

		const maxDrop = page.getByRole('spinbutton', { name: 'Max allowed drop' });
		await expect.element(maxDrop).toBeVisible();
		await maxDrop.fill('5');

		// Toggling Protect dynamic range off hides the input, and toggling it back preserves the draft.
		await drGroup.getByRole('radio', { name: 'Off', exact: true }).click();
		await expect.element(maxDrop).not.toBeInTheDocument();
		await drGroup.getByRole('radio', { name: 'Hold', exact: true }).click();
		await expect.element(page.getByRole('spinbutton', { name: 'Max allowed drop' })).toHaveValue(5);

		await save().click();
		await expect
			.poll(() => api.calls('PUT /api/v3/settings/download-clients/policy').length)
			.toBe(1);
		const saved = api.calls('PUT /api/v3/settings/download-clients/policy')[0].body as Record<
			string,
			unknown
		>;
		expect(saved).toMatchObject({
			lossless_transcode_check: 'hold',
			flac_md5_check: 'reject',
			protect_dynamic_range: 'hold',
			dynamic_range_drop_threshold: 5
		});
	});
});
