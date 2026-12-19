<!--
	A library album's tile. On the server view it carries where the album
	stands for the caller (In library, Waiting) or Add (Ask, when their adds
	wait); in an admin's nobody view, a tick to pick it and a menu with Add
	to someone's library and Remove from server.
-->
<script lang="ts">
	import { Music, Trash2, UserPlus } from 'lucide-svelte';
	import PlaceMark from '$lib/features/album/components/PlaceMark.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import AddToLibraryButton from './AddToLibraryButton.svelte';
	import type { LibraryView } from './LibraryViewSwitch.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import MediaTile from '$lib/media/MediaTile.svelte';
	import LibraryFormatBadge from './LibraryFormatBadge.svelte';
	import LocalIdentityBadge from './LocalIdentityBadge.svelte';
	import type { AlbumView } from '$lib/features/library/queries/types';
	import { libraryAlbumHref, localAlbumHref } from '$lib/utils/entityRoutes';
	import { trackCountLabel } from '$lib/utils/trackCount';

	interface Props {
		album: AlbumView;
		/** What kind of release it is ("Single", "Live"), shown after the track count. */
		kind?: string;
		/** The list's view; none is the caller's own library, which shows no marks. */
		view?: LibraryView;
		/** Nobody view: whether it is ticked, and its tick, Add for someone and Remove from server. */
		selected?: boolean;
		onselect?: (selected: boolean) => void;
		onaddfor?: () => void;
		onremove?: () => void;
	}

	let { album, kind, view, selected = false, onselect, onaddfor, onremove }: Props = $props();
	const marked = $derived(view === 'server' && album.place !== 'not_held');
	let href = $derived(album.unowned_count ? localAlbumHref(album.id) : libraryAlbumHref(album));
</script>

<MediaTile
	title={album.title}
	titleAs="h2"
	{href}
	label="Open {album.title}"
	class="w-full shrink-0"
>
	{#snippet art()}
		<AlbumImage
			albumId={album.id}
			mbid={album.release_group_mbid ?? ''}
			available={album.cover_available}
			artMissing={album.art_missing}
			alt={album.title}
			size="full"
			requestSize={250}
			className="w-full h-full"
		/>
	{/snippet}
	<!-- One line for year and artist, cut letter by letter at the cover's
	     width; count and kind share a line and wrap only when short of room. -->
	{#snippet meta()}
		{#if album.year}{album.year}{:else}Unknown{/if}
		{#if album.artist_name}
			<span class="mr-1" aria-hidden="true">·</span>{album.artist_name}
		{/if}
	{/snippet}
	<!-- A copy missing tracks says how many on a line of its own, under the
	     count: a tile is too narrow for both on one. -->
	{#snippet footer()}
		<p class="flex flex-wrap items-center gap-x-1 font-mono text-xs leading-tight text-muted">
			<Music class="size-3 shrink-0" aria-hidden="true" />
			<span class="whitespace-nowrap">
				{trackCountLabel(album.track_count, album.expected_track_count)}
			</span>
			{#if kind}
				<span class="whitespace-nowrap"><span aria-hidden="true" class="mr-1">·</span>{kind}</span>
			{/if}
		</p>
		{#if album.unowned_count}
			<p class="mt-0.5 pl-4 font-mono text-xs leading-tight text-muted">
				{album.unowned_count} missing
			</p>
		{/if}
	{/snippet}
	{#snippet overlay()}
		<div class="absolute top-2 right-2 z-10">
			<LibraryFormatBadge format={album.format} bitrate={album.bit_rate} />
		</div>
		{#if view === 'nobody'}
			<input
				type="checkbox"
				class="checkbox checkbox-sm absolute top-2 left-2 z-10 bg-base-100"
				aria-label="Pick {album.title}"
				checked={selected}
				onchange={(event) => onselect?.(event.currentTarget.checked)}
			/>
			<div class="absolute right-2 bottom-2 z-10">
				<ContextMenu
					label="Actions for {album.title}"
					size="xs"
					items={[
						{ label: "Add to someone's library...", icon: UserPlus, onclick: () => onaddfor?.() },
						{
							label: 'Remove from server...',
							icon: Trash2,
							className: 'text-error',
							onclick: () => onremove?.()
						}
					]}
				/>
			</div>
		{:else if marked && album.place === 'on_server'}
			<AddToLibraryButton
				title={album.title}
				albumId={album.id}
				class="absolute bottom-2 left-2 z-10"
			/>
		{:else if marked}
			<PlaceMark place={album.place} class="absolute bottom-2 left-2 z-10" />
		{:else if album.identity_state === 'local_only'}
			<LocalIdentityBadge
				state={album.identity_state}
				releaseMbid={album.release_mbid}
				subject="album"
				compact
				className="absolute bottom-2 left-2 z-10"
			/>
		{/if}
	{/snippet}
</MediaTile>
