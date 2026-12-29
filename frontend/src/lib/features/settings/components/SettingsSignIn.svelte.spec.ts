import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';

import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { queryClient } from '$lib/queries/QueryClient';
import { renderWithQuery } from '$lib/test/render';

import SettingsSignIn from './SettingsSignIn.svelte';

type Security = RouteData<'GET /api/v3/settings/security'>;
type Oidc = RouteData<'GET /api/v3/settings/oidc'>;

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
	auto_redirect: false,
	login_button_label: '',
	login_description: '',
	role_mapping_enabled: false,
	role_claim: 'groups',
	trusted_groups: [],
	admin_groups: [],
	role_sync_on_login: false
};

describe('Sign-in and access, minimum password length', () => {
	it('shows the default 8-character minimum, preset toggles, warning below 8, and saves', async () => {
		signInAs('admin');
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
		signInAs('admin');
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

describe('Sign-in and access, single sign-on page text', () => {
	it('edits and saves custom SSO copy inside details and surfaces inline field errors', async () => {
		signInAs('admin');
		let saved: Oidc = { ...emptyOidc };
		let failNextSave = false;
		const api = fakeApi({
			'GET /api/v3/settings/security': () => defaultSecurity(),
			'GET /api/v3/settings/oidc': () => saved,
			'PUT /api/v3/settings/oidc': (request) => {
				if (failNextSave) {
					return apiError(
						400,
						'INVALID_INPUT',
						'Login button label: must be at most 60 characters',
						{ field: 'login_button_label', reason: 'must be at most 60 characters' }
					);
				}
				saved = request.body as Oidc;
				return saved;
			},
			'GET /api/v3/settings/connect-apps': LOADING
		});
		await renderWithQuery(SettingsSignIn, {}, { client: queryClient });
		await page.getByRole('button', { name: 'Single sign-on', exact: true }).click();

		const summary = page.getByText('Sign-in page text', { exact: true });
		await expect.element(summary).toBeVisible();
		await summary.click();

		const buttonLabel = page.getByLabelText('Button label');
		const introText = page.getByLabelText('Intro text');
		await expect.element(buttonLabel).toBeVisible();
		await expect.element(introText).toBeVisible();

		await buttonLabel.fill('Sign in with Authentik');
		await introText.fill('Use your family account.');
		await expect
			.element(page.getByText('Sign-in page text: custom', { exact: true }))
			.toBeVisible();

		await page.getByRole('button', { name: 'Save', exact: true }).first().click();

		await expect.poll(() => api.calls('PUT /api/v3/settings/oidc').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/oidc')[0]?.body).toMatchObject({
			login_button_label: 'Sign in with Authentik',
			login_description: 'Use your family account.'
		});

		// Close the fold and collapse the Single sign-on row, then submit a rejected
		// change: Save must re-open the row and <details>, show the inline error,
		// and focus the refused field.
		failNextSave = true;
		await buttonLabel.fill('Too long label');
		await page.getByText('Sign-in page text: custom', { exact: true }).click();
		await expect.element(buttonLabel).not.toBeVisible();
		const ssoRowToggle = page.getByRole('button', { name: 'Single sign-on', exact: true });
		await ssoRowToggle.click();
		await expect.element(ssoRowToggle).toHaveAttribute('aria-expanded', 'false');
		await expect.element(page.getByText('Unsaved: Single sign-on')).toBeVisible();

		await page.getByRole('button', { name: 'Save', exact: true }).first().click();

		await expect.element(ssoRowToggle).toHaveAttribute('aria-expanded', 'true');
		await expect.element(buttonLabel).toBeVisible();
		await expect.element(buttonLabel).toHaveFocus();
		await expect
			.element(page.getByText('must be at most 60 characters', { exact: true }))
			.toBeVisible();
	});
});

describe('Sign-in and access, single sign-on role mapping', () => {
	it('manages OIDC role mapping in ToggleSection with ListField, draft preservation, disabled inner controls, and collapsed header errors', async () => {
		signInAs('admin');
		let saved: Oidc = {
			...emptyOidc,
			enabled: true,
			issuer: 'https://sso.example.com',
			client_id: 'droppedneedle',
			redirect_uri: 'https://music.example.com/api/v3/auth/oidc/callback'
		};
		let failNextSave = false;
		const api = fakeApi({
			'GET /api/v3/settings/security': () => defaultSecurity(),
			'GET /api/v3/settings/oidc': () => saved,
			'PUT /api/v3/settings/oidc': (request) => {
				if (failNextSave) {
					return apiError(400, 'INVALID_INPUT', 'Claim path: must be at most 128 characters', {
						field: 'role_claim',
						reason: 'must be at most 128 characters'
					});
				}
				saved = request.body as Oidc;
				return saved;
			},
			'GET /api/v3/settings/connect-apps': LOADING
		});
		await renderWithQuery(SettingsSignIn, {}, { client: queryClient });
		await page.getByRole('button', { name: 'Single sign-on', exact: true }).click();

		const roleSwitch = page.getByRole('switch', { name: 'Map roles from SSO' });
		await expect.element(roleSwitch).toBeVisible();
		await expect.element(roleSwitch).not.toBeChecked();
		await expect.element(page.getByLabelText('Claim path')).not.toBeInTheDocument();

		// Turn on: reveals controls and updates status line.
		await roleSwitch.click();
		await expect.element(roleSwitch).toBeChecked();
		await expect.element(page.getByText('On - first sign-in', { exact: true })).toBeVisible();

		const claimInput = page.getByLabelText('Claim path');
		await expect.element(claimInput).toHaveValue('groups');
		await claimInput.fill('  realm_access.roles  ');

		// Add trusted group (with spaces and comma) + an extra blank row, and an admin group.
		const addButtons = page.getByRole('button', { name: 'Add a group', exact: true });
		await addButtons.nth(0).click();
		const trusted1 = page.getByRole('textbox', { name: 'Trusted group 1', exact: true });
		await trusted1.fill('  Music Curators, EU  ');
		await addButtons.nth(0).click();
		await page.getByRole('textbox', { name: 'Trusted group 2', exact: true }).fill('   ');

		await addButtons.nth(1).click();
		const admin1 = page.getByRole('textbox', { name: 'Admin group 1', exact: true });
		await admin1.fill('dn-admins');

		const syncToggle = page.getByRole('checkbox', { name: 'Update role on every sign-in' });
		await syncToggle.click();
		await expect.element(page.getByText('On - every sign-in', { exact: true })).toBeVisible();

		// Collapsing and re-opening keeps the unsaved draft intact.
		await roleSwitch.click();
		await expect.element(page.getByLabelText('Claim path')).not.toBeInTheDocument();
		await roleSwitch.click();
		await expect.element(page.getByLabelText('Claim path')).toHaveValue('  realm_access.roles  ');
		await expect
			.element(page.getByRole('textbox', { name: 'Trusted group 1', exact: true }))
			.toHaveValue('  Music Curators, EU  ');
		await expect
			.element(page.getByRole('textbox', { name: 'Admin group 1', exact: true }))
			.toHaveValue('dn-admins');
		await expect.element(syncToggle).toBeChecked();

		// Saving normalizes whitespace and drops blank rows.
		await page.getByRole('button', { name: 'Save', exact: true }).first().click();
		await expect.poll(() => api.calls('PUT /api/v3/settings/oidc').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/oidc')[0]?.body).toMatchObject({
			role_mapping_enabled: true,
			role_claim: 'realm_access.roles',
			trusted_groups: ['Music Curators, EU'],
			admin_groups: ['dn-admins'],
			role_sync_on_login: true
		});

		// Turning Allow login with SSO off disables the section switch and all mounted inner controls.
		const ssoSwitch = page.getByRole('checkbox', { name: 'Allow login with SSO' });
		await ssoSwitch.click();
		await expect.element(roleSwitch).toBeDisabled();
		await expect.element(page.getByLabelText('Claim path')).toBeDisabled();
		await expect
			.element(page.getByRole('textbox', { name: 'Trusted group 1', exact: true }))
			.toBeDisabled();
		await expect
			.element(page.getByRole('textbox', { name: 'Admin group 1', exact: true }))
			.toBeDisabled();
		await expect.element(syncToggle).toBeDisabled();

		// Turn SSO back on, collapse Map roles from SSO, and trigger a server refusal on role_claim:
		// section stays collapsed and displays the refusal in its header.
		await ssoSwitch.click();
		await roleSwitch.click();
		await expect.element(page.getByLabelText('Claim path')).not.toBeInTheDocument();
		failNextSave = true;
		await page.getByRole('button', { name: 'Save', exact: true }).first().click();
		await expect.element(roleSwitch).not.toBeChecked();
		await expect.element(page.getByLabelText('Claim path')).not.toBeInTheDocument();
		await expect
			.element(page.getByText('Claim path: must be at most 128 characters').first())
			.toBeVisible();
	});
});

describe('Sign-in and access, share links and Save to a music service', () => {
	type ConnectApps = RouteData<'GET /api/v3/settings/connect-apps'>;

	function defaultConnectApps(overrides: Partial<ConnectApps> = {}): ConnectApps {
		return {
			subsonic_enabled: false,
			jellyfin_enabled: false,
			transcoding_enabled: true,
			transcode_default_format: 'mp3',
			transcode_max_bitrate_kbps: 320,
			advertise_server_name: 'DroppedNeedle',
			advertise_server_version: '10.10.6',
			shares_enabled: false,
			share_max_days: 365,
			share_saves_enabled: false,
			...overrides
		};
	}

	it('reveals Save to a music service when Share links is on, preserves draft across hide/show, and saves', async () => {
		signInAs('admin');
		let saved = defaultConnectApps();
		const api = fakeApi({
			'GET /api/v3/settings/security': () => defaultSecurity(),
			'GET /api/v3/settings/oidc': emptyOidc,
			'GET /api/v3/settings/connect-apps': () => saved,
			'PUT /api/v3/settings/connect-apps': (request) => {
				saved = request.body as ConnectApps;
				return saved;
			}
		});
		await renderWithQuery(SettingsSignIn, {}, { client: queryClient });
		await page.getByRole('button', { name: 'Share links', exact: true }).click();

		const sharesToggle = page.getByRole('checkbox', { name: 'Share links' });
		const savesToggle = page.getByRole('checkbox', { name: 'Save to a music service' });
		await expect.element(sharesToggle).not.toBeChecked();
		await expect.element(savesToggle).not.toBeInTheDocument();

		// Turn Share links on: sibling Save to a music service appears, off by default.
		await sharesToggle.click();
		await expect.element(sharesToggle).toBeChecked();
		await expect.element(savesToggle).toBeVisible();
		await expect.element(savesToggle).not.toBeChecked();

		// Toggle Save to a music service on, then hide and re-show Share links: draft is preserved.
		await savesToggle.click();
		await expect.element(savesToggle).toBeChecked();

		await sharesToggle.click();
		await expect.element(savesToggle).not.toBeInTheDocument();

		await sharesToggle.click();
		await expect.element(savesToggle).toBeVisible();
		await expect.element(savesToggle).toBeChecked();

		await page.getByRole('button', { name: 'Save', exact: true }).first().click();

		await expect.poll(() => api.calls('PUT /api/v3/settings/connect-apps').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/connect-apps')[0]?.body).toMatchObject({
			shares_enabled: true,
			share_saves_enabled: true
		});
	});
});
