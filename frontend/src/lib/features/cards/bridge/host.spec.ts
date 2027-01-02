import { beforeEach, describe, expect, it, vi } from 'vitest';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { queryClient } from '$lib/queries/QueryClient';
import type { CardCapabilities } from '../queries/cards.svelte';
import { cardConsole } from '../console/log.svelte';
import { validateOpenPath } from './actions';
import { resolveCoverRoute } from './covers';
import { handleCardFeedRpc } from './feeds';
import { CARD_BRIDGE_HOST_SENTINEL, createCardBridgeHost } from './host.svelte';
import { handleCardPluginRpc } from './plugins';
import { getCardReadQueryOptions } from './reads';

function makeCaps(overrides: Partial<CardCapabilities> = {}): CardCapabilities {
	return {
		reads: ['library.stats'],
		does: ['play', 'open', 'favorite', 'rate', 'control'],
		storage: true,
		plugins: [],
		feeds: [],
		settings: [],
		sizes: ['half'],
		rows: [1],
		uses_personal_sources: false,
		...overrides
	};
}

beforeEach(() => {
	cardConsole.clearAll();
});

describe('createCardBridgeHost', () => {
	it('exports the home-budget sentinel marker', () => {
		expect(CARD_BRIDGE_HOST_SENTINEL).toBe('dn:card-bridge-host');
	});

	it('allows declared reads, rejects undeclared reads without spending tokens, and rejects unknown methods as undeclared', async () => {
		const clock = 1_000_000;
		const read = vi.fn(async () => ({ albums: 42 }));
		const host = createCardBridgeHost({
			cardId: 'card-1',
			capabilities: makeCaps({ reads: ['library.stats'] }),
			hasRecentHostGesture: () => true,
			deps: { read, now: () => clock }
		});

		// Unknown method returns undeclared (never failed)
		const unknown = await host.dispatchRpc(1, 'not.a.method', {});
		expect(unknown.response.type).toBe('dn:rpc:err');
		if (unknown.response.type === 'dn:rpc:err') {
			expect(unknown.response.error.code).toBe('undeclared');
		}

		// 12 undeclared reads must all return undeclared and NOT exhaust the 10-token read burst
		for (let i = 2; i < 14; i++) {
			const denied = await host.dispatchRpc(i, 'read', { id: 'listening.recent', params: {} });
			expect(denied.response.type).toBe('dn:rpc:err');
			if (denied.response.type === 'dn:rpc:err') {
				expect(denied.response.error.code).toBe('undeclared');
			}
		}

		const ok = await host.dispatchRpc(20, 'read', { id: 'library.stats', params: {} });
		expect(ok.response).toEqual({ type: 'dn:rpc:ok', id: 20, result: { albums: 42 } });
		expect(read).toHaveBeenCalledTimes(1);
		expect(cardConsole.lines('card-1').at(-1)?.code).toBe('undeclared');
	});

	it('requires BOTH in-frame user_gesture and host iframe gesture, and spends an action token on needs_click', async () => {
		let clock = 1_000_000;
		const play = vi.fn(async () => undefined);
		let recentGesture = false;
		const host = createCardBridgeHost({
			cardId: 'card-2',
			capabilities: makeCaps({ does: ['play'] }),
			hasRecentHostGesture: () => recentGesture,
			deps: { play, now: () => clock }
		});

		// Missing both (token 1)
		const r1 = await host.dispatchRpc(1, 'player.play', {
			ref: { kind: 'album', id: 'a1' },
			user_gesture: false
		});
		expect(r1.response.type).toBe('dn:rpc:err');
		if (r1.response.type === 'dn:rpc:err') expect(r1.response.error.code).toBe('needs_click');

		// Frame claims gesture, host never saw iframe focus/activation -> refused (token 2)
		const r2 = await host.dispatchRpc(2, 'player.play', {
			ref: { kind: 'album', id: 'a1' },
			user_gesture: true
		});
		expect(r2.response.type).toBe('dn:rpc:err');
		if (r2.response.type === 'dn:rpc:err') expect(r2.response.error.code).toBe('needs_click');

		// Host saw activation, frame did not -> refused (token 3)
		recentGesture = true;
		const r3 = await host.dispatchRpc(3, 'player.play', {
			ref: { kind: 'album', id: 'a1' },
			user_gesture: false
		});
		expect(r3.response.type).toBe('dn:rpc:err');
		if (r3.response.type === 'dn:rpc:err') expect(r3.response.error.code).toBe('needs_click');

		// 4th failed gesture attempt spends the 4th action burst token
		recentGesture = false;
		const r4 = await host.dispatchRpc(4, 'player.play', {
			ref: { kind: 'album', id: 'a1' },
			user_gesture: true
		});
		expect(r4.response.type).toBe('dn:rpc:err');
		if (r4.response.type === 'dn:rpc:err') expect(r4.response.error.code).toBe('needs_click');

		// 5th attempt is rate_limited because needs_click spent the action bucket
		recentGesture = true;
		const r5 = await host.dispatchRpc(5, 'player.play', {
			ref: { kind: 'album', id: 'a1' },
			user_gesture: true
		});
		expect(r5.response.type).toBe('dn:rpc:err');
		if (r5.response.type === 'dn:rpc:err') expect(r5.response.error.code).toBe('rate_limited');

		// After refill, both present -> succeeds
		clock += 5_000;
		const r6 = await host.dispatchRpc(6, 'player.play', {
			ref: { kind: 'album', id: 'a1' },
			shuffle: false,
			user_gesture: true
		});
		expect(r6.response).toEqual({ type: 'dn:rpc:ok', id: 6, result: undefined });
		expect(play).toHaveBeenCalledTimes(1);
	});

	it('enforces general RPC burst (10), separate cover burst (24), action burst (4), and concurrency cap (4)', async () => {
		let clock = 1_000_000;
		const read = vi.fn(async () => ({ ok: true }));
		const control = vi.fn();
		const cover = vi.fn(async () => ({ mime: 'image/webp', buffer: new Uint8Array([1]).buffer }));
		const host = createCardBridgeHost({
			cardId: 'card-3',
			capabilities: makeCaps({ reads: ['library.stats'], does: ['control'] }),
			hasRecentHostGesture: () => true,
			deps: { read, control, cover, now: () => clock }
		});

		// Action burst of 4 passes, 5th is rate_limited
		for (let i = 1; i <= 4; i++) {
			const res = await host.dispatchRpc(i, 'player.toggle', { user_gesture: true });
			expect(res.response.type).toBe('dn:rpc:ok');
		}
		const fifthAction = await host.dispatchRpc(5, 'player.toggle', { user_gesture: true });
		expect(fifthAction.response.type).toBe('dn:rpc:err');
		if (fifthAction.response.type === 'dn:rpc:err') {
			expect(fifthAction.response.error.code).toBe('rate_limited');
		}

		// Refill, then fetch 16 covers -> all pass without starving the 10-token read burst
		clock += 600_000;
		for (let i = 100; i < 116; i++) {
			const res = await host.dispatchRpc(i, 'cover', {
				ref: { kind: 'album', id: `a${i}` },
				size: 250
			});
			expect(res.response.type).toBe('dn:rpc:ok');
		}
		for (let i = 10; i < 20; i++) {
			const res = await host.dispatchRpc(i, 'read', { id: 'library.stats' });
			expect(res.response.type).toBe('dn:rpc:ok');
		}
		const eleventh = await host.dispatchRpc(20, 'read', { id: 'library.stats' });
		expect(eleventh.response.type).toBe('dn:rpc:err');
		if (eleventh.response.type === 'dn:rpc:err') {
			expect(eleventh.response.error.code).toBe('rate_limited');
		}

		// Concurrency cap of 4 in-flight requests
		clock += 600_000;
		const resolvers: Array<() => void> = [];
		const slowHost = createCardBridgeHost({
			cardId: 'card-4',
			capabilities: makeCaps({ reads: ['library.stats'] }),
			hasRecentHostGesture: () => true,
			deps: {
				read: () =>
					new Promise((resolve) => {
						resolvers.push(() => resolve({ done: true }));
					}),
				now: () => clock
			}
		});
		const p1 = slowHost.dispatchRpc(1, 'read', { id: 'library.stats' });
		const p2 = slowHost.dispatchRpc(2, 'read', { id: 'library.stats' });
		const p3 = slowHost.dispatchRpc(3, 'read', { id: 'library.stats' });
		const p4 = slowHost.dispatchRpc(4, 'read', { id: 'library.stats' });
		const p5 = await slowHost.dispatchRpc(5, 'read', { id: 'library.stats' });
		expect(p5.response.type).toBe('dn:rpc:err');
		if (p5.response.type === 'dn:rpc:err') {
			expect(p5.response.error.code).toBe('rate_limited');
		}
		resolvers.forEach((fn) => fn());
		await Promise.all([p1, p2, p3, p4]);
	});

	it('times out hung host RPCs so in-flight slots are freed cleanly', async () => {
		const host = createCardBridgeHost({
			cardId: 'card-timeout',
			capabilities: makeCaps({ reads: ['library.stats'] }),
			hasRecentHostGesture: () => true,
			rpcTimeoutMs: 25,
			deps: { read: () => new Promise(() => {}) }
		});

		const timedOut = await host.dispatchRpc(1, 'read', { id: 'library.stats' });
		expect(timedOut.response.type).toBe('dn:rpc:err');
		if (timedOut.response.type === 'dn:rpc:err') {
			expect(timedOut.response.error.code).toBe('failed');
		}
	});

	it('enforces 64 KiB request limit and 512 KiB response limit', async () => {
		const bigPayload = 'x'.repeat(70 * 1024);
		const hugeResponse = 'y'.repeat(550 * 1024);
		const host = createCardBridgeHost({
			cardId: 'card-5',
			capabilities: makeCaps({ reads: ['library.stats'] }),
			hasRecentHostGesture: () => true,
			deps: { read: async () => ({ huge: hugeResponse }) }
		});

		const reqTooBig = await host.dispatchRpc(1, 'read', {
			id: 'library.stats',
			params: { pad: bigPayload }
		});
		expect(reqTooBig.response.type).toBe('dn:rpc:err');
		if (reqTooBig.response.type === 'dn:rpc:err') {
			expect(reqTooBig.response.error.code).toBe('too_big');
		}

		const resTooBig = await host.dispatchRpc(2, 'read', { id: 'library.stats' });
		expect(resTooBig.response.type).toBe('dn:rpc:err');
		if (resTooBig.response.type === 'dn:rpc:err') {
			expect(resTooBig.response.error.code).toBe('too_big');
		}
	});

	it('rejects undeclared storage, plugin, and feed calls', async () => {
		const host = createCardBridgeHost({
			cardId: 'card-6',
			capabilities: makeCaps({ storage: false, plugins: [], feeds: [] }),
			hasRecentHostGesture: () => true
		});

		const storageErr = await host.dispatchRpc(1, 'storage.get', { key: 'k' });
		expect(storageErr.response.type).toBe('dn:rpc:err');
		if (storageErr.response.type === 'dn:rpc:err') {
			expect(storageErr.response.error.code).toBe('undeclared');
		}

		const pluginErr = await host.dispatchRpc(2, 'plugin.get', { plugin: 'radio', path: 'now' });
		expect(pluginErr.response.type).toBe('dn:rpc:err');
		if (pluginErr.response.type === 'dn:rpc:err') {
			expect(pluginErr.response.error.code).toBe('undeclared');
		}

		const feedErr = await host.dispatchRpc(3, 'feed', { slug: 'news' });
		expect(feedErr.response.type).toBe('dn:rpc:err');
		if (feedErr.response.type === 'dn:rpc:err') {
			expect(feedErr.response.error.code).toBe('undeclared');
		}
	});

	it('transfers cover ArrayBuffers with numeric 250/500 sizes and rejects traversal IDs', async () => {
		const buf = new Uint8Array([1, 2, 3, 4]).buffer;
		const coverMock = vi.fn(async () => ({ mime: 'image/webp', buffer: buf }));
		const host = createCardBridgeHost({
			cardId: 'card-7',
			capabilities: makeCaps(),
			hasRecentHostGesture: () => false,
			deps: { cover: coverMock }
		});
		const res = await host.dispatchRpc(1, 'cover', {
			ref: { kind: 'album', id: 'a1' },
			size: 500
		});
		expect(res.response.type).toBe('dn:rpc:ok');
		expect(res.transfer).toEqual([buf]);
		expect(coverMock).toHaveBeenCalledWith(
			{ kind: 'album', id: 'a1' },
			500,
			expect.any(AbortSignal)
		);

		expect(resolveCoverRoute({ kind: 'album', id: '..' }, 250)).toBeNull();
		expect(resolveCoverRoute({ kind: 'album', id: '.' }, 250)).toBeNull();
		expect(resolveCoverRoute({ kind: 'album', id: '%2e%2e' }, 250)).toBeNull();
	});

	it('gates plugin.post and plugin.delete on user gesture while plugin.get stays read-only', async () => {
		const pluginMock = vi.fn(async () => ({ ok: true }));
		let recentGesture = false;
		const host = createCardBridgeHost({
			cardId: 'card-plugin-gesture',
			capabilities: makeCaps({
				plugins: [
					{ plugin: 'toy', method: 'GET', path: 'stats' },
					{ plugin: 'toy', method: 'POST', path: 'trigger' },
					{ plugin: 'toy', method: 'DELETE', path: 'cache/item' }
				]
			}),
			hasRecentHostGesture: () => recentGesture,
			deps: { plugin: pluginMock }
		});

		// plugin.get works without a user gesture
		const getRes = await host.dispatchRpc(1, 'plugin.get', {
			plugin: 'toy',
			path: 'stats',
			query: { window: '7d' }
		});
		expect(getRes.response).toEqual({ type: 'dn:rpc:ok', id: 1, result: { ok: true } });

		// plugin.post and plugin.delete require both frame + host gesture
		const postDenied = await host.dispatchRpc(2, 'plugin.post', {
			plugin: 'toy',
			path: 'trigger',
			body: { go: true },
			user_gesture: true
		});
		expect(postDenied.response.type).toBe('dn:rpc:err');
		if (postDenied.response.type === 'dn:rpc:err') {
			expect(postDenied.response.error.code).toBe('needs_click');
		}

		recentGesture = true;
		const postOk = await host.dispatchRpc(3, 'plugin.post', {
			plugin: 'toy',
			path: 'trigger',
			body: { go: true },
			user_gesture: true
		});
		expect(postOk.response.type).toBe('dn:rpc:ok');

		const delOk = await host.dispatchRpc(4, 'plugin.delete', {
			plugin: 'toy',
			path: 'cache/item',
			user_gesture: true
		});
		expect(delOk.response.type).toBe('dn:rpc:ok');
		expect(pluginMock).toHaveBeenCalledTimes(3);
	});
});

