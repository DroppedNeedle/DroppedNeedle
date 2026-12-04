<!--
	Opens the year's story. `autoOpen` opens it as the page loads, for a link
	that asks for the story (`/your-year?story`). A year with too few plays has
	no story, so it shows nothing.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { Play } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import type { YearReview } from '../queries/year.svelte';
	import YearStory from './YearStory.svelte';

	interface Props {
		review: YearReview;
		autoOpen?: boolean;
	}

	let { review, autoOpen = false }: Props = $props();

	let open = $state(untrack(() => autoOpen));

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
	<YearStory {review} bind:open />
{/if}
