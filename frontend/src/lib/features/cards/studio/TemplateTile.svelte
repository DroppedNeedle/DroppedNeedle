<!--
	A template as a tile: the card it starts drawn inside a uniform preview
	stage with the viewer's own music, its name, natural size, and one line.
	Every tile in the grid shares one height so rows align cleanly. The whole
	tile is one button that starts the card; the drawing under it takes no clicks.
-->
<script lang="ts">
	import { Plus } from 'lucide-svelte';
	import { PROOF_WIDTH_SHORT, proofBox } from '../make/proof';
	import VisualCard from '../visual/VisualCard.svelte';
	import { createVisualData } from '../visual/data.svelte';
	import { blockCount } from '../visual/document';
	import type { StudioStart } from './templates';

	interface Props {
		start: StudioStart;
		label: string;
		line: string;
		onpick: () => void;
	}

	let { start, label, line, onpick }: Props = $props();

	/** Inner preview bounds inside the uniform 13.5rem mat (minus padding). */
	const STAGE_H = 190;
	const MAT_PAD_X = 28;

	const isBlank = $derived(blockCount(start.definition) === 0);
	const isPlain = $derived(start.stock === 'plain');
	const pad = $derived(isPlain ? 14 : 0);
	const box = $derived(proofBox({ width: start.width, rows: start.rows, phone: false }));
	const frameW = $derived(box.w + pad * 2);
	const frameH = $derived(box.h + pad * 2);
	const data = createVisualData(() => start.definition.sources);
	let available = $state(0);
	const stageW = $derived(Math.max(0, available - MAT_PAD_X));
	const scale = $derived(stageW > 0 ? Math.min(1, stageW / frameW, STAGE_H / frameH) : 0.3);
	const fitW = $derived(Math.ceil(frameW * scale));
	const fitH = $derived(Math.ceil(frameH * scale));
	const sizeTag = $derived(
		`${PROOF_WIDTH_SHORT[start.width]} · ${start.rows} ${start.rows === 1 ? 'row' : 'rows'}`
	);
</script>

<div class="dn-studio-tile">
	<span class="dn-studio-tile__mat" bind:clientWidth={available} aria-hidden="true" inert>
		{#if isBlank}
			<span class="dn-studio-tile__blank">
				<Plus class="size-5" />
				<span>Start from scratch</span>
			</span>
		{:else}
			<span
				class="dn-studio-tile__fit"
				class:is-plain={isPlain}
				class:is-torn={start.stock === 'torn'}
				style:width="{fitW}px"
				style:height="{fitH}px"
			>
				<span
					class="dn-studio-tile__card"
					class:is-plain={isPlain}
					style:width="{frameW}px"
					style:height="{frameH}px"
					style:transform="scale({scale})"
				>
					<VisualCard
						definition={start.definition}
						title={label}
						stock={start.stock}
						width={start.width}
						look={box.look}
						height="{box.h}px"
						{data}
					/>
				</span>
			</span>
		{/if}
	</span>
	<span class="dn-studio-tile__head">
		<span class="dn-studio-tile__name">{label}</span>
		<span class="dn-studio-tile__size">{sizeTag}</span>
	</span>
	<span class="dn-studio-tile__line">{line}</span>
	<button type="button" class="dn-studio-tile__pick" aria-label="{label}. {line}" onclick={onpick}
	></button>
</div>

<style>
	.dn-studio-tile {
		position: relative;
		display: flex;
		flex-direction: column;
		gap: 0.375rem;
		height: 100%;
		padding: 0.75rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--color-base-100);
		transition: border-color 150ms;
	}
	.dn-studio-tile:hover {
		border-color: var(--dn-edge);
	}
	/* the whole tile is the one button that picks it */
	.dn-studio-tile__pick {
		position: absolute;
		inset: 0;
		padding: 0;
		border: 0;
		border-radius: inherit;
		background: none;
		cursor: pointer;
	}
	.dn-studio-tile__pick:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
	.dn-studio-tile__mat {
		display: flex;
		align-items: center;
		justify-content: center;
		height: 13.5rem;
		padding: 0.75rem 0.875rem;
		border-radius: calc(var(--radius-box, 0.75rem) - 0.25rem);
		background: var(--dn-mat);
		overflow: hidden;
		flex-shrink: 0;
	}
	.dn-studio-tile__blank {
		display: inline-flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		gap: 0.375rem;
		width: 100%;
		height: 100%;
		border: 1px dashed var(--dn-edge);
		border-radius: var(--radius-box, 0.75rem);
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-studio-tile__fit {
		position: relative;
		display: block;
		flex-shrink: 0;
		overflow: hidden;
		border-radius: var(--radius-box, 0.75rem);
		border: 1px solid var(--dn-line);
	}
	.dn-studio-tile__fit.is-torn {
		border-color: transparent;
		border-radius: 0;
	}
	.dn-studio-tile__fit.is-plain {
		background: var(--color-base-100);
	}
	.dn-studio-tile__card {
		position: absolute;
		top: 0;
		left: 0;
		display: block;
		box-sizing: border-box;
		transform-origin: top left;
	}
	.dn-studio-tile__card.is-plain {
		padding: 14px;
	}
	.dn-studio-tile__head {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.5rem;
		margin-top: 0.125rem;
	}
	.dn-studio-tile__name {
		font-size: 0.875rem;
		font-weight: 700;
	}
	.dn-studio-tile__size {
		flex-shrink: 0;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-studio-tile__line {
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
</style>
