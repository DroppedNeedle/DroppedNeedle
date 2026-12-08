import { openEventStream } from '$lib/api/channels';
import { v3 } from '$lib/api/v3/endpoint';

export type MuxEventListener = (event: Event) => void;
export type MuxConnectListener = (stale: boolean, connectStartedAt?: number) => void;
export type MuxUnsubscribe = () => void;

export interface MuxEventStream {
	connect: (userId?: string) => void;
	disconnect: () => void;
	on: (eventName: string, listener: MuxEventListener) => MuxUnsubscribe;
	onConnect: (listener: MuxConnectListener) => MuxUnsubscribe;
	readonly isConnected: boolean;
}

const CURSOR_STORAGE_KEY = 'dn:sse_cursor';

interface StoredMuxCursor {
	userId: string;
	epoch: string;
	seq: number;
}

function readStoredCursor(): StoredMuxCursor | null {
	if (typeof localStorage === 'undefined') return null;
	try {
		const raw = localStorage.getItem(CURSOR_STORAGE_KEY);
		if (!raw) return null;
		const parsed = JSON.parse(raw) as Partial<StoredMuxCursor>;
		if (
			typeof parsed.userId === 'string' &&
			parsed.userId.length > 0 &&
			typeof parsed.epoch === 'string' &&
			parsed.epoch.length > 0 &&
			typeof parsed.seq === 'number' &&
			Number.isSafeInteger(parsed.seq) &&
			parsed.seq >= 0
		) {
			return { userId: parsed.userId, epoch: parsed.epoch, seq: parsed.seq };
		}
	} catch {
		// Unreadable or unavailable storage: fall back to in-memory cursor.
	}
	return null;
}

function writeStoredCursor(cursor: StoredMuxCursor): void {
	if (typeof localStorage === 'undefined') return;
	try {
		localStorage.setItem(CURSOR_STORAGE_KEY, JSON.stringify(cursor));
	} catch {
		// Quota or storage access errors must not break the stream.
	}
}

/** Removes the persisted SSE cursor on logout or account switch. */
export function clearStoredMuxCursor(): void {
	if (typeof localStorage === 'undefined') return;
	try {
		localStorage.removeItem(CURSOR_STORAGE_KEY);
	} catch {
		// Ignore storage errors during cleanup.
	}
}

function parseSeq(raw: string | undefined): number | null {
	if (!raw) return null;
	const parsed = Number(raw);
	return Number.isSafeInteger(parsed) && parsed >= 0 ? parsed : null;
}

/**
 * The tab's single multiplexed SSE connection (`GET /api/v3/events/stream`).
 * Consumers register named-event listeners; the connection itself is owned by
 * the app shell (connect on login, disconnect on logout) and hibernates while
 * the tab is hidden. Drops reconnect natively, paced by the server-sent
 * `retry:` frame, so no client retry timers are needed.
 *
 * Tracks the server's `(epoch, seq)` cursor from `stream.hello` and frame
 * `id:` headers (persisted per user in `localStorage`) so reloads and returns
 * to an idle tab skip reconnect invalidations when nothing happened meanwhile.
 */
