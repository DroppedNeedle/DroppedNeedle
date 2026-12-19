import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi, beforeEach } from 'vitest';
import { cleanup, render } from 'vitest-browser-svelte';

const mockLocalMutate = vi.fn().mockResolvedValue({
	user: {
		id: 'u1',
		display_name: 'Jane',
		role: 'user',
		email: null,
		avatar_url: null,
		username: 'jane.doe',
		username_display: 'Jane.Doe'
	}
});
const mockJellyfinMutate = vi.fn().mockResolvedValue({
	user: {
		id: 'u2',
		display_name: 'Guest',
		role: 'user',
		email: null,
		avatar_url: null,
		username: 'guest',
		username_display: 'guest'
	}
});
const mockSetUser = vi.fn();
const mockGoto = vi.fn();

vi.mock('$app/navigation', () => ({ goto: (...args: unknown[]) => mockGoto(...args) }));

vi.mock('$lib/api/client', () => ({
	api: { get: vi.fn() }
}));

vi.mock('$lib/stores/authStore.svelte', () => ({
	authStore: { setUser: (...args: unknown[]) => mockSetUser(...args) }
}));

// Two providers so the tab bar renders (it only shows when >1 method is enabled).
vi.mock('$lib/features/auth/queries/AuthProvidersQuery.svelte', () => ({
	getAuthProvidersQuery: () => ({
		data: {
			local: true,
			plex: false,
			jellyfin: true,
			oidc: false,
			oidc_auto_redirect: false,
			min_password_length: 8
		},
		isSuccess: true
	})
}));

vi.mock('$lib/features/auth/queries/AuthMutations.svelte', () => ({
	createLocalLoginMutation: () => ({ mutateAsync: mockLocalMutate, isPending: false }),
	createJellyfinLoginMutation: () => ({ mutateAsync: mockJellyfinMutate, isPending: false }),
	createOidcAuthorizeMutation: () => ({ mutateAsync: vi.fn(), isPending: false })
}));

// The page mints Plex pins through the real flow module; these tests never
// touch the Plex tab, so stub the mutation instead of mounting a QueryClient.
vi.mock('$lib/features/settings/queries/plex.svelte', () => ({
	createPlexStartMutation: () => ({ mutateAsync: vi.fn(), isPending: false }),
	pollPlexFlow: vi.fn()
}));

import Login from './+page.svelte';

beforeEach(() => {
	vi.clearAllMocks();
});

describe('login local tab uses a username field', () => {
	it('keeps the auth-only theme and component styles active', async () => {
		await render(Login);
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
		{
			// Renders a text username input (autocomplete=username), not an email input.
			await render(Login);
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
			await render(Login);
			await expect.element(page.getByRole('button', { name: 'Username' })).toBeInTheDocument();
		}
	});

	it('offers local-account recovery from the password field', async () => {
		await render(Login);
		await expect
			.element(page.getByRole('link', { name: 'Forgot password?' }))
			.toHaveAttribute('href', '/recover-password');
	});

	it('submits the mixed-case username + password to the local login mutation', async () => {
		await render(Login);
		await userEvent.fill(page.getByPlaceholder('Username'), 'Jane.Doe');
		await userEvent.fill(page.getByPlaceholder('Password'), 'a-strong-password');
		await page.getByRole('button', { name: 'Sign in' }).click();
		expect(mockLocalMutate).toHaveBeenCalledWith({
			username: 'Jane.Doe',
			password: 'a-strong-password'
		});
	});
});

describe('login jellyfin tab', () => {
	it('submits an empty password, since Jellyfin users may have none', async () => {
		await render(Login);
		await page.getByRole('button', { name: 'Jellyfin' }).click();
		await userEvent.fill(page.getByPlaceholder('Jellyfin username'), 'guest');
		await page.getByRole('button', { name: 'Sign in with Jellyfin' }).click();
		await expect
			.poll(() => mockJellyfinMutate)
			.toHaveBeenCalledWith({
				username: 'guest',
				password: ''
			});
	});
});
