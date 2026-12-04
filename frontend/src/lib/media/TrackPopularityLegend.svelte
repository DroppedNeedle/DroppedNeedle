<!--
	What a tracklist's flames mean, in its head band, so a phone (no hover
	titles) can tell the filled flame from the outline. Names only the tiers
	given; nothing when there are none.
-->
<script lang="ts">
	import { Flame } from 'lucide-svelte';
	import { TIER_LABELS, type TrackPopularityTier } from './trackPopularity';

	let { tiers }: { tiers: TrackPopularityTier[] } = $props();
</script>

{#if tiers.length > 0}
	<p
		class="flex flex-wrap gap-x-4 gap-y-1 px-3 py-1.5 font-mono text-xs font-semibold tracking-[0.08em] text-muted uppercase sm:px-4"
	>
		{#each tiers as tier (tier)}
			<span class="inline-flex items-center gap-1.5">
				<Flame
					class="size-3.5 {tier === 'widely_played' ? 'text-base-content' : ''}"
					fill={tier === 'widely_played' ? 'currentColor' : 'none'}
					aria-hidden="true"
				/>
				{TIER_LABELS[tier]}
			</span>
		{/each}
	</p>
{/if}
