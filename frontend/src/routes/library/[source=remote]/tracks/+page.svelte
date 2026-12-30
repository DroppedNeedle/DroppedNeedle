<script lang="ts">
	import { page } from '$app/state';
	import { untrack } from 'svelte';
	import Button from '$lib/ui/Button.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import {
		fetchRemoteTracksPage,
		getRemoteTracksQuery
	} from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { defaultSortOrder } from '$lib/features/remote-library/queries/remoteSources';
	import type { RemoteTrack } from '$lib/features/remote-library/queries/types';
	import { withPlayedFrom } from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { queueMenuItems, songNamed } from '$lib/features/player/state/queueMenu';
	import { toastStore } from '$lib/stores/toast';
	import { createLibraryTrackLoader } from '$lib/features/remote-library/state/libraryTrackLoader.svelte';
	import TrackPlayCell from '$lib/media/TrackPlayCell.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import LibraryFilterBar from '$lib/features/remote-library/components/LibraryFilterBar.svelte';
	import { count, formatDurationSec } from '$lib/utils/formatting';
	import { reveal } from '$lib/actions/reveal';
	import { Play, Shuffle, LoaderCircle } from 'lucide-svelte';
	import ListHeader from '$lib/features/remote-library/components/ListHeader.svelte';
	import Pager from '$lib/features/remote-library/components/Pager.svelte';
	import type { PageData } from './$types';

	const PAGE_SIZE = 48;

	let { data }: { data: PageData } = $props();
	const remote = $derived(data.remote);
	const fromLibrary = (tracks: RemoteTrack[]) =>
		withPlayedFrom(remote.queue(tracks), { kind: 'library' });
	// The layout remounts the page for another server, so its first sort stands.
	const start = untrack(() => data.remote);
	const sorts = $derived(remote.sorts.tracks);

	const initialSearch = page.url.searchParams.get('search') ?? '';
	let currentPage = $state(0);
	let sortBy = $state(start.sorts.tracks?.[0]?.value ?? '');
	let sortOrder = $state<'asc' | 'desc'>('asc');
	let searchQuery = $state(initialSearch);
	let search = $state(initialSearch);
	let searchTimeout: ReturnType<typeof setTimeout> | undefined;

	const listParams = $derived({
		search,
		...(sorts ? { sort_by: sortBy, sort_order: sortOrder } : {})
	});
	const tracksQuery = getRemoteTracksQuery(
		() => remote.source,
		() => ({ ...listParams, limit: PAGE_SIZE, offset: currentPage * PAGE_SIZE })
	);
	const items = $derived(tracksQuery.data?.items ?? []);
	const total = $derived(tracksQuery.data?.total ?? 0);
	const totalPages = $derived(Math.ceil(total / PAGE_SIZE));
	const playableTracks = $derived(items.filter((t) => remote.playKey(t) !== null));

	const loader = createLibraryTrackLoader<RemoteTrack>(
		{
			fetchPage: async (limit, offset, signal) =>
				fetchRemoteTracksPage(remote.source, { ...listParams, limit, offset }, signal),
			buildQueue: (tracks) => fromLibrary(tracks),
			pageSize: PAGE_SIZE,
			resolveShuffleStartIndex: (tracks, requestedIndex, queue) => {
				const key = tracks[requestedIndex] ? remote.playKey(tracks[requestedIndex]) : null;
				const queueIndex = key ? queue.findIndex((item) => item.trackSourceId === key) : -1;
				return queueIndex >= 0 ? queueIndex : 0;
			}
		},
		playerStore.appendQueueSilent,
		playerStore.playQueue,
		playerStore.regenerateShuffleOrder,
		(message, type) => toastStore.show({ message, type })
	);

	// Another page, sort or search stops a background play-all load.
	$effect(() => {
		void listParams;
		void currentPage;
		return () => loader.abort();
	});

	function goToPage(next: number) {
		currentPage = next;
		window.scrollTo({ top: 0, behavior: 'smooth' });
	}

	function handleSortChange(value: string) {
		if (value !== sortBy && sorts) {
			sortBy = value;
			sortOrder = defaultSortOrder(sorts, value);
		}
		currentPage = 0;
	}

	function toggleSortOrder() {
		sortOrder = sortOrder === 'asc' ? 'desc' : 'asc';
		currentPage = 0;
	}

	function handleSearchInput() {
		clearTimeout(searchTimeout);
		searchTimeout = setTimeout(() => {
			currentPage = 0;
			search = searchQuery;
		}, 300);
	}

	function playTrack(track: RemoteTrack) {
		loader.abort();
		const queue = fromLibrary(playableTracks);
		if (queue.length === 0) return;
		const queueIndex = queue.findIndex((q) => q.trackSourceId === remote.playKey(track));
		playerStore.playQueue(queue, queueIndex >= 0 ? queueIndex : 0, false);
	}

	function getTrackMenuItems(track: RemoteTrack) {
		return queueMenuItems(() => fromLibrary([track]), {
			disabled: remote.playKey(track) === null,
			say: songNamed(track.title)
		});
	}

	function isCurrentTrack(track: RemoteTrack): boolean {
		const key = remote.playKey(track);
		return (
			Boolean(playerStore.nowPlaying) &&
			key !== null &&
			playerStore.currentQueueItem?.trackSourceId === key &&
			playerStore.currentQueueItem?.sourceType === remote.source
		);
	}
