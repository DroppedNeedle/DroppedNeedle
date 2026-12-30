<!--
	A seek bar (`dn-range dn-range-seek`) whose drag counts only for the play
	or song (`trackKey`) it began on: moving the thumb previews the spot through
	`position()`, releasing fires `onseek` once, and without a positive
	`duration` (or while disabled) the control stays off and drops any in-flight
	drag.

	Optional `peaks` renders a dual-envelope hardware waveform backdrop:
	- 160-element dual-envelope (`[...80 peaks, ...80 rms]`) or explicit `rms`
	  prop draws the translucent outer peak silhouette with a crisp solid inner
	  RMS core.
	- Legacy 80-element peak-only arrays render cleanly too.
	- Silent byte envelopes (`max <= 1` on 0..255) stay flat rather than scaling
	  to 100% height.
	- Uses a proper SVG `<clipPath>` (avoiding Safari CSS `clip-path` quirks).
	- Optional `fadeZone` marks a Smart Fade window in plum (`--dn-sound`),
	  even on tracks without waveform peaks.
	- Shows a crisp hover timestamp tooltip on scrub hover.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { formatDurationSec } from '$lib/utils/formatting';

	export interface SeekFadeZone {
		/** Start of the fade window in seconds. */
		readonly start: number;
		/** End of the fade window in seconds. */
		readonly end: number;
	}

	interface Props {
		/** Identifies the current play or song; a drag started under another key is ignored on release. */
		trackKey: string | number;
		/** Current playback position in seconds. */
		value: number;
		/** Track length in seconds; non-positive disables seeking. */
		duration: number;
		/** Optional 80-bin peak envelope or 160-bin `[...peaks, ...rms]` dual envelope. */
		peaks?: readonly number[] | null;
		/** Optional explicit 80-bin perceptual RMS envelope paired with `peaks`. */
		rms?: readonly number[] | null;
		/** Optional Smart Fade overlap window in seconds (rendered when >= 2 s). */
		fadeZone?: SeekFadeZone | null;
		disabled?: boolean;
		title?: string | null;
		step?: number | 'any';
		onseek: (seconds: number, target: HTMLInputElement) => void;
		/** Layout only: width, margin, flex. */
		class?: string;
	}

	let {
		trackKey,
		value,
		duration,
		peaks = null,
		rms = null,
		fadeZone = null,
		disabled = false,
		title = undefined,
		step = 'any',
		onseek,
		class: className = ''
	}: Props = $props();

	const VIEW_W = 1000;
	const VIEW_H = 100;
	const MIN_FADE_ZONE_S = 2;
	const DUAL_ENVELOPE_LEN = 160;
	const clipId = $props.id();

	let scrub = $state.raw<{ key: string | number; at: number } | null>(null);
	let hoverInfo = $state.raw<{ pct: number; seconds: number } | null>(null);
	const max = $derived(duration > 0 ? duration : 0);
	const blocked = $derived(disabled || !max);
	const dragged = $derived(!blocked && scrub?.key === trackKey ? scrub.at : null);
	const display = $derived(dragged ?? value);
	const pct = $derived(max > 0 ? Math.min(100, Math.max(0, (display / max) * 100)) : 0);
	const playedX = $derived((pct / 100) * VIEW_W);

	function detectScale(values: readonly number[]): number {
		let maxVal = 0;
		let hasFraction = false;
		for (let i = 0; i < values.length; i++) {
			const v = values[i];
			if (v > maxVal) maxVal = v;
			if (!Number.isInteger(v) && v > 0 && v < 1) hasFraction = true;
		}
		if (maxVal > 1) return 255;
		// Integer-only arrays with max <= 1 (e.g. silent ambient tracks `[0, 1, 0, 1]`)
		// are 0..255 byte envelopes, NOT normalized 0..1 floats!
		if (hasFraction) return 1;
		return 255;
	}

	function buildBarsPath(values: readonly number[], scale: number, minHeight: number): string {
		const n = values.length;
		if (n === 0) return '';
		const slot = VIEW_W / n;
		const barW = Math.max(2, slot * 0.68);
		const pad = (slot - barW) / 2;
		const parts: string[] = [];
		for (let i = 0; i < n; i++) {
			const norm = Math.max(0, Math.min(1, values[i] / scale));
			// Silent bins (< 2% full scale) stay flat at 3px instead of jumping to 12px+.
			const h = norm <= 0.02 ? 3 : Math.max(minHeight, Math.round(norm * (VIEW_H - 6)));
			const x = Math.round((i * slot + pad) * 10) / 10;
			const w = Math.round(barW * 10) / 10;
			const y = VIEW_H - h;
			parts.push(`M${x} ${VIEW_H}V${y}H${Math.round((x + w) * 10) / 10}V${VIEW_H}Z`);
		}
		return parts.join('');
	}

	const decodedEnvelope = $derived.by(() => {
		if (!peaks || peaks.length === 0) return null;
		let peakBins: readonly number[];
		let rmsBins: readonly number[] | null = null;
		if (rms && rms.length === peaks.length) {
			peakBins = peaks;
			rmsBins = rms;
		} else if (peaks.length === DUAL_ENVELOPE_LEN) {
			const half = DUAL_ENVELOPE_LEN / 2;
			peakBins = peaks.slice(0, half);
			rmsBins = peaks.slice(half);
		} else {
			peakBins = peaks;
		}
		const scale = detectScale(peakBins);
		const peakPath = buildBarsPath(peakBins, scale, 8);
		const rmsPath = rmsBins ? buildBarsPath(rmsBins, scale, 5) : null;
		return { peakPath, rmsPath };
	});

	const hasWaveform = $derived(
		decodedEnvelope !== null && decodedEnvelope.peakPath.length > 0 && max > 0
	);

	const fadeRect = $derived.by(() => {
		if (!fadeZone || max <= 0) return null;
		const start = Math.max(0, Math.min(max, fadeZone.start));
		const end = Math.max(start, Math.min(max, fadeZone.end));
		if (end - start < MIN_FADE_ZONE_S) return null;
		const x = (start / max) * VIEW_W;
		const width = ((end - start) / max) * VIEW_W;
		const startPct = (start / max) * 100;
		const widthPct = ((end - start) / max) * 100;
		return { x, width, startPct, widthPct };
	});

	// A disabled input drops release/blur events, so clear any held drag when the bar
	// goes off or moves to another song rather than reviving it later.
	$effect(() => {
		const key = trackKey;
		if (blocked || untrack(() => scrub !== null && scrub.key !== key)) {
			scrub = null;
			hoverInfo = null;
		}
	});

	/** Reactive position in seconds: the dragged spot while scrubbing, else `value`. */
	export function position(): number {
		return display;
	}

	function handleInput(e: Event): void {
		scrub = { key: trackKey, at: Number((e.currentTarget as HTMLInputElement).value) };
	}

	function handleChange(e: Event): void {
		const target = e.currentTarget as HTMLInputElement;
		const mine = dragged !== null;
		scrub = null;
		if (mine && !blocked) onseek(Number(target.value), target);
	}

	function handlePointerMove(e: PointerEvent): void {
		if (blocked || max <= 0 || e.pointerType === 'touch') return;
		const rect = (e.currentTarget as HTMLElement).getBoundingClientRect();
		if (rect.width <= 0) return;
		const ratio = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
		hoverInfo = { pct: ratio * 100, seconds: ratio * max };
	}

	function handlePointerLeave(): void {
		hoverInfo = null;
	}
