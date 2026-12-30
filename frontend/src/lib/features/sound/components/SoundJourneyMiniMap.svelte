<!--
	Synchronized Desktop Mini-Map for Sculptable Journeys.
	Plots a compact archival SVG of the 2D Sound Map with the journey polyline
	and numbered stops (01..0N) synchronized on hover/click with the paper ledger.
-->
<script lang="ts">
	import { readonlyMap } from '$lib/utils/collections';
	import type { JourneyStepItem, SoundMapResponse } from '../queries/soundQueries.svelte';

	interface Props {
		map: SoundMapResponse;
		steps: readonly JourneyStepItem[];
		hoveredStepIndex: number | null;
		lockedIndices: ReadonlySet<number>;
		onhoverstep: (index: number | null) => void;
		onselectstep: (index: number) => void;
	}

	let { map, steps, hoveredStepIndex, lockedIndices, onhoverstep, onselectstep }: Props = $props();

	const W = 260;
	const H = 260;
	const PAD = 18;

	function toSvg(xRaw: number, yRaw: number): { x: number; y: number } {
		return {
			x: PAD + (xRaw / 65535) * (W - PAD * 2),
			y: PAD + (yRaw / 65535) * (H - PAD * 2)
		};
	}

	const albumCoords = $derived.by(() => {
		const coords = readonlyMap<string, { x: number; y: number }>();
		for (let i = 0; i < map.album_ids.length; i++) {
			coords.set(map.album_ids[i], toSvg(map.xs[i], map.ys[i]));
		}
		return coords;
	});

	// Stride-sample background dots to <= 260 so the SVG stays light even on 10k-album libraries.
	const bgDots = $derived.by(() => {
		const n = map.album_ids.length;
		const stride = Math.max(1, Math.ceil(n / 260));
		const out: Array<{ x: number; y: number; key: string }> = [];
		for (let i = 0; i < n; i += stride) {
			const pt = toSvg(map.xs[i], map.ys[i]);
			out.push({ x: pt.x, y: pt.y, key: map.album_ids[i] });
		}
		return out;
	});

	const plottedStops = $derived.by(() => {
		const out: Array<{
			index: number;
			step: JourneyStepItem;
			x: number;
			y: number;
			locked: boolean;
		}> = [];
		for (let i = 0; i < steps.length; i++) {
			const step = steps[i];
			const pt = albumCoords.get(step.album_id);
			if (!pt) continue;
			out.push({
				index: i,
				step,
				x: pt.x,
				y: pt.y,
				locked: lockedIndices.has(i)
			});
		}
		return out;
	});

	const polylinePoints = $derived(
		plottedStops.map((s) => `${s.x.toFixed(1)},${s.y.toFixed(1)}`).join(' ')
	);
</script>

