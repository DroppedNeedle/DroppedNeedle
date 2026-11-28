<script lang="ts">
	import type { Component, Snippet } from 'svelte';
	import { queryClient } from './QueryClient';
	import { QueryClientProvider } from '@tanstack/svelte-query';
	import { dev } from '$app/environment';

	type Props = {
		children: Snippet;
	};

	const { children }: Props = $props();
	let Devtools = $state<Component<{ client: typeof queryClient }> | null>(null);

	$effect(() => {
		if (!dev || Devtools) return;
		let cancelled = false;
		void import('@tanstack/svelte-query-devtools')
			.then(({ SvelteQueryDevtools }) => {
				if (!cancelled) Devtools = SvelteQueryDevtools;
			})
			.catch(() => undefined);
		return () => {
			cancelled = true;
		};
	});
</script>

<QueryClientProvider client={queryClient}>
	{@render children()}
	{#if Devtools}
		<Devtools client={queryClient} />
	{/if}
</QueryClientProvider>
