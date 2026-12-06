// Sealed Code Card runtime SDK bundled into `server/src/cards/runtime_shell.html`.
// Runs inside an opaque-origin sandbox (`sandbox="allow-scripts"`) with zero
// network, cookies, storage, or parent-DOM access. All host communication goes
// over a one-time MessageChannel port transferred during `dn:connect`.

import {
	CARD_MAX_COVER_CACHE,
	CARD_RPC_TIMEOUT_MS,
	EMPTY_PLAYER_STATE,
	type CardErrorCode,
	type CardRpcErrorPayload,
	type CardRpcMethod,
	type CardSettingPrimitive,
	type DnCoverResponse,
	type DnCoverSize,
	type DnEntityRef,
	type DnEventName,
	type DnFontPayload,
	type DnPlayerState,
	type DnSize,
	type DnTheme,
	type FrameToHostMessage,
	type HostToFrameMessage
} from '../runtime/protocol';

interface PendingRpc {
	resolve: (value: unknown) => void;
	reject: (err: Error) => void;
	timer: ReturnType<typeof setTimeout>;
}

interface CardSdkError extends Error {
	code: CardErrorCode;
}

type EventCallback = (payload: unknown) => void;

// Defense-in-depth against WebRTC STUN/ICE side-channels before any card runs.
for (const name of [
	'RTCPeerConnection',
	'webkitRTCPeerConnection',
	'mozRTCPeerConnection',
	'RTCDataChannel'
]) {
	try {
		Object.defineProperty(window, name, {
			value: undefined,
			configurable: false,
			writable: false
		});
	} catch {
		// Property may already be non-configurable or absent in this browser.
	}
}

const FORBIDDEN_ELEMENTS = new Set([
	'META',
	'BASE',
	'IFRAME',
	'FRAME',
	'FRAMESET',
	'OBJECT',
	'EMBED',
	'APPLET',
	'LINK'
]);

const MAX_LOG_ARG_CHARS = 1024;
const MAX_LOG_ARGS = 12;

let port: MessagePort | null = null;
let nextRpcId = 1;
let bootCounter = 0;
let fontsLoaded = false;
let activeErrorListener: { name: string; fn: (ev: Event) => void } | null = null;

const pending = new Map<number, PendingRpc>();
const coverCache = new Map<string, string>();
const coverInflight = new Map<string, Promise<string | null>>();

const listeners: Record<DnEventName, Set<EventCallback>> = {
	size: new Set(),
	theme: new Set(),
	visibility: new Set(),
	player: new Set()
};

let currentSize: DnSize = {
	width: 'half',
	rows: 1,
	look: 'medium',
	w: 0,
	h: 0,
	phone: false
};

let currentTheme: DnTheme = {
	name: 'dark',
	surface: 'base',
	reduced_motion: false
};

let currentSettings: Readonly<Record<string, CardSettingPrimitive>> = Object.freeze({});
let currentSpot = '';
let currentVisible = true;
let currentPlayer: DnPlayerState = EMPTY_PLAYER_STATE;

function makeSdkError(payload: CardRpcErrorPayload): CardSdkError {
	const err = new Error(payload.message) as CardSdkError;
	err.name = 'CardError';
	err.code = payload.code;
	return err;
}

function send(msg: FrameToHostMessage): void {
	port?.postMessage(msg);
}

function hasUserGesture(): boolean {
	const nav = navigator as Navigator & { userActivation?: { isActive: boolean } };
	return Boolean(nav.userActivation?.isActive);
}

function cloneFrozen<T>(value: T): Readonly<T> {
	if (value === null || typeof value !== 'object') return value;
	if (Array.isArray(value)) {
		return Object.freeze(value.map((item) => cloneFrozen(item))) as unknown as Readonly<T>;
	}
	const copy: Record<string, unknown> = {};
	for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
		copy[k] = cloneFrozen(v);
	}
	return Object.freeze(copy) as Readonly<T>;
}

function formatLogArg(value: unknown): string {
	let text: string;
	if (typeof value === 'string') {
		text = value;
	} else if (value instanceof Error) {
		text = `${value.name}: ${value.message}`;
	} else if (
		typeof value === 'number' ||
		typeof value === 'boolean' ||
		value === null ||
		value === undefined
	) {
		text = String(value);
	} else {
		try {
			text = JSON.stringify(value);
		} catch {
			text = Object.prototype.toString.call(value);
		}
	}
	return text.length > MAX_LOG_ARG_CHARS ? `${text.slice(0, MAX_LOG_ARG_CHARS)}...` : text;
}

