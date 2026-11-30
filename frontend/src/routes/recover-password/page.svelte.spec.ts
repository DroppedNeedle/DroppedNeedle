import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { AUTH_FREE_PATHS } from '$lib/constants';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

import RecoveryPage from './+page.svelte';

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

describe('password recovery page', () => {
	it('is available without an authenticated session', () => {
		expect(AUTH_FREE_PATHS).toContain('/recover-password');
	});

	it('explains both kinds of recovery and builds a safe host command from the username', async () => {
		fakeApi({ 'GET /api/v3/auth/providers': providers() });
		await renderWithQuery(RecoveryPage, {});
		await expect
			.element(page.getByRole('heading', { name: 'Recover your local account' }))
			.toBeVisible();
		await page.getByText('Recover as server owner').click();
		await expect.element(page.getByText(/Only someone with host access/)).toBeVisible();
		await expect.element(page.getByText(/Stop the server first/)).toBeVisible();
		await expect
			.element(page.getByText(/droppedneedle-tool recovery-code YOUR_USERNAME/))
			.toBeVisible();
		await expect.element(page.getByText(/recovery-code --list-admins/)).toBeVisible();
		await expect.element(page.getByText(/Enter your username above/)).toBeVisible();
		await expect.element(page.getByLabelText('Copy recovery command')).toBeDisabled();

		await page.getByLabelText('Username').fill('Alice.Admin');

		await expect.element(page.getByLabelText('Copy recovery command')).toBeEnabled();
		await expect.element(page.getByText(/recovery-code Alice\.Admin/)).toBeVisible();
	});

	it('submits the username, recovery code, and new password', async () => {
		const api = fakeApi({
			'GET /api/v3/auth/providers': providers(),
			'POST /api/v3/auth/password-recovery/reset': undefined
		});
		await renderWithQuery(RecoveryPage, {});
		await page.getByLabelText('Username').fill('Alice');
		await page.getByLabelText('Recovery code').fill('AAAA-BBBB-CCCC-DDDD-EEEE');
		await page.getByLabelText('New password').fill('a new secure password');
		await page.getByLabelText('Confirm password').fill('a new secure password');
		await page.getByRole('button', { name: 'Reset password' }).click();

		await expect.element(page.getByRole('heading', { name: 'Password changed' })).toBeVisible();
		expect(api.calls('POST /api/v3/auth/password-recovery/reset')[0]?.body).toEqual({
			username: 'Alice',
			recovery_code: 'AAAA-BBBB-CCCC-DDDD-EEEE',
			new_password: 'a new secure password'
		});
	});

	it('refuses mismatched or over-long passwords before calling the server', async () => {
		const api = fakeApi({
			'GET /api/v3/auth/providers': providers(),
			'POST /api/v3/auth/password-recovery/reset': undefined
		});
		await renderWithQuery(RecoveryPage, {});
		await page.getByLabelText('Username').fill('Alice');
		await page.getByLabelText('Recovery code').fill('AAAA-BBBB-CCCC-DDDD-EEEE');
		for (const [password, confirm, alert] of [
			['a new secure password', 'a different secure password', 'Passwords do not match'],
			['é'.repeat(257), 'é'.repeat(257), '512 bytes or fewer']
		]) {
			await page.getByLabelText('New password').fill(password);
			await page.getByLabelText('Confirm password').fill(confirm);
			await page.getByRole('button', { name: 'Reset password' }).click();

			await expect.element(page.getByRole('alert')).toHaveTextContent(alert);
		}
		expect(api.calls('POST /api/v3/auth/password-recovery/reset')).toHaveLength(0);
	});

	it('applies the server minimum password length to the fields and validation', async () => {
		const api = fakeApi({
			'GET /api/v3/auth/providers': providers(14),
			'POST /api/v3/auth/password-recovery/reset': undefined
		});
		await renderWithQuery(RecoveryPage, {});

		const newPasswordInput = page.getByLabelText('New password');
		await expect.element(newPasswordInput).toHaveAttribute('minlength', '14');
		await expect.element(newPasswordInput).toHaveAttribute('placeholder', 'Min. 14 characters');

		await page.getByLabelText('Username').fill('Alice');
		await page.getByLabelText('Recovery code').fill('AAAA-BBBB-CCCC-DDDD-EEEE');
		await newPasswordInput.fill('tencharsss');
		await page.getByLabelText('Confirm password').fill('tencharsss');
		await page.getByRole('button', { name: 'Reset password' }).click();
		expect(api.calls('POST /api/v3/auth/password-recovery/reset')).toHaveLength(0);

		await newPasswordInput.fill('fourteencharss');
		await page.getByLabelText('Confirm password').fill('fourteencharss');
		await page.getByRole('button', { name: 'Reset password' }).click();

		await expect.element(page.getByRole('heading', { name: 'Password changed' })).toBeVisible();
		expect(api.calls('POST /api/v3/auth/password-recovery/reset')).toHaveLength(1);
	});
});
