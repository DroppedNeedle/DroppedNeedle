<script lang="ts">
	import { goto } from '$app/navigation';
	import { withBasePath } from '$lib/utils/basePath';
	import { getLibraryStatsQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import { firstFavoriteTab } from '$lib/features/library/components/favoriteTab';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';

	const statsQuery = getLibraryStatsQuery();

	let redirected = false;
	$effect(() => {
		if (redirected) return;
		if (statsQuery.data === undefined && !statsQuery.isError) return;
		redirected = true;
		void goto(withBasePath(`/library/favorites/${firstFavoriteTab(statsQuery.data)}`), {
			replaceState: true
		});
	});
</script>

<svelte:head><title>Favourites - DroppedNeedle</title></svelte:head>

<ListPageHeader
	title="Favourites"
	ticket="DN / CC 3.2 - FAV"
	backHref={withBasePath('/library')}
	backLabel="Back to library"
/>

<div class="px-4 pb-10 sm:px-6 lg:px-8">
	<div class="mb-4 flex gap-2">
		<div class="skeleton h-11 w-28 rounded-lg"></div>
		<div class="skeleton h-11 w-28 rounded-lg"></div>
		<div class="skeleton h-11 w-28 rounded-lg"></div>
	</div>
	<div class="dn-list-grid">
		{#each Array(14) as _, i (`skeleton-${i}`)}
			<div class="skeleton aspect-square w-full rounded-lg"></div>
		{/each}
	</div>
</div>
