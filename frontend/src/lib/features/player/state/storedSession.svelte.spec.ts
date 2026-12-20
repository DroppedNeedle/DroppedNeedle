import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { QueueItem } from '$lib/features/player/playback/types';
import { authStore } from '$lib/stores/authStore.svelte';
import {
	freshStore,
	forgetAsAnotherTab,
	queueOnDisk,
	readStored,
	storeAsAnotherTab
} from '$lib/test/storedSession';
import {
	POSITION_KEY,
	V3_KEY,
	flushStoredQueue,
	getStoredSession,
	loadStoredSession,
	storeSessionData,
	type StoredSession
} from './storedSession';

const song = (id: string | number, long = false): QueueItem => ({
	trackSourceId: `song-${id}`,
	trackName: long ? `Song ${id} ${'x'.repeat(300)}` : `Song ${id}`,
	artistName: 'Artist',
	trackNumber: typeof id === 'number' ? id + 1 : 1,
	albumId: 'album-1',
	albumName: 'Album',
	coverUrl: null,
	sourceType: 'local',
	format: 'flac',
	duration: 240,
	availableSources: ['local'],
	sourceIds: { local: `song-${id}` }
});

const session = (
	userId: string,
	ids: (string | number | QueueItem)[],
	currentIndex: number,
	extra: Partial<StoredSession> = {}
): StoredSession => {
	const queue = ids.map((id) => (typeof id === 'object' ? id : song(id)));
	const current = queue[currentIndex] ?? queue[0];
	return {
		userId,
		nowPlaying: {
			albumId: current.albumId,
			albumName: current.albumName,
			artistName: current.artistName,
			coverUrl: current.coverUrl,
			sourceType: current.sourceType,
			trackSourceId: current.trackSourceId,
			trackName: current.trackName
		},
		queue,
		currentIndex,
		progress: 0,
		shuffleEnabled: false,
		shuffleOrder: [],
		...extra
	};
};

const idsOf = (session: StoredSession | null) =>
	session?.queue.map((item) => item.trackSourceId) ?? [];

function signIn(id: string): void {
	authStore.setUser({
		id,
		display_name: id,
		role: 'user',
		email: null,
		avatar_url: null,
		username: id,
		username_display: id,
		providers: ['local']
	});
}

async function rawOnDisk(): Promise<string | undefined> {
	return (await queueOnDisk()) as string | undefined;
}

function positionRev(): string {
	return (JSON.parse(localStorage.getItem(POSITION_KEY)!) as { rev: string }).rev;
}

async function resetDisk(): Promise<void> {
	storeSessionData(null);
	await expect.poll(rawOnDisk).toBeUndefined();
	localStorage.clear();
}

type FakeTransaction = {
	objectStore: () => FakeStore;
	oncomplete: (() => void) | null;
	onsuccess: (() => void) | null;
	onabort: (() => void) | null;
	onerror: (() => void) | null;
	error?: unknown;
};

type FakeStore = {
	transaction: FakeTransaction;
	put: ReturnType<typeof vi.fn>;
	delete: ReturnType<typeof vi.fn>;
	get: ReturnType<typeof vi.fn>;
};

/** Holds the next write transaction open until the returned tx settles. */
function hungTransactions() {
	let putCalled: () => void = () => {};
	const putDone = new Promise<void>((resolve) => {
		putCalled = resolve;
	});
	const store = {
		transaction: null as unknown as FakeTransaction,
		put: vi.fn(() => putCalled()),
		delete: vi.fn(),
		get: vi.fn()
	};
	const tx: FakeTransaction = {
		objectStore: () => store,
		oncomplete: null,
		onsuccess: null,
		onabort: null,
		onerror: null
	};
	store.transaction = tx;
	const spy = vi
		.spyOn(IDBDatabase.prototype, 'transaction')
		.mockImplementation(() => tx as unknown as IDBTransaction);
	return { spy, tx, store, putDone };
}

