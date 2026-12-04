<script lang="ts">
	import { Flame } from 'lucide-svelte';
	import type { TrackPopularityTier } from './trackPopularity';

	let { tier }: { tier?: TrackPopularityTier } = $props();
	const widelyPlayed = $derived(tier === 'widely_played');
	const label = $derived(widelyPlayed ? 'Widely played track' : 'Album standout');
</script>

{#if tier}
	<span
		class="ms-1 inline-block align-text-bottom {widelyPlayed ? 'text-error' : 'text-warning'}"
		role="img"
		aria-label={label}
		title={widelyPlayed
			? 'Widely played on ListenBrainz'
			: 'Album standout · among the most played on this album'}
	>
		<Flame class="size-3.5" aria-hidden="true" />
	</span>
{/if}
