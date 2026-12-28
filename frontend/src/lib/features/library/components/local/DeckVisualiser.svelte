<!--
	Live visualiser for the Listening Room display window. Supports two modes:
	- `spectrum`: 32-bar frequency analyser behind the display text.
	- `vu`: dual-channel stereo VU meter (L/R) using the engine's lazy
	  refcounted stereo tap with dt-normalized 300 ms VU ballistics, 1.2 s peak
	  hold ticks, and dBFS scale.

	Zero idle CPU: never schedules rAF when paused, reduced-motion, hidden tab,
	YouTube embed, or unrouted 30s preview.
-->
<script lang="ts">
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
	import type { DeckVisualiserMode } from './deckVisualiserMode.svelte';

	interface Props {
		reducedMotion?: boolean;
		mode?: DeckVisualiserMode;
	}

	let { reducedMotion = false, mode = 'spectrum' }: Props = $props();

	let canvas = $state<HTMLCanvasElement>();
	let visible = $state(
		typeof document === 'undefined' ? true : document.visibilityState === 'visible'
	);

	$effect(() => {
		if (typeof document === 'undefined') return;
		const onVis = () => {
			visible = document.visibilityState === 'visible';
		};
		document.addEventListener('visibilitychange', onVis);
		return () => document.removeEventListener('visibilitychange', onVis);
	});

	// YouTube plays via an iframe and 30s previews play on the unrouted element;
	// neither reaches AudioEngine, so skip them (and hidden tabs) for 0% idle rAF.
	const reactive = $derived.by(() => {
		const np = playerStore.nowPlaying;
		if (!playerStore.isPlaying || !np || !visible) return false;
		if (np.sourceType === 'youtube' || np.sourceType === 'preview' || np.isPreview) return false;
		return true;
	});

	const BARS = 32;
	const PEAK = 0.85;
	// Only the lower ~70% of bins carry useful energy; top bins sit near zero.
	const USABLE_FRACTION = 0.7;

	const VU_SEGMENTS = 20;
	const VU_FLOOR_DB = -48;
	const VU_TAU_S = 0.3;
	const PEAK_HOLD_S = 1.2;

	// Read from the canvas so a dark display window inside a light page gets dark's colours.
	function cssVar(el: Element, name: string, fallback: string): string {
		const v = getComputedStyle(el).getPropertyValue(name).trim();
		return v || fallback;
	}

	function dbToNorm(db: number): number {
		if (!Number.isFinite(db) || db <= VU_FLOOR_DB) return 0;
		return Math.max(0, Math.min(1, (db - VU_FLOOR_DB) / -VU_FLOOR_DB));
	}

	function drawVuFrame(
		ctx: CanvasRenderingContext2D,
		w: number,
		h: number,
		leftLevel: number,
		rightLevel: number,
		leftPeakHold: number,
		rightPeakHold: number,
		colours: { ok: string; hot: string; clip: string; unlit: string; border: string; label: string }
	): void {
		ctx.clearRect(0, 0, w, h);
		const labelW = 14;
		const scaleH = 11;
		const rowsH = Math.max(18, h - scaleH);
		const rowGap = 4;
		const barH = Math.max(6, Math.floor((rowsH - rowGap) / 2));
		const meterX = labelW;
		const meterW = Math.max(20, w - labelW);
		const segGap = 2;
		const segW = Math.max(2, (meterW - segGap * (VU_SEGMENTS - 1)) / VU_SEGMENTS);

		const rows: [string, number, number][] = [
			['L', leftLevel, leftPeakHold],
			['R', rightLevel, rightPeakHold]
		];

		ctx.font = '600 9px "IBM Plex Mono", ui-monospace, monospace';
		ctx.textBaseline = 'middle';

		for (let r = 0; r < rows.length; r++) {
			const [ch, lvl, hold] = rows[r];
			const y = r * (barH + rowGap);
			ctx.fillStyle = colours.label;
			ctx.textAlign = 'left';
			ctx.fillText(ch, 0, y + barH / 2 + 0.5);

			const litCount = Math.round(lvl * VU_SEGMENTS);
			const peakIdx = hold > 0.02 ? Math.min(VU_SEGMENTS - 1, Math.floor(hold * VU_SEGMENTS)) : -1;

			for (let i = 0; i < VU_SEGMENTS; i++) {
				const sx = meterX + i * (segW + segGap);
				const isLit = i < litCount || i === peakIdx;
				if (isLit) {
					ctx.fillStyle = i >= 18 ? colours.clip : i >= 14 ? colours.hot : colours.ok;
				} else {
					ctx.fillStyle = colours.unlit;
				}
				ctx.fillRect(sx, y, segW, barH);
				if (!isLit) {
					ctx.strokeStyle = colours.border;
					ctx.lineWidth = 0.5;
					ctx.strokeRect(sx + 0.25, y + 0.25, segW - 0.5, barH - 0.5);
				}
			}
		}

		// Quiet dBFS scale marks along the bottom edge.
		const ticks: [string, number][] = [
			['-36', 0.25],
			['-18', 0.625],
			['-6', 0.875],
			['0', 1]
		];
		ctx.fillStyle = colours.label;
		ctx.font = '400 8px "IBM Plex Mono", ui-monospace, monospace';
		ctx.textBaseline = 'bottom';
		for (const [text, pos] of ticks) {
			ctx.textAlign = pos === 1 ? 'right' : 'center';
			ctx.fillText(text, meterX + meterW * pos, h);
		}
	}

	$effect(() => {
		const el = canvas;
		const active = reactive;
		const reduced = reducedMotion;
		const currentMode = mode;
		if (!el) return;

		const ctx = el.getContext('2d');
		if (!ctx) return;

		const dpr = Math.min(window.devicePixelRatio || 1, 2);
		const colours = {
			accent: cssVar(el, '--color-accent', '#c6f38c'),
			primary: cssVar(el, '--color-primary', '#b8ef64'),
			ok: cssVar(el, '--color-success', '#5fd3a8'),
			hot: cssVar(el, '--color-warning', '#f4bc65'),
			clip: cssVar(el, '--color-error', '#ff837a'),
			unlit: cssVar(el, '--color-base-300', '#192219'),
			border: cssVar(el, '--dn-line', '#4d604d'),
			label: cssVar(el, '--dn-muted', '#bac9b8')
		};

		const paintIdle = () => {
			if (currentMode === 'vu') {
				drawVuFrame(ctx, el.clientWidth, el.clientHeight, 0, 0, 0, 0, colours);
			} else {
				const w = el.clientWidth;
				const h = el.clientHeight;
				ctx.clearRect(0, 0, w, h);
				const slot = w / BARS;
				const barW = slot * 0.5;
				ctx.fillStyle = colours.border;
				for (let i = 0; i < BARS; i++) {
					const x = i * slot + (slot - barW) / 2;
					ctx.fillRect(x, h - 2, barW, 2);
				}
			}
		};

		const resize = () => {
			el.width = Math.max(1, Math.floor(el.clientWidth * dpr));
			el.height = Math.max(1, Math.floor(el.clientHeight * dpr));
			ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
			if (reduced || !active) paintIdle();
		};
		resize();
		const ro = new ResizeObserver(resize);
		ro.observe(el);

		if (reduced || !active) {
			paintIdle();
			return () => ro.disconnect();
		}

		let raf = 0;

		if (currentMode === 'vu') {
			const engine = tryGetAudioEngine();
			const releaseStereo = engine?.acquireStereoMeter() ?? null;
			let vuL = 0;
			let vuR = 0;
			let peakL = 0;
			let peakR = 0;
			let holdTimerL = 0;
			let holdTimerR = 0;
			let last = performance.now();

			const drawVu = (now: number) => {
				raf = requestAnimationFrame(drawVu);
				const dt = Math.min(0.1, Math.max(0.001, (now - last) / 1000));
				last = now;
				const alpha = 1 - Math.exp(-dt / VU_TAU_S);

				const levels = tryGetAudioEngine()?.getStereoLevels() ?? null;
				const targetL = levels ? dbToNorm(levels.leftRmsDb) : 0;
				const targetR = levels ? dbToNorm(levels.rightRmsDb) : 0;
				vuL += (targetL - vuL) * alpha;
				vuR += (targetR - vuR) * alpha;

				const instPeakL =
					levels && levels.leftPeak > 1e-6 ? dbToNorm(20 * Math.log10(levels.leftPeak)) : 0;
				const instPeakR =
					levels && levels.rightPeak > 1e-6 ? dbToNorm(20 * Math.log10(levels.rightPeak)) : 0;

				if (instPeakL >= peakL) {
					peakL = instPeakL;
					holdTimerL = PEAK_HOLD_S;
				} else {
					holdTimerL -= dt;
					if (holdTimerL <= 0) peakL = Math.max(vuL, peakL - dt * 0.8);
				}

				if (instPeakR >= peakR) {
					peakR = instPeakR;
					holdTimerR = PEAK_HOLD_S;
				} else {
					holdTimerR -= dt;
					if (holdTimerR <= 0) peakR = Math.max(vuR, peakR - dt * 0.8);
				}

				drawVuFrame(ctx, el.clientWidth, el.clientHeight, vuL, vuR, peakL, peakR, colours);
			};

			raf = requestAnimationFrame(drawVu);
			return () => {
				cancelAnimationFrame(raf);
				releaseStereo?.();
				ro.disconnect();
				paintIdle();
			};
		}

		const heights = new Float32Array(BARS);
		const drawSpectrum = () => {
			raf = requestAnimationFrame(drawSpectrum);
			const w = el.clientWidth;
			const h = el.clientHeight;
			ctx.clearRect(0, 0, w, h);

			const fft = tryGetAudioEngine()?.getFrequencyData() ?? null;
			const usable = fft ? Math.floor(fft.length * USABLE_FRACTION) : 0;

			const grad = ctx.createLinearGradient(0, h, 0, h * (1 - PEAK));
			grad.addColorStop(0, colours.primary);
			grad.addColorStop(1, colours.accent);
			ctx.fillStyle = grad;

			const slot = w / BARS;
			const barW = slot * 0.5;
			for (let i = 0; i < BARS; i++) {
				const src = usable ? Math.floor((i / BARS) * usable) : 0;
				const target = fft ? (fft[src] / 255) ** 1.5 : 0;
				heights[i] += (target - heights[i]) * 0.2;
				const bh = heights[i] * h * PEAK;
				if (bh < 0.5) continue;
				const x = i * slot + (slot - barW) / 2;
				const r = Math.min(barW / 2, bh);
				ctx.beginPath();
				ctx.roundRect(x, h - bh, barW, bh, [r, r, 0, 0]);
				ctx.fill();
			}
		};
		raf = requestAnimationFrame(drawSpectrum);

		return () => {
			cancelAnimationFrame(raf);
			ro.disconnect();
			paintIdle();
		};
	});
</script>

<canvas
	bind:this={canvas}
	class="deck-meter block h-10 w-full"
	data-visualiser-mode={mode}
	aria-hidden="true"
></canvas>

<style>
	.deck-meter {
		border-radius: 0.25rem;
	}
</style>
