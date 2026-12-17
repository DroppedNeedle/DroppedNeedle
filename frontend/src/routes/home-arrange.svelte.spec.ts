import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import type { ResolvedBoardItem } from '$lib/features/home/queries/layouts.svelte';
import { queryClient } from '$lib/queries/QueryClient';
import { get } from 'svelte/store';
import { getTransferableCardFonts, resetCardFontCache } from '$lib/features/cards/bridge/fonts';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { testPage } from '$lib/test/page.svelte';

vi.mock('$app/state', async () => ({ page: (await import('$lib/test/page.svelte')).testPage }));
vi.mock('$app/navigation', async () => {
	const { testGoto, testPage } = await import('$lib/test/page.svelte');
	return {
		goto: testGoto,
		replaceState: (url: URL | string) => {
			testPage.url = new URL(String(url), testPage.url);
		},
		beforeNavigate: () => undefined
	};
});

import Home from './+page.svelte';

type Layout = RouteData<'GET /api/v3/me/layouts/{page}'>;
type House = RouteData<'GET /api/v3/admin/layouts/{page}'>;
type Saved = {
	document: { items: { id: string; kind?: string; card_id?: string }[]; hidden?: string[] };
	expected_revision: number;
};
type CardList = RouteData<'GET /api/v3/custom-cards'>;
type CardSummary = CardList['items'][number];

const NO_CARDS: CardList = {
	items: [],
	limits: { max_personal: 20, max_house: 20, max_code_per_board: 4, max_definition_bytes: 131200 }
};

// a Code card in the person's library, offered at half and full, one row
const deck: CardSummary = {
	id: 'cc_deck',
	scope: 'personal',
	kind: 'code',
	title: 'Hi-Fi Deck',
	description: '',
	stock: 'plain',
	default_width: 'half',
	default_rows: 1,
	revision: 1,
	schema_version: 1,
	content_hash: 'a'.repeat(64),
	source_kind: 'authored',
	capabilities: { reads: [], does: [], sizes: ['half', 'full'], rows: [1], settings: [] },
	created_at: 1,
	updated_at: 1
};

const deckSpot: ResolvedBoardItem = {
	kind: 'card',
	id: 'cs_deck',
	card_id: deck.id,
	card_kind: 'code',
	card_scope: 'personal',
	card_title: deck.title,
	card_stock: 'plain',
	card_hash: deck.content_hash,
	card_capabilities: deck.capabilities,
	settings: {},
	width: 'half',
	rows: null,
	available: true,
	unavailable_reason: null
};

const deckDetail = {
	...deck,
	definition: {
		kind: 'code' as const,
		html: '<script type="application/json" id="dn-card">{"api":1,"name":"Hi-Fi Deck"}</script><p>deck</p>'
	}
};

const EMPTY_HOME = {
	sections: [],
	service_prompts: [],
	genre_artwork: {},
	genre_artwork_schema_version: '',
	refreshing: false
};
const LOADING = () => new Promise<never>(() => {});

const builtin = (
	widget: 'your_music_card' | 'import_card',
	width: 'quarter' | 'three_quarter' = 'three_quarter'
): ResolvedBoardItem => ({
	kind: 'builtin',
	id: `bi_${widget}`,
	widget,
	width,
	rows: null,
	available: true,
	unavailable_reason: null
});

const links: ResolvedBoardItem = {
	kind: 'custom',
	id: 'c_links',
	width: 'full',
	rows: null,
	config: { widget: 'shortcuts', targets: ['library', 'playlists'], title: 'Quick links' },
	available: true,
	unavailable_reason: null
};

// an admin's widget on a house layout, which a plain user is never shown
const downloads: ResolvedBoardItem = {
	kind: 'custom',
	id: 'c_queue',
	width: 'half',
	rows: null,
	config: { widget: 'admin_downloads', title: null },
	available: false,
	unavailable_reason: 'role'
};

function layout(items: ResolvedBoardItem[], extra: Partial<Layout> = {}): Layout {
	return {
		page: 'home',
		mode: 'allow',
		code_cards_policy: 'admins_only',
		can_author_code_cards: false,
		csp_enforced: true,
		source: 'own',
		edit_targets: ['own'],
		has_personal_layout: true,
		revision: 3,
		shared_revision: 0,
		updated_at: null,
		builtins: [],
		document: { version: 1, show_year_in_review: false, hidden: [], items },
		...extra
	};
}

