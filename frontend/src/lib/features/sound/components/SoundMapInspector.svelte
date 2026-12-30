<!--
	Print Inspection Slip (Card variant="paper") for the 2D Sound Map.
	Sits beside the canvas on desktop (>=1024px) and directly below it on phones.
-->
<script lang="ts">
	import type { Attachment } from 'svelte/attachments';
	import {
		AudioWaveform,
		ExternalLink,
		Headphones,
		ListMusic,
		MapPin,
		Play,
		Square,
		Users
	} from 'lucide-svelte';
	import { getLibraryAlbumTracksQuery } from '$lib/features/library/queries/LibraryQueries.svelte';
	import { curatedSoundTagLabel } from '$lib/features/library/state/rules/types';
	import {
		buildDiscoveryQueueFromLocal,
		withPlayedFrom
	} from '$lib/features/player/playback/queueHelpers';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import { themeStore } from '$lib/stores/theme.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { localAlbumHref } from '$lib/utils/entityRoutes';
	import { formatDurationSec } from '$lib/utils/formatting';
	import {
		soundTrackToQueueItem,
		type CuratedSoundTag,
		type SoundMapAlbumDetail,
		type SoundMapAlbumTrackPoint
	} from '../queries/soundQueries.svelte';
	import { soundHubTrackContextItems } from '../state/soundMenu';

	interface Props {
		album: SoundMapAlbumDetail | null;
		loading?: boolean;
		coordinate?: string | null;
		spotlightTags?: readonly CuratedSoundTag[];
		/** Highlighted local track id from a `?album=<id>&track=<id>` Sound Map jump. */
		highlightedTrackId?: string | null;
		playingAlbumId?: string | null;
		pinAAlbumId?: string | null;
		pinBAlbumId?: string | null;
		artistSpreadActive?: boolean;
		playingBusy?: boolean;
		/** Step Play down from acid primary while a lasso or route banner owns the view's primary CTA. */
		demotePlay?: boolean;
		tracksExploded?: boolean;
		explodedTracks?: readonly SoundMapAlbumTrackPoint[];
		explodedTracksLoading?: boolean;
		auditioningTrackId?: string | null;
		onplay: (album: SoundMapAlbumDetail) => void;
		onpina: (album: SoundMapAlbumDetail) => void;
		onpinb: (album: SoundMapAlbumDetail) => void;
		ontoggleartistspread: (album: SoundMapAlbumDetail) => void;
		ontoggleexplode?: (album: SoundMapAlbumDetail) => void;
		onauditiontoggle?: (target: {
			album: SoundMapAlbumDetail;
			track?: SoundMapAlbumTrackPoint;
		}) => void;
		ontoggletag?: (tag: CuratedSoundTag) => void;
		ontunebyear?: (album: SoundMapAlbumDetail) => void;
	}

	let {
		album,
		loading = false,
		coordinate = null,
		spotlightTags = [],
		highlightedTrackId = null,
		playingAlbumId = null,
		pinAAlbumId = null,
		pinBAlbumId = null,
		artistSpreadActive = false,
		playingBusy = false,
		demotePlay = false,
		tracksExploded = false,
		explodedTracks = [],
		explodedTracksLoading = false,
		auditioningTrackId = null,
		onplay,
		onpina,
		onpinb,
		ontoggleartistspread,
		ontoggleexplode,
		onauditiontoggle,
		ontoggletag,
		ontunebyear
	}: Props = $props();

	const isPinA = $derived(Boolean(album && pinAAlbumId === album.album_id));
	const isPinB = $derived(Boolean(album && pinBAlbumId === album.album_id));
	const byEarHref = $derived(
		album?.sample_track_id
			? withBasePath(`/sound?tab=bench&seed=${encodeURIComponent(album.sample_track_id)}`)
			: null
	);

	// Load the inspected album's tracks when jumping to a specific track on the map.
	const tracksQuery = getLibraryAlbumTracksQuery(() =>
		album && highlightedTrackId ? album.album_id : ''
	);
	const albumTracks = $derived(highlightedTrackId ? (tracksQuery.data?.items ?? []) : []);

	let tracksListEl = $state<HTMLOListElement | null>(null);

	const scrollTargetIntoView: Attachment<HTMLElement> = (node) => {
		const list = tracksListEl;
		if (!list) return;
		const listRect = list.getBoundingClientRect();
		const nodeRect = node.getBoundingClientRect();
		if (nodeRect.top < listRect.top) {
			list.scrollTop -= listRect.top - nodeRect.top;
		} else if (nodeRect.bottom > listRect.bottom) {
			list.scrollTop += nodeRect.bottom - listRect.bottom;
		}
	};

	function playInspectedTrack(index: number): void {
		if (!album?.playable || albumTracks.length === 0) return;
		playerStore.playQueue(
			withPlayedFrom(buildDiscoveryQueueFromLocal(albumTracks), {
				kind: 'album',
				id: album.album_id
			}),
			index,
			false
		);
	}

	function playExplodedTrack(index: number): void {
		const playable = explodedTracks.filter((t) => t.playable);
		if (playable.length === 0) return;
		const target = explodedTracks[index];
		const startIdx = target ? playable.findIndex((t) => t.track_id === target.track_id) : 0;
		playerStore.playQueue(playable.map(soundTrackToQueueItem), Math.max(0, startIdx), false);
	}

	const isAuditioningAlbum = $derived(
		Boolean(
			album &&
			auditioningTrackId &&
			(auditioningTrackId === album.sample_track_id ||
				explodedTracks.some((t) => t.track_id === auditioningTrackId))
		)
	);
