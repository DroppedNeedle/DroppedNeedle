import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { SECRET_MASK } from '$lib/ui/secretMask';

import SettingsPlex from './SettingsPlex.svelte';

type PlexSettings = RouteData<'GET /api/v3/settings/plex'>;

function plexSettings(overrides: Partial<PlexSettings> = {}): PlexSettings {
	return {
		plex_url: '',
		plex_token: '',
		enabled: false,
		login_enabled: false,
		music_library_ids: [],
		...overrides
	};
}

describe('SettingsPlex login guard', () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it('locks Allow login with Plex until Test passes, rejects whitespace locally, and re-locks on invalid URL', async () => {
		const api = fakeApi({
			'GET /api/v3/settings/plex': plexSettings(),
			'POST /api/v3/settings/plex/verify': {
				valid: true,
				message: 'Connected to Plex.',
				libraries: [{ key: '1', title: 'Music' }]
			}
		});
		await renderWithQuery(SettingsPlex, {});

		const urlInput = page.getByLabelText('Plex URL', { exact: true });
		const tokenInput = page.getByLabelText('Plex token', { exact: true });
		const loginToggle = page.getByRole('checkbox', { name: 'Allow login with Plex' });
		const testButton = page.getByRole('button', { name: 'Test connection' });

		await expect.element(loginToggle).toBeDisabled();
		await expect.element(page.getByText('Test the connection first.').first()).toBeVisible();

		// Whitespace-only values are rejected locally without calling /verify.
		await urlInput.fill('   ');
		await tokenInput.fill('   ');
		await testButton.click();
		await expect.element(page.getByText('Add the URL and token first.')).toBeVisible();
		expect(api.calls('POST /api/v3/settings/plex/verify')).toHaveLength(0);
		await expect.element(loginToggle).toBeDisabled();

		// Valid credentials + passing Test unlocks Allow login with Plex.
		await urlInput.fill('http://plex:32400');
		await tokenInput.fill('live-token');
		await testButton.click();
		await expect.element(page.getByText('Connected to Plex.')).toBeVisible();
		await expect.element(loginToggle).toBeEnabled();
		await expect
			.element(page.getByText('Accounts with access to this Plex server can sign in.'))
			.toBeVisible();

		// Clearing or breaking the URL after Test re-locks the switch.
		await urlInput.fill('ftp://plex:32400');
		await expect.element(loginToggle).toBeDisabled();

		await urlInput.fill('');
		await expect.element(loginToggle).toBeDisabled();
	});

	it('warns when clearing Plex URL on a saved login config, keeps the toggle usable, and shows 400 field errors', async () => {
		const api = fakeApi({
			'GET /api/v3/settings/plex': plexSettings({
				plex_url: 'http://plex:32400',
				plex_token: SECRET_MASK,
				login_enabled: true
			}),
			'GET /api/v3/settings/plex/libraries': [],
			'PUT /api/v3/settings/plex': apiError(
				400,
				'INVALID_INPUT',
				'Plex URL: required while login with Plex is enabled',
				{ field: 'plex_url', reason: 'required while login with Plex is enabled' }
			)
		});
		await renderWithQuery(SettingsPlex, {});

		const urlInput = page.getByLabelText('Plex URL');
		const loginToggle = page.getByRole('checkbox', { name: 'Allow login with Plex' });
		const saveButton = page.getByRole('button', { name: 'Save', exact: true });

		await expect.element(loginToggle).toBeChecked();
		await expect.element(loginToggle).toBeEnabled();
		await expect
			.element(page.getByText('Accounts with access to this Plex server can sign in.'))
			.toBeVisible();

		await urlInput.fill('');
		await expect
			.element(
				page.getByText('Needs a valid Plex URL and token. Sign-in stays off until both are set.')
			)
			.toBeVisible();
		await expect.element(loginToggle).toBeEnabled();

		await saveButton.click();
		await expect.poll(() => api.calls('PUT /api/v3/settings/plex').length).toBe(1);
		await expect
			.element(page.getByText('required while login with Plex is enabled', { exact: true }))
			.toBeVisible();
		await expect
			.element(
				page.getByText('Plex URL: required while login with Plex is enabled', { exact: true })
			)
			.toBeVisible();
	});

	it('lets an admin turn off and save a pre-existing incomplete Plex login config', async () => {
		let saved = plexSettings({
			plex_url: '',
			plex_token: '',
			login_enabled: true
		});
		const api = fakeApi({
			'GET /api/v3/settings/plex': () => saved,
			'PUT /api/v3/settings/plex': (request) => {
				saved = request.body as PlexSettings;
				return saved;
			}
		});
		await renderWithQuery(SettingsPlex, {});

		const loginToggle = page.getByRole('checkbox', { name: 'Allow login with Plex' });
		const saveButton = page.getByRole('button', { name: 'Save', exact: true });

		await expect.element(loginToggle).toBeChecked();
		await expect.element(loginToggle).toBeEnabled();
		await expect
			.element(
				page.getByText('Needs a valid Plex URL and token. Sign-in stays off until both are set.')
			)
			.toBeVisible();

		await loginToggle.click();
		await expect.element(loginToggle).not.toBeChecked();
		await expect.element(loginToggle).toBeDisabled();

		await saveButton.click();
		await expect.poll(() => api.calls('PUT /api/v3/settings/plex').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/plex')[0]?.body).toMatchObject({
			login_enabled: false
		});
	});

	it('loads a pre-existing malformed Plex URL with warning copy and keeps the toggle enabled to turn off', async () => {
		let saved = plexSettings({
			plex_url: 'ftp://plex:32400',
			plex_token: SECRET_MASK,
			login_enabled: true
		});
		const api = fakeApi({
			'GET /api/v3/settings/plex': () => saved,
			'PUT /api/v3/settings/plex': (request) => {
				saved = request.body as PlexSettings;
				return saved;
			}
		});
		await renderWithQuery(SettingsPlex, {});

		const urlInput = page.getByLabelText('Plex URL');
		const loginToggle = page.getByRole('checkbox', { name: 'Allow login with Plex' });
		const saveButton = page.getByRole('button', { name: 'Save', exact: true });

		await expect.element(loginToggle).toBeChecked();
		await expect.element(loginToggle).toBeEnabled();
		await expect
			.element(
				page.getByText('Needs a valid Plex URL and token. Sign-in stays off until both are set.')
			)
			.toBeVisible();

		await loginToggle.click();
		await urlInput.fill('');
		await saveButton.click();
		await expect.poll(() => api.calls('PUT /api/v3/settings/plex').length).toBe(1);
		expect(api.calls('PUT /api/v3/settings/plex')[0]?.body).toMatchObject({
			plex_url: '',
			login_enabled: false
		});
	});

	it('refuses a non-http(s) Plex connect authorize_url without opening a window', async () => {
		const open = vi.spyOn(window, 'open').mockReturnValue(null);
		fakeApi({
			'GET /api/v3/settings/plex': plexSettings(),
			'POST /api/v3/auth/plex/start/connect': {
				pin_id: 99,
				pin_secret: 'sec-99',
				authorize_url: 'javascript:alert(1)'
			}
		});
		await renderWithQuery(SettingsPlex, {});

		await page.getByRole('button', { name: 'Sign in with Plex' }).click();

		await expect.element(page.getByRole('button', { name: 'Sign in with Plex' })).toBeVisible();
		expect(open).not.toHaveBeenCalled();
	});
});
