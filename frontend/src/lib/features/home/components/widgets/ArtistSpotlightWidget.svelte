<!--
	One library artist up front. Narrow: their round picture, name and the
	way to their page. Wider: their photo printed in halftone (their
	initials on a dot field when there is none), their counts and a row of
	their albums; with "Show what's missing" on, the albums the library
	lacks from the discography already kept, never read from MusicBrainz
	here. A missing album's cover is asked for only when the server says
	there is one.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import ArtistImage from '$lib/media/ArtistImage.svelte';
	import {
		getLibraryAlbumsQuery,
		getLibraryArtistDetailQuery
	} from '$lib/features/library/queries/LibraryQueries.svelte';
	import type { AlbumView, ArtistView } from '$lib/features/library/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import CoverPlaceholder from '$lib/ui/CoverPlaceholder.svelte';
	import GapShelf from '$lib/ui/GapShelf.svelte';
	import HalftonePhoto from '$lib/ui/HalftonePhoto.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import StatRow from '$lib/ui/StatRow.svelte';
	import {
		albumHref,
		artistHrefOrNull,
		libraryAlbumHref,
		localArtistHref
	} from '$lib/utils/entityRoutes';
	import { getArtistGapQuery } from '../../queries/widgetData.svelte';
	import type { CustomWidgetProps } from './types';

	let { config, look }: CustomWidgetProps<'artist_spotlight'> = $props();

	const narrow = $derived(look === 'narrow');
	// on unless its maker turned it off, as the server reads it
	const showGap = $derived(config.show_gap ?? true);
	const wide = $derived(look === 'wide' || look === 'full');
	const artistQuery = getLibraryArtistDetailQuery(() => config.artist_id);
	const albumsQuery = getLibraryAlbumsQuery(
		() => ({ limit: 6, artistId: config.artist_id, sort: 'year', order: 'desc' }),
		() => !narrow
	);
	const gapQuery = getArtistGapQuery(
		() => config.artist_id,
		() => showGap && wide
	);

	// the photo counts as loaded for the artist record it loaded for, which
	// may be another id than the one the widget was saved with
	let loadedFor = $state<string | null>(null);

	const albums = $derived((albumsQuery.data?.items ?? []).slice(0, wide ? 6 : 3));
	const held = $derived(
		(albumsQuery.data?.items ?? []).map((album) => ({
			key: album.id,
			year: album.year ?? null,
			album
		}))
	);
	const missing = $derived(gapQuery.data?.missing[0] ?? null);

	const initials = (name: string) =>
		name
			.split(/\s+/)
			.filter((word) => /\p{L}|\p{N}/u.test(word))
			.slice(0, 2)
			.map((word) => Array.from(word)[0])
			.join('') || '?';
	const hrefOf = (artist: ArtistView) =>
		artistHrefOrNull(artist.artist_mbid) ?? localArtistHref(artist.id);
</script>