function house(items: ResolvedBoardItem[]): House {
	return {
		page: 'home',
		mode: 'force',
		code_cards_policy: 'admins_only',
		can_author_code_cards: true,
		csp_enforced: true,
		is_customized: true,
		personal_override_count: 0,
		revision: 7,
		updated_at: null,
		builtins: [],
		document: { version: 1, show_year_in_review: false, hidden: [], items }
	};
}

// what a person with their own layout falls back to: Your Music alone
const fallback = (items: ResolvedBoardItem[] = [builtin('your_music_card')]) => ({
	page: 'home' as const,
	document: { version: 1, show_year_in_review: false, hidden: [], items }
});

function routes(answer: Layout, extra: FakeRoutes = {}) {
	return fakeApi({
		'GET /api/v3/me/layouts/{page}': answer,
		'GET /api/v3/me/layouts/{page}/inherited': fallback(),
		'PUT /api/v3/me/layouts/{page}': answer,
		'DELETE /api/v3/me/layouts/{page}': answer,
		'GET /api/v3/home': EMPTY_HOME,
		'GET /api/v3/library/stats': LOADING,
		'GET /api/v3/library/activity': LOADING,
		'POST /api/v3/discover/activity': LOADING,
		'GET /api/v3/settings/library': LOADING,
		'GET /api/v3/me/year-in-review': LOADING,
		'GET /api/v3/custom-cards': NO_CARDS,
		'GET /api/v3/plugins/card-routes': { routes: [] },
		'GET /api/v3/custom-cards/feeds': { feeds: [] },
		'GET /api/v3/admin/card-feeds': { feeds: [] },
		...extra
	});
}

// What the toasts said; the shell that draws them is not on this page.
let toasts: string[] = [];

const arrangeBar = () => page.getByText('Arranging Home');

async function openArranging() {
	await page.getByRole('button', { name: 'Customise' }).click();
	await expect.element(arrangeBar()).toBeVisible();
}

// Each test is its own person, so no saved board carries over from another.
let person = 0;
const signIn = (role: 'user' | 'admin') => {
	person += 1;
	authStore.setUser(
		toAuthUser({
			id: `arrange-${role}-${person}`,
			display_name: 'Ada',
			role,
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'ada'
		})
	);
};

beforeEach(async () => {
	testPage.url = new URL('http://localhost/');
	await page.viewport(1440, 900);
	onTestFinished(() => page.viewport(414, 896));
	toasts = [];
	onTestFinished(toastStore.subscribe((toast) => toast && toasts.push(toast.message)));
	signIn('user');
});

