import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

import { load } from '../+layout';
import SetupPage from './+page.svelte';

function providers(min_password_length = 8): RouteData<'GET /api/v3/auth/providers'> {
	return {
		local: true,
		plex: false,
		jellyfin: false,
		oidc: false,
		oidc_auto_redirect: false,
		min_password_length
	};
}

describe('setup on a fresh server', () => {
	it('shows the form when the first status check never reached the server', async () => {
		let attempts = 0;
		fakeApi({
			'GET /api/v3/auth/providers': providers(),
			'GET /api/v3/auth/setup/status': () => {
				attempts += 1;
				if (attempts === 1) throw new TypeError('Failed to fetch');
				return { setup_required: true, code_required: false };
			},
			'GET /api/v3/me': apiError(401, 'UNAUTHORIZED', 'Sign in first')
		});

		const url = new URL('/setup', window.location.origin);
		await expect(load({ url } as Parameters<typeof load>[0])).resolves.toMatchObject({
			user: null
		});
		await renderWithQuery(SetupPage, {});

		await expect.element(page.getByLabelText('Display Name')).toBeVisible();
		await expect.element(page.getByLabelText('Code from the server log')).not.toBeInTheDocument();
		expect(attempts).toBe(2);
	});

	it('asks for the code from the server log after a fresh start from v2', async () => {
		authStore.setSetupRequired(true, true);
		const api = fakeApi({
			'GET /api/v3/auth/providers': providers(),
			'POST /api/v3/auth/setup': apiError(401, 'UNAUTHORIZED', 'That code did not work')
		});
		await renderWithQuery(SetupPage, {});

		await expect.element(page.getByText('docker compose logs droppedneedle')).toBeVisible();
		await page.getByLabelText('Code from the server log').fill('ABCD-EFGH');
		await page.getByLabelText('Display Name').fill('Owner');
		await page.getByLabelText('Username').fill('owner');
		await page.getByLabelText('Password', { exact: true }).fill('a long fresh password');
		await page.getByLabelText('Confirm Password').fill('a long fresh password');
		await page.getByRole('button', { name: 'Create Admin Account' }).click();

		await expect.element(page.getByText('That code did not work')).toBeVisible();
		expect(api.calls('POST /api/v3/auth/setup')[0]?.body).toMatchObject({
			code: 'ABCD-EFGH',
			username: 'owner'
		});
	});

	it('validates against the server minimum password length', async () => {
		authStore.setSetupRequired(true, false);
		const api = fakeApi({
			'GET /api/v3/auth/providers': providers(6),
			'POST /api/v3/auth/setup': {
				user: {
					id: 'u1',
					display_name: 'Owner',
					role: 'admin',
					email: null,
					avatar_url: null,
					username: 'owner',
					username_display: 'owner',
					providers: ['local'],
					created_at: 1,
					last_login_at: null,
					library_mode: 'whole',
					adds_need_approval: false
				}
			}
		});
		await renderWithQuery(SetupPage, {});

		const passwordInput = page.getByLabelText('Password', { exact: true });
		await expect.element(passwordInput).toHaveAttribute('placeholder', 'Min. 6 characters');

		await page.getByLabelText('Display Name').fill('Owner');
		await page.getByLabelText('Username').fill('owner');
		await passwordInput.fill('short');
		await page.getByLabelText('Confirm Password').fill('short');
		await page.getByRole('button', { name: 'Create Admin Account' }).click();

		await expect.element(page.getByText('Password must be at least 6 characters')).toBeVisible();
		expect(api.calls('POST /api/v3/auth/setup')).toHaveLength(0);

		await passwordInput.fill('sixchr');
		await page.getByLabelText('Confirm Password').fill('sixchr');
		await page.getByRole('button', { name: 'Create Admin Account' }).click();

		await expect.poll(() => api.calls('POST /api/v3/auth/setup').length).toBe(1);
	});
});