{#snippet heldCover(item: { album: AlbumView })}
	<AlbumImage
		albumId={item.album.id}
		mbid={item.album.release_group_mbid ?? ''}
		available={item.album.cover_available}
		artMissing={item.album.art_missing}
		alt=""
		size="sm"
		className="h-full w-full"
	/>
{/snippet}

<QueryBoundary query={artistQuery} what="this artist">
	{#snippet loading()}
		<div class="skeleton skeleton-shimmer h-40 w-full"></div>
	{/snippet}
	{#snippet children(artist)}
		{#if artist}
			{@render spotlight(artist)}
		{:else}
			<p class="text-sm text-muted">This artist isn't in your library.</p>
		{/if}
	{/snippet}
</QueryBoundary>

{#snippet spotlight(artist: ArtistView)}
	{@const href = hrefOf(artist)}
	<section class="dn-spot" data-look={look} aria-label={artist.name}>
		<a class="dn-spot__photo" {href} tabindex="-1" aria-hidden="true">
			{#if narrow}
				<ArtistImage
					mbid={artist.artist_mbid ?? ''}
					localId={artist.id}
					artMissing={artist.art_missing}
					alt=""
					size="full"
					rounded="full"
					className="h-full w-full"
				/>
			{:else}
				<HalftonePhoto
					loaded={loadedFor === artist.id}
					fallback={initials(artist.name)}
					fade="bottom"
				>
					<ArtistImage
						mbid={artist.artist_mbid ?? ''}
						localId={artist.id}
						artMissing={artist.art_missing}
						alt=""
						size="full"
						requestSize={500}
						rounded="none"
						showPlaceholder={false}
						className="h-full w-full bg-transparent!"
						onload={() => (loadedFor = artist.id)}
					/>
				</HalftonePhoto>
			{/if}
		</a>
		<div class="dn-spot__body">
			<h3 class="dn-spot__name"><a {href}>{artist.name}</a></h3>
			{#if !narrow}
				<StatRow
					label="{artist.name} in your library"
					stats={[
						{ label: artist.album_count === 1 ? 'Album' : 'Albums', value: artist.album_count },
						{ label: artist.track_count === 1 ? 'Track' : 'Tracks', value: artist.track_count }
					]}
				/>
				<!-- with what's missing shown, its shelf already holds their covers -->
				{#if albums.length > 0 && !(showGap && wide && missing)}
					<ul class="dn-spot__albums" aria-label="Albums by {artist.name}">
						{#each albums as album (album.id)}
							<li>
								<a href={libraryAlbumHref(album)} aria-label={album.title}>
									<AlbumImage
										albumId={album.id}
										mbid={album.release_group_mbid ?? ''}
										available={album.cover_available}
										artMissing={album.art_missing}
										alt=""
										size="full"
										requestSize={250}
										className="h-full w-full"
									/>
								</a>
							</li>
						{/each}
					</ul>
				{/if}
			{/if}
			{#if showGap && wide && gapQuery.data}
				{#if !gapQuery.data.listed}
					<p class="dn-spot__note">Their discography isn't read yet</p>
				{:else if missing}
					<GapShelf
						items={held}
						year={missing.year ?? null}
						label="Their albums on your shelves, with a space where {missing.title} would go"
						cover={heldCover}
					/>
					<a class="dn-spot__missing" href={albumHref(missing.release_group_mbid)}>
						<span class="dn-spot__missing-art">
							{#if missing.cover_url && !missing.art_missing}
								<AlbumImage
									customUrl={missing.cover_url}
									alt=""
									size="sm"
									className="h-full w-full"
								/>
							{:else}
								<CoverPlaceholder id={missing.release_group_mbid} name={missing.title} />
							{/if}
						</span>
						<span class="min-w-0">
							<span class="dn-spot__note">Missing</span>
							<span class="block truncate font-semibold">{missing.title}</span>
						</span>
					</a>
				{:else}
					<p class="dn-spot__note">Every album of theirs is here</p>
				{/if}
			{/if}
			<Button variant="caps-link" size="sm" {href}>Open artist</Button>
		</div>
	</section>
{/snippet}

<style>
	.dn-spot {
		display: grid;
		grid-template-columns: minmax(0, 14rem) minmax(0, 1fr);
		align-items: start;
		gap: 1.5rem;
	}
	.dn-spot[data-look='medium'] {
		grid-template-columns: 7.5rem minmax(0, 1fr);
		gap: 1rem;
	}
	.dn-spot[data-look='narrow'] {
		grid-template-columns: 4rem minmax(0, 1fr);
		align-items: center;
		gap: 0.875rem;
	}
	.dn-spot__photo {
		position: relative;
		display: block;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: 0.5rem;
	}
	.dn-spot[data-look='narrow'] .dn-spot__photo {
		border-radius: 9999px;
	}
	.dn-spot__photo :global(.dn-halftone) {
		position: absolute;
		inset: 0;
	}
	.dn-spot__body {
		display: grid;
		justify-items: start;
		gap: 0.875rem;
		min-width: 0;
	}
	.dn-spot__name {
		font-family: var(--font-display);
		font-size: clamp(1.75rem, 1rem + 2vw, 3rem);
		line-height: 0.95;
		text-transform: uppercase;
		color: var(--dn-title);
		overflow-wrap: anywhere;
		font-synthesis: none;
	}
	.dn-spot[data-look='narrow'] .dn-spot__name,
	.dn-spot[data-look='medium'] .dn-spot__name {
		font-size: 1.75rem;
	}
	.dn-spot__name a:hover {
		text-decoration: underline;
		text-underline-offset: 4px;
	}
	.dn-spot__albums {
		display: grid;
		grid-template-columns: repeat(6, minmax(0, 4.5rem));
		gap: 0.5rem;
	}
	.dn-spot[data-look='medium'] .dn-spot__albums {
		grid-template-columns: repeat(3, minmax(0, 4.5rem));
	}
	.dn-spot__albums a {
		display: block;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: 0.375rem;
	}
	.dn-spot__note {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-spot__missing {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-height: 2.75rem;
		font-size: 0.875rem;
	}
	.dn-spot__missing:hover .font-semibold {
		text-decoration: underline;
	}
	.dn-spot__missing-art {
		position: relative;
		width: 2.5rem;
		height: 2.5rem;
		flex-shrink: 0;
		overflow: hidden;
		border-radius: 0.375rem;
	}
</style>