describe('arranging Home', () => {
	it('hides a widget and saves the board against its revision on Done', async () => {
		const api = routes(layout([builtin('your_music_card'), links]));
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await page.getByRole('button', { name: 'Hide Your Music' }).click();
		await expect.poll(() => toasts).toContain('Your Music hidden');
		await expect.element(page.getByText('1 change')).toBeVisible();
		await page.getByRole('button', { name: 'Done' }).click();

		await expect.poll(() => api.calls('PUT /api/v3/me/layouts/{page}').length).toBe(1);
		const body = api.calls('PUT /api/v3/me/layouts/{page}')[0]?.body as Saved;
		expect(body.expected_revision).toBe(3);
		expect(body.document.items.map((item) => item.id)).toEqual(['c_links']);
		expect(body.document.hidden).toEqual(['your_music_card']);
		await expect.element(arrangeBar()).not.toBeInTheDocument();
	});

	it('saves nothing when Done finds no changes', async () => {
		const api = routes(layout([builtin('your_music_card')]));
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await page.getByRole('button', { name: 'Done' }).click();
		await expect.element(arrangeBar()).not.toBeInTheDocument();
		expect(api.calls('PUT /api/v3/me/layouts/{page}')).toHaveLength(0);
		expect(api.calls('DELETE /api/v3/me/layouts/{page}')).toHaveLength(0);
	});

	it('drops the own layout when the board is put back to what it inherits', async () => {
		const api = routes(layout([links]));
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		// the bar's Reset for a wide screen; a phone has it as a link
		await page.getByRole('button', { name: 'Reset' }).nth(1).click();
		await expect.poll(() => toasts).toContain('Home reset');
		await page.getByRole('button', { name: 'Done' }).click();

		await expect.poll(() => api.calls('DELETE /api/v3/me/layouts/{page}').length).toBe(1);
		expect(api.calls('PUT /api/v3/me/layouts/{page}')).toHaveLength(0);
		await expect.element(arrangeBar()).not.toBeInTheDocument();
	});

	it('resets in the draft only, for someone who follows a house layout they cannot read', async () => {
		const api = routes(layout([links], { mode: 'house_default' }), {
			'GET /api/v3/me/layouts/{page}/inherited': fallback([builtin('your_music_card'), downloads])
		});
		const writes = () =>
			api.calls('PUT /api/v3/me/layouts/{page}').length +
			api.calls('DELETE /api/v3/me/layouts/{page}').length;
		const reset = () => page.getByRole('button', { name: 'Reset' }).nth(1).click();
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await reset();
		await expect.element(page.getByRole('button', { name: 'Hide Your Music' })).toBeVisible();
		expect(page.getByRole('button', { name: 'Hide Quick links' }).query()).toBeNull();
		expect(writes()).toBe(0);

		// Undo puts the draft back
		get(toastStore)?.action?.run();
		await expect.element(page.getByRole('button', { name: 'Hide Quick links' })).toBeVisible();

		// Cancel after a reset asks, and writes nothing
		await reset();
		await page.getByRole('button', { name: 'Cancel' }).click();
		await page.getByRole('button', { name: 'Discard' }).click();
		await expect.element(arrangeBar()).not.toBeInTheDocument();
		expect(writes()).toBe(0);

		// Done after a reset drops the own layout
		await openArranging();
		await reset();
		await page.getByRole('button', { name: 'Done' }).click();
		await expect.poll(() => api.calls('DELETE /api/v3/me/layouts/{page}').length).toBe(1);
		expect(api.calls('PUT /api/v3/me/layouts/{page}')).toHaveLength(0);
		await expect.element(arrangeBar()).not.toBeInTheDocument();
	});

	it("keeps a widget the person's role cannot see in its place when they save", async () => {
		const api = routes(
			layout([builtin('your_music_card'), downloads, links], {
				mode: 'house_default',
				source: 'house',
				has_personal_layout: false,
				revision: 0
			})
		);
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		expect(page.getByRole('button', { name: /^Downloads,/ }).query()).toBeNull();
		await page.getByRole('button', { name: 'Hide Your Music' }).click();
		await expect.element(page.getByText('1 change')).toBeVisible();
		await page.getByRole('button', { name: 'Done' }).click();

		await expect.poll(() => api.calls('PUT /api/v3/me/layouts/{page}').length).toBe(1);
		const body = api.calls('PUT /api/v3/me/layouts/{page}')[0]?.body as Saved;
		expect(body.expected_revision).toBe(0);
		expect(body.document.items.map((item) => item.id)).toEqual(['c_queue', 'c_links']);
		await expect.element(arrangeBar()).not.toBeInTheDocument();
	});

	it('asks before dropping changes, and keeps arranging on Keep arranging', async () => {
		routes(layout([builtin('your_music_card'), links]));
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await page.getByRole('button', { name: 'Hide Quick links' }).click();
		await expect.element(page.getByText('1 change')).toBeVisible();
		await page.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(page.getByText('Discard your layout changes?')).toBeVisible();
		await page.getByRole('button', { name: 'Keep arranging' }).click();
		await expect.element(arrangeBar()).toBeVisible();

		await page.getByRole('button', { name: 'Cancel' }).click();
		await page.getByRole('button', { name: 'Discard' }).click();
		await expect.element(arrangeBar()).not.toBeInTheDocument();
		await expect.element(page.getByRole('heading', { name: 'Quick links' })).toBeVisible();
	});

	it('shows the latest layout when someone else saved it first', async () => {
		const api = routes(layout([builtin('your_music_card'), links]), {
			'PUT /api/v3/me/layouts/{page}': apiError(409, 'STALE_REVISION', 'Layout changed')
		});
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await page.getByRole('button', { name: 'Hide Your Music' }).click();
		await expect.element(page.getByText('1 change')).toBeVisible();
		await page.getByRole('button', { name: 'Done' }).click();

		await expect
			.poll(() => toasts)
			.toContain('This layout changed somewhere else. Here is the latest.');
		await expect.element(arrangeBar()).not.toBeInTheDocument();
		await expect.poll(() => api.calls('GET /api/v3/me/layouts/{page}').length).toBe(2);
	});
});

