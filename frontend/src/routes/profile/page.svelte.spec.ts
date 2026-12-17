// Profile's search finds Profile's rows for everyone and Settings' rows for
// an admin. A member's Profile never loads Settings' words or reads anything
// an admin reads.
import { page } from 'vitest/browser';
import { expect, it, onTestFinished, vi } from 'vitest';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { authStore } from '$lib/stores/authStore.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';

const loads = vi.hoisted(() => ({ settingsWords: 0 }));

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => ({
	goto: (await import('$lib/test/page.svelte')).testGoto,
	replaceState: vi.fn(),
	beforeNavigate: vi.fn()
}));
vi.mock('$lib/features/settings/components/settingsSearch', async (original) => {
	loads.settingsWords += 1;
	return await original();
});

import ProfilePage from './+page.svelte';
import { testPage } from '$lib/test/page.svelte';

function signIn(role: 'admin' | 'user') {
	authStore.setUser(
		toAuthUser({
			id: `${role}-1`,
			display_name: 'Robin',
			role,
			email: null,
			avatar_url: null,
			username: 'robin',
			username_display: 'robin'
		})
	);
	onTestFinished(() => authStore.clear());
}

function fakeProfile() {
	const waits = () => new Promise<never>(() => {});
	return fakeApi({
		'GET /api/v3/me': {
			id: 'x',
			username: 'robin',
			username_display: 'robin',
			display_name: 'Robin',
			email: null,
			avatar_url: null,
			role: 'user',
			providers: ['local'],
			created_at: 0,
			library_mode: 'whole',
			adds_need_approval: false
		},
		'GET /api/v3/auth/providers': waits,
		'GET /api/v3/auth/sessions': waits,
		'GET /api/v3/me/year-in-review/{year}': waits
	});
}

it("finds a member only Profile's rows, with no admin read and no Settings words", async () => {
	signIn('user');
	testPage.url = new URL('http://localhost/profile#account');
	const api = fakeProfile();
	await renderWithQuery(ProfilePage, {});

	await page.getByRole('searchbox', { name: 'Search settings' }).fill('password');
	// Whatever the search starts loading has loaded before anything is checked.
	await vi.dynamicImportSettled();
	const result = page.getByRole('link', { name: /^Password/ });
	await expect.element(result).toHaveAttribute('href', '/profile#password');
	await expect.element(result).toHaveTextContent('Profile / Account');
	await expect.element(page.getByText(/Settings \//)).not.toBeInTheDocument();

	expect(loads.settingsWords).toBe(0);
	const admin = api
		.calls()
		.map((call) => call.url.pathname)
		.filter((path) => path.startsWith('/api/v3/settings') || path.startsWith('/api/v3/admin'));
	expect(admin).toEqual([]);
});

it("finds an admin Settings' rows too, saying which area each is in", async () => {
	signIn('admin');
	testPage.url = new URL('http://localhost/profile#account');
	fakeProfile();
	await renderWithQuery(ProfilePage, {});

	await page.getByRole('searchbox', { name: 'Search settings' }).fill('password');
	await vi.dynamicImportSettled();
	expect(loads.settingsWords).toBe(1);
	await expect
		.element(page.getByRole('link', { name: /Minimum password length/ }))
		.toHaveAttribute('href', '/settings?tab=sign-in#passwords');
	await expect
		.element(page.getByRole('link', { name: /^Password Profile/ }))
		.toHaveAttribute('href', '/profile#password');
});
