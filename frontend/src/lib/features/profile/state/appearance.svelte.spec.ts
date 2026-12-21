// A person's theme and custom CSS live on their account. Their sheet applies
// while they are signed in, leaves at sign-out and never reaches the next
// person on the browser. A sheet that could fetch anything is refused and
// not applied. What a browser kept before moves to the account once, and a
// refused sheet stays behind while the theme still moves.
import { flushSync } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';
import { api as apiClient } from '$lib/api/client';
import type { components } from '$lib/api/v3/openapi';
import { AppearanceQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore, type AuthUser } from '$lib/stores/authStore.svelte';
import { MAX_CUSTOM_CSS } from '$lib/stores/customCss.svelte';
import { sidebarStore } from '$lib/stores/sidebar.svelte';
import { themeStore } from '$lib/stores/theme.svelte';
import { toastStore } from '$lib/stores/toast';
import { directRemoteImages } from './appearance.svelte';
import AppearanceTestHarness from './AppearanceTestHarness.svelte';
import { apiError, fakeApi, type FakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { clearUserSessionState } from '$lib/utils/userSessionCleanup';

type MyAppearance = components['schemas']['MyAppearance'];
type AppearanceUpdate = components['schemas']['AppearanceUpdate'];

function user(id: string): AuthUser {
	return {
		id,
		display_name: id,
		role: 'user',
		email: null,
		avatar_url: null,
		username: null,
		username_display: null,
		providers: []
	};
}

function token(name: string): string {
	return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}

// The owner tag the browser keeps for an account, made here with Web Crypto.
async function tagOf(id: string): Promise<string> {
	const digest = await crypto.subtle.digest(
		'SHA-256',
		new TextEncoder().encode(`droppedneedle theme owner:${id}`)
	);
	return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, '0')).join('');
}

function signIn(id: string): void {
	authStore.setUser(user(id));
	flushSync();
}

let site = { css: '', allow_user_css: true, direct_remote_images: true };
let accounts: Map<string, MyAppearance>;
let api: FakeApi;

function account(id: string): MyAppearance {
	return (
		accounts.get(id) ?? {
			theme: null,
			track_popularity_flames: 'all',
			custom_css: { text: '', enabled: true, saved_at: null },
			sidebar_expanded: false,
			site,
			stored: false
		}
	);
}

function write(id: string, update: AppearanceUpdate): MyAppearance {
	const now = account(id);
	const next: MyAppearance = {
		theme: update.theme ?? now.theme,
		track_popularity_flames: update.track_popularity_flames ?? now.track_popularity_flames,
		custom_css: {
			text: update.custom_css?.text ?? now.custom_css.text,
			enabled: update.custom_css?.enabled ?? now.custom_css.enabled,
			saved_at: 1
		},
		sidebar_expanded: update.sidebar_expanded ?? now.sidebar_expanded,
		site,
		stored: true
	};
	accounts.set(id, next);
	return next;
}

function serve(): FakeApi {
	return fakeApi({
		'GET /api/v3/me/appearance': () => ({ ...account(authStore.user?.id ?? ''), site }),
		'GET /api/v3/me/appearance/css-themes': () => [],
		'PUT /api/v3/me/appearance': ({ body }) => write(authStore.user?.id ?? '', body as never),
		'POST /api/v3/me/appearance/import': ({ body }) => {
			const id = authStore.user?.id ?? '';
			if (accounts.has(id)) return { ...account(id), imported: false };
			return { ...write(id, body as AppearanceUpdate), imported: true };
		}
	});
}

async function mount(): Promise<void> {
	await renderWithQuery(AppearanceTestHarness, {}, { client: queryClient });
}

function editor() {
	return page.getByRole('textbox', { name: 'CSS rules' });
}

async function save(css: string): Promise<void> {
	await editor().fill(css);
	await page.getByRole('button', { name: 'Save', exact: true }).click();
}