describe('the Add widgets sheet', () => {
	it('makes a quick links widget and saves it with the board', async () => {
		const api = routes(layout([builtin('your_music_card')]));
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await page.getByRole('button', { name: 'Add widgets' }).click();
		await page.getByRole('tab', { name: /Custom/ }).click();
		await expect.element(page.getByText('0 of 12 custom widgets')).toBeVisible();
		const quickLinks = page.getByRole('article').filter({ hasText: 'The pages you open most.' });
		await quickLinks.getByRole('button', { name: 'Make' }).click();
		await page.getByRole('button', { name: 'Add to Home' }).click();
		await expect.element(page.getByText('1 of 12 custom widgets')).toBeVisible();
		await page.getByRole('dialog').getByRole('button', { name: 'Done' }).click();
		await page.getByRole('button', { name: 'Done' }).click();

		await expect.poll(() => api.calls('PUT /api/v3/me/layouts/{page}').length).toBe(1);
		const body = api.calls('PUT /api/v3/me/layouts/{page}')[0]?.body as {
			document: { items: { kind: string; config?: { widget: string; targets: string[] } }[] };
		};
		const made = body.document.items.find((item) => item.kind === 'custom');
		expect(made?.config).toEqual({
			widget: 'shortcuts',
			targets: ['library', 'playlists', 'discover', 'requests']
		});
	});

	it('keeps smart playlists off the house layout', async () => {
		signIn('admin');
		routes(layout([builtin('your_music_card')], { mode: 'force', edit_targets: ['house'] }), {
			'GET /api/v3/admin/layouts/{page}': house([builtin('your_music_card')])
		});
		await renderWithQuery(Home, {}, { client: queryClient });

		await page.getByRole('button', { name: 'Customise' }).click();
		await expect.element(page.getByText('Editing the house layout')).toBeVisible();
		await expect.element(page.getByText('Arranging the house layout')).toBeVisible();
		await page.getByRole('button', { name: 'Add widgets' }).click();
		await page.getByRole('tab', { name: /Custom/ }).click();

		const smart = page.getByRole('article').filter({ hasText: 'Your lists that fill themselves.' });
		await expect
			.element(smart.getByText('Personal smart lists stay on your own Home.'))
			.toBeVisible();
		await expect.element(smart.getByRole('button', { name: 'Make' })).toBeDisabled();
	});
});

