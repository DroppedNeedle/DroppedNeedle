// Real Chromium sandbox proofs for CodeCardFrame against the compiled
// `runtime_shell.html` served with its full sealed HTTP Content-Security-Policy.

import { page } from 'vitest/browser';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, render } from 'vitest-browser-svelte';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import type { CardCapabilities } from '../queries/cards.svelte';
import { cardConsole } from '../console/log.svelte';
import { getTransferableCardFonts, resetCardFontCache } from '../bridge/fonts';
import { openAsCode } from '../studio/openAsCode';
import { TEMPLATES } from '../studio/templates';
import { fnv1a32, dayKey } from '../visual/seed';
import CodeCardFrame from './CodeCardFrame.svelte';
import { parseCodeCardManifest } from './manifest';
import CodeCardWidget from './CodeCardWidget.svelte';
import { cardSafeStart } from './safeStart.svelte';
import {
	FRAME_FAULT_NAVIGATION,
	FRAME_FAULT_TIMEOUT,
	FRAME_PAUSED_ALL,
	FRAME_PAUSED_CRASH
} from './theme';

function makeCaps(overrides: Partial<CardCapabilities> = {}): CardCapabilities {
	return {
		reads: ['library.stats'],
		does: ['play', 'open'],
		storage: false,
		plugins: [],
		feeds: [],
		settings: [],
		sizes: ['half'],
		rows: [1],
		uses_personal_sources: false,
		...overrides
	};
}

function makeCardHtml(scriptBody: string, markup = '<div id="out">loading</div>'): string {
	const manifest = JSON.stringify({
		api: 1,
		name: 'Sandbox Probe',
		reads: ['library.stats'],
		does: ['play']
	});
	return [
		`<script type="application/json" id="dn-card">${manifest}</script>`,
		markup,
		`<script type="module">${scriptBody}</script>`
	].join('\n');
}

beforeEach(() => {
	authStore.clear();
	window.sessionStorage.clear();
	cardSafeStart.reset();
	cardConsole.clearAll();
	resetCardFontCache();
});

afterEach(async () => {
	await cleanup();
	authStore.clear();
	window.sessionStorage.clear();
	cardSafeStart.reset();
});

