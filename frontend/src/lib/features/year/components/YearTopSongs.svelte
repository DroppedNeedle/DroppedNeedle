<!--
	The top ten songs on the page's one paper panel, with Play all and full-row
	playable triggers that queue the songs whose library copy plays, in rank
	order. A song whose file is missing says "Missing" and keeps its cover; one
	never in the library, or excluded, says "Not in library". Either way the chip
	sits under the artist and the row stays calmly non-interactive, so Play all
	leaving it out is no surprise.
-->
<script lang="ts">
	import { Play } from 'lucide-svelte';
	import { getApiUrl } from '$lib/api/api-utils';
	import { preferredAlbumCoverPath, coverPath } from '$lib/api/covers';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import type { QueueItem } from '$lib/features/player/playback/types';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import type { YearReview } from '$lib/features/year/queries/year.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { isValidMbid } from '$lib/utils/formatting';
	import { count } from './yearFormat';

	type Song = YearReview['top_songs'][number];

	interface Props {
		songs: Song[];
	}

	let { songs }: Props = $props();

	const shown = $derived(songs.slice(0, 10));

	// Use the same cover for the recap and its playback queue.
	function coverOf(song: Song): string | null {
		if (song.art_missing) return null;
		if (song.album_id) {
			return getApiUrl(preferredAlbumCoverPath(song.album_id, 250));
		}
		if (song.release_group_mbid) {
			return getApiUrl(coverPath('release-group', song.release_group_mbid, 250));
		}
		return null;
	}

	function queueItem(song: Song & { id: string }): QueueItem {
		const albumId = song.album_id ?? '';
		return {
			trackSourceId: song.id,
			trackName: song.name,
			artistName: song.artist_name,
			trackNumber: 0,
			albumId,
			albumName: song.album_name ?? '',
			coverUrl: coverOf(song),
			coverRemoteUrl: null,
			sourceType: 'local',
			availableSources: ['local'],
			playedFrom: { kind: 'unknown' }
		};
	}

	const queue = $derived(
		shown.flatMap((song) =>
			song.copy === 'plays' && song.id ? [queueItem({ ...song, id: song.id })] : []
		)
	);

	const queueIndexByRow = $derived.by(() => {
		const indices: (number | null)[] = [];
		let qIdx = 0;
		for (const song of shown) {
			if (song.copy === 'plays' && song.id) {
				indices.push(qIdx);
				qIdx += 1;
			} else {
				indices.push(null);
			}
		}
		return indices;
	});

	const currentTrackId = $derived(playerStore.nowPlaying?.trackSourceId ?? null);

	function playAll() {
		playerStore.playQueue(queue, 0, false);
	}

	function playRow(song: Song, queueIndex: number) {
		if (song.id && currentTrackId === song.id) {
			playerStore.togglePlay();
			return;
		}
		playerStore.playQueue(queue, queueIndex, false);
	}
</script>

