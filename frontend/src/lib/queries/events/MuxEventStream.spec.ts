import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { clearStoredMuxCursor, createMuxEventStream } from './MuxEventStream';

class FakeEventSource {
	static instances: FakeEventSource[] = [];
	static readonly CONNECTING = 0;
	static readonly CLOSED = 2;
	readonly CLOSED = 2;
	readonly url: string;
	readyState = 1;
	onopen: ((event: Event) => void) | null = null;
	readonly listeners = new Map<string, Set<(event: Event) => void>>();
	closed = false;

	constructor(url: string) {
		this.url = url;
		FakeEventSource.instances.push(this);
	}

	addEventListener(type: string, listener: EventListener): void {
		const callback = listener as (event: Event) => void;
		const set = this.listeners.get(type) ?? new Set<(event: Event) => void>();
		set.add(callback);
		this.listeners.set(type, set);
	}

	removeEventListener(type: string, listener: EventListener): void {
		this.listeners.get(type)?.delete(listener as (event: Event) => void);
	}

	close(): void {
		this.closed = true;
	}

	emitOpen(): void {
		this.onopen?.(new Event('open'));
	}

	/** The browser lost the connection: it retries, or has given up (`CLOSED`). */
	emitError(readyState: number): void {
		this.readyState = readyState;
		this.emit('error', null);
	}

	emit(type: string, data: unknown, lastEventId = ''): void {
		const event = new MessageEvent(type, { data: JSON.stringify(data), lastEventId });
		for (const listener of this.listeners.get(type) ?? []) listener(event);
	}
}

function stubDocument(hidden: boolean) {
	const doc = {
		hidden,
		addEventListener: vi.fn(),
		removeEventListener: vi.fn()
	};
	vi.stubGlobal('document', doc);
	return doc;
}

function visibilityHandler(doc: { addEventListener: ReturnType<typeof vi.fn> }) {
	const call = doc.addEventListener.mock.calls.find(([type]) => type === 'visibilitychange');
	if (!call) throw new Error('visibilitychange listener was not registered');
	return call[1] as () => void;
}

beforeEach(() => {
	FakeEventSource.instances = [];
	vi.stubGlobal('EventSource', FakeEventSource);
});

afterEach(() => {
	vi.useRealTimers();
	vi.unstubAllGlobals();
});