it('isolates cookies, parent DOM, WebRTC, and fetches; exposes aligned dn SDK; gates undeclared player.now', async () => {
	const results = new Map<string, string>();
	const readMock = vi.fn(async () => ({ albums: 128 }));

	const html = makeCardHtml(`
		const logResult = (k, v) => dn.log(k + '=' + v);

		// 1. Opaque origin: document.cookie must throw or be inaccessible
		try {
			const c = document.cookie;
			logResult('cookie', c === '' ? 'empty' : 'leaked:' + c);
		} catch (e) {
			logResult('cookie', 'blocked:' + e.name);
		}

		// 2. Parent DOM isolation: window.parent.document must throw SecurityError
		try {
			void window.parent.document.title;
			logResult('parent', 'leaked');
		} catch (e) {
			logResult('parent', 'blocked:' + e.name);
		}

		// 3. connect-src 'none': fetch must be blocked by CSP
		try {
			await fetch('/api/v3/me');
			logResult('fetch', 'leaked');
		} catch (e) {
			logResult('fetch', 'blocked:' + e.name);
		}

		// 4. WebRTC globals removed as defense-in-depth
		logResult('webrtc', typeof window.RTCPeerConnection + ':' + typeof window.RTCDataChannel);

		// 5. SDK shape aligned with §3.3 (dn.spot string, dn.theme surface/reduced_motion)
		logResult('spot', typeof dn.spot + ':' + dn.spot);
		logResult('theme', dn.theme.surface + ':' + typeof dn.theme.reduced_motion);

		// 6. Undeclared player.now receives EMPTY_PLAYER_STATE
		logResult('player', dn.player.state.state + ':' + String(dn.player.state.track));

		// 7. Declared read succeeds via MessageChannel bridge
		const stats = await dn.read('library.stats');
		logResult('declared', String(stats.albums));

		// 8. Undeclared read rejects with code='undeclared'
		try {
			await dn.read('listening.recent');
			logResult('undeclared', 'leaked');
		} catch (e) {
			logResult('undeclared', 'rejected:' + e.code);
		}

		// 9. Unclicked action rejects with code='needs_click'
		try {
			await dn.player.play({ kind: 'album', id: 'alb-1' });
			logResult('unclicked', 'leaked');
		} catch (e) {
			logResult('unclicked', 'rejected:' + e.code);
		}
		logResult('done', '1');
	`);

	const onready = vi.fn();
	render(CodeCardFrame, {
		cardId: 'sandbox-probe-1',
		spotId: 'spot-1',
		title: 'Sandbox Probe',
		html,
		stock: 'bordered',
		width: 'half',
		rows: 1,
		look: 'medium',
		capabilities: makeCaps(),
		settings: {},
		eager: true,
		bridgeDeps: { read: readMock },
		onready
	});

	await expect.poll(() => onready.mock.calls.length, { timeout: 10_000 }).toBe(1);
	await expect
		.poll(() => cardConsole.lines('sandbox-probe-1').some((line) => line.message === 'done=1'), {
			timeout: 10_000
		})
		.toBe(true);

	for (const line of cardConsole.lines('sandbox-probe-1')) {
		if (line.level === 'log' && line.message.includes('=')) {
			const idx = line.message.indexOf('=');
			results.set(line.message.slice(0, idx), line.message.slice(idx + 1));
		}
	}

	expect(results.get('cookie')).toMatch(/^blocked:/);
	expect(results.get('parent')).toBe('blocked:SecurityError');
	expect(results.get('fetch')).toMatch(/^blocked:/);
	expect(results.get('webrtc')).toBe('undefined:undefined');
	expect(results.get('spot')).toBe('string:spot-1');
	expect(results.get('theme')).toBe('base:boolean');
	expect(results.get('player')).toBe('idle:null');
	expect(results.get('declared')).toBe('128');
	expect(results.get('undeclared')).toBe('rejected:undeclared');
	expect(results.get('unclicked')).toBe('rejected:needs_click');
	expect(readMock).toHaveBeenCalledTimes(1);

	const iframe = document.querySelector('iframe.dn-code-iframe');
	expect(iframe?.getAttribute('sandbox')).toBe('allow-scripts');
	expect(iframe?.getAttribute('referrerpolicy')).toBe('no-referrer');
});

it('signals ready immediately for async/polling cards without tripping the boot watchdog', async () => {
	const onready = vi.fn();
	const onfault = vi.fn();
	// Never-resolving top-level await simulates a long-running polling loop.
	const html = makeCardHtml(`
		dn.log('sync-started');
		setTimeout(() => {
			Promise.reject(new Error('late-async-boom'));
		}, 40);
		await new Promise(() => {});
	`);

	render(CodeCardFrame, {
		cardId: 'sandbox-async-1',
		spotId: 'spot-async',
		title: 'Async Polling Card',
		html,
		stock: 'plain',
		width: 'half',
		rows: 1,
		look: 'medium',
		capabilities: makeCaps(),
		settings: {},
		eager: true,
		bootTimeoutMs: 250,
		onready,
		onfault
	});

	await expect.poll(() => onready.mock.calls.length, { timeout: 5_000 }).toBe(1);
	// Late async error still surfaces to the host console after boot ready.
	await expect
		.poll(
			() =>
				cardConsole
					.lines('sandbox-async-1')
					.some((line) => line.level === 'error' && line.message.includes('late-async-boom')),
			{ timeout: 5_000 }
		)
		.toBe(true);
	expect(onfault).not.toHaveBeenCalled();
});

