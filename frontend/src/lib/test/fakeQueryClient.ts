import { vi } from 'vitest';

// In-memory stand-in for $lib/queries/QueryClient: the real module instantiates
// the QueryClient class from @tanstack/svelte-query, which a plain-object mock
// cannot re-export. This fake preserves set/get round-trips, clear/ensure
// caching, and invalidation via queryClient.invalidateQueries.
export function createFakeQueryClientModule() {
	const cache = new Map<string, unknown>();
	const keyOf = (key: unknown) => JSON.stringify(key);
	const setQueryData = vi.fn((key: unknown, updater: unknown) => {
		const next =
			typeof updater === 'function'
				? (updater as (old: unknown) => unknown)(cache.get(keyOf(key)))
				: updater;
		cache.set(keyOf(key), next);
		return next;
	});
	const invalidateQueries = vi.fn(async (_filters?: unknown, _options?: unknown) => undefined);
	const fakeClient = {
		getQueryData: vi.fn(
			<T = unknown>(key: unknown): T | undefined => cache.get(keyOf(key)) as T | undefined
		),
		setQueryData,
		removeQueries: vi.fn((filters?: { queryKey?: unknown }) => {
			if (filters?.queryKey === undefined) {
				cache.clear();
				return;
			}
			const prefix = keyOf(filters.queryKey).slice(0, -1);
			for (const k of [...cache.keys()]) {
				if (k.startsWith(prefix)) cache.delete(k);
			}
		}),
		invalidateQueries,
		cancelQueries: vi.fn(async (_filters?: unknown) => undefined),
		clear: vi.fn(() => cache.clear()),
		ensureQueryData: vi.fn(
			async (opts: {
				queryKey: unknown;
				queryFn: (ctx: { queryKey: unknown; signal: AbortSignal }) => Promise<unknown>;
			}): Promise<unknown> => {
				const k = keyOf(opts.queryKey);
				if (!cache.has(k)) {
					cache.set(
						k,
						await opts.queryFn({
							queryKey: opts.queryKey,
							signal: new AbortController().signal
						})
					);
				}
				return cache.get(k);
			}
		)
	};
	return {
		queryClient: fakeClient,
		invalidateQueriesWithPersister: vi.fn((filters?: unknown, options?: unknown) =>
			invalidateQueries(filters, options)
		),
		setQueryDataWithPersister: vi.fn(
			<_T = unknown>(key: unknown, updater: unknown): Promise<void> => {
				setQueryData(key, updater);
				return Promise.resolve();
			}
		)
	};
}