describe('cards from the library', () => {
	beforeEach(async () => {
		// a card's frame takes the web UI's own fonts, read before the API is faked
		resetCardFontCache();
		await getTransferableCardFonts();
		signIn('admin');
	});

	it('places a Code card from My cards under its Code card tape, and saves the spot with the board', async () => {
		const api = routes(layout([builtin('your_music_card')], { can_author_code_cards: true }), {
			'GET /api/v3/custom-cards': { ...NO_CARDS, items: [deck] },
			'GET /api/v3/custom-cards/{card_id}': deckDetail
		});
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await page.getByRole('button', { name: 'Add widgets' }).click();
		await page.getByRole('tab', { name: /Custom/ }).click();
		await expect.element(page.getByText('My cards')).toBeVisible();
		await page.getByRole('button', { name: 'Place', exact: true }).click();

		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		await expect.element(page.getByText(/^Code card\s·\s1\/2$/)).toBeVisible();
		await page.getByRole('button', { name: 'Done' }).click();
		await expect.poll(() => api.calls('PUT /api/v3/me/layouts/{page}').length).toBe(1);
		const body = api.calls('PUT /api/v3/me/layouts/{page}')[0]?.body as Saved;
		expect(body.document.items.find((item) => item.kind === 'card')).toMatchObject({
			card_id: 'cc_deck',
			width: 'half'
		});
	});

	it("marks a card's tape with the feed it reads that is off here", async () => {
		const ampSpot: ResolvedBoardItem = {
			...deckSpot,
			card_capabilities: { ...deck.capabilities, feeds: ['living-room-amp'] }
		};
		routes(layout([builtin('your_music_card'), ampSpot], { can_author_code_cards: true }), {
			'GET /api/v3/custom-cards/{card_id}': deckDetail
		});
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await expect.element(page.getByText('1 feed off')).toBeVisible();
	});

	it('notes no source off while code cards are off, and reads none', async () => {
		const ampSpot: ResolvedBoardItem = {
			...deckSpot,
			available: false,
			unavailable_reason: 'policy_off',
			card_capabilities: { ...deck.capabilities, feeds: ['living-room-amp'] }
		};
		const api = routes(layout([builtin('your_music_card'), ampSpot], { code_cards_policy: 'off' }));
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await expect.element(page.getByText('Code cards are turned off')).toBeVisible();
		expect(page.getByText('1 feed off').query()).toBeNull();
		expect(api.calls('GET /api/v3/custom-cards/feeds')).toHaveLength(0);
		expect(api.calls('GET /api/v3/plugins/card-routes')).toHaveLength(0);
	});

	it('says a spot taken off Home stays in My cards', async () => {
		routes(layout([builtin('your_music_card'), deckSpot], { can_author_code_cards: true }), {
			'GET /api/v3/custom-cards/{card_id}': deckDetail
		});
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await page.getByRole('button', { name: 'Hide Hi-Fi Deck' }).click();
		await expect.poll(() => toasts).toContain("Hi-Fi Deck taken off Home. It's in My cards.");
	});

	it('takes every spot of a deleted card off the open draft, and saves against the revision the delete moved on', async () => {
		const api = routes(
			layout([builtin('your_music_card'), links, deckSpot], { can_author_code_cards: true }),
			{
				'GET /api/v3/custom-cards': { ...NO_CARDS, items: [deck] },
				'GET /api/v3/custom-cards/{card_id}': deckDetail,
				'DELETE /api/v3/custom-cards/{card_id}': () => undefined
			}
		);
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();
		await page.getByRole('button', { name: 'Hide Your Music' }).click();
		await expect.element(page.getByText('1 change')).toBeVisible();

		await page.getByRole('button', { name: 'Add widgets' }).click();
		await page.getByRole('tab', { name: /Custom/ }).click();
		await page.getByRole('button', { name: 'Delete Hi-Fi Deck' }).click();
		await expect
			.element(
				page.getByText(
					'It comes off Home in 1 spot, and its saved notes go with it. Export it first to keep a copy.'
				)
			)
			.toBeVisible();
		await page.getByRole('button', { name: 'Delete card' }).click();
		await expect.poll(() => api.calls('DELETE /api/v3/custom-cards/{card_id}').length).toBe(1);

		await page.getByRole('dialog').getByRole('button', { name: 'Done' }).click();
		await page.getByRole('button', { name: 'Done' }).click();
		await expect.poll(() => api.calls('PUT /api/v3/me/layouts/{page}').length).toBe(1);
		const body = api.calls('PUT /api/v3/me/layouts/{page}')[0]?.body as Saved;
		// the delete stripped the saved board too, at revision 3, so the save follows it to 4
		expect(body.expected_revision).toBe(4);
		expect(body.document.items.map((item) => item.id)).toEqual(['c_links']);
	});

	it('keeps Escape inside the code editor, and asks before unsaved code is dropped', async () => {
		routes(layout([builtin('your_music_card')], { can_author_code_cards: true }));
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();
		await page.getByRole('button', { name: 'Add widgets' }).click();
		await page.getByRole('tab', { name: /Custom/ }).click();
		await page.getByRole('button', { name: 'Make a Code card' }).click();
		await page.getByRole('button', { name: 'Start coding' }).click();

		const editor = page.getByRole('textbox', { name: 'Card code' });
		await editor.click();
		await userEvent.keyboard('{Escape}');
		await expect.element(editor).toBeVisible();

		const sheet = page.getByRole('dialog', { name: 'New code card' });
		await sheet.getByRole('button', { name: 'Cancel' }).click();
		await page.getByRole('button', { name: 'Keep editing' }).click();
		await expect.element(editor).toBeVisible();

		await sheet.getByRole('button', { name: 'Cancel' }).click();
		await page.getByRole('button', { name: 'Discard', exact: true }).click();
		await expect.element(page.getByText('My cards')).toBeVisible();
	});
});

