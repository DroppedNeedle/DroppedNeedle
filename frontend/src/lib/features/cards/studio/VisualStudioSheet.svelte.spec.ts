import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { parseCodeCardManifest } from '../runtime/manifest';
import StudioTestHarness from './StudioTestHarness.svelte';

type Detail = RouteData<'GET /api/v3/custom-cards/{card_id}'>;
type Albums = RouteData<'GET /api/v3/library/albums'>;
type Created = {
	kind: string;
	source_kind: string;
	title: string;
	default_width: string;
	default_rows: number;
	definition: { kind: string; html?: string; bands?: unknown[] };
};

const kindOfBlue: Albums['items'][number] = {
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
	total_size_bytes: 1
};

const LOADING = () => new Promise<never>(() => {});
const LIMITS = {
	max_personal: 20,
	max_house: 20,
	max_code_per_board: 4,
	max_definition_bytes: 131200
};

let person = 0;
beforeEach(async () => {
	person += 1;
	authStore.setUser(
		toAuthUser({
			id: `studio-${person}`,
			display_name: 'Ada',
			role: 'user',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'ada'
		})
	);
	await page.viewport(1440, 900);
});

/** The server's answer to a new card, its `made`th. */
const madeCard = (body: Created, made: number): Detail =>
	({
		...(body as unknown as Detail),
		id: `${body.kind === 'code' ? 'code' : 'studio'}-${made}`,
		scope: 'personal',
		description: '',
		stock: 'plain',
		revision: 1,
		schema_version: 1,
		content_hash: String(made).repeat(64),
		capabilities: {},
		created_at: 1,
		updated_at: 1
	}) as Detail;

/** What the Studio reads: the library for its tiles and chips, and the card routes. */
function routes(extra: FakeRoutes = {}) {
	let made = 0;
	return fakeApi({
		'GET /api/v3/library/albums': { items: [kindOfBlue], total: 1 },
		'GET /api/v3/library/artists': LOADING,
		'GET /api/v3/library/stats': LOADING,
		'GET /api/v3/library/genres': { items: [{ name: 'Jazz', album_count: 1, track_count: 5 }] },
		'GET /api/v3/library/decades': { items: [] },
		'GET /api/v3/library/albums/formats': { items: [] },
		'GET /api/v3/smart-playlists': [],
		'GET /api/v3/home': LOADING,
		'GET /api/v3/custom-cards': { items: [], limits: LIMITS },
		'POST /api/v3/custom-cards': (request) => {
			made += 1;
			return madeCard(request.body as Created, made);
		},
		...extra
	});
}

async function openStudio(props: Partial<{ cardId: string }> = {}) {
	const onsaved = vi.fn();
	const onejected = vi.fn();
	await renderWithQuery(
		StudioTestHarness,
		{ ...props, onsaved, onejected },
		{ client: queryClient }
	);
	return { onsaved, onejected };
}

const status = () => page.getByRole('status', { name: 'Sheet status' });

async function startPick() {
	await page.getByRole('button', { name: /^Pick of the day/ }).click();
	await expect.element(page.getByRole('heading', { name: 'Kind of Blue' })).toBeVisible();
}

