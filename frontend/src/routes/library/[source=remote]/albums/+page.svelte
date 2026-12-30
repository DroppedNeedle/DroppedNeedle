<script lang="ts">
	import { page } from '$app/state';
	import { untrack, type Component } from 'svelte';
	import {
		fetchRemoteAlbumTracks,
		getRemoteAlbumsInfiniteQuery,
		getRemoteFavoritesQuery,
		getRemoteFiltersQuery,
		getRemoteFoldersQuery,
		getRemoteGenresQuery,
		getRemoteMoodsQuery,
		getRemoteRecentQuery,
		getRemoteStatsQuery
	} from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { defaultSortOrder } from '$lib/features/remote-library/queries/remoteSources';
	import type { RemoteAlbum } from '$lib/features/remote-library/queries/types';
	import type { PlaybackMeta, QueueItem } from '$lib/features/player/playback/types';
	import { queueMenuItems } from '$lib/features/player/state/queueMenu';
	import { toastStore } from '$lib/stores/toast';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import MediaTileSkeleton from '$lib/media/MediaTileSkeleton.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import type { MenuItem } from '$lib/ui/ContextMenu.svelte';
	import { openGlobalPlaylistModal } from '$lib/features/playlists/state/playlistModal.svelte';
	import AlbumCarousel from '$lib/features/remote-library/components/AlbumCarousel.svelte';
	import LibraryFilterBar from '$lib/features/remote-library/components/LibraryFilterBar.svelte';
	import ListHeader from '$lib/features/remote-library/components/ListHeader.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import CardTitle from '$lib/ui/CardTitle.svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import VirtualRows from '$lib/ui/VirtualRows.svelte';
	import { getCoverUrl } from '$lib/utils/errorHandling';
	import { ListMusic, Play, Shuffle } from 'lucide-svelte';
	import { count } from '$lib/utils/formatting';
	import type { PageData } from './$types';

	const DECADES = ['2020s', '2010s', '2000s', '1990s', '1980s', '1970s', '1960s'];
	const LINE_PITCH = 320;

	let { data }: { data: PageData } = $props();
	const remote = $derived(data.remote);
	// The layout remounts the page for another server, so its first sort stands.
	const start = untrack(() => data.remote);
	const caps = $derived(remote.capabilities);
	const sorts = $derived(remote.sorts.albums);

	// Deep links: ?sort= picks a sort the server offers, ?search= starts a search.
	const urlSort = page.url.searchParams.get('sort');
	const initialSort =
		urlSort && start.sorts.albums.some((s) => s.value === urlSort)
			? urlSort
			: start.sorts.albums[0].value;
	const initialSearch = page.url.searchParams.get('search') ?? '';

	let sortBy = $state(initialSort);
	let sortOrder = $state(defaultSortOrder(start.sorts.albums, initialSort));
	let genre = $state('');
	let mood = $state('');
	let decade = $state('');
	let tag = $state('');
	let searchQuery = $state(initialSearch);
	let search = $state(initialSearch);
	let searchTimeout: ReturnType<typeof setTimeout> | undefined;

	type SourceAlbumModalComponent = Component<{
		open: boolean;
		sourceType: PageData['remote']['source'];
		album: RemoteAlbum | null;
		onclose: () => void;
	}>;
	let SourceAlbumModalComp = $state.raw<SourceAlbumModalComponent | null>(null);
	let selectedAlbum = $state<RemoteAlbum | null>(null);
	let detailOpen = $state(false);
	let playingId = $state<string | null>(null);
	let menuLoadingId = $state<string | null>(null);

	$effect(() => {
		if (!detailOpen || SourceAlbumModalComp) return;
		let cancelled = false;
		void import('$lib/features/remote-library/components/SourceAlbumModal.svelte')
			.then((mod) => {
				if (!cancelled) SourceAlbumModalComp = mod.default as SourceAlbumModalComponent;
			})
			.catch((error: unknown) => {
				if (cancelled) return;
				detailOpen = false;
				selectedAlbum = null;
				toastStore.fromError(error, 'Could not open the album dialog. Try again.');
			});
		return () => {
			cancelled = true;
		};
	});

	// Plex filters by mood and decade; Jellyfin by studio, year and tag from its facets.
	const albumParams = $derived({
		sort_by: sortBy,
		sort_order: sortOrder,
		genre: genre || undefined,
		...(caps.moods ? { mood: mood || undefined } : {}),
		...(caps.facets ? { studios: mood || undefined, tags: tag || undefined } : {}),
		...(caps.decades ? { decade: decade || undefined } : {}),
		...(caps.facets ? { year: decade ? parseInt(decade) || undefined : undefined } : {})
	});

	const albumsQuery = getRemoteAlbumsInfiniteQuery(
		() => remote.source,
		() => albumParams,
		() => search
	);
	const statsQuery = getRemoteStatsQuery(() => remote.source);
	const recentQuery = getRemoteRecentQuery(() => remote.source);
	const genresQuery = getRemoteGenresQuery(() => remote.source);
	const favoritesQuery = getRemoteFavoritesQuery(
		() => remote.source,
		() => caps.favorites
	);
	const moodsQuery = getRemoteMoodsQuery(
		() => remote.source,
		() => caps.moods
	);
	const filtersQuery = getRemoteFiltersQuery(
		() => remote.source,
		() => caps.facets
	);
	// The folder choice keys what is cached for this server elsewhere in the app.
	getRemoteFoldersQuery(() => caps.folders);

	const total = $derived(albumsQuery.data?.pages.at(-1)?.total ?? 0);
	const albums = $derived(albumsQuery.data?.pages.flatMap((p) => p.items) ?? []);
	const recentAlbums = $derived(recentQuery.data?.items ?? []);
	const favoriteAlbums = $derived(caps.favorites ? (favoritesQuery.data?.albums ?? []) : []);
	const moodChips = $derived(
		caps.moods ? (moodsQuery.data ?? []) : caps.facets ? filtersQuery.data?.studios : undefined
	);
	const decadeChips = $derived(
		caps.decades ? DECADES : caps.facets ? filtersQuery.data?.years.map(String) : undefined
	);
	const tagChips = $derived(caps.facets ? filtersQuery.data?.tags : undefined);

	const mbid = (album: RemoteAlbum) => album.release_group_mbid ?? undefined;
	const albumKey = (album: RemoteAlbum) => album.release_group_mbid || album.id;
	const meta = (album: RemoteAlbum): PlaybackMeta => ({
		albumId: albumKey(album),
		albumName: album.title,
		artistName: album.artist_name,
		coverUrl: album.image_url ?? null,
		artistId: album.artist_mbid ?? undefined
	});

	function handleSortChange(value: string) {
		if (value !== sortBy) {
			sortBy = value;
			sortOrder = defaultSortOrder(sorts, value);
		}
	}

	function handleSearch() {
		clearTimeout(searchTimeout);
		searchTimeout = setTimeout(() => (search = searchQuery), 300);
	}

	function openDetail(album: RemoteAlbum) {
		selectedAlbum = album;
		detailOpen = true;
	}

	async function quickPlay(album: RemoteAlbum, shuffle: boolean, e: Event) {
		e.stopPropagation();
		playingId = album.id;
		try {
			const tracks = await fetchRemoteAlbumTracks(remote.source, album.id);
			if (tracks.items.length === 0) return;
			remote.playAlbum(tracks.items, shuffle, {
				...meta(album),
				coverUrl: getCoverUrl(album.image_url ?? null, albumKey(album))
			});
		} catch (error) {
			toastStore.fromError(error, 'Playback failed');
		} finally {
			playingId = null;
		}
	}

	/** An album's songs for the queue, or none once it has said why there are none. */
	async function albumQueueItems(album: RemoteAlbum): Promise<QueueItem[]> {
		menuLoadingId = album.id;
		try {
			const tracks = await fetchRemoteAlbumTracks(remote.source, album.id);
			const items = remote.albumQueue(tracks.items, meta(album));
			if (items.length === 0) {
				toastStore.show({ message: 'No tracks found for this album', type: 'info' });
			}
			return items;
		} catch (error) {
			toastStore.fromError(error, 'Failed to load album tracks');
			return [];
		} finally {
			menuLoadingId = null;
		}
	}

	function albumMenu(album: RemoteAlbum): MenuItem[] {
		const disabled = menuLoadingId === album.id;
		return [
			...queueMenuItems(() => albumQueueItems(album), { disabled }),
			{
				label: 'Add to Playlist',
				icon: ListMusic,
				onclick: async () => {
					const items = await albumQueueItems(album);
					if (items.length > 0) openGlobalPlaylistModal(items);
				},
				disabled
			}
		];
	}