describe('handleCardPluginRpc and handleCardFeedRpc', () => {
	beforeEach(() => {
		queryClient.clear();
		vi.restoreAllMocks();
	});

	it('sends X-DN-Card-Request: 1 on allowlisted plugin routes and hides 403/404 behind uniform unavailable', async () => {
		const getSpy = vi.spyOn(api.v3, 'GET');
		const postSpy = vi.spyOn(api.v3, 'POST');

		getSpy.mockImplementation((async (url: string) => {
			if (url.endsWith('/plugins/card-routes')) {
				return {
					routes: [
						{
							key: 'toy:GET:stats/daily',
							plugin: 'toy',
							display_name: 'Toy',
							method: 'GET',
							path: 'stats/daily',
							description: 'Daily stats',
							auth: 'user',
							rate_limit_per_minute: 60,
							allowed: true
						},
						{
							key: 'toy:POST:trigger',
							plugin: 'toy',
							display_name: 'Toy',
							method: 'POST',
							path: 'trigger',
							description: 'Trigger',
							auth: 'user',
							rate_limit_per_minute: 10,
							allowed: true
						},
						{
							key: 'toy:GET:off',
							plugin: 'toy',
							display_name: 'Toy',
							method: 'GET',
							path: 'off',
							description: 'Not allowed',
							auth: 'user',
							rate_limit_per_minute: 60,
							allowed: false
						}
					]
				};
			}
			return { plays: 99 };
		}) as unknown as typeof api.v3.GET);

		postSpy.mockRejectedValueOnce(new ApiError(403, 'Admin role required', 'FORBIDDEN'));

		// Multi-segment subpath keeps literal slashes and sends X-DN-Card-Request: 1
		const data = await handleCardPluginRpc({
			plugin: 'toy',
			method: 'GET',
			path: 'stats/daily',
			query: { days: 7 }
		});
		expect(data).toEqual({ plays: 99 });
		expect(getSpy).toHaveBeenLastCalledWith('/api/v3/plugins/ext/toy/stats/daily?days=7', {
			headers: { 'X-DN-Card-Request': '1' }
		});

		// Unlisted and allowed=false routes both produce identical unavailable error (zero oracle)
		await expect(
			handleCardPluginRpc({ plugin: 'toy', method: 'GET', path: 'off' })
		).rejects.toMatchObject({
			code: 'unavailable',
			message: 'This plugin route is not available.'
		});
		await expect(
			handleCardPluginRpc({ plugin: 'ghost', method: 'GET', path: 'missing' })
		).rejects.toMatchObject({
			code: 'unavailable',
			message: 'This plugin route is not available.'
		});

		// Upstream 403 maps to the exact same uniform unavailable error
		await expect(
			handleCardPluginRpc({ plugin: 'toy', method: 'POST', path: 'trigger', body: { ok: 1 } })
		).rejects.toMatchObject({
			code: 'unavailable',
			message: 'This plugin route is not available.'
		});
		expect(postSpy).toHaveBeenCalledWith(
			'/api/v3/plugins/ext/toy/trigger',
			{ ok: 1 },
			{ headers: { 'X-DN-Card-Request': '1' } }
		);
	});

	it('fetches named feeds via TanStack Query and maps 404/403/502/422 cleanly', async () => {
		const getSpy = vi.spyOn(api.v3, 'GET');
		getSpy.mockResolvedValueOnce({
			format: 'json',
			data: { tracks: 12 },
			fetched_at: 1_700_000_000_000
		} as never);

		const ok = await handleCardFeedRpc('vinyl-news');
		expect(ok).toEqual({
			format: 'json',
			data: { tracks: 12 },
			fetched_at: 1_700_000_000_000
		});
		expect(getSpy).toHaveBeenCalledWith('/api/v3/custom-cards/feeds/vinyl-news/data', {
			signal: expect.any(AbortSignal)
		});

		getSpy.mockRejectedValueOnce(new ApiError(404, 'Not found', 'NOT_FOUND'));
		await expect(handleCardFeedRpc('hidden-feed')).rejects.toMatchObject({
			code: 'unavailable',
			message: 'This feed is not available.'
		});

		getSpy.mockRejectedValueOnce(new ApiError(403, 'Code cards off', 'CODE_CARDS_FORBIDDEN'));
		await expect(handleCardFeedRpc('policy-off-feed')).rejects.toMatchObject({
			code: 'unavailable',
			message: 'This feed is not available.'
		});

		getSpy.mockRejectedValueOnce(
			new ApiError(
				422,
				'The configured feed exceeded the 256 KiB response size limit.',
				'FEED_TOO_LARGE'
			)
		);
		await expect(handleCardFeedRpc('huge-feed')).rejects.toMatchObject({
			code: 'too_big'
		});
	});
});

