// Host-side RPC bridge for sandboxed Code Cards.
// Enforces manifest capability declarations, dual click-gesture gating,
// per-card token buckets (30/min burst 10 general RPCs, 60/min burst 24 covers,
// 2/s burst 4 actions, max 4 in flight), host-side timeouts, log caps, and
// payload size limits (64 KiB request, 512 KiB response).

import { SvelteSet } from 'svelte/reactivity';
import { cardConsole } from '../console/log.svelte';
import type { CardAction, CardCapabilities } from '../queries/cards.svelte';
import { isCanonicalReadId, type CanonicalReadId } from '../runtime/manifest';
import {
	CARD_MAX_CONCURRENT_RPCS,
	CARD_MAX_REQUEST_BYTES,
	CARD_MAX_RESPONSE_BYTES,
	CARD_RPC_TIMEOUT_MS,
	type CardErrorCode,
	type CardRpcMethod,
	type DnCoverResponse,
	type DnCoverSize,
	type DnEntityRef,
	type FrameToHostMessage,
	type HostToFrameMessage
} from '../runtime/protocol';
import {
	executeCardFavorite,
	executeCardOpen,
	executeCardRate,
	executePlayerControl,
	executePlayerPlay,
	executePlayerQueue
} from './actions';
import { fetchCardCover, normalizeCoverSize } from './covers';
import { CardBridgeError, toCardRpcError } from './errors';
import { handleCardFeedRpc } from './feeds';
import { handleCardPluginRpc } from './plugins';
import { executeCardRead } from './reads';
import { handleCardStorageRpc } from './storage';

/** Budget sentinel checked by `frontend/scripts/home-budget.mjs` (`KEPT_OFF`). */
export const CARD_BRIDGE_HOST_SENTINEL = 'dn:card-bridge-host';

const GENERAL_BUCKET_CAPACITY = 10;
const GENERAL_REFILL_PER_MS = 30 / 60_000;
const COVER_BUCKET_CAPACITY = 24;
const COVER_REFILL_PER_MS = 60 / 60_000;
const ACTION_BUCKET_CAPACITY = 4;
const ACTION_REFILL_PER_MS = 2 / 1_000;
const LOG_BUCKET_CAPACITY = 30;
const LOG_REFILL_PER_MS = 30 / 1_000;
const MAX_HOST_LOG_ARGS = 12;
const MAX_HOST_LOG_CHARS = 1024;
const MAX_HOST_STACK_CHARS = 4096;

interface TokenBucket {
	tokens: number;
	lastRefill: number;
	capacity: number;
	refillPerMs: number;
}

function createBucket(capacity: number, refillPerMs: number, now: number): TokenBucket {
	return { tokens: capacity, lastRefill: now, capacity, refillPerMs };
}

function takeToken(bucket: TokenBucket, now: number): boolean {
	const elapsed = Math.max(0, now - bucket.lastRefill);
	if (elapsed > 0) {
		bucket.tokens = Math.min(bucket.capacity, bucket.tokens + elapsed * bucket.refillPerMs);
		bucket.lastRefill = now;
	}
	if (bucket.tokens < 1) return false;
	bucket.tokens -= 1;
	return true;
}

function utf8JsonBytes(value: unknown): number {
	if (value === undefined) return 0;
	const encoded = JSON.stringify(value);
	if (!encoded) return 0;
	return new TextEncoder().encode(encoded).length;
}

