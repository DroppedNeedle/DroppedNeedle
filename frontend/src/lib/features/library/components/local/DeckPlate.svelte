<!--
	The deck's title plate: the room's name and the library's counts. It lies
	across the top, and stands beside the platter with a badge and a model
	line where the deck has the width.
-->
<script lang="ts">
	import { Headphones } from 'lucide-svelte';
	import BarcodeOrnament from '$lib/ui/BarcodeOrnament.svelte';
	import { count } from '$lib/utils/formatting';

	interface Props {
		/** The library's counts; null until they load. */
		stats: { tracks: number; artists: number; size: string } | null;
	}

	let { stats }: Props = $props();
</script>

<div class="dn-deck__plate">
	<Headphones class="dn-deck__plate-icon" aria-hidden="true" />
	<h1 class="dn-deck__title">The Listening Room</h1>
	<p class="dn-deck__stats">
		{#if stats}
			<span>{count(stats.tracks, 'track', 'tracks')}</span><span class="dn-deck__dot">
				&middot;
			</span><span>{count(stats.artists, 'artist', 'artists')}</span><span class="dn-deck__dot">
				&middot;
			</span><span>{stats.size}</span>
		{:else}
			Your local music, ready to spin
		{/if}
	</p>
	<div class="dn-deck__badge" aria-hidden="true">
		<BarcodeOrnament class="h-7 text-base-content" />
		<span>DN / CC 3.2</span>
	</div>
	<p class="dn-deck__model" aria-hidden="true">
		DroppedNeedle<br />Listening component<br />Model LR-3.2
	</p>
</div>

<style>
	.dn-deck__plate {
		grid-area: plate;
		display: grid;
		grid-template-columns: auto minmax(0, 1fr);
		column-gap: 0.75rem;
		align-items: center;
	}
	.dn-deck__plate :global(.dn-deck__plate-icon) {
		grid-row: span 2;
		width: 2rem;
		height: 2rem;
		color: var(--dn-title);
	}
	.dn-deck__title {
		font-family: var(--font-display);
		font-weight: 400;
		font-size: 2rem;
		line-height: 0.95;
		letter-spacing: 0.01em;
		text-transform: uppercase;
		font-synthesis: none;
		color: var(--dn-title);
	}
	.dn-deck__stats {
		margin-top: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--color-muted);
		font-variant-numeric: tabular-nums;
	}
	.dn-deck__dot {
		margin-inline: 0.4em;
	}
	.dn-deck__badge,
	.dn-deck__model {
		display: none;
	}

	@container deck (min-width: 54rem) {
		.dn-deck__plate {
			display: flex;
			flex-direction: column;
			align-items: flex-start;
			padding-top: 0.25rem;
		}
		.dn-deck__plate :global(.dn-deck__plate-icon) {
			width: 2.25rem;
			height: 2.25rem;
			margin-bottom: 0.875rem;
		}
		.dn-deck__title {
			font-size: 2.35rem;
			line-height: 0.92;
		}
		.dn-deck__stats {
			margin-top: 1rem;
			display: flex;
			flex-direction: column;
			gap: 0.2rem;
			line-height: 1.35;
		}
		.dn-deck__dot {
			display: none;
		}
		.dn-deck__badge {
			display: flex;
			flex-direction: column;
			gap: 0.375rem;
			width: 100%;
			margin-top: 1.25rem;
			padding-top: 1.25rem;
			border-top: 1px solid var(--dn-line);
			font-family: var(--font-mono);
			font-size: 0.6875rem;
			font-weight: 600;
			letter-spacing: 0.14em;
			color: var(--color-base-content);
		}
		.dn-deck__model {
			display: block;
			margin-top: auto;
			padding-top: 1.5rem;
			font-family: var(--font-mono);
			font-size: 0.625rem;
			line-height: 1.6;
			letter-spacing: 0.16em;
			text-transform: uppercase;
			color: var(--color-muted);
		}
	}
</style>
