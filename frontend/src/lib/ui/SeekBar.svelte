<!--
	A seek bar (`dn-range dn-range-seek`) whose drag counts only for the play
	or song (`trackKey`) it began on: moving the thumb previews the spot through
	`position()`, releasing fires `onseek` once, and without a positive
	`duration` (or while disabled) the control stays off and drops any in-flight
	drag. Optional `peaks` renders a 3-element hardware waveform backdrop behind
	the native range input, and optional `fadeZone` marks a Smart Fade window
	when at least 2 seconds wide. `class` is for layout only.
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
		/** Optional waveform envelope peaks (0..1 or 0..255). */
		peaks?: readonly number[] | null;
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

	// A drag moves only the thumb; the seek happens once, on release, so a
	// conversion starts one new pipe per drag rather than one per step. The
	// drag value stays until `change` reads it (pointerup comes first) and
	// counts only for the key it began on: the song may end under a held drag.
	let scrub = $state.raw<{ key: string | number; at: number } | null>(null);
	const max = $derived(duration > 0 ? duration : 0);
	const blocked = $derived(disabled || !max);
	const dragged = $derived(!blocked && scrub?.key === trackKey ? scrub.at : null);
	const display = $derived(dragged ?? value);
	const pct = $derived(max > 0 ? Math.min(100, Math.max(0, (display / max) * 100)) : 0);

	const wavePath = $derived.by(() => {
		if (!peaks || peaks.length === 0) return '';
		let maxVal = 0;
		for (let i = 0; i < peaks.length; i++) {
			if (peaks[i] > maxVal) maxVal = peaks[i];
		}
		const scale = maxVal > 1 ? 255 : 1;
		const n = peaks.length;
		const slot = VIEW_W / n;
		const barW = Math.max(2, slot * 0.68);
		const pad = (slot - barW) / 2;
		const parts: string[] = [];
		for (let i = 0; i < n; i++) {
			const norm = Math.max(0, Math.min(1, peaks[i] / scale));
			const h = Math.max(12, Math.round(norm * (VIEW_H - 6)));
			const x = Math.round((i * slot + pad) * 10) / 10;
			const w = Math.round(barW * 10) / 10;
			const y = VIEW_H - h;
			parts.push(`M${x} ${VIEW_H}V${y}H${Math.round((x + w) * 10) / 10}V${VIEW_H}Z`);
		}
		return parts.join('');
	});

	const hasWaveform = $derived(wavePath.length > 0 && max > 0);

	const fadeRect = $derived.by(() => {
		if (!fadeZone || max <= 0) return null;
		const start = Math.max(0, Math.min(max, fadeZone.start));
		const end = Math.max(start, Math.min(max, fadeZone.end));
		if (end - start < MIN_FADE_ZONE_S) return null;
		const x = (start / max) * VIEW_W;
		const width = ((end - start) / max) * VIEW_W;
		return { x, width };
	});

	// A disabled input drops release/blur events, so clear any held drag when the bar
	// goes off or moves to another song rather than reviving it later.
	$effect(() => {
		const key = trackKey;
		if (blocked || untrack(() => scrub !== null && scrub.key !== key)) {
			scrub = null;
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
</script>

<span
	class="dn-seek {className}"
	class:dn-seek--wave={hasWaveform}
	class:dn-seek--disabled={blocked}
	style:--fill="{pct}%"
>
	{#if hasWaveform}
		<svg
			class="dn-seek__wave"
			viewBox="0 0 {VIEW_W} {VIEW_H}"
			preserveAspectRatio="none"
			aria-hidden="true"
			data-waveform
			data-testid="seek-waveform"
		>
			<path class="dn-seek__wave-base" d={wavePath} />
			<path class="dn-seek__wave-played" d={wavePath} />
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
			{/if}
		</svg>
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
		clip-path: inset(0 calc(100% - var(--fill, 0%)) 0 0);
	}

	.dn-seek__fade {
		fill: var(--color-warning);
		opacity: 0.34;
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

	/* Touch devices: fixed 44px target and 22px (1.375rem) horizontal waveform
	   inset so the iOS 44px thumb center stays pixel-aligned with the bars. */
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