describe('storedSession', () => {
	beforeEach(async () => {
		vi.useRealTimers();
		authStore.clear();
		localStorage.clear();
		await resetDisk();
	});

	afterEach(async () => {
		vi.useRealTimers();
		vi.restoreAllMocks();
		Reflect.deleteProperty(document, 'visibilityState');
		storeSessionData(null);
		await expect.poll(rawOnDisk).toBeUndefined();
		localStorage.clear();
		authStore.clear();
	});

	it('keeps the person’s queue across reloads and tabs, at any length, and only theirs', async () => {
		signIn('user-a');

		// 1. Ten thousand songs survive a reload where localStorage would be over quota.
		const setItem = Storage.prototype.setItem;
		const quota = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(function (
			this: Storage,
			key: string,
			value: string
		) {
			if (key === V3_KEY && value.length > 5_000_000) {
				throw new DOMException('', 'QuotaExceededError');
			}
			setItem.call(this, key, value);
		});
		const long = session(
			'user-a',
			Array.from({ length: 10_000 }, (_, i) => song(i, true)),
			1234,
			{ progress: 12 }
		);
		storeSessionData(long);
		await flushStoredQueue();
		const longReload = await readStored('user-a');
		expect(longReload?.queue).toHaveLength(10_000);
		expect(longReload?.queue[0].trackSourceId).toBe('song-0');
		expect(longReload?.queue[1234].trackSourceId).toBe('song-1234');
		expect([longReload?.currentIndex, longReload?.progress]).toEqual([1234, 12]);
		expect(localStorage.getItem(V3_KEY)).toBeNull();
		quota.mockRestore();
		await resetDisk();

		// 2. Writes start at once, coalesce a burst 3 s after its end, and write at
		// least every 15-18 s during a longer one. A no-op reorder writes nothing.
		vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'Date'] });
		const put = vi.spyOn(IDBObjectStore.prototype, 'put');
		const set = vi.spyOn(Storage.prototype, 'setItem');
		let burst = session('user-a', ['a'], 0);
		storeSessionData(burst);
		await flushStoredQueue();
		expect(put).toHaveBeenCalledTimes(1);
		for (const id of ['b', 'c', 'd']) {
			burst = session('user-a', [...burst.queue.map((item) => item.trackSourceId), id], 0);
			storeSessionData(burst);
		}
		expect(put).toHaveBeenCalledTimes(1);
		await vi.advanceTimersByTimeAsync(2999);
		expect(put).toHaveBeenCalledTimes(1);
		await vi.advanceTimersByTimeAsync(1);
		await flushStoredQueue();
		expect(put).toHaveBeenCalledTimes(2);

		// Let the 3 s window close with nothing waiting.
		await vi.advanceTimersByTimeAsync(3000);
		const idlePuts = put.mock.calls.length;
		let burstCount = 0;
		for (let second = 0; second < 18; second++) {
			await vi.advanceTimersByTimeAsync(1000);
			burstCount++;
			burst = session('user-a', [`burst-${burstCount}`], 0, { progress: burstCount });
			storeSessionData(burst);
		}
		// The burst must have written inside its 15-18 s window before any forced flush.
		expect(put.mock.calls.length).toBeGreaterThan(idlePuts + 1);
		await flushStoredQueue();
		expect(put.mock.calls.length).toBeGreaterThanOrEqual(idlePuts + 3);
		expect(put.mock.calls.length).toBeLessThan(idlePuts + burstCount);

		// Close the open window, then a no-op reorder writes neither a queue nor a pointer.
		await vi.advanceTimersByTimeAsync(3000);
		put.mockClear();
		set.mockClear();
		const current = getStoredSession('user-a')!;
		storeSessionData(current);
		expect(put).not.toHaveBeenCalled();
		expect(set).not.toHaveBeenCalled();
		put.mockRestore();
		set.mockRestore();
		storeSessionData(null);
		vi.useRealTimers();
		await expect.poll(rawOnDisk).toBeUndefined();
		localStorage.clear();

		// 3. A hung write is covered by the previous commit until the page hides,
		// when the due queue goes synchronously to V3 instead.
		const previous = session('user-a', ['p1', 'p2'], 0, { progress: 12 });
		const newer = session('user-a', ['n1', 'n2'], 1, { progress: 90 });
		storeSessionData(previous);
		await flushStoredQueue();
		const hung = hungTransactions();
		const hungTab = await freshStore();
		hungTab.storeSessionData(newer);
		await hung.putDone;
		hung.spy.mockRestore();
		const beforeHide = await readStored('user-a');
		expect(idsOf(beforeHide)).toEqual(['song-p1', 'song-p2']);
		expect([beforeHide?.currentIndex, beforeHide?.progress]).toEqual([0, 12]);

		Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true });
		document.dispatchEvent(new Event('visibilitychange'));
		Reflect.deleteProperty(document, 'visibilityState');
		const afterHide = await readStored('user-a');
		expect(idsOf(afterHide)).toEqual(['song-n1', 'song-n2']);
		expect([afterHide?.currentIndex, afterHide?.progress]).toEqual([1, 90]);
		await resetDisk();

		// 4. Two tabs: the second's store makes the first re-stamp its next store;
		// a late write and fallback from the first after the second forgot do
		// nothing; a late forget delete does not remove a newer queue.
		const first = {
			...session('user-a', ['a1'], 0, { progress: 5 }),
			shuffleEnabled: true,
			shuffleOrder: [0]
		};
		storeSessionData(first);
		await flushStoredQueue();
		const firstRev = positionRev();
		await storeAsAnotherTab(session('user-a', ['b1'], 0, { progress: 20 }));
		expect(idsOf(await readStored('user-a'))).toEqual(['song-b1']);
		const secondRev = positionRev();
		const firstMoved = { ...first, progress: 30 };
		expect(firstMoved.queue).toBe(first.queue);
		expect(firstMoved.shuffleOrder).toBe(first.shuffleOrder);
		storeSessionData(firstMoved);
		await flushStoredQueue();
		const restampedRev = positionRev();
		expect(restampedRev).not.toBe(secondRev);
		expect(restampedRev).not.toBe(firstRev);
		const restamped = await readStored('user-a');
		expect(idsOf(restamped)).toEqual(['song-a1']);
		expect(restamped?.progress).toBe(30);

		await resetDisk();
		const late = hungTransactions();
		storeSessionData(session('user-a', ['late1'], 0, { progress: 10 }));
		await late.putDone;
		late.spy.mockRestore();
		storeSessionData(session('user-a', ['late2'], 0, { progress: 11 }));
		const lateWrite = flushStoredQueue();
		await storeAsAnotherTab(session('user-a', ['claimed'], 0, { progress: 50 }));
		await forgetAsAnotherTab();
		await expect.poll(rawOnDisk).toBeUndefined();
		const realPut = vi.spyOn(IDBObjectStore.prototype, 'put');
		late.tx.onerror?.();
		await lateWrite;
		expect(realPut).not.toHaveBeenCalled();
		expect(localStorage.getItem(V3_KEY)).toBeNull();
		expect(await rawOnDisk()).toBeUndefined();
		realPut.mockRestore();

		await resetDisk();
		storeSessionData(session('user-a', ['old'], 0, { progress: 1 }));
		await flushStoredQueue();
		const forgetter = await freshStore();
		const originalTransaction = IDBDatabase.prototype.transaction;
		const readwriteTxs: Promise<void>[] = [];
		let secondTx: () => void = () => {};
		const twoTxs = new Promise<void>((resolve) => {
			secondTx = resolve;
		});
		const txSpy = vi.spyOn(IDBDatabase.prototype, 'transaction').mockImplementation(function (
			this: IDBDatabase,
			storeNames: string | Iterable<string>,
			mode?: IDBTransactionMode
		) {
			const tx = originalTransaction.call(this, storeNames, mode);
			if (mode === 'readwrite') {
				readwriteTxs.push(
					new Promise<void>((resolve) => {
						tx.addEventListener('complete', () => resolve());
						tx.addEventListener('abort', () => resolve());
					})
				);
				if (readwriteTxs.length === 2) secondTx();
			}
			return tx;
		});
		forgetter.storeSessionData(null);
		storeSessionData(session('user-a', ['kept'], 0, { progress: 33 }));
		await flushStoredQueue();
		await twoTxs;
		await Promise.all(readwriteTxs);
		txSpy.mockRestore();
		expect(idsOf(await readStored('user-a'))).toEqual(['song-kept']);
		expect((await readStored('user-a'))?.progress).toBe(33);
		await resetDisk();

		// 5. Nothing of another account resumes: A's record with B's pointer, A's
		// 3.5 V3 when B is signed in, or a load started for A finishing after B signs in.
		storeSessionData(session('user-a', ['a-private'], 0, { progress: 4 }));
		await flushStoredQueue();
		const bPointer = JSON.stringify({
			userId: 'user-b',
			rev: 'b:1',
			nowPlaying: session('user-b', ['b-own'], 0).nowPlaying,
			currentIndex: 0,
			progress: 7
		});
		localStorage.setItem(POSITION_KEY, bPointer);
		signIn('user-b');
		expect(await readStored('user-b')).toBeNull();
		expect(getStoredSession('user-b')).toBeNull();
		await resetDisk();

		const aV3 = JSON.stringify(session('user-a', ['a-v3'], 0, { progress: 8 }));
		localStorage.setItem(V3_KEY, aV3);
		signIn('user-b');
		expect(await readStored('user-b')).toBeNull();
		expect(localStorage.getItem(V3_KEY)).toBe(aV3);
		await resetDisk();

		signIn('user-a');
		await storeAsAnotherTab(session('user-a', ['a-late'], 0, { progress: 9 }));
		const rawA = await rawOnDisk();
		expect(typeof rawA).toBe('string');
		type FakeGet = {
			result?: unknown;
			oncomplete?: () => void;
			onsuccess?: () => void;
			onabort?: () => void;
			onerror?: () => void;
		};
		let gotRequest: (request: FakeGet) => void = () => {};
		const requestArrived = new Promise<FakeGet>((resolve) => {
			gotRequest = resolve;
		});
		const getSpy = vi.spyOn(IDBObjectStore.prototype, 'get').mockImplementation(() => {
			const request: FakeGet = {};
			gotRequest(request);
			return request as unknown as IDBRequest;
		});
		const loading = loadStoredSession('user-a');
		const request = await requestArrived;
		signIn('user-b');
		request.result = rawA;
		request.onsuccess?.();
		expect(await loading).toBeNull();
		expect(getStoredSession('user-a')).toBeNull();
		expect(getStoredSession('user-b')).toBeNull();
		getSpy.mockRestore();
		await resetDisk();

		// 6. Upgrade: a 3.5 V3 resumes and is removed after the commit; a kill
		// before that commit still resumes from the V3 next open; an old-code
		// tab's newer no-rev V3 wins over the older IndexedDB record.
		signIn('user-a');
		const legacy = session('user-a', ['legacy', 'legacy2'], 1, { progress: 21 });
		localStorage.setItem(V3_KEY, JSON.stringify(legacy));
		const upgraded = await loadStoredSession('user-a');
		expect(idsOf(upgraded)).toEqual(['song-legacy', 'song-legacy2']);
		expect([upgraded?.currentIndex, upgraded?.progress]).toEqual([1, 21]);
		await flushStoredQueue();
		expect(localStorage.getItem(V3_KEY)).toBeNull();
		expect(idsOf(await readStored('user-a'))).toEqual(['song-legacy', 'song-legacy2']);
		await resetDisk();

		const killedSession = session('user-a', ['killed'], 1, { progress: 44 });
		localStorage.setItem(V3_KEY, JSON.stringify(killedSession));
		const killedWrite = hungTransactions();
		const killedTab = await freshStore();
		const killedOpen = await killedTab.loadStoredSession('user-a');
		expect(idsOf(killedOpen)).toEqual(['song-killed']);
		await killedWrite.putDone;
		killedWrite.spy.mockRestore();
		expect(await rawOnDisk()).toBeUndefined();
		expect(localStorage.getItem(POSITION_KEY)).not.toBeNull();
		const nextOpen = await readStored('user-a');
		expect(idsOf(nextOpen)).toEqual(['song-killed']);
		expect([nextOpen?.currentIndex, nextOpen?.progress]).toEqual([1, 44]);
		expect(localStorage.getItem(V3_KEY)).not.toBeNull();
		await resetDisk();

		storeSessionData(session('user-a', ['idb-old'], 0, { progress: 12 }));
		await flushStoredQueue();
		const oldCodeV3 = session('user-a', ['old-code'], 1, { progress: 44 });
		localStorage.setItem(V3_KEY, JSON.stringify(oldCodeV3));
		const oldCodeWins = await readStored('user-a');
		expect(idsOf(oldCodeWins)).toEqual(['song-old-code']);
		expect([oldCodeWins?.currentIndex, oldCodeWins?.progress]).toEqual([1, 44]);
		await resetDisk();

		// 7. Broken IndexedDB: V3 is the fallback for a 3,000-song queue; a failed
		// put for a newer queue leaves the newer one in V3 and resumes it.
		signIn('user-a');
		const broken = vi.spyOn(IDBFactory.prototype, 'open').mockImplementation(() => {
			throw new Error('IndexedDB unavailable');
		});
		const brokenTab = await freshStore();
		brokenTab.storeSessionData(
			session(
				'user-a',
				Array.from({ length: 3000 }, (_, i) => song(i)),
				0,
				{ progress: 7 }
			)
		);
		await brokenTab.flushStoredQueue();
		expect(localStorage.getItem(V3_KEY)).not.toBeNull();
		const threeThousand = await readStored('user-a');
		expect(threeThousand?.queue).toHaveLength(3000);
		expect(threeThousand?.progress).toBe(7);
		broken.mockRestore();
		await resetDisk();

		storeSessionData(session('user-a', ['idb-q1'], 0, { progress: 5 }));
		await flushStoredQueue();
		const failPut = vi.spyOn(IDBObjectStore.prototype, 'put').mockImplementationOnce(() => {
			throw new Error('put failed');
		});
		storeSessionData(session('user-a', ['idb-q2'], 0, { progress: 6 }));
		await flushStoredQueue();
		failPut.mockRestore();
		expect(localStorage.getItem(V3_KEY)).not.toBeNull();
		const failedQ2 = await readStored('user-a');
		expect(idsOf(failedQ2)).toEqual(['song-idb-q2']);
		expect(failedQ2?.progress).toBe(6);
	});
});