</script>

<svelte:head><title>{remote.label} Tracks - DroppedNeedle</title></svelte:head>

<ListHeader
	{remote}
	kind="Tracks"
	count={tracksQuery.data ? count(total, 'track', 'tracks') : null}
/>

<div class="px-4 pb-10 sm:px-6 lg:px-8">
	<LibraryFilterBar
		bind:searchQuery
		onSearchInput={handleSearchInput}
		placeholder="Search tracks"
		ariaLabel="Search tracks"
		sortOptions={sorts ?? undefined}
		sortBy={sorts ? sortBy : undefined}
		onSortChange={sorts ? handleSortChange : undefined}
		sortOrder={sorts ? sortOrder : undefined}
		onToggleSortOrder={sorts ? toggleSortOrder : undefined}
		ascValue="asc"
		resultCount={tracksQuery.isPending ? null : total}
		loading={tracksQuery.isPending}
	/>

	<QueryBoundary query={tracksQuery} what="{remote.label} tracks">
		{#snippet loading()}
			<div class="rounded-box border border-line bg-base-200 p-4 sm:p-5">
				<div class="flex flex-col gap-3">
					{#each Array(12) as _, i (i)}
						<div class="flex items-center gap-3 py-1">
							<div class="skeleton skeleton-shimmer h-4 w-7 shrink-0"></div>
							<div class="skeleton skeleton-shimmer h-4 flex-1"></div>
							<div class="skeleton skeleton-shimmer hidden h-4 w-32 md:block"></div>
							<div class="skeleton skeleton-shimmer hidden h-4 w-40 lg:block"></div>
							<div
								class="skeleton skeleton-shimmer ml-auto hidden h-4 w-12 shrink-0 sm:block"
							></div>
						</div>
					{/each}
				</div>
			</div>
		{/snippet}
		{#snippet empty()}
			<EmptyState
				icon={remote.icon}
				title={search ? 'No matches' : 'No tracks yet'}
				description={search
					? 'Try another search term.'
					: `Add music to ${remote.label} to see tracks here.`}
			/>
		{/snippet}
		{#snippet children(tracks)}
			{#if playableTracks.length > 0}
				<div class="mb-4 flex flex-wrap items-center gap-2">
					{#if loader.loading}
						<Button
							variant="danger-outline"
							size="sm"
							onclick={() => loader.abort()}
							aria-label="Stop loading tracks"
						>
							<LoaderCircle class="h-3.5 w-3.5 animate-spin motion-keep" aria-hidden="true" />
							{loader.progressText ?? 'Loading tracks'}
						</Button>
					{:else}
						<Button
							variant="primary"
							size="sm"
							icon={Play}
							class="[&_svg]:fill-current"
							onclick={() => loader.playAll(tracks.items, tracks.total)}
							aria-label="Play all tracks"
						>
							Play All
						</Button>
						<Button
							variant="outline"
							size="sm"
							icon={Shuffle}
							onclick={() => loader.shuffleAll(tracks.items, tracks.total)}
							aria-label="Shuffle all tracks"
						>
							Shuffle
						</Button>
					{/if}
				</div>
			{/if}

			<div class="overflow-hidden rounded-box border border-line bg-base-200" use:reveal>
				<table class="table table-sm w-full table-fixed">
					<thead>
						<tr class="border-b border-line font-mono text-xs tracking-wider text-muted uppercase">
							<th scope="col" class="rm-col-icon w-12 px-1 text-center">#</th>
							<th scope="col">Title</th>
							<th scope="col" class="hidden md:table-cell">Artist</th>
							<th scope="col" class="hidden lg:table-cell">Album</th>
							<th scope="col" class="hidden w-16 text-right sm:table-cell">Time</th>
							<th scope="col" class="rm-col-icon w-12 px-1 text-right">
								<span class="sr-only">Actions</span>
							</th>
						</tr>
					</thead>
					<tbody class="divide-y divide-line">
						{#each tracks.items as track, i (track.id)}
							{@const current = isCurrentTrack(track)}
							{@const playing = current && playerStore.isPlaying}
							{@const paused = current && !playerStore.isPlaying}
							{@const playable = remote.playKey(track) !== null}
							<tr
								class="group transition-colors {current
									? 'bg-selected'
									: playable
										? 'hover:bg-neutral'
										: 'text-muted'}"
							>
								<td class="px-1 text-center">
									<div class="flex items-center justify-center">
										<TrackPlayCell
											index={i + 1}
											{playing}
											{paused}
											{playable}
											label={`Play ${track.title}`}
											pauseLabel={`Pause ${track.title}`}
											onclick={() => (current ? playerStore.togglePlay() : playTrack(track))}
										/>
									</div>
								</td>
								<td class="overflow-hidden">
									<span class="block truncate text-sm font-medium {current ? 'text-primary' : ''}">
										{track.title}
									</span>
									<span class="block truncate text-xs text-muted md:hidden">
										{track.artist_name}{#if track.duration_secs}<span
												class="sm:hidden"
												aria-hidden="true"
											>
												&nbsp;·&nbsp;
											</span><span class="font-mono tabular-nums sm:hidden">
												{formatDurationSec(track.duration_secs)}
											</span>{/if}
									</span>
								</td>
								<td class="hidden overflow-hidden md:table-cell">
									<span class="block truncate text-sm {current ? 'text-primary' : 'text-muted'}">
										{track.artist_name}
									</span>
								</td>
								<td class="hidden overflow-hidden lg:table-cell">
									<span class="block truncate text-sm text-muted">{track.album_name}</span>
								</td>
								<td class="hidden text-right sm:table-cell">
									<span
										class="font-mono text-sm tabular-nums {current ? 'text-primary' : 'text-muted'}"
									>
										{formatDurationSec(track.duration_secs ?? 0)}
									</span>
								</td>
								<td class="px-1 text-right">
									<div
										class="rm-menu flex items-center justify-end gap-1 opacity-0 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 [@media(hover:none)]:opacity-100"
									>
										<ContextMenu
											items={getTrackMenuItems(track)}
											position="end"
											size="xs"
											label="More actions for {track.title}"
										/>
									</div>
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>

			<Pager page={currentPage} pages={totalPages} ongo={goToPage} />
		{/snippet}
	</QueryBoundary>
</div>

<style>
	@media (pointer: coarse) {
		.rm-col-icon {
			width: 3.5rem;
		}
		.rm-menu :global(summary) {
			width: 2.75rem;
			height: 2.75rem;
		}
	}
</style>