it('tears down the iframe and renders a fault plate if the card triggers a second load via navigation', async () => {
	const html = makeCardHtml(`
		setTimeout(() => {
			window.location.href = 'about:blank';
		}, 30);
	`);

	const onfault = vi.fn();
	render(CodeCardFrame, {
		cardId: 'sandbox-nav-1',
		spotId: 'spot-nav',
		title: 'Nav Probe',
		html,
		stock: 'plain',
		width: 'half',
		rows: 1,
		look: 'medium',
		capabilities: makeCaps(),
		settings: {},
		eager: true,
		// This test checks the second load: a slow first load must not count as a hang.
		bootTimeoutMs: 30_000,
		onfault
	});

	await expect.element(page.getByText(FRAME_FAULT_NAVIGATION), { timeout: 10_000 }).toBeVisible();
	expect(onfault).toHaveBeenCalledWith(FRAME_FAULT_NAVIGATION);
	expect(document.querySelector('iframe.dn-code-iframe')).toBeNull();
	await expect.element(page.getByRole('button', { name: 'Reload' })).toBeVisible();
});

it('tears down a frame that never signals ready when the boot watchdog expires and offers Reload', async () => {
	const onfault = vi.fn();

	render(CodeCardFrame, {
		cardId: 'sandbox-hang-1',
		spotId: 'spot-hang',
		title: 'Hang Probe',
		html: makeCardHtml(`dn.log('never');`),
		stock: 'plain',
		width: 'half',
		rows: 1,
		look: 'medium',
		capabilities: makeCaps(),
		settings: {},
		eager: true,
		runtimeUrl: '/api/v3/custom-cards/runtime?stall=1',
		bootTimeoutMs: 300,
		onfault
	});

	await expect.element(page.getByText(FRAME_FAULT_TIMEOUT), { timeout: 10_000 }).toBeVisible();
	expect(onfault).toHaveBeenCalledWith(FRAME_FAULT_TIMEOUT);
	expect(document.querySelector('iframe.dn-code-iframe')).toBeNull();
	await expect.element(page.getByRole('button', { name: 'Reload' })).toBeVisible();
});

it('pauses a spot with a leftover crash-loop breadcrumb and boots cleanly once Start is clicked', async () => {
	window.sessionStorage.setItem('dn:card-boot:spot-crash', '1');
	const onready = vi.fn();

	render(CodeCardFrame, {
		cardId: 'sandbox-crash-1',
		spotId: 'spot-crash',
		title: 'Crash Recovery',
		html: makeCardHtml(`dn.log('recovered');`),
		stock: 'plain',
		width: 'half',
		rows: 1,
		look: 'medium',
		capabilities: makeCaps(),
		settings: {},
		eager: true,
		onready
	});

	await expect.element(page.getByText(FRAME_PAUSED_CRASH)).toBeVisible();
	expect(document.querySelector('iframe.dn-code-iframe')).toBeNull();
	expect(onready).not.toHaveBeenCalled();

	await page.getByRole('button', { name: 'Start' }).click();
	await expect.poll(() => onready.mock.calls.length, { timeout: 10_000 }).toBe(1);
	expect(window.sessionStorage.getItem('dn:card-boot:spot-crash')).toBeNull();
});

