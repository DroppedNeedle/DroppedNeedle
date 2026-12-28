<script lang="ts">
	import { page } from '$app/state';
	import { untrack } from 'svelte';
	import EmptyState from '$lib/ui/EmptyState.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { getRemoteArtistsQuery } from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { defaultSortOrder } from '$lib/features/remote-library/queries/remoteSources';
	import SourceArtistCard from '$lib/features/remote-library/components/SourceArtistCard.svelte';
	import ArtistCardSkeleton from '$lib/features/artist/components/ArtistCardSkeleton.svelte';
	import LibraryFilterBar from '$lib/features/remote-library/components/LibraryFilterBar.svelte';
	import { artistHrefOrNull } from '$lib/utils/entityRoutes';
	import { count } from '$lib/utils/formatting';
	import { reveal } from '$lib/actions/reveal';
	import ListHeader from '$lib/features/remote-library/components/ListHeader.svelte';
	import Pager from '$lib/features/remote-library/components/Pager.svelte';
	import type { PageData } from './$types';

	const PAGE_SIZE = 48;

	let { data }: { data: PageData } = $props();
	const remote = $derived(data.remote);
	// The layout remounts the page for another server, so its first sort stands.
	const start = untrack(() => data.remote);
	const sorts = $derived(remote.sorts.artists);

	const initialSearch = page.url.searchParams.get('search') ?? '';
	let currentPage = $state(0);
	let sortBy = $state(start.sorts.artists?.[0]?.value ?? '');
	let sortOrder = $state<'asc' | 'desc'>('asc');
	let searchQuery = $state(initialSearch);
	let search = $state(initialSearch);
	let searchTimeout: ReturnType<typeof setTimeout> | undefined;

	const artistsQuery = getRemoteArtistsQuery(
		() => remote.source,
		() => ({
			limit: PAGE_SIZE,
			offset: currentPage * PAGE_SIZE,
			search,
			...(sorts ? { sort_by: sortBy, sort_order: sortOrder } : {})
		})
	);
	const total = $derived(artistsQuery.data?.total ?? 0);
	const totalPages = $derived(Math.ceil(total / PAGE_SIZE));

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
</script>

<svelte:head><title>{remote.label} Artists - DroppedNeedle</title></svelte:head>

<ListHeader
	{remote}
	kind="Artists"
	count={artistsQuery.data ? count(total, 'artist', 'artists') : null}
/>

<div class="px-4 pb-10 sm:px-6 lg:px-8">
	<LibraryFilterBar
		bind:searchQuery
		onSearchInput={handleSearchInput}
		placeholder="Search artists"
		ariaLabel="Search artists"
		sortOptions={sorts ?? undefined}
		sortBy={sorts ? sortBy : undefined}
		onSortChange={sorts ? handleSortChange : undefined}
		sortOrder={sorts ? sortOrder : undefined}
		onToggleSortOrder={sorts ? toggleSortOrder : undefined}
		ascValue="asc"
		resultCount={artistsQuery.isPending ? null : total}
		loading={artistsQuery.isPending}
	/>

	<QueryBoundary query={artistsQuery} what="{remote.label} artists">
		{#snippet loading()}
			<div class="rounded-box border border-line bg-base-200 p-4 sm:p-5">
				<div class="dn-list-grid">
					{#each Array(12) as _, i (i)}
						<ArtistCardSkeleton />
					{/each}
				</div>
			</div>
		{/snippet}
		{#snippet empty()}
			<EmptyState
				icon={remote.icon}
				title={search ? 'No results found' : 'No artists found'}
				description={search
					? 'Try a different search term.'
					: `Make sure ${remote.label} has music in its library.`}
			/>
		{/snippet}
		{#snippet children(artists)}
			<div class="rounded-box border border-line bg-base-200 p-4 sm:p-5" use:reveal>
				<div class="dn-list-grid">
					{#each artists.items as artist (artist.id)}
						<SourceArtistCard
							name={artist.name}
							imageUrl={artist.image_url}
							mbid={artist.artist_mbid}
							href={artistHrefOrNull(artist.artist_mbid) ?? undefined}
							albumCount={artist.album_count ?? undefined}
						/>
					{/each}
				</div>
			</div>

			<Pager page={currentPage} pages={totalPages} ongo={goToPage} />
		{/snippet}
	</QueryBoundary>
</div>
