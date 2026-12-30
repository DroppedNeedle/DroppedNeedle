<script lang="ts">
	import type { Album, EnrichmentSource } from '$lib/features/album/queries/types';
	import { albumHref } from '$lib/utils/entityRoutes';
	import { libraryStore } from '$lib/stores/library';
	import { createRequestAlbumMutation } from '$lib/features/downloads/queries/DownloadMutations.svelte';
	import { formatListenCount } from '$lib/utils/formatting';
	import { getListenTitle } from '$lib/features/search/queries/enrichment';
	import { Download, Music2 } from 'lucide-svelte';
	import AddToLibraryButton from '$lib/features/library/components/AddToLibraryButton.svelte';
	import PlaceMark from './PlaceMark.svelte';
	import { mayPlay, notMine, placeOf } from '$lib/features/library/state/place';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import LibraryBadge from './LibraryBadge.svelte';
	import AlbumCardOverlay from './AlbumCardOverlay.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';

	interface Props {
		album: Album;
		enrichmentSource?: EnrichmentSource;
		onadded?: (() => void) | undefined;
		onremoved?: (() => void) | undefined;
		onenrichmentrequest?: (() => void) | undefined;
		/** Pass false for the first cards on screen. */
		lazy?: boolean;
	}

	let {
		album = $bindable(),
		enrichmentSource = null,
		onadded = undefined,
		onremoved = undefined,
		onenrichmentrequest = undefined,
		lazy = true
	}: Props = $props();

	let listenTitle = $derived(getListenTitle(enrichmentSource, 'album'));

	let requesting = $state(false);

	const albumRequest = createRequestAlbumMutation();

	let inLibrary = $derived(
		libraryStore.isInLibrary(album.musicbrainz_id) || album.in_library || false
	);
	let isRequested = $derived(
		!inLibrary && (album.requested || libraryStore.isRequested(album.musicbrainz_id))
	);
	let isLocalOnly = $derived(Boolean(album.local_id && album.local_id === album.musicbrainz_id));
	// On the server but not the caller's: Add (or Ask), no download. With no
	// place the source is the server's own holdings, read as theirs.
	let place = $derived(placeOf({ place: album.place, in_library: inLibrary }));

	async function handleRequest(e: Event) {
		e.stopPropagation();
		requesting = true;
		try {
			const result = await albumRequest
				.mutateAsync({
					release_group_mbid: album.musicbrainz_id,
					artist_name: album.artist ?? undefined,
					album_title: album.title,
					year: album.year ?? undefined,
					made_from: 'album_page'
				})
				.catch(() => null);
			if (result?.success) {
				onadded?.();
			}
		} finally {
			requesting = false;
		}
	}

	function handleDeleted() {
		album.in_library = false;
		album.requested = false;
		album = album;
		onremoved?.();
	}

	function getTypeBadgeClass(type: string): string {
		const lower = type.toLowerCase();
		if (lower.includes('ep')) return 'badge-warning';
		if (lower.includes('single')) return 'badge-info';
		if (lower.includes('compilation')) return 'badge-secondary';
		if (lower.includes('live')) return 'badge-error';
		return 'badge-ghost';
	}
</script>

<MediaTile
	title={album.title}
	titleAs="h2"
	href={albumHref(album.musicbrainz_id)}
	label="Open {album.title}"
	onintent={isLocalOnly ? undefined : onenrichmentrequest}
	class="w-full shrink-0"
>
	{#snippet art()}
		<AlbumImage
			albumId={album.local_id ?? undefined}
			mbid={isLocalOnly ? '' : album.musicbrainz_id}
			customUrl={album.cover_url}
			remoteUrl={album.album_thumb_url ?? null}
			artMissing={album.art_missing}
			alt={album.title}
			size="full"
			requestSize={250}
			{lazy}
			responsiveSizes="(max-width: 639px) calc(50vw - 2.5rem), (max-width: 1023px) calc(25vw - 2rem), 200px"
			className="w-full h-full"
		/>
	{/snippet}
	{#snippet meta()}
		{#if album.year}{album.year}{:else}Unknown{/if}
		{#if album.artist}
			<span class="mr-1" aria-hidden="true">·</span>{album.artist}
		{/if}
	{/snippet}
	{#snippet footer()}
		{#if album.listen_count != null}
			{#if enrichmentSource === 'listenbrainz'}
				<span
					class="badge badge-sm border-0 bg-listenbrainz/15 text-listenbrainz"
					title={listenTitle}
				>
					LB {formatListenCount(album.listen_count, true)}
				</span>
			{:else}
				<span class="badge badge-sm badge-ghost" title={listenTitle}>
					<Music2 class="inline h-3 w-3" />
					{formatListenCount(album.listen_count, true)}
				</span>
			{/if}
		{/if}
	{/snippet}
	{#snippet overlay()}
		{#if inLibrary && !isLocalOnly && mayPlay(place)}
			<AlbumCardOverlay
				mbid={album.musicbrainz_id}
				albumName={album.title}
				artistName={album.artist || 'Unknown'}
				coverUrl={album.cover_url ?? album.album_thumb_url ?? null}
				artistId={album.artist_id ?? undefined}
			/>
		{/if}
		<div class="absolute top-2 left-2 z-20 flex flex-col items-start gap-1">
			{#if album.type_info && album.type_info !== 'Album'}
				<span class="badge badge-sm {getTypeBadgeClass(album.type_info)}">{album.type_info}</span>
			{/if}
			{#if !isLocalOnly}
				{#if notMine(place)}
					<PlaceMark {place} class={place === 'on_server' ? 'max-sm:hidden' : ''} />
				{:else if inLibrary}
					<LibraryBadge
						status="library"
						musicbrainzId={album.musicbrainz_id}
						albumTitle={album.title}
						artistName={album.artist || 'Unknown'}
						ondeleted={handleDeleted}
					/>
				{:else if isRequested}
					<LibraryBadge
						status="requested"
						musicbrainzId={album.musicbrainz_id}
						albumTitle={album.title}
						artistName={album.artist || 'Unknown'}
						ondeleted={handleDeleted}
					/>
				{/if}
			{/if}
		</div>
		{#if place === 'on_server'}
			{#if album.local_id}
				<AddToLibraryButton
					title={album.title}
					albumId={album.local_id}
					class="absolute bottom-2 left-2 z-20"
				/>
			{/if}
		{:else if !inLibrary && !isRequested}
			<IconButton
				variant="primary"
				shape="square"
				size="sm"
				icon={Download}
				label="Request {album.title}"
				loading={requesting}
				class="absolute bottom-2 left-2 z-20 opacity-0 transition-opacity duration-150 group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100"
				onclick={handleRequest}
			/>
		{/if}
	{/snippet}
</MediaTile>
