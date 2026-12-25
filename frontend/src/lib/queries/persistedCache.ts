import {
	type AsyncStorage,
	experimental_createQueryPersister,
	PERSISTER_KEY_PREFIX,
	type PersistedQuery
} from '@tanstack/svelte-query-persist-client';
import {
	type InfiniteData,
	notifyManager,
	type Query,
	type QueryFilters,
	type QueryFunctionContext,
	type QueryKey
} from '@tanstack/svelte-query';

/** What a query says about its cached answer. */
export interface CacheMeta extends Record<string, unknown> {
	/** Kept in the browser across reloads. Only slow reads opt in. */
	persist?: true;
	/** Built from the MusicBrainz source, so a source switch drops it. */
	provider?: 'musicbrainz';
}

declare module '@tanstack/svelte-query' {
	interface Register {
		queryMeta: CacheMeta;
	}
}

export const PERSIST = { persist: true } as const satisfies CacheMeta;
export const PROVIDER = { provider: 'musicbrainz' } as const satisfies CacheMeta;
export const PERSIST_PROVIDER = {
	persist: true,
	provider: 'musicbrainz'
} as const satisfies CacheMeta;

/** A saved answer. A provider answer names the source it was fetched from. */
export interface StoredQuery extends PersistedQuery {
	provider?: string;
}

/**
 * Storage contract for the query persister, extending TanStack's AsyncStorage
 * with an optional monotonic cache epoch so clears fence in-flight or
 * scheduled reads, saves, and stale-row removals.
 */
export interface PersistedStorage extends AsyncStorage<StoredQuery> {
	getEpoch?: () => number;
	setItem: (key: string, value: StoredQuery, expectedEpoch?: number) => unknown | Promise<unknown>;
	removeItem: (key: string, expectedEpoch?: number) => void | Promise<void>;
}

/**
 * Cache generation stamp. A row whose buster differs is dropped unread and
 * removed by the clean-up after sign-in. Bump the suffix whenever the key
 * shape changes or a clean cache is needed.
 */
export const PERSISTED_CACHE_BUSTER = 'droppedneedle-v3-10';

/** Maximum age for persisted queries (7 days). */
const PERSISTED_CACHE_MAX_AGE = 1000 * 60 * 60 * 24 * 7;

const storageKey = (queryHash: string) => `${PERSISTER_KEY_PREFIX}-${queryHash}`;

/**
 * A long list is saved and restored as its first page; the later pages are
 * read again on demand. Written whole, the row grew with every "Load more".
 */
function firstPageOnly(query: Query, data: unknown): unknown {
	if (query.queryType !== 'infinite' || data === undefined || data === null) return data;
	const { pages, pageParams } = data as InfiniteData<unknown, unknown>;
	return { pages: pages.slice(0, 1), pageParams: pageParams.slice(0, 1) };
}

/**
 * The one persister. A query is saved and restored only when its meta says
 * `persist`; every other query runs as if there were no persister. A provider
 * answer is stamped with the MusicBrainz source it was fetched from and is
 * never restored under another one.
 *
 * TanStack's own restore refreshes a stale answer with a fetch nothing
 * awaits, so a cancel rejects unhandled. The refresh here catches it.
 */