function reportError(err: unknown): void {
	if (err instanceof Error) {
		send({
			type: 'dn:error',
			message: err.message || err.name || 'Card error',
			stack: err.stack
		});
		return;
	}
	send({
		type: 'dn:error',
		message: formatLogArg(err)
	});
}

function emit(event: DnEventName, payload: unknown): void {
	for (const fn of [...listeners[event]]) {
		try {
			fn(payload);
		} catch (err) {
			reportError(err);
		}
	}
}

function rpc<T = unknown>(method: CardRpcMethod, params: unknown): Promise<T> {
	if (!port) {
		return Promise.reject(
			makeSdkError({ code: 'unavailable', message: 'Card bridge is not connected.' })
		);
	}
	const id = nextRpcId++;
	return new Promise<T>((resolve, reject) => {
		const timer = setTimeout(() => {
			pending.delete(id);
			reject(makeSdkError({ code: 'failed', message: `Card request '${method}' timed out.` }));
		}, CARD_RPC_TIMEOUT_MS);
		pending.set(id, {
			resolve: resolve as (value: unknown) => void,
			reject,
			timer
		});
		send({ type: 'dn:rpc', id, method, params });
	});
}

function revokeAllCovers(): void {
	for (const url of coverCache.values()) {
		URL.revokeObjectURL(url);
	}
	coverCache.clear();
	coverInflight.clear();
}

function coverCacheKey(ref: DnEntityRef, size: DnCoverSize): string {
	if (ref.kind === 'remote_image') {
		return `remote_image:${ref.source}:${ref.id}:${size}`;
	}
	const extra =
		ref.kind === 'album' && ref.release_group_mbid
			? `:rg:${ref.release_group_mbid}`
			: ref.kind === 'artist' && ref.mbid
				? `:mb:${ref.mbid}`
				: '';
	return `${ref.kind}:${ref.id}${extra}:${size}`;
}

function putCoverCache(key: string, blobUrl: string): void {
	if (coverCache.has(key)) {
		const prev = coverCache.get(key);
		if (prev && prev !== blobUrl) URL.revokeObjectURL(prev);
		coverCache.delete(key);
	}
	while (coverCache.size >= CARD_MAX_COVER_CACHE) {
		const oldest = coverCache.keys().next().value;
		if (oldest === undefined) break;
		const oldUrl = coverCache.get(oldest);
		coverCache.delete(oldest);
		if (oldUrl) URL.revokeObjectURL(oldUrl);
	}
	coverCache.set(key, blobUrl);
}

async function resolveCover(
	ref: DnEntityRef,
	opts?: { size?: DnCoverSize }
): Promise<string | null> {
	if (!ref || typeof ref !== 'object' || typeof ref.kind !== 'string') {
		return null;
	}
	if ('art_missing' in ref && ref.art_missing) {
		return null;
	}
	const size: DnCoverSize = opts?.size === 500 ? 500 : 250;
	const key = coverCacheKey(ref, size);
	const cached = coverCache.get(key);
	if (cached) {
		coverCache.delete(key);
		coverCache.set(key, cached);
		return cached;
	}
	const inflight = coverInflight.get(key);
	if (inflight) return inflight;

	const req = (async (): Promise<string | null> => {
		const res = await rpc<DnCoverResponse | null>('cover', { ref, size });
		if (!res || !(res.buffer instanceof ArrayBuffer) || typeof res.mime !== 'string') {
			return null;
		}
		const blob = new Blob([res.buffer], { type: res.mime });
		const url = URL.createObjectURL(blob);
		putCoverCache(key, url);
		return url;
	})().finally(() => {
		coverInflight.delete(key);
	});

	coverInflight.set(key, req);
	return req;
}

function applyTheme(theme: DnTheme, tokens: Record<string, string>): void {
	currentTheme = { ...theme };
	const root = document.documentElement;
	root.dataset.theme = theme.name;
	root.dataset.surface = theme.surface;
	root.dataset.reducedMotion = theme.reduced_motion ? 'true' : 'false';
	root.style.colorScheme = theme.name === 'light' ? 'light' : 'dark';
	for (const [name, value] of Object.entries(tokens)) {
		if (name.startsWith('--') && typeof value === 'string') {
			root.style.setProperty(name, value);
		}
	}
}