function isObject(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function clampText(raw: unknown, maxLen: number): string {
	const text = typeof raw === 'string' ? raw : String(raw ?? '');
	return text.length > maxLen ? `${text.slice(0, maxLen)}...` : text;
}

function withTimeout<T>(promise: Promise<T>, timeoutMs: number, label: string): Promise<T> {
	let timer: ReturnType<typeof setTimeout> | undefined;
	const timeout = new Promise<never>((_, reject) => {
		timer = setTimeout(() => {
			reject(new CardBridgeError('failed', `Card request '${label}' timed out.`));
		}, timeoutMs);
	});
	return Promise.race([promise, timeout]).finally(() => {
		if (timer !== undefined) clearTimeout(timer);
	});
}

const KNOWN_RPC_METHODS: ReadonlySet<string> = new Set<CardRpcMethod>([
	'read',
	'feed',
	'plugin.get',
	'plugin.post',
	'plugin.delete',
	'player.play',
	'player.queue',
	'player.toggle',
	'player.next',
	'player.previous',
	'player.seek',
	'open',
	'favorite',
	'rate',
	'storage.get',
	'storage.set',
	'storage.delete',
	'storage.list',
	'storage.clear',
	'cover'
]);

const ACTION_METHODS = new Set<CardRpcMethod>([
	'player.play',
	'player.queue',
	'player.toggle',
	'player.next',
	'player.previous',
	'player.seek',
	'open',
	'favorite',
	'rate',
	'plugin.post',
	'plugin.delete'
]);

const METHOD_REQUIRED_ACTION: Partial<Record<CardRpcMethod, CardAction>> = {
	'player.play': 'play',
	'player.queue': 'queue',
	'player.toggle': 'control',
	'player.next': 'control',
	'player.previous': 'control',
	'player.seek': 'control',
	open: 'open',
	favorite: 'favorite',
	rate: 'rate'
};

export interface CardBridgeDeps {
	read: (id: CanonicalReadId, params: Record<string, unknown>) => Promise<unknown>;
	feed: (slug: string) => Promise<unknown>;
	plugin: (req: {
		plugin: string;
		method: 'GET' | 'POST' | 'DELETE';
		path: string;
		query?: Record<string, string | number | boolean>;
		body?: unknown;
	}) => Promise<unknown>;
	cover: (
		ref: DnEntityRef,
		size: DnCoverSize,
		signal?: AbortSignal
	) => Promise<DnCoverResponse | null>;
	storage: (
		cardId: string,
		op: 'get' | 'set' | 'delete' | 'list' | 'clear',
		params: Record<string, unknown>,
		signal?: AbortSignal
	) => Promise<unknown>;
	play: (ref: DnEntityRef, shuffle: boolean, signal?: AbortSignal) => Promise<void>;
	queue: (ref: DnEntityRef, next: boolean, signal?: AbortSignal) => Promise<void>;
	control: (op: 'toggle' | 'next' | 'previous' | 'seek', seconds?: number) => void;
	open: (path: unknown) => Promise<void>;
	favorite: (ref: DnEntityRef, on: boolean, signal?: AbortSignal) => Promise<void>;
	rate: (ref: DnEntityRef, stars: unknown, signal?: AbortSignal) => Promise<void>;
	now: () => number;
}

const DEFAULT_DEPS: CardBridgeDeps = {
	read: executeCardRead,
	feed: handleCardFeedRpc,
	plugin: handleCardPluginRpc,
	cover: fetchCardCover,
	storage: handleCardStorageRpc,
	play: executePlayerPlay,
	queue: executePlayerQueue,
	control: executePlayerControl,
	open: executeCardOpen,
	favorite: executeCardFavorite,
	rate: executeCardRate,
	now: () => Date.now()
};

export interface CardBridgeHostOptions {
	cardId: string;
	/** Optional Console bucket key (defaults to `cardId`). */
	consoleId?: string;
	capabilities: CardCapabilities;
	hasRecentHostGesture: () => boolean;
	rpcTimeoutMs?: number;
	deps?: Partial<CardBridgeDeps>;
	onReady?: (hadError: boolean) => void;
	onError?: (message: string, stack?: string) => void;
}

export interface CardBridgeDispatchResult {
	response: Extract<HostToFrameMessage, { type: 'dn:rpc:ok' | 'dn:rpc:err' }>;
	transfer?: Transferable[];
}

export interface CardBridgeHost {
	readonly sentinel: string;
	handleMessage(
		msg: FrameToHostMessage,
		reply: (msg: HostToFrameMessage, transfer?: Transferable[]) => void
	): void;
	dispatchRpc(id: number, method: string, params: unknown): Promise<CardBridgeDispatchResult>;
	destroy(): void;
}

/**
 * Create a per-card host bridge bound to a single card's declared capabilities.
 */
export function createCardBridgeHost(options: CardBridgeHostOptions): CardBridgeHost {
	const deps: CardBridgeDeps = { ...DEFAULT_DEPS, ...options.deps };
	const consoleKey = options.consoleId ?? options.cardId;
	const caps = options.capabilities;
	const rpcTimeoutMs = options.rpcTimeoutMs ?? CARD_RPC_TIMEOUT_MS;
	const declaredReads = new SvelteSet(caps.reads ?? []);
	const declaredActions = new SvelteSet(caps.does ?? []);
	const declaredFeeds = new SvelteSet(caps.feeds ?? []);
	const declaredPlugins = new SvelteSet(
		(caps.plugins ?? []).map((p) => `${p.plugin}:${p.method}:${p.path}`)
	);

	const start = deps.now();
	const generalBucket = createBucket(GENERAL_BUCKET_CAPACITY, GENERAL_REFILL_PER_MS, start);
	const coverBucket = createBucket(COVER_BUCKET_CAPACITY, COVER_REFILL_PER_MS, start);
	const actionBucket = createBucket(ACTION_BUCKET_CAPACITY, ACTION_REFILL_PER_MS, start);
	const logBucket = createBucket(LOG_BUCKET_CAPACITY, LOG_REFILL_PER_MS, start);
	const controller = new AbortController();
	let inFlight = 0;
	let destroyed = false;

	function logWarn(message: string, code?: CardErrorCode): void {
		if (!takeToken(logBucket, deps.now())) return;
		cardConsole.warn(consoleKey, clampText(message, MAX_HOST_LOG_CHARS), code);
	}

	function assertGesture(params: Record<string, unknown>): void {
		if (params.user_gesture !== true || !options.hasRecentHostGesture()) {
			throw new CardBridgeError(
				'needs_click',
				'This action requires a direct click or keypress on the card.'
			);
		}
	}

	function assertDeclared(method: CardRpcMethod, params: Record<string, unknown>): void {
		const requiredAction = METHOD_REQUIRED_ACTION[method];
		if (requiredAction && !declaredActions.has(requiredAction)) {
			throw new CardBridgeError(
				'undeclared',
				`Action '${requiredAction}' is not declared in the card manifest.`
			);
		}

		switch (method) {
			case 'read': {
				const readId = typeof params.id === 'string' ? params.id : '';
				if (!declaredReads.has(readId) || !isCanonicalReadId(readId)) {
					throw new CardBridgeError(
						'undeclared',
						`Read feed '${readId}' is not declared in the card manifest.`
					);
				}
				return;
			}
			case 'feed': {
				const slug = typeof params.slug === 'string' ? params.slug : '';
				if (!declaredFeeds.has(slug)) {
					throw new CardBridgeError(
						'undeclared',
						`Feed '${slug}' is not declared in the card manifest.`
					);
				}
				return;
			}
			case 'plugin.get':
			case 'plugin.post':
			case 'plugin.delete': {
				const plugin = typeof params.plugin === 'string' ? params.plugin : '';
				const path = typeof params.path === 'string' ? params.path : '';
				const httpMethod =
					method === 'plugin.get' ? 'GET' : method === 'plugin.post' ? 'POST' : 'DELETE';
				if (!declaredPlugins.has(`${plugin}:${httpMethod}:${path}`)) {
					throw new CardBridgeError(
						'undeclared',
						`Plugin route '${httpMethod} ${plugin}/${path}' is not declared in the card manifest.`
					);
				}
				return;
			}
			case 'storage.get':
			case 'storage.set':
			case 'storage.delete':
			case 'storage.list':
			case 'storage.clear': {
				if (!caps.storage) {
					throw new CardBridgeError(
						'undeclared',
						'Card storage is not enabled in the card manifest.'
					);
				}
				return;
			}
			default:
				return;
		}
	}

	async function execute(
		rawMethod: string,
		rawParams: unknown
	): Promise<{ result: unknown; transfer?: Transferable[] }> {
		if (!KNOWN_RPC_METHODS.has(rawMethod)) {
			throw new CardBridgeError('undeclared', `Unknown card bridge method '${rawMethod}'.`);
		}
		const method = rawMethod as CardRpcMethod;

		if (utf8JsonBytes(rawParams) > CARD_MAX_REQUEST_BYTES) {
			throw new CardBridgeError('too_big', 'Card request payload exceeds the 64 KiB limit.');
		}
		const params = isObject(rawParams) ? rawParams : {};

		// Check manifest capability BEFORE spending read/action rate-limit tokens.
		assertDeclared(method, params);

		const now = deps.now();

		if (ACTION_METHODS.has(method)) {
			// Spend an action token BEFORE gesture check so cards cannot poll
			// `needs_click` for free waiting for an activation window.
			if (!takeToken(actionBucket, now)) {
				throw new CardBridgeError(
					'rate_limited',
					'Too many card actions in a short time. Wait a moment and try again.'
				);
			}
			assertGesture(params);
		}

		if (method === 'cover') {
			if (!takeToken(coverBucket, now)) {
				throw new CardBridgeError(
					'rate_limited',
					'Cover request budget exceeded (60 requests/min). Wait a moment and try again.'
				);
			}
		} else if (!takeToken(generalBucket, now)) {
			throw new CardBridgeError(
				'rate_limited',
				'Card request budget exceeded (30 requests/min). Slow down polling.'
			);
		}

		switch (method) {
			case 'read': {
				const readId = params.id as CanonicalReadId;
				const readParams = isObject(params.params) ? params.params : {};
				const result = await deps.read(readId, readParams);
				return { result };
			}

			case 'feed':
				return { result: await deps.feed(String(params.slug)) };

			case 'plugin.get':
			case 'plugin.post':
			case 'plugin.delete': {
				const plugin = String(params.plugin);
				const path = String(params.path);
				const httpMethod =
					method === 'plugin.get' ? 'GET' : method === 'plugin.post' ? 'POST' : 'DELETE';
				const query = isObject(params.query)
					? (params.query as Record<string, string | number | boolean>)
					: undefined;
				return {
					result: await deps.plugin({
						plugin,
						method: httpMethod,
						path,
						query,
						body: params.body
					})
				};
			}

			case 'cover': {
				const ref = params.ref as DnEntityRef;
				const size = normalizeCoverSize(params.size);
				const cover = await deps.cover(ref, size, controller.signal);
				if (!cover) return { result: null };
				return { result: cover, transfer: [cover.buffer] };
			}

			case 'storage.get':
			case 'storage.set':
			case 'storage.delete':
			case 'storage.list':
			case 'storage.clear': {
				const op = method.slice('storage.'.length) as 'get' | 'set' | 'delete' | 'list' | 'clear';
				return { result: await deps.storage(options.cardId, op, params, controller.signal) };
			}

			case 'player.play':
				await deps.play(params.ref as DnEntityRef, Boolean(params.shuffle), controller.signal);
				return { result: undefined };

			case 'player.queue':
				await deps.queue(params.ref as DnEntityRef, Boolean(params.next), controller.signal);
				return { result: undefined };

			case 'player.toggle':
				deps.control('toggle');
				return { result: undefined };

			case 'player.next':
				deps.control('next');
				return { result: undefined };

			case 'player.previous':
				deps.control('previous');
				return { result: undefined };

			case 'player.seek':
				deps.control('seek', typeof params.seconds === 'number' ? params.seconds : undefined);
				return { result: undefined };

			case 'open':
				await deps.open(params.path);
				return { result: undefined };

			case 'favorite':
				await deps.favorite(params.ref as DnEntityRef, Boolean(params.on), controller.signal);
				return { result: undefined };

			case 'rate':
				await deps.rate(params.ref as DnEntityRef, params.stars, controller.signal);
				return { result: undefined };
		}
	}

	async function dispatchRpc(
		id: number,
		method: string,
		params: unknown
	): Promise<CardBridgeDispatchResult> {
		if (destroyed) {
			return {
				response: {
					type: 'dn:rpc:err',
					id,
					error: { code: 'unavailable', message: 'Card frame has been unloaded.' }
				}
			};
		}
		if (inFlight >= CARD_MAX_CONCURRENT_RPCS) {
			const error = {
				code: 'rate_limited' as const,
				message: `At most ${CARD_MAX_CONCURRENT_RPCS} concurrent card requests are allowed.`
			};
			logWarn(`${method}: ${error.message}`, error.code);
			return { response: { type: 'dn:rpc:err', id, error } };
		}

		inFlight += 1;
		try {
			const { result, transfer } = await withTimeout(execute(method, params), rpcTimeoutMs, method);
			if (method !== 'cover' && utf8JsonBytes(result) > CARD_MAX_RESPONSE_BYTES) {
				throw new CardBridgeError('too_big', 'Card response exceeds the 512 KiB limit.');
			}
			return {
				response: { type: 'dn:rpc:ok', id, result },
				transfer
			};
		} catch (err) {
			const error = toCardRpcError(err);
			logWarn(`${method}: ${error.message}`, error.code);
			return {
				response: { type: 'dn:rpc:err', id, error }
			};
		} finally {
			inFlight -= 1;
		}
	}

	return {
		sentinel: CARD_BRIDGE_HOST_SENTINEL,

		handleMessage(msg, reply) {
			if (destroyed || !msg || typeof msg !== 'object') return;
			switch (msg.type) {
				case 'dn:ready':
					options.onReady?.(Boolean(msg.hadError));
					return;
				case 'dn:log': {
					if (!takeToken(logBucket, deps.now())) return;
					const rawArgs = Array.isArray(msg.args) ? msg.args : [];
					const safeArgs = rawArgs
						.slice(0, MAX_HOST_LOG_ARGS)
						.map((arg) => clampText(arg, MAX_HOST_LOG_CHARS));
					cardConsole.log(consoleKey, safeArgs);
					return;
				}
				case 'dn:error': {
					if (!takeToken(logBucket, deps.now())) return;
					const safeMessage = clampText(msg.message, MAX_HOST_LOG_CHARS);
					const safeStack =
						typeof msg.stack === 'string' ? clampText(msg.stack, MAX_HOST_STACK_CHARS) : undefined;
					cardConsole.error(consoleKey, safeMessage, safeStack);
					options.onError?.(safeMessage, safeStack);
					return;
				}
				case 'dn:rpc':
					void dispatchRpc(msg.id, String(msg.method ?? ''), msg.params).then(
						({ response, transfer }) => {
							if (!destroyed) reply(response, transfer);
						}
					);
					return;
				case 'dn:connected':
					return;
			}
		},

		dispatchRpc,

		destroy() {
			if (destroyed) return;
			destroyed = true;
			controller.abort();
		}
	};
}
