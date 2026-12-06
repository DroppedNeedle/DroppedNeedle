// The Code card editor in a real browser: both ways in, Run and its
// Console, the save, and a save refused because the card changed elsewhere.
import { page } from 'vitest/browser';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { apiError, fakeApi, type RouteData } from '$lib/test/api';
import { queryClient } from '$lib/queries/QueryClient';
import { renderWithQuery } from '$lib/test/render';
import { getTransferableCardFonts, resetCardFontCache } from '../bridge/fonts';
import { cardConsole } from '../console/log.svelte';
import { cardSafeStart } from '../runtime/safeStart.svelte';
import { SheetBar } from '../state/sheetBar.svelte';
import CodeCardView from './CodeCardView.svelte';

type Detail = RouteData<'GET /api/v3/custom-cards/{card_id}'>;

const card = (name: string, body: string, reads: string[] = []) =>
	[
		'<script type="application/json" id="dn-card">',
		JSON.stringify({ api: 1, name, sizes: ['half', 'full'], rows: [1, 2], reads }),
		'</script>',
		'<div id="out">loading</div>',
		'<script type="module">',
		body,
		'</script>'
	].join('\n');

function detail(html: string, revision = 3): Detail {
	return {
		id: 'cc_deck',
		scope: 'personal',
		kind: 'code',
		title: 'Hi-Fi Deck',
		description: '',
		stock: 'plain',
		default_width: 'half',
		default_rows: 1,
		revision,
		schema_version: 1,
		content_hash: `hash-${revision}`,
		source_kind: 'authored',
		capabilities: { reads: ['player.now'], sizes: ['half', 'full'], rows: [1, 2] },
		definition: { kind: 'code', html },
		created_at: 1,
		updated_at: 1
	};
}

function stubClipboard(text: string) {
	Object.defineProperty(navigator, 'clipboard', {
		value: {
			readText: vi.fn().mockResolvedValue(text),
			writeText: vi.fn().mockResolvedValue(undefined)
		},
		configurable: true
	});
}

beforeEach(async () => {
	window.sessionStorage.clear();
	cardSafeStart.reset();
	cardConsole.clearAll();
	resetCardFontCache();
	// the frame's fonts come from the web UI itself, read before the API is faked
	await getTransferableCardFonts();
	authStore.setUser(
		toAuthUser({
			id: 'maker',
			display_name: 'Ada',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'ada',
			username_display: 'ada'
		})
	);
});

afterEach(() => {
	window.sessionStorage.clear();
	cardSafeStart.reset();
});

it('takes an agent reply pasted anywhere, opens Trust with its receipt, runs it, and adds it', async () => {
	const html = card('Hi-Fi Deck', "dn.log('booted');", ['player.now']);
	const api = fakeApi({
		'POST /api/v3/custom-cards': (request) => ({
			...detail((request.body as { definition: { html: string } }).definition.html, 1),
			id: 'cc_new'
		})
	});
	const bar = new SheetBar();
	const onsaved = vi.fn();
	await renderWithQuery(CodeCardView, { bar, scope: 'personal', cspEnforced: true, onsaved });

	await expect.element(page.getByRole('button', { name: 'Start coding' })).toBeVisible();
	expect(bar.quiet).toBe(true);
	expect(bar.disabled).toBe(true);

	const clipboard = new DataTransfer();
	clipboard.setData(
		'text/plain',
		['Here is your card.', '```html', html, '```', 'Tell me what to change.'].join('\n')
	);
	window.dispatchEvent(new ClipboardEvent('paste', { clipboardData: clipboard }));

	await expect
		.element(page.getByRole('tab', { name: 'Trust' }))
		.toHaveAttribute('aria-selected', 'true');
	expect(bar.status).toBe('Took the HTML from your paste (2 lines of text around it left out).');
	await expect.element(page.getByRole('table', { name: /Hi-Fi Deck/ })).toBeVisible();
	await expect.element(page.getByText('Now playing')).toBeVisible();
	await expect.poll(() => document.querySelector('iframe.dn-code-iframe')).not.toBeNull();

	expect(bar.label).toBe('Add to Home');
	expect(bar.disabled).toBe(false);
	await bar.run();
	await expect.poll(() => onsaved.mock.calls.length).toBe(1);
	const sent = api.calls('POST /api/v3/custom-cards')[0]?.body as Record<string, unknown>;
	expect(sent).toMatchObject({
		kind: 'code',
		title: 'Hi-Fi Deck',
		default_width: 'half',
		default_rows: 1,
		definition: { kind: 'code', html }
	});
	expect(onsaved.mock.calls[0]?.[1]).toBe(true);
});

