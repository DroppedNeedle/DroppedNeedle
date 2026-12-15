<!--
	The player's drawer: Queue, Lyrics and Sound as tabs of one panel on
	the right, full height above the player bar. While a shared queue has the
	player, the first tab is that one's. The Lyrics tab is there
	only while the track has lyrics; a drawer left on it shows the queue
	until it has. One close button, named for the tab showing.
-->
<script lang="ts">
	import { X } from 'lucide-svelte';
	import SavedQueuesDialog from './SavedQueuesDialog.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		clearOfPlayer,
		type PlayerDrawerTab
	} from '$lib/features/player/state/playerDrawer.svelte';
	import { getLyricsQuery } from '$lib/features/player/queries/lyrics.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { navidromeFolderScope } from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import SideDrawer from '$lib/ui/SideDrawer.svelte';
	import Tabs, { type TabItem } from '$lib/ui/Tabs.svelte';
	import QueueList from '$lib/features/player/components/QueueList.svelte';
	import LyricsView from '$lib/features/player/components/LyricsView.svelte';
	import EqView from '$lib/features/player/components/EqView.svelte';

	interface Props {
		open: boolean;
		tab: PlayerDrawerTab;
		onclose: () => void;
	}

	let { open = $bindable(), tab = $bindable(), onclose }: Props = $props();
	let savedOpen = $state(false);
	$effect(() => {
		if (!open || playerStore.shared || !authStore.user) savedOpen = false;
	});

	const lyricsQuery = getLyricsQuery(
		() => playerStore.nowPlaying,
		() => authStore.user?.id,
		() => navidromeFolderScope(authStore.user?.id)
	);
	const hasLyrics = $derived(lyricsQuery.isSuccess && lyricsQuery.data !== null);

	// A queue that is not the person's own brings its name and what the tab shows.
	const shared = $derived(playerStore.shared);
	const shown = $derived<PlayerDrawerTab>(tab === 'lyrics' && !hasLyrics ? 'queue' : tab);
	const tabs = $derived<TabItem<PlayerDrawerTab>[]>([
		{ id: 'queue', label: shared?.name ?? 'Queue', count: playerStore.upcomingQueueLength || null },
		...(hasLyrics ? [{ id: 'lyrics' as const, label: 'Lyrics' }] : []),
		{ id: 'eq', label: 'Sound' }
	]);
	const title = $derived({ queue: shared?.name ?? 'Queue', lyrics: 'Lyrics', eq: 'Sound' }[shown]);
	const closeLabel = $derived(`Close ${shared && shown === 'queue' ? title : title.toLowerCase()}`);

	function close(): void {
		open = false;
		onclose();
	}
</script>

<SideDrawer bind:open label={title} {closeLabel} bottom={clearOfPlayer()} onclose={() => onclose()}>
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
			{#if shared}
				<shared.Panel />
			{:else}
				{#if authStore.user}
					<Button
						size="sm"
						variant="ghost"
						class="self-start m-2"
						onclick={() => (savedOpen = true)}
					>
						Saved queues
					</Button>
				{/if}
				<QueueList oncleared={close} />
			{/if}
		{:else if shown === 'lyrics'}
			<LyricsView
				lyricsText={lyricsQuery.data?.text ?? ''}
				lines={lyricsQuery.data?.lines ?? []}
				isSynced={lyricsQuery.data?.is_synced ?? false}
				isLoading={lyricsQuery.isFetching}
				hasError={lyricsQuery.isError}
				currentTime={playerStore.progress}
				trackName={playerStore.nowPlaying?.trackName ?? ''}
				artistName={playerStore.nowPlaying?.artistName ?? ''}
			/>
		{:else}
			<div class="min-h-0 flex-1 overflow-y-auto">
				<EqView />
			</div>
		{/if}
	</Tabs>
</SideDrawer>

{#if savedOpen && open && !shared && authStore.user}
	{#key authStore.user.id}
		<SavedQueuesDialog onclose={() => (savedOpen = false)} />
	{/key}
{/if}
