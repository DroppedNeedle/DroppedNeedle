<!--
	Bottom legend strip for the 2D Sound Map canvas across Terrain, Footprint,
	Mastering DR, and Decades lenses.
-->
<script lang="ts">
	import type { CuratedSoundTag } from '../queries/soundQueries.svelte';
	import type { MapLens } from './soundMapAtlas';

	export interface MapLegendSwatch {
		tagIdx: number;
		label: string;
		curatedTag: CuratedSoundTag | null;
		swatchClass: string;
	}

	const ERA_SWATCH_CLASSES = [
		'bg-primary',
		'bg-secondary',
		'bg-info',
		'bg-warning',
		'bg-success',
		'bg-error'
	] as const;

	interface Props {
		lens: MapLens;
		legendSwatches: readonly MapLegendSwatch[];
		spotlightTags: readonly CuratedSoundTag[];
		onfocusregion: (item: MapLegendSwatch) => void;
	}

	let { lens, legendSwatches, spotlightTags, onfocusregion }: Props = $props();
</script>

<div class="dn-map-legend">
	<span aria-hidden="true">Hold Space to audition</span>
	{#if lens === 'footprint'}
		<div class="dn-map-legend__swatches" aria-label="My Footprint legend">
			<span class="dn-map-legend__static">
				<span class="size-2 shrink-0 rounded-full bg-primary" aria-hidden="true"></span>
				Heavy rotation
			</span>
			<span class="dn-map-legend__static">
				<span class="size-2 shrink-0 rounded-full bg-secondary" aria-hidden="true"></span>
				Played
			</span>
			<span class="dn-map-legend__static">
				<span class="size-2 shrink-0 rounded-full border border-muted" aria-hidden="true"></span>
				Unexplored
			</span>
		</div>
	{:else if lens === 'dr'}
		<div class="dn-map-legend__swatches" aria-label="Mastering DR legend">
			<span class="dn-map-legend__static">
				<span class="size-2 shrink-0 rounded-full bg-success" aria-hidden="true"></span>
				DR 10+ dynamic
			</span>
			<span class="dn-map-legend__static">
				<span class="size-2 shrink-0 rounded-full bg-info" aria-hidden="true"></span>
				DR 7-9 balanced
			</span>
			<span class="dn-map-legend__static">
				<span class="size-2 shrink-0 rounded-full bg-warning" aria-hidden="true"></span>
				DR &lt;7 loud
			</span>
			<span class="dn-map-legend__static">
				<span class="size-2 shrink-0 rounded-full border border-muted" aria-hidden="true"></span>
				Unmeasured
			</span>
		</div>
	{:else if lens === 'era'}
		<div class="dn-map-legend__swatches" aria-label="Decades legend">
			{#each ['Pre-80s', '1980s', '1990s', '2000s', '2010s', '2020s+'] as eraLabel, idx (eraLabel)}
				<span class="dn-map-legend__static">
					<span class="size-2 shrink-0 rounded-full {ERA_SWATCH_CLASSES[idx]}" aria-hidden="true"
					></span>
					{eraLabel}
				</span>
			{/each}
		</div>
	{:else if legendSwatches.length > 0}
		<div class="dn-map-legend__swatches" role="group" aria-label="Focus map region">
			{#each legendSwatches as item (item.tagIdx)}
				{@const isActive =
					item.curatedTag !== null &&
					spotlightTags.length === 1 &&
					spotlightTags[0] === item.curatedTag}
				<button
					type="button"
					class="dn-map-legend__item"
					class:is-active={isActive}
					aria-pressed={item.curatedTag !== null ? isActive : undefined}
					onclick={() => onfocusregion(item)}
				>
					<span class="size-2 shrink-0 rounded-full {item.swatchClass}" aria-hidden="true"></span>
					<span>{item.label}</span>
				</button>
			{/each}
		</div>
	{/if}
</div>

<style>
	.dn-map-legend {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.375rem 0.75rem;
		border-top: 1px solid var(--dn-line);
		background-color: var(--color-base-200);
		padding: 0.375rem 0.75rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.06em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-map-legend__swatches {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.25rem 0.375rem;
	}
	.dn-map-legend__static {
		display: inline-flex;
		align-items: center;
		gap: 0.3125rem;
		padding: 0.125rem 0.375rem;
	}
	.dn-map-legend__item {
		display: inline-flex;
		align-items: center;
		gap: 0.3125rem;
		padding: 0.125rem 0.4375rem;
		border: 1px solid transparent;
		border-radius: 9999px;
		font: inherit;
		letter-spacing: inherit;
		text-transform: inherit;
		color: inherit;
		background: transparent;
		cursor: pointer;
	}
	.dn-map-legend__item:hover {
		border-color: var(--dn-edge);
		color: var(--color-base-content);
	}
	.dn-map-legend__item.is-active {
		border-color: var(--color-secondary);
		background-color: var(--color-base-300);
		color: var(--color-base-content);
	}
	.dn-map-legend__item:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
	@media (pointer: coarse) {
		.dn-map-legend__item {
			min-height: 2.25rem;
			padding: 0.25rem 0.5rem;
		}
	}
</style>
