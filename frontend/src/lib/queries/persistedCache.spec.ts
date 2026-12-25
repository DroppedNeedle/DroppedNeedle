import { describe, expect, it, vi } from 'vitest';
import { notifyManager, QueryClient, QueryObserver } from '@tanstack/svelte-query';
import { PERSISTER_KEY_PREFIX, type AsyncStorage } from '@tanstack/svelte-query-persist-client';
import {
	PERSIST,
	PERSIST_PROVIDER,
	PERSISTED_CACHE_BUSTER,
	createPersistedQueryPersister,
	type StoredQuery
} from './persistedCache';
import { HomeQueryKeyFactory } from '$lib/queries/featureKeys';
import { LibraryQueryKeyFactory } from '$lib/features/library/queries/LibraryQueryKeyFactory';
import { RequestQueryKeyFactory } from '$lib/features/requests/queries/RequestQueryKeyFactory';

function memoryStorage() {
	const rows = new Map<string, StoredQuery>();
	const storage: AsyncStorage<StoredQuery> = {
		getItem: (key) => rows.get(key),
		setItem: (key, value) => {
			rows.set(key, value);
		},
		removeItem: (key) => {
			rows.delete(key);
		},
		entries: () => [...rows.entries()]
	};
	return { storage, rows };
}

function storedRow(queryKey: readonly unknown[], data: unknown, buster: string): StoredQuery {
	return {
		buster,
		queryHash: JSON.stringify(queryKey),
		queryKey,
		state: {
			data,
			dataUpdateCount: 1,
			dataUpdatedAt: Date.now(),
			error: null,
			errorUpdateCount: 0,
			errorUpdatedAt: 0,
			fetchFailureCount: 0,
			fetchFailureReason: null,
			fetchMeta: null,
			isInvalidated: false,
			status: 'success',
			fetchStatus: 'idle'
		}
	};
}

function setup(stamp = () => 'source-a') {
	const { storage, rows } = memoryStorage();
	const persister = createPersistedQueryPersister(storage, stamp);
	const client = new QueryClient({
		defaultOptions: { queries: { retry: false, persister: persister.persisterFn } }
	});
	return { rows, persister, client };
}

const settled = async () => {
	await new Promise<void>((resolve) => notifyManager.schedule(resolve));
	await Promise.resolve();
};