function registerFonts(fonts?: DnFontPayload[]): void {
	if (fontsLoaded || !fonts || fonts.length === 0) return;
	fontsLoaded = true;
	for (const font of fonts) {
		if (!(font.buffer instanceof ArrayBuffer)) continue;
		try {
			const face = new FontFace(font.family, font.buffer, {
				weight: font.weight,
				style: font.style,
				unicodeRange: font.unicodeRange
			});
			document.fonts.add(face);
			void face.load().catch(() => undefined);
		} catch {
			// Skip malformed font descriptors without blocking card boot.
		}
	}
}

function stripForbidden(container: ParentNode): void {
	const toRemove: Element[] = [];
	for (const el of container.querySelectorAll('*')) {
		if (FORBIDDEN_ELEMENTS.has(el.tagName)) {
			toRemove.push(el);
		}
	}
	for (const el of toRemove) {
		el.remove();
	}
}

function cleanupPreviousMount(): void {
	if (activeErrorListener) {
		window.removeEventListener(activeErrorListener.name, activeErrorListener.fn);
		activeErrorListener = null;
	}
	const root = document.getElementById('root');
	if (root) root.replaceChildren();
	for (const node of document.querySelectorAll('[data-dn-card="1"]')) {
		node.remove();
	}
	for (const set of Object.values(listeners)) {
		set.clear();
	}
	revokeAllCovers();
}

function mountCard(html: string): void {
	cleanupPreviousMount();

	const root = document.getElementById('root');
	if (!root) {
		send({ type: 'dn:error', message: 'Runtime shell missing #root mount point.' });
		send({ type: 'dn:ready', hadError: true });
		return;
	}

	const parser = new DOMParser();
	const doc = parser.parseFromString(html, 'text/html');

	stripForbidden(doc.head);
	stripForbidden(doc.body);

	const styles: string[] = [];
	for (const styleEl of [...doc.querySelectorAll('style')]) {
		if (styleEl.textContent) {
			styles.push(styleEl.textContent);
		}
		styleEl.remove();
	}

	const scripts: string[] = [];
	for (const scriptEl of [...doc.querySelectorAll('script')]) {
		const id = scriptEl.getAttribute('id');
		const type = (scriptEl.getAttribute('type') ?? '').trim().toLowerCase();
		const hasSrc = scriptEl.hasAttribute('src');
		if (
			id !== 'dn-card' &&
			!hasSrc &&
			type !== 'application/json' &&
			(type === '' ||
				type === 'module' ||
				type === 'text/javascript' ||
				type === 'application/javascript')
		) {
			const code = scriptEl.textContent ?? '';
			if (code.trim().length > 0) {
				scripts.push(code);
			}
		}
		scriptEl.remove();
	}

	for (const css of styles) {
		const styleEl = document.createElement('style');
		styleEl.dataset.dnCard = '1';
		styleEl.textContent = css;
		document.head.appendChild(styleEl);
	}

	for (const child of [...doc.body.childNodes]) {
		root.appendChild(document.importNode(child, true));
	}

	if (scripts.length === 0) {
		send({ type: 'dn:ready' });
		return;
	}

	const bootId = ++bootCounter;
	let hadError = false;
	const started = new Array<boolean>(scripts.length).fill(false);

	// Keep the async error listener attached for the card's lifetime so async
	// rejections or polling errors after initial synchronous boot still report.
	const errEventName = `dn:__err_${bootId}`;
	const onScriptError = (ev: Event) => {
		if (bootId !== bootCounter) return;
		hadError = true;
		reportError((ev as CustomEvent).detail);
	};
	activeErrorListener = { name: errEventName, fn: onScriptError };
	window.addEventListener(errEventName, onScriptError);

	for (let i = 0; i < scripts.length; i++) {
		const code = scripts[i] ?? '';
		const usesStaticImportExport = /^\s*(import|export)\b/m.test(code);
		const startEvent = `dn:__start_${bootId}_${i}`;

		window.addEventListener(
			startEvent,
			() => {
				if (bootId === bootCounter) started[i] = true;
			},
			{ once: true }
		);

		const scriptEl = document.createElement('script');
		scriptEl.type = 'module';
		scriptEl.async = false;
		scriptEl.dataset.dnCard = '1';
		if (usesStaticImportExport) {
			started[i] = true;
			scriptEl.textContent = code;
		} else {
			scriptEl.textContent = [
				`window.dispatchEvent(new Event(${JSON.stringify(startEvent)}));`,
				`(async () => {`,
				`try {`,
				code,
				`} catch (__dnErr) {`,
				`window.dispatchEvent(new CustomEvent(${JSON.stringify(errEventName)}, { detail: __dnErr }));`,
				`}`,
				`})();`
			].join('\n');
		}
		document.body.appendChild(scriptEl);
	}

	// Signal `dn:ready` immediately after every script's first synchronous pass
	// finishes so slow initial `await dn.read(...)` calls or long-running polling
	// loops never trip the 5 s boot watchdog.
	const afterAllEvent = `dn:__ready_${bootId}`;
	window.addEventListener(
		afterAllEvent,
		() => {
			if (bootId !== bootCounter) return;
			const parseError = started.some((ok) => !ok);
			send({ type: 'dn:ready', hadError: hadError || parseError || undefined });
		},
		{ once: true }
	);

	const checkEl = document.createElement('script');
	checkEl.type = 'module';
	checkEl.async = false;
	checkEl.dataset.dnCard = '1';
	checkEl.textContent = `window.dispatchEvent(new Event(${JSON.stringify(afterAllEvent)}));`;
	document.body.appendChild(checkEl);
}

