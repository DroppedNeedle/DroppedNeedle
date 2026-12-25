<!--
	Tab 5 of /sound: Sound Tags Explorer.
	Multi-tag selection (up to 3 of the 14 curated sound tags combined) with
	live co-occurrence counts, MOOD/TEXTURE/VOCAL micro-category labels,
	bottom-edge share rule (never a left-edge bar), zero-dead-end disabling,
	kit NameTag pills, live playing track highlight, and PaperPanel ledger.
-->
<script lang="ts">
	import { ListPlus, MapPin, Play, Shuffle, X } from 'lucide-svelte';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import NameTag from '$lib/ui/NameTag.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { formatDurationSec } from '$lib/utils/formatting';
	import {
		getSoundTagsQuery,
		getSoundTagTracksQuery,
		soundTrackToQueueItem,
		type CuratedSoundTag,
		type SoundTaggedTrackItem,
		type SoundViewScope
	} from '../queries/soundQueries.svelte';

	interface Props {
		view: SoundViewScope;
		selectedTags: CuratedSoundTag[];
		enabled: boolean;
		ontagschange: (next: CuratedSoundTag[]) => void;
		onlocateonmap: (tags: CuratedSoundTag[]) => void;
	}

	let { view, selectedTags, enabled, ontagschange, onlocateonmap }: Props = $props();

	const MAX_SELECTED = 3;

	const TAG_CATEGORY: Record<CuratedSoundTag, 'MOOD' | 'TEXTURE' | 'VOCAL'> = {
		mellow: 'MOOD',
		chill: 'MOOD',
		ambient: 'MOOD',
		sad: 'MOOD',
		happy: 'MOOD',
		party: 'MOOD',
		dance: 'MOOD',
		experimental: 'MOOD',
		acoustic: 'TEXTURE',
		instrumental: 'TEXTURE',
		guitar: 'TEXTURE',
		electronic: 'TEXTURE',
		female_vocals: 'VOCAL',
		male_vocals: 'VOCAL'
	};

	const tagsQuery = getSoundTagsQuery(
		() => view,
		() => selectedTags,
		() => enabled
	);
	const tracksQuery = getSoundTagTracksQuery(
		() => selectedTags,
		() => view,
		() => enabled && selectedTags.length > 0
	);

	const currentPlayingTrackId = $derived(
		playerStore.currentQueueItem?.sourceType === 'local'
			? playerStore.currentQueueItem.trackSourceId
			: null
	);

	function toggleTag(tag: CuratedSoundTag) {
		if (selectedTags.includes(tag)) {
			ontagschange(selectedTags.filter((item) => item !== tag));
			return;
		}
		if (selectedTags.length >= MAX_SELECTED) return;
		ontagschange([...selectedTags, tag]);
	}

	function clearTags() {
		ontagschange([]);
	}

	function playTracks(tracks: SoundTaggedTrackItem[], startTrackId?: string, shuffle = false) {
		const playable = tracks.filter((track) => track.playable);
		if (playable.length === 0) return;
		const items = playable.map(soundTrackToQueueItem);
		const matched = startTrackId
			? playable.findIndex((track) => track.track_id === startTrackId)
			: 0;
		const safeIndex = matched >= 0 ? matched : 0;
		playerStore.playQueue(items, safeIndex, shuffle);
	}

	const smartPlaylistHref = $derived(
		selectedTags.length > 0
			? withBasePath(`/playlists?sound_tag=${encodeURIComponent(selectedTags.join(','))}`)
			: withBasePath('/playlists')
	);
</script>

