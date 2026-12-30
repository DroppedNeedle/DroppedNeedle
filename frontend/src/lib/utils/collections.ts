/**
 * Plain (non-reactive) Map and Set factories for immutable `$derived` lookups,
 * throwaway deduplication, and internal non-reactive bookkeeping inside
 * `.svelte` and `.svelte.ts` modules.
 *
 * Constructing `new SvelteMap()` / `new SvelteSet()` inside `$derived` allocates
 * reactive version signals per entry that cannot be observed independently
 * because the collection is recreated on every recomputation. Keeping the raw
 * constructor calls in a plain `.ts` module avoids both signal overhead and
 * `svelte/prefer-svelte-reactivity` false positives.
 */
export function readonlyMap<K, V>(entries?: Iterable<readonly [K, V]> | null): Map<K, V> {
	return entries ? new Map(entries) : new Map();
}

export function readonlySet<T>(values?: Iterable<T> | null): Set<T> {
	return values ? new Set(values) : new Set();
}