</script>

<Card variant="paper" padding="md" as="section" aria-label="Selected map album" class="dn-map-slip">
	{#if loading && !album}
		<div class="space-y-3" role="status" aria-label="Inspecting album">
			<div class="flex items-start gap-3">
				<div class="skeleton size-20 shrink-0"></div>
				<div class="min-w-0 flex-1 space-y-2">
					<div class="skeleton h-4 w-3/4"></div>
					<div class="skeleton h-3 w-1/2"></div>
					<div class="skeleton h-3 w-2/3"></div>
				</div>
			</div>
		</div>
	{:else if album}
		<div class="space-y-4">
			<div class="flex items-start gap-3.5">
				<div class="size-20 shrink-0 overflow-hidden border border-paper-border">
					<AlbumImage
						albumId={album.album_id}
						artMissing={album.art_missing}
						alt={album.title}
						size="md"
						rounded="none"
						className="h-full w-full"
					/>
				</div>
				<div class="min-w-0 flex-1 space-y-1">
					<p class="dn-map-slip__kicker">
						Inspection slip
						{#if coordinate}
							<span aria-hidden="true">&nbsp;·&nbsp;</span>{coordinate}
						{/if}
						{#if playingAlbumId === album.album_id}
							<span aria-hidden="true">&nbsp;·&nbsp;</span>Now playing
						{/if}
					</p>
					<h3 class="truncate text-base font-bold leading-snug">{album.title}</h3>
					<p class="dn-map-slip__sub truncate text-sm">{album.artist_name}</p>
					<p class="dn-map-slip__meta">
						{#if album.year}{album.year}<span aria-hidden="true">&nbsp;·&nbsp;</span>{/if}
						{album.track_count}
						{album.track_count === 1 ? 'track' : 'tracks'}
						<span aria-hidden="true">&nbsp;·&nbsp;</span>
						{album.analysed_count} analysed
					</p>
				</div>
			</div>

			{#if album.top_tags.length > 0}
				<div class="flex flex-wrap gap-1.5" role="group" aria-label="Spotlight sound tags on map">
					{#each album.top_tags as tag (tag)}
						{@const isSpotlighted = spotlightTags.includes(tag)}
						<Button
							variant="paper"
							size="xs"
							pill
							icon={AudioWaveform}
							active={isSpotlighted}
							aria-pressed={isSpotlighted}
							onclick={() => ontoggletag?.(tag)}
						>
							{curatedSoundTagLabel(tag)}
						</Button>
					{/each}
				</div>
			{/if}

			<div class="flex flex-wrap items-center gap-2">
				<Button
					variant={demotePlay ? 'paper' : 'primary'}
					size="sm"
					icon={Play}
					disabled={!album.playable}
					loading={playingBusy}
					onclick={() => onplay(album)}
				>
					Play
				</Button>
				<Button
					variant="paper"
					size="sm"
					icon={MapPin}
					disabled={!album.sample_track_id}
					active={isPinA}
					aria-pressed={isPinA}
					onclick={() => onpina(album)}
				>
					{isPinA ? 'Pinned A' : 'Pin A'}
				</Button>
				<Button
					variant="paper"
					size="sm"
					icon={MapPin}
					disabled={!album.sample_track_id}
					active={isPinB}
					aria-pressed={isPinB}
					onclick={() => onpinb(album)}
				>
					{isPinB ? 'Pinned B' : 'Pin B'}
				</Button>
				<Button
					variant="paper"
					size="sm"
					icon={Users}
					active={artistSpreadActive}
					aria-pressed={artistSpreadActive}
					onclick={() => ontoggleartistspread(album)}
				>
					{artistSpreadActive ? 'Clear spread' : 'Artist spread'}
				</Button>
				{#if ontoggleexplode}
					<Button
						variant="paper"
						size="sm"
						icon={ListMusic}
						active={tracksExploded}
						aria-pressed={tracksExploded}
						disabled={album.analysed_count === 0}
						onclick={() => ontoggleexplode(album)}
					>
						{tracksExploded ? 'Hide tracks' : 'Inspect tracks'}
					</Button>
				{/if}
				{#if onauditiontoggle && album.playable && album.sample_track_id}
					<Button
						variant="paper"
						size="sm"
						icon={isAuditioningAlbum ? Square : Headphones}
						active={isAuditioningAlbum}
						aria-pressed={isAuditioningAlbum}
						onclick={() => onauditiontoggle({ album })}
					>
						{isAuditioningAlbum ? 'Stop preview' : '10s preview'}
					</Button>
				{/if}
			</div>

			{#if tracksExploded}
				<div
					class="dn-map-tracks"
					data-theme={themeStore.paper}
					role="region"
					aria-label="Exploded album tracks"
				>
					<p class="dn-map-tracks__head">
						Track constellation ({explodedTracks.length})
					</p>
					{#if explodedTracksLoading}
						<div class="space-y-1.5 py-1" role="status" aria-label="Loading album tracks">
							<div class="skeleton h-6 w-full"></div>
							<div class="skeleton h-6 w-5/6"></div>
							<div class="skeleton h-6 w-4/5"></div>
						</div>
					{:else if explodedTracks.length > 0}
						<ol class="dn-map-tracks__list">
							{#each explodedTracks as track, index (track.track_id)}
								{@const isTarget = track.track_id === highlightedTrackId}
								{@const isAuditioning = track.track_id === auditioningTrackId}
								<li
									class="dn-map-track flex items-center gap-1"
									class:dn-map-track--target={isTarget || isAuditioning}
									aria-current={isTarget ? 'true' : undefined}
								>
									{#if track.playable}
										<button
											type="button"
											class="dn-map-track__btn min-w-0 flex-1"
											aria-label="Play {track.title}"
											onclick={() => playExplodedTrack(index)}
										>
											<span class="dn-map-track__num">{index + 1}</span>
											<span class="dn-map-track__title">{track.title}</span>
											<span class="dn-map-track__time">
												{formatDurationSec(track.duration_seconds)}
											</span>
										</button>
									{:else}
										<div class="dn-map-track__btn dn-map-track__btn--static min-w-0 flex-1">
											<span class="dn-map-track__num">{index + 1}</span>
											<span class="dn-map-track__title">{track.title}</span>
											<span class="dn-map-track__time">
												{formatDurationSec(track.duration_seconds)}
											</span>
										</div>
									{/if}
									{#if onauditiontoggle && track.playable}
										<IconButton
											variant="ghost"
											size="xs"
											icon={isAuditioning ? Square : Headphones}
											label={isAuditioning
												? `Stop preview of ${track.title}`
												: `10s preview of ${track.title}`}
											active={isAuditioning}
											onclick={() => onauditiontoggle({ album, track })}
										/>
									{/if}
									<ContextMenu
										items={soundHubTrackContextItems(track, { hideMapJump: true })}
										size="xs"
										label="Actions for {track.title}"
									/>
								</li>
							{/each}
						</ol>
					{:else}
						<p class="dn-map-slip__sub text-xs">No analysed tracks mapped for this album yet.</p>
					{/if}
				</div>
			{:else if highlightedTrackId && albumTracks.length > 0}
				<div
					class="dn-map-tracks"
					data-theme={themeStore.paper}
					role="region"
					aria-label="Album tracks"
				>
					<p class="dn-map-tracks__head">Tracks on this album</p>
					<ol class="dn-map-tracks__list" bind:this={tracksListEl}>
						{#each albumTracks as track, index (track.id)}
							{@const isTarget = track.id === highlightedTrackId}
							<li
								class="dn-map-track flex items-center gap-1"
								class:dn-map-track--target={isTarget}
								aria-current={isTarget ? 'true' : undefined}
								{@attach isTarget && scrollTargetIntoView}
							>
								{#if album.playable}
									<button
										type="button"
										class="dn-map-track__btn min-w-0 flex-1"
										aria-label="Play {track.title}"
										onclick={() => playInspectedTrack(index)}
									>
										<span class="dn-map-track__num">{track.track_number}</span>
										<span class="dn-map-track__title">{track.title}</span>
										<span class="dn-map-track__time">
											{formatDurationSec(track.duration_seconds)}
										</span>
									</button>
								{:else}
									<div class="dn-map-track__btn dn-map-track__btn--static min-w-0 flex-1">
										<span class="dn-map-track__num">{track.track_number}</span>
										<span class="dn-map-track__title">{track.title}</span>
										<span class="dn-map-track__time">
											{formatDurationSec(track.duration_seconds)}
										</span>
									</div>
								{/if}
								<ContextMenu
									items={soundHubTrackContextItems(
										{
											track_id: track.id,
											title: track.title,
											artist_name: track.artist_name || album.artist_name,
											album_id: album.album_id,
											album_title: album.title,
											art_missing: album.art_missing,
											duration_seconds: track.duration_seconds,
											playable: album.playable
										},
										{ hideMapJump: true }
									)}
									size="xs"
									label="Actions for {track.title}"
								/>
							</li>
						{/each}
					</ol>
				</div>
			{/if}

			<div class="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-paper-border pt-2.5">
				<Button
					variant="caps-link"
					size="sm"
					icon={ExternalLink}
					href={localAlbumHref(album.album_id)}
				>
					Open album
				</Button>
				{#if byEarHref && album.sample_track_id}
					<Button
						variant="caps-link"
						size="sm"
						icon={AudioWaveform}
						href={byEarHref}
						onclick={(event: MouseEvent) => {
							if (
								event.metaKey ||
								event.ctrlKey ||
								event.shiftKey ||
								event.altKey ||
								event.button !== 0 ||
								!ontunebyear
							) {
								return;
							}
							event.preventDefault();
							ontunebyear(album);
						}}
					>
						Tune in By Ear
					</Button>
				{/if}
			</div>
		</div>
	{:else}
		<div class="space-y-2.5">
			<p class="dn-map-slip__kicker">Surveyor plate</p>
			<h3 class="text-base font-bold">Select an album on the map</h3>
			<p class="dn-map-slip__sub text-sm">
				Tap any dot to inspect its sound tags, jump to its artist spread, or play it right away.
				Switch to Lasso to gather a neighbourhood into a radio or playlist, or Pin A-B to plot a
				sonic journey across the plate.
			</p>
		</div>
	{/if}
</Card>

<style>
	.dn-map-slip__kicker {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.12em;
		text-transform: uppercase;
		color: var(--color-secondary);
	}
	.dn-map-slip__sub {
		margin: 0;
		color: var(--dn-muted);
	}
	.dn-map-slip__meta {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	.dn-map-tracks {
		border-top: 1px solid var(--dn-paper-border);
		padding-top: 0.75rem;
	}
	.dn-map-tracks__head {
		margin: 0 0 0.375rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 700;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-map-tracks__list {
		margin: 0;
		padding: 0;
		list-style: none;
		max-height: 12rem;
		overflow-y: auto;
		display: flex;
		flex-direction: column;
		gap: 0.125rem;
	}
	.dn-map-track {
		border: 1px solid transparent;
		border-radius: var(--radius-field);
	}
	.dn-map-track--target {
		background-color: var(--dn-selected);
		border-color: var(--dn-edge);
		color: var(--dn-paper-content);
	}
	.dn-map-track__btn {
		display: flex;
		width: 100%;
		align-items: center;
		gap: 0.5rem;
		padding: 0.375rem 0.5rem;
		text-align: left;
		font-size: 0.8125rem;
		line-height: 1.3;
		border-radius: var(--radius-field);
		cursor: pointer;
	}
	.dn-map-track__btn--static {
		cursor: default;
	}
	.dn-map-track__btn:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
	.dn-map-track__num {
		flex: none;
		width: 1.5rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		text-align: right;
		color: var(--dn-muted);
	}
	.dn-map-track--target .dn-map-track__num {
		color: var(--color-primary);
		font-weight: 700;
	}
	.dn-map-track__title {
		min-width: 0;
		flex: 1;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-weight: 500;
	}
	.dn-map-track--target .dn-map-track__title {
		font-weight: 700;
	}
	.dn-map-track__time {
		flex: none;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
</style>
