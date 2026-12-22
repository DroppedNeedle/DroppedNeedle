import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto
}));

import Login from './+page.svelte';
import { testPage } from '$lib/test/page.svelte';
import { SSO_AUTO_START_KEY } from '$lib/utils/ssoAutoStart';

const straightToSso: RouteData<'GET /api/v3/auth/providers'> = {
	local: true,
	plex: false,
	jellyfin: false,
	oidc: true,
	oidc_auto_redirect: true,
	min_password_length: 8
};

// An address the page refuses to follow, so the test page never navigates.
const refusedStart: RouteData<'POST /api/v3/auth/oidc/authorize'> = {
	authorize_url: 'javascript:void(0)'
};

// The SSO tab shows once the providers answer is in; a start would have
// switched the page to that tab, so the username field would be gone.
async function expectMethodsAfterProvidersLoad() {
	await expect.element(page.getByRole('button', { name: 'SSO', exact: true })).toBeVisible();
	await expect.element(page.getByPlaceholder('Username')).toBeVisible();
}

beforeEach(() => {
	testPage.url = new URL('http://localhost/login');
});

afterEach(() => {
	sessionStorage.removeItem(SSO_AUTO_START_KEY);
});

describe('login page going straight to single sign-on', () => {
	it('starts single sign-on once on load when the admin asked for it', async () => {
		const api = fakeApi({
			'GET /api/v3/auth/providers': straightToSso,
			'POST /api/v3/auth/oidc/authorize': refusedStart
		});

		await renderWithQuery(Login, {});

		await expect.element(page.getByText('Sign-in provider address refused')).toBeVisible();
		expect(api.calls('POST /api/v3/auth/oidc/authorize')).toHaveLength(1);
	});

	it('shows the sign-in methods when this tab started it under a minute ago', async () => {
		// A sign-in that came straight back to the login page: starting again would loop.
		sessionStorage.setItem(SSO_AUTO_START_KEY, String(Date.now() - 5_000));
		const api = fakeApi({
			'GET /api/v3/auth/providers': straightToSso,
			'POST /api/v3/auth/oidc/authorize': refusedStart
		});

		await renderWithQuery(Login, {});

		await expectMethodsAfterProvidersLoad();
		expect(api.calls('POST /api/v3/auth/oidc/authorize')).toHaveLength(0);
	});

	it('shows the sign-in methods with ?local', async () => {
		testPage.url = new URL('http://localhost/login?local');
		const api = fakeApi({
			'GET /api/v3/auth/providers': straightToSso,
			'POST /api/v3/auth/oidc/authorize': refusedStart
		});

		await renderWithQuery(Login, {});

		await expectMethodsAfterProvidersLoad();
		expect(api.calls('POST /api/v3/auth/oidc/authorize')).toHaveLength(0);
	});

	it('waits for a click while the setting is off', async () => {
		const api = fakeApi({
			'GET /api/v3/auth/providers': { ...straightToSso, oidc_auto_redirect: false },
			'POST /api/v3/auth/oidc/authorize': refusedStart
		});

		await renderWithQuery(Login, {});

		await expectMethodsAfterProvidersLoad();
		expect(api.calls('POST /api/v3/auth/oidc/authorize')).toHaveLength(0);
	});
});

describe('login page after a single sign-on return', () => {
	it('opens the SSO tab with the reason a single sign-on came back', async () => {
		testPage.url = new URL('http://localhost/login?local&reason=cancelled');
		const api = fakeApi({
			'GET /api/v3/auth/providers': straightToSso,
			'POST /api/v3/auth/oidc/authorize': refusedStart
		});

		await renderWithQuery(Login, {});

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('Single sign-on was cancelled.');
		await expect.element(page.getByRole('button', { name: 'Continue with SSO' })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'SSO', exact: true }))
			.toHaveAttribute('aria-pressed', 'true');
		expect(api.calls('POST /api/v3/auth/oidc/authorize')).toHaveLength(0);
	});

	it('says first-admin setup must run before single sign-on', async () => {
		testPage.url = new URL('http://localhost/login?local&reason=setup_required');
		const api = fakeApi({
			'GET /api/v3/auth/providers': straightToSso,
			'POST /api/v3/auth/oidc/authorize': refusedStart
		});

		await renderWithQuery(Login, {});

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('Finish first-admin setup with the code from the server log.');
		await expect.element(page.getByRole('button', { name: 'Continue with SSO' })).toBeVisible();
		expect(api.calls('POST /api/v3/auth/oidc/authorize')).toHaveLength(0);
	});

	it('ignores a reason it does not know', async () => {
		testPage.url = new URL('http://localhost/login?local&reason=constructor');
		fakeApi({ 'GET /api/v3/auth/providers': straightToSso });

		await renderWithQuery(Login, {});

		await expectMethodsAfterProvidersLoad();
		await expect.element(page.getByRole('alert')).not.toBeInTheDocument();
	});
});

describe('login page when single sign-on is refused', () => {
	it('shows the server message instead of the generic fallback', async () => {
		fakeApi({
			'GET /api/v3/auth/providers': straightToSso,
			'POST /api/v3/auth/oidc/authorize': apiError(
				403,
				'FORBIDDEN',
				'Finish first-admin setup with the code from the server log'
			)
		});

		await renderWithQuery(Login, {});

		await expect
			.element(page.getByText('Finish first-admin setup with the code from the server log'))
			.toBeVisible();
		await expect.element(page.getByText('SSO is not configured')).not.toBeInTheDocument();
	});
});

describe('login page custom single sign-on text', () => {
	it('renders custom button label and intro text as plain text while keeping the SSO tab fixed', async () => {
		const buttonLabel = 'Sign in with <b>Authentik</b>';
		const introText = 'Use <img src=x onerror=alert(1)> family account.';
		fakeApi({
			'GET /api/v3/auth/providers': {
				...straightToSso,
				oidc_auto_redirect: false,
				oidc_button_label: buttonLabel,
				oidc_login_description: introText
			}
		});

		await renderWithQuery(Login, {});

		const ssoTab = page.getByRole('button', { name: 'SSO', exact: true });
		await expect.element(ssoTab).toBeVisible();
		await ssoTab.click();

		await expect.element(page.getByText(introText, { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('button', { name: buttonLabel, exact: true }))
			.toBeVisible();
		await expect.element(page.getByRole('img')).not.toBeInTheDocument();
	});

	it('falls back to default SSO button label and intro text when omitted', async () => {
		fakeApi({
			'GET /api/v3/auth/providers': {
				...straightToSso,
				oidc_auto_redirect: false
			}
		});

		await renderWithQuery(Login, {});

		await page.getByRole('button', { name: 'SSO', exact: true }).click();

		await expect
			.element(page.getByText("Sign in using your organisation's single sign-on provider."))
			.toBeVisible();
		await expect
			.element(page.getByRole('button', { name: 'Continue with SSO', exact: true }))
			.toBeVisible();
	});
});
