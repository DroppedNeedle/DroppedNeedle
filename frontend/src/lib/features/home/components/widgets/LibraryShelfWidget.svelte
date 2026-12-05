<!--
	A library shelf: the library's albums, artists or tracks in the order
	and through the filters its maker chose, its head carrying the filter as
	a chip ("FLAC · 2025-2026"). It reads one page of 24 and shows what its
	rows hold. An empty filter says so.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import LibraryAlbumCard from '$lib/features/library/components/LibraryAlbumCard.svelte';
	import type { AlbumView, ArtistView, TrackView } from '$lib/features/library/queries/types';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import ShelfRow from '$lib/ui/ShelfRow.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import WidgetShelf from '$lib/ui/WidgetShelf.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import {
		artistHrefOrNull,
		libraryAlbumHref,
		localAlbumHref,
		localArtistHref
	} from '$lib/utils/entityRoutes';
	import { getLibraryShelfQuery } from '../../queries/widgetData.svelte';
	import { customTitle } from '../../state/widgets';
	import type { CustomWidgetProps } from './types';

	let { config, look, rows, perRow }: CustomWidgetProps<'library_shelf'> = $props();

	const query = getLibraryShelfQuery(() => config);

	// The filter in a few words: format, release years and genre.
	const filter = $derived(
		[
			config.format?.toUpperCase() ??
				(config.lossless === true ? 'Lossless' : config.lossless === false ? 'Lossy' : null),
			config.year_from && config.year_to
				? config.year_from === config.year_to
					? String(config.year_from)
					: `${config.year_from}-${config.year_to}`
				: config.year_from
					? `From ${config.year_from}`
					: config.year_to
						? `To ${config.year_to}`
						: null,
			config.genre ?? null
		]
			.filter(Boolean)
			.join(' · ')
	);
	const seeAll = $derived(withBasePath(`/library/${config.entity}`));
	const artistHref = (artist: ArtistView) =>
		artistHrefOrNull(artist.artist_mbid) ?? localArtistHref(artist.id);
</script>

{#snippet albumTile(album: AlbumView)}
	<LibraryAlbumCard {album} />
{/snippet}

{#snippet albumRow(album: AlbumView, i: number)}
	<ShelfRow
		number={i + 1}
		title={album.title}
		href={libraryAlbumHref(album)}
		byline={album.artist_name}
	>
		{#snippet art()}
			<AlbumImage
				albumId={album.id}
				mbid={album.release_group_mbid ?? ''}
				available={album.cover_available}
				artMissing={album.art_missing}
				alt=""
				size="sm"
				className="h-full w-full"
			/>
		{/snippet}
	</ShelfRow>
{/snippet}

{#snippet artistTile(artist: ArtistView)}
	<MediaTile kind="artist" title={artist.name} href={artistHref(artist)} class="w-full">
		{#snippet art()}
			<ArtistImage
				mbid={artist.artist_mbid ?? ''}
				localId={artist.id}
				artMissing={artist.art_missing}
				alt={artist.name}
				size="full"
				className="h-full w-full"
			/>
		{/snippet}
		{#snippet meta()}{artist.album_count} album{artist.album_count === 1 ? '' : 's'}{/snippet}
	</MediaTile>
{/snippet}

{#snippet artistRow(artist: ArtistView, i: number)}
	<ShelfRow
		number={i + 1}
		title={artist.name}
		href={artistHref(artist)}
		byline="{artist.album_count} album{artist.album_count === 1 ? '' : 's'}"
		round
	>
		{#snippet art()}
			<ArtistImage
				mbid={artist.artist_mbid ?? ''}
				localId={artist.id}
				artMissing={artist.art_missing}
				alt=""
				size="sm"
				className="h-full w-full"
			/>
		{/snippet}
	</ShelfRow>
{/snippet}

{#snippet trackTile(track: TrackView)}
	<MediaTile title={track.title} href={localAlbumHref(track.album_id)} class="w-full">
		{#snippet art()}
			<AlbumImage
				albumId={track.album_id}
				artMissing={track.art_missing}
				alt={track.album_title}
				size="full"
				className="h-full w-full"
			/>
		{/snippet}
		{#snippet meta()}{track.artist_name}{/snippet}
	</MediaTile>
{/snippet}

{#snippet trackRow(track: TrackView, i: number)}
	<ShelfRow
		number={i + 1}
		title={track.title}
		href={localAlbumHref(track.album_id)}
		byline={track.artist_name}
	>
		{#snippet art()}
			<AlbumImage
				albumId={track.album_id}
				artMissing={track.art_missing}
				alt=""
				size="sm"
				className="h-full w-full"
			/>
		{/snippet}
	</ShelfRow>
{/snippet}

<section>
	<SectionHead title={customTitle(config)} href={seeAll}>
		{#snippet chips()}
			{#if filter}<StatusChip size="xs">{filter}</StatusChip>{/if}
		{/snippet}
	</SectionHead>
	<QueryBoundary {query} what="this shelf">
		{#snippet loading()}
			<div class="skeleton skeleton-shimmer h-40 w-full"></div>
		{/snippet}
		{#snippet children(shelf)}
			{#if shelf.entity === 'albums'}
				{#if shelf.albums.length === 0}
					<p class="text-sm text-muted">No albums match.</p>
				{:else}
					<WidgetShelf
						items={shelf.albums}
						key={(album) => album.id}
						{look}
						{rows}
						across={perRow}
						tile={albumTile}
						row={albumRow}
					/>
				{/if}
			{:else if shelf.entity === 'artists'}
				{#if shelf.artists.length === 0}
					<p class="text-sm text-muted">No artists yet.</p>
				{:else}
					<WidgetShelf
						items={shelf.artists}
						key={(artist) => artist.id}
						{look}
						{rows}
						across={perRow}
						tile={artistTile}
						row={artistRow}
					/>
				{/if}
			{:else if shelf.tracks.length === 0}
				<p class="text-sm text-muted">No tracks match.</p>
			{:else}
				<WidgetShelf
					items={shelf.tracks}
					key={(track) => track.id}
					{look}
					{rows}
					across={perRow}
					tile={trackTile}
					row={trackRow}
				/>
			{/if}
		{/snippet}
	</QueryBoundary>
</section>
