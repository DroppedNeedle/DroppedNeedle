import { QueryClient, QueryClientProvider } from '@tanstack/svelte-query';
import type { Component } from 'svelte';
import { onTestFinished } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { clearPersistedQueryCache } from '$lib/queries/IndexedDbPersister.svelte';
import { watchAnswers } from '$lib/queries/watchAnswers';
import QueryHookHost from './QueryHookHost.svelte';

/**
 * Render a component under a fresh QueryClient (no retries, no persister),
 * provided through the same context the app's QueryProvider sets. Pair it with
 * `fakeApi` so the real query modules and api client run against fixtures.
 *
 * Pass `client` to render on another one, such as the app's own when a spec
 * must see the query modules' cache writes, which go to the app's client.
 * Cleanup cancels in-flight queries, clears memory, and wipes IndexedDB when
 * the client persists queries.
 */
export async function renderWithQuery<Props extends object>(
	component: Component<Props>,
	props: Props,
	options: { client?: QueryClient } = {}
) {
	const client =
		options.client ??
		new QueryClient({
			defaultOptions: {
				queries: { retry: false, refetchOnWindowFocus: false },
				mutations: { retry: false }
			}
		});
	if (!options.client) watchAnswers(client.getQueryCache());
	onTestFinished(async () => {
		await client.cancelQueries();
		client.clear();
		if (
			Boolean(client.getDefaultOptions().queries?.persister) &&
			typeof indexedDB !== 'undefined'
		) {
			await clearPersistedQueryCache();
		}
	});
	const view = await render(
		component as Component,
		{ props },
		{ wrapper: QueryClientProvider, wrapperProps: { client } }
	);
	return {
		...view,
		client,
		rerender: (next: Partial<Props>) => view.rerender(next)
	};
}

/**
 * Mount a Svelte Query hook (`createQuery`, `createInfiniteQuery`,
 * `createMutation`, or `createAppMutation`) inside a real `QueryClientProvider`
 * so tests exercise the real TanStack Query runtime and `fakeApi` with no mocks.
 */
export async function mountQueryHook<T>(
	setup: () => T,
	options: { client?: QueryClient } = {}
): Promise<{ result: T; client: QueryClient; unmount: () => void }> {
	let result!: T;
	const view = await renderWithQuery(
		QueryHookHost,
		{
			setup: () => {
				result = setup();
			}
		},
		options
	);
	return {
		result,
		client: view.client,
		unmount: () => view.unmount()
	};
}
