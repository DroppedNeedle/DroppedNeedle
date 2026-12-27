<script lang="ts">
	import { goto } from '$app/navigation';
	import { libraryCoverPath } from '$lib/features/library/queries/LocalV3Adapters';
	import SmartPlaylistEditor from '$lib/features/playlists/components/SmartPlaylistEditor.svelte';
	import SmartPlaylistHeader from '$lib/features/playlists/components/SmartPlaylistHeader.svelte';
	import SmartPlaylistTracks from '$lib/features/playlists/components/SmartPlaylistTracks.svelte';
	import {
		createDeleteSmartPlaylistMutation,
		formatSmartPlaylistSort,
		getSmartPlaylistQuery,
		getSmartTracksQuery
	} from '$lib/features/playlists/queries/smart.svelte';
	import { createSmartQueue } from '$lib/features/playlists/state/smartQueue.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import type { PageProps } from './$types';

	let { params }: PageProps = $props();
	const definition = getSmartPlaylistQuery(() => params.id);
	const matches = getSmartTracksQuery(() => params.id);
	const remove = createDeleteSmartPlaylistMutation();
	const queue = createSmartQueue();
	$effect(() => () => queue.abort());

	const currentId = $derived(authStore.user?.id + '/' + params.id);
	let editingId = $state<string | null>(null);
	let deleteOpen = $state(false);
	let deleteTarget = $state<{ id: string; revision: number; userId: string }>();

	const tracks = $derived(matches.data?.pages.flatMap((page) => page.items) ?? []);
	const total = $derived(matches.data?.pages[0]?.total ?? definition.data?.track_count ?? null);
	// Use server summary covers on first paint; fall back to first-page track covers only if empty.
	const coverUrls = $derived.by(() => {
		const summaryCovers = definition.data?.cover_urls ?? [];
		if (summaryCovers.length > 0) return summaryCovers;
		const albums: string[] = [];
		const urls: string[] = [];
		for (const track of tracks) {
			if (urls.length === 4) break;
			if (albums.includes(track.album_id)) continue;
			const url = libraryCoverPath(track.album_id, track.art_missing);
			if (url) {
				albums.push(track.album_id);
				urls.push(url);
			}
		}
		return urls;
	});

	function playFrom(index: number) {
		const next = matches.data?.pages.at(-1)?.next_cursor ?? null;
		void queue.playFrom(params.id, { tracks, next }, index);
	}

	function playAll() {
		if (definition.data?.sort === 'random' && matches.data) {
			playFrom(0);
			return;
		}
		void queue.play(params.id);
	}

	function shuffleAll() {
		if (definition.data?.sort === 'random' && matches.data) {
			playFrom(0);
			return;
		}
		void queue.shuffle(params.id);
	}

	async function confirmDelete() {
		if (!deleteTarget) return;
		await remove.mutateAsync(deleteTarget);
		await goto(withBasePath('/playlists'));
	}
</script>

<svelte:head>
	<title>{definition.data?.name ?? 'Smart playlist'} - DroppedNeedle</title>
</svelte:head>

<QueryBoundary query={definition} what="this smart playlist">
	{#snippet loading()}
		<div class="mx-auto w-full max-w-7xl space-y-6 px-4 pt-6 pb-10 sm:px-6 lg:px-8">
			<div class="flex flex-col gap-6 md:flex-row md:items-end">
				<div class="skeleton size-48 shrink-0 rounded-box md:size-56"></div>
				<div class="min-w-0 flex-1 space-y-3">
					<div class="skeleton h-4 w-28"></div>
					<div class="skeleton h-12 w-3/4 max-w-lg"></div>
					<div class="skeleton h-4 w-64 max-w-full"></div>
					<div class="flex flex-wrap gap-2 pt-2">
						<div class="skeleton h-10 w-28 rounded-field"></div>
						<div class="skeleton h-10 w-28 rounded-field"></div>
					</div>
				</div>
			</div>
			<PaperPanel>
				<div class="divide-y divide-line p-4">
					{#each Array(6) as _, i (`smart-page-skel-${i}`)}
						<div class="flex items-center gap-3 py-3">
							<div class="skeleton size-10 shrink-0 rounded"></div>
							<div class="min-w-0 flex-1 space-y-1.5">
								<div class="skeleton h-3.5 w-48 max-w-full"></div>
								<div class="skeleton h-3 w-32 max-w-full"></div>
							</div>
							<div class="skeleton h-3 w-10 shrink-0"></div>
						</div>
					{/each}
				</div>
			</PaperPanel>
		</div>
	{/snippet}
	{#snippet children(playlist)}
		<SmartPlaylistHeader
			{playlist}
			{coverUrls}
			{total}
			starting={queue.starting}
			onplay={playAll}
			onshuffle={shuffleAll}
			onedit={() => (editingId = currentId)}
			ondelete={() => {
				const userId = authStore.user?.id;
				if (!userId) return;
				deleteTarget = { id: playlist.id, revision: playlist.revision, userId };
				deleteOpen = true;
			}}
		/>
		<div class="mx-auto w-full max-w-7xl px-4 pb-10 sm:px-6 lg:px-8">
			<QueryBoundary
				query={matches}
				what="the matching songs"
				isEmpty={(data) => data.pages[0]?.items.length === 0}
			>
				{#snippet loading()}
					<PaperPanel>
						<div class="divide-y divide-line p-4">
							{#each Array(6) as _, i (`smart-tracks-skel-${i}`)}
								<div class="flex items-center gap-3 py-3">
									<div class="skeleton size-10 shrink-0 rounded"></div>
									<div class="min-w-0 flex-1 space-y-1.5">
										<div class="skeleton h-3.5 w-48 max-w-full"></div>
										<div class="skeleton h-3 w-32 max-w-full"></div>
									</div>
									<div class="skeleton h-3 w-10 shrink-0"></div>
								</div>
							{/each}
						</div>
					</PaperPanel>
				{/snippet}
				{#snippet empty()}
					<PaperPanel>
						<p class="px-6 py-10 text-center text-sm">No tracks match these rules yet.</p>
					</PaperPanel>
				{/snippet}
				<SmartPlaylistTracks
					{tracks}
					sortLabel={formatSmartPlaylistSort(playlist.sort, playlist.order)}
					hasMore={matches.hasNextPage}
					loadingMore={matches.isFetchingNextPage}
					loadMoreError={matches.isFetchNextPageError}
					onmore={() => void matches.fetchNextPage()}
					onplay={playFrom}
				/>
			</QueryBoundary>
		</div>
		{#if editingId === currentId}
			<SmartPlaylistEditor
				{playlist}
				onclose={() => (editingId = null)}
				oncreated={(saved) =>
					void goto(withBasePath('/playlists/smart/' + encodeURIComponent(saved.id)))}
			/>
		{/if}
		<ConfirmDialog
			bind:open={deleteOpen}
			title="Delete smart playlist"
			message={`Delete "${playlist.name}"? Your songs and ratings stay.`}
			confirmLabel="Delete"
			tone="danger"
			onconfirm={confirmDelete}
		/>
	{/snippet}
</QueryBoundary>
