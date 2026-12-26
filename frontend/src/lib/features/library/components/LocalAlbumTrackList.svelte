<script lang="ts">
	import { ChevronDown, ChevronUp, FileText, Play, Plus } from 'lucide-svelte';
	import { SvelteSet } from 'svelte/reactivity';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import LocalFilesIcon from '$lib/media/icons/LocalFilesIcon.svelte';
	import TrackPopularityBadge from '$lib/media/TrackPopularityBadge.svelte';
	import type { TrackPopularityTiers } from '$lib/media/trackPopularity';
	import FavoriteHeart from '$lib/features/library/components/FavoriteHeart.svelte';
	import LibraryFormatBadge from '$lib/features/library/components/LibraryFormatBadge.svelte';
	import LibraryTrackRow from './LibraryTrackRow.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		buildDiscoveryQueueFromLocal,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import { formatBytes, formatDurationSec } from '$lib/utils/formatting';
	import type { TrackView } from '$lib/features/library/queries/types';
	import PlaceMark from '$lib/features/album/components/PlaceMark.svelte';
	import { addLabel, addWord, mayPlay, notMine, songsToPlay } from '../state/place';
	import { artistHref } from '$lib/utils/entityRoutes';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';

	interface Props {
		tracks: TrackView[];
		/** Flames by lowercase recording id; left out, the rows keep no flame slot. */
		popularRecordings?: TrackPopularityTiers;
		/** A sentence about a file, by track id, shown on its row. */
		notes?: Map<string, string>;
		getTrackMenuItems?: (track: TrackView) => MenuItem[];
		/** The caller's rating of each track they rated, by track id. */
		trackRatings?: Record<string, number>;
		/** Rate a track, or clear it with 0. Rows show stars only with this. */
		onRateTrack?: (trackId: string, rating: number) => void;
		/** Heart or unheart a track. Rows show the heart beside the stars. */
		onFavoriteTrack?: (trackId: string, favorite: boolean) => void;
		/** Off inside a panel that draws its own frame (the album page's paper). */
		framed?: boolean;
		/** Off while the album waits for approval: the rows show in muted ink and do not play. */
		playable?: boolean;
		/**
		 * Add one song to the caller's library. Set on an album of theirs: a song
		 * they lack shows in muted ink with where it stands and Add.
		 */
		onAddSong?: (trackId: string) => void;
	}

	let {
		tracks,
		popularRecordings,
		notes,
		getTrackMenuItems,
		trackRatings = {},
		onRateTrack,
		onFavoriteTrack,
		framed = true,
		playable = true,
		onAddSong
	}: Props = $props();

	const rated = $derived(Boolean(onRateTrack || onFavoriteTrack));

	// The album's songs from the one pressed on.
	function play(track: TrackView): void {
		const songs = songsToPlay(tracks, track);
		playerStore.playQueue(
			withPlayedFrom(buildDiscoveryQueueFromLocal(songs), { kind: 'album', id: track.album_id }),
			songs.indexOf(track),
			false
		);
	}

	// Rows expand to show file details (and on narrow screens, size, stars and heart).
	const opened = new SvelteSet<string>();
	function toggle(id: string): void {
		if (opened.has(id)) opened.delete(id);
		else opened.add(id);
	}
</script>