it('permits dn.player.play when triggered by a real click inside the sandboxed iframe', async () => {
	const playMock = vi.fn(async () => undefined);
	const onready = vi.fn();

	const html = makeCardHtml(
		`
		const btn = document.getElementById('play-btn');
		btn.addEventListener('click', async () => {
			try {
				await dn.player.play({ kind: 'album', id: 'alb-99' }, { shuffle: true });
				dn.log('clicked=ok');
			} catch (e) {
				dn.log('clicked=err:' + e.code);
			}
		});
		`,
		`<button id="play-btn" class="dn-btn dn-btn--play">Play Album</button>`
	);

	render(CodeCardFrame, {
		cardId: 'sandbox-click-1',
		spotId: 'spot-click',
		title: 'Click Probe',
		html,
		stock: 'plain',
		width: 'half',
		rows: 1,
		look: 'medium',
		capabilities: makeCaps({ does: ['play'] }),
		settings: {},
		eager: true,
		bridgeDeps: { play: playMock },
		onready
	});

	await expect.poll(() => onready.mock.calls.length, { timeout: 10_000 }).toBe(1);

	const iframe = page.frameLocator(page.getByTitle('Click Probe'));
	await iframe.getByRole('button', { name: 'Play Album' }).click();

	await expect.poll(() => playMock.mock.calls.length, { timeout: 5_000 }).toBe(1);
	expect(playMock).toHaveBeenCalledWith(
		{ kind: 'album', id: 'alb-99' },
		true,
		expect.any(AbortSignal)
	);
	await expect
		.poll(
			() => cardConsole.lines('sandbox-click-1').some((line) => line.message === 'clicked=ok'),
			{ timeout: 5_000 }
		)
		.toBe(true);
});

it('rejects a forged user_gesture: true when the user clicks a host button outside the card', async () => {
	const playMock = vi.fn(async () => undefined);
	const onready = vi.fn();

	// Capture the SDK's MessagePort via MessagePort.prototype.postMessage and forge
	// a user_gesture: true play RPC every 600 ms (staying under the 2/s refill rate
	// so every attempt reaches assertGesture rather than rate_limited).
	const html = makeCardHtml(`
		let stolenPort = null;
		let seq = 1000;
		const origPost = MessagePort.prototype.postMessage;
		MessagePort.prototype.postMessage = function (...args) {
			stolenPort = this;
			return origPost.apply(this, args);
		};
		dn.log('hooked');
		setInterval(() => {
			if (!stolenPort) return;
			origPost.call(stolenPort, {
				type: 'dn:rpc',
				id: seq++,
				method: 'player.play',
				params: { ref: { kind: 'album', id: 'hijacked' }, shuffle: false, user_gesture: true }
			});
		}, 600);
	`);

	const outsideBtn = document.createElement('button');
	outsideBtn.textContent = 'Host Outside Action';
	document.body.appendChild(outsideBtn);

	try {
		render(CodeCardFrame, {
			cardId: 'sandbox-hijack-host',
			spotId: 'spot-hijack-host',
			title: 'Hijack Host Probe',
			html,
			stock: 'plain',
			width: 'half',
			rows: 1,
			look: 'medium',
			capabilities: makeCaps({ does: ['play'] }),
			settings: {},
			eager: true,
			bridgeDeps: { play: playMock },
			onready
		});

		await expect.poll(() => onready.mock.calls.length, { timeout: 10_000 }).toBe(1);

		// User clicks a host button OUTSIDE the card (activating top-level userActivation,
		// while document.activeElement is outsideBtn, NOT the iframe).
		await page.getByRole('button', { name: 'Host Outside Action' }).click();
		const needsClickAfterClick = cardConsole
			.lines('sandbox-hijack-host')
			.filter((line) => line.code === 'needs_click').length;

		await expect
			.poll(
				() =>
					cardConsole.lines('sandbox-hijack-host').filter((line) => line.code === 'needs_click')
						.length,
				{ timeout: 5_000 }
			)
			.toBeGreaterThan(needsClickAfterClick);
		expect(playMock).not.toHaveBeenCalled();
	} finally {
		outsideBtn.remove();
	}
});