describe('validateOpenPath', () => {
	it('allows the exact singular SPA route allowlist', () => {
		for (const allowed of [
			'/library',
			'/library/albums',
			'/album/abc-123',
			'/artist/mbid-1',
			'/playlists/p1',
			'/discover',
			'/following',
			'/requests',
			'/downloads',
			'/your-year/2026',
			'/genre/ambient',
			'/popular',
			'/trending',
			'/your-top',
			'/search?q=boards'
		]) {
			expect(validateOpenPath(allowed)).toBe(allowed);
		}
	});

	it('rejects /api/, /settings/, schemes, protocol-relative URLs, raw and encoded dot traversal, and newlines', () => {
		for (const bad of [
			'/api/v3/me',
			'/settings',
			'/settings?tab=security',
			'/login',
			'/profile',
			'//evil.example/library',
			'https://evil.example/library',
			'javascript:alert(1)',
			'/library/../settings',
			'/album/%2e%2e/settings',
			'/album/.%2E/api/v3/me/listening-history',
			'/album/%2e./settings',
			'/library/%2E%2E/login',
			'/album/%2fsettings',
			'/album/1\nLocation: evil',
			''
		]) {
			expect(() => validateOpenPath(bad)).toThrow();
		}
	});
});

describe('getCardReadQueryOptions', () => {
	it("tells a card that an artist the library doesn't hold is unavailable", () => {
		const read = getCardReadQueryOptions('library.artist', { id: 'gone' }, 'u1');
		expect(() => read?.select?.(null)).toThrow(expect.objectContaining({ code: 'unavailable' }));
	});

	it('reuses canonical feature keys with scope prefix and keeps card-only reads scoped by feed id', () => {
		expect(getCardReadQueryOptions('library.stats', {}, 'u1')?.queryKey).toEqual([
			'user:u1',
			'library',
			'catalog',
			'stats'
		]);
		expect(getCardReadQueryOptions('library.artist', { id: 'a1' }, 'u1')?.queryKey).toEqual([
			'user:u1',
			'library',
			'catalog',
			'artist-detail',
			'a1'
		]);
		expect(getCardReadQueryOptions('library.artist_gap', { id: 'a1' }, 'u1')?.queryKey).toEqual([
			'user:u1',
			'library',
			'catalog',
			'artist-gap',
			'a1'
		]);
		expect(
			getCardReadQueryOptions('library.artist_gap', { id: 'a1', limit: 10 }, 'u1')?.queryKey
		).toEqual(['user:u1', 'cards', 'read', 'library.artist_gap', { id: 'a1', limit: 10 }]);
		expect(getCardReadQueryOptions('following.concerts', { limit: 3 }, 'u1')?.queryKey).toEqual([
			'user:u1',
			'following',
			'concerts'
		]);
		expect(getCardReadQueryOptions('requests.mine', { limit: 5 }, 'u1')?.queryKey).toEqual([
			'user:u1',
			'requests',
			'active-mine'
		]);
		expect(getCardReadQueryOptions('discover.week', {}, 'u1')?.queryKey).toEqual([
			'user:u1',
			'discover',
			'week'
		]);
		expect(getCardReadQueryOptions('discover.later', { limit: 4 }, 'u1')?.queryKey).toEqual([
			'user:u1',
			'discover',
			'later'
		]);
		expect(getCardReadQueryOptions('smart_playlists.list', {}, 'u1')?.queryKey).toEqual([
			'user:u1',
			'playlists',
			'smart-list'
		]);
		expect(getCardReadQueryOptions('playlists.tracks', { id: 'p1' }, 'u1')?.queryKey).toEqual([
			'user:u1',
			'playlists',
			'detail',
			'p1'
		]);
		expect(getCardReadQueryOptions('listening.recent', {}, 'u1')?.queryKey).toEqual([
			'user:u1',
			'home',
			'page'
		]);
		expect(getCardReadQueryOptions('library.albums', { limit: 4 }, 'u1')?.queryKey[0]).toBe(
			'user:u1'
		);
		expect(getCardReadQueryOptions('library.albums', { limit: 4 }, undefined)?.queryKey[0]).toBe(
			'signed-out'
		);
		expect(getCardReadQueryOptions('player.now', {}, 'u1')).toBeNull();
	});
});