export function createMuxEventStream(
	streamUrl: string = v3('/api/v3/events/stream')
): MuxEventStream {
	let source: EventSource | null = null;
	let active = false;
	let currentUserId: string | null = null;
	let lastEpoch: string | null = null;
	let lastSeq: number | null = null;
	let pendingConnectStartedAt: number | undefined;
	const listeners = new Map<string, Set<MuxEventListener>>();
	const wrappedListeners = new WeakMap<MuxEventListener, MuxEventListener>();
	const connectListeners = new Set<MuxConnectListener>();

	function persistCursor(): void {
		if (currentUserId && lastEpoch !== null && lastSeq !== null) {
			writeStoredCursor({ userId: currentUserId, epoch: lastEpoch, seq: lastSeq });
		}
	}

	function notifyConnect(stale: boolean, connectStartedAt?: number): void {
		for (const listener of [...connectListeners]) listener(stale, connectStartedAt);
	}

	function recordEventId(event: Event): void {
		const seq = parseSeq((event as MessageEvent).lastEventId);
		if (seq !== null && (lastSeq === null || seq > lastSeq)) {
			lastSeq = seq;
			persistCursor();
		}
	}

	function handleHello(event: Event): void {
		const connectStartedAt = pendingConnectStartedAt;
		pendingConnectStartedAt = undefined;
		let epoch: string | null = null;
		let seq: number | null = null;
		try {
			const parsed = JSON.parse((event as MessageEvent<string>).data) as {
				epoch?: unknown;
				seq?: unknown;
			};
			if (typeof parsed.epoch === 'string' && parsed.epoch.length > 0) {
				epoch = parsed.epoch;
			}
			if (typeof parsed.seq === 'number' && Number.isSafeInteger(parsed.seq) && parsed.seq >= 0) {
				seq = parsed.seq;
			}
		} catch {
			// Malformed hello: treat as stale so we do not miss updates.
		}
		if (epoch === null || seq === null) {
			notifyConnect(true, connectStartedAt);
			return;
		}
		const unchanged = lastEpoch !== null && lastEpoch === epoch && lastSeq === seq;
		lastEpoch = epoch;
		lastSeq = seq;
		persistCursor();
		notifyConnect(!unchanged, connectStartedAt);
	}

	function wrap(listener: MuxEventListener): MuxEventListener {
		let wrapped = wrappedListeners.get(listener);
		if (!wrapped) {
			wrapped = (event: Event) => {
				recordEventId(event);
				listener(event);
			};
			wrappedListeners.set(listener, wrapped);
		}
		return wrapped;
	}

	function attachAll(target: EventSource): void {
		target.addEventListener('stream.hello', handleHello);
		for (const [name, set] of listeners) {
			for (const listener of set) target.addEventListener(name, wrap(listener));
		}
	}

	function closeSource(): void {
		source?.close();
		source = null;
	}

	function open(): void {
		if (!active) return;
		if (typeof document !== 'undefined' && document.hidden) return;
		closeSource();
		pendingConnectStartedAt = Date.now();
		const next = openEventStream(streamUrl);
		attachAll(next);
		source = next;
	}

	function handleVisibilityChange(): void {
		if (!active) return;
		if (document.hidden) closeSource();
		else open();
	}

	return {
		connect(userId?: string): void {
			if (active) return;
			active = true;
			currentUserId = userId ?? null;
			if (currentUserId) {
				const stored = readStoredCursor();
				if (stored) {
					if (stored.userId === currentUserId) {
						lastEpoch = stored.epoch;
						lastSeq = stored.seq;
					} else {
						clearStoredMuxCursor();
					}
				}
			}
			open();
			if (typeof document !== 'undefined') {
				document.addEventListener('visibilitychange', handleVisibilityChange);
			}
		},

		disconnect(): void {
			active = false;
			currentUserId = null;
			lastEpoch = null;
			lastSeq = null;
			pendingConnectStartedAt = undefined;
			closeSource();
			if (typeof document !== 'undefined') {
				document.removeEventListener('visibilitychange', handleVisibilityChange);
			}
		},

		on(eventName: string, listener: MuxEventListener): MuxUnsubscribe {
			let set = listeners.get(eventName);
			if (!set) {
				set = new Set();
				listeners.set(eventName, set);
			}
			set.add(listener);
			const wrapped = wrap(listener);
			source?.addEventListener(eventName, wrapped);
			return () => {
				const live = listeners.get(eventName);
				live?.delete(listener);
				if (live?.size === 0) listeners.delete(eventName);
				source?.removeEventListener(eventName, wrapped);
			};
		},

		onConnect(listener: MuxConnectListener): MuxUnsubscribe {
			connectListeners.add(listener);
			return () => {
				connectListeners.delete(listener);
			};
		},

		get isConnected(): boolean {
			return source !== null;
		}
	};
}

export const muxEventStream = createMuxEventStream();
