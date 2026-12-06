<!--
	The proof: a card's plate at its true size on Home, on a mat ruled with
	the board's tracks, the space beside it hatched as its neighbour, scaled
	down to fit with the scale in its readout. The strip above picks the
	width (or the phone), the rows and the theme; the theme is set on the
	proof alone, never the page. `plate` draws the card into a box of the
	plate's exact pixels and is handed that box, its look and the view.
-->
<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { BoardWidth } from '$lib/ui/board/layout';
	import ProofStrip from './ProofStrip.svelte';
	import { proofBox, proofReadout, type ProofBox, type ProofView } from './proof';

	interface Props {
		view: ProofView;
		sizes?: readonly BoardWidth[];
		rows?: readonly number[];
		/** Draws the card. */
		plate: Snippet<[ProofBox, ProofView]>;
		/** A line under the mat, such as what `dn.size` says. */
		foot?: Snippet<[ProofBox]>;
		/** Hides the strip, for a proof whose size is chosen elsewhere. */
		strip?: boolean;
		/** Layout only. */
		class?: string;
	}

	let {
		view = $bindable(),
		sizes,
		rows,
		plate,
		foot,
		strip = true,
		class: className = ''
	}: Props = $props();

	let available = $state(0);
	const box = $derived(proofBox(view));
	const scale = $derived(available > 0 ? Math.min(1, available / box.board) : 1);
	const neighbourAt = $derived(box.w + box.gap);
	const readout = $derived(proofReadout(view, scale));
	const tracks = $derived(
		Array.from({ length: box.tracks }, (_, index) => index * (box.track + box.gap))
	);
</script>

<div class="dn-proof {className}">
	<p class="dn-proof__readout" aria-live="polite">{readout}</p>
	{#if strip}
		<ProofStrip bind:view {sizes} {rows} />
	{/if}
	<div class="dn-proof__mat" data-theme={view.theme}>
		<div
			class="dn-proof__fit"
			bind:clientWidth={available}
			style:height="{Math.ceil(box.h * scale)}px"
		>
			<div
				class="dn-proof__ruler"
				style:width="{box.board}px"
				style:height="{box.h}px"
				style:transform="scale({scale})"
			>
				{#each tracks as left (left)}
					<i
						class="dn-proof__track"
						aria-hidden="true"
						style:left="{left}px"
						style:width="{box.track}px"
					></i>
				{/each}
				{#if neighbourAt < box.board}
					<div
						class="dn-proof__neighbour"
						aria-hidden="true"
						style:left="{neighbourAt}px"
						style:width="{box.board - neighbourAt}px"
					>
						<span>Neighbour</span>
					</div>
				{/if}
				<div
					class="dn-proof__plate"
					data-look={box.look}
					style:width="{box.w}px"
					style:height="{box.h}px"
					style:--dn-board-row-gap={view.phone ? '1.5rem' : '2rem'}
				>
					{@render plate(box, view)}
				</div>
			</div>
		</div>
	</div>
	{#if foot}
		<div class="dn-proof__foot">{@render foot(box)}</div>
	{/if}
</div>

<style>
	.dn-proof {
		display: grid;
		gap: 0.625rem;
		min-width: 0;
	}
	.dn-proof__readout {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-proof__mat {
		padding: 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--dn-mat);
		color: var(--color-base-content);
	}
	.dn-proof__fit {
		position: relative;
		width: 100%;
		overflow: hidden;
	}
	.dn-proof__ruler {
		position: absolute;
		top: 0;
		left: 0;
		transform-origin: 0 0;
	}
	.dn-proof__track {
		position: absolute;
		top: 0;
		bottom: 0;
		background: var(--dn-mat-hi);
	}
	.dn-proof__neighbour {
		position: absolute;
		top: 0;
		bottom: 0;
		display: grid;
		place-items: center;
		border: 1px dashed var(--dn-line);
		border-radius: 0.75rem;
		background: repeating-linear-gradient(135deg, transparent 0 13px, var(--dn-line) 13px 14px);
	}
	.dn-proof__neighbour span {
		padding: 0.25rem 0.75rem;
		background: var(--dn-mat);
		font-family: var(--font-mono);
		font-size: 1.375rem;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-proof__plate {
		position: absolute;
		top: 0;
		left: 0;
		overflow: hidden;
		border-radius: var(--radius-box, 0.75rem);
		outline: 1px dashed var(--dn-line);
		background: var(--color-base-100);
	}
	.dn-proof__foot {
		min-height: 1.5rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>
