<!--
	The player's drawer: Queue, Lyrics and Sound as tabs of one panel on
	the right, full height above the player bar. While a shared queue has the
	player, the first tab is that one's. The Lyrics tab stays available while a
	track is loaded so track changes never kick listeners back to Queue. One
	close button, named for the tab showing.
-->
<script lang="ts">
	import type { Component } from 'svelte';
	import { Ban, Check, Download, LoaderCircle, Plus, X } from 'lucide-svelte';
	import {
		isStationItem,
		playingStation,
		steerRadio
	} from '$lib/features/player/playback/launchRadio';
	import { createKeepActions, keepTargetFor } from '$lib/features/player/state/keepTrack.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		clearOfPlayer,
		type PlayerDrawerTab
	} from '$lib/features/player/state/playerDrawer.svelte';
	import { getLyricsQuery } from '$lib/features/player/queries/lyrics.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { navidromeFolderScope } from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import SideDrawer from '$lib/ui/SideDrawer.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import QueueList from '$lib/features/player/components/QueueList.svelte';
	import type { LyricAgent, LyricLayer, LyricLine } from '$lib/features/player/queries/types';

	interface Props {
		open: boolean;
		tab: PlayerDrawerTab;
		onclose: () => void;
		/** Yield while the mobile Now Playing sheet owns the overlay on phones. */
		suppressed?: boolean;
	}

	let { open = $bindable(), tab = $bindable(), onclose, suppressed = false }: Props = $props();

	const lyricsQuery = getLyricsQuery(
		() => playerStore.nowPlaying,
		() => authStore.user?.id,
		() => navidromeFolderScope(authStore.user?.id)
	);
	const hasNowPlaying = $derived(playerStore.nowPlaying !== null);

	// A queue that is not the person's own brings its name and what the tab shows.
	const shared = $derived(playerStore.shared);
	const shown = $derived<PlayerDrawerTab>(tab === 'lyrics' && !hasNowPlaying ? 'queue' : tab);
	const tabs = $derived<TabItem<PlayerDrawerTab>[]>([
		{ id: 'queue', label: shared?.name ?? 'Queue', count: playerStore.upcomingQueueLength || null },
		...(hasNowPlaying ? [{ id: 'lyrics' as const, label: 'Lyrics' }] : []),
		{ id: 'eq', label: 'Sound' }
	]);
	const title = $derived({ queue: shared?.name ?? 'Queue', lyrics: 'Lyrics', eq: 'Sound' }[shown]);
	const closeLabel = $derived(`Close ${shared && shown === 'queue' ? title : title.toLowerCase()}`);

	const onStation = $derived(playingStation() !== null);
	const stationItem = $derived.by(() => {
		const item = onStation ? playerStore.currentQueueItem : null;
		return item && isStationItem(item) ? item : null;
	});
	const scoutItem = $derived.by(() => {
		if (stationItem) return null;
		const item = playerStore.currentQueueItem;
		return item?.djMode === 'scout' ? item : null;
	});
	const actionableItem = $derived(stationItem ?? scoutItem);
	const reason = $derived(stationItem?.reason ?? null);
	const bySound = $derived(!!reason?.seed_track_id);
	const steerable = $derived(stationItem?.sourceType === 'local' && !!stationItem.trackSourceId);
	const keepWhat = $derived(keepTargetFor(actionableItem, Boolean(scoutItem)));
	const keepActions = createKeepActions();
	const kept = $derived(keepActions.isKept(keepWhat));
	let steering = $state<'more_like' | 'not_this' | null>(null);

	// Lazy-load heavy LyricsView and EqView chunks strictly when their tab opens
	// so neither bloats the initial Home bundle.
	type LyricsViewComponent = Component<{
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
		trackKey?: string | number;
		trackName?: string;
		artistName?: string;
	}>;
	type EqViewComponent = Component<Record<string, never>>;

	let LazyLyricsView = $state.raw<LyricsViewComponent | null>(null);
	let LazyEqView = $state.raw<EqViewComponent | null>(null);

	$effect(() => {
		if (!open || suppressed) return;
		if (shown === 'lyrics' && !LazyLyricsView) {
			void import('$lib/features/player/components/LyricsView.svelte').then((mod) => {
				LazyLyricsView = mod.default;
			});
		} else if (shown === 'eq' && !LazyEqView) {
			void import('$lib/features/player/components/EqView.svelte').then((mod) => {
				LazyEqView = mod.default;
			});
		}
	});

	async function steer(kind: 'more_like' | 'not_this'): Promise<void> {
		if (!stationItem || steering) return;
		steering = kind;
		try {
			await steerRadio(kind, stationItem);
		} finally {
			steering = null;
		}
	}

	function close(): void {
		open = false;
		onclose();
	}