<aside class="dn-jmini" aria-label="Journey map preview">
	<div class="dn-jmini__head">
		<span class="dn-jmini__kicker">Atlas trace</span>
		<span class="dn-jmini__count">{plottedStops.length} mapped</span>
	</div>
	{#if plottedStops.length > 0}
		<svg
			viewBox="0 0 {W} {H}"
			class="dn-jmini__svg"
			role="img"
			aria-label="Journey path across Sound Map"
		>
			{#each bgDots as dot (dot.key)}
				<circle cx={dot.x} cy={dot.y} r="1.4" class="dn-jmini__bgdot" />
			{/each}

			{#if plottedStops.length >= 2}
				<polyline points={polylinePoints} class="dn-jmini__line" />
			{/if}

			{#each plottedStops as stop (stop.step.track_id)}
				{@const isHovered = hoveredStepIndex === stop.index}
				<g
					class="dn-jmini__stop"
					class:is-hovered={isHovered}
					class:is-locked={stop.locked}
					role="button"
					tabindex="0"
					aria-label="Step {stop.index + 1}: {stop.step.title}"
					onpointerenter={() => onhoverstep(stop.index)}
					onpointerleave={() => {
						if (hoveredStepIndex === stop.index) onhoverstep(null);
					}}
					onfocus={() => onhoverstep(stop.index)}
					onblur={() => {
						if (hoveredStepIndex === stop.index) onhoverstep(null);
					}}
					onclick={() => onselectstep(stop.index)}
					onkeydown={(event) => {
						if (event.key === 'Enter' || event.key === ' ') {
							event.preventDefault();
							onselectstep(stop.index);
						}
					}}
				>
					<circle cx={stop.x} cy={stop.y} r={isHovered ? 10 : 8} class="dn-jmini__node" />
					<text
						x={stop.x}
						y={stop.y}
						text-anchor="middle"
						dominant-baseline="central"
						class="dn-jmini__num"
					>
						{String(stop.index + 1).padStart(2, '0')}
					</text>
				</g>
			{/each}
		</svg>
		{#if hoveredStepIndex !== null && steps[hoveredStepIndex]}
			{@const active = steps[hoveredStepIndex]}
			<p class="dn-jmini__caption">
				<span class="font-semibold text-base-content">
					{String(hoveredStepIndex + 1).padStart(2, '0')} · {active.title}
				</span>
				<span class="block truncate text-muted">{active.artist_name}</span>
			</p>
		{:else}
			<p class="dn-jmini__caption text-muted">
				Hover a step on the ledger or mini-map to inspect the path.
			</p>
		{/if}
	{:else}
		<p class="dn-jmini__caption text-muted">No mapped coordinates for these tracks yet.</p>
	{/if}
</aside>

<style>
	.dn-jmini {
		position: sticky;
		top: 1rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background-color: var(--color-base-200);
		overflow: hidden;
	}
	.dn-jmini__head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		border-bottom: 1px solid var(--dn-line);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.08em;
		text-transform: uppercase;
	}
	.dn-jmini__kicker {
		font-weight: 700;
		color: var(--color-secondary);
	}
	.dn-jmini__count {
		color: var(--dn-muted);
		font-variant-numeric: tabular-nums;
	}
	.dn-jmini__svg {
		display: block;
		width: 100%;
		height: auto;
		aspect-ratio: 1 / 1;
		background-color: var(--dn-vinyl, var(--color-base-100));
	}
	.dn-jmini__bgdot {
		fill: var(--dn-edge);
		opacity: 0.45;
	}
	.dn-jmini__line {
		fill: none;
		stroke: var(--color-secondary);
		stroke-width: 1.75;
		stroke-linejoin: round;
	}
	.dn-jmini__stop {
		cursor: pointer;
	}
	.dn-jmini__stop:focus-visible {
		outline: none;
	}
	.dn-jmini__node {
		fill: var(--dn-vinyl, var(--color-base-100));
		stroke: var(--color-secondary);
		stroke-width: 1.5;
		transition: r 120ms ease;
	}
	.dn-jmini__stop.is-locked .dn-jmini__node {
		stroke: var(--color-primary);
	}
	.dn-jmini__stop.is-hovered .dn-jmini__node,
	.dn-jmini__stop:focus-visible .dn-jmini__node {
		fill: var(--color-secondary);
		stroke: var(--color-base-content);
		stroke-width: 2;
	}
	.dn-jmini__num {
		font-family: var(--font-mono);
		font-size: 7.5px;
		font-weight: 700;
		fill: var(--color-base-content);
		pointer-events: none;
	}
	.dn-jmini__stop.is-hovered .dn-jmini__num,
	.dn-jmini__stop:focus-visible .dn-jmini__num {
		fill: var(--dn-vinyl, var(--color-base-100));
	}
	.dn-jmini__caption {
		margin: 0;
		padding: 0.5rem 0.75rem;
		border-top: 1px solid var(--dn-line);
		font-size: 0.75rem;
		line-height: 1.35;
	}
</style>