describe('the Card Studio', () => {
	it('starts from a template drawn with the library, and adds a block under the selected one', async () => {
		routes();
		await openStudio();
		await expect.element(page.getByRole('button', { name: /^Crate dig/ })).toBeVisible();
		await startPick();

		await expect.element(status()).toHaveTextContent('Started from Pick of the day.');
		await expect.element(page.getByRole('button', { name: 'Add to Home' })).toBeEnabled();
		await page.getByRole('button', { name: 'Headline', exact: true }).click();
		await expect.element(status()).toHaveTextContent('Headline added below Cover.');
	});

	it('moves a block from the keyboard and puts it back on Escape', async () => {
		routes();
		await openStudio();
		await startPick();
		const order = () =>
			Array.from(document.querySelectorAll<HTMLElement>('.dn-vc [data-block]')).map(
				(node) => node.dataset.block
			);
		const before = order();

		await page.getByRole('button', { name: 'Kicker: Pick of the day' }).click();
		await userEvent.keyboard(' ');
		await expect.element(status()).toHaveTextContent('Kicker picked up.');
		await userEvent.keyboard('{ArrowDown}');
		await expect.element(status()).toHaveTextContent('Kicker moved down');
		expect(order()).not.toEqual(before);
		await userEvent.keyboard('{Escape}');
		await expect.element(status()).toHaveTextContent('Kicker put back.');
		expect(order()).toEqual(before);
	});

	it('says how many blocks a narrow size hides, and keeps paper off at full width', async () => {
		routes();
		await openStudio();
		await startPick();

		await page.getByRole('radio', { name: '1/4' }).click();
		await expect.element(page.getByText(/blocks? hidden at 1\/4/)).toBeVisible();

		await page.getByRole('radio', { name: 'Full' }).click();
		await page.getByRole('tab', { name: 'Card' }).click();
		const stock = page.getByRole('combobox', { name: 'Stock' });
		await expect.element(stock).toBeVisible();
		const options = Array.from((stock.element() as HTMLSelectElement).options);
		expect(options.filter((option) => option.disabled).map((option) => option.value)).toEqual([
			'paper',
			'torn'
		]);
	});

	it('saves a new Studio card at the size the proof shows', async () => {
		const api = routes();
		const { onsaved } = await openStudio();
		await startPick();

		await page.getByRole('button', { name: 'Add to Home' }).click();
		await expect.poll(() => onsaved.mock.calls.length).toBe(1);
		const body = api.calls('POST /api/v3/custom-cards')[0]?.body as Created;
		expect(body).toMatchObject({
			kind: 'visual',
			source_kind: 'authored',
			title: 'Pick of the day',
			default_width: 'half',
			default_rows: 1,
			definition: { kind: 'visual' }
		});
		expect(onsaved.mock.calls[0]?.[1]).toBe(true);
	});

	it('opens a new card as code: keeps the Studio card, then makes a Code card copy', async () => {
		const api = routes();
		const { onejected } = await openStudio();
		await startPick();

		await page.getByRole('tab', { name: 'Card' }).click();
		await page.getByRole('button', { name: 'Open as code' }).click();
		await expect.poll(() => onejected.mock.calls.length).toBe(1);
		const [studio, code] = api
			.calls('POST /api/v3/custom-cards')
			.map((call) => call.body as Created);
		expect(studio?.kind).toBe('visual');
		expect(code).toMatchObject({ kind: 'code', source_kind: 'ejected', title: 'Pick of the day' });
		expect(parseCodeCardManifest(code?.definition.html ?? '').ok).toBe(true);
		expect(onejected.mock.calls[0]?.[2]).toBe(true);
	});

	it('makes the Studio card once when the Code card copy fails and is tried again', async () => {
		let made = 0;
		let codeTries = 0;
		const api = routes({
			'POST /api/v3/custom-cards': (request) => {
				const body = request.body as Created;
				if (body.kind === 'code' && ++codeTries === 1) {
					return apiError(400, 'CARD_INVALID', 'Not this time.');
				}
				made += 1;
				return madeCard(body, made);
			}
		});
		const { onejected } = await openStudio();
		await startPick();
		await page.getByRole('tab', { name: 'Card' }).click();

		await page.getByRole('button', { name: 'Open as code' }).click();
		await expect.element(status()).toHaveTextContent('Not this time.');
		await page.getByRole('button', { name: 'Open as code' }).click();
		await expect.poll(() => onejected.mock.calls.length).toBe(1);
		const kinds = api.calls('POST /api/v3/custom-cards').map((call) => (call.body as Created).kind);
		expect(kinds).toEqual(['visual', 'code', 'code']);
		expect(onejected.mock.calls[0]?.[2]).toBe(true);
	});

	it('offers Reload when the card changed elsewhere since it opened', async () => {
		const saved: Detail = {
			id: 'vc_saved',
			scope: 'personal',
			kind: 'visual',
			title: 'Shelf pick',
			description: '',
			stock: 'plain',
			default_width: 'half',
			default_rows: 1,
			revision: 4,
			schema_version: 1,
			content_hash: 'c'.repeat(64),
			source_kind: 'authored',
			capabilities: {},
			created_at: 1,
			updated_at: 1,
			definition: {
				kind: 'visual',
				version: 1,
				sources: [],
				bands: [
					{ id: 'band1', columns: [{ blocks: [{ id: 'k1', kind: 'headline', text: 'Hello' }] }] }
				]
			}
		};
		const api = routes({
			'GET /api/v3/custom-cards': { items: [saved], limits: LIMITS },
			'GET /api/v3/custom-cards/{card_id}': saved,
			'PUT /api/v3/custom-cards/{card_id}': apiError(409, 'CARD_REVISION_CONFLICT', 'Changed.')
		});
		await openStudio({ cardId: 'vc_saved' });
		await expect.element(status()).toHaveTextContent('Editing Shelf pick.');

		await page.getByRole('tab', { name: 'Card' }).click();
		await page.getByRole('textbox', { name: 'Title', exact: true }).fill('Shelf pick, again');
		await page.getByRole('button', { name: 'Save card' }).click();
		await expect.element(status()).toHaveTextContent('This card changed elsewhere. Reload it.');
		await expect.element(page.getByRole('button', { name: 'Reload' })).toBeVisible();
		const body = api.calls('PUT /api/v3/custom-cards/{card_id}')[0]?.body as Record<
			string,
			unknown
		>;
		expect(body.expected_revision).toBe(4);
		expect(Object.keys(body)).not.toContain('kind');
		expect(Object.keys(body)).not.toContain('source_kind');
	});
});
