<!--
	One library song in a search: cover, title, "artist · album" (the album a
	link), duration, the play mark and the queue menu. The whole row plays on
	click, Enter or Space; the acid square only shows that. A song outside the
	caller's library carries a quiet mark, and one waiting for approval shows in
	muted ink and does not play.
-->
<script lang="ts">
	import { Play } from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import PlaceMark from '$lib/features/album/components/PlaceMark.svelte';
	import { mayPlay } from '$lib/features/library/state/place';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import {
		searchSongQueueItem,
		type SearchLibrarySong
	} from '$lib/features/search/queries/SearchV3Adapters';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { queueMenuItems, songNamed } from '$lib/features/player/state/queueMenu';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { soundTrackMenuItems } from '$lib/features/sound/state/soundMenu';
	import { localAlbumHref } from '$lib/utils/entityRoutes';
	import { formatDurationSec } from '$lib/utils/formatting';
	import { shouldFollowRowClick } from '$lib/utils/rowClick';
	import './searchSong.css';

	interface Props {
		song: SearchLibrarySong;
		/** The menu's items for the song in the caller's library, from the list. */
		placeItems?: () => MenuItem[];
	}

	let { song, placeItems = () => [] }: Props = $props();

	let playing = $derived(
		playerStore.isPlaying &&
			playerStore.currentQueueItem?.trackSourceId === song.id &&
			playerStore.currentQueueItem?.sourceType === 'local'
	);

	const playable = $derived(mayPlay(song.place));

	function play() {
		if (!playable) return;
		playerStore.playQueue([searchSongQueueItem(song)], 0, false);
	}

	function handleRowClick(event: MouseEvent) {
		if (playable && shouldFollowRowClick(event)) play();
	}

	const integrations = useIntegrationStatus();

	const menuItems = $derived([
		...(playable
			? [
					...queueMenuItems(() => [searchSongQueueItem(song)], {
						library: true,
						say: songNamed(song.title)
					}),
					...soundTrackMenuItems(song.id, integrations.current.sound_analysis, {
						title: song.title,
						artist_name: song.artist ?? '',
						album_id: song.track.album_id,
						album_title: song.track.album_title,
						art_missing:
							song.art_missing || (!song.track.release_group_mbid && !song.track.cover_available),
						duration_seconds: song.track.duration_seconds ?? null
					})
				]
			: []),
		...placeItems()
	]);
</script>

<div
	role="presentation"
	class="search-song group"
	class:is-playing={playing}
	onclick={handleRowClick}
>
	<button
		type="button"
		class="search-song__hit"
		aria-label="Play {song.title}"
		disabled={!playable}
		onclick={play}
	></button>
	<div class="relative size-12 shrink-0">
		<AlbumImage
			albumId={song.track.album_id}
			mbid={song.track.release_group_mbid ?? ''}
			available={song.track.cover_available}
			alt={song.track.album_title}
			size="full"
			requestSize={250}
			rounded="md"
			className="size-12"
		/>
		{#if playing}
			<div class="absolute inset-0 grid place-items-center rounded-md bg-black/55">
				<NowPlayingIndicator color="bg-action" />
			</div>
		{/if}
	</div>

	<div class="min-w-0 flex-1">
		<p class="search-song__title" class:text-muted={!playable}>
			{#if playing}<span class="sr-only">Now playing: </span>{/if}{song.title}
		</p>
		<p class="search-song__meta">
			{#if song.artist}{song.artist}<span class="mx-1.5" aria-hidden="true">·</span>{/if}<a
				href={localAlbumHref(song.track.album_id)}
				class="search-song__album"
			>
				{song.track.album_title}
			</a>
		</p>
		<PlaceMark place={song.place} quiet class="flex" />
	</div>

	{#if song.track.duration_seconds != null}
		<span class="search-song__time">{formatDurationSec(song.track.duration_seconds)}</span>
	{/if}
	{#if playable}
		<span class="search-song__play" aria-hidden="true">
			<Play class="size-4 fill-current" />
		</span>
	{/if}
	<div class="search-song__menu">
		{#if menuItems.length > 0}
			<ContextMenu
				items={menuItems}
				position="end"
				size="sm"
				label="More actions for {song.title}"
			/>
		{/if}
	</div>
</div>

<style>
	.search-song {
		position: relative;
	}
	.search-song.is-playing {
		background-color: color-mix(in oklab, var(--dn-title) 10%, transparent);
	}

	/* the row's one target, under its text; the album link and the menu sit above it */
	.search-song__hit {
		position: absolute;
		inset: 0;
		z-index: 1;
		cursor: pointer;
	}
	.search-song__hit:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}

	.is-playing .search-song__title {
		color: var(--dn-title);
	}

	/* keep text selectable above the hit target; clicking without dragging still plays */
	.search-song__title,
	.search-song__meta {
		position: relative;
		z-index: 2;
		width: fit-content;
		max-width: 100%;
		cursor: text;
	}

	.search-song__album,
	.search-song__menu {
		position: relative;
		z-index: 2;
	}

	/* the acid mark of the row's play; clicks fall through to the row */
	.search-song__play {
		display: grid;
		flex: none;
		place-items: center;
		width: 2.5rem;
		height: 1.75rem;
		margin-left: 0.75rem;
		border: 1px solid var(--dn-action-edge);
		border-radius: 0.375rem;
		background-color: var(--dn-action);
		color: var(--dn-action-content);
		pointer-events: none;
	}

	/* a narrow phone gives the title the mark's room; the row still plays */
	@media (max-width: 379px) {
		.search-song__play {
			display: none;
		}
	}

	@media (max-width: 479px) {
		.search-song__play {
			width: 2.25rem;
			margin-left: 0.25rem;
		}
	}
</style>
