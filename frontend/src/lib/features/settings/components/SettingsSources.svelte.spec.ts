import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';

import SettingsIndexers from './SettingsIndexers.svelte';
import SettingsSources from './SettingsSources.svelte';

type Deemix = RouteData<'GET /api/v3/acquire/deemix/status'>;

const LOADING = () => new Promise<never>(() => {});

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
function routes(): FakeRoutes {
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

describe('Settings > Sources', () => {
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
		const view = await renderWithQuery(SettingsSources, {});
		await expect
			.element(
				page.getByText("Your Deezer account gives MP3 128; your quality settings don't allow it.")
			)
			.toBeVisible();
		await expect.element(page.getByText('Needs you')).toBeVisible();
		await expect.element(page.getByText('Not set up', { exact: true }).first()).toBeVisible();
		await view.unmount();

		fakeApi(routes());
		await renderWithQuery(SettingsSources, {});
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
		await renderWithQuery(SettingsSources, {});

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
});

describe('SettingsIndexers', () => {
	it('surfaces a 400 server message instead of generic reachability copy on test refusal', async () => {
		const reason =
			'API key: Server address changed; re-enter or clear this secret before saving or testing.';
		fakeApi({
			'GET /api/v3/settings/indexers/search-backend': { backend: 'indexers' },
			'GET /api/v3/settings/indexers': [
				{
					id: 'idx-1',
					name: 'NZBGeek',
					url: 'https://api.nzbgeek.info',
					api_key: SECRET_MASK,
					categories: [3000, 3010, 3040],
					enabled: true,
					priority: 1
				}
			],
			'GET /api/v3/plugins/sources': { sources: [] },
			'POST /api/v3/settings/indexers/test': () => apiError(400, 'INVALID_INPUT', reason)
		});

		await renderWithQuery(SettingsIndexers, {});
		await page.getByRole('button', { name: 'Edit' }).click();
		await page.getByRole('button', { name: 'Test' }).click();
		await expect.element(page.getByText(reason)).toBeVisible();
		await expect.element(page.getByText("Couldn't reach the indexer")).not.toBeInTheDocument();
	});
});
