<!--
	The rows of a queue, in play order: the playing song outlined, then "Up
	next" with the songs that can be dragged, moved with the arrow keys on
	their handle, or removed. Only the rows in view are drawn. It reads no
	store: the caller hands it the songs and takes what is done to them, by
	their places in the list.
	A row is known by `keyOf`, never by its place, so the song picked up is
	the one that moves when others come or go meanwhile.
	Without `onplay` a row is not a button, without `onmove` nothing moves,
	and without `onremove` nothing goes. `note` follows the artist and is
	never cut. `marks` are chips before the length, `source` one after it.
	`next` takes the place of "Up next", `nextHeight` pixels high.
-->
<script lang="ts">
	import { tick, type Snippet } from 'svelte';
	import { AudioWaveform, GripVertical, Trash2 } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { toastStore } from '$lib/stores/toast';
	import { formatDurationSec, isValidMbid } from '$lib/utils/formatting';

	interface Props {
		items: QueueItem[];
		/** The playing song's place, -1 when it is not in the list. */
		current: number;
		playing: boolean;
		/** Names the list for screen readers. */
		label: string;
		/** What stays with a song wherever it goes, one of its own for each. */
		keyOf: (position: number) => unknown;
		onplay?: (position: number) => void;
		/** Only the songs after the playing one move. */
		onmove?: (from: number, to: number) => void;
		onremove?: (position: number) => void;
		/** Clicking a Queue DJ row's plum trace jumps to its Sound Hub view. */
		ontraceclick?: (position: number) => void;
		removable?: (position: number) => boolean;
		removeLabel?: (position: number) => string;
		note?: Snippet<[number]>;
		marks?: Snippet<[number]>;
		source?: Snippet<[number]>;
		/** Songs that will not play in their turn. */
		dimmed?: (position: number) => boolean;
		/** Hide row duration below 420px so inline action buttons leave room for the title. */
		compactTime?: (position: number) => boolean;
		next?: Snippet;
		nextHeight?: number;
		/** How many played songs show above the playing one as the list opens, in place of centring it. */
		above?: number;
	}

	let {
		items,
		current,
		playing,
		label,
		keyOf,
		onplay,
		onmove,
		onremove,
		ontraceclick,
		removable = () => true,
		removeLabel = () => 'Remove from queue',
		note,
		marks,
		source,
		dimmed = () => false,
		compactTime = () => false,
		next,
		nextHeight = 32,
		above
	}: Props = $props();

	let list = $state<HTMLElement | null>(null);
	let scroller = $state<HTMLElement | null>(null);
	// Rows by their keys, null when none.
	let over = $state.raw<unknown>(null);
	let dragged = $state.raw<unknown>(null);
	let focused = $state.raw<unknown>(null);
	let scrollTop = $state(0);
	let viewportHeight = $state(600);

	// A fixed row pitch keeps virtual scroll math exact without measuring individual rows.
	const ROW_PITCH = 56;
	const LIST_PADDING = 12;
	const OVERSCAN = 10;

	const draggedAt = $derived(placeOf(dragged));
	const focusedAt = $derived(placeOf(focused));

	const hasDivider = $derived(current >= 0 && current + 1 < items.length);
	const dividerHeight = $derived(hasDivider ? nextHeight : 0);
	const totalHeight = $derived(items.length * ROW_PITCH + dividerHeight);
	const rowTop = (position: number) =>
		position * ROW_PITCH + (position > current ? dividerHeight : 0);

	const visibleStart = $derived(
		Math.max(0, Math.floor((scrollTop - dividerHeight) / ROW_PITCH) - OVERSCAN)
	);
	const visibleEnd = $derived(
		Math.min(items.length, Math.ceil((scrollTop + viewportHeight) / ROW_PITCH) + OVERSCAN)
	);
	const showDivider = $derived(hasDivider && current + 1 >= visibleStart && current <= visibleEnd);
	// Keep focused and dragged rows mounted even when scrolled out of the window.
	const visiblePositions = $derived.by(() => {
		const out: number[] = [];
		for (let p = visibleStart; p < visibleEnd; p++) out.push(p);
		for (const kept of new Set([focusedAt, draggedAt])) {
			if (kept >= 0 && (kept < visibleStart || kept >= visibleEnd)) out.push(kept);
		}
		return out;
	});

	function placeOf(key: unknown): number {
		return key === null ? -1 : items.findIndex((_, position) => keyOf(position) === key);
	}

	let scrollFrame = 0;
	function handleScroll() {
		if (scrollFrame || !scroller) return;
		scrollFrame = requestAnimationFrame(() => {
			scrollFrame = 0;
			if (scroller) scrollTop = scroller.scrollTop;
		});
	}

	$effect(() => () => cancelAnimationFrame(scrollFrame));

	$effect(() => {
		const box = scroller;
		if (!box) return;
		const syncHeight = () => {
			if (box.clientHeight > 0) viewportHeight = box.clientHeight;
		};
		syncHeight();
		const observer = new ResizeObserver(syncHeight);
		observer.observe(box);
		return () => observer.disconnect();
	});

	// Brings the playing row into view when the tab opens, scrolling the list alone.
	let revealed = false;
	$effect(() => {
		const box = scroller;
		if (!box || revealed || current < 0 || items.length === 0) return;
		revealed = true;
		const height = box.clientHeight || viewportHeight;
		const target = Math.max(
			0,
			above === undefined
				? rowTop(current) - height / 2 + ROW_PITCH / 2
				: rowTop(current - above) + LIST_PADDING / 2
		);
		box.scrollTop = target;
		scrollTop = target;
	});

	function ensurePositionVisible(pos: number) {
		const box = scroller;
		if (!box) return;
		const top = rowTop(pos);
		const height = box.clientHeight || viewportHeight;
		if (top < box.scrollTop) {
			box.scrollTop = top;
			scrollTop = top;
		} else if (top + ROW_PITCH > box.scrollTop + height) {
			const next = top + ROW_PITCH - height;
			box.scrollTop = next;
			scrollTop = next;
		}
	}

	function handleListFocusIn(e: FocusEvent) {
		const row = (e.target as Element | null)?.closest?.('[data-display-pos]');
		if (!row || !list?.contains(row)) return;
		focused = keyOf(Number(row.getAttribute('data-display-pos')));
	}

	function handleListFocusOut(e: FocusEvent) {
		if (list?.contains(e.relatedTarget as Node | null)) return;
		focused = null;
	}

	function handleDragStart(e: DragEvent, position: number) {
		if (position <= current) {
			e.preventDefault();
			return;
		}
		dragged = keyOf(position);
		if (e.dataTransfer) {
			e.dataTransfer.effectAllowed = 'move';
			e.dataTransfer.setData('text/plain', String(position));
		}
	}

	function handleDragOver(e: DragEvent, position: number) {
		if (position <= current || draggedAt <= current) return;
		e.preventDefault();
		if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
		over = keyOf(position);
	}

	function handleDrop(e: DragEvent, to: number) {
		e.preventDefault();
		const from = draggedAt;
		handleDragEnd();
		if (to <= current || from <= current || from === to) return;
		onmove?.(from, to);
	}

	function handleDragEnd() {
		over = null;
		dragged = null;
	}

	function handleHandleKeydown(e: KeyboardEvent, position: number) {
		let moved: number | null = null;
		if (e.key === 'ArrowUp' && position > current + 1) moved = position - 1;
		else if (e.key === 'ArrowDown' && position < items.length - 1) moved = position + 1;
		if (moved === null) return;
		e.preventDefault();
		e.stopPropagation();
		onmove?.(position, moved);
		ensurePositionVisible(moved);
		tick().then(() => {
			const handle = list?.querySelector<HTMLElement>(
				`[data-display-pos="${moved}"] [aria-label="Drag to reorder"]`
			);
			handle?.focus();
		});
		toastStore.notify(`Track moved to position ${moved + 1}`, 'info');
	}
