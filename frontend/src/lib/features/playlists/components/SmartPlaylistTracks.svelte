<!--
	A smart playlist's songs on the page's paper sheet: cover, title and
	artist, the person's stars, length and a menu. Pressing a row plays the
	list from there. More songs are read as the end of the list comes into
	view, with skeleton rows while they load; a page that fails waits
	for Retry.
-->
<script lang="ts">
	import type { Attachment } from 'svelte/attachments';
	import { Play, Radio, RefreshCw } from 'lucide-svelte';
	import type { TrackView } from '$lib/features/library/queries/types';
	import {
		cachedTrackRatings,
		createSetRatingMutation,
		warmTrackRatings
	} from '$lib/features/library/queries/ratings.svelte';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import { startRadio } from '$lib/features/player/playback/launchRadio';
	import {
		buildDiscoveryQueueFromLocal,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { queueMenuItems, songNamed } from '$lib/features/player/state/queueMenu';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { soundTrackMenuItems } from '$lib/features/sound/state/soundMenu';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import RatingStars from '$lib/ui/RatingStars.svelte';
	import VirtualRows from '$lib/ui/VirtualRows.svelte';
	import { formatDurationSec } from '$lib/utils/formatting';

	const ROW_PITCH = 56;

	interface Props {
		tracks: TrackView[];
		/** Human sort label for the track list header (e.g. "Date added (desc)"). */
		sortLabel: string;
		hasMore: boolean;
		loadingMore: boolean;
		/** The last read of more songs failed: no more reads until Retry. */
		loadMoreError: boolean;
		onmore: () => void;
		/** Plays the list from the song at this position. */
		onplay: (index: number) => void;
	}

	let { tracks, sortLabel, hasMore, loadingMore, loadMoreError, onmore, onplay }: Props = $props();

	const ids = $derived(tracks.map((track) => track.id));
	const ratings = $derived(cachedTrackRatings(ids));
	$effect(() => warmTrackRatings(ids));
	const rate = createSetRatingMutation();

	// Reads the next page once the end of the list is near.
	const nearEnd: Attachment<HTMLElement> = (node) => {
		const observer = new IntersectionObserver(
			(entries) => {
				if (entries.some((entry) => entry.isIntersecting)) onmore();
			},
			{ rootMargin: '600px 0px' }
		);
		observer.observe(node);
		return () => observer.disconnect();
	};

	const one = (track: TrackView) =>
		withPlayedFrom(buildDiscoveryQueueFromLocal([track]), { kind: 'library' });

	const integrations = useIntegrationStatus();

	function menu(track: TrackView): MenuItem[] {
		return [
			...queueMenuItems(() => one(track), { library: true, say: songNamed(track.title) }),
			{
				label: 'Start radio',
				icon: Radio,
				onclick: () => void startRadio({ seed_type: 'track', seed_id: track.id })
			},
			...soundTrackMenuItems(track.id, integrations.current.sound_analysis, {
				title: track.title,
				artist_name: track.artist_name,
				album_id: track.album_id,
				album_title: track.album_title,
				art_missing: track.art_missing,
				duration_seconds: track.duration_seconds ?? null
			})
		];
	}

	const isPlaying = (track: TrackView) =>
		playerStore.isPlaying &&
		playerStore.currentQueueItem?.trackSourceId === track.id &&
		playerStore.currentQueueItem?.sourceType === 'local';
</script>

<PaperPanel>
	{#snippet head()}
		<p class="sp-head">Your library · {sortLabel}</p>
	{/snippet}
	<VirtualRows
		count={tracks.length}
		pitch={ROW_PITCH}
		label="Matching songs"
		class="divide-y divide-paper-border"
	>
		{#snippet item(i)}
			{@const track = tracks[i]}
			{#if track}
				{@const playing = isPlaying(track)}
				<div role="cell" class="sp-row group" class:sp-row--playing={playing}>
					<button
						type="button"
						class="sp-row__play"
						aria-label="Play {track.title}"
						onclick={() => onplay(i)}
					>
						<span class="sp-row__cover">
							<AlbumImage
								albumId={track.album_id}
								mbid={track.release_group_mbid ?? ''}
								available={track.cover_available}
								artMissing={track.art_missing}
								alt=""
								size="full"
								requestSize={250}
								rounded="sm"
								className="size-10"
							/>
							<span
								class="sp-row__overlay bg-black/45 text-white"
								class:sp-row__overlay--on={playing}
							>
								{#if playing}
									<NowPlayingIndicator />
								{:else}
									<Play class="size-4 fill-current" />
								{/if}
							</span>
						</span>
						<span class="sp-row__text">
							<span class="sp-row__title">{track.title}</span>
							<span class="sp-row__artist">{track.artist_name}</span>
						</span>
					</button>
					<span class="sp-row__stars">
						<RatingStars
							quiet
							value={ratings.get(track.id) ?? 0}
							label={track.title}
							onchange={(rating) => rate.mutate({ kind: 'track', itemId: track.id, rating })}
						/>
					</span>
					<span class="sp-row__time">
						{track.duration_seconds != null ? formatDurationSec(track.duration_seconds) : ''}
					</span>
					<span class="sp-row__menu">
						<ContextMenu
							items={menu(track)}
							position="end"
							size="xs"
							label="More actions for {track.title}"
						/>
					</span>
				</div>
			{/if}
		{/snippet}
	</VirtualRows>
	{#if loadingMore}
		<div class="divide-y divide-paper-border border-t border-paper-border" aria-hidden="true">
			{#each Array(3) as _, i (i)}
				<div class="sp-row">
					<span class="sp-skel size-10 shrink-0 rounded-sm"></span>
					<span class="flex min-w-0 flex-1 flex-col gap-1.5">
						<span class="sp-skel h-3 w-2/3"></span>
						<span class="sp-skel h-2.5 w-1/3"></span>
					</span>
				</div>
			{/each}
		</div>
	{/if}
	{#if loadMoreError}
		<div class="sp-more">
			<p class="text-sm">Couldn't load more songs</p>
			<Button variant="outline" size="sm" icon={RefreshCw} onclick={onmore}>Retry</Button>
		</div>
	{:else if hasMore && !loadingMore}
		<div class="h-px" {@attach nearEnd}></div>
	{/if}
</PaperPanel>

<style>
	.sp-head {
		padding: 0.625rem 0.875rem;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 700;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}

	.sp-row {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		min-height: 3.5rem;
		padding: 0.375rem 0.75rem;
		transition: background-color 150ms;
	}
	.sp-row:hover {
		background-color: color-mix(in oklab, var(--dn-paper-content) 5%, transparent);
	}
	.sp-row--playing,
	.sp-row--playing:hover {
		background-color: color-mix(in oklab, var(--dn-paper-content) 9%, transparent);
	}

	.sp-row__play {
		display: flex;
		min-width: 0;
		flex: 1 1 0;
		align-items: center;
		gap: 0.75rem;
		text-align: left;
		cursor: pointer;
	}
	.sp-row__play:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
		border-radius: 0.25rem;
	}

	.sp-row__cover {
		position: relative;
		flex: none;
		width: 2.5rem;
		height: 2.5rem;
	}
	.sp-row__overlay {
		position: absolute;
		inset: 0;
		display: grid;
		place-items: center;
		border-radius: 0.25rem;
		opacity: 0;
		transition: opacity 150ms;
	}
	.sp-row:hover .sp-row__overlay,
	.sp-row__play:focus-visible .sp-row__overlay,
	.sp-row__overlay--on {
		opacity: 1;
	}

	.sp-row__text {
		display: flex;
		min-width: 0;
		flex-direction: column;
		gap: 0.125rem;
	}
	.sp-row__title {
		overflow: hidden;
		font-size: 0.9375rem;
		font-weight: 650;
		line-height: 1.3;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.sp-row--playing .sp-row__title {
		text-decoration: underline;
		text-underline-offset: 3px;
	}
	.sp-row__artist {
		overflow: hidden;
		font-size: 0.8125rem;
		text-overflow: ellipsis;
		white-space: nowrap;
		color: var(--dn-muted);
	}

	.sp-row__stars {
		flex: none;
	}
	.sp-row:is(:hover, :focus-within) {
		--dn-quiet-ink: currentColor;
	}

	.sp-row__time {
		flex: none;
		width: 3rem;
		font-family: var(--font-mono);
		font-size: 0.8125rem;
		font-variant-numeric: tabular-nums;
		text-align: right;
	}

	.sp-row__menu {
		display: grid;
		flex: none;
		place-items: center;
		width: 1.75rem;
	}

	.sp-more {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem 1rem;
		padding: 0.625rem 0.875rem;
		border-top: 1px solid var(--dn-paper-border);
	}

	.sp-skel {
		display: block;
		border-radius: 0.25rem;
		background-color: color-mix(in oklab, var(--dn-paper-border) 70%, transparent);
	}

	/* a phone keeps the cover, the title, the length and the menu */
	@media (max-width: 639px) {
		.sp-row {
			gap: 0.5rem;
			padding-inline: 0.5rem;
		}
		.sp-row__stars {
			display: none;
		}
	}
</style>
