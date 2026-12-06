import { page } from 'vitest/browser';
import { expect, it } from 'vitest';
import { fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import type { CardFeedAdminView } from '$lib/features/settings/queries/cardFeeds.svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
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

// nothing offered to cards and no feeds set up, where a test is not about them
const NO_SOURCES: FakeRoutes = {
	'GET /api/v3/plugins/card-routes': { routes: [] },
	'GET /api/v3/admin/card-feeds': { feeds: [] }
};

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
		...NO_SOURCES,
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
		'GET /api/v3/admin/custom-cards/usage': usage(0, 0, 0),
		...NO_SOURCES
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
		...NO_SOURCES,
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
		'GET /api/v3/admin/custom-cards/usage': usage(0, 0, 0),
		...NO_SOURCES
	});
	await renderWithQuery(SettingsPersonalization, {});
	await expect.element(page.getByText('No code cards placed yet.')).toBeVisible();
});

const ampPower = {
	key: 'home-assistant:POST:amp/power',
	plugin: 'home-assistant',
	display_name: 'Home Assistant',
	method: 'POST' as const,
	path: 'amp/power',
	description: 'Turns the amp on and off.',
	auth: 'user' as const,
	rate_limit_per_minute: 30,
	allowed: false
};

function feed(slug: string, extra: Partial<CardFeedAdminView> = {}): CardFeedAdminView {
	return {
		slug,
		url: 'http://192.168.1.20:8123/api/states/amp',
		format: 'json',
		description: 'Amp state.',
		cache_ttl_seconds: 300,
		allow_lan: true,
		allow_members: false,
		has_secret_header: true,
		header_name: 'Authorization',
		header_value_masked: '********',
		used_by_cards: 1,
		last_status: 200,
		last_fetched_at: Date.now() - 2 * 60_000,
		created_at: 1,
		updated_at: 1,
		...extra
	};
}

// the routes cards may call are read as the signed-in admin
const signInAdmin = () =>
	authStore.setUser(
		toAuthUser({
			id: 'settings-admin',
			display_name: 'Ada',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'ada'
		})
	);

it('lets Code cards call a plugin route, saved with the code card choice, and keeps it while off', async () => {
	signInAdmin();
	const api = fakeApi({
		'GET /api/v3/settings/personalization': { mode: 'allow' },
		'GET /api/v3/admin/layouts/{page}': house(0),
		'GET /api/v3/settings/custom-cards': {
			code_cards_policy: 'admins_only',
			allowed_plugin_card_routes: []
		},
		'GET /api/v3/admin/custom-cards/usage': usage(0, 0, 0),
		'GET /api/v3/plugins/card-routes': { routes: [ampPower] },
		'GET /api/v3/admin/card-feeds': { feeds: [feed('living-room-amp')] },
		'PUT /api/v3/settings/custom-cards': (request) =>
			request.body as { code_cards_policy: 'admins_only'; allowed_plugin_card_routes: string[] }
	});
	await renderWithQuery(SettingsPersonalization, {});

	await expect.element(page.getByText('Plugin routes for cards')).toBeVisible();
	await expect
		.element(page.getByText(/^Writes, on a click in the card\. Turns the amp on and off\.$/))
		.toBeVisible();
	await page
		.getByRole('checkbox', { name: 'Let cards call Home Assistant POST amp/power' })
		.click();
	await page.getByRole('button', { name: 'Save', exact: true }).nth(1).click();
	await expect.poll(() => api.calls('PUT /api/v3/settings/custom-cards').length).toBe(1);
	expect(api.calls('PUT /api/v3/settings/custom-cards')[0]?.body).toEqual({
		code_cards_policy: 'admins_only',
		allowed_plugin_card_routes: ['home-assistant:POST:amp/power']
	});

	await page.getByText('Off', { exact: true }).click();
	await expect
		.element(page.getByText('1 feed and 1 plugin route are kept for when code cards are back on.'))
		.toBeVisible();
	expect(page.getByText('Plugin routes for cards').query()).toBeNull();
});

