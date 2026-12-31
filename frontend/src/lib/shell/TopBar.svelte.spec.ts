import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import '../../app.css';
import { themeStore } from '$lib/stores/theme.svelte';
import { fakeApi } from '$lib/test/api';
import { signInAs } from '$lib/test/fixtures';
import { renderWithQuery } from '$lib/test/render';
import TopBar from './TopBar.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

describe('TopBar theme toggle', () => {
	afterEach(() => {
		themeStore.set('dark');
	});

	it('cycles dark to midnight to light and renames itself', async () => {
		const api = fakeApi({
			'GET /api/v3/system/health': { degraded: [] },
			'PUT /api/v3/me/appearance': ({ body }) => ({
				theme: (body as { theme: 'dark' | 'light' | 'midnight' }).theme,
				track_popularity_flames: 'all',
				custom_css: { text: '', enabled: true, saved_at: null },
				sidebar_expanded: false,
				site: { css: '', allow_user_css: true, direct_remote_images: true },
				stored: true
			})
		});
		themeStore.set('dark');
		await renderWithQuery(TopBar, { onsearch: () => {} });

		await page.getByRole('button', { name: 'Switch to midnight theme' }).click();

		expect(document.documentElement.dataset.theme).toBe('midnight');
		await expect
			.poll(() => api.calls('PUT /api/v3/me/appearance').at(-1)?.body)
			.toEqual({ theme: 'midnight' });
		await expect.element(page.getByRole('button', { name: 'Switch to light theme' })).toBeVisible();

		await page.getByRole('button', { name: 'Switch to light theme' }).click();

		expect(document.documentElement.dataset.theme).toBe('light');
		await expect.element(page.getByRole('button', { name: 'Switch to dark theme' })).toBeVisible();
	});

	it('keeps the wide wordmark at 390px with active health and no Jam', async () => {
		const { innerWidth, innerHeight } = window;
		onTestFinished(() => page.viewport(innerWidth, innerHeight));
		await page.viewport(390, 844);
		signInAs('admin', { id: 'admin-topbar-390' });
		fakeApi({
			'GET /api/v3/system/health': { degraded: [] },
			'GET /api/v3/admin/problems': {
				checked_at: 1_000,
				problems: [
					{
						kind: 'audio_health_attention',
						severity: 'warning',
						subject: null,
						count: 16,
						since_at: null,
						accept_folder: null,
						stale: false
					}
				]
			}
		});
		await renderWithQuery(TopBar, { onsearch: () => {} });
		await expect.element(page.getByRole('button', { name: '1 to look at' })).toBeVisible();

		const home = page.getByRole('link', { name: 'Home' });
		await expect.poll(() => home.element().children.length).toBe(2);
		const logos = Array.from(home.element().children) as HTMLElement[];
		await expect.poll(() => getComputedStyle(logos[0]!).display).not.toBe('none');
		await expect.poll(() => getComputedStyle(logos[1]!).display).toBe('none');
		const wide = logos[0]!.getBoundingClientRect();
		expect(wide.width).toBeGreaterThan(wide.height);
		expect(logos[1]!.getBoundingClientRect().width).toBe(0);
		await expect.poll(() => document.documentElement.scrollWidth <= window.innerWidth).toBe(true);
	});
});