</script>

<span
	class="dn-seek {className}"
	class:dn-seek--wave={hasWaveform}
	class:dn-seek--disabled={blocked}
	style:--fill="{pct}%"
>
	{#if hasWaveform && decodedEnvelope}
		<svg
			class="dn-seek__wave"
			viewBox="0 0 {VIEW_W} {VIEW_H}"
			preserveAspectRatio="none"
			aria-hidden="true"
			data-waveform
			data-dual-envelope={decodedEnvelope.rmsPath ? 'true' : undefined}
			data-testid="seek-waveform"
		>
			<defs>
				<clipPath id="{clipId}-played">
					<rect x="0" y="0" width={playedX} height={VIEW_H} />
				</clipPath>
			</defs>
			{#if decodedEnvelope.rmsPath}
				<!-- Dual-envelope: translucent peak silhouette + solid inner RMS core -->
				<path class="dn-seek__wave-base dn-seek__wave-peak" d={decodedEnvelope.peakPath} />
				<path class="dn-seek__wave-base" d={decodedEnvelope.rmsPath} />
				<g clip-path="url(#{clipId}-played)">
					<path class="dn-seek__wave-played dn-seek__wave-peak" d={decodedEnvelope.peakPath} />
					<path class="dn-seek__wave-played" d={decodedEnvelope.rmsPath} />
				</g>
			{:else}
				<path class="dn-seek__wave-base" d={decodedEnvelope.peakPath} />
				<path
					class="dn-seek__wave-played"
					d={decodedEnvelope.peakPath}
					clip-path="url(#{clipId}-played)"
				/>
			{/if}
			{#if fadeRect}
				<rect
					class="dn-seek__fade"
					data-fade-zone
					data-testid="seek-fade-zone"
					x={fadeRect.x}
					y="0"
					width={fadeRect.width}
					height={VIEW_H}
				/>
				<line
					class="dn-seek__fade-edge"
					x1={fadeRect.x}
					y1="0"
					x2={fadeRect.x}
					y2={VIEW_H}
					stroke-width="2"
				/>
			{/if}
		</svg>
	{:else if fadeRect}
		<!-- Render Smart Fade indicator even on tracks without waveform peaks -->
		<span
			class="dn-seek__rail-fade"
			data-fade-zone
			data-testid="seek-fade-zone"
			style:left="{fadeRect.startPct}%"
			style:width="{fadeRect.widthPct}%"
			aria-hidden="true"
		></span>
	{/if}

	{#if hoverInfo}
		<span
			class="dn-seek__tip"
			style:left="{Math.max(6, Math.min(94, hoverInfo.pct))}%"
			aria-hidden="true"
			data-testid="seek-hover-tip"
		>
			{formatDurationSec(hoverInfo.seconds, '0:00')}
		</span>
	{/if}

	<input
		type="range"
		class="dn-range dn-range-seek dn-seek__input"
		style:--fill="{pct}%"
		min="0"
		max={max || 1}
		{step}
		value={max ? display : 0}
		disabled={blocked}
		title={title ?? undefined}
		aria-label="Seek"
		aria-valuetext={max
			? `${formatDurationSec(display, '0:00')} of ${formatDurationSec(max, '0:00')}`
			: undefined}
		oninput={handleInput}
		onchange={handleChange}
		onpointermove={handlePointerMove}
		onpointerleave={handlePointerLeave}
		onpointercancel={() => (scrub = null)}
		onblur={() => (scrub = null)}
	/>
</span>

<style>
	.dn-seek {
		position: relative;
		display: flex;
		align-items: center;
		height: 1.5rem;
		min-width: 0;
	}

	.dn-seek__input {
		position: relative;
		z-index: 1;
		width: 100%;
		min-width: 0;
		height: 100%;
		margin: 0;
	}

	.dn-seek__wave {
		position: absolute;
		inset: 0.125rem 0;
		width: 100%;
		height: calc(100% - 0.25rem);
		pointer-events: none;
		overflow: visible;
	}

	.dn-seek__wave-base {
		fill: var(--dn-line);
	}

	.dn-seek__wave-played {
		fill: var(--dn-title);
	}

	.dn-seek__wave-peak {
		fill-opacity: 0.42;
	}

	/* Smart Fade uses plum (--dn-sound), never amber warning. */
	.dn-seek__fade {
		fill: var(--dn-sound);
		opacity: 0.28;
	}

	.dn-seek__fade-edge {
		stroke: var(--dn-sound);
		opacity: 0.85;
	}

	.dn-seek__rail-fade {
		position: absolute;
		top: 50%;
		height: 0.375rem;
		transform: translateY(-50%);
		border-radius: 0.125rem;
		background: color-mix(in oklab, var(--dn-sound) 42%, transparent);
		border-left: 1.5px solid var(--dn-sound);
		pointer-events: none;
		z-index: 0;
	}

	.dn-seek__tip {
		position: absolute;
		bottom: calc(100% + 0.25rem);
		transform: translateX(-50%);
		padding: 0.0625rem 0.375rem;
		border-radius: 0.25rem;
		border: 1px solid var(--dn-edge);
		background: var(--color-base-200);
		color: var(--color-base-content);
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
		pointer-events: none;
		z-index: 20;
	}

	.dn-seek--disabled .dn-seek__wave-played {
		fill: var(--dn-edge);
	}

	/* Hide the hairline rail when the hardware waveform backdrop is active. */
	.dn-seek--wave .dn-seek__input::-webkit-slider-runnable-track {
		background: transparent;
	}

	.dn-seek--wave .dn-seek__input::-moz-range-track,
	.dn-seek--wave .dn-seek__input::-moz-range-progress {
		background: transparent;
	}

	.dn-seek--wave .dn-seek__input::-webkit-slider-thumb {
		width: 4px;
		height: 1.375rem;
		margin-top: -9px;
		border: 0;
		border-radius: 2px;
		background: var(--color-base-content);
		box-shadow: 0 0 0 1px var(--dn-range-surface, var(--color-base-200));
	}

	.dn-seek--wave .dn-seek__input::-moz-range-thumb {
		width: 4px;
		height: 1.375rem;
		border: 0;
		border-radius: 2px;
		background: var(--color-base-content);
		box-shadow: 0 0 0 1px var(--dn-range-surface, var(--color-base-200));
	}

	.dn-seek__input:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
		border-radius: 0.25rem;
	}

	@media (pointer: coarse) {
		.dn-seek {
			height: 2.75rem;
		}

		.dn-seek__input {
			height: 2.75rem;
			margin-inline: 0;
		}

		.dn-seek__input::-webkit-slider-runnable-track,
		.dn-seek__input::-moz-range-track {
			height: 2.75rem;
		}

		.dn-seek__input::-webkit-slider-thumb,
		.dn-seek__input::-moz-range-thumb {
			height: 2.75rem;
		}

		.dn-seek__wave {
			inset: 0.5rem 1.375rem;
			width: calc(100% - 2.75rem);
			height: calc(100% - 1rem);
		}

		.dn-seek--wave .dn-seek__input::-webkit-slider-thumb {
			width: 2.75rem;
			height: 2.75rem;
			margin-top: 0;
			border-radius: 0;
			background: linear-gradient(
					to right,
					transparent calc(50% - 1.5px),
					var(--color-base-content) calc(50% - 1.5px),
					var(--color-base-content) calc(50% + 1.5px),
					transparent calc(50% + 1.5px)
				)
				center / 100% 1.75rem no-repeat;
			box-shadow: none;
		}

		.dn-seek--wave .dn-seek__input::-moz-range-thumb {
			width: 2.75rem;
			height: 2.75rem;
			border-radius: 0;
			background: linear-gradient(
					to right,
					transparent calc(50% - 1.5px),
					var(--color-base-content) calc(50% - 1.5px),
					var(--color-base-content) calc(50% + 1.5px),
					transparent calc(50% + 1.5px)
				)
				center / 100% 1.75rem no-repeat;
			box-shadow: none;
		}
	}

	@media (forced-colors: active) {
		.dn-seek__wave-base {
			fill: GrayText;
			forced-color-adjust: none;
		}

		.dn-seek__wave-played {
			fill: Highlight;
			forced-color-adjust: none;
		}

		.dn-seek__fade {
			fill: CanvasText;
			opacity: 0.4;
			forced-color-adjust: none;
		}
	}
</style>