export function createPersistedQueryPersister(
	storage: PersistedStorage,
	sourceStamp: () => string
) {
	const stampFor = (meta: CacheMeta | undefined) =>
		meta?.provider ? `${meta.provider}:${sourceStamp()}` : undefined;
	const currentEpoch = () => storage.getEpoch?.();

	// Clean-up and prefix removal come from TanStack's persister over an epoch-fenced view
	// of the same rows, so a session clear while awaiting entries() or iterating never deletes
	// rows written under the next epoch.
	function tanstackForEpoch(expectedEpoch: number | undefined) {
		const stale = () => expectedEpoch !== undefined && currentEpoch() !== expectedEpoch;
		const fencedStorage: AsyncStorage<StoredQuery> = {
			getItem: (key) => (stale() ? undefined : storage.getItem(key)),
			setItem: (key, value) => (stale() ? undefined : storage.setItem(key, value, expectedEpoch)),
			removeItem: (key) => (stale() ? undefined : storage.removeItem(key, expectedEpoch)),
			entries: storage.entries
				? async () => {
						if (stale()) return [];
						const rows = await storage.entries!();
						return stale() ? [] : rows;
					}
				: undefined
		};
		return experimental_createQueryPersister<StoredQuery>({
			storage: fencedStorage,
			buster: PERSISTED_CACHE_BUSTER,
			maxAge: PERSISTED_CACHE_MAX_AGE,
			serialize: (row) => row,
			deserialize: (row) => row
		});
	}

	/** The saved row for a query, or undefined; an expired, old or other-source row is removed. */
	async function read(
		queryHash: string,
		stamp: string | undefined,
		expectedEpoch: number | undefined = currentEpoch()
	): Promise<StoredQuery | undefined> {
		const keyName = storageKey(queryHash);
		try {
			const row = await storage.getItem(keyName);
			if (expectedEpoch !== undefined && currentEpoch() !== expectedEpoch) return undefined;
			if (!row) return undefined;
			const fresh =
				row.buster === PERSISTED_CACHE_BUSTER &&
				row.state.dataUpdatedAt > 0 &&
				Date.now() - row.state.dataUpdatedAt <= PERSISTED_CACHE_MAX_AGE &&
				row.provider === stamp;
			if (fresh) return row;
		} catch {
			if (expectedEpoch !== undefined && currentEpoch() !== expectedEpoch) return undefined;
			// An unreadable row is removed below, as a stale one is.
		}
		if (expectedEpoch !== undefined && currentEpoch() !== expectedEpoch) return undefined;
		await storage.removeItem(keyName, expectedEpoch);
		return undefined;
	}

	async function save(
		query: Query,
		stamp = stampFor(query.meta),
		expectedEpoch: number | undefined = currentEpoch()
	): Promise<void> {
		if (query.meta?.persist !== true) return;
		if (expectedEpoch !== undefined && currentEpoch() !== expectedEpoch) return;
		const row: StoredQuery = {
			buster: PERSISTED_CACHE_BUSTER,
			queryHash: query.queryHash,
			queryKey: query.queryKey,
			state: { ...query.state, data: firstPageOnly(query, query.state.data) }
		};
		if (stamp) row.provider = stamp;
		await storage.setItem(storageKey(query.queryHash), row, expectedEpoch);
	}

	return {
		read,
		save,
		removeQueries: (filters?: Pick<QueryFilters, 'queryKey' | 'exact'>) =>
			tanstackForEpoch(currentEpoch()).removeQueries(filters),
		persisterGc: () => tanstackForEpoch(currentEpoch()).persisterGc(),
		persisterFn: async <T, TQueryKey extends QueryKey>(
			queryFn: (context: QueryFunctionContext<TQueryKey>) => T | Promise<T>,
			context: QueryFunctionContext<TQueryKey>,
			query: Query
		): Promise<T> => {
			const stamp = stampFor(query.meta);
			if (query.meta?.persist !== true) return queryFn(context);
			const epoch = currentEpoch();
			if (query.state.data === undefined) {
				const row = await read(query.queryHash, stamp, epoch);
				if (row && (epoch === undefined || currentEpoch() === epoch)) {
					// After the restore lands: keep the saved age, then refresh a stale answer.
					notifyManager.schedule(() => {
						if (epoch !== undefined && currentEpoch() !== epoch) return;
						query.setState({
							dataUpdatedAt: row.state.dataUpdatedAt,
							errorUpdatedAt: row.state.errorUpdatedAt
						});
						// eslint-disable-next-line no-restricted-syntax -- TanStack's Query.fetch, not a network call
						if (query.isStale()) void query.fetch().catch(() => undefined);
					});
					return firstPageOnly(query, row.state.data) as T;
				}
			}
			const data = await queryFn(context);
			// The stamp and epoch from before the fetch: an answer that crossed a source
			// switch or session clear is never restored or persisted into the next session.
			if (epoch === undefined || currentEpoch() === epoch) {
				notifyManager.schedule(() => void save(query, stamp, epoch).catch(() => undefined));
			}
			return data;
		}
	};
}
