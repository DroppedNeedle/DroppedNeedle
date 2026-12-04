<!--
	The tab strip shared by the Favourites pages (Albums, Artists, Tracks),
	reading each type's real count from the library stats query and omitting
	counts until stats have loaded.
-->
<script lang="ts">
	import { Disc3, Music, User } from 'lucide-svelte';
	import PageTabs, { type PageTab } from '$lib/ui/PageTabs.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { getLibraryStatsQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import type { FavoriteTabId } from './favoriteTab';

	interface Props {
		current: FavoriteTabId;
		/** Layout only: margin. */
		class?: string;
	}

	let { current, class: className = 'mb-4' }: Props = $props();

	const statsQuery = getLibraryStatsQuery();

	const tabs = $derived<PageTab[]>([
		{
			id: 'albums',
			label: 'Albums',
			icon: Disc3,
			href: withBasePath('/library/favorites/albums'),
			count: statsQuery.data?.favorite_albums ?? null
		},
		{
			id: 'artists',
			label: 'Artists',
			icon: User,
			href: withBasePath('/library/favorites/artists'),
			count: statsQuery.data?.favorite_artists ?? null
		},
		{
			id: 'tracks',
			label: 'Tracks',
			icon: Music,
			href: withBasePath('/library/favorites/tracks'),
			count: statsQuery.data?.favorite_tracks ?? null
		}
	]);
</script>

<PageTabs {tabs} {current} label="Favourite types" class={className} />