describe('createMuxEventStream', () => {
	it('opens exactly one stream to the mux endpoint and ignores repeat connects', () => {
		const mux = createMuxEventStream();
		mux.connect();
		mux.connect();

		expect(FakeEventSource.instances).toHaveLength(1);
		expect(FakeEventSource.instances[0].url).toBe('/api/v3/events/stream');
		expect(mux.isConnected).toBe(true);
		mux.disconnect();
	});

	it('delivers named events to registered listeners and honors unsubscribe', () => {
		const mux = createMuxEventStream();
		mux.connect();
		const seen: unknown[] = [];
		const unsub = mux.on('wanted_new_candidates', (event) => {
			seen.push(JSON.parse((event as MessageEvent).data));
		});

		FakeEventSource.instances[0].emit('wanted_new_candidates', { count: 1 });
		expect(seen).toEqual([{ count: 1 }]);

		unsub();
		FakeEventSource.instances[0].emit('wanted_new_candidates', { count: 2 });
		expect(seen).toEqual([{ count: 1 }]);
		mux.disconnect();
	});

	it('hibernates while hidden, unless held, and reopens when visible again', () => {
		const doc = stubDocument(false);
		const mux = createMuxEventStream();
		mux.connect();
		const streams = FakeEventSource.instances;
		expect(streams).toHaveLength(1);
		const setHidden = (hidden: boolean) => {
			doc.hidden = hidden;
			visibilityHandler(doc)();
		};

		setHidden(true);
		expect(streams[0].closed).toBe(true);
		expect(mux.isConnected).toBe(false);

		setHidden(false);
		expect(streams).toHaveLength(2);
		expect(mux.isConnected).toBe(true);

		// Held, the same stream stays through hiding and showing, until the last release.
		const releases = [mux.hold(), mux.hold()];
		setHidden(true);
		setHidden(false);
		expect(streams).toHaveLength(2);
		expect(streams[1].closed).toBe(false);
		setHidden(true);
		releases[0]();
		releases[0]();
		expect(streams[1].closed).toBe(false);
		releases[1]();
		expect(streams[1].closed).toBe(true);
		// Held while hidden, a closed stream opens. It is lost from its break to the next hello.
		const release = mux.hold();
		expect(streams).toHaveLength(3);
		streams[2].emitError(FakeEventSource.CONNECTING);
		expect(mux.lostAt).not.toBeNull();
		streams[2].emit('stream.hello', { epoch: 'e1', seq: 1 }, '1');
		expect(mux.lostAt).toBeNull();
		release();
		mux.disconnect();
	});

	it('reattaches listeners to the reopened stream after hibernation', () => {
		const doc = stubDocument(false);
		const mux = createMuxEventStream();
		const seen: unknown[] = [];
		mux.on('snapshot', (event) => {
			seen.push(JSON.parse((event as MessageEvent).data));
		});
		mux.connect();

		doc.hidden = true;
		visibilityHandler(doc)();
		doc.hidden = false;
		visibilityHandler(doc)();

		FakeEventSource.instances[1].emit('snapshot', { sessions: [] });
		expect(seen).toEqual([{ sessions: [] }]);
		mux.disconnect();
	});

	it('stays down across visibility flips after disconnect', () => {
		const doc = stubDocument(false);
		const mux = createMuxEventStream();
		mux.connect();
		mux.disconnect();

		doc.hidden = true;
		visibilityHandler(doc)();
		doc.hidden = false;
		visibilityHandler(doc)();

		expect(FakeEventSource.instances).toHaveLength(1);
		expect(mux.isConnected).toBe(false);
	});

	it('skips stale reconnect notification when (epoch, seq) did not move while hidden', () => {
		const doc = stubDocument(false);
		const mux = createMuxEventStream();
		const staleCalls: boolean[] = [];
		mux.onConnect((stale) => staleCalls.push(stale));
		mux.on('snapshot', () => undefined);
		mux.connect();

		// Initial connect: always stale=true, records (e1, 5).
		FakeEventSource.instances[0].emit('stream.hello', { epoch: 'e1', seq: 5 }, '5');
		// Live frame advances seq to 7 via lastEventId.
		FakeEventSource.instances[0].emit('snapshot', { sessions: [] }, '7');

		// Hide and return with no new events (same epoch e1, seq 7).
		doc.hidden = true;
		visibilityHandler(doc)();
		doc.hidden = false;
		visibilityHandler(doc)();
		FakeEventSource.instances[1].emit('stream.hello', { epoch: 'e1', seq: 7 }, '7');

		// Hide and return after an event occurred (seq 8).
		doc.hidden = true;
		visibilityHandler(doc)();
		doc.hidden = false;
		visibilityHandler(doc)();
		FakeEventSource.instances[2].emit('stream.hello', { epoch: 'e1', seq: 8 }, '8');

		// Hide and return after a server restart (epoch e2, seq 0).
		doc.hidden = true;
		visibilityHandler(doc)();
		doc.hidden = false;
		visibilityHandler(doc)();
		FakeEventSource.instances[3].emit('stream.hello', { epoch: 'e2', seq: 0 }, '0');

		expect(staleCalls).toEqual([true, false, true, true]);
		mux.disconnect();
	});

	it('persists (epoch, seq) per user in localStorage, skips stale reload, and resets on user switch or logout', () => {
		const store = new Map<string, string>();
		vi.stubGlobal('localStorage', {
			getItem: (key: string) => store.get(key) ?? null,
			setItem: (key: string, value: string) => {
				store.set(key, value);
			},
			removeItem: (key: string) => {
				store.delete(key);
			}
		});

		const first = createMuxEventStream();
		const firstCalls: boolean[] = [];
		first.onConnect((stale) => firstCalls.push(stale));
		first.on('snapshot', () => undefined);
		first.connect('user-1');
		FakeEventSource.instances[0].emit('stream.hello', { epoch: 'e1', seq: 5 }, '5');
		FakeEventSource.instances[0].emit('snapshot', { sessions: [] }, '7');
		first.disconnect();
		expect(firstCalls).toEqual([true]);

		// Reload for same user with unchanged (e1, 7): skips reconnect invalidation.
		const reloaded = createMuxEventStream();
		const reloadCalls: boolean[] = [];
		reloaded.onConnect((stale) => reloadCalls.push(stale));
		reloaded.connect('user-1');
		FakeEventSource.instances[1].emit('stream.hello', { epoch: 'e1', seq: 7 }, '7');
		reloaded.disconnect();
		expect(reloadCalls).toEqual([false]);

		// Switch to another user: stored cursor for user-1 is discarded.
		const otherUser = createMuxEventStream();
		const otherCalls: boolean[] = [];
		otherUser.onConnect((stale) => otherCalls.push(stale));
		otherUser.connect('user-2');
		FakeEventSource.instances[2].emit('stream.hello', { epoch: 'e1', seq: 7 }, '7');
		otherUser.disconnect();
		expect(otherCalls).toEqual([true]);

		// Explicit logout clears stored cursor even if same user logs back in.
		clearStoredMuxCursor();
		const afterLogout = createMuxEventStream();
		const logoutCalls: boolean[] = [];
		afterLogout.onConnect((stale) => logoutCalls.push(stale));
		afterLogout.connect('user-2');
		FakeEventSource.instances[3].emit('stream.hello', { epoch: 'e1', seq: 7 }, '7');
		afterLogout.disconnect();
		expect(logoutCalls).toEqual([true]);

		// Throwing localStorage degrades cleanly.
		vi.stubGlobal('localStorage', {
			getItem: () => {
				throw new Error('blocked');
			},
			setItem: () => {
				throw new Error('blocked');
			},
			removeItem: () => {
				throw new Error('blocked');
			}
		});
		const restricted = createMuxEventStream();
		const restrictedCalls: boolean[] = [];
		restricted.onConnect((stale) => restrictedCalls.push(stale));
		restricted.connect('user-1');
		FakeEventSource.instances[4].emit('stream.hello', { epoch: 'e1', seq: 7 }, '7');
		restricted.disconnect();
		expect(restrictedCalls).toEqual([true]);
	});

	it('opens the stream again after a proxy error, waiting longer each time', () => {
		vi.useFakeTimers();
		const doc = stubDocument(false);
		const streams = FakeEventSource.instances;
		const hello = () => streams.at(-1)!.emit('stream.hello', { epoch: 'e1', seq: 5 }, '5');
		const opensAfter = (seconds: number) => {
			const open = streams.length;
			vi.advanceTimersByTime(seconds * 1_000 - 1);
			expect(streams).toHaveLength(open);
			vi.advanceTimersByTime(1);
			expect(streams).toHaveLength(open + 1);
		};
		const mux = createMuxEventStream();
		mux.connect();
		hello();

		// A dropped connection is the browser's to retry.
		streams[0].emitError(FakeEventSource.CONNECTING);
		vi.advanceTimersByTime(600_000);
		expect(streams).toHaveLength(1);

		// One HTTP error closes it for good.
		for (const wait of [5, 10, 20, 40, 80, 160, 300, 300]) {
			streams.at(-1)!.emitError(FakeEventSource.CLOSED);
			opensAfter(wait);
		}
		// A hello is not enough to start over; five minutes up is.
		hello();
		vi.advanceTimersByTime(299_000);
		streams.at(-1)!.emitError(FakeEventSource.CLOSED);
		opensAfter(300);
		hello();
		vi.advanceTimersByTime(300_000);
		streams.at(-1)!.emitError(FakeEventSource.CLOSED);
		opensAfter(5);

		// Nothing while the tab is hidden. Showing it opens one stream at
		// once, and only that one. Nothing once signed out.
		const open = streams.length;
		const setHidden = (hidden: boolean) => {
			doc.hidden = hidden;
			visibilityHandler(doc)();
		};
		streams.at(-1)!.emitError(FakeEventSource.CLOSED);
		setHidden(true);
		vi.advanceTimersByTime(600_000);
		expect(streams).toHaveLength(open);
		setHidden(false);
		streams.at(-1)!.emitError(FakeEventSource.CLOSED);
		setHidden(true);
		setHidden(false);
		vi.advanceTimersByTime(600_000);
		expect(streams).toHaveLength(open + 2);
		streams.at(-1)!.emitError(FakeEventSource.CLOSED);
		mux.disconnect();
		vi.advanceTimersByTime(600_000);
		expect(streams).toHaveLength(open + 2);
	});

	it('opens a stream that died without a sign again, and never a healthy one', () => {
		vi.useFakeTimers();
		const doc = stubDocument(false);
		const streams = FakeEventSource.instances;
		const mux = createMuxEventStream();
		mux.on('snapshot', () => undefined);
		const missed = vi.fn();
		mux.onMissed(missed);
		mux.connect();
		const event = (seq: number) => streams.at(-1)!.emit('snapshot', {}, String(seq));
		const beat = (epoch: string, seq: number) => {
			mux.heartbeatAnswered({ epoch, seq });
			vi.advanceTimersByTime(5_000);
		};
		streams[0].emit('stream.hello', { epoch: 'e1', seq: 5 }, '5');

		// Healthy: an answer may land before the event it counts, and a song
		// change sends two heartbeats at once.
		beat('e1', 5);
		mux.heartbeatAnswered({ epoch: 'e1', seq: 6 });
		mux.heartbeatAnswered({ epoch: 'e1', seq: 6 });
		vi.advanceTimersByTime(1_000);
		event(6);
		vi.advanceTimersByTime(5_000);
		for (let seq = 7; seq < 20; seq += 1) {
			beat('e1', seq);
			event(seq);
		}
		// Healthy: the browser reconnected by itself after a restart.
		streams[0].emit('stream.hello', { epoch: 'e2', seq: 2 }, '2');
		for (let n = 0; n < 5; n += 1) beat('e2', 2);
		expect(streams).toHaveLength(1);

		// Dead: event 3 never came. That is told at once, and once; the stream waits its turn.
		missed.mockClear();
		mux.heartbeatAnswered({ epoch: 'e2', seq: 3 });
		expect(missed).toHaveBeenCalledOnce();
		vi.advanceTimersByTime(5_000);
		beat('e2', 3);
		expect(missed).toHaveBeenCalledOnce();
		expect(streams).toHaveLength(2);
		streams[1].emit('stream.hello', { epoch: 'e2', seq: 3 }, '3');
		// Dead across a restart, whose numbers start over.
		beat('e3', 1);
		beat('e3', 1);
		beat('e3', 1);
		expect(streams).toHaveLength(3);
		streams[2].emit('stream.hello', { epoch: 'e3', seq: 1 }, '1');

		// Refused out loud, it is closed until its turn. An event that goes past it is told all the
		// same, and a server that was away and is back opens it now, once.
		streams[2].readyState = 2;
		streams[2].emit('error', null);
		missed.mockClear();
		mux.heartbeatAnswered({ epoch: 'e3', seq: 2 });
		expect(missed).toHaveBeenCalledOnce();
		expect(streams).toHaveLength(3);
		mux.serverBack();
		mux.serverBack();
		expect(streams).toHaveLength(4);
		streams[3].emit('stream.hello', { epoch: 'e3', seq: 2 }, '2');

		// A hidden tab has no stream to miss anything.
		doc.hidden = true;
		visibilityHandler(doc)();
		missed.mockClear();
		for (let seq = 3; seq < 9; seq += 1) beat('e3', seq);
		mux.serverBack();
		expect([streams.length, missed.mock.calls.length]).toEqual([4, 0]);
		mux.disconnect();
	});
});
