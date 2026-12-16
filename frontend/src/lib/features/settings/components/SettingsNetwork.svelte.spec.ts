import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import SettingsNetwork from './SettingsNetwork.svelte';

type Security = RouteData<'GET /api/v3/settings/security'>;

const SECURITY: Security = {
	min_password_length: 8,
	hibp_check: true,
	hibp_local_path: '',
	hsts_max_age: 0,
	hsts_include_subdomains: false,
	hsts_preload: false,
	library_download_access: 'everyone',
	content_security_policy: 'enforce',
	frame_ancestors: []
};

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

describe('Settings > Network', () => {
	it('saves only its changes over the record as stored now, and saves nothing when that read fails', async () => {
		let stored = SECURITY;
		let reads = true;
		const api = fakeApi({
			'GET /api/v3/settings/security': () =>
				reads ? stored : apiError(500, 'INTERNAL', 'Internal error'),
			'PUT /api/v3/settings/security': ({ body }) => body as Security,
			'GET /api/v3/settings/public-address': { origins: [] }
		});
		await renderWithQuery(SettingsNetwork, {});

		await page.getByRole('button', { name: 'Content policy', exact: true }).click();
		await page.getByRole('combobox', { name: 'Policy' }).selectOptions('report_only');

		// The record cannot be read again: nothing is saved, and the bar says so.
		reads = false;
		await page.getByRole('button', { name: 'Save', exact: true }).click();
		await expect
			.element(page.getByText(/Couldn't read the latest settings, so nothing was saved/))
			.toBeVisible();
		expect(api.calls('PUT /api/v3/settings/security')).toEqual([]);

		reads = true;
		// Meanwhile another tab saved the password rules, downloads and HSTS; this
		// page never read them.
		stored = {
			...SECURITY,
			min_password_length: 12,
			library_download_access: 'admin',
			hsts_max_age: 2592000
		};
		await page.getByRole('button', { name: 'Save', exact: true }).click();
		await expect.poll(() => api.calls('PUT /api/v3/settings/security').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/security')[0].body).toEqual({
			...SECURITY,
			min_password_length: 12,
			library_download_access: 'admin',
			hsts_max_age: 2592000,
			content_security_policy: 'report_only'
		});
	});
});
