// Host-side bridge handler for `dn.plugin.{get,post,delete}`.
// Checks the viewer's allowlisted card routes first, calls the typed plugin
// extension route with `X-DN-Card-Request: 1`, and maps 403/404/unlisted
// routes to a uniform `unavailable` error so cards get zero existence oracle.

import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3, withRawQuery } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { queryClient } from '$lib/queries/QueryClient';
import { CardQueryKeyFactory } from '$lib/queries/featureKeys';
import { STALE_DEFAULT } from '$lib/queries/staleTime';
import { authStore } from '$lib/stores/authStore.svelte';
import { CardBridgeError } from './errors';

type PluginCardRoutesResponse = components['schemas']['PluginCardRoutesResponse'];

const PLUGIN_NAME_RE = /^[a-z0-9][a-z0-9-]{0,31}$/;
const ROUTE_PATH_RE = /^[a-z0-9][a-z0-9/_-]{0,63}$/;
const UNIFORM_UNAVAILABLE_MESSAGE = 'This plugin route is not available.';
const CARD_REQUEST_HEADERS = { 'X-DN-Card-Request': '1' } as const;

export interface PluginRpcRequest {
	plugin: string;
	method: 'GET' | 'POST' | 'DELETE';
	path: string;
	query?: Record<string, string | number | boolean>;
	body?: unknown;
}

function isValidPluginName(name: string): boolean {
	return PLUGIN_NAME_RE.test(name);
}

function isValidPluginPath(path: string): boolean {
	if (!ROUTE_PATH_RE.test(path)) return false;
	if (path.endsWith('/') || path.includes('//')) return false;
	return path.split('/').every((seg) => seg.length > 0 && seg !== '.' && seg !== '..');
}

function sanitizeQuery(
	raw: Record<string, string | number | boolean> | undefined
): Record<string, string | number | boolean> | undefined {
	if (!raw) return undefined;
	const clean: Record<string, string | number | boolean> = {};
	let count = 0;
	for (const [k, v] of Object.entries(raw)) {
		if (count >= 32) break;
		if (!k || k.length > 64) continue;
		if (typeof v === 'string') {
			clean[k] = v.slice(0, 512);
			count += 1;
		} else if (typeof v === 'number' && Number.isFinite(v)) {
			clean[k] = v;
			count += 1;
		} else if (typeof v === 'boolean') {
			clean[k] = v;
			count += 1;
		}
	}
	return count > 0 ? clean : undefined;
}

function mapPluginError(err: unknown): never {
	if (err instanceof CardBridgeError) throw err;
	if (err instanceof ApiError) {
		if (err.status === 403 || err.status === 404) {
			throw new CardBridgeError('unavailable', UNIFORM_UNAVAILABLE_MESSAGE);
		}
		if (err.status === 429) {
			throw new CardBridgeError(
				'rate_limited',
				'This plugin route is rate limited. Wait a moment and try again.'
			);
		}
		if (err.status === 413) {
			throw new CardBridgeError('too_big', 'Plugin request body is too large.');
		}
		if (err.status === 502 || err.status === 503) {
			throw new CardBridgeError('unavailable', UNIFORM_UNAVAILABLE_MESSAGE);
		}
		throw new CardBridgeError('failed', err.message || 'Plugin request failed.');
	}
	throw new CardBridgeError(
		'failed',
		err instanceof Error ? err.message || 'Plugin request failed.' : 'Plugin request failed.'
	);
}

async function fetchViewerCardRoutes(): Promise<PluginCardRoutesResponse> {
	const uid = authStore.user?.id;
	return queryClient.fetchQuery({
		queryKey: CardQueryKeyFactory.pluginRoutes(uid),
		staleTime: STALE_DEFAULT,
		queryFn: ({ signal }) => api.v3.GET(v3('/api/v3/plugins/card-routes'), { signal })
	});
}

export async function handleCardPluginRpc(req: PluginRpcRequest): Promise<unknown> {
	if (!isValidPluginName(req.plugin) || !isValidPluginPath(req.path)) {
		throw new CardBridgeError('unavailable', UNIFORM_UNAVAILABLE_MESSAGE);
	}

	let catalog: PluginCardRoutesResponse;
	try {
		catalog = await fetchViewerCardRoutes();
	} catch (err) {
		mapPluginError(err);
	}

	const matched = catalog.routes.find(
		(route) =>
			route.plugin === req.plugin &&
			route.method === req.method &&
			route.path === req.path &&
			route.allowed
	);
	if (!matched) {
		throw new CardBridgeError('unavailable', UNIFORM_UNAVAILABLE_MESSAGE);
	}

	const rawEndpoint = v3('/api/v3/plugins/ext/{name}/{subpath}', {
		path: { name: req.plugin, subpath: req.path }
	});
	// `req.path` is already validated against `^[a-z0-9][a-z0-9/_-]{0,63}$` with no
	// traversal segments; restore path separators so reverse proxies and Axum
	// match multi-segment subpaths identically.
	const endpoint = withRawQuery(
		rawEndpoint.replace(/%2F/gi, '/') as typeof rawEndpoint,
		sanitizeQuery(req.query)
	);

	try {
		switch (req.method) {
			case 'GET':
				return (await api.v3.GET(endpoint, { headers: CARD_REQUEST_HEADERS })) as unknown;
			case 'POST':
				return (await api.v3.POST(endpoint, (req.body ?? {}) as never, {
					headers: CARD_REQUEST_HEADERS
				})) as unknown;
			case 'DELETE':
				return (await api.v3.DELETE(endpoint, req.body as never, {
					headers: CARD_REQUEST_HEADERS
				})) as unknown;
		}
	} catch (err) {
		mapPluginError(err);
	}
}
