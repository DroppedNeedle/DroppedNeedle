import { openEventStream } from '$lib/api/channels';
import { v3 } from '$lib/api/v3/endpoint';

export type MuxEventListener = (event: Event) => void;
export type MuxConnectListener = (stale: boolean) => void;
export type MuxUnsubscribe = () => void;

export interface MuxEventStream {
	connect: () => void;
	disconnect: () => void;
	on: (eventName: string, listener: MuxEventListener) => MuxUnsubscribe;
	onConnect: (listener: MuxConnectListener) => MuxUnsubscribe;
	readonly isConnected: boolean;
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
 * `id:` headers so returning to an idle tab skips reconnect invalidations
 * when nothing happened while the tab was hidden.
 */
export function createMuxEventStream(
	streamUrl: string = v3('/api/v3/events/stream')
): MuxEventStream {
	let source: EventSource | null = null;
	let active = false;
	let lastEpoch: string | null = null;
	let lastSeq: number | null = null;
	const listeners = new Map<string, Set<MuxEventListener>>();
	const wrappedListeners = new Map<MuxEventListener, MuxEventListener>();
	const connectListeners = new Set<MuxConnectListener>();

	function notifyConnect(stale: boolean): void {
		for (const listener of [...connectListeners]) listener(stale);
	}

	function recordEventId(event: Event): void {
		const seq = parseSeq((event as MessageEvent).lastEventId);
		if (seq !== null && (lastSeq === null || seq > lastSeq)) {
			lastSeq = seq;
		}
	}

	function handleHello(event: Event): void {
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
			notifyConnect(true);
			return;
		}
		const unchanged = lastEpoch !== null && lastEpoch === epoch && lastSeq === seq;
		lastEpoch = epoch;
		lastSeq = seq;
		notifyConnect(!unchanged);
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
		connect(): void {
			if (active) return;
			active = true;
			open();
			if (typeof document !== 'undefined') {
				document.addEventListener('visibilitychange', handleVisibilityChange);
			}
		},

		disconnect(): void {
			active = false;
			lastEpoch = null;
			lastSeq = null;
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
