import { PERSISTER_KEY_PREFIX } from '@tanstack/svelte-query-persist-client';
import { clear, createStore, del, entries, get, promisifyRequest } from 'idb-keyval';
import type { PersistedStorage, StoredQuery } from './persistedCache';

const persistedStore = createStore('keyval-store', 'keyval');
const REMOVAL_BATCH_SIZE = 128;

let cacheEpoch = 0;
let activeClear: Promise<void> | null = null;
// Tracks ONLY writes/sweeps that have already passed `activeClear` and entered IDB.
// Each entry is wrapped with `.then(noop, noop)` so draining never triggers unhandled rejections.
const inFlightWrites = new Set<Promise<void>>(); // eslint-disable-line svelte/prefer-svelte-reactivity -- non-reactive internal write barrier
const noop = () => undefined;

/** Monotonic generation incremented synchronously on every full cache clear. */
export function getPersistedCacheEpoch(): number {
	return cacheEpoch;
}

async function waitForClear(): Promise<void> {
	while (activeClear !== null) {
		await activeClear;
	}
}

async function trackWrite<T>(writePromise: Promise<T>): Promise<T> {
	const tracked = writePromise.then(noop, noop);
	inFlightWrites.add(tracked);
	try {
		return await writePromise;
	} finally {
		inFlightWrites.delete(tracked);
	}
}

/**
 * Wipe every persisted query from IndexedDB on a user switch: the per-query
 * entries written by {@link createIDBStorage}. All reads, writes, sweeps, and
 * clears share `persistedStore`, and clears serialize behind in-flight writes
 * while synchronously fencing prior-epoch saves via `cacheEpoch`.
 */
export async function clearPersistedQueryCache(): Promise<void> {
	cacheEpoch += 1;
	const prevClear = activeClear;
	const { promise: myGate, resolve: release } = Promise.withResolvers<void>();
	activeClear = myGate;
	try {
		if (prevClear) await prevClear;
		while (inFlightWrites.size > 0) {
			await Promise.allSettled([...inFlightWrites]);
		}
		await clear(persistedStore);
	} finally {
		if (activeClear === myGate) activeClear = null;
		release();
	}
}

export type PersistedQueryPredicate = (
	query: Pick<StoredQuery, 'queryKey' | 'provider'>
) => boolean;

function asPersistedQuery(value: unknown): StoredQuery | null {
	if (typeof value !== 'object' || value === null) return null;
	const candidate = value as Partial<StoredQuery>;
	if (
		typeof candidate.buster !== 'string' ||
		typeof candidate.queryHash !== 'string' ||
		!Array.isArray(candidate.queryKey) ||
		typeof candidate.state !== 'object' ||
		candidate.state === null
	) {
		return null;
	}
	return candidate as StoredQuery;
}

/**
 * Remove only persisted query rows whose decoded query key matches `predicate`.
 * Rows outside the persister key namespace and malformed rows are retained.
 */
export async function removePersistedQueries(predicate: PersistedQueryPredicate): Promise<void> {
	const startEpoch = cacheEpoch;
	const storageKeyPrefix = `${PERSISTER_KEY_PREFIX}-`;
	let firstFailure: unknown;
	let removalFailed = false;
	const recordFailure = (error: unknown) => {
		if (!removalFailed) firstFailure = error;
		removalFailed = true;
	};

	const sweep = async (
		after: IDBValidKey | undefined,
		until: IDBValidKey | undefined,
		batchSize: number
	): Promise<{ last: IDBValidKey | undefined; exhausted: boolean; aborted: boolean }> => {
		while (activeClear !== null) {
			if (startEpoch !== cacheEpoch) return { last: after, exhausted: true, aborted: false };
			await activeClear;
		}
		if (startEpoch !== cacheEpoch) return { last: after, exhausted: true, aborted: false };

		return trackWrite(
			persistedStore('readwrite', (store) => {
				if (startEpoch !== cacheEpoch) {
					return { last: after, exhausted: true, aborted: false };
				}
				const { promise, resolve } = Promise.withResolvers<{
					last: IDBValidKey | undefined;
					exhausted: boolean;
					aborted: boolean;
				}>();
				let last = after;
				let visited = 0;
				let exhausted = false;
				const range =
					after === undefined
						? until === undefined
							? undefined
							: IDBKeyRange.upperBound(until)
						: until === undefined
							? IDBKeyRange.lowerBound(after, true)
							: IDBKeyRange.bound(after, until, true);
				const request = store.openCursor(range);
				request.onsuccess = () => {
					const cursor = request.result;
					if (!cursor) {
						exhausted = true;
						return;
					}
					last = cursor.key;
					visited++;
					if (typeof cursor.key === 'string' && cursor.key.startsWith(storageKeyPrefix)) {
						const query = asPersistedQuery(cursor.value);
						let matches = false;
						try {
							matches = query !== null && predicate(query);
						} catch {
							// A malformed predicate result must not remove the row.
						}
						if (matches) {
							try {
								const deletion = store.delete(cursor.key);
								deletion.onerror = (event) => {
									recordFailure(deletion.error);
									event.preventDefault();
									event.stopPropagation();
								};
							} catch (error) {
								recordFailure(error);
							}
						}
					}
					if (visited < batchSize) {
						try {
							cursor.continue();
						} catch (error) {
							recordFailure(error);
						}
					}
				};
				store.transaction.oncomplete = () => resolve({ last, exhausted, aborted: false });
				store.transaction.onabort = () => {
					recordFailure(store.transaction.error);
					resolve({ last, exhausted, aborted: true });
				};
				return promise;
			})
		);
	};

	let after: IDBValidKey | undefined;
	while (true) {
		const batch = await sweep(after, undefined, REMOVAL_BATCH_SIZE);
		if (batch.aborted && batch.last !== undefined) {
			// An abort rolls back successful requests too; retry that range row by row.
			let retryAfter = after;
			while (retryAfter === undefined || indexedDB.cmp(retryAfter, batch.last) < 0) {
				const retried = await sweep(retryAfter, batch.last, 1);
				if (retried.last === retryAfter) break;
				retryAfter = retried.last;
				if (retried.exhausted) break;
			}
		}
		if (batch.exhausted || batch.last === after) break;
		after = batch.last;
	}
	if (removalFailed) throw firstFailure;
}

export function createIDBStorage(): PersistedStorage {
	return {
		getEpoch: getPersistedCacheEpoch,
		getItem: async (key: string) => {
			await waitForClear();
			return await get<StoredQuery>(key, persistedStore);
		},
		setItem: async (key: string, value: StoredQuery, expectedEpoch?: number) => {
			const writeEpoch = expectedEpoch ?? cacheEpoch;
			while (activeClear !== null) {
				if (writeEpoch !== cacheEpoch) return;
				await activeClear;
			}
			if (writeEpoch !== cacheEpoch) return;

			const snapshot = $state.snapshot(value);
			const writePromise = persistedStore('readwrite', (store) => {
				if (writeEpoch !== cacheEpoch) return;
				store.put(snapshot, key);
				return promisifyRequest(store.transaction);
			});
			await trackWrite(writePromise);
		},
		removeItem: async (key: string, expectedEpoch?: number) => {
			const opEpoch = expectedEpoch ?? cacheEpoch;
			while (activeClear !== null) {
				if (opEpoch !== cacheEpoch) return;
				await activeClear;
			}
			if (opEpoch !== cacheEpoch) return;

			await trackWrite(del(key, persistedStore));
		},
		entries: async () => {
			await waitForClear();
			return await entries<string, StoredQuery>(persistedStore);
		}
	};
}
