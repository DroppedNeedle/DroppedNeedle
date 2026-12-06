<!--
	The proof: a card's plate at its true size on Home, centred on a cutting
	mat and scaled down only when the card itself is wider than the stage.
	The strip above picks the width (or the phone), the rows and the theme;
	the theme is set on the proof alone, never the page. `plate` draws the
	card into a box of the plate's exact pixels and is handed that box, its
	look and the view.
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
		/** Stretch the mat to fill a full-height workspace pane on desktop. */
		fill?: boolean;
		/** Use a dashed canvas guide instead of a solid card outline for plain stock. */
		plain?: boolean;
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
		fill = false,
		plain = false,
		class: className = ''
	}: Props = $props();

	let available = $state(0);
	const box = $derived(proofBox(view));
	const scale = $derived(available > 0 ? Math.min(1, available / box.w) : 1);
	const readout = $derived(`${proofReadout(view, scale)} · ${box.w}×${box.h}`);
	const scaledW = $derived(Math.ceil(box.w * scale));
	const scaledH = $derived(Math.ceil(box.h * scale));
</script>

<div class="dn-proof {className}" class:is-fill={fill}>
	{#if strip}
		<div class="dn-proof__bar">
			<ProofStrip bind:view {sizes} {rows} />
			<p class="dn-proof__readout" aria-live="polite">{readout}</p>
		</div>
	{/if}
	<div class="dn-proof__mat" data-theme={view.theme}>
		<div class="dn-proof__stage" bind:clientWidth={available}>
			<div class="dn-proof__fit" style:width="{scaledW}px" style:height="{scaledH}px">
				<div
					class="dn-proof__plate"
					class:is-plain={plain}
					data-look={box.look}
					style:width="{box.w}px"
					style:height="{box.h}px"
					style:transform="scale({scale})"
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
		display: flex;
		flex-direction: column;
		gap: 0.625rem;
		min-width: 0;
	}
	.dn-proof.is-fill {
		min-height: 0;
		height: 100%;
	}
	.dn-proof__bar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 0.75rem;
	}
	.dn-proof__readout {
		margin: 0 0 0 auto;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-proof__mat {
		display: flex;
		flex-direction: column;
		padding: 1rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box, 0.75rem);
		background: var(--dn-mat);
		color: var(--color-base-content);
	}
	@media (min-width: 1024px) {
		.dn-proof__mat {
			padding: 1.5rem;
		}
		.dn-proof.is-fill .dn-proof__mat {
			flex: 1 1 auto;
			min-height: 0;
			overflow-y: auto;
		}
	}
	.dn-proof__stage {
		display: flex;
		flex: 1 1 auto;
		align-items: center;
		justify-content: center;
		width: 100%;
		min-width: 0;
	}
	.dn-proof__fit {
		position: relative;
		flex-shrink: 0;
	}
	.dn-proof__plate {
		position: absolute;
		top: 0;
		left: 0;
		transform-origin: 0 0;
		overflow: hidden;
		border-radius: var(--radius-box, 0.75rem);
		outline: 1px solid var(--dn-edge);
		background: var(--color-base-100);
	}
	.dn-proof__plate.is-plain {
		border-radius: 0.25rem;
		outline: 1px dashed var(--dn-line);
	}
	.dn-proof__foot {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-proof__foot:empty {
		display: none;
	}
</style>
