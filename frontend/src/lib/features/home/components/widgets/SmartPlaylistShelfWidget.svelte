<!--
	Smart playlists: the person's own lists that fill themselves, in the
	order they picked, from the one smart list read, each with up to four
	covers, its rule and its song count. A list that has gone is left out.
-->
<script lang="ts">
	import { summarizeRuleGroup } from '$lib/features/library/state/rules/summary';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import PlaylistMosaic from '$lib/media/PlaylistMosaic.svelte';
	import {
		getSmartPlaylistsQuery,
		type SmartPlaylist
	} from '$lib/features/playlists/queries/smart.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import ShelfRow from '$lib/ui/ShelfRow.svelte';
	import WidgetShelf from '$lib/ui/WidgetShelf.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { customTitle } from '../../state/widgets';
	import type { CustomWidgetProps } from './types';

	let { config, look, rows, perRow }: CustomWidgetProps<'smart_playlist_shelf'> = $props();

	const query = getSmartPlaylistsQuery();
	const picked = (all: SmartPlaylist[]): SmartPlaylist[] =>
		config.smart_playlist_ids.flatMap((id) => all.filter((list) => list.id === id));
	const facts = (list: SmartPlaylist) =>
		`${list.track_count.toLocaleString()} ${list.track_count === 1 ? 'track' : 'tracks'} · ${summarizeRuleGroup(list.rule_group, list.artist_names)}`;
	const href = (list: SmartPlaylist) => withBasePath(`/playlists/smart/${list.id}`);
</script>

{#snippet tile(list: SmartPlaylist)}
	<MediaTile title={list.name} href={href(list)} class="w-full">
		{#snippet art()}
			<PlaylistMosaic
				playlistId={list.id}
				coverUrls={list.cover_urls}
				size="w-full h-full"
				rounded="rounded-none"
			/>
		{/snippet}
		{#snippet meta()}{facts(list)}{/snippet}
	</MediaTile>
{/snippet}

{#snippet row(list: SmartPlaylist, i: number)}
	<ShelfRow number={i + 1} title={list.name} href={href(list)} byline={facts(list)}>
		{#snippet art()}
			<PlaylistMosaic
				playlistId={list.id}
				coverUrls={list.cover_urls}
				size="w-full h-full"
				rounded="rounded-none"
			/>
		{/snippet}
	</ShelfRow>
{/snippet}

<section>
	<SectionHead title={customTitle(config)} href={withBasePath('/playlists')} />
	<QueryBoundary {query} what="your smart playlists">
		{#snippet loading()}
			<div class="skeleton skeleton-shimmer h-28 w-full"></div>
		{/snippet}
		{#snippet children(all)}
			{@const lists = picked(all)}
			{#if lists.length === 0}
				<p class="text-sm text-muted">This smart playlist is gone.</p>
			{:else}
				<WidgetShelf
					items={lists}
					key={(list) => list.id}
					{look}
					{rows}
					across={perRow}
					{tile}
					{row}
					label="Smart playlists"
				/>
			{/if}
		{/snippet}
	</QueryBoundary>
</section>
