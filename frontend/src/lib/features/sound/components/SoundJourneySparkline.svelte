<!--
	Interactive acoustic smoothness sparkline for a sonic journey.
	Supports pointer hover, click-to-hop, and roving-tabindex arrow-key navigation.
-->
<script lang="ts">
	import { hasShortcutModifier } from '$lib/utils/keyboard';
	import type { AcousticSparklineModel } from './soundJourneyTrips';

	interface Props {
		sparkline: AcousticSparklineModel;
		onselecthop: (stepIndex: number) => void;
	}

	let { sparkline, onselecthop }: Props = $props();

	let activeSparkIdx = $state(0);
	let hoveredSparkIdx = $state<number | null>(null);
	let focusedSparkIdx = $state<number | null>(null);
	const sparkBtnEls: Record<number, HTMLButtonElement | null> = {};

	const clampedActiveSparkIdx = $derived.by(() => {
		const count = sparkline.bars.length;
		if (count === 0) return 0;
		return Math.min(Math.max(0, activeSparkIdx), count - 1);
	});
	const highlightedSparkIdx = $derived(hoveredSparkIdx ?? focusedSparkIdx);

	function bindSparkBtn(node: HTMLButtonElement, idx: number) {
		let currentIdx = idx;
		sparkBtnEls[currentIdx] = node;
		return {
			update(nextIdx: number) {
				if (nextIdx === currentIdx) return;
				if (sparkBtnEls[currentIdx] === node) sparkBtnEls[currentIdx] = null;
				currentIdx = nextIdx;
				sparkBtnEls[currentIdx] = node;
			},
			destroy() {
				if (sparkBtnEls[currentIdx] === node) sparkBtnEls[currentIdx] = null;
				if (hoveredSparkIdx === currentIdx) hoveredSparkIdx = null;
				if (focusedSparkIdx === currentIdx) focusedSparkIdx = null;
			}
		};
	}

	function handleSparkKeydown(event: KeyboardEvent, idx: number) {
		if (event.defaultPrevented || hasShortcutModifier(event)) return;
		const count = sparkline.bars.length;
		if (count === 0) return;
		let nextIdx: number | null = null;
		if (event.key === 'ArrowRight') {
			nextIdx = (idx + 1) % count;
		} else if (event.key === 'ArrowLeft') {
			nextIdx = (idx - 1 + count) % count;
		} else if (event.key === 'Home') {
			nextIdx = 0;
		} else if (event.key === 'End') {
			nextIdx = count - 1;
		}
		if (nextIdx === null) return;
		event.preventDefault();
		event.stopPropagation();
		activeSparkIdx = nextIdx;
		sparkBtnEls[nextIdx]?.focus();
	}
</script>

<div class="dn-journey-spark" style:width="{sparkline.width}px">
	<svg
		viewBox="0 0 {sparkline.width} {sparkline.height}"
		class="dn-journey-spark__svg"
		role="img"
		aria-label={sparkline.description}
	>
		<line
			x1="2"
			y1={sparkline.height - 2.5}
			x2={sparkline.width - 2}
			y2={sparkline.height - 2.5}
			class="dn-journey-spark__base"
		/>
		{#each sparkline.bars as bar, idx (bar.stepIndex)}
			<rect
				x={bar.x}
				y={bar.y}
				width={bar.width}
				height={bar.height}
				class="dn-journey-spark__bar"
				class:is-weak={bar.isWeakest}
				class:is-active={highlightedSparkIdx === idx}
			/>
		{/each}
		{#if sparkline.bars.length >= 2}
			<polyline points={sparkline.polylinePoints} class="dn-journey-spark__arc" />
		{/if}
	</svg>
	<div
		class="dn-journey-spark__hits"
		data-keyboard-scope
		role="group"
		aria-label="Jump to journey transition"
	>
		{#each sparkline.bars as bar, idx (bar.stepIndex)}
			<button
				type="button"
				use:bindSparkBtn={idx}
				class="dn-journey-spark__hit"
				tabindex={clampedActiveSparkIdx === idx ? 0 : -1}
				title="Hop {bar.hopNumber} - {bar.pct}% match"
				aria-label="Jump to hop {bar.hopNumber}, {bar.pct}% match"
				onpointerenter={() => (hoveredSparkIdx = idx)}
				onpointerleave={() => {
					if (hoveredSparkIdx === idx) hoveredSparkIdx = null;
				}}
				onfocus={() => {
					activeSparkIdx = idx;
					focusedSparkIdx = idx;
				}}
				onblur={() => {
					if (focusedSparkIdx === idx) focusedSparkIdx = null;
				}}
				onkeydown={(event) => handleSparkKeydown(event, idx)}
				onclick={() => {
					activeSparkIdx = idx;
					onselecthop(bar.stepIndex);
				}}
			></button>
		{/each}
	</div>
</div>

<style>
	.dn-journey-spark {
		position: relative;
		height: 2rem;
		flex: none;
		border: 1px solid var(--dn-paper-border);
		background-color: var(--dn-paper-white);
	}
	.dn-journey-spark__svg {
		display: block;
		width: 100%;
		height: 100%;
	}
	.dn-journey-spark__base {
		stroke: var(--dn-paper-border);
		stroke-width: 1;
	}
	.dn-journey-spark__bar {
		fill: var(--color-secondary);
	}
	.dn-journey-spark__bar.is-weak {
		fill: var(--dn-paper-warning);
	}
	.dn-journey-spark__bar.is-active {
		fill: var(--dn-paper-content);
		stroke: var(--dn-paper-content);
		stroke-width: 1;
	}
	.dn-journey-spark__bar.is-weak.is-active {
		fill: var(--dn-paper-warning);
		stroke: var(--dn-paper-content);
		stroke-width: 1;
	}
	.dn-journey-spark__arc {
		fill: none;
		stroke: var(--dn-paper-content);
		stroke-width: 1;
		stroke-linejoin: round;
	}
	.dn-journey-spark__hits {
		position: absolute;
		inset: 0;
		display: flex;
		padding: 0 3px;
	}
	.dn-journey-spark__hit {
		flex: 1;
		height: 100%;
		background: transparent;
		border: 0;
		padding: 0;
		cursor: pointer;
	}
	.dn-journey-spark__hit:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
</style>
