<!--
	Print Inspection Slip (Card variant="paper") for the 2D Sound Map.
	Sits beside the canvas on desktop (>=1024px) and directly below it on phones.
-->
<script lang="ts">
	import { AudioWaveform, ExternalLink, MapPin, Play, Users } from 'lucide-svelte';
	import { curatedSoundTagLabel } from '$lib/features/library/state/rules/types';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { localAlbumHref } from '$lib/utils/entityRoutes';
	import type { CuratedSoundTag, SoundMapAlbumDetail } from '../queries/soundQueries.svelte';

	interface Props {
		album: SoundMapAlbumDetail | null;
		loading?: boolean;
		coordinate?: string | null;
		spotlightTags?: readonly CuratedSoundTag[];
		playingAlbumId?: string | null;
		pinAAlbumId?: string | null;
		pinBAlbumId?: string | null;
		artistSpreadActive?: boolean;
		playingBusy?: boolean;
		/** Step Play down from acid primary while a lasso or route banner owns the view's primary CTA. */
		demotePlay?: boolean;
		onplay: (album: SoundMapAlbumDetail) => void;
		onpina: (album: SoundMapAlbumDetail) => void;
		onpinb: (album: SoundMapAlbumDetail) => void;
		ontoggleartistspread: (album: SoundMapAlbumDetail) => void;
		ontoggletag?: (tag: CuratedSoundTag) => void;
		ontunebyear?: (album: SoundMapAlbumDetail) => void;
	}

	let {
		album,
		loading = false,
		coordinate = null,
		spotlightTags = [],
		playingAlbumId = null,
		pinAAlbumId = null,
		pinBAlbumId = null,
		artistSpreadActive = false,
		playingBusy = false,
		demotePlay = false,
		onplay,
		onpina,
		onpinb,
		ontoggleartistspread,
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
			</div>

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
</style>