describe('Studio cards', () => {
	const kindOfBlue = {
		id: 'alb-7',
		title: 'Kind of Blue',
		artist_id: 'art-1',
		artist_name: 'Miles Davis',
		year: 1959,
		format: 'flac',
		track_count: 5,
		art_missing: true,
		cover_available: false,
		favorite: false,
		guess_contradicted: false,
		identity_state: 'linked',
		is_compilation: false,
		total_duration_seconds: 2760,
		total_size_bytes: 1,
		place: 'yours' as const
	};
	const library: FakeRoutes = {
		'GET /api/v3/library/albums': { items: [kindOfBlue], total: 1 },
		'GET /api/v3/library/artists': LOADING,
		'GET /api/v3/library/genres': { items: [] },
		'GET /api/v3/library/decades': { items: [] },
		'GET /api/v3/library/albums/formats': { items: [] },
		'GET /api/v3/smart-playlists': []
	};
	const pick = {
		...deck,
		id: 'vc_pick',
		kind: 'visual' as const,
		title: 'Pick of the day',
		content_hash: 'p'.repeat(64),
		revision: 2,
		capabilities: {
			reads: ['library.albums'],
			sizes: ['quarter', 'half', 'three_quarter', 'full'] as (
				'quarter' | 'half' | 'three_quarter' | 'full'
			)[],
			rows: [1, 2, 3]
		}
	};
	const pickDetail = {
		...pick,
		definition: {
			kind: 'visual' as const,
			version: 1,
			sources: [
				{ id: 'a', read: 'library.albums', params: { limit: 1, sort: 'random', changes: 'day' } }
			],
			bands: [
				{
					id: 'band1',
					ratio: '1' as const,
					columns: [
						{ blocks: [{ id: 'k1', kind: 'headline' as const, source: 'a', field: 'title' }] }
					]
				}
			]
		}
	};
	const pickSpot: ResolvedBoardItem = {
		...deckSpot,
		id: 'cs_pick',
		card_id: pick.id,
		card_kind: 'visual',
		card_title: pick.title,
		card_hash: pick.content_hash,
		card_capabilities: pick.capabilities
	};

	it('lets anyone make one, with no say from the code card policy, and places it under its tape', async () => {
		const api = routes(layout([builtin('your_music_card')]), {
			...library,
			'POST /api/v3/custom-cards': (request) => ({
				...pickDetail,
				...(request.body as object),
				id: 'vc_new',
				content_hash: 'n'.repeat(64)
			}),
			'GET /api/v3/custom-cards/{card_id}': {
				...pickDetail,
				id: 'vc_new',
				content_hash: 'n'.repeat(64)
			}
		});
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();
		await page.getByRole('button', { name: 'Add widgets' }).click();
		await page.getByRole('tab', { name: /Custom/ }).click();

		expect(page.getByRole('button', { name: 'Make a Code card' }).query()).toBeNull();
		await page.getByRole('button', { name: 'Make a Studio card' }).click();
		const sheet = page.getByRole('dialog', { name: 'New studio card' });
		await sheet.getByRole('button', { name: /^Pick of the day/ }).click();
		await sheet.getByRole('button', { name: 'Add to Home' }).click();

		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
		await expect.element(page.getByText(/^Studio card\s·\s1\/2\s·\s1R$/)).toBeVisible();
		expect(api.calls('POST /api/v3/custom-cards')[0]?.body).toMatchObject({
			kind: 'visual',
			source_kind: 'authored'
		});
		await page.getByRole('button', { name: 'Done' }).click();
		await expect.poll(() => api.calls('PUT /api/v3/me/layouts/{page}').length).toBe(1);
		const body = api.calls('PUT /api/v3/me/layouts/{page}')[0]?.body as Saved;
		expect(body.document.items.find((item) => item.kind === 'card')).toMatchObject({
			card_id: 'vc_new'
		});
	});

	it('opens a spot of one in the Studio from its Edit, and saves the card against its revision', async () => {
		const api = routes(layout([builtin('your_music_card'), pickSpot]), {
			...library,
			'GET /api/v3/custom-cards': { ...NO_CARDS, items: [pick] },
			'GET /api/v3/custom-cards/{card_id}': pickDetail,
			'PUT /api/v3/custom-cards/{card_id}': (request) => ({
				...pickDetail,
				...(request.body as object),
				revision: 3,
				content_hash: 'q'.repeat(64)
			})
		});
		await renderWithQuery(Home, {}, { client: queryClient });
		await openArranging();

		await page.getByRole('button', { name: 'Edit Pick of the day' }).click();
		const sheet = page.getByRole('dialog', { name: 'Edit studio card' });
		await expect.element(sheet.getByRole('heading', { name: 'Kind of Blue' })).toBeVisible();
		await sheet.getByRole('button', { name: 'Add block', exact: true }).click();
		await sheet.getByRole('button', { name: 'Rule', exact: true }).click();
		await sheet.getByRole('button', { name: 'Save card' }).click();

		await expect.poll(() => api.calls('PUT /api/v3/custom-cards/{card_id}').length).toBe(1);
		const saved = api.calls('PUT /api/v3/custom-cards/{card_id}')[0]?.body as Record<
			string,
			unknown
		>;
		expect(saved.expected_revision).toBe(2);
		expect(saved).not.toHaveProperty('kind');
		expect(saved).not.toHaveProperty('source_kind');
		await expect.element(page.getByRole('dialog')).not.toBeInTheDocument();
	});
});