</script>

<SideDrawer
	bind:open={
		() => open && !suppressed,
		(next) => {
			if (!next && !suppressed) open = false;
		}
	}
	label={title}
	{closeLabel}
	bottom={clearOfPlayer()}
	playerDrawer
	onclose={close}
>
	<Tabs
		{tabs}
		selected={shown}
		onselect={(id) => (tab = id)}
		label="Player"
		idPrefix="player-drawer"
		look="caps"
		class="w-full flex-nowrap border-b border-line pr-2 pl-5"
		panelClass="flex min-h-0 flex-1 flex-col"
	>
		{#snippet aside()}
			<IconButton size="sm" icon={X} label={closeLabel} class="ml-auto" onclick={close} />
		{/snippet}
		{#if shown === 'queue'}
			{#if (stationItem && (bySound || reason || steerable || keepWhat)) || (scoutItem && keepWhat)}
				<div class="flex flex-col gap-2 border-b border-line bg-base-300 px-4 py-3 sm:hidden">
					{#if stationItem && (bySound || reason)}
						<p class="flex flex-wrap items-center gap-1.5 text-xs text-muted">
							{#if bySound}<Tape look="embossed" size="sm">Found by sound</Tape>{/if}
							{#if reason}<span>{reason.line}</span>{/if}
						</p>
					{:else if scoutItem?.djTrace}
						<p class="flex flex-wrap items-center gap-1.5 text-xs text-muted">
							<Tape look="embossed" size="sm">Scout</Tape>
							<span>{scoutItem.djTrace}</span>
						</p>
					{/if}
					{#if steerable || keepWhat}
						<div class="flex flex-wrap gap-2">
							{#if steerable}
								<Button
									variant="neutral"
									size="sm"
									class="min-h-11 flex-1"
									icon={Plus}
									loading={steering === 'more_like'}
									disabled={steering !== null}
									onclick={() => void steer('more_like')}
								>
									More like this
								</Button>
								<Button
									variant="neutral"
									size="sm"
									class="min-h-11 flex-1"
									icon={Ban}
									loading={steering === 'not_this'}
									disabled={steering !== null}
									onclick={() => void steer('not_this')}
								>
									Not this
								</Button>
							{:else if keepWhat}
								<Button
									variant="primary"
									size="sm"
									class="min-h-11"
									icon={kept ? Check : keepWhat.addLocalAlbum ? Plus : Download}
									disabled={kept}
									onclick={() => keepActions.trigger(actionableItem, keepWhat)}
								>
									{#if keepWhat.addLocalAlbum}
										{kept
											? authStore.restricted
												? 'Requested'
												: 'Added'
											: authStore.restricted
												? 'Ask to add'
												: 'Add to my library'}
									{:else}
										{kept ? 'Requested' : 'Keep'}
									{/if}
								</Button>
							{/if}
						</div>
					{/if}
				</div>
			{/if}
			{#if shared}<shared.Panel />{:else}<QueueList oncleared={close} />{/if}
		{:else if shown === 'lyrics'}
			{#if LazyLyricsView}
				<LazyLyricsView
					lyricsText={lyricsQuery.data?.text ?? ''}
					lines={lyricsQuery.data?.lines ?? []}
					agents={lyricsQuery.data?.agents ?? []}
					layers={lyricsQuery.data?.layers ?? []}
					isSynced={lyricsQuery.data?.is_synced ?? false}
					isLoading={lyricsQuery.isLoading}
					hasError={lyricsQuery.isError}
					currentTime={playerStore.progress}
					isPlaying={playerStore.isPlaying}
					isSeekable={playerStore.isSeekable && !shared?.locked}
					onseek={(seconds) => playerStore.seekTo(seconds)}
					getPlaybackTime={() => playerStore.currentPosition()}
					trackKey={playerStore.playId}
					trackName={playerStore.nowPlaying?.trackName ?? ''}
					artistName={playerStore.nowPlaying?.artistName ?? ''}
				/>
			{:else}
				<div class="flex flex-1 items-center justify-center p-6">
					<LoaderCircle class="motion-keep size-5 animate-spin text-primary" aria-hidden="true" />
				</div>
			{/if}
		{:else}
			<div class="min-h-0 flex-1 overflow-y-auto">
				{#if LazyEqView}
					<LazyEqView />
				{:else}
					<div class="flex items-center justify-center p-8">
						<LoaderCircle class="motion-keep size-5 animate-spin text-primary" aria-hidden="true" />
					</div>
				{/if}
			</div>
		{/if}
	</Tabs>
</SideDrawer>