{#snippet rateAndHeart(track: TrackView)}
	{#if onRateTrack}
		<RatingStars
			quiet
			value={trackRatings[track.id] ?? 0}
			label={track.title}
			onchange={(rating) => onRateTrack(track.id, rating)}
		/>
	{/if}
	{#if onFavoriteTrack}
		<FavoriteHeart
			quiet
			favorite={track.favorite ?? false}
			onchange={(favorite) => onFavoriteTrack(track.id, favorite)}
		/>
	{/if}
{/snippet}

<ol
	class="divide-y {framed
		? 'mt-3 divide-base-content/10 overflow-hidden rounded-box border border-base-content/10 bg-base-100'
		: 'divide-paper-border/70'}"
>
	{#each tracks as track (track.id)}
		{@const lacks = Boolean(onAddSong) && notMine(track.place)}
		{@const plays = playable && mayPlay(track.place)}
		<li
			class="px-2 py-0.5 transition-colors hover:bg-base-content/4 hover:[--dn-quiet-ink:currentColor] focus-within:[--dn-quiet-ink:currentColor] sm:px-4"
		>
			<!-- One line from 640 up; narrower, the format and length drop under the title. -->
			<div class="flex min-h-9 flex-wrap items-center gap-x-2 sm:flex-nowrap sm:gap-x-3">
				<span class="w-8 shrink-0 text-center text-sm text-muted tabular-nums">
					{track.disc_number}.{track.track_number}
				</span>
				{#if popularRecordings}
					<TrackPopularityBadge
						tier={track.recording_mbid
							? popularRecordings[track.recording_mbid.toLowerCase()]
							: undefined}
					/>
				{/if}
				<div
					class="order-last flex basis-full items-center gap-2 pb-1 {popularRecordings
						? 'pl-16'
						: 'pl-10'} sm:contents"
				>
					<div class="shrink-0 sm:order-1 sm:w-[5.5rem]">
						<LibraryFormatBadge format={track.format} bitrate={track.bit_rate} size="badge-xs" />
					</div>
					<span
						class="shrink-0 text-xs text-muted tabular-nums sm:order-5 sm:w-10 sm:text-right sm:text-sm sm:text-base-content"
					>
						{formatDurationSec(track.duration_seconds)}
					</span>
				</div>
				<div class="order-2 min-w-0 flex-1 py-1">
					<p
						class="text-[0.9375rem] leading-snug font-semibold break-words {plays && !lacks
							? ''
							: 'text-muted'}"
					>
						{track.title}
					</p>
					<a
						href={artistHref(track.artist_mbid ?? track.artist_id ?? '')}
						class="text-xs text-muted hover:underline"
					>
						{track.artist_name || 'Unknown artist'}
					</a>
					{#if lacks}
						<PlaceMark place={track.place} quiet class="ml-1.5" />
					{/if}
					{#if notes?.get(track.id)}
						<p class="text-xs text-info">{notes.get(track.id)}</p>
					{/if}
				</div>
				{#if rated}
					<div class="order-4 hidden shrink-0 items-center md:flex">
						{@render rateAndHeart(track)}
					</div>
				{/if}
				<span class="order-6 hidden w-16 shrink-0 text-right text-sm tabular-nums sm:block">
					{track.file_size_bytes > 0 ? formatBytes(track.file_size_bytes) : '—'}
				</span>
				{#if lacks && track.place === 'on_server'}
					<Button
						variant="primary"
						size="xs"
						icon={Plus}
						class="order-7 shrink-0"
						aria-label={addLabel(track.title)}
						onclick={() => onAddSong?.(track.id)}
					>
						{addWord()}
					</Button>
				{/if}
				<Button
					variant="accent"
					size="xs"
					icon={Play}
					class="order-7 shrink-0 [&_.lucide-play]:fill-current"
					aria-label={`Play ${track.title}`}
					disabled={!plays}
					onclick={() => play(track)}
				>
					<LocalFilesIcon class="h-4 w-4" />
				</Button>
				{#if getTrackMenuItems}
					<div class="order-7">
						<ContextMenu
							items={[
								...getTrackMenuItems(track),
								{
									label: opened.has(track.id) ? 'Hide file details' : 'File details',
									icon: FileText,
									onclick: () => toggle(track.id)
								}
							]}
							position="end"
							size="xs"
						/>
					</div>
				{/if}
				<IconButton
					size="xs"
					icon={opened.has(track.id) ? ChevronUp : ChevronDown}
					label={opened.has(track.id) ? 'Hide file details' : 'Show file details'}
					class="order-8 shrink-0"
					aria-expanded={opened.has(track.id)}
					onclick={() => toggle(track.id)}
				/>
			</div>
			{#if opened.has(track.id)}
				<div
					class="flex flex-wrap items-center gap-x-4 gap-y-1 pb-1.5 pl-10 text-xs {rated
						? 'md:hidden'
						: 'sm:hidden'}"
				>
					<span class="sm:hidden">
						<span class="text-muted">Size:</span>
						{track.file_size_bytes > 0 ? formatBytes(track.file_size_bytes) : '—'}
					</span>
					{#if rated}
						<div class="flex items-center">{@render rateAndHeart(track)}</div>
					{/if}
				</div>
				<div
					class="-mx-2 mt-1 -mb-0.5 border-t {framed
						? 'border-base-content/10'
						: 'border-paper-border/70'} sm:-mx-4"
				>
					<LibraryTrackRow meta={track} />
				</div>
			{/if}
		</li>
	{/each}
</ol>
