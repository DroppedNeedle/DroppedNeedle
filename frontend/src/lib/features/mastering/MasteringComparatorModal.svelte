<!--
	Loudness-Matched, Time-Synced A/B (& 5-Trial Blind ABX) Mastering Comparator.
	Lazy-loaded sheet Modal reachable from Held upgrades, Duplicate Albums, and
	Track Copies. Uses Web Audio (`AudioContext` + decoded `AudioBuffer`s, zero
	`AudioWorklet`, zero `blob:` URLs) for sample-accurate 15 ms crossfade A/B
	switching, automatic LUFS level matching, dual-envelope waveforms, spec
	receipt comparison, and a 5-trial blind ABX test that prints a paper verdict
	slip.
-->
<script lang="ts">
	import { onDestroy } from 'svelte';
	import { Check, Ear, LoaderCircle, Pause, Play, RotateCcw, Scale, Shuffle } from 'lucide-svelte';

	import { v3 } from '$lib/api/v3/endpoint';
	import { audioFocus } from '$lib/features/player/state/audioFocus.svelte';
	import { streamUrlFor } from '$lib/features/player/playback/streamUrl';
	import { fetchRawAudioBytes } from './queries/masteringQueries';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import SegmentedChoice from '$lib/ui/SegmentedChoice.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { formatDurationSec, formatSampleRate } from '$lib/utils/formatting';

	import {
		computeLevelMatchGains,
		formatAbxVerdict,
		generateAbxTrials,
		type AbxSide,
		type AbxTrial
	} from './abxMath';
	import { drSemanticTone } from './drLog';

	export type ComparatorAudioSource =
		| { readonly kind: 'track'; readonly trackId: string }
		| { readonly kind: 'held'; readonly fileId: number };

	export interface ComparatorTrack {
		readonly label: string;
		readonly title: string;
		readonly subtitle?: string | null;
		readonly source: ComparatorAudioSource;
		readonly format?: string | null;
		readonly bitDepth?: number | null;
		readonly sampleRate?: number | null;
		readonly bitRate?: number | null;
		readonly drScore?: number | null;
		readonly lraLu?: number | null;
		readonly integratedLufs?: number | null;
		readonly truePeakDbtp?: number | null;
		readonly plrDb?: number | null;
		readonly integrityLabel?: string | null;
		readonly waveformPeaks?: readonly number[] | null;
		readonly waveformRms?: readonly number[] | null;
	}

	export interface ComparatorPair {
		readonly id: string;
		readonly label: string;
		readonly sideA: ComparatorTrack;
		readonly sideB: ComparatorTrack;
	}

	interface Props {
		open: boolean;
		sideA: ComparatorTrack;
		sideB: ComparatorTrack;
		/** Optional track pair list (e.g. when comparing two duplicate albums). */
		pairs?: readonly ComparatorPair[];
		/** Optional verdict action callback (e.g. "Keep A" vs "Use B"). */
		chooseALabel?: string;
		chooseBLabel?: string;
		onchoose?: (winner: AbxSide) => void;
		onclose: () => void;
	}

	let {
		open = $bindable(false),
		sideA,
		sideB,
		pairs = [],
		chooseALabel,
		chooseBLabel,
		onchoose,
		onclose
	}: Props = $props();

	const CROSSFADE_S = 0.015;
	const WF_BINS = 80;
	const FOCUS_ID = 'mastering-comparator';

	let selectedPairId = $state('');
	const activePair = $derived.by(() => {
		if (pairs.length === 0) return { sideA, sideB };
		const found = pairs.find((p) => p.id === selectedPairId) ?? pairs[0];
		return { sideA: found.sideA, sideB: found.sideB };
	});
	const trackA = $derived(activePair.sideA);
	const trackB = $derived(activePair.sideB);

	let mode = $state<'ab' | 'abx'>('ab');
	let listeningTarget = $state<'A' | 'B' | 'X'>('A');
	let matchLoudness = $state(true);

	// 5-trial blind ABX state
	let trials = $state<AbxTrial[]>(generateAbxTrials(5));
	let trialIndex = $state(0);
	const abxComplete = $derived(trials.every((t) => t.guess !== null));
	const abxCorrect = $derived(trials.filter((t) => t.guess === t.hidden).length);
	const abxVerdict = $derived(formatAbxVerdict(abxCorrect, trials.length));

	// Decoded audio & playback state
	let loadingAudio = $state(false);
	let audioError = $state<string | null>(null);
	let playing = $state(false);
	let currentTime = $state(0);
	let duration = $state(0);
	let computedLufsA = $state<number | null>(null);
	let computedLufsB = $state<number | null>(null);
	let waveA = $state.raw<{ peaks: number[]; rms: number[] } | null>(null);
	let waveB = $state.raw<{ peaks: number[]; rms: number[] } | null>(null);

	let audioCtx: AudioContext | null = null;
	let bufferA: AudioBuffer | null = null;
	let bufferB: AudioBuffer | null = null;
	let sourceA: AudioBufferSourceNode | null = null;
	let sourceB: AudioBufferSourceNode | null = null;
	let gainA: GainNode | null = null;
	let gainB: GainNode | null = null;
	let playStartCtxTime = 0;
	let playStartOffset = 0;
	let rafId = 0;

	const effectiveLufsA = $derived(trackA.integratedLufs ?? computedLufsA);
	const effectiveLufsB = $derived(trackB.integratedLufs ?? computedLufsB);
	const levelMatch = $derived(computeLevelMatchGains(effectiveLufsA, effectiveLufsB));

	const activePhysicalSide = $derived<AbxSide>(
		mode === 'abx' && listeningTarget === 'X'
			? (trials[trialIndex]?.hidden ?? 'A')
			: listeningTarget === 'B'
				? 'B'
				: 'A'
	);

	function apiPathFor(source: ComparatorAudioSource): string {
		if (source.kind === 'held') {
			return v3('/api/v3/held/files/{file_id}/audio', { path: { file_id: source.fileId } });
		}
		return streamUrlFor({ sourceType: 'local', trackSourceId: source.trackId });
	}

	function computeEnvelopeAndRms(buf: AudioBuffer): {
		peaks: number[];
		rms: number[];
		approxLufs: number;
	} {
		const ch0 = buf.getChannelData(0);
		const ch1 = buf.numberOfChannels > 1 ? buf.getChannelData(1) : ch0;
		const len = ch0.length;
		if (len === 0) {
			return {
				peaks: new Array<number>(WF_BINS).fill(0),
				rms: new Array<number>(WF_BINS).fill(0),
				approxLufs: -18
			};
		}
		const binSize = Math.max(1, Math.floor(len / WF_BINS));
		const peaks = new Array<number>(WF_BINS).fill(0);
		const rms = new Array<number>(WF_BINS).fill(0);
		let totalSq = 0;
		const stride = Math.max(1, Math.floor(binSize / 512));
		let totalSamples = 0;

		for (let b = 0; b < WF_BINS; b++) {
			const start = b * binSize;
			const end = b === WF_BINS - 1 ? len : Math.min(len, start + binSize);
			let maxAbs = 0;
			let sumSq = 0;
			let count = 0;
			for (let i = start; i < end; i += stride) {
				const s = 0.5 * (ch0[i] + ch1[i]);
				const abs = Math.max(Math.abs(ch0[i]), Math.abs(ch1[i]));
				if (abs > maxAbs) maxAbs = abs;
				sumSq += s * s;
				totalSq += s * s;
				count++;
				totalSamples++;
			}
			peaks[b] = Math.min(255, Math.round(maxAbs * 255));
			const r = count > 0 ? Math.sqrt(sumSq / count) : 0;
			rms[b] = Math.min(255, Math.round(r * 255));
		}

		const overallRms = totalSamples > 0 ? Math.sqrt(totalSq / totalSamples) : 0;
		const approxLufs =
			overallRms > 1e-5 ? Math.max(-45, Math.min(0, 20 * Math.log10(overallRms) - 0.691)) : -45;
		return { peaks, rms, approxLufs };
	}

	function stopSources(): void {
		if (rafId) {
			cancelAnimationFrame(rafId);
			rafId = 0;
		}
		if (sourceA) {
			sourceA.onended = null;
			try {
				sourceA.stop();
			} catch {
				// already stopped
			}
			sourceA.disconnect();
			sourceA = null;
		}
		if (sourceB) {
			sourceB.onended = null;
			try {
				sourceB.stop();
			} catch {
				// already stopped
			}
			sourceB.disconnect();
			sourceB = null;
		}
		playing = false;
	}

	function applyGains(immediate = false): void {
		if (!audioCtx || !gainA || !gainB) return;
		const now = audioCtx.currentTime;
		const scaleA = matchLoudness ? levelMatch.gainA : 1;
		const scaleB = matchLoudness ? levelMatch.gainB : 1;
		const targetA = activePhysicalSide === 'A' ? scaleA : 0;
		const targetB = activePhysicalSide === 'B' ? scaleB : 0;

		gainA.gain.cancelScheduledValues(now);
		gainB.gain.cancelScheduledValues(now);
		if (immediate) {
			gainA.gain.setValueAtTime(targetA, now);
			gainB.gain.setValueAtTime(targetB, now);
		} else {
			gainA.gain.setValueAtTime(gainA.gain.value, now);
			gainB.gain.setValueAtTime(gainB.gain.value, now);
			gainA.gain.linearRampToValueAtTime(targetA, now + CROSSFADE_S);
			gainB.gain.linearRampToValueAtTime(targetB, now + CROSSFADE_S);
		}
	}

	function startPlaybackAt(offsetSec: number): void {
		if (!audioCtx || !bufferA || !bufferB || !gainA || !gainB) return;
		stopSources();
		if (audioCtx.state === 'suspended') {
			void audioCtx.resume();
		}
		const safeOffset = Math.max(0, Math.min(Math.max(0, duration - 0.05), offsetSec));
		const sA = audioCtx.createBufferSource();
		const sB = audioCtx.createBufferSource();
		sA.buffer = bufferA;
		sB.buffer = bufferB;
		sA.connect(gainA);
		sB.connect(gainB);

		applyGains(true);
		const when = audioCtx.currentTime + 0.01;
		sA.start(when, safeOffset);
		sB.start(when, safeOffset);
		sourceA = sA;
		sourceB = sB;
		playStartCtxTime = when;
		playStartOffset = safeOffset;
		currentTime = safeOffset;
		playing = true;

		audioFocus.claim(FOCUS_ID, pausePlayback);

		const handleEnded = () => {
			if (sourceA === sA || sourceB === sB) {
				stopSources();
				currentTime = 0;
			}
		};
		sA.onended = handleEnded;
		sB.onended = handleEnded;

		const tick = () => {
			if (!playing || !audioCtx) return;
			const elapsed = Math.max(0, audioCtx.currentTime - playStartCtxTime);
			currentTime = Math.min(duration, playStartOffset + elapsed);
			if (currentTime >= duration) {
				stopSources();
				return;
			}
			rafId = requestAnimationFrame(tick);
		};
		rafId = requestAnimationFrame(tick);
	}

	function pausePlayback(): void {
		if (playing && audioCtx) {
			const elapsed = Math.max(0, audioCtx.currentTime - playStartCtxTime);
			currentTime = Math.min(duration, playStartOffset + elapsed);
		}
		stopSources();
		audioFocus.release(FOCUS_ID);
	}

	function togglePlay(): void {
		if (playing) {
			pausePlayback();
		} else {
			startPlaybackAt(currentTime >= duration - 0.1 ? 0 : currentTime);
		}
	}

	function handleScrub(e: Event): void {
		const next = Number((e.currentTarget as HTMLInputElement).value);
		if (!Number.isFinite(next)) return;
		currentTime = next;
		if (playing) {
			startPlaybackAt(next);
		}
	}

	function selectListening(target: 'A' | 'B' | 'X'): void {
		listeningTarget = target;
		if (!playing && bufferA && bufferB) {
			startPlaybackAt(currentTime);
		}
	}

	function submitAbxGuess(guess: AbxSide): void {
		if (abxComplete) return;
		trials = trials.map((t, i) => (i === trialIndex ? { ...t, guess } : t));
		if (trialIndex + 1 < trials.length) {
			trialIndex += 1;
			listeningTarget = 'X';
		} else {
			pausePlayback();
		}
	}

	function resetAbx(): void {
		trials = generateAbxTrials(5);
		trialIndex = 0;
		listeningTarget = 'X';
	}

	function teardownAudio(): void {
		stopSources();
		audioFocus.release(FOCUS_ID);
		gainA?.disconnect();
		gainB?.disconnect();
		gainA = null;
		gainB = null;
		bufferA = null;
		bufferB = null;
		if (audioCtx && audioCtx.state !== 'closed') {
			void audioCtx.close();
		}
		audioCtx = null;
	}

	// Crossfade smoothly whenever active side or loudness match toggle changes.
	$effect(() => {
		void activePhysicalSide;
		void matchLoudness;
		void levelMatch;
		if (playing) applyGains(false);
	});

	// Load and decode both audio buffers whenever open or active pair changes.
	$effect(() => {
		if (!open) {
			teardownAudio();
			return;
		}
		const srcA = trackA.source;
		const srcB = trackB.source;
		const controller = new AbortController();

		teardownAudio();
		loadingAudio = true;
		audioError = null;
		currentTime = 0;
		duration = 0;
		computedLufsA = null;
		computedLufsB = null;
		waveA =
			trackA.waveformPeaks && trackA.waveformPeaks.length > 0
				? {
						peaks: [...trackA.waveformPeaks],
						rms:
							trackA.waveformRms && trackA.waveformRms.length === trackA.waveformPeaks.length
								? [...trackA.waveformRms]
								: trackA.waveformPeaks.map((v) => Math.round(v * 0.55))
					}
				: null;
		waveB =
			trackB.waveformPeaks && trackB.waveformPeaks.length > 0
				? {
						peaks: [...trackB.waveformPeaks],
						rms:
							trackB.waveformRms && trackB.waveformRms.length === trackB.waveformPeaks.length
								? [...trackB.waveformRms]
								: trackB.waveformPeaks.map((v) => Math.round(v * 0.55))
					}
				: null;

		void (async () => {
			try {
				const [arrA, arrB] = await Promise.all([
					fetchRawAudioBytes(apiPathFor(srcA), controller.signal),
					fetchRawAudioBytes(apiPathFor(srcB), controller.signal)
				]);
				if (controller.signal.aborted) return;

				const ctx = new AudioContext();
				audioCtx = ctx;
				const gA = ctx.createGain();
				const gB = ctx.createGain();
				gA.connect(ctx.destination);
				gB.connect(ctx.destination);
				gainA = gA;
				gainB = gB;

				const [decA, decB] = await Promise.all([
					ctx.decodeAudioData(arrA),
					ctx.decodeAudioData(arrB)
				]);
				if (controller.signal.aborted) {
					teardownAudio();
					return;
				}
				bufferA = decA;
				bufferB = decB;
				duration = Math.min(decA.duration, decB.duration);

				const envA = computeEnvelopeAndRms(decA);
				const envB = computeEnvelopeAndRms(decB);
				if (!waveA) waveA = { peaks: envA.peaks, rms: envA.rms };
				if (!waveB) waveB = { peaks: envB.peaks, rms: envB.rms };
				computedLufsA = envA.approxLufs;
				computedLufsB = envB.approxLufs;
			} catch (err: unknown) {
				if (controller.signal.aborted) return;
				audioError =
					err instanceof Error && err.message
						? err.message
						: 'Could not decode both audio files in this browser.';
			} finally {
				if (!controller.signal.aborted) loadingAudio = false;
			}
		})();

		return () => {
			controller.abort();
			teardownAudio();
		};
	});

	onDestroy(() => {
		teardownAudio();
	});

	function handleKeydown(e: KeyboardEvent): void {
		if (!open || loadingAudio || audioError) return;
		const tag = (e.target as HTMLElement | null)?.tagName;
		if (tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') return;
		if (e.key === 'a' || e.key === 'A') {
			e.preventDefault();
			selectListening('A');
		} else if (e.key === 'b' || e.key === 'B') {
			e.preventDefault();
			selectListening('B');
		} else if (mode === 'abx' && (e.key === 'x' || e.key === 'X')) {
			e.preventDefault();
			selectListening('X');
		} else if (e.key === ' ') {
			e.preventDefault();
			togglePlay();
		}
	}

	function formatSpecLine(t: ComparatorTrack, gainDeltaDb: number): string {
		const parts: string[] = [];
		if (t.format) parts.push(t.format.toUpperCase());
		if (t.bitDepth && t.sampleRate) {
			parts.push(`${t.bitDepth}/${formatSampleRate(t.sampleRate).replace(' kHz', '')}`);
		} else if (t.bitRate) {
			parts.push(`${t.bitRate} kbps`);
		}
		const lufs = t === trackA ? effectiveLufsA : effectiveLufsB;
		if (lufs != null) parts.push(`${lufs.toFixed(1)} LUFS`);
		if (t.plrDb != null) parts.push(`PLR ${t.plrDb.toFixed(1)}`);
		if (matchLoudness && levelMatch.matched) {
			parts.push(`Gain ${gainDeltaDb >= 0 ? '+' : ''}${gainDeltaDb.toFixed(1)} dB`);
		}
		return parts.join(' · ');
	}

	const progressRatio = $derived(
		duration > 0 ? Math.max(0, Math.min(1, currentTime / duration)) : 0
	);
	const modeOptions: { value: 'ab' | 'abx'; label: string }[] = [
		{ value: 'ab', label: 'A / B Switch' },
		{ value: 'abx', label: 'Blind ABX (5)' }
	];
	const pairOptions = $derived(pairs.map((p) => ({ value: p.id, label: p.label })));
</script>

<svelte:window onkeydown={handleKeydown} />

<Modal
	bind:open
	size="sheet"
	title="Compare masters (A / B / ABX)"
	icon={Scale}
	closeButton
	onclose={() => {
		teardownAudio();
		onclose();
	}}
>
	<div class="flex flex-col gap-4" data-testid="mastering-comparator">
		<div class="flex flex-wrap items-center justify-between gap-2.5">
			<SegmentedChoice
				label="Comparison mode"
				size="sm"
				options={modeOptions}
				bind:value={
					() => mode,
					(next) => {
						mode = next;
						if (next === 'abx') listeningTarget = 'X';
						else if (listeningTarget === 'X') listeningTarget = 'A';
					}
				}
			/>

			<div class="flex flex-wrap items-center gap-2">
				{#if pairOptions.length > 1}
					<SelectField
						bare
						size="sm"
						label="Track to compare"
						options={pairOptions}
						bind:value={
							() => selectedPairId || pairOptions[0]?.value || '',
							(val) => {
								selectedPairId = val;
							}
						}
					/>
				{/if}
				<Button
					variant="outline"
					active={matchLoudness}
					size="xs"
					icon={Scale}
					aria-pressed={matchLoudness}
					onclick={() => (matchLoudness = !matchLoudness)}
				>
					{matchLoudness ? 'Match loudness: On' : 'Raw gain'}
				</Button>
			</div>
		</div>

		{#if loadingAudio}
			<div
				class="flex min-h-40 flex-col items-center justify-center gap-2 rounded-box border border-line bg-base-200 p-6 text-center"
				role="status"
			>
				<LoaderCircle class="motion-keep size-6 animate-spin text-primary" aria-hidden="true" />
				<p class="text-sm font-medium">Decoding both masters for sample-accurate sync...</p>
			</div>
		{:else if audioError}
			<div
				class="rounded-box border border-warning bg-base-200 p-4 text-sm text-warning"
				role="alert"
			>
				{audioError}
			</div>
		{:else}
			<div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
				<!-- Side A -->
				<div
					class={[
						'rounded-box border bg-base-200 p-3 transition-colors',
						mode === 'ab' && listeningTarget === 'A' ? 'border-primary bg-selected' : 'border-line'
					]}
				>
					<div class="flex flex-wrap items-center justify-between gap-2">
						<p class="truncate text-sm font-semibold">{trackA.label}</p>
						{#if trackA.drScore != null}
							<StatusChip size="xs" tone={drSemanticTone(trackA.drScore)}>
								DR{Math.round(trackA.drScore)}
							</StatusChip>
						{/if}
					</div>
					<p class="mt-0.5 truncate font-mono text-xs text-muted tabular-nums">
						{formatSpecLine(trackA, levelMatch.deltaADb)}
					</p>
					<svg
						viewBox="0 0 320 44"
						preserveAspectRatio="none"
						class="mt-2 block h-11 w-full rounded-field border border-line bg-base-100"
						aria-hidden="true"
					>
						{#if waveA}
							{#each waveA.peaks as pk, i (i)}
								{@const rm = waveA.rms[i] ?? 0}
								{@const hp = Math.max(2, Math.round((pk / 255) * 38))}
								{@const hr = Math.max(1, Math.round((rm / 255) * 38))}
								<rect
									x={i * 4 + 0.5}
									y={(44 - hp) / 2}
									width="2.6"
									height={hp}
									rx="0.5"
									class="dn-ab-peak-a"
								/>
								<rect
									x={i * 4 + 0.5}
									y={(44 - hr) / 2}
									width="2.6"
									height={hr}
									rx="0.5"
									class="dn-ab-rms-a"
								/>
							{/each}
						{/if}
						<line
							x1={progressRatio * 320}
							y1="0"
							x2={progressRatio * 320}
							y2="44"
							stroke-width="1.5"
							class="dn-ab-playhead"
						/>
					</svg>
				</div>

				<!-- Side B -->
				<div
					class={[
						'rounded-box border bg-base-200 p-3 transition-colors',
						mode === 'ab' && listeningTarget === 'B' ? 'border-primary bg-selected' : 'border-line'
					]}
				>
					<div class="flex flex-wrap items-center justify-between gap-2">
						<p class="truncate text-sm font-semibold">{trackB.label}</p>
						{#if trackB.drScore != null}
							<StatusChip size="xs" tone={drSemanticTone(trackB.drScore)}>
								DR{Math.round(trackB.drScore)}
							</StatusChip>
						{/if}
					</div>
					<p class="mt-0.5 truncate font-mono text-xs text-muted tabular-nums">
						{formatSpecLine(trackB, levelMatch.deltaBDb)}
					</p>
					<svg
						viewBox="0 0 320 44"
						preserveAspectRatio="none"
						class="mt-2 block h-11 w-full rounded-field border border-line bg-base-100"
						aria-hidden="true"
					>
						{#if waveB}
							{#each waveB.peaks as pk, i (i)}
								{@const rm = waveB.rms[i] ?? 0}
								{@const hp = Math.max(2, Math.round((pk / 255) * 38))}
								{@const hr = Math.max(1, Math.round((rm / 255) * 38))}
								<rect
									x={i * 4 + 0.5}
									y={(44 - hp) / 2}
									width="2.6"
									height={hp}
									rx="0.5"
									class="dn-ab-peak-b"
								/>
								<rect
									x={i * 4 + 0.5}
									y={(44 - hr) / 2}
									width="2.6"
									height={hr}
									rx="0.5"
									class="dn-ab-rms-b"
								/>
							{/each}
						{/if}
						<line
							x1={progressRatio * 320}
							y1="0"
							x2={progressRatio * 320}
							y2="44"
							stroke-width="1.5"
							class="dn-ab-playhead"
						/>
					</svg>
				</div>
			</div>

			<!-- Transport & Instant Switch Controls -->
			<div class="space-y-3 rounded-box border border-line bg-base-200 p-3">
				<div class="flex items-center gap-2.5">
					<Button variant="primary" size="sm" icon={playing ? Pause : Play} onclick={togglePlay}>
						{playing ? 'Pause' : 'Play'}
					</Button>
					<input
						type="range"
						class="dn-range dn-range-seek min-w-0 flex-1"
						style:--fill="{progressRatio * 100}%"
						min="0"
						max={duration || 1}
						step="0.05"
						value={currentTime}
						aria-label="Compare scrubber"
						oninput={handleScrub}
					/>
					<span class="shrink-0 font-mono text-xs text-muted tabular-nums">
						{formatDurationSec(currentTime, '0:00')} / {formatDurationSec(duration, '0:00')}
					</span>
				</div>

				<div class="flex flex-wrap items-center justify-between gap-2">
					<div class="flex flex-wrap items-center gap-2">
						<Button
							variant="outline"
							active={listeningTarget === 'A'}
							size="sm"
							aria-pressed={listeningTarget === 'A'}
							onclick={() => selectListening('A')}
						>
							Listen A
						</Button>
						<Button
							variant="outline"
							active={listeningTarget === 'B'}
							size="sm"
							aria-pressed={listeningTarget === 'B'}
							onclick={() => selectListening('B')}
						>
							Listen B
						</Button>
						{#if mode === 'abx'}
							<Button
								variant="outline"
								active={listeningTarget === 'X'}
								size="sm"
								icon={Shuffle}
								aria-pressed={listeningTarget === 'X'}
								onclick={() => selectListening('X')}
							>
								Listen X (Blind)
							</Button>
						{/if}
					</div>
					<span class="font-mono text-xs text-muted">
						Keys: Space play/pause · A / B{mode === 'abx' ? ' / X' : ''} instant 15 ms crossfade
					</span>
				</div>
			</div>

			{#if mode === 'abx'}
				{#if !abxComplete}
					<div
						class="space-y-3 rounded-box border border-edge bg-base-200 p-3.5"
						data-testid="abx-trial-panel"
					>
						<div class="flex flex-wrap items-center justify-between gap-2">
							<p class="flex items-center gap-1.5 text-sm font-semibold">
								<Ear class="size-4 text-primary" aria-hidden="true" />
								Trial {trialIndex + 1} of {trials.length}
							</p>
							<span class="font-mono text-xs text-muted tabular-nums">
								{trials.filter((t) => t.guess !== null).length} answered
							</span>
						</div>
						<p class="text-xs text-muted">
							Switch freely between A, B, and X. When ready, decide whether X matches A or B.
						</p>
						<div class="flex flex-wrap items-center gap-2">
							<Button variant="outline" size="sm" onclick={() => submitAbxGuess('A')}>
								Identify X as A
							</Button>
							<Button variant="outline" size="sm" onclick={() => submitAbxGuess('B')}>
								Identify X as B
							</Button>
						</div>
					</div>
				{:else}
					<PaperPanel>
						<div class="space-y-3 p-3.5" data-testid="abx-verdict-slip">
							<div
								class="flex flex-wrap items-baseline justify-between gap-2 border-b border-paper-border pb-2"
							>
								<div>
									<p
										class="font-mono text-[0.625rem] font-semibold tracking-wider text-muted uppercase"
									>
										Blind ABX verdict slip
									</p>
									<h3 class="font-display text-lg uppercase">{abxVerdict.headline}</h3>
								</div>
								<StatusChip size="xs" tone={abxVerdict.distinguishable ? 'success' : 'neutral'}>
									{abxCorrect}/{trials.length}
								</StatusChip>
							</div>
							<p class="font-mono text-xs text-muted tabular-nums">{abxVerdict.pLabel}</p>
							<p class="text-xs">{abxVerdict.detail}</p>
							<div class="flex flex-wrap gap-1.5 font-mono text-xs tabular-nums">
								{#each trials as t (t.index)}
									<span class="rounded-field border border-paper-border bg-base-100 px-2 py-0.5">
										#{t.index + 1}: X={t.hidden} · You={t.guess}
										{t.guess === t.hidden ? 'OK' : 'Miss'}
									</span>
								{/each}
							</div>
							<div class="flex flex-wrap items-center gap-2 pt-1">
								<Button variant="paper" size="xs" icon={RotateCcw} onclick={resetAbx}>
									Run 5 new trials
								</Button>
							</div>
						</div>
					</PaperPanel>
				{/if}
			{/if}
		{/if}

		<!-- Mastering spec comparison table -->
		<div class="overflow-x-auto rounded-box border border-line bg-base-200">
			<table class="w-full text-left font-mono text-xs tabular-nums">
				<thead>
					<tr class="border-b border-line text-[0.6875rem] text-muted uppercase">
						<th class="px-3 py-2 font-semibold">Spec</th>
						<th class="px-3 py-2 font-semibold">A: {trackA.label}</th>
						<th class="px-3 py-2 font-semibold">B: {trackB.label}</th>
					</tr>
				</thead>
				<tbody class="divide-y divide-line">
					<tr>
						<td class="px-3 py-1.5 text-muted">Format</td>
						<td class="px-3 py-1.5">
							{trackA.format?.toUpperCase() ?? '-'}
							{#if trackA.bitDepth}{` ${trackA.bitDepth}-bit`}{/if}
							{#if trackA.sampleRate}{` / ${formatSampleRate(trackA.sampleRate)}`}{/if}
						</td>
						<td class="px-3 py-1.5">
							{trackB.format?.toUpperCase() ?? '-'}
							{#if trackB.bitDepth}{` ${trackB.bitDepth}-bit`}{/if}
							{#if trackB.sampleRate}{` / ${formatSampleRate(trackB.sampleRate)}`}{/if}
						</td>
					</tr>
					<tr>
						<td class="px-3 py-1.5 text-muted">Dynamic range</td>
						<td class="px-3 py-1.5">
							{trackA.drScore != null ? `DR${Math.round(trackA.drScore)}` : '-'}
						</td>
						<td class="px-3 py-1.5">
							{trackB.drScore != null ? `DR${Math.round(trackB.drScore)}` : '-'}
						</td>
					</tr>
					<tr>
						<td class="px-3 py-1.5 text-muted">Loudness / LRA</td>
						<td class="px-3 py-1.5">
							{effectiveLufsA != null ? `${effectiveLufsA.toFixed(1)} LUFS` : '-'}
							{#if trackA.lraLu != null}{` · ${trackA.lraLu.toFixed(1)} LU`}{/if}
						</td>
						<td class="px-3 py-1.5">
							{effectiveLufsB != null ? `${effectiveLufsB.toFixed(1)} LUFS` : '-'}
							{#if trackB.lraLu != null}{` · ${trackB.lraLu.toFixed(1)} LU`}{/if}
						</td>
					</tr>
					<tr>
						<td class="px-3 py-1.5 text-muted">True Peak / PLR</td>
						<td class="px-3 py-1.5">
							{trackA.truePeakDbtp != null ? `${trackA.truePeakDbtp.toFixed(1)} dBTP` : '-'}
							{#if trackA.plrDb != null}{` · PLR ${trackA.plrDb.toFixed(1)} dB`}{/if}
						</td>
						<td class="px-3 py-1.5">
							{trackB.truePeakDbtp != null ? `${trackB.truePeakDbtp.toFixed(1)} dBTP` : '-'}
							{#if trackB.plrDb != null}{` · PLR ${trackB.plrDb.toFixed(1)} dB`}{/if}
						</td>
					</tr>
					{#if trackA.integrityLabel || trackB.integrityLabel}
						<tr>
							<td class="px-3 py-1.5 text-muted">Integrity</td>
							<td class="px-3 py-1.5">{trackA.integrityLabel ?? '-'}</td>
							<td class="px-3 py-1.5">{trackB.integrityLabel ?? '-'}</td>
						</tr>
					{/if}
				</tbody>
			</table>
		</div>

		{#if onchoose}
			<div class="flex flex-wrap items-center justify-end gap-2 border-t border-line pt-3">
				<Button
					variant="outline"
					size="sm"
					icon={Check}
					onclick={() => {
						teardownAudio();
						onchoose('A');
					}}
				>
					{chooseALabel ?? 'Keep A'}
				</Button>
				<Button
					variant="outline"
					size="sm"
					icon={Check}
					onclick={() => {
						teardownAudio();
						onchoose('B');
					}}
				>
					{chooseBLabel ?? 'Keep B'}
				</Button>
			</div>
		{/if}
	</div>
</Modal>

<style>
	.dn-ab-peak-a {
		fill: var(--color-success);
		fill-opacity: 0.38;
	}
	.dn-ab-rms-a {
		fill: var(--color-success);
	}
	.dn-ab-peak-b {
		fill: var(--color-info);
		fill-opacity: 0.38;
	}
	.dn-ab-rms-b {
		fill: var(--color-info);
	}
	.dn-ab-playhead {
		stroke: var(--color-base-content);
	}
</style>
