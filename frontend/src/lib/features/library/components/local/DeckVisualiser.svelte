<!--
	Live visualiser for the Listening Room display window. Supports four modes:
	- `spectrum`: 32-bar frequency analyser with dt-normalized decay & cached gradient.
	- `vu`: dual-channel stereo LED VU meter (L/R) with true -1..0 dBFS clip latch
	  and dt-normalized 300 ms VU ballistics.
	- `analog_vu`: cream-paper analog twin-needle VU dials (-20..+3 dB red zone,
	  damped ballistic L/R needles, zero neon glow).
	- `phase`: stereo Lissajous goniometer phase scope + -1..+1 correlation meter.

	Zero idle CPU: pauses rAF automatically when paused, reduced-motion,
	offscreen (`IntersectionObserver`), hidden tab, YouTube embed, or 30s preview.
	Reacts live to engine attachment (`playbackTelemetry.engineGeneration`) and
	theme switches (`themeStore.current`).
-->
<script lang="ts">
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { playbackTelemetry } from '$lib/features/player/state/playbackTelemetry.svelte';
	import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
	import { themeStore } from '$lib/stores/theme.svelte';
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
	let inViewport = $state(true);

	$effect(() => {
		if (typeof document === 'undefined') return;
		const onVis = () => {
			visible = document.visibilityState === 'visible';
		};
		document.addEventListener('visibilitychange', onVis);
		return () => document.removeEventListener('visibilitychange', onVis);
	});

	$effect(() => {
		const el = canvas;
		if (!el || typeof IntersectionObserver === 'undefined') return;
		const io = new IntersectionObserver(
			(entries) => {
				const entry = entries.at(-1);
				if (!entry) return;
				inViewport = entry.isIntersecting;
			},
			{ threshold: 0.01 }
		);
		io.observe(el);
		return () => io.disconnect();
	});

	// YouTube plays via an iframe and 30s previews play on the unrouted element;
	// neither reaches AudioEngine, so skip them (and hidden/offscreen views) for 0% idle rAF.
	const reactive = $derived.by(() => {
		const np = playerStore.nowPlaying;
		if (!playerStore.isPlaying || !np || !visible || !inViewport) return false;
		if (np.sourceType === 'youtube' || np.sourceType === 'preview' || np.isPreview) return false;
		return true;
	});

	const BARS = 32;
	const PEAK = 0.85;
	const USABLE_FRACTION = 0.7;
	const SPECTRUM_TAU_S = 0.08;

	const VU_SEGMENTS = 20;
	const VU_FLOOR_DB = -48;
	const VU_TAU_S = 0.3;
	const PEAK_HOLD_S = 1.2;
	// True digital clip threshold at -1.0 dBFS (~0.89125 linear), NOT -4.8 dBFS!
	const CLIP_PEAK_LINEAR = 0.89125;

	interface Palette {
		accent: string;
		primary: string;
		ok: string;
		hot: string;
		clip: string;
		unlit: string;
		border: string;
		label: string;
		paper: string;
		paperInk: string;
		paperBorder: string;
		paperMuted: string;
		base100: string;
		sound: string;
	}

	function cssVar(el: Element, name: string, fallback: string): string {
		const v = getComputedStyle(el).getPropertyValue(name).trim();
		return v || fallback;
	}

	function readPalette(el: Element): Palette {
		return {
			accent: cssVar(el, '--color-accent', '#c6f38c'),
			primary: cssVar(el, '--color-primary', '#b8ef64'),
			ok: cssVar(el, '--color-success', '#5fd3a8'),
			hot: cssVar(el, '--color-warning', '#f4bc65'),
			clip: cssVar(el, '--color-error', '#ff837a'),
			unlit: cssVar(el, '--color-base-300', '#192219'),
			border: cssVar(el, '--dn-line', '#4d604d'),
			label: cssVar(el, '--dn-muted', '#bac9b8'),
			paper: cssVar(el, '--dn-paper', '#f6f3e8'),
			paperInk: cssVar(el, '--dn-paper-content', '#142016'),
			paperBorder: cssVar(el, '--dn-paper-border', '#c9d1c4'),
			paperMuted: cssVar(el, '--dn-muted', '#3f5649'),
			base100: cssVar(el, '--color-base-100', '#090e0b'),
			sound: cssVar(el, '--dn-sound', '#d7b8f0')
		};
	}

	function dbToNorm(db: number): number {
		if (!Number.isFinite(db) || db <= VU_FLOOR_DB) return 0;
		return Math.max(0, Math.min(1, (db - VU_FLOOR_DB) / -VU_FLOOR_DB));
	}

	// Maps dBFS (-38..0, where 0 VU = -18 dBFS, +3 VU = -15 dBFS -> compressed scale)
	// onto analog VU dial deflection 0..1 (-20 VU to +3 VU).
	function dbToAnalogVu(db: number): number {
		if (!Number.isFinite(db) || db <= -38) return 0;
		// -38 dBFS => -20 VU (0.0); -18 dBFS => 0 VU (0.76); -12 dBFS => +3 VU (1.0)
		const vu = db + 18;
		return Math.max(0, Math.min(1, (vu + 20) / 23));
	}

	function drawVuFrame(
		ctx: CanvasRenderingContext2D,
		w: number,
		h: number,
		leftLevel: number,
		rightLevel: number,
		leftPeakHold: number,
		rightPeakHold: number,
		leftClip: boolean,
		rightClip: boolean,
		colours: Palette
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

		const rows: [string, number, number, boolean][] = [
			['L', leftLevel, leftPeakHold, leftClip],
			['R', rightLevel, rightPeakHold, rightClip]
		];

		ctx.font = '600 9px "IBM Plex Mono", ui-monospace, monospace';
		ctx.textBaseline = 'middle';

		for (let r = 0; r < rows.length; r++) {
			const [ch, lvl, hold, clipped] = rows[r];
			const y = r * (barH + rowGap);
			ctx.fillStyle = colours.label;
			ctx.textAlign = 'left';
			ctx.fillText(ch, 0, y + barH / 2 + 0.5);

			const litCount = Math.round(lvl * (VU_SEGMENTS - 1));
			const peakIdx =
				hold > 0.02 ? Math.min(VU_SEGMENTS - 2, Math.floor(hold * (VU_SEGMENTS - 1))) : -1;

			for (let i = 0; i < VU_SEGMENTS; i++) {
				const sx = meterX + i * (segW + segGap);
				const isClipSeg = i === VU_SEGMENTS - 1;
				const isLit = isClipSeg ? clipped : i < litCount || i === peakIdx;
				if (isLit) {
					// Final segment lights ONLY on true clip (>= -1.0 dBFS).
					ctx.fillStyle = isClipSeg ? colours.clip : i >= 15 ? colours.hot : colours.ok;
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

		const ticks: [string, number][] = [
			['-36', 0.25],
			['-18', 0.625],
			['-6', 0.85],
			['-1', 0.95],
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

	function drawAnalogVuFrame(
		ctx: CanvasRenderingContext2D,
		w: number,
		h: number,
		leftNorm: number,
		rightNorm: number,
		colours: Palette
	): void {
		ctx.clearRect(0, 0, w, h);
		const gap = 6;
		const dialW = Math.max(40, (w - gap) / 2);
		const dialH = Math.max(24, h);
		const dials: [string, number, number][] = [
			['L', 0, leftNorm],
			['R', dialW + gap, rightNorm]
		];

		for (const [label, dx, norm] of dials) {
			// Cream paper face
			ctx.fillStyle = colours.paper;
			ctx.strokeStyle = colours.paperBorder;
			ctx.lineWidth = 1;
			ctx.beginPath();
			ctx.roundRect(dx + 0.5, 0.5, dialW - 1, dialH - 1, 4);
			ctx.fill();
			ctx.stroke();

			const cx = dx + dialW / 2;
			const pivotY = dialH + 4;
			const radius = Math.min(dialW * 0.44, dialH * 0.88);
			const startAngle = Math.PI * 1.18;
			const redStartAngle = Math.PI * 1.66;
			const endAngle = Math.PI * 1.82;

			// -20..0 VU arc (dark ink)
			ctx.beginPath();
			ctx.arc(cx, pivotY, radius, startAngle, redStartAngle);
			ctx.strokeStyle = colours.paperInk;
			ctx.lineWidth = 1.25;
			ctx.stroke();

			// 0..+3 VU red zone arc
			ctx.beginPath();
			ctx.arc(cx, pivotY, radius, redStartAngle, endAngle);
			ctx.strokeStyle = colours.clip;
			ctx.lineWidth = 2;
			ctx.stroke();

			// Labels
			ctx.font = '600 8px "IBM Plex Mono", ui-monospace, monospace';
			ctx.fillStyle = colours.paperInk;
			ctx.textAlign = 'left';
			ctx.textBaseline = 'top';
			ctx.fillText(label, dx + 5, 3);
			ctx.textAlign = 'right';
			ctx.fillStyle = colours.clip;
			ctx.fillText('+3', dx + dialW - 4, 3);

			// Damped ballistic needle
			const clamped = Math.max(0, Math.min(1, norm));
			const angle = startAngle + clamped * (endAngle - startAngle);
			const tipX = cx + Math.cos(angle) * (radius + 2);
			const tipY = pivotY + Math.sin(angle) * (radius + 2);
			ctx.beginPath();
			ctx.moveTo(cx, pivotY - 2);
			ctx.lineTo(tipX, tipY);
			ctx.strokeStyle = colours.paperInk;
			ctx.lineWidth = 1.5;
			ctx.stroke();

			// Pivot cap
			ctx.beginPath();
			ctx.arc(cx, dialH - 1, 3, 0, Math.PI * 2);
			ctx.fillStyle = colours.paperInk;
			ctx.fill();
		}
	}

	function computeStereoCorrelation(left: Float32Array, right: Float32Array): number {
		const n = Math.min(left.length, right.length);
		if (n === 0) return 0;
		let sumLR = 0;
		let sumLL = 0;
		let sumRR = 0;
		for (let i = 0; i < n; i++) {
			const l = left[i];
			const r = right[i];
			sumLR += l * r;
			sumLL += l * l;
			sumRR += r * r;
		}
		const denom = Math.sqrt(sumLL * sumRR);
		if (denom < 1e-10) return 0;
		return Math.max(-1, Math.min(1, sumLR / denom));
	}

	function drawPhaseScopeFrame(
		ctx: CanvasRenderingContext2D,
		w: number,
		h: number,
		left: Float32Array | null,
		right: Float32Array | null,
		correlation: number,
		colours: Palette
	): void {
		ctx.clearRect(0, 0, w, h);
		const corrH = 10;
		const scopeH = Math.max(18, h - corrH - 3);
		const cx = w / 2;
		const cy = scopeH / 2;
		const scaleX = Math.min(w * 0.42, scopeH * 1.4);
		const scaleY = scopeH * 0.44;

		// Oscilloscope frame + mid/side cross axes
		ctx.fillStyle = colours.base100;
		ctx.strokeStyle = colours.border;
		ctx.lineWidth = 1;
		ctx.beginPath();
		ctx.roundRect(0.5, 0.5, w - 1, scopeH - 1, 3);
		ctx.fill();
		ctx.stroke();

		ctx.strokeStyle = colours.border;
		ctx.lineWidth = 0.75;
		ctx.beginPath();
		ctx.moveTo(cx, 2);
		ctx.lineTo(cx, scopeH - 2);
		ctx.moveTo(4, cy);
		ctx.lineTo(w - 4, cy);
		ctx.stroke();

		// Lissajous M/S trace: X = (L - R) * 0.707 (side), Y = (L + R) * 0.707 (mid)
		if (left && right && left.length > 0) {
			ctx.fillStyle = colours.primary;
			const stride = Math.max(1, Math.floor(left.length / 192));
			for (let i = 0; i < left.length; i += stride) {
				const l = left[i];
				const r = right[i];
				const side = (l - r) * 0.7071;
				const mid = (l + r) * 0.7071;
				const px = cx + side * scaleX;
				const py = cy - mid * scaleY;
				if (px >= 2 && px <= w - 2 && py >= 2 && py <= scopeH - 2) {
					ctx.fillRect(px, py, 1.5, 1.5);
				}
			}
		}

		// Correlation bar (-1 .. 0 .. +1)
		const barY = scopeH + 3;
		const labelW = 14;
		const barX = labelW;
		const barW = Math.max(20, w - labelW * 2);
		ctx.fillStyle = colours.unlit;
		ctx.fillRect(barX, barY + 2, barW, 5);
		ctx.strokeStyle = colours.border;
		ctx.lineWidth = 0.5;
		ctx.strokeRect(barX + 0.25, barY + 2.25, barW - 0.5, 4.5);

		const midX = barX + barW / 2;
		const corrNorm = Math.max(-1, Math.min(1, correlation));
		const fillW = (corrNorm * barW) / 2;
		ctx.fillStyle = corrNorm < 0 ? colours.clip : colours.ok;
		if (fillW >= 0) {
			ctx.fillRect(midX, barY + 2, fillW, 5);
		} else {
			ctx.fillRect(midX + fillW, barY + 2, -fillW, 5);
		}

		ctx.font = '600 8px "IBM Plex Mono", ui-monospace, monospace';
		ctx.fillStyle = colours.label;
		ctx.textBaseline = 'middle';
		ctx.textAlign = 'left';
		ctx.fillText('-1', 0, barY + 4.5);
		ctx.textAlign = 'right';
		ctx.fillText('+1', w, barY + 4.5);
	}

	$effect(() => {
		const el = canvas;
		const active = reactive;
		const reduced = reducedMotion;
		const currentMode = mode;
		// Reactive dependencies on theme switches and AudioEngine mount/rebind.
		const _theme = themeStore.resolved;
		const _engineGen = playbackTelemetry.engineGeneration;
		const _ctxState = playbackTelemetry.audioContextState;
		void _theme;
		void _engineGen;
		void _ctxState;
		if (!el) return;

		const ctx = el.getContext('2d');
		if (!ctx) return;

		const dpr = Math.min(window.devicePixelRatio || 1, 2);
		const colours = readPalette(el);
		let spectrumGrad: CanvasGradient | null = null;

		const rebuildGradient = () => {
			const h = el.clientHeight;
			const grad = ctx.createLinearGradient(0, h, 0, h * (1 - PEAK));
			grad.addColorStop(0, colours.primary);
			grad.addColorStop(1, colours.accent);
			spectrumGrad = grad;
		};

		const paintIdle = () => {
			const w = el.clientWidth;
			const h = el.clientHeight;
			if (currentMode === 'vu') {
				drawVuFrame(ctx, w, h, 0, 0, 0, 0, false, false, colours);
			} else if (currentMode === 'analog_vu') {
				drawAnalogVuFrame(ctx, w, h, 0, 0, colours);
			} else if (currentMode === 'phase') {
				drawPhaseScopeFrame(ctx, w, h, null, null, 0, colours);
			} else {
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
			rebuildGradient();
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
		const needsStereo =
			currentMode === 'vu' || currentMode === 'analog_vu' || currentMode === 'phase';

		if (needsStereo) {
			const engine = tryGetAudioEngine();
			const releaseStereo = engine?.acquireStereoMeter() ?? null;
			let vuL = 0;
			let vuR = 0;
			let peakL = 0;
			let peakR = 0;
			let holdTimerL = 0;
			let holdTimerR = 0;
			let clipHoldL = 0;
			let clipHoldR = 0;
			let smoothCorr = 0;
			let last = performance.now();

			const drawStereo = (now: number) => {
				raf = requestAnimationFrame(drawStereo);
				const dt = Math.min(0.1, Math.max(0.001, (now - last) / 1000));
				last = now;
				const alpha = 1 - Math.exp(-dt / VU_TAU_S);
				const liveEngine = tryGetAudioEngine();

				if (currentMode === 'phase') {
					const bufs = liveEngine?.getStereoBuffers() ?? null;
					const corrTarget = bufs ? computeStereoCorrelation(bufs.left, bufs.right) : 0;
					smoothCorr += (corrTarget - smoothCorr) * alpha;
					drawPhaseScopeFrame(
						ctx,
						el.clientWidth,
						el.clientHeight,
						bufs?.left ?? null,
						bufs?.right ?? null,
						smoothCorr,
						colours
					);
					return;
				}

				const levels = liveEngine?.getStereoLevels() ?? null;
				if (currentMode === 'analog_vu') {
					const targetL = levels ? dbToAnalogVu(levels.leftRmsDb) : 0;
					const targetR = levels ? dbToAnalogVu(levels.rightRmsDb) : 0;
					vuL += (targetL - vuL) * alpha;
					vuR += (targetR - vuR) * alpha;
					drawAnalogVuFrame(ctx, el.clientWidth, el.clientHeight, vuL, vuR, colours);
					return;
				}

				const targetL = levels ? dbToNorm(levels.leftRmsDb) : 0;
				const targetR = levels ? dbToNorm(levels.rightRmsDb) : 0;
				vuL += (targetL - vuL) * alpha;
				vuR += (targetR - vuR) * alpha;

				const instPeakL =
					levels && levels.leftPeak > 1e-6 ? dbToNorm(20 * Math.log10(levels.leftPeak)) : 0;
				const instPeakR =
					levels && levels.rightPeak > 1e-6 ? dbToNorm(20 * Math.log10(levels.rightPeak)) : 0;

				if (levels && levels.leftPeak >= CLIP_PEAK_LINEAR) clipHoldL = PEAK_HOLD_S;
				else clipHoldL = Math.max(0, clipHoldL - dt);

				if (levels && levels.rightPeak >= CLIP_PEAK_LINEAR) clipHoldR = PEAK_HOLD_S;
				else clipHoldR = Math.max(0, clipHoldR - dt);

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

				drawVuFrame(
					ctx,
					el.clientWidth,
					el.clientHeight,
					vuL,
					vuR,
					peakL,
					peakR,
					clipHoldL > 0,
					clipHoldR > 0,
					colours
				);
			};

			raf = requestAnimationFrame(drawStereo);
			return () => {
				cancelAnimationFrame(raf);
				releaseStereo?.();
				ro.disconnect();
				paintIdle();
			};
		}

		const heights = new Float32Array(BARS);
		let lastSpec = performance.now();
		const drawSpectrum = (now: number) => {
			raf = requestAnimationFrame(drawSpectrum);
			const dt = Math.min(0.1, Math.max(0.001, (now - lastSpec) / 1000));
			lastSpec = now;
			// dt-normalized smoothing: identical ballistics on 60 Hz, 120 Hz, 144 Hz.
			const alpha = 1 - Math.exp(-dt / SPECTRUM_TAU_S);

			const w = el.clientWidth;
			const h = el.clientHeight;
			ctx.clearRect(0, 0, w, h);

			const fft = tryGetAudioEngine()?.getFrequencyData() ?? null;
			const usable = fft ? Math.floor(fft.length * USABLE_FRACTION) : 0;

			if (!spectrumGrad) rebuildGradient();
			ctx.fillStyle = spectrumGrad ?? colours.primary;

			const slot = w / BARS;
			const barW = slot * 0.5;
			for (let i = 0; i < BARS; i++) {
				const src = usable ? Math.floor((i / BARS) * usable) : 0;
				const target = fft ? (fft[src] / 255) ** 1.5 : 0;
				heights[i] += (target - heights[i]) * alpha;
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
	class="deck-meter block w-full {mode === 'analog_vu' || mode === 'phase' ? 'h-14' : 'h-10'}"
	data-visualiser-mode={mode}
	aria-hidden="true"
></canvas>

<style>
	.deck-meter {
		border-radius: 0.25rem;
	}
</style>
