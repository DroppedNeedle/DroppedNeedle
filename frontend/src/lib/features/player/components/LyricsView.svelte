<!--
	The lyrics of the playing track, for the drawer's Lyrics tab, the Listening
	Room theater tab, and the mobile Now Playing sheet.
	- Timed lines follow the song with DAC output-latency auto-compensation plus
	  a per-track +/-50 ms sync nudge control.
	- Honors `end_seconds` to show pulsing instrumental interlude dots during
	  solos/gaps and pre-song lead-ins, and keeps overlapping duet lines active
	  simultaneously without cutting off the first voice.
	- Emoji-safe and RTL-safe word-by-word highlight (never uses
	  `color: transparent; background-clip: text`, uses `dir="auto"` and logical
	  `inset-inline-start` progress sweep).
	- Plain line-synced and unsynced lyrics stay crisp with zero idle timers.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { CircleAlert, LoaderCircle, Minus, Plus } from 'lucide-svelte';
	import { prefersReducedMotion } from 'svelte/motion';
	import { isValidMbid } from '$lib/utils/formatting';
	import { tryGetAudioEngine } from '$lib/features/player/playback/audioElement';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		alignLayerLines,
		evaluateWordCue,
		formatLyricTimestamp,
		layerLabel,
		lyricsLayerChoice,
		nextLayerPreference,
		resolveActiveLayer
	} from '$lib/features/player/state/lyricsLayer.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import type {
		LyricAgent,
		LyricCueLine,
		LyricLayer,
		LyricLine
	} from '$lib/features/player/queries/types';

	interface Props {
		lyricsText: string;
		lines?: LyricLine[];
		agents?: LyricAgent[];
		layers?: LyricLayer[];
		isSynced?: boolean;
		isLoading?: boolean;
		hasError?: boolean;
		currentTime?: number;
		isPlaying?: boolean;
		isSeekable?: boolean;
		onseek?: (seconds: number) => void;
		getPlaybackTime?: () => number;
		/** Identifies the current play; resets scroll & nudge state on track change. */
		trackKey?: string | number;
		trackName?: string;
		artistName?: string;
	}

	let {
		lyricsText,
		lines = [],
		agents = [],
		layers = [],
		isSynced = false,
		isLoading = false,
		hasError = false,
		currentTime = 0,
		isPlaying = false,
		isSeekable = false,
		onseek,
		getPlaybackTime,
		trackKey = undefined,
		trackName = '',
		artistName = ''
	}: Props = $props();

	const INTERLUDE_MIN_GAP_S = 3.5;
	const NUDGE_STEP_MS = 50;
	const NUDGE_LIMIT_MS = 2000;

	let scroller = $state<HTMLDivElement | undefined>();
	let userScrolling = false;
	let scrollTimeout: ReturnType<typeof setTimeout> | undefined;
	let visible = $state(
		typeof document === 'undefined' ? true : document.visibilityState === 'visible'
	);
	let rafRunning = $state(false);
	let sampledTime = $state(0);
	let syncNudgeMs = $state(0);

	const nowPlaying = $derived(playerStore.nowPlaying);
	const reducedMotion = $derived(prefersReducedMotion.current);
	const timedLines = $derived(
		isSynced && lines.length > 0 ? lines.filter((l) => l.start_seconds != null) : []
	);
	const hasWordCues = $derived(timedLines.some((line) => (line.cue_lines?.length ?? 0) > 0));
	const canSeek = $derived(isSeekable && Boolean(onseek));

	// Zero-idle-CPU gate: rAF runs strictly when mounted, word cues exist,
	// audio is playing, and the document tab is visible.
	const shouldTick = $derived(hasWordCues && isPlaying && visible);
	const rawTime = $derived(rafRunning ? sampledTime : currentTime);

	// Compensate for Web Audio DAC output latency (audio is heard slightly after
	// `<audio>.currentTime`) plus the listener's optional per-track +/-50 ms nudge.
	const dacLatencySec = $derived(
		isPlaying ? (tryGetAudioEngine()?.getOutputLatencySeconds() ?? 0) : 0
	);
	const effectiveTime = $derived(Math.max(0, rawTime - dacLatencySec + syncNudgeMs / 1000));

	$effect(() => {
		if (typeof document === 'undefined') return;
		const onVisibility = () => {
			visible = document.visibilityState === 'visible';
		};
		document.addEventListener('visibilitychange', onVisibility);
		return () => document.removeEventListener('visibilitychange', onVisibility);
	});

	$effect(() => {
		if (!shouldTick) {
			rafRunning = false;
			return;
		}
		const reader = getPlaybackTime;
		const readNow = () => (reader ? untrack(reader) : untrack(() => currentTime));
		sampledTime = readNow();
		rafRunning = true;
		let frame = 0;
		const tick = () => {
			sampledTime = readNow();
			frame = requestAnimationFrame(tick);
		};
		frame = requestAnimationFrame(tick);
		return () => {
			cancelAnimationFrame(frame);
			rafRunning = false;
		};
	});

	const activeLayer = $derived(resolveActiveLayer(layers, lyricsLayerChoice.value));
	const layerTexts = $derived(alignLayerLines(timedLines, activeLayer));

	// Compute active line set supporting BOTH overlapping duet lines (using
	// `end_seconds`) AND instrumental interlude gaps (lead-in or mid-song solos).
	const timingState = $derived.by(() => {
		const active: number[] = [];
		let latestStarted = -1;
		for (let i = 0; i < timedLines.length; i++) {
			const start = timedLines[i].start_seconds ?? 0;
			if (start <= effectiveTime) {
				latestStarted = i;
			} else {
				break;
			}
		}

		// Any line with an explicit `end_seconds` stays active while `start <= t <= end`
		// so overlapping duet voices stay highlighted concurrently.
		for (let i = 0; i <= latestStarted; i++) {
			const line = timedLines[i];
			const start = line.start_seconds ?? 0;
			const end = line.end_seconds;
			if (end != null) {
				if (effectiveTime >= start && effectiveTime <= end) {
					active.push(i);
				}
			} else if (i === latestStarted) {
				active.push(i);
			}
		}

		// Instrumental interlude detection:
		// 1) Pre-song lead-in (`0:00` until first vocal >= 3.5s)
		// 2) Gap after `latestStarted`'s `end_seconds` before the next line (>= 3.5s)
		let interludeAfter: number | 'lead-in' | null = null;
		let interludeProgress = 0;
		if (timedLines.length > 0 && latestStarted === -1) {
			const firstStart = timedLines[0].start_seconds ?? 0;
			if (firstStart >= INTERLUDE_MIN_GAP_S && effectiveTime < firstStart) {
				interludeAfter = 'lead-in';
				interludeProgress = Math.max(0, Math.min(1, effectiveTime / firstStart));
			}
		} else if (latestStarted >= 0 && active.length === 0) {
			const prevEnd = timedLines[latestStarted].end_seconds;
			const nextStart = timedLines[latestStarted + 1]?.start_seconds ?? null;
			if (
				prevEnd != null &&
				nextStart != null &&
				nextStart - prevEnd >= INTERLUDE_MIN_GAP_S &&
				effectiveTime > prevEnd &&
				effectiveTime < nextStart
			) {
				interludeAfter = latestStarted;
				interludeProgress = Math.max(
					0,
					Math.min(1, (effectiveTime - prevEnd) / (nextStart - prevEnd))
				);
			}
		}

		const scrollTarget = active.length > 0 ? active[active.length - 1] : latestStarted;

		return {
			active,
			latestStarted,
			scrollTarget,
			interludeAfter,
			interludeProgress
		};
	});

	interface PreparedLine {
		line: LyricLine;
		primaryCues: LyricCueLine[];
		bgCues: LyricCueLine[];
		hasMarker: boolean;
		isBlank: boolean;
		isVoice: boolean;
		agentTag: string | null;
	}

	const preparedLines = $derived.by<PreparedLine[]>(() => {
		const showTags = agents.length > 1;
		let prevAgentIdx: number | null = null;
		return timedLines.map((line) => {
			const cueLines = line.cue_lines ?? [];
			const primaryCues: LyricCueLine[] = [];
			const bgCues: LyricCueLine[] = [];
			for (const cueLine of cueLines) {
				const role = cueLine.agent != null ? agents[cueLine.agent]?.role : undefined;
				if (role === 'bg') bgCues.push(cueLine);
				else primaryCues.push(cueLine);
			}
			const hasPlainText = line.text.trim().length > 0;
			const hasMarker = primaryCues.length > 0 || (bgCues.length === 0 && hasPlainText);
			const isBlank = primaryCues.length === 0 && bgCues.length === 0 && !hasPlainText;
			const primaryIdx = primaryCues[0]?.agent ?? null;
			const primaryAgent = primaryIdx != null ? agents[primaryIdx] : undefined;
			const isVoice = primaryAgent?.role === 'voice';
			const name = primaryAgent?.name?.trim() || null;
			const agentTag = showTags && name && primaryIdx !== prevAgentIdx ? name : null;
			if (primaryIdx !== null) prevAgentIdx = primaryIdx;
			return { line, primaryCues, bgCues, hasMarker, isBlank, isVoice, agentTag };
		});
	});
	const hasLayerToggle = $derived(preparedLines.length > 0 && layers.length > 0);

	$effect(() => {
		if (trackKey === undefined) return;
		userScrolling = false;
		syncNudgeMs = 0;
		clearTimeout(scrollTimeout);
		if (scroller) scroller.scrollTop = 0;
	});

	$effect(() => {
		const target = timingState.scrollTarget;
		if (target < 0 || !scroller) return;
		const box = scroller;
		const line = box.querySelector<HTMLElement>(`[data-line="${target}"]`);
		if (!line || userScrolling) return;
		const offset = line.getBoundingClientRect().top - box.getBoundingClientRect().top;
		box.scrollTo({
			top: box.scrollTop + offset - box.clientHeight / 2 + line.offsetHeight / 2,
			behavior: reducedMotion ? 'instant' : 'smooth'
		});
	});

	function seekToLine(seconds: number): void {
		if (!canSeek || !onseek) return;
		userScrolling = false;
		clearTimeout(scrollTimeout);
		sampledTime = seconds;
		onseek(seconds);
	}

	function handleLineClick(event: MouseEvent, lineStart: number): void {
		if (!canSeek || !onseek) return;
		const hit = (event.target as HTMLElement | null)?.closest<HTMLElement>('[data-word-seek]');
		const wordSec = hit ? Number(hit.dataset.wordSeek) : Number.NaN;
		seekToLine(Number.isFinite(wordSec) ? wordSec : lineStart);
	}

	function cycleLayer(): void {
		lyricsLayerChoice.set(nextLayerPreference(layers, activeLayer));
	}

	function nudgeSync(deltaMs: number): void {
		syncNudgeMs = Math.max(-NUDGE_LIMIT_MS, Math.min(NUDGE_LIMIT_MS, syncNudgeMs + deltaMs));
	}

	function onUserScroll(): void {
		userScrolling = true;
		clearTimeout(scrollTimeout);
		scrollTimeout = setTimeout(() => (userScrolling = false), 3000);
	}

	function watchReading(node: HTMLElement) {
		const events = ['wheel', 'touchmove', 'pointerdown'] as const;
		for (const name of events) node.addEventListener(name, onUserScroll, { passive: true });
		return {
			destroy() {
				for (const name of events) node.removeEventListener(name, onUserScroll);
				clearTimeout(scrollTimeout);
			}
		};
	}