<section aria-label="Top songs">
	<PaperPanel>
		{#snippet head()}
			<div class="yr-songs__head">
				<h2 class="yr-songs__title">Top songs</h2>
				{#if queue.length > 0}
					<Button variant="paper" size="display-sm" icon={Play} onclick={playAll}>Play all</Button>
				{/if}
			</div>
		{/snippet}
		<ol class="yr-songs__list">
			{#each shown as song, i (i)}
				{@const queueIndex = queueIndexByRow[i]}
				{@const active = Boolean(song.id && currentTrackId === song.id)}
				{@const playing = active && playerStore.isPlaying}
				{@const paused = active && !playerStore.isPlaying}
				{@const releaseCover =
					isValidMbid(song.release_mbid) && song.release_mbid
						? coverPath('release', song.release_mbid, 250)
						: null}
				<li class="yr-songs__row">
					{#if queueIndex !== null}
						<button
							type="button"
							class="yr-songs__trigger"
							class:yr-songs__trigger--active={active}
							class:yr-songs__trigger--playing={playing}
							class:yr-songs__trigger--paused={paused}
							aria-pressed={active ? true : undefined}
							aria-label={playing
								? `Pause ${song.name} by ${song.artist_name}`
								: `Play ${song.name} by ${song.artist_name}`}
							onclick={() => playRow(song, queueIndex)}
						>
							<span class="yr-songs__rank-cell" aria-hidden="true">
								{#if playing}
									<span class="yr-songs__eq">
										<NowPlayingIndicator color="bg-primary" />
									</span>
									<svg class="yr-songs__glyph yr-songs__pause" viewBox="0 0 24 24">
										<rect x="6" y="4" width="4" height="16" rx="1" />
										<rect x="14" y="4" width="4" height="16" rx="1" />
									</svg>
								{:else if paused}
									<Play class="yr-songs__glyph yr-songs__play--shown" />
								{:else}
									<span class="yr-songs__rank">{i + 1}</span>
									<Play class="yr-songs__glyph yr-songs__play" />
								{/if}
							</span>
							<span class="yr-songs__cover">
								<AlbumImage
									mbid={song.release_group_mbid ?? ''}
									albumId={song.album_id ?? undefined}
									customUrl={releaseCover}
									available={song.cover_available || Boolean(releaseCover)}
									artMissing={song.art_missing ||
										(!song.album_id && !song.release_group_mbid && !releaseCover)}
									alt={song.name}
									size="full"
									requestSize={250}
									rounded="sm"
									className="h-full w-full"
								/>
							</span>
							<span class="yr-songs__words">
								<span class={['yr-songs__name', active && 'text-primary']}>
									{song.name}
								</span>
								<span class="yr-songs__artist">{song.artist_name}</span>
							</span>
							<span class="yr-songs__plays">
								{count(song.plays)}<span class="sr-only">
									{song.plays === 1 ? 'play' : 'plays'}
								</span>
							</span>
						</button>
					{:else}
						<div class="yr-songs__static">
							<span class="yr-songs__rank-cell" aria-hidden="true">
								<span class="yr-songs__rank text-muted">{i + 1}</span>
							</span>
							<span class="yr-songs__cover">
								<AlbumImage
									mbid={song.release_group_mbid ?? ''}
									albumId={song.album_id ?? undefined}
									customUrl={releaseCover}
									available={song.cover_available || Boolean(releaseCover)}
									artMissing={song.art_missing ||
										(!song.album_id && !song.release_group_mbid && !releaseCover)}
									alt={song.name}
									size="full"
									requestSize={250}
									rounded="sm"
									className="h-full w-full"
								/>
							</span>
							<span class="yr-songs__words">
								<span class="yr-songs__name text-muted">
									{song.name}
								</span>
								<span class="yr-songs__artist text-muted">{song.artist_name}</span>
								{#if song.copy === 'missing'}
									<StatusChip tone="warning" class="mt-1 self-start">Missing</StatusChip>
								{:else if song.copy === 'not_in_library'}
									<StatusChip tone="neutral" class="mt-1 self-start">Not in library</StatusChip>
								{/if}
							</span>
							<span class="yr-songs__plays text-muted">
								{count(song.plays)}<span class="sr-only">
									{song.plays === 1 ? 'play' : 'plays'}
								</span>
							</span>
						</div>
					{/if}
				</li>
			{/each}
		</ol>
	</PaperPanel>
</section>

<style>
	.yr-songs__head {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 1rem;
		padding: 1rem 1.25rem;
	}
	.yr-songs__title {
		font-family: var(--font-display);
		font-weight: 400;
		font-size: 1.875rem;
		line-height: 1;
		text-transform: uppercase;
		font-synthesis: none;
	}

	.yr-songs__list {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		column-gap: 2.5rem;
		padding: 0.5rem 0.75rem 1rem;
		list-style: none;
	}
	@media (min-width: 1024px) {
		.yr-songs__list {
			grid-template-columns: repeat(2, minmax(0, 1fr));
			grid-template-rows: repeat(5, auto);
			grid-auto-flow: column;
			padding-inline: 1rem;
		}
	}

	.yr-songs__row {
		min-width: 0;
		border-bottom: 1px solid var(--dn-paper-border);
	}
	.yr-songs__trigger,
	.yr-songs__static {
		display: flex;
		align-items: center;
		gap: 0.875rem;
		width: 100%;
		min-width: 0;
		min-height: 3.5rem;
		padding: 0.5rem 0.5rem;
		border-radius: var(--radius-field);
		text-align: left;
	}
	.yr-songs__trigger {
		cursor: pointer;
		transition: background-color 150ms;
	}
	.yr-songs__trigger:hover {
		background-color: var(--color-neutral);
	}
	.yr-songs__trigger--active {
		background-color: var(--dn-selected);
	}
	.yr-songs__trigger--active:hover {
		background-color: var(--dn-selected);
	}
	.yr-songs__trigger:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}

	.yr-songs__rank-cell {
		display: grid;
		flex: none;
		place-items: center;
		width: 2rem;
		height: 2rem;
	}
	.yr-songs__rank,
	.yr-songs__eq,
	.yr-songs__rank-cell :global(.yr-songs__glyph) {
		grid-area: 1 / 1;
		transition: opacity 150ms;
	}
	.yr-songs__rank {
		width: 100%;
		font-family: var(--font-display);
		font-size: 1.5rem;
		line-height: 1;
		text-align: right;
		font-variant-numeric: tabular-nums;
		font-synthesis: none;
	}
	.yr-songs__rank-cell :global(.yr-songs__glyph) {
		width: 1rem;
		height: 1rem;
		color: var(--color-primary);
		fill: currentColor;
	}
	.yr-songs__rank-cell :global(.yr-songs__play),
	.yr-songs__rank-cell :global(.yr-songs__pause) {
		opacity: 0;
	}
	.yr-songs__rank-cell :global(.yr-songs__play--shown) {
		opacity: 1;
	}
	.yr-songs__trigger:hover .yr-songs__rank,
	.yr-songs__trigger:focus-visible .yr-songs__rank {
		opacity: 0;
	}
	.yr-songs__trigger:hover :global(.yr-songs__play),
	.yr-songs__trigger:focus-visible :global(.yr-songs__play) {
		opacity: 1;
	}
	.yr-songs__trigger--playing:hover .yr-songs__eq,
	.yr-songs__trigger--playing:focus-visible .yr-songs__eq {
		opacity: 0;
	}
	.yr-songs__trigger--playing:hover :global(.yr-songs__pause),
	.yr-songs__trigger--playing:focus-visible :global(.yr-songs__pause) {
		opacity: 1;
	}

	.yr-songs__cover {
		position: relative;
		flex: none;
		width: 2.75rem;
		height: 2.75rem;
	}
	.yr-songs__words {
		display: flex;
		flex: 1;
		flex-direction: column;
		min-width: 0;
	}
	.yr-songs__name {
		overflow: hidden;
		font-weight: 600;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.yr-songs__artist {
		overflow: hidden;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.12em;
		text-overflow: ellipsis;
		text-transform: uppercase;
		white-space: nowrap;
	}
	.yr-songs__plays {
		flex: none;
		font-family: var(--font-mono);
		font-size: 0.875rem;
		font-weight: 700;
		font-variant-numeric: tabular-nums;
	}
</style>