</script>

<div bind:this={scroller} class="min-h-0 flex-1 overflow-y-auto px-3 py-3" onscroll={handleScroll}>
	<div
		bind:this={list}
		class="relative"
		style:height="{totalHeight}px"
		role="group"
		aria-label={label}
		onfocusin={handleListFocusIn}
		onfocusout={handleListFocusOut}
	>
		{#if showDivider}
			<div
				class="absolute inset-x-0"
				style:top="{(current + 1) * ROW_PITCH}px"
				style:height="{nextHeight}px"
			>
				{#if next}
					{@render next()}
				{:else}
					<p class="dn-queue-divider">Up next</p>
				{/if}
			</div>
		{/if}
		{#each visiblePositions as position (keyOf(position))}
			{@const item = items[position]}
			{@const isCurrent = position === current}
			{@const isPlayed = position < current}
			{@const isNext = position > current}
			{@const isDimmed = dimmed(position)}
			<!-- A row that plays is a button; any other holds its own controls and takes no focus. -->
			<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
			<div
				data-display-pos={position}
				style:top="{rowTop(position)}px"
				class="dn-queue-row"
				class:dn-queue-row--plays={onplay}
				class:dn-queue-row--current={isCurrent}
				class:dn-queue-row--played={isPlayed}
				class:dn-queue-row--skips={isDimmed}
				class:dn-queue-row--drop={over !== null && over === keyOf(position)}
				draggable={!!onmove && isNext}
				ondragstart={(e) => handleDragStart(e, position)}
				ondragover={(e) => handleDragOver(e, position)}
				ondragleave={() => (over = null)}
				ondrop={(e) => handleDrop(e, position)}
				ondragend={handleDragEnd}
				onclick={() => onplay?.(position)}
				onkeydown={(e) => {
					if (!onplay || e.target !== e.currentTarget) return;
					if (e.key === 'Enter' || e.key === ' ') {
						e.preventDefault();
						onplay(position);
					}
				}}
				role={onplay ? 'button' : undefined}
				tabindex={onplay ? 0 : undefined}
			>
				{#if onmove && isNext}
					<button
						type="button"
						class="dn-queue-handle"
						aria-label="Drag to reorder"
						onkeydown={(e) => handleHandleKeydown(e, position)}
						onclick={(e) => e.stopPropagation()}
					>
						<GripVertical class="size-4" aria-hidden="true" />
					</button>
				{:else}
					<span class="dn-queue-pos">{position + 1}</span>
				{/if}

				<AlbumImage
					mbid={!item.coverUrl && item.sourceType !== 'local' && isValidMbid(item.albumId)
						? item.albumId
						: ''}
					customUrl={item.coverUrl ?? null}
					alt={item.albumName}
					size="full"
					requestSize={250}
					rounded="sm"
					className="size-10 shrink-0 {isPlayed ? 'opacity-60' : isDimmed ? 'opacity-40' : ''}"
				/>

				<div class="min-w-0 flex-1">
					<p class="dn-queue-title truncate">
						{#if item.reason?.seed_track_id || item.djMode}
							<AudioWaveform
								class="dn-queue-sound"
								role="img"
								aria-label={item.djMode ? 'Picked by Queue DJ' : 'Found by sound'}
							/>
						{/if}{item.trackName || item.albumName}
					</p>
					<p class="dn-queue-artist flex min-w-0 items-baseline text-xs text-muted">
						<span class="truncate">{item.artistName}</span>
						{#if item.djTrace}
							{#if ontraceclick}
								<button
									type="button"
									class="dn-queue-trace dn-queue-trace--link shrink-0 max-w-[55%] truncate font-mono text-[0.75rem] tabular-nums"
									title="{item.djTrace} - open in Sound"
									onclick={(e: MouseEvent) => {
										e.stopPropagation();
										ontraceclick(position);
									}}
								>
									<span aria-hidden="true">&nbsp;·&nbsp;</span>{item.djTrace}
								</button>
							{:else}
								<span
									class="dn-queue-trace shrink-0 max-w-[55%] truncate font-mono text-[0.75rem] tabular-nums"
									title={item.djTrace}
								>
									<span aria-hidden="true">&nbsp;·&nbsp;</span>{item.djTrace}
								</span>
							{/if}
						{/if}
						{@render note?.(position)}
					</p>
				</div>

				{#if isCurrent && playing}
					<NowPlayingIndicator size="md" color="bg-primary" />
				{/if}
				{@render marks?.(position)}
				{#if item.duration}
					<span class="dn-queue-time" class:dn-queue-time--compact={compactTime(position)}>
						{formatDurationSec(item.duration, '')}
					</span>
				{/if}
				{@render source?.(position)}

				<span class="w-6 shrink-0">
					{#if onremove && removable(position)}
						<IconButton
							size="xs"
							variant="danger-ghost"
							icon={Trash2}
							label={removeLabel(position)}
							class="dn-queue-remove"
							onclick={(e: MouseEvent) => {
								e.stopPropagation();
								onremove(position);
							}}
						/>
					{/if}
				</span>
			</div>
		{/each}
	</div>
</div>

<style>
	.dn-queue-divider {
		display: flex;
		align-items: flex-end;
		height: 100%;
		margin: 0 0.5rem;
		padding-bottom: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.24em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-queue-row {
		position: absolute;
		right: 0;
		left: 0;
		display: flex;
		align-items: center;
		gap: 0.625rem;
		box-sizing: border-box;
		height: 3.5rem;
		padding: 0.375rem 0.5rem;
		border: 2px solid transparent;
		border-radius: var(--radius-field);
		transition: background-color 120ms;
	}
	.dn-queue-row--plays {
		cursor: pointer;
	}
	.dn-queue-row--plays:hover {
		background: var(--dn-selected);
	}
	.dn-queue-row:focus-visible {
		outline-offset: -2px;
	}
	.dn-queue-row--current {
		border-color: var(--dn-title);
		background: var(--dn-selected);
	}
	.dn-queue-row--current .dn-queue-title {
		color: var(--dn-title);
	}
	.dn-queue-row--played .dn-queue-title {
		color: var(--dn-muted);
	}
	/* a song that will not play in its turn */
	.dn-queue-row--skips .dn-queue-title,
	.dn-queue-row--skips .dn-queue-artist {
		opacity: 0.45;
	}
	.dn-queue-row--drop {
		box-shadow: inset 0 2px 0 var(--dn-title);
	}
	.dn-queue-title {
		font-size: 0.875rem;
		font-weight: 600;
	}
	.dn-queue-title :global(.dn-queue-sound) {
		display: inline;
		width: 0.875rem;
		height: 0.875rem;
		margin-right: 0.25rem;
		vertical-align: -0.125rem;
		color: var(--color-secondary);
	}
	.dn-queue-trace {
		color: var(--color-secondary);
	}
	.dn-queue-trace--link {
		padding: 0;
		border: 0;
		background: transparent;
		cursor: pointer;
	}
	.dn-queue-trace--link:hover,
	.dn-queue-trace--link:focus-visible {
		text-decoration: underline;
		text-underline-offset: 2px;
	}
	.dn-queue-trace--link:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 1px;
		border-radius: 2px;
	}
	.dn-queue-pos,
	.dn-queue-handle {
		display: grid;
		width: 1.25rem;
		flex-shrink: 0;
		place-items: center;
	}
	.dn-queue-pos {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		color: var(--dn-muted);
	}
	.dn-queue-handle {
		position: relative;
		height: 2rem;
		border-radius: 0.25rem;
		color: var(--dn-muted);
		cursor: grab;
	}
	.dn-queue-handle:hover {
		color: var(--color-base-content);
	}
	.dn-queue-handle:active {
		cursor: grabbing;
	}
	.dn-queue-time {
		flex-shrink: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	@media (max-width: 420px) {
		.dn-queue-time--compact {
			display: none;
		}
	}
	/* the remove button shows on hover and focus, and always on touch */
	.dn-queue-row :global(.dn-queue-remove) {
		position: relative;
		opacity: 0;
	}
	.dn-queue-row:hover :global(.dn-queue-remove),
	.dn-queue-row :global(.dn-queue-remove:focus-visible) {
		opacity: 1;
	}
	@media (hover: none) {
		.dn-queue-row :global(.dn-queue-remove) {
			opacity: 1;
		}
		/* a finger's room, 44px each way, round the handle (up to the cover) and the remove button */
		.dn-queue-handle::before,
		.dn-queue-row :global(.dn-queue-remove::before) {
			position: absolute;
			inset: -0.375rem -0.625rem -0.375rem -0.875rem;
			content: '';
		}
		.dn-queue-row :global(.dn-queue-remove::before) {
			inset: -0.6875rem;
		}
	}
</style>
