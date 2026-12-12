import { openEventStream } from '$lib/api/channels';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';

export type MuxEventListener = (event: Event) => void;
export type MuxConnectListener = (stale: boolean, connectStartedAt?: number) => void;
export type MuxUnsubscribe = () => void;
type StreamHello = components['schemas']['StreamHello'];

export interface MuxEventStream {
	connect: (userId?: string) => void;
	disconnect: () => void;
	on: (eventName: string, listener: MuxEventListener) => MuxUnsubscribe;
	onConnect: (listener: MuxConnectListener) => MuxUnsubscribe;
	/** Takes a now-playing heartbeat's answer: the newest event meant for this person. */
	heartbeatAnswered: (newest: StreamHello) => void;
	/**
	 * Tells of an event this page has not heard, as soon as a heartbeat's answer counts it. It
	 * may be on its way still, or the stream may have died without a sign.
	 */
	onMissed: (listener: () => void) => MuxUnsubscribe;
	/** The server answers again after it did not: a stream that waits for its turn opens now. */
	serverBack: () => void;
	/** Tells whatever else waits for the server that it answers again. */
	onBack: (listener: () => void) => MuxUnsubscribe;
	/** Whether `event` is one of those the stream repeats as it opens. */
	isRepeat: (event: Event) => boolean;
	/** Keeps the stream open while the tab is hidden too, until the release it returns. */
	hold: () => MuxUnsubscribe;
	/** When the stream broke, unix ms; null while it is up. */
	readonly lostAt: number | null;
	readonly isConnected: boolean;
}

const CURSOR_STORAGE_KEY = 'dn:sse_cursor';

// The wait before a dead stream is opened again. It doubles each time, and
// starts over once a reopened stream has lasted five minutes: a hello alone
// would loop behind a proxy that holds events back.
const REOPEN_FIRST_MS = 5_000;
const REOPEN_LONGEST_MS = 5 * 60_000;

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
 * the tab is hidden, unless someone holds it. Drops reconnect natively, paced
 * by the server-sent `retry:` frame. Two ends are not the browser's to mend,
 * and are opened again here: one HTTP error (a proxy's 502 during a restart) closes a stream for
 * good, and a stream can die without a sign when a phone changes networks,
 * which the answers to the now-playing heartbeats give away.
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
	let openedAt = 0;
	let pendingConnectStartedAt: number | undefined;
	let reopenTimer: ReturnType<typeof setTimeout> | undefined;
	let reopenDelay = REOPEN_FIRST_MS;
	let reopenedAt = 0;
	let answered: StreamHello | null = null;
	let holders = 0;
	let lostAt: number | null = null;
	const listeners = new Map<string, Set<MuxEventListener>>();
	const wrappedListeners = new WeakMap<MuxEventListener, MuxEventListener>();
	const connectListeners = new Set<MuxConnectListener>();
	const missedListeners = new Set<() => void>();
	const backListeners = new Set<() => void>();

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

	function heard(newest: StreamHello): boolean {
		return newest.epoch === lastEpoch && lastSeq !== null && lastSeq >= newest.seq;
	}

	/** Opens the stream again after the wait, unless `missed` still arrives on it. */
	function reopenLater(missed?: StreamHello): void {
		if (reopenTimer !== undefined) return;
		const steady = Date.now() - reopenedAt >= REOPEN_LONGEST_MS;
		reopenDelay = steady ? REOPEN_FIRST_MS : Math.min(reopenDelay * 2, REOPEN_LONGEST_MS);
		reopenTimer = setTimeout(() => {
			reopenTimer = undefined;
			if (source && missed && heard(missed)) return;
			reopenedAt = Date.now();
			open();
		}, reopenDelay);
	}

	function cancelReopen(): void {
		clearTimeout(reopenTimer);
		reopenTimer = undefined;
	}

	function handleHello(event: Event): void {
		// A new stream: what was answered before it says nothing about it.
		answered = null;
		lostAt = null;
		cancelReopen();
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
		lastSeq = openedAt = seq;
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
		cancelReopen();
		source?.close();
		source = null;
	}

	function asleep(): boolean {
		return holders === 0 && typeof document !== 'undefined' && document.hidden;
	}

	function open(): void {
		if (!active || asleep()) return;
		closeSource();
		pendingConnectStartedAt = Date.now();
		const next = openEventStream(streamUrl);
		attachAll(next);
		next.addEventListener('error', () => {
			if (source !== next) return;
			lostAt ??= Date.now();
			if (next.readyState !== next.CLOSED) return;
			source = null;
			reopenLater();
		});
		source = next;
	}

	/** Closes the stream on purpose: it is not lost. */
	function hangUp(): void {
		lostAt = null;
		closeSource();
	}

	/** Hangs up while nobody is there to hear, and opens a closed stream once someone is. */
	function settle(): void {
		if (asleep()) hangUp();
		else if (!source) open();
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
				document.addEventListener('visibilitychange', settle);
			}
		},

		disconnect(): void {
			active = false;
			currentUserId = null;
			lastEpoch = null;
			lastSeq = null;
			pendingConnectStartedAt = undefined;
			hangUp();
			if (typeof document !== 'undefined') {
				document.removeEventListener('visibilitychange', settle);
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

		// An event can still be on its way when the answer that counts it lands,
		// so the page is held to the answer before.
		heartbeatAnswered(newest: StreamHello): void {
			const due = answered;
			answered = newest;
			const isNews = due?.epoch !== newest.epoch || due.seq !== newest.seq;
			if (isNews && !asleep() && !heard(newest)) {
				for (const listener of [...missedListeners]) listener();
			}
			if (source && due && !heard(due)) reopenLater(due);
		},

		onMissed(listener: () => void): MuxUnsubscribe {
			missedListeners.add(listener);
			return () => void missedListeners.delete(listener);
		},

		serverBack(): void {
			if (!source && reopenTimer !== undefined) open();
			for (const listener of [...backListeners]) listener();
		},

		onBack(listener: () => void): MuxUnsubscribe {
			backListeners.add(listener);
			return () => void backListeners.delete(listener);
		},

		isRepeat(event: Event): boolean {
			const seq = parseSeq((event as MessageEvent).lastEventId);
			return seq !== null && seq <= openedAt;
		},

		hold(): MuxUnsubscribe {
			holders += 1;
			settle();
			let held = true;
			return () => {
				if (!held) return;
				held = false;
				holders -= 1;
				settle();
			};
		},

		get lostAt(): number | null {
			return lostAt;
		},

		get isConnected(): boolean {
			return source !== null;
		}
	};
}

export const muxEventStream = createMuxEventStream();