describe('the browser copy of query answers', () => {
	it('keeps nothing of a query that does not ask to persist', async () => {
		const { rows, client } = setup();
		await client.fetchQuery({
			queryKey: RequestQueryKeyFactory.active('a'),
			queryFn: () => ({ items: [1] })
		});
		await settled();
		expect(rows.size).toBe(0);
	});

	it('keeps a query that asks to persist', async () => {
		const { rows, client } = setup();
		await client.fetchQuery({
			queryKey: LibraryQueryKeyFactory.catalog.stats('a'),
			meta: PERSIST,
			queryFn: () => ({ albums: [1] })
		});
		await settled();
		expect([...rows.values()].map((row) => row.state.data)).toEqual([{ albums: [1] }]);
	});

	it('keeps only the first page of a long list', async () => {
		const { rows, client } = setup();
		const result = await client.infiniteQuery({
			queryKey: LibraryQueryKeyFactory.catalog.albums('a', { limit: 50 }),
			meta: PERSIST,
			initialPageParam: 0,
			pages: 3,
			getNextPageParam: (last: { next: number }) => last.next,
			queryFn: ({ pageParam }) => ({ items: [pageParam], next: pageParam + 1 })
		});
		await settled();
		expect(result.pages).toHaveLength(3);
		expect([...rows.values()].map((row) => row.state.data)).toEqual([
			{ pages: [{ items: [0], next: 1 }], pageParams: [0] }
		]);
	});

	it('keeps a plain answer whole, even one with pages in it', async () => {
		const { rows, client } = setup();
		const answer = { pages: [{ items: [1] }, { items: [2] }], pageParams: [0, 1] };
		await client.fetchQuery({
			queryKey: LibraryQueryKeyFactory.catalog.stats('a'),
			meta: PERSIST,
			queryFn: () => answer
		});
		await settled();
		expect([...rows.values()].map((row) => row.state.data)).toEqual([answer]);
	});

	it('never restores a provider answer under another MusicBrainz source', async () => {
		let source = 'source-a';
		const { rows, persister, client } = setup(() => source);
		const queryKey = HomeQueryKeyFactory.home('a');
		await client.fetchQuery({ queryKey, meta: PERSIST_PROVIDER, queryFn: () => 'from a' });
		await settled();
		const [row] = [...rows.values()];
		expect(row.provider).toBe('musicbrainz:source-a');

		source = 'source-b';
		await expect(persister.read(row.queryHash, 'musicbrainz:source-b')).resolves.toBeUndefined();
		expect(rows.size).toBe(0);
	});

	it('drops a row from an older cache version instead of restoring it', async () => {
		const { rows, persister } = setup();
		const row = storedRow(HomeQueryKeyFactory.home('v2-user'), { display_name: 'V2 user' }, '');
		rows.set(`${PERSISTER_KEY_PREFIX}-${row.queryHash}`, row);

		await expect(persister.read(row.queryHash, undefined)).resolves.toBeUndefined();
		expect(rows.size).toBe(0);
	});

	it('restores a row stamped with the current version', async () => {
		const { rows, persister } = setup();
		const row = storedRow(HomeQueryKeyFactory.home('a'), { sections: [] }, PERSISTED_CACHE_BUSTER);
		rows.set(`${PERSISTER_KEY_PREFIX}-${row.queryHash}`, row);

		await expect(persister.read(row.queryHash, undefined)).resolves.toEqual(row);
	});

	it('restores a saved long list as its first page', async () => {
		const { rows, client } = setup();
		const queryKey = LibraryQueryKeyFactory.catalog.albums('a', { limit: 50 });
		const row = storedRow(
			queryKey,
			{
				pages: [
					{ items: ['saved'], next: 1 },
					{ items: ['saved'], next: 2 }
				],
				pageParams: [0, 1]
			},
			PERSISTED_CACHE_BUSTER
		);
		rows.set(`${PERSISTER_KEY_PREFIX}-${row.queryHash}`, row);

		const result = await client.infiniteQuery({
			queryKey,
			meta: PERSIST,
			initialPageParam: 0,
			getNextPageParam: (last: { next: number }) => last.next,
			queryFn: ({ pageParam }) => ({ items: ['fetched'], next: pageParam + 1 })
		});
		expect(result.pages).toEqual([{ items: ['saved'], next: 1 }]);
	});

	it('fences a scheduled save when the cache epoch bumps before it runs', async () => {
		const rows = new Map<string, StoredQuery>();
		let epoch = 0;
		const storage = {
			getEpoch: () => epoch,
			getItem: (key: string) => rows.get(key),
			setItem: (key: string, value: StoredQuery, expectedEpoch?: number) => {
				if (expectedEpoch !== undefined && expectedEpoch !== epoch) return;
				rows.set(key, value);
			},
			removeItem: (key: string, expectedEpoch?: number) => {
				if (expectedEpoch !== undefined && expectedEpoch !== epoch) return;
				rows.delete(key);
			},
			entries: () => [...rows.entries()] as [string, StoredQuery][]
		};
		const persister = createPersistedQueryPersister(storage, () => 'source-a');
		const client = new QueryClient({
			defaultOptions: { queries: { retry: false, persister: persister.persisterFn } }
		});

		await client.fetchQuery({
			queryKey: LibraryQueryKeyFactory.catalog.stats('user-a'),
			meta: PERSIST,
			queryFn: () => ({ albums: [1] })
		});
		// Clear immediately before notifyManager.schedule flushes save().
		epoch += 1;
		rows.clear();
		client.clear();

		await settled();
		expect(rows.size).toBe(0);
	});

	it('drops a stale-epoch read without deleting a newer user row or refreshing an evicted query', async () => {
		const rows = new Map<string, StoredQuery>();
		let epoch = 0;
		const readGate = Promise.withResolvers<StoredQuery | undefined>();
		const key = HomeQueryKeyFactory.home('user-a');
		const oldRow = storedRow(key, { sections: ['old'] }, '');
		const freshRow = storedRow(key, { sections: ['fresh'] }, PERSISTED_CACHE_BUSTER);
		const storageKey = `${PERSISTER_KEY_PREFIX}-${oldRow.queryHash}`;
		rows.set(storageKey, oldRow);

		let gateNextRead = true;
		const storage = {
			getEpoch: () => epoch,
			getItem: async (k: string) => {
				if (gateNextRead) {
					gateNextRead = false;
					return await readGate.promise;
				}
				return rows.get(k);
			},
			setItem: (k: string, value: StoredQuery, expectedEpoch?: number) => {
				if (expectedEpoch !== undefined && expectedEpoch !== epoch) return;
				rows.set(k, value);
			},
			removeItem: (k: string, expectedEpoch?: number) => {
				if (expectedEpoch !== undefined && expectedEpoch !== epoch) return;
				rows.delete(k);
			},
			entries: () => [...rows.entries()] as [string, StoredQuery][]
		};
		const persister = createPersistedQueryPersister(storage, () => 'source-a');

		// 1. Stale-epoch read() returns undefined without deleting a fresh next-epoch row.
		const pendingRead = persister.read(oldRow.queryHash, undefined);
		epoch += 1;
		rows.set(storageKey, freshRow);
		readGate.resolve(oldRow);

		await expect(pendingRead).resolves.toBeUndefined();
		expect(rows.get(storageKey)).toEqual(freshRow);

		// 2. persisterFn restore branch skips stale refresh when epoch bumps before macrotask flushes.
		const staleRestorable = storedRow(key, { sections: ['cached'] }, PERSISTED_CACHE_BUSTER);
		staleRestorable.state.dataUpdatedAt = Date.now() - 10_000;
		rows.set(storageKey, staleRestorable);

		// Control case: with an active observer and unchanged epoch, stale restore refreshes via queryFn.
		const controlClient = new QueryClient({
			defaultOptions: { queries: { retry: false, persister: persister.persisterFn } }
		});
		const controlQueryFn = vi.fn(() => ({ sections: ['network'] }));
		const controlObserver = new QueryObserver(controlClient, {
			queryKey: key,
			meta: PERSIST,
			staleTime: 1000,
			queryFn: controlQueryFn
		});
		const unsubControl = controlObserver.subscribe(() => {});
		const controlRestored = await controlClient.fetchQuery({
			queryKey: key,
			meta: PERSIST,
			staleTime: 1000,
			queryFn: controlQueryFn
		});
		expect(controlRestored).toEqual({ sections: ['cached'] });
		await settled();
		expect(controlQueryFn).toHaveBeenCalledTimes(1);
		unsubControl();

		// Bumped-epoch case: stale restore skips the background refresh once epoch advances.
		rows.set(storageKey, staleRestorable);
		const client = new QueryClient({
			defaultOptions: { queries: { retry: false, persister: persister.persisterFn } }
		});
		const queryFn = vi.fn(() => ({ sections: ['network'] }));
		const observer = new QueryObserver(client, {
			queryKey: key,
			meta: PERSIST,
			staleTime: 1000,
			queryFn
		});
		const unsubscribe = observer.subscribe(() => {});
		const restored = await client.fetchQuery({
			queryKey: key,
			meta: PERSIST,
			staleTime: 1000,
			queryFn
		});
		expect(restored).toEqual({ sections: ['cached'] });

		epoch += 1;
		client.clear();
		await settled();
		expect(queryFn).not.toHaveBeenCalled();
		unsubscribe();
	});

	it('propagates the pre-fetch epoch through persisterFn and save() and skips stale epochs', async () => {
		const rows = new Map<string, StoredQuery>();
		let epoch = 0;
		const setCalls: { key: string; expectedEpoch: number | undefined }[] = [];
		const storage = {
			getEpoch: () => epoch,
			getItem: (key: string) => rows.get(key),
			setItem: (key: string, value: StoredQuery, expectedEpoch?: number) => {
				setCalls.push({ key, expectedEpoch });
				if (expectedEpoch !== undefined && expectedEpoch !== epoch) return;
				rows.set(key, value);
			},
			removeItem: (key: string, expectedEpoch?: number) => {
				if (expectedEpoch !== undefined && expectedEpoch !== epoch) return;
				rows.delete(key);
			},
			entries: () => [...rows.entries()] as [string, StoredQuery][]
		};

		const persister = createPersistedQueryPersister(storage, () => 'source-a');
		const client = new QueryClient({
			defaultOptions: { queries: { retry: false, persister: persister.persisterFn } }
		});

		// Slow queryFn that crosses an epoch bump never schedules save() or writes to storage.
		const slowGate = Promise.withResolvers<{ who: string }>();
		const keyA = LibraryQueryKeyFactory.catalog.stats('user-a');
		const pendingFetch = client.fetchQuery({
			queryKey: keyA,
			meta: PERSIST,
			queryFn: () => slowGate.promise
		});
		epoch += 1;
		slowGate.resolve({ who: 'a' });
		await pendingFetch;
		await settled();
		expect(setCalls).toEqual([]);
		expect(rows.size).toBe(0);

		// Explicit save() skips stale expectedEpoch and forwards matching expectedEpoch to setItem.
		const keyB: readonly unknown[] = LibraryQueryKeyFactory.catalog.stats('user-b');
		const qB = client.getQueryCache().build(client, { queryKey: keyB, meta: PERSIST });
		qB.setData({ who: 'b' });

		await persister.save(qB, undefined, epoch - 1);
		expect(setCalls).toEqual([]);

		await persister.save(qB, undefined, epoch);
		expect(setCalls).toEqual([
			{ key: `${PERSISTER_KEY_PREFIX}-${qB.queryHash}`, expectedEpoch: 1 }
		]);
		expect([...rows.values()].map((row) => row.state.data)).toEqual([{ who: 'b' }]);
	});

	it('fences removeQueries and persisterGc when the cache epoch bumps while awaiting entries()', async () => {
		for (const op of ['removeQueries', 'persisterGc'] as const) {
			const rows = new Map<string, StoredQuery>();
			let epoch = 0;
			const key = HomeQueryKeyFactory.home('user-a');
			const staleRow = storedRow(key, { sections: ['old'] }, '');
			const freshRow = storedRow(key, { sections: ['fresh'] }, PERSISTED_CACHE_BUSTER);
			const storageKey = `${PERSISTER_KEY_PREFIX}-${staleRow.queryHash}`;
			rows.set(storageKey, staleRow);

			const entriesGate = Promise.withResolvers<[string, StoredQuery][]>();
			const removeCalls: { key: string; expectedEpoch: number | undefined }[] = [];
			const storage = {
				getEpoch: () => epoch,
				getItem: (k: string) => rows.get(k),
				setItem: (k: string, value: StoredQuery, expectedEpoch?: number) => {
					if (expectedEpoch !== undefined && expectedEpoch !== epoch) return;
					rows.set(k, value);
				},
				removeItem: (k: string, expectedEpoch?: number) => {
					removeCalls.push({ key: k, expectedEpoch });
					if (expectedEpoch !== undefined && expectedEpoch !== epoch) return;
					rows.delete(k);
				},
				entries: async () => await entriesGate.promise
			};
			const persister = createPersistedQueryPersister(storage, () => 'source-a');

			const pending =
				op === 'removeQueries'
					? persister.removeQueries({ queryKey: key })
					: persister.persisterGc();

			// Cache clears and next user writes a fresh row under the new epoch while entries() is pending.
			epoch += 1;
			rows.set(storageKey, freshRow);
			entriesGate.resolve([[storageKey, staleRow]]);
			await pending;

			expect(rows.get(storageKey), `${op}: must not delete fresh next-epoch row`).toEqual(freshRow);
			expect(removeCalls, `${op}: must not invoke removeItem after epoch bump`).toEqual([]);
		}
	});
});
