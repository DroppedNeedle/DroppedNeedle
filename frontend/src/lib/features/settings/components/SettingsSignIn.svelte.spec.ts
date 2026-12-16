import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';

import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type RouteData } from '$lib/test/api';
import { queryClient } from '$lib/queries/QueryClient';
import { renderWithQuery } from '$lib/test/render';

import SettingsSignIn from './SettingsSignIn.svelte';

type Security = RouteData<'GET /api/v3/settings/security'>;
type Oidc = RouteData<'GET /api/v3/settings/oidc'>;

function signIn() {
	authStore.setUser(
		toAuthUser({
			id: 'admin-1',
			display_name: 'admin',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'admin',
			username_display: 'admin'
		})
	);
}

function defaultSecurity(overrides: Partial<Security> = {}): Security {
	return {
		min_password_length: 8,
		hibp_check: true,
		hibp_local_path: '',
		hsts_max_age: 0,
		hsts_include_subdomains: false,
		hsts_preload: false,
		library_download_access: 'everyone',
		content_security_policy: 'enforce',
		frame_ancestors: [],
		...overrides
	};
}

const LOADING = () => new Promise<never>(() => {});

const emptyOidc: Oidc = {
	enabled: false,
	issuer: '',
	client_id: '',
	client_secret: '',
	redirect_uri: '',
	scopes: 'openid email profile',
	auto_redirect: false
};

describe('Sign-in and access, minimum password length', () => {
	it('shows the default 8-character minimum, preset toggles, warning below 8, and saves', async () => {
		signIn();
		let saved = defaultSecurity();
		const api = fakeApi({
			'GET /api/v3/settings/security': () => saved,
			'PUT /api/v3/settings/security': (request) => {
				saved = request.body as Security;
				return saved;
			},
			'GET /api/v3/settings/oidc': emptyOidc,
			'GET /api/v3/settings/connect-apps': LOADING
		});
		await renderWithQuery(SettingsSignIn, {}, { client: queryClient });
		await page.getByRole('button', { name: 'Passwords', exact: true }).click();

		const input = page.getByLabelText('Minimum password length');
		await expect.element(input).toHaveValue(8);
		await expect
			.element(page.getByRole('button', { name: '8', exact: true }))
			.toHaveAttribute('aria-pressed', 'true');
		await expect
			.element(
				page.getByText(
					'Passwords under 8 characters are easier to guess. Keep this to private networks.'
				)
			)
			.not.toBeInTheDocument();

		await page.getByRole('button', { name: '6', exact: true }).click();

		await expect.element(input).toHaveValue(6);
		await expect
			.element(page.getByRole('button', { name: '6', exact: true }))
			.toHaveAttribute('aria-pressed', 'true');
		await expect
			.element(
				page.getByText(
					'Passwords under 8 characters are easier to guess. Keep this to private networks.'
				)
			)
			.toBeVisible();

		await page.getByRole('button', { name: 'Save', exact: true }).first().click();

		await expect.poll(() => api.calls('PUT /api/v3/settings/security').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/security')[0]?.body).toMatchObject({
			min_password_length: 6
		});

		await page.getByRole('button', { name: '12', exact: true }).click();
		await expect.element(input).toHaveValue(12);
		await expect
			.element(
				page.getByText(
					'Passwords under 8 characters are easier to guess. Keep this to private networks.'
				)
			)
			.not.toBeInTheDocument();
	});

	it('shows an inline error, disables Save, and hides the short-password warning for invalid values', async () => {
		signIn();
		fakeApi({
			'GET /api/v3/settings/security': () => defaultSecurity(),
			'GET /api/v3/settings/oidc': emptyOidc,
			'GET /api/v3/settings/connect-apps': LOADING
		});
		await renderWithQuery(SettingsSignIn, {}, { client: queryClient });
		await page.getByRole('button', { name: 'Passwords', exact: true }).click();

		const input = page.getByLabelText('Minimum password length');
		const saveButton = page.getByRole('button', { name: 'Save', exact: true }).first();
		const errorText = page.getByText('Must be a whole number between 4 and 64.');
		const shortWarning = page.getByText(
			'Passwords under 8 characters are easier to guess. Keep this to private networks.'
		);

		await expect.element(input).toHaveValue(8);

		for (const invalid of ['', '2', '65', '8.5']) {
			await input.fill(invalid);
			await expect.element(errorText).toBeVisible();
			await expect.element(saveButton).toBeDisabled();
			await expect.element(shortWarning).not.toBeInTheDocument();
		}

		await input.fill('6');
		await expect.element(errorText).not.toBeInTheDocument();
		await expect.element(saveButton).toBeEnabled();
		await expect.element(shortWarning).toBeVisible();
	});
});
