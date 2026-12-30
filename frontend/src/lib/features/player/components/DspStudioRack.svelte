<!--
	Studio DSP Rack for the Player Sound drawer:
	- Multi-Rig Gear Profiles (save, switch, rename, delete named output rigs)
	- Hold-to-Bypass (A/B DSP) click-free dry/wet audition toggle
	- Live Combined Frequency Response SVG Curve (20 Hz - 20 kHz log axis, +/-12 dB)
	- Harman Warmth (105 Hz) & Air (8 kHz) tilt controls
	- Auto-Headroom calculator + 1-click preamp trim + live hardware Clip LED
-->
<script lang="ts">
	import { Check, Pencil, Plus, ShieldCheck, Trash2, TriangleAlert } from 'lucide-svelte';

	import {
		computePeakBoostDb,
		evaluateChainResponseDb,
		logFrequencyGrid,
		type ParametricBand
	} from '$lib/features/player/dsp/dspMath';
	import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
	import { autoEqStore } from '$lib/features/player/state/autoEq.svelte';
	import { EQ_FREQUENCIES } from '$lib/features/player/state/eqPresets';
	import { eqStore } from '$lib/features/player/state/eq.svelte';
	import { gearProfilesStore } from '$lib/features/player/state/gearProfiles.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Input from '$lib/ui/Input.svelte';

	interface Props {
		bypassed?: boolean;
	}

	let { bypassed = false }: Props = $props();

	const GRID_FREQS = logFrequencyGrid(84, 20, 20000);
	const SVG_W = 360;
	const SVG_H = 88;
	const PAD_L = 28;
	const PAD_R = 8;
	const PAD_T = 8;
	const PAD_B = 18;
	const PLOT_W = SVG_W - PAD_L - PAD_R;
	const PLOT_H = SVG_H - PAD_T - PAD_B;
	const DB_RANGE = 12;

	let saveOpen = $state(false);
	let rigName = $state('');
	let renamingId = $state<string | null>(null);
	let renameDraft = $state('');
	let holdBypassing = $state(false);
	let clipLatched = $state(false);

	const activeAutoEqBands = $derived.by<ParametricBand[]>(() => {
		const out: ParametricBand[] = [];
		if (autoEqStore.active && autoEqStore.profile) {
			for (const b of autoEqStore.profile.filters) out.push(b);
		}
		if (Math.abs(autoEqStore.warmthDb) > 0.05) {
			out.push({ type: 'lowshelf', frequency: 105, gain: autoEqStore.warmthDb, q: 0.71 });
		}
		if (Math.abs(autoEqStore.airDb) > 0.05) {
			out.push({ type: 'highshelf', frequency: 8000, gain: autoEqStore.airDb, q: 0.71 });
		}
		return out;
	});

	const activeEqBands = $derived.by<ParametricBand[]>(() => {
		if (!eqStore.enabled) return [];
		const out: ParametricBand[] = [];
		for (let i = 0; i < EQ_FREQUENCIES.length; i++) {
			const g = eqStore.gains[i] ?? 0;
			if (Math.abs(g) > 0.01) {
				out.push({ type: 'peaking', frequency: EQ_FREQUENCIES[i], gain: g, q: 1.4 });
			}
		}
		return out;
	});

	const allBands = $derived<ParametricBand[]>([...activeAutoEqBands, ...activeEqBands]);
	const activePreampDb = $derived(autoEqStore.effectivePreampDb);

	function dbToY(db: number): number {
		const clamped = Math.max(-DB_RANGE, Math.min(DB_RANGE, db));
		return PAD_T + ((DB_RANGE - clamped) / (2 * DB_RANGE)) * PLOT_H;
	}

	function responseToPath(dbValues: Float32Array): string {
		const n = dbValues.length;
		if (n === 0) return '';
		const cmds: string[] = [];
		for (let i = 0; i < n; i++) {
			const x = PAD_L + (i / (n - 1)) * PLOT_W;
			const y = dbToY(dbValues[i]);
			cmds.push(`${i === 0 ? 'M' : 'L'}${x.toFixed(1)} ${y.toFixed(1)}`);
		}
		return cmds.join(' ');
	}

	const autoEqCurvePath = $derived.by(() => {
		if (!autoEqStore.active || !autoEqStore.profile) return '';
		const sampleRate = tryGetAudioEngine()?.sampleRate ?? 48000;
		const resp = evaluateChainResponseDb(
			autoEqStore.profile.filters,
			autoEqStore.profile.preampDb,
			GRID_FREQS,
			sampleRate
		);
		return responseToPath(resp);
	});

	const combinedCurvePath = $derived.by(() => {
		const sampleRate = tryGetAudioEngine()?.sampleRate ?? 48000;
		// Compute synchronously from exact RBJ biquad math matching Web Audio's
		// BiquadFilterNode / IIRFilterNode targets so dragging sliders or switching
		// rigs/AutoEQ updates the curve every frame without pre-ramp lag.
		const resp = evaluateChainResponseDb(allBands, activePreampDb, GRID_FREQS, sampleRate);
		return responseToPath(resp);
	});

	const peakBoostDb = $derived(computePeakBoostDb(allBands, activePreampDb));
	const rawPeakBoostWithoutPreamp = $derived(computePeakBoostDb(allBands, 0));
	const recommendedPreampDb = $derived(
		rawPeakBoostWithoutPreamp > 0.1
			? Math.max(-24, -Math.ceil(rawPeakBoostWithoutPreamp * 10) / 10)
			: 0
	);
	const needsHeadroom = $derived(peakBoostDb > 0.5);

	// Live hardware Clip LED: leases stereo analyser strictly while mounted & playing.
	$effect(() => {
		if (bypassed || !playerStore.isPlaying) {
			clipLatched = false;
			return;
		}
		const engine = tryGetAudioEngine();
		if (!engine) return;
		const release = engine.acquireStereoMeter();
		let raf = 0;
		let holdUntil = 0;
		const tick = (now: number) => {
			raf = requestAnimationFrame(tick);
			const levels = engine.getStereoLevels();
			if (levels && (levels.leftPeak >= 0.966 || levels.rightPeak >= 0.966)) {
				clipLatched = true;
				holdUntil = now + 1500;
			} else if (clipLatched && now > holdUntil) {
				clipLatched = false;
			}
		};
		raf = requestAnimationFrame(tick);
		return () => {
			cancelAnimationFrame(raf);
			release();
		};
	});

	// Release hold-to-bypass automatically on window blur or component teardown
	// so switching windows or closing the drawer never leaves DSP stuck dry.
	$effect(() => {
		if (typeof window === 'undefined') return;
		const onBlur = () => endHoldBypass();
		window.addEventListener('blur', onBlur);
		return () => {
			window.removeEventListener('blur', onBlur);
			endHoldBypass();
		};
	});

	function startHoldBypass(e: PointerEvent): void {
		if (bypassed || e.button !== 0) return;
		holdBypassing = true;
		gearProfilesStore.setDspBypass(true);
	}

	function endHoldBypass(): void {
		if (!holdBypassing) return;
		holdBypassing = false;
		gearProfilesStore.setDspBypass(false);
	}

	function toggleBypass(e: MouseEvent): void {
		if (bypassed) return;
		// Pointer interactions use press-and-hold; only toggle on keyboard activation
		// (`detail === 0`) so releasing a pointer hold never flips bypass back on.
		if (e.detail !== 0) return;
		gearProfilesStore.setDspBypass(!gearProfilesStore.dspBypassed);
	}

	function applyAutoHeadroom(): void {
		if (autoEqStore.active && autoEqStore.profile) {
			autoEqStore.setHeadroomTrimDb(0);
			autoEqStore.setPreampDb(recommendedPreampDb);
		} else {
			autoEqStore.setHeadroomTrimDb(recommendedPreampDb);
		}
	}

	function resetHeadroomTrim(): void {
		autoEqStore.setHeadroomTrimDb(0);
	}

	function submitNewRig(): void {
		const saved = gearProfilesStore.saveCurrentRig(rigName);
		if (saved) {
			rigName = '';
			saveOpen = false;
		}
	}

	function commitRename(id: string): void {
		if (renameDraft.trim()) {
			gearProfilesStore.renameRig(id, renameDraft);
		}
		renamingId = null;
		renameDraft = '';
	}

	function formatSignedDb(v: number): string {
		return `${v > 0 ? '+' : ''}${v.toFixed(1)} dB`;
	}

	const dspBypassed = $derived(gearProfilesStore.dspBypassed);
