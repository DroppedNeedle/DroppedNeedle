<!--
	The drawer's Queue tab: the queue in play order as rows that play, move
	and go. A track a station found by sound carries sound's small plum
	trace. Rows the rating floor will pass over are dimmed and marked Skips,
	and still play when picked. Clear empties what is upcoming and calls
	`oncleared`, which shuts the drawer.
-->
<script lang="ts">
	import { onDestroy, type Component } from 'svelte';
	import { goto } from '$app/navigation';
	import { formatLabel } from '$lib/features/player/state/failureNotes';
	import { playerStore, type UnplayableReason } from '$lib/features/player/state/player.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { CircleSlash, ListMusic, ListPlus, RefreshCw, Shuffle, Trash2 } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import StartJam from '$lib/features/jam/components/StartJam.svelte';
	import QueueRows from '$lib/features/player/components/QueueRows.svelte';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { djTraceHref } from '$lib/features/player/state/djTraceHref';
	import { skipByRating, skippedRating } from '$lib/features/player/state/skipByRating.svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { createKeepActions, keepTargetFor } from '$lib/features/player/state/keepTrack.svelte';
	import { addLabel, addWord } from '$lib/features/library/state/place';
	import { authStore } from '$lib/stores/authStore.svelte';

	interface Props {
		/** Called after Clear, which ends the reason to keep the queue open. */
		oncleared: () => void;
	}

	let { oncleared }: Props = $props();

	const sourceLabels: Record<QueueItem['sourceType'], string> = {
		local: 'Local',
		jellyfin: 'Jellyfin',
		navidrome: 'Navidrome',
		plex: 'Plex',
		youtube: 'YT',
		preview: 'Preview'
	};

	const integrations = useIntegrationStatus();
	const soundAnalysisEnabled = $derived(integrations.current.sound_analysis);

	let QueueDjBarComponent = $state<Component | null>(null);
	let swappingEntryId = $state<string | null>(null);
	$effect(() => {
		if (!soundAnalysisEnabled || QueueDjBarComponent) return;
		let active = true;
		void import('./QueueDjBar.svelte')
			.then((mod) => {
				if (active) QueueDjBarComponent = mod.default;
			})
			.catch((error: unknown) => {
				if (active) console.warn('Could not load Queue DJ bar', error);
			});
		return () => {
			active = false;
		};
	});

	async function swapDjRow(entryId: string | undefined): Promise<void> {
		if (!entryId || swappingEntryId) return;
		swappingEntryId = entryId;
		try {
			const mod = await import('$lib/features/player/state/queueDj.svelte');
			await mod.queueDj.swapNextPick(entryId);
		} catch (error) {
			toastStore.fromError(error, "Couldn't swap that DJ pick");
		} finally {
			if (alive && swappingEntryId === entryId) swappingEntryId = null;
		}
	}

	function openDjTrace(position: number): void {
		const href = djTraceHref(items[position]);
		if (href) void goto(href);
	}

	type SaveQueueModalComponent = Component<{ open?: boolean; onclose?: () => void }>;
	let SaveQueueModal = $state<SaveQueueModalComponent | null>(null);
	let saveModalOpen = $state(false);
	let loadingSaveModal = $state(false);
	let alive = true;
	onDestroy(() => {
		alive = false;
	});

	async function openSavePlaylist(): Promise<void> {
		if (queue.length === 0 || loadingSaveModal) return;
		if (SaveQueueModal) {
			saveModalOpen = true;
			return;
		}
		loadingSaveModal = true;
		try {
			const mod = await import('./SaveQueuePlaylistModal.svelte');
			if (!alive) return;
			SaveQueueModal = mod.default;
			saveModalOpen = true;
		} catch (error) {
			if (!alive) return;
			toastStore.fromError(error, "Couldn't open Save queue as playlist");
		} finally {
			if (alive) loadingSaveModal = false;
		}
	}

	const keepActions = createKeepActions();

	function scoutTarget(item: QueueItem | undefined) {
		return item?.djMode === 'scout' ? keepTargetFor(item, true) : null;
	}

	const queue = $derived(playerStore.queue);
	const currentIndex = $derived(playerStore.currentIndex);
	const upcomingCount = $derived(playerStore.upcomingQueueLength);
	const floor = $derived(skipByRating.floor);
	const displayOrder = $derived(
		playerStore.shuffleEnabled ? playerStore.shuffleOrder : queue.map((_, i) => i)
	);
	const items = $derived(displayOrder.map((index) => queue[index]));
	const allLocal = $derived(
		items.every((item) => item?.sourceType === 'local' && item.libraryPlace !== 'on_server')
	);
	const current = $derived.by(() => {
		const position = displayOrder.indexOf(currentIndex);
		return position >= 0 ? position : currentIndex;
	});

	/** The rating that has the floor pass over a song still to come, 0 for none; null when it plays. */
	function skipsAt(position: number): number | null {
		if (position <= current) return null;
		return skippedRating(floor, playerStore.floorRatings, items[position]);
	}

	function move(from: number, to: number) {
		if (playerStore.shuffleEnabled) playerStore.reorderShuffleOrder(from, to);
		else playerStore.reorderQueue(from, to);
	}

	function remove(position: number) {
		const removedItem = items[position];
		const trackName = removedItem?.trackName ?? 'Track';
		const removedPlayId = playerStore.playId;
		const removedFromCurrent = position === current;
		const wasUpcoming = position > current;
		const anchorEntryId = position > 0 ? items[position - 1]?.entryId : undefined;
		playerStore.removeFromQueue(displayOrder[position]);
		if (!removedItem || removedFromCurrent) {
			toastStore.notify(`Removed "${trackName}" from queue`, 'info');
			return;
		}
		toastStore.notifyWithUndo(`Removed "${trackName}" from queue`, () => {
			if (
				playerStore.playId !== removedPlayId ||
				playerStore.queue.length === 0 ||
				playerStore.shared !== null
			) {
				toastStore.notify("Playback changed, couldn't restore the removed track.", 'info');
				return;
			}
			if (wasUpcoming) {
				const anchored = anchorEntryId
					? playerStore.applyQueueEdit({
							insertAfterEntryId: anchorEntryId,
							insert: [removedItem],
							recordUndo: false
						})
					: null;
				if (!anchored || anchored.insertedEntryIds.length === 0) {
					playerStore.applyQueueEdit({
						insertAt: position,
						insert: [removedItem],
						recordUndo: false
					});
				}
			} else {
				playerStore.reinsertBeforeCurrent(removedItem, position);
			}
		});
	}

	function handleClearQueue() {
		const clearedPlayId = playerStore.playId;
		const anchorEntryId = items[current]?.entryId;
		const upcoming = items.slice(current + 1).filter((item): item is QueueItem => Boolean(item));
		playerStore.clearQueue();
		if (upcoming.length > 0) {
			toastStore.notifyWithUndo('Upcoming queue cleared', () => {
				if (
					playerStore.playId !== clearedPlayId ||
					playerStore.queue.length === 0 ||
					playerStore.shared !== null
				) {
					toastStore.notify("Playback changed, couldn't restore the previous queue.", 'info');
					return;
				}
				// Drop any post-clear upcoming items (e.g. freshly auto-queued DJ picks)
				// before restoring the cleared upcoming tracks so Undo leaves zero orphans.
				const liveOrder = playerStore.shuffleEnabled
					? playerStore.shuffleOrder
					: playerStore.queue.map((_, i) => i);
				const liveCurPos = liveOrder.indexOf(playerStore.currentIndex);
				const postClearUpcomingIds =
					liveCurPos >= 0
						? liveOrder
								.slice(liveCurPos + 1)
								.map((idx) => playerStore.queue[idx]?.entryId)
								.filter((id): id is string => Boolean(id))
						: [];
				playerStore.applyQueueEdit({
					...(postClearUpcomingIds.length > 0 ? { removeEntryIds: postClearUpcomingIds } : {}),
					...(anchorEntryId ? { insertAfterEntryId: anchorEntryId } : { insertAt: 1 }),
					insert: upcoming,
					recordUndo: false
				});
			});
		} else {
			toastStore.notify('Upcoming queue cleared', 'info');
		}
		oncleared();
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
	<div
		class="relative z-10 flex flex-wrap items-center gap-x-2 gap-y-1.5 border-b border-line px-4 py-2.5 max-md:gap-x-1 max-md:px-3"
	>
		<StatusChip size="sm" class="mr-auto">{upcomingCount} upcoming</StatusChip>
		<div class="ml-auto flex items-center gap-1">
			<StartJam />
			<IconButton
				size="sm"
				icon={ListPlus}
				label="Save queue as playlist"
				class="max-md:size-11 pointer-coarse:size-11"
				loading={loadingSaveModal}
				disabled={queue.length === 0}
				onclick={() => void openSavePlaylist()}
			/>
			<IconButton
				size="sm"
				icon={Shuffle}
				label="Toggle shuffle"
				active={playerStore.shuffleEnabled}
				aria-pressed={playerStore.shuffleEnabled}
				onclick={() => playerStore.toggleShuffle()}
			/>
			<Button variant="danger-ghost" size="sm" icon={Trash2} onclick={handleClearQueue}>
				Clear
			</Button>
		</div>
	</div>

	{#if soundAnalysisEnabled && QueueDjBarComponent}
		<QueueDjBarComponent />
	{/if}

	<!-- A song keeps its entry when its source changes. Songs kept from a shared queue have none. -->
	<QueueRows
		{items}
		{current}
		playing={playerStore.isPlaying}
		label="Queue tracks"
		keyOf={(position) => items[position].entryId ?? items[position].entry ?? items[position]}
		onplay={(position) => playerStore.jumpToTrack(displayOrder[position])}
		onmove={move}
		onremove={remove}
		ontraceclick={openDjTrace}
		removable={(position) => !(position === current && playerStore.isPlaying)}
		dimmed={(position) => skipsAt(position) !== null}
		compactTime={(position) =>
			scoutTarget(items[position]) !== null ||
			(position > current && Boolean(items[position]?.djMode))}
	>
		{#snippet marks(position)}
			{@const item = items[position]}
			{@const target = scoutTarget(item)}
			{@const rated = skipsAt(position)}
			{@const unplayable = playerStore.unplayableReasonFor(item)}
			{#if position > current && item.djMode && item.entryId && soundAnalysisEnabled && !playerStore.shared}
				<IconButton
					size="xs"
					variant="ghost"
					icon={RefreshCw}
					label="Swap next pick"
					loading={swappingEntryId === item.entryId}
					onclick={(e: MouseEvent) => {
						e.stopPropagation();
						void swapDjRow(item.entryId);
					}}
				/>
			{/if}
			{#if target}
				{@const done = keepActions.isKept(target)}
				<Button
					variant="outline"
					size="xs"
					disabled={done}
					aria-label={target.addLocalAlbum
						? addLabel(item.albumName || item.trackName)
						: `Keep ${item.albumName || item.trackName}`}
					onclick={(e: MouseEvent) => {
						e.stopPropagation();
						keepActions.trigger(item, target);
					}}
				>
					{#if target.addLocalAlbum}
						{done ? (authStore.restricted ? 'Requested' : 'Added') : addWord()}
					{:else}
						{done ? 'Requested' : 'Keep'}
					{/if}
				</Button>
			{/if}
			{#if rated !== null}
				<span class="inline-flex" title={rated > 0 ? `Rated ${rated}★` : 'Not rated'}>
					<StatusChip size="xs">Skips</StatusChip>
				</span>
			{/if}
			{#if unplayable}
				<span class="inline-flex" title={unplayableTitle(unplayable, item.format)}>
					<StatusChip size="xs" icon={CircleSlash}>Can't play</StatusChip>
				</span>
			{/if}
		{/snippet}
		{#snippet source(position)}
			{@const item = items[position]}
			{#if !allLocal}
				<StatusChip size="xs" tone={item.sourceType === 'preview' ? 'info' : 'neutral'}>
					{item.libraryPlace === 'on_server' ? 'Server' : sourceLabels[item.sourceType]}
				</StatusChip>
			{/if}
		{/snippet}
	</QueueRows>
{/if}

{#if SaveQueueModal}
	<SaveQueueModal bind:open={saveModalOpen} />
{/if}