it('adds, tests, edits and removes a named feed, each saved on its own', async () => {
	signInAdmin();
	let feeds = [feed('living-room-amp')];
	const api = fakeApi({
		'GET /api/v3/settings/personalization': { mode: 'allow' },
		'GET /api/v3/admin/layouts/{page}': house(0),
		'GET /api/v3/settings/custom-cards': { code_cards_policy: 'admins_only' },
		'GET /api/v3/admin/custom-cards/usage': usage(0, 0, 0),
		'GET /api/v3/plugins/card-routes': { routes: [] },
		'GET /api/v3/admin/card-feeds': () => ({ feeds }),
		'POST /api/v3/admin/card-feeds/test': {
			ok: true,
			format: 'json',
			byte_length: 1229,
			field_names: ['temp', 'rain'],
			duration_ms: 12
		},
		'POST /api/v3/admin/card-feeds': (request) => {
			const made = feed((request.body as { slug: string }).slug, {
				has_secret_header: false,
				header_name: '',
				header_value_masked: '',
				used_by_cards: 0,
				last_status: null,
				last_fetched_at: null
			});
			feeds = [...feeds, made];
			return made;
		},
		'PUT /api/v3/admin/card-feeds/{slug}': () => feeds[0]!,
		'DELETE /api/v3/admin/card-feeds/{slug}': () => undefined
	});
	await renderWithQuery(SettingsPersonalization, {});

	await expect.element(page.getByText('Answered 2 min ago')).toBeVisible();
	await expect.element(page.getByRole('img', { name: 'Has a secret header' })).toBeVisible();

	await page.getByRole('button', { name: 'Add feed' }).click();
	await page.getByRole('textbox', { name: 'Name', exact: true }).fill('weather');
	await page.getByRole('textbox', { name: 'Address' }).fill('https://weather.example/now.json');
	await page.getByRole('button', { name: 'Test feed' }).click();
	await expect.element(page.getByText('Answered · JSON · 1.2 KB · 2 fields')).toBeVisible();
	await expect.element(page.getByText('Fields: temp, rain')).toBeVisible();
	await page.getByRole('button', { name: 'Save feed' }).click();
	await expect.poll(() => api.calls('POST /api/v3/admin/card-feeds').length).toBe(1);
	expect(api.calls('POST /api/v3/admin/card-feeds')[0]?.body).toMatchObject({
		slug: 'weather',
		url: 'https://weather.example/now.json',
		format: 'json',
		cache_ttl_seconds: 300,
		allow_lan: false,
		allow_members: false
	});
	// no outer SaveBar: the personalization and custom card sections stay unsaved
	expect(api.calls('PUT /api/v3/settings/custom-cards')).toHaveLength(0);

	await page.getByRole('button', { name: 'Edit living-room-amp' }).click();
	await page
		.getByRole('textbox', { name: 'Address' })
		.fill('http://192.168.1.20:8123/api/states/amp2');
	await page.getByRole('button', { name: 'Save feed' }).click();
	await expect.poll(() => api.calls('PUT /api/v3/admin/card-feeds/{slug}').length).toBe(1);
	// the stored secret is kept by sending its mask back with the same header name
	expect(api.calls('PUT /api/v3/admin/card-feeds/{slug}')[0]?.body).toMatchObject({
		url: 'http://192.168.1.20:8123/api/states/amp2',
		header_name: 'Authorization',
		header_value: '********'
	});

	await page.getByRole('button', { name: 'Edit living-room-amp' }).click();
	await page.getByRole('button', { name: 'Remove', exact: true }).click();
	await expect
		.element(page.getByText('1 code card reads it. They will show their own empty state.'))
		.toBeVisible();
	await page.getByRole('button', { name: 'Remove feed' }).click();
	await expect.poll(() => api.calls('DELETE /api/v3/admin/card-feeds/{slug}').length).toBe(1);
	expect(api.calls('DELETE /api/v3/admin/card-feeds/{slug}')[0]?.params.slug).toBe(
		'living-room-amp'
	);
});
