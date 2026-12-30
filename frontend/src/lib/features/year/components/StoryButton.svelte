<!--
	Opens the year's story. `autoOpen` opens it as the page loads, for a link
	that asks for the story (`/your-year?story`). A year with too few plays has
	no story, so it shows nothing.
-->
<script lang="ts">
	import { untrack, type Component } from 'svelte';
	import { goto } from '$app/navigation';
	import { Play } from 'lucide-svelte';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import type { YearReview } from '../queries/year.svelte';

	interface Props {
		review: YearReview;
		autoOpen?: boolean;
	}

	let { review, autoOpen = false }: Props = $props();

	type YearStoryComponent = Component<{ review: YearReview; open: boolean }>;
	let YearStoryComp = $state.raw<YearStoryComponent | null>(null);
	let open = $state(untrack(() => autoOpen));

	$effect(() => {
		if (!open || YearStoryComp) return;
		let cancelled = false;
		void import('./YearStory.svelte')
			.then((mod) => {
				if (!cancelled) YearStoryComp = mod.default as YearStoryComponent;
			})
			.catch((error: unknown) => {
				if (cancelled) return;
				open = false;
				toastStore.fromError(error, 'Could not load your year story. Try again.');
			});
		return () => {
			cancelled = true;
		};
	});

	// Drop `?story` from the address once opened so a reload stays on the page.
	$effect(() => {
		if (!autoOpen || typeof window === 'undefined') return;
		const url = new URL(window.location.href);
		if (!url.searchParams.has('story')) return;
		url.searchParams.delete('story');
		void Promise.resolve(goto(url, { replaceState: true, noScroll: true, keepFocus: true })).catch(
			() => {
				history.replaceState(history.state, '', url);
			}
		);
	});
</script>

{#if review.state !== 'too_few_plays'}
	<Button variant="primary" size="display" icon={Play} onclick={() => (open = true)}>
		Play your year
	</Button>
	{#if YearStoryComp}
		<YearStoryComp {review} bind:open />
	{/if}
{/if}