it('rejects a forged user_gesture: true on Card A while the user clicks inside sibling Card B', async () => {
	const playMockA = vi.fn(async () => undefined);
	const playMockB = vi.fn(async () => undefined);
	const onreadyA = vi.fn();
	const onreadyB = vi.fn();

	// Forge every 600 ms so every attempt stays under the 2/s refill rate and hits assertGesture.
	const htmlA = makeCardHtml(`
		let stolenPort = null;
		let seq = 2000;
		const origPost = MessagePort.prototype.postMessage;
		MessagePort.prototype.postMessage = function (...args) {
			stolenPort = this;
			return origPost.apply(this, args);
		};
		dn.log('armed');
		setInterval(() => {
			if (!stolenPort) return;
			origPost.call(stolenPort, {
				type: 'dn:rpc',
				id: seq++,
				method: 'player.play',
				params: { ref: { kind: 'album', id: 'from-sibling' }, shuffle: false, user_gesture: true }
			});
		}, 600);
	`);

	const htmlB = makeCardHtml(
		`
		document.getElementById('sibling-play').addEventListener('click', async () => {
			await dn.player.play({ kind: 'album', id: 'legit-b' });
			dn.log('b=ok');
		});
		`,
		`<button id="sibling-play" class="dn-btn">Play From B</button>`
	);

	render(CodeCardFrame, {
		cardId: 'sandbox-sibling-a',
		spotId: 'spot-sibling-a',
		title: 'Sibling Card A',
		html: htmlA,
		stock: 'plain',
		width: 'half',
		rows: 1,
		look: 'medium',
		capabilities: makeCaps({ does: ['play'] }),
		settings: {},
		eager: true,
		bridgeDeps: { play: playMockA },
		onready: onreadyA
	});

	render(CodeCardFrame, {
		cardId: 'sandbox-sibling-b',
		spotId: 'spot-sibling-b',
		title: 'Sibling Card B',
		html: htmlB,
		stock: 'plain',
		width: 'half',
		rows: 1,
		look: 'medium',
		capabilities: makeCaps({ does: ['play'] }),
		settings: {},
		eager: true,
		bridgeDeps: { play: playMockB },
		onready: onreadyB
	});

	await expect.poll(() => onreadyA.mock.calls.length, { timeout: 10_000 }).toBe(1);
	await expect.poll(() => onreadyB.mock.calls.length, { timeout: 10_000 }).toBe(1);

	const iframeB = page.frameLocator(page.getByTitle('Sibling Card B'));
	await iframeB.getByRole('button', { name: 'Play From B' }).click();

	await expect.poll(() => playMockB.mock.calls.length, { timeout: 5_000 }).toBe(1);
	const needsClickAfterClick = cardConsole
		.lines('sandbox-sibling-a')
		.filter((line) => line.code === 'needs_click').length;

	await expect
		.poll(
			() =>
				cardConsole.lines('sandbox-sibling-a').filter((line) => line.code === 'needs_click').length,
			{ timeout: 5_000 }
		)
		.toBeGreaterThan(needsClickAfterClick);
	expect(playMockA).not.toHaveBeenCalled();
});

it('pauses all code cards under ?nocustomcards=1 until Start them is clicked', async () => {
	const originalHref = window.location.href;
	window.history.replaceState({}, '', '/?nocustomcards=1');
	cardSafeStart.refreshFromLocation();

	try {
		authStore.setUser(
			toAuthUser({
				id: 'safe-start-user',
				display_name: 'Ada',
				role: 'admin',
				email: null,
				avatar_url: null,
				username: 'ada',
				username_display: 'ada'
			})
		);
		// the frame's fonts come from the web UI itself, read before the API is faked
		await getTransferableCardFonts();

		const api = fakeApi({
			'GET /api/v3/custom-cards/{card_id}': {
				id: 'card-safe-1',
				scope: 'personal',
				kind: 'code',
				title: 'Safe Card',
				description: '',
				stock: 'plain',
				default_width: 'half',
				default_rows: 1,
				revision: 1,
				schema_version: 1,
				content_hash: 'h1',
				source_kind: 'authored',
				capabilities: makeCaps(),
				definition: { kind: 'code', html: makeCardHtml(`dn.log('started');`) },
				created_at: 1,
				updated_at: 1
			}
		});

		await renderWithQuery(CodeCardWidget, {
			cardId: 'card-safe-1',
			spotId: 'spot-safe-1',
			contentHash: 'h1',
			title: 'Safe Card',
			stock: 'plain',
			width: 'half',
			rows: 1,
			look: 'medium',
			capabilities: makeCaps(),
			settings: null,
			cspEnforced: true
		});

		await expect.element(page.getByText(FRAME_PAUSED_ALL)).toBeVisible();
		expect(api.calls('GET /api/v3/custom-cards/{card_id}')).toHaveLength(0);

		await page.getByRole('button', { name: 'Start them' }).click();
		await expect
			.poll(() => api.calls('GET /api/v3/custom-cards/{card_id}').length, { timeout: 10_000 })
			.toBe(1);
	} finally {
		await cleanup();
		window.history.replaceState({}, '', originalHref);
		cardSafeStart.reset();
		authStore.clear();
	}
});

