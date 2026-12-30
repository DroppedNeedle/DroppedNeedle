<!--
	A library album's tile. On the server view it carries where the album
	stands for the caller (In library, Waiting) or Add (Ask, when their adds
	wait); in Select mode unowned tiles carry a tick instead of Add; in an
	admin's nobody view, a tick to pick it and a menu with Add to someone's
	library and Remove from server.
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
		/** Whether the tile shows a selection checkbox (defaults to true in nobody view). */
		selectable?: boolean;
		/** True while bulk Select mode is active in the server view. */
		selecting?: boolean;
		/** Whether this album is ticked. */
		selected?: boolean;
		onselect?: (selected: boolean, shiftKey: boolean) => void;
		onaddfor?: () => void;
		onremove?: () => void;
	}

	let {
		album,
		kind,
		view,
		selectable,
		selecting = false,
		selected = false,
		onselect,
		onaddfor,
		onremove
	}: Props = $props();

	const canSelect = $derived(selectable ?? view === 'nobody');
	const marked = $derived(view === 'server' && album.place !== 'not_held');
	let href = $derived(album.unowned_count ? localAlbumHref(album.id) : libraryAlbumHref(album));
	let lastClickShift = false;
</script>

<div class="w-full rounded-lg {selected && canSelect ? 'bg-selected ring-2 ring-action-edge' : ''}">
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
				coverVersion={album.cover_version ?? undefined}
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
					{trackCountLabel(album.track_count, album.expected_track_count, album.mine_track_count)}
				</span>
				{#if kind}
					<span class="whitespace-nowrap">
						<span aria-hidden="true" class="mr-1">·</span>{kind}
					</span>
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
			{#if canSelect}
				<label
					class="absolute top-0 left-0 z-10 flex size-11 cursor-pointer items-start justify-start p-2"
					onpointerdown={(event) => {
						lastClickShift = event.shiftKey;
					}}
				>
					<input
						type="checkbox"
						class="checkbox checkbox-sm checkbox-primary not-checked:bg-base-100"
						aria-label="Pick {album.title}"
						checked={selected}
						onclick={(event) => {
							if (event.shiftKey) lastClickShift = true;
						}}
						onchange={(event) => {
							const shift = lastClickShift;
							lastClickShift = false;
							onselect?.(event.currentTarget.checked, shift);
						}}
					/>
				</label>
			{/if}
			{#if view === 'nobody'}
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
			{:else if marked && album.place === 'on_server' && !selecting}
				<AddToLibraryButton
					title={album.title}
					albumId={album.id}
					class="absolute bottom-2 left-2 z-10"
				/>
			{:else if marked && album.place !== 'on_server'}
				<PlaceMark place={album.place} class="absolute bottom-2 left-2 z-10" />
			{:else if !marked && album.identity_state === 'local_only'}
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
</div>