beforeEach(() => {
	localStorage.clear();
	sidebarStore.show(false);
	site = { css: '', allow_user_css: true, direct_remote_images: true };
	accounts = new Map();
	api = serve();
});

afterEach(async () => {
	await clearUserSessionState();
	flushSync();
});

describe('account appearance', () => {
	it("applies one user's sheet and takes it off at sign-out", async () => {
		signIn('user-a');
		await mount();

		await save(':root { --dn-spec-a: 1px; }');
		await expect.poll(() => token('--dn-spec-a')).toBe('1px');
		expect(api.calls('PUT /api/v3/me/appearance')[0]?.body).toEqual({
			custom_css: { text: ':root { --dn-spec-a: 1px; }' }
		});

		// A clean-up that keeps the signed-in user leaves the sheet on.
		await clearUserSessionState({ clearAuth: false, clearLastUserId: false });
		flushSync();
		expect(token('--dn-spec-a')).toBe('1px');

		await clearUserSessionState();
		flushSync();
		expect(token('--dn-spec-a')).toBe('');

		signIn('user-b');
		await expect.element(page.getByText(`0 / ${MAX_CUSTOM_CSS.toLocaleString()}`)).toBeVisible();
		expect(token('--dn-spec-a')).toBe('');

		signIn('user-a');
		await expect.poll(() => token('--dn-spec-a')).toBe('1px');
	});

	it('refuses a sheet that could fetch and applies none of it', async () => {
		signIn('user-a');
		await mount();

		await editor().fill(
			':root { --dn-spec-b: 1px; } body { background: url(https://x.test/a.png); }'
		);
		await expect.element(page.getByText('Not allowed: url().')).toBeVisible();
		await editor().fill(':root { --dn-spec-b: 1px; --x: u\\72l(https://x.test/b.png); }');
		await expect.element(page.getByText(/Not allowed: backslashes/)).toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Save', exact: true })).toBeDisabled();
		expect(token('--dn-spec-b')).toBe('');
		expect(api.calls('PUT /api/v3/me/appearance')).toEqual([]);
	});

	it('does not apply a refused sheet the account holds', async () => {
		write('user-c', {
			custom_css: {
				text: ':root { --dn-spec-c: 1px; } body { background: image-set("https://x.test/c.png" 1x); }'
			}
		});
		signIn('user-c');
		await mount();

		await expect.element(page.getByText('Not allowed: image-set().')).toBeVisible();
		expect(token('--dn-spec-c')).toBe('');
	});

	it('saves a chosen theme to the account and shows the account’s', async () => {
		write('user-t', { theme: 'light' });
		signIn('user-t');
		await mount();

		await expect.poll(() => themeStore.preference).toBe('light');
		expect(localStorage.getItem('droppedneedle_theme')).toBe('light');

		await page.getByText('Midnight', { exact: true }).click();
		expect(themeStore.preference).toBe('midnight');
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance').at(-1)?.body)
			.toEqual({
				theme: 'midnight'
			});
	});

	it("moves this browser's theme and CSS to the account once", async () => {
		localStorage.setItem('droppedneedle_custom_css:user-d', ':root { --dn-spec-d: 1px; }');
		localStorage.setItem('droppedneedle_custom_css:user-d2', ':root { --dn-spec-x: 1px; }');
		localStorage.setItem('droppedneedle_theme', 'light');
		signIn('user-d');
		await mount();

		await expect.poll(() => token('--dn-spec-d')).toBe('1px');
		expect(api.calls('POST /api/v3/me/appearance/import').map((call) => call.body)).toEqual([
			{ theme: 'light', custom_css: { text: ':root { --dn-spec-d: 1px; }' } }
		]);
		await expect.poll(() => localStorage.getItem('droppedneedle_custom_css:user-d')).toBeNull();
		expect(localStorage.getItem('droppedneedle_custom_css:user-d2')).not.toBeNull();
		expect(localStorage.getItem('droppedneedle_theme')).toBe('light');
		await expect
			.poll(() => localStorage.getItem('droppedneedle_theme_owner'))
			.toBe(await tagOf('user-d'));
	});

	it('keeps a refused sheet in this browser and still moves the theme', async () => {
		api.use({
			'POST /api/v3/me/appearance/import': ({ body }) => {
				const update = body as AppearanceUpdate;
				if (update.custom_css) {
					return apiError(400, 'CUSTOM_CSS_REFUSED', 'Refused', {
						problems: [{ what: 'function:url', line: 1 }]
					});
				}
				return { ...write('user-e', update), imported: true };
			}
		});
		localStorage.setItem('droppedneedle_custom_css:user-e', 'a { b: url(x); }');
		localStorage.setItem('droppedneedle_theme', 'midnight');
		signIn('user-e');
		await mount();

		await expect.poll(() => api.calls('POST /api/v3/me/appearance/import').length).toBe(2);
		expect(api.calls('POST /api/v3/me/appearance/import')[1]?.body).toEqual({
			theme: 'midnight'
		});
		await expect.poll(() => accounts.get('user-e')?.theme).toBe('midnight');
		expect(localStorage.getItem('droppedneedle_custom_css:user-e')).toBe('a { b: url(x); }');
	});

	it("does not move another account's theme to this one or show it", async () => {
		localStorage.setItem('droppedneedle_theme', 'light');
		localStorage.setItem('droppedneedle_theme_owner', await tagOf('user-f0'));
		themeStore.set('light');
		signIn('user-f');
		await mount();

		await expect.poll(() => themeStore.preference).toBe('dark');
		expect(document.documentElement.dataset.theme).toBe('dark');

		// The default replaces the copy and is claimed for this account, once the account answers.
		const tagF = await tagOf('user-f');
		await expect.poll(() => localStorage.getItem('droppedneedle_theme_owner')).toBe(tagF);
		expect(localStorage.getItem('droppedneedle_theme')).toBe('dark');
		expect(api.calls('POST /api/v3/me/appearance/import')).toEqual([]);
		expect(api.calls('PUT /api/v3/me/appearance')).toEqual([]);
	});

	it("still moves this browser's theme to the account that owns it", async () => {
		localStorage.setItem('droppedneedle_theme', 'midnight');
		localStorage.setItem('droppedneedle_theme_owner', await tagOf('user-g'));
		signIn('user-g');
		await mount();

		await expect.poll(() => accounts.get('user-g')?.theme).toBe('midnight');
		expect(api.calls('POST /api/v3/me/appearance/import').map((call) => call.body)).toEqual([
			{ theme: 'midnight' }
		]);
		await expect.poll(() => themeStore.preference).toBe('midnight');
		expect(localStorage.getItem('droppedneedle_theme_owner')).toBe(await tagOf('user-g'));
		expect(JSON.stringify({ ...localStorage })).not.toContain('user-g');
	});

	it('gives an unclaimed theme to the first account that signs in, not the next', async () => {
		write('user-h', { custom_css: { text: ':root { --dn-spec-h: 1px; }' } });
		localStorage.setItem('droppedneedle_theme', 'light');
		signIn('user-h');
		await mount();
		await expect.poll(() => token('--dn-spec-h')).toBe('1px');
		await expect
			.poll(() => localStorage.getItem('droppedneedle_theme_owner'))
			.toBe(await tagOf('user-h'));

		signIn('user-i');
		await expect.poll(() => themeStore.preference).toBe('dark');
		expect(api.calls('POST /api/v3/me/appearance/import')).toEqual([]);
	});

	it("shows the default at once for another account's copy, then claims that copy", async () => {
		themeStore.set('light');
		localStorage.setItem('droppedneedle_theme_owner', await tagOf('user-l0'));
		const tagL = await tagOf('user-l');

		// The account's answer is held back, so the check before it is what shows.
		let release!: () => void;
		const answered = new Promise<void>((resolve) => {
			release = () => resolve();
		});
		api.use({
			'GET /api/v3/me/appearance': async () => {
				await answered;
				return account('user-l');
			}
		});
		await mount();
		signIn('user-l');

		await expect.poll(() => themeStore.preference).toBe('dark');
		expect(document.documentElement.dataset.theme).toBe('dark');
		expect(localStorage.getItem('droppedneedle_theme')).toBe('light');

		release();
		await expect.poll(() => localStorage.getItem('droppedneedle_theme_owner')).toBe(tagL);
		expect(localStorage.getItem('droppedneedle_theme')).toBe('dark');
		expect(api.calls('PUT /api/v3/me/appearance')).toEqual([]);
		expect(api.calls('POST /api/v3/me/appearance/import')).toEqual([]);
	});

	it('sends theme saves one at a time, and the newest choice is the one stored', async () => {
		write('user-m', { theme: 'light' });
		signIn('user-m');
		await mount();
		await expect.poll(() => themeStore.preference).toBe('light');

		// The first save is held open while two more choices are made.
		let release!: () => void;
		const held = new Promise<void>((resolve) => {
			release = () => resolve();
		});
		let sent = 0;
		api.use({
			'PUT /api/v3/me/appearance': async ({ body }) => {
				sent++;
				if (sent === 1) await held;
				return write('user-m', body as AppearanceUpdate);
			}
		});

		const newestTheme = () =>
			queryClient.getQueryData<MyAppearance>(AppearanceQueryKeyFactory.mine('user-m'))?.theme;
		const shown: string[] = [];
		const watch = new MutationObserver(() => {
			shown.push(document.documentElement.dataset.theme ?? '');
		});

		try {
			await page.getByText('Midnight', { exact: true }).click();
			await page.getByText('Light', { exact: true }).click();
			await expect.poll(() => api.calls('PUT /api/v3/me/appearance').length).toBeGreaterThan(0);
			expect(api.calls('PUT /api/v3/me/appearance')).toHaveLength(1);

			// From the newest choice on, every theme the page shows must be that choice.
			watch.observe(document.documentElement, {
				attributes: true,
				attributeFilter: ['data-theme']
			});
			await page.getByText('Dark', { exact: true }).click();
			expect(themeStore.preference).toBe('dark');
			release();
			await expect.poll(() => api.calls('PUT /api/v3/me/appearance').length).toBe(2);
			await expect.poll(newestTheme).toBe('dark');
			expect(shown).toContain('dark');
			expect(shown.every((theme) => theme === 'dark')).toBe(true);
			expect(api.calls('PUT /api/v3/me/appearance').map((call) => call.body)).toEqual([
				{ theme: 'midnight' },
				{ theme: 'dark' }
			]);
		} finally {
			watch.disconnect();
			release();
		}
	});

	it('shows one error for a theme save that fails, and keeps the choice on screen', async () => {
		write('user-n', { theme: 'light' });
		signIn('user-n');
		await mount();
		await expect.poll(() => themeStore.preference).toBe('light');
		api.use({ 'PUT /api/v3/me/appearance': () => apiError(500, 'INTERNAL_ERROR', 'Failed') });
		toastStore.hide();

		const errors: string[] = [];
		const stop = toastStore.subscribe((toast) => {
			if (toast?.type === 'error') errors.push(toast.message);
		});
		const put = vi.spyOn(apiClient.v3, 'PUT');
		try {
			await page.getByText('Midnight', { exact: true }).click();
			await expect.poll(() => errors).toEqual(['Theme not saved to your account.']);
			expect(themeStore.preference).toBe('midnight');
			expect(document.documentElement.dataset.theme).toBe('midnight');
			// The save has a deadline, so a request that never answers fails too.
			expect(put.mock.calls[0]?.[2]).toEqual({ timeoutMs: 15_000 });
		} finally {
			put.mockRestore();
			stop();
		}
	});

	it('keeps the chosen theme when an answer from before a failed save arrives', async () => {
		write('user-q', { theme: 'light' });
		signIn('user-q');
		await mount();
		await expect.poll(() => themeStore.preference).toBe('light');

		// A refetch is still on its way when the save starts. Its answer is the
		// account's theme from before the save, and it is held until the save fails.
		const beforeSave = account('user-q');
		let release!: () => void;
		const held = new Promise<void>((resolve) => {
			release = () => resolve();
		});
		let refetches = 0;
		let saves = 0;
		api.use({
			'GET /api/v3/me/appearance': async () => {
				refetches++;
				if (refetches === 1) {
					await held;
					return beforeSave;
				}
				return account('user-q');
			},
			'PUT /api/v3/me/appearance': ({ body }) => {
				saves++;
				if (saves === 1) return apiError(500, 'INTERNAL_ERROR', 'Failed');
				return write('user-q', body as AppearanceUpdate);
			}
		});

		// An error left by the test before this one must not count as this save's.
		toastStore.hide();
		const shown: string[] = [];
		const watch = new MutationObserver(() => {
			shown.push(document.documentElement.dataset.theme ?? '');
		});
		const errors: string[] = [];
		const stop = toastStore.subscribe((toast) => {
			if (toast?.type === 'error') errors.push(toast.message);
		});
		try {
			const fetches = api.calls('GET /api/v3/me/appearance').length;
			void queryClient.refetchQueries({
				queryKey: AppearanceQueryKeyFactory.mine('user-q'),
				exact: true
			});
			await expect.poll(() => api.calls('GET /api/v3/me/appearance').length).toBe(fetches + 1);

			await page.getByText('Midnight', { exact: true }).click();
			await expect.poll(() => errors).toEqual(['Theme not saved to your account.']);
			expect(themeStore.preference).toBe('midnight');

			// From here on the screen is watched. The answer from before the save lands
			// now, and a later save goes through.
			watch.observe(document.documentElement, {
				attributes: true,
				attributeFilter: ['data-theme']
			});
			release();
			await page.getByText('Dark', { exact: true }).click();
			await expect
				.poll(
					() =>
						queryClient.getQueryData<MyAppearance>(AppearanceQueryKeyFactory.mine('user-q'))?.theme
				)
				.toBe('dark');
			expect(shown).not.toContain('light');
			expect(themeStore.preference).toBe('dark');
		} finally {
			watch.disconnect();
			stop();
			release();
		}
	});

	it("moves the browser's sheet when a theme save creates the account's row first", async () => {
		const sheet = ':root { --dn-move-a: 1px; }';
		localStorage.setItem('droppedneedle_custom_css:user-r', sheet);
		// The click must change the choice, so start from another theme.
		themeStore.show('dark');
		// The first answer is held, and the save cancels it, so the row exists before any answer lands.
		const firstAnswer = account('user-r');
		let release!: () => void;
		const held = new Promise<void>((resolve) => {
			release = () => resolve();
		});
		let answers = 0;
		api.use({
			'GET /api/v3/me/appearance': async () => {
				answers++;
				if (answers === 1) {
					await held;
					return firstAnswer;
				}
				return account('user-r');
			}
		});

		try {
			signIn('user-r');
			await mount();
			await page.getByText('Midnight', { exact: true }).click();

			await expect.poll(() => localStorage.getItem('droppedneedle_custom_css:user-r')).toBeNull();
			expect(accounts.get('user-r')?.custom_css.text).toBe(sheet);
			await expect.poll(() => token('--dn-move-a')).toBe('1px');
			expect(api.calls('PUT /api/v3/me/appearance').map((call) => call.body)).toEqual([
				{ theme: 'midnight' },
				{ custom_css: { text: sheet } }
			]);
			expect(api.calls('POST /api/v3/me/appearance/import')).toEqual([]);
		} finally {
			release();
		}
	});

	it("keeps an account's own sheet, drops the browser's copy and uploads nothing", async () => {
		const own = ':root { --dn-own: 2px; }';
		write('user-s', { custom_css: { text: own } });
		localStorage.setItem('droppedneedle_custom_css:user-s', ':root { --dn-browser: 1px; }');
		signIn('user-s');
		await mount();

		await expect.poll(() => localStorage.getItem('droppedneedle_custom_css:user-s')).toBeNull();
		await expect.poll(() => token('--dn-own')).toBe('2px');
		expect(accounts.get('user-s')?.custom_css.text).toBe(own);
		expect(api.calls('PUT /api/v3/me/appearance')).toEqual([]);
		expect(api.calls('POST /api/v3/me/appearance/import')).toEqual([]);
	});

	it("moves the browser's sheet by PUT when the import finds a row a theme save made", async () => {
		const sheet = ':root { --dn-race-c: 1px; }';
		localStorage.setItem('droppedneedle_custom_css:user-c', sheet);
		// The click must change the choice, so start from another theme.
		themeStore.show('dark');
		// The import is answered only after the theme save has created the row, so it finds one.
		let release!: () => void;
		const held = new Promise<void>((resolve) => {
			release = () => resolve();
		});
		api.use({
			'POST /api/v3/me/appearance/import': async ({ body }) => {
				await held;
				const id = authStore.user?.id ?? '';
				if (accounts.has(id)) return { ...account(id), imported: false };
				return { ...write(id, body as AppearanceUpdate), imported: true };
			}
		});

		try {
			signIn('user-c');
			await mount();
			await expect.poll(() => api.calls('POST /api/v3/me/appearance/import').length).toBe(1);
			await page.getByText('Midnight', { exact: true }).click();
			await expect.poll(() => accounts.has('user-c')).toBe(true);
			release();

			await expect.poll(() => localStorage.getItem('droppedneedle_custom_css:user-c')).toBeNull();
			expect(accounts.get('user-c')?.custom_css.text).toBe(sheet);
			expect(api.calls('PUT /api/v3/me/appearance').map((call) => call.body)).toEqual([
				{ theme: 'midnight' },
				{ custom_css: { text: sheet } }
			]);
		} finally {
			release();
		}
	});

	it('loads sidebar state from the account and saves toggles with an owner tag', async () => {
		write('user-sb1', { sidebar_expanded: true });
		signIn('user-sb1');
		await mount();

		await expect.poll(() => sidebarStore.expanded).toBe(true);
		expect(localStorage.getItem('droppedneedle_sidebar_expanded')).toBe('true');
		expect(localStorage.getItem('droppedneedle_sidebar_owner')).toBe(await tagOf('user-sb1'));
		expect(JSON.stringify({ ...localStorage })).not.toContain('user-sb1');

		await page.getByRole('checkbox', { name: 'Collapse sidebar' }).click();
		expect(sidebarStore.expanded).toBe(false);
		expect(localStorage.getItem('droppedneedle_sidebar_expanded')).toBe('false');
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance').at(-1)?.body)
			.toEqual({ sidebar_expanded: false });

		await page.getByRole('checkbox', { name: 'Expand sidebar' }).click();
		expect(sidebarStore.expanded).toBe(true);
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance').at(-1)?.body)
			.toEqual({ sidebar_expanded: true });

		// Sign-out clears the reactive state and browser copy.
		await clearUserSessionState();
		flushSync();
		expect(sidebarStore.expanded).toBe(false);
		expect(localStorage.getItem('droppedneedle_sidebar_expanded')).toBeNull();
		expect(localStorage.getItem('droppedneedle_sidebar_owner')).toBeNull();
	});

	it('skips a redundant PUT when toggled back to the in-flight sidebar state', async () => {
		write('user-sb-drop', { sidebar_expanded: false });
		signIn('user-sb-drop');
		await mount();
		await expect.poll(() => sidebarStore.expanded).toBe(false);

		let release!: () => void;
		const held = new Promise<void>((resolve) => {
			release = () => resolve();
		});
		let sent = 0;
		api.use({
			'PUT /api/v3/me/appearance': async ({ body }) => {
				sent++;
				if (sent === 1) await held;
				return write('user-sb-drop', body as AppearanceUpdate);
			}
		});

		try {
			await page.getByRole('checkbox', { name: 'Expand sidebar' }).click();
			await expect.poll(() => api.calls('PUT /api/v3/me/appearance').length).toBe(1);

			// Toggle off and back on while `{ sidebar_expanded: true }` is still in flight.
			await page.getByRole('checkbox', { name: 'Collapse sidebar' }).click();
			await page.getByRole('checkbox', { name: 'Expand sidebar' }).click();
			expect(sidebarStore.expanded).toBe(true);

			release();
			await expect
				.poll(
					() =>
						queryClient.getQueryData<MyAppearance>(AppearanceQueryKeyFactory.mine('user-sb-drop'))
							?.sidebar_expanded
				)
				.toBe(true);
			expect(api.calls('PUT /api/v3/me/appearance').map((call) => call.body)).toEqual([
				{ sidebar_expanded: true }
			]);
		} finally {
			release();
		}
	});

	it('shows an error toast when saving sidebar state fails and keeps the choice on screen', async () => {
		write('user-sb-err', { sidebar_expanded: false });
		signIn('user-sb-err');
		await mount();
		await expect.poll(() => sidebarStore.expanded).toBe(false);
		api.use({ 'PUT /api/v3/me/appearance': () => apiError(500, 'INTERNAL_ERROR', 'Failed') });
		toastStore.hide();

		const errors: string[] = [];
		const stop = toastStore.subscribe((toast) => {
			if (toast?.type === 'error') errors.push(toast.message);
		});
		try {
			await page.getByRole('checkbox', { name: 'Expand sidebar' }).click();
			await expect.poll(() => errors).toEqual(['Sidebar state not saved to your account.']);
			expect(sidebarStore.expanded).toBe(true);
		} finally {
			stop();
		}
	});

	it('coalesces rapid sidebar clicks and serializes theme and sidebar saves together', async () => {
		write('user-sb2', { theme: 'light', sidebar_expanded: false });
		signIn('user-sb2');
		await mount();
		await expect.poll(() => themeStore.preference).toBe('light');
		await expect.poll(() => sidebarStore.expanded).toBe(false);

		let release!: () => void;
		const held = new Promise<void>((resolve) => {
			release = () => resolve();
		});
		let sent = 0;
		api.use({
			'PUT /api/v3/me/appearance': async ({ body }) => {
				sent++;
				if (sent === 1) await held;
				return write('user-sb2', body as AppearanceUpdate);
			}
		});

		try {
			// First click starts the in-flight PUT for theme; while it is held,
			// rapid sidebar toggles + another theme click coalesce into one queued PUT.
			await page.getByText('Midnight', { exact: true }).click();
			await expect.poll(() => api.calls('PUT /api/v3/me/appearance').length).toBe(1);

			await page.getByRole('checkbox', { name: 'Expand sidebar' }).click();
			await page.getByRole('checkbox', { name: 'Collapse sidebar' }).click();
			await page.getByRole('checkbox', { name: 'Expand sidebar' }).click();
			await page.getByText('Dark', { exact: true }).click();
			expect(api.calls('PUT /api/v3/me/appearance')).toHaveLength(1);
			expect(sidebarStore.expanded).toBe(true);
			expect(themeStore.preference).toBe('dark');

			release();
			await expect.poll(() => api.calls('PUT /api/v3/me/appearance').length).toBe(2);
			expect(api.calls('PUT /api/v3/me/appearance').map((call) => call.body)).toEqual([
				{ theme: 'midnight' },
				{ sidebar_expanded: true, theme: 'dark' }
			]);
			await expect
				.poll(() =>
					queryClient.getQueryData<MyAppearance>(AppearanceQueryKeyFactory.mine('user-sb2'))
				)
				.toMatchObject({ theme: 'dark', sidebar_expanded: true });
			expect(sidebarStore.expanded).toBe(true);
			expect(themeStore.preference).toBe('dark');
		} finally {
			release();
		}
	});

	it('does not let an in-flight GET overwrite a pending sidebar toggle', async () => {
		write('user-sb3', { sidebar_expanded: false });
		signIn('user-sb3');
		await mount();
		await expect.poll(() => sidebarStore.expanded).toBe(false);

		const staleAnswer = account('user-sb3');
		let releaseGet!: () => void;
		const heldGet = new Promise<void>((resolve) => {
			releaseGet = () => resolve();
		});
		let releasePut!: () => void;
		const heldPut = new Promise<void>((resolve) => {
			releasePut = () => resolve();
		});
		let gets = 0;
		api.use({
			'GET /api/v3/me/appearance': async () => {
				gets++;
				if (gets === 1) {
					await heldGet;
					return staleAnswer;
				}
				return account('user-sb3');
			},
			'PUT /api/v3/me/appearance': async ({ body }) => {
				await heldPut;
				return write('user-sb3', body as AppearanceUpdate);
			}
		});

		try {
			const before = api.calls('GET /api/v3/me/appearance').length;
			void queryClient.refetchQueries({
				queryKey: AppearanceQueryKeyFactory.mine('user-sb3'),
				exact: true
			});
			await expect.poll(() => api.calls('GET /api/v3/me/appearance').length).toBe(before + 1);

			await page.getByRole('checkbox', { name: 'Expand sidebar' }).click();
			expect(sidebarStore.expanded).toBe(true);

			// Stale GET finishes while the PUT is still in flight: sidebar stays expanded.
			releaseGet();
			await Promise.resolve();
			expect(sidebarStore.expanded).toBe(true);

			releasePut();
			await expect
				.poll(
					() =>
						queryClient.getQueryData<MyAppearance>(AppearanceQueryKeyFactory.mine('user-sb3'))
							?.sidebar_expanded
				)
				.toBe(true);
			expect(sidebarStore.expanded).toBe(true);
		} finally {
			releaseGet();
			releasePut();
		}
	});

	it('does not leak another account’s expanded sidebar before or after the account answers', async () => {
		sidebarStore.set(true);
		localStorage.setItem('droppedneedle_sidebar_owner', await tagOf('user-sb-old'));
		const tagNew = await tagOf('user-sb-new');

		let release!: () => void;
		const held = new Promise<void>((resolve) => {
			release = () => resolve();
		});
		api.use({
			'GET /api/v3/me/appearance': async () => {
				await held;
				return account('user-sb-new');
			}
		});

		try {
			await mount();
			signIn('user-sb-new');

			// Immediately collapses on screen before the account answers, without touching the old copy yet.
			await expect.poll(() => sidebarStore.expanded).toBe(false);
			expect(localStorage.getItem('droppedneedle_sidebar_expanded')).toBe('true');

			// Once the account answers, the browser copy is updated and claimed for the new account.
			release();
			await expect.poll(() => localStorage.getItem('droppedneedle_sidebar_owner')).toBe(tagNew);
			expect(localStorage.getItem('droppedneedle_sidebar_expanded')).toBe('false');
			expect(sidebarStore.expanded).toBe(false);
		} finally {
			release();
		}
	});

	it('waits for the account before outside images, and keeps them here when it cannot be read', async () => {
		let release!: () => void;
		const held = new Promise<void>((resolve) => (release = resolve));
		api.use({
			'GET /api/v3/me/appearance': async () => {
				await held;
				return apiError(403, 'FORBIDDEN', 'No.');
			}
		});
		signIn('user-img');
		await mount();
		expect(directRemoteImages.current).toBe(null);
		release();
		await expect.poll(() => directRemoteImages.current).toBe(false);

		api.use({ 'GET /api/v3/me/appearance': () => account('user-img') });
		await queryClient.refetchQueries({ queryKey: AppearanceQueryKeyFactory.mine('user-img') });
		await expect.poll(() => directRemoteImages.current).toBe(true);
	});
});
