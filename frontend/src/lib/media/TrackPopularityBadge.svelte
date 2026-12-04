<!--
	A popular track's flame in a fixed 16px slot beside the track number. The
	slot stays while counts load or a track has none, so titles never move.
	Shape carries the tier: filled in the ink for widely played, outlined in
	the muted ink for an album standout. Both inks come from the theme scope
	it sits in, so they hold on every paper.
-->
<script lang="ts">
	import { Flame } from 'lucide-svelte';
	import { TIER_LABELS, type TrackPopularityTier } from './trackPopularity';

	let { tier }: { tier?: TrackPopularityTier } = $props();
</script>

<span class="inline-flex w-4 shrink-0 items-center justify-center">
	{#if tier}
		<span
			class="inline-flex {tier === 'widely_played' ? 'text-base-content' : 'text-muted'}"
			role="img"
			aria-label={TIER_LABELS[tier]}
			title={TIER_LABELS[tier]}
		>
			<Flame
				class="size-3.5"
				fill={tier === 'widely_played' ? 'currentColor' : 'none'}
				aria-hidden="true"
			/>
		</span>
	{/if}
</span>