</script>

<svelte:head><title>{remote.label} Albums - DroppedNeedle</title></svelte:head>

<ListHeader
	{remote}
	kind="Albums"
	count={statsQuery.data ? count(statsQuery.data.total_albums ?? 0, 'album', 'albums') : null}
/>

<div class="space-y-8 px-4 pb-10 sm:px-6 lg:px-8">
	{#if recentAlbums.length > 0}
		<section>
			<SectionHead title="Recently played" as="h2" />
			<AlbumCarousel albums={recentAlbums} onopen={openDetail} />
		</section>
	{/if}

	{#if favoriteAlbums.length > 0}
		<section>
			<SectionHead title="Favorites" as="h2" />
			<AlbumCarousel albums={favoriteAlbums} onopen={openDetail} />
		</section>
	{/if}

	<section>
		<SectionHead title="All albums" as="h2" />
		<LibraryFilterBar
			bind:searchQuery
			onSearchInput={handleSearch}
			sortOptions={sorts}
			{sortBy}
			onSortChange={handleSortChange}
			{sortOrder}
			onToggleSortOrder={() => (sortOrder = sortOrder === 'asc' ? 'desc' : 'asc')}
			ascValue="asc"
			genres={genresQuery.data ?? []}
			selectedGenre={genre}
			onGenreChange={(value) => (genre = value)}
			moods={moodChips}
			selectedMood={moodChips ? mood : undefined}
			onMoodChange={moodChips ? (value) => (mood = value) : undefined}
			moodLabel={caps.moods ? 'Mood' : 'Studio'}
			decades={decadeChips}
			selectedDecade={decadeChips ? decade : undefined}
			onDecadeChange={decadeChips ? (value) => (decade = value) : undefined}
			tags={tagChips}
			selectedTag={tagChips ? tag : undefined}
			onTagChange={tagChips ? (value) => (tag = value) : undefined}
			resultCount={albumsQuery.isPending ? null : total}
			loading={albumsQuery.isPending}
		/>

		<QueryBoundary
			query={albumsQuery}
			what="{remote.label} albums"
			isEmpty={(d) => !d.pages[0]?.items.length}
		>
			{#snippet loading()}
				<div class="dn-list-grid">
					{#each Array(12) as _, i (i)}
						<MediaTileSkeleton kind="album" />
					{/each}
				</div>
			{/snippet}
			{#snippet empty()}
				<EmptyState
					icon={remote.icon}
					title={search ? 'No matching albums' : 'No albums found'}
					description={search
						? 'Try a different search term.'
						: `Make sure ${remote.label} is set up and has at least one music library.`}
				/>
			{/snippet}
			<VirtualRows
				count={albums.length}
				pitch={LINE_PITCH}
				layout="grid"
				label="{remote.label} albums"
				class="dn-list-grid"
			>
				{#snippet item(index)}
					{@const album = albums[index]}
					{#if album}
						<Card
							variant="raised"
							padding="none"
							as="article"
							class="rm-album-card group relative isolate h-full w-full transition-colors hover:border-edge hover:bg-neutral"
						>
							<div class="rm-card-art relative aspect-square shrink-0 overflow-hidden">
								<AlbumImage
									mbid={mbid(album) ?? album.id}
									customUrl={album.image_url ?? null}
									alt={album.title}
									size="full"
									requestSize={250}
									rounded="none"
									className="h-full w-full"
								/>
							</div>

							<div class="flex flex-1 flex-col gap-1.5 p-3">
								<CardTitle as="h3" class="text-sm leading-snug">
									<button
										type="button"
										class="rm-card-trigger line-clamp-2 min-h-10 w-full cursor-pointer text-left after:absolute after:inset-0 after:z-10 after:content-[''] focus-visible:outline-none"
										aria-label="Open {album.title}"
										onclick={() => openDetail(album)}
									>
										{album.title}
									</button>
								</CardTitle>
								<p class="min-h-4 truncate text-xs text-muted">{album.artist_name}</p>
								<div
									class="rm-card-meta mt-auto flex items-center gap-x-1.5 overflow-hidden pt-1 font-mono text-xs text-muted tabular-nums"
								>
									{#if album.year || album.track_count}
										<span class="min-w-0 truncate">
											{#if album.year}{album.year}{/if}{#if album.year && album.track_count}<span
													aria-hidden="true"
												>
													&nbsp;·&nbsp;
												</span>{/if}{#if album.track_count}{count(
													album.track_count,
													'track',
													'tracks'
												)}{/if}
										</span>
									{/if}
									{#if !album.release_group_mbid}
										<StatusChip tone="neutral" size="xs" class="ml-auto shrink-0">
											Unmatched
										</StatusChip>
									{/if}
								</div>
							</div>

							<div class="rm-card-overlay">
								<div class="rm-card-menu absolute top-2 right-2">
									<ContextMenu
										items={albumMenu(album)}
										position="end"
										size="xs"
										triggerVariant="neutral"
										label="More actions for {album.title}"
									/>
								</div>
								<div
									class="rm-card-play absolute right-2 bottom-2 flex items-center gap-1.5 opacity-0 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 [@media(hover:none)]:opacity-100"
								>
									<IconButton
										variant="neutral"
										size="sm"
										icon={Shuffle}
										label="Shuffle {album.title}"
										onclick={(e) => quickPlay(album, true, e)}
									/>
									<IconButton
										variant="primary"
										size="sm"
										icon={Play}
										label="Play {album.title}"
										class="[&_svg]:fill-current"
										loading={playingId === album.id}
										onclick={(e) => quickPlay(album, false, e)}
									/>
								</div>
							</div>
						</Card>
					{/if}
				{/snippet}
			</VirtualRows>

			{#if albumsQuery.hasNextPage}
				<div class="mt-6 flex justify-center">
					<Button
						variant="outline"
						loading={albumsQuery.isFetchingNextPage}
						onclick={() => void albumsQuery.fetchNextPage()}
					>
						Show more
					</Button>
				</div>
			{/if}
		</QueryBoundary>
	</section>
</div>

{#if SourceAlbumModalComp}
	<SourceAlbumModalComp
		bind:open={detailOpen}
		sourceType={remote.source}
		album={selectedAlbum}
		onclose={() => (selectedAlbum = null)}
	/>
{/if}

<style>
	.rm-card-art {
		border-radius: calc(var(--radius-box) - 1px) calc(var(--radius-box) - 1px) 0 0;
	}

	.rm-card-meta {
		min-height: 1.5rem;
	}

	.rm-card-overlay {
		position: absolute;
		inset: 0 0 auto 0;
		z-index: 20;
		aspect-ratio: 1;
		pointer-events: none;
	}
	.rm-card-overlay > * {
		pointer-events: auto;
	}

	:global(.rm-album-card) {
		isolation: isolate;
	}

	:global(.rm-album-card:has(.rm-card-trigger:focus-visible)) {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}

	@media (pointer: coarse) {
		.rm-card-menu :global(summary) {
			--size: 2.75rem;
			width: 2.75rem;
			height: 2.75rem;
		}
		.rm-card-play :global(.btn) {
			--size: 2.75rem;
			min-width: 2.75rem;
			min-height: 2.75rem;
		}
	}
</style>
