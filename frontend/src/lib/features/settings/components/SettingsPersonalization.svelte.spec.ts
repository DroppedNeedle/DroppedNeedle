import { page } from 'vitest/browser';
import { expect, it } from 'vitest';
import { fakeApi, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import SettingsPersonalization from './SettingsPersonalization.svelte';

type House = RouteData<'GET /api/v3/admin/layouts/{page}'>;
type Usage = RouteData<'GET /api/v3/admin/custom-cards/usage'>;

const usage = (admins: number, members: number, house: number): Usage => ({
	code_spots_admin_homes: admins,
	code_spots_member_homes: members,
	code_spots_house: house,
	house_code_cards: 1,
	house_visual_cards: 0,
	personal_code_cards: 3,
	personal_visual_cards: 0
});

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
		'GET /api/v3/settings/custom-cards': { code_cards_policy: 'admins_only' },
		'GET /api/v3/admin/custom-cards/usage': usage(0, 0, 0),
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
		'GET /api/v3/admin/layouts/{page}': house(3),
		'GET /api/v3/settings/custom-cards': { code_cards_policy: 'admins_only' },
		'GET /api/v3/admin/custom-cards/usage': usage(0, 0, 0)
	});
	await renderWithQuery(SettingsPersonalization, {});

	await expect.element(page.getByRole('link', { name: 'Edit house layout' })).toBeVisible();
	// choosing House default is not enough: the reset waits for the save
	await page.getByText('House default', { exact: true }).click();
	expect(
		page.getByRole('button', { name: 'Reset everyone to the house layout' }).query()
	).toBeNull();
});

it('saves the code card policy on its own SaveBar, saying first what a narrower choice stops', async () => {
	const api = fakeApi({
		'GET /api/v3/settings/personalization': { mode: 'allow' },
		'GET /api/v3/admin/layouts/{page}': house(0),
		'GET /api/v3/settings/custom-cards': { code_cards_policy: 'all_users' },
		'GET /api/v3/admin/custom-cards/usage': usage(2, 1, 1),
		'PUT /api/v3/settings/custom-cards': (request) => request.body as { code_cards_policy: 'off' }
	});
	await renderWithQuery(SettingsPersonalization, {});

	await expect
		.element(page.getByText("2 on admins' Homes · 1 on members' Homes · 1 on the house layout"))
		.toBeVisible();

	await page.getByText('Admins only', { exact: true }).click();
	await expect
		.element(
			page.getByText("Saving stops 1 code card on members' Homes. House cards keep running.")
		)
		.toBeVisible();
	await page.getByText('Off', { exact: true }).click();
	await expect.element(page.getByText('Saving stops 4 code cards, house ones too.')).toBeVisible();

	// the Home layout's draft is dirty too; saving custom cards leaves it alone
	await page.getByText('Force', { exact: true }).click();
	const saves = page.getByRole('button', { name: 'Save', exact: true });
	await saves.nth(1).click();
	await expect.poll(() => api.calls('PUT /api/v3/settings/custom-cards').length).toBe(1);
	expect(api.calls('PUT /api/v3/settings/custom-cards')[0]?.body).toEqual({
		code_cards_policy: 'off'
	});
	await expect.element(saves.nth(0)).toBeEnabled();
	await expect.element(saves.nth(1)).toBeDisabled();
});

it('says no code cards are placed yet when none are', async () => {
	fakeApi({
		'GET /api/v3/settings/personalization': { mode: 'allow' },
		'GET /api/v3/admin/layouts/{page}': house(0),
		'GET /api/v3/settings/custom-cards': { code_cards_policy: 'admins_only' },
		'GET /api/v3/admin/custom-cards/usage': usage(0, 0, 0)
	});
	await renderWithQuery(SettingsPersonalization, {});
	await expect.element(page.getByText('No code cards placed yet.')).toBeVisible();
});
