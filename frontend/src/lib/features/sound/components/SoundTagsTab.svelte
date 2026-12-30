<!--
	Tab 5 of /sound: Sound Tags Explorer.
	Record-shop Crate Dividers (MOOD, TEXTURE, VOCAL) with multi-tag selection
	(up to 3 tags), live narrowing funnel count, verified pair co-occurrence on
	quick combos, plain-English affinity strength (no raw % numbers), standard
	track context menus, and PaperPanel ledger.
-->
<script lang="ts">
	import { ListPlus, MapPin, Play, Shuffle, X } from 'lucide-svelte';
	import { CURATED_SOUND_TAG_BITS } from '$lib/features/library/state/rules/types';
	import NowPlayingIndicator from '$lib/features/player/components/NowPlayingIndicator.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import NameTag from '$lib/ui/NameTag.svelte';
	import PaperPanel from '$lib/ui/PaperPanel.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import { formatDurationSec } from '$lib/utils/formatting';
	import {
		getSoundMapQuery,
		getSoundTagsQuery,
		getSoundTagTracksQuery,
		soundTrackToQueueItem,
		type CuratedSoundTag,
		type SoundTaggedTrackItem,
		type SoundTagSummary,
		type SoundViewScope
	} from '../queries/soundQueries.svelte';
	import { soundHubTrackContextItems } from '../state/soundMenu';

	interface Props {
		view: SoundViewScope;
		selectedTags: CuratedSoundTag[];
		enabled: boolean;
		ontagschange: (next: CuratedSoundTag[]) => void;
		onlocateonmap: (tags: CuratedSoundTag[]) => void;
	}

	let { view, selectedTags, enabled, ontagschange, onlocateonmap }: Props = $props();

	const MAX_SELECTED = 3;

	type CrateGroup = 'MOOD' | 'TEXTURE' | 'VOCAL';
	const CRATE_GROUPS: readonly { key: CrateGroup; heading: string; note: string }[] = [
		{ key: 'MOOD', heading: 'Mood', note: 'Energy & feeling' },
		{ key: 'TEXTURE', heading: 'Texture', note: 'Instrumentation' },
		{ key: 'VOCAL', heading: 'Vocal', note: 'Voice presence' }
	];

	const QUICK_COMBOS: readonly {
		tags: readonly [CuratedSoundTag, CuratedSoundTag];
		label: string;
	}[] = [
		{ tags: ['mellow', 'acoustic'], label: 'Mellow + Acoustic' },
		{ tags: ['sad', 'female_vocals'], label: 'Sad + Female vocals' },
		{ tags: ['chill', 'electronic'], label: 'Chill + Electronic' },
		{ tags: ['ambient', 'instrumental'], label: 'Ambient + Instrumental' },
		{ tags: ['guitar', 'male_vocals'], label: 'Guitar + Male vocals' },
		{ tags: ['experimental', 'electronic'], label: 'Experimental + Electronic' },
		{ tags: ['happy', 'guitar'], label: 'Happy + Guitar' },
		{ tags: ['mellow', 'instrumental'], label: 'Mellow + Instrumental' }
	];

	const TAG_CATEGORY: Record<CuratedSoundTag, CrateGroup> = {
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
	// Cached 2D map bitmasks let us verify real pair co-occurrence for quick combos with zero extra requests.
	const mapQuery = getSoundMapQuery(
		() => view,
		() => enabled
	);

	const currentPlayingTrackId = $derived(
		playerStore.currentQueueItem?.sourceType === 'local'
			? playerStore.currentQueueItem.trackSourceId
			: null
	);

	function pairHasCoOccurrence(a: CuratedSoundTag, b: CuratedSoundTag): boolean {
		const masks = mapQuery.data?.curated_masks;
		if (!masks || masks.length === 0) return true;
		const required = (CURATED_SOUND_TAG_BITS[a] ?? 0) | (CURATED_SOUND_TAG_BITS[b] ?? 0);
		if (required === 0) return true;
		for (let i = 0; i < masks.length; i++) {
			if ((masks[i] & required) === required) return true;
		}
		return false;
	}

	function affinityLabel(scorePct: number): string {
		if (scorePct >= 78) return 'Strong';
		if (scorePct >= 55) return 'Close';
		return 'Subtle';
	}

	function affinityBars(scorePct: number): number {
		if (scorePct >= 78) return 3;
		if (scorePct >= 55) return 2;
		return 1;
	}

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

	const smartPlaylistHref = $derived.by(() => {
		const parts: string[] = [];
		if (selectedTags.length > 0)
			parts.push(`sound_tag=${encodeURIComponent(selectedTags.join(','))}`);
		if (view === 'server') parts.push('view=server');
		return withBasePath(parts.length > 0 ? `/playlists?${parts.join('&')}` : '/playlists');
	});
</script>

<div class="space-y-6">
	<QueryBoundary query={tagsQuery} what="sound tags">
		{#snippet children(summary)}
			{@const maxTagCount = Math.max(1, ...summary.tags.map((t) => t.count))}
			{@const labelByTag = new Map(summary.tags.map((item) => [item.tag, item.label]))}
			{@const countByTag = new Map(summary.tags.map((item) => [item.tag, item.count]))}
			{@const quickCombos =
				selectedTags.length === 0
					? QUICK_COMBOS.filter(
							(combo) =>
								combo.tags.every((tag) => (countByTag.get(tag) ?? 0) > 0) &&
								pairHasCoOccurrence(combo.tags[0], combo.tags[1])
						).slice(0, 4)
					: []}
			{@const tagsByGroup = CRATE_GROUPS.map((group) => ({
				...group,
				items: summary.tags.filter(
					(item): item is SoundTagSummary => TAG_CATEGORY[item.tag] === group.key
				),
				selectedCount: selectedTags.filter((tag) => TAG_CATEGORY[tag] === group.key).length
			}))}

			<div class="space-y-4">
				<!-- Live narrowing funnel bar -->
				<div class="dn-crate-funnel">
					<p class="font-mono text-xs uppercase tracking-[0.1em] text-muted">
						Combine up to {MAX_SELECTED} sound tags
						<span aria-hidden="true">&nbsp;·&nbsp;</span>
						{#if selectedTags.length > 0}
							<span class="tabular-nums text-muted">
								{summary.total_analysed_tracks.toLocaleString()} analysed
							</span>
							<span aria-hidden="true">&nbsp;-&gt;&nbsp;</span>
							<span class="font-bold tabular-nums text-secondary">
								{summary.matching_tracks.toLocaleString()} matching
								{summary.matching_tracks === 1 ? 'track' : 'tracks'}
							</span>
						{:else}
							<span class="tabular-nums">
								{summary.matching_tracks.toLocaleString()} matching
								{summary.matching_tracks === 1 ? 'track' : 'tracks'}
							</span>
						{/if}
					</p>
					{#if selectedTags.length > 0}
						<Button variant="ghost" size="xs" icon={X} onclick={clearTags}>Clear tags</Button>
					{/if}
				</div>

				<!-- 3 Record-shop Crate Dividers (MOOD, TEXTURE, VOCAL) -->
				<div class="dn-crate-groups" role="group" aria-label="Curated sound tags">
					{#each tagsByGroup as group (group.key)}
						<section class="dn-crate-divider" aria-label="{group.heading} sound tags">
							<div class="dn-crate-tab">
								<span class="dn-crate-tab__title">{group.heading}</span>
								<span class="dn-crate-tab__meta">
									{#if group.selectedCount > 0}
										<span class="text-secondary">{group.selectedCount} picked</span>
									{:else}
										{group.note}
									{/if}
								</span>
							</div>
							<div class="dn-crate-divider__body">
								{#each group.items as item (item.tag)}
									{@const isSelected = selectedTags.includes(item.tag)}
									{@const atCap = !isSelected && selectedTags.length >= MAX_SELECTED}
									{@const isDisabled = !isSelected && (item.count === 0 || atCap)}
									{@const histPct =
										item.count > 0 ? Math.max(6, Math.round((item.count / maxTagCount) * 100)) : 0}
									<button
										type="button"
										class="dn-tag-tile"
										class:is-selected={isSelected}
										disabled={isDisabled}
										aria-pressed={isSelected}
										title="{item.label} - {item.count.toLocaleString()} {item.count === 1
											? 'track'
											: 'tracks'}"
										onclick={() => toggleTag(item.tag)}
									>
										<span class="dn-tag-tile__label">{item.label}</span>
										<span class="dn-tag-tile__count">{item.count.toLocaleString()}</span>
										<span class="dn-tag-tile__share" aria-hidden="true">
											<span class="dn-tag-tile__share-fill" style:width="{histPct}%"></span>
										</span>
									</button>
								{/each}
							</div>
						</section>
					{/each}
				</div>

				{#if quickCombos.length > 0}
					<div class="flex flex-wrap items-center gap-2" role="group" aria-label="Quick tag combos">
						<span class="font-mono text-xs font-semibold uppercase tracking-[0.1em] text-muted">
							Quick combos
						</span>
						{#each quickCombos as combo (combo.label)}
							<Button
								variant="neutral"
								size="xs"
								pill
								onclick={() => ontagschange([...combo.tags])}
							>
								{combo.label}
							</Button>
						{/each}
					</div>
				{/if}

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
									{@const bars = affinityBars(track.score_pct)}
									{@const word = affinityLabel(track.score_pct)}
									<li class="dn-tags-row">
										<button
											type="button"
											class="dn-tags-row__btn min-w-0 flex-1"
											class:is-playing={isCurrentTrack}
											disabled={!track.playable}
											onclick={() => playTracks(result.tracks, track.track_id, false)}
										>
											<span class="dn-tags-row__num">
												{#if isCurrentTrack && playerStore.isPlaying}
													<NowPlayingIndicator size="sm" color="bg-secondary" />
												{:else}
													<span class="dn-tags-row__index">
														{String(index + 1).padStart(2, '0')}
													</span>
													<Play class="dn-tags-row__play size-3" aria-hidden="true" />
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
											<span class="dn-tags-row__affinity" aria-label="{word} tag affinity">
												<span class="dn-tags-row__bars" aria-hidden="true">
													{#each [1, 2, 3] as level (level)}
														<span class="dn-tags-row__bar" class:is-lit={level <= bars}></span>
													{/each}
												</span>
												<span>{word}</span>
											</span>
											{#if track.duration_seconds}
												<span class="dn-tags-row__time">
													{formatDurationSec(track.duration_seconds)}
												</span>
											{/if}
										</button>
										<div class="shrink-0 pr-2">
											<ContextMenu
												items={soundHubTrackContextItems(track)}
												size="xs"
												label="Actions for {track.title}"
											/>
										</div>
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
	.dn-crate-funnel {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
	}
	.dn-crate-groups {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 1rem;
	}
	@media (min-width: 1024px) {
		.dn-crate-groups {
			grid-template-columns: minmax(0, 2fr) minmax(0, 1fr) minmax(0, 0.7fr);
		}
	}
	.dn-crate-divider {
		display: flex;
		flex-direction: column;
		min-width: 0;
	}
	.dn-crate-tab {
		display: inline-flex;
		align-items: baseline;
		justify-content: space-between;
		gap: 0.5rem;
		padding: 0.375rem 0.75rem;
		border: 1px solid var(--dn-line);
		border-bottom: 0;
		border-radius: var(--radius-box) var(--radius-box) 0 0;
		background-color: var(--color-base-200);
		font-family: var(--font-mono);
		font-size: 0.75rem;
		letter-spacing: 0.1em;
		text-transform: uppercase;
	}
	.dn-crate-tab__title {
		font-weight: 700;
		color: var(--color-base-content);
	}
	.dn-crate-tab__meta {
		font-size: 0.6875rem;
		color: var(--dn-muted);
	}
	.dn-crate-divider__body {
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(7.25rem, 1fr));
		gap: 0.5rem;
		padding: 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: 0 0 var(--radius-box) var(--radius-box);
		background-color: var(--color-base-100);
		flex: 1;
		align-content: start;
	}

	.dn-tag-tile {
		position: relative;
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: space-between;
		gap: 0.25rem;
		min-height: 4rem;
		padding: 0.5rem 0.625rem 0.875rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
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
		border-color: var(--color-secondary);
		box-shadow: inset 0 0 0 1px var(--color-secondary);
		background-color: var(--color-base-300);
	}
	.dn-tag-tile:disabled {
		color: var(--dn-muted);
		background-color: var(--color-base-100);
		cursor: not-allowed;
	}
	.dn-tag-tile__label {
		width: 100%;
		font-size: 0.8125rem;
		font-weight: 600;
		line-height: 1.25;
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
	.dn-tag-tile__share {
		position: absolute;
		left: 0.625rem;
		right: 0.625rem;
		bottom: 0.375rem;
		height: 3px;
		background-color: var(--dn-line);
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
	.dn-tags-row {
		display: flex;
		align-items: center;
	}
	.dn-tags-row + .dn-tags-row {
		border-top: 1px solid var(--dn-paper-border);
	}
	.dn-tags-row__btn {
		display: flex;
		width: 100%;
		align-items: center;
		gap: 0.75rem;
		padding: 0.625rem 0.5rem 0.625rem 1.25rem;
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
	.dn-tags-row__affinity,
	.dn-tags-row__time {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-variant-numeric: tabular-nums;
	}
	.dn-tags-row__num {
		display: inline-flex;
		width: 1.5rem;
		flex: none;
		align-items: center;
		justify-content: center;
		color: var(--dn-muted);
	}
	.dn-tags-row__btn :global(.dn-tags-row__play) {
		display: none;
		color: var(--color-secondary);
	}
	.dn-tags-row__btn:hover:not(:disabled) .dn-tags-row__index,
	.dn-tags-row__btn:focus-visible:not(:disabled) .dn-tags-row__index {
		display: none;
	}
	.dn-tags-row__btn:hover:not(:disabled) :global(.dn-tags-row__play),
	.dn-tags-row__btn:focus-visible:not(:disabled) :global(.dn-tags-row__play) {
		display: block;
	}
	.dn-tags-row__meta {
		color: var(--dn-muted);
	}
	.dn-tags-row__affinity {
		display: inline-flex;
		flex: none;
		align-items: center;
		gap: 0.375rem;
		font-weight: 700;
		text-transform: uppercase;
		letter-spacing: 0.04em;
		color: var(--color-secondary);
	}
	.dn-tags-row__bars {
		display: inline-flex;
		align-items: flex-end;
		gap: 2px;
		height: 0.75rem;
	}
	.dn-tags-row__bar {
		width: 3px;
		background-color: var(--dn-paper-border);
	}
	.dn-tags-row__bar:nth-child(1) {
		height: 4px;
	}
	.dn-tags-row__bar:nth-child(2) {
		height: 7px;
	}
	.dn-tags-row__bar:nth-child(3) {
		height: 10px;
	}
	.dn-tags-row__bar.is-lit {
		background-color: var(--color-secondary);
	}
	.dn-tags-row__time {
		flex: none;
		min-width: 2.75rem;
		text-align: right;
		color: var(--dn-muted);
	}
</style>
