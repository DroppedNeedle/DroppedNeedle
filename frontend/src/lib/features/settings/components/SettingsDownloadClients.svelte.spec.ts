import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import type { DownloadPolicySettings } from '$lib/features/downloads/queries/DownloadClientsQueries.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';

import type { QualityRecipeEntry } from './acquisition/qualityRecipeModel';
import SettingsDownloadClients from './SettingsDownloadClients.svelte';

type Deemix = RouteData<'GET /api/v3/acquire/deemix/status'>;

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
	quality_recipe_error: null
};

const signedIn: Deemix = {
	enabled: true,
	configured: true,
	reachable: true,
	deezer_reachable: true,
	signed_in: true,
	sign_in_offered: false,
	account_quality: 'flac',
	best_quality: 'flac',
	webui_version: '4.8.0',
	deemix_version: '3.14.1',
	message: 'Connected',
	warnings: []
};

const slskd = {
	enabled: true,
	url: 'http://slskd:5030',
	api_key: SECRET_MASK,
	downloads_subpath: '',
	slskd_incomplete_mount: ''
};

// Everything the page reads; a test overrides what it is about.
function routes(policy: DownloadPolicySettings = basePolicy): FakeRoutes {
	return {
		'GET /api/v3/settings/download-client/config': slskd,
		'GET /api/v3/acquire/slskd/status': LOADING,
		'GET /api/v3/settings/download-clients/sabnzbd': {
			enabled: false,
			url: '',
			api_key: '',
			category: '',
			downloads_mount: '/sabnzbd-downloads',
			priority: 0
		},
		'GET /api/v3/acquire/sabnzbd/status': LOADING,
		'GET /api/v3/settings/download-clients/nzbget': {
			enabled: false,
			url: '',
			username: '',
			password: '',
			category: '',
			downloads_mount: '/nzbget-downloads'
		},
		'GET /api/v3/acquire/nzbget/status': LOADING,
		'GET /api/v3/settings/download-clients/deemix': {
			enabled: true,
			url: 'http://deemix:6595',
			downloads_mount: '/deemix-downloads'
		},
		'GET /api/v3/acquire/deemix/status': signedIn,
		'GET /api/v3/settings/download-clients/source-priority': {
			order: ['deezer', 'soulseek', 'usenet']
		},
		'GET /api/v3/plugins/sources': { sources: [] },
		'GET /api/v3/settings/download-clients/wanted': LOADING,
		'GET /api/v3/settings/download-clients/policy': policy,
		'GET /api/v3/settings/indexers': LOADING,
		'GET /api/v3/settings/indexers/search-backend': LOADING,
		'GET /api/v3/settings/prowlarr/config': LOADING,
		'GET /api/v3/settings/library': LOADING,
		'GET /api/v3/library/scan/runs/history': LOADING,
		'GET /api/v3/home/integration-status': LOADING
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

describe('Settings > Download Client', () => {
	it("shows on each client's folded row how it is doing", async () => {
		fakeApi({
			...routes(),
			'GET /api/v3/acquire/deemix/status': {
				...signedIn,
				account_quality: 'mp3_128',
				best_quality: null,
				warnings: ['quality_not_taken']
			}
		});
		const view = await renderWithQuery(SettingsDownloadClients, {});
		await expect
			.element(
				page.getByText("Your Deezer account gives MP3 128; your quality settings don't allow it.")
			)
			.toBeVisible();
		await expect.element(page.getByText('Needs you')).toBeVisible();
		await expect.element(page.getByText('Not set up', { exact: true }).first()).toBeVisible();
		await view.unmount();

		fakeApi(routes());
		await renderWithQuery(SettingsDownloadClients, {});
		await expect.element(page.getByText('FLAC 16-bit account')).toBeVisible();
		await expect.element(page.getByText('Connected', { exact: true })).toBeVisible();
		await expect.element(page.getByText(/quality settings don't allow/)).not.toBeInTheDocument();
	});

	it('waits for Save to turn a client off or reorder sources; Test never saves', async () => {
		const api = fakeApi({
			...routes(),
			'POST /api/v3/settings/download-client/test': { valid: false, message: 'Not reachable' },
			'PUT /api/v3/settings/download-client/config': ({ body }) => body as typeof slskd,
			'PUT /api/v3/settings/download-clients/source-priority': ({ body }) =>
				body as { order: string[] }
		});
		await renderWithQuery(SettingsDownloadClients, {});

		await row('slskd').click();
		await page.getByRole('button', { name: 'Test connection' }).click();
		await expect.element(page.getByText('Not reachable').first()).toBeVisible();
		await page.getByRole('checkbox', { name: 'Use slskd' }).click();
		await row('Order').click();
		await page.getByRole('button', { name: 'Move Deezer down' }).click();
		expect(api.calls('PUT /api/v3/settings/download-client/config')).toEqual([]);
		expect(api.calls('PUT /api/v3/settings/download-clients/source-priority')).toEqual([]);
		await expect.element(page.getByText('Unsaved: Order, slskd')).toBeVisible();

		// a failed Test does not hold Save, and the stored key goes back as its mask
		await save().click();
		await expect
			.poll(() => api.calls('PUT /api/v3/settings/download-client/config').map((c) => c.body))
			.toEqual([{ ...slskd, enabled: false }]);
		expect(
			api.calls('PUT /api/v3/settings/download-clients/source-priority').map((c) => c.body)
		).toEqual([{ order: ['soulseek', 'deezer', 'usenet'] }]);
		expect(api.calls('POST /api/v3/settings/download-client/test')).toHaveLength(1);
	});

	it('saves the edited order, a custom step and upgrades from one Save', async () => {
		const api = fakeApi({
			...routes(),
			'PUT /api/v3/settings/download-clients/policy': ({ body }) => body as DownloadPolicySettings
		});
		await renderWithQuery(SettingsDownloadClients, {});
		await row('Quality').click();
		await page.getByText('Add a custom step').click();
		await page.getByRole('radio', { name: 'Custom' }).nth(1).click();
		await page.getByRole('spinbutton', { name: 'Custom MP3 minimum bitrate' }).fill('16');
		await page.getByRole('spinbutton', { name: 'Custom MP3 maximum bitrate' }).fill('191');
		await page.getByRole('button', { name: 'Add MP3 recipe entry' }).click();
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
		await renderWithQuery(SettingsDownloadClients, {});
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
		await renderWithQuery(SettingsDownloadClients, {});
		await row('Picking a copy').click();
		await page.getByRole('radio', { name: /Always let me pick/ }).click();

		await expect
			.element(page.getByText('Quality: Add at least one quality to the order.'))
			.toBeVisible();
		await expect.element(save()).toBeDisabled();
		expect(api.calls('PUT /api/v3/settings/download-clients/policy')).toEqual([]);
	});
});
