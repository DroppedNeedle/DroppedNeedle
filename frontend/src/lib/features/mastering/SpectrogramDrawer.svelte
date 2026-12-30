<!--
	On-Demand Print-Thermal "Spek" Spectrogram Inspector Drawer (read-only SideDrawer).
	Fetches a pure-Rust realfft time-frequency spectrogram from either
	`GET /api/v3/library/tracks/{id}/spectrogram` or
	`GET /api/v3/held/files/{file_id}/spectrogram`, renders onto a DPR-aware
	canvas using Controlled Chaos print-thermal tones (ink -> ochre -> amber -> cream),
	and provides a live mouse/touch crosshair reading exact Time, Frequency, and dBFS.
-->
<script lang="ts">
	import { Activity, AlertTriangle, LoaderCircle, RefreshCw } from 'lucide-svelte';

	import { ApiError } from '$lib/api/errors';
	import Button from '$lib/ui/Button.svelte';
	import SideDrawer from '$lib/ui/SideDrawer.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { formatDurationSec, formatSampleRate } from '$lib/utils/formatting';

	import { fetchHeldSpectrogram, fetchTrackSpectrogram } from './queries/masteringQueries';
	import {
		decodeSpectrogram,
		frequencyAxisTicks,
		getPrintThermalLut,
		sampleSpectrogramAt,
		type DecodedSpectrogram,
		type SpectrogramReadout,
		type SpectrogramView
	} from './spectrogramData';

	export type SpectrogramSource =
		| { readonly kind: 'track'; readonly trackId: string }
		| { readonly kind: 'held'; readonly fileId: number };

	interface Props {
		open: boolean;
		source: SpectrogramSource | null;
		title: string;
		subtitle?: string | null;
		codec?: string | null;
		bitDepth?: number | null;
		sampleRate?: number | null;
		onclose: () => void;
	}

	let {
		open = $bindable(false),
		source,
		title,
		subtitle = null,
		codec = null,
		bitDepth = null,
		sampleRate = null,
		onclose
	}: Props = $props();

	let loading = $state(false);
	let errorMessage = $state<string | null>(null);
	let isBusy503 = $state(false);
	let decoded = $state.raw<DecodedSpectrogram | null>(null);
	let fetchNonce = $state(0);

	let canvas = $state<HTMLCanvasElement | null>(null);
	let cursorU = $state<number | null>(null);
	let cursorV = $state<number | null>(null);

	const readout = $derived<SpectrogramReadout | null>(
		decoded && cursorU != null && cursorV != null
			? sampleSpectrogramAt(decoded, cursorU, cursorV)
			: null
	);

	const effectiveSampleRate = $derived(decoded?.sampleRate ?? sampleRate ?? null);
	const effectiveNyquist = $derived(
		decoded?.nyquistHz ?? (effectiveSampleRate ? Math.round(effectiveSampleRate / 2) : 22050)
	);
	const freqTicks = $derived(frequencyAxisTicks(effectiveNyquist));

	const cutoffRatio = $derived.by(() => {
		if (!decoded || decoded.cutoffHz == null || decoded.nyquistHz <= 0) return null;
		const r = decoded.cutoffHz / decoded.nyquistHz;
		if (r <= 0.02 || r >= 0.99) return null;
		return r;
	});

	const receiptSpecs = $derived.by(() => {
		const parts: string[] = [];
		if (codec) parts.push(codec.toUpperCase());
		if (bitDepth && bitDepth > 0) parts.push(`${bitDepth}-bit`);
		const rate = formatSampleRate(effectiveSampleRate);
		if (rate) parts.push(rate);
		parts.push(
			`Nyquist ${(effectiveNyquist / 1000).toFixed(effectiveNyquist % 1000 === 0 ? 0 : 2)} kHz`
		);
		return parts.join(' · ');
	});

	// Fetch spectrogram strictly while drawer is open and source is provided.
	$effect(() => {
		const activeSource = open ? source : null;
		const _nonce = fetchNonce;
		void _nonce;
		if (!activeSource) return;

		const controller = new AbortController();
		loading = true;
		errorMessage = null;
		isBusy503 = false;
		decoded = null;
		cursorU = null;
		cursorV = null;

		const request: Promise<SpectrogramView> =
			activeSource.kind === 'track'
				? fetchTrackSpectrogram(activeSource.trackId, controller.signal)
				: fetchHeldSpectrogram(activeSource.fileId, controller.signal);

		void request
			.then((view) => {
				if (controller.signal.aborted) return;
				decoded = decodeSpectrogram(view);
			})
			.catch((err: unknown) => {
				if (controller.signal.aborted) return;
				if (err instanceof ApiError && err.status === 503) {
					isBusy503 = true;
					errorMessage = 'The spectrogram analyser is busy right now. Wait a moment and retry.';
				} else if (err instanceof Error && err.message) {
					errorMessage = err.message;
				} else {
					errorMessage = 'Could not compute the spectrogram for this file.';
				}
			})
			.finally(() => {
				if (!controller.signal.aborted) loading = false;
			});

		return () => controller.abort();
	});

	// Paint the print-thermal spectrogram matrix onto a crisp offscreen ImageData -> DPR canvas.
	$effect(() => {
		const el = canvas;
		const spec = decoded;
		if (!el || !spec) return;

		const ctx = el.getContext('2d');
		if (!ctx) return;

		const lut = getPrintThermalLut();
		const offscreen = document.createElement('canvas');
		offscreen.width = spec.width;
		offscreen.height = spec.height;
		const offCtx = offscreen.getContext('2d');
		if (!offCtx) return;

		const img = offCtx.createImageData(spec.width, spec.height);
		const dst = img.data;
		// Row 0 in payload is 0 Hz (bottom of image); flip vertically for canvas Y=0 at Nyquist.
		for (let row = 0; row < spec.height; row++) {
			const srcRowOffset = row * spec.width;
			const dstRowOffset = (spec.height - 1 - row) * spec.width * 4;
			for (let col = 0; col < spec.width; col++) {
				const byte = spec.pixels[srcRowOffset + col] ?? 0;
				const lutOff = byte * 4;
				const dstOff = dstRowOffset + col * 4;
				dst[dstOff] = lut[lutOff];
				dst[dstOff + 1] = lut[lutOff + 1];
				dst[dstOff + 2] = lut[lutOff + 2];
				dst[dstOff + 3] = 255;
			}
		}
		offCtx.putImageData(img, 0, 0);

		const paint = () => {
			const dpr = Math.min(window.devicePixelRatio || 1, 2);
			const w = Math.max(1, Math.floor(el.clientWidth));
			const h = Math.max(1, Math.floor(el.clientHeight));
			el.width = Math.max(1, Math.floor(w * dpr));
			el.height = Math.max(1, Math.floor(h * dpr));
			ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
			ctx.imageSmoothingEnabled = true;
			ctx.drawImage(offscreen, 0, 0, w, h);
		};

		paint();
		const ro = new ResizeObserver(paint);
		ro.observe(el);
		return () => ro.disconnect();
	});

	function updatePointer(clientX: number, clientY: number, el: HTMLElement): void {
		const rect = el.getBoundingClientRect();
		if (rect.width <= 0 || rect.height <= 0) return;
		cursorU = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
		cursorV = Math.max(0, Math.min(1, (clientY - rect.top) / rect.height));
	}

	function handlePointerMove(e: PointerEvent): void {
		updatePointer(e.clientX, e.clientY, e.currentTarget as HTMLElement);
	}

	function handlePointerDown(e: PointerEvent): void {
		updatePointer(e.clientX, e.clientY, e.currentTarget as HTMLElement);
	}

	function handlePointerLeave(e: PointerEvent): void {
		// Keep the crosshair visible after a touch tap so phone users can read the values.
		if (e.pointerType === 'touch') return;
		cursorU = null;
		cursorV = null;
	}

	function retry(): void {
		fetchNonce += 1;
	}

	const durationSec = $derived(decoded ? decoded.durationMs / 1000 : 0);