function handleHostMessage(event: MessageEvent<HostToFrameMessage>): void {
	const msg = event.data;
	if (!msg || typeof msg !== 'object') return;

	switch (msg.type) {
		case 'dn:boot': {
			currentSize = { ...msg.size };
			currentSettings = cloneFrozen(msg.settings);
			currentSpot = typeof msg.spot === 'string' ? msg.spot : '';
			currentVisible = Boolean(msg.visible);
			currentPlayer = msg.player;
			applyTheme(msg.theme, msg.tokens);
			registerFonts(msg.fonts);
			mountCard(msg.html);
			break;
		}
		case 'dn:size': {
			currentSize = { ...msg.size };
			emit('size', cloneFrozen(currentSize));
			break;
		}
		case 'dn:theme': {
			applyTheme(msg.theme, msg.tokens);
			emit('theme', cloneFrozen(currentTheme));
			break;
		}
		case 'dn:visibility': {
			const nextVisible = Boolean(msg.visible);
			if (nextVisible !== currentVisible) {
				currentVisible = nextVisible;
				emit('visibility', nextVisible);
			}
			break;
		}
		case 'dn:player': {
			currentPlayer = msg.player;
			emit('player', cloneFrozen(currentPlayer));
			break;
		}
		case 'dn:rpc:ok': {
			const entry = pending.get(msg.id);
			if (!entry) return;
			pending.delete(msg.id);
			clearTimeout(entry.timer);
			entry.resolve(msg.result);
			break;
		}
		case 'dn:rpc:err': {
			const entry = pending.get(msg.id);
			if (!entry) return;
			pending.delete(msg.id);
			clearTimeout(entry.timer);
			entry.reject(makeSdkError(msg.error));
			break;
		}
	}
}

const dnPlugin = Object.freeze({
	get(plugin: string, path: string, query?: Record<string, string | number | boolean>) {
		return rpc('plugin.get', { plugin, path, query });
	},
	post(plugin: string, path: string, body?: unknown) {
		return rpc('plugin.post', { plugin, path, body, user_gesture: hasUserGesture() });
	},
	delete(plugin: string, path: string, body?: unknown) {
		return rpc('plugin.delete', { plugin, path, body, user_gesture: hasUserGesture() });
	}
});

