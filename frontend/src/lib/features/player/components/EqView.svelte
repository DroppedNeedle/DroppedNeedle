<!--
	The sound settings, for the drawer's Sound tab. On top, what happens between
	songs: the crossfade dial (Off, or 2 to 12 seconds, the longest a fade can be
	with smart fades on), whether the next song starts where this one fades out,
	whether songs that follow each other on an album blend too, and whether every
	song plays at a similar loudness. The crossfade settings apply to the songs to
	come; "Even out volume" also moves the song playing now. All stay usable while
	a YouTube track plays, with a line saying they don't apply to it. Below, the
	ten-band equalizer: the on/off switch, a preset, a reset to flat, and ten band
	controls that adapt via CSS container queries - a stacked horizontal band
	fader list in narrow drawers and phones (< 26rem) and the classic ten-band
	vertical console when container width supports it (>= 26rem). The equalizer
	does nothing while it is off or a YouTube track plays.
-->
<script lang="ts">
	import { eqStore } from '$lib/features/player/state/eq.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		CROSSFADE_MAX_S,
		CROSSFADE_STEP_S,
		crossfade
	} from '$lib/features/player/state/crossfade.svelte';
	import {
		EQ_FREQUENCY_LABELS,
		EQ_BAND_COUNT,
		EQ_MIN_GAIN,
		EQ_MAX_GAIN,
		EQ_PRESET_NAMES,
		type EqPresetName
	} from '$lib/features/player/state/eqPresets';
	import { CircleAlert, RotateCcw } from 'lucide-svelte';
	import AutoEqPanel from '$lib/features/player/components/AutoEqPanel.svelte';
	import CrossfeedControl from '$lib/features/player/components/CrossfeedControl.svelte';
	import DspStudioRack from '$lib/features/player/components/DspStudioRack.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Knob from '$lib/ui/Knob.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';

	const id = $props.id();
	const isYouTube = $derived(playerStore.nowPlaying?.sourceType === 'youtube');
	const isPreview = $derived(
		playerStore.nowPlaying?.sourceType === 'preview' || Boolean(playerStore.nowPlaying?.isPreview)
	);
	const eqBypassed = $derived(isYouTube || isPreview);
	const locked = $derived(eqBypassed || !eqStore.enabled);

	const TRACK_HEIGHT = 260;
	const GAIN_RANGE = EQ_MAX_GAIN - EQ_MIN_GAIN;
	const DB_TICKS = [12, 6, 0, -6, -12];

	let draggingIndex = $state<number | null>(null);
	let trackRefs = $state<HTMLDivElement[]>([]);

	function gainToY(gain: number): number {
		return ((EQ_MAX_GAIN - gain) / GAIN_RANGE) * TRACK_HEIGHT;
	}

	function yToGain(y: number): number {
		const clamped = Math.max(0, Math.min(TRACK_HEIGHT, y));
		const raw = EQ_MAX_GAIN - (clamped / TRACK_HEIGHT) * GAIN_RANGE;
		return Math.round(raw * 2) / 2;
	}

	function fill(gain: number): { top: string; height: string } {
		const zero = gainToY(0);
		const at = gainToY(gain);
		return gain >= 0
			? { top: `${at}px`, height: `${zero - at}px` }
			: { top: `${zero}px`, height: `${at - zero}px` };
	}

	function formatGain(gain: number): string {
		return `${gain > 0 ? '+' : ''}${gain.toFixed(gain % 1 === 0 ? 0 : 1)}`;
	}

	function formatGainDb(gain: number): string {
		return `${gain > 0 ? '+' : ''}${gain.toFixed(1)} dB`;
	}

	function formatHz(label: string): string {
		return label.endsWith('k') ? `${label.slice(0, -1)} kHz` : `${label} Hz`;
	}

	function horizontalFill(gain: number): { start: string; end: string } {
		const pct = ((gain - EQ_MIN_GAIN) / GAIN_RANGE) * 100;
		return gain >= 0 ? { start: '50%', end: `${pct}%` } : { start: `${pct}%`, end: '50%' };
	}

	function handlePointerDown(index: number, e: PointerEvent): void {
		if (locked) return;
		e.preventDefault();
		draggingIndex = index;
		(e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
		updateGainFromPointer(index, e);
	}

	function handlePointerMove(index: number, e: PointerEvent): void {
		if (draggingIndex === index) updateGainFromPointer(index, e);
	}

	function updateGainFromPointer(index: number, e: PointerEvent): void {
		const track = trackRefs[index];
		if (!track) return;
		eqStore.setBandGain(index, yToGain(e.clientY - track.getBoundingClientRect().top));
	}

	const presetOptions = $derived([
		...(eqStore.activePreset === null ? [{ value: '', label: 'Custom', disabled: true }] : []),
		...EQ_PRESET_NAMES.map((name) => ({ value: name, label: name }))
	]);

	// Arrow keys step a band by half a decibel, Home and End jump to the limits.
	function handleBandKeydown(index: number, e: KeyboardEvent): void {
		if (locked) return;
		const steps: Record<string, number> = {
			ArrowUp: 0.5,
			ArrowRight: 0.5,
			ArrowDown: -0.5,
			ArrowLeft: -0.5
		};
		let gain: number;
		if (e.key in steps) gain = eqStore.gains[index] + steps[e.key];
		else if (e.key === 'Home') gain = EQ_MIN_GAIN;
		else if (e.key === 'End') gain = EQ_MAX_GAIN;
		else return;
		e.preventDefault();
		e.stopPropagation();
		eqStore.setBandGain(index, Math.max(EQ_MIN_GAIN, Math.min(EQ_MAX_GAIN, gain)));
	}
</script>

<div class="dn-eq-root">
	<div class="dn-eq-inner">
		<section class="flex flex-col gap-3" aria-labelledby="{id}-between">
			<h3 id="{id}-between" class="dn-sound-head">Between songs</h3>
			<div class="dn-eq-between">
				<Knob
					size="sm"
					label="Crossfade"
					value={crossfade.seconds}
					onchange={(seconds) => crossfade.setSeconds(seconds)}
					max={CROSSFADE_MAX_S}
					step={CROSSFADE_STEP_S}
					dots={CROSSFADE_MAX_S / CROSSFADE_STEP_S + 1}
					format={(seconds) =>
						seconds === 0 ? 'Off' : crossfade.smart ? `Up to ${seconds} s` : `${seconds} s`}
					class="shrink-0"
				/>
				<div class="flex min-w-0 flex-1 flex-col gap-2">
					<ToggleRow
						label="Smart fades"
						description="Blend where the song fades out."
						disabled={crossfade.seconds === 0}
						bind:checked={() => crossfade.smart, (on) => crossfade.setSmart(on)}
					/>
					<ToggleRow
						label="Crossfade inside albums"
						description="When off, albums play straight through."
						disabled={crossfade.seconds === 0}
						bind:checked={() => crossfade.insideAlbums, (on) => crossfade.setInsideAlbums(on)}
					/>
					<ToggleRow
						label="Even out volume"
						description="Every song at a similar loudness."
						bind:checked={() => crossfade.evenOutVolume, (on) => playerStore.setEvenOutVolume(on)}
					/>
					{#if isYouTube}
						<p class="text-sm text-muted">Not for YouTube tracks.</p>
					{:else if isPreview}
						<p class="text-sm text-muted">Not for 30s previews.</p>
					{/if}
				</div>
			</div>
		</section>

		<hr class="border-line" />

		<section class="flex flex-col gap-3" aria-labelledby="{id}-headphones">
			<h3 id="{id}-headphones" class="dn-sound-head">Headphones</h3>
			{#if isYouTube}
				<p
					class="flex items-center gap-2 rounded-field border border-warning bg-base-200 px-3 py-2 text-xs font-semibold text-warning"
				>
					<CircleAlert class="size-4 shrink-0" aria-hidden="true" />
					AutoEQ, BS2B crossfeed, and the 10-band equalizer are not available during YouTube playback.
				</p>
			{:else if isPreview}
				<p
					class="flex items-center gap-2 rounded-field border border-info bg-base-200 px-3 py-2 text-xs font-semibold text-info"
				>
					<CircleAlert class="size-4 shrink-0" aria-hidden="true" />
					AutoEQ, BS2B crossfeed, and the 10-band equalizer are bypassed during 30s previews.
				</p>
			{/if}
			<DspStudioRack bypassed={eqBypassed} />
			<AutoEqPanel bypassed={eqBypassed} />
			<CrossfeedControl bypassed={eqBypassed} />
		</section>

		<hr class="border-line" />

		<h3 class="dn-sound-head">Equalizer</h3>
		<ToggleRow
			leading
			label="Enable equalizer"
			disabled={eqBypassed}
			bind:checked={
				() => eqStore.enabled,
				(on) => {
					if (on !== eqStore.enabled) eqStore.toggleEq();
				}
			}
		/>

		<div class="dn-eq-preset" class:dn-eq-locked={locked}>
			<span class="dn-eq-preset__label text-sm font-semibold" aria-hidden="true">
				Equalizer preset
			</span>
			<div class="dn-eq-preset__controls">
				<SelectField
					bare
					size="sm"
					label="Equalizer preset"
					options={presetOptions}
					disabled={locked}
					class="dn-eq-preset__select min-w-0 flex-1"
					bind:value={
						() => eqStore.activePreset ?? '',
						(value) => {
							if (value) eqStore.applyPreset(value as EqPresetName);
						}
					}
				/>
				<IconButton
					size="sm"
					icon={RotateCcw}
					label="Reset equalizer to flat"
					disabled={locked}
					class="dn-eq-preset__reset shrink-0"
					onclick={() => eqStore.resetToFlat()}
				/>
			</div>
		</div>

		<!-- Narrow container (< 26rem): zero-overflow stacked horizontal band faders -->
		<div class="dn-eq-narrow" class:dn-eq-locked={locked}>
			<div class="dn-eq-narrow__head" aria-hidden="true">
				<span>Band</span>
				<span class="dn-eq-narrow__ticks">
					<span>-12</span>
					<span>0 dB</span>
					<span>+12</span>
				</span>
				<span class="text-right">Gain</span>
			</div>
			{#each { length: EQ_BAND_COUNT } as _, i (i)}
				{@const hzLabel = formatHz(EQ_FREQUENCY_LABELS[i])}
				{@const rangeFill = horizontalFill(eqStore.gains[i])}
				<div class="dn-eq-hrow">
					<label class="dn-eq-hrow__hz" for="{id}-band-{i}">{hzLabel}</label>
					<div class="dn-eq-hrow__slider">
						<span class="dn-eq-hrow__zero" aria-hidden="true"></span>
						<input
							id="{id}-band-{i}"
							type="range"
							class="dn-range dn-eq-hslider"
							min={EQ_MIN_GAIN}
							max={EQ_MAX_GAIN}
							step={0.5}
							value={eqStore.gains[i]}
							disabled={locked}
							aria-label={hzLabel}
							aria-valuetext={formatGainDb(eqStore.gains[i])}
							style:--fill-start={rangeFill.start}
							style:--fill-end={rangeFill.end}
							oninput={(e) => eqStore.setBandGain(i, Number(e.currentTarget.value))}
						/>
					</div>
					<span class="dn-eq-hrow__db" aria-hidden="true">{formatGainDb(eqStore.gains[i])}</span>
				</div>
			{/each}
		</div>

		<!-- Wide container (>= 26rem): classic 10-band vertical hardware console -->
		<div class="dn-eq-bands" class:dn-eq-locked={locked}>
			<div class="dn-eq-scale" style:height="{TRACK_HEIGHT}px" aria-hidden="true">
				{#each DB_TICKS as tick (tick)}
					<span>{tick > 0 ? '+' : ''}{tick}</span>
				{/each}
			</div>

			{#each { length: EQ_BAND_COUNT } as _, i (i)}
				{@const band = fill(eqStore.gains[i])}
				<div class="dn-eq-band">
					<span class="dn-eq-value" aria-hidden="true">{formatGain(eqStore.gains[i])}</span>
					<div
						class="dn-eq-track"
						class:dn-eq-track--dragging={draggingIndex === i}
						style:height="{TRACK_HEIGHT}px"
						bind:this={trackRefs[i]}
						onpointerdown={(e) => handlePointerDown(i, e)}
						onpointermove={(e) => handlePointerMove(i, e)}
						onpointerup={() => (draggingIndex = null)}
						onpointercancel={() => (draggingIndex = null)}
						onkeydown={(e) => handleBandKeydown(i, e)}
						role="slider"
						tabindex={locked ? -1 : 0}
						aria-label={formatHz(EQ_FREQUENCY_LABELS[i])}
						aria-orientation="vertical"
						aria-disabled={locked}
						aria-valuemin={EQ_MIN_GAIN}
						aria-valuemax={EQ_MAX_GAIN}
						aria-valuenow={eqStore.gains[i]}
						aria-valuetext={formatGainDb(eqStore.gains[i])}
					>
						<span class="dn-eq-rail"></span>
						<span class="dn-eq-zero" style:top="{gainToY(0)}px"></span>
						<span class="dn-eq-fill" style:top={band.top} style:height={band.height}></span>
						<span class="dn-eq-thumb" style:top="{gainToY(eqStore.gains[i]) - 8}px"></span>
					</div>
					<span class="dn-eq-hz" aria-hidden="true">{EQ_FREQUENCY_LABELS[i]}</span>
				</div>
			{/each}
		</div>
	</div>
</div>

<style>
	.dn-eq-root {
		container-type: inline-size;
		container-name: eq;
		width: 100%;
		min-width: 0;
	}
	.dn-eq-inner {
		display: flex;
		flex-direction: column;
		gap: 1rem;
		padding: 1rem;
		min-width: 0;
	}
	.dn-sound-head {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.16em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-eq-between {
		display: flex;
		flex-direction: column;
		align-items: stretch;
		gap: 0.875rem;
		min-width: 0;
	}
	.dn-eq-between > :global(:first-child) {
		align-self: center;
	}
	.dn-eq-preset {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		min-width: 0;
	}
	.dn-eq-preset__controls {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		min-width: 0;
	}
	.dn-eq-locked {
		color: var(--dn-muted);
		pointer-events: none;
	}
	.dn-eq-locked .dn-eq-fill {
		background: var(--dn-line);
	}
	.dn-eq-locked .dn-eq-thumb {
		border-color: var(--dn-edge);
		background: var(--color-base-300);
	}

	/* Narrow stacked horizontal band list (default for < 26rem containers) */
	.dn-eq-narrow {
		display: flex;
		flex-direction: column;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background: var(--color-base-200);
		overflow: hidden;
	}
	.dn-eq-narrow__head {
		display: grid;
		grid-template-columns: 3.5rem minmax(0, 1fr) 4.25rem;
		align-items: center;
		gap: 0.5rem;
		padding: 0.5rem 0.75rem;
		border-bottom: 1px solid var(--dn-line);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-eq-narrow__ticks {
		display: flex;
		justify-content: space-between;
		font-variant-numeric: tabular-nums;
	}
	.dn-eq-hrow {
		display: grid;
		grid-template-columns: 3.5rem minmax(0, 1fr) 4.25rem;
		align-items: center;
		gap: 0.5rem;
		min-height: 2.5rem;
		padding: 0.25rem 0.75rem;
		border-bottom: 1px solid var(--dn-line);
	}
	.dn-eq-hrow:last-child {
		border-bottom: 0;
	}
	.dn-eq-hrow__hz,
	.dn-eq-hrow__db {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
	}
	.dn-eq-hrow__hz {
		color: var(--dn-muted);
		font-weight: 600;
	}
	.dn-eq-hrow__db {
		text-align: right;
		font-weight: 700;
		color: var(--color-base-content);
	}
	.dn-eq-locked .dn-eq-hrow__db {
		color: var(--dn-muted);
	}
	.dn-eq-hrow__slider {
		position: relative;
		display: flex;
		align-items: center;
		min-width: 0;
	}
	.dn-eq-hrow__zero {
		position: absolute;
		left: 50%;
		top: 50%;
		width: 1px;
		height: 0.75rem;
		translate: -50% -50%;
		background: var(--dn-edge);
		pointer-events: none;
	}
	.dn-eq-hslider {
		position: relative;
		width: 100%;
		min-width: 0;
		height: 2rem;
	}
	.dn-eq-hslider:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
		border-radius: 0.375rem;
	}
	.dn-eq-hslider::-webkit-slider-runnable-track {
		height: 4px;
		border-radius: 2px;
		background: linear-gradient(
			to right,
			var(--dn-line) 0%,
			var(--dn-line) var(--fill-start, 50%),
			var(--dn-title) var(--fill-start, 50%),
			var(--dn-title) var(--fill-end, 50%),
			var(--dn-line) var(--fill-end, 50%),
			var(--dn-line) 100%
		);
	}
	.dn-eq-hslider::-moz-range-track {
		height: 4px;
		border-radius: 2px;
		background: linear-gradient(
			to right,
			var(--dn-line) 0%,
			var(--dn-line) var(--fill-start, 50%),
			var(--dn-title) var(--fill-start, 50%),
			var(--dn-title) var(--fill-end, 50%),
			var(--dn-line) var(--fill-end, 50%),
			var(--dn-line) 100%
		);
	}
	.dn-eq-hslider::-moz-range-progress {
		background: transparent;
	}

	/* Wide 10-band vertical console (hidden below 26rem) */
	.dn-eq-bands {
		display: none;
		gap: 0;
		padding-top: 0.25rem;
	}
	.dn-eq-scale {
		display: flex;
		flex-direction: column;
		justify-content: space-between;
		width: 2rem;
		flex-shrink: 0;
		margin-top: 1.5rem;
		padding-right: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		line-height: 0;
		font-variant-numeric: tabular-nums;
		text-align: right;
		color: var(--dn-muted);
		user-select: none;
	}
	.dn-eq-band {
		display: flex;
		min-width: 1.75rem;
		flex: 1;
		flex-direction: column;
		align-items: center;
		gap: 0.5rem;
		user-select: none;
	}
	.dn-eq-value,
	.dn-eq-hz {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		line-height: 1rem;
	}
	.dn-eq-value {
		font-weight: 700;
	}
	.dn-eq-hz {
		color: var(--dn-muted);
	}
	.dn-eq-track {
		position: relative;
		width: 100%;
		cursor: pointer;
		touch-action: none;
		border-radius: 0.375rem;
	}
	.dn-eq-track:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 0;
	}
	.dn-eq-rail,
	.dn-eq-fill,
	.dn-eq-thumb {
		position: absolute;
		left: 50%;
		translate: -50% 0;
	}
	.dn-eq-rail {
		top: 0;
		bottom: 0;
		width: 2px;
		background: var(--dn-line);
	}
	.dn-eq-zero {
		position: absolute;
		left: 18%;
		right: 18%;
		height: 1px;
		background: var(--dn-edge);
	}
	.dn-eq-fill {
		width: 4px;
		border-radius: 2px;
		background: var(--dn-title);
		transition:
			top 75ms,
			height 75ms;
	}
	.dn-eq-thumb {
		width: 16px;
		height: 16px;
		border: 2px solid var(--dn-action-edge);
		border-radius: 999px;
		background: var(--dn-action);
		box-shadow: 0 0 0 3px var(--color-base-200);
		transition:
			top 75ms,
			scale 75ms;
	}
	.dn-eq-track:hover .dn-eq-thumb {
		scale: 1.1;
	}
	.dn-eq-track--dragging .dn-eq-thumb {
		scale: 1.25;
	}

	@container eq (min-width: 24rem) {
		.dn-eq-inner {
			padding: 1rem 1.25rem;
		}
		.dn-eq-between {
			flex-direction: row;
			align-items: center;
			gap: 1.25rem;
		}
		.dn-eq-preset {
			flex-direction: row;
			align-items: center;
			gap: 0.5rem;
		}
		.dn-eq-preset__label {
			flex-shrink: 0;
		}
		.dn-eq-preset__controls {
			flex: 1;
		}
	}

	@container eq (min-width: 26rem) {
		.dn-eq-narrow {
			display: none;
		}
		.dn-eq-bands {
			display: flex;
		}
	}

	@media (pointer: coarse) {
		.dn-eq-hrow {
			min-height: 2.75rem;
		}
		.dn-eq-hslider {
			height: 2.75rem;
		}
		.dn-eq-hslider::-webkit-slider-runnable-track {
			height: 2.75rem;
			background: linear-gradient(
					to right,
					var(--dn-line) 0%,
					var(--dn-line) var(--fill-start, 50%),
					var(--dn-title) var(--fill-start, 50%),
					var(--dn-title) var(--fill-end, 50%),
					var(--dn-line) var(--fill-end, 50%),
					var(--dn-line) 100%
				)
				center / calc(100% - 2.75rem) 4px no-repeat;
		}
		.dn-eq-hslider::-moz-range-track {
			height: 2.75rem;
			background: linear-gradient(
					to right,
					var(--dn-line) 0%,
					var(--dn-line) var(--fill-start, 50%),
					var(--dn-title) var(--fill-start, 50%),
					var(--dn-title) var(--fill-end, 50%),
					var(--dn-line) var(--fill-end, 50%),
					var(--dn-line) 100%
				)
				center / calc(100% - 2.75rem) 4px no-repeat;
		}
		.dn-eq-hslider::-webkit-slider-thumb {
			width: 2.75rem;
			height: 2.75rem;
			margin-top: 0;
			border: 0;
			border-radius: 0;
			background: radial-gradient(
				circle,
				var(--dn-action) 6px,
				var(--dn-action-edge) 7px 8px,
				var(--color-base-200) 9px 11px,
				transparent 12px
			);
			box-shadow: none;
		}
		.dn-eq-hslider::-moz-range-thumb {
			width: 2.75rem;
			height: 2.75rem;
			border: 0;
			border-radius: 0;
			background: radial-gradient(
				circle,
				var(--dn-action) 6px,
				var(--dn-action-edge) 7px 8px,
				var(--color-base-200) 9px 11px,
				transparent 12px
			);
			box-shadow: none;
		}
		.dn-eq-preset__controls :global(.dn-eq-preset__select) {
			min-height: 2.75rem;
		}
		.dn-eq-preset__controls :global(.dn-eq-preset__reset) {
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
	}

	@media (forced-colors: active) {
		.dn-eq-rail,
		.dn-eq-zero,
		.dn-eq-fill,
		.dn-eq-thumb,
		.dn-eq-hrow__zero {
			background: CanvasText;
			forced-color-adjust: none;
		}
	}
</style>