</script>

<Card variant="bordered" padding="sm" class="gap-3" data-testid="dsp-studio-rack">
	<!-- Header + Hold-to-Bypass A/B DSP -->
	<div class="flex flex-wrap items-center justify-between gap-2">
		<div class="min-w-0">
			<p class="font-mono text-[0.6875rem] font-semibold tracking-wider text-muted uppercase">
				Gear rigs &amp; live curve
			</p>
		</div>
		<div class="flex items-center gap-2">
			<span
				class="dn-clip-led"
				class:dn-clip-led--hot={clipLatched}
				role="status"
				aria-label={clipLatched ? 'Output clipping detected' : 'Output headroom clean'}
				title={clipLatched ? 'Clip (> -0.3 dBFS)' : 'Headroom clean'}
			>
				<span class="dn-clip-led__dot" aria-hidden="true"></span>
				CLIP
			</span>
			<Button
				variant={dspBypassed ? 'warning' : 'outline'}
				size="xs"
				disabled={bypassed}
				aria-pressed={dspBypassed}
				onpointerdown={startHoldBypass}
				onpointerup={endHoldBypass}
				onpointerleave={endHoldBypass}
				onpointercancel={endHoldBypass}
				onclick={toggleBypass}
			>
				{dspBypassed ? 'DSP Bypassed (Dry)' : 'Hold: Bypass DSP'}
			</Button>
		</div>
	</div>

	<!-- Multi-Rig Gear Profiles -->
	<div class="flex flex-wrap items-center gap-1.5" role="group" aria-label="Saved gear rigs">
		{#each gearProfilesStore.rigs as rig (rig.id)}
			{@const isActive = gearProfilesStore.activeId === rig.id}
			{#if renamingId === rig.id}
				<div class="flex items-center gap-1">
					<Input
						size="sm"
						label="Rename rig"
						class="w-32"
						bind:value={renameDraft}
						onkeydown={(e) => {
							if (e.key === 'Enter') commitRename(rig.id);
							if (e.key === 'Escape') renamingId = null;
						}}
					/>
					<IconButton
						size="xs"
						icon={Check}
						label="Save rig name"
						onclick={() => commitRename(rig.id)}
					/>
				</div>
			{:else}
				<div
					class={[
						'inline-flex items-center rounded-field border',
						isActive ? 'border-primary bg-selected' : 'border-edge bg-base-300'
					]}
				>
					<button
						type="button"
						class="cursor-pointer px-2.5 py-1 font-mono text-xs font-semibold text-base-content focus-visible:outline-2 focus-visible:outline-focus"
						aria-pressed={isActive}
						disabled={bypassed}
						onclick={() => gearProfilesStore.applyRig(rig.id)}
					>
						{rig.name}
					</button>
					<button
						type="button"
						class="cursor-pointer px-1 py-1 text-muted hover:text-base-content focus-visible:outline-2 focus-visible:outline-focus"
						aria-label="Rename {rig.name}"
						onclick={() => {
							renamingId = rig.id;
							renameDraft = rig.name;
						}}
					>
						<Pencil class="size-3" aria-hidden="true" />
					</button>
					<button
						type="button"
						class="cursor-pointer pr-1.5 py-1 text-muted hover:text-error focus-visible:outline-2 focus-visible:outline-focus"
						aria-label="Delete {rig.name}"
						onclick={() => gearProfilesStore.deleteRig(rig.id)}
					>
						<Trash2 class="size-3" aria-hidden="true" />
					</button>
				</div>
			{/if}
		{/each}
		<Button
			variant="ghost"
			size="xs"
			icon={Plus}
			aria-expanded={saveOpen}
			onclick={() => (saveOpen = !saveOpen)}
		>
			Save rig
		</Button>
	</div>

	{#if saveOpen}
		<div class="flex flex-wrap items-center gap-2 rounded-field border border-line bg-base-300 p-2">
			<Input
				size="sm"
				label="Rig name"
				placeholder="e.g. HD 650 Desk, AirPods Commute"
				class="min-w-0 flex-1"
				bind:value={rigName}
				onkeydown={(e) => {
					if (e.key === 'Enter') submitNewRig();
				}}
			/>
			<Button variant="primary" size="xs" disabled={!rigName.trim()} onclick={submitNewRig}>
				Save
			</Button>
		</div>
	{/if}

	<!-- Live Combined Frequency Response SVG -->
	<div class="dn-curve-box">
		<svg
			viewBox="0 0 {SVG_W} {SVG_H}"
			class="block h-22 w-full"
			role="img"
			aria-label="Combined EQ and AutoEQ frequency response curve from 20 Hz to 20 kHz"
			data-testid="dsp-frequency-curve"
		>
			<!-- Horizontal dB grid -->
			{#each [6, 0, -6] as tick (tick)}
				{@const y = dbToY(tick)}
				<line
					x1={PAD_L}
					y1={y}
					x2={SVG_W - PAD_R}
					y2={y}
					class={tick === 0 ? 'dn-curve-zero' : 'dn-curve-grid'}
					stroke-width="1"
					stroke-dasharray={tick === 0 ? '3 3' : '2 3'}
				/>
				<text x={PAD_L - 4} y={y + 3} text-anchor="end" class="dn-curve-text">
					{tick > 0 ? `+${tick}` : tick}
				</text>
			{/each}

			<!-- AutoEQ reference curve (dashed plum) -->
			{#if autoEqCurvePath}
				<path
					d={autoEqCurvePath}
					fill="none"
					stroke-width="1.4"
					stroke-dasharray="3 2"
					class="dn-curve-autoeq"
				/>
			{/if}

			<!-- Combined AutoEQ + Warmth/Air Tilt + 10-band EQ curve -->
			<path
				d={combinedCurvePath}
				fill="none"
				stroke-width="2"
				class={dspBypassed ? 'dn-curve-bypassed' : 'dn-curve-combined'}
			/>

			<!-- Log frequency ticks -->
			<g class="dn-curve-text">
				<text x={PAD_L} y={SVG_H - 3} text-anchor="start">20Hz</text>
				<text x={PAD_L + PLOT_W * 0.333} y={SVG_H - 3} text-anchor="middle">200Hz</text>
				<text x={PAD_L + PLOT_W * 0.667} y={SVG_H - 3} text-anchor="middle">2kHz</text>
				<text x={SVG_W - PAD_R} y={SVG_H - 3} text-anchor="end">20kHz</text>
			</g>
		</svg>
	</div>

	<!-- Harman Warmth / Air Tilt & Auto-Headroom -->
	<div class="grid grid-cols-1 gap-2 sm:grid-cols-3">
		<div
			class="flex flex-col justify-between rounded-field border border-line bg-base-300 px-2.5 py-2"
		>
			<div>
				<div class="flex items-baseline justify-between gap-2 font-mono text-[0.6875rem]">
					<label for="dsp-warmth" class="text-muted uppercase">Warmth</label>
					<span class="whitespace-nowrap font-semibold tabular-nums">
						{formatSignedDb(autoEqStore.warmthDb)}
					</span>
				</div>
				<span class="block font-mono text-[0.625rem] text-muted">105 Hz</span>
			</div>
			<input
				id="dsp-warmth"
				type="range"
				class="dn-range mt-1.5 w-full"
				min="-6"
				max="6"
				step="0.5"
				disabled={bypassed}
				value={autoEqStore.warmthDb}
				aria-label="Warmth low-shelf tilt"
				oninput={(e) => autoEqStore.setTilt(Number(e.currentTarget.value), autoEqStore.airDb)}
			/>
		</div>

		<div
			class="flex flex-col justify-between rounded-field border border-line bg-base-300 px-2.5 py-2"
		>
			<div>
				<div class="flex items-baseline justify-between gap-2 font-mono text-[0.6875rem]">
					<label for="dsp-air" class="text-muted uppercase">Air</label>
					<span class="whitespace-nowrap font-semibold tabular-nums">
						{formatSignedDb(autoEqStore.airDb)}
					</span>
				</div>
				<span class="block font-mono text-[0.625rem] text-muted">8 kHz</span>
			</div>
			<input
				id="dsp-air"
				type="range"
				class="dn-range mt-1.5 w-full"
				min="-6"
				max="6"
				step="0.5"
				disabled={bypassed}
				value={autoEqStore.airDb}
				aria-label="Air high-shelf tilt"
				oninput={(e) => autoEqStore.setTilt(autoEqStore.warmthDb, Number(e.currentTarget.value))}
			/>
		</div>

		<div
			class={[
				'flex flex-col justify-between rounded-field border px-2.5 py-2',
				needsHeadroom ? 'border-warning bg-base-300' : 'border-success bg-base-300'
			]}
		>
			<div class="flex items-center justify-between gap-1 font-mono text-[0.6875rem] uppercase">
				<span class="text-muted">Headroom</span>
				{#if needsHeadroom}
					<TriangleAlert class="size-3.5 text-warning" aria-hidden="true" />
				{:else}
					<ShieldCheck class="size-3.5 text-success" aria-hidden="true" />
				{/if}
			</div>
			<p
				class={[
					'mt-0.5 font-mono text-xs font-semibold tabular-nums',
					needsHeadroom ? 'text-warning' : 'text-success'
				]}
			>
				{needsHeadroom
					? `+${peakBoostDb.toFixed(1)} dB peak`
					: `${activePreampDb.toFixed(1)} dB · Safe`}
			</p>
			{#if needsHeadroom}
				<Button
					variant="outline"
					size="xs"
					class="mt-1 w-full"
					disabled={bypassed}
					onclick={applyAutoHeadroom}
				>
					Trim {recommendedPreampDb.toFixed(1)} dB
				</Button>
			{:else if autoEqStore.hasHeadroomTrim}
				<Button
					variant="ghost"
					size="xs"
					class="mt-1 w-full"
					disabled={bypassed}
					onclick={resetHeadroomTrim}
				>
					Reset trim ({autoEqStore.headroomTrimDb.toFixed(1)} dB)
				</Button>
			{/if}
		</div>
	</div>
</Card>

<style>
	.dn-clip-led {
		display: inline-flex;
		align-items: center;
		gap: 0.25rem;
		padding: 0.125rem 0.4375rem;
		border-radius: 999px;
		border: 1px solid var(--dn-line);
		background: var(--color-base-300);
		font-family: var(--font-mono);
		font-size: 0.625rem;
		font-weight: 600;
		letter-spacing: 0.06em;
		color: var(--dn-muted);
	}
	.dn-clip-led__dot {
		width: 0.4375rem;
		height: 0.4375rem;
		border-radius: 999px;
		background: var(--dn-edge);
	}
	.dn-clip-led--hot {
		border-color: var(--color-error);
		color: var(--color-error);
	}
	.dn-clip-led--hot .dn-clip-led__dot {
		background: var(--color-error);
	}

	.dn-curve-box {
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background: var(--color-base-100);
		padding: 0.25rem;
	}
	.dn-curve-grid {
		stroke: var(--dn-line);
		opacity: 0.45;
	}
	.dn-curve-zero {
		stroke: var(--dn-edge);
	}
	.dn-curve-autoeq {
		stroke: var(--dn-sound);
	}
	.dn-curve-combined {
		stroke: var(--dn-title);
	}
	.dn-curve-bypassed {
		stroke: var(--dn-muted);
		stroke-dasharray: 4 3;
	}
	.dn-curve-text {
		font-family: var(--font-mono);
		font-size: 8px;
		fill: var(--dn-muted);
		font-variant-numeric: tabular-nums;
	}
</style>
