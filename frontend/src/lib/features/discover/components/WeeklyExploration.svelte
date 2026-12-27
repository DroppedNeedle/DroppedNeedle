<script lang="ts">
	import type { Snippet } from 'svelte';
	import type { WeeklyExploration as SectionType } from '$lib/features/discover/queries/types';
	import { CalendarDays, ExternalLink } from 'lucide-svelte';
	import HorizontalCarousel from '$lib/ui/HorizontalCarousel.svelte';
	import WeeklyExplorationCard from './WeeklyExplorationCard.svelte';
	import LiveUpdatingBadge from '$lib/ui/LiveUpdatingBadge.svelte';
	import SectionHead from '$lib/ui/SectionHead.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import type { MadeFrom } from '$lib/features/downloads/queries/DownloadMutations.svelte';
	import type { BoardLook } from '$lib/ui/board/layout';
	import ShelfRow from '$lib/ui/ShelfRow.svelte';
	import WidgetShelf from '$lib/ui/WidgetShelf.svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import CoverPlaceholder from '$lib/ui/CoverPlaceholder.svelte';
	import { albumHrefOrNull } from '$lib/utils/entityRoutes';

	interface Props {
		section: SectionType;
		updating?: boolean;
		/** The page the shelf is on. */
		madeFrom: MadeFrom;
		/** On Home's board: covers per row, and 2 or 3 rows as a grid. */
		board?: { look: BoardLook; rows: number; perRow: number } | null;
		stateLine?: Snippet;
	}

	let { section, updating = false, madeFrom, board = null, stateLine }: Props = $props();
	const trackKey = (track: SectionType['tracks'][number]) => track.artist_name + track.title;
	const sourceLink = $derived(outsideLink(section.source_url));

	function formatPlaylistDate(dateStr: string): string {
		try {
			const d = new Date(dateStr);
			return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: 'numeric' });
		} catch {
			return '';
		}
	}

	const formattedDate = $derived(formatPlaylistDate(section.playlist_date));
</script>

{#snippet card(track: SectionType['tracks'][number])}
	<WeeklyExplorationCard {track} {madeFrom} fitted />
{/snippet}

{#snippet row(track: SectionType['tracks'][number], i: number)}
	<ShelfRow
		number={i + 1}
		title={track.title}
		href={albumHrefOrNull(track.release_group_mbid)}
		byline={track.artist_name}
	>
		{#snippet art()}
			{#if track.cover_url}
				<AlbumImage customUrl={track.cover_url} alt="" size="sm" className="h-full w-full" />
			{:else}
				<CoverPlaceholder id={track.release_group_mbid} name={track.album_name || track.title} />
			{/if}
		{/snippet}
	</ShelfRow>
{/snippet}

<section class={board ? undefined : 'mb-6 sm:mb-8'}>
	<SectionHead title="Weekly Exploration">
		{#snippet chips()}
			{#if formattedDate}
				<StatusChip tone="action" size="xs" icon={CalendarDays}>{formattedDate}</StatusChip>
			{/if}
			{#if updating}
				<LiveUpdatingBadge label="Updating weekly picks" className="px-2 py-0.5" />
			{/if}
		{/snippet}
		{#snippet actions()}
			{#if sourceLink}
				<a
					href={sourceLink}
					target="_blank"
					rel="noopener noreferrer"
					class="weekly-source"
					title="View on ListenBrainz"
				>
					ListenBrainz
					<ExternalLink class="size-3.5" aria-hidden="true" />
				</a>
			{/if}
		{/snippet}
	</SectionHead>
	{@render stateLine?.()}

	{#if board}
		<WidgetShelf
			items={section.tracks}
			key={trackKey}
			look={board.look}
			rows={board.rows}
			across={board.perRow}
			tile={card}
			{row}
		/>
	{:else}
		<HorizontalCarousel class="-mx-4 px-4 pb-2 sm:mx-0 sm:px-0">
			{#each section.tracks as track (trackKey(track))}
				<WeeklyExplorationCard {track} {madeFrom} />
			{/each}
		</HorizontalCarousel>
	{/if}
</section>

<style>
	.weekly-source {
		display: inline-flex;
		align-items: center;
		gap: 0.375rem;
		min-height: 2rem;
		padding-inline: 0.25rem;
		border-radius: 0.25rem;
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		white-space: nowrap;
		transition: color 150ms;
	}
	.weekly-source:hover {
		color: var(--dn-title);
	}
</style>