const dnPlayer = Object.freeze({
	get state(): Readonly<DnPlayerState> {
		return cloneFrozen(currentPlayer);
	},
	play(ref: DnEntityRef, opts?: { shuffle?: boolean }) {
		return rpc<void>('player.play', {
			ref,
			shuffle: Boolean(opts?.shuffle),
			user_gesture: hasUserGesture()
		});
	},
	queue(ref: DnEntityRef, opts?: { next?: boolean }) {
		return rpc<void>('player.queue', {
			ref,
			next: Boolean(opts?.next),
			user_gesture: hasUserGesture()
		});
	},
	toggle() {
		return rpc<void>('player.toggle', { user_gesture: hasUserGesture() });
	},
	next() {
		return rpc<void>('player.next', { user_gesture: hasUserGesture() });
	},
	previous() {
		return rpc<void>('player.previous', { user_gesture: hasUserGesture() });
	},
	seek(seconds: number) {
		return rpc<void>('player.seek', { seconds, user_gesture: hasUserGesture() });
	}
});

const dnStorage = Object.freeze({
	get<T = unknown>(key: string) {
		return rpc<T | null>('storage.get', { key });
	},
	set(key: string, value: unknown) {
		return rpc<void>('storage.set', { key, value });
	},
	delete(key: string) {
		return rpc<void>('storage.delete', { key });
	},
	list() {
		return rpc<string[]>('storage.list', {});
	},
	clear() {
		return rpc<void>('storage.clear', {});
	}
});

const dnApi = Object.freeze({
	api: 1 as const,
	get size(): Readonly<DnSize> {
		return cloneFrozen(currentSize);
	},
	get theme(): Readonly<DnTheme> {
		return cloneFrozen(currentTheme);
	},
	get settings(): Readonly<Record<string, CardSettingPrimitive>> {
		return currentSettings;
	},
	get spot(): string {
		return currentSpot;
	},
	get visible(): boolean {
		return currentVisible;
	},
	read<T = unknown>(id: string, params?: Record<string, unknown>) {
		return rpc<T>('read', { id, params });
	},
	feed<T = unknown>(slug: string) {
		return rpc<T>('feed', { slug });
	},
	plugin: dnPlugin,
	player: dnPlayer,
	open(path: string) {
		return rpc<void>('open', { path, user_gesture: hasUserGesture() });
	},
	favorite(ref: DnEntityRef, on: boolean) {
		return rpc<void>('favorite', { ref, on: Boolean(on), user_gesture: hasUserGesture() });
	},
	rate(ref: DnEntityRef, stars: number) {
		return rpc<void>('rate', { ref, stars, user_gesture: hasUserGesture() });
	},
	storage: dnStorage,
	cover: resolveCover,
	on(event: DnEventName, fn: EventCallback): () => void {
		const bucket = listeners[event];
		if (!bucket || typeof fn !== 'function') {
			return () => undefined;
		}
		bucket.add(fn);
		return () => {
			bucket.delete(fn);
		};
	},
	log(...args: unknown[]): void {
		send({
			type: 'dn:log',
			args: args.slice(0, MAX_LOG_ARGS).map(formatLogArg)
		});
	}
});

Object.defineProperty(window, 'dn', {
	value: dnApi,
	writable: false,
	enumerable: true,
	configurable: false
});

// Prevent raw anchor clicks or form submissions from navigating the iframe.
document.addEventListener(
	'click',
	(event) => {
		const target = event.target;
		if (target instanceof Element && target.closest('a[href]')) {
			event.preventDefault();
		}
	},
	true
);

document.addEventListener(
	'submit',
	(event) => {
		event.preventDefault();
	},
	true
);

window.addEventListener('error', (event) => {
	reportError(event.error ?? new Error(event.message || 'Uncaught card error'));
});

window.addEventListener('unhandledrejection', (event) => {
	reportError(event.reason ?? new Error('Unhandled promise rejection in card'));
});

window.addEventListener('pagehide', () => {
	revokeAllCovers();
	for (const entry of pending.values()) {
		clearTimeout(entry.timer);
	}
	pending.clear();
});

// One-time MessageChannel handshake with the parent frame.
function onConnect(event: MessageEvent): void {
	if (event.source !== window.parent) return;
	const data = event.data as { type?: string } | null;
	if (!data || data.type !== 'dn:connect') return;
	const transferred = event.ports?.[0];
	if (!transferred) return;

	window.removeEventListener('message', onConnect);
	port = transferred;
	port.onmessage = handleHostMessage;
	port.start();
	send({ type: 'dn:connected' });
}

window.addEventListener('message', onConnect);
window.parent.postMessage({ type: 'dn:hello' }, '*');