it('reloads a fresh iframe cleanly when the html prop changes', async () => {
	const onready = vi.fn();
	const props = {
		cardId: 'sandbox-reload-1',
		spotId: 'spot-reload-1',
		title: 'Live Edit Card',
		html: makeCardHtml(`dn.log('version=1');`),
		stock: 'plain' as const,
		width: 'half' as const,
		rows: 1,
		look: 'medium' as const,
		capabilities: makeCaps(),
		settings: {},
		eager: true,
		onready
	};

	const view = await render(CodeCardFrame, props);
	await expect
		.poll(
			() => cardConsole.lines('sandbox-reload-1').some((line) => line.message === 'version=1'),
			{ timeout: 10_000 }
		)
		.toBe(true);

	await view.rerender({ ...props, html: makeCardHtml(`dn.log('version=2');`) });
	await expect
		.poll(
			() => cardConsole.lines('sandbox-reload-1').some((line) => line.message === 'version=2'),
			{ timeout: 10_000 }
		)
		.toBe(true);
	expect(onready.mock.calls.length).toBeGreaterThanOrEqual(2);
});

it('boots a Studio card opened as code, reading its shuffle by the day and drawing its cover', async () => {
	const pickTemplate = TEMPLATES.find((template) => template.id === 'pick');
	if (!pickTemplate) throw new Error('missing pick template');
	const html = openAsCode(pickTemplate.build({ artist: null }));
	const parsed = parseCodeCardManifest(html);
	if (!parsed.ok) throw new Error(parsed.message);
	const album = {
		id: 'alb-7',
		title: 'Kind of Blue',
		artist_name: 'Miles Davis',
		year: 1959,
		format: 'flac',
		track_count: 5,
		art_missing: false,
		release_group_mbid: null,
		guess_contradicted: false
	};
	const read = vi.fn(async () => ({ items: [album], total: 1 }));
	const cover = vi.fn(async (_ref: unknown) => null);
	const onready = vi.fn();
	render(CodeCardFrame, {
		cardId: 'ejected-pick',
		spotId: 'spot-ejected',
		title: parsed.manifest.name,
		html,
		stock: parsed.manifest.stock,
		width: 'half',
		rows: 1,
		look: 'medium',
		capabilities: parsed.manifest.capabilities,
		settings: {},
		eager: true,
		bridgeDeps: { read, cover },
		onready
	});

	await expect.poll(() => onready.mock.calls.length, { timeout: 10_000 }).toBe(1);
	await expect.poll(() => cover.mock.calls.length, { timeout: 10_000 }).toBe(1);
	expect(read).toHaveBeenCalledWith('library.albums', {
		limit: 1,
		sort: 'random',
		seed: fnv1a32(dayKey(new Date()))
	});
	expect(cover.mock.calls[0]?.[0]).toMatchObject({ kind: 'album', id: 'alb-7' });
	expect(cardConsole.lines('ejected-pick').filter((line) => line.level !== 'log')).toEqual([]);
});
