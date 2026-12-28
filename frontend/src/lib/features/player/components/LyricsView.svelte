<!--
	The lyrics of the playing track, for the drawer's Lyrics tab and the mobile
	Now Playing sheet. Timed lines follow the song: the current one rides on
	DroppedNeedle's acid marker stroke with live word-by-word highlighting when
	word cues exist, secondary singers align right with quiet mono tags,
	background vocals tuck beneath in compact italic rows, optional translation
	or pronunciation layers toggle in the footer, and clicking or activating any
	timed line seeks straight to it. Plain line-synced and unsynced lyrics stay
	crisp with zero idle timers.
-->
<script lang="ts">
	import { untrack } from 'svelte';
	import { CircleAlert, LoaderCircle } from 'lucide-svelte';
	import { prefersReducedMotion } from 'svelte/motion';
	import { isValidMbid } from '$lib/utils/formatting';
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
		/** Identifies the current play; resets scroll state on track change. */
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

	let scroller = $state<HTMLDivElement | undefined>();
	let userScrolling = false;
	let scrollTimeout: ReturnType<typeof setTimeout> | undefined;
	let visible = $state(
		typeof document === 'undefined' ? true : document.visibilityState === 'visible'
	);
	let rafRunning = $state(false);
	let sampledTime = $state(0);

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
	const effectiveTime = $derived(rafRunning ? sampledTime : currentTime);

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

	const activeLineIndex = $derived.by(() => {
		let idx = -1;
		for (let i = 0; i < timedLines.length; i++) {
			if ((timedLines[i].start_seconds ?? 0) <= effectiveTime) idx = i;
			else break;
		}
		return idx;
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
		clearTimeout(scrollTimeout);
		if (scroller) scroller.scrollTop = 0;
	});

	$effect(() => {
		if (activeLineIndex < 0 || !scroller) return;
		const box = scroller;
		const line = box.querySelector<HTMLElement>(`[data-line="${activeLineIndex}"]`);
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

	// A wheel, a touch or a drag on the scrollbar is the listener reading ahead.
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

{#snippet bgCueRow(bg: LyricCueLine, isActive: boolean)}
	<span class="dn-lyric__bg" data-lyric-role="bg">
		{#if isActive}{#each bg.words as word, wi (wi)}{@const cue = evaluateWordCue(
					word,
					effectiveTime
				)}{@const seekableWord = canSeek && word.text.trim().length > 0}<span
					class="dn-bg-word dn-bg-word--{cue.state}"
					class:dn-word-hit={seekableWord}
					data-word-state={cue.state}
					data-word-seek={seekableWord ? word.start_seconds : undefined}
				>
					{word.text}
				</span>{/each}{:else if bg.words.length > 0}{#each bg.words as word, wi (wi)}{@const seekableWord =
					canSeek && word.text.trim().length > 0}{#if seekableWord}<span
						class="dn-word-hit"
						data-word-seek={word.start_seconds}
					>
						{word.text}
					</span>{:else}{word.text}{/if}{/each}{:else}{bg.text}{/if}
	</span>
{/snippet}

{#snippet lineContent(entry: PreparedLine, isActive: boolean, layerText: string | null)}
	{#if entry.hasMarker}
		<span class="dn-lyric__row">
			<span class="dn-lyric__marker">
				{#if entry.primaryCues.length > 0}
					{#each entry.primaryCues as cueLine, ci (ci)}{#if ci > 0}<span>
								&#32;
							</span>{/if}{#if isActive}{#each cueLine.words as word, wi (wi)}{@const cue =
									evaluateWordCue(word, effectiveTime)}{@const seekableWord =
									canSeek && word.text.trim().length > 0}<span
									class="dn-word dn-word--{cue.state}"
									class:dn-word-hit={seekableWord}
									data-word-state={cue.state}
									data-word-seek={seekableWord ? word.start_seconds : undefined}
									style:--word-progress={cue.state === 'active' && !reducedMotion
										? cue.progress.toFixed(4)
										: undefined}
								>
									{word.text}
								</span>{/each}{:else if cueLine.words.length > 0}{#each cueLine.words as word, wi (wi)}{@const seekableWord =
									canSeek && word.text.trim().length > 0}{#if seekableWord}<span
										class="dn-word-hit"
										data-word-seek={word.start_seconds}
									>
										{word.text}
									</span>{:else}{word.text}{/if}{/each}{:else}{cueLine.text}{/if}{/each}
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
		<span class="dn-lyric__layer" data-lyric-layer={activeLayer?.kind}>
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
			{#each preparedLines as entry, i (i)}
				{@const isActive = i === activeLineIndex}
				{@const isSung = i < activeLineIndex}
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
			{/each}
		</div>
	{:else if lyricsText.trim()}
		<pre class="dn-lyrics-plain" data-lyrics>{lyricsText}</pre>
	{:else}
		<p class="py-8 text-center text-muted">Lyrics aren't available for this track.</p>
	{/if}
</div>

{#if !isLoading && !hasError && (isSynced || hasLayerToggle)}
	<div class="flex flex-wrap items-center justify-between gap-2 border-t border-line px-4 py-2.5">
		{#if isSynced}
			<StatusChip size="xs">{hasWordCues ? 'Word-synced' : 'Synced'}</StatusChip>
		{/if}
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

	/* Upcoming lines stay crisp in primary ink; sung lines settle to muted. */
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

	/* Active line: high-contrast acid marker with ragged right (or left for duet voice) edge. */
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

	/* Word cues inside the active marker: >= 5.8:1 AA contrast across Dark, Light, and Midnight.
	   Uniform font-weight: 700 across states keeps glyph widths steady so lines never re-wrap mid-sweep. */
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
		color: transparent;
		background-image: linear-gradient(
			90deg,
			var(--dn-action-content) calc(var(--word-progress, 0) * 100%),
			color-mix(in oklab, var(--dn-action-content) 68%, var(--dn-action))
				calc(var(--word-progress, 0) * 100%)
		);
		-webkit-background-clip: text;
		background-clip: text;
		text-decoration: underline;
		text-decoration-thickness: 2px;
		text-underline-offset: 0.18em;
		text-decoration-color: var(--dn-action-content);
	}
	.dn-lyrics--reduced .dn-word--active {
		color: var(--dn-action-content);
		background-image: none;
		-webkit-background-clip: border-box;
		background-clip: border-box;
	}

	/* Background vocal sub-rows: compact italic muted rows tucked beneath the lead line.
	   Uniform font-weight: 500 prevents width shifts as background cues advance. */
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

	/* Optional translation / pronunciation layer sub-line. */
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
		.dn-word--active {
			color: var(--dn-action-content);
			background-image: none;
			-webkit-background-clip: border-box;
			background-clip: border-box;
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
			background-image: none;
			-webkit-background-clip: border-box;
			background-clip: border-box;
		}
	}
</style>
