<!--
	Pinned playlists: the playlists the person picked, in their order, from
	the one playlist list read. One playlist is the Playlists page's
	horizontal card (its mosaic, name, song count, Play and Shuffle); several
	are a shelf of mosaic tiles. A playlist that has gone, or that the viewer
	may not read, is left out.
-->
<script lang="ts">
	import Card from '$lib/ui/Card.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import PlaylistMosaic from '$lib/media/PlaylistMosaic.svelte';
	import PlaylistPlayButtons from '$lib/features/playlists/components/PlaylistPlayButtons.svelte';
	import {
		getPlaylistListV3Query,
		type PlaylistListItemV3
	} from '$lib/features/playlists/queries/PlaylistV3Queries.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import ShelfRow from '$lib/ui/ShelfRow.svelte';
	import WidgetShelf from '$lib/ui/WidgetShelf.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { customTitle } from '../../state/widgets';
	import type { CustomWidgetProps } from './types';

	let { config, look, rows, perRow }: CustomWidgetProps<'playlist_shelf'> = $props();

	type Readable = Extract<PlaylistListItemV3, { name: string }>;

	const query = getPlaylistListV3Query(() => true);
	const picked = (all: PlaylistListItemV3[]): Readable[] =>
		config.playlist_ids.flatMap((id) => {
			const found = all.find((playlist) => playlist.id === id);
			return found && !found.is_redacted && 'name' in found ? [found as Readable] : [];
		});
	const songs = (count: number) => `${count} song${count === 1 ? '' : 's'}`;
	const href = (playlist: Readable) => withBasePath(`/playlists/${playlist.id}`);
</script>

{#snippet tile(playlist: Readable)}
	<MediaTile title={playlist.name} href={href(playlist)} class="w-full">
		{#snippet art()}
			<PlaylistMosaic
				playlistId={playlist.id}
				coverUrls={playlist.cover_urls}
				customCoverUrl={playlist.custom_cover_url ?? null}
				size="w-full h-full"
				rounded="rounded-none"
			/>
		{/snippet}
		{#snippet meta()}{songs(playlist.track_count)}{/snippet}
	</MediaTile>
{/snippet}

{#snippet row(playlist: Readable, i: number)}
	<ShelfRow
		number={i + 1}
		title={playlist.name}
		href={href(playlist)}
		byline={songs(playlist.track_count)}
	>
		{#snippet art()}
			<PlaylistMosaic
				playlistId={playlist.id}
				coverUrls={playlist.cover_urls}
				customCoverUrl={playlist.custom_cover_url ?? null}
				size="w-full h-full"
				rounded="rounded-none"
			/>
		{/snippet}
	</ShelfRow>
{/snippet}

<section>
	<SectionHead title={customTitle(config)} href={withBasePath('/playlists')} />
	<QueryBoundary {query} what="your playlists">
		{#snippet loading()}
			<div class="skeleton skeleton-shimmer h-28 w-full"></div>
		{/snippet}
		{#snippet children(all)}
			{@const playlists = picked(all)}
			{#if playlists.length === 0}
				<p class="text-sm text-muted">This playlist is gone.</p>
			{:else if playlists.length === 1}
				{@const playlist = playlists[0]}
				<Card variant="bordered" padding="sm" as="article">
					<div class="dn-pin" data-look={look}>
						<a class="dn-pin__art" href={href(playlist)} tabindex="-1" aria-hidden="true">
							<PlaylistMosaic
								playlistId={playlist.id}
								coverUrls={playlist.cover_urls}
								customCoverUrl={playlist.custom_cover_url ?? null}
								size="w-full h-full"
								rounded="rounded-md"
							/>
						</a>
						<div class="min-w-0">
							<h3 class="dn-pin__name"><a href={href(playlist)}>{playlist.name}</a></h3>
							<p class="dn-pin__count">{songs(playlist.track_count)}</p>
						</div>
						<PlaylistPlayButtons {playlist} />
					</div>
				</Card>
			{:else}
				<WidgetShelf
					items={playlists}
					key={(playlist) => playlist.id}
					{look}
					{rows}
					across={perRow}
					{tile}
					{row}
					label="Pinned playlists"
				/>
			{/if}
		{/snippet}
	</QueryBoundary>
</section>

<style>
	.dn-pin {
		display: grid;
		grid-template-columns: 7rem minmax(0, 1fr) auto;
		align-items: center;
		gap: 1rem;
	}
	.dn-pin[data-look='narrow'] {
		grid-template-columns: minmax(0, 1fr);
	}
	.dn-pin__art {
		display: block;
		aspect-ratio: 1;
	}
	.dn-pin__name {
		font-family: var(--font-display);
		font-size: 1.75rem;
		line-height: 1;
		text-transform: uppercase;
		overflow-wrap: anywhere;
		font-synthesis: none;
	}
	.dn-pin__name a:hover {
		text-decoration: underline;
		text-underline-offset: 3px;
	}
	.dn-pin__count {
		margin-top: 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>
