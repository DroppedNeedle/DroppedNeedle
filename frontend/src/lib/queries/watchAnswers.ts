import type { QueryCache } from '@tanstack/svelte-query';

/**
 * Makes every query tell its readers when its answer, error or status
 * changes, whatever they have read so far. TanStack otherwise tells them only
 * about what was read before: a value first read behind another query's answer
 * (after a return, `&&`, `??`) never saw its own answer arrive. Only these
 * three are added, so a background refresh that brings nothing new still
 * re-runs nothing, which `notifyOnChangeProps: 'all'` would.
 */
export function watchAnswers(cache: QueryCache): void {
	cache.subscribe((event) => {
		if (event.type !== 'observerAdded') return;
		for (const key of ['data', 'error', 'status'] as const) event.observer.trackProp(key);
	});
}
