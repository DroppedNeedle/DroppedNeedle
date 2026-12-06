import { page } from 'vitest/browser';
import { expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import SettingsPersonalization from './SettingsPersonalization.svelte';

type House = RouteData<'GET /api/v3/admin/layouts/{page}'>;

const house = (overrides: number): House => ({
	page: 'home',
	mode: 'house_default',
	code_cards_policy: 'admins_only',
	can_author_code_cards: true,
	csp_enforced: true,
	is_customized: true,
	personal_override_count: overrides,
	revision: 2,
	updated_at: null,
	builtins: [],
	document: {
		version: 1,
		show_year_in_review: true,
		hidden: [],
		items: [
			{
				kind: 'builtin',
				id: 'bi_your_music_card',
				widget: 'your_music_card',
				width: 'full',
				rows: null,
				available: true,
				unavailable_reason: null
			}
		]
	}
});

it('resets everyone only under a saved House default, after saying how many', async () => {
	const api = fakeApi({
		'GET /api/v3/settings/personalization': { mode: 'house_default' },
		'GET /api/v3/admin/layouts/{page}': house(3),
		'POST /api/v3/admin/layouts/{page}/reset-all': { page: 'home', cleared_users: 3 }
	});
	await renderWithQuery(SettingsPersonalization, {});

	await expect.element(page.getByText('1 widget · 0 custom')).toBeVisible();
	await page.getByRole('button', { name: 'Reset everyone to the house layout' }).click();
	await expect
		.element(page.getByText('3 people who arranged their own Home get the house layout instead.'))
		.toBeVisible();
	await page.getByRole('button', { name: 'Reset everyone', exact: true }).click();
	await expect.poll(() => api.calls('POST /api/v3/admin/layouts/{page}/reset-all').length).toBe(1);
});

it('offers no reset while the saved mode is not House default', async () => {
	fakeApi({
		'GET /api/v3/settings/personalization': { mode: 'allow' },
		'GET /api/v3/admin/layouts/{page}': house(3)
	});
	await renderWithQuery(SettingsPersonalization, {});

	await expect.element(page.getByRole('link', { name: 'Edit house layout' })).toBeVisible();
	// choosing House default is not enough: the reset waits for the save
	await page.getByText('House default', { exact: true }).click();
	expect(
		page.getByRole('button', { name: 'Reset everyone to the house layout' }).query()
	).toBeNull();
});
