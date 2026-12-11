<!--
	One genre as a big print tile, with how much of the library carries it
	and, given the room, a few of its albums. Everything comes from the
	library itself: its genre list and its albums tagged with the genre.
-->
<script lang="ts">
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import GenreTile from '$lib/features/genre/components/GenreTile.svelte';
	import { libraryAlbumHref } from '$lib/utils/entityRoutes';
	import Button from '$lib/ui/Button.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { getLibraryGenresQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import { getLibraryShelfQuery } from '../../queries/widgetData.svelte';
	import type { CustomWidgetProps } from './types';

	let { config, look }: CustomWidgetProps<'genre_spotlight'> = $props();

	const roomy = $derived(look !== 'narrow');
	const genresQuery = getLibraryGenresQuery();
	// the quarter look shows no albums, so it reads none
	const albumsQuery = getLibraryShelfQuery(
		() => ({
			widget: 'library_shelf',
			entity: 'albums',
			sort: 'recently_added',
			genre: config.genre
		}),
		() => roomy
	);

	const key = $derived(config.genre.toLocaleLowerCase());
	const genre = $derived(
		genresQuery.data?.find((entry) => entry.name.toLocaleLowerCase() === key) ?? null
	);
	const albums = $derived(
		albumsQuery.data?.entity === 'albums' ? albumsQuery.data.albums.slice(0, 4) : []
	);
	const plural = (n: number, word: string) => `${n.toLocaleString()} ${word}${n === 1 ? '' : 's'}`;
</script>

<section class="dn-genre-spot" aria-label={config.genre}>
	<GenreTile name={genre?.name ?? config.genre} class="dn-genre-spot__tile" />
	<p class="dn-genre-spot__count">
		{#if genre}
			{plural(genre.album_count, 'album')}<span aria-hidden="true">&nbsp;·&nbsp;</span>{plural(
				genre.track_count,
				'track'
			)}
		{:else if genresQuery.data}
			Not in the library now
		{:else}
			&nbsp;
		{/if}
	</p>
	{#if roomy && albums.length > 0}
		<ul class="dn-genre-spot__albums" aria-label="{config.genre} albums">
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
	<Button
		variant="caps-link"
		size="sm"
		href={withBasePath(`/genre?name=${encodeURIComponent(config.genre)}`)}
	>
		Open genre
	</Button>
</section>

<style>
	.dn-genre-spot {
		display: grid;
		justify-items: start;
		gap: 0.75rem;
	}
	.dn-genre-spot :global(.dn-genre-spot__tile) {
		width: 100%;
		min-height: 7rem;
	}
	.dn-genre-spot__count {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-genre-spot__albums {
		display: grid;
		grid-template-columns: repeat(4, minmax(0, 1fr));
		gap: 0.5rem;
		width: 100%;
	}
	.dn-genre-spot__albums a {
		display: block;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: 0.375rem;
	}
</style>