<div class="space-y-6">
	<QueryBoundary query={tagsQuery} what="sound tags">
		{#snippet children(summary)}
			{@const total = Math.max(1, summary.total_analysed_tracks)}
			{@const labelByTag = new Map(summary.tags.map((item) => [item.tag, item.label]))}
			<div class="space-y-3">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<p class="font-mono text-xs uppercase tracking-[0.1em] text-muted">
						Combine up to {MAX_SELECTED} sound tags
						<span aria-hidden="true">&nbsp;·&nbsp;</span>
						<span class="tabular-nums">
							{summary.matching_tracks.toLocaleString()} matching
							{summary.matching_tracks === 1 ? 'track' : 'tracks'}
						</span>
					</p>
					{#if selectedTags.length > 0}
						<Button variant="ghost" size="xs" icon={X} onclick={clearTags}>Clear tags</Button>
					{/if}
				</div>

				<div class="dn-tag-grid" role="group" aria-label="Curated sound tags">
					{#each summary.tags as item (item.tag)}
						{@const isSelected = selectedTags.includes(item.tag)}
						{@const atCap = !isSelected && selectedTags.length >= MAX_SELECTED}
						{@const isDisabled = !isSelected && (item.count === 0 || atCap)}
						{@const sharePct = Math.min(100, Math.round((item.count / total) * 100))}
						<button
							type="button"
							class="dn-tag-tile"
							class:is-selected={isSelected}
							disabled={isDisabled}
							aria-pressed={isSelected}
							onclick={() => toggleTag(item.tag)}
						>
							<span class="dn-tag-tile__head">
								<span class="dn-tag-tile__label">{item.label}</span>
								<span class="dn-tag-tile__cat" aria-hidden="true">{TAG_CATEGORY[item.tag]}</span>
							</span>
							<span class="dn-tag-tile__count">{item.count.toLocaleString()}</span>
							<span class="dn-tag-tile__share" aria-hidden="true">
								<span class="dn-tag-tile__share-fill" style:width="{sharePct}%"></span>
							</span>
						</button>
					{/each}
				</div>

				{#if selectedTags.length > 0}
					<div class="flex flex-wrap items-center gap-2" aria-label="Active sound tags">
						{#each selectedTags as tag (tag)}
							<NameTag
								surface="base"
								name={labelByTag.get(tag) ?? tag}
								onremove={() => toggleTag(tag)}
							/>
						{/each}
						{#if selectedTags.length >= MAX_SELECTED}
							<span class="font-mono text-xs text-muted">
								Max {MAX_SELECTED} selected - remove one to swap
							</span>
						{/if}
					</div>
				{/if}
			</div>

			{#if selectedTags.length === 0}
				<Card variant="note" padding="md">
					<p class="text-sm text-muted">
						Pick one to three sound tags above to dig into matching tracks, locate them on the Sound
						Map, or turn them into a live Smart Playlist.
					</p>
				</Card>
			{:else}
				<QueryBoundary
					query={tracksQuery}
					what="matching tracks"
					isEmpty={(data) => data.tracks.length === 0}
				>
					{#snippet children(result)}
						{@const heading = selectedTags.map((t) => labelByTag.get(t) ?? t).join(' + ')}
						<PaperPanel>
							{#snippet head()}
								<div class="dn-tags-head">
									<div class="min-w-0">
										<p class="font-mono text-xs uppercase tracking-[0.1em]">
											{summary.matching_tracks.toLocaleString()}
											{summary.matching_tracks === 1 ? 'track' : 'tracks'}
											{#if result.tracks.length < summary.matching_tracks}
												<span aria-hidden="true">&nbsp;·&nbsp;</span>
												showing top {result.tracks.length}
											{/if}
										</p>
										<h2 class="mt-0.5 text-xl">{heading}</h2>
									</div>
									<div class="flex flex-wrap items-center gap-2">
										<Button
											variant="primary"
											size="sm"
											icon={Play}
											onclick={() => playTracks(result.tracks, undefined, false)}
										>
											Play all
										</Button>
										<Button
											variant="paper"
											size="sm"
											icon={Shuffle}
											onclick={() => playTracks(result.tracks, undefined, true)}
										>
											Shuffle
										</Button>
										<Button
											variant="paper"
											size="sm"
											icon={MapPin}
											onclick={() => onlocateonmap(selectedTags)}
										>
											Locate on Map
										</Button>
										<Button variant="paper" size="sm" icon={ListPlus} href={smartPlaylistHref}>
											New Smart Playlist
										</Button>
									</div>
								</div>
							{/snippet}

							<ol class="dn-tags-ledger">
								{#each result.tracks as track, index (track.track_id)}
									{@const isCurrentTrack = currentPlayingTrackId === track.track_id}
									<li class="dn-tags-row">
										<button
											type="button"
											class="dn-tags-row__btn"
											class:is-playing={isCurrentTrack}
											disabled={!track.playable}
											onclick={() => playTracks(result.tracks, track.track_id, false)}
										>
											<span class="dn-tags-row__num">
												{#if isCurrentTrack && playerStore.isPlaying}
													<NowPlayingIndicator size="sm" color="bg-secondary" />
												{:else}
													{String(index + 1).padStart(2, '0')}
												{/if}
											</span>
											<div class="size-10 shrink-0 overflow-hidden border border-paper-border">
												<AlbumImage
													albumId={track.album_id}
													artMissing={track.art_missing}
													alt={track.album_title ?? track.title}
													size="xs"
													rounded="none"
													className="h-full w-full"
												/>
											</div>
											<span class="min-w-0 flex-1 text-left">
												<span
													class="block truncate text-sm {isCurrentTrack
														? 'font-bold text-secondary'
														: 'font-semibold'}"
												>
													{track.title}
												</span>
												<span class="dn-tags-row__meta block truncate text-xs">
													{track.artist_name}
													{#if track.album_title}
														<span aria-hidden="true">&nbsp;·&nbsp;</span>
														{track.album_title}
													{/if}
												</span>
											</span>
											<span class="dn-tags-row__score">{track.score_pct}%</span>
											{#if track.duration_seconds}
												<span class="dn-tags-row__time">
													{formatDurationSec(track.duration_seconds)}
												</span>
											{/if}
										</button>
									</li>
								{/each}
							</ol>
						</PaperPanel>
					{/snippet}
					{#snippet empty()}
						<Card variant="note" padding="md">
							<p class="text-sm text-muted">
								No playable tracks match all selected tags right now. Try removing one tag.
							</p>
						</Card>
					{/snippet}
				</QueryBoundary>
			{/if}
		{/snippet}
	</QueryBoundary>
</div>

<style>
	.dn-tag-grid {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 0.625rem;
	}
	@media (min-width: 640px) {
		.dn-tag-grid {
			grid-template-columns: repeat(4, minmax(0, 1fr));
		}
	}
	@media (min-width: 1024px) {
		.dn-tag-grid {
			grid-template-columns: repeat(7, minmax(0, 1fr));
		}
	}

	.dn-tag-tile {
		position: relative;
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: space-between;
		gap: 0.375rem;
		min-height: 4.5rem;
		padding: 0.625rem 0.75rem 0.75rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-box);
		background-color: var(--color-base-200);
		color: var(--color-base-content);
		text-align: left;
		cursor: pointer;
		overflow: hidden;
	}
	.dn-tag-tile:hover:not(:disabled) {
		border-color: var(--color-secondary);
	}
	.dn-tag-tile:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: 2px;
	}
	.dn-tag-tile.is-selected {
		border: 2px solid var(--color-secondary);
		background-color: var(--color-base-300);
	}
	.dn-tag-tile:disabled {
		color: var(--dn-muted);
		background-color: var(--color-base-100);
		cursor: not-allowed;
	}
	.dn-tag-tile__head {
		display: flex;
		width: 100%;
		flex-wrap: wrap;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.125rem 0.375rem;
	}
	.dn-tag-tile__label {
		font-size: 0.8125rem;
		font-weight: 700;
		line-height: 1.2;
	}
	.dn-tag-tile__cat {
		flex: none;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-tag-tile__count {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
		color: var(--dn-muted);
	}
	.dn-tag-tile.is-selected .dn-tag-tile__count {
		color: var(--color-secondary);
		font-weight: 700;
	}
	/* 2px horizontal library-share rule strictly along the bottom edge (never a left-edge bar). */
	.dn-tag-tile__share {
		position: absolute;
		left: 0;
		right: 0;
		bottom: 0;
		height: 2px;
		background-color: var(--color-base-300);
	}
	.dn-tag-tile__share-fill {
		display: block;
		height: 100%;
		background-color: var(--color-secondary);
	}
	.dn-tag-tile:disabled .dn-tag-tile__share-fill {
		background-color: var(--dn-edge);
	}

	.dn-tags-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.875rem;
		padding: 1rem 1.25rem;
		border-bottom: 1px solid var(--dn-paper-border);
	}
	.dn-tags-ledger {
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.dn-tags-row + .dn-tags-row {
		border-top: 1px solid var(--dn-paper-border);
	}
	.dn-tags-row__btn {
		display: flex;
		width: 100%;
		align-items: center;
		gap: 0.75rem;
		padding: 0.625rem 1.25rem;
		color: inherit;
		cursor: pointer;
	}
	.dn-tags-row__btn.is-playing {
		background-color: color-mix(in oklab, var(--color-secondary) 10%, transparent);
	}
	.dn-tags-row__btn:hover:not(:disabled) {
		background-color: color-mix(in oklab, var(--dn-paper-content) 6%, transparent);
	}
	.dn-tags-row__btn:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	.dn-tags-row__num,
	.dn-tags-row__score,
	.dn-tags-row__time {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
	}
	.dn-tags-row__num {
		display: inline-flex;
		width: 1.5rem;
		flex: none;
		justify-content: center;
		color: var(--dn-muted);
	}
	.dn-tags-row__meta {
		color: var(--dn-muted);
	}
	.dn-tags-row__score {
		flex: none;
		font-weight: 700;
		color: var(--color-secondary);
	}
	.dn-tags-row__time {
		flex: none;
		min-width: 2.75rem;
		text-align: right;
		color: var(--dn-muted);
	}
</style>
