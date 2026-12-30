import { page, userEvent } from 'vitest/browser';
import { tick } from 'svelte';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type FakeRoutes, type RouteData } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { getTransferableCardFonts } from '../bridge/fonts';
import { parseCodeCardManifest } from '../runtime/manifest';
import { cardSafeStart } from '../runtime/safeStart.svelte';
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
	place: 'yours',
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

async function openStudio(
	props: Partial<{
		cardId: string;
		codeOn: boolean;
		cspEnforced: boolean;
		codePlaceBlocked: string;
	}> = {}
) {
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
	it('starts from uniform template tiles drawn with the library, and adds a block via Add block', async () => {
		routes();
		await openStudio();
		await expect.element(page.getByRole('button', { name: /^Crate dig/ })).toBeVisible();

		// Every template tile's preview mat shares one uniform height so rows align cleanly.
		const matHeights = Array.from(
			document.querySelectorAll<HTMLElement>('.dn-studio-tile__mat')
		).map((el) => Math.round(el.getBoundingClientRect().height));
		expect(matHeights.length).toBeGreaterThanOrEqual(5);
		expect(Math.max(...matHeights) - Math.min(...matHeights)).toBeLessThanOrEqual(2);

		await startPick();

		await expect.element(status()).toHaveTextContent('Started from Pick of the day.');
		await expect.element(page.getByRole('button', { name: 'Add to Home' })).toBeEnabled();
		// Inspector and Card are the only two tabs (Add block sits at the top of Inspector).
		await expect.element(page.getByRole('tab', { name: 'Inspector' })).toBeVisible();
		await expect.element(page.getByRole('tab', { name: 'Card' })).toBeVisible();
		expect(page.getByRole('tab', { name: 'Add' }).query()).toBeNull();

		await page.getByRole('button', { name: 'Add block', exact: true }).click();
		await page.getByRole('button', { name: 'Headline', exact: true }).click();
		await expect.element(status()).toHaveTextContent('Headline added below Cover.');

		// Clicking a block row in the right-hand Hierarchy expands its inline controls, and clicking again collapses it.
		const kickerRow = page.getByRole('button', { name: /Kicker/ }).last();
		await kickerRow.click();
		await expect.element(kickerRow).toHaveAttribute('aria-expanded', 'true');
		await expect.element(page.getByRole('textbox', { name: 'Words' })).toBeVisible();
		await kickerRow.click();
		await expect.element(kickerRow).toHaveAttribute('aria-expanded', 'false');

		// Switching to Card and clicking a block on the canvas returns to Inspector with that block expanded,
		// and its Edit source fold never clips source popovers with overflow: hidden.
		await page.getByRole('tab', { name: 'Card' }).click();
		await page.getByRole('button', { name: 'Cover block' }).click();
		await expect
			.element(page.getByRole('tab', { name: 'Inspector' }))
			.toHaveAttribute('aria-selected', 'true');
		const coverRow = page.getByRole('button', { name: /Cover.*Source A/ });
		await expect.element(coverRow).toHaveAttribute('aria-expanded', 'true');
		const fold = document.querySelector<HTMLElement>('.dn-studio-edit__source-fold')!;
		expect(getComputedStyle(fold).overflow).not.toBe('hidden');
	});

	it('moves a block by click-and-drag on the card and cancels on Escape', async () => {
		routes();
		await openStudio();
		await startPick();
		const order = () =>
			Array.from(document.querySelectorAll<HTMLElement>('.dn-vc [data-block]')).map(
				(node) => node.dataset.block
			);
		const before = order();
		const kicker = document.querySelector<HTMLElement>(
			'.dn-vc [aria-label="Kicker: Pick of the day"]'
		)!;
		const headline = document.querySelector<HTMLElement>('.dn-vc [data-block]:nth-of-type(2)')!;
		expect(kicker).not.toBeNull();
		expect(headline).not.toBeNull();

		const kr = kicker.getBoundingClientRect();
		const hr = headline.getBoundingClientRect();

		// Drag kicker past the bottom of the headline, then cancel with Escape.
		kicker.dispatchEvent(
			new PointerEvent('pointerdown', {
				pointerId: 1,
				pointerType: 'mouse',
				button: 0,
				clientX: kr.left + kr.width / 2,
				clientY: kr.top + kr.height / 2,
				bubbles: true
			})
		);
		window.dispatchEvent(
			new PointerEvent('pointermove', {
				pointerId: 1,
				pointerType: 'mouse',
				clientX: hr.left + hr.width / 2,
				clientY: hr.bottom + 4,
				bubbles: true
			})
		);
		window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
		await expect.element(status()).toHaveTextContent('Move cancelled.');
		expect(order()).toEqual(before);

		// Now drag kicker past the bottom of the headline and drop to reorder.
		kicker.dispatchEvent(
			new PointerEvent('pointerdown', {
				pointerId: 2,
				pointerType: 'mouse',
				button: 0,
				clientX: kr.left + kr.width / 2,
				clientY: kr.top + kr.height / 2,
				bubbles: true
			})
		);
		window.dispatchEvent(
			new PointerEvent('pointermove', {
				pointerId: 2,
				pointerType: 'mouse',
				clientX: hr.left + hr.width / 2,
				clientY: hr.bottom + 4,
				bubbles: true
			})
		);
		window.dispatchEvent(
			new PointerEvent('pointerup', {
				pointerId: 2,
				pointerType: 'mouse',
				clientX: hr.left + hr.width / 2,
				clientY: hr.bottom + 4,
				bubbles: true
			})
		);
		await expect.element(status()).toHaveTextContent('Kicker moved:');
		expect(order()).not.toEqual(before);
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

	it('renders visible stubs for empty Now playing and Gig blocks and drags them and Rule via grip pills', async () => {
		const saved: Detail = {
			id: 'vc_stubs',
			scope: 'personal',
			kind: 'visual',
			title: 'Empty preview check',
			description: '',
			stock: 'bordered',
			default_width: 'half',
			default_rows: 2,
			revision: 1,
			schema_version: 1,
			content_hash: 'd'.repeat(64),
			source_kind: 'authored',
			capabilities: {},
			created_at: 1,
			updated_at: 1,
			definition: {
				kind: 'visual',
				version: 1,
				sources: [
					{ id: 'a', read: 'player.now', params: {} },
					{ id: 'b', read: 'following.concerts', params: { limit: 1 } }
				],
				bands: [
					{
						id: 'band1',
						ratio: '1',
						columns: [
							{
								blocks: [
									{ id: 'np', kind: 'now_playing', source: 'a' },
									{ id: 'g1', kind: 'gig', source: 'b' },
									{ id: 'r1', kind: 'rule', options: { look: 'hairline' } },
									{ id: 'n1', kind: 'note', text: 'Bottom note' }
								]
							}
						]
					}
				]
			}
		};
		routes({
			'GET /api/v3/custom-cards': { items: [saved], limits: LIMITS },
			'GET /api/v3/custom-cards/{card_id}': saved,
			'GET /api/v3/following/concerts': { configured: true, items: [], total: 0 }
		});
		await openStudio({ cardId: 'vc_stubs' });

		await expect.element(page.getByText('Nothing playing', { exact: true })).toBeVisible();
		await expect.element(page.getByText('No upcoming gigs', { exact: true })).toBeVisible();

		const blockEl = (id: string) =>
			document.querySelector<HTMLElement>(`.dn-vc [data-block="${id}"]`)!;

		expect(blockEl('np').getBoundingClientRect().height).toBeGreaterThanOrEqual(40);
		expect(blockEl('g1').getBoundingClientRect().height).toBeGreaterThanOrEqual(40);
		expect(blockEl('r1').getBoundingClientRect().height).toBeGreaterThanOrEqual(24);

		// Clicking another block keeps empty stubs visible (never collapses to 0px).
		await page.getByRole('button', { name: 'Note: Bottom note' }).click();
		expect(blockEl('np').getBoundingClientRect().height).toBeGreaterThanOrEqual(40);
		expect(blockEl('g1').getBoundingClientRect().height).toBeGreaterThanOrEqual(40);

		const dragByGrip = async (id: string, targetY: number, pointerId: number) => {
			const el = blockEl(id);
			el.click();
			await expect.poll(() => el.classList.contains('is-selected')).toBe(true);
			const grip = el.querySelector<HTMLElement>('.dn-vc__grip')!;
			expect(getComputedStyle(grip).pointerEvents).toBe('auto');
			const gr = grip.getBoundingClientRect();
			grip.dispatchEvent(
				new PointerEvent('pointerdown', {
					pointerId,
					pointerType: 'mouse',
					button: 0,
					clientX: gr.left + gr.width / 2,
					clientY: gr.top + gr.height / 2,
					bubbles: true
				})
			);
			window.dispatchEvent(
				new PointerEvent('pointermove', {
					pointerId,
					pointerType: 'mouse',
					clientX: gr.left + gr.width / 2,
					clientY: targetY,
					bubbles: true
				})
			);
			window.dispatchEvent(
				new PointerEvent('pointerup', {
					pointerId,
					pointerType: 'mouse',
					clientX: gr.left + gr.width / 2,
					clientY: targetY,
					bubbles: true
				})
			);
			// Let the post-drag zero-delay click suppression timer clear before the next click.
			await new Promise<void>((resolve) => setTimeout(resolve, 0));
			await tick();
		};

		const order = () =>
			Array.from(document.querySelectorAll<HTMLElement>('.dn-vc [data-block]')).map(
				(node) => node.dataset.block
			);

		// Drag Now playing below Gig via its grip pill.
		await dragByGrip('np', blockEl('g1').getBoundingClientRect().bottom + 4, 11);
		await expect.poll(() => order().indexOf('np') > order().indexOf('g1')).toBe(true);

		// Drag Gig below Note via its grip pill.
		await dragByGrip('g1', blockEl('n1').getBoundingClientRect().bottom + 4, 12);
		await expect.poll(() => order().indexOf('g1') > order().indexOf('n1')).toBe(true);

		// Drag Rule to the top via its grip pill.
		await dragByGrip('r1', blockEl(order()[0]!).getBoundingClientRect().top - 2, 13);
		await expect.poll(() => order()[0]).toBe('r1');
	});

	it('fits Shelf rows progressively on a 1-row card and renders all 5 when switched to 2 rows', async () => {
		const tracks = Array.from({ length: 5 }, (_, i) => ({
			id: `trk-${i + 1}`,
			title: `Track number ${i + 1}`,
			artist_id: 'art-1',
			artist_name: 'Miles Davis',
			album_id: 'alb-7',
			album_title: 'Kind of Blue',
			album_artist_name: 'Miles Davis',
			track_number: i + 1,
			disc_number: 1,
			duration_seconds: 300,
			file_size_bytes: 1024,
			row_revision: 1,
			year: 1959,
			format: 'flac',
			genre: 'Jazz',
			art_missing: true,
			cover_available: false,
			favorite: false,
			place: 'yours' as const
		}));
		const saved: Detail = {
			id: 'vc_shelf',
			scope: 'personal',
			kind: 'visual',
			title: 'Five songs',
			description: '',
			stock: 'bordered',
			default_width: 'half',
			default_rows: 1,
			revision: 1,
			schema_version: 1,
			content_hash: 'e'.repeat(64),
			source_kind: 'authored',
			capabilities: {},
			created_at: 1,
			updated_at: 1,
			definition: {
				kind: 'visual',
				version: 1,
				sources: [{ id: 'a', read: 'library.tracks', params: { limit: 5 } }],
				bands: [
					{
						id: 'band1',
						ratio: '1',
						columns: [
							{
								blocks: [
									{ id: 'k1', kind: 'kicker', text: 'Late night' },
									{ id: 's1', kind: 'shelf', source: 'a' }
								]
							}
						]
					}
				]
			}
		};
		routes({
			'GET /api/v3/custom-cards': { items: [saved], limits: LIMITS },
			'GET /api/v3/custom-cards/{card_id}': saved,
			'GET /api/v3/library/tracks': { items: tracks, total: 5 }
		});
		await openStudio({ cardId: 'vc_shelf' });

		// On 1 row, Shelf stays visible (not hidden/blank) and renders the rows that fit (< 5).
		await expect.element(page.getByText('Track number 1')).toBeVisible();
		await expect
			.poll(() => document.querySelectorAll('.dn-vc .dn-shelf-row').length)
			.toBeGreaterThanOrEqual(2);
		const onOneRow = document.querySelectorAll('.dn-vc .dn-shelf-row').length;
		expect(onOneRow).toBeLessThan(5);
		expect(document.querySelector('.dn-vc [data-block="s1"]')?.classList.contains('is-over')).toBe(
			false
		);
		await expect.element(page.getByText(/Showing what fits at 1\/2 · 1 row\./)).toBeVisible();

		// Switching to 2 rows renders all 5 songs.
		await page.getByRole('radio', { name: '2', exact: true }).click();
		await expect.poll(() => document.querySelectorAll('.dn-vc .dn-shelf-row').length).toBe(5);
		await expect.element(page.getByText('Track number 5')).toBeVisible();
	});

	it('marks a genuinely overflowing block as Too tall in the Hierarchy Inspector', async () => {
		routes();
		await openStudio();
		await startPick();

		// Narrowing to 1/4 forces trailing blocks off the 1-row plate.
		await page.getByRole('radio', { name: '1/4' }).click();
		await expect.element(page.getByText(/blocks? hidden at 1\/4/)).toBeVisible();
		await expect.element(page.getByText('Too tall', { exact: true }).first()).toBeVisible();
	});

	it('hides Custom code in Add block when codeOn is false', async () => {
		routes();
		await openStudio({ codeOn: false });
		await startPick();

		await page.getByRole('button', { name: 'Add block', exact: true }).click();
		await expect.element(page.getByRole('button', { name: 'Rule', exact: true })).toBeVisible();
		expect(page.getByRole('button', { name: 'Custom code', exact: true }).query()).toBeNull();
	});

	it('adds a Custom code block at 112px, drags it, and edits code & access in the mini Code Studio with zero overflow at 1280px', async () => {
		await page.viewport(1280, 900);
		const api = routes();
		const { onsaved } = await openStudio({ codeOn: true, cspEnforced: false });

		await page.getByRole('button', { name: /^Blank/ }).click();
		await page.getByRole('button', { name: 'Add block', exact: true }).click();
		await expect
			.element(page.getByRole('button', { name: 'Custom code', exact: true }))
			.toBeVisible();
		await page.getByRole('button', { name: 'Custom code', exact: true }).click();
		await expect.element(status()).toHaveTextContent('Custom code added.');

		// Custom block renders at 112px in Studio and can be clicked and dragged.
		const customNode = document.querySelector<HTMLElement>('.dn-vc [data-kind="custom"]')!;
		expect(customNode).not.toBeNull();
		expect(Math.round(customNode.getBoundingClientRect().height)).toBe(112);

		// Add a Note block below it and drag the Custom block below the Note to verify pointer drag works.
		await page.getByRole('button', { name: 'Add block', exact: true }).click();
		await page.getByRole('button', { name: 'Note', exact: true }).click();
		const order = () =>
			Array.from(document.querySelectorAll<HTMLElement>('.dn-vc [data-block]')).map(
				(node) => node.dataset.kind
			);
		expect(order()).toEqual(['custom', 'note']);

		const cr = customNode.getBoundingClientRect();
		const noteNode = document.querySelector<HTMLElement>('.dn-vc [data-kind="note"]')!;
		const nr = noteNode.getBoundingClientRect();
		customNode.dispatchEvent(
			new PointerEvent('pointerdown', {
				pointerId: 31,
				pointerType: 'mouse',
				button: 0,
				clientX: cr.left + cr.width / 2,
				clientY: cr.top + cr.height / 2,
				bubbles: true
			})
		);
		window.dispatchEvent(
			new PointerEvent('pointermove', {
				pointerId: 31,
				pointerType: 'mouse',
				clientX: nr.left + nr.width / 2,
				clientY: nr.bottom + 4,
				bubbles: true
			})
		);
		window.dispatchEvent(
			new PointerEvent('pointerup', {
				pointerId: 31,
				pointerType: 'mouse',
				clientX: nr.left + nr.width / 2,
				clientY: nr.bottom + 4,
				bubbles: true
			})
		);
		await expect.poll(() => order()).toEqual(['note', 'custom']);
		await new Promise<void>((resolve) => setTimeout(resolve, 0));
		await tick();

		// Click the Custom block and press Edit code to open BlockCodeEditor.
		customNode.click();
		await expect.element(page.getByRole('button', { name: 'Edit code' })).toBeVisible();
		await page.getByRole('button', { name: 'Edit code' }).click();

		await expect.element(page.getByRole('button', { name: 'Back to card' })).toBeVisible();
		await expect.element(page.getByRole('tab', { name: 'Code' })).toBeVisible();
		await expect.element(page.getByRole('tab', { name: 'Access' })).toBeVisible();
		await expect.element(page.getByRole('tab', { name: /^Console/ })).toBeVisible();
		// Zero horizontal overflow at 1280px.
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
			document.documentElement.clientWidth
		);

		// Toggle a read in Access tab, verify zero horizontal overflow, then return to card.
		await page.getByRole('tab', { name: 'Access' }).click();
		await page.getByRole('checkbox', { name: /Library totals/ }).click();
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
			document.documentElement.clientWidth
		);

		await page.getByRole('button', { name: 'Back to card' }).click();
		await expect.element(page.getByText('112px · 1 read')).toBeVisible();

		// Saving sends the custom block with its toggled read intact.
		await page.getByRole('button', { name: 'Add to Home' }).click();
		await expect.poll(() => onsaved.mock.calls.length).toBe(1);
		const body = api.calls('POST /api/v3/custom-cards')[0]?.body as {
			definition: {
				bands: { columns: { blocks: { kind: string; code?: { reads?: string[] } }[] }[] }[];
			};
		};
		const savedCustom = body.definition.bands[0]!.columns[0]!.blocks.find(
			(b) => b.kind === 'custom'
		);
		expect(savedCustom?.code?.reads).toEqual(['library.stats']);
	});

	it('keeps a live Custom block iframe ready across Proof theme and rows switches without watchdog faults', async () => {
		window.sessionStorage.clear();
		cardSafeStart.reset();
		// Pre-warm the frame's font cache from the dev server before fakeApi stubs fetch.
		await getTransferableCardFonts();
		routes();
		await openStudio({ codeOn: true, cspEnforced: true });

		await page.getByRole('button', { name: /^Blank/ }).click();
		await page.getByRole('button', { name: 'Add block', exact: true }).click();
		await page.getByRole('button', { name: 'Custom code', exact: true }).click();

		// Wait for the real sealed iframe inside CustomBlock to finish booting.
		await expect
			.poll(() => {
				const frame = document.querySelector<HTMLIFrameElement>('.dn-vc iframe.dn-code-iframe');
				return Boolean(frame && !frame.classList.contains('dn-code-iframe--hidden'));
			})
			.toBe(true);

		const initialFrame = document.querySelector<HTMLIFrameElement>('.dn-vc iframe.dn-code-iframe')!;
		expect(initialFrame).not.toBeNull();

		// Toggle Proof theme Dark -> Light and Rows 1 -> 2; iframe must stay mounted and ready.
		await page.getByRole('radio', { name: 'Light', exact: true }).click();
		await page.getByRole('radio', { name: '2', exact: true }).click();
		await expect.element(page.getByRole('radio', { name: 'Light', exact: true })).toBeChecked();
		await expect.element(page.getByRole('radio', { name: '2', exact: true })).toBeChecked();
		await tick();
		await new Promise<void>((resolve) =>
			requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
		);

		const afterFrame = document.querySelector<HTMLIFrameElement>('.dn-vc iframe.dn-code-iframe');
		expect(afterFrame).toBe(initialFrame);
		expect(afterFrame?.classList.contains('dn-code-iframe--hidden')).toBe(false);
		expect(document.querySelector('.dn-vc .dn-code-plate-state')).toBeNull();

		// Verify Escape inside CodeMirror stays in BlockCodeEditor without closing the modal,
		// while Escape outside CodeMirror returns cleanly to the Studio card.
		await page.getByRole('button', { name: 'Edit code' }).click();
		await expect.element(page.getByRole('button', { name: 'Back to card' })).toBeVisible();
		await expect
			.poll(() =>
				Boolean(
					document
						.querySelector<HTMLElement>('.dn-bce .code-host')
						?.shadowRoot?.querySelector('.cm-content')
				)
			)
			.toBe(true);
		const cmContent = document
			.querySelector<HTMLElement>('.dn-bce .code-host')!
			.shadowRoot!.querySelector<HTMLElement>('.cm-content')!;
		cmContent.focus();
		await userEvent.keyboard('{Escape}');
		await expect.element(page.getByRole('button', { name: 'Back to card' })).toBeVisible();

		(page.getByRole('button', { name: 'Back to card' }).element() as HTMLElement).focus();
		await userEvent.keyboard('{Escape}');
		await expect.element(page.getByRole('tab', { name: 'Inspector' })).toBeVisible();
	});

	it('toggles Hide when empty in the Inspector, previews dashed Hidden when empty, uses plain Proof frame, and saves cleanly', async () => {
		const api = routes({
			'GET /api/v3/following/concerts': { configured: true, items: [], total: 0 }
		});
		const { onsaved } = await openStudio();
		await page.getByRole('button', { name: /^Blank/ }).click();

		// Plain stock Proof renders with the dashed canvas frame (.is-plain).
		expect(document.querySelector('.dn-proof__plate')?.classList.contains('is-plain')).toBe(true);

		// Add a Now playing block (empty by default).
		await page.getByRole('button', { name: 'Add block', exact: true }).click();
		await page.getByRole('button', { name: 'Now playing', exact: true }).click();
		await expect.element(page.getByText('Nothing playing', { exact: true })).toBeVisible();
		await expect
			.element(page.getByText('Updates live while music plays', { exact: true }))
			.toBeVisible();
		expect(document.querySelector('.dn-vc-now--empty')).not.toBeNull();
		expect(document.querySelector('.dn-vc-now--stub')).toBeNull();

		// Toggle Hide when empty ON -> Studio shows dashed stub with Hidden when empty cue.
		const toggle = page.getByRole('checkbox', { name: 'Hide when empty' });
		await expect.element(toggle).toBeVisible();
		await expect.element(toggle).not.toBeChecked();
		await toggle.click();
		await expect.element(toggle).toBeChecked();
		await expect.element(page.getByText('Hidden when empty', { exact: true })).toBeVisible();
		expect(document.querySelector('.dn-vc-now--stub')).not.toBeNull();

		// Switch stock to Bordered -> Proof drops .is-plain.
		await page.getByRole('tab', { name: 'Card' }).click();
		await page.getByRole('combobox', { name: 'Stock' }).selectOptions('bordered');
		expect(document.querySelector('.dn-proof__plate')?.classList.contains('is-plain')).toBe(false);

		// Save -> payload carries options.hide_when_empty: true.
		await page.getByRole('button', { name: 'Add to Home' }).click();
		await expect.poll(() => onsaved.mock.calls.length).toBe(1);
		const body = api.calls('POST /api/v3/custom-cards')[0]?.body as {
			definition: {
				bands: { columns: { blocks: { kind: string; options?: Record<string, unknown> }[] }[] }[];
			};
		};
		const savedNow = body.definition.bands[0]!.columns[0]!.blocks.find(
			(b) => b.kind === 'now_playing'
		);
		expect(savedNow?.options).toEqual({ hide_when_empty: true });
	});

	it('hides Hide when empty for static Kicker text and previews dashed stub when bound to an empty source', async () => {
		routes({
			'GET /api/v3/library/albums': { items: [], total: 0 }
		});
		await openStudio();
		await page.getByRole('button', { name: /^Blank/ }).click();

		// Add a Kicker (starts with static text "A short label"): Hide when empty is hidden.
		await page.getByRole('button', { name: 'Add block', exact: true }).click();
		await page.getByRole('button', { name: 'Kicker', exact: true }).click();
		expect(page.getByRole('checkbox', { name: 'Hide when empty' }).query()).toBeNull();

		// Add a source to the Kicker (defaults field to first field option) and clear static words.
		await page.getByRole('button', { name: 'New source' }).click();
		// Still hidden while static text is filled.
		expect(page.getByRole('checkbox', { name: 'Hide when empty' }).query()).toBeNull();
		await page.getByRole('textbox', { name: 'Words' }).fill('');

		// Now Hide when empty appears; toggling it previews the dashed Hidden when empty stub.
		const toggle = page.getByRole('checkbox', { name: 'Hide when empty' });
		await expect.element(toggle).toBeVisible();
		await toggle.click();
		await expect.element(page.getByText('Hidden when empty', { exact: true })).toBeVisible();
		expect(document.querySelector('.dn-vc-stub:not(.dn-vc-stub--live)')).not.toBeNull();
	});
});
