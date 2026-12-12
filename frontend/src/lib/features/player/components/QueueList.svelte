<!--
	The drawer's Queue tab: the queue in play order as rows that play, move
	and go. A track a station found by sound carries sound's small plum
	trace. Rows the rating floor will pass over are dimmed and marked Skips,
	and still play when picked. Clear empties what is upcoming and calls
	`oncleared`, which shuts the drawer.
-->
<script lang="ts">
	import { formatLabel } from '$lib/features/player/state/failureNotes';
	import { playerStore, type UnplayableReason } from '$lib/features/player/state/player.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { CircleSlash, ListMusic, Shuffle, Trash2 } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import StartJam from '$lib/features/jam/components/StartJam.svelte';
	import QueueRows from '$lib/features/player/components/QueueRows.svelte';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { skipByRating, skippedRating } from '$lib/features/player/state/skipByRating.svelte';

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
		youtube: 'YT'
	};

	const queue = $derived(playerStore.queue);
	const currentIndex = $derived(playerStore.currentIndex);
	const upcomingCount = $derived(playerStore.upcomingQueueLength);
	const floor = $derived(skipByRating.floor);
	const displayOrder = $derived(
		playerStore.shuffleEnabled ? playerStore.shuffleOrder : queue.map((_, i) => i)
	);
	const items = $derived(displayOrder.map((index) => queue[index]));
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
		const trackName = items[position]?.trackName ?? 'Track';
		playerStore.removeFromQueue(displayOrder[position]);
		toastStore.notify(`Removed "${trackName}" from queue`, 'info');
	}

	function handleClearQueue() {
		playerStore.clearQueue();
		toastStore.notify('Upcoming queue cleared', 'info');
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
	<div class="relative z-10 flex items-center gap-2 border-b border-line px-4 py-2.5 max-md:gap-1">
		<StatusChip size="sm">{upcomingCount} upcoming</StatusChip>
		<span class="flex-1"></span>
		<StartJam />
		<IconButton
			size="sm"
			icon={Shuffle}
			label="Toggle shuffle"
			active={playerStore.shuffleEnabled}
			aria-pressed={playerStore.shuffleEnabled}
			onclick={() => playerStore.toggleShuffle()}
		/>
		<Button
			variant="danger-ghost"
			size="sm"
			icon={Trash2}
			class="max-md:-mr-2"
			onclick={handleClearQueue}
		>
			Clear
		</Button>
	</div>

	<!-- A song keeps its entry when its source changes. Songs kept from a shared queue have none. -->
	<QueueRows
		{items}
		{current}
		playing={playerStore.isPlaying}
		label="Queue tracks"
		keyOf={(position) => items[position].entry ?? items[position]}
		onplay={(position) => playerStore.jumpToTrack(displayOrder[position])}
		onmove={move}
		onremove={remove}
		removable={(position) => !(position === current && playerStore.isPlaying)}
		dimmed={(position) => skipsAt(position) !== null}
	>
		{#snippet marks(position)}
			{@const item = items[position]}
			{@const rated = skipsAt(position)}
			{@const unplayable = playerStore.unplayableReasonFor(item)}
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
			<StatusChip size="xs">{sourceLabels[items[position].sourceType]}</StatusChip>
		{/snippet}
	</QueueRows>

	<p class="border-t border-line px-4 py-3 text-center font-mono text-xs text-muted">
		{upcomingCount} track{upcomingCount === 1 ? '' : 's'} upcoming
	</p>
{/if}
