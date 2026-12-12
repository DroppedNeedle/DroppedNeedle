<!--
	The drawer's Queue tab: the queue in play order, the playing track
	outlined, then "Up next" with the rows that can be dragged, moved with
	the arrow keys on their handle, or removed. A track a station found by
	sound carries sound's small plum trace. Rows the rating floor will
	pass over are dimmed and marked Skips, and still play when picked. Clear
	empties what is upcoming and calls `oncleared`, which shuts the drawer.
	In a Jam each row names who added it, when someone else did, and shuffle
	is off; a member moves nothing, clears nothing and removes only their
	own songs.
-->
<script lang="ts">
	import { formatDurationSec, isValidMbid } from '$lib/utils/formatting';
	import { tick } from 'svelte';
	import {
		formatLabel,
		playerStore,
		type UnplayableReason
	} from '$lib/features/player/state/player.svelte';
	import { toastStore } from '$lib/stores/toast';
	import {
		AudioWaveform,
		CircleSlash,
		GripVertical,
		ListMusic,
		Shuffle,
		Trash2
	} from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { skipByRating, skippedRating } from '$lib/features/player/state/skipByRating.svelte';
	import { jamItemId, jamSession } from '$lib/features/player/state/jamSession.svelte';

	interface Props {
		/** Called after Clear, which ends the reason to keep the queue open. */
		oncleared: () => void;
	}

	let { oncleared }: Props = $props();

	let list = $state<HTMLElement | null>(null);
	let scroller = $state<HTMLElement | null>(null);
	let dragOverIndex = $state<number | null>(null);
	let dragSourceIndex = $state<number | null>(null);
	let focusedPos = $state<number | null>(null);
	let scrollTop = $state(0);
	let viewportHeight = $state(600);

	// Fixed row pitch and divider height keep virtual scroll math exact without
	// measuring individual rows.
	const ROW_PITCH = 56;
	const DIVIDER_HEIGHT = 32;
	const OVERSCAN = 10;

	const sourceLabels: Record<QueueItem['sourceType'], string> = {
		local: 'Local',
		jellyfin: 'Jellyfin',
		navidrome: 'Navidrome',
		plex: 'Plex',
		youtube: 'YT'
	};

	const queue = $derived(playerStore.queue);
	const currentIndex = $derived(playerStore.currentIndex);
	const upcomingCount = $derived(playerStore.upcomingQueueLength);
	const floor = $derived(skipByRating.floor);
	const remote = $derived(jamSession.remote);
	const steers = $derived(jamSession.steers);
	const displayOrder = $derived(
		playerStore.shuffleEnabled ? playerStore.shuffleOrder : queue.map((_, i) => i)
	);
	const currentDisplayPosition = $derived.by(() => {
		if (playerStore.shuffleEnabled) {
			const pos = playerStore.shuffleOrder.indexOf(currentIndex);
			return pos >= 0 ? pos : currentIndex;
		}
		return currentIndex;
	});

	const hasDivider = $derived(
		currentDisplayPosition >= 0 && currentDisplayPosition + 1 < displayOrder.length
	);
	const totalHeight = $derived(displayOrder.length * ROW_PITCH + (hasDivider ? DIVIDER_HEIGHT : 0));
	const rowTop = (displayPosition: number) =>
		displayPosition * ROW_PITCH +
		(hasDivider && displayPosition > currentDisplayPosition ? DIVIDER_HEIGHT : 0);

	const visibleStart = $derived(
		Math.max(0, Math.floor((scrollTop - (hasDivider ? DIVIDER_HEIGHT : 0)) / ROW_PITCH) - OVERSCAN)
	);
	const visibleEnd = $derived(
		Math.min(displayOrder.length, Math.ceil((scrollTop + viewportHeight) / ROW_PITCH) + OVERSCAN)
	);
	const showDivider = $derived(
		hasDivider && currentDisplayPosition + 1 >= visibleStart && currentDisplayPosition <= visibleEnd
	);
	// Keep focused and dragged rows mounted even when scrolled out of the window.
	const visiblePositions = $derived.by(() => {
		const out: number[] = [];
		for (let p = visibleStart; p < visibleEnd; p++) out.push(p);
		if (
			focusedPos !== null &&
			focusedPos >= 0 &&
			focusedPos < displayOrder.length &&
			(focusedPos < visibleStart || focusedPos >= visibleEnd)
		) {
			out.push(focusedPos);
		}
		if (
			dragSourceIndex !== null &&
			dragSourceIndex >= 0 &&
			dragSourceIndex < displayOrder.length &&
			dragSourceIndex !== focusedPos &&
			(dragSourceIndex < visibleStart || dragSourceIndex >= visibleEnd)
		) {
			out.push(dragSourceIndex);
		}
		return out;
	});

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

	// Centres the playing row in the list when the tab opens, scrolling the list alone.
	let revealed = false;
	$effect(() => {
		const box = scroller;
		if (!box || revealed || currentDisplayPosition < 0 || displayOrder.length === 0) return;
		revealed = true;
		const height = box.clientHeight || viewportHeight;
		const target = Math.max(0, rowTop(currentDisplayPosition) - height / 2 + ROW_PITCH / 2);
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
		focusedPos = Number(row.getAttribute('data-display-pos'));
	}

	function handleListFocusOut(e: FocusEvent) {
		if (list?.contains(e.relatedTarget as Node | null)) return;
		focusedPos = null;
	}

	function removeTrack(index: number, e: Event) {
		e.stopPropagation();
		const trackName = queue[index]?.trackName ?? 'Track';
		playerStore.removeFromQueue(index);
		toastStore.notify(`Removed "${trackName}" from queue`, 'info');
	}

	function handleClearQueue() {
		playerStore.clearQueue();
		toastStore.notify('Upcoming queue cleared', 'info');
		oncleared();
	}

	function handleDragStart(e: DragEvent, displayPos: number) {
		if (displayPos <= currentDisplayPosition) {
			e.preventDefault();
			return;
		}
		dragSourceIndex = displayPos;
		if (e.dataTransfer) {
			e.dataTransfer.effectAllowed = 'move';
			e.dataTransfer.setData('text/plain', String(displayPos));
		}
	}

	function handleDragOver(e: DragEvent, displayPos: number) {
		if (
			displayPos <= currentDisplayPosition ||
			dragSourceIndex === null ||
			dragSourceIndex <= currentDisplayPosition
		) {
			return;
		}
		e.preventDefault();
		if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
		dragOverIndex = displayPos;
	}

	function handleDrop(e: DragEvent, toDisplayPos: number) {
		e.preventDefault();
		const fromDisplayPos = dragSourceIndex;
		dragOverIndex = null;
		dragSourceIndex = null;
		if (
			toDisplayPos <= currentDisplayPosition ||
			fromDisplayPos === null ||
			fromDisplayPos <= currentDisplayPosition ||
			fromDisplayPos === toDisplayPos
		) {
			return;
		}
		if (playerStore.shuffleEnabled) {
			playerStore.reorderShuffleOrder(fromDisplayPos, toDisplayPos);
		} else {
			playerStore.reorderQueue(displayOrder[fromDisplayPos], displayOrder[toDisplayPos]);
		}
	}

	function handleDragEnd() {
		dragOverIndex = null;
		dragSourceIndex = null;
	}

	function handleHandleKeydown(e: KeyboardEvent, displayPosition: number) {
		if (displayPosition <= currentDisplayPosition) return;
		let newPos: number | null = null;
		if (e.key === 'ArrowUp' && displayPosition > currentDisplayPosition + 1) {
			newPos = displayPosition - 1;
		} else if (e.key === 'ArrowDown' && displayPosition < displayOrder.length - 1) {
			newPos = displayPosition + 1;
		}
		if (newPos === null) return;
		e.preventDefault();
		e.stopPropagation();
		if (playerStore.shuffleEnabled) {
			playerStore.reorderShuffleOrder(displayPosition, newPos);
		} else {
			playerStore.reorderQueue(displayOrder[displayPosition], displayOrder[newPos]);
		}
		const moved = newPos;
		focusedPos = moved;
		ensurePositionVisible(moved);
		tick().then(() => {
			const handle = list?.querySelector<HTMLElement>(
				`[data-display-pos="${moved}"] [aria-label="Drag to reorder"]`
			);
			handle?.focus();
		});
		toastStore.notify(`Track moved to position ${moved + 1}`, 'info');
	}

	function unplayableTitle(reason: UnplayableReason, format: string | undefined): string {
		if (reason === 'conversion_failed') return "Couldn't be converted for this browser";
		const why = reason === 'converting_off' ? 'transcoding is off' : "the server can't convert it";
		return `This browser can't play ${formatLabel(format)}, and ${why}`;
	}
</script>

{#if queue.length === 0}
	<div class="flex flex-1 flex-col items-center justify-center gap-3 p-8 text-center">
		<ListMusic class="size-10 text-muted" aria-hidden="true" />
		<p class="text-sm font-semibold">Queue is empty</p>
		<p class="text-xs text-muted">Add tracks from album pages or your library</p>
	</div>
{:else}
	<div class="flex items-center gap-2 border-b border-line px-4 py-2.5">
		<StatusChip size="sm">{upcomingCount} upcoming</StatusChip>
		<span class="flex-1"></span>
		{#if !jamSession.active}
			<IconButton
				size="sm"
				icon={Shuffle}
				label="Toggle shuffle"
				active={playerStore.shuffleEnabled}
				aria-pressed={playerStore.shuffleEnabled}
				onclick={() => playerStore.toggleShuffle()}
			/>
		{/if}
		{#if !remote}
			<Button variant="danger-ghost" size="sm" icon={Trash2} onclick={handleClearQueue}>
				Clear
			</Button>
		{/if}
	</div>

	<div
		bind:this={scroller}
		class="min-h-0 flex-1 overflow-y-auto px-3 py-3"
		onscroll={handleScroll}
	>
		<div
			bind:this={list}
			class="relative"
			style:height="{totalHeight}px"
			role="group"
			aria-label="Queue tracks"
			onfocusin={handleListFocusIn}
			onfocusout={handleListFocusOut}
		>
			{#if showDivider}
				<p class="dn-queue-divider" style:top="{(currentDisplayPosition + 1) * ROW_PITCH}px">
					Up next
				</p>
			{/if}
			{#each visiblePositions as displayPosition (displayOrder[displayPosition])}
				{@const queueIndex = displayOrder[displayPosition]}
				{@const item = queue[queueIndex]}
				{@const isCurrent = queueIndex === currentIndex}
				{@const isPlayed = displayPosition < currentDisplayPosition}
				{@const isReorderable = displayPosition > currentDisplayPosition && (!remote || steers)}
				{@const addedBy = jamSession.addedBy(jamItemId(item))}
				{@const unplayable = playerStore.unplayableReasonFor(item)}
				{@const skipsAt = isReorderable
					? skippedRating(floor, playerStore.floorRatings, item)
					: null}
				<div
					data-display-pos={displayPosition}
					style:top="{rowTop(displayPosition)}px"
					class="dn-queue-row group/item"
					class:dn-queue-row--current={isCurrent}
					class:dn-queue-row--played={isPlayed}
					class:dn-queue-row--skips={skipsAt !== null}
					class:dn-queue-row--drop={dragOverIndex === displayPosition}
					draggable={isReorderable}
					ondragstart={(e) => handleDragStart(e, displayPosition)}
					ondragover={(e) => handleDragOver(e, displayPosition)}
					ondragleave={() => (dragOverIndex = null)}
					ondrop={(e) => handleDrop(e, displayPosition)}
					ondragend={handleDragEnd}
					onclick={() => playerStore.jumpToTrack(queueIndex)}
					onkeydown={(e) => {
						if (e.target !== e.currentTarget) return;
						if (e.key === 'Enter' || e.key === ' ') {
							e.preventDefault();
							playerStore.jumpToTrack(queueIndex);
						}
					}}
					role="button"
					tabindex="0"
				>
					{#if isReorderable}
						<button
							type="button"
							class="dn-queue-handle"
							aria-label="Drag to reorder"
							onkeydown={(e) => handleHandleKeydown(e, displayPosition)}
							onclick={(e) => e.stopPropagation()}
						>
							<GripVertical class="size-4" aria-hidden="true" />
						</button>
					{:else}
						<span class="dn-queue-pos">{displayPosition + 1}</span>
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
						className="size-10 shrink-0 {isPlayed
							? 'opacity-60'
							: skipsAt !== null
								? 'opacity-40'
								: ''}"
					/>

					<div class="min-w-0 flex-1">
						<p class="dn-queue-title truncate">
							{#if item.reason?.seed_track_id}
								<AudioWaveform class="dn-queue-sound" role="img" aria-label="Found by sound" />
							{/if}{item.trackName || item.albumName}
						</p>
						<p class="dn-queue-artist truncate text-xs text-muted">
							{item.artistName}{#if addedBy}<span class="dn-queue-by">{` · ${addedBy}`}</span>{/if}
						</p>
					</div>

					{#if isCurrent && playerStore.isPlaying}
						<NowPlayingIndicator size="md" color="bg-primary" />
					{/if}
					{#if skipsAt !== null}
						<span class="inline-flex" title={skipsAt > 0 ? `Rated ${skipsAt}★` : 'Not rated'}>
							<StatusChip size="xs">Skips</StatusChip>
						</span>
					{/if}
					{#if unplayable}
						<span class="inline-flex" title={unplayableTitle(unplayable, item.format)}>
							<StatusChip size="xs" icon={CircleSlash}>Can't play</StatusChip>
						</span>
					{/if}
					{#if item.duration}
						<span class="dn-queue-time">
							{item.duration ? formatDurationSec(item.duration, '') : ''}
						</span>
					{/if}
					<StatusChip size="xs">{sourceLabels[item.sourceType]}</StatusChip>

					<span class="w-6 shrink-0">
						{#if !(isCurrent && playerStore.isPlaying) && jamSession.mayRemove(jamItemId(item))}
							<IconButton
								size="xs"
								variant="danger-ghost"
								icon={Trash2}
								label="Remove from queue"
								class="dn-queue-remove"
								onclick={(e: MouseEvent) => removeTrack(queueIndex, e)}
							/>
						{/if}
					</span>
				</div>
			{/each}
		</div>
	</div>

	<p class="border-t border-line px-4 py-3 text-center font-mono text-xs text-muted">
		{upcomingCount} track{upcomingCount === 1 ? '' : 's'} upcoming
	</p>
{/if}

<style>
	.dn-queue-divider {
		position: absolute;
		right: 0.5rem;
		left: 0.5rem;
		display: flex;
		align-items: flex-end;
		height: 2rem;
		margin: 0;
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
		cursor: pointer;
		transition: background-color 120ms;
	}
	.dn-queue-row:hover {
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
	/* a track the rating floor will pass over */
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
	.dn-queue-by {
		color: var(--dn-title);
	}
	.dn-queue-time {
		flex-shrink: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	/* the remove button shows on hover and focus, and always on touch */
	.dn-queue-row :global(.dn-queue-remove) {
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
	}
</style>
