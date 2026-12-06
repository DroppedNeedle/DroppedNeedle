<!--
	A template as a tile: the card it starts drawn small with the viewer's
	own music, its name and one line. The whole tile is one button that
	starts the card; the drawing under it takes no clicks.
-->
<script lang="ts">
	import { proofBox } from '../make/proof';
	import VisualCard from '../visual/VisualCard.svelte';
	import { createVisualData } from '../visual/data.svelte';
	import type { StudioStart } from './templates';

	interface Props {
		start: StudioStart;
		label: string;
		line: string;
		onpick: () => void;
	}

	let { start, label, line, onpick }: Props = $props();

	const box = $derived(proofBox({ width: start.width, rows: start.rows, phone: false }));
	const data = createVisualData(() => start.definition.sources);
	let available = $state(0);
	const scale = $derived(available > 0 ? Math.min(1, available / box.w) : 0.3);
</script>

<div class="dn-studio-tile">
	<span class="dn-studio-tile__mat" bind:clientWidth={available} aria-hidden="true" inert>
		<span class="dn-studio-tile__fit" style:height="{Math.ceil(box.h * scale)}px">
			<span class="dn-studio-tile__card" style:width="{box.w}px" style:transform="scale({scale})">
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
	</span>
	<span class="dn-studio-tile__name">{label}</span>
	<span class="dn-studio-tile__line">{line}</span>
	<button type="button" class="dn-studio-tile__pick" aria-label="{label}. {line}" onclick={onpick}
	></button>
</div>

<style>
	.dn-studio-tile {
		position: relative;
		display: grid;
		align-content: start;
		gap: 0.375rem;
		padding: 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--color-base-100);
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
		display: block;
		padding: 0.5rem;
		border-radius: calc(var(--radius-box, 0.75rem) - 0.25rem);
		background: var(--dn-mat);
		overflow: hidden;
	}
	.dn-studio-tile__fit {
		position: relative;
		display: block;
		overflow: hidden;
	}
	.dn-studio-tile__card {
		position: absolute;
		top: 0;
		left: 0;
		display: block;
		transform-origin: top left;
	}
	.dn-studio-tile__name {
		font-size: 0.875rem;
		font-weight: 700;
	}
	.dn-studio-tile__line {
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
</style>
