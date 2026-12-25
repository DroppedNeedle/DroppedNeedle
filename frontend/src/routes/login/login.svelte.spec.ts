import { page, userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup } from 'vitest-browser-svelte';

import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';

const mockGoto = vi.fn();
vi.mock('$app/navigation', () => ({ goto: (...args: unknown[]) => mockGoto(...args) }));

import Login from './+page.svelte';

// Two providers so the tab bar renders (it only shows when >1 method is enabled).
const PROVIDERS: RouteData<'GET /api/v3/auth/providers'> = {
	local: true,
	plex: false,
	jellyfin: true,
	oidc: false,
	oidc_auto_redirect: false,
	min_password_length: 8
};

function serveLogin(overrides: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/auth/providers': PROVIDERS,
		'POST /api/v3/auth/login': {
			user: {
				id: 'u1',
				display_name: 'Jane',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'jane.doe',
				username_display: 'Jane.Doe',
				providers: ['local']
			}
		} as unknown as RouteData<'POST /api/v3/auth/login'>,
		'POST /api/v3/auth/jellyfin/login': {
			user: {
				id: 'u2',
				display_name: 'Guest',
				role: 'user',
				email: null,
				avatar_url: null,
				username: 'guest',
				username_display: 'guest',
				providers: ['jellyfin']
			}
		} as unknown as RouteData<'POST /api/v3/auth/jellyfin/login'>,
		...overrides
	});
}

beforeEach(() => {
	mockGoto.mockReset();
	authStore.clear();
});

afterEach(() => {
	authStore.clear();
});

describe('login local tab uses a username field', () => {
	it('keeps the auth-only theme and component styles active', async () => {
		serveLogin();
		await renderWithQuery(Login, {});
		const heading = page.getByRole('heading', { name: 'DroppedNeedle' });
		const submit = page.getByRole('button', { name: 'Sign in' });
		await expect.element(heading).toBeVisible();
		await expect.element(submit).toBeVisible();
		const wrapper = heading.element().parentElement?.parentElement?.parentElement;
		expect(wrapper).toBeInstanceOf(HTMLElement);
		expect(getComputedStyle(heading.element()).fontFamily).toContain('Anton');
		expect(getComputedStyle(wrapper as HTMLElement).backgroundColor).not.toBe('rgba(0, 0, 0, 0)');
		expect(getComputedStyle(submit.element()).backgroundColor).not.toBe('rgba(0, 0, 0, 0)');
	});

	it('takes a username, not an email, on a tab named for it', async () => {
		serveLogin();
		{
			// Renders a text username input (autocomplete=username), not an email input.
			await renderWithQuery(Login, {});
			const input = page.getByPlaceholder('Username');
			await expect.element(input).toBeInTheDocument();
			const el = input.element() as HTMLInputElement;
			expect(el.type).toBe('text');
			expect(el.getAttribute('autocomplete')).toBe('username');
			// The local tab no longer collects an email address.
			const textboxes = await page.getByRole('textbox').all();
			expect(textboxes.length).toBeGreaterThan(0);
			for (const box of textboxes) {
				await expect.element(box).not.toHaveAttribute('type', 'email');
			}
		}

		{
			// Labels the local tab "Username".
			cleanup();
			await renderWithQuery(Login, {});
			await expect.element(page.getByRole('button', { name: 'Username' })).toBeInTheDocument();
		}
	});

	it('offers local-account recovery from the password field', async () => {
		serveLogin();
		await renderWithQuery(Login, {});
		await expect
			.element(page.getByRole('link', { name: 'Forgot password?' }))
			.toHaveAttribute('href', '/recover-password');
	});

	it('submits the mixed-case username + password to the local login mutation', async () => {
		const api = serveLogin();
		await renderWithQuery(Login, {});
		await userEvent.fill(page.getByPlaceholder('Username'), 'Jane.Doe');
		await userEvent.fill(page.getByPlaceholder('Password'), 'a-strong-password');
		await page.getByRole('button', { name: 'Sign in' }).click();
		await expect.poll(() => api.calls('POST /api/v3/auth/login')).toHaveLength(1);
		expect(api.calls('POST /api/v3/auth/login')[0]?.body).toEqual({
			username: 'Jane.Doe',
			password: 'a-strong-password'
		});
		expect(authStore.user?.username).toBe('jane.doe');
	});
});

describe('login jellyfin tab', () => {
	it('submits an empty password, since Jellyfin users may have none', async () => {
		const api = serveLogin();
		await renderWithQuery(Login, {});
		await page.getByRole('button', { name: 'Jellyfin' }).click();
		await userEvent.fill(page.getByPlaceholder('Jellyfin username'), 'guest');
		await page.getByRole('button', { name: 'Sign in with Jellyfin' }).click();
		await expect.poll(() => api.calls('POST /api/v3/auth/jellyfin/login')).toHaveLength(1);
		expect(api.calls('POST /api/v3/auth/jellyfin/login')[0]?.body).toEqual({
			username: 'guest',
			password: ''
		});
		expect(authStore.user?.username).toBe('guest');
	});
});