</script>

<SideDrawer bind:open label="Spectrum inspector" closeLabel="Close spectrum inspector" {onclose}>
	<div
		class="flex h-full flex-col gap-4 overflow-y-auto p-4 sm:p-5"
		data-testid="spectrogram-drawer"
	>
		<div class="space-y-1 border-b border-line pb-3">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<p class="font-mono text-[0.6875rem] font-semibold tracking-wider text-muted uppercase">
					On-demand realfft spectrogram
				</p>
				{#if decoded?.cutoffHz != null}
					<StatusChip size="xs" tone="warning">
						{(decoded.cutoffHz / 1000).toFixed(1)} kHz shelf
					</StatusChip>
				{:else if decoded}
					<StatusChip size="xs" tone="success">Full band</StatusChip>
				{/if}
			</div>
			<h2 class="font-display text-xl tracking-wide text-title uppercase">{title}</h2>
			{#if subtitle}
				<p class="truncate text-xs text-muted">{subtitle}</p>
			{/if}
			<p class="font-mono text-xs text-muted tabular-nums">{receiptSpecs}</p>
		</div>

		{#if loading}
			<div
				class="flex min-h-56 flex-col items-center justify-center gap-3 rounded-box border border-line bg-base-200 p-6 text-center"
				role="status"
			>
				<LoaderCircle class="motion-keep size-6 animate-spin text-primary" aria-hidden="true" />
				<p class="text-sm font-medium">Decoding time-frequency spectrum...</p>
				<p class="font-mono text-xs text-muted">Computed on demand; zero stored image bloat.</p>
			</div>
		{:else if errorMessage}
			<div
				class="flex min-h-48 flex-col items-center justify-center gap-3 rounded-box border border-warning bg-base-200 p-5 text-center"
				role="alert"
			>
				<AlertTriangle class="size-6 text-warning" aria-hidden="true" />
				<p class="text-sm font-semibold text-base-content">
					{isBusy503 ? 'Analyser busy' : 'Spectrogram unavailable'}
				</p>
				<p class="text-xs text-muted">{errorMessage}</p>
				<Button variant="outline" size="sm" icon={RefreshCw} onclick={retry}>Retry</Button>
			</div>
		{:else if decoded}
			<div class="space-y-2">
				<div
					class="flex items-center justify-between gap-2 rounded-field border border-line bg-base-200 px-3 py-2 font-mono text-xs tabular-nums"
				>
					{#if readout}
						<span class="text-base-content" data-testid="spectrogram-readout">
							{formatDurationSec(readout.timeSec, '0:00')}
							<span aria-hidden="true">&nbsp;·&nbsp;</span>
							{(readout.freqHz / 1000).toFixed(2)} kHz
							<span aria-hidden="true">&nbsp;·&nbsp;</span>
							{readout.db.toFixed(1)} dBFS
						</span>
					{:else}
						<span class="text-muted">
							Hover or touch the plot to read time, frequency, and level
						</span>
					{/if}
					<Activity class="size-3.5 shrink-0 text-muted" aria-hidden="true" />
				</div>

				<div class="dn-spek-frame">
					<div class="dn-spek-yaxis" aria-hidden="true">
						{#each freqTicks as tick (tick.hz)}
							<span class="dn-spek-ytick" style:bottom="{tick.ratio * 100}%">{tick.label}</span>
						{/each}
					</div>

					<div
						class="dn-spek-plot"
						role="img"
						aria-label="Time-frequency spectrogram up to {(effectiveNyquist / 1000).toFixed(1)} kHz"
						onpointermove={handlePointerMove}
						onpointerdown={handlePointerDown}
						onpointerleave={handlePointerLeave}
					>
						<canvas bind:this={canvas} class="block h-full w-full" data-testid="spectrogram-canvas"
						></canvas>

						{#if cutoffRatio != null && decoded.cutoffHz != null}
							<div
								class="dn-spek-cutoff"
								style:bottom="{cutoffRatio * 100}%"
								data-testid="spectrogram-cutoff-line"
							>
								<span class="dn-spek-cutoff-tag">
									Cutoff {(decoded.cutoffHz / 1000).toFixed(1)} kHz
								</span>
							</div>
						{/if}

						{#if cursorU != null && cursorV != null}
							<div class="dn-spek-cross-x" style:left="{cursorU * 100}%"></div>
							<div class="dn-spek-cross-y" style:top="{cursorV * 100}%"></div>
						{/if}
					</div>
				</div>

				<div
					class="dn-spek-xaxis font-mono text-[0.6875rem] text-muted tabular-nums"
					aria-hidden="true"
				>
					<span>0:00</span>
					<span>{formatDurationSec(durationSec / 2, '0:00')}</span>
					<span>{formatDurationSec(durationSec, '0:00')}</span>
				</div>

				<div
					class="flex items-center justify-between gap-2 pt-1 font-mono text-[0.6875rem] text-muted tabular-nums"
				>
					<span>{decoded.minDb.toFixed(0)} dBFS</span>
					<div class="dn-spek-scale" aria-hidden="true"></div>
					<span>{decoded.maxDb.toFixed(0)} dBFS</span>
				</div>

				<p class="text-xs text-muted">
					Linear frequency axis from 0 Hz to Nyquist. A flat horizontal shelf at 16 kHz or 19 kHz
					across loud sections points to a lossy transcode; natural acoustic rolloff slopes
					gradually.
				</p>
			</div>
		{/if}
	</div>
</SideDrawer>

<style>
	.dn-spek-frame {
		display: grid;
		grid-template-columns: 2.5rem minmax(0, 1fr);
		gap: 0.375rem;
		align-items: stretch;
	}

	.dn-spek-yaxis {
		position: relative;
		height: 15rem;
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}

	.dn-spek-ytick {
		position: absolute;
		right: 0;
		transform: translateY(50%);
		line-height: 1;
		white-space: nowrap;
	}

	.dn-spek-plot {
		position: relative;
		height: 15rem;
		border: 1px solid var(--dn-edge);
		border-radius: var(--radius-field);
		background: var(--color-base-100);
		overflow: hidden;
		cursor: crosshair;
		touch-action: none;
	}

	.dn-spek-cutoff {
		position: absolute;
		left: 0;
		right: 0;
		border-top: 1.5px dashed var(--color-warning);
		pointer-events: none;
	}

	.dn-spek-cutoff-tag {
		position: absolute;
		right: 0.375rem;
		bottom: 0.25rem;
		padding: 0.0625rem 0.3125rem;
		border-radius: 0.25rem;
		border: 1px solid var(--color-warning);
		background: var(--color-base-100);
		color: var(--color-warning);
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 600;
		letter-spacing: 0.04em;
		text-transform: uppercase;
		white-space: nowrap;
	}

	.dn-spek-cross-x {
		position: absolute;
		top: 0;
		bottom: 0;
		width: 1px;
		background: var(--color-base-content);
		opacity: 0.7;
		pointer-events: none;
	}

	.dn-spek-cross-y {
		position: absolute;
		left: 0;
		right: 0;
		height: 1px;
		background: var(--color-base-content);
		opacity: 0.7;
		pointer-events: none;
	}

	.dn-spek-xaxis {
		display: flex;
		justify-content: space-between;
		padding-left: 2.875rem;
	}

	.dn-spek-scale {
		flex: 1;
		height: 0.5rem;
		border: 1px solid var(--dn-line);
		border-radius: 0.1875rem;
		background: linear-gradient(
			to right,
			var(--color-base-100) 0%,
			var(--color-base-300) 28%,
			var(--dn-edge) 55%,
			var(--color-warning) 80%,
			var(--dn-paper) 100%
		);
	}
</style>