it('starts by hand on Code, and Run lints the code into the Console', async () => {
	fakeApi({});
	const bar = new SheetBar();
	await renderWithQuery(CodeCardView, {
		bar,
		scope: 'personal',
		cspEnforced: true,
		onsaved: vi.fn()
	});

	await page.getByText('Random album', { exact: true }).click();
	await expect.element(page.getByText('One shuffled album with its cover')).toBeVisible();
	await page.getByText('Blank shell', { exact: true }).click();
	await page.getByRole('button', { name: 'Start coding' }).click();

	await expect
		.element(page.getByRole('tab', { name: 'Code' }))
		.toHaveAttribute('aria-selected', 'true');
	expect(bar.status).toBe('Started from Blank shell. Edit, then Run (Cmd+Enter).');
	await expect.element(page.getByRole('tab', { name: 'Console (0)' })).toBeVisible();

	stubClipboard(
		card(
			'Fetcher',
			"await dn.read('library.stats').catch(() => {});\nconst answer = await fetch('/api/v3/me');"
		)
	);
	await page.getByRole('button', { name: 'Replace from paste' }).click();
	await expect.poll(() => bar.status).toBe('Replaced the code from your paste.');
	await page.getByRole('button', { name: /^Run/ }).click();
	expect(bar.status).toBe('1 error - see Console.');

	// the card's own fetch fails in the frame too, so the count may grow past the linter's one
	await page.getByRole('tab', { name: /^Console \(\d+\)$/ }).click();
	await expect
		.element(page.getByText('Line 7: fetch() is blocked. Use dn.feed or dn.plugin.'))
		.toBeVisible();
	// the bridge's refusal of a read the card never declared counts as a problem too
	await expect.element(page.getByText('Refused', { exact: true })).toBeVisible();
	await expect.element(page.getByRole('button', { name: 'Copy errors for agent' })).toBeEnabled();
	await page.getByRole('button', { name: 'Clear' }).click();
	await expect.element(page.getByText('No errors yet.')).toBeVisible();
});

it('never overwrites a card changed elsewhere: the save is refused and Reload takes the newer copy', async () => {
	const saved = card('Hi-Fi Deck', "dn.log('v3');", ['player.now']);
	let current = detail(saved, 3);
	const api = fakeApi({
		'GET /api/v3/custom-cards': () => ({
			items: [{ ...current, capabilities: current.capabilities }],
			limits: {
				max_personal: 20,
				max_house: 20,
				max_code_per_board: 4,
				max_definition_bytes: 131200
			}
		}),
		'GET /api/v3/custom-cards/{card_id}': () => current,
		'PUT /api/v3/custom-cards/{card_id}': apiError(409, 'STALE_REVISION', 'This card changed.')
	});
	const bar = new SheetBar();
	// the app's own client: the reload's effects refresh the queries the view reads
	await renderWithQuery(
		CodeCardView,
		{ bar, cardId: 'cc_deck', scope: 'personal', spots: 2, cspEnforced: true, onsaved: vi.fn() },
		{ client: queryClient }
	);

	await expect
		.element(page.getByRole('tab', { name: 'Code' }))
		.toHaveAttribute('aria-selected', 'true');
	expect(bar.label).toBe('Save card');
	expect(bar.status).toBe('Changes show in 2 spots.');
	expect(bar.disabled).toBe(true);

	stubClipboard(card('Hi-Fi Deck', "dn.log('mine');", ['player.now']));
	await page.getByRole('button', { name: 'Replace from paste' }).click();
	await expect.poll(() => bar.disabled).toBe(false);
	await bar.run();

	await expect.poll(() => bar.status).toBe('This card changed elsewhere. Reload it.');
	expect(bar.disabled).toBe(true);
	expect(bar.reload).not.toBeNull();
	// an edit sends only what the update takes: the server refuses any other field
	const sent = api.calls('PUT /api/v3/custom-cards/{card_id}')[0]?.body as Record<string, unknown>;
	expect(Object.keys(sent).sort()).toEqual([
		'default_rows',
		'default_width',
		'definition',
		'description',
		'expected_revision',
		'stock',
		'title'
	]);
	expect(sent.expected_revision).toBe(3);

	current = detail(card('Hi-Fi Deck', "dn.log('theirs');", ['player.now']), 4);
	await bar.reload?.();
	await expect.poll(() => bar.status).toBe('Reloaded the card as it is saved now.');
	expect(bar.reload).toBeNull();
	expect(bar.disabled).toBe(true);
});

it('runs no card while the page has no content-security policy', async () => {
	fakeApi({});
	const bar = new SheetBar();
	await renderWithQuery(CodeCardView, { bar, scope: 'personal', onsaved: vi.fn() });

	const clipboard = new DataTransfer();
	clipboard.setData('text/plain', card('Probe', "dn.log('ran');"));
	window.dispatchEvent(new ClipboardEvent('paste', { clipboardData: clipboard }));

	await expect
		.element(page.getByText('Code cards are paused because Content-Security-Policy is turned off.'))
		.toBeVisible();
	expect(document.querySelector('iframe')).toBeNull();
});