</script>

{#snippet interludeIndicator(progress: number)}
	<div
		class="dn-interlude"
		class:dn-interlude--playing={isPlaying && !reducedMotion}
		aria-label="Instrumental interlude"
		data-testid="lyrics-interlude"
	>
		<span class="dn-interlude__dot" class:dn-interlude__dot--lit={progress >= 0}></span>
		<span class="dn-interlude__dot" class:dn-interlude__dot--lit={progress >= 0.33}></span>
		<span class="dn-interlude__dot" class:dn-interlude__dot--lit={progress >= 0.66}></span>
	</div>
{/snippet}

{#snippet bgCueRow(bg: LyricCueLine, isActive: boolean)}
	<span class="dn-lyric__bg" dir="auto" data-lyric-role="bg">
		<!-- prettier-ignore -->
		{#if isActive}{#each bg.words as word, wi (wi)}{@const cue = evaluateWordCue(word, effectiveTime)}{@const seekableWord = canSeek && word.text.trim().length > 0}<span class="dn-bg-word dn-bg-word--{cue.state}" class:dn-word-hit={seekableWord} data-word-state={cue.state} data-word-seek={seekableWord ? word.start_seconds : undefined}>{word.text}</span>{/each}{:else if bg.words.length > 0}{#each bg.words as word, wi (wi)}{@const seekableWord = canSeek && word.text.trim().length > 0}{#if seekableWord}<span class="dn-word-hit" data-word-seek={word.start_seconds}>{word.text}</span>{:else}{word.text}{/if}{/each}{:else}{bg.text}{/if}
	</span>
{/snippet}

{#snippet lineContent(entry: PreparedLine, isActive: boolean, layerText: string | null)}
	{#if entry.hasMarker}
		<span class="dn-lyric__row">
			<span class="dn-lyric__marker" dir="auto">
				{#if entry.primaryCues.length > 0}
					<!-- prettier-ignore -->
					{#each entry.primaryCues as cueLine, ci (ci)}{#if ci > 0}<span>&#32;</span>{/if}{#if isActive}{#each cueLine.words as word, wi (wi)}{@const cue = evaluateWordCue(word, effectiveTime)}{@const seekableWord = canSeek && word.text.trim().length > 0}<span class="dn-word dn-word--{cue.state}" class:dn-word-hit={seekableWord} data-word-state={cue.state} data-word-seek={seekableWord ? word.start_seconds : undefined} style:--word-progress={cue.state === 'active' && !reducedMotion ? cue.progress.toFixed(4) : undefined}>{word.text}</span>{/each}{:else if cueLine.words.length > 0}{#each cueLine.words as word, wi (wi)}{@const seekableWord = canSeek && word.text.trim().length > 0}{#if seekableWord}<span class="dn-word-hit" data-word-seek={word.start_seconds}>{word.text}</span>{:else}{word.text}{/if}{/each}{:else}{cueLine.text}{/if}{/each}
				{:else}
					{entry.line.text}
				{/if}
			</span>
			{#if canSeek && entry.line.start_seconds != null}
				<span class="dn-lyric__time" aria-hidden="true">
					{formatLyricTimestamp(entry.line.start_seconds)}
				</span>
			{/if}
		</span>
		{#each entry.bgCues as bg, bi (bi)}
			{@render bgCueRow(bg, isActive)}
		{/each}
	{:else if entry.bgCues.length > 0}
		<span class="dn-lyric__row">
			{@render bgCueRow(entry.bgCues[0], isActive)}
			{#if canSeek && entry.line.start_seconds != null}
				<span class="dn-lyric__time" aria-hidden="true">
					{formatLyricTimestamp(entry.line.start_seconds)}
				</span>
			{/if}
		</span>
		{#each entry.bgCues.slice(1) as bg, bi (bi)}
			{@render bgCueRow(bg, isActive)}
		{/each}
	{/if}

	{#if layerText}
		<span class="dn-lyric__layer" dir="auto" data-lyric-layer={activeLayer?.kind}>
			{layerText}
		</span>
	{/if}
{/snippet}

{#if trackName || artistName}
	<div class="flex items-center gap-3 border-b border-line px-4 py-3">
		{#if nowPlaying}
			<AlbumImage
				mbid={!nowPlaying.coverUrl &&
				nowPlaying.sourceType !== 'local' &&
				isValidMbid(nowPlaying.albumId)
					? nowPlaying.albumId
					: ''}
				customUrl={nowPlaying.coverUrl ?? null}
				alt={nowPlaying.albumName}
				size="full"
				requestSize={250}
				rounded="sm"
				lazy={false}
				className="size-11 shrink-0"
			/>
		{/if}
		<div class="min-w-0">
			{#if trackName}<p class="truncate text-sm font-bold">{trackName}</p>{/if}
			{#if artistName}<p class="truncate text-xs text-muted">{artistName}</p>{/if}
		</div>
	</div>
{/if}

<div bind:this={scroller} class="min-h-0 flex-1 overflow-y-auto px-5 py-5" use:watchReading>
	{#if isLoading}
		<div class="flex flex-col items-center justify-center gap-3 py-12">
			<LoaderCircle class="motion-keep size-6 animate-spin text-primary" aria-hidden="true" />
			<p class="text-sm text-muted">Loading lyrics...</p>
		</div>
	{:else if hasError}
		<div class="flex flex-col items-center justify-center gap-2 py-8 text-center">
			<CircleAlert class="size-5 text-warning" aria-hidden="true" />
			<p class="text-sm text-muted">Couldn't load the lyrics. Try again in a bit.</p>
		</div>
	{:else if preparedLines.length > 0}
		<div class="dn-lyrics" class:dn-lyrics--reduced={reducedMotion} data-lyrics>
			{#if timingState.interludeAfter === 'lead-in'}
				{@render interludeIndicator(timingState.interludeProgress)}
			{/if}

			{#each preparedLines as entry, i (i)}
				{@const isActive = timingState.active.includes(i)}
				{@const isSung = !isActive && i <= timingState.latestStarted}
				{#if entry.agentTag}
					<p
						class="dn-lyric-agent"
						class:dn-lyric-agent--voice={entry.isVoice}
						data-lyric-agent={entry.isVoice ? 'voice' : 'main'}
					>
						{entry.agentTag}
					</p>
				{/if}
				{#if entry.isBlank}
					<div data-line={i} class="dn-lyric-spacer" aria-hidden="true"></div>
				{:else if canSeek && entry.line.start_seconds != null}
					<button
						type="button"
						data-line={i}
						class="dn-lyric dn-lyric--seekable"
						class:dn-lyric--now={isActive}
						class:dn-lyric--sung={isSung}
						class:dn-lyric--voice={entry.isVoice}
						aria-current={isActive ? 'true' : undefined}
						onclick={(event) => handleLineClick(event, entry.line.start_seconds!)}
					>
						{@render lineContent(entry, isActive, layerTexts[i])}
					</button>
				{:else}
					<div
						data-line={i}
						class="dn-lyric"
						class:dn-lyric--now={isActive}
						class:dn-lyric--sung={isSung}
						class:dn-lyric--voice={entry.isVoice}
						aria-current={isActive ? 'true' : undefined}
					>
						{@render lineContent(entry, isActive, layerTexts[i])}
					</div>
				{/if}

				{#if timingState.interludeAfter === i}
					{@render interludeIndicator(timingState.interludeProgress)}
				{/if}
			{/each}
		</div>
	{:else if lyricsText.trim()}
		<pre class="dn-lyrics-plain" dir="auto" data-lyrics>{lyricsText}</pre>
	{:else}
		<p class="py-8 text-center text-muted">Lyrics aren't available for this track.</p>
	{/if}
</div>

{#if !isLoading && !hasError && (isSynced || hasLayerToggle)}
	<div class="flex flex-wrap items-center justify-between gap-2 border-t border-line px-4 py-2.5">
		<div class="flex flex-wrap items-center gap-1.5">
			{#if isSynced}
				<StatusChip size="xs">{hasWordCues ? 'Word-synced' : 'Synced'}</StatusChip>
				<div
					class="inline-flex items-center gap-0.5 rounded-field border border-line bg-base-200 px-1 py-0.5"
					role="group"
					aria-label="Lyrics sync offset"
				>
					<IconButton
						size="xs"
						icon={Minus}
						label="Delay lyrics by 50 ms"
						onclick={() => nudgeSync(-NUDGE_STEP_MS)}
					/>
					<button
						type="button"
						class="cursor-pointer px-1 font-mono text-[0.6875rem] text-muted tabular-nums hover:text-base-content"
						title="Reset lyrics sync nudge"
						data-testid="lyrics-sync-offset"
						onclick={() => (syncNudgeMs = 0)}
					>
						{syncNudgeMs === 0 ? '0 ms' : `${syncNudgeMs > 0 ? '+' : ''}${syncNudgeMs} ms`}
					</button>
					<IconButton
						size="xs"
						icon={Plus}
						label="Advance lyrics by 50 ms"
						onclick={() => nudgeSync(NUDGE_STEP_MS)}
					/>
				</div>
			{/if}
		</div>
		{#if hasLayerToggle}
			<Button
				variant="outline"
				active={activeLayer !== null}
				size="xs"
				class="dn-lyrics-layer-btn ml-auto font-mono"
				aria-pressed={activeLayer !== null}
				onclick={cycleLayer}
			>
				{#if activeLayer}
					{layerLabel(activeLayer)}
				{:else if layers.length === 1}
					{layers[0].kind === 'pronunciation' ? 'Pronunciation: Off' : 'Translation: Off'}
				{:else}
					Translations: Off
				{/if}
			</Button>
		{/if}
	</div>
{/if}

<style>
	.dn-lyrics {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.dn-interlude {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		padding: 0.375rem 0.25rem;
	}

	.dn-interlude__dot {
		width: 0.4375rem;
		height: 0.4375rem;
		border-radius: 999px;
		background: var(--dn-line);
		transition:
			background-color 220ms,
			transform 220ms;
	}

	.dn-interlude__dot--lit {
		background: var(--dn-title);
	}

	.dn-interlude--playing .dn-interlude__dot--lit {
		animation: dn-interlude-pulse 1.4s ease-in-out infinite;
	}

	.dn-interlude--playing .dn-interlude__dot:nth-child(2) {
		animation-delay: 0.22s;
	}

	.dn-interlude--playing .dn-interlude__dot:nth-child(3) {
		animation-delay: 0.44s;
	}

	@keyframes dn-interlude-pulse {
		0%,
		100% {
			opacity: 0.55;
			transform: scale(0.92);
		}
		50% {
			opacity: 1;
			transform: scale(1.15);
		}
	}

	.dn-lyric-agent {
		margin-top: 0.5rem;
		margin-bottom: -0.25rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-lyric-agent:first-child {
		margin-top: 0;
	}
	.dn-lyric-agent--voice {
		text-align: right;
	}

	.dn-lyric {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.2rem;
		width: 100%;
		padding: 0.125rem 0;
		border: 0;
		background: transparent;
		font: inherit;
		font-size: 1rem;
		font-weight: 500;
		line-height: 1.45;
		text-align: left;
		color: var(--color-base-content);
		transition: color 180ms;
	}
	.dn-lyric--voice {
		align-items: flex-end;
		text-align: right;
	}
	.dn-lyric--sung {
		font-weight: 400;
		color: var(--dn-muted);
	}

	.dn-lyric--seekable {
		cursor: pointer;
		border-radius: var(--radius-field);
	}
	.dn-lyric--seekable:hover .dn-lyric__time,
	.dn-lyric--seekable:focus-visible .dn-lyric__time,
	.dn-lyric--now .dn-lyric__time {
		opacity: 1;
	}
	.dn-lyric--seekable:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}

	.dn-lyric--seekable .dn-word-hit {
		border-radius: 0.25rem;
		transition: background-color 120ms;
	}

	.dn-lyric--seekable:not(.dn-lyric--now) .dn-word-hit:hover {
		background: var(--color-neutral);
		color: var(--color-base-content);
		text-decoration: underline;
		text-underline-offset: 0.16em;
	}

	.dn-lyric--seekable.dn-lyric--now .dn-word-hit:hover {
		text-decoration: underline;
		text-decoration-thickness: 2px;
		text-underline-offset: 0.16em;
	}

	.dn-lyric__row {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.75rem;
		width: 100%;
	}
	.dn-lyric--voice .dn-lyric__row {
		flex-direction: row-reverse;
	}

	.dn-lyric__marker {
		display: inline-block;
		min-width: 0;
		padding: 0.125rem 0;
		overflow-wrap: break-word;
	}

	.dn-lyric__time {
		flex-shrink: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 400;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
		opacity: 0;
		transition: opacity 150ms;
	}

	.dn-lyric--now {
		color: var(--dn-action-content);
	}
	.dn-lyric--now .dn-lyric__marker {
		margin-left: -0.5rem;
		padding: 0.1875rem 1.5rem 0.1875rem 0.5rem;
		background: var(--dn-action);
		color: var(--dn-action-content);
		font-weight: 700;
		clip-path: polygon(0 5%, 100% 0, 97.5% 22%, 99.5% 46%, 97% 68%, 99% 88%, 96% 100%, 0 96%);
	}
	.dn-lyric--now.dn-lyric--voice .dn-lyric__marker {
		margin-left: 0;
		margin-right: -0.5rem;
		padding: 0.1875rem 0.5rem 0.1875rem 1.5rem;
		clip-path: polygon(4% 0, 100% 4%, 100% 96%, 1% 100%, 3.5% 74%, 0.5% 48%, 3% 24%);
	}
	:global([data-theme='light']) .dn-lyric--now .dn-lyric__marker {
		border-top: 1px solid var(--dn-action-edge);
		border-bottom: 1px solid var(--dn-action-edge);
	}

	.dn-lyric-spacer {
		height: 0.75rem;
	}

	/* Emoji-safe & RTL-safe active word highlight: keeps real ink color (never
	   `color: transparent; background-clip: text`) and sweeps a 2px ink rule
	   via background-size without injecting pseudo-elements between syllables. */
	.dn-word--sung {
		color: var(--dn-action-content);
		font-weight: 700;
	}
	.dn-word--upcoming {
		color: color-mix(in oklab, var(--dn-action-content) 68%, var(--dn-action));
		font-weight: 700;
	}
	.dn-word--active {
		font-weight: 700;
		color: var(--dn-action-content);
		background-image: linear-gradient(currentColor, currentColor);
		background-repeat: no-repeat;
		background-position: 0 100%;
		background-size: calc(var(--word-progress, 1) * 100%) 2px;
	}
	.dn-word--active:dir(rtl) {
		background-position: 100% 100%;
	}
	.dn-lyrics--reduced .dn-word--active {
		background-image: none;
	}

	.dn-lyric__bg {
		display: block;
		font-size: 0.8125rem;
		font-style: italic;
		font-weight: 500;
		line-height: 1.4;
		color: var(--dn-muted);
	}
	.dn-bg-word--sung,
	.dn-bg-word--active {
		color: var(--color-base-content);
		font-weight: 500;
	}
	.dn-bg-word--active {
		text-decoration: underline;
		text-decoration-thickness: 1px;
		text-underline-offset: 0.15em;
	}
	.dn-bg-word--upcoming {
		color: var(--dn-muted);
		font-weight: 500;
	}

	.dn-lyric__layer {
		display: block;
		font-size: 0.8125rem;
		font-weight: 400;
		line-height: 1.4;
		color: var(--dn-muted);
	}

	.dn-lyrics-plain {
		font-family: var(--font-sans);
		font-size: 1rem;
		line-height: 1.6;
		white-space: pre-wrap;
	}

	@media (max-width: 767px), (pointer: coarse) {
		:global(.dn-lyrics-layer-btn) {
			min-height: 2.75rem;
			padding-inline: 0.75rem;
		}
		.dn-lyric--seekable {
			min-height: 2.75rem;
			justify-content: center;
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.dn-interlude--playing .dn-interlude__dot--lit {
			animation: none;
		}
		.dn-lyric,
		.dn-lyric__time {
			transition: none;
		}
	}

	@media (forced-colors: active) {
		.dn-lyric--now .dn-lyric__marker {
			clip-path: none;
			outline: 1px solid CanvasText;
		}
		.dn-word--active {
			color: CanvasText;
			text-decoration: underline;
		}
	}
</style>