it('says so when the card to edit is gone', async () => {
	fakeApi({
		'GET /api/v3/custom-cards': {
			items: [],
			limits: {
				max_personal: 20,
				max_house: 20,
				max_code_per_board: 4,
				max_definition_bytes: 131200
			}
		}
	});
	const bar = new SheetBar();
	await renderWithQuery(CodeCardView, {
		bar,
		cardId: 'cc_gone',
		scope: 'personal',
		cspEnforced: true,
		onsaved: vi.fn()
	});

	await expect.element(page.getByText('This card is gone')).toBeVisible();
	expect(bar.status).toBe('This card is gone. It may have been deleted elsewhere.');
	expect(bar.disabled).toBe(true);
});

it("teaches this server's allowed routes and feeds, and marks on the receipt what a card cannot use", async () => {
	fakeApi({});
	const bar = new SheetBar();
	await renderWithQuery(CodeCardView, {
		bar,
		scope: 'personal',
		cspEnforced: true,
		onsaved: vi.fn(),
		pluginRoutes: [
			{
				plugin: 'home-assistant',
				method: 'POST',
				path: 'amp/power',
				description: 'Turns the amp on.',
				allowed: true,
				auth: 'user'
			},
			{ plugin: 'home-assistant', method: 'GET', path: 'amp/state', allowed: false, auth: 'user' }
		],
		namedFeeds: [{ slug: 'living-room-amp', format: 'json', description: 'Amp state.' }]
	});

	await page.getByText(/What's in it/).click();
	await expect
		.element(page.getByText(/home-assistant {2}POST amp\/power {2}Turns the amp on\./))
		.toBeVisible();
	await expect.element(page.getByText(/living-room-amp {2}JSON {2}Amp state\./)).toBeVisible();
	// a route an admin has not allowed is never taught
	expect(page.getByText(/amp\/state/).query()).toBeNull();

	const manifest = JSON.stringify({
		api: 1,
		name: 'Amp Deck',
		plugins: [
			{ plugin: 'home-assistant', method: 'POST', path: 'amp/power' },
			{ plugin: 'home-assistant', method: 'GET', path: 'amp/state' }
		],
		feeds: ['living-room-amp', 'weather']
	});
	const clipboard = new DataTransfer();
	clipboard.setData(
		'text/plain',
		`<script type="application/json" id="dn-card">${manifest}</script>\n<p>amp</p>`
	);
	window.dispatchEvent(new ClipboardEvent('paste', { clipboardData: clipboard }));

	const receipt = page.getByRole('table', { name: /Amp Deck/ });
	await expect.element(receipt).toBeVisible();
	await expect
		.element(receipt.getByRole('row', { name: /home-assistant: sends amp\/power/ }))
		.not.toHaveTextContent(/NOT ALLOWED/);
	await expect
		.element(receipt.getByRole('row', { name: /home-assistant: reads amp\/state/ }))
		.toHaveTextContent(/NOT ALLOWED/);
	await expect
		.element(receipt.getByRole('row', { name: /living-room-amp/ }))
		.not.toHaveTextContent(/UNAVAILABLE/);
	await expect
		.element(receipt.getByRole('row', { name: /^weather/ }))
		.toHaveTextContent(/UNAVAILABLE/);
	await expect.element(page.getByRole('link', { name: 'Allow it in Settings' })).toBeVisible();
});

it('expands the SDK cheat sheet without overflowing the editor pane horizontally', async () => {
	await page.viewport(1280, 800);
	fakeApi({});
	const bar = new SheetBar();
	await renderWithQuery(CodeCardView, {
		bar,
		scope: 'personal',
		cspEnforced: true,
		onsaved: vi.fn()
	});

	await page.getByRole('button', { name: 'Start coding' }).click();
	await expect.element(page.getByText('SDK cheat sheet')).toBeVisible();

	const live = document.querySelector<HTMLElement>('.dn-cc-live')!;
	const pane = document.querySelector<HTMLElement>('.dn-cc-pane')!;
	const beforeRight = pane.getBoundingClientRect().right;

	await page.getByText('SDK cheat sheet').click();
	await expect.element(page.getByText('dn.plugin.get(plugin, path)')).toBeVisible();

	const afterRect = pane.getBoundingClientRect();
	expect(afterRect.right).toBeLessThanOrEqual(beforeRight + 2);
	expect(pane.scrollWidth).toBeLessThanOrEqual(pane.clientWidth + 1);
	expect(live.scrollWidth).toBeLessThanOrEqual(live.clientWidth + 1);
	expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(window.innerWidth);
});
